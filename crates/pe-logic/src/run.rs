//! The batch runner (docs/spec/logic.md 3.3, 3.5, 3.6): a world's scripts, run as systems over the store.
//!
//! A frame's logic is two stages, `pre_physics` then `post_physics` (pe-seams `Stage::ORDER`). In each, scripts run
//! in the order of their keys, and each script's systems of that stage in manifest order (3.5). One system call:
//! 1. the bound objects are the store's objects that have every bound component, in id order;
//! 2. they are split into batches that fit the SDK's area, and each batch is copied in (ids, then one column per
//!    bound component) and run through `pe_run`;
//! 3. after the last batch, the rows the guest changed in its write columns are validated, then written, then the
//!    commands are applied in buffer order.
//!
//! Host functions read the store as it was at the start of the system call, so nothing of a call is applied until
//! all its batches have run. A fault in any batch discards the whole call: no row and no command of it is applied,
//! and the script runs no more systems this frame (3.6). The fault is reported in [`StageReport::faults`]; keeping
//! it as world state is the caller's (the `faulted` set it passes in).
//!
//! The runner keeps no state from one frame to the next that affects results: instances are reset at the start of
//! each frame's `pre_physics` stage, and the counts behind created ids restart there. So a frame replayed after a
//! rollback runs exactly as it did the first time, provided the caller runs both stages of every frame, in order.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use pe_core::rng::{Rng, mix64};
use pe_core::{Frame, Hash, LineId, ObjectId};
use pe_sdk::layout::{
    Access, BATCH_ALIGN, BatchHeader, CMD_LEN_AT, COMMAND_HEADER, COPY_LEN, ColorSpace, Command, DESTROY_LEN, DRAW_LEN,
    FieldKind, HEADER_BYTES, NEAR_BYTES, PLACE_LEN, SET_ROW_AT, Stage, VALUES_BYTES, VELOCITY_LEN,
};
use pe_sim::{ComponentDesc, ComponentId, FieldDesc, Registry, SimStore};
use pe_world::MemberList;
use pe_world::acts::{ActError, Giver, Guests, Launch, Making, StageActs, pos_from_row};
use pe_world::script::{MAX_MADE_PER_STEP, MAX_SCRIPT_OBJECTS};

use crate::feed::{self, PerPlayer};
/// Local scripts (7.5), run apart from the shared ones over the same calls.
#[path = "local.rs"]
pub mod local;

use crate::manifest::{self, Manifest};
use crate::pose;
use crate::runtime::{Fault, Instance, NoServices, Script, Services, charge};

mod away;
mod call;
mod link;
mod look;
mod mark;
mod near;
mod set;
mod when;
mod work;

use near::Near;

pub use call::{CALL_FUEL, CallScript, MAX_CHAIN, circle, join_calls};
pub use link::LINK_FUEL;
pub(crate) use work::PRICES;
pub use work::{SMALL_SHARE, STEP_FUEL};

use away::{Away, Here, Out, View, listed_off};
use look::Look;
use work::{Purse, Turns, Work};

/// A script asset's key: its stable asset id, the same for every version (the `modules` table's row, 6.1), never a
/// version's hash. Ties in the order within a frame go by it (3.5), a fault names the script by it, and the spawn mark
/// names it, so a new version can still destroy what an earlier one spawned (3.3).
pub type ScriptKey = Hash;

/// How the runner runs calls. Part of a world's identity, like the engine's [`crate::Settings`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunSettings {
    /// Fuel for one `pe_run` call (one batch): a quarter of the step's, so a script that never ends is stopped for that
    /// itself, and doesn't take the whole step's with it.
    pub fuel_per_call: u64,
    /// Fuel for all the scripts of a step together, what the host does for them included (4.5).
    pub fuel_per_step: u64,
    /// Skip copying in a column the instance's area already holds unchanged (3.3a (c)). Nothing a script can see
    /// depends on it; the switch is for tests and measurements.
    pub skip_unchanged: bool,
    /// When an instance goes back to its initial state (logic.md 10.4.2): every frame live, before every call in
    /// `code.test`'s run C. A script that keeps nothing in its memory from one call to the next gives the same rows
    /// either way, so, like `skip_unchanged`, it is not part of the runner's identity.
    pub reset: Reset,
    /// How a frame's systems are ordered (3.5).
    pub order: Rule,
}

/// When an instance is reset to its state after instantiation (logic.md 5.1, 10.4.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reset {
    /// At the start of each frame: the live runner's, always.
    #[default]
    PerFrame,
    /// Also before every call of a system's export, with one row per call: `code.test`'s run C only (@shader-reviewer).
    /// Memory a script carries from one row or call to the next within a frame then shows as a difference from a
    /// `PerFrame` run, however few the rows.
    PerCall,
}

impl Default for RunSettings {
    fn default() -> Self {
        RunSettings {
            fuel_per_call: STEP_FUEL / 4,
            fuel_per_step: STEP_FUEL,
            skip_unchanged: true,
            reset: Reset::PerFrame,
            order: Rule::FieldGraph,
        }
    }
}

/// How a frame's systems are ordered (logic.md 3.5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rule {
    /// The order before field ordering: each stage on its own, by script key, then by the system's index in its
    /// manifest. Kept so a world recorded under it replays (M3+ replayability): a replay selects it by the recording's
    /// engine version, never by a manifest's version, and its runner identity is the one runners had then.
    KeyThenIndex,
    /// By the graph of the fields systems read and write ([`crate::order`]), computed once per frame at
    /// `pre_physics` from the scripts bound then, and used for both stages.
    #[default]
    FieldGraph,
}

/// A field as the order sees it: a component and the field's index in it, or [`WHOLE`].
pub type Field = (ComponentId, u32);

/// The field index that stands for a whole component, at the component grain of manifests v1 and v2.
pub const WHOLE: u32 = u32::MAX;

/// A system's place key: its script's age (the frame its asset first activated), the script's key, the system's index.
pub type SystemKey = (u64, ScriptKey, u32);

/// A pinned cycle break as the world gives it (pe-world `cycle_pins`; 3.5): script `script`'s system named `system`
/// reads `component` (or one field of it) one step late wherever that read closes a cycle, or, `kept`, this step
/// against the script's own `prev`. In the order they apply in ([`cycle_pins_of`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CyclePin {
    pub script: ScriptKey,
    pub system: String,
    pub component: ComponentId,
    pub field: PinField,
    pub kept: bool,
}

impl CyclePin {
    /// A cut of every field of `component` the system reads.
    pub fn cut(script: ScriptKey, system: &str, component: ComponentId) -> CyclePin {
        CyclePin { script, system: system.into(), component, field: PinField::All, kept: false }
    }
}

/// Which of a component's fields a [`CyclePin`] names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PinField {
    /// Every field the reader reads.
    All,
    /// One field, by its index in the component's description.
    Field(u32),
    /// A field name the component's description doesn't have (reported, never matched).
    NoSuch(String),
}

/// The world's pin rows as the order takes them (3.5): in the order they apply in, and each field name resolved
/// through its component's registered description (so a field pin works on a reader that reads the whole component).
/// Within one (script, component, system), field rows come first, by their names' bytes, then the component row,
/// which covers the rest; otherwise the table's key order.
pub fn cycle_pins_of(pins: &pe_world::cycle_pins::Pins, registry: &Registry) -> Vec<CyclePin> {
    let mut rows: Vec<_> = pins.iter().collect();
    rows.sort_by(|(a, _), (b, _)| {
        let key = |k: &pe_world::cycle_pins::PinKey| {
            (
                k.script,
                k.component,
                k.system.clone(),
                k.field.is_none(),
                k.field.clone().unwrap_or_default().into_bytes(),
            )
        };
        key(a).cmp(&key(b))
    });
    (rows.into_iter())
        .map(|(k, r)| {
            let field = match &k.field {
                None => PinField::All,
                Some(name) => {
                    let desc = registry.get(if k.component == pose::ID { ComponentId::TRANSFORM } else { k.component });
                    match desc.and_then(|d| d.fields().iter().position(|f| f.name == *name)) {
                        Some(i) => PinField::Field(i as u32),
                        None => PinField::NoSuch(name.clone()),
                    }
                }
            };
            CyclePin {
                script: Hash(k.script),
                system: k.system.clone(),
                component: k.component,
                field,
                kept: *r == pe_world::cycle_pins::PinRow::Kept,
            }
        })
        .collect()
}

/// One frame's order of the bound scripts' systems (3.5), and what it was computed from.
#[derive(Clone, Debug)]
pub struct FrameOrder {
    /// Each script's key, age, module and tag, in key order, and the pins: the order is recomputed when these change.
    of: Vec<(ScriptKey, u64, Hash, ComponentId)>,
    of_pins: Vec<CyclePin>,
    /// What became of each pin, in the world's order: a pin naming no running system is unused.
    pub pins: Vec<(CyclePin, crate::order::PinUse)>,
    /// The writers each pin decided, one list per pin ([`crate::order::Order::decided`]).
    pub decided: Vec<Vec<OrderAt>>,
    /// Each system's reads of last step's value by the script's own mark (or an all-`prev` `reads:` list), after
    /// kept pins: (reader, field). A `prev` read can still lie on a cycle, and if the default rule breaks it there the
    /// reader sees this step's write (a `Prev` break); `keep` turns one current.
    pub marked: Vec<(OrderAt, Field)>,
    /// Every read on a cycle with no pins, as (writer, reader, field): what a pin can cut (pe-app's `cycles`).
    pub cycle_reads: Vec<(OrderAt, OrderAt, Field)>,
    /// The systems of each stage, in order, by script key and plan index.
    pub pre: Vec<(ScriptKey, usize)>,
    pub post: Vec<(ScriptKey, usize)>,
    /// Every dependency a cycle dropped, by system ([`crate::order::Break`]): a node is (script key, plan index), or
    /// None for the physics step.
    pub breaks: Vec<OrderBreak>,
}

impl FrameOrder {
    /// The order of `nodes` (system `i` is script `at[i].0`'s plan `at[i].1`, named `names[i]`) under `pins`, as
    /// [`Logic`] computes it each time its scripts or the pins change.
    pub fn compute(
        nodes: Vec<crate::order::Node<SystemKey, Field>>,
        at: &[(ScriptKey, usize)],
        names: &[(ScriptKey, &str)],
        physics: &crate::order::Physics<Field>,
        pins: &[CyclePin],
    ) -> FrameOrder {
        let (nodes, physics, o) = world_order(nodes, names, physics, pins);
        let place = |a: crate::order::At| match a {
            crate::order::At::System(i) => Some(at[i]),
            crate::order::At::Physics => None,
        };
        let cycle_reads = (crate::order::cycle_reads(&nodes, &physics).into_iter())
            .map(|(w, r, f)| (place(w), place(r), f))
            .collect();
        FrameOrder {
            of: Vec::new(),
            cycle_reads,
            of_pins: pins.to_vec(),
            pins: pins.iter().cloned().zip(o.pins.iter().copied()).collect(),
            decided: o.decided.iter().map(|d| d.iter().map(|&a| place(a)).collect()).collect(),
            marked: (nodes.iter().enumerate())
                .flat_map(|(i, n)| {
                    let a = at[i];
                    n.prev.iter().map(move |f| (Some(a), *f))
                })
                .collect(),
            pre: o.pre.iter().map(|&i| at[i]).collect(),
            post: o.post.iter().map(|&i| at[i]).collect(),
            breaks: o.breaks.into_iter().map(|b| (place(b.from), place(b.to), b.why)).collect(),
        }
    }
}

/// The console's lines for `order` (pe-app `cycles`; logic.md 3.5), each system named by `name` (its script's asset
/// and its system's name; `None` for the physics step), in this order:
/// - every read on a cycle, one per field: this step's value ([`CycleHow::OnTime`], or [`CycleHow::Kept`] when a kept
///   row decided its writer), or one step late, by the default rule ([`CycleHow::Late`]) or by the row that decided
///   its writer ([`CycleHow::Pinned`] when the row names the field, [`CycleHow::WithWriter`] when it names another
///   field of the same writer), the row named;
/// - every read the script marks `prev` ([`CycleHow::Marked`]), or that a cycle through the mark broke, so it reads
///   this step's value from at least one writer ([`CycleHow::MarkedOnTime`]);
/// - every row that does nothing, does only part of what it says, is decided by an earlier row or names no field.
pub fn cycle_notes(
    order: &FrameOrder,
    name: impl Fn(OrderAt) -> Option<([u8; 32], String)>,
) -> Vec<pe_seams::replica::CycleNote> {
    use crate::order::{PinUse, Why};
    use pe_seams::replica::{CycleHow, CycleNote, NoteField};
    let field = |f: u32| if f == WHOLE { NoteField::All } else { NoteField::Field(f) };
    let row = |p: &CyclePin| match &p.field {
        PinField::All => NoteField::All,
        PinField::Field(i) => NoteField::Field(*i),
        PinField::NoSuch(s) => NoteField::NoSuch(s.clone()),
    };
    // The row that decided writer `w` for reader `r`: the first to select it (logic.md 3.5).
    let decider = |w: OrderAt, r: OrderAt| {
        let reader = name(r)?;
        (order.pins.iter().zip(&order.decided))
            .find(|((p, _), d)| reader.0 == p.script.0 && reader.1 == p.system && d.contains(&w))
            .map(|((p, _), _)| p)
    };
    let mut notes: Vec<CycleNote> = (order.cycle_reads.iter())
        .map(|&(w, r, (c, f))| {
            let late = (order.breaks.iter()).any(|(a, b, why)| *a == w && *b == r && *why == Why::Read((c, f)));
            let (how, by) = match (late, decider(w, r)) {
                (true, Some(p)) if !p.kept => {
                    let names = matches!(p.field, PinField::All)
                        || matches!(p.field, PinField::Field(i) if i == f || f == WHOLE);
                    (if names { CycleHow::Pinned } else { CycleHow::WithWriter }, Some(row(p)))
                }
                (true, _) => (CycleHow::Late, None),
                (false, Some(p)) if p.kept => (CycleHow::Kept, Some(row(p))),
                (false, _) => (CycleHow::OnTime, None),
            };
            CycleNote { reader: name(r), writer: name(w), component: c.0, field: field(f), how, row: by }
        })
        .collect();
    let mut seen = std::collections::BTreeSet::new();
    notes.retain(|n| seen.insert((n.reader.clone(), n.writer.clone(), n.component, n.field.clone(), n.how as u8)));
    for &(r, (c, f)) in &order.marked {
        let Some(reader) = name(r) else { continue };
        // A `prev` read on a cycle the default rule broke at it: the reader sees this step's write after all.
        let broken = (order.breaks.iter()).any(|(a, _, why)| *a == r && *why == Why::Prev((c, f)));
        let how = if broken { CycleHow::MarkedOnTime } else { CycleHow::Marked };
        let n = CycleNote { reader: Some(reader), writer: None, component: c.0, field: field(f), how, row: None };
        if seen.insert((n.reader.clone(), None, n.component, n.field.clone(), n.how as u8)) {
            notes.push(n);
        }
    }
    for (p, u) in &order.pins {
        let how = match u {
            PinUse::Cut | PinUse::Kept => continue,
            PinUse::Unused => CycleHow::PinUnused,
            PinUse::NotHonoured if p.kept => CycleHow::PinKeptLate,
            PinUse::NotHonoured => CycleHow::PinNotHonoured,
            PinUse::Shadowed(_) => CycleHow::PinShadowed,
            PinUse::NoSuchField => CycleHow::PinNoSuchField,
        };
        notes.push(CycleNote {
            reader: Some((p.script.0, p.system.clone())),
            writer: None,
            component: p.component.0,
            field: row(p),
            how,
            row: None,
        });
    }
    notes
}

/// A system in a [`FrameOrder`]: its script's key and its plan index. None for the physics step.
pub type OrderAt = Option<(ScriptKey, usize)>;

/// A dependency a cycle dropped: from, to, and why ([`crate::order::Break`]).
pub type OrderBreak = (OrderAt, OrderAt, crate::order::Why<Field>);

/// An engine component a script may bind (logic.md 3.2; world-model.md 7.9): its name in a manifest (`pe.Light`, as
/// `pe_sdk::engine` declares it), its id, and whether scripts may write it. The world exports the table; a script may
/// bind no engine component the table leaves out, and may write one only where it carries its tag (every bound object
/// does) and the table allows it.
///
/// Another script's component a script names (`door.Hinge`, SDK 4) comes in the same table, under the name its manifest
/// gives it: the caller finds the id in the world, from the row of the asset its `uses` lists (7.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngineComponent<'a> {
    pub name: &'a str,
    pub id: ComponentId,
    pub scripts_may_write: bool,
    /// Of another script's component: that script's tag. With it switched off on an object, nobody reads the component there.
    pub tag: Option<ComponentId>,
}

/// The world's edit checks for one engine row a script wrote (logic.md 3.3; world-model.md 7.9): the component, the
/// object and the bytes; `Err` names the refused field or the reason, and faults the call.
pub type RowCheck<'a> = &'a dyn Fn(ComponentId, ObjectId, &[u8]) -> Result<(), String>;

/// [`RowCheck`], shared: a method's rows are checked from inside its caller's call (3.8), which no borrow reaches.
pub type Validate = Arc<dyn Fn(ComponentId, ObjectId, &[u8]) -> Result<(), String> + Send + Sync>;

/// Whether a script may not move or destroy an object now, shared as [`Validate`] is.
pub type Guard = Arc<dyn Fn(ObjectId) -> bool + Send + Sync>;

/// The components `manifest`'s systems use (bind or read) that its components don't list, as the refusal the author
/// reads, or `None` if every one is listed. A script lists every component its systems use, the engine's too (3.2):
/// the M1 recording's lamp wrote `pe.Light` without listing it, so it never bound and never ran, and nothing said so
/// (F5). The message names each use and the fix as the author types it, `script!`'s whole line with the missing names
/// added (@fable-reviewer, @astra-deliberator).
pub fn undeclared(manifest: &Manifest) -> Option<String> {
    let listed = |n: &str| manifest.components.iter().any(|c| c.name == n);
    let mut missing: Vec<(&str, &str)> = Vec::new();
    for s in &manifest.systems {
        let uses = s.bound.iter().map(|(n, _)| n.as_str()).chain(s.reads_other.iter().map(String::as_str));
        for n in uses.chain(s.sets.iter().map(|(n, _)| n.as_str())) {
            if !listed(n) && !missing.iter().any(|&(_, m)| m == n) {
                missing.push((&s.name, n));
            }
        }
    }
    if missing.is_empty() {
        return None;
    }
    // The names as `script!` takes them: an engine component by its pe-sdk type, `pe.Light` as `Light`.
    let typed = |n: &str| n.split_once('.').map_or(n, |(_, c)| c).to_string();
    let uses: Vec<String> = missing.iter().map(|(s, n)| format!("system {s} uses {n}")).collect();
    let theirs = manifest.components.iter().filter(|c| !pe_world::script::is_kept_for_it(&c.name));
    let mut components: Vec<String> = theirs.map(|c| typed(&c.name)).collect();
    components.extend(missing.iter().map(|&(_, n)| typed(n)));
    let systems: Vec<&str> = manifest.systems.iter().map(|s| s.name.as_str()).collect();
    let engine: Vec<String> = (missing.iter())
        .filter(|(_, n)| n.starts_with(manifest::ENGINE_PREFIX))
        .map(|&(_, n)| format!("{0} is pe_sdk::engine::{0}", typed(n)))
        .collect();
    // `script!`'s own line, so a script that names others keeps them.
    let named: Vec<String> = (manifest.uses.iter())
        .map(|u| format!("{} = \"{}\"", u.alias, u.asset.iter().map(|b| format!("{b:02x}")).collect::<String>()))
        .collect();
    let named = if named.is_empty() { String::new() } else { format!("uses: [{}], ", named.join(", ")) };
    let mut message = format!(
        "{}, which the script doesn't declare, so it would never run: a script lists every component its systems use, \
         the engine's too. Write `pe_sdk::script!({named}components: [{}], systems: [{}]);`",
        uses.join(", "),
        components.join(", "),
        systems.join(", ")
    );
    if !engine.is_empty() {
        message.push_str(&format!(" ({})", engine.join("; ")));
    }
    Some(message)
}

