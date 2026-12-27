//! The core of WorldApi over pe-world (api.md 5.2, 5.3, 9.2): `query` and `apply` for one caller, composed from the
//! pieces beside it. pe-app supplies a `WorldSource` (its published pe-world frames, each caller's head, and the
//! coordinates the signer will use); `Api` keeps the per-connection versions seen and the per-principal rate.
//!
//! - `query` picks the snapshot (`at`, or a cursor's frame), reads it through `WorldView` for this caller, and
//!   records every version it reported in the connection's table, at the snapshot's frame (spec 4.2).
//! - `apply` checks the `edit` scope and the rate, resolves against the base snapshot with the connection's
//!   versions as defaults, maps to pe-world's payload and runs pe-world's own edit path on it (step 3). A dry run
//!   stops there. A live change refused there is answered at once and never queued; otherwise its blobs go into
//!   the store, it goes on the edit queue (step 4), and `apply` waits, within the call's timeout, for the receipt:
//!   the entry id and frame agreement gave it, then for its fate in the change log (step 6): `accepted` or
//!   `refused` when stepped here, `final`, `dropped` or a final refusal when asked to wait for finality (a final cut
//!   decides, never the frame alone). Created ids come from pe-world's applied outcome (in new-index order,
//!   checked against the count resolve reserved), versions from the newest snapshot or, failing that, the fate's
//!   frame. Out of time, it is `queued`, with its id once known. [I] If even the receipt is late the caller gets no
//!   id; `watch` reporting a caller's own changes covers that (to build).
//!
//! The rest of the trait (session, schema, watch, history, revert, capture, code_check) composes later over this,
//! with the session, change-record, capture and logic ports (spec 3).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pe_core::{EntryRef, MemberKey};
use pe_seams::SubmitError;
use pe_seams::world_api::{
    ApiError, ApplyOpts, At, AtName, Caller, Changes, CodeCheck, ConnectionId, Cursor, Diagnostics, ErrorCode, Filter,
    Frame, HeldAction, MemberId, Mode, ObjectId, ObjectView, Outcome, ProducerKind, Query, QueryResult, Refusal,
    RefusalCode, Scope, SessionEvent, Status, Transaction, TxId, Wait,
};
use pe_world::edit::Actor;
use pe_world::{Draft, WorldSnapshot};

use crate::builds::{BuildRefused, Builds, archive_of, diagnostics_of, margin_diagnostic, refusal_diagnostics};
use crate::changes::{ChangeLog, FeedItem, Kept, Owner};
use crate::edit::{Unmapped, WorldEdit, to_world_built};
use crate::outcome::{dry_run, map_refusal};
use crate::pages::Pages;
use crate::part::Part;
use crate::ports::{Snapshot, SnapshotSource};
use crate::query::{Budget, EXAMINE_MAX, cursor_of, list_of, pick, run, select_named};
use crate::queue::{EditQueue, Receipt, Submission};
use crate::rate::{Bucket, Rate};
use crate::resolve::{Resolved, resolve_tx};
use crate::shaders::{ShaderRefused, Shaders};
use crate::stream::StreamError;
use crate::versions::VersionTable;
use crate::watch::{Describe, mine};
use crate::world::WorldView;

/// Why a live script commit is `unavailable` while a player joins (app.md 4), from pe-api's check or pe-app's drain.
pub const JOINING: &str = concat!(
    "A player is joining, so script commits wait until they're in (usually a few seconds). ",
    "Nothing was built or submitted; apply again then."
);

/// What pe-app gives the API: its published pe-world frames and, per member, what `"me"` and a draft need.
pub trait WorldSource: Send + Sync {
    fn latest(&self) -> Arc<WorldSnapshot>;
    fn final_(&self) -> Arc<WorldSnapshot>;
    /// A frame still retained, or `None`.
    fn at(&self, frame: Frame) -> Option<Arc<WorldSnapshot>>;
    /// The object that is this member's head, for `"me"`.
    fn head_of(&self, member: MemberId) -> Option<ObjectId>;
    /// The coordinates the signer will use for this member's next entry (exact created ids when they match).
    fn draft_for(&self, member: MemberId) -> Draft;
    /// Puts a change's blob bytes into the machine's blob store, before the change is queued.
    fn put_blobs(&self, blobs: &[Vec<u8>]);
    /// The transaction of an edit entry this machine holds (its payload, decoded by pe-world's codec), for `watch`
    /// to say what a change did and who produced it. `None` if the entry is unknown or no longer held. Shared, not
    /// copied: `history` may ask for thousands while the simulation thread shares the source's lock.
    fn edit(&self, entry: EntryRef) -> Option<Arc<pe_world::edit::Transaction>>;
    /// A member's display name, for `watch`'s `by`.
    fn member_name(&self, member: MemberId) -> Option<String>;
    /// What only pe-app knows about the session (api.md 5.1). Members, roles and scale are world state, read
    /// from the snapshot.
    fn session(&self) -> SessionFacts;
    /// What tests read of this machine's part of the world (api.md 5.1). Nothing by default.
    fn parts(&self) -> Option<pe_seams::world_api::Parts> {
        None
    }
    /// What this machine's runner computed the world's order from (logic.md 3.5), for a commit's `order` lines.
    /// The simulation thread's last publication: it may be a publication newer than the snapshot an answer uses, which
    /// only the notes' wording can show. Empty by default.
    fn order_inputs(&self) -> Arc<pe_seams::replica::OrderInputs> {
        Arc::default()
    }
}

/// The session as pe-app alone knows it (api.md 5.1; agreed with @engine-architect).
#[derive(Clone, Debug, PartialEq)]
pub struct SessionFacts {
    /// The world's name, from the invite or the local configuration (not world state in M1).
    pub world_name: String,
    pub line: pe_core::LineId,
    /// The members connected now (from agreement and pe-net), each at most once.
    pub here: Vec<MemberId>,
    pub link: pe_seams::world_api::Link,
    /// False while a joiner's import or a catch-up runs: `apply` waits for it (`Api::caught_up_by`).
    pub caught_up: bool,
    /// This machine has been caught up at least once since it started, or it opened the domain itself and so has had all of
    /// it from the first frame: a lag after that never refuses a change,
    /// only a joiner still importing is refused `not_ready` (the friend test 11-27; @design-reviewer's Low, since
    /// each `Api` instance alone would learn it only from its own applies).
    pub caught_up_once: bool,
    /// The rate pe-app runs at, the world's setting.
    pub tick_hz: u32,
    /// The owning user's local setting, off by default: agents acting for this machine's member may move it
    /// (locomotion, a teleport, a bodiless member's view position). A client setting, not world state (coordinator; api.md 10.6).
    pub agents_move_user: bool,
    /// Scripts this machine can't run (api.md 5.1; S6 v1.9). pe-app logs each too, so a skipped script is never
    /// silent.
    pub scripts_not_running: Vec<NotRunning>,
    /// A join this machine admitted is in flight: from the joiner's ready (its `Admit` about to be written) until
    /// the join is over, however it ends. A live script commit is then `unavailable`
    /// (app.md 4, "A world with scripts: an M1 limit"): the joiner's import carries no script archive, so it could
    /// neither build nor attest a script still pending at the reconfiguring cut.
    pub joining: bool,
    /// (S6 v1.16.) Members linked here that this machine hasn't heard acting past the bound, with the seconds since
    /// (pe-app's `responding`; app.md 4, "A member that isn't responding"). `MemberInfo::not_responding_s`.
    pub not_responding: Vec<(MemberId, u32)>,
    /// (S6 v1.18; M2 F2.) Every pair this machine compares by frame signatures (pe-agree's `pair_states`), the lower
    /// key first: `MemberInfo::sync` for the caller's pairs, and `SessionInfo::pairs` for an admin.
    pub pairs: Vec<pe_seams::PairView>,
}

/// A script this machine can't run, as pe-app knows it (S6 v1.9's `ScriptNotRunning`).
#[derive(Clone, Debug, PartialEq)]
pub struct NotRunning {
    pub script: pe_world::script::AssetId,
    /// The object it won't bind to, when one bind fails; none when the script can't run at all (no module).
    pub object: Option<pe_core::ObjectId>,
    /// The frame it stopped running from, or never ran from.
    pub since: pe_core::Frame,
    /// Why, in a sentence.
    pub why: String,
}

/// A refusal with only a code, a message and what to do next.
fn refusal_of(code: RefusalCode, message: &str, next: Option<&str>) -> Refusal {
    Refusal {
        code,
        message: message.into(),
        op: None,
        object: None,
        field: None,
        read: None,
        now: None,
        winner: None,
        next: next.map(Into::into),
        details: None,
    }
}

/// A live change refused before it is checked or queued.
fn refused_outcome(snap: &WorldSnapshot, f: Refusal) -> Outcome {
    Outcome {
        diagnostics: Vec::new(),
        notes: Vec::new(),
        dry_run: false,
        status: Status::Refused,
        repaired_at: None,
        is_settled: false,
        change: None,
        frame: None,
        settled_frame: snap.final_frame().0,
        created: Default::default(),
        changed: vec![],
        count: 0,
        refusal: Some(f),
        diff: None,
        resent_as: None,
        held: None,
        removal: None,
        activation: None,
        scripts: Default::default(),
        partial: None,
        corrected: false,
        left: None,
    }
}

/// Whether `o` is part of "the user" for the member `key` in `snap` (api.md 10.6; coordinator): `o`,
/// or something under it, is the user's head or one of the hands whose `Hand` row it owns. That is the chain above
/// each tracked node: the tracked nodes themselves, their avatar root and all of its ancestors. The head's own
/// descendants and the root's other children are not part of it. Costs the head's depth, then `o`'s subtree, never
/// a scan of the world (@chunks-reviewer's Low on fab13945).
fn is_user(
    snap: &WorldSnapshot,
    o: pe_core::ObjectId,
    head: Option<pe_core::ObjectId>,
    key: pe_core::MemberKey,
) -> bool {
    if head.is_some_and(|h| std::iter::successors(Some(h), |x| snap.parent(*x)).any(|a| a == o)) {
        return true;
    }
    let owns = |x: pe_core::ObjectId| {
        snap.row_tag(x, "Hand").is_some()
            && snap.fields(x, "Hand").is_some_and(|f| {
                f.iter().any(|(n, v)| n == "owner" && matches!(v, pe_world::Value::Member(k) if *k == key))
            })
    };
    let mut stack = vec![o];
    while let Some(x) = stack.pop() {
        if owns(x) {
            return true;
        }
        stack.extend(snap.children(x));
    }
    false
}

/// The first of `ops` that would move the user (`is_user`, api.md 10.6): on an object of that set, a write, add or
/// removal of its `Transform`, of a `Body` or `Collider` (which move it through physics) or of its `Active` (switched off,
/// it is as if deleted, with all under it), a re-parent, or a delete
/// (pe-world destroys the whole subtree, so deleting an ancestor deletes the user too; world-model.md 7.5).
fn moves_user(ops: &[pe_world::edit::Op], is_user: impl Fn(pe_core::ObjectId) -> bool) -> Option<usize> {
    use pe_world::components::ids;
    use pe_world::edit::{Op, Target};
    // By id, so a component that goes, or is renamed, can't leave this rule without a word.
    let movers = [pe_sim::ComponentId::TRANSFORM, ids::RIGID_BODY, ids::COLLIDER, ids::ACTIVE];
    let target = |op: &Op| match op {
        Op::SetField { id: Target::Existing(o), component, .. }
        | Op::RemoveRow { id: Target::Existing(o), component, .. }
            if movers.contains(component) =>
        {
            Some(*o)
        }
        Op::SetRow { id: Target::Existing(o), row } if movers.contains(&row.component) => Some(*o),
        Op::Reparent { id: Target::Existing(o), .. } | Op::Delete { id: Target::Existing(o) } => Some(*o),
        _ => None,
    };
    ops.iter().position(|op| target(op).is_some_and(&is_user))
}

/// How long a live change waits for this machine to catch up before it is refused `not_ready` (`Api::caught_up_by`):
/// long enough for a replica a few frames behind, short enough that a joiner still importing the world is told so.
const CATCH_UP_WAIT: Duration = Duration::from_millis(1_000);

/// How long an accepted change's answer waits for pe-app to publish its frame (`Api::published`): a tick or two.
const PUBLISH_WAIT: Duration = Duration::from_millis(250);

/// The existing objects an applied entry may have changed (api.md 5.3.2's `changed`, 4.2): each op's own object, the
/// parent a create or copy adds to, and a moved, deleted or undeleted object's old and new parents. Objects the entry
/// created are left out: `created` names them, and no connection can have read them before. The caller keeps only the
/// candidates whose version is the entry's, so a candidate the entry didn't change in the end is dropped there.
fn changed_candidates(
    ops: &[pe_world::edit::Op],
    created: &[pe_core::ObjectId],
    base: &WorldSnapshot,
) -> std::collections::BTreeSet<pe_core::ObjectId> {
    use pe_world::edit::{Op, Target};
    let new: std::collections::BTreeSet<_> = created.iter().copied().collect();
    let target = |t: &Target| match t {
        Target::Existing(o) => Some(*o),
        Target::New(k) => created.get(*k as usize).copied(),
        Target::Root => None,
    };
    let parent_of = |o: pe_core::ObjectId| base.info(o).and_then(|i| i.parent);
    let mut out = std::collections::BTreeSet::new();
    for op in ops {
        match op {
            Op::Create { parent, .. } | Op::Copy { parent, .. } => out.extend(target(parent)),
            Op::Delete { id } => {
                out.extend(target(id));
                out.extend(target(id).and_then(parent_of));
            }
            Op::SetRow { id, .. }
            | Op::SetField { id, .. }
            | Op::SetLink { id, .. }
            | Op::SetAsset { id, .. }
            | Op::RemoveRow { id, .. } => out.extend(target(id)),
            Op::Reparent { id, parent, .. } => {
                out.extend(target(id));
                out.extend(target(id).and_then(parent_of));
                out.extend(target(parent));
            }
            Op::Undelete { id } | Op::Bring { id, .. } => {
                out.insert(*id);
                out.extend(parent_of(*id));
            }
            _ => {}
        }
    }
    out.retain(|o| !new.contains(o));
    out
}

/// Marks each object (and inlined child) to which a script that doesn't run here is attached, with session_info's
/// entry for it (`ObjectView::scripts_not_running`).
fn mark_not_running(snap: &dyn Snapshot, not_running: &[NotRunning], objects: &mut [ObjectView]) {
    for o in objects {
        let attached = snap.attached(o.id);
        o.scripts_not_running = (not_running.iter())
            .filter(|n| attached.contains(&n.script))
            .map(|n| pe_seams::world_api::ScriptNotRunning {
                script: crate::resolve::asset_text(&n.script),
                object: Some(o.id),
                since_frame: n.since.0,
                why: n.why.clone(),
            })
            .collect();
        mark_not_running(snap, not_running, &mut o.children);
    }
}

/// Says of each object (and inlined child) whose material names a player's shader why this machine doesn't draw it
/// (`ObjectView::shader_not_drawn`).
fn mark_shaders(world: &WorldSnapshot, shaders: &dyn Shaders, objects: &mut [ObjectView]) {
    for o in objects {
        let named = world.store().get::<pe_world::components::Material>(o.id.into()).map(|m| m.shader);
        if let Some(a) = named.filter(|a| *a != [0; 32]) {
            let shader = world.idle_scripts().get(&a).filter(|i| i.kind == pe_world::script::Kind::Shader);
            o.shader_not_drawn = match shader {
                Some(i) => shaders.not_drawn(&i.v()),
                None => Some("the domain doesn't have this shader".into()),
            };
        }
        mark_shaders(world, shaders, &mut o.children);
    }
}

/// Whether a commit whose checks gave `d` is refused (logic.md 3.8).
fn refuses(d: &[pe_seams::world_api::Diagnostic]) -> bool {
    d.iter().any(|d| d.severity == pe_seams::world_api::Severity::Error)
}

/// The refusal of `code` op `op`, with the diagnostics that say why.
fn refused_script(why: &str, op: u32, d: Vec<pe_seams::world_api::Diagnostic>) -> pe_seams::world_api::Refusal {
    let hint = "Fix what the diagnostics say (code_check runs the same build), then apply again.";
    let mut f = refusal_of(RefusalCode::Compile, why, Some(hint));
    f.op = Some(op);
    f.details = Some(serde_json::json!({ "diagnostics": d }));
    f
}

/// A stored field's names in a query's answer (api.md 4.2, 4.4), the one a message uses first: a Transform's place is
/// one `position`, and its turn comes as both `rotation_deg` and `rotation_quat`.
fn api_fields(c: pe_sim::ComponentId, name: &str) -> Vec<&str> {
    match name {
        "chunk" | "pos" if c == pe_sim::ComponentId::TRANSFORM => vec!["position"],
        "rot" if c == pe_sim::ComponentId::TRANSFORM => vec!["rotation_deg", "rotation_quat"],
        _ => vec![name],
    }
}

/// Marks each object's (and inlined child's) fields that a link drives, among those it answers (`ObjectView::driven`).
fn mark_driven(
    world: &WorldSnapshot,
    names: &crate::names::Names,
    inputs: &pe_seams::replica::OrderInputs,
    objects: &mut [ObjectView],
) {
    for o in objects {
        let id = pe_core::ObjectId::from(o.id);
        let on = world.components_on(id);
        let has = |c: u128| on.iter().any(|x| x.0 == c);
        let attached = names.attached(world, id);
        for &c in &on {
            // By the key this component has on this object: two scripts' may share a bare name.
            let Some(answered) = names.shown_on(&attached, c).and_then(|key| o.components.get(&key)) else { continue };
            let Some(desc) = world.component_desc(c) else { continue };
            // An engine component is a bare name here; only a script's own carries its script.
            let owner = names.script_of(c).map(|a| crate::resolve::asset_text(&a));
            let component = owner.map_or_else(|| desc.name().to_string(), |a| format!("{}@{a}", desc.name()));
            let mut seen = std::collections::BTreeSet::new();
            for (i, f) in desc.fields().iter().enumerate() {
                let Some(d) = inputs.driver(c.0, i as u32, has) else { continue };
                for field in api_fields(c, &f.name) {
                    if answered.contains_key(field) && seen.insert(field.to_string()) {
                        o.driven.push(pe_seams::world_api::DrivenField {
                            component: component.clone(),
                            field: field.to_string(),
                            script: crate::resolve::asset_text(&d.asset),
                            link: d.link.clone(),
                        });
                    }
                }
            }
        }
        mark_driven(world, names, inputs, &mut o.children);
    }
}

/// The links among `inputs`' that run in `world`: a faulted script's drive nothing until its next version (logic.md
/// 3.6).
fn running_links(world: &WorldSnapshot, inputs: &pe_seams::replica::OrderInputs) -> pe_seams::replica::OrderInputs {
    let runs = |asset: &pe_world::script::AssetId| world.modules().get(asset).is_some_and(|m| m.faulted.is_none());
    let drives = inputs.drives.iter().filter(|d| runs(&d.asset)).cloned().collect();
    pe_seams::replica::OrderInputs { drives, ..Default::default() }
}

/// The first of `ops` that would set a field a link drives (logic.md 3.7) to something else, with that field and its
/// link. The simulation would put the link's value back in the same step, so the editor is told instead. An object is
/// judged as the change leaves it: one that is deleted, or loses a row the link needs, isn't driven. Setting one's own
/// value of a per-player field isn't such a write.
fn sets_driven(
    world: &WorldSnapshot,
    inputs: &pe_seams::replica::OrderInputs,
    ops: &[pe_world::edit::Op],
) -> Option<(usize, pe_core::ObjectId, String, pe_seams::replica::Drive)> {
    use pe_world::edit::{Op, Scope, Target};
    if inputs.drives.is_empty() {
        return None;
    }
    let links = running_links(world, inputs);
    let (mut lost, mut deleted) = (std::collections::BTreeSet::new(), std::collections::BTreeSet::new());
    for op in ops {
        match op {
            Op::RemoveRow { id: Target::Existing(o), component, instance: 0, .. } => {
                lost.insert((*o, *component));
            }
            Op::SetRow { id: Target::Existing(o), row } if row.instance == 0 => {
                lost.remove(&(*o, row.component));
            }
            Op::Delete { id: Target::Existing(o) } => {
                deleted.insert(*o);
            }
            _ => {}
        }
    }
    let driver = |o: pe_core::ObjectId, c: pe_sim::ComponentId, i: usize| {
        if std::iter::successors(Some(o), |&o| world.parent(o)).any(|o| deleted.contains(&o)) {
            return None;
        }
        let on = world.components_on(o);
        links.driver(c.0, i as u32, |x| on.iter().any(|&y| y.0 == x && !lost.contains(&(o, y)))).cloned()
    };
    // `o`'s field `i` of `c`, if it is driven and `new`, its bytes, isn't what it already holds.
    let sets = |k: usize, o: pe_core::ObjectId, c: pe_sim::ComponentId, i: usize, new: Option<&[u8]>| {
        let desc = world.component_desc(c)?;
        let f = desc.fields().get(i)?;
        let at = f.offset as usize..(f.offset + f.kind.size() * f.count) as usize;
        if new == world.raw_row(o, c)?.get(at) {
            return None;
        }
        Some((k, o, format!("{}.{}", desc.name(), api_fields(c, &f.name)[0]), driver(o, c, i)?))
    };
    ops.iter().enumerate().find_map(|(k, op)| match op {
        Op::SetField { id: Target::Existing(o), component, field, value, .. }
        | Op::SetFieldIn { id: Target::Existing(o), component, field, value, scope: Scope::ByMode, .. }
            if world.field_mode(*o, *component, *field).is_none() =>
        {
            sets(k, *o, *component, usize::from(*field), Some(value))
        }
        Op::SetFieldIn { id: Target::Existing(o), component, field, value, scope: Scope::Everyone, .. } => {
            sets(k, *o, *component, usize::from(*field), Some(value))
        }
        Op::SetLink { id: Target::Existing(o), component, field, element, to, .. } => {
            let f = world.component_desc(*component)?.fields().get(usize::from(*field))?;
            let to = match to {
                Target::Root => Some(pe_core::ObjectId::NONE),
                Target::Existing(x) => Some(*x),
                Target::New(_) => None,
            };
            let at = f.offset as usize..(f.offset + f.kind.size() * f.count) as usize;
            // The whole field as the link leaves it; an object this change makes can't be what it holds.
            let new = to.and_then(|to| {
                let mut v = world.raw_row(*o, *component)?.get(at)?.to_vec();
                let e = *element as usize * 16;
                v.get_mut(e..e + 16)?.copy_from_slice(bytemuck::bytes_of(&to));
                Some(v)
            });
            sets(k, *o, *component, usize::from(*field), new.as_deref())
        }
        Op::SetRow { id: Target::Existing(o), row } => {
            let desc = world.component_desc(row.component)?;
            (0..desc.fields().len()).find_map(|i| {
                let f = &desc.fields()[i];
                let at = f.offset as usize..(f.offset + f.kind.size() * f.count) as usize;
                sets(k, *o, row.component, i, row.bytes.get(at))
            })
        }
        _ => None,
    })
}

/// The source's frames, for the query pieces.
struct Worlds<'a> {
    src: &'a dyn WorldSource,
    /// For a later page of a list: the world the list is being read from ([`crate::pages`]), if it's still kept. A page
    /// is of that one only: a rollback may have put another in its frame's place.
    list: Option<Option<Arc<WorldSnapshot>>>,
}

impl SnapshotSource for Worlds<'_> {
    type World = Arc<WorldSnapshot>;
    fn latest(&self) -> Arc<WorldSnapshot> {
        self.src.latest()
    }
    fn final_(&self) -> Arc<WorldSnapshot> {
        self.src.final_()
    }
    fn at(&self, frame: Frame) -> Option<Arc<WorldSnapshot>> {
        match &self.list {
            Some(world) => world.clone(),
            None => self.src.at(frame),
        }
    }
}

pub struct Api<S: WorldSource> {
    /// Shared with the change log, which reads the newest snapshot when it prepares a re-send (api.md 9.4).
    src: Arc<S>,
    queue: Arc<EditQueue>,
    log: Arc<ChangeLog>,
    /// Each connection's table of versions seen, behind its own lock, so one connection's apply never waits on
    /// another's query.
    versions: Mutex<HashMap<ConnectionId, Arc<Mutex<VersionTable>>>>,
    /// The worlds that lists are being read from.
    pages: Pages,
    rates: Mutex<HashMap<String, Bucket>>,
    rate: Rate,
    /// The machine's build service (api.md 7.1); `None` answers `unavailable`.
    builds: Option<Arc<dyn Builds>>,
    /// The program that reads shaders (api.md 7.2); `None` answers `unavailable`.
    shaders: Option<Arc<dyn Shaders>>,
    /// The machine's renderer (api.md 8); `None` answers `capture_unavailable`.
    captures: Option<Arc<dyn crate::capture::Captures>>,
    /// Principals with a capture in flight: one each (api.md 8).
    capturing: Mutex<HashSet<String>>,
    /// This machine has been caught up at least once (`caught_up_by`): from then on a lag never refuses a change.
    caught_up_once: std::sync::atomic::AtomicBool,
    /// The highest `settled_frame` the trait's results have told ([`Api::settled`]).
    settled_floor: std::sync::atomic::AtomicU64,
}

fn rate_limited(wait: Duration) -> ApiError {
    let mut e = ApiError::new(ErrorCode::RateLimited, "Too many changes; wait and try again.");
    e.details = Some(serde_json::json!({ "retry_after_ms": wait.as_millis() as u64 }));
    e
}

/// The longest an `apply` waits for its receipt (api.md 5.3: default 2,000 ms, at most 10,000).
fn timeout(opts: &ApplyOpts) -> Duration {
    Duration::from_millis(u64::from(opts.timeout_ms.unwrap_or(2_000).min(10_000)))
}

/// The producer label pe-world records for this caller's changes (api.md 4.5).
fn actor(c: &Caller) -> Actor {
    match c.producer.kind {
        ProducerKind::Hand => Actor::Person,
        ProducerKind::Agent => Actor::Agent {
            harness: c.producer.harness.clone().unwrap_or_default(),
            principal: c.member.into(),
            requested_by: c.producer.requested_by.map(Into::into),
        },
    }
}

fn forbidden(what: &str) -> ApiError {
    ApiError::new(ErrorCode::Forbidden, format!("This token may not {what}."))
}