/// Whether a script is local (7.1 point 1, 7.5): its module imports a local-draw function, or it has a per-frame
/// system. A function of the module's bytes, so every machine answers alike.
pub fn is_local(script: &Script, manifest: &Manifest) -> bool {
    script.imports_local() || manifest.systems.iter().any(|s| s.context == manifest::Context::Frame)
}

/// What a local script may not do (7.5), as the refusal the author reads: anything that isn't a write of its player's
/// own values, and exposing methods, which no shared script could reach.
fn not_for_local(manifest: &Manifest) -> Option<String> {
    manifest.systems.iter().find_map(|s| {
        let what = match () {
            _ if s.context == manifest::Context::Method => "have methods",
            _ if s.creates => "create or destroy objects",
            _ if s.physics => "set velocities or place players",
            _ if !s.sets.is_empty() => "set other objects' fields",
            _ if !s.emits.is_empty() => "emit events",
            _ if !s.calls.is_empty() => "call another script's methods",
            _ => return None,
        };
        Some(format!("{}: a local script can't {what}", s.name))
    })
}

/// What `manifest` declares that the SDK can say and this engine can't run yet, as the refusal the author reads.
fn unbuilt(manifest: &Manifest, local: bool) -> Option<String> {
    manifest.systems.iter().find_map(|s| {
        let what = match s.context {
            manifest::Context::Link if local => "run a local script's pure links",
            manifest::Context::Link => return None,
            manifest::Context::Frame if local => return None,
            manifest::Context::Frame => "run per-frame systems",
            // What they last saw is world state, which a local script writes none of.
            manifest::Context::Step if local && !s.when.is_empty() => "have a local script's systems wait for a change",
            manifest::Context::Method | manifest::Context::Step => return None,
        };
        Some(format!("{}: this engine can't {what} yet", s.name))
    })
}

/// Same size and fields (name, kind, offset, count, colour space) as the engine's description: the SDK's copy of an
/// engine component must be byte-for-byte the engine's, and mean its floats the same way.
fn same_layout(engine: &ComponentDesc, declared: &ComponentDesc) -> bool {
    use pe_sim::FieldKind as S;
    // A script has no kind for a stored file's reference. It declares its bytes, which say nothing to it.
    let plain = |k: S, n: u32| if matches!(k, S::BlobRef | S::SimBlobRef) { (S::U64, n * 5) } else { (k, n) };
    let key = |f: &FieldDesc| (f.name.clone(), plain(f.kind, f.count), f.offset, f.color);
    engine.size() == declared.size() && engine.fields().iter().map(key).eq(declared.fields().iter().map(key))
}

/// The store's description of a component a script declares, under the id the world model assigned it.
pub fn component_desc(c: &manifest::Component, id: ComponentId) -> Result<ComponentDesc, pe_core::Error> {
    let fields = c.fields.iter().map(|f| {
        let d = FieldDesc::new(&f.name, sim_kind(f.kind), f.offset as usize, f.count);
        match f.color {
            Some(ColorSpace::LinearSrgb) => d.with_color(pe_sim::ColorSpace::LinearSrgb),
            None => d,
        }
    });
    ComponentDesc::new(id, &c.name, fields.collect())
}

fn sim_kind(k: FieldKind) -> pe_sim::FieldKind {
    use pe_sim::FieldKind as S;
    match k {
        FieldKind::U8 => S::U8,
        FieldKind::U16 => S::U16,
        FieldKind::U32 => S::U32,
        FieldKind::U64 => S::U64,
        FieldKind::I8 => S::I8,
        FieldKind::I16 => S::I16,
        FieldKind::I32 => S::I32,
        FieldKind::I64 => S::I64,
        FieldKind::F32 => S::F32,
        FieldKind::F64 => S::F64,
        FieldKind::Bool => S::Bool,
        FieldKind::ObjectId => S::ObjectRef,
        FieldKind::Pos => S::Pos,
        FieldKind::MemberKey => S::MemberKey,
        FieldKind::Hash => S::Hash,
    }
}

/// Why a script could not be bound to a world.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindError(pub String);

impl std::fmt::Display for BindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "bind: {}", self.0)
    }
}

impl std::error::Error for BindError {}

/// A script's manifest, read from a fresh instance.
pub fn read_manifest(script: &Script) -> Result<Manifest, BindError> {
    let mut i = script.instantiate(Box::new(NoServices)).map_err(|e| BindError(format!("instantiate: {e}")))?;
    let (packed, _) =
        i.call::<(), i64>("pe_manifest", (), 1 << 40).map_err(|f| BindError(format!("pe_manifest: {f:?}")))?;
    let (ptr, len) = ((packed as u64 & 0xffff_ffff) as usize, (packed as u64 >> 32) as usize);
    let bytes = i.memory().get(ptr..ptr.saturating_add(len)).ok_or(BindError("manifest outside memory".into()))?;
    manifest::decode(bytes).map_err(|e| BindError(e.to_string()))
}

/// One bound component of a system.
#[derive(Clone, Debug)]
struct Bound {
    id: ComponentId,
    access: Access,
    size: usize,
    /// For a link's input read through a reference: the binding that holds the object's id, and the id's offset in its
    /// row. None for the bound object's own row.
    through: Option<(usize, usize)>,
    /// A write binding's fields not marked `mut`, as (name, offset, length): a call that changes one faults (3.5).
    kept: Vec<(String, usize, usize)>,
}

/// A system, resolved against the world's components, with its batch layout. The layout is the script's: every
/// component any of its systems binds has one offset in the area, and every batch has room for the same number of
/// rows (a smaller last batch uses the same offsets). So a column stays where it was from one call to the next, and
/// the copy-in skip (3.3a (c)) works across systems.
#[derive(Clone, Debug)]
struct Plan {
    index: u32,
    name: String,
    /// None for a pure link, which the order places, a per-frame system (7.5), and a method, which its callers run.
    stage: Option<Stage>,
    method: bool,
    /// The methods it may call (3.8).
    calls: Arc<[call::Target]>,
    /// A pure link's layout; the batch's below is a step system's.
    link: Option<link::LinkPlan>,
    /// The fields it waits for (3.5b).
    when: Option<when::When>,
    creates: bool,
    physics: bool,
    emits: usize,
    bound: Vec<Bound>,
    /// What an object needs for it to run there.
    here: Here,
    reads_other: Vec<(ComponentId, usize)>,
    /// What it may set on other objects (3.3b).
    sets: Arc<[set::Sets]>,
    /// It may ask how many more objects it could make, which every object in the world decides (4.4).
    asks_room: bool,
    /// It may ask whether an object is on, which the objects above that one decide (3.2a).
    asks_on: bool,
    members: bool,
    draws: bool,
    rows: usize,
    ids_at: u32,
    columns: Vec<u32>,
    cmd_at: u32,
    cmd_cap: u32,
}

impl Plan {
    /// Whether it runs only where something changed: a pure link (3.7) or a system that waits for a change (3.5b).
    fn on_change(&self) -> bool {
        self.link.is_some() || self.when.is_some()
    }
}

/// The fields each system of a script reads, writes and reads as last step's, for the order (3.5), from its manifest
/// and its components' ids (one per manifest component, `pe.Pose` as [`pose::ID`]). A binding's field list gives
/// fields by index; a whole component (manifests v1 and v2, a binding without a list, an other-object read) is
/// [`WHOLE`], which [`at_field_grain`] widens. `pe.Pose` counts as all of `Transform`, which the host computes it from.
pub fn nodes_of(
    key: ScriptKey,
    born: u64,
    manifest: &Manifest,
    ids: &[ComponentId],
) -> Vec<crate::order::Node<SystemKey, Field>> {
    use crate::order::{Node, Side};
    let fields = |id: ComponentId, f: &manifest::Fields| -> Vec<Field> {
        match (id, f) {
            (pose::ID, f) if f.is_empty() => Vec::new(),
            (pose::ID, _) => vec![(ComponentId::TRANSFORM, WHOLE)],
            (_, manifest::Fields::All) => vec![(id, WHOLE)],
            (_, manifest::Fields::List(l)) => l.iter().map(|&i| (id, i)).collect(),
        }
    };
    let id_of = |name: &str| manifest.components.iter().position(|c| c.name == name).map(|k| ids[k]);
    (manifest.systems.iter().enumerate())
        .map(|(index, p)| {
            let mut n = Node::new((born, key, index as u32));
            // A `physics: true` system gives the physics step input by host call (velocities, placing players), so it
            // runs before PHYSICS; one declared `post_physics` can't, and its input reaches the next step (reported).
            n.feeds_physics = p.physics;
            n.stage = p.stage.map(|s| match s {
                Stage::PrePhysics => Side::Pre,
                Stage::PostPhysics => Side::Post,
            });
            for ((name, _), g) in p.bound.iter().zip(&p.grain) {
                let Some(id) = id_of(name) else { continue };
                n.reads.extend(fields(id, &g.reads));
                n.writes.extend(fields(id, &g.writes));
                n.prev.extend(fields(id, &g.prev));
            }
            // What it sets on other objects counts as a write: whoever reads it runs afterwards.
            for (name, g) in &p.sets {
                let Some(id) = id_of(name) else { continue };
                n.reads.extend(fields(id, &g.reads));
                n.writes.extend(fields(id, &g.writes));
            }
            for (name, &prev) in p.reads_other.iter().zip(&p.prev_other) {
                let Some(id) = id_of(name) else { continue };
                let to = if prev { &mut n.prev } else { &mut n.reads };
                to.extend(fields(id, &manifest::Fields::All));
            }
            // Any `reads:` entry lets the system query near objects and read their poses, both from Transforms
            // (`ctx.near`, `ctx.get::<Pose>`), which aren't declared apart: it reads all of Transform, as
            // last step's only when every entry is `prev` and the system reads no Transform field now.
            if !p.reads_other.is_empty() {
                let now = n.reads.iter().chain(&n.writes).any(|f| f.0 == ComponentId::TRANSFORM);
                let late = p.prev_other.iter().all(|&x| x) && !now;
                let to = if late { &mut n.prev } else { &mut n.reads };
                to.insert((ComponentId::TRANSFORM, WHOLE));
            }
            // A field read now and as last step's is read now (fable's F1): the current read wins, and a cycle
            // that closes is reported and broken like any other.
            let (writes, reads) = (n.writes.clone(), n.reads.clone());
            n.reads.retain(|f| !writes.contains(f));
            n.prev.retain(|f| !writes.contains(f) && !reads.contains(f));
            // What a link drives is its own: it writes after every other writer of the field (3.7).
            if p.context == manifest::Context::Link {
                n.last = n.writes.clone();
            }
            n
        })
        .collect()
}

/// The world's order (3.5) over `nodes`, whose systems are `names` (script key, system name), with the physics
/// table and the world's pins: the nodes are widened to field grain ([`at_field_grain`]), and each pin's reader is
/// found by its script and system name. One naming no system in `names` reads as past the nodes, which the order
/// counts unused. A pin names a component (`pe.Pose` counts as `Transform`): it covers every field of it the reader
/// reads. Returns the widened nodes and table with the order. The runner and the commit's preview both use it, so
/// the preview is the order the world would run.
pub fn world_order(
    mut nodes: Vec<crate::order::Node<SystemKey, Field>>,
    names: &[(ScriptKey, &str)],
    physics: &crate::order::Physics<Field>,
    pins: &[CyclePin],
) -> (Vec<crate::order::Node<SystemKey, Field>>, crate::order::Physics<Field>, crate::order::Order<Field>) {
    use crate::order::{At, PinUse, Why};
    let physics = at_field_grain(&mut nodes, physics);
    let reader_of =
        |p: &CyclePin| names.iter().position(|&(k, n)| k == p.script && n == p.system.as_str()).unwrap_or(usize::MAX);
    let component_of = |p: &CyclePin| if p.component == pose::ID { ComponentId::TRANSFORM } else { p.component };
    // Whether a pin names field `f`. A field pin matches the whole component's key too: a writer of the whole
    // component writes the field.
    let names_field = |p: &CyclePin, f: &Field| {
        f.0 == component_of(p)
            && match &p.field {
                PinField::All => true,
                PinField::Field(i) => f.1 == *i || f.1 == WHOLE,
                PinField::NoSuch(_) => false,
            }
    };
    // A kept pin turns its reader's `prev` reads of its fields current, however the `prev` arose (the author's mark,
    // or an all-`prev` `reads:` list's Transform): the world's choice outranks the script's. A field with its own row
    // is that row's: a kept component row leaves it alone (@fable-reviewer's F1).
    let own_row = |p: &CyclePin, f: &Field| {
        matches!(p.field, PinField::All)
            && pins.iter().any(|q| {
                (q.script, &q.system, component_of(q)) == (p.script, &p.system, component_of(p))
                    && matches!(q.field, PinField::Field(i) if i == f.1)
            })
    };
    let mut turned = vec![false; pins.len()];
    for (k, p) in pins.iter().enumerate().filter(|(_, p)| p.kept) {
        let Some(n) = nodes.get_mut(reader_of(p)) else { continue };
        let hit: Vec<Field> = n.prev.iter().filter(|f| names_field(p, f) && !own_row(p, f)).copied().collect();
        for f in &hit {
            n.prev.remove(f);
            n.reads.insert(*f);
        }
        turned[k] = !hit.is_empty();
    }
    let graph_pins: Vec<crate::order::Pin<Field>> = (pins.iter())
        .map(|p| {
            let reader = reader_of(p);
            let fields = (nodes.get(reader).map(|n| n.reads.iter().filter(|f| names_field(p, f)).copied().collect()))
                .unwrap_or_default();
            crate::order::Pin { reader, fields, kept: p.kept }
        })
        .collect();
    let mut o = crate::order::order_pinned(&nodes, &physics, &graph_pins);
    for (k, p) in pins.iter().enumerate() {
        if matches!(p.field, PinField::NoSuch(_)) {
            o.pins[k] = PinUse::NoSuchField;
        } else if p.kept {
            let r = reader_of(p);
            let late =
                (o.breaks.iter()).any(|b| b.to == At::System(r) && matches!(&b.why, Why::Read(f) if names_field(p, f)));
            if late {
                o.pins[k] = PinUse::NotHonoured;
            } else if turned[k] && o.pins[k] == PinUse::Unused {
                o.pins[k] = PinUse::Kept;
            }
        }
    }
    (nodes, physics, o)
}

/// Field grain across manifests (3.5): a whole-component use, [`WHOLE`], also stands for every field of that component
/// any system or the physics step names, so a whole write meets a field read and a whole read meets a field write.
/// Returns the physics table widened the same way.
pub fn at_field_grain(
    nodes: &mut [crate::order::Node<SystemKey, Field>],
    physics: &crate::order::Physics<Field>,
) -> crate::order::Physics<Field> {
    let mut named: BTreeMap<ComponentId, BTreeSet<u32>> = BTreeMap::new();
    let sets = nodes.iter().flat_map(|n| [&n.reads, &n.writes, &n.prev]).chain([&physics.reads, &physics.writes]);
    for &(c, i) in sets.flatten() {
        if i != WHOLE {
            named.entry(c).or_default().insert(i);
        }
    }
    let widen = |set: &mut BTreeSet<Field>| {
        let whole: Vec<ComponentId> = set.iter().filter(|f| f.1 == WHOLE).map(|f| f.0).collect();
        for c in whole {
            set.extend(named.get(&c).into_iter().flatten().map(|&i| (c, i)));
        }
    };
    for n in nodes.iter_mut() {
        widen(&mut n.reads);
        widen(&mut n.writes);
        widen(&mut n.last);
        widen(&mut n.prev);
        let (writes, reads) = (n.writes.clone(), n.reads.clone());
        n.reads.retain(|f| !writes.contains(f));
        n.prev.retain(|f| !writes.contains(f) && !reads.contains(f));
    }
    let mut p = physics.clone();
    widen(&mut p.reads);
    widen(&mut p.writes);
    p
}

fn align(x: usize) -> usize {
    x.div_ceil(BATCH_ALIGN) * BATCH_ALIGN
}

/// The largest batch that fits the area with a command buffer of a quarter of it, and its offsets.
fn layout(cap: usize, sizes: &[usize]) -> Option<(usize, u32, Vec<u32>, u32, u32)> {
    let cmd_cap = (cap / 4) / 8 * 8;
    let at = |rows: usize| {
        let ids = align(HEADER_BYTES);
        let mut end = ids + 16 * rows;
        let mut cols = Vec::with_capacity(sizes.len());
        for s in sizes {
            let c = align(end);
            cols.push(c as u32);
            end = c + s * rows;
        }
        let cmd = align(end);
        (cmd + cmd_cap <= cap).then_some((rows, ids as u32, cols, cmd as u32, cmd_cap as u32))
    };
    let per_row = 16 + sizes.iter().sum::<usize>();
    let room = cap.saturating_sub(cmd_cap + align(HEADER_BYTES) + BATCH_ALIGN * (sizes.len() + 1));
    let mut rows = room / per_row;
    while rows > 0 {
        if let Some(l) = at(rows) {
            return Some(l);
        }
        rows -= 1;
    }
    None
}

/// A column the area holds that equals the store's rows for the ids the area holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Resident {
    at: u32,
    id: ComponentId,
    bytes: usize,
}

/// What one pure link drives ([`Loaded::drives`]).
pub struct Drive<'a> {
    pub link: &'a str,
    /// The components an object needs for the link to run there, the script's tag among them.
    pub needs: Vec<ComponentId>,
    pub component: ComponentId,
    /// The fields of `component` the link writes; `None`: all.
    pub fields: Option<Vec<u32>>,
}

/// A script bound to a world: its module, its manifest resolved against the world's components, and its live
/// instance.
pub struct Loaded {
    key: ScriptKey,
    /// The script's tag (logic.md 3.2): an object runs the script while it carries the tag, every system binds it
    /// implicitly, every object the script creates gets it, and the script may destroy only objects carrying it.
    tag: ComponentId,
    /// The tag's row size in the registry: zero for the world's tag (pe-world `tag_desc`); a create writes that
    /// many zeros.
    tag_size: usize,
    script: Script,
    manifest: Manifest,
    components: Vec<ComponentId>,
    /// The tag that each script's component among them goes with.
    tags: Arc<BTreeMap<ComponentId, ComponentId>>,
    plans: Vec<Plan>,
    inst: Instance,
    /// The engine components the script binds (3.2): never created by a command; their written rows go through the
    /// world's edit checks.
    engine: Vec<ComponentId>,
    /// Other scripts' components it binds (7.5): written as its own are, but never created by a command.
    theirs: Vec<ComponentId>,
    /// What the area holds from the last accepted call this stage, for the copy-in skip.
    resident: Vec<Resident>,
    resident_ids: Vec<ObjectId>,
    /// Its pure links' instance (3.7).
    links: link::Links,
    /// Where its marks are, if it has a link or a system that waits for a change.
    marks: Option<ComponentId>,
    /// Where it is marked as stopped on an object (3.6). A version from before there were such marks has none, and stops
    /// everywhere.
    stops: Option<ComponentId>,
    /// Where each of them has to look, by plan index.
    looks: BTreeMap<usize, Look>,
    /// The frame the script's asset first activated: its age in the order (3.5). 0 until the caller sets it, which
    /// leaves the key to decide.
    born: u64,
    /// A guest committed it (world-model.md 7.8a).
    guest: bool,
    /// The frame its version activated: the later, the newer (4.5).
    activated: Frame,
    /// Its instance ran since it was last as after instantiation, and whether that was in an earlier frame, so that it
    /// goes back before it runs again.
    used: bool,
    stale: bool,
}

impl Loaded {
    /// Bind `script` (whose manifest is `manifest`, from [`read_manifest`]) with its own components under `own_ids`,
    /// in the manifest's order, its tag under `tag`, and the engine components it names (`pe.` names) from `engine`.
    /// Every one must already be in `registry`: each own component with the description [`component_desc`] gives,
    /// each engine component with the layout the script declared, the tag under the world's description (3.2).
    pub fn bind(
        key: ScriptKey,
        script: Script,
        manifest: Manifest,
        own_ids: &[ComponentId],
        tag: ComponentId,
        engine: &[EngineComponent<'_>],
        registry: &Registry,
    ) -> Result<Loaded, BindError> {
        if is_local(&script, &manifest) {
            return Err(BindError(
                "a local script: it runs on each player's own machine, never as a shared one".into(),
            ));
        }
        Loaded::bind_as(false, key, script, manifest, own_ids, tag, engine, registry)
    }

    /// [`Loaded::bind`] for either kind of script. A local one runs only in [`local::LocalLogic`].
    #[allow(clippy::too_many_arguments)]
    fn bind_as(
        local: bool,
        key: ScriptKey,
        script: Script,
        manifest: Manifest,
        own_ids: &[ComponentId],
        tag: ComponentId,
        engine: &[EngineComponent<'_>],
        registry: &Registry,
    ) -> Result<Loaded, BindError> {
        if let Some(message) = unbuilt(&manifest, local) {
            return Err(BindError(message));
        }
        let own = manifest.components.iter().filter(|c| manifest::is_own(&c.name)).count();
        if own_ids.len() != own {
            return Err(BindError(format!("{} ids for {own} components", own_ids.len())));
        }
        if let Some(message) = undeclared(&manifest) {
            return Err(BindError(message));
        }
        // One id per manifest component: the script's own in order, the engine's from the table.
        let mut next_own = own_ids.iter();
        let mut ids = Vec::with_capacity(manifest.components.len());
        let (mut engine_ids, mut theirs) = (Vec::new(), Vec::new());
        let mut tags: BTreeMap<ComponentId, ComponentId> = own_ids.iter().map(|&c| (c, tag)).collect();
        for c in &manifest.components {
            if manifest::is_own(&c.name) {
                ids.push(*next_own.next().expect("counted above"));
                continue;
            }
            // `pe.Pose` is computed by the runner, never a store column: its layout is checked against its own.
            if c.name == pose::NAME {
                let declared =
                    component_desc(c, pose::ID).map_err(|e| BindError(format!("component {}: {e}", c.name)))?;
                if !same_layout(&pose::desc(), &declared) {
                    return Err(BindError(format!("{}: the layout differs from the engine's", c.name)));
                }
                ids.push(pose::ID);
                continue;
            }
            let other = manifest::is_theirs(&c.name);
            let Some(e) = engine.iter().find(|e| e.name == c.name) else {
                if other {
                    return Err(BindError(format!(
                        "{}: the script it belongs to isn't here, or has no such component",
                        c.name
                    )));
                }
                return Err(BindError(format!("{} is not an engine component scripts may bind", c.name)));
            };
            let declared = component_desc(c, e.id).map_err(|e| BindError(format!("component {}: {e}", c.name)))?;
            if !registry.get(e.id).is_some_and(|have| same_layout(have, &declared)) {
                let whose = if other { "its own script's version of it" } else { "the engine's" };
                return Err(BindError(format!("{}: the layout differs from {whose}", c.name)));
            }
            if other && (ids.contains(&e.id) || own_ids.contains(&e.id)) {
                return Err(BindError(format!("{}: listed already, under another name", c.name)));
            }
            ids.push(e.id);
            tags.extend(e.tag.map(|t| (e.id, t)));
            if other { &mut theirs } else { &mut engine_ids }.push(e.id);
        }
        let ids = ids.as_slice();
        if ids.contains(&tag) {
            return Err(BindError("the tag's id is one of the declared components' ids".into()));
        }
        let Some(tag_desc) = registry.get(tag) else {
            return Err(BindError("the script's tag is not registered".into()));
        };
        let tag_size = tag_desc.size();
        for (c, &id) in manifest.components.iter().zip(ids) {
            if engine_ids.contains(&id) || theirs.contains(&id) || id == pose::ID {
                continue;
            }
            let want = component_desc(c, id).map_err(|e| BindError(format!("component {}: {e}", c.name)))?;
            if registry.get(id) != Some(&want) {
                return Err(BindError(format!("component {} is not registered as declared", c.name)));
            }
        }
        let resolve = |system: &str, name: &str| {
            let k = manifest.components.iter().position(|c| c.name == name);
            k.map(|k| (ids[k], manifest.components[k].size as usize))
                .ok_or_else(|| BindError(format!("system {system}: component {name} is not one the script declares")))
        };
        // Checked here and not only where it is built: a module can come from anywhere.
        let writable = |system: &str, name: &str, id: ComponentId, writes: &manifest::Fields, how: &str| {
            if id == pose::ID || engine.iter().find(|e| e.id == id).is_some_and(|e| !e.scripts_may_write) {
                return Err(BindError(format!("system {system}: scripts may not write {name}")));
            }
            let part = pe_world::script::writable_fields(id).filter(|_| engine_ids.contains(&id));
            let Some(part) = part else { return Ok(()) };
            let c = manifest.components.iter().find(|c| c.name == name).expect("resolved above");
            let may = |i: u32| c.fields.get(i as usize).is_some_and(|f| part.contains(&f.name.as_str()));
            if matches!(writes, manifest::Fields::List(l) if l.iter().all(|&i| may(i))) {
                return Ok(());
            }
            let may = part.iter().map(|f| format!("`{f}`")).collect::<Vec<_>>().join(", ");
            Err(BindError(format!(
                "system {system}: scripts may write only {may} of {name}. Name it: `{how}{} {{ mut {} }}]`",
                name.trim_start_matches(manifest::ENGINE_PREFIX),
                part.join(", "),
            )))
        };
        let cap = manifest.batch_cap as usize;
        // The script's columns: every component a step system binds, in the manifest's order. A link has its own layout.
        let is_link = |s: &manifest::System| s.context == manifest::Context::Link;
        let used: Vec<usize> = (0..manifest.components.len())
            .filter(|&k| {
                (manifest.systems.iter().filter(|s| !is_link(s)))
                    .any(|s| s.bound.iter().any(|(n, _)| *n == manifest.components[k].name))
            })
            .collect();
        let sizes: Vec<usize> = used.iter().map(|&k| manifest.components[k].size as usize).collect();
        // A method's values are at the area's end (`VALUES_BYTES`), past what every batch uses.
        let has_method = manifest.systems.iter().any(|s| s.context == manifest::Context::Method);
        let rows_cap = cap.saturating_sub(if has_method { VALUES_BYTES } else { 0 });
        let (rows, ids_at, at, cmd_at, cmd_cap) = layout(rows_cap, &sizes)
            .ok_or_else(|| BindError("one row of every bound component does not fit the batch area".into()))?;
        let column_of =
            |id: ComponentId| at[used.iter().position(|&k| ids[k] == id).expect("bound components are used")];
        // Its marks, one after another (`manifest::decode`).
        let marks = manifest.components.iter().position(|c| c.name == pe_world::script::MARKS_NAME).map(|k| ids[k]);
        let stops = manifest.components.iter().position(|c| c.name == pe_world::script::STOPS_NAME).map(|k| ids[k]);
        let mark =
            |index: usize| manifest.systems[..index].iter().filter(|s| s.has_mark()).count() * manifest::MARK as usize;
        if marks.is_none() && manifest.systems.iter().any(manifest::System::has_mark) {
            return Err(BindError("a script with links, or that waits for a change, has nowhere for its marks".into()));
        }
        let mut plans = Vec::new();
        for (index, s) in manifest.systems.iter().enumerate() {
            let mut bound = Vec::new();
            // A manifest built by hand, or by an older decoder's caller, may leave `through` short: own rows.
            let through = s.through.iter().copied().chain(std::iter::repeat(None));
            for (((name, access), grain), through) in s.bound.iter().zip(&s.grain).zip(through) {
                let (id, size) = resolve(&s.name, name)?;
                let through = match through {
                    None => None,
                    Some((of, field)) => {
                        let holder =
                            s.bound.get(of).and_then(|(n, _)| manifest.components.iter().find(|c| c.name == *n));
                        let f = holder.and_then(|c| c.fields.get(field)).ok_or_else(|| {
                            BindError(format!("system {}: {name} goes through a field that isn't there", s.name))
                        })?;
                        Some((of, f.offset as usize))
                    }
                };
                if bound.iter().any(|b: &Bound| b.id == id && b.through == through) {
                    return Err(BindError(format!("system {}: {name} is bound twice", s.name)));
                }
                if *access == Access::Write {
                    writable(&s.name, name, id, &grain.writes, "write: [r: ")?;
                }
                // The fields a write binding doesn't mark `mut`: their bytes must come back as they went in.
                let kept = match (&grain.writes, manifest.components.iter().find(|c| c.name == *name)) {
                    (manifest::Fields::List(_), Some(c)) => (c.fields.iter().enumerate())
                        .filter(|&(i, _)| !grain.writes.has(i as u32))
                        .map(|(_, f)| (f.name.clone(), f.offset as usize, (f.kind.size() * f.count) as usize))
                        .collect(),
                    _ => Vec::new(),
                };
                bound.push(Bound { id, access: *access, size, through, kept });
            }
            // A method may need nothing of its object but the tag.
            if bound.is_empty() && s.context != manifest::Context::Method {
                return Err(BindError(format!("system {} binds no component", s.name)));
            }
            let reads_other = s.reads_other.iter().map(|n| resolve(&s.name, n)).collect::<Result<Vec<_>, _>>()?;
            let mut sets = Vec::with_capacity(s.sets.len());
            for (name, g) in &s.sets {
                let (id, size) = resolve(&s.name, name)?;
                writable(&s.name, name, id, &g.writes, "sets: [")?;
                let c = manifest.components.iter().find(|c| c.name == *name).expect("resolved above");
                sets.push(set::Sets::new(c, (id, size), g, engine_ids.contains(&id)));
            }
            let (columns, link) = if is_link(s) {
                let of = |(n, _): &(String, Access)| {
                    manifest.components.iter().find(|c| c.name == *n).expect("resolved above")
                };
                let components: Vec<_> = s.bound.iter().map(of).collect();
                (Vec::new(), Some(link::LinkPlan::new(s, &components, cap, mark(index)).map_err(BindError)?))
            } else {
                (bound.iter().map(|b| column_of(b.id)).collect(), None)
            };
            let find = |name: &str| {
                let k = manifest.components.iter().position(|c| c.name == name)?;
                Some((ids[k], &manifest.components[k]))
            };
            let when = when::When::new(s, mark(index), find).map_err(BindError)?;
            let join = join_of(&bound, tag);
            // Without its own data a system has nothing to do. An engine component that is off only does nothing itself, and
            // another script's data is read as it is.
            let on = join.iter().copied().filter(|c| *c == tag || own_ids.contains(c)).collect();
            plans.push(Plan {
                here: Here { join, on },
                when,
                index: index as u32,
                name: s.name.clone(),
                stage: s.stage,
                method: s.context == manifest::Context::Method,
                calls: call::Target::of(&manifest, s).map_err(BindError)?,
                link,
                creates: s.creates,
                physics: s.physics,
                emits: s.emits.len(),
                bound,
                reads_other,
                sets: sets.into(),
                asks_room: s.creates && script.asks("room"),
                asks_on: script.asks("is_on"),
                members: s.members,
                draws: s.draws,
                rows,
                ids_at,
                columns,
                cmd_at,
                cmd_cap,
            });
        }
        let mut inst = script.instantiate(Box::new(NoServices)).map_err(|e| BindError(format!("instantiate: {e}")))?;
        if manifest.systems.iter().any(is_link) {
            let globals = inst.global_bits();
            if !link::stack_is_first(inst.memory(), &globals, manifest.batch_addr as usize) {
                return Err(BindError("the module's stack isn't at the bottom of its memory".into()));
            }
        }
        let end = (manifest.batch_addr as usize).checked_add(cap);
        if !(manifest.batch_addr as usize).is_multiple_of(BATCH_ALIGN) || end.is_none_or(|e| e > inst.memory().len()) {
            return Err(BindError("the batch area is misaligned or outside the module's memory".into()));
        }
        Ok(Loaded {
            key,
            engine: engine_ids,
            theirs,
            tag,
            tag_size,
            script,
            manifest,
            components: ids.to_vec(),
            tags: Arc::new(tags),
            plans,
            inst,
            resident: Vec::new(),
            resident_ids: Vec::new(),
            links: link::Links::default(),
            marks,
            stops,
            looks: BTreeMap::new(),
            born: 0,
            guest: false,
            activated: Frame(0),
            used: false,
            stale: false,
        })
    }

    /// The name of its system at plan index `pi` (a [`FrameOrder`]'s index).
    pub fn system_name(&self, pi: usize) -> Option<&str> {
        self.plans.get(pi).map(|p| p.name.as_str())
    }

    pub fn key(&self) -> ScriptKey {
        self.key
    }

    /// Where its marks on the objects it is stopped on are, if it has any place for them.
    pub fn stops(&self) -> Option<Stops> {
        self.stops.map(|at| Stops { at, since: self.activated.0 })
    }

    /// What its searches leave out where `out` are out of play.
    fn view(&self, out: &Arc<Out>) -> View {
        View { out: Arc::clone(out), tags: Arc::clone(&self.tags) }
    }

    /// Brings where system `pi`, which runs only where something changed, has to look to `store`'s state, reports what it
    /// reads to `gather`, and says whether it is at rest on every object. The objects this went over are added to `steps`,
    /// and those compared to `report`.
    #[allow(clippy::too_many_arguments)]
    fn look(
        &mut self,
        pi: usize,
        plan: &Plan,
        store: &SimStore,
        out: &Arc<Out>,
        per_player: Option<&Arc<dyn PerPlayer>>,
        gather: &mut Gather,
        steps: &mut u64,
        report: &mut StageReport,
    ) -> bool {
        let (marks, stops) = (self.marks.expect("bound with marks"), self.stops());
        let mut look = self.looks.remove(&pi).unwrap_or_default();
        *steps += look.follow(plan, marks, self.stops, store, out, per_player);
        let rests = |o| match &plan.when {
            _ if is_stopped(stops, store, o) => true,
            Some(w) => w.rests(marks, o, store, per_player),
            None => link::rests(self, plan, o, store, per_player),
        };
        let (compared, missed) = look.compare(&plan.here, store, rests);
        report.looks_compared += compared;
        if missed {
            report.looks_missed += 1;
            *steps += look.follow(plan, marks, self.stops, store, out, per_player);
        }
        if !gather.off {
            *steps += look.report(plan, store, gather);
        }
        if cfg!(debug_assertions) {
            look.check(&plan.here, store, out, rests);
        }
        let rests = look.unsure.is_empty();
        self.looks.insert(pi, look);
        rests
    }

    /// What its pure links drive (3.7), in manifest order.
    pub fn drives(&self) -> Vec<Drive<'_>> {
        let links = self.plans.iter().zip(&self.manifest.systems).filter(|(p, _)| p.link.is_some());
        links
            .flat_map(|(p, s)| {
                (p.bound.iter().zip(&s.grain)).filter(|(b, _)| b.access == Access::Write).map(|(b, g)| {
                    let fields = match &g.writes {
                        manifest::Fields::All => None,
                        manifest::Fields::List(l) => Some(l.clone()),
                    };
                    Drive { link: p.name.as_str(), needs: p.here.join.clone(), component: b.id, fields }
                })
            })
            .collect()
    }

    /// Sets the frame the script's asset first activated (world-model.md 6.6's `born`), its age in the order (3.5).
    pub fn set_born(&mut self, born: Frame) {
        self.born = born.0;
    }

    pub fn born(&self) -> Frame {
        Frame(self.born)
    }

    /// Sets the domain's step at which the script's version first ran (`ModuleRow::changed`), which says how new it is
    /// (4.5), and whether a guest committed it (world-model.md 7.8a).
    pub fn set_activated(&mut self, activated: Frame, guest: bool) {
        (self.activated, self.guest) = (activated, guest);
    }

    /// What decides whether it is the one that is stopped for all: a guest's before anyone else's, then the newest.
    fn stops_by(&self) -> (bool, Frame) {
        (self.guest, self.activated)
    }

    /// The order's nodes for this script's systems ([`nodes_of`]).
    fn nodes(&self) -> Vec<crate::order::Node<SystemKey, Field>> {
        nodes_of(self.key, self.born, &self.manifest, &self.components)
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Its components' ids, one per manifest component, as bound (`pe.Pose` as [`pose::ID`]).
    pub fn component_ids(&self) -> &[ComponentId] {
        &self.components
    }

    /// Back to the instance's state after instantiation (5.1), or a fresh instance if its memory grew.
    fn reset(&mut self) {
        if !self.inst.reset() {
            self.inst = self.script.instantiate(Box::new(NoServices)).expect("instantiated once at bind");
        }
        (self.used, self.stale) = (false, false);
        self.resident.clear();
        self.resident_ids.clear();
    }

    /// A new frame, or a new pass of a local script: its memory goes back to the start, but only if it runs in it.
    fn begin(&mut self) {
        self.stale = self.used;
    }

    /// Before its instance runs, or its memory is written.
    fn enter(&mut self) {
        if self.stale {
            self.reset();
        }
        self.used = true;
    }
}

/// An event a system emitted, for the events stage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub script: ScriptKey,
    pub system: String,
    /// The event type's index in the system's `emits` list.
    pub index: u32,
    /// The object whose row emitted it.
    pub object: ObjectId,
    pub bytes: Vec<u8>,
}

/// A fault (3.6): the call's writes and commands were discarded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FaultReport {
    pub script: ScriptKey,
    /// Empty for [`Fault::StepFuel`], which is no one system's.
    pub system: String,
    pub frame: Frame,
    pub fault: Fault,
}

/// A script that failed on an object and rests there from now on (3.6). It goes on everywhere else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StopReport {
    pub script: ScriptKey,
    pub system: String,
    pub object: ObjectId,
    pub frame: Frame,
    /// The domain's step, as the mark has it.
    pub step: u64,
    pub fault: Fault,
}

/// What one stage did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StageReport {
    /// Rows systems changed, in the order they were written.
    pub written: Vec<(ComponentId, ObjectId)>,
    /// Objects created, in order, each with its spawner (the bound object whose row created it): the world sizes a
    /// new object from its spawner's world scale (world-model.md 3.5).
    pub created: Vec<(ObjectId, ObjectId)>,
    /// The objects destroy commands named, in order (each removed with the tagged objects beneath it).
    pub destroyed: Vec<ObjectId>,
    /// Every object the destroys removed, in order, for the world's tombstones (world-model.md 9.2a).
    pub removed: Vec<ObjectId>,
    /// Objects beneath a destroyed one that did not carry the script's tag: made roots in place, with what is
    /// beneath them.
    pub orphaned: Vec<ObjectId>,
    /// Commands and writes that did not happen, each with the object it named: not faults (3.3). A destroy the guard
    /// or the world refused (the object stays), a copy, velocity or place the world refused (world-model.md 7.9), and
    /// a `Transform` write on a held object (the holder's pose wins; the row keeps its value).
    pub refused: Vec<(ObjectId, Refused)>,
    /// The scripts a create or a copy was refused to for want of room, each with its first reason this stage: for the
    /// author.
    pub no_room: BTreeMap<ScriptKey, NoRoom>,
    /// Every object the copies made, in order (world-model.md 7.9).
    pub copied: Vec<ObjectId>,
    /// Velocities given, in order: each `set_velocity`, and each copied object with its copy's launch.
    pub launched: Vec<Launch>,
    /// Player bodies placed, in order (world-model.md 8.2).
    pub placed: Vec<ObjectId>,
    pub events: Vec<Event>,
    /// Faults, in order. Every one except [`Fault::HostStack`] is world state: the caller records it.
    /// Of whole scripts: what stops one on a single object is in `stops`.
    pub faults: Vec<FaultReport>,
    /// Where scripts failed on one object, in order. The mark is written already.
    pub stops: Vec<StopReport>,
    /// `pe_run` calls made, and the fuel they used.
    pub calls: u32,
    pub fuel: u64,
    /// What the frame's scripts have used of its budget so far, in fuel (4.5).
    pub work: u64,
    /// What their links have used of theirs so far (3.7), and on how many objects one was due in this stage and has to
    /// wait for a later frame.
    pub turns: u64,
    pub waiting: u32,
    /// Column bytes copied in, and skipped because the area held them unchanged.
    pub copied_in: u64,
    pub skipped_in: u64,
    /// Batches run, and the host's merge-walk steps over sorted column ids to find the bound objects and their rows:
    /// host work fuel does not meter, so it is linear in the bound columns' lengths per call, whatever batch size the
    /// script declares (shader-reviewer, 569cf551). For one that runs only where something changed, the objects it went
    /// over: those that changed, not those at rest (3.7). Two machines may count differently there, since it goes by what
    /// each remembers.
    pub batches: u32,
    pub join_steps: u64,
    /// The objects compared, going round, with what the links and waiting systems remember of them (3.7), and
    /// how many of those had left one out.
    /// Local, not world state. Any `looks_missed` is a fault of the engine: this machine may have been out of step.
    pub looks_compared: u64,
    pub looks_missed: u32,
    /// The objects compared, going round, with where the searches have them (3.4) and with the list of what is out of play
    /// (3.2), and the differences found. Local, not world state. Any `near_missed` is a fault of the engine: this machine may have been out of step.
    pub near_compared: u64,
    pub near_missed: u32,
    /// Times the floating-point environment had changed at a guest entry and was restored (5.2b; N11). Local,
    /// not world state.
    pub fp_resets: u32,
    /// What each script touched and read, for re-solve step 4's reach: one per script bound to some object this
    /// stage, in the order the scripts ran. Not world state.
    pub touches: Vec<Touch>,
}