impl<S: WorldSource + 'static> Api<S> {
    /// The API over `src`, queueing live changes on `queue`, which the simulation thread drains, and learning
    /// their fates from `log`, which pe-app feeds from each publication's change record.
    pub fn new(src: S, queue: Arc<EditQueue>, log: Arc<ChangeLog>) -> Self {
        queue.track_into(log.clone());
        let src = Arc::new(src);
        let latest = src.clone();
        log.read_with(move || latest.latest());
        Api {
            src,
            queue,
            log,
            versions: Mutex::new(HashMap::new()),
            pages: Pages::default(),
            rates: Mutex::new(HashMap::new()),
            rate: Rate::TX_DEFAULT,
            builds: None,
            shaders: None,
            captures: None,
            capturing: Mutex::new(HashSet::new()),
            caught_up_once: std::sync::atomic::AtomicBool::new(false),
            settled_floor: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// (S6 v1.19, @engine-architect's M2) `settled_frame` never goes backwards at the surface (api.md 5.1): the
    /// replica's value is min(h, the first frame this machine can't vouch for), which can step down when a new hold
    /// appears below a value already shown. Every result the trait returns takes the max with the highest told.
    fn settled(&self, f: Frame) -> Frame {
        self.settled_floor.fetch_max(f, std::sync::atomic::Ordering::Relaxed).max(f)
    }

    fn settled_outcome(&self, mut o: Outcome) -> Outcome {
        o.settled_frame =
            match o.change.filter(|_| o.is_settled && o.left.is_none()).and_then(|c| self.log.settled_to(c)) {
                // In a world of cells, up to where the cells it acted in are.
                Some(to) => to,
                None => self.settled(o.settled_frame),
            };
        o
    }

    /// One transaction from this principal's bucket, or `rate_limited`.
    fn take_rate(&self, c: &Caller) -> Result<(), ApiError> {
        let mut r = self.rates.lock().unwrap_or_else(|e| e.into_inner());
        let b = r.entry(c.principal.clone()).or_insert_with(|| Bucket::new(self.rate, Instant::now()));
        b.take(Instant::now()).map_err(rate_limited)
    }

    fn table(&self, c: ConnectionId) -> Arc<Mutex<VersionTable>> {
        let mut t = self.versions.lock().unwrap_or_else(|e| e.into_inner());
        t.entry(c).or_default().clone()
    }

    /// Forgets a closed connection's table.
    pub fn close(&self, c: ConnectionId) {
        self.versions.lock().unwrap_or_else(|e| e.into_inner()).remove(&c);
    }

    /// Whether this machine is caught up with the world, waiting until `until` for it. A replica that is a few frames
    /// behind on one tick catches up within a tick or two: under load pe-app's flag drops many times a second (the
    /// friend test 11-26's VR run: ~20 holds a second), so a change checked once was refused at random (spec 5.1).
    ///
    /// Only a joiner that has never caught up (it is still importing the world) is refused once `until` passes.
    /// One that has caught up before and is now behind under load goes ahead after the wait: its change resolves on
    /// the latest snapshot, and its preconditions catch any race. Under a stress load (the 11-27 kit's 5,000-box
    /// join measurement) a replica stays behind longer than any short wait.
    fn caught_up_by(&self, until: Instant) -> bool {
        use std::sync::atomic::Ordering;
        loop {
            if self.src.session().caught_up {
                self.caught_up_once.store(true, Ordering::Relaxed);
                return true;
            }
            if Instant::now() >= until {
                return self.caught_up_once.load(Ordering::Relaxed) || self.src.session().caught_up_once;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The latest snapshot, once it reaches `frame` or `until` passes, whichever is first.
    fn published(&self, frame: Option<Frame>, until: Instant) -> Arc<WorldSnapshot> {
        loop {
            let s = self.src.latest();
            if frame.is_none_or(|f| s.frame().0 >= f) || Instant::now() >= until {
                return s;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn base(&self, at: At) -> Result<Arc<WorldSnapshot>, ApiError> {
        match at {
            At::Named(AtName::Latest) => Ok(self.src.latest()),
            At::Named(AtName::Settled) => Ok(self.src.final_()),
            At::Frame(f) => self.src.at(f).ok_or_else(|| {
                let mut e = ApiError::new(ErrorCode::SnapshotGone, format!("frame {f} is no longer retained"));
                e.field = Some("base".into());
                e
            }),
        }
    }

    /// What to use instead of an engine component's old name in a selector or a list of fields, and which of the two has
    /// it. Read as a name nothing has, it would answer "no object has one".
    fn old_name<'a>(
        &self,
        select: Option<&'a pe_seams::world_api::Selector>,
        fields: impl Iterator<Item = &'a String>,
    ) -> Option<(&'static str, &'static str)> {
        let has = select.and_then(crate::names::old_in).map(|t| ("where", t));
        let field = fields.map(|f| f.split('.').next().unwrap_or(f)).find(|t| crate::names::moved(t).is_some());
        let (arg, t) = has.or(field.map(|t| ("fields", t)))?;
        Some((arg, crate::names::Names::new(&self.src.latest()).moved(t)?))
    }

    pub fn query(&self, c: &Caller, q: &Query) -> Result<QueryResult, ApiError> {
        if !c.scopes.contains(&Scope::Read) {
            return Err(forbidden("read the world"));
        }
        if let Some((arg, now)) = self.old_name(q.select.as_ref(), q.fields.iter().flatten()) {
            return Err(ApiError::arg(arg, now));
        }
        let now = Instant::now();
        let list = q.cursor.as_ref().and_then(list_of);
        let (page, list) = (list.as_ref().map(|(page, _)| page), list.as_ref().map(|(_, list)| *list));
        let worlds = Worlds { src: &*self.src, list: list.map(|l| self.pages.world(l, c.connection, now)) };
        let (world, offset) = pick(&worlds, q.at, page.or(q.cursor.as_ref()))?;
        let snap = WorldView::of(world.clone(), self.src.head_of(c.member), c.member).knowing(&self.log.seen);
        let (mut res, seen) = run(&snap, q, offset)?;
        if snap.reach().is_some() {
            self.log.seen.note(&world, c.member.into(), seen.iter().map(|(id, _)| (*id).into()));
        }
        self.log.looked.note(&world, seen.iter().map(|(id, _)| (*id).into()));
        if list.is_some() || res.more.is_some() {
            let list = self.pages.keep(c.connection, list, &world, res.more.is_some(), now);
            res.more = res.more.map(|more| cursor_of(&more, list));
        }
        let not_running = self.src.session().scripts_not_running;
        if !not_running.is_empty() {
            mark_not_running(&snap, &not_running, &mut res.objects);
        }
        let inputs = self.src.order_inputs();
        if !inputs.drives.is_empty() {
            let names = crate::names::Names::new(&world);
            mark_driven(&world, &names, &running_links(&world, &inputs), &mut res.objects);
        }
        if let (Some(shaders), Some(world)) = (&self.shaders, self.src.at(res.frame)) {
            mark_shaders(&world, &**shaders, &mut res.objects);
        }
        let table = self.table(c.connection);
        let mut table = table.lock().unwrap_or_else(|e| e.into_inner());
        for (id, v) in seen {
            table.saw(id, v, res.frame);
            table.saw_children(id, (snap.children_mark(id), pe_core::Frame(res.frame)));
        }
        Ok(res)
    }

    pub fn apply(&self, c: &Caller, tx: Transaction, opts: &ApplyOpts) -> Result<Outcome, ApiError> {
        if !c.scopes.contains(&Scope::Edit) {
            return Err(forbidden("change the world"));
        }
        self.take_rate(c)?;
        let snap = self.base(tx.base)?;
        let view = WorldView::of(snap.clone(), self.src.head_of(c.member), c.member);
        let table = self.table(c.connection);
        let table = table.lock().unwrap_or_else(|e| e.into_inner());
        let lookup = |id: ObjectId| table.get(&id).cloned();
        let outcome_refused = |f: Box<pe_seams::world_api::Refusal>| Outcome {
            diagnostics: Vec::new(),
            notes: Vec::new(),
            dry_run: opts.mode == Mode::DryRun,
            status: pe_seams::world_api::Status::Refused,
            repaired_at: None,
            is_settled: false,
            change: None,
            frame: None,
            settled_frame: snap.final_frame().0,
            created: Default::default(),
            changed: vec![],
            count: 0,
            refusal: Some(*f),
            diff: None,
            resent_as: None,
            held: None,
            removal: None,
            activation: None,
            scripts: Default::default(),
            partial: None,
            corrected: false,
            left: None,
        };
        for (i, op) in tx.ops.iter().enumerate() {
            use pe_seams::world_api::Op;
            let select = match op {
                Op::Set { target, .. }
                | Op::Add { target, .. }
                | Op::Remove { target, .. }
                | Op::Reparent { target, .. }
                | Op::Duplicate { target, .. }
                | Op::Delete { target } => target.select.as_ref(),
                _ => None,
            };
            if let Some((_, now)) = self.old_name(select, [].iter()) {
                let mut f = refusal_of(RefusalCode::Invalid, now, None);
                f.op = Some(i as u32);
                return Ok(outcome_refused(Box::new(f)));
            }
        }
        let r = resolve_tx(&view, &tx, &lookup);
        let deletes = r.iter().flat_map(|r| &r.deletes);
        let seen = deletes.filter_map(|(id, _)| Some(((*id).into(), table.children(id)?))).collect();
        drop(table);
        let mut r = match r {
            Ok(r) => r,
            Err(f) => return Ok(outcome_refused(f)),
        };
        self.known_children(c, &mut r.deletes, &seen);
        // A `code` op is compiled once, here, before any entry exists (api.md 7); what can be refused without a build
        // is refused first.
        match crate::edit::precheck_scripts(&r, &snap, c.member.into()) {
            Ok(()) => {}
            Err(Unmapped::Refused(f)) => return Ok(outcome_refused(f)),
            Err(Unmapped::Failed(err)) => return Err(err),
        }
        // A removal is told apart by the version its caller read, and says what goes with the script, as it stood here.
        let mut removal = None;
        if let Some(crate::resolve::ROp::RemoveScript { script, if_version }) = r.ops.first() {
            let inputs = self.src.order_inputs();
            let told = crate::removal::report(&snap, script, c.member.into(), &inputs, self.builds.as_ref());
            // One that isn't there is refused as not found below, whatever was left out.
            if opts.mode == Mode::Live && if_version.is_none() && snap.has_script(script) {
                let mut f = refusal_of(
                    RefusalCode::Invalid,
                    "Name the version of the script you read in if_version: a removal takes all its data.",
                    Some("A dry run of the same change answers with it, and with everything the removal takes."),
                );
                f.op = Some(0);
                return Ok(outcome_refused(Box::new(f)));
            }
            removal = told.map(Box::new);
        }
        let mut notes = Vec::new();
        let built = match r.ops.iter().position(|o| matches!(o, crate::resolve::ROp::Code { .. })) {
            None => None,
            Some(i) => {
                if opts.mode == Mode::Live {
                    self.no_join_in_flight()?;
                }
                let crate::resolve::ROp::Code { source, script, .. } = &r.ops[i] else { unreachable!() };
                let op = r.op_of.get(i).copied().unwrap_or(i as u32);
                match self.build_for_commit(source, op)? {
                    Ok(b) => {
                        // The commit warns when one write can hide another's (logic.md 3.5), live or dry.
                        let replaces = match script {
                            crate::resolve::Script::Existing(a) => Some(*a),
                            crate::resolve::Script::New(_) => None,
                        };
                        let inputs = self.src.order_inputs();
                        notes.extend(crate::builds::local_note(&b));
                        // A local script has no place in the shared order (7.5).
                        if let Some(p) = self.builds.as_ref().filter(|_| !b.local) {
                            let order = p.order_notes(&b, replaces, &inputs, &snap);
                            if refuses(&order) {
                                let why =
                                    "The script built, but the world can't run it as it is, so nothing was submitted.";
                                return Ok(outcome_refused(Box::new(refused_script(why, op, order))));
                            }
                            notes.extend(order);
                        }
                        Some(b)
                    }
                    Err(f) => return Ok(outcome_refused(f)),
                }
            }
        };
        let block = match r.ops.iter().position(|o| matches!(o, crate::resolve::ROp::Shader { .. })) {
            None => None,
            // It doesn't wait for a player who joins: they build nothing of it.
            Some(i) => match self.read_shader(&r.ops[i], r.op_of.get(i).copied().unwrap_or(i as u32), &snap)? {
                Ok(b) => Some(b),
                Err(f) => return Ok(outcome_refused(f)),
            },
        };
        let made = crate::edit::FromSource { built: built.as_ref(), block: block.as_deref() };
        let e = match to_world_built(&r, actor(c), &snap, (self.src.head_of(c.member), Some(c.member)), made) {
            Ok(e) => e,
            Err(Unmapped::Refused(f)) => return Ok(outcome_refused(f)),
            Err(Unmapped::Failed(err)) => return Err(err),
        };
        let mut e = e;
        let said = std::mem::take(&mut e.notes);
        let mut o = self.submit(c, &snap, &r, e, opts)?;
        if let (Some(b), Some(s), Mode::Live) = (&block, &self.shaders, opts.mode)
            && o.status != Status::Refused
        {
            s.committed(b);
        }
        // A change that won't happen has no effect on the order to report, and makes no script local.
        if o.status != Status::Refused {
            o.partial = r.partial;
            o.diagnostics = notes;
            o.notes.splice(0..0, said);
            self.saw_moved(c, &o);
        }
        if let Some(told) = removal
            && (o.status != Status::Refused || o.refusal.as_ref().is_some_and(|f| f.code == RefusalCode::Protected))
        {
            o.removal = Some(told);
        }
        Ok(o)
    }

    /// The caller's own removal of a script, or its commit of a shader's or a local script's new version, moved the versions
    /// of the objects that had its data: the caller's table takes them (api.md 4.2), so its next op on one it had read isn't
    /// refused for it. Only for those whose version it had seen just before the change: with an older one, it would overwrite
    /// somebody else's change it never saw. They aren't in `changed`, which names what the caller's ops name.
    fn saw_moved(&self, c: &Caller, o: &Outcome) {
        let Some(change) = o.change else { return };
        let Some(step) = self.log.get(change).and_then(|f| f.step) else { return };
        let was = crate::watch::moved(&step.outcome);
        if was.is_empty() {
            return;
        }
        let now = self.src.latest();
        let table = self.table(c.connection);
        let mut table = table.lock().unwrap_or_else(|e| e.into_inner());
        for (id, was) in was {
            if table.get(&(*id).into()) == Some(&crate::world::version_text(was))
                && let Some(i) = now.info(*id).filter(|i| i.version.entry == step.entry)
            {
                table.saw((*id).into(), crate::world::version_text(&i.version), now.frame().0);
            }
        }
    }

    /// Says in `o` that the player has left the place of the change, and how it ended there if that was told ([`crate::left`]).
    /// Whether they have.
    fn place_left(&self, o: &mut Outcome) -> bool {
        let Some(told) = o.change.and_then(|c| self.log.left(c)) else { return false };
        let brief = |k: MemberKey| {
            let member = MemberId::from(k);
            pe_seams::world_api::MemberBrief { member, name: self.src.member_name(member).unwrap_or_default() }
        };
        crate::left::put_in(o, told.map(|(end, by)| (end, by.map(brief))));
        true
    }

    /// Puts into `deletes` which children the caller knows of: those it saw when it read the object (`seen`), and what its own
    /// changes since have put there and taken out ([`crate::children`]).
    fn known_children(
        &self,
        c: &Caller,
        deletes: &mut [(ObjectId, u128)],
        seen: &HashMap<pe_core::ObjectId, crate::children::Seen>,
    ) {
        if seen.is_empty() {
            return;
        }
        // What was published a moment ago.
        self.log.place(&self.src.latest(), &|e| self.src.edit(e));
        let since = self.log.marks_since(&c.principal, &seen.iter().map(|(id, (_, at))| (*id, *at)).collect());
        for (id, mark) in deletes {
            let id = (*id).into();
            if let Some((saw, _)) = seen.get(&id) {
                *mark = saw.wrapping_add(since.get(&id).copied().unwrap_or(0));
            }
        }
    }

    /// The rest of `apply` (and `revert`) once the change is pe-world's payload: the dry run, then for a live change
    /// the blobs, the queue, the receipt and the change log (api.md 9.2 steps 3-6).
    fn submit(
        &self,
        c: &Caller,
        snap: &Arc<WorldSnapshot>,
        r: &Resolved,
        e: WorldEdit,
        opts: &ApplyOpts,
    ) -> Result<Outcome, ApiError> {
        // A live change can't go ahead yet; a dry run still answers.
        // - A `confirm` token (C11) would hold each change for its owner's approval; that isn't built (coordinator, past M1), so it fails closed rather than apply without the approval it promises.
        // - Spec 5.1: a joiner watches first and acts once caught up.
        // An agent doesn't move the user it acts for unless that user switched it on locally (api.md 10.6): refused
        // in a dry run too, since the change itself is what isn't allowed. The setting is read only on a hit.
        if c.producer.kind == ProducerKind::Agent
            && let Some(i) = {
                let head = self.src.head_of(c.member).map(pe_core::ObjectId::from);
                moves_user(&e.tx.ops, |o| is_user(snap, o, head, c.member.into()))
            }
            && !self.src.session().agents_move_user
        {
            let mut f = refusal_of(
                RefusalCode::NotPermitted,
                "This change would move or delete the user you act for (their head, hands, avatar root or what \
                 holds it), and their \"let agents move me\" setting (agents_move_user) is off.",
                Some(
                    "Leave their avatar where it is, or ask them to switch on \"let agents move me\" in their own \
                     settings.",
                ),
            );
            f.op = e.op_of.get(i).copied();
            return Ok(Outcome { dry_run: opts.mode == Mode::DryRun, ..refused_outcome(snap, f) });
        }
        // Not everybody has every object there, so the world takes a script and what is done to objects only apart (world-model.md 7.9).
        if snap.has_ranges() && e.tx.mixes_scripts_and_objects() {
            let f = refusal_of(
                RefusalCode::Invalid,
                "In a domain where players only have what is near them, a script and the objects it goes on can't be changed \
                 in one step.",
                Some("Send the script by itself first, then attach it to the objects in a second change."),
            );
            return Ok(Outcome { dry_run: opts.mode == Mode::DryRun, ..refused_outcome(snap, f) });
        }
        if let Some((i, o, field, d)) = sets_driven(snap, &self.src.order_inputs(), &e.tx.ops) {
            let script = crate::resolve::asset_text(&d.asset);
            let mut f = refusal_of(
                RefusalCode::NotPermitted,
                &format!(
                    "{field} is driven by the link `{}` of script {script}, so a value set by hand would be put back at \
                     once.",
                    d.link
                ),
                Some("Change what the link reads, or take the script off the object."),
            );
            f.op = e.op_of.get(i).copied();
            f.field = Some(field);
            f.object = crate::outcome::brief(snap, o);
            f.details = Some(serde_json::json!({ "script": script, "link": d.link }));
            return Ok(Outcome { dry_run: opts.mode == Mode::DryRun, ..refused_outcome(snap, f) });
        }
        let blocked = if opts.mode == Mode::DryRun {
            None
        } else if c.confirm {
            Some((
                RefusalCode::NotPermitted,
                "Confirmation isn't available yet; ask the owner to issue a token without it.",
                None,
            ))
        } else if !self.caught_up_by(Instant::now() + CATCH_UP_WAIT.min(timeout(opts))) {
            Some((
                RefusalCode::NotReady,
                "This machine is still catching up with the world; it can change it once caught up.",
                Some("Wait for watch's caught_up session event (or session's caught_up), then apply again."),
            ))
        } else {
            None
        };
        if let Some((code, message, next)) = blocked {
            return Ok(refused_outcome(snap, refusal_of(code, message, next)));
        }
        // A script commit, an `apply`'s or a revert's, waits out a join (app.md 4).
        if opts.mode == Mode::Live && e.tx.ops.iter().any(|o| matches!(o, pe_world::edit::Op::CommitScript { .. })) {
            self.no_join_in_flight()?;
        }
        let draft = self.src.draft_for(c.member);
        let mut checked = dry_run(snap, r, &e, &draft);
        if let Some(f) = checked.refusal.as_mut() {
            self.with_winner(f);
        }
        if opts.mode == Mode::DryRun {
            return Ok(checked);
        }
        // Live. Refused against the base: answered now, never queued.
        if checked.status == Status::Refused {
            return Ok(Outcome { dry_run: false, ..checked });
        }
        self.src.put_blobs(&e.blobs);
        let owner = Owner {
            principal: c.principal.as_str().into(),
            op_of: e.op_of.clone().into(),
            refs: r.refs.iter().map(|(k, v)| (k.clone(), *v)).collect(),
        };
        // Kept for the re-send backstop (api.md 9.4): shared, with its slots read from the schema now.
        let kept = Kept {
            tx: Arc::new(e.tx.clone()),
            slots: Arc::new(crate::resend::slots(&e.tx, snap.schema(), |x, most| snap.copied_with(x, most))),
            line: draft.line,
            author: draft.author,
            first: Instant::now(),
        };
        let ticket = self
            .queue
            .submit_kept(Submission { tx: e.tx.clone(), base: snap.frame().0 }, owner, kept)
            .map_err(|f| rate_limited(f.retry_after))?;
        // The dry run's created ids and versions were provisional, a committed script's or shader's too; the real ones come
        // with the change record.
        let queued = Outcome {
            dry_run: false,
            status: Status::Queued,
            created: Default::default(),
            scripts: Default::default(),
            ..checked
        };
        if opts.wait == Wait::None {
            return Ok(queued);
        }
        let deadline = Instant::now() + timeout(opts);
        Ok(match self.queue.receipt(ticket, deadline) {
            Some(Receipt::Submitted { change, frame, .. }) => {
                let queued = Outcome { change: Some(change), frame: Some(frame), ..queued };
                let Some(fate) = self.log.wait(change, opts.wait, deadline) else { return Ok(queued) };
                let mut o = Outcome {
                    status: fate.status,
                    // As watch reports it: a final change is final, as a final refusal is.
                    is_settled: fate.is_final || fate.status == Status::Settled,
                    frame: fate.frame.or(Some(frame)),
                    // As of the answer, not of the read it was checked against: a final change's is past its frame.
                    settled_frame: self.src.latest().final_frame().0.max(queued.settled_frame),
                    ..queued
                };
                crate::watch::backstop(&mut o, fate.resent_as, fate.note);
                if self.place_left(&mut o) && o.refusal.is_some() {
                    return Ok(o);
                }
                match &fate.outcome {
                    None => {}
                    Some(pe_seams::Outcome::Applied { created, .. }) => {
                        // pe-world creates in new-index order (a copy's block depth-first, as resolve numbered it).
                        // A revert reserves no new indices; its Undeletes may still report restored ids.
                        if !r.refs.is_empty() && created.len() != r.new_count as usize {
                            return Err(ApiError::new(
                                ErrorCode::Internal,
                                format!(
                                    "The world created {} objects where {} were expected.",
                                    created.len(),
                                    r.new_count
                                ),
                            ));
                        }
                        // What it created and changed is read from the first snapshot holding its step. The change log
                        // can hear of the step a moment before pe-app publishes that snapshot, so wait for it briefly,
                        // never past the deadline.
                        let now =
                            self.published(fate.frame.map(holding_step), deadline.min(Instant::now() + PUBLISH_WAIT));
                        let then = fate.frame.and_then(|f| self.src.at(holding_step(f)));
                        for (name, k) in &r.refs {
                            if let Some(id) = created.get(*k as usize)
                                && let Some(info) = now.info(*id).or_else(|| then.as_ref().and_then(|s| s.info(*id)))
                            {
                                let v = crate::world::version_text(&info.version);
                                o.created.insert(
                                    name.clone(),
                                    pe_seams::world_api::IdVersion { id: (*id).into(), version: v },
                                );
                            }
                        }
                        // Every existing object it changed, with the version it left: those whose version is this
                        // entry's, read now or, if a later change has moved one on, at the change's own frame.
                        if let Some(entry) = fate.step.as_ref().map(|s| s.entry) {
                            for id in changed_candidates(&e.tx.ops, created, snap) {
                                let left = [Some(&now), then.as_ref()]
                                    .into_iter()
                                    .flatten()
                                    .filter_map(|s| s.info(id))
                                    .find(|i| i.version.entry == entry);
                                if let Some(info) = left {
                                    o.changed.push(pe_seams::world_api::IdVersion {
                                        id: id.into(),
                                        version: crate::world::version_text(&info.version),
                                    });
                                }
                            }
                        }
                        // The caller's own change updates its table (api.md 4.2), so its next op on the same object
                        // isn't refused for it. Seen at the snapshot it was read from, so a later query at an older
                        // one (the frame before its step included) can't put the version before it back.
                        let at = o.frame.map(holding_step).unwrap_or(o.settled_frame);
                        let table = self.table(c.connection);
                        let mut table = table.lock().unwrap_or_else(|e| e.into_inner());
                        for iv in o.created.values().chain(&o.changed) {
                            table.saw(iv.id, iv.version.clone(), at);
                        }
                        // Before the step there was nothing under what it made. What it put there itself counts as its own.
                        if let Some(step) = fate.frame {
                            for id in o.created.values().map(|iv| iv.id) {
                                table.saw_children(id, (0, pe_core::Frame(step)));
                            }
                        }
                        drop(table);
                        // The script or shader it committed: the asset whose pending commit (or row, once active, or
                        // idle entry, a shader's) is this entry's, so a re-sent entry's derived id is found as well
                        // (api.md 7, 9.4).
                        let commit = e.tx.ops.iter().find_map(|o| o.commits()).map(|(script, ..)| script);
                        if let (Some(script), Some(entry)) = (commit, fate.step.as_ref().map(|s| s.entry)) {
                            let found = [Some(&now), then.as_ref()].into_iter().flatten().find_map(|s| {
                                let p = s.pending().iter().map(|(a, p)| (a, p.version));
                                let m = s.modules().iter().map(|(a, m)| (a, m.version));
                                let i = s.idle_scripts().iter().map(|(a, i)| (a, i.version));
                                p.chain(m).chain(i).find(|(_, v)| v.entry == entry).map(|(a, v)| (*a, v))
                            });
                            if let Some((a, v)) = found {
                                o.scripts.insert(
                                    crate::outcome::script_key(r, &script),
                                    pe_seams::world_api::ScriptVersion {
                                        id: crate::resolve::asset_text(&a),
                                        version: crate::world::version_text(&v),
                                    },
                                );
                            }
                        }
                    }
                    Some(pe_seams::Outcome::Refused { op, reason }) => {
                        o.count = 0;
                        // A re-sent change's refusal names the re-sent entry's ops (the later-word rule may have
                        // dropped some), mapped back to the API's through its owner.
                        let carrier = fate
                            .resent_as
                            .and(fate.step.as_ref())
                            .and_then(|s| self.src.edit(s.entry))
                            .zip(fate.owner.as_ref());
                        o.refusal = Some(match carrier {
                            Some((tx, owner)) => {
                                let tx = pe_world::edit::Transaction::clone(&tx);
                                let e = WorldEdit {
                                    tx,
                                    blobs: vec![],
                                    op_of: owner.op_of.to_vec(),
                                    undo: false,
                                    replaced: vec![],
                                    notes: vec![],
                                };
                                map_refusal(snap, &e, *op, reason)
                            }
                            None => map_refusal(snap, &e, *op, reason),
                        });
                        if let Some(f) = o.refusal.as_mut() {
                            self.with_winner(f);
                        }
                    }
                    Some(pe_seams::Outcome::Unknown { repaired_at }) => {
                        o.status = Status::Unknown;
                        o.repaired_at = Some(repaired_at.frame.0);
                    }
                    Some(pe_seams::Outcome::Dropped { .. }) => {
                        o.count = 0;
                        o.status = Status::Dropped;
                    }
                    // Not known here yet: it is once what the change is about has loaded.
                    Some(pe_seams::Outcome::NotHere { .. }) => {
                        o.count = 0;
                        o.status = Status::Unknown;
                    }
                }
                o
            }
            // Agreement's reasons (engine-architect): not this member's next entry is pe-app's bug; a
            // malformed entry is an encoding bug, invalid; too late means this machine is far behind, retryable.
            // A script commit the simulation thread held back while a player joins (app.md 4): nothing was sent.
            Some(Receipt::Unavailable(why)) => return Err(ApiError::new(ErrorCode::Unavailable, why)),
            Some(Receipt::Refused(SubmitError::NotNext)) => {
                return Err(ApiError::new(ErrorCode::Internal, "The change wasn't this machine's next entry."));
            }
            Some(Receipt::Refused(why)) => {
                let (code, message, next) = match why {
                    SubmitError::TooLate => (
                        RefusalCode::NotReady,
                        "This machine is too far behind to submit; try again when it has caught up.".to_string(),
                        Some("Wait for session_info's caught_up, then apply again.".to_string()),
                    ),
                    // S3 v1.7 (@api-eng's mapping, api.md 9.4): this machine's frame clock stepped back; retryable.
                    SubmitError::BelowOwnStamp => (
                        RefusalCode::NotReady,
                        "This machine's clock is catching up; try again.".to_string(),
                        Some("Apply again in a moment.".to_string()),
                    ),
                    // (Stamp-ahead item) Stamped further ahead of this machine's clock than the session takes at
                    // once; retryable at a lower stamp (@neon-reviewer's Low 5).
                    SubmitError::StampAhead => (
                        RefusalCode::NotReady,
                        "This change was stamped too far ahead of this machine's clock; try again.".to_string(),
                        Some("Apply again in a moment.".to_string()),
                    ),
                    // S3 v1.18: this machine signed its rate's worth for the frame; retryable a frame or so on.
                    SubmitError::OverRate => (
                        RefusalCode::NotReady,
                        "This machine is sending changes faster than the session's rate; try again.".to_string(),
                        Some("Apply again in a moment.".to_string()),
                    ),
                    // S3 v1.7: this member has left the session; nothing more is accepted from it.
                    SubmitError::AfterLeave => (
                        RefusalCode::Invalid,
                        "This member has left the session; it can't make changes any more.".to_string(),
                        None,
                    ),
                    other => {
                        (RefusalCode::Invalid, format!("The change couldn't be encoded as an entry ({other:?})."), None)
                    }
                };
                Outcome {
                    status: Status::Refused,
                    refusal: Some(Refusal {
                        code,
                        message,
                        op: None,
                        object: None,
                        field: None,
                        read: None,
                        now: None,
                        winner: None,
                        next,
                        details: None,
                    }),
                    ..queued
                }
            }
            // Still waiting for the simulation thread: queued, with no id yet; watch reports it.
            None => queued,
        })
    }

    /// `history` (api.md 5.5): the changes stepped here, newest first, filtered and paged.
    pub fn history(
        &self,
        c: &Caller,
        q: &pe_seams::world_api::HistoryQuery,
    ) -> Result<pe_seams::world_api::History, ApiError> {
        use crate::history::{LIMIT_DEFAULT, LIMIT_MAX, cursor_of, key, parse_cursor, summary};
        if !c.scopes.contains(&Scope::Read) {
            return Err(forbidden("read the world"));
        }
        let after = q.cursor.as_ref().map(parse_cursor).transpose()?;
        let limit = q.limit.unwrap_or(LIMIT_DEFAULT).clamp(1, LIMIT_MAX) as usize;
        let latest = self.src.latest();
        let until = Instant::now() + PUBLISH_WAIT;
        let select: Option<HashSet<ObjectId>> = match &q.select {
            None => None,
            Some(s) => {
                let view = WorldView::of(latest.clone(), self.src.head_of(c.member), c.member);
                let b = Budget::new(EXAMINE_MAX);
                let ids = select_named(&view, s, q.include_disabled, &b);
                if b.over() {
                    return Err(ApiError::arg("where", "This selector examines too many objects; narrow it."));
                }
                Some(ids)
            }
        };
        let mut fates = self.log.stepped();
        fates.sort_by_key(|f| std::cmp::Reverse(key(f.step.as_ref().expect("stepped"))));
        let mut entries = vec![];
        let mut more = None;
        for f in fates {
            let step = f.step.as_ref().expect("stepped");
            if after.is_some_and(|a| key(step) >= a) {
                continue;
            }
            let frame = step.frame.0;
            if q.from_frame.is_some_and(|x| frame < x) || q.to_frame.is_some_and(|x| frame > x) {
                continue;
            }
            if q.member.is_some_and(|m| MemberId::from(step.author) != m) {
                continue;
            }
            if q.mine && !f.owner.as_ref().is_some_and(|o| *o.principal == *c.principal) {
                continue;
            }
            let tx = self.src.edit(step.entry);
            let producer = tx.as_deref().map(|t| crate::watch::producer(&t.actor));
            if let Some(k) = q.producer
                && producer.as_ref().is_none_or(|p| p.kind != k)
            {
                continue;
            }
            if let Some(sel) = &select
                && !crate::watch::touched_ids(tx.as_deref(), &step.outcome).iter().any(|i| sel.contains(i))
            {
                continue;
            }
            if entries.len() == limit {
                more = Some(());
                break;
            }
            // The first snapshot holding the step; the newest may not be published yet (as in watch).
            let snap =
                self.src.at(holding_step(frame)).unwrap_or_else(|| self.published(Some(holding_step(frame)), until));
            entries.push((
                step.clone(),
                pe_seams::world_api::HistoryEntry {
                    change: f.change,
                    by: pe_seams::world_api::MemberBrief {
                        member: step.author.into(),
                        name: self.src.member_name(step.author.into()).unwrap_or_default(),
                    },
                    producer: producer.unwrap_or(pe_seams::world_api::Producer {
                        kind: ProducerKind::Hand,
                        harness: None,
                        principal: None,
                        requested_by: None,
                    }),
                    label: tx.as_deref().and_then(|t| t.label.clone()),
                    frame,
                    is_settled: f.is_final || f.status == Status::Settled,
                    status: f.status,
                    repaired_at: match &step.outcome {
                        pe_seams::Outcome::Unknown { repaired_at } => Some(repaired_at.frame.0),
                        _ => None,
                    },
                    summary: summary(tx.as_deref(), &step.outcome, &snap),
                    activation: self.log.activation_of(f.change).map(|a| self.note(&a)),
                },
            ));
        }
        let more = more.and_then(|_| entries.last().map(|(s, _)| cursor_of(s)));
        // Of a part of the world it knows what happened there while it was here.
        let partial = Part::of(&latest, Some(c.member.into()))
            .and_then(|p| crate::reach::partial(&p, crate::reach::Is::Elsewhere));
        Ok(pe_seams::world_api::History { entries: entries.into_iter().map(|(_, e)| e).collect(), more, partial })
    }

    /// `revert` (api.md 5.5): the inverse pe-world recorded for `change`, applied as a new change of this caller's,
    /// labelled "Revert: <label>", with its preconditions on the versions the change left (`if_version: "any"`
    /// drops them). A dry run previews it.
    pub fn revert(&self, c: &Caller, change: TxId, opts: &ApplyOpts) -> Result<Outcome, ApiError> {
        if !c.scopes.contains(&Scope::Edit) {
            return Err(forbidden("change the world"));
        }
        let fate = self
            .log
            .get(change)
            .ok_or_else(|| ApiError::arg("change", "This change isn't in this session's history on this machine."))?;
        let inverse = match (fate.status, fate.outcome.as_ref()) {
            (Status::Dropped, _) => {
                return Err(ApiError::arg("change", "This change was dropped; nothing of it remains to revert."));
            }
            (_, Some(pe_seams::Outcome::Applied { inverse: Some(b), .. })) => b.clone(),
            (_, Some(pe_seams::Outcome::Applied { inverse: None, .. })) => {
                return Err(ApiError::arg("change", "This change isn't an edit, so it can't be reverted."));
            }
            _ => return Err(ApiError::arg("change", "This change didn't apply, so there is nothing to revert.")),
        };
        let mut tx = pe_world::edit::Transaction::decode(&inverse)
            .ok_or_else(|| ApiError::new(ErrorCode::Internal, "The change's recorded inverse couldn't be read."))?;
        self.take_rate(c)?;
        let was = fate.step.as_ref().and_then(|s| self.src.edit(s.entry)).and_then(|t| t.label.clone());
        let mut label = match was {
            Some(l) => format!("Revert: {l}"),
            None => "Revert".to_string(),
        };
        if label.len() > pe_world::edit::MAX_LABEL {
            let mut cut = pe_world::edit::MAX_LABEL;
            while !label.is_char_boundary(cut) {
                cut -= 1;
            }
            label.truncate(cut);
        }
        tx.label = Some(label.clone());
        tx.actor = actor(c);
        if opts.if_version.as_ref().is_some_and(|v| v.0 == "any") {
            tx.preconditions.clear();
        }
        let n = tx.ops.len() as u32;
        let r = Resolved {
            label,
            ops: vec![],
            preconditions: vec![],
            deletes: vec![],
            refs: Default::default(),
            script_refs: Default::default(),
            new_count: 0,
            count: u64::from(n),
            op_of: vec![],
            partial: None,
        };
        let e = WorldEdit { tx, blobs: vec![], op_of: (0..n).collect(), undo: true, replaced: vec![], notes: vec![] };
        self.submit(c, &self.src.latest(), &r, e, opts)
    }

    /// `schema` (api.md 5.6), from the newest snapshot's registry.
    pub fn schema(
        &self,
        c: &Caller,
        q: &pe_seams::world_api::SchemaQuery,
    ) -> Result<pe_seams::world_api::Schema, ApiError> {
        if !c.scopes.contains(&Scope::Read) {
            return Err(forbidden("read the world"));
        }
        if q.type_name.as_deref() == Some(crate::schema::SHADER_TEXT) {
            return Ok(crate::schema::shader_text(&self.src.latest(), self.shader_guide()));
        }
        crate::schema::schema(&self.src.latest(), q)
    }

    /// How a shader is written, where one can be read.
    fn shader_guide(&self) -> Option<String> {
        self.shaders.as_ref()?.guide()
    }

    /// `watch` (api.md 5.4): the change stream after `cursor`, described for this caller, waiting up to `wait` (at
    /// most 30 s) on the caller's thread for something to report. `motion` and `settled_only` are not built yet and
    /// are refused as invalid rather than ignored [I].
    pub fn watch(&self, c: &Caller, f: &Filter, cursor: Option<&Cursor>, wait: Duration) -> Result<Changes, ApiError> {
        if !c.scopes.contains(&Scope::Read) {
            return Err(forbidden("read the world"));
        }
        if let Some((arg, now)) = self.old_name(f.select.as_ref(), f.fields.iter()) {
            return Err(ApiError::arg(arg, now));
        }
        if f.motion.is_some() {
            return Err(ApiError::arg("motion", "Sampled motion isn't available yet; query the poses instead."));
        }
        if f.settled_only {
            return Err(ApiError::arg(
                "settled_only",
                "settled_only isn't available yet; `mine` reports when a change is settled.",
            ));
        }
        let limit = f.limit.unwrap_or(WATCH_LIMIT).clamp(1, WATCH_LIMIT_MAX) as usize;
        let wait = wait.min(WATCH_WAIT_MAX);
        let me = self.src.head_of(c.member);
        let select: Option<HashSet<ObjectId>> = match &f.select {
            None => None,
            Some(s) => {
                let view = WorldView::of(self.src.latest(), me, c.member);
                let b = Budget::new(EXAMINE_MAX);
                let ids = select_named(&view, s, f.include_disabled, &b);
                if b.over() {
                    return Err(ApiError::arg("where", "This selector examines too many objects; narrow it."));
                }
                Some(ids)
            }
        };
        // The few objects the caller follows by id, whether they are here or not.
        let followed: HashSet<ObjectId> = match &f.select {
            Some(pe_seams::world_api::Selector::Id(r)) => ObjectId::parse(&r.0).into_iter().collect(),
            Some(pe_seams::world_api::Selector::Ids(rs)) if rs.len() <= FOLLOWED_MAX => {
                rs.iter().filter_map(|r| ObjectId::parse(&r.0)).collect()
            }
            _ => HashSet::new(),
        };
        if !followed.is_empty() {
            let ids = followed.iter().map(|i| pe_core::ObjectId::from(*i));
            self.log.looked.note(&self.src.latest(), ids.clone());
            self.log.follow(ids, cursor.is_some(), &self.src.latest(), c.member.into());
        }
        let changes_on = f.changes != Some(false);
        let session_on = f.session != Some(false);
        let is_mine = |o: Option<&Owner>, t: TxId| o.is_some_and(|o| *o.principal == *c.principal) || f.of.contains(&t);
        // A step's versions and names, from the first snapshot holding it. The change log can hear of the newest step
        // before pe-app publishes that snapshot, so wait for it briefly, once per call, as apply does: the snapshot
        // before the step would show a reparented object's version from before it, and enter it in the table.
        let until = Instant::now() + PUBLISH_WAIT;
        let snap_at = |frame: Option<Frame>| {
            frame
                .and_then(|fr| self.src.at(holding_step(fr)))
                .unwrap_or_else(|| self.published(frame.map(holding_step), until))
        };
        let name = |m: MemberId| self.src.member_name(m).unwrap_or_default();
        let describe = |item: &Arc<FeedItem>| -> Option<Vec<Said>> {
            let mut out = vec![];
            match item.as_ref() {
                FeedItem::Submitted { change, frame, owner } => {
                    if is_mine(owner.as_ref(), *change) {
                        let snap = self.src.latest();
                        let o = mine(*change, (Status::Queued, false), None, Some(*frame), owner.as_ref(), None, &snap);
                        out.push(Said::Mine(Box::new(o)));
                    }
                }
                FeedItem::Stepped { step, undid, status, is_final, owner } => {
                    let change = TxId::from(step.entry);
                    let own = is_mine(owner.as_ref(), change);
                    let applied = matches!(step.outcome, pe_seams::Outcome::Applied { .. });
                    if !(own || changes_on && (applied || undid.is_some())) {
                        return None;
                    }
                    let snap = snap_at(Some(step.frame.0));
                    let tx = self.src.edit(step.entry);
                    if changes_on {
                        // A retraction says what it undid: the earlier step that applied (@chunks-reviewer's M2).
                        let shown = undid.as_ref().unwrap_or(step);
                        let d = Describe {
                            filter: f,
                            select: select.as_ref(),
                            snap: snap.clone(),
                            me,
                            who: Some(c.member),
                        };
                        if let Some(ch) = d.change(shown, undid.is_some(), tx.as_deref(), name(step.author.into())) {
                            out.push(Said::Change(Box::new(ch)));
                        }
                    }
                    if own {
                        out.push(Said::Mine(Box::new(mine(
                            change,
                            (*status, *is_final),
                            Some(step),
                            None,
                            owner.as_ref(),
                            tx,
                            &snap,
                        ))));
                    }
                }
                FeedItem::Settled { change, status, is_final, step, owner, resent_as, note } => {
                    let own = is_mine(owner.as_ref(), *change);
                    let undone = *status == Status::Dropped
                        && step.as_ref().is_some_and(|s| matches!(s.outcome, pe_seams::Outcome::Applied { .. }));
                    if !(own || changes_on && undone) {
                        return None;
                    }
                    let snap = snap_at(step.as_ref().map(|s| s.frame.0));
                    let tx = step.as_ref().and_then(|s| self.src.edit(s.entry));
                    if changes_on
                        && undone
                        && let Some(s) = step
                    {
                        let d = Describe {
                            filter: f,
                            select: select.as_ref(),
                            snap: snap.clone(),
                            me,
                            who: Some(c.member),
                        };
                        if let Some(ch) = d.change(s, true, tx.as_deref(), name(s.author.into())) {
                            out.push(Said::Change(Box::new(ch)));
                        }
                    }
                    if own {
                        let mut o = mine(*change, (*status, *is_final), step.as_ref(), None, owner.as_ref(), tx, &snap);
                        crate::watch::backstop(&mut o, *resent_as, *note);
                        out.push(Said::Mine(Box::new(o)));
                    }
                }
                FeedItem::Final { frame } => {
                    if session_on {
                        out.push(Said::Session(SessionEvent::Settled { frame: *frame }));
                    }
                }
                FeedItem::Session(e) => {
                    if session_on {
                        out.push(Said::Session(e.clone()));
                    }
                }
                FeedItem::Activation { change, owner, activation, corrected } => {
                    // The second report of a code change (api.md 5.3.2): final, with its version's fate.
                    if is_mine(owner.as_ref(), *change) {
                        let snap = self.src.latest();
                        let frame = self.log.get(*change).and_then(|f| f.frame);
                        let mut o = mine(*change, (Status::Settled, true), None, frame, owner.as_ref(), None, &snap);
                        o.activation = Some(self.note(activation));
                        o.corrected = *corrected;
                        out.push(Said::Mine(Box::new(o)));
                    }
                }
                FeedItem::Left { change, owner, told } => {
                    // That somebody is asked is old news once they have answered.
                    let answered = || self.log.left(*change).is_some_and(|t| t.is_some());
                    if is_mine(owner.as_ref(), *change)
                        && (*told || !answered())
                        && let Some(fate) = self.log.get(*change)
                    {
                        let snap = self.src.latest();
                        let tx = fate.step.as_ref().and_then(|s| self.src.edit(s.entry));
                        let (now, step) = ((fate.status, fate.is_final), fate.step.as_ref());
                        let mut o = mine(*change, now, step, fate.frame, fate.owner.as_ref(), tx, &snap);
                        crate::watch::backstop(&mut o, fate.resent_as, fate.note);
                        self.place_left(&mut o);
                        out.push(Said::Mine(Box::new(o)));
                    }
                }
                FeedItem::Range { came, went } => {
                    let named = |ids: &[pe_core::ObjectId]| {
                        let named = ids.iter().map(|i| ObjectId::from(*i)).filter(|i| followed.contains(i));
                        named.collect::<Vec<_>>()
                    };
                    let (came, went) = (named(came), named(went));
                    if !(came.is_empty() && went.is_empty()) {
                        out.push(Said::Range(came, went));
                    }
                }
                FeedItem::HeldDiscarded { handle, counts } => {
                    let theirs = counts.iter().find(|(p, _)| **p == *c.principal);
                    if let (true, Some((_, count))) = (session_on, theirs) {
                        out.push(Said::Session(SessionEvent::HeldDiscarded { handle: handle.clone(), count: *count }));
                    }
                }
            }
            (!out.is_empty()).then_some(out)
        };
        let read = self.log.feed().read(cursor, describe, limit, wait).map_err(|e| match e {
            StreamError::Invalid => ApiError::arg("cursor", "Not a cursor of this session's change stream; call watch without one for a fresh cursor."),
            StreamError::Expired { fresh } => {
                let mut e = ApiError::new(
                    ErrorCode::CursorExpired,
                    "The changes after this cursor are no longer kept; query the world again, then watch from the fresh cursor.",
                );
                e.field = Some("cursor".into());
                e.details = Some(serde_json::json!({ "cursor": fresh.0 }));
                e
            }
        })?;
        let mut out = Changes {
            cursor: read.cursor,
            changes: vec![],
            mine: vec![],
            session: vec![],
            came: vec![],
            went: vec![],
            motion: vec![],
            more: read.more,
        };
        for said in read.items.into_iter().flatten() {
            match said {
                Said::Change(ch) => out.changes.push(*ch),
                Said::Mine(o) => out.mine.push(*o),
                Said::Session(s) => out.session.push(s),
                // Each is told where it is now: the last word counts.
                Said::Range(came, went) => {
                    out.came.retain(|i| !went.contains(i));
                    out.went.retain(|i| !came.contains(i));
                    out.came.extend(came);
                    out.went.extend(went);
                }
            }
        }
        // Every version a watch result carries enters the connection's table (spec 5.4, 4.2).
        let table = self.table(c.connection);
        let mut table = table.lock().unwrap_or_else(|e| e.into_inner());
        for ch in out.changes.iter().filter(|ch| !ch.retracted) {
            for iv in ch.created.iter().chain(&ch.reparented).filter(|iv| !iv.version.0.is_empty()) {
                table.saw(iv.id, iv.version.clone(), holding_step(ch.frame));
            }
        }
        for o in &out.mine {
            for iv in o.created.values().chain(&o.changed).filter(|iv| !iv.version.0.is_empty()) {
                table.saw(iv.id, iv.version.clone(), o.frame.map(holding_step).unwrap_or(o.settled_frame));
            }
        }
        Ok(out)
    }
}

/// Role names from pe-world's permission bits (world-model.md 5.4; M1 stores bits, not names, @world-model): an admin, a guest (may edit), or a watcher.
pub fn role_of(perms: u32) -> (&'static str, Vec<String>) {
    if perms & pe_world::perm::ADMIN != 0 {
        ("admin", vec!["edit".into(), "admin".into()])
    } else if perms & pe_world::perm::EDITOR != 0 {
        ("guest", vec!["edit".into()])
    } else {
        ("watcher", vec![])
    }
}

impl<S: WorldSource + 'static> Api<S> {
    /// A stale refusal's winner (api.md 5.3.2: the winner's change, member, producer and value), from the change log
    /// and the winning entry, once this machine has stepped it; the refusal is left as it was otherwise.
    fn with_winner(&self, f: &mut Refusal) {
        let Some(change) =
            f.details.as_ref().and_then(|d| d.get("winner_change")).and_then(|v| v.as_str()).and_then(TxId::parse)
        else {
            return;
        };
        let Some(step) = self.log.get(change).and_then(|fate| fate.step) else { return };
        // Without the winning entry its producer is unknown here: no winner rather than a guess.
        let Some(tx) = self.src.edit(step.entry) else { return };
        // The field's value, only while the object's newest version is still the winner's: then it is the value the
        // winner wrote, not a later change's or a prediction's.
        let latest = self.src.latest();
        let value = match (&f.object, f.field.as_deref().and_then(|k| k.split_once('.'))) {
            (Some(o), Some((comp, field)))
                if latest.info(o.id.into()).is_some_and(|i| i.version.entry == step.entry) =>
            {
                WorldView::new(latest, None)
                    .fields(o.id, comp, &pe_seams::world_api::ObjRef("parent".into()))
                    .and_then(|mut m| m.remove(field))
            }
            _ => None,
        };
        f.winner = Some(pe_seams::world_api::Winner {
            change,
            frame: step.frame.0,
            by: pe_seams::world_api::MemberBrief {
                member: step.author.into(),
                name: self.src.member_name(step.author.into()).unwrap_or_default(),
            },
            producer: crate::watch::producer(&tx.actor),
            label: tx.label.clone(),
            value,
        });
    }

    /// `session` (api.md 5.1): pe-app's facts, and the world state (frame, members and their roles, scale) from the
    /// newest snapshot. Every member of the world is listed, each marked whether it is here, and then anyone here
    /// whose admission hasn't stepped yet, as a watcher (@chunks-reviewer's Low on 930cd094); `kept` is whether an
    /// admin is here.
    pub fn session(&self, c: &Caller) -> pe_seams::world_api::SessionInfo {
        use pe_seams::world_api::{Limits, Me, MemberInfo, PairInfo, SessionInfo, SyncInfo, WorldBrief};
        let facts = self.src.session();
        let snap = self.src.latest();
        let role = |m: MemberId| role_of(snap.perms(m.into()).unwrap_or(0));
        let name = |m: MemberId| self.src.member_name(m).unwrap_or_default();
        let quiet = |m: MemberId| facts.not_responding.iter().find(|(k, _)| *k == m).map(|(_, s)| *s);
        // The caller's pair with `m` (S6 v1.18): none for the caller itself, or while nothing is compared.
        let sync = |m: MemberId| {
            (facts.pairs.iter())
                .find(|p| {
                    let (a, b) = (MemberId::from(p.a), MemberId::from(p.b));
                    m != c.member && ((a, b) == (c.member, m) || (a, b) == (m, c.member))
                })
                .and_then(|p| SyncInfo::of(p.state))
        };
        let mut members: Vec<MemberInfo> = snap
            .members()
            .map(|(k, p)| {
                let m: MemberId = k.into();
                MemberInfo {
                    member: m,
                    name: name(m),
                    role: role_of(p).0.into(),
                    here: facts.here.contains(&m),
                    not_responding_s: quiet(m),
                    sync: sync(m),
                }
            })
            .collect();
        for m in &facts.here {
            if snap.perms((*m).into()).is_none() {
                let not_responding_s = quiet(*m);
                members.push(MemberInfo {
                    member: *m,
                    name: name(*m),
                    role: role_of(0).0.into(),
                    here: true,
                    not_responding_s,
                    sync: sync(*m),
                });
            }
        }
        let kept = members.iter().any(|m| m.here && m.role == "admin");
        let scale = self
            .src
            .head_of(c.member)
            .and_then(|h| snap.world_transform(h.into()))
            .map_or(1.0, |t| f64::from(t.scale[0]));
        let (r, may) = role(c.member);
        let scopes: Vec<Scope> = c.scopes.iter().copied().collect();
        SessionInfo {
            world: WorldBrief { line: facts.line.into(), name: facts.world_name },
            me: Me {
                member: c.member,
                name: name(c.member),
                principal: c.principal.clone(),
                producer: c.producer.clone(),
                role: r.into(),
                may,
                scopes,
                scale,
            },
            members,
            frame: snap.frame().0,
            settled_frame: snap.final_frame().0,
            tick_hz: facts.tick_hz,
            link: facts.link,
            caught_up: facts.caught_up,
            health: crate::changes::session_health(self.log.health()),
            kept,
            limits: Limits {
                tx_per_s: self.rate.per_s as u32,
                tx_burst: self.rate.burst as u32,
                ops_per_tx: crate::resolve::OPS_MAX as u32,
                objects_per_tx: crate::resolve::NEW_MAX,
                payload_bytes_per_tx: pe_world::edit::MAX_ROW_BYTES as u32,
                query_limit_max: crate::query::LIMIT_MAX,
                watch_wait_ms_max: WATCH_WAIT_MAX.as_millis() as u32,
                capture_size_max: [1920, 1080],
            },
            held: self.log.held_for(&c.principal),
            scripts_not_running: facts
                .scripts_not_running
                .iter()
                .map(|n| pe_seams::world_api::ScriptNotRunning {
                    script: crate::resolve::asset_text(&n.script),
                    object: n.object.map(Into::into),
                    since_frame: n.since.0,
                    why: n.why.clone(),
                })
                .collect(),
            // Admins see every pair (M2 F2, the coordinator's C1); others only their own, on `members`.
            pairs: if r == "admin" {
                (facts.pairs.iter())
                    .filter_map(|p| SyncInfo::of(p.state).map(|s| PairInfo { a: p.a.into(), b: p.b.into(), sync: s }))
                    .collect()
            } else {
                Vec::new()
            },
            surroundings: Part::of(&snap, Some(c.member.into())).map(|p| crate::reach::surroundings(&p)),
            parts: None,
        }
    }

    /// `held` (api.md 9.4): applies or discards the caller's own changes in a held batch. Applied changes go to the
    /// queue again in order, through the backstop's preparation, with a fresh bound; each answers as `apply` with
    /// `wait: "local"` would, under its original id.
    /// An activation record as the API says it (api.md 7): objects capped, failures by member name and reason name.
    fn note(&self, a: &pe_seams::Activation) -> pe_seams::world_api::ActivationNote {
        use pe_seams::world_api::{ActivationNote, BuildFailedBy, MemberBrief, VoidWhy};
        use pe_seams::{ActivationOutcome, VoidedWhy};
        const REKEYED_SHOWN: usize = 64;
        match &a.outcome {
            ActivationOutcome::Activated { rekeyed } => ActivationNote::Activated {
                frame: a.frame.0,
                rekeyed: rekeyed.iter().take(REKEYED_SHOWN).map(|o| (*o).into()).collect(),
                more: rekeyed.len().saturating_sub(REKEYED_SHOWN) as u32,
            },
            ActivationOutcome::Voided { why, objects, more, failed } => ActivationNote::Voided {
                frame: a.frame.0,
                why: match why {
                    VoidedWhy::Unattested => VoidWhy::Unattested,
                    VoidedWhy::RekeyBlockedAtActivation => VoidWhy::RekeyBlocked,
                    VoidedWhy::RekeyTooLarge => VoidWhy::RekeyTooLarge,
                    VoidedWhy::AuthorRevokedAtActivation => VoidWhy::AuthorRevoked,
                    VoidedWhy::QuorumUnreachable => VoidWhy::QuorumUnreachable,
                    VoidedWhy::Removed => VoidWhy::ScriptRemoved,
                },
                failed: failed
                    .iter()
                    .map(|(k, r)| BuildFailedBy {
                        member: MemberBrief {
                            member: (*k).into(),
                            name: self.src.member_name((*k).into()).unwrap_or_default(),
                        },
                        reason: r.name().to_string(),
                    })
                    .collect(),
                // Already capped by pe-world (REKEY_BLOCKED_NAMED, 16, with `more`): no second cap here.
                blocked: objects.iter().map(|o| (*o).into()).collect(),
                more: *more,
            },
        }
    }

    /// The machine's build service, which pe-app starts before it creates the ports (api.md 7.1).
    pub fn with_builds(mut self, b: Arc<dyn Builds>) -> Self {
        self.builds = Some(b);
        self
    }

    /// The machine's reader of shaders (api.md 7.2).
    pub fn with_shaders(mut self, s: Arc<dyn Shaders>) -> Self {
        self.shaders = Some(s);
        self
    }

    /// The machine's renderer, for `view_capture` (api.md 8).
    pub fn with_captures(mut self, c: Arc<dyn crate::capture::Captures>) -> Self {
        self.captures = Some(c);
        self
    }

    /// `view_capture` (api.md 8): the request read in the newest snapshot, drawn by the machine's renderer, one at
    /// a time per principal.
    pub fn capture(
        &self,
        c: &Caller,
        r: &pe_seams::world_api::CaptureRequest,
        deadline: Instant,
    ) -> Result<pe_seams::world_api::Capture, ApiError> {
        if !c.scopes.contains(&Scope::Read) {
            return Err(forbidden("look at the world"));
        }
        let Some(captures) = &self.captures else {
            return Err(ApiError::new(ErrorCode::CaptureUnavailable, "This machine has no renderer for captures."));
        };
        let view = WorldView::of(self.src.latest(), self.src.head_of(c.member), c.member);
        let order = crate::capture::order(&view, c.member, r)?;
        if !self.capturing.lock().expect("captures").insert(c.principal.clone()) {
            return Err(ApiError::new(ErrorCode::RateLimited, "One capture at a time; wait for the one in flight."));
        }
        // Removes the caller from the in-flight set however the capture ends, a panic in the port included, so one
        // failure can't leave the agent rate-limited until restart.
        struct InFlight<'a>(&'a Mutex<HashSet<String>>, &'a str);
        impl Drop for InFlight<'_> {
            fn drop(&mut self) {
                self.0.lock().unwrap_or_else(|p| p.into_inner()).remove(self.1);
            }
        }
        let in_flight = InFlight(&self.capturing, &c.principal);
        let visible = order.visible;
        let shot = captures.capture(order, deadline);
        drop(in_flight);
        match shot {
            Ok(s) => Ok(crate::capture::answer(&view, s, visible)),
            Err(e) => Err(crate::capture::refusal(e, &view)),
        }
    }

    /// A live script commit's check while a player joins (app.md 4; [`SessionFacts::joining`]): `unavailable` before
    /// anything is built or submitted. `code_check` and dry runs change nothing, so they still answer.
    fn no_join_in_flight(&self) -> Result<(), ApiError> {
        if self.src.session().joining {
            return Err(ApiError::new(ErrorCode::Unavailable, JOINING));
        }
        Ok(())
    }

    /// A `shader` op's text read (api.md 7): what is wrong with it refuses the op as `compile`, and nothing is submitted.
    fn read_shader(
        &self,
        op: &crate::resolve::ROp,
        at: u32,
        snap: &WorldSnapshot,
    ) -> Result<Result<Vec<u8>, Box<pe_seams::world_api::Refusal>>, ApiError> {
        let crate::resolve::ROp::Shader { script, name, source, .. } = op else { unreachable!() };
        let old = match script {
            crate::resolve::Script::Existing(a) => crate::edit::shader_name(snap, a),
            crate::resolve::Script::New(_) => None,
        };
        let see = "world_schema with type Material.shader says what a shader's text is made of.";
        let see = self.shader_guide().map(|_| see);
        if source.trim().is_empty() {
            let mut f = refusal_of(RefusalCode::Invalid, "Give the shader's `source`, its WGSL.", see);
            f.op = Some(at);
            return Ok(Err(Box::new(f)));
        }
        let Some(name) = name.clone().or(old) else {
            let mut f = refusal_of(RefusalCode::Invalid, "Give the shader a name: its inputs are set by it.", None);
            f.op = Some(at);
            return Ok(Err(Box::new(f)));
        };
        let unavailable = |why: String| ApiError::new(ErrorCode::Unavailable, why);
        let s = self.shaders.as_ref().ok_or_else(|| unavailable(crate::edit::NO_SHADERS.into()))?;
        match s.read(&name, source) {
            Ok(block) => Ok(Ok(block)),
            Err(ShaderRefused::Unavailable(why)) => Err(unavailable(why)),
            Err(ShaderRefused::Text { line, column, what }) => {
                let why = "The shader can't be used as it is, so nothing was submitted.";
                let next = "Fix what the diagnostics say, then apply again. A dry run reads it the same way.";
                let next = see.map_or(next.to_string(), |see| format!("{next} {see}"));
                let mut f = refusal_of(RefusalCode::Compile, why, Some(&next));
                let d = [crate::shaders::diagnostic(line, column, what)];
                (f.op, f.details) = (Some(at), Some(serde_json::json!({ "diagnostics": d })));
                Ok(Err(Box::new(f)))
            }
        }
    }

    /// The author's build of a `code` op's source (api.md 7): a failure or a margin refuses the op as `compile`
    /// with its diagnostics, and nothing is submitted; no service, or a wait past the deadline, fails the call.
    fn build_for_commit(
        &self,
        source: &str,
        op: u32,
    ) -> Result<Result<crate::builds::Built, Box<pe_seams::world_api::Refusal>>, ApiError> {
        let Some(b) = &self.builds else {
            return Err(ApiError::new(
                ErrorCode::Unavailable,
                "This machine has no build service, so it can't commit scripts.",
            ));
        };
        let archive =
            archive_of(source).map_err(|e| ApiError::arg("source", format!("The source can't be packed: {e}.")))?;
        let compile = |d| Box::new(refused_script("The script didn't build, so nothing was submitted.", op, d));
        match b.build(&archive, Instant::now() + CODE_CHECK_WAIT) {
            Ok(built) => Ok(Ok(built)),
            Err(BuildRefused::Failed(d)) => Ok(Err(compile(d))),
            Err(BuildRefused::Margin { which, measured }) => Ok(Err(compile(vec![margin_diagnostic(which, measured)]))),
            Err(BuildRefused::Timeout) => Err(ApiError::new(
                ErrorCode::Timeout,
                "The build waited too long behind other builds; try again (a build that started finishes and is kept).",
            )),
            Err(BuildRefused::Unavailable(why)) => {
                Err(ApiError::new(ErrorCode::Unavailable, format!("The build service can't build now: {why}.")))
            }
        }
    }

    /// `code_check` (api.md 7, 7.1): builds and validates one script's source as its author's machine would for a
    /// commit, through the build port, and changes nothing. It takes a token from the caller's bucket, as a build
    /// is the costliest call [I].
    pub fn code_check(&self, c: &Caller, r: &CodeCheck, deadline: Instant) -> Result<Diagnostics, ApiError> {
        if !c.scopes.contains(&Scope::Edit) {
            return Err(forbidden("check code"));
        }
        let Some(b) = &self.builds else {
            return Err(ApiError::new(
                ErrorCode::Unavailable,
                "This machine has no build service, so code can't be checked here.",
            ));
        };
        let archive =
            archive_of(&r.source).map_err(|e| ApiError::arg("source", format!("The source can't be packed: {e}.")))?;
        let replaces = match &r.target {
            None => None,
            Some(t) => Some(
                crate::resolve::script_id(0, t)
                    .map_err(|_| ApiError::arg("target", format!("{t} isn't a script id (`a:` and 64 hex digits).")))?,
            ),
        };
        self.take_rate(c)?;
        match b.build(&archive, deadline) {
            Ok(built) => {
                let mut d = diagnostics_of(&built);
                if !built.local {
                    let notes = b.order_notes(&built, replaces, &self.src.order_inputs(), &self.src.latest());
                    d.ok &= !refuses(&notes);
                    d.diagnostics.extend(notes);
                }
                Ok(d)
            }
            Err(BuildRefused::Failed(d)) => Ok(refusal_diagnostics(d)),
            Err(BuildRefused::Margin { which, measured }) => {
                Ok(refusal_diagnostics(vec![margin_diagnostic(which, measured)]))
            }
            Err(BuildRefused::Timeout) => Err(ApiError::new(
                ErrorCode::Timeout,
                "The build waited too long behind other builds; try again (a build that started finishes and is kept).",
            )),
            Err(BuildRefused::Unavailable(why)) => {
                Err(ApiError::new(ErrorCode::Unavailable, format!("The build service can't build now: {why}.")))
            }
        }
    }

    pub fn held(&self, c: &Caller, handle: &str, action: HeldAction) -> Result<Vec<Outcome>, ApiError> {
        if !c.scopes.contains(&Scope::Edit) {
            return Err(forbidden("change the world"));
        }
        let apply = action == HeldAction::Apply;
        let Some(changes) = self.log.held(&c.principal, handle, apply) else {
            return Err(ApiError::arg("handle", format!("No held batch {handle} with changes of yours.")));
        };
        if !apply {
            return Ok(vec![]);
        }
        let deadline = Instant::now() + Duration::from_millis(2_000);
        let snap = self.src.latest();
        Ok(changes
            .into_iter()
            .map(|t| {
                let f = self.log.wait(t, Wait::Local, deadline);
                let (status, is_final) = f.as_ref().map_or((Status::Queued, false), |f| (f.status, f.is_final));
                let step = f.as_ref().and_then(|f| f.step.clone());
                let tx = step.as_ref().and_then(|s| self.src.edit(s.entry));
                let owner = f.as_ref().and_then(|f| f.owner.clone());
                let frame = f.as_ref().and_then(|f| f.frame);
                let mut o = mine(t, (status, is_final), step.as_ref(), frame, owner.as_ref(), tx, &snap);
                if let Some(f) = &f {
                    crate::watch::backstop(&mut o, f.resent_as, f.note);
                }
                o
            })
            .collect())
    }
}

/// The API as S6's trait, which pe-mcp and pe-app serve (`Arc<dyn WorldApi>`). `capture` and `code_check` answer
/// that they aren't available yet (view.capture with @ballpit-viz; the logic check with WS-logic).
impl<S: WorldSource + 'static> pe_seams::world_api::WorldApi for Api<S> {
    fn session(&self, c: &Caller) -> pe_seams::world_api::SessionInfo {
        let mut s = Api::session(self, c);
        s.settled_frame = self.settled(s.settled_frame);
        s
    }
    fn parts(&self, _: &Caller) -> Option<pe_seams::world_api::Parts> {
        self.src.parts()
    }
    fn schema(
        &self,
        c: &Caller,
        q: &pe_seams::world_api::SchemaQuery,
    ) -> Result<pe_seams::world_api::Schema, ApiError> {
        Api::schema(self, c, q)
    }
    fn query(&self, c: &Caller, q: &Query) -> Result<QueryResult, ApiError> {
        let mut r = Api::query(self, c, q)?;
        r.settled_frame = self.settled(r.settled_frame);
        Ok(r)
    }
    fn apply(&self, c: &Caller, tx: Transaction, opts: &ApplyOpts) -> Result<Outcome, ApiError> {
        Api::apply(self, c, tx, opts).map(|o| self.settled_outcome(o))
    }
    fn watch(&self, c: &Caller, f: &Filter, cursor: Option<&Cursor>, wait: Duration) -> Result<Changes, ApiError> {
        let mut w = Api::watch(self, c, f, cursor, wait)?;
        w.mine = w.mine.into_iter().map(|o| self.settled_outcome(o)).collect();
        for e in &mut w.session {
            if let pe_seams::world_api::SessionEvent::Settled { frame } = e {
                *frame = self.settled(*frame);
            }
        }
        Ok(w)
    }
    fn history(
        &self,
        c: &Caller,
        q: &pe_seams::world_api::HistoryQuery,
    ) -> Result<pe_seams::world_api::History, ApiError> {
        Api::history(self, c, q)
    }
    fn revert(&self, c: &Caller, change: TxId, opts: &ApplyOpts) -> Result<Outcome, ApiError> {
        Api::revert(self, c, change, opts).map(|o| self.settled_outcome(o))
    }
    fn capture(
        &self,
        c: &Caller,
        r: &pe_seams::world_api::CaptureRequest,
        deadline: Instant,
    ) -> Result<pe_seams::world_api::Capture, ApiError> {
        Api::capture(self, c, r, deadline)
    }
    fn code_check(&self, c: &Caller, r: &CodeCheck) -> Result<Diagnostics, ApiError> {
        Api::code_check(self, c, r, Instant::now() + CODE_CHECK_WAIT)
    }
    fn held(&self, c: &Caller, handle: &str, action: HeldAction) -> Result<Vec<Outcome>, ApiError> {
        Ok(Api::held(self, c, handle, action)?.into_iter().map(|o| self.settled_outcome(o)).collect())
    }
}

/// One thing `watch` says about a stream item.
enum Said {
    Change(Box<pe_seams::world_api::ChangeItem>),
    Mine(Box<Outcome>),
    Session(SessionEvent),
    Range(Vec<ObjectId>, Vec<ObjectId>),
}

/// The frame of the first snapshot that holds frame `f`'s step. A snapshot's frame is the next frame to step:
/// pe-replica ends the step of frame F with the world at F + 1, so the snapshot labelled F is the state before F's
/// entries, and what a change stepped at F left is first seen at F + 1 (T2's stale_version, 2026-11-29, @xr-eng).
fn holding_step(f: Frame) -> Frame {
    f + 1
}

/// How long `code_check` waits for its build in the queue [I]; the build itself, once started, finishes. 30 s plus a
/// build inside the 15 s margin stays under the 60 s request timeout common MCP clients default to, and a retry is
/// cheap because a started build is kept (@design-reviewer). pe-mcp runs each call on tokio's blocking
/// pool, so a waiting check holds no other tool call.
const CODE_CHECK_WAIT: Duration = Duration::from_secs(30);

/// `watch`'s items per call: the default and the most (api.md 5.4 [I]).
const WATCH_LIMIT: u32 = 100;
const WATCH_LIMIT_MAX: u32 = 1_000;
/// The most ids a `where` names whose coming and going `watch` tells (api.md 5.4).
const FOLLOWED_MAX: usize = 16;
/// The longest `watch` long-polls (api.md 5.4).
const WATCH_WAIT_MAX: Duration = Duration::from_secs(30);

#[cfg(test)]
mod tests {
    use super::*;
    use pe_core::{ChainId, EntryRef, Frame as CoreFrame, Hash, LineId, MemberKey, Offset, Pos};
    use pe_seams::world_api::{Producer, RefusalCode, Selector, Status};
    use pe_sim::Transform;
    use pe_world::components::Name;
    use pe_world::{BlobStore, World, perm};
    use serde_json::json;
    use std::collections::BTreeSet;

    const ALICE: MemberKey = MemberKey([1; 32]);
    /// A member of the world who isn't here.
    const BOB: MemberKey = MemberKey([2; 32]);
    /// Someone here whose admission hasn't stepped yet.
    const CAROL: MemberKey = MemberKey([3; 32]);

    fn id(n: u128) -> pe_core::ObjectId {
        pe_core::ObjectId::from_u128(n)
    }

    /// One published frame: a Table and a Lamp under it; Alice may edit. A stand-in simulation thread may publish
    /// a new one.
    struct Src(Mutex<Arc<WorldSnapshot>>);

    impl Clone for Src {
        fn clone(&self) -> Self {
            Src(Mutex::new(self.snap()))
        }
    }

    impl Src {
        fn snap(&self) -> Arc<WorldSnapshot> {
            self.0.lock().unwrap().clone()
        }
        fn publish(&self, s: Arc<WorldSnapshot>) {
            *self.0.lock().unwrap() = s;
        }
    }

    impl WorldSource for Src {
        fn latest(&self) -> Arc<WorldSnapshot> {
            self.snap()
        }
        fn final_(&self) -> Arc<WorldSnapshot> {
            self.snap()
        }
        fn at(&self, frame: Frame) -> Option<Arc<WorldSnapshot>> {
            let s = self.snap();
            (frame == s.frame().0).then_some(s)
        }
        fn head_of(&self, _: MemberId) -> Option<ObjectId> {
            HEAD.with(|h| h.get()).map(|n| id(n).into())
        }
        fn draft_for(&self, member: MemberId) -> Draft {
            Draft { author: member.into(), line: LineId(Hash([7; 32])), chain: ChainId(Hash([8; 32])), seq: 1 }
        }
        fn put_blobs(&self, _: &[Vec<u8>]) {}
        fn order_inputs(&self) -> Arc<pe_seams::replica::OrderInputs> {
            ORDER.with(|o| o.borrow().clone())
        }
        fn edit(&self, entry: EntryRef) -> Option<Arc<pe_world::edit::Transaction>> {
            EDITS.with(|m| m.borrow().get(&entry).cloned().map(Arc::new))
        }
        fn member_name(&self, m: MemberId) -> Option<String> {
            (m == ALICE.into()).then(|| "Alice".to_string())
        }
        fn session(&self) -> SessionFacts {
            SessionFacts {
                world_name: "Test".into(),
                line: LineId(Hash([0; 32])),
                here: vec![ALICE.into(), CAROL.into()],
                link: pe_seams::world_api::Link::Fine,
                caught_up: !CATCHING_UP.with(|c| c.get())
                    && LAGGING.with(|c| c.replace(c.get().saturating_sub(1))) == 0,
                caught_up_once: CAUGHT_UP_ONCE.with(|c| c.get()),
                tick_hz: 60,
                agents_move_user: MOVE_OK.with(|c| c.get()),
                scripts_not_running: NOT_RUNNING.with(|c| c.borrow().clone()),
                joining: JOINING.with(|c| c.get()),
                not_responding: Vec::new(),
                pairs: PAIRS.with(|c| c.borrow().clone()),
            }
        }
    }

    thread_local! {
        /// The edit entries the test's machine holds, by entry.
        static EDITS: std::cell::RefCell<HashMap<EntryRef, pe_world::edit::Transaction>> = Default::default();
        /// Whether the test's machine is catching up.
        static CATCHING_UP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// What the test's pe-app says of having caught up before (`SessionFacts::caught_up_once`).
        static CAUGHT_UP_ONCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// How many more session reads say the test's machine is behind, as a replica a few frames behind does.
        static LAGGING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        /// The caller's head (an object number), if it has one.
        static HEAD: std::cell::Cell<Option<u128>> = const { std::cell::Cell::new(None) };
        /// The owning user's "agents may move me" setting.
        static MOVE_OK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Whether a join the test's machine admitted is in flight.
        static JOINING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// The pairs the test's machine compares by frame signatures (S6 v1.18).
        static PAIRS: std::cell::RefCell<Vec<pe_seams::PairView>> = Default::default();
        /// What the test's runner computed its order from.
        static ORDER: std::cell::RefCell<Arc<pe_seams::replica::OrderInputs>> = Default::default();
        /// The scripts the test's machine can't run.
        static NOT_RUNNING: std::cell::RefCell<Vec<NotRunning>> = Default::default();
    }

    /// (api.md 5.2) A list goes on in the world it began in, though a rollback has put another in its frame's place: with
    /// several players that happens within a few frames. Red with pages read from the source's frames: they end in
    /// `snapshot_gone`, or go on in the other world.
    #[test]
    fn a_list_is_read_to_its_end_though_its_frame_was_corrected() {
        let world = |names: &[&str]| {
            let mut w = table_and_lamp(None);
            for (n, name) in names.iter().enumerate() {
                let (at, text) = (id(50 + n as u128), w.blobs().put(name.as_bytes()));
                let v = pe_seams::Version { entry: EntryRef(Hash([50 + n as u8; 32])), op: 0 };
                w.create(at, None, ALICE, v).unwrap();
                w.insert(at, Transform::local([0.0, 1.0, 0.0])).unwrap();
                w.insert(at, Name { text }).unwrap();
            }
            w
        };
        let shown = |names: &[&str], f: u64| {
            let mut w = world(names);
            w.set_frame(CoreFrame(f));
            w.snapshot(CoreFrame(f))
        };
        let a = Api::new(
            Src(Mutex::new(shown(&["Box 0", "Box 1", "Box 2"], 4))),
            Arc::new(EditQueue::new(2, || {})),
            Arc::new(ChangeLog::new()),
        );
        let c = caller(&[Scope::Read]);
        let boxes = |cursor: Option<Cursor>| {
            let select = Some(pe_seams::world_api::Selector::NameLike("box".into()));
            a.query(&c, &Query { select, limit: Some(1), cursor, ..Default::default() })
        };
        let mut page = boxes(None).unwrap();
        let mut read = vec![page.objects[0].name.clone()];
        // The frame is corrected, then the world goes on.
        for (names, f) in [(&["Box 0", "Crate"][..], 4), (&["Box 0"][..], 9)] {
            a.src.publish(shown(names, f));
            page = boxes(page.more).expect("the list goes on");
            assert_eq!(page.frame, 4, "and says which frame it is of");
            read.push(page.objects[0].name.clone());
        }
        assert_eq!((read.join(", "), page.more), ("Box 0, Box 1, Box 2".to_string(), None));

        // One more list than a connection may read at once: the one it asked for longest ago is given up.
        a.src.publish(shown(&["Box 0", "Box 1", "Box 2"], 12));
        let lists: Vec<_> = (0..=crate::pages::LISTS).map(|_| boxes(None).unwrap().more).collect();
        let gone = boxes(lists[0].clone()).unwrap_err();
        assert_eq!((gone.code, gone.field.as_deref()), (ErrorCode::SnapshotGone, Some("cursor")));
        assert_eq!(boxes(lists[1].clone()).unwrap().objects[0].name, "Box 1");
        // Nobody goes on with another connection's list, nor takes it away by trying.
        let other = Caller { connection: ConnectionId(c.connection.0 + 1), ..c.clone() };
        let theirs = Query { cursor: lists[2].clone(), ..Default::default() };
        assert_eq!(a.query(&other, &theirs).unwrap_err().code, ErrorCode::SnapshotGone);
        assert_eq!(boxes(lists[2].clone()).unwrap().objects[0].name, "Box 1");
    }

    #[test]
    fn an_agent_does_not_move_its_user_unless_the_user_allows_it() {
        // The Lamp is the caller's head and the Hand its hand; the Table, their avatar root, holds them and a Cup.
        let a = api_with(|w| {
            for (n, name) in [(30u128, "Hand"), (40, "Cup")] {
                let text = w.blobs().put(name.as_bytes());
                let v = pe_seams::Version { entry: EntryRef(Hash([n as u8; 32])), op: 0 };
                w.create(id(n), Some(id(10)), ALICE, v).unwrap();
                w.insert(id(n), Transform::local([0.0, 1.0, 0.0])).unwrap();
                w.insert(id(n), Name { text }).unwrap();
            }
            w.insert(id(30), pe_world::components::Hand { owner: ALICE, ..Default::default() }).unwrap();
        });
        let c = caller(&[Scope::Read, Scope::Edit]);
        HEAD.with(|h| h.set(Some(20)));
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let code = |c: &Caller, ops: serde_json::Value, opts: &ApplyOpts| {
            let o = a.apply(c, tx(ops), opts).unwrap();
            (o.status, o.refusal.map(|f| (f.code, f.op)))
        };
        let refused = |op: u32| (Status::Refused, Some((RefusalCode::NotPermitted, Some(op))));
        let at = json!({"relative_to": "world_origin", "offset": [5.0, 0.0, 0.0]});
        let move_table = json!([
            {"op": "create", "parent": "/Table", "name": "Cup"},
            {"op": "set", "id": "/Table", "field": "Transform.position", "value": at}
        ]);
        assert_eq!(code(&c, move_table.clone(), &dry), refused(1));
        assert_eq!(code(&c, move_table.clone(), &ApplyOpts::default()), refused(1));
        assert!(a.queue.is_empty());
        let turn_head =
            json!([{"op": "set", "id": "/Table/Lamp", "field": "Transform.rotation_deg", "value": [0, 90, 0]}]);
        assert_eq!(code(&c, turn_head, &dry), refused(0));
        assert_eq!(code(&c, json!([{"op": "reparent", "id": "/Table/Lamp", "parent": "/Table"}]), &dry), refused(0));
        // The hand, a Body that physics would move, and deleting the avatar root or the head.
        let move_hand =
            json!([{"op": "set", "id": "/Table/Hand", "field": "Transform.position", "value": {"offset": [0, 2, 0]}}]);
        assert_eq!(code(&c, move_hand, &dry), refused(0));
        let body = json!([{"op": "add", "id": "/Table", "component": "Body", "fields": {"friction": 0.5}}]);
        assert_eq!(code(&c, body, &dry), refused(0));
        let solid = json!([{"op": "add", "id": "/Table", "component": "Collider"}]);
        assert_eq!(code(&c, solid, &dry), refused(0));
        let off = json!([{"op": "add", "id": "/Table", "component": "Active", "fields": {"on": false}}]);
        assert_eq!(code(&c, off, &dry), refused(0));
        let drawn = json!([{"op": "add", "id": "/Table", "component": "Renderer"}]);
        assert_eq!(code(&c, drawn, &dry).0, Status::Accepted, "how they look isn't where they are");
        assert_eq!(code(&c, json!([{"op": "delete", "id": "/Table"}]), &dry), refused(0));
        assert_eq!(code(&c, json!([{"op": "delete", "id": "/Table/Lamp"}]), &dry), refused(0));
        // A revert that would delete the head goes through the same check.
        let made = edit_entry(13, vec![]);
        let inverse = pe_world::edit::Transaction {
            inline: vec![],
            actor: pe_world::edit::Actor::Person,
            label: None,
            preconditions: vec![],
            ops: vec![pe_world::edit::Op::Delete { id: pe_world::edit::Target::Existing(id(20)) }],
            blobs: vec![],
        };
        let applied = pe_seams::Outcome::Applied {
            created: vec![id(20)],
            overwrote: vec![],
            notes: vec![],
            inverse: Some(inverse.encode().into()),
        };
        a.log.record(&[stepped(made, ALICE, 4, applied)], None);
        let o = a.revert(&c, made.into(), &dry).unwrap();
        assert_eq!(o.refusal.map(|f| f.code), Some(RefusalCode::NotPermitted));
        // Building around the user, and the avatar root's other children, are fine.
        assert_eq!(code(&c, json!([{"op": "create", "parent": "/Table", "name": "Cup"}]), &dry).0, Status::Accepted);
        let move_cup =
            json!([{"op": "set", "id": "/Table/Cup", "field": "Transform.position", "value": {"offset": [0, 2, 0]}}]);
        assert_eq!(code(&c, move_cup.clone(), &dry).0, Status::Accepted);
        assert_eq!(code(&c, json!([{"op": "delete", "id": "/Table/Cup"}]), &dry).0, Status::Accepted);
        // A person's own tools aren't an agent.
        let mut person = c.clone();
        person.producer.kind = ProducerKind::Hand;
        assert_eq!(code(&person, move_table.clone(), &dry).0, Status::Accepted);
        // The user switched it on.
        MOVE_OK.with(|m| m.set(true));
        assert_eq!(code(&c, move_table, &dry).0, Status::Accepted);
    }

    #[test]
    fn the_settled_frame_never_goes_backwards_at_the_surface() {
        // (S6 v1.19, @engine-architect's M2) The replica's settled value steps down when a new hold appears below it;
        // the trait's results never report less than they reported before.
        use pe_seams::world_api::WorldApi;
        let a = api();
        let alice = caller(&[Scope::Read]);
        let w: &dyn WorldApi = &a;
        let at = |f: u64| {
            let mut world = table_and_lamp(None);
            world.set_frame(CoreFrame(40));
            a.src.publish(world.snapshot(CoreFrame(f)));
        };
        at(30);
        assert_eq!(w.session(&alice).settled_frame, 30);
        at(20);
        assert_eq!(w.session(&alice).settled_frame, 30, "the session's settled frame fell");
        let q = w.query(&alice, &serde_json::from_value(serde_json::json!({"limit": 1})).unwrap()).unwrap();
        assert_eq!(q.settled_frame, 30, "a query's settled frame fell");
        at(35);
        assert_eq!(w.session(&alice).settled_frame, 35, "it moves on again");
    }

    #[test]
    fn session_gives_the_caller_s_pairs_on_members_and_every_pair_to_an_admin() {
        // S6 v1.18 (M2 F2; the coordinator's C1, C2): this machine's frame-signature comparisons.
        use pe_seams::world_api::{SyncInfo, SyncState, WorldApi};
        use pe_seams::{PairState, PairView};
        let a = api();
        let alice = caller(&[Scope::Read]);
        let w: &dyn WorldApi = &a;
        // Nothing compared: the fields are left out.
        let s = w.session(&alice);
        assert!(s.members.iter().all(|m| m.sync.is_none()) && s.pairs.is_empty());
        let v = serde_json::to_value(&s).unwrap();
        assert!(v.get("pairs").is_none() && v["members"][1].get("sync").is_none(), "{v}");
        let desynced = PairState::Desynced {
            since: pe_core::Frame(240),
            roots: [Hash([8; 32]), Hash([9; 32])],
            last_in_step: Some(pe_core::Frame(120)),
        };
        PAIRS.with(|p| {
            *p.borrow_mut() = vec![
                PairView { a: ALICE, b: BOB, state: desynced },
                PairView { a: BOB, b: CAROL, state: PairState::InStep { at: pe_core::Frame(240) } },
                PairView { a: ALICE, b: CAROL, state: PairState::Unknown },
            ]
        });
        let s = w.session(&alice);
        let sync = |s: &pe_seams::world_api::SessionInfo, m: MemberKey| {
            s.members.iter().find(|i| i.member == m.into()).and_then(|i| i.sync)
        };
        let out = SyncInfo { state: SyncState::Desynced, since_frame: Some(240), last_in_step_frame: Some(120) };
        assert_eq!(sync(&s, BOB), Some(out), "Alice's pair with Bob");
        assert_eq!((sync(&s, ALICE), sync(&s, CAROL)), (None, None), "none for herself, none while unknown");
        // Alice is an admin: every compared pair, the unknown one left out.
        let pairs: Vec<(MemberId, MemberId, SyncState)> = s.pairs.iter().map(|p| (p.a, p.b, p.sync.state)).collect();
        assert_eq!(
            pairs,
            vec![(ALICE.into(), BOB.into(), SyncState::Desynced), (BOB.into(), CAROL.into(), SyncState::InStep)]
        );
        assert_eq!(serde_json::to_value(&s).unwrap()["members"][1]["sync"]["state"], "desynced");
        // Bob is a guest: his own pairs on members, no list.
        let mut bob = alice.clone();
        bob.member = BOB.into();
        let s = w.session(&bob);
        assert_eq!(sync(&s, ALICE), Some(out));
        assert_eq!(sync(&s, CAROL).map(|i| i.state), Some(SyncState::InStep));
        assert!(s.pairs.is_empty(), "{:?}", s.pairs);
        PAIRS.with(|p| p.borrow_mut().clear());
    }

    #[test]
    fn session_and_the_trait_and_confirm_tokens_fail_closed() {
        use pe_seams::world_api::WorldApi;
        let a = api();
        let c = caller(&[Scope::Read, Scope::Edit]);
        let w: &dyn WorldApi = &a;
        let s = w.session(&c);
        assert_eq!((s.world.name.as_str(), s.frame, s.tick_hz, s.caught_up, s.kept), ("Test", 4, 60, true, true));
        assert_eq!((s.me.role.as_str(), s.me.name.as_str(), s.me.scale), ("admin", "Alice", 1.0));
        // Every member, each marked whether it is here, then anyone here not yet admitted, as a watcher.
        let here: Vec<(MemberId, &str, bool)> = s.members.iter().map(|m| (m.member, m.role.as_str(), m.here)).collect();
        assert_eq!(
            here,
            vec![(ALICE.into(), "admin", true), (BOB.into(), "guest", false), (CAROL.into(), "watcher", true)]
        );
        assert_eq!(s.limits.ops_per_tx, 4096);
        // A script this machine can't run is listed, never silent (S6 v1.9); none, and the field is left out.
        assert!(s.scripts_not_running.is_empty());
        assert!(serde_json::to_value(&s).unwrap().get("scripts_not_running").is_none());
        NOT_RUNNING.with(|n| {
            n.borrow_mut().push(NotRunning {
                script: [0xab; 32],
                object: Some(id(20)),
                since: pe_core::Frame(3),
                why: "it won't bind: no Light".into(),
            })
        });
        let s = w.session(&c);
        NOT_RUNNING.with(|n| n.borrow_mut().clear());
        assert_eq!(
            s.scripts_not_running,
            vec![pe_seams::world_api::ScriptNotRunning {
                script: crate::resolve::asset_text(&[0xab; 32]),
                object: Some(id(20).into()),
                since_frame: 3,
                why: "it won't bind: no Light".into()
            }]
        );
        assert!(w.query(&c, &Query::default()).is_ok());
        // A confirm token: live changes refused, dry runs answer.
        let mut held = c.clone();
        held.confirm = true;
        let t = || tx(json!([{"op": "create", "parent": "/Table", "name": "Cup"}]));
        let o = w.apply(&held, t(), &ApplyOpts::default()).unwrap();
        assert_eq!(o.refusal.map(|f| f.code), Some(RefusalCode::NotPermitted));
        assert!(a.queue.is_empty());
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        assert_eq!(w.apply(&held, t(), &dry).unwrap().status, Status::Accepted);
    }

    #[test]
    fn a_change_made_while_the_replica_is_a_moment_behind_waits_for_it_rather_than_being_refused() {
        let a = api();
        let c = caller(&[Scope::Read, Scope::Edit]);
        // A few reads behind, then caught up: what pe-app's flag does many times a second under load.
        LAGGING.with(|x| x.set(5));
        let o = a
            .apply(
                &c,
                tx(json!([{"op": "create", "parent": "/Table", "name": "Cup"}])),
                &ApplyOpts { wait: Wait::None, ..Default::default() },
            )
            .unwrap();
        assert_eq!((o.status, o.refusal.map(|f| f.code)), (Status::Queued, None));
        assert_eq!(LAGGING.with(|x| x.get()), 0);
    }

    #[test]
    fn a_machine_that_has_caught_up_before_is_never_refused_for_lagging() {
        let a = api();
        let c = caller(&[Scope::Read, Scope::Edit]);
        let none = ApplyOpts { wait: Wait::None, ..Default::default() };
        let t = || tx(json!([{"op": "create", "parent": "/Table", "name": "Cup"}]));
        assert_eq!(a.apply(&c, t(), &none).unwrap().status, Status::Queued);
        // Behind for longer than the wait, as a replica under a stress load is: the change still goes ahead.
        CATCHING_UP.with(|x| x.set(true));
        let o = a.apply(&c, t(), &none).unwrap();
        assert_eq!((o.status, o.refusal.map(|f| f.code)), (Status::Queued, None));
        // A second Api over the same machine (pe-app makes one per caller) that has never applied: pe-app's own
        // "caught up once" lets it go ahead too (@design-reviewer's Low).
        let other = api();
        let refused = other.apply(&c, t(), &none).unwrap();
        assert_eq!(refused.refusal.map(|f| f.code), Some(RefusalCode::NotReady), "pe-app hasn't said so");
        CAUGHT_UP_ONCE.with(|x| x.set(true));
        let o = other.apply(&c, t(), &none).unwrap();
        CAUGHT_UP_ONCE.with(|x| x.set(false));
        CATCHING_UP.with(|x| x.set(false));
        assert_eq!((o.status, o.refusal.map(|f| f.code)), (Status::Queued, None));
    }

    #[test]
    fn while_catching_up_a_live_change_is_not_ready_and_a_dry_run_answers() {
        let a = api();
        let c = caller(&[Scope::Read, Scope::Edit]);
        CATCHING_UP.with(|x| x.set(true));
        let t = || tx(json!([{"op": "create", "parent": "/Table", "name": "Cup"}]));
        let o = a.apply(&c, t(), &ApplyOpts::default()).unwrap();
        assert_eq!((o.status, o.refusal.map(|f| f.code)), (Status::Refused, Some(RefusalCode::NotReady)));
        assert!(a.queue.is_empty());
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        assert_eq!(a.apply(&c, t(), &dry).unwrap().status, Status::Accepted);
        // And what of the objects a caller follows by id came into its player's range or left it: the last word counts, and
        // of the others, or of many, nothing is said.
        let follow = |ids: &[u128]| {
            let ids = ids.iter().map(|n| pe_seams::world_api::ObjRef(ObjectId::from(id(*n)).to_string())).collect();
            Filter { select: Some(pe_seams::world_api::Selector::Ids(ids)), ..Default::default() }
        };
        let start = a.watch(&c, &Filter::default(), None, Duration::ZERO).unwrap().cursor;
        a.log.range(vec![id(20), id(90), id(91)], vec![]);
        a.log.range(vec![id(92)], vec![id(90), id(93)]);
        let told = |f: &Filter| {
            let w = a.watch(&c, f, Some(&start), Duration::ZERO).unwrap();
            assert!(w.changes.is_empty());
            (w.came, w.went)
        };
        let o = |n: u128| ObjectId::from(id(n));
        assert_eq!(told(&follow(&[90, 91])), (vec![o(91)], vec![o(90)]));
        assert_eq!(told(&Filter::default()), (vec![], vec![]));
        assert_eq!(told(&follow(&[90; 17])), (vec![], vec![]), "too many to follow");
        // watch carries the session news pe-app pushes.
        let start = a.watch(&c, &Filter::default(), None, Duration::ZERO).unwrap().cursor;
        a.log.session_event(SessionEvent::CaughtUp);
        CATCHING_UP.with(|x| x.set(false));
        let w = a.watch(&c, &Filter::default(), Some(&start), Duration::ZERO).unwrap();
        assert_eq!(w.session, vec![SessionEvent::CaughtUp]);
        assert_eq!(
            a.apply(&c, t(), &ApplyOpts { wait: Wait::None, ..Default::default() }).unwrap().status,
            Status::Queued
        );
    }

    /// An agent that asks for something it read or followed, and that isn't here any more, hears when it was here last and how
    /// far away. Red without the notes that a query, or the look for a watch, makes.
    #[test]
    #[ignore = "the old way: somebody may lack a part of the domain (tag regions-parts/all)"]
    fn what_was_here_is_told_with_when_and_how_far_away() {
        use crate::part::tests::{town, with_body, without};
        let mut w = town();
        with_body(&mut w);
        let publish = |a: &Api<Src>, w: &World| a.src.publish(w.snapshot(CoreFrame(4)));
        let src = Src(Mutex::new(w.snapshot(CoreFrame(4))));
        let a = Api::new(src, Arc::new(EditQueue::new(2, || {})), Arc::new(ChangeLog::new()));
        let c = caller(&[Scope::Read]);
        // The box at the edge (11), the one past it (12), and the one beside her (10).
        let last = |ids: &[u128]| {
            let ids = ids.iter().map(|n| pe_seams::world_api::ObjRef(ObjectId::from(id(*n)).to_string())).collect();
            let r = a.query(&c, &Query { select: Some(Selector::Ids(ids)), ..Default::default() }).unwrap();
            let round = |s: pe_seams::world_api::LastSeen| (s.frame, s.away_m.round());
            r.not_here.iter().map(|n| n.last_seen.map(round)).collect::<Vec<_>>()
        };
        assert_eq!(last(&[11, 12]), [None], "one is here, and the other never was");
        w.set_here(without(&[], &[0, 2]));
        w.set_frame(CoreFrame(8));
        publish(&a, &w);
        assert_eq!(last(&[10, 11, 12]), [None, Some((4, 79.0)), None], "nobody had asked for 10");
        // A watch follows 10 while it is here, and nobody reads it.
        w.set_here(without(&[], &[]));
        publish(&a, &w);
        a.log.follow([id(10)], false, &a.src.latest(), ALICE);
        a.log.look_around(&a.src.latest(), Some(ALICE), Instant::now());
        w.set_here(without(&[], &[0]));
        w.set_frame(CoreFrame(12));
        publish(&a, &w);
        assert_eq!(last(&[10]), [Some((8, 4.0))]);
    }

    fn api() -> Api<Src> {
        api_with(|_| {})
    }

    /// [`api`], with `more` run on its world before the snapshot.
    fn api_with(more: impl FnOnce(&mut World)) -> Api<Src> {
        let mut w = table_and_lamp(None);
        more(&mut w);
        w.set_frame(CoreFrame(4));
        Api::new(
            Src(Mutex::new(w.snapshot(CoreFrame(4)))),
            Arc::new(EditQueue::new(2, || {})),
            Arc::new(ChangeLog::new()),
        )
    }

    /// The test's world: a Table with a Lamp on it, each created by its own entry ([10; 32] and [20; 32]), unless
    /// `lamp` gives the Lamp's version; Alice an admin, Bob a guest.
    fn table_and_lamp(lamp: Option<pe_seams::Version>) -> World {
        let mut w = World::new(1, BlobStore::default());
        w.set_member(ALICE, perm::EDITOR | perm::ADMIN);
        w.set_member(BOB, perm::EDITOR);
        for (n, name, parent) in [(10u128, "Table", None), (20, "Lamp", Some(10))] {
            let text = w.blobs().put(name.as_bytes());
            let v = pe_seams::Version { entry: EntryRef(Hash([n as u8; 32])), op: 0 };
            let v = if n == 20 { lamp.unwrap_or(v) } else { v };
            w.create(id(n), parent.map(id), ALICE, v).unwrap();
            let t = match parent {
                None => Transform::at(Pos::ORIGIN.checked_add(Offset([1.0, 0.0, 0.0])).unwrap()),
                Some(_) => Transform::local([0.0, 1.0, 0.0]),
            };
            w.insert(id(n), t).unwrap();
            w.insert(id(n), Name { text }).unwrap();
        }
        w
    }

    /// (api.md 5.2, "What is switched off"; the user, 2026-12-24) Lists and searches leave out what is off, objects, what is
    /// under them, and components, unless `include_disabled` asks for them. What is named by its id or a plain path is
    /// there as ever. Red with the lists of before the switch: the cup, its spoon and the light are in every one.
    #[test]
    fn what_is_switched_off_is_listed_only_on_request() {
        use pe_seams::world_api::Selector as S;
        use pe_world::components::{Active, Light, ids};
        let mut w = table_and_lamp(None);
        for (n, name, parent) in [(30u128, "Cup", 10u128), (31, "Spoon", 30)] {
            let text = w.blobs().put(name.as_bytes());
            let v = pe_seams::Version { entry: EntryRef(Hash([n as u8; 32])), op: 0 };
            w.create(id(n), Some(id(parent)), ALICE, v).unwrap();
            w.insert(id(n), Transform::local([0.0, 0.5, 0.0])).unwrap();
            w.insert(id(n), Name { text }).unwrap();
        }
        w.insert(id(30), Active { on: 0, ..Active::default() }).unwrap();
        w.insert(id(20), Light::default()).unwrap();
        w.insert(id(20), Active::default().listing([ids::LIGHT]).unwrap()).unwrap();
        w.set_frame(CoreFrame(4));
        let queue = Arc::new(EditQueue::new(2, || {}));
        let a = Api::new(Src(Mutex::new(w.snapshot(CoreFrame(4)))), queue, Arc::new(ChangeLog::new()));
        let c = caller(&[Scope::Read, Scope::Edit]);
        let r = |s: &str| pe_seams::world_api::ObjRef(s.into());
        let names =
            |v: &[pe_seams::world_api::ObjectView]| v.iter().map(|o| o.name.clone()).collect::<Vec<_>>().join(" ");
        let near = pe_seams::world_api::Near { of: r("/Table"), within_m: 9.0 };
        let cup = r(&pe_seams::world_api::ObjectId::from(id(30)).to_string());
        for (select, on, all) in [
            (None, "Table", "Table"),
            (Some(S::ChildOf(r("/Table"))), "Lamp", "Lamp Cup"),
            (Some(S::Under(r("/Table"))), "Lamp", "Lamp Cup Spoon"),
            (Some(S::Path("/Table/*".into())), "Lamp", "Lamp Cup"),
            (Some(S::Ids(vec![r("/Table/**")])), "Table Lamp", "Table Lamp Cup Spoon"),
            (Some(S::Name("Cup".into())), "", "Cup"),
            (Some(S::NameLike("spoon".into())), "", "Spoon"),
            (Some(S::Has("Transform".into())), "Table Lamp", "Table Lamp Cup Spoon"),
            (Some(S::Has("Light".into())), "", "Lamp"),
            (Some(S::Near(near)), "Table Lamp", "Table Lamp Cup Spoon"),
            (Some(S::ChildOf(cup.clone())), "", "Spoon"),
            // Named directly.
            (Some(S::Id(cup.clone())), "Cup", "Cup"),
            (Some(S::Ids(vec![cup.clone(), r("/Table/Cup/Spoon")])), "Cup Spoon", "Cup Spoon"),
            (Some(S::Path("/Table/Cup/Spoon".into())), "Spoon", "Spoon"),
            (Some(S::All(vec![S::Has("Transform".into()), S::Id(cup.clone())])), "Cup", "Cup"),
        ] {
            for (include_disabled, expected) in [(false, on), (true, all)] {
                let q = Query { select: select.clone(), include_disabled, ..Default::default() };
                let found = a.query(&c, &q).unwrap().objects;
                assert_eq!(names(&found), expected, "{select:?} {include_disabled}");
                for o in &found {
                    assert_eq!(o.off, ["Cup", "Spoon"].contains(&o.name.as_str()), "{}", o.name);
                }
                let counted = a.query(&c, &Query { count_only: true, ..q }).unwrap().count;
                assert_eq!(counted, Some(found.len() as u64), "{select:?} {include_disabled}");
            }
        }
        // An object's own lists: what is under it, and its components.
        let of = |select: S, include_disabled, fields: Option<&str>| {
            let fields = fields.map(|f| vec![f.to_string()]);
            let q = Query { select: Some(select), include_disabled, fields, children: 1, ..Default::default() };
            a.query(&c, &q).unwrap().objects.remove(0)
        };
        assert_eq!(names(&of(S::Id(r("/Table")), false, None).children), "Lamp");
        assert_eq!(names(&of(S::Id(r("/Table")), true, None).children), "Lamp Cup");
        let has_light = |o: &pe_seams::world_api::ObjectView| {
            let light = "Light".to_string();
            (o.types.contains(&light), o.components.contains_key(&light), o.off_components.contains(&light))
        };
        let lamp = || S::Id(r("/Table/Lamp"));
        assert_eq!(has_light(&of(lamp(), false, None)), (false, false, true), "off_components always says so");
        assert_eq!(has_light(&of(lamp(), true, None)), (true, false, true));
        assert_eq!(has_light(&of(lamp(), false, Some("*"))), (false, false, true));
        assert_eq!(has_light(&of(lamp(), true, Some("*"))), (false, true, true));
        assert_eq!(has_light(&of(lamp(), false, Some("Light"))), (false, true, true), "named directly");
        let types = |include_disabled| {
            let q = Query { select: Some(lamp()), summary: true, include_disabled, ..Default::default() };
            a.query(&c, &q).unwrap().summary.unwrap().types.contains_key("Light")
        };
        assert_eq!((types(false), types(true)), (false, true));
        // A change: a `where` as a query's, and a direct name whatever is off.
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let renamed = |target: serde_json::Value| {
            let mut op = json!({"op": "set", "field": "Name.text", "value": "Mug"});
            op.as_object_mut().unwrap().extend(target.as_object().unwrap().clone());
            let o = a.apply(&c, tx(json!([op])), &dry).unwrap();
            assert_eq!(o.refusal, None, "{target}");
            o.count
        };
        assert_eq!(renamed(json!({"where": {"name": "Cup"}, "max": 5})), 0);
        assert_eq!(renamed(json!({"where": {"name": "Cup"}, "max": 5, "include_disabled": true})), 1);
        assert_eq!(renamed(json!({"id": cup})), 1);
        // Whoever adds the light it didn't see listed hears that it is there.
        let add = json!([{"op": "add", "id": "/Table/Lamp", "component": "Light", "fields": {"range": 3.0}}]);
        let f = a.apply(&c, tx(add), &dry).unwrap().refusal.unwrap();
        assert!(f.message.contains("already has a \"Light\" component, switched off"), "{}", f.message);
        assert_eq!(f.details.unwrap()["objects"][0]["off"], json!(true));
    }

    /// A renderer that records each order and answers a fixed shot.
    struct FakeCaptures(Mutex<Vec<crate::capture::Order>>, Mutex<Option<crate::capture::Refused>>);
    impl crate::capture::Captures for FakeCaptures {
        fn capture(
            &self,
            order: crate::capture::Order,
            _deadline: Instant,
        ) -> Result<crate::capture::Shot, crate::capture::Refused> {
            self.0.lock().unwrap().push(order);
            if let Some(r) = self.1.lock().unwrap().take() {
                return Err(r);
            }
            let at = |x: f64| Pos::ORIGIN.checked_add(Offset([x, 0.0, 0.0])).unwrap();
            Ok(crate::capture::Shot {
                png: vec![1, 2, 3],
                frame: 4,
                eye: at(3.0),
                target: at(1.0),
                fov_deg: 50.0,
                visible: vec![(id(20), [10.0, 10.0, 20.0, 20.0]), (id(10), [0.0, 0.0, 100.0, 50.0])],
            })
        }
    }

    /// `view_capture` (api.md 8): the request resolved in the snapshot (objects, positions, labels), the rules kept
    /// (scope, latest only, size), and the shot answered with the camera in world_origin terms and `visible`
    /// largest first with names.
    #[test]
    fn a_capture_is_resolved_here_and_drawn_by_the_renderer() {
        use crate::capture::{Aim, LookAt, Refused};
        use pe_seams::world_api::CaptureRequest;
        let c = caller(&[Scope::Read]);
        let req = |v: serde_json::Value| -> CaptureRequest { serde_json::from_value(v).unwrap() };
        let soon = || Instant::now() + Duration::from_secs(1);
        // No renderer: capture_unavailable.
        assert_eq!(api().capture(&c, &req(json!({})), soon()).unwrap_err().code, ErrorCode::CaptureUnavailable);
        let fake = Arc::new(FakeCaptures(Mutex::new(vec![]), Mutex::new(None)));
        let a = api().with_captures(fake.clone());
        assert_eq!(a.capture(&caller(&[]), &req(json!({})), soon()).unwrap_err().code, ErrorCode::Forbidden);
        // The default: my own view, at the default size; the answer's camera and visible list.
        let cap = a.capture(&c, &req(json!({"visible_list": true})), soon()).unwrap();
        let o = fake.0.lock().unwrap().pop().unwrap();
        assert_eq!((o.aim, o.size, o.visible), (Aim::Player, crate::capture::SIZE_DEFAULT, true));
        assert_eq!((cap.png, cap.frame, cap.visible_approx), (vec![1, 2, 3], 4, true));
        assert_eq!(cap.camera.at, json!({"relative_to": "world_origin", "offset": [3.0, 0.0, 0.0]}));
        let vis: Vec<_> = cap.visible.unwrap().into_iter().map(|v| (v.name, v.rect)).collect();
        assert_eq!(vis, [("Table".to_string(), [0, 0, 100, 50]), ("Lamp".to_string(), [10, 10, 10, 10])]);
        // An orbit by path with defaults; a placed camera relative to an object, looking at another; labels.
        a.capture(&c, &req(json!({"from": {"orbit": "/Table/Lamp"}})), soon()).unwrap();
        let o = fake.0.lock().unwrap().pop().unwrap();
        assert_eq!(o.aim, Aim::Orbit { id: id(20), yaw_deg: 30.0, pitch_deg: 20.0, distance_m: None });
        let placed = json!({"from": {"at": {"relative_to": "/Table", "offset": [0, 2, 0]}, "look_at": "/Table/Lamp"},
                            "highlight": ["/Table/Lamp"], "label": true});
        a.capture(&c, &req(placed), soon()).unwrap();
        let o = fake.0.lock().unwrap().pop().unwrap();
        let eye = Pos::ORIGIN.checked_add(Offset([1.0, 2.0, 0.0])).unwrap();
        assert_eq!(o.aim, Aim::Placed { at: eye, look_at: LookAt::Object(id(20)), fov_deg: None });
        assert_eq!((o.highlight, o.labels), (vec![id(20)], vec![(id(20), "Lamp".to_string())]));
        // Refused here, never drawn: another frame, a bad size, an object that isn't there, another player.
        let n = fake.0.lock().unwrap().len();
        for (bad, field) in [
            (json!({"at": 3}), Some("at")),
            (json!({"size": [4000, 10]}), Some("size")),
            (json!({"from": {"orbit": "/Nope"}}), Some("from.orbit")),
            (json!({"from": {"orbit": "/Table", "distance_m": 20_000.0}}), Some("from.distance_m")),
            (json!({"from": {"player": crate::resolve::asset_text(&[1; 32])}}), None),
        ] {
            let e = a.capture(&c, &req(bad.clone()), soon()).unwrap_err();
            assert_eq!(e.field.as_deref(), field, "{bad}: {e:?}");
        }
        assert_eq!(fake.0.lock().unwrap().len(), n, "nothing reached the renderer");
        // The renderer's refusals, as the API's errors.
        *fake.1.lock().unwrap() = Some(Refused::NoView);
        let e = a.capture(&c, &req(json!({})), soon()).unwrap_err();
        assert_eq!(e.code, ErrorCode::CaptureUnavailable, "{e:?}");
        assert!(e.message.contains("orbit or at"), "{}", e.message);
        *fake.1.lock().unwrap() = Some(Refused::TimedOut);
        assert_eq!(a.capture(&c, &req(json!({})), soon()).unwrap_err().code, ErrorCode::Timeout);
        // A camera outside the world's range is the agent's argument, not an internal failure.
        *fake.1.lock().unwrap() = Some(Refused::OutOfRange);
        let e = a.capture(&c, &req(json!({})), soon()).unwrap_err();
        assert_eq!((e.code, e.field.as_deref()), (ErrorCode::InvalidArgument, Some("from")), "{e:?}");
    }

    /// A renderer that panics on its first capture, then answers.
    struct PanicOnce(std::sync::atomic::AtomicBool);
    impl crate::capture::Captures for PanicOnce {
        fn capture(
            &self,
            _order: crate::capture::Order,
            _deadline: Instant,
        ) -> Result<crate::capture::Shot, crate::capture::Refused> {
            if !self.0.swap(true, std::sync::atomic::Ordering::SeqCst) {
                panic!("the port failed");
            }
            Err(crate::capture::Refused::TimedOut)
        }
    }

    /// A panic in the port doesn't leave the agent marked in flight, so its next capture isn't `rate_limited`.
    #[test]
    fn a_panicking_capture_leaves_nothing_in_flight() {
        use pe_seams::world_api::CaptureRequest;
        let c = caller(&[Scope::Read]);
        let req: CaptureRequest = serde_json::from_value(json!({})).unwrap();
        let a = api().with_captures(Arc::new(PanicOnce(std::sync::atomic::AtomicBool::new(false))));
        let soon = || Instant::now() + Duration::from_secs(1);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| a.capture(&c, &req, soon())));
        assert!(r.is_err(), "the port panicked");
        assert_eq!(a.capture(&c, &req, soon()).unwrap_err().code, ErrorCode::Timeout);
    }

    /// A build service that answers what it was given, and counts its builds.
    struct FakeBuilds(Mutex<Vec<Result<crate::builds::Built, BuildRefused>>>, std::sync::atomic::AtomicUsize);
    impl Builds for FakeBuilds {
        fn build(&self, archive: &[u8], _deadline: Instant) -> Result<crate::builds::Built, BuildRefused> {
            let files = pe_world::script::source_files(archive).expect("an archive pe-world reads");
            assert_eq!(files.iter().map(|(p, _)| *p).collect::<Vec<_>>(), vec!["src/lib.rs"]);
            self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.0.lock().unwrap().remove(0)
        }
    }

    #[test]
    fn code_check_goes_through_the_build_port() {
        use crate::builds::{Built, Margin};
        use pe_seams::world_api::DiagnosticKind;
        let check = CodeCheck { source: "pub fn f() {}".into(), target: None };
        let c = caller(&[Scope::Read, Scope::Edit]);
        // No build service: unavailable; read-only callers: forbidden.
        assert_eq!(api().code_check(&c, &check, Instant::now()).unwrap_err().code, ErrorCode::Unavailable);
        let built = Built {
            module: pe_core::Hash([3; 32]),
            toolchain: pe_core::Hash([1; 32]),
            sdk: pe_core::Hash([2; 32]),
            components: vec![pe_world::script::tag_desc(&pe_core::Hash([4; 32]))],
            modes: vec![],
            local: false,
            systems: vec!["pulse".into()],
            warnings: vec![],
            build_ms: 812,
            peak_bytes: None,
        };
        let rustc = pe_seams::world_api::Diagnostic {
            kind: DiagnosticKind::Rustc,
            severity: pe_seams::world_api::Severity::Error,
            message: "expected `;`".into(),
            file: Some("src/lib.rs".into()),
            line: Some(1),
            column: Some(9),
            code: None,
        };
        let b = Arc::new(FakeBuilds(
            Mutex::new(vec![
                Ok(built),
                Err(BuildRefused::Failed(vec![rustc.clone()])),
                Err(BuildRefused::Margin { which: Margin::Time, measured: 15_400 }),
                Err(BuildRefused::Timeout),
            ]),
            Default::default(),
        ));
        let a = api().with_builds(b.clone());
        assert_eq!(
            a.code_check(&caller(&[Scope::Read]), &check, Instant::now()).unwrap_err().code,
            ErrorCode::Forbidden
        );
        let d = a.code_check(&c, &check, Instant::now()).unwrap();
        assert!(d.ok);
        assert_eq!((d.module, d.systems, d.build_ms), (Some("03".repeat(32)), vec!["pulse".to_string()], Some(812)));
        assert!(d.components.is_empty(), "the version's tag isn't shown: {:?}", d.components);
        let d = a.code_check(&c, &check, Instant::now()).unwrap();
        assert_eq!((d.ok, d.diagnostics), (false, vec![rustc]));
        // A margin is named as such, never as a compile error.
        let d = a.code_check(&c, &check, Instant::now()).unwrap();
        assert_eq!((d.ok, d.diagnostics[0].kind), (false, DiagnosticKind::Margin));
        assert!(d.diagnostics[0].message.contains("15.4 s"), "{}", d.diagnostics[0].message);
        assert_eq!(a.code_check(&c, &check, Instant::now()).unwrap_err().code, ErrorCode::Timeout);
        assert_eq!(b.1.load(std::sync::atomic::Ordering::SeqCst), 4, "a forbidden call builds nothing");
    }

    /// [`Passes`], each build a local script's (logic.md 7.5), which has no place in the order to say anything of.
    struct PassesLocal(Passes);
    impl Builds for PassesLocal {
        fn build(&self, archive: &[u8], deadline: Instant) -> Result<crate::builds::Built, BuildRefused> {
            self.0.build(archive, deadline).map(|b| crate::builds::Built { local: true, ..b })
        }
        fn order_notes(
            &self,
            _built: &crate::builds::Built,
            _replaces: Option<[u8; 32]>,
            _inputs: &pe_seams::replica::OrderInputs,
            _snap: &WorldSnapshot,
        ) -> Vec<pe_seams::world_api::Diagnostic> {
            vec![order_line()]
        }
    }

    /// logic.md 7.1 point 5: a commit that would turn a shared script local is refused with the reason until the caller
    /// confirms it, and then what the change attaches carries the new version's tag, which is current from that commit.
    /// A new local script asks nothing.
    #[test]
    fn a_commit_that_turns_a_shared_script_local_asks_first() {
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let mut asset = [0; 32];
        let a =
            api_with(|w| asset = with_script(w, true)).with_builds(Arc::new(PassesLocal(Passes(Default::default()))));
        let id = crate::resolve::asset_text(&asset);
        let code = |id: &str, extra: serde_json::Value| {
            let mut op = json!({"op": "code", "id": id, "source": "// local"});
            op.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            tx(json!([op]))
        };
        let o = a.apply(&c, code(&id, json!({})), &dry).unwrap();
        assert!(o.diagnostics.is_empty(), "a refused change makes nothing local: {:?}", o.diagnostics);
        let f = o.refusal.expect("refused");
        assert!(f.code == RefusalCode::Invalid && f.message.contains("makes the script local"), "{f:?}");
        assert!(f.next.as_deref().is_some_and(|n| n.contains("\"confirm_local\": true")), "{f:?}");
        // The note is on the check's answer and on the change's, dry and live, for a new script too.
        let noted = |d: &[pe_seams::world_api::Diagnostic]| {
            assert_eq!(d.len(), 1, "{d:?}");
            assert_eq!(d[0].kind, pe_seams::world_api::DiagnosticKind::Local);
        };
        let check = CodeCheck { source: "// local".into(), target: None };
        noted(&a.code_check(&c, &check, Instant::now() + Duration::from_secs(5)).unwrap().diagnostics);
        let o = a.apply(&c, code("$mine", json!({})), &dry).unwrap();
        assert_eq!(o.status, Status::Accepted, "{:?}", o.refusal);
        noted(&o.diagnostics);
        let attach = || code(&id, json!({"confirm_local": true, "attach": ["/Table"]}));
        let o = a.apply(&c, attach(), &dry).unwrap();
        assert_eq!(o.status, Status::Accepted, "{:?}", o.refusal);
        assert!(o.scripts.contains_key(&id));
        noted(&o.diagnostics);
        let o = a.apply(&c, attach(), &ApplyOpts { wait: Wait::None, ..Default::default() }).unwrap();
        assert_eq!(o.status, Status::Queued, "{:?}", o.refusal);
        noted(&o.diagnostics);
        // What it attaches carries the new version's tag: the table has it once the change has applied.
        let (_, sent) = a.queue.drain(1).pop().expect("the change is queued");
        let mut sent = sent.tx;
        sent.set_activation(CoreFrame(4));
        let (o, snap) = a.src.latest().dry_run_state(CoreFrame(4), &a.src.draft_for(ALICE.into()), &sent);
        assert!(matches!(o, pe_seams::Outcome::Applied { .. }), "{o:?}");
        let tag = pe_world::script::tag_desc(&v_of_archive(&archive_of("// local").unwrap())).id();
        assert!(snap.modules()[&asset].local && snap.components_on(pe_core::ObjectId::from_u128(10)).contains(&tag));
        let s = crate::history::summary(Some(&sent), &o, &snap);
        assert!(s.contains("local script") && !s.contains("attestation"), "{s}");
    }

    /// A local version re-keys the script's rows in the commit's own entry, so a detach after it in the same change
    /// would find no old tag to remove: it is refused, and says to put the detach first.
    #[test]
    fn a_detach_after_a_local_commit_in_one_change_is_refused() {
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let mut asset = [0; 32];
        let a = api_with(|w| {
            asset = with_script(w, true);
            attach_with(w, 60, asset, 10, &[], 0.0);
        })
        .with_builds(Arc::new(PassesLocal(Passes(Default::default()))));
        let id = crate::resolve::asset_text(&asset);
        let code = json!({"op": "code", "id": id, "source": "// local", "confirm_local": true});
        let detach = json!({"op": "detach", "script": id, "from": ["/Table"]});
        let f = a.apply(&c, tx(json!([code, detach])), &dry).unwrap().refusal.expect("refused");
        assert_eq!((f.code, f.op), (RefusalCode::Invalid, Some(1)), "{f:?}");
        assert!(f.next.as_deref().is_some_and(|n| n.contains("before the `code` op")), "{f:?}");
        let o = a.apply(&c, tx(json!([detach, code])), &dry).unwrap();
        assert_eq!(o.status, Status::Accepted, "{:?}", o.refusal);
    }

    /// A build service whose every build passes, declaring only the version's tag (world-model.md 7.9).
    struct Passes(std::sync::atomic::AtomicUsize);
    impl Builds for Passes {
        fn build(&self, archive: &[u8], _deadline: Instant) -> Result<crate::builds::Built, BuildRefused> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(crate::builds::Built {
                module: Hash([3; 32]),
                toolchain: Hash([1; 32]),
                sdk: Hash([2; 32]),
                components: vec![pe_world::script::tag_desc(&v_of_archive(archive))],
                modes: vec![],
                local: false,
                systems: vec![],
                warnings: vec![],
                build_ms: 5,
                peak_bytes: None,
            })
        }
    }

    fn v_of_archive(archive: &[u8]) -> Hash {
        Hash(pe_world::BlobRef::of(archive).hash)
    }

    /// A world where Alice has committed a script with source `"// v1"`, active once Bob attests (both vote, so the
    /// quorum is 2) if `activate`; and that script's id.
    fn with_script(w: &mut World, activate: bool) -> [u8; 32] {
        use pe_world::edit::{Actor, AssetTarget, Op, Transaction as WTx};
        let archive = archive_of("// v1").unwrap();
        let v = v_of_archive(&archive);
        let commit = Op::commit_script(
            AssetTarget::New(0),
            None,
            archive.into(),
            Hash([1; 32]),
            Hash([2; 32]),
            Hash([3; 32]),
            4,
        );
        let ops = vec![Op::Register { components: vec![pe_world::script::tag_desc(&v)], modes: vec![] }, commit];
        let tx = WTx { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
        let draft =
            pe_world::Draft { author: ALICE, line: LineId(Hash([7; 32])), chain: ChainId(Hash([9; 32])), seq: 1 };
        let (o, mut after) = w.dry_run_draft_state(CoreFrame(4), &draft, &tx);
        assert!(matches!(o, pe_seams::Outcome::Applied { .. }), "{o:?}");
        let asset = pe_world::script::asset_created(draft.line, draft.author, draft.chain, draft.seq, 0);
        if activate {
            let attest = Op::AttestBuild { script: asset, version: v, module: Hash([3; 32]) };
            let tx = WTx {
                inline: vec![],
                actor: Actor::Person,
                label: None,
                preconditions: vec![],
                ops: vec![attest],
                blobs: vec![],
            };
            let bob = pe_world::Draft { author: BOB, line: draft.line, chain: ChainId(Hash([10; 32])), seq: 1 };
            let (o, attested) = after.dry_run_draft_state(CoreFrame(4), &bob, &tx);
            assert!(matches!(o, pe_seams::Outcome::Applied { .. }), "{o:?}");
            after = attested;
            let end = after.end_frame(CoreFrame(4));
            assert_eq!(end.activated.len(), 1, "{end:?}");
        }
        *w = after;
        asset
    }

    /// (S6 v1.19, @neon-reviewer) pe-world's own check on an attach whose script's commit is still pending here: the
    /// refusal sends the agent to wait for the activation (the half of @gnosarium-ux's M1 a pending commit gives).
    #[test]
    fn an_attach_before_its_script_activates_is_told_to_wait() {
        use pe_world::edit::{Actor, OWN_CHECK, Op, Row, Target, Transaction as WTx};
        let mut w = table_and_lamp(None);
        with_script(&mut w, false);
        let v = v_of_archive(&archive_of("// v1").unwrap());
        let tag = pe_world::script::tag_desc(&v).id();
        let snap = w.snapshot(CoreFrame(4));
        let set = Op::SetRow { id: Target::Existing(id(20)), row: Row { component: tag, instance: 0, bytes: vec![] } };
        let tx = WTx {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops: vec![set],
            blobs: vec![],
        };
        let e =
            crate::edit::WorldEdit { tx, blobs: vec![], op_of: vec![0], undo: false, replaced: vec![], notes: vec![] };
        let none = pe_seams::Version { entry: pe_core::EntryRef(Hash::ZERO), op: 0 };
        let stale = pe_seams::Reason::Stale { precondition: OWN_CHECK, current: none, winner: none.entry };
        let f = crate::outcome::map_refusal(&snap, &e, Some(0), &stale);
        assert!(f.message.contains("still pending. Wait for its activation"), "{}", f.message);
    }

    use pe_seams::world_api::{Schema, SchemaQuery};

    /// One world op as `who` on chain `chain`, applied to `w` (a test's setup).
    fn world_op(w: &mut World, who: MemberKey, chain: u8, ops: Vec<pe_world::edit::Op>) -> pe_world::Draft {
        use pe_world::edit::{Actor, Transaction as WTx};
        let tx = WTx { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
        let draft =
            pe_world::Draft { author: who, line: LineId(Hash([7; 32])), chain: ChainId(Hash([chain; 32])), seq: 1 };
        let (o, after) = w.dry_run_draft_state(CoreFrame(4), &draft, &tx);
        assert!(matches!(o, pe_seams::Outcome::Applied { .. }), "{o:?}");
        *w = after;
        draft
    }

    /// A script with source `source`, committed by Alice on chain `chain` and declaring `declares` (one `F32` field
    /// `speed` each) besides its tag; active once Bob attests if `activate`. Its id, and each declared component's id.
    fn script_declaring(
        w: &mut World,
        source: &str,
        chain: u8,
        declares: &[&str],
        activate: bool,
    ) -> ([u8; 32], Vec<pe_sim::ComponentId>) {
        use pe_world::edit::{AssetTarget, Op};
        let archive = archive_of(source).unwrap();
        let v = v_of_archive(&archive);
        let fields = vec![pe_sim::FieldDesc::new("speed", pe_sim::FieldKind::F32, 0, 1)];
        let mut components = vec![pe_world::script::tag_desc(&v)];
        let mut ids = vec![];
        for n in declares {
            let c = pe_world::script::script_component_id(&v, n, fields.clone()).unwrap();
            components.push(pe_sim::ComponentDesc::new(c, n, fields.clone()).unwrap());
            ids.push(c);
        }
        let commit = Op::commit_script(
            AssetTarget::New(0),
            None,
            archive.into(),
            Hash([1; 32]),
            Hash([2; 32]),
            Hash([3; 32]),
            4,
        );
        let d = world_op(w, ALICE, chain, vec![Op::Register { components, modes: vec![] }, commit]);
        let asset = pe_world::script::asset_created(d.line, d.author, d.chain, d.seq, 0);
        if activate {
            world_op(w, BOB, chain + 100, vec![Op::AttestBuild { script: asset, version: v, module: Hash([3; 32]) }]);
            assert_eq!(w.end_frame(CoreFrame(4)).activated.len(), 1);
        }
        (asset, ids)
    }

    /// logic.md 4.4: in a domain with as many scripts as it may have, a new one is refused with the reason before anything
    /// is built, and a new version of one it has is built and accepted.
    #[test]
    fn a_new_script_in_a_full_domain_is_refused_before_its_build() {
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let mut first = [0; 32];
        let mut fill = |w: &mut World| {
            (first, _) = script_declaring(w, "// 0", 0, &[], true);
            for n in 1..=255u8 {
                script_declaring(w, &format!("// {n}"), n, &[], false);
            }
        };
        let none = Arc::new(FakeBuilds(Mutex::new(vec![]), Default::default()));
        let a = api_with(&mut fill).with_builds(none.clone());
        let code = |id: &str| tx(json!([{"op": "code", "id": id, "source": "// one more"}]));
        let f = a.apply(&c, code("$mine"), &dry).unwrap().refusal.expect("refused");
        assert_eq!((f.code, f.op), (RefusalCode::TooLarge, Some(0)), "{f:?}");
        assert!(f.message.contains("already has 256 scripts, the most it can have"), "{}", f.message);
        assert_eq!(none.1.load(std::sync::atomic::Ordering::SeqCst), 0, "nothing was built for it");
        let a = api_with(&mut fill).with_builds(Arc::new(Passes(Default::default())));
        let o = a.apply(&c, code(&crate::resolve::asset_text(&first)), &dry).unwrap();
        assert_eq!(o.status, Status::Accepted, "{:?}", o.refusal);
    }

    /// Attaches `asset` (its active version's tag) to `obj`, with a row of each of `rows` (`speed` = `speed`).
    fn attach_with(w: &mut World, chain: u8, asset: [u8; 32], obj: u128, rows: &[pe_sim::ComponentId], speed: f32) {
        use pe_world::edit::{Op, Row, Target};
        let v = w.snapshot(CoreFrame(4)).modules()[&asset].v();
        let tag = pe_world::script::tag_desc(&v).id();
        let mut ops =
            vec![Op::SetRow { id: Target::Existing(id(obj)), row: Row { component: tag, instance: 0, bytes: vec![] } }];
        for c in rows {
            let row = Row { component: *c, instance: 0, bytes: speed.to_le_bytes().to_vec() };
            ops.push(Op::SetRow { id: Target::Existing(id(obj)), row });
        }
        world_op(w, ALICE, chain, ops);
    }

    /// Two active scripts that both declare `Spin` (B also a `Transform`), and a third whose first version, declaring
    /// `Glow`, waits: A on the table with a Spin row, A and B both on the lamp; and A's and B's ids.
    fn two_spins() -> (Api<Src>, [u8; 32], [u8; 32]) {
        let (mut a, mut b) = ([0; 32], [0; 32]);
        let api = api_with(|w| {
            let (sa, ca) = script_declaring(w, "// a", 30, &["Spin"], true);
            let (sb, cb) = script_declaring(w, "// b", 40, &["Spin", "Transform"], true);
            script_declaring(w, "// c", 50, &["Glow"], false);
            attach_with(w, 60, sa, 10, &ca, 2.0);
            attach_with(w, 61, sa, 20, &ca, 3.0);
            attach_with(w, 62, sb, 20, &cb[..1], 4.0);
            (a, b) = (sa, sb);
        });
        (api, a, b)
    }

    /// A build port that knows which scripts use another.
    struct Users(Vec<([u8; 32], bool)>);
    impl Builds for Users {
        fn build(&self, _: &[u8], _: Instant) -> Result<crate::builds::Built, BuildRefused> {
            Err(BuildRefused::Timeout)
        }
        fn uses(&self, _: [u8; 32], _: &pe_seams::replica::OrderInputs) -> Vec<([u8; 32], bool)> {
            self.0.clone()
        }
    }

    /// api.md 7: a dry run of a removal says what goes with the script and which version to name; a live one has to name
    /// it, and "any" never does. It is alone in its change.
    #[test]
    fn a_removal_is_told_first_and_names_the_version_it_read() {
        let (a, sa, sb) = two_spins();
        let a = a.with_builds(Arc::new(Users(vec![(sb, true)])));
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let id_of = |s: &[u8; 32]| crate::resolve::asset_text(s);
        let remove = |s: &[u8; 32], v: Option<&str>| {
            let mut op = json!({"op": "remove_script", "script": id_of(s)});
            if let Some(v) = v {
                op["if_version"] = json!(v);
            }
            tx(json!([op]))
        };
        let o = a.apply(&c, remove(&sa, None), &dry).unwrap();
        assert_eq!((o.status, o.changed.len()), (Status::Accepted, 0), "{:?}", o.refusal);
        let told = o.removal.expect("what it takes");
        let names = |l: &pe_seams::world_api::ObjectList| {
            (l.count, l.objects.iter().map(|b| b.name.clone()).collect::<Vec<_>>().join(" "))
        };
        assert_eq!(names(&told.loses_data), (2, "Table Lamp".into()));
        assert_eq!((told.loses_mark.count, told.deleted.count, told.protected.count), (0, 0, 0));
        let used = &told.used_by[0];
        assert_eq!((used.script.clone(), used.name.as_str(), used.stops), (id_of(&sb), "Spin and Transform", true));
        // The runner of this test runs nothing, so it can't tell of either of the others.
        assert_eq!(told.unknown, 2);
        let snap = a.src.latest();
        assert_eq!(told.version, crate::world::version_text(&snap.modules()[&sa].version));

        let live = ApplyOpts::default();
        let refused = |t, o: &ApplyOpts| a.apply(&c, t, o).unwrap().refusal.map(|f| (f.code, f.op));
        assert_eq!(refused(remove(&sa, None), &live), Some((RefusalCode::Invalid, Some(0))), "no version");
        assert_eq!(refused(remove(&[9; 32], None), &live), Some((RefusalCode::NotFound, Some(0))), "nor a script");
        assert_eq!(refused(remove(&sa, Some("any")), &dry), Some((RefusalCode::Invalid, Some(0))));
        let other = crate::world::version_text(&snap.modules()[&sb].version);
        assert_eq!(refused(remove(&sa, Some(&other.0)), &dry), Some((RefusalCode::StaleVersion, Some(0))));
        assert_eq!(refused(remove(&[9; 32], None), &dry), Some((RefusalCode::NotFound, Some(0))));
        let two = json!([{"op": "remove_script", "script": id_of(&sa)}, {"op": "delete", "id": "/Table/Lamp"}]);
        assert_eq!(refused(tx(two), &dry), Some((RefusalCode::Invalid, Some(0))));
    }

    /// A removal that would take someone else's protected data is refused with everything it would take.
    #[test]
    fn a_removal_someone_elses_protection_stops_says_what_it_met() {
        use pe_world::components::Protection;
        let mut script = [0; 32];
        let a = api_with(|w| {
            let (s, c) = script_declaring(w, "// a", 30, &["Spin"], true);
            attach_with(w, 60, s, 20, &c, 3.0);
            w.insert(id(20), Protection { owner: ALICE }).unwrap();
            script = s;
        });
        let mut bob = caller(&[Scope::Read, Scope::Edit]);
        bob.member = BOB.into();
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let op = json!([{"op": "remove_script", "script": crate::resolve::asset_text(&script)}]);
        let o = a.apply(&bob, tx(op.clone()), &dry).unwrap();
        assert_eq!(o.refusal.map(|f| f.code), Some(RefusalCode::Protected));
        let told = o.removal.expect("what it met");
        assert_eq!((told.protected.count, told.protected.objects[0].name.as_str()), (1, "Lamp"));
        // Alice is an admin, and it is her own.
        assert_eq!(a.apply(&caller(&[Scope::Read, Scope::Edit]), tx(op), &dry).unwrap().status, Status::Accepted);
    }

    /// `who` removes script `s` from `w`: the entry, and what came of it.
    fn take_out(w: &mut World, who: MemberKey, s: [u8; 32]) -> (EntryRef, pe_seams::Outcome) {
        let base = w.modules()[&s].version;
        let ops = vec![pe_world::edit::Op::RemoveScript { script: s, base }];
        let tx = pe_world::edit::Transaction {
            inline: vec![],
            actor: pe_world::edit::Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        let draft =
            pe_world::Draft { author: who, line: LineId(Hash([7; 32])), chain: ChainId(Hash([90; 32])), seq: 1 };
        let (o, after) = w.dry_run_draft_state(CoreFrame(5), &draft, &tx);
        *w = after;
        let entry = w.snapshot(CoreFrame(5)).info(id(20)).unwrap().version.entry;
        EDITS.with(|m| m.borrow_mut().insert(entry, tx));
        (entry, o)
    }

    /// The caller's own removal doesn't make its next op on an object it had read stale: its table takes the new version,
    /// unless somebody changed the object since it read it. That change it never saw, so there it is still told.
    #[test]
    fn a_callers_own_removal_updates_its_table() {
        let (mut world, mut sa) = (None, [0; 32]);
        let a = Arc::new(api_with(|w| {
            let (s, c) = script_declaring(w, "// a", 30, &["Spin"], true);
            attach_with(w, 60, s, 10, &c, 2.0);
            attach_with(w, 61, s, 20, &c, 3.0);
            (world, sa) = (Some((w.clone(), c[0])), s);
        }));
        let (mut w, spin) = world.unwrap();
        let c = caller(&[Scope::Read, Scope::Edit]);
        for n in ["Table", "Lamp"] {
            a.query(&c, &Query { select: Some(Selector::Name(n.into())), ..Default::default() }).unwrap();
        }
        // Bob changes the lamp, and Alice doesn't look again.
        let row = pe_world::edit::Row { component: spin, instance: 0, bytes: 9.0f32.to_le_bytes().to_vec() };
        let lamp = pe_world::edit::Target::Existing(id(20));
        world_op(&mut w, BOB, 70, vec![pe_world::edit::Op::SetRow { id: lamp, row }]);
        w.set_frame(CoreFrame(5));
        a.src.publish(w.snapshot(CoreFrame(4)));
        let v = crate::world::version_text(&w.modules()[&sa].version);
        let sim = {
            let a = a.clone();
            std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(5);
                while Instant::now() < deadline {
                    if let Some((t, _)) = a.queue.drain(4).into_iter().next() {
                        let chain = pe_core::ChainId(Hash([1; 32]));
                        let (entry, o) = take_out(&mut w, ALICE, sa);
                        w.set_frame(CoreFrame(6));
                        a.src.publish(w.snapshot(CoreFrame(5)));
                        a.queue.settle(t, Receipt::Submitted { change: entry.into(), frame: 5, chain, seq: 1 });
                        a.log.record(&[stepped(entry, ALICE, 5, o)], Some(4));
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                panic!("nothing was submitted");
            })
        };
        let op = json!([{"op": "remove_script", "script": crate::resolve::asset_text(&sa), "if_version": v}]);
        let o = a.apply(&c, tx(op), &ApplyOpts::default()).unwrap();
        sim.join().unwrap();
        assert_eq!((o.status, o.changed.len()), (Status::Accepted, 0), "{:?}", o.refusal);
        assert_eq!(o.removal.map(|r| r.loses_data.count), Some(2));
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let named = |path: &str| {
            let set = json!([{"op": "set", "id": path, "field": "Transform.rotation_deg", "value": [0, 90, 0]}]);
            a.apply(&c, tx(set), &dry).unwrap().refusal.map(|f| f.code)
        };
        assert_eq!(named("/Table"), None, "she had read it as it was");
        assert_eq!(named("/Table/Lamp"), Some(RefusalCode::StaleVersion), "she never saw what Bob did");
    }

    /// Everyone who follows the changes hears what a removal took, though its entry names only the script: an object that
    /// went, and what the others lost. Also where they watch one object alone, and in that object's history.
    #[test]
    fn a_removal_shows_in_watch_and_history() {
        let (mut world, mut sa) = (None, [0; 32]);
        let a = api_with(|w| {
            let (s, c) = script_declaring(w, "// a", 30, &["Spin"], true);
            let v = pe_seams::Version { entry: EntryRef(Hash([31; 32])), op: 0 };
            for n in [30, 40] {
                w.create(id(n), None, ALICE, v).unwrap();
            }
            attach_with(w, 60, s, 20, &c, 2.0);
            attach_with(w, 61, s, 30, &c, 3.0);
            (world, sa) = (Some(w.clone()), s);
        });
        let mut w = world.unwrap();
        let c = caller(&[Scope::Read]);
        let start = a.watch(&c, &Filter::default(), None, Duration::ZERO).unwrap().cursor;
        let (entry, o) = take_out(&mut w, BOB, sa);
        w.set_frame(CoreFrame(6));
        a.src.publish(w.snapshot(CoreFrame(5)));
        a.log.record(&[stepped(entry, BOB, 5, o)], None);
        let of = |select: Option<u128>| {
            let select =
                select.map(|n| Selector::Ids(vec![pe_seams::world_api::ObjRef(ObjectId::from(id(n)).to_string())]));
            let f = Filter { select: select.clone(), ..Default::default() };
            let seen = a.watch(&c, &f, Some(&start), Duration::ZERO).unwrap().changes;
            let told =
                a.history(&c, &pe_seams::world_api::HistoryQuery { select, ..Default::default() }).unwrap().entries;
            assert_eq!(told.len(), seen.len());
            seen.into_iter().next().map(|ch| {
                let mut set: Vec<_> = ch.set.into_iter().map(|s| (s.id, s.field)).collect();
                set.sort_by(|a, b| a.1.cmp(&b.1));
                (ch.deleted, set)
            })
        };
        let full = |n: &str| (ObjectId::from(id(20)), format!("{n}@{}", crate::resolve::asset_text(&sa)));
        let lost = vec![full("Spin"), full(pe_world::script::TAG_NAME)];
        let gone = vec![ObjectId::from(id(30))];
        assert_eq!(of(None), Some((gone.clone(), lost.clone())));
        assert_eq!(of(Some(30)), Some((gone, vec![])));
        assert_eq!(of(Some(20)), Some((vec![], lost)));
        assert_eq!(of(Some(40)), None, "it had nothing of the script");

        // More than a change is told in full: cut, and it says how many there are. Not where one object is watched.
        let (n, tx) = (crate::watch::SET_MOST + 10, EDITS.with(|m| m.borrow()[&entry].clone()));
        let mut o = applied(vec![]);
        if let pe_seams::Outcome::Applied { notes, .. } = &mut o {
            let lost = (0..n as u128).map(|i| (id(1000 + i), 7)).collect();
            notes.push(pe_seams::Note::ScriptRemoved(Arc::new(pe_seams::ScriptTook { lost, ..Default::default() })));
        }
        let step = stepped(entry, BOB, 5, o);
        let told = |select: Option<&std::collections::HashSet<ObjectId>>| {
            let d = Describe { filter: &Filter::default(), select, snap: a.src.latest(), me: None, who: None };
            let ch = d.change(&step, false, Some(&tx), String::new()).unwrap();
            (ch.set.len(), ch.set_total)
        };
        assert_eq!(told(None), (crate::watch::SET_MOST, Some(n as u32)));
        assert_eq!(told(Some(&[id(1000 + n as u128 - 1).into()].into())), (1, None));
    }

    #[test]
    fn schema_lists_the_script_types_objects_can_have_with_their_script() {
        let (a, sa, sb) = two_spins();
        let c = caller(&[Scope::Read]);
        let Schema::List { types, .. } = a.schema(&c, &Default::default()).unwrap() else { panic!() };
        let named = |n: &str| types.iter().filter(|t| t.name == n).map(|t| t.script.clone()).collect::<Vec<_>>();
        let (ta, tb) = (crate::resolve::asset_text(&sa), crate::resolve::asset_text(&sb));
        let (mut spins, mut want) = (named("Spin"), vec![Some(ta.clone()), Some(tb.clone())]);
        spins.sort();
        want.sort();
        assert_eq!(spins, want);
        assert_eq!(named("Transform"), [None, Some(tb.clone())], "the engine's, then B's");
        assert_eq!(named("Glow").len(), 1, "a first version's can be on objects while it waits");
        // A new version of a running script waits unseen.
        let waiting = api_with(|w| {
            let (s, _) = script_declaring(w, "// a", 30, &["Spin"], true);
            let archive = archive_of("// a2").unwrap();
            let v = v_of_archive(&archive);
            let field = vec![pe_sim::FieldDesc::new("speed", pe_sim::FieldKind::F32, 0, 1)];
            let later = pe_world::script::script_component_id(&v, "Later", field.clone()).unwrap();
            let components =
                vec![pe_world::script::tag_desc(&v), pe_sim::ComponentDesc::new(later, "Later", field).unwrap()];
            let hash = |n| Hash([n; 32]);
            let (target, base) = (pe_world::edit::AssetTarget::Existing(s), Some(w.modules()[&s].version));
            let commit = pe_world::edit::Op::commit_script(target, base, archive.into(), hash(1), hash(2), hash(3), 4);
            world_op(w, ALICE, 31, vec![pe_world::edit::Op::Register { components, modes: vec![] }, commit]);
            assert!(w.pending().contains_key(&s));
        });
        let Schema::List { types, .. } = waiting.schema(&c, &Default::default()).unwrap() else { panic!() };
        assert!(types.iter().any(|t| t.name == "Spin") && types.iter().all(|t| t.name != "Later"));
        assert!(named(pe_world::script::TAG_NAME).is_empty(), "nor are tags");
        // A bare type two scripts declare is refused with both full forms; a prefix picks one.
        let q = |t: &str| SchemaQuery { type_name: Some(t.into()), ..Default::default() };
        let e = a.schema(&c, &q("Spin")).unwrap_err();
        assert!(
            e.message.contains(&format!("Spin@{ta}")) && e.message.contains(&format!("Spin@{tb}")),
            "{}",
            e.message
        );
        let Schema::Type { name, fields, .. } = a.schema(&c, &q(&format!("Spin@{}", &ta[..8]))).unwrap() else {
            panic!()
        };
        assert_eq!((name, fields.contains_key("speed")), (format!("Spin@{ta}"), true));
        // The engine's Transform and B's share a bare name in a read with no object; `@engine` names the engine's.
        assert!(a.schema(&c, &q("Transform")).unwrap_err().message.contains("Transform@engine"));
        let Schema::Type { name, .. } = a.schema(&c, &q("Transform@engine")).unwrap() else { panic!() };
        assert_eq!(name, "Transform");
        assert!(a.schema(&c, &q("Spin@a:12")).unwrap_err().message.contains("at least 4 hex digits"));
    }

    #[test]
    fn the_schema_version_moves_when_a_version_activates() {
        let c = caller(&[Scope::Read]);
        let version = |activate| {
            let a = api_with(|w| {
                script_declaring(w, "// a", 30, &["Spin"], activate);
            });
            match a.schema(&c, &Default::default()).unwrap() {
                Schema::List { version, .. } => version,
                _ => unreachable!(),
            }
        };
        assert_ne!(version(false), version(true));
    }

    /// M1 redo F5: a script that doesn't run here is marked on every object it is attached to that a query returns,
    /// with session_info's entry, so a reader of the object sees why (@fable-reviewer); an object whose
    /// scripts all run carries nothing.
    #[test]
    fn a_queried_object_says_which_attached_script_doesn_t_run() {
        let (a, _, sb) = two_spins();
        let c = caller(&[Scope::Read]);
        let one = |name: &str| {
            let q = Query { select: Some(Selector::Name(name.into())), ..Default::default() };
            a.query(&c, &q).unwrap().objects.remove(0)
        };
        assert!(one("Lamp").scripts_not_running.is_empty());
        let why = "it won't bind: system spin uses pe.Light, which the script doesn't declare";
        NOT_RUNNING.with(|n| {
            n.borrow_mut().push(NotRunning { script: sb, object: None, since: pe_core::Frame(4), why: why.into() })
        });
        let (lamp, table) = (one("Lamp"), one("Table"));
        NOT_RUNNING.with(|n| n.borrow_mut().clear());
        let want = pe_seams::world_api::ScriptNotRunning {
            script: crate::resolve::asset_text(&sb),
            object: Some(lamp.id),
            since_frame: 4,
            why: why.into(),
        };
        assert_eq!(lamp.scripts_not_running, [want], "B is attached to the lamp");
        assert!(table.scripts_not_running.is_empty(), "only A, which runs, is on the table");
        let json = serde_json::to_value(&table).unwrap();
        assert!(json.get("scripts_not_running").is_none(), "left out when empty: {json}");
    }

    /// A field a link drives (logic.md 3.7): a query of an object the link runs on says so, and a hand edit of it is
    /// refused, live and dry, naming the link. The same field on an object the script isn't on, and the object's other
    /// fields, are edited as before.
    #[test]
    fn a_driven_field_is_marked_and_a_hand_edit_of_it_refused() {
        let (a, sa, _) = two_spins();
        let c = caller(&[Scope::Read, Scope::Edit]);
        let (spin_a, turned) = {
            let world = a.src.snap();
            let m = &world.modules()[&sa];
            let named = |n: &str| {
                *m.components.iter().find(|&&c| world.component_desc(c).is_some_and(|d| d.name() == n)).unwrap()
            };
            let light = world.component("Transform").unwrap().id();
            let drive = |component: pe_sim::ComponentId, fields, link: &str| pe_seams::replica::Drive {
                asset: sa,
                link: link.into(),
                needs: vec![named(pe_world::script::TAG_NAME).0, named("Spin").0],
                component: component.0,
                fields,
            };
            let at = |n: &str| {
                world.component_desc(light).unwrap().fields().iter().position(|f| f.name == n).unwrap() as u32
            };
            let drives = vec![drive(named("Spin"), None, "spins"), drive(light, Some(vec![at("scale")]), "sizes")];
            let turns = vec![drive(light, Some(vec![at("rot")]), "turns")];
            let inputs = |drives| Arc::new(pe_seams::replica::OrderInputs { drives, ..Default::default() });
            ORDER.with(|o| *o.borrow_mut() = inputs(drives));
            (format!("Spin@{}", crate::resolve::asset_text(&sa)), inputs(turns))
        };
        let q = Query {
            select: Some(Selector::Name("Table".into())),
            fields: Some(vec!["*".into()]),
            ..Default::default()
        };
        let table = a.query(&c, &q).unwrap().objects.remove(0);
        let mut driven: Vec<_> =
            table.driven.iter().map(|d| (d.component.as_str(), d.field.as_str(), d.link.as_str())).collect();
        driven.sort();
        assert_eq!(driven, [(spin_a.as_str(), "speed", "spins"), ("Transform", "scale", "sizes")]);
        let set = |field: &str, value: serde_json::Value| {
            tx(json!([{"op": "set", "id": "/Table", "field": field, "value": value}]))
        };
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let none = ApplyOpts { wait: Wait::None, ..Default::default() };
        for opts in [&dry, &none] {
            let o = a.apply(&c, set("Transform.scale", json!([2, 2, 2])), opts).unwrap();
            let f = o.refusal.expect("refused");
            assert_eq!(
                (o.status, f.code, f.field.as_deref()),
                (Status::Refused, RefusalCode::NotPermitted, Some("Transform.scale"))
            );
            assert!(f.message.contains("`sizes`"), "{}", f.message);
            // Its turn isn't driven.
            let o = a.apply(&c, set("Transform.rotation_deg", json!([0, 90, 0])), opts).unwrap();
            assert_eq!(o.refusal.map(|f| f.message), None);
        }
        // A driven turn is marked under both names an answer gives it, and refused under either.
        ORDER.with(|o| *o.borrow_mut() = turned);
        let table = a.query(&c, &q).unwrap().objects.remove(0);
        let mut driven: Vec<_> = table.driven.iter().map(|d| d.field.as_str()).collect();
        driven.sort();
        assert_eq!(driven, ["rotation_deg", "rotation_quat"]);
        for (field, value) in [("rotation_deg", json!([0, 90, 0])), ("rotation_quat", json!([0, 1, 0, 0]))] {
            let o = a.apply(&c, set(&format!("Transform.{field}"), value), &dry).unwrap();
            assert_eq!(o.refusal.expect("refused").code, RefusalCode::NotPermitted, "{field}");
        }
        ORDER.with(|o| *o.borrow_mut() = Default::default());
        let o = a.apply(&c, set("Transform.scale", json!([2, 2, 2])), &none).unwrap();
        assert_eq!(o.refusal.map(|f| f.message), None, "with no link bound it is an ordinary field");
        let table = a.query(&c, &q).unwrap().objects.remove(0);
        assert!(serde_json::to_value(&table).unwrap().get("driven").is_none(), "left out when empty");
    }

    /// Two scripts on one object may each have a `Spin`: only the one a link drives is marked, and only where the
    /// answer has it (@neon-reviewer's review).
    #[test]
    fn a_driven_field_is_marked_on_its_own_component_not_its_namesake() {
        let (a, sa, sb) = two_spins();
        let world = a.src.snap();
        let components = &world.modules()[&sa].components;
        let spin = *components.iter().find(|&&c| world.component_desc(c).unwrap().name() == "Spin").unwrap();
        let spins = pe_seams::replica::Drive {
            asset: sa,
            link: "spins".into(),
            needs: components.iter().map(|c| c.0).collect(),
            component: spin.0,
            fields: None,
        };
        let inputs = pe_seams::replica::OrderInputs { drives: vec![spins], ..Default::default() };
        ORDER.with(|o| *o.borrow_mut() = Arc::new(inputs));
        let key = |s: &[u8; 32]| format!("Spin@{}", crate::resolve::asset_text(s));
        let driven = |fields: String| {
            let q =
                Query { select: Some(Selector::Name("Lamp".into())), fields: Some(vec![fields]), ..Default::default() };
            let lamp = a.query(&caller(&[Scope::Read]), &q).unwrap().objects.remove(0);
            assert!(!lamp.components.is_empty());
            lamp.driven.into_iter().map(|d| d.component).collect::<Vec<_>>()
        };
        assert_eq!(driven(key(&sb)), Vec::<String>::new());
        assert_eq!(driven(key(&sa)), [key(&sa)]);
        assert_eq!(driven("*".into()), [key(&sa)]);
    }

    /// The Table runs a script whose link `sizes` drives its scale and whose link `spins` drives its Spin, once `more`
    /// has changed the world.
    fn sized_table(more: impl FnOnce(&mut World, [u8; 32], pe_sim::ComponentId)) -> (Api<Src>, [u8; 32]) {
        let mut asset = [0; 32];
        let api = api_with(|w| {
            let (s, spin) = script_declaring(w, "// a", 30, &["Spin"], true);
            attach_with(w, 60, s, 10, &spin, 2.0);
            more(w, s, spin[0]);
            asset = s;
        });
        let world = api.src.snap();
        let m = &world.modules()[&asset];
        let spin = *m.components.iter().find(|&&c| world.component_desc(c).unwrap().name() == "Spin").unwrap();
        let transform = world.component("Transform").unwrap();
        let scale = transform.fields().iter().position(|f| f.name == "scale").unwrap() as u32;
        let drive = |link: &str, component: pe_sim::ComponentId, fields| pe_seams::replica::Drive {
            asset,
            link: link.into(),
            needs: m.components.iter().map(|c| c.0).collect(),
            component: component.0,
            fields,
        };
        let drives = vec![drive("spins", spin, None), drive("sizes", transform.id(), Some(vec![scale]))];
        ORDER.with(|o| *o.borrow_mut() = Arc::new(pe_seams::replica::OrderInputs { drives, ..Default::default() }));
        (api, asset)
    }

    /// What a dry run of `ops` is refused for.
    fn refused_for(a: &Api<Src>, ops: serde_json::Value) -> Option<(RefusalCode, String)> {
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        a.apply(&c, tx(ops), &dry).unwrap().refusal.map(|f| (f.code, f.message))
    }

    /// A faulted script's links don't run, so they drive nothing: the marks are gone and the fields are edited as any
    /// other (@engine-architect's review).
    #[test]
    fn a_stopped_scripts_links_drive_nothing() {
        let size = json!([{"op": "set", "id": "/Table", "field": "Transform.scale", "value": [2, 2, 2]}]);
        let driven = |a: &Api<Src>| {
            let q = Query {
                select: Some(Selector::Name("Table".into())),
                fields: Some(vec!["*".into()]),
                ..Default::default()
            };
            a.query(&caller(&[Scope::Read]), &q).unwrap().objects.remove(0).driven.len()
        };
        let (a, _) = sized_table(|_, _, _| ());
        assert_eq!((refused_for(&a, size.clone()).map(|f| f.0), driven(&a)), (Some(RefusalCode::NotPermitted), 2));
        let (a, _) = sized_table(|w, s, _| {
            w.logic_stage(|_, _, _, _, _| ());
            w.after_logic(CoreFrame(4), &pe_world::script::LogicReport { faults: vec![(s, 3)], ..Default::default() });
        });
        assert_eq!((refused_for(&a, size), driven(&a)), (None, 0));
    }

    /// One change may take a link off an object and set what it drove: the object is judged as the change leaves it. So
    /// is an undo, which would otherwise be refused whole (@engine-architect's review).
    #[test]
    fn a_change_that_takes_the_link_away_may_set_what_it_drove() {
        let (a, asset) = sized_table(|_, _, _| ());
        let size = json!({"op": "set", "id": "/Table", "field": "Transform.scale", "value": [2, 2, 2]});
        let detach = json!({"op": "detach", "script": crate::resolve::asset_text(&asset), "from": ["/Table"]});
        assert_eq!(refused_for(&a, json!([detach, size])), None);
        assert_eq!(refused_for(&a, json!([size, detach])), None);
        assert_eq!(refused_for(&a, json!([size, {"op": "remove", "id": "/Table", "component": "Spin"}])), None);
        let lamp = json!({"op": "delete", "id": "/Table/Lamp"});
        assert!(refused_for(&a, json!([size, lamp])).unwrap().1.contains("`sizes`"), "another object's deletion");

        // A change that attached the script and sized the table is undone as a whole.
        use pe_world::edit::{Op, Target};
        let world = a.src.snap();
        let (table, transform) = (Target::Existing(id(10)), world.component("Transform").unwrap());
        let field = transform.fields().iter().position(|f| f.name == "scale").unwrap() as u16;
        let back = Op::SetField {
            id: table,
            component: transform.id(),
            instance: 0,
            field,
            value: [3.0f32; 3].iter().flat_map(|x| x.to_le_bytes()).collect(),
        };
        let tag = pe_world::script::tag_desc(&world.modules()[&asset].v()).id();
        let off = Op::RemoveRow {
            id: table,
            component: tag,
            instance: 0,
            tag: world.row_tag_of(id(10), tag).expect("the script is attached"),
        };
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        for (n, ops, code) in [(71, vec![back.clone(), off], None), (72, vec![back], Some(RefusalCode::NotPermitted))] {
            let made = edit_entry(n, vec![]);
            let inverse = pe_world::edit::Transaction {
                inline: vec![],
                actor: pe_world::edit::Actor::Person,
                label: None,
                preconditions: vec![],
                ops,
                blobs: vec![],
            };
            let applied = pe_seams::Outcome::Applied {
                created: vec![],
                overwrote: vec![],
                notes: vec![],
                inverse: Some(inverse.encode().into()),
            };
            a.log.record(&[stepped(made, ALICE, 4, applied)], None);
            assert_eq!(a.revert(&c, made.into(), &dry).unwrap().refusal.map(|f| f.code), code, "{n}");
        }
    }

    /// Only a write that would change the shared value is refused: not one of the value already there, nor a player's
    /// own value of a per-player field.
    #[test]
    fn a_driven_field_takes_its_own_value_and_a_players() {
        let (a, _) = sized_table(|_, _, _| ());
        let set = |field: &str, value: serde_json::Value| json!([{"op": "set", "id": "/Table", "field": field, "value": value}]);
        assert_eq!(refused_for(&a, set("Transform.scale", json!([1, 1, 1]))), None);
        assert_eq!(refused_for(&a, set("Spin.speed", json!(2.0))), None);
        assert!(refused_for(&a, set("Spin.speed", json!(5.0))).unwrap().1.contains("`spins`"));
        let (a, _) = sized_table(|w, _, spin| {
            let mode = pe_world::per_player::ModeRow {
                mode: pe_world::per_player::Mode::Decoupled,
                selector: pe_world::per_player::Selector::Latest,
            };
            let table = pe_world::edit::Target::Existing(id(10));
            let op = pe_world::edit::Op::SetFieldMode { id: table, component: spin, field: 0, mode: Some(mode) };
            world_op(w, ALICE, 70, vec![op]);
        });
        assert_eq!(refused_for(&a, set("Spin.speed", json!(5.0))), None);
    }

    #[test]
    fn a_bare_name_resolves_among_the_scripts_attached_to_the_object() {
        let (a, sa, sb) = two_spins();
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let (ta, tb) = (crate::resolve::asset_text(&sa), crate::resolve::asset_text(&sb));
        let set = |obj: &str, field: &str| {
            a.apply(&c, tx(json!([{"op": "set", "id": obj, "field": field, "value": 1.5}])), &dry).unwrap()
        };
        // The table carries only A: `Spin` is A's.
        assert_eq!(set("/Table", "Spin.speed").status, Status::Accepted);
        // The lamp carries A and B: refused, with both full forms; qualified, either is fine.
        let f = set("/Table/Lamp", "Spin.speed").refusal.unwrap();
        assert_eq!(f.code, RefusalCode::Invalid);
        assert!(
            f.message.contains(&format!("Spin@{ta}")) && f.message.contains(&format!("Spin@{tb}")),
            "{}",
            f.message
        );
        assert_eq!(set("/Table/Lamp", &format!("Spin@{}.speed", &tb[..10])).status, Status::Accepted);
        // An engine name B also declares, on an object B is attached to: ambiguous, never silently the engine's.
        let pos = |obj: &str, comp: &str| {
            let op = json!([{"op": "set", "id": obj, "field": format!("{comp}.rotation_deg"), "value": [0, 90, 0]}]);
            a.apply(&c, tx(op), &dry).unwrap()
        };
        assert_eq!(pos("/Table/Lamp", "Transform").refusal.unwrap().code, RefusalCode::Invalid);
        assert_eq!(pos("/Table/Lamp", "Transform@engine").status, Status::Accepted);
        let o = pos("/Table", "Transform");
        assert_eq!(o.status, Status::Accepted, "B isn't on the table: {:?}", o.refusal);
    }

    #[test]
    fn adding_a_scripts_row_needs_the_script_attached_first() {
        let (a, sa, _) = two_spins();
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let ta = crate::resolve::asset_text(&sa);
        let create = json!({"op": "create", "as": "$cup", "parent": "/Table", "name": "Cup"});
        let add = json!({"op": "add", "id": "$cup", "component": "Spin", "fields": {"speed": 1.0}});
        let o = a.apply(&c, tx(json!([create, add])), &dry).unwrap();
        let f = o.refusal.unwrap();
        assert_eq!((f.code, f.op), (RefusalCode::Invalid, Some(1)));
        assert!(f.message.contains("attach the script first"), "{}", f.message);
        // Attached by an earlier op of the same change, it resolves.
        let attach = json!({"op": "attach", "script": ta, "to": ["$cup"], "mode": "linked"});
        let o = a.apply(&c, tx(json!([create, attach, add])), &dry).unwrap();
        assert_ne!(o.refusal.as_ref().map(|f| f.code), Some(RefusalCode::Invalid), "{:?}", o.refusal);
    }

    #[test]
    fn query_names_script_components_on_each_object_and_has_reads_every_match() {
        let (a, sa, sb) = two_spins();
        let c = caller(&[Scope::Read]);
        let (ta, tb) = (crate::resolve::asset_text(&sa), crate::resolve::asset_text(&sb));
        let one = |name: &str, fields: Option<&str>| {
            let q = Query {
                select: Some(Selector::Name(name.into())),
                fields: fields.map(|f| vec![f.to_string()]),
                ..Default::default()
            };
            a.query(&c, &q).unwrap().objects.remove(0)
        };
        assert!(one("Table", None).types.contains(&"Spin".to_string()));
        assert_eq!(one("Table", Some("Spin")).components["Spin"]["speed"], 2.0);
        // On the lamp `Spin` is ambiguous: each shows by its full form, and a bare projection reads nothing.
        let types = one("Lamp", None).types;
        assert!(types.contains(&format!("Spin@{ta}")) && types.contains(&format!("Spin@{tb}")), "{types:?}");
        assert!(!types.iter().any(|t| t == "Spin" || t.starts_with(pe_world::script::TAG_NAME)), "{types:?}");
        // A bare projection reads every match on the lamp, keyed by full form (ruling).
        let spin = one("Lamp", Some("Spin")).components;
        let mut keys: Vec<_> = spin.keys().cloned().collect();
        keys.sort();
        let mut want = vec![format!("Spin@{ta}"), format!("Spin@{tb}")];
        want.sort();
        assert_eq!(keys, want);
        assert_eq!(
            (&spin[&format!("Spin@{ta}")]["speed"], &spin[&format!("Spin@{tb}")]["speed"]),
            (&json!(3.0), &json!(4.0))
        );
        // A field list applies to each match.
        let q = Query {
            select: Some(Selector::Name("Lamp".into())),
            fields: Some(vec!["Spin.speed".into()]),
            ..Default::default()
        };
        let lamp = a.query(&c, &q).unwrap().objects.remove(0).components;
        assert_eq!(lamp.len(), 2, "{lamp:?}");
        let all = one("Lamp", Some("*")).components;
        assert_eq!(all[&format!("Spin@{ta}")]["speed"], 3.0);
        assert_eq!(all[&format!("Spin@{tb}")]["speed"], 4.0);
        // A projection is keyed as `types` names it: by the full form where the bare name is ambiguous, bare where it
        // isn't, whatever was asked.
        let t = one("Table", Some(&format!("Spin@{}.speed", &ta[..8]))).components;
        assert_eq!(t.keys().collect::<Vec<_>>(), ["Spin"]);
        let q = Query {
            select: Some(Selector::Name("Table".into())),
            fields: Some(vec!["Transform.rotation_deg".into(), "Transform@engine.position".into()]),
            ..Default::default()
        };
        let t = a.query(&c, &q).unwrap().objects.remove(0).components;
        assert_eq!((t.len(), t["Transform"].len()), (1, 2), "{t:?}");
        let keys: Vec<_> = one("Lamp", Some(&format!("Spin@{}", &tb[..6]))).components.into_keys().collect();
        assert_eq!(keys, [format!("Spin@{tb}")]);
        // Two requests that meet at one full form answer once, with both field lists.
        let q = Query {
            select: Some(Selector::Name("Lamp".into())),
            fields: Some(vec!["Spin.speed".into(), format!("Spin@{}.nothing", &ta[..8])]),
            ..Default::default()
        };
        let lamp = a.query(&c, &q).unwrap().objects.remove(0).components;
        assert_eq!(lamp.len(), 2, "{lamp:?}");
        assert_eq!(lamp[&format!("Spin@{ta}")]["speed"], 3.0, "{lamp:?}");
        let has = |s: &str| {
            let q = Query { select: Some(Selector::Has(s.into())), ..Default::default() };
            let mut n: Vec<String> = a.query(&c, &q).unwrap().objects.into_iter().map(|o| o.name).collect();
            n.sort();
            n
        };
        assert_eq!(has("Spin"), ["Lamp", "Table"]);
        assert_eq!(has(&format!("Spin@{}", &tb[..8])), ["Lamp"]);
        assert_eq!(has(&format!("Spin@{}", &ta[..8])), ["Lamp", "Table"]);
        assert_eq!(
            has(&format!("Spin@{}", ta[..8].to_ascii_uppercase().replacen("A:", "a:", 1))),
            ["Lamp", "Table"],
            "uppercase hex"
        );
        assert!(has("Glow").is_empty());
    }

    #[test]
    fn history_and_watch_name_an_attach_by_its_script() {
        use pe_world::edit::{Op, Row, Target, Transaction as WTx};
        let (a, sa, _) = two_spins();
        let snap = a.src.latest();
        let tag = pe_world::script::tag_desc(&snap.modules()[&sa].v()).id();
        let lamp = Target::Existing(id(20));
        let ops = vec![
            Op::SetRow { id: lamp, row: Row { component: tag, instance: 0, bytes: vec![] } },
            Op::RemoveRow { id: lamp, component: tag, instance: 0, tag: 0 },
        ];
        let tx = WTx {
            inline: vec![],
            actor: pe_world::edit::Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        let applied = pe_seams::Outcome::Applied { created: vec![], overwrote: vec![], notes: vec![], inverse: None };
        let hex: String = sa[..4].iter().map(|b| format!("{b:02x}")).collect();
        let s = crate::history::summary(Some(&tx), &applied, &snap);
        assert!(
            s.contains(&format!("ttached script {hex}… to")) && s.contains(&format!("detached script {hex}… from")),
            "{s}"
        );
        assert!(!s.contains(pe_world::script::TAG_NAME), "{s}");
    }

    #[test]
    fn a_code_op_builds_once_and_commits_a_new_script_by_a_derived_id() {
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let code = || tx(json!([{"op": "code", "id": "$spin", "source": "pub fn spin() {}"}]));
        // No build service: the call fails, nothing is refused as the author's.
        assert_eq!(api().apply(&c, code(), &dry).unwrap_err().code, ErrorCode::Unavailable);
        let b = Arc::new(Passes(Default::default()));
        let a = api().with_builds(b.clone());
        let o = a.apply(&c, code(), &dry).unwrap();
        assert_eq!(o.status, Status::Accepted, "{:?}", o.refusal);
        let d = a.src.draft_for(ALICE.into());
        let want = pe_world::script::asset_created(d.line, d.author, d.chain, d.seq, 0);
        assert_eq!(o.scripts["$spin"].id, crate::resolve::asset_text(&want));
        assert!(o.created.is_empty(), "a script is not an object");
        assert_eq!(b.0.load(std::sync::atomic::Ordering::SeqCst), 1);
        // One that is attached before it is added, or taken off in the change that adds it, is refused before any build,
        // as is a code op on an unknown script.
        for ops in [
            json!([{"op": "attach", "script": "$s", "to": ["/Table"], "mode": "linked"}, {"op": "code", "id": "$s", "source": "pub fn s() {}"}]),
            json!([{"op": "code", "id": "$s", "source": "pub fn s() {}"}, {"op": "detach", "script": "$s", "from": ["/Table"]}]),
        ] {
            let o = a.apply(&c, tx(ops), &dry).unwrap();
            assert_eq!(o.refusal.map(|f| f.code), Some(RefusalCode::Invalid));
        }
        let unknown = crate::resolve::asset_text(&[9; 32]);
        let o = a.apply(&c, tx(json!([{"op": "code", "id": unknown, "source": "// x"}])), &dry).unwrap();
        assert_eq!(o.refusal.unwrap().code, RefusalCode::NotFound);
        assert_eq!(b.0.load(std::sync::atomic::Ordering::SeqCst), 1);
        // A failed build refuses the op as `compile`, with the diagnostics.
        let rustc = pe_seams::world_api::Diagnostic {
            kind: pe_seams::world_api::DiagnosticKind::Rustc,
            severity: pe_seams::world_api::Severity::Error,
            message: "expected `;`".into(),
            file: Some("src/lib.rs".into()),
            line: Some(1),
            column: Some(9),
            code: None,
        };
        let fails = FakeBuilds(Mutex::new(vec![Err(BuildRefused::Failed(vec![rustc]))]), Default::default());
        let o = api().with_builds(Arc::new(fails)).apply(&c, code(), &dry).unwrap();
        let f = o.refusal.unwrap();
        assert_eq!((o.status, f.code, f.op), (Status::Refused, RefusalCode::Compile, Some(0)));
        assert_eq!(f.details.unwrap()["diagnostics"][0]["line"], 1);
    }

    /// A reader of shaders that answers with one input, `speed`, or `depth` for a text with "deep" in it, for any text but one
    /// with "bad" in it, and counts what was committed.
    #[derive(Default)]
    struct Reads(Mutex<Vec<Vec<u8>>>);
    impl Shaders for Reads {
        fn read(&self, name: &str, text: &str) -> Result<Vec<u8>, ShaderRefused> {
            use pe_world::shader::{Input, Inputs, Shader, What};
            if text.contains("bad") {
                return Err(ShaderRefused::Text { line: 3, column: 7, what: "there is no `bad`".into() });
            }
            let what = What::F32 { default: vec![0.4], color: false, range: None };
            let input = if text.contains("deep") { "depth" } else { "speed" };
            let list = vec![Input { name: input.into(), what, about: String::new() }];
            Ok(Shader { helpers: 1, inputs: Inputs::new(name, "", list).unwrap(), text: text.into() }.pack())
        }
        fn committed(&self, block: &[u8]) {
            self.0.lock().unwrap().push(block.to_vec());
        }
        fn guide(&self) -> Option<String> {
            Some("fn surface".into())
        }
        fn not_drawn(&self, version: &Hash) -> Option<String> {
            assert_ne!(*version, Hash([0; 32]));
            Some("it is too slow here".into())
        }
    }

    /// A shader is read before anything is submitted. The change that commits it can put it on a material, by its $name.
    #[test]
    fn a_shader_op_commits_a_shader_and_a_material_names_it() {
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let shader = |text: &str| json!({"op": "shader", "id": "$w", "name": "Water", "source": text});
        let none = api().apply(&c, tx(json!([shader("// 1")])), &dry).unwrap_err();
        assert_eq!(none.code, ErrorCode::Unavailable, "nothing reads shaders here");

        let reads = Arc::new(Reads::default());
        let a = api().with_shaders(reads.clone());
        let on = |v: &str| json!({"op": "add", "id": "/Table", "component": "Material", "fields": {"shader": v}});
        // Before the commit or after it.
        for ops in [json!([shader("// 1"), on("$w")]), json!([on("$w"), shader("// 1")])] {
            let o = a.apply(&c, tx(ops), &dry).unwrap();
            assert_eq!((o.status, o.scripts.len()), (Status::Accepted, 1), "{:?}", o.refusal);
            let d = a.src.draft_for(ALICE.into());
            let want = pe_world::script::asset_created(d.line, d.author, d.chain, d.seq, 0);
            assert_eq!(o.scripts["$w"].id, crate::resolve::asset_text(&want));
        }
        let refused = |ops| a.apply(&c, tx(ops), &dry).unwrap().refusal.unwrap();
        let f = refused(json!([shader("bad")]));
        assert_eq!((f.code, f.op), (RefusalCode::Compile, Some(0)));
        let d = &f.details.unwrap()["diagnostics"][0];
        assert_eq!((&d["kind"], &d["line"], &d["column"]), (&json!("shader"), &json!(3), &json!(7)));
        let none = refused(json!([{"op": "shader", "id": "$w", "name": "Water", "source": ""}]));
        assert_eq!(none.code, RefusalCode::Invalid);
        for f in [refused(json!([shader("bad")])), none] {
            assert!(f.next.as_deref().is_some_and(|h| h.contains("type Material.shader")), "{:?}", f.next);
        }
        // Where they all send the caller: always given, whatever they have seen of the world's types.
        let same = match a.schema(&c, &Default::default()).unwrap() {
            pe_seams::world_api::Schema::List { version, .. } => version,
            s => panic!("{s:?}"),
        };
        let ask = |a: &Api<Src>| {
            let q = pe_seams::world_api::SchemaQuery {
                type_name: Some("Material.shader".into()),
                since: Some(same.clone()),
                ..Default::default()
            };
            match a.schema(&c, &q).unwrap() {
                pe_seams::world_api::Schema::Type { fields, guide, .. } => {
                    (fields.into_keys().collect::<Vec<_>>(), guide)
                }
                s => panic!("{s:?}"),
            }
        };
        assert_eq!(ask(&a), (vec!["shader".to_string()], Some("fn surface".into())));
        assert_eq!(ask(&api()), (vec!["shader".to_string()], None), "no port, no guide");
        assert_eq!(refused(json!([on("$w")])).code, RefusalCode::InChange, "nothing commits it");
        assert_eq!(refused(json!([on("Water")])).code, RefusalCode::Invalid);
        assert_eq!(
            refused(json!([shader("// 1"), {"op": "attach", "script": "$w", "to": ["/Table"], "mode": "linked"}])).code,
            RefusalCode::Invalid
        );
        assert!(reads.0.lock().unwrap().is_empty(), "a dry run commits nothing");

        let live = ApplyOpts { wait: pe_seams::world_api::Wait::None, ..Default::default() };
        let o = a.apply(&c, tx(json!([shader("// 1")])), &live).unwrap();
        assert!(o.scripts.is_empty(), "its id isn't known before its entry is");
        assert_eq!(reads.0.lock().unwrap().len(), 1);
    }

    /// The simulation's part of one live commit of Alice's: applies it to `w` in the step of frame `at`, as her chain's entry
    /// `seq`, publishes that and tells the change log. Gives the world after it.
    fn simulates(a: &Arc<Api<Src>>, w: World, at: u64, seq: u64) -> std::thread::JoinHandle<World> {
        let a = a.clone();
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if let Some((t, s)) = a.queue.drain(4).into_iter().next() {
                    let chain = pe_core::ChainId(Hash([90; 32]));
                    let draft = pe_world::Draft { author: ALICE, line: LineId(Hash([7; 32])), chain, seq };
                    let had: Vec<_> = w.idle_scripts().values().map(|i| i.version.entry).collect();
                    let (o, mut w) = w.dry_run_draft_state(CoreFrame(at), &draft, &s.tx);
                    // The shader it commits has the entry's name, else the Table it changes.
                    let shader = w.idle_scripts().values().map(|i| i.version.entry).find(|e| !had.contains(e));
                    let table = || w.snapshot(CoreFrame(at)).info(id(10)).expect("the Table").version.entry;
                    let entry = shader.unwrap_or_else(table);
                    w.set_frame(CoreFrame(at + 1));
                    a.src.publish(w.snapshot(CoreFrame(at)));
                    a.queue.settle(t, Receipt::Submitted { change: entry.into(), frame: at, chain, seq });
                    a.log.record(&[stepped(entry, ALICE, at, o)], Some(at - 1));
                    return w;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("nothing was submitted");
        })
    }

    /// A shader's id follows from the entry that commits it, which only the live answer knows: it names the shader the world
    /// has, not the one a dry run guessed. A new version says what it takes, and the author's own next edit of an object
    /// isn't refused because of it, unless somebody else changed that object since. A player who joins holds up none of it.
    #[test]
    fn a_live_shader_commit_names_the_shader_the_world_has() {
        use pe_world::edit::{Op, Row, Target};
        JOINING.with(|x| x.set(true));
        let mut world = None;
        let a = Arc::new(api_with(|w| world = Some(w.clone())).with_shaders(Arc::new(Reads::default())));
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let first = json!([
            {"op": "shader", "id": "$w", "name": "Water", "source": "// 1"},
            {"op": "add", "id": "/Table", "component": "Material", "fields": {"shader": "$w"}}
        ]);
        let guess = a.apply(&c, tx(first.clone()), &dry).unwrap().scripts["$w"].clone();
        let sim = simulates(&a, world.unwrap(), 5, 9);
        let o = a.apply(&c, tx(first), &ApplyOpts::default()).unwrap();
        let mut w = sim.join().unwrap();
        assert_eq!(o.status, Status::Accepted, "{:?}", o.refusal);
        let (asset, row) = w.idle_scripts().iter().next().map(|(a, i)| (*a, i.clone())).unwrap();
        let named = &o.scripts["$w"];
        assert_eq!(named.id, crate::resolve::asset_text(&asset), "the one the world has");
        assert_eq!(named.version, crate::world::version_text(&row.version));
        assert_ne!((&named.id, &named.version), (&guess.id, &guess.version), "the guess was another");

        // Values of its input on both objects; Alice reads them, and Bob changes the lamp's since.
        let set = |w: &mut World, who, chain, on, to: f32| {
            let row = Row { component: row.components[0], instance: 0, bytes: to.to_le_bytes().to_vec() };
            world_op(w, who, chain, vec![Op::SetRow { id: Target::Existing(id(on)), row }]);
        };
        set(&mut w, ALICE, 40, 10, 2.0);
        set(&mut w, ALICE, 41, 20, 3.0);
        w.set_frame(CoreFrame(7));
        a.src.publish(w.snapshot(CoreFrame(6)));
        for n in ["Table", "Lamp"] {
            a.query(&c, &Query { select: Some(Selector::Name(n.into())), ..Default::default() }).unwrap();
        }
        set(&mut w, BOB, 42, 20, 9.0);
        a.src.publish(w.snapshot(CoreFrame(6)));

        let next = |text: &str| json!([{"op": "shader", "id": named.id, "if_version": named.version, "source": text}]);
        let lost = a.apply(&c, tx(next("// deep")), &dry).unwrap();
        assert!(matches!(&lost.notes[..], [n] if n.contains("`Water.speed`")), "{:?}", (&lost.notes, &lost.refusal));
        assert!(a.apply(&c, tx(next("// 2")), &dry).unwrap().notes.is_empty(), "it keeps them all");
        let sim = simulates(&a, w, 8, 20);
        let o = a.apply(&c, tx(next("// 2")), &ApplyOpts::default()).unwrap();
        let w = sim.join().unwrap();
        assert_eq!((o.status, o.scripts.len()), (Status::Accepted, 1), "{:?}", o.refusal);
        assert_eq!(o.scripts[&named.id].version, crate::world::version_text(&w.idle_scripts()[&asset].version));
        let turn = |path: &str| {
            let set = json!([{"op": "set", "id": path, "field": "Transform.rotation_deg", "value": [0, 90, 0]}]);
            a.apply(&c, tx(set), &dry).unwrap().refusal.map(|f| f.code)
        };
        assert_eq!(turn("/Table"), None, "she had read it as it was");
        assert_eq!(turn("/Table/Lamp"), Some(RefusalCode::StaleVersion), "she never saw what Bob did");
        JOINING.with(|x| x.set(false));
    }

    /// The shader guide's way to change one object alone: it gets a shader of its own and then its values, and the other
    /// object that uses the old one keeps it.
    #[test]
    fn one_object_alone_gets_another_shader_as_the_guide_says() {
        use pe_world::components::Material;
        use pe_world::components::ids::MATERIAL;
        use pe_world::edit::{Op, Row, Target};
        use pe_world::script::{Author, Kind};
        const OLD: [u8; 32] = [7; 32];
        let mut made = None;
        let a = api_with(|w| {
            let block = Reads::default().read("Water", "// 1").unwrap();
            let source = w.blobs().put(&block);
            let desc = pe_world::shader::Shader::read(&block).unwrap().component(&OLD, &Hash(source.hash));
            w.add_idle_script(OLD, source, Kind::Shader, &[desc], &[], None, Author::LOGIC).unwrap();
            let water = w.idle_scripts()[&OLD].components[0];
            for (n, speed) in [(10, 2.0f32), (20, 3.0)] {
                w.insert(id(n), Material { shader: OLD, ..Material::default() }).unwrap();
                let row = Row { component: water, instance: 0, bytes: speed.to_le_bytes().to_vec() };
                world_op(w, ALICE, 40 + n as u8, vec![Op::SetRow { id: Target::Existing(id(n)), row }]);
            }
            made = Some((w.clone(), water));
        });
        let (w, water) = made.unwrap();
        let a = Arc::new(a.with_shaders(Arc::new(Reads::default())));
        let c = caller(&[Scope::Read, Scope::Edit]);
        let live = |w, at, seq, ops| {
            let sim = simulates(&a, w, at, seq);
            let o = a.apply(&c, tx(ops), &ApplyOpts::default()).unwrap();
            assert_eq!(o.status, Status::Accepted, "{:?}", o.refusal);
            sim.join().unwrap()
        };
        let w = live(
            w,
            5,
            9,
            json!([
                {"op": "shader", "id": "$mine", "name": "MyWater", "source": "// mine"},
                {"op": "remove", "id": "/Table", "component": "Water"},
                {"op": "set", "id": "/Table", "field": "Material.shader", "value": "$mine"}
            ]),
        );
        let (mine, new) =
            w.idle_scripts().iter().find(|(a, _)| **a != OLD).map(|(a, i)| (*a, i.components[0])).unwrap();
        let add = json!([{"op": "add", "id": "/Table", "component": "MyWater", "fields": {"speed": 2.0}}]);
        let s = live(w, 8, 20, add).snapshot(CoreFrame(8));
        for (n, shader, has, hasnt, speed) in [(10, mine, new, water, 2.0f32), (20, OLD, water, new, 3.0)] {
            assert_eq!(s.raw_row(id(n), MATERIAL).unwrap()[..32], shader, "{n}");
            assert_eq!(s.raw_row(id(n), has), Some(&speed.to_le_bytes()[..]), "{n}");
            assert_eq!(s.raw_row(id(n), hasnt), None, "{n}");
        }
    }

    /// A shader the world has: its inputs are the fields of its component, by its bare name on the object whose material names
    /// it; its id is read as it is written; and a later version keeps its name.
    #[test]
    fn a_shaders_inputs_are_set_like_any_field() {
        use pe_world::components::Material;
        use pe_world::script::{Author, Kind};
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let mut script = [0; 32];
        let a = api_with(|w| {
            script = with_script(w, true);
            let block = Reads::default().read("Water", "// 1").unwrap();
            let source = w.blobs().put(&block);
            let desc = pe_world::shader::Shader::read(&block).unwrap().component(&[7; 32], &Hash(source.hash));
            w.add_idle_script([7; 32], source, Kind::Shader, &[desc], &[], None, Author::LOGIC).unwrap();
            w.insert(id(10), Material { shader: [7; 32], ..Material::default() }).unwrap();
        })
        .with_shaders(Arc::new(Reads::default()))
        .with_builds(Arc::new(Passes(Default::default())));
        let water = crate::resolve::asset_text(&[7; 32]);
        let add = |on: &str| json!([{"op": "add", "id": on, "component": "Water", "fields": {"speed": 2.0}}]);
        assert_eq!(a.apply(&c, tx(add("/Table")), &dry).unwrap().status, Status::Accepted);
        let o = a.apply(&c, tx(add("/Table/Lamp")), &dry).unwrap();
        assert!(o.refusal.unwrap().message.contains("Material.shader"));
        let fields = Some(vec!["*".into()]);
        let q = Query { select: Some(Selector::Name("Table".into())), fields, ..Default::default() };
        let found = a.query(&c, &q).unwrap();
        assert_eq!(found.objects[0].components["Material"]["shader"], json!(water));
        // Whoever looks at the object reads why its shader isn't seen here.
        assert_eq!(found.objects[0].shader_not_drawn.as_deref(), Some("it is too slow here"));
        let lamp = Query { select: Some(Selector::Name("Lamp".into())), ..Default::default() };
        let lamp = a.query(&c, &lamp).unwrap().objects.remove(0);
        assert_eq!(lamp.shader_not_drawn, None);
        assert!(serde_json::to_value(&lamp).unwrap().get("shader_not_drawn").is_none(), "left out");

        let next = |id: &str, op: &str| tx(json!([{"op": op, "id": id, "source": "// 2"}]));
        let o = a.apply(&c, next(&water, "shader"), &dry).unwrap();
        assert_eq!(o.status, Status::Accepted, "{:?}", o.refusal);
        assert!(o.scripts.contains_key(&water));
        // One is no version of the other.
        for (id, op) in [(water, "code"), (crate::resolve::asset_text(&script), "shader")] {
            assert_eq!(a.apply(&c, next(&id, op), &dry).unwrap().refusal.unwrap().code, RefusalCode::Invalid);
        }
    }

    /// A build port whose builds pass and whose `order_notes` gives one line, recording the `replaces` it got.
    struct Notes(Passes, Mutex<Vec<Option<[u8; 32]>>>);
    impl Builds for Notes {
        fn build(&self, archive: &[u8], deadline: Instant) -> Result<crate::builds::Built, BuildRefused> {
            self.0.build(archive, deadline)
        }
        fn order_notes(
            &self,
            _built: &crate::builds::Built,
            replaces: Option<[u8; 32]>,
            _inputs: &pe_seams::replica::OrderInputs,
            _snap: &WorldSnapshot,
        ) -> Vec<pe_seams::world_api::Diagnostic> {
            self.1.lock().unwrap().push(replaces);
            vec![order_line()]
        }
    }

    fn order_line() -> pe_seams::world_api::Diagnostic {
        pe_seams::world_api::Diagnostic {
            kind: pe_seams::world_api::DiagnosticKind::Order,
            severity: pe_seams::world_api::Severity::Warning,
            message: "Light.intensity: this script's pulse runs later, so its write can hide a:09090909.set's.".into(),
            file: None,
            line: None,
            column: None,
            code: None,
        }
    }

    /// A build port whose builds pass and whose `order_notes` finds the script in a circle of calls.
    struct Circles(Passes);
    impl Builds for Circles {
        fn build(&self, archive: &[u8], deadline: Instant) -> Result<crate::builds::Built, BuildRefused> {
            self.0.build(archive, deadline)
        }
        fn order_notes(
            &self,
            _: &crate::builds::Built,
            _: Option<[u8; 32]>,
            _: &pe_seams::replica::OrderInputs,
            _: &WorldSnapshot,
        ) -> Vec<pe_seams::world_api::Diagnostic> {
            use pe_seams::world_api::{DiagnosticKind, Severity};
            let circle = pe_seams::world_api::Diagnostic {
                kind: DiagnosticKind::Manifest,
                severity: Severity::Error,
                message: "a circle of calls".into(),
                ..order_line()
            };
            vec![order_line(), circle]
        }
    }

    /// A check that ends in an error refuses the commit, dry and live, and says why; code_check isn't `ok` (logic.md
    /// 3.8: a circle of scripts calling each other).
    #[test]
    fn a_commit_whose_checks_find_an_error_is_refused() {
        let c = caller(&[Scope::Read, Scope::Edit]);
        let a = api().with_builds(Arc::new(Circles(Passes(Default::default()))));
        for opts in [
            ApplyOpts { mode: Mode::DryRun, ..Default::default() },
            ApplyOpts { wait: Wait::None, ..Default::default() },
        ] {
            let o = a.apply(&c, tx(json!([{"op": "code", "id": "$s", "source": "pub fn s() {}"}])), &opts).unwrap();
            let f = o.refusal.expect("refused");
            assert_eq!((o.status, f.code, f.op), (Status::Refused, RefusalCode::Compile, Some(0)));
            assert_eq!(f.details.unwrap()["diagnostics"][1]["message"], "a circle of calls");
        }
        let check = CodeCheck { source: "pub fn s() {}".into(), target: None };
        let d = a.code_check(&c, &check, Instant::now() + Duration::from_secs(5)).unwrap();
        assert!(!d.ok && d.diagnostics.contains(&order_line()), "{d:?}");
    }

    /// S6 v1.17 (api.md 7): a `code` change's `order` lines, from the build port, are on apply's answer, dry run and
    /// live, with the replaced script's id (none for a new script). code_check passes its `target`, and a bad one is
    /// an argument error before any build.
    #[test]
    fn a_code_change_and_code_check_carry_the_order_lines() {
        let c = caller(&[Scope::Read, Scope::Edit]);
        let mut asset = [0; 32];
        let n = Arc::new(Notes(Passes(Default::default()), Default::default()));
        let a = api_with(|w| asset = with_script(w, true)).with_builds(n.clone());
        let id = crate::resolve::asset_text(&asset);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let live = ApplyOpts { wait: Wait::None, ..Default::default() };
        let o = a.apply(&c, tx(json!([{"op": "code", "id": "$s", "source": "pub fn s() {}"}])), &dry).unwrap();
        assert_eq!((o.status, o.diagnostics), (Status::Accepted, vec![order_line()]), "{:?}", o.refusal);
        let o = a.apply(&c, tx(json!([{"op": "code", "id": id, "source": "// v2"}])), &live).unwrap();
        assert_eq!((o.status, o.diagnostics), (Status::Queued, vec![order_line()]), "{:?}", o.refusal);
        assert_eq!(*n.1.lock().unwrap(), [None, Some(asset)], "a new script, then the existing one");
        let soon = || Instant::now() + Duration::from_secs(5);
        let check = CodeCheck { source: "pub fn f() {}".into(), target: Some(id.clone()) };
        let d = a.code_check(&c, &check, soon()).unwrap();
        assert!(d.ok && d.diagnostics.contains(&order_line()), "{d:?}");
        assert_eq!(n.1.lock().unwrap().last(), Some(&Some(asset)));
        let builds = n.0.0.load(std::sync::atomic::Ordering::SeqCst);
        let bad = CodeCheck { source: "pub fn f() {}".into(), target: Some("a:zz".into()) };
        let e = a.code_check(&c, &bad, soon()).unwrap_err();
        assert_eq!((e.code, e.field.as_deref()), (ErrorCode::InvalidArgument, Some("target")), "{e:?}");
        assert_eq!(n.0.0.load(std::sync::atomic::Ordering::SeqCst), builds, "no build for a bad target");
    }

    /// app.md 4: while a join this machine admitted is in flight, a live script commit is `unavailable` before any
    /// build; a dry run and code_check still answer, other changes go ahead, and once the join ends the commit does.
    #[test]
    fn a_script_commit_waits_out_a_join() {
        let c = caller(&[Scope::Read, Scope::Edit]);
        let b = Arc::new(Passes(Default::default()));
        let a = api().with_builds(b.clone());
        let code = || tx(json!([{"op": "code", "id": "$spin", "source": "pub fn spin() {}"}]));
        let live = ApplyOpts { wait: Wait::None, ..Default::default() };
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        JOINING.with(|x| x.set(true));
        let e = a.apply(&c, code(), &live).unwrap_err();
        assert_eq!(e.code, ErrorCode::Unavailable, "{e:?}");
        assert!(e.message.contains("joining"), "{}", e.message);
        assert_eq!(b.0.load(std::sync::atomic::Ordering::SeqCst), 0, "nothing built");
        assert!(a.queue.is_empty(), "nothing submitted");
        assert_eq!(a.apply(&c, code(), &dry).unwrap().status, Status::Accepted);
        let check = CodeCheck { source: "pub fn f() {}".into(), target: None };
        assert!(a.code_check(&c, &check, Instant::now() + Duration::from_secs(5)).is_ok());
        let cup = tx(json!([{"op": "create", "parent": "/Table", "name": "Cup"}]));
        assert_eq!(a.apply(&c, cup, &live).unwrap().status, Status::Queued, "only scripts wait");
        JOINING.with(|x| x.set(false));
        assert_eq!(a.apply(&c, code(), &live).unwrap().status, Status::Queued);
    }

    #[test]
    fn an_active_script_is_committed_on_its_version_and_attached_by_its_tag() {
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let mut asset = [0; 32];
        let a = api_with(|w| asset = with_script(w, true)).with_builds(Arc::new(Passes(Default::default())));
        let id = crate::resolve::asset_text(&asset);
        // A new version, attached to the table in the same change: the current version's tag.
        let o =
            a.apply(&c, tx(json!([{"op": "code", "id": id, "source": "// v2", "attach": ["/Table"]}])), &dry).unwrap();
        assert_eq!(o.status, Status::Accepted, "{:?}", o.refusal);
        assert!(o.scripts.contains_key(&id));
        // On a stale base, `stale_version`, with the current version.
        let old = crate::world::version_text(&pe_seams::Version { entry: EntryRef(Hash([5; 32])), op: 1 });
        let stale = json!([{"op": "code", "id": id, "source": "// v3", "if_version": old}]);
        let f = a.apply(&c, tx(stale), &dry).unwrap().refusal.unwrap();
        assert_eq!(f.code, RefusalCode::StaleVersion, "{f:?}");
        let attach = json!([{"op": "attach", "script": id, "to": ["/Table", "/Table/Lamp"], "mode": "linked"}]);
        let o = a.apply(&c, tx(attach), &dry).unwrap();
        assert_eq!((o.status, o.count), (Status::Accepted, 2), "{:?}", o.refusal);
        // Not attached: nothing to detach.
        let detach = json!([{"op": "detach", "script": id, "from": ["/Table"]}]);
        assert_eq!(a.apply(&c, tx(detach), &dry).unwrap().refusal.unwrap().code, RefusalCode::NotFound);
        // An unknown script.
        let other = crate::resolve::asset_text(&[9; 32]);
        let o = a.apply(&c, tx(json!([{"op": "code", "id": other, "source": "// x"}])), &dry).unwrap();
        assert_eq!(o.refusal.unwrap().code, RefusalCode::NotFound);
    }

    /// A new script goes on its objects in the change that adds it, by `code`'s own `attach` or an op after it.
    #[test]
    fn a_new_script_is_attached_in_the_change_that_adds_it() {
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let a = api().with_builds(Arc::new(Passes(Default::default())));
        let code = json!({"op": "code", "id": "$s", "source": "pub fn s() {}"});
        let mut with = code.clone();
        with["attach"] = json!(["/Table", "/Table/Lamp"]);
        let attach = json!({"op": "attach", "script": "$s", "to": ["/Table", "/Table/Lamp"], "mode": "linked"});
        for ops in [json!([with]), json!([code, attach])] {
            let o = a.apply(&c, tx(ops), &dry).unwrap();
            assert_eq!((o.status, o.scripts.len()), (Status::Accepted, 1), "{:?}", o.refusal);
        }
    }

    /// Where nobody has all of the world, the script goes by itself, and the refusal says so (world-model.md 7.9).
    #[test]
    fn with_a_range_a_script_is_attached_in_a_second_change() {
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let a = api_with(pe_world::test_util::give_range).with_builds(Arc::new(Passes(Default::default())));
        let code = json!({"op": "code", "id": "$s", "source": "pub fn s() {}"});
        let mut with = code.clone();
        with["attach"] = json!(["/Table"]);
        let f = a.apply(&c, tx(json!([with])), &dry).unwrap().refusal.expect("it is refused");
        assert!(f.next.is_some_and(|n| n.contains("a second change")), "{}", f.message);
        let o = a.apply(&c, tx(json!([code])), &dry).unwrap();
        assert_eq!(o.status, Status::Accepted, "{:?}", o.refusal);
    }

    #[test]
    fn a_first_version_is_attached_while_it_waits() {
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let mut asset = [0; 32];
        let a = api_with(|w| asset = with_script(w, false));
        let id = crate::resolve::asset_text(&asset);
        let attach = json!([{"op": "attach", "script": id, "to": ["/Table"], "mode": "linked"}]);
        let o = a.apply(&c, tx(attach), &dry).unwrap();
        assert_eq!((o.status, o.count), (Status::Accepted, 1), "{:?}", o.refusal);
    }

    fn caller(scopes: &[Scope]) -> Caller {
        Caller {
            connection: ConnectionId(1),
            principal: "claude".into(),
            member: ALICE.into(),
            scopes: scopes.iter().copied().collect::<BTreeSet<_>>(),
            producer: Producer {
                kind: ProducerKind::Agent,
                harness: Some("test".into()),
                principal: None,
                requested_by: None,
            },
            confirm: false,
        }
    }

    fn tx(ops: serde_json::Value) -> Transaction {
        serde_json::from_value(json!({ "label": "t", "ops": ops })).unwrap()
    }

    /// An engine component's old name is never read as one nothing has: a query, a selector and a write each say what to
    /// use instead. `schema` does too.
    #[test]
    fn an_old_component_name_is_answered_with_the_new_one() {
        let a = api();
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let has = |t: &str| {
            Selector::All(vec![Selector::Under(pe_seams::world_api::ObjRef("/Table".into())), Selector::Has(t.into())])
        };
        for (q, arg, says) in [
            (Query { select: Some(has("Shape")), ..Default::default() }, "where", "Collider for what's solid"),
            (Query { fields: Some(vec!["Appearance.base".into()]), ..Default::default() }, "fields", "now Standard"),
        ] {
            let e = a.query(&c, &q).unwrap_err();
            assert_eq!(e.field.as_deref(), Some(arg));
            assert!(e.message.contains(says), "{}", e.message);
        }
        assert!(a.query(&c, &Query { select: Some(has("Collider")), ..Default::default() }).is_ok());
        for op in [
            json!({"op": "set", "id": "/Table", "field": "Shape.size", "value": [1, 1, 1]}),
            json!({"op": "delete", "where": {"has": "Shape"}, "max": 5}),
            json!({"op": "add", "id": "/Table", "component": "Shape@engine"}),
        ] {
            let f = a.apply(&c, tx(json!([op])), &dry).unwrap().refusal.expect("refused");
            assert_eq!(f.code, RefusalCode::Invalid);
            assert!(f.message.contains("Collider for what's solid"), "{}", f.message);
        }
        let q = pe_seams::world_api::SchemaQuery { type_name: Some("Picture".into()), ..Default::default() };
        assert!(a.schema(&c, &q).unwrap_err().message.contains("Renderer with a flat mesh"));
    }

    /// An applied change's notes reach its outcome.
    #[test]
    fn an_outcome_carries_the_change_s_notes() {
        let a = api();
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let wall = json!([{"op": "create", "parent": "/Table", "name": "Wall", "components": {"Collider": {}}}]);
        let o = a.apply(&c, tx(wall), &dry).unwrap();
        assert_eq!((o.status, o.notes.len()), (Status::Accepted, 1), "{o:?}");
    }

    #[test]
    fn query_reads_pe_world_and_records_versions() {
        let a = api();
        let c = caller(&[Scope::Read]);
        let q = Query { select: Some(Selector::Name("Lamp".into())), ..Default::default() };
        let r = a.query(&c, &q).unwrap();
        assert_eq!(r.objects.len(), 1);
        assert_eq!(r.objects[0].name, "Lamp");
        let t = a.table(c.connection);
        assert!(t.lock().unwrap().get(&id(20).into()).is_some());
    }

    #[test]
    fn apply_dry_runs_and_refuses_what_it_should() {
        let a = api();
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let o =
            a.apply(&c, tx(json!([{"op": "create", "as": "$cup", "parent": "/Table", "name": "Cup"}])), &dry).unwrap();
        assert!(o.dry_run);
        assert_eq!(o.status, Status::Accepted, "{:?}", o.refusal);
        assert!(o.created.contains_key("$cup"));
        // A resolve refusal comes back as a refused outcome, not an error.
        let o = a.apply(&c, tx(json!([{"op": "delete", "id": "/Nope"}])), &dry).unwrap();
        assert_eq!(o.refusal.map(|f| f.code), Some(RefusalCode::NotFound));
        // A read-only token can't apply at all.
        assert_eq!(a.apply(&caller(&[Scope::Read]), tx(json!([])), &dry).unwrap_err().code, ErrorCode::Forbidden);
    }

    #[test]
    fn a_live_change_is_checked_queued_and_given_its_entry() {
        let a = Arc::new(api());
        let c = caller(&[Scope::Edit]);
        // Refused against the base: answered at once, never queued.
        let o = a.apply(&c, tx(json!([{"op": "delete", "id": "/Nope"}])), &ApplyOpts::default()).unwrap();
        assert_eq!((o.status, o.dry_run), (Status::Refused, false));
        assert!(a.queue.is_empty());
        // Without waiting: queued, no id yet.
        let none = ApplyOpts { wait: Wait::None, ..Default::default() };
        let o = a.apply(&c, tx(json!([{"op": "create", "parent": "/Table", "name": "Cup"}])), &none).unwrap();
        assert_eq!((o.status, o.change, o.dry_run), (Status::Queued, None, false));
        assert!(o.created.is_empty(), "provisional ids aren't reported for a live change");
        // Waiting: the simulation thread drains it, settles the entry agreement gave it, steps it, and the
        // publication's change record reaches the log.
        let (q, log) = (a.queue.clone(), a.log.clone());
        let entry = EntryRef(Hash([3; 32]));
        let sim = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut settled = 0;
            while settled < 2 && Instant::now() < deadline {
                for (t, s) in q.drain(4) {
                    assert_eq!(s.base, 4);
                    q.settle(
                        t,
                        Receipt::Submitted {
                            change: entry.into(),
                            frame: 5,
                            chain: pe_core::ChainId(Hash([1; 32])),
                            seq: 1,
                        },
                    );
                    let outcome = pe_seams::Outcome::Applied {
                        created: vec![id(99)],
                        overwrote: vec![],
                        notes: vec![],
                        inverse: None,
                    };
                    let step = pe_seams::StepRecord {
                        entry,
                        author: ALICE,
                        class: pe_seams::Class::Edit,
                        frame: CoreFrame(5),
                        outcome,
                        corrected: false,
                    };
                    log.record(&[step], Some(2));
                    settled += 1;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let o = a
            .apply(&c, tx(json!([{"op": "create", "parent": "/Table", "name": "Mug"}])), &ApplyOpts::default())
            .unwrap();
        sim.join().unwrap();
        assert_eq!((o.status, o.change, o.frame), (Status::Accepted, Some(entry.into()), Some(5)));
        // Refused when stepped: the refusal is mapped like a dry run's.
        let step = pe_seams::StepRecord {
            entry,
            author: ALICE,
            class: pe_seams::Class::Edit,
            frame: CoreFrame(6),
            outcome: pe_seams::Outcome::Refused { op: Some(0), reason: pe_seams::Reason::NoPermission },
            corrected: false,
        };
        a.log.record(&[step], Some(6));
        let at = pe_seams::CutRef { line: LineId(Hash([0; 32])), height: 1, frame: CoreFrame(7) };
        let head = pe_seams::ChainHead { chain: pe_core::ChainId(Hash([1; 32])), author: ALICE, seq: 1, entry };
        a.log.confirm_cut(&pe_seams::Cut { at, heads: vec![head] }, &[]);
        let f = a.log.get(entry.into()).unwrap();
        assert_eq!((f.status, f.is_final), (Status::Refused, false), "final once the final frame passes it");
        a.log.record(&[], Some(7));
        let f = a.log.get(entry.into()).unwrap();
        assert_eq!((f.status, f.is_final), (Status::Refused, true));
        // A full queue is rate_limited with a retry time.
        a.apply(&c, tx(json!([])), &none).unwrap();
        a.apply(&c, tx(json!([])), &none).unwrap();
        let e = a.apply(&c, tx(json!([])), &none).unwrap_err();
        assert_eq!(e.code, ErrorCode::RateLimited);
        assert!(e.details.unwrap()["retry_after_ms"].as_u64().is_some());
    }

    /// (api.md 5.3.2a) Once the player has left the place of a change, nothing that settles here settles it: its author hears
    /// that they left, and then how it ended, as the word of whoever told it, whose name it has. Red with the final frame of
    /// what is still here settling it: `settled`, though nobody has said so.
    #[test]
    fn a_change_left_behind_ends_by_the_word_of_who_is_there() {
        use crate::left::End;
        let settled = CoreFrame(40).0;
        let refused = End::Refused { settled, code: RefusalCode::Held, object: Some(id(20).into()) };
        for (n, end, status) in [
            (1u8, End::Counted { settled }, Status::Settled),
            (2, refused, Status::Refused),
            (3, End::Unknown, Status::Unknown),
        ] {
            let a = api();
            let c = caller(&[Scope::Read, Scope::Edit]);
            let start = a.watch(&c, &Filter::default(), None, Duration::ZERO).unwrap().cursor;
            let entry = edit_entry(200 + n, vec![]);
            let chain = ChainId(Hash([1; 32]));
            let owner = Owner { principal: c.principal.as_str().into(), op_of: [0].into(), refs: [].into() };
            a.log.track(entry.into(), chain, 1, CoreFrame(5).0, Some(owner));
            a.log.record(&[stepped(entry, ALICE, 5, applied(vec![id(99)]))], Some(4));
            assert_eq!(a.log.unsettled(), [entry]);
            a.log.told_of_left(entry, end, Some(ALICE));
            assert_eq!(a.log.get(entry.into()).unwrap().status, Status::Accepted, "nobody asked");
            a.log.leave(&[entry]);
            // What is still here settles past it, and a cut has it.
            let at = pe_seams::CutRef { line: LineId(Hash([0; 32])), height: 1, frame: CoreFrame(6) };
            let head = pe_seams::ChainHead { chain, author: ALICE, seq: 1, entry };
            a.log.confirm_cut(&pe_seams::Cut { at, heads: vec![head] }, &[]);
            a.log.record(&[stepped(entry, ALICE, 5, applied(vec![id(99)]))], Some(20));
            let f = a.log.get(entry.into()).unwrap();
            assert_eq!((f.status, f.is_final), (Status::Accepted, false));
            let heard = || {
                let w = a.watch(&c, &Filter::default(), Some(&start), Duration::ZERO).unwrap();
                let mut left = w.mine.into_iter().filter(|o| o.left.is_some());
                let one = left.next().expect("one word of it");
                assert_eq!(left.count(), 0, "the last word is enough");
                (one.left.clone().unwrap(), one)
            };
            let (asked, first) = heard();
            assert_eq!((first.status, first.is_settled, asked.told_by), (Status::Accepted, false, None));
            let by = (status != Status::Unknown).then_some(ALICE);
            a.log.told_of_left(entry, end, by);
            a.log.told_of_left(entry, End::Unknown, None);
            assert_eq!(a.log.get(entry.into()).unwrap().status, status, "the first word counts");
            let (told, last) = heard();
            assert_eq!((last.status, last.is_settled), (status, true));
            assert_eq!(told.told_by.as_ref().map(|b| b.name.as_str()), by.map(|_| "Alice"));
            assert_eq!(last.refusal.as_ref().map(|f| f.code), (status == Status::Refused).then_some(RefusalCode::Held));
            if by.is_some() {
                assert_eq!(last.settled_frame, settled);
                assert!(told.message.contains("Alice's game says"), "{}", told.message);
            }
        }
    }

    // chunks-reviewer's Low on c322084e: a change nobody waits for is still decided by the final cuts.
    #[test]
    fn a_change_applied_without_waiting_is_still_decided_by_the_cut() {
        let a = api();
        let c = caller(&[Scope::Edit]);
        let none = ApplyOpts { wait: Wait::None, ..Default::default() };
        a.apply(&c, tx(json!([{"op": "create", "parent": "/Table", "name": "Cup"}])), &none).unwrap();
        let entry = EntryRef(Hash([4; 32]));
        let chain = pe_core::ChainId(Hash([1; 32]));
        for (t, _) in a.queue.drain(4) {
            a.queue.settle(t, Receipt::Submitted { change: entry.into(), frame: 5, chain, seq: 3 });
        }
        let outcome =
            pe_seams::Outcome::Applied { created: vec![id(99)], overwrote: vec![], notes: vec![], inverse: None };
        let step = pe_seams::StepRecord {
            entry,
            author: ALICE,
            class: pe_seams::Class::Edit,
            frame: CoreFrame(5),
            outcome,
            corrected: false,
        };
        a.log.record(&[step], None);
        let at = pe_seams::CutRef { line: LineId(Hash([0; 32])), height: 1, frame: CoreFrame(6) };
        let head = pe_seams::ChainHead { chain, author: ALICE, seq: 3, entry };
        a.log.confirm_cut(&pe_seams::Cut { at, heads: vec![head] }, &[]);
        a.log.record(&[], Some(6));
        assert_eq!(a.log.get(entry.into()).unwrap().status, Status::Settled);
    }

    // ---- watch (api.md 5.4) ----

    fn edit_entry(e: u8, ops: Vec<pe_world::edit::Op>) -> EntryRef {
        let entry = EntryRef(Hash([e; 32]));
        let t = pe_world::edit::Transaction {
            inline: vec![],
            actor: pe_world::edit::Actor::Agent { harness: "test".into(), principal: ALICE, requested_by: None },
            label: Some("t".into()),
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        EDITS.with(|m| m.borrow_mut().insert(entry, t));
        entry
    }

    fn stepped(entry: EntryRef, author: MemberKey, frame: u64, outcome: pe_seams::Outcome) -> pe_seams::StepRecord {
        pe_seams::StepRecord {
            entry,
            author,
            class: pe_seams::Class::Edit,
            frame: CoreFrame(frame),
            outcome,
            corrected: false,
        }
    }

    fn applied(created: Vec<pe_core::ObjectId>) -> pe_seams::Outcome {
        pe_seams::Outcome::Applied { created, overwrote: vec![], notes: vec![], inverse: None }
    }

    /// The friend test's plane (pe-world `preset::plane_on`): each of its templates spawns under `/Spawned` with one
    /// `create` (which needs a `name`), the box stack's five bodies included; `world_schema` lists the four (@xr-eng's
    /// spawn buttons).
    #[test]
    fn the_plane_s_templates_spawn_under_spawned_with_one_create_each() {
        use pe_world::preset::plane_names as n;
        let line = pe_core::LineId(Hash([7; 32]));
        let mut w = pe_world::preset::plane_on(line, 5, BlobStore::default(), Pos::ORIGIN);
        w.set_member(ALICE, perm::EDITOR | perm::ADMIN);
        w.set_frame(CoreFrame(4));
        let a = Api::new(
            Src(Mutex::new(w.snapshot(CoreFrame(4)))),
            Arc::new(EditQueue::new(2, || {})),
            Arc::new(ChangeLog::new()),
        );
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let pe_seams::world_api::Schema::List { templates, .. } = a.schema(&c, &Default::default()).unwrap() else {
            panic!("a list")
        };
        let names: Vec<String> = templates.iter().map(|t| t.name.clone()).collect();
        // The heavy templates follow the four (@world-model's world/ft-body, the friend test 11-27), then the
        // mid-weight ones (after the 11-27 test).
        let all = [n::BOX, n::SPHERE, n::CAPSULE, n::STACK, n::BIG_CRATE, n::PLATFORM, n::SLAB];
        assert_eq!(names, [&all[..], &[n::SACK, n::BARREL, n::LOW_CRATE]].concat());
        let heavy =
            [(n::BIG_CRATE, 1), (n::PLATFORM, 1), (n::SLAB, 1), (n::SACK, 1), (n::BARREL, 1), (n::LOW_CRATE, 1)];
        let four = [(n::BOX, 1), (n::SPHERE, 1), (n::CAPSULE, 1), (n::STACK, 1 + n::STACK_BOXES)];
        for (template, objects) in four.into_iter().chain(heavy) {
            let spawn =
                tx(json!([{"op": "create", "template": template, "name": template, "parent": "/Spawned", "as": "$s",
                "components": {"Transform": {"position": {"offset": [0.5, 1.0, -0.5], "relative_to": "parent"}}}}]));
            let o = a.apply(&c, spawn, &dry).unwrap();
            assert_eq!((o.status, o.count), (Status::Accepted, objects as u64), "{template}: {:?}", o.refusal);
            assert!(o.created.contains_key("$s"), "{template}");
        }
    }

    /// api.md 5.3.1a (My Domain's take-out): each starter object of the home inserts as one change, its whole subtree
    /// included, placed by its `Transform` write; into the plane too, which has no `Starter` component (the row is
    /// left out there); and content the domain can't hold, or that isn't one top-level object, is refused `invalid`.
    #[test]
    fn content_inserts_as_new_objects_and_what_a_domain_cant_hold_is_refused() {
        use pe_world::content::{Builder, Content};
        let starter = pe_world::preset::home::starter();
        let home = pe_world::preset::home::home_on(
            pe_core::LineId(Hash([8; 32])),
            5,
            BlobStore::default(),
            Pos::ORIGIN,
            &Content::default(),
        )
        .unwrap();
        let plane = pe_world::preset::plane_on(pe_core::LineId(Hash([7; 32])), 5, BlobStore::default(), Pos::ORIGIN);
        let c = caller(&[Scope::Read, Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        for (label, mut w, parent) in [("home", home.world, None), ("plane", plane, Some("/Spawned"))] {
            let put_op = |content: String, extra: serde_json::Value| {
                let mut op = json!({"op": "insert", "content": content});
                match parent {
                    Some(p) => op["parent"] = json!(p),
                    None => op["root"] = json!(true),
                }
                if let serde_json::Value::Object(m) = extra {
                    op.as_object_mut().unwrap().extend(m);
                }
                tx(json!([op]))
            };
            w.set_member(ALICE, perm::EDITOR | perm::ADMIN);
            w.set_frame(CoreFrame(4));
            let a = Api::new(
                Src(Mutex::new(w.snapshot(CoreFrame(4)))),
                Arc::new(EditQueue::new(2, || {})),
                Arc::new(ChangeLog::new()),
            );
            for top in starter.tops() {
                let one = starter.subtree(top, None).unwrap();
                let put = put_op(
                    one.to_text(),
                    json!({"as": "$t", "components": {"Transform": {"position":
                        {"offset": [0.0, 1.0, -0.5], "relative_to": "world_origin"}}}}),
                );
                let o = a.apply(&c, put, &dry).unwrap();
                assert_eq!((o.status, o.count), (Status::Accepted, one.items.len() as u64), "{label}: {:?}", o.refusal);
                assert!(o.created.contains_key("$t"), "{label}");
            }
            // Two top-level objects in one insert.
            let two = put_op(starter.to_text(), json!({}));
            let o = a.apply(&c, two, &dry).unwrap();
            assert_eq!(o.refusal.map(|r| r.code), Some(RefusalCode::Invalid), "{label}");
            // Not content at all.
            let junk = put_op("pe1c:00".into(), json!({}));
            assert_eq!(a.apply(&c, junk, &dry).unwrap().refusal.map(|r| r.code), Some(RefusalCode::Invalid));
            // `null` turns physics off only in a create: an insert's components add or drop no rows.
            let top = starter.tops().next().unwrap();
            let off = put_op(starter.subtree(top, None).unwrap().to_text(), json!({"components": {"Body": null}}));
            let o = a.apply(&c, off, &dry).unwrap();
            assert_eq!(o.refusal.as_ref().map(|r| r.code), Some(RefusalCode::Invalid), "{label}: {o:?}");
            assert!(o.refusal.unwrap().message.contains("can't be null"), "{label}");
        }
        // A folder can't go into the plane: it has no `Folder` component.
        let mut b = Builder::default();
        b.top(
            &[pe_world::edit::Row {
                component: pe_world::components::ids::FOLDER,
                instance: 0,
                bytes: bytemuck::bytes_of(&pe_world::components::Folder::default()).to_vec(),
            }],
            "Crate",
        );
        let folder = b.finish();
        let mut w = pe_world::preset::plane_on(pe_core::LineId(Hash([7; 32])), 5, BlobStore::default(), Pos::ORIGIN);
        w.set_member(ALICE, perm::EDITOR | perm::ADMIN);
        let a = Api::new(
            Src(Mutex::new(w.snapshot(CoreFrame(0)))),
            Arc::new(EditQueue::new(2, || {})),
            Arc::new(ChangeLog::new()),
        );
        let put = tx(json!([{"op": "insert", "content": folder.to_text(), "parent": "/Spawned"}]));
        let o = a.apply(&c, put, &dry).unwrap();
        assert_eq!(o.refusal.as_ref().map(|r| r.code), Some(RefusalCode::Invalid), "{o:?}");
    }

    /// (api.md 4.2) A delete takes along what is under the object, so it's refused if somebody else has put something there
    /// since the caller read it, or taken something out; the object's own version doesn't tell. What the caller put there
    /// and took out itself doesn't count, whatever it was: made, copied, moved in or out, deleted. Red without the mark of
    /// the children (Bob's cup goes with the table) and without the caller's own part (her own cup makes it stale),
    /// and with a deleted lamp's place asked of the world only when it is needed, minutes later.
    #[test]
    fn a_delete_takes_along_only_what_its_author_knows_of() {
        use pe_world::edit::{Op, Target as T};
        let me = caller(&[Scope::Read, Scope::Edit]);
        const NOBODY: MemberKey = MemberKey([0; 32]);
        // The table with a lamp, as read at frame 4, and then what has been done to it, by whom. Nobody: minutes pass.
        let deleted_after = |edits: &[(MemberKey, Op)]| {
            let mut w = table_and_lamp(None);
            let shelf = (id(60), id(61));
            for (n, parent) in [(shelf.0, None), (shelf.1, Some(shelf.0))] {
                let v = pe_seams::Version { entry: EntryRef(Hash([60; 32])), op: 0 };
                w.create(n, parent, ALICE, v).unwrap();
            }
            w.set_frame(CoreFrame(4));
            let queue = Arc::new(EditQueue::new(2, || {}));
            let a = Api::new(Src(Mutex::new(w.snapshot(CoreFrame(4)))), queue, Arc::new(ChangeLog::new()));
            let table = Query { select: Some(Selector::Name("Table".into())), ..Default::default() };
            a.query(&me, &table).unwrap();
            let mut at = 5;
            for (n, (who, op)) in edits.iter().enumerate() {
                if *who == NOBODY {
                    at += 100_000;
                    w.set_frame(CoreFrame(at));
                    w.end_frame(CoreFrame(at));
                } else {
                    let entry = edit_entry(100 + n as u8, vec![op.clone()]);
                    let t = EDITS.with(|m| m.borrow()[&entry].clone());
                    // Nobody's agent acts for somebody else.
                    let t = pe_world::edit::Transaction { actor: pe_world::edit::Actor::Person, ..t };
                    let chain = ChainId(Hash([1; 32]));
                    let draft = Draft { line: LineId(Hash([0; 32])), author: *who, chain, seq: n as u64 };
                    let (outcome, after) = w.dry_run_draft_state(CoreFrame(at), &draft, &t);
                    assert!(matches!(outcome, pe_seams::Outcome::Applied { .. }), "{op:?}: {outcome:?}");
                    w = after;
                    let owner = Owner { principal: me.principal.as_str().into(), op_of: [0].into(), refs: [].into() };
                    a.log.track(entry.into(), chain, n as u64, at, (*who == ALICE).then_some(owner));
                    a.log.record(&[stepped(entry, *who, at, outcome)], Some(4));
                }
                at += 1;
                w.set_frame(CoreFrame(at));
                a.src.publish(w.snapshot(CoreFrame(4)));
                // As pe-app does after each publication.
                a.log.place(&a.src.latest(), &|e| a.src.edit(e));
            }
            let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
            let o = a.apply(&me, tx(json!([{"op": "delete", "id": "/Table"}])), &dry).unwrap();
            o.refusal.map(|f| (f.code, f.message))
        };
        let (table, lamp, jug) = (T::Existing(id(10)), T::Existing(id(20)), T::Existing(id(61)));
        let make = Op::Create { new: 0, parent: table, index: None, rows: vec![] };
        let put_in = Op::Reparent { id: jug, parent: table, index: None, keep_world: false };
        let take_out = Op::Reparent { id: lamp, parent: T::Existing(id(60)), index: None, keep_world: false };
        let clear = Op::Delete { id: lamp };
        let of = pe_world::edit::copied_mark(&[id(61)]);
        let copy = Op::Copy { source: jug, new: 0, parent: table, index: None, size: 1, of };
        let minutes = (NOBODY, clear.clone());
        assert_eq!(deleted_after(&[]), None);
        for op in [&make, &put_in, &take_out, &clear, &copy] {
            let (code, message) = deleted_after(&[(BOB, op.clone())]).unwrap_or_else(|| panic!("Bob: {op:?}"));
            assert_eq!(code, RefusalCode::StaleVersion, "{op:?}");
            assert!(message.starts_with("Someone put something under this object"), "{message}");
            assert_eq!(deleted_after(&[(ALICE, op.clone())]), None, "her own: {op:?}");
            assert_eq!(deleted_after(&[(ALICE, op.clone()), minutes.clone()]), None, "her own, minutes ago: {op:?}");
            let both = [(ALICE, op.clone()), (BOB, make.clone())];
            assert!(deleted_after(&both).is_some(), "hers doesn't hide his: {op:?}");
        }
        assert_eq!(deleted_after(&[(ALICE, put_in.clone()), (ALICE, take_out), (ALICE, make)]), None);
        // She takes her delete back. A jug she brought back on the shelf stays Bob's doing when he puts it on the table.
        let back = |o: u128| (ALICE, Op::Undelete { id: id(o) });
        assert_eq!(deleted_after(&[(ALICE, clear), back(20)]), None);
        let jug_back = [(ALICE, Op::Delete { id: jug }), back(61)];
        assert_eq!(deleted_after(&jug_back), None);
        assert!(deleted_after(&[&jug_back[..], &[(BOB, put_in)]].concat()).is_some());
        // What changes no child of it is no matter.
        assert_eq!(deleted_after(&[(BOB, Op::Create { new: 0, parent: lamp, index: None, rows: vec![] })]), None);
    }

    /// api.md 4.2 and 5.3.2: an accepted change reports the objects it changed with the versions it left, and those
    /// enter the caller's table, so the caller's next op on the same object, without a fresh read, isn't refused as
    /// stale for the caller's own change (the self-test's step 6: attach a script to the Lamp, then replace its Light).
    #[test]
    fn a_callers_own_change_updates_its_table_and_reports_what_it_changed() {
        let a = Arc::new(api());
        let c = caller(&[Scope::Read, Scope::Edit]);
        let lamp = Query { select: Some(Selector::Name("Lamp".into())), ..Default::default() };
        let read = a.query(&c, &lamp).unwrap().objects[0].version.clone();
        let entry = EntryRef(Hash([3; 32]));
        let left = pe_seams::Version { entry, op: 0 };
        // The simulation thread steps it at frame 5 and publishes the Lamp at the version the entry left; the Table
        // is a candidate nowhere, and stays at its own version. As pe-replica labels them, the snapshot of frame 5 is
        // the state before frame 5's step, and the one holding it is frame 6's.
        let sim = {
            let a = a.clone();
            std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(5);
                while Instant::now() < deadline {
                    if let Some((t, _)) = a.queue.drain(4).into_iter().next() {
                        let chain = pe_core::ChainId(Hash([1; 32]));
                        a.queue.settle(t, Receipt::Submitted { change: entry.into(), frame: 5, chain, seq: 1 });
                        // The change log hears of the step before pe-app publishes the snapshot holding it, while
                        // the latest is still frame 5's, as in pe-app (T2's runs, 2026-11-21 and 11-29): the answer
                        // waits for frame 6 rather than miss what it changed.
                        let mut w = table_and_lamp(None);
                        w.set_frame(CoreFrame(5));
                        a.src.publish(w.snapshot(CoreFrame(4)));
                        a.log.record(&[stepped(entry, ALICE, 5, applied(vec![]))], Some(4));
                        std::thread::sleep(Duration::from_millis(50));
                        let mut w = table_and_lamp(Some(left));
                        w.set_frame(CoreFrame(6));
                        a.src.publish(w.snapshot(CoreFrame(5)));
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                panic!("nothing was submitted");
            })
        };
        let turn = |deg: i32| {
            tx(json!([{"op": "set", "id": "/Table/Lamp", "field": "Transform.rotation_deg",
                                         "value": [0, deg, 0]}]))
        };
        let o = a.apply(&c, turn(90), &ApplyOpts::default()).unwrap();
        sim.join().unwrap();
        assert_eq!((o.status, o.change), (Status::Accepted, Some(entry.into())), "{:?}", o.refusal);
        let v = crate::world::version_text(&left);
        assert_ne!(v, read);
        assert_eq!(
            o.changed,
            vec![pe_seams::world_api::IdVersion { id: id(20).into(), version: v.clone() }],
            "the Lamp, not the Table"
        );
        assert_eq!(a.table(c.connection).lock().unwrap().get(&id(20).into()), Some(&v));
        // A later read of frame 5's snapshot (an older retained frame, or "final"), which shows the Lamp before the
        // change, doesn't put that version back.
        a.table(c.connection).lock().unwrap().saw(id(20).into(), read.clone(), 5);
        assert_eq!(a.table(c.connection).lock().unwrap().get(&id(20).into()), Some(&v));
        // The next op on the Lamp, without a fresh read: checked against the version the caller's change left.
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let o = a.apply(&c, turn(180), &dry).unwrap();
        assert_eq!(o.status, Status::Accepted, "{:?}", o.refusal);
        // Another connection that read the Lamp before the change is still refused.
        let mut other = caller(&[Scope::Read, Scope::Edit]);
        other.connection = ConnectionId(99);
        a.table(other.connection).lock().unwrap().saw(id(20).into(), read, 4);
        let f = a.apply(&other, turn(180), &dry).unwrap().refusal.map(|f| f.code);
        assert_eq!(f, Some(RefusalCode::StaleVersion));
    }

    /// A stale refusal names its winner: the change, its member, producer and label, from the change log and the
    /// winning entry (api.md 5.3.2).
    #[test]
    fn a_stale_refusal_names_the_winner() {
        let a = api();
        let c = caller(&[Scope::Read, Scope::Edit]);
        let won = edit_entry(20, vec![]);
        a.log.record(&[stepped(won, ALICE, 4, applied(vec![]))], None);
        let old = crate::world::version_text(&pe_seams::Version { entry: EntryRef(Hash([5; 32])), op: 0 });
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let del = json!([{"op": "delete", "id": "/Table/Lamp", "if_version": old}]);
        let f = a.apply(&c, tx(del), &dry).unwrap().refusal.unwrap();
        assert_eq!(f.code, RefusalCode::StaleVersion, "{f:?}");
        let w = f.winner.expect("the winner");
        assert_eq!((w.change, w.frame, w.by.member), (won.into(), 4, ALICE.into()));
        assert_eq!((w.producer.kind, w.label.as_deref()), (ProducerKind::Agent, Some("t")));
        // A winning entry this machine doesn't hold: no winner, rather than a guessed producer.
        EDITS.with(|m| m.borrow_mut().remove(&won));
        let a = api();
        a.log.record(&[stepped(EntryRef(Hash([20; 32])), ALICE, 4, applied(vec![]))], None);
        let del = json!([{"op": "delete", "id": "/Table/Lamp", "if_version": old}]);
        let f = a.apply(&c, tx(del), &dry).unwrap().refusal.unwrap();
        assert_eq!((f.code, f.winner), (RefusalCode::StaleVersion, None));
    }

    #[test]
    fn watch_follows_a_callers_own_change_from_queued_to_final() {
        let a = api();
        let c = caller(&[Scope::Read, Scope::Edit]);
        let f = Filter::default();
        let first = a.watch(&c, &f, None, Duration::ZERO).unwrap();
        assert!(first.changes.is_empty() && first.mine.is_empty(), "no cursor: now, and nothing");
        let none = ApplyOpts { wait: Wait::None, ..Default::default() };
        a.apply(&c, tx(json!([{"op": "create", "parent": "/Table", "name": "Cup", "as": "$cup"}])), &none).unwrap();
        let chain = pe_core::ChainId(Hash([1; 32]));
        let entry = edit_entry(
            4,
            vec![pe_world::edit::Op::Create {
                new: 0,
                parent: pe_world::edit::Target::Existing(id(10)),
                index: None,
                rows: vec![],
            }],
        );
        for (t, _) in a.queue.drain(4) {
            a.queue.settle(t, Receipt::Submitted { change: entry.into(), frame: 4, chain, seq: 3 });
        }
        a.log.record(&[stepped(entry, ALICE, 4, applied(vec![id(10)]))], None);
        let at = pe_seams::CutRef { line: LineId(Hash([0; 32])), height: 1, frame: CoreFrame(6) };
        let head = pe_seams::ChainHead { chain, author: ALICE, seq: 3, entry };
        a.log.confirm_cut(&pe_seams::Cut { at, heads: vec![head] }, &[]);
        a.log.record(&[], Some(6));
        let w = a.watch(&c, &f, Some(&first.cursor), Duration::ZERO).unwrap();
        let st: Vec<_> = w.mine.iter().map(|o| (o.status, o.change)).collect();
        let ch = Some(TxId::from(entry));
        assert_eq!(st, vec![(Status::Queued, ch), (Status::Accepted, ch), (Status::Settled, ch)]);
        assert_eq!(w.mine[1].created["$cup"].id, id(10).into(), "the caller's own names for what it created");
        assert_eq!(w.changes.len(), 1);
        let item = &w.changes[0];
        assert_eq!((item.by.name.as_str(), item.label.as_deref(), item.frame), ("Alice", Some("t"), 4));
        assert_eq!((item.producer.kind, item.producer.harness.as_deref()), (ProducerKind::Agent, Some("test")));
        assert_eq!(item.created.iter().map(|c| c.id).collect::<Vec<_>>(), vec![id(10).into()]);
        // Read to the end: nothing more, and the cursor stays good.
        let again = a.watch(&c, &f, Some(&w.cursor), Duration::ZERO).unwrap();
        assert!(again.changes.is_empty() && again.mine.is_empty());
        // Another caller sees the change, but not as its own.
        let mut other = caller(&[Scope::Read]);
        other.principal = "someone-else".into();
        let o = a.watch(&other, &f, Some(&first.cursor), Duration::ZERO).unwrap();
        assert_eq!((o.changes.len(), o.mine.len()), (1, 0));
    }

    /// api.md 4.2 and 5.4: a watch reports a change's versions from the first snapshot holding its step, and enters
    /// them in the caller's table at that snapshot's frame. The change log hears of a reparent stepped at frame 4
    /// while the latest snapshot is still frame 4's, from before the step; frame 5's comes 50 ms later. Read at 4, the
    /// Lamp's version would be the one before the reparent, and the caller's next op on it refused as stale.
    #[test]
    fn watch_reads_a_step_s_versions_from_the_snapshot_that_holds_it() {
        let a = Arc::new(api());
        let c = caller(&[Scope::Read, Scope::Edit]);
        let f = Filter::default();
        let first = a.watch(&c, &f, None, Duration::ZERO).unwrap().cursor;
        let lamp = Query { select: Some(Selector::Name("Lamp".into())), ..Default::default() };
        let read = a.query(&c, &lamp).unwrap().objects[0].version.clone();
        let entry = edit_entry(
            6,
            vec![pe_world::edit::Op::Reparent {
                id: pe_world::edit::Target::Existing(id(20)),
                parent: pe_world::edit::Target::Existing(id(10)),
                index: None,
                keep_world: false,
            }],
        );
        let left = pe_seams::Version { entry, op: 0 };
        a.log.record(&[stepped(entry, BOB, 4, applied(vec![]))], None);
        let sim = {
            let a = a.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                let mut w = table_and_lamp(Some(left));
                w.set_frame(CoreFrame(5));
                a.src.publish(w.snapshot(CoreFrame(4)));
            })
        };
        let w = a.watch(&c, &f, Some(&first), Duration::ZERO).unwrap();
        sim.join().unwrap();
        let v = crate::world::version_text(&left);
        assert_ne!(v, read);
        assert_eq!(w.changes.len(), 1);
        assert_eq!(
            (w.changes[0].frame, w.changes[0].reparented.clone()),
            (4, vec![pe_seams::world_api::IdVersion { id: id(20).into(), version: v.clone() }])
        );
        assert_eq!(a.table(c.connection).lock().unwrap().get(&id(20).into()), Some(&v));
        // Seen at frame 5: a later read of frame 4's snapshot, from before the reparent, doesn't put the old one back.
        a.table(c.connection).lock().unwrap().saw(id(20).into(), read, 4);
        assert_eq!(a.table(c.connection).lock().unwrap().get(&id(20).into()), Some(&v));
        // The next op on the Lamp, without a fresh read, isn't refused for the reparent.
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let turn = json!([{"op": "set", "id": "/Table/Lamp", "field": "Transform.rotation_deg", "value": [0, 90, 0]}]);
        let o = a.apply(&c, tx(turn), &dry).unwrap();
        assert_eq!(o.status, Status::Accepted, "{:?}", o.refusal);
    }

    /// One of this caller's changes, submitted and stepped (applied) at frame 4 as `entry`, chain 1 seq 3; and a
    /// cursor from before it.
    fn own_change(a: &Api<Src>, c: &Caller, e: u8) -> (EntryRef, Cursor) {
        let first = a.watch(c, &Filter::default(), None, Duration::ZERO).unwrap().cursor;
        let none = ApplyOpts { wait: Wait::None, ..Default::default() };
        a.apply(c, tx(json!([{"op": "create", "parent": "/Table", "name": "Cup"}])), &none).unwrap();
        let chain = pe_core::ChainId(Hash([1; 32]));
        let entry = edit_entry(
            e,
            vec![pe_world::edit::Op::Create {
                new: 0,
                parent: pe_world::edit::Target::Existing(id(10)),
                index: None,
                rows: vec![],
            }],
        );
        for (t, _) in a.queue.drain(4) {
            a.queue.settle(t, Receipt::Submitted { change: entry.into(), frame: 4, chain, seq: 3 });
        }
        a.log.record(&[stepped(entry, ALICE, 4, applied(vec![id(10)]))], None);
        (entry, first)
    }

    // api.md 9.4: a change of this caller's void as late is re-sent ahead of fresh changes; `mine` tells it once,
    // final, under its own id with `resent_as`, while `changes` shows the retraction and the re-sent entry.
    #[test]
    fn a_late_void_is_re_sent_and_watch_tells_it_once() {
        let a = api();
        let c = caller(&[Scope::Read, Scope::Edit]);
        let (entry, first) = own_change(&a, &c, 4);
        a.log.confirm_cut(&cut_at(6, entry), &[(entry, pe_seams::VoidReason::Late)]);
        let got = a.queue.drain(4);
        assert_eq!(got.len(), 1, "the re-send, taken first");
        let chain = pe_core::ChainId(Hash([1; 32]));
        let re = edit_entry(
            5,
            vec![pe_world::edit::Op::Create {
                new: 0,
                parent: pe_world::edit::Target::Existing(id(10)),
                index: None,
                rows: vec![],
            }],
        );
        a.queue.settle(got[0].0, Receipt::Submitted { change: re.into(), frame: 7, chain, seq: 4 });
        a.log.record(&[stepped(re, ALICE, 7, applied(vec![id(12)]))], None);
        let at = pe_seams::CutRef { line: LineId(Hash([0; 32])), height: 2, frame: CoreFrame(8) };
        let head = pe_seams::ChainHead { chain, author: ALICE, seq: 4, entry: re };
        a.log.confirm_cut(&pe_seams::Cut { at, heads: vec![head] }, &[]);
        a.log.record(&[], Some(8));
        let w = a.watch(&c, &Filter::default(), Some(&first), Duration::ZERO).unwrap();
        let st: Vec<_> = w.mine.iter().map(|o| (o.status, o.change, o.resent_as)).collect();
        let (ch, rs) = (Some(TxId::from(entry)), Some(TxId::from(re)));
        assert_eq!(st, vec![(Status::Queued, ch, None), (Status::Accepted, ch, None), (Status::Settled, ch, rs)]);
        assert_eq!(w.mine[2].frame, Some(7), "the re-sent entry's frame");
        let items: Vec<_> = w.changes.iter().map(|i| i.change).collect();
        assert_eq!(items, vec![TxId::from(entry), TxId::from(entry), TxId::from(re)], "applied, retracted, re-sent");
        assert!(a.session(&c).held.is_empty());
        let f = a.log.get(TxId::from(entry)).unwrap();
        assert_eq!((f.status, f.resent_as), (Status::Settled, rs));
    }

    fn cut_at(frame: u64, entry: EntryRef) -> pe_seams::Cut {
        let at = pe_seams::CutRef { line: LineId(Hash([0; 32])), height: 1, frame: CoreFrame(frame) };
        let head = pe_seams::ChainHead { chain: pe_core::ChainId(Hash([1; 32])), author: ALICE, seq: 3, entry };
        pe_seams::Cut { at, heads: vec![head] }
    }

    /// (The outcomes floor; row (e)) A swap below the replica's outcome floor gives the coarse tell: one `session`
    /// item naming the span, and every change still tracked with a step in it resolves once as `unknown` with
    /// `repaired_at`; one above the span is untouched, and the same span told again says nothing new.
    #[test]
    fn a_swap_below_the_outcome_floor_is_told_coarsely_and_its_changes_are_unknown() {
        let a = api();
        let c = caller(&[Scope::Read, Scope::Edit]);
        let (low, first) = own_change(&a, &c, 4);
        let (high, _) = own_change(&a, &c, 9);
        // `high` is re-stepped at frame 9, above the span; `low` stays at 4, in it.
        a.log.publish(&[stepped(high, ALICE, 9, applied(vec![id(10)]))], Some(2), pe_seams::Health::Agreed);
        let cut = pe_seams::CutRef { line: LineId(Hash([0; 32])), height: u64::MAX, frame: CoreFrame(12) };
        let u = pe_seams::UnlistedCorrections { from: CoreFrame(3), to: CoreFrame(6), repaired_at: cut };
        a.log.unlisted(&u);
        a.log.unlisted(&u);
        let w = a.watch(&c, &Filter::default(), Some(&first), Duration::ZERO).unwrap();
        let mine: Vec<_> = w.mine.iter().map(|o| (o.change, o.status, o.repaired_at)).collect();
        let unknown: Vec<_> = mine.iter().filter(|m| m.1 == Status::Unknown).collect();
        assert_eq!(unknown.len(), 1, "the change in the span, once: {mine:?}");
        assert_eq!(unknown[0].2, Some(12), "repaired_at is the swap's frame");
        let told = |e: EntryRef| a.log.stepped().into_iter().find(|f| f.change == TxId::from(e)).map(|f| f.status);
        assert_eq!(told(low), Some(Status::Unknown));
        assert_eq!(told(high), Some(Status::Accepted), "above the span: untouched");
        let tells: Vec<_> =
            w.session.iter().filter(|s| matches!(s, SessionEvent::CorrectionsUnlisted { .. })).collect();
        assert_eq!(tells.len(), 2, "each span told is one session item");
        assert_eq!(*tells[0], SessionEvent::CorrectionsUnlisted { from: 3, to: 6, repaired_at: 12 });
        assert!(w.changes.iter().any(|i| i.retracted), "its edit no longer known to have happened is retracted");
    }

    // Coordinator: health from the view, in session and on watch; after a repair, each affected change
    // of the caller's resolves once, explicitly, as unknown with repaired_at.
    #[test]
    fn watch_tells_the_health_and_a_repaired_change_once_as_unknown() {
        let a = api();
        let c = caller(&[Scope::Read, Scope::Edit]);
        let (entry, first) = own_change(&a, &c, 4);
        assert_eq!(a.session(&c).health, pe_seams::world_api::SessionHealth::Agreed);
        let repairing = pe_seams::Health::Repairing { since: CoreFrame(3) };
        a.log.publish(&[], Some(2), repairing);
        assert_eq!(a.session(&c).health, pe_seams::world_api::SessionHealth::Repairing { since: 3 });
        // The quorum's cut includes it, but the final frame waits: no verdict is told while repairing.
        a.log.confirm_cut(&cut_at(6, entry), &[]);
        let cut = pe_seams::CutRef { line: LineId(Hash([0; 32])), height: 2, frame: CoreFrame(6) };
        let unknown = pe_seams::Outcome::Unknown { repaired_at: cut };
        a.log.publish(&[stepped(entry, ALICE, 4, unknown)], Some(6), pe_seams::Health::Agreed);
        a.log.publish(&[], Some(9), pe_seams::Health::Agreed);
        let w = a.watch(&c, &Filter::default(), Some(&first), Duration::ZERO).unwrap();
        let st: Vec<_> = w.mine.iter().map(|o| (o.status, o.is_settled, o.repaired_at)).collect();
        assert_eq!(
            st,
            vec![(Status::Queued, false, None), (Status::Accepted, false, None), (Status::Unknown, true, Some(6))]
        );
        use pe_seams::world_api::SessionHealth as H;
        assert_eq!(
            w.session,
            vec![
                // Repairing comes before the rest of its view's news.
                SessionEvent::HealthChanged { health: H::Repairing { since: 3 } },
                SessionEvent::Settled { frame: 2 },
                SessionEvent::HealthChanged { health: H::Agreed },
                SessionEvent::Settled { frame: 6 },
                SessionEvent::Settled { frame: 9 },
            ]
        );
        assert_eq!(a.session(&c).health, H::Agreed);
    }

    // Coordinator: the replica's Dropped and the cut's void say the same thing; whichever comes first
    // is told, once, with one retraction.
    #[test]
    fn a_void_and_the_replicas_dropped_record_are_told_once() {
        for void_first in [true, false] {
            let a = api();
            let c = caller(&[Scope::Read, Scope::Edit]);
            let (entry, first) = own_change(&a, &c, 4);
            // Back-stamped, not late: the re-send backstop leaves it alone (api.md 9.4).
            let dropped = pe_seams::Outcome::Dropped { reason: pe_seams::VoidReason::BackStamped };
            let void = || a.log.confirm_cut(&cut_at(6, entry), &[(entry, pe_seams::VoidReason::BackStamped)]);
            let record = || a.log.record(&[stepped(entry, ALICE, 4, dropped.clone())], Some(6));
            if void_first {
                void();
                record();
            } else {
                record();
                void();
            }
            let w = a.watch(&c, &Filter::default(), Some(&first), Duration::ZERO).unwrap();
            let st: Vec<_> = w.mine.iter().map(|o| (o.status, o.is_settled)).collect();
            let want = vec![(Status::Queued, false), (Status::Accepted, false), (Status::Dropped, true)];
            assert_eq!(st, want, "void first: {void_first}");
            let retracted: Vec<_> = w.changes.iter().map(|ch| ch.retracted).collect();
            assert_eq!(retracted, vec![false, true], "void first: {void_first}");
        }
    }

    #[test]
    fn watch_reports_others_changes_narrowed_by_where_and_retractions() {
        let a = api();
        let c = caller(&[Scope::Read]);
        let start = a.watch(&c, &Filter::default(), None, Duration::ZERO).unwrap().cursor;
        let bob = MemberKey([2; 32]);
        let lamp = edit_entry(
            5,
            vec![pe_world::edit::Op::Reparent {
                id: pe_world::edit::Target::Existing(id(20)),
                parent: pe_world::edit::Target::Root,
                index: None,
                keep_world: true,
            }],
        );
        let table = edit_entry(6, vec![pe_world::edit::Op::Delete { id: pe_world::edit::Target::Existing(id(10)) }]);
        let refused = pe_seams::Outcome::Refused { op: Some(0), reason: pe_seams::Reason::NoPermission };
        a.log.record(
            &[
                stepped(lamp, bob, 4, applied(vec![])),
                stepped(table, bob, 4, applied(vec![])),
                stepped(EntryRef(Hash([7; 32])), bob, 4, refused.clone()),
            ],
            Some(3),
        );
        // A rollback re-steps the lamp's change, which no longer applies.
        a.log.record(&[stepped(lamp, bob, 4, refused)], None);
        let all = a.watch(&c, &Filter::default(), Some(&start), Duration::ZERO).unwrap();
        // The refused entry changed nothing; the retraction is a new item, the first stands.
        assert_eq!(all.changes.len(), 3);
        assert_eq!(all.changes[0].reparented[0].id, id(20).into());
        assert_eq!(all.changes[1].deleted, vec![id(10).into()]);
        assert!(!all.changes[0].retracted && all.changes[2].retracted);
        assert_eq!(all.changes[2].change, TxId::from(lamp));
        assert_eq!(all.session, vec![SessionEvent::Settled { frame: 3 }]);
        assert!(all.mine.is_empty());
        // `where` narrows to the Lamp.
        let lamp_only = Filter { select: Some(Selector::Name("Lamp".into())), ..Default::default() };
        let w = a.watch(&c, &lamp_only, Some(&start), Duration::ZERO).unwrap();
        assert_eq!(w.changes.iter().map(|c| c.change).collect::<Vec<_>>(), vec![lamp.into(), lamp.into()]);
        // `changes: false` and `session: false` leave nothing for a stranger.
        let quiet = Filter { changes: Some(false), session: Some(false), ..Default::default() };
        let q = a.watch(&c, &quiet, Some(&start), Duration::ZERO).unwrap();
        assert!(q.changes.is_empty() && q.session.is_empty() && q.mine.is_empty());
        assert_eq!(q.cursor, all.cursor, "the cursor passes everything scanned");
    }

    /// v0.1.3 (S5 v1.13, S6 v1.15): a late change re-run in below the final frame corrects a final verdict. `mine`
    /// reports the new status, final, marked `corrected`, and `changes` the retraction, marked too. A corrected record
    /// that restates the verdict told is not reported again.
    #[test]
    fn a_correction_below_the_final_frame_is_reported_once_and_marked_corrected() {
        let a = api();
        let c = caller(&[Scope::Read, Scope::Edit]);
        let f = Filter::default();
        let (entry, first) = own_change(&a, &c, 5);
        let chain = pe_core::ChainId(Hash([1; 32]));
        let at = pe_seams::CutRef { line: LineId(Hash([0; 32])), height: 1, frame: CoreFrame(6) };
        let head = pe_seams::ChainHead { chain, author: ALICE, seq: 3, entry };
        a.log.confirm_cut(&pe_seams::Cut { at, heads: vec![head] }, &[]);
        a.log.record(&[], Some(6));
        let w = a.watch(&c, &f, Some(&first), Duration::ZERO).unwrap();
        let ch = Some(TxId::from(entry));
        let st: Vec<_> = w.mine.iter().map(|o| (o.status, o.corrected)).collect();
        assert_eq!(st, vec![(Status::Queued, false), (Status::Accepted, false), (Status::Settled, false)]);
        assert!(w.changes.iter().all(|i| !i.corrected));
        // A correction that restates the verdict: nothing new.
        let mut same = stepped(entry, ALICE, 4, applied(vec![id(10)]));
        same.corrected = true;
        a.log.record(&[same], Some(6));
        let quiet = a.watch(&c, &f, Some(&w.cursor), Duration::ZERO).unwrap();
        assert!(quiet.mine.is_empty() && quiet.changes.is_empty(), "{quiet:?}");
        // A correction that changes it: refused there after all, once, final and marked.
        let refused = pe_seams::Outcome::Refused { op: Some(0), reason: pe_seams::Reason::NoPermission };
        let mut fixed = stepped(entry, ALICE, 4, refused);
        fixed.corrected = true;
        a.log.record(&[fixed], Some(8));
        let w2 = a.watch(&c, &f, Some(&quiet.cursor), Duration::ZERO).unwrap();
        let st: Vec<_> = w2.mine.iter().map(|o| (o.status, o.is_settled, o.corrected, o.change)).collect();
        assert_eq!(st, vec![(Status::Refused, true, true, ch)]);
        assert_eq!(w2.changes.len(), 1);
        assert!(w2.changes[0].retracted && w2.changes[0].corrected, "{:?}", w2.changes[0]);
        let json = serde_json::to_value(&w2.mine[0]).unwrap();
        assert_eq!(json["corrected"], serde_json::json!(true));
        assert!(serde_json::to_value(&w.mine[2]).unwrap().get("corrected").is_none(), "left out when false");
    }

    // chunks-reviewer's M1 and M2 on 8642afdc.
    #[test]
    fn a_re_step_that_changes_nothing_is_not_repeated_and_a_retraction_says_what_it_undid() {
        let a = api();
        let c = caller(&[Scope::Read]);
        let start = a.watch(&c, &Filter::default(), None, Duration::ZERO).unwrap().cursor;
        let bob = MemberKey([2; 32]);
        let made = edit_entry(
            8,
            vec![
                pe_world::edit::Op::Create {
                    new: 0,
                    parent: pe_world::edit::Target::Existing(id(10)),
                    index: None,
                    rows: vec![],
                },
                pe_world::edit::Op::Reparent {
                    id: pe_world::edit::Target::New(0),
                    parent: pe_world::edit::Target::Root,
                    index: None,
                    keep_world: false,
                },
            ],
        );
        a.log.record(&[stepped(made, bob, 4, applied(vec![id(30)]))], None);
        // A rollback re-steps frame 4 with the same result, then a later one no longer applies it.
        a.log.record(&[stepped(made, bob, 4, applied(vec![id(30)]))], None);
        let refused = pe_seams::Outcome::Refused { op: Some(0), reason: pe_seams::Reason::NoPermission };
        a.log.record(&[stepped(made, bob, 4, refused)], None);
        let w = a.watch(&c, &Filter::default(), Some(&start), Duration::ZERO).unwrap();
        assert_eq!(w.changes.len(), 2, "the identical re-step is not reported again");
        let undo = &w.changes[1];
        assert!(undo.retracted);
        assert_eq!(undo.created.iter().map(|c| c.id).collect::<Vec<_>>(), vec![id(30).into()]);
        assert_eq!(undo.reparented.iter().map(|c| c.id).collect::<Vec<_>>(), vec![id(30).into()], "New(0) resolves");
    }

    #[test]
    fn watch_long_polls_and_refuses_bad_cursors_and_unbuilt_options() {
        let a = Arc::new(api());
        let c = caller(&[Scope::Read]);
        let f = Filter::default();
        let start = a.watch(&c, &f, None, Duration::ZERO).unwrap().cursor;
        let log = a.log.clone();
        let h = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            log.record(&[], Some(9));
        });
        let t0 = Instant::now();
        let w = a.watch(&c, &f, Some(&start), Duration::from_secs(5)).unwrap();
        h.join().unwrap();
        assert_eq!(w.session, vec![SessionEvent::Settled { frame: 9 }]);
        assert!(t0.elapsed() < Duration::from_secs(4), "woken by the record, not the deadline");
        let e = a.watch(&c, &f, Some(&Cursor("c:0.0".into())), Duration::ZERO).unwrap_err();
        assert_eq!((e.code, e.field.as_deref()), (ErrorCode::InvalidArgument, Some("cursor")));
        let e = a.watch(
            &c,
            &Filter { motion: Some(pe_seams::world_api::Motion { every_ms: None }), ..f.clone() },
            None,
            Duration::ZERO,
        );
        assert_eq!(e.unwrap_err().field.as_deref(), Some("motion"));
        let e = a.watch(&c, &Filter { settled_only: true, ..f.clone() }, None, Duration::ZERO);
        assert_eq!(e.unwrap_err().field.as_deref(), Some("settled_only"));
        assert_eq!(a.watch(&caller(&[]), &f, None, Duration::ZERO).unwrap_err().code, ErrorCode::Forbidden);
    }

    #[test]
    fn a_code_change_reports_its_versions_void_with_who_could_not_build_it() {
        use pe_seams::world_api::{ActivationNote, VoidWhy};
        use pe_seams::{Activation, ActivationKey, ActivationOutcome, BuildFailure, VoidedWhy};
        let a = api();
        let c = caller(&[Scope::Read]);
        let commit = EntryRef(pe_core::Hash([7; 32]));
        let f = Filter { of: vec![TxId::from(commit)], ..Filter::default() };
        let start = a.watch(&c, &f, None, Duration::ZERO).unwrap().cursor;
        let bob = pe_core::MemberKey([2; 32]);
        a.log.activations(
            &[Activation {
                key: ActivationKey { asset: [1; 32], version: pe_seams::Version { entry: commit, op: 0 } },
                frame: CoreFrame(5),
                outcome: ActivationOutcome::Voided {
                    why: VoidedWhy::QuorumUnreachable,
                    objects: vec![],
                    more: 0,
                    failed: vec![(bob, BuildFailure::Compile)],
                },
            }],
            &[],
        );
        a.log.record(&[], Some(9));
        let w = a.watch(&c, &f, Some(&start), Duration::ZERO).unwrap();
        let o = w.mine.iter().find(|o| o.change == Some(TxId::from(commit))).expect("told");
        assert_eq!((o.status, o.is_settled), (Status::Settled, true));
        let Some(ActivationNote::Voided { frame: 5, why: VoidWhy::QuorumUnreachable, failed, .. }) = &o.activation
        else {
            panic!("{:?}", o.activation)
        };
        assert_eq!((failed[0].member.member, failed[0].reason.as_str()), (bob.into(), "compile error"));
    }

    #[test]
    fn an_expired_cursor_is_refused_with_a_fresh_one() {
        let src = api().src;
        let a = Api::new(
            Src::clone(&src),
            Arc::new(EditQueue::new(2, || {})),
            Arc::new(ChangeLog::with_retention(crate::stream::Retention {
                max_items: 2,
                max_age: Duration::from_secs(60),
            })),
        );
        let c = caller(&[Scope::Read]);
        let start = a.watch(&c, &Filter::default(), None, Duration::ZERO).unwrap().cursor;
        for f in 1..=3 {
            a.log.record(&[], Some(f));
        }
        let e = a.watch(&c, &Filter::default(), Some(&start), Duration::ZERO).unwrap_err();
        assert_eq!(e.code, ErrorCode::CursorExpired);
        let fresh = Cursor(e.details.unwrap()["cursor"].as_str().unwrap().to_string());
        assert!(a.watch(&c, &Filter::default(), Some(&fresh), Duration::ZERO).is_ok());
    }

    // ---- history and revert (api.md 5.5) ----

    #[test]
    fn history_lists_changes_newest_first_with_summaries_filters_and_pages() {
        let a = api();
        let c = caller(&[Scope::Read]);
        let bob = MemberKey([2; 32]);
        let del = edit_entry(11, vec![pe_world::edit::Op::Delete { id: pe_world::edit::Target::Existing(id(20)) }]);
        let mk = edit_entry(
            12,
            vec![pe_world::edit::Op::Create {
                new: 0,
                parent: pe_world::edit::Target::Existing(id(10)),
                index: None,
                rows: vec![],
            }],
        );
        a.log.record(&[stepped(del, ALICE, 4, applied(vec![]))], None);
        a.log.record(&[stepped(mk, bob, 5, applied(vec![id(20)]))], None);
        // A moving hand makes 60 inputs a second: none is a change.
        let hand = stepped(EntryRef(Hash([13; 32])), bob, 6, applied(vec![]));
        a.log.record(&[pe_seams::StepRecord { class: pe_seams::Class::Input, ..hand }], None);
        let h = a.history(&c, &Default::default()).unwrap();
        let order: Vec<_> = h.entries.iter().map(|e| e.change).collect();
        assert_eq!(order, vec![TxId::from(mk), TxId::from(del)], "newest first");
        assert_eq!(h.entries[1].summary, "Deleted Lamp.");
        assert_eq!(h.entries[0].summary, "Created Lamp under Table.");
        assert_eq!((h.entries[1].by.name.as_str(), h.entries[1].status), ("Alice", Status::Accepted));
        // Filters: member, frame range, objects.
        let alice = pe_seams::world_api::HistoryQuery { member: Some(ALICE.into()), ..Default::default() };
        assert_eq!(a.history(&c, &alice).unwrap().entries.len(), 1);
        let late = pe_seams::world_api::HistoryQuery { from_frame: Some(5), ..Default::default() };
        assert_eq!(a.history(&c, &late).unwrap().entries[0].change, TxId::from(mk));
        let table =
            pe_seams::world_api::HistoryQuery { select: Some(Selector::Name("Table".into())), ..Default::default() };
        assert_eq!(a.history(&c, &table).unwrap().entries.len(), 1, "only the create names the Table");
        // Paging.
        let one = pe_seams::world_api::HistoryQuery { limit: Some(1), ..Default::default() };
        let p1 = a.history(&c, &one).unwrap();
        assert_eq!(p1.entries.len(), 1);
        let next = pe_seams::world_api::HistoryQuery { limit: Some(1), cursor: p1.more.clone(), ..Default::default() };
        let p2 = a.history(&c, &next).unwrap();
        assert_eq!((p2.entries[0].change, p2.more), (TxId::from(del), None));
        let bad = pe_seams::world_api::HistoryQuery { cursor: Some(Cursor("nope".into())), ..Default::default() };
        assert_eq!(a.history(&c, &bad).unwrap_err().field.as_deref(), Some("cursor"));
    }

    #[test]
    fn revert_applies_the_recorded_inverse_as_a_new_labelled_change() {
        let a = api();
        let c = caller(&[Scope::Read, Scope::Edit]);
        // A change that created the Lamp; its inverse deletes it, provided the Lamp is as the change left it.
        let made = edit_entry(
            13,
            vec![pe_world::edit::Op::Create {
                new: 0,
                parent: pe_world::edit::Target::Existing(id(10)),
                index: None,
                rows: vec![],
            }],
        );
        let lamp_now = pe_seams::Version { entry: EntryRef(Hash([20; 32])), op: 0 };
        let inverse = |is: pe_seams::Version| pe_world::edit::Transaction {
            inline: vec![],
            actor: pe_world::edit::Actor::Person,
            label: None,
            preconditions: vec![pe_world::edit::Precondition::ObjectVersion { id: id(20), is }],
            ops: vec![pe_world::edit::Op::Delete { id: pe_world::edit::Target::Existing(id(20)) }],
            blobs: vec![],
        };
        let with = |inv: pe_world::edit::Transaction| pe_seams::Outcome::Applied {
            created: vec![id(20)],
            overwrote: vec![],
            notes: vec![],
            inverse: Some(inv.encode().into()),
        };
        a.log.record(&[stepped(made, ALICE, 4, with(inverse(lamp_now)))], None);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let o = a.revert(&c, made.into(), &dry).unwrap();
        assert_eq!((o.status, o.dry_run), (Status::Accepted, true));
        // Live: queued as this caller's change, labelled.
        let none = ApplyOpts { wait: Wait::None, ..Default::default() };
        assert_eq!(a.revert(&c, made.into(), &none).unwrap().status, Status::Queued);
        let (_, sub) = a.queue.drain(1).pop().unwrap();
        assert_eq!(sub.tx.label.as_deref(), Some("Revert: t"));
        assert!(matches!(sub.tx.actor, pe_world::edit::Actor::Agent { .. }));
        // Someone changed the Lamp since: refused as stale, unless if_version is "any".
        let other = edit_entry(14, vec![]);
        a.log.record(
            &[stepped(other, ALICE, 4, with(inverse(pe_seams::Version { entry: EntryRef(Hash([99; 32])), op: 0 })))],
            None,
        );
        let o = a.revert(&c, other.into(), &dry).unwrap();
        assert_eq!(o.refusal.map(|f| f.code), Some(RefusalCode::StaleVersion));
        let any = ApplyOpts { if_version: Some(pe_seams::world_api::Version("any".into())), ..dry.clone() };
        assert_eq!(a.revert(&c, other.into(), &any).unwrap().status, Status::Accepted);
        // Nothing to revert: unknown, or refused.
        assert_eq!(a.revert(&c, TxId([7; 32]), &dry).unwrap_err().field.as_deref(), Some("change"));
        let refused = edit_entry(15, vec![]);
        let no = pe_seams::Outcome::Refused { op: None, reason: pe_seams::Reason::NoPermission };
        a.log.record(&[stepped(refused, ALICE, 4, no)], None);
        assert_eq!(a.revert(&c, refused.into(), &dry).unwrap_err().code, ErrorCode::InvalidArgument);
        assert_eq!(a.revert(&caller(&[Scope::Read]), made.into(), &dry).unwrap_err().code, ErrorCode::Forbidden);
    }

    #[test]
    fn the_rate_limit_applies_per_principal() {
        // The bucket at the old default (20 a second, a burst of 40): the friend test's 2,000 a second refills faster
        // than a test can call. The default itself is rate.rs's.
        let mut a = api();
        a.rate = Rate { per_s: 20.0, burst: 40.0 };
        let c = caller(&[Scope::Edit]);
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let limited = (0..60)
            .filter(|_| matches!(a.apply(&c, tx(json!([])), &dry), Err(e) if e.code == ErrorCode::RateLimited))
            .count();
        assert!(limited > 0, "a burst of 60 passes a 40-transaction bucket");
    }
}