/// What one script touched and read in one stage, for re-solve step 4's reach (pe-world's `ScriptTouch`; logic.md
/// 3.5a). A call's outputs depend only on its bound rows, the frame, the
/// seed and the objects listed here, so a script none of whose `touched` or `reads` changed computes the same.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Touch {
    pub script: ScriptKey,
    /// Some system with bound objects this stage declares a non-empty `reads_other`, so it may read any object, or reads
    /// the member list, which no object holds, or calls methods, which run on any object (3.8).
    pub reads_other: bool,
    /// Sorted, deduplicated: every system's bound objects, skipped systems' included (the script is faulted, or
    /// faulted earlier this frame), and every object its commands named or changed: creates, destroy targets, what
    /// the destroys removed or orphaned. Kept when a call faults: its fault was decided by what it read.
    pub touched: Vec<ObjectId>,
    /// Sorted, deduplicated, disjoint from `touched`: what the stage read without binding or changing it: the
    /// ancestors of objects whose `pe.Pose` was read and of destroy targets (an orphan keeps its world pose), and the
    /// whole subtree of every destroy (which objects carry the tag, which are held), refused ones included.
    pub reads: Vec<ObjectId>,
}

/// A script's [`Touch`] as it is gathered over a stage.
#[derive(Default)]
struct Gather {
    /// Nobody reads it ([`StageCtx::touches`]): it takes in nothing that costs a step for each object.
    off: bool,
    reads_other: bool,
    touched: BTreeSet<ObjectId>,
    reads: BTreeSet<ObjectId>,
    /// Objects whose ancestors are already in `reads`, so a walk stops at the first one it meets.
    walked: BTreeSet<ObjectId>,
}

impl Gather {
    /// One system's bound objects, whether its call runs or is skipped.
    fn bind(&mut self, plan: &Plan, objects: &[ObjectId], store: &SimStore) {
        if objects.is_empty() || self.off {
            return;
        }
        let asks = plan.members || plan.asks_room || plan.asks_on || !plan.sets.is_empty();
        self.reads_other |= !plan.reads_other.is_empty() || !plan.calls.is_empty() || asks;
        self.touched.extend(objects.iter().copied());
        if plan.bound.iter().any(|b| b.id == pose::ID && b.through.is_none()) {
            for &o in objects {
                self.ancestors(store, o);
            }
        }
    }

    /// Every ancestor of `id` into `reads`.
    fn ancestors(&mut self, store: &SimStore, id: ObjectId) {
        let mut at = id;
        while !self.off && self.walked.insert(at) {
            let Some(p) = store.parent(at) else { break };
            self.reads.insert(p);
            at = p;
        }
    }

    /// What the methods a system called touched and read, as its own.
    fn absorb(&mut self, o: Gather) {
        self.reads_other |= o.reads_other;
        self.touched.extend(o.touched);
        self.reads.extend(o.reads);
    }

    fn finish(self, script: ScriptKey) -> Option<Touch> {
        if self.touched.is_empty() || self.off {
            return None;
        }
        let reads = self.reads.difference(&self.touched).copied().collect();
        Some(Touch { script, reads_other: self.reads_other, touched: self.touched.into_iter().collect(), reads })
    }
}

impl StageReport {
    /// All that failed: on single objects first, then whole scripts.
    pub fn failures(&self) -> Vec<FaultReport> {
        let on_objects = self.stops.iter().map(|s| {
            let (script, system, fault) = (s.script, s.system.clone(), s.fault.clone());
            FaultReport { script, system, frame: s.frame, fault }
        });
        on_objects.chain(self.faults.iter().cloned()).collect()
    }

    /// Append what one applied call did.
    fn absorb(&mut self, part: StageReport) {
        self.written.extend(part.written);
        self.created.extend(part.created);
        self.destroyed.extend(part.destroyed);
        self.removed.extend(part.removed);
        self.orphaned.extend(part.orphaned);
        self.refused.extend(part.refused);
        for (key, why) in part.no_room {
            self.no_room.entry(key).or_insert(why);
        }
        self.copied.extend(part.copied);
        self.launched.extend(part.launched);
        self.placed.extend(part.placed);
        self.events.extend(part.events);
    }
}

/// Why a command or a write did not happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The world's guard said no for this object of the subtree: held, or locked. For a `Transform` write, the
    /// object itself is held.
    Guarded(ObjectId),
    /// Somebody else made this object, and a guest the one the call ran on (world-model.md 7.8a).
    NotYours(ObjectId),
    /// An object to keep could not be made a root in place (the store's transform limits).
    Orphan(ObjectId, String),
    /// The world's own destroy refused it.
    World(String),
    /// The world refused a copy, a velocity or a place (pe-world `ActError::Refused`): gone, held, live, or past a
    /// limit.
    Command(String),
    /// A create or a copy past what scripts may make (4.4), with the object that asked for it.
    NoRoom(NoRoom),
}

/// Which of the limits on what scripts make was in the way (4.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoRoom {
    /// The script made all it may in this step ([`MAX_MADE_PER_STEP`]).
    Step,
    /// The world holds all that scripts may bring it to ([`MAX_SCRIPT_OBJECTS`]).
    World,
}

impl std::fmt::Display for NoRoom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NoRoom::Step => write!(
                f,
                "it tried to make more than {MAX_MADE_PER_STEP} objects in one step, the most a script may; the rest \
                 weren't made. Spread them over several steps (ctx.room() says how many more fit)"
            ),
            NoRoom::World => write!(
                f,
                "scripts may bring the world to {MAX_SCRIPT_OBJECTS} objects and it is full, so what it tried to make \
                 wasn't made. Destroy some first (ctx.room() says how many more fit)"
            ),
        }
    }
}

/// What scripts made in the frame under way, against the limits (4.4). Counted from the store and the frame's commands
/// alone, so it is the same on every machine, whichever scripts' modules it holds.
#[derive(Clone, Debug, Default)]
struct Made {
    /// The objects with a script's tag as the frame began, one for each tag. A stopped script's count, and so do those of
    /// one whose module this machine lacks.
    held: u32,
    /// What all scripts made since. Not what they destroyed: its place is free from the next frame, so making and
    /// destroying in turns does no more work in a frame than making alone.
    all: u32,
    by_script: BTreeMap<ScriptKey, u32>,
    /// What this stage made for guests (world-model.md 7.8a): the world's own counts have it from the next stage.
    guests: Guests,
}

impl Made {
    fn at_start(store: &SimStore) -> Made {
        let tags = store.registry().iter().filter(|d| d.name() == pe_world::script::TAG_NAME);
        let held = tags.map(|d| store.count(d.id())).sum::<usize>();
        Made { held: u32::try_from(held).unwrap_or(u32::MAX), ..Made::default() }
    }

    fn total(&self) -> u32 {
        self.held.saturating_add(self.all)
    }

    /// Whether script `key` may make `n` more.
    fn check(&self, key: ScriptKey, n: u32) -> Result<(), NoRoom> {
        let mine = self.by_script.get(&key).copied().unwrap_or(0);
        if mine.saturating_add(n) > MAX_MADE_PER_STEP {
            Err(NoRoom::Step)
        } else if self.total().saturating_add(n) > MAX_SCRIPT_OBJECTS {
            Err(NoRoom::World)
        } else {
            Ok(())
        }
    }

    fn room(&self, key: ScriptKey) -> u32 {
        let mine = self.by_script.get(&key).copied().unwrap_or(0);
        MAX_MADE_PER_STEP.saturating_sub(mine).min(MAX_SCRIPT_OBJECTS.saturating_sub(self.total()))
    }

    fn add(&mut self, key: ScriptKey, n: u32) {
        *self.by_script.entry(key).or_insert(0) += n;
        self.all += n;
    }
}

/// The world's own destroy of an object and its subtree.
pub type WorldDestroy = dyn FnMut(&mut SimStore, ObjectId) -> Result<(), pe_core::Error>;

/// What the world gives one stage besides the store. Only std, pe-core and pe-sim types, so the world can drive the
/// runner through a closure without depending on pe-logic.
pub struct StageCtx<'a> {
    pub line: LineId,
    pub rate_hz: u32,
    /// The steps of the domain's earlier sessions (pe-world `World::steps_before`): what scripts count by is these and
    /// the store's frame ([`step_of`]). 0: a domain in its first session.
    pub steps_before: u64,
    pub stage: Stage,
    /// Scripts marked faulted in the world's state (3.6): they do not run.
    pub faulted: &'a BTreeSet<ScriptKey>,
    /// True for an object a script may not destroy now: held, or locked (3.3). None: no object is.
    pub guard: Option<Guard>,
    /// The world's destroy (tombstones and the like). None: `SimStore::destroy`. **Its effects must live in the
    /// store:** the runner undoes a refused destroy, and every command of a call that faults, by restoring the store
    /// (3.3, 3.6), and cannot undo anything kept elsewhere.
    pub destroy: Option<&'a mut WorldDestroy>,
    /// The world's edit checks for engine rows a script wrote (3.3). None: a call that writes an engine row faults
    /// (fail closed).
    pub validate: Option<Validate>,
    /// The world's side of the physical commands, copy, set_velocity and place_player (world-model.md 7.9). None: a
    /// call that gives one faults (fail closed).
    pub acts: Option<&'a StageActs>,
    /// The world's per-player tables (7.4), a snapshot at the start of the stage: a decoupled field reads as its
    /// selector's result. None: no field is per-player.
    pub per_player: Option<Arc<dyn PerPlayer>>,
    /// The member list this step (7.5). None: a system that reads it faults.
    pub members: Option<Arc<MemberList>>,
    /// The fields the physics step reads and writes, for the order (3.5). None: no fields.
    pub physics: Option<&'a crate::order::Physics<Field>>,
    /// The world's pinned cycle breaks (3.5), in its order. Empty: the default rule breaks every cycle.
    pub pins: &'a [CyclePin],
    /// Whether the report names what each script touched and read (3.5a). Only a re-solve of what a change reaches asks
    /// for it, and it costs a step for each of a script's objects. On unless turned off.
    pub touches: bool,
}

impl<'a> StageCtx<'a> {
    pub fn new(line: LineId, rate_hz: u32, stage: Stage, faulted: &'a BTreeSet<ScriptKey>) -> StageCtx<'a> {
        StageCtx {
            line,
            rate_hz,
            steps_before: 0,
            stage,
            faulted,
            guard: None,
            destroy: None,
            validate: None,
            acts: None,
            per_player: None,
            members: None,
            physics: None,
            pins: &[],
            touches: true,
        }
    }
}

/// The host functions over the store as it was at the start of a system call (3.4).
struct StoreServices {
    store: SimStore,
    per_player: Option<Arc<dyn PerPlayer>>,
    reads: Vec<(ComponentId, usize)>,
    /// What it may set on other objects, and the tag they need for it.
    sets: Arc<[set::Sets]>,
    tag: ComponentId,
    /// What its searches leave out.
    view: View,
    bound: Vec<ObjectId>,
    near: Arc<Mutex<Near>>,
    seed: u64,
    frame: u64,
    /// The script's key and the system's index, folded.
    system_key: u64,
    /// The member list, for a system that declares it.
    members: Option<Arc<MemberList>>,
    /// The local pass this call is part of (7.5): none for a shared script's.
    local: Option<Arc<local::Call>>,
    /// For a system that calls methods, or a method (3.8): its `get` reads what the methods wrote, too.
    caller: Option<call::Caller>,
    /// How many more objects the script could make as the call began; 0 if the system makes none (4.4).
    room: u32,
}

/// Where a row of `c` holds what scripts aren't given (3.2): the hash of a body's physics state. It depends on what this
/// machine last had to prove, not only on the world, so every row that reaches a script has zeros there, whatever type the
/// script reads it with.
fn unseen(registry: &Registry, c: ComponentId) -> Option<std::ops::Range<usize>> {
    if c.0 >= ComponentId::FIRST_USER {
        return None;
    }
    let desc = registry.get(c).filter(|d| d.name() == "BodyState")?;
    let f = desc.fields().iter().find(|f| f.name == "digest")?;
    let at = f.offset as usize;
    Some(at..at + f.kind.size() as usize * f.count as usize)
}

/// One row of `c` on `object` into `dst`, which is exactly its size, a per-player field as its plain read (7.4). What is off
/// is read as what is on is (3.2a).
fn read_row(
    store: &SimStore,
    per_player: Option<&dyn PerPlayer>,
    c: ComponentId,
    object: ObjectId,
    dst: &mut [u8],
    fuel: &mut i64,
) -> Result<bool, Fault> {
    if c == pose::ID {
        if store.get_raw(ComponentId::TRANSFORM, object).is_none() {
            return Ok(false);
        }
        charge_ancestors(store, object, fuel)?;
        dst.copy_from_slice(&pose::row(store, object)?);
        return Ok(true);
    }
    let Some(row) = store.get_raw(c, object) else { return Ok(false) };
    dst.copy_from_slice(row);
    if let Some(at) = unseen(store.registry(), c) {
        dst[at].fill(0);
    }
    if let (Some(w), Some(desc)) = (per_player, store.registry().get(c))
        && w.any(c)
    {
        feed::substitute(desc, object, dst, w);
    }
    Ok(true)
}

/// What composing a pose costs: a step per ancestor.
fn charge_ancestors(store: &SimStore, object: ObjectId, fuel: &mut i64) -> Result<(), Fault> {
    let mut ancestor = store.parent(object);
    while let Some(id) = ancestor {
        charge(fuel, work::ANCESTOR, "get pose ancestor")?;
        ancestor = store.parent(id);
    }
    Ok(())
}

fn object_of(bytes: [u8; 16]) -> ObjectId {
    // The store's layout: `hi` then `lo`, each little-endian (pe-core `ObjectId` is repr(C) of two u64).
    let hi = u64::from_le_bytes(bytes[..8].try_into().unwrap());
    let lo = u64::from_le_bytes(bytes[8..].try_into().unwrap());
    ObjectId::from_u128(((hi as u128) << 64) | lo as u128)
}

fn bytes_of(id: ObjectId) -> [u8; 16] {
    let v = id.to_u128();
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&((v >> 64) as u64).to_le_bytes());
    b[8..].copy_from_slice(&(v as u64).to_le_bytes());
    b
}

impl Services for StoreServices {
    fn row_size(&self, component: u32) -> Option<usize> {
        self.reads.get(component as usize).map(|&(_, size)| size)
    }

    fn get(&mut self, component: u32, object: [u8; 16], dst: &mut [u8], fuel: &mut i64) -> Result<bool, Fault> {
        let Some(&(c, size)) = self.reads.get(component as usize) else { return Ok(false) };
        let object = object_of(object);
        if dst.len() != size {
            return Ok(false);
        }
        match &self.caller {
            Some(m) => m.calls.get(c, object, dst, fuel),
            None => read_row(&self.store, self.per_player.as_deref(), c, object, dst, fuel),
        }
    }

    fn call(
        &mut self,
        slot: u32,
        object: [u8; 16],
        args: &[u8],
        results: &mut [u8],
        fuel: &mut i64,
        depth: u32,
    ) -> Result<i32, Fault> {
        match &self.caller {
            Some(m) => m.call(slot, object_of(object), args, results, fuel, depth),
            None => Err(Fault::Other("call: the system declares no calls".into())),
        }
    }

    fn query_near(
        &mut self,
        component: u32,
        centre: [u8; 16],
        radius: f32,
        flags: u32,
        dst: &mut [u8],
        fuel: &mut i64,
    ) -> Result<u32, Fault> {
        charge(fuel, work::NEAR, "query_near call")?;
        let Some(&(id, _)) = self.reads.get(component as usize) else {
            return Err(Fault::Other("query_near: undeclared component".into()));
        };
        let centre = object_of(centre);
        if self.bound.binary_search(&centre).is_err() {
            return Err(Fault::Other("query_near: centre is outside the batch".into()));
        }
        if !(0.0..=near::RADIUS).contains(&radius) {
            return Err(Fault::Other("query_near: radius must be in 0..=64 m".into()));
        }
        let disabled = flags & pe_sdk::layout::near::INCLUDE_DISABLED != 0;
        if flags & !pe_sdk::layout::near::INCLUDE_DISABLED != 0 {
            return Err(Fault::Other("query_near: unknown flags".into()));
        }
        let cap = dst.len() / NEAR_BYTES;
        if cap == 0 {
            return Ok(0);
        }
        charge_ancestors(&self.store, centre, fuel)?;
        let Some(origin) = self.store.world_transform(centre) else { return Ok(0) };
        let mut near = self.near.lock().expect("script stage runs on one thread");
        let store = self.local.as_ref().map_or(&self.store, |l| &l.shared);
        let what = near::Sought { component: id, disabled };
        let mut hits = near.search(store, &self.view, what, (origin.pos, centre), radius, fuel)?;
        drop(near);
        let order = |a: &(f64, ObjectId, [f64; 3]), b: &(f64, ObjectId, [f64; 3])| {
            a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1))
        };
        if hits.len() > cap {
            hits.select_nth_unstable_by(cap, order);
            hits.truncate(cap);
        }
        charge(fuel, work::NEAR_FOUND * hits.len() as u64, "query_near results")?;
        hits.sort_unstable_by(order);
        let [x, y, z, w] = origin.rot;
        let (records, _) = dst.as_chunks_mut::<NEAR_BYTES>();
        for ((distance_sq, object, delta), record) in hits.iter().zip(records) {
            let id = object.to_u128();
            record[..8].copy_from_slice(&((id >> 64) as u64).to_le_bytes());
            record[8..16].copy_from_slice(&(id as u64).to_le_bytes());
            let local = pe_sim::transform::rotate([-x, -y, -z, w], *delta);
            for (a, &v) in local.iter().enumerate() {
                let offset = (v / f64::from(origin.scale[a])) as f32;
                record[16 + 4 * a..20 + 4 * a].copy_from_slice(&offset.to_le_bytes());
            }
            record[28..32].copy_from_slice(&(distance_sq.sqrt() as f32).to_le_bytes());
        }
        Ok(hits.len() as u32)
    }

    fn rand(&mut self, object: [u8; 16], stream: u32) -> u64 {
        let o = object_of(object).to_u128();
        let k = mix64(mix64(mix64(self.system_key ^ (o >> 64) as u64) ^ o as u64) ^ stream as u64);
        Rng::for_frame(self.seed, k, self.frame).next_u64()
    }

    fn members(&self) -> Option<&MemberList> {
        self.members.as_deref()
    }

    fn local_user(&self) -> Option<[u8; 32]> {
        self.local.as_ref().map(|l| l.me.0)
    }

    fn for_set(&mut self, slot: u32, by: [u8; 16], object: [u8; 16], dst: &mut [u8]) -> Result<i32, Fault> {
        let Some(sets) = self.sets.get(slot as usize) else {
            return Err(Fault::Other("set: undeclared component".into()));
        };
        let by = object_of(by);
        if self.bound.binary_search(&by).is_err() {
            return Err(Fault::Other("set: from an object outside the batch".into()));
        }
        sets.ask(&self.store, self.per_player.as_deref(), self.tag, (by, object_of(object)), dst)
    }

    fn is_on(&mut self, object: [u8; 16], component: Option<u32>) -> Result<bool, Fault> {
        let object = object_of(object);
        // What is off is so for every player alike, whatever this one's own value of a switch says.
        let store = self.local.as_ref().map_or(&self.store, |l| &l.shared);
        if !store.exists(object) || self.view.out.get(&object).is_some_and(|s| s.off) {
            return Ok(false);
        }
        let Some(c) = component else { return Ok(true) };
        let Some(&(c, _)) = self.reads.get(c as usize) else {
            return Err(Fault::Other("is_on: undeclared component".into()));
        };
        let c = if c == pose::ID { ComponentId::TRANSFORM } else { c };
        Ok(store.get_raw(c, object).is_some() && !listed_off(store, object, c, self.view.tags.get(&c).copied()))
    }

    fn room(&self) -> u32 {
        self.room
    }

    fn elapsed(&self) -> Option<f32> {
        self.local.as_ref().map(|l| l.elapsed)
    }

    fn get_published(
        &mut self,
        component: u32,
        object: [u8; 16],
        dst: &mut [u8],
        fuel: &mut i64,
    ) -> Result<bool, Fault> {
        let Some(l) = self.local.clone() else {
            return Err(Fault::Other("get_published: not a local script".into()));
        };
        // The same read over the state as handed over, before the player's own values were put in.
        let own = std::mem::replace(&mut self.store, l.shared.clone());
        self.per_player = l.per_player.clone();
        let r = self.get(component, object, dst, fuel);
        self.per_player = None;
        self.store = own;
        r
    }
}

fn fold_key(key: &ScriptKey, system: u32) -> u64 {
    let mut k = mix64(system as u64);
    for w in key.0.chunks(8) {
        k = mix64(k ^ u64::from_le_bytes(w.try_into().unwrap()));
    }
    k
}

/// A command, parsed and checked against the system's declaration and the store at the start of the call.
enum Cmd {
    Create {
        spawner: ObjectId,
        component: ComponentId,
        row: Vec<u8>,
    },
    Destroy {
        id: ObjectId,
        /// The object its call ran on.
        by: ObjectId,
    },
    Set(set::Set),
    Emit {
        index: u32,
        object: ObjectId,
        bytes: Vec<u8>,
    },
    Copy {
        spawner: ObjectId,
        source: ObjectId,
        at: pe_core::Pos,
        rot: [f32; 4],
        linear: [f32; 3],
        angular: [f32; 3],
    },
    Velocity {
        object: ObjectId,
        linear: [f32; 3],
        angular: [f32; 3],
    },
    Place {
        body: ObjectId,
        feet: pe_core::Pos,
        /// The object its call ran on.
        by: ObjectId,
    },
    /// A per-frame system's: a pass keeps it, and no stage ever sees one.
    Draw {
        object: ObjectId,
        placed: local::Placed,
    },
}

/// A world's scripts.
pub struct Logic {
    scripts: Vec<Loaded>,
    settings: RunSettings,
    frame: Option<Frame>,
    /// Objects created per spawner this frame (pe-core `ObjectId::spawned`'s `n`).
    spawns: BTreeMap<ObjectId, u32>,
    /// What the scripts made this frame, against the limits.
    made: Made,
    /// What they used of the frame's budget (4.5).
    work: Work,
    /// What their links used of theirs (3.7).
    turns: Turns,
    /// The components a link drives that has objects waiting in this frame.
    late: Arc<BTreeSet<ComponentId>>,
    /// Scripts that faulted this frame: they run no more systems until the next frame's check of `faulted`.
    faulted_now: BTreeSet<ScriptKey>,
    /// The order in force ([`Rule::FieldGraph`]): computed at a frame's `pre_physics`, when the bound scripts changed.
    order: Option<FrameOrder>,
    /// How many times the order was computed: what's derived from it is computed again only when this moves.
    generation: u64,
    /// Where the objects are, for `pe.query_near`. No state: it follows whatever store asks.
    near: Arc<Mutex<Near>>,
    /// What is out of play, and the list for the state the call under way began with. No state either.
    away: Away,
    out: Arc<Out>,
}

impl Logic {
    /// A world's logic, with no script bound yet.
    pub fn new(settings: RunSettings) -> Logic {
        Logic {
            scripts: Vec::new(),
            settings,
            frame: None,
            spawns: BTreeMap::new(),
            made: Made::default(),
            work: Work::default(),
            turns: Turns::default(),
            late: Arc::default(),
            faulted_now: BTreeSet::new(),
            order: None,
            generation: 0,
            near: Arc::default(),
            away: Away::default(),
            out: Arc::default(),
        }
    }

    /// Add a bound script, kept in key order; a key already present is replaced.
    pub fn insert(&mut self, s: Loaded) {
        match self.scripts.binary_search_by_key(&s.key, |l| l.key) {
            Ok(i) => self.scripts[i] = s,
            Err(i) => self.scripts.insert(i, s),
        }
    }

    pub fn remove(&mut self, key: ScriptKey) -> Option<Loaded> {
        let i = self.scripts.binary_search_by_key(&key, |l| l.key).ok()?;
        Some(self.scripts.remove(i))
    }

    /// Test hook: each link and waiting system forgets once where it is due, as if the change there had been missed.
    #[doc(hidden)]
    pub fn spoil_looks(&mut self) {
        for look in self.scripts.iter_mut().flat_map(|s| s.looks.values_mut()) {
            look.spoil = true;
        }
    }

    /// Test hook: each link and waiting system with objects remembers `gone` too, which no longer exists, as one
    /// to run on if `due`. Returns how many.
    #[doc(hidden)]
    pub fn recall_gone(&mut self, gone: ObjectId, due: bool) -> u32 {
        let looks = self.scripts.iter_mut().flat_map(|s| s.looks.values_mut());
        looks.map(|look| look.recall(gone, due) as u32).sum()
    }

    /// Test hook: it remembers wrongly whether `id` is out of play.
    #[doc(hidden)]
    pub fn spoil_away(&mut self, id: ObjectId) {
        self.away.spoil(id);
    }

    pub fn scripts(&self) -> impl Iterator<Item = &Loaded> {
        self.scripts.iter()
    }

    /// The order in force, under [`Rule::FieldGraph`], once a frame has run.
    pub fn order(&self) -> Option<&FrameOrder> {
        self.order.as_ref()
    }

    /// How many times the order has been computed: a caller caching something derived from the order computes it
    /// again only when this changes.
    pub fn order_generation(&self) -> u64 {
        self.generation
    }

    /// Whether script `key` has a place in the order in force: every bound one but those the world had stopped.
    pub fn in_order(&self, key: ScriptKey) -> bool {
        self.order.as_ref().is_none_or(|o| o.of.iter().any(|s| s.0 == key))
    }

    /// Computes the order from the scripts bound now and not stopped, unless it was computed from the same ones. A
    /// machine that met the world after a script stopped may never have had its module, so none may count it.
    fn plan_order(&mut self, physics: &crate::order::Physics<Field>, pins: &[CyclePin], stopped: &BTreeSet<ScriptKey>) {
        let running = || self.scripts.iter().filter(|l| !stopped.contains(&l.key));
        let of: Vec<_> = running().map(|l| (l.key, l.born, l.script.module_hash(), l.tag)).collect();
        if self.order.as_ref().is_some_and(|o| o.of == of && o.of_pins == pins) {
            return;
        }
        let mut nodes = Vec::new();
        let mut at = Vec::new();
        let mut names = Vec::new();
        for l in running() {
            for (pi, n) in l.nodes().into_iter().enumerate() {
                nodes.push(n);
                at.push((l.key, pi));
                names.push((l.key, l.plans[pi].name.as_str()));
            }
        }
        let scripts: Vec<CallScript<'_>> = running().map(|l| (l.key, &l.manifest)).collect();
        join_calls(&scripts, &mut nodes);
        let mut o = FrameOrder::compute(nodes, &at, &names, physics, pins);
        o.of = of;
        self.generation += 1;
        self.order = Some(o);
    }

    /// Lends a call of `plan`, a system of script `key`, the scripts it can reach (3.8): they are out of the runner
    /// until [`Logic::insert`] puts each back. None when it calls nothing.
    fn lend(
        &mut self,
        key: ScriptKey,
        plan: &Plan,
        objects: &[ObjectId],
        store: &SimStore,
        ctx: &StageCtx<'_>,
    ) -> Option<call::Calls> {
        if plan.calls.is_empty() || objects.is_empty() {
            return None;
        }
        let mut lent = BTreeMap::new();
        let mut todo: Vec<ScriptKey> = plan.calls.iter().map(|t| t.script).collect();
        while let Some(k) = todo.pop() {
            // Its own script isn't lent: it can't be entered while it runs.
            if let Some(l) = (k != key).then(|| self.remove(k)).flatten() {
                todo.extend(l.plans.iter().filter(|p| p.method).flat_map(|p| p.calls.iter().map(|t| t.script)));
                lent.insert(k, l);
            }
        }
        let stopped = ctx.faulted.union(&self.faulted_now).copied().collect();
        let woken = self.work.woken.clone();
        let (made, late) = (self.made.clone(), Arc::clone(&self.late));
        Some(call::Calls::new(
            key,
            plan,
            objects,
            store,
            lent,
            stopped,
            ctx,
            self.settings,
            made,
            woken,
            late,
            &self.near,
            &self.out,
        ))
    }

    /// The calls of this stage, in order: (script index, plan index).
    fn calls(&self, stage: Stage) -> Vec<(usize, usize)> {
        let index = |key: &ScriptKey| self.scripts.binary_search_by_key(key, |l| l.key).ok();
        match (self.settings.order, &self.order) {
            (Rule::FieldGraph, Some(o)) => {
                let list = if stage == Stage::PrePhysics { &o.pre } else { &o.post };
                // A script replaced under the same key since the plan (`insert`) may not have that plan, or not at
                // this stage: its call is skipped, never run out of place.
                list.iter()
                    .filter_map(|(key, pi)| index(key).map(|si| (si, *pi)))
                    .filter(|&(si, pi)| {
                        (self.scripts[si].plans.get(pi))
                            .is_some_and(|p| !p.method && p.stage.is_none_or(|s| s == stage))
                    })
                    .collect()
            }
            _ => (0..self.scripts.len())
                .flat_map(|si| {
                    let plans = &self.scripts[si].plans;
                    (0..plans.len())
                        .filter(move |&pi| !plans[pi].method && plans[pi].stage.unwrap_or(Stage::PrePhysics) == stage)
                        .map(move |pi| (si, pi))
                })
                .collect(),
        }
    }

    /// Run one logic stage of the store's current frame. `pre_physics` starts the frame: every instance is reset
    /// and the created-id counts restart. Scripts in `faulted` (world state the caller keeps, 3.6) do not run.
    /// The thread must have [`crate::Settings::thread_stack`] of native stack.
    pub fn run_stage(&mut self, store: &mut SimStore, ctx: &mut StageCtx<'_>) -> StageReport {
        let stage = ctx.stage;
        let frame = store.frame();
        if stage == Stage::PrePhysics || self.frame != Some(frame) {
            for s in &mut self.scripts {
                s.begin();
            }
            self.spawns.clear();
            self.made = Made::at_start(store);
            self.work = Work::at_start(self.settings.fuel_per_step);
            let run = self.scripts.iter().filter(|l| !ctx.faulted.contains(&l.key));
            let links = run.flat_map(|l| &l.plans).filter(|p| p.on_change()).count();
            self.turns = Turns::at_start(self.settings.fuel_per_step, links);
            self.late = Arc::default();
            self.faulted_now.clear();
            self.frame = Some(frame);
            self.near.lock().expect("script stage runs on one thread").frame();
            self.away.frame();
            if self.settings.order == Rule::FieldGraph {
                let none = crate::order::Physics::default();
                self.plan_order(ctx.physics.unwrap_or(&none), ctx.pins, ctx.faulted);
            }
        }
        self.made.guests = Guests::default();
        let mut report = StageReport::default();
        // The area's columns are trusted only within a stage (the engine's own systems run between stages), and only
        // between consecutive calls of one script (another script's call may have written the rows since).
        for s in &mut self.scripts {
            s.resident.clear();
            s.resident_ids.clear();
        }
        let mut last = None;
        let mut gathers: BTreeMap<usize, Gather> = BTreeMap::new();
        // A script the world has stopped has no place in the order, but still reports its bound objects: whether it is
        // stopped can differ between two histories (re-solve step 4). A system with no stage of its own could have run at
        // either, so it does at both. These joins are not a call's host work.
        self.out = self.away.follow(store);
        let stopped = self.scripts.iter_mut().enumerate();
        let stopped = stopped.filter(|(_, l)| ctx.touches && ctx.faulted.contains(&l.key));
        for (si, script) in stopped {
            let gather = gathers.entry(si).or_default();
            for pi in 0..script.plans.len() {
                let plan = script.plans[pi].clone();
                if plan.method || plan.stage.is_some_and(|s| s != stage) {
                    continue;
                }
                if plan.on_change() {
                    script.look(pi, &plan, store, &self.out, ctx.per_player.as_ref(), gather, &mut 0, &mut report);
                } else {
                    gather.bind(&plan, &plan.here.objects(store, &self.out, &mut 0), store);
                }
            }
        }
        for (si, pi) in self.calls(stage) {
            let script = &mut self.scripts[si];
            if last != Some(si) {
                script.resident.clear();
                script.resident_ids.clear();
                last = Some(si);
            }
            {
                let key = script.key;
                // A script's touches gather over all its calls in this stage, which the order may interleave with
                // other scripts' calls; each script's are reported at the end, in script order, as before.
                let gather = gathers.entry(si).or_insert_with(|| Gather { off: !ctx.touches, ..Gather::default() });
                let plan = script.plans[pi].clone();
                // So does one that faulted earlier this frame.
                // Every script does once the budget has run out.
                let skipped = ctx.faulted.contains(&key) || self.faulted_now.contains(&key) || self.work.over;
                if skipped && !ctx.touches {
                    continue;
                }
                let mut steps = 0;
                // A call before this one can have made objects, and taken some out of a folder.
                self.out = self.away.follow(store);
                let stops = script.stops();
                let mut objects = Vec::new();
                let rests = if plan.on_change() {
                    script.look(pi, &plan, store, &self.out, ctx.per_player.as_ref(), gather, &mut steps, &mut report)
                } else {
                    objects = plan.here.objects(store, &self.out, &mut steps);
                    gather.bind(&plan, &objects, store);
                    // Touched all the same: whether it is stopped there can differ between two histories.
                    leave_out_stopped(stops, store, &mut objects);
                    false
                };
                if skipped {
                    continue;
                }
                report.join_steps += steps;
                if rests {
                    continue;
                }
                if plan.link.is_some() {
                    self.run_link(si, pi, &plan, store, ctx, &mut report, gather);
                    continue;
                }
                // One that waits for a change runs where it is due, in turns.
                let mut quiet = Rows::new();
                if let Some(w) = &plan.when {
                    let marks = script.marks.expect("bound with marks");
                    let look = script.looks.get_mut(&pi).expect("brought up to date above");
                    report.join_steps += look.unsure.len() as u64;
                    look.unsure.retain(|&o| !is_stopped(stops, store, o));
                    let due = w.due(marks, &look.unsure, store, ctx.per_player.as_ref());
                    look.unsure = due.runs.iter().copied().chain(due.quiet.iter().map(|r| r.1)).collect();
                    if due.runs.is_empty() && due.quiet.is_empty() {
                        continue;
                    }
                    (objects, quiet) = (due.runs, due.quiet);
                }
                self.run_system(si, &plan, objects, quiet, store, ctx, &mut report, gather);
            }
        }
        report.work = self.work.total();
        report.turns = self.turns.spent();
        let shared = self.work.past_half() || self.turns.crowded();
        for (si, script) in self.scripts.iter().enumerate() {
            let mut gather = gathers.remove(&si).unwrap_or_default();
            // Any script could now have decided what this one got to do (3.5a).
            gather.reads_other |= shared;
            report.touches.extend(gather.finish(script.key));
        }
        let mut near = self.near.lock().expect("script stage runs on one thread");
        let (places, away) = (near.counts(), self.away.counts());
        (report.near_compared, report.near_missed) = (places.0 + away.0, places.1 + away.1);
        drop(near);
        report
    }

    /// One system's call on `objects` (3.3), with the marks `quiet` of those it saw for the first time if it waits for a
    /// change. Where it fails, the script stops on that object alone (3.6): the call is undone and runs again without it,
    /// so what it does on the others is as if that object weren't there.
    #[allow(clippy::too_many_arguments)]
    fn run_system(
        &mut self,
        si: usize,
        plan: &Plan,
        mut objects: Vec<ObjectId>,
        quiet: Rows,
        store: &mut SimStore,
        ctx: &mut StageCtx<'_>,
        report: &mut StageReport,
        gather: &mut Gather,
    ) {
        let (key, stops) = (self.scripts[si].key, self.scripts[si].stops());
        for round in 0.. {
            let before = self.work.spent();
            let all =
                Try { objects: &objects, quiet: &quiet, join: Some(&plan.here.join), from: None, land: Land::All };
            let mut failed = match self.attempt(si, plan, all, store, ctx, report, gather) {
                Ok((trapped, _)) => {
                    trapped.into_iter().for_each(|f| self.stop(f, store, ctx, report));
                    return;
                }
                Err(failed) => failed,
            };
            self.forget(key, plan);
            if let [one] = objects[..] {
                let its = failed.iter_mut().filter(|f| f.script == key && f.out_of_work().is_none());
                its.for_each(|f| f.object = Some(one));
            }
            if let Some(budget) = failed.iter().find_map(Failed::out_of_work) {
                failed.retain(|f| f.object.is_some() && f.out_of_work().is_none());
                failed.into_iter().for_each(|f| self.stop(f, store, ctx, report));
                report.faults.extend(self.run_out(store.frame(), budget));
                return;
            }
            let whole = Failed { object: None, ..failed[0].clone() };
            self.work.blame(&whole, key, before);
            let one_by_one = stops.is_some() && round < ROUNDS && failed.iter().all(|f| f.fault.code().is_some());
            let mut found_all = true;
            if one_by_one && failed.iter().any(|f| f.object.is_none()) {
                self.work.search(&whole);
                let more;
                (more, found_all) = if whole.applying || !plan.calls.is_empty() {
                    self.scan(si, plan, &objects, store, ctx, report, gather)
                } else {
                    self.halve(si, plan, &objects, &whole, store, ctx, report, gather)
                };
                self.work.end_search();
                self.forget(key, plan);
                failed.extend(more);
            }
            failed.retain(|f| f.object.is_some() && f.out_of_work().is_none() && (one_by_one || f.script != key));
            let known = !failed.is_empty();
            failed.into_iter().for_each(|f| self.stop(f, store, ctx, report));
            if !found_all {
                // Failures have used up what they may in this step. The next one starts without whoever used the most.
                if let Some(worst) = self.work.worst() {
                    self.stop(Failed { object: None, ..worst }, store, ctx, report);
                }
                return;
            }
            // It fails on all of them together and on none alone, or too often: no one object is to blame.
            if !known || !one_by_one {
                self.stop(whole, store, ctx, report);
                return;
            }
            objects.retain(|&o| !is_stopped(stops, store, o));
            if objects.is_empty() && quiet.is_empty() {
                return;
            }
        }
    }

    /// Puts the memory of script `key` back to how a step starts with it, and that of every script a call of its system
    /// `plan` can reach (3.8), so that nothing it does from now on depends on what a call kept there that is undone.
    fn forget(&mut self, key: ScriptKey, plan: &Plan) {
        let (mut done, mut todo) = (BTreeSet::from([key]), Vec::new());
        todo.extend(plan.calls.iter().map(|t| t.script));
        if let Ok(at) = self.scripts.binary_search_by_key(&key, |l| l.key) {
            self.scripts[at].reset();
        }
        while let Some(k) = todo.pop() {
            let Ok(at) = self.scripts.binary_search_by_key(&k, |l| l.key) else { continue };
            if done.insert(k) {
                let l = &mut self.scripts[at];
                l.reset();
                todo.extend(l.plans.iter().filter(|p| p.method).flat_map(|p| p.calls.iter().map(|t| t.script)));
            }
        }
    }

    /// The objects a system fails on while it runs, known to fail on `objects` with `why`: the half it fails on is halved
    /// again, down to single objects. In one call every object sees the same state and nothing of the others, so these are
    /// just those it would fail on alone. One that never ends uses all it may each time, so there every object runs alone.
    /// Also whether the search came to its end (4.5).
    #[allow(clippy::too_many_arguments)]
    fn halve(
        &mut self,
        si: usize,
        plan: &Plan,
        objects: &[ObjectId],
        why: &Failed,
        store: &mut SimStore,
        ctx: &mut StageCtx<'_>,
        report: &mut StageReport,
        gather: &mut Gather,
    ) -> (Vec<Failed>, bool) {
        let mut found = Vec::new();
        let mut todo = vec![(objects, why.clone())];
        while let Some((some, why)) = todo.pop() {
            if let [one] = *some {
                found.push(Failed { object: Some(one), ..why });
                continue;
            }
            let endless = matches!(why.fault, Fault::Fuel { .. } | Fault::HostFuel { .. });
            for part in some.chunks(if endless { 1 } else { some.len().div_ceil(2) }) {
                let half = Try { objects: part, quiet: &[], join: None, from: None, land: Land::Nothing };
                let ran = self.attempt(si, plan, half, store, ctx, report, gather);
                self.scripts[si].reset();
                let Err(mut failed) = ran else { continue };
                if failed.iter().any(|f| f.out_of_work().is_some()) {
                    return (found, false);
                }
                todo.push((part, failed.swap_remove(0)));
            }
        }
        found.sort_by_key(|f| f.object);
        (found, true)
    }

    /// The objects a system fails on, each run alone from the state its call began with; if there is none, each after what
    /// those before it did, since a command can fail because of another object's. Nothing of it stays but what the
    /// scripts keep in their memory ([`Logic::forget`]). Also whether the search came to its end (4.5).
    #[allow(clippy::too_many_arguments)]
    fn scan(
        &mut self,
        si: usize,
        plan: &Plan,
        objects: &[ObjectId],
        store: &SimStore,
        ctx: &mut StageCtx<'_>,
        report: &mut StageReport,
        gather: &mut Gather,
    ) -> (Vec<Failed>, bool) {
        let key = self.scripts[si].key;
        let before = (self.spawns.clone(), self.made.clone());
        let (mut found, mut tried, mut done) = (Vec::new(), StageReport::default(), true);
        'found: for together in [false, true] {
            self.forget(key, plan);
            let (mut trial, mut wrote) = (store.clone(), false);
            for &o in objects {
                // A copy only if there is something to undo: what fails to land has undone it by itself.
                if wrote && !together {
                    trial = store.clone();
                }
                // Alone, only a command can fail there. The second pass finds it if a row does.
                let land = if together { Land::All } else { Land::Commands };
                let one = Try { objects: &[o], quiet: &[], join: None, from: Some(store), land };
                let ran = self.attempt(si, plan, one, &mut trial, ctx, &mut tried, gather);
                if !together {
                    // Only a method can have made something for another object.
                    if plan.calls.is_empty() {
                        put_back(&mut self.spawns, vec![(o, before.0.get(&o).copied())]);
                    } else {
                        self.spawns.clone_from(&before.0);
                    }
                    self.made.clone_from(&before.1);
                }
                wrote = matches!(ran, Ok((_, true)));
                let Err(failed) = ran else { continue };
                self.scripts[si].reset();
                done = failed.iter().all(|f| f.out_of_work().is_none());
                found.extend(failed.into_iter().map(|f| match f.object {
                    None if f.script == key => Failed { object: Some(o), ..f },
                    _ => f,
                }));
                if !done {
                    break 'found;
                }
            }
            if !found.is_empty() {
                break;
            }
        }
        (self.spawns, self.made) = before;
        report.calls += tried.calls;
        report.fuel += tried.fuel;
        report.batches += tried.batches;
        report.join_steps += tried.join_steps;
        report.fp_resets += tried.fp_resets;
        (found, done)
    }

    /// Runs `plan` as `t` says and writes what it did to `store`. If anything failed, `store` is as it was, and what failed
    /// is returned, with its object where that is known. Otherwise the methods that broke while their callers went on
    /// (3.8), and whether `store` changed at all.
    #[allow(clippy::too_many_arguments)]
    fn attempt(
        &mut self,
        si: usize,
        plan: &Plan,
        t: Try<'_>,
        store: &mut SimStore,
        ctx: &mut StageCtx<'_>,
        report: &mut StageReport,
        gather: &mut Gather,
    ) -> Result<(Vec<Failed>, bool), Vec<Failed>> {
        let (settings, rate_hz, key) = (self.settings, ctx.rate_hz, self.scripts[si].key);
        let objects = t.objects;
        let from: &SimStore = t.from.unwrap_or(store);
        let mut sorted = objects.to_vec();
        sorted.sort_unstable();
        // Lending takes the scripts it can reach out of the list, so this one is found again by its key.
        let calls = self.lend(key, plan, &sorted, from, ctx);
        let at = self.scripts.binary_search_by_key(&key, |l| l.key).expect("a script isn't lent to itself");
        let script = &mut self.scripts[at];
        let checks = Checks {
            steps_before: ctx.steps_before,
            validate: ctx.validate.as_deref().map(|v| v as RowCheck<'_>),
            guard: ctx.guard.as_deref().map(|g| g as &dyn Fn(ObjectId) -> bool),
            per_player: ctx.per_player.as_ref(),
            members: ctx.members.as_ref(),
            local: None,
            calls: calls.as_ref(),
            room: if plan.creates { self.made.room(key) } else { 0 },
            late: is_late(&self.late, plan),
            near: &self.near,
            out: &self.out,
        };
        let own = |object, fault| Failed { script: key, system: plan.name.clone(), object, fault, applying: false };
        let (mut failed, mut waiting) = (Vec::new(), 0);
        let (mut rows, mut given, mut held) = (Rows::new(), Vec::new(), Vec::new());
        if let Some(when) = &plan.when {
            let marks = script.marks.expect("bound with marks");
            let fuel_per_call = settings.fuel_per_call.min(Turns::one(settings.fuel_per_step));
            let settings = RunSettings { fuel_per_call, ..settings };
            rows.extend_from_slice(t.quiet);
            let (mut used, mut ran) = (0, 0);
            for &object in objects {
                if !self.turns.another(used) {
                    break;
                }
                ran += 1;
                let mut purse = Purse { work: &mut self.work, payer: key, turn: Some(&mut used) };
                let (one, purse) = ([object], &mut purse);
                match call_system(script, plan, &one, from, rate_hz, settings, checks, report, gather, purse) {
                    Ok((mut r, cmds, h)) => {
                        r.push(when.after(marks, object, from, ctx.per_player.as_ref(), &r));
                        used += work::written(&r);
                        rows.append(&mut r);
                        if !cmds.is_empty() {
                            given.push(Given { object: Some(object), cmds });
                        }
                        held.extend(h);
                    }
                    Err(f) => {
                        script.reset();
                        failed.push(own(Some(object), f));
                    }
                }
            }
            self.turns.end(used);
            waiting = (objects.len() - ran) as u32;
        } else {
            let mut purse = Purse { work: &mut self.work, payer: key, turn: None };
            let paid = t.join.map_or(Ok(()), |join| purse.system(plan, join, objects, from));
            let purse = &mut purse;
            let ran = paid.and_then(|()| {
                call_system(script, plan, objects, from, rate_hz, settings, checks, report, gather, purse)
            });
            match ran {
                Ok((r, cmds, h)) => {
                    (rows, held) = (r, h);
                    if !cmds.is_empty() {
                        given.push(Given { object: None, cmds });
                    }
                }
                Err(f) => failed.push(own(None, f)),
            }
        }
        if let Err(f) = self.turns.settle(&mut self.work, key) {
            failed.push(own(None, f));
        }
        let (mut gave, mut trapped) = (Vec::new(), Vec::new());
        if let Some(calls) = calls {
            let s = calls.settle();
            self.work.woken.extend(s.woken);
            for l in s.scripts {
                self.insert(l);
            }
            report.calls += s.ran;
            report.fp_resets += s.fp_resets;
            gather.absorb(s.gather);
            gave = s.gave;
            trapped = s.faults;
            // Its methods' rows, then its own: no row is in both (a call that would write one is `BUSY`).
            rows.splice(0..0, s.rows);
            held.extend(s.held);
        }
        if !failed.is_empty() {
            return Err(failed);
        }
        let mut wrote = false;
        let mut cmds = gave.iter().flat_map(|g| &g.cmds).chain(given.iter().flat_map(|g| &g.cmds));
        let lands = match t.land {
            Land::All => true,
            Land::Commands => cmds.any(|c| !matches!(c, Cmd::Emit { .. })),
            Land::Nothing => false,
        };
        if lands {
            wrote = self.land(si, plan, store, ctx, (rows, given, held), gave, report, gather)?;
            report.waiting += waiting;
        } else {
            // The area holds rows the store never got.
            self.scripts[si].resident.clear();
            self.scripts[si].resident_ids.clear();
        }
        Ok((trapped, wrote))
    }

    /// Writes what a call did, and its methods, to `store`, or nothing of it. Then all that failed is returned, as far as
    /// it is known whose it was. Whether there was anything to write.
    #[allow(clippy::too_many_arguments)]
    fn land(
        &mut self,
        si: usize,
        plan: &Plan,
        store: &mut SimStore,
        ctx: &mut StageCtx<'_>,
        (rows, given, held): (Rows, Vec<Given>, Vec<ObjectId>),
        gave: Vec<call::Gave>,
        report: &mut StageReport,
        gather: &mut Gather,
    ) -> Result<bool, Vec<Failed>> {
        let held = held.into_iter().map(|o| (o, Refused::Guarded(o)));
        if rows.is_empty() && given.is_empty() && gave.is_empty() {
            report.refused.extend(held);
            return Ok(false);
        }
        // A command, its methods' too, can rewrite a row this call bound: a destroy moves what it orphans, `place_player`
        // the body. The area holds the row from before that, so the next system copies it in again.
        let mut cmds = gave.iter().flat_map(|g| &g.cmds).chain(given.iter().flat_map(|g| &g.cmds));
        if cmds.any(|c| !matches!(c, Cmd::Emit { .. })) {
            let script = &mut self.scripts[si];
            script.resident.clear();
            script.resident_ids.clear();
        }
        let failed = match self.write(si, plan, store, ctx, &rows, &gave, &given, false, gather) {
            Ok(part) => {
                report.refused.extend(held);
                report.absorb(part);
                return Ok(true);
            }
            Err(failed) => failed,
        };
        // The first is known. Once more, to find all the others too.
        if gave.len() + given.len() < 2 || failed[0].out_of_work().is_some() {
            return Err(failed);
        }
        let alone = !self.work.searching();
        if alone {
            self.work.search(&failed[0]);
        }
        let all = self.write(si, plan, store, ctx, &rows, &gave, &given, true, gather);
        if alone {
            self.work.end_search();
        }
        let mut all = all.err().unwrap_or_default();
        all.retain(|f| f.out_of_work().is_none());
        Err(if all.is_empty() { failed } else { all })
    }

    /// [`Apply::apply`] of one call. A fault while applying discards the whole call too (3.6): the store and the spawn
    /// counts go back to the copy-on-write snapshot, and nothing it did is reported.
    #[allow(clippy::too_many_arguments)]
    fn write(
        &mut self,
        si: usize,
        plan: &Plan,
        store: &mut SimStore,
        ctx: &mut StageCtx<'_>,
        rows: &Rows,
        gave: &[call::Gave],
        given: &[Given],
        each: bool,
        gather: &mut Gather,
    ) -> Result<StageReport, Vec<Failed>> {
        let snapshot = store.clone();
        let mut cmds = gave.iter().flat_map(|g| &g.cmds).chain(given.iter().flat_map(|g| &g.cmds));
        let creates = cmds.any(|c| matches!(c, Cmd::Create { .. } | Cmd::Copy { .. }));
        let before = creates.then(|| (self.spawns.clone(), self.made.clone()));
        let mut part = StageReport::default();
        let (key, tag) = (self.scripts[si].key, (self.scripts[si].tag, self.scripts[si].tag_size));
        let (spawns, made) = (&mut self.spawns, &mut self.made);
        let purse = Purse { work: &mut self.work, payer: key, turn: None };
        let mut a = Apply { spawns, made, purse, tag, before_call: &snapshot, report: &mut part, gather };
        match a.apply(key, plan, store, ctx, rows, gave, given, each) {
            Ok(()) => Ok(part),
            Err(failed) => {
                *store = snapshot;
                if let Some(b) = before {
                    (self.spawns, self.made) = b;
                }
                Err(failed)
            }
        }
    }

    /// One pass of a pure link (3.7), where it is due. It runs on one object at a time and sees nothing the pass writes, so
    /// one it fails on changes nothing for the others.
    #[allow(clippy::too_many_arguments)]
    fn run_link(
        &mut self,
        si: usize,
        pi: usize,
        plan: &Plan,
        store: &mut SimStore,
        ctx: &mut StageCtx<'_>,
        report: &mut StageReport,
        gather: &mut Gather,
    ) {
        let script = &mut self.scripts[si];
        let key = script.key;
        let checks = Checks {
            steps_before: ctx.steps_before,
            validate: ctx.validate.as_deref().map(|v| v as RowCheck<'_>),
            guard: ctx.guard.as_deref().map(|g| g as &dyn Fn(ObjectId) -> bool),
            per_player: ctx.per_player.as_ref(),
            members: ctx.members.as_ref(),
            local: None,
            calls: None,
            room: 0,
            late: false,
            near: &self.near,
            out: &self.out,
        };
        let before = report.waiting;
        let mut look = script.looks.remove(&pi).expect("brought up to date above");
        let mut bad = Vec::new();
        let ran = link::call(script, plan, &mut look, store, checks, report, &mut self.turns, &mut bad);
        script.looks.insert(pi, look);
        if report.waiting > before {
            let drives = plan.bound.iter().filter(|b| b.access == Access::Write).map(|b| b.id);
            Arc::make_mut(&mut self.late).extend(drives);
        }
        let own = |object, fault| Failed { script: key, system: plan.name.clone(), object, fault, applying: false };
        let paid = self.turns.settle(&mut self.work, key);
        let landed = match (ran, paid) {
            // A link gives no commands.
            (Ok((rows, _, held)), Ok(())) => {
                self.land(si, plan, store, ctx, (rows, Vec::new(), held), Vec::new(), report, gather)
            }
            (Err(f), _) | (_, Err(f)) => Err(vec![own(None, f)]),
        };
        bad.into_iter().for_each(|(o, f)| self.stop(own(Some(o), f), store, ctx, report));
        for f in landed.err().into_iter().flatten() {
            match f.out_of_work() {
                Some(budget) => report.faults.extend(self.run_out(store.frame(), budget)),
                None => self.stop(f, store, ctx, report),
            }
        }
    }

    /// Stops a script where it failed (3.6): on that object, by a mark in the object's rows ([`Stopped`]), until a new
    /// version of the script comes. Everywhere if no one object is to blame, or it has nowhere for the mark.
    fn stop(&mut self, f: Failed, store: &mut SimStore, ctx: &StageCtx<'_>, report: &mut StageReport) {
        let Failed { script, system, object, fault, applying: _ } = f;
        let frame = store.frame();
        let mut stops = None;
        let mut index = 0;
        if let Ok(at) = self.scripts.binary_search_by_key(&script, |l| l.key) {
            let l = &mut self.scripts[at];
            l.resident.clear();
            l.resident_ids.clear();
            stops = l.stops();
            index = l.manifest.systems.iter().position(|s| s.name == system).unwrap_or(0) as u32;
        }
        if let (Some(stops), Some(object), Some(code)) = (stops, object, fault.code()) {
            // Not if what else happened took the object away, or it is stopped there already.
            if store.exists(object) && !is_stopped(Some(stops), store, object) {
                let step = step_of(store, ctx.steps_before);
                let mark = Stopped { step, code, system: index };
                store.insert_raw(stops.at, object, &mark.row()).expect("a mark is a row of its component");
                report.written.push((stops.at, object));
                report.stops.push(StopReport { script, system, object, frame, step, fault });
            }
        } else if self.faulted_now.insert(script) {
            report.faults.push(FaultReport { script, system, frame, fault });
        }
    }

    /// The budget of the step ran out (4.5): the call under way is undone, no script runs until the next frame, and one
    /// is stopped, unless one already was in this frame: the next has the room that one took. Failures count towards it
    /// only beyond their own allowance, and then whoever's used the most is the one.
    fn run_out(&mut self, frame: Frame, budget: u64) -> Option<FaultReport> {
        self.work.over = true;
        if !self.faulted_now.is_empty() {
            return None;
        }
        if let Some(Failed { script, system, fault, .. }) = self.work.worst() {
            self.faulted_now.insert(script);
            return Some(FaultReport { script, system, frame, fault });
        }
        let of = |key: &ScriptKey| self.scripts.binary_search_by_key(key, |l| l.key).ok().map(|i| &self.scripts[i]);
        let script = self.work.heaviest_newcomer(|key| of(key).map(Loaded::stops_by))?;
        self.faulted_now.insert(script);
        Some(FaultReport { script, system: String::new(), frame, fault: Fault::StepFuel { budget } })
    }
}

type Rows = Vec<(ComponentId, ObjectId, Vec<u8>)>;

/// How often a system's call runs again in one step without the objects it failed on, before the script stops everywhere.
/// Once is enough unless leaving some out makes others fail.
const ROUNDS: u32 = 8;

/// What went wrong in a call: whose script and which system or method, and on which object, if that is known.
#[derive(Clone, Debug)]
struct Failed {
    script: ScriptKey,
    system: String,
    object: Option<ObjectId>,
    fault: Fault,
    /// Whether it ran to its end, but what it asked for couldn't be done.
    applying: bool,
}

/// The commands a system gave: all of a call's together, or those of one object if it runs on each by itself.
struct Given {
    object: Option<ObjectId>,
    cmds: Vec<Cmd>,
}

/// One try of a system's call ([`Logic::attempt`]).
#[derive(Clone, Copy)]
struct Try<'a> {
    objects: &'a [ObjectId],
    /// The marks of those a waiting system saw for the first time.
    quiet: &'a [(ComponentId, ObjectId, Vec<u8>)],
    /// What finding the system's objects goes over, if that is paid for too ([`Here::join`]).
    join: Option<&'a [ComponentId]>,
    /// The state it reads, if that isn't the one it writes to.
    from: Option<&'a SimStore>,
    land: Land,
}

/// What of a try is written ([`Try::land`]). Unless it is all of it, only whether it fails is of interest.
#[derive(Clone, Copy)]
enum Land {
    All,
    /// All of it, but only if it gave a command that can fail.
    Commands,
    Nothing,
}

impl Failed {
    /// The step's budget, if that is what ran out (4.5): then no object is to blame.
    fn out_of_work(&self) -> Option<u64> {
        if let Fault::StepFuel { budget } = self.fault { Some(budget) } else { None }
    }
}

/// A script's mark on an object where it failed (3.6), a row of its [`pe_world::script::STOPS_NAME`]: the domain's step, the
/// fault's code and the system's index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stopped {
    pub step: u64,
    pub code: u8,
    pub system: u32,
}

impl Stopped {
    fn row(self) -> [u8; 16] {
        let mut row = [0; 16];
        row[..8].copy_from_slice(&self.step.to_le_bytes());
        row[8..12].copy_from_slice(&u32::from(self.code).to_le_bytes());
        row[12..].copy_from_slice(&self.system.to_le_bytes());
        row
    }

    /// The mark in `row`; `None` if it isn't one.
    pub fn read(row: &[u8]) -> Option<Stopped> {
        let row: &[u8; 16] = row.try_into().ok()?;
        let word = |at: usize| u32::from_le_bytes(row[at..at + 4].try_into().expect("four bytes"));
        let step = u64::from_le_bytes(row[..8].try_into().expect("eight bytes"));
        Some(Stopped { step, code: u8::try_from(word(8)).ok()?, system: word(12) })
    }
}

/// Where a script's marks of [`Stopped`] are, and the domain's step its version first ran at: an older mark is another
/// version's and doesn't count, so a new version starts on every object again without a row being written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stops {
    pub at: ComponentId,
    pub since: u64,
}

impl Stops {
    /// The objects the script is stopped on, in id order, each with its mark.
    pub fn on(self, store: &SimStore) -> impl Iterator<Item = (ObjectId, Stopped)> + '_ {
        let marks = store.rows(self.at).filter_map(|(o, row)| Some((o, Stopped::read(row)?)));
        marks.filter(move |(_, m)| m.step >= self.since)
    }

    fn counts(self, row: &[u8]) -> bool {
        Stopped::read(row).is_some_and(|m| m.step >= self.since)
    }
}

/// Whether a script with its marks in `stops` is stopped on `object`.
fn is_stopped(stops: Option<Stops>, store: &SimStore, object: ObjectId) -> bool {
    stops.is_some_and(|s| store.get_raw(s.at, object).is_some_and(|row| s.counts(row)))
}

/// Leaves out of `objects`, which ascend, those a script with its marks in `stops` is stopped on, by one walk along the
/// marks.
fn leave_out_stopped(stops: Option<Stops>, store: &SimStore, objects: &mut Vec<ObjectId>) {
    let Some(stops) = stops.filter(|s| store.count(s.at) > 0) else { return };
    let mut marks = store.rows(stops.at);
    objects.retain(|&o| !marks.seek(o).is_some_and(|row| stops.counts(row)));
}

/// The step a script is told and draws its random numbers by: the domain's own count, which goes on over its sessions,
/// while each session's frames start at 0. The ids of what it creates come from the frame and the session's line.
fn step_of(store: &SimStore, before: u64) -> u64 {
    before.saturating_add(store.frame().0)
}

/// The world's checks on a call's written rows.
#[derive(Clone, Copy)]
struct Checks<'a> {
    /// The steps of the domain's earlier sessions ([`StageCtx::steps_before`]).
    steps_before: u64,
    validate: Option<RowCheck<'a>>,
    /// Held objects: a `Transform` write on one is refused, not a fault (D3, @coordinator-opus): scripts can't see
    /// holds, so a fault would let any player kill a script by grabbing.
    guard: Option<&'a dyn Fn(ObjectId) -> bool>,
    /// The stage's per-player tables (7.4): what a decoupled field reads as.
    per_player: Option<&'a Arc<dyn PerPlayer>>,
    /// The member list, which reaches only a system that declares it.
    members: Option<&'a Arc<MemberList>>,
    /// A local script's call (7.5): its rows come back unchecked, since the pass checks each field it keeps.
    local: Option<&'a Arc<local::Call>>,
    /// The scripts whose methods a system that calls any can reach (3.8).
    calls: Option<&'a call::Calls>,
    /// How many more objects the script could make as the call began (4.4).
    room: u32,
    /// A link that drives something it reads has objects waiting (3.7, [`is_late`]).
    late: bool,
    near: &'a Arc<Mutex<Near>>,
    /// The objects that are out of play as the call begins.
    out: &'a Arc<Out>,
}

/// Whether a link that drives a component `plan` reads, on its own objects or others, is behind: one of `late`.
fn is_late(late: &BTreeSet<ComponentId>, plan: &Plan) -> bool {
    let reads = plan.bound.iter().map(|b| b.id).chain(plan.reads_other.iter().map(|r| r.0));
    let stored = |c: ComponentId| if c == pose::ID { ComponentId::TRANSFORM } else { c };
    !late.is_empty() && reads.map(stored).any(|c| late.contains(&c))
}

/// What a call left in one row it may write.
enum Written {
    Same,
    /// A held object's pose is the holder's: the write is dropped and reported.
    Held,
    New,
}

/// Checks the row `new` a call wrote over `old` through binding `b`, for a script whose engine components are `engine`
/// (3.3).
fn check_row(
    engine: &[ComponentId],
    b: &Bound,
    desc: &ComponentDesc,
    object: ObjectId,
    old: &[u8],
    new: &[u8],
    checks: Checks<'_>,
) -> Result<Written, Fault> {
    if new == old {
        return Ok(Written::Same);
    }
    if b.id == ComponentId::TRANSFORM && checks.guard.is_some_and(|g| g(object)) {
        return Ok(Written::Held);
    }
    let bad = |field: String| Fault::InvalidRow { component: desc.name().into(), field };
    // A field the binding doesn't mark `mut` must come back as it went in (3.5's grain).
    if let Some((name, _, _)) = b.kept.iter().find(|&&(_, at, len)| new[at..at + len] != old[at..at + len]) {
        return Err(bad(name.clone()));
    }
    if checks.local.is_some() {
        return Ok(Written::New);
    }
    if let Some(field) = desc.invalid_field(new) {
        return Err(bad(field.into()));
    }
    // An engine row passes the world's edit checks too, as an edit's would; a refusal faults the call and nothing is
    // clamped (coordinator). Fail closed: with no world check, an engine row is refused, never written unchecked
    // (shader-reviewer).
    if engine.contains(&b.id) {
        let check =
            (checks.validate).ok_or_else(|| bad("no world check (StageCtx::validate) for an engine row".into()))?;
        check(b.id, object, new).map_err(bad)?;
    }
    Ok(Written::New)
}

/// Run every batch of one system call over its bound objects (from [`Here::objects`]). Returns the changed rows,
/// validated, the commands, checked, and the held objects whose `Transform` writes were dropped; nothing is applied
/// yet. The objects its commands name or read go into `gather`, even if the call faults.
#[allow(clippy::too_many_arguments)]
fn call_system(
    script: &mut Loaded,
    plan: &Plan,
    objects: &[ObjectId],
    store: &SimStore,
    rate_hz: u32,
    settings: RunSettings,
    checks: Checks<'_>,
    report: &mut StageReport,
    gather: &mut Gather,
    purse: &mut Purse<'_>,
) -> Result<(Rows, Vec<Cmd>, Vec<ObjectId>), Fault> {
    let per_player = checks.per_player;
    let mut held = Vec::new();
    if objects.is_empty() {
        return Ok((Vec::new(), Vec::new(), Vec::new()));
    }
    purse.wake(script.key, script.inst.initial_memory())?;
    script.enter();
    // Each bound object's row in each bound column, by one walk per column per call that jumps from object to object; each
    // batch takes its slice (the store does not change during the call).
    let rows_of: Vec<Vec<&[u8]>> = (plan.bound.iter())
        .map(|b| match b.id {
            pose::ID => Vec::new(),
            id => {
                report.join_steps += objects.len() as u64;
                let mut rows = store.rows(id);
                objects.iter().map(|&o| rows.seek(o).expect("bound objects have every bound row")).collect()
            }
        })
        .collect();
    let registry = store.registry().clone();
    let base = script.manifest.batch_addr as usize;
    let step = step_of(store, checks.steps_before);
    let system_key = fold_key(&script.key, plan.index);
    // The bound components with per-player fields somewhere: their columns are never skipped on copy-in, since the
    // area holds plain reads there, not the store's bytes (7.4).
    let per_column: Vec<bool> = plan.bound.iter().map(|b| per_player.is_some_and(|w| w.any(b.id))).collect();
    let (view, tag) = (script.view(checks.out), script.tag);
    let services = |chunk: &[ObjectId]| StoreServices {
        view: view.clone(),
        store: store.clone(),
        per_player: per_player.cloned(),
        reads: plan.reads_other.clone(),
        sets: Arc::clone(&plan.sets),
        tag,
        bound: chunk.to_vec(),
        near: Arc::clone(checks.near),
        seed: store.seed(),
        frame: step,
        system_key,
        members: checks.members.filter(|_| plan.members).cloned(),
        local: checks.local.cloned(),
        caller: checks.calls.map(|calls| call::Caller { calls: calls.clone(), targets: Arc::clone(&plan.calls) }),
        room: checks.room,
    };
    let mut rows: Rows = Vec::new();
    let mut cmds = Vec::new();
    // Run C (10.4.2) calls once per row, so state carried from row to row shows even where every row fits one batch.
    let per_batch = if settings.reset == Reset::PerCall { 1 } else { plan.rows };
    for (batch_no, chunk) in objects.chunks(per_batch).enumerate() {
        // Copy in: the header, the ids, then each column unless the area holds it unchanged.
        let mut header = BatchHeader {
            frame: step,
            seed: store.seed(),
            rate_hz,
            n: chunk.len() as u32,
            ids: plan.ids_at,
            cmd: plan.cmd_at,
            cmd_cap: plan.cmd_cap,
            cmd_len: 0,
            late: checks.late as u32,
            ..BatchHeader::default()
        };
        header.columns[..plan.columns.len()].copy_from_slice(&plan.columns);
        // Run C (10.4.2): back to the initial image before every call (one row each). `Loaded::reset` clears the resident-rows cache
        // too, so the columns are copied in afresh, never trusted from memory the reset just wiped (@iter-bench).
        if settings.reset == Reset::PerCall {
            script.reset();
            script.enter();
        }
        // Run C pays for the batches an ordinary run would make, not for one of its own per row, so that the budget
        // (4.5) runs out in both or in neither.
        let from = batch_no * per_batch;
        if from.is_multiple_of(plan.rows) {
            purse.batch(&plan.bound, plan.rows.min(objects.len() - from))?;
        }
        let same_ids = settings.skip_unchanged && script.resident_ids == chunk;
        let mem = script.inst.memory_mut();
        let area = &mut mem[base..base + script.manifest.batch_cap as usize];
        area[..HEADER_BYTES].copy_from_slice(&header.to_bytes());
        for (k, &id) in chunk.iter().enumerate() {
            let at = plan.ids_at as usize + 16 * k;
            area[at..at + 16].copy_from_slice(&bytes_of(id));
        }
        // Where this batch's rows sit in each bound column: batches are consecutive slices of `objects`.
        let batch: Vec<&[&[u8]]> =
            rows_of.iter().map(|r| if r.is_empty() { &r[..] } else { &r[from..from + chunk.len()] }).collect();
        report.batches += 1;
        // What the plain reads replaced, per bound column and row, for the write-back (7.4).
        let mut substituted: Vec<Vec<(usize, feed::Substituted)>> = vec![Vec::new(); plan.bound.len()];
        for (bi, ((b, &at), rows)) in plan.bound.iter().zip(&plan.columns).zip(&batch).enumerate() {
            let bytes = b.size * chunk.len();
            let held = Resident { at, id: b.id, bytes };
            if same_ids && !per_column[bi] && script.resident.contains(&held) {
                report.skipped_in += bytes as u64;
                continue;
            }
            let at = at as usize;
            if b.id == pose::ID {
                for (k, &o) in chunk.iter().enumerate() {
                    area[at + pose::SIZE * k..][..pose::SIZE].copy_from_slice(&pose::row(store, o)?);
                }
                report.copied_in += bytes as u64;
                continue;
            }
            for (k, row) in rows.iter().enumerate() {
                area[at + b.size * k..][..b.size].copy_from_slice(row);
            }
            if let Some(hidden) = unseen(&registry, b.id) {
                (0..chunk.len()).for_each(|k| area[at + b.size * k..][hidden.clone()].fill(0));
            }
            report.copied_in += bytes as u64;
            if let (true, Some(w)) = (per_column[bi], per_player) {
                let desc = registry.get(b.id).expect("bound at bind");
                for (k, &o) in chunk.iter().enumerate() {
                    let s = feed::substitute(desc, o, &mut area[at + b.size * k..][..b.size], &**w);
                    if !s.fields.is_empty() && b.access == Access::Write {
                        substituted[bi].push((k, s));
                    }
                }
            }
        }
        script.resident.clear();
        script.resident_ids.clear();

        if !pe_core::fpenv::check_and_reset() {
            report.fp_resets += 1;
        }
        script.inst.set_services(Box::new(services(chunk)));
        let given = settings.fuel_per_call.min(purse.left());
        let ran = script.inst.run_system(plan.index, batch_no as u32, given);
        script.inst.set_services(Box::new(NoServices));
        report.calls += 1;
        let used = ran.as_ref().map_or_else(|f| script.inst.used(f, given), |&used| used);
        let paid = purse.pay(used);
        report.fuel += match ran {
            Ok(used) => used,
            Err(Fault::Fuel { budget } | Fault::HostFuel { budget, .. }) => budget,
            Err(_) => 0,
        };
        // Out of what the step had left, not of what one call may have.
        if given < settings.fuel_per_call && matches!(ran, Err(Fault::Fuel { .. } | Fault::HostFuel { .. })) {
            return Err(Fault::StepFuel { budget: settings.fuel_per_step });
        }
        ran?;
        paid?;

        // A written per-player field the script left as it read it keeps its base value: put the base back before the
        // comparison, so only a real write sets it (7.4, Q-A3 (a)).
        if substituted.iter().any(|s| !s.is_empty()) {
            let area = &mut script.inst.memory_mut()[base..base + script.manifest.batch_cap as usize];
            for ((b, &at), subs) in plan.bound.iter().zip(&plan.columns).zip(&substituted) {
                for (k, s) in subs {
                    feed::restore(&mut area[at as usize + b.size * k..][..b.size], s);
                }
            }
        }
        // Read back: the changed rows of the write columns, each validated, and the commands.
        let area = &script.inst.memory()[base..base + script.manifest.batch_cap as usize];
        let mut skipped = false;
        for ((b, &at), olds) in plan.bound.iter().zip(&plan.columns).zip(&batch) {
            if b.access != Access::Write {
                continue;
            }
            let desc = registry.get(b.id).expect("bound at bind");
            for (k, (&old, &object)) in olds.iter().zip(chunk).enumerate() {
                let new = &area[at as usize + b.size * k..][..b.size];
                if new == old {
                    continue;
                }
                match check_row(&script.engine, b, desc, object, old, new, checks)? {
                    Written::Same => {}
                    // The area no longer equals the store there, so this batch leaves nothing resident.
                    Written::Held => {
                        held.push(object);
                        skipped = true;
                    }
                    Written::New => rows.push((b.id, object, new.to_vec())),
                }
            }
        }
        let given = given_commands(plan, area)?;
        purse.records(given.len())?;
        let read = (store, per_player.map(|w| &**w));
        parse_commands(script, plan, read, chunk, given, rate_hz, &mut cmds, gather)?;

        // The write columns, compared row by row above, now equal the store for these ids once the call's rows are
        // written (all or none of them). The read columns are not trusted: nothing stops a script from writing
        // there in safe code (shader-reviewer, logic.md 3.3a (c)), so they are copied in again.
        if skipped {
            continue;
        }
        script.resident_ids = chunk.to_vec();
        script.resident = plan
            .bound
            .iter()
            .zip(&plan.columns)
            .filter(|(b, _)| b.access == Access::Write)
            .map(|(b, &at)| Resident { at, id: b.id, bytes: b.size * chunk.len() })
            .collect();
    }
    Ok((rows, cmds, held))
}

/// The components a system's bound objects carry: the script's `tag` is bound implicitly, so only objects carrying it run the
/// script (3.2); it is joined, never copied in. `pe.Pose` is computed, not stored: an object has one when it has a
/// `Transform`. A row read through a reference is another object's.
fn join_of(bound: &[Bound], tag: ComponentId) -> Vec<ComponentId> {
    let own = bound.iter().filter(|b| b.through.is_none());
    let mut join: Vec<ComponentId> =
        own.map(|b| if b.id == pose::ID { ComponentId::TRANSFORM } else { b.id }).collect();
    join.push(tag);
    join.sort();
    join.dedup();
    join
}

/// The store's objects with every bound component, in id order: the smallest bound column's, of which each other column is
/// asked, so they cost what the objects of the smallest are, however long the others.
fn bound_objects(store: &SimStore, bound: &[ComponentId], steps: &mut u64) -> Vec<ObjectId> {
    let Some(&first) = bound.iter().min_by_key(|&&c| store.count(c)) else { return Vec::new() };
    let mut out: Vec<ObjectId> = store.rows(first).map(|(id, _)| id).collect();
    *steps += out.len() as u64;
    for &c in bound.iter().filter(|&&c| c != first) {
        *steps += out.len() as u64;
        let mut rows = store.rows(c);
        out.retain(|&id| rows.seek(id).is_some());
    }
    out
}

/// The command records a run of `plan` left in the area.
fn given_commands<'a>(plan: &Plan, area: &'a [u8]) -> Result<&'a [u8], Fault> {
    let len = u32::from_le_bytes(area[CMD_LEN_AT..CMD_LEN_AT + 4].try_into().unwrap());
    if len > plan.cmd_cap || !len.is_multiple_of(8) {
        return Err(Fault::BadCommand(format!("command length {len} of {}", plan.cmd_cap)));
    }
    Ok(&area[plan.cmd_at as usize..][..len as usize])
}

#[allow(clippy::too_many_arguments)]
fn parse_commands(
    script: &Loaded,
    plan: &Plan,
    (store, per_player): (&SimStore, Option<&dyn PerPlayer>),
    chunk: &[ObjectId],
    mut buf: &[u8],
    rate_hz: u32,
    out: &mut Vec<Cmd>,
    gather: &mut Gather,
) -> Result<(), Fault> {
    let bad = |m: String| Err(Fault::BadCommand(m));
    // The velocity limits (world-model.md 7.9): Box3D's top linear speed and an eighth of a turn a frame, as a throw's
    // (pe-replica `hands::throw`). Past them the call faults; nothing is clamped.
    let top_spin = 0.25 * std::f32::consts::PI * rate_hz.max(1) as f32;
    let velocity = |p: &[u8], what: &str| -> Result<([f32; 3], [f32; 3]), Fault> {
        let v = |at: usize| -> [f32; 3] {
            std::array::from_fn(|k| f32::from_le_bytes(p[at + 4 * k..at + 4 * k + 4].try_into().unwrap()))
        };
        let (linear, angular) = (v(0), v(12));
        let len = |x: &[f32; 3]| (x[0] * x[0] + x[1] * x[1] + x[2] * x[2]).sqrt();
        if !linear.iter().chain(&angular).all(|c| c.is_finite()) {
            return Err(Fault::BadCommand(format!("{what}: a velocity is not finite")));
        }
        if len(&linear) > MAX_LAUNCH_SPEED {
            return Err(Fault::BadCommand(format!("{what}: faster than {MAX_LAUNCH_SPEED} m/s")));
        }
        if len(&angular) > top_spin {
            return Err(Fault::BadCommand(format!("{what}: spins more than an eighth of a turn a frame")));
        }
        Ok((linear, angular))
    };
    let id_at = |p: &[u8], at: usize| object_of(p[at..at + 16].try_into().unwrap());
    let u32_at = |b: &[u8], at: usize| b.get(at..at + 4).map(|w| u32::from_le_bytes(w.try_into().unwrap()));
    while !buf.is_empty() {
        let (Some(kind), Some(len)) = (u32_at(buf, 0), u32_at(buf, 4)) else { return bad("truncated record".into()) };
        let rec = (COMMAND_HEADER + len as usize).div_ceil(8) * 8;
        if rec > buf.len() {
            return bad("a record runs past the buffer".into());
        }
        let p = &buf[COMMAND_HEADER..COMMAND_HEADER + len as usize];
        match kind {
            k if k == Command::Create as u32 => {
                if !plan.creates {
                    return bad(format!("system {} does not declare creates", plan.name));
                }
                let (Some(row_index), Some(name_len)) = (u32_at(p, 0), u32_at(p, 4)) else {
                    return bad("create: truncated".into());
                };
                let Some(&spawner) = chunk.get(row_index as usize) else { return bad("create: no such row".into()) };
                let name = p.get(8..8 + name_len as usize).ok_or(Fault::BadCommand("create: name".into()))?;
                let k = script.manifest.components.iter().position(|c| c.name.as_bytes() == name);
                let Some(k) = k else { return bad("create: not a component the script declares".into()) };
                let component = script.components[k];
                if script.engine.contains(&component) {
                    return bad("create: an engine component (v0: a create carries one of the script's own)".into());
                }
                if script.theirs.contains(&component) {
                    return bad("create: another script's component (a create carries one of the script's own)".into());
                }
                let desc = store.registry().get(component).expect("bound at bind");
                let row = &p[8 + name_len as usize..];
                if row.len() != desc.size() {
                    return bad(format!("create: {} bytes for {}", row.len(), desc.name()));
                }
                if let Some(field) = desc.invalid_field(row) {
                    return Err(Fault::InvalidRow { component: desc.name().into(), field: field.into() });
                }
                out.push(Cmd::Create { spawner, component, row: row.to_vec() });
            }
            k if k == Command::Destroy as u32 => {
                if !plan.creates {
                    return bad(format!("system {} does not declare creates", plan.name));
                }
                // The last four are reserved, so zero, as in a copy: a later layout may give them a meaning.
                if p.len() != DESTROY_LEN || p[20..] != [0; 4] {
                    return bad("destroy: payload".into());
                }
                let id = id_at(p, 0);
                let row = u32_at(p, 16).expect("its length was checked");
                let Some(&by) = chunk.get(row as usize) else { return bad("destroy: no such row".into()) };
                // Named, so touched, before its tag is checked: a refusal here faults the call by its state.
                gather.touched.insert(id);
                // A script destroys only objects carrying its tag (3.3; coordinator-opus): what it created,
                // and what an editor attached it to. An object already gone is left to the apply step.
                if store.exists(id) && store.get_raw(script.tag, id).is_none() {
                    return bad("destroy: the object does not carry the script's tag".into());
                }
                out.push(Cmd::Destroy { id, by });
            }
            k if k == Command::Set as u32 => {
                let Some(&by) = u32_at(p, 0).and_then(|row| chunk.get(row as usize)) else {
                    return bad("set: no such row".into());
                };
                let Some(sets) = u32_at(p, 4).and_then(|slot| plan.sets.get(slot as usize)) else {
                    return bad(format!("set: system {} declares no such component", plan.name));
                };
                let Some(row) = p.get(SET_ROW_AT..).filter(|r| r.len() == sets.size()) else {
                    return bad("set: payload".into());
                };
                let object = id_at(p, 8);
                // Named, so touched, whatever comes of it.
                gather.touched.insert(object);
                // The script was told, so only one that doesn't listen gets here.
                if sets.status(store, script.tag, by, object) != pe_sdk::layout::set::OK {
                    return bad("set: the script may not set it there".into());
                }
                out.push(Cmd::Set(sets.command(store, per_player, object, row)));
            }
            k if k == Command::Emit as u32 => {
                let (Some(row_index), Some(index)) = (u32_at(p, 0), u32_at(p, 4)) else {
                    return bad("emit: truncated".into());
                };
                let Some(&object) = chunk.get(row_index as usize) else { return bad("emit: no such row".into()) };
                if index as usize >= plan.emits {
                    return bad(format!("emit: event {index} is not declared"));
                }
                out.push(Cmd::Emit { index, object, bytes: p[8..].to_vec() });
            }
            k if k == Command::Copy as u32 => {
                if !plan.creates {
                    return bad(format!("system {} does not declare creates", plan.name));
                }
                if p.len() != COPY_LEN {
                    return bad("copy: payload".into());
                }
                // Reserved, so zero (as the flags byte's unknown bits): a later layout may give them a meaning.
                if p[4..8] != [0; 4] {
                    return bad("copy: the reserved bytes are not zero".into());
                }
                let row_index = u32_at(p, 0).expect("length checked");
                let Some(&spawner) = chunk.get(row_index as usize) else { return bad("copy: no such row".into()) };
                let source = id_at(p, 8);
                // The copy reads its source (its subtree and ancestors, at apply), and a source with shapes reads the
                // whole world's shape count (the shape limit), which no object set bounds: as `reads_other` (3.5a).
                gather.reads.insert(source);
                gather.reads_other = true;
                let Some(at) = pos_from_row(&p[24..72]) else {
                    return bad("copy: the position is out of range".into());
                };
                let rot: [f32; 4] =
                    std::array::from_fn(|k| f32::from_le_bytes(p[72 + 4 * k..76 + 4 * k].try_into().unwrap()));
                let (linear, angular) = velocity(&p[88..112], "copy")?;
                out.push(Cmd::Copy { spawner, source, at, rot, linear, angular });
            }
            k if k == Command::SetVelocity as u32 => {
                if !plan.physics {
                    return bad(format!("system {} does not declare physics", plan.name));
                }
                if p.len() != VELOCITY_LEN {
                    return bad("set_velocity: payload".into());
                }
                let object = id_at(p, 0);
                // Named, so touched, before its tag is checked (as a destroy); its ancestors decide whether it is
                // inert (a template's, 7.9).
                gather.touched.insert(object);
                gather.ancestors(store, object);
                // As a destroy: only an object carrying the script's tag; one already gone is left to the apply step.
                if store.exists(object) && store.get_raw(script.tag, object).is_none() {
                    return bad("set_velocity: the object does not carry the script's tag".into());
                }
                let (linear, angular) = velocity(&p[16..40], "set_velocity")?;
                out.push(Cmd::Velocity { object, linear, angular });
            }
            k if k == Command::PlacePlayer as u32 => {
                if !plan.physics {
                    return bad(format!("system {} does not declare physics", plan.name));
                }
                // The last four are reserved, so zero, as in a copy.
                if p.len() != PLACE_LEN || p[68..] != [0; 4] {
                    return bad("place_player: payload".into());
                }
                let body = id_at(p, 0);
                // Named, so touched, before it is checked; its ancestors decide whether it is a root.
                gather.touched.insert(body);
                gather.ancestors(store, body);
                let Some(feet) = pos_from_row(&p[16..64]) else {
                    return bad("place_player: the position is out of range".into());
                };
                let row = u32_at(p, 64).expect("its length was checked");
                let Some(&by) = chunk.get(row as usize) else { return bad("place_player: no such row".into()) };
                out.push(Cmd::Place { body, feet, by });
            }
            k if k == Command::Draw as u32 => {
                if !plan.draws {
                    return bad(format!("system {} does not declare draws", plan.name));
                }
                if p.len() != DRAW_LEN {
                    return bad("draw: payload".into());
                }
                let row_index = u32_at(p, 0).expect("length checked");
                let Some(&object) = chunk.get(row_index as usize) else { return bad("draw: no such row".into()) };
                match local::Placed::from_payload(&p[4..]) {
                    Ok(placed) => out.push(Cmd::Draw { object, placed }),
                    Err(why) => return bad(format!("draw: {why}")),
                }
            }
            k => return bad(format!("unknown command kind {k}")),
        }
        buf = &buf[rec..];
    }
    Ok(())
}

/// Box3D's top linear speed, m/s (box3d-fork `WorldDef::maximum_linear_speed`): the most a copy or a `set_velocity`
/// may give (world-model.md 7.9), as a throw (pe-replica `hands::throw`).
pub const MAX_LAUNCH_SPEED: f32 = 400.0;

/// A physical command with no world to take it (`StageCtx::acts` is None): the call faults (fail closed).
fn no_world() -> Fault {
    Fault::BadCommand("no world for a physical command (StageCtx::acts)".into())
}

/// How many objects each spawner in `cmds` has made in this frame so far.
fn counts(spawns: &BTreeMap<ObjectId, u32>, cmds: &[Cmd]) -> Vec<(ObjectId, Option<u32>)> {
    let spawner = |c: &Cmd| match *c {
        Cmd::Create { spawner, .. } | Cmd::Copy { spawner, .. } => Some(spawner),
        _ => None,
    };
    cmds.iter().filter_map(spawner).map(|o| (o, spawns.get(&o).copied())).collect()
}

fn put_back(spawns: &mut BTreeMap<ObjectId, u32>, counts: Vec<(ObjectId, Option<u32>)>) {
    for (o, n) in counts {
        match n {
            Some(n) => spawns.insert(o, n),
            None => spawns.remove(&o),
        };
    }
}

/// Applying one call's rows and commands.
struct Apply<'r> {
    spawns: &'r mut BTreeMap<ObjectId, u32>,
    made: &'r mut Made,
    /// What the commands cost goes to the script whose call it was, a method's too.
    purse: Purse<'r>,
    /// The tag of the script whose commands these are, and its row size.
    tag: (ComponentId, usize),
    /// The store before the call, which has the objects it ran on: a command may destroy one before the next makes
    /// something for it.
    before_call: &'r SimStore,
    report: &'r mut StageReport,
    /// What the commands touched and read: kept if the call faults (the report part is not).
    gather: &'r mut Gather,
}

impl Apply<'_> {
    /// Write a call's rows, then apply the commands of the methods it called and its own, in order. The first failure ends
    /// it; with `each`, only the commands given together with the failing one are undone and the rest goes on, to find all
    /// that fail.
    #[allow(clippy::too_many_arguments)]
    fn apply(
        &mut self,
        key: ScriptKey,
        plan: &Plan,
        store: &mut SimStore,
        ctx: &mut StageCtx<'_>,
        rows: &Rows,
        gave: &[call::Gave],
        given: &[Given],
        each: bool,
    ) -> Result<(), Vec<Failed>> {
        let own = |fault| vec![Failed { script: key, system: plan.name.clone(), object: None, fault, applying: true }];
        // Those of one that takes turns are paid for already (`work::Turns`).
        if !plan.on_change() {
            self.purse.rows(rows).map_err(own)?;
        }
        // A batch's rows of one component go in together.
        for run in rows.chunk_by(|a, b| a.0 == b.0 && a.1 < b.1) {
            let together: Vec<(ObjectId, &[u8])> = run.iter().map(|(_, id, row)| (*id, &row[..])).collect();
            store.insert_rows(run[0].0, &together).map_err(|e| own(Fault::Other(format!("write-back: {e}"))))?;
        }
        self.report.written.extend(rows.iter().map(|(c, id, _)| (*c, *id)));
        let tag = self.tag;
        let theirs = gave.iter().map(|g| (g.script, &g.method, g.tag, Some(g.object), &g.cmds));
        let its = given.iter().map(|g| (key, &plan.name, tag, g.object, &g.cmds));
        let mut failed = Vec::new();
        for (script, system, tag, object, cmds) in theirs.chain(its) {
            self.tag = tag;
            let before = each.then(|| (store.clone(), self.made.clone(), counts(self.spawns, cmds)));
            let Err(fault) = self.commands(script, system, store, ctx, cmds) else { continue };
            let f = Failed { script, system: system.clone(), object, fault, applying: true };
            let out = f.out_of_work().is_some();
            failed.push(f);
            let Some((was, made, spawns)) = before.filter(|_| !out) else { break };
            (*store, *self.made) = (was, made);
            put_back(self.spawns, spawns);
        }
        if failed.is_empty() { Ok(()) } else { Err(failed) }
    }

    /// Apply the commands that `system` of script `key` gave.
    fn commands(
        &mut self,
        key: ScriptKey,
        system: &str,
        store: &mut SimStore,
        ctx: &mut StageCtx<'_>,
        cmds: &[Cmd],
    ) -> Result<(), Fault> {
        let frame = store.frame();
        for cmd in cmds {
            match *cmd {
                Cmd::Create { spawner, component, ref row } => {
                    self.purse.command(0, 1)?;
                    if !self.has_room(key, spawner, 1) {
                        continue;
                    }
                    let at = (component == ComponentId::TRANSFORM).then(|| Making::place(row)).flatten();
                    let by = ctx.acts.map(|a| a.giver(self.before_call, spawner));
                    if !self.guest_room(ctx, spawner, by, Making { at, parts: 1 }) {
                        continue;
                    }
                    let n = self.spawns.entry(spawner).or_insert(0);
                    let id = ObjectId::spawned(ctx.line, spawner, frame, *n);
                    *n += 1;
                    // Touched before it is made: a create that faults (the id is taken) did so by its state.
                    self.gather.touched.insert(id);
                    let other = |e: pe_core::Error| Fault::Other(format!("create: {e}"));
                    store.create(id).map_err(other)?;
                    store.insert_raw(self.tag.0, id, &vec![0; self.tag.1]).map_err(other)?;
                    store.insert_raw(component, id, row).map_err(other)?;
                    self.report.created.push((id, spawner));
                    self.made.add(key, 1);
                    if let (Some(acts), Some(by)) = (ctx.acts, by) {
                        acts.give(store, by, &[id], &mut self.made.guests);
                    }
                }
                Cmd::Destroy { id, by } => self.destroy(store, ctx, id, by)?,
                Cmd::Set(ref s) => self.set(store, ctx, s)?,
                Cmd::Emit { index, object, ref bytes } => {
                    self.purse.command(0, 0)?;
                    let e = Event { script: key, system: system.into(), index, object, bytes: bytes.clone() };
                    self.report.events.push(e);
                }
                Cmd::Copy { spawner, source, at, rot, linear, angular } => {
                    let acts = ctx.acts.ok_or_else(no_world)?;
                    let mut by = acts.giver(self.before_call, spawner);
                    self.purse.command(0, 0)?;
                    // The ids come from the same per-spawner count as a create's, so a system that creates and copies
                    // in one frame never derives one twice (@world-model).
                    // It reads the source's subtree (its rows, what it may not carry) and ancestors (its world pose and
                    // scale, whether it is a template's), whether or not it goes ahead.
                    if store.exists(source) {
                        let subtree = store.subtree(source);
                        let size = subtree.len();
                        // Paid whether or not it goes ahead: the walk is done.
                        self.purse.command(size, 0)?;
                        by = acts.giver_of_copy(by, store, &subtree);
                        self.gather.reads.extend(subtree);
                        self.gather.ancestors(store, source);
                        // Refused before it draws its ids.
                        let parts = u32::try_from(size).unwrap_or(u32::MAX);
                        if !self.has_room(key, spawner, parts) {
                            continue;
                        }
                        if !self.guest_room(ctx, spawner, Some(by), Making { at: Some(at), parts }) {
                            continue;
                        }
                        self.purse.command(0, size)?;
                    }
                    let (spawns, gather, line) = (&mut *self.spawns, &mut *self.gather, ctx.line);
                    // Each id is touched as it is drawn: a copy refused for a taken id was so by its state.
                    let mut next = || {
                        let n = spawns.entry(spawner).or_insert(0);
                        *n += 1;
                        let drawn = ObjectId::spawned(line, spawner, frame, *n - 1);
                        gather.touched.insert(drawn);
                        drawn
                    };
                    match acts.copy(store, source, at, rot, &mut next) {
                        Ok(ids) => {
                            self.made.add(key, ids.len() as u32);
                            acts.give(store, by, &ids, &mut self.made.guests);
                            for id in ids {
                                let other = |e: pe_core::Error| Fault::Other(format!("copy: {e}"));
                                store.insert_raw(self.tag.0, id, &vec![0; self.tag.1]).map_err(other)?;
                                self.report.copied.push(id);
                                self.report.launched.push(Launch { object: id, linear, angular });
                            }
                        }
                        Err(e) => self.act_failed(source, e)?,
                    }
                }
                Cmd::Velocity { object, linear, angular } => {
                    self.purse.command(1, 0)?;
                    let acts = ctx.acts.ok_or_else(no_world)?;
                    match acts.velocity(store, object) {
                        Ok(()) => self.report.launched.push(Launch { object, linear, angular }),
                        Err(e) => self.act_failed(object, e)?,
                    }
                }
                Cmd::Draw { .. } => return Err(Fault::BadCommand("draw: not a local pass".into())),
                Cmd::Place { body, feet, by } => {
                    self.purse.command(1, 0)?;
                    let acts = ctx.acts.ok_or_else(no_world)?;
                    match acts.place(store, &key.0, acts.giver(self.before_call, by), body, feet) {
                        Ok(()) => self.report.placed.push(body),
                        Err(e) => self.act_failed(body, e)?,
                    }
                }
            }
        }
        Ok(())
    }

    /// Whether script `key` may make `n` more objects (4.4). If not, the command does nothing, which is reported, and the
    /// call goes on.
    fn has_room(&mut self, key: ScriptKey, spawner: ObjectId, n: u32) -> bool {
        // Near the world's limit, what other scripts made decides this one's outcome, so a re-solve may not leave it out
        // (3.5a). Far below it, nothing they do in the frames of one re-solve is taken to reach it.
        self.gather.reads_other |= self.made.total().saturating_add(n) > MAX_SCRIPT_OBJECTS / 2;
        let Err(why) = self.made.check(key, n) else { return true };
        self.report.refused.push((spawner, Refused::NoRoom(why)));
        self.report.no_room.entry(key).or_insert(why);
        false
    }

    /// Whether there is room for `what`, which a call makes for `spawner` and which is `by`'s (world-model.md 7.8a). If that
    /// is a guest who has none left, the command does nothing, which is reported, and the call goes on.
    fn guest_room(&mut self, ctx: &StageCtx<'_>, spawner: ObjectId, by: Option<Giver>, what: Making) -> bool {
        let Some((acts, by)) = ctx.acts.zip(by) else { return true };
        let (why, near) = acts.room(&self.made.guests, by, what);
        self.gather.reads_other |= near;
        let room = why.is_none();
        self.report.refused.extend(why.map(|why| (spawner, Refused::Command(why))));
        room
    }

    /// A physical command the world did not take: a refusal is reported and the call goes on; a fault ends it.
    fn act_failed(&mut self, object: ObjectId, e: ActError) -> Result<(), Fault> {
        match e {
            ActError::Refused(why) => {
                self.report.refused.push((object, Refused::Command(why)));
                Ok(())
            }
            ActError::Fault(why) => Err(Fault::BadCommand(why)),
        }
    }

    /// Destroy what carries the script's tag at and beneath `id` (3.3), for `by`, the object the call ran on. Refused whole
    /// if the guard holds any object of the subtree, or if a guest made `by` and somebody else a part of what it takes or
    /// leaves behind (world-model.md 7.8a): by hand the guest couldn't delete it either. Objects beneath it without the tag are not taken: each topmost one becomes a root in place
    /// (the orphan rule, world-model.md 7.5), with what is beneath it.
    fn destroy(
        &mut self,
        store: &mut SimStore,
        ctx: &mut StageCtx<'_>,
        id: ObjectId,
        by: ObjectId,
    ) -> Result<(), Fault> {
        // Already gone (an earlier command this frame) is not an error: the same on every machine.
        if !store.exists(id) {
            return self.purse.command(0, 0);
        }
        let subtree = store.subtree(id);
        self.purse.command(subtree.len(), 0)?;
        // The destroy reads the whole subtree (the tag, the guard) and the target's ancestors (an orphan keeps its
        // world pose), whether or not it goes ahead; what it removes or orphans is touched below.
        self.gather.reads.extend(subtree.iter().copied());
        self.gather.ancestors(store, id);
        let foreign: BTreeSet<ObjectId> =
            subtree.iter().copied().filter(|&x| store.get_raw(self.tag.0, x).is_none()).collect();
        // What survives: each object without the tag, with everything beneath it (the orphan rule). The subtree lists
        // a parent before its children, so one pass finds it. The rest is what the destroy removes.
        let mut kept = BTreeSet::new();
        for &x in &subtree {
            if x != id && (foreign.contains(&x) || store.parent(x).is_some_and(|p| kept.contains(&p))) {
                kept.insert(x);
            }
        }
        let removed: Vec<ObjectId> = subtree.iter().copied().filter(|x| !kept.contains(x)).collect();
        // The guard covers what would be removed; an orphan keeps its place and its holder (world-model.md 9.2a,
        // @design-reviewer).
        if let Some(guard) = &ctx.guard
            && let Some(&g) = removed.iter().find(|&&x| guard(x))
        {
            self.report.refused.push((id, Refused::Guarded(g)));
            return Ok(());
        }
        // An orphan survives and its parent does not.
        let left = |x: ObjectId| kept.contains(&x) && store.parent(x).is_some_and(|p| !kept.contains(&p));
        if let Some(acts) = ctx.acts {
            let by = acts.giver(self.before_call, by);
            let mut all = subtree.iter().copied().filter(|&x| !kept.contains(&x) || left(x));
            if let Some(theirs) = all.find(|&x| !by.may_change(store, x)) {
                self.report.refused.push((id, Refused::NotYours(theirs)));
                return Ok(());
            }
        }
        self.purse.removed(subtree.len())?;
        // The orphaning and the destroy are one step: a refusal of either undoes both (design-reviewer).
        let snapshot = store.clone();
        let mut orphaned = Vec::new();
        let mut refusal = None;
        for &x in &subtree {
            // An orphan survives and its parent does not: made a root in place, with what is beneath it. An untagged
            // object under a surviving parent stays where it is (shader-reviewer on 53daefdf: A tagged > B untagged >
            // C tagged > D untagged keeps D under C).
            let top = kept.contains(&x) && store.parent(x).is_some_and(|p| !kept.contains(&p));
            if top {
                if let Err(e) = store.set_parent_keep_world(x, None, None) {
                    refusal = Some(Refused::Orphan(x, e.to_string()));
                    break;
                }
                orphaned.push(x);
            }
        }
        if refusal.is_none() {
            let done = match ctx.destroy.as_mut() {
                Some(d) => d(store, id),
                None => store.destroy(id),
            };
            refusal = done.err().map(|e| Refused::World(e.to_string()));
        }
        match refusal {
            None => {
                self.gather.touched.extend(orphaned.iter().chain(&removed).copied());
                self.report.orphaned.extend(orphaned);
                self.report.removed.extend(removed);
                self.report.destroyed.push(id);
            }
            Some(r) => {
                *store = snapshot;
                self.report.refused.push((id, r));
            }
        }
        Ok(())
    }
}
