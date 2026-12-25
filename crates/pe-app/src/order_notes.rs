//! A commit's `order` lines (logic.md 3.5; design-order-preview r2, @coordinator-opus's rulings): the writes another
//! script's (or the physics step's) can hide, and the changes the commit makes to the world's order, from what this
//! machine's runner computed its order from. code_check, the commit's dry run and the live commit all give them; they
//! are never a refusal. With them come the script's calls of other scripts' methods (logic.md 3.8): a circle, which
//! refuses the commit, and a method that isn't there, a warning.
//!
//! - A hidden write is one line per pair (the candidate's system, the other system or PHYSICS), listing the fields,
//!   with whose write stands from the computed order. Against another script it's a warning; against PHYSICS a note,
//!   and a warning only when an object the system would run on has a body now. "On N objects" counts only for a new
//!   version of a running script (a new script's tag is on no object yet), from the dry run's own snapshot, with the
//!   running version's tag and component ids (a commit re-keys the script's own components, logic.md 6.1).
//! - The notes that change how the rest reads (scripts this machine isn't running, "checked as a new script") come
//!   first among the notes; then the order's changes, gone systems and pin changes.
//! - At most [`CAP`] lines, warnings first, in a fixed order, then "and N more".

use std::sync::Arc;

use pe_logic::manifest::Manifest;
use pe_logic::order::PinUse;
use pe_logic::preview::{Decl, Hide, Kind, Preview, Sys, preview};
use pe_logic::run::{CyclePin, Field, WHOLE};
use pe_seams::replica::OrderInputs;
use pe_seams::world_api::{Diagnostic, DiagnosticKind, Severity};
use pe_seams::{Hash, ObjectId};
use pe_sim::ComponentId;
use pe_world::WorldSnapshot;

/// The most `order` lines one answer carries (they land in agents' contexts).
pub const CAP: usize = 20;

/// What the lines read of the world: the dry run's snapshot, or a test's.
pub trait View {
    fn objects(&self) -> Vec<ObjectId>;
    fn components_on(&self, o: ObjectId) -> Vec<ComponentId>;
    /// The running version's tag of script `asset`.
    fn tag_of(&self, asset: [u8; 32]) -> Option<ComponentId>;
    fn component_name(&self, c: ComponentId) -> Option<String>;
    fn field_name(&self, c: ComponentId, i: u32) -> Option<String>;
    /// The world's component descriptions, which resolve a pin's field name.
    fn registry(&self) -> &pe_sim::Registry;
}

impl View for WorldSnapshot {
    fn objects(&self) -> Vec<ObjectId> {
        self.all().to_vec()
    }

    fn components_on(&self, o: ObjectId) -> Vec<ComponentId> {
        WorldSnapshot::components_on(self, o)
    }

    fn tag_of(&self, asset: [u8; 32]) -> Option<ComponentId> {
        let row = self.modules().get(&asset)?;
        row.components.iter().copied().find(|&c| self.component_name(c).as_deref() == Some(pe_world::script::TAG_NAME))
    }

    fn component_name(&self, c: ComponentId) -> Option<String> {
        self.component_desc(c).map(|d| d.name().to_string())
    }

    fn field_name(&self, c: ComponentId, i: u32) -> Option<String> {
        self.component_desc(c)?.fields().get(i as usize).map(|f| f.name.clone())
    }

    fn registry(&self) -> &pe_sim::Registry {
        WorldSnapshot::registry(self)
    }
}

/// The scripts of `inputs` that use script `asset`, each with whether it names one of its components
/// ([`pe_api::builds::Builds::uses`]).
pub fn uses(asset: [u8; 32], inputs: &OrderInputs) -> Vec<([u8; 32], bool)> {
    let of = |s: &pe_seams::replica::OrderScript| {
        let m = pe_logic::manifest::decode(&s.manifest).ok()?;
        let theirs = format!("{}.", m.uses.iter().find(|u| u.asset == asset)?.alias);
        Some((s.asset, m.components.iter().any(|c| c.name.starts_with(&theirs))))
    };
    inputs.scripts.iter().filter(|s| s.asset != asset).filter_map(of).collect()
}

/// The id of each of `manifest`'s components: the engine's by the world's table, the script's own as its build gave them
/// (`own`), and another script's as this world has them (`theirs`, by the manifest's name for each). One the world
/// doesn't have gets an id no component has, so it meets nothing: the script can't bind it, and nothing runs with it.
pub fn ids_of(
    manifest: &Manifest,
    own: &[pe_sim::ComponentDesc],
    theirs: &[pe_replica::logic::Other],
) -> Vec<ComponentId> {
    let engine = pe_world::script::ENGINE_COMPONENTS;
    (manifest.components.iter().enumerate())
        .map(|(k, c)| {
            if c.name == pe_logic::pose::NAME {
                return pe_logic::pose::ID;
            }
            (engine.iter().find(|e| e.name == c.name).map(|e| e.id))
                .or_else(|| own.iter().find(|d| d.name() == c.name).map(|d| d.id()))
                .or_else(|| theirs.iter().find(|o| o.name == c.name).map(|o| o.id))
                .unwrap_or(ComponentId(u128::MAX - 1 - k as u128))
        })
        .collect()
}

/// The `order` lines for `manifest` (the candidate's, its components under `ids`), committed as the new version of
/// `replaces` or, with `None`, as a new script keyed `fresh`.
pub fn notes(
    manifest: &Arc<Manifest>,
    ids: Vec<ComponentId>,
    fresh: Hash,
    replaces: Option<[u8; 32]>,
    inputs: &OrderInputs,
    view: &dyn View,
) -> Vec<Diagnostic> {
    let world: Vec<Decl> = (inputs.scripts.iter())
        .filter_map(|s| {
            let manifest = Arc::new(pe_logic::manifest::decode(&s.manifest).ok()?);
            Some(Decl {
                key: Hash(s.asset),
                born: s.born,
                manifest,
                ids: s.ids.iter().map(|&c| ComponentId(c)).collect(),
                stopped: s.stopped,
            })
        })
        .collect();
    let born = replaces.and_then(|a| world.iter().find(|d| d.key.0 == a)).map_or(u64::MAX, |d| d.born);
    let key = replaces.map_or(fresh, Hash);
    let candidate = Decl { key, born, manifest: manifest.clone(), ids, stopped: false };
    let rows: pe_world::cycle_pins::Pins = (inputs.pins.iter())
        .map(|p| {
            let key = pe_world::cycle_pins::PinKey {
                script: p.asset,
                component: ComponentId(p.component),
                system: p.system.clone(),
                field: p.field.clone(),
            };
            let row = if p.kept { pe_world::cycle_pins::PinRow::Kept } else { pe_world::cycle_pins::PinRow::Cut };
            (key, row)
        })
        .collect();
    let pins: Vec<CyclePin> = pe_logic::run::cycle_pins_of(&rows, view.registry());
    let p = preview(&world, &candidate, replaces.map(Hash), pe_replica::logic::physics_fields(), &pins);
    let mut out = calls(&world, &candidate);
    out.extend(render(&p, &world, &candidate, replaces.is_some(), inputs.not_running.len(), view));
    out
}

/// What the candidate's calls would come to beside the scripts of `world` that stay: an error for a circle it would be part
/// of (a script can't be entered while it runs, logic.md 3.8), then a warning for each method that isn't there as it
/// expects it, at most [`CAP`].
fn calls(world: &[Decl], candidate: &Decl) -> Vec<Diagnostic> {
    let name = |k: Hash| if k == candidate.key { "this script".to_string() } else { format!("a:{}", hex(&k.0)) };
    let line = |severity, message| Diagnostic { kind: DiagnosticKind::Manifest, ..order(severity, message) };
    let others = world.iter().filter(|d| d.key != candidate.key);
    let scripts: Vec<pe_logic::run::CallScript<'_>> =
        others.chain([candidate]).map(|d| (d.key, &*d.manifest)).collect();
    let mut out = Vec::new();
    if let Some(way) = pe_logic::run::circle(&scripts, candidate.key) {
        let round: Vec<String> = way.iter().map(|(k, f)| format!("{}'s {f}", name(*k))).collect();
        let round = format!("{} calls {}", round[0], round[1..].join(", which calls "));
        out.push(line(Severity::Error, format!("Scripts can't call each other in a circle: {round}.")));
    }
    let mut missing = Vec::new();
    for s in &candidate.manifest.systems {
        for c in &s.calls {
            let used = &candidate.manifest.uses[c.uses];
            let what = format!("{} calls {}::{}", s.name, used.alias, c.method);
            let Some(&(_, m)) = scripts.iter().find(|x| x.0.0 == used.asset) else {
                missing.push(format!("{what}, but a:{} isn't running here, so the call would fail.", hex(&used.asset)));
                continue;
            };
            let method =
                (m.systems.iter()).find(|s| s.context == pe_logic::manifest::Context::Method && s.name == c.method);
            match method {
                None => missing.push(format!("{what}, but that script has no such method, so the call would fail.")),
                Some(s) if (&s.args, &s.results) != (&c.args, &c.results) => missing.push(format!(
                    "{what} with other arguments or another result than that script gives it, so the call would fail."
                )),
                Some(_) => {}
            }
        }
    }
    out.extend(missing.into_iter().take(CAP).map(|m| line(Severity::Warning, m)));
    out
}

/// The lines for preview `p`.
pub fn render(
    p: &Preview,
    world: &[Decl],
    candidate: &Decl,
    replacing: bool,
    not_running: usize,
    view: &dyn View,
) -> Vec<Diagnostic> {
    let script = |k: Hash| {
        if k == candidate.key { "this script".to_string() } else { format!("a:{}", hex(&k.0)) }
    };
    let sys = |s: &Sys| match s {
        None => "PHYSICS".to_string(),
        Some((k, n)) => format!("{}.{n}", script(*k)),
    };
    let component = |c: ComponentId| name_of(c, candidate, world, view);
    // (rank, line): 0 a warning, 1 a note that changes how the rest reads, 2 any other note.
    let mut lines: Vec<(u8, Severity, String)> = Vec::new();
    // The running version, whose tag and component ids objects carry before the commit.
    let running = world.iter().find(|d| d.key == candidate.key);
    for h in &p.hides {
        let objects = match (replacing, running) {
            (true, Some(r)) => runs_on(candidate, &h.mine, r, view),
            _ => Vec::new(),
        };
        let both = match &h.other {
            None => (objects.iter())
                .filter(|&&o| view.components_on(o).contains(&pe_world::components::ids::RIGID_BODY))
                .count(),
            Some((k, n)) => {
                let other = world.iter().find(|d| d.key == *k);
                let theirs = other.map(|d| runs_on(d, n, d, view)).unwrap_or_default();
                objects.iter().filter(|o| theirs.contains(o)).count()
            }
        };
        let severity = if h.other.is_none() && both == 0 { Severity::Note } else { Severity::Warning };
        let fields = fields_of(h, candidate, world, view);
        let (later, earlier) = if h.mine_stands {
            (format!("this script's {}", h.mine), sys(&h.other))
        } else {
            (sys(&h.other), format!("this script's {}", h.mine))
        };
        let on = match (both, &h.other) {
            (0, None) => ", on any object with a body".to_string(),
            (0, Some(_)) => ", on an object carrying both".to_string(),
            (n, None) => format!(", on {n} object(s) with a body now"),
            (n, Some(_)) => format!(", on {n} object(s) carrying both now"),
        };
        let rank = if severity == Severity::Warning { 0 } else { 2 };
        lines.push((rank, severity, format!("{fields}: {later} runs later, so its write can hide {earlier}'s{on}.")));
    }
    if not_running > 0 {
        lines.push((
            1,
            Severity::Note,
            format!(
                "Order: {not_running} active script(s) aren't running on this machine, so their writes aren't checked."
            ),
        ));
    }
    // Checked as a new script, its own running version shows as another writer: say how to check a new version.
    if !replacing && p.hides.iter().any(|h| matches!(&h.other, Some((k, _)) if same_name(world, *k, candidate))) {
        lines.push((
            1,
            Severity::Note,
            "Order: checked as a new script; pass target (its a: id) to check it as a new version.".to_string(),
        ));
    }
    for c in &p.changes {
        let what = c.component.map(component).unwrap_or_default();
        let text = match (c.kind, c.now) {
            (Kind::Read, true) => {
                format!("{} now reads {what} one step late (a cycle with {})", sys(&c.to), sys(&c.from))
            }
            (Kind::Read, false) => format!("{} now reads {what} this step", sys(&c.to)),
            (Kind::Stands, true) => format!("{}'s write of {what} now stands over {}'s", sys(&c.from), sys(&c.to)),
            (Kind::Stands, false) => {
                format!("{}'s write of {what} no longer stands over {}'s", sys(&c.from), sys(&c.to))
            }
            (Kind::Prev, true) => format!("{} now sees {}'s write of {what} from this step", sys(&c.from), sys(&c.to)),
            (Kind::Prev, false) => format!("{} now reads {what} as last step's", sys(&c.from)),
            (Kind::FeedsPhysics, true) => format!("{}'s physics input now reaches the next step", sys(&c.from)),
            (Kind::FeedsPhysics, false) => format!("{}'s physics input now reaches this step", sys(&c.from)),
        };
        lines.push((2, Severity::Note, format!("Order: {text}.")));
    }
    for g in &p.gone {
        lines.push((2, Severity::Note, format!("Order: this script's {g} is gone.")));
    }
    for pc in &p.pins {
        let now = match pc.now {
            PinUse::Cut => "cuts its cycle".to_string(),
            PinUse::Unused => "cuts nothing (its read is on no cycle, or its system isn't running)".to_string(),
            PinUse::NotHonoured => "cuts its cycle only in part".to_string(),
            PinUse::Kept => "keeps its read this step".to_string(),
            PinUse::Shadowed(_) => "is decided by an earlier pin on the same writer".to_string(),
            PinUse::NoSuchField => "names a field its component doesn't have".to_string(),
        };
        let read = match &pc.pin.field {
            pe_logic::run::PinField::All => component(pc.pin.component),
            pe_logic::run::PinField::Field(i) => field_label(&(pc.pin.component, *i), candidate, world, view),
            pe_logic::run::PinField::NoSuch(n) => format!("{}.{n}", component(pc.pin.component)),
        };
        let pin = format!("{}.{} reading {read}", script(pc.pin.script), pc.pin.system);
        if pc.dropped {
            lines.push((
                2,
                Severity::Note,
                format!("Order: the world's pin on {pin} goes: this version has no component of that name."),
            ));
        } else {
            lines.push((2, Severity::Note, format!("Order: the world's pin on {pin} now {now}.")));
        }
    }
    for (system, f) in &p.kept {
        let what = field_label(f, candidate, world, view);
        lines.push((
            2,
            Severity::Note,
            format!(
                "Order: this world keeps {what} on time for this script's {system}; its prev mark has no effect here."
            ),
        ));
    }
    // Stable: within a rank, the order they were made in, which follows the preview's sorted lists.
    lines.sort_by_key(|(rank, _, _)| *rank);
    let more = lines.len().saturating_sub(CAP);
    let mut out: Vec<Diagnostic> = lines.into_iter().take(CAP).map(|(_, s, m)| order(s, m)).collect();
    if more > 0 {
        out.push(order(Severity::Note, format!("Order: and {more} more.")));
    }
    out
}

fn order(severity: Severity, message: String) -> Diagnostic {
    Diagnostic { kind: DiagnosticKind::Order, severity, message, file: None, line: None, column: None, code: None }
}

/// The full id, as `a:` ids are written (api.md 7), so a tool can take it.
fn hex(b: &[u8; 32]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether the running script `k` declares the same components as the candidate, by name: its own running version.
fn same_name(world: &[Decl], k: Hash, candidate: &Decl) -> bool {
    let names = |m: &Manifest| m.components.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
    world.iter().any(|d| d.key == k && names(&d.manifest) == names(&candidate.manifest))
}

/// A component's name: from the world's registry, else from a manifest that binds it.
fn name_of(c: ComponentId, candidate: &Decl, world: &[Decl], view: &dyn View) -> String {
    if let Some(n) = view.component_name(c) {
        return n;
    }
    (std::iter::once(candidate).chain(world))
        .find_map(|d| d.ids.iter().position(|&i| i == c).map(|k| d.manifest.components[k].name.clone()))
        .unwrap_or_else(|| format!("component {}", c.0))
}

/// The shared fields as "Light.intensity, Light.range", or "all of Light" when both write the whole component.
fn fields_of(h: &Hide, candidate: &Decl, world: &[Decl], view: &dyn View) -> String {
    h.fields.iter().map(|f| field_label(f, candidate, world, view)).collect::<Vec<_>>().join(", ")
}

/// A field as the lines name it: `Health.hp`, or `all of Health`.
fn field_label(&(c, i): &Field, candidate: &Decl, world: &[Decl], view: &dyn View) -> String {
    let comp = name_of(c, candidate, world, view);
    if i == WHOLE {
        return format!("all of {comp}");
    }
    let f = view.field_name(c, i).or_else(|| {
        let k = candidate.ids.iter().position(|&x| x == c)?;
        candidate.manifest.components[k].fields.get(i as usize).map(|f| f.name.clone())
    });
    format!("{comp}.{}", f.unwrap_or_else(|| i.to_string()))
}

/// The objects system `system` of script `d` would run on now: those carrying the running version `running`'s tag
/// and every component the system binds, each by its name in `running` (a component it doesn't have: no objects).
fn runs_on(d: &Decl, system: &str, running: &Decl, view: &dyn View) -> Vec<ObjectId> {
    let Some(s) = d.manifest.systems.iter().find(|s| s.name == system) else { return Vec::new() };
    let Some(tag) = view.tag_of(running.key.0) else { return Vec::new() };
    let mut bound = Vec::new();
    for (n, _) in &s.bound {
        let Some(k) = running.manifest.components.iter().position(|c| c.name == *n) else { return Vec::new() };
        if running.ids[k] != pe_logic::pose::ID {
            bound.push(running.ids[k]);
        }
    }
    (view.objects().into_iter())
        .filter(|&o| {
            let on = view.components_on(o);
            on.contains(&tag) && bound.iter().all(|c| on.contains(c))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use pe_logic::manifest::{Access, Component, Grain, Stage, System};
    use pe_logic::preview::Change;

    use super::*;

    const OWN_V1: ComponentId = ComponentId(ComponentId::FIRST_USER + 1);
    const OWN_V2: ComponentId = ComponentId(ComponentId::FIRST_USER + 2);
    const TAG: ComponentId = ComponentId(ComponentId::FIRST_USER + 3);
    const T: ComponentId = ComponentId::TRANSFORM;

    /// Objects and their components; the running script [1; 32]'s tag is `TAG`.
    struct Fake(BTreeMap<ObjectId, Vec<ComponentId>>, pe_sim::Registry);

    impl View for Fake {
        fn objects(&self) -> Vec<ObjectId> {
            self.0.keys().copied().collect()
        }
        fn components_on(&self, o: ObjectId) -> Vec<ComponentId> {
            self.0.get(&o).cloned().unwrap_or_default()
        }
        fn tag_of(&self, asset: [u8; 32]) -> Option<ComponentId> {
            (asset == [1; 32]).then_some(TAG)
        }
        fn component_name(&self, _: ComponentId) -> Option<String> {
            None
        }
        fn field_name(&self, _: ComponentId, _: u32) -> Option<String> {
            None
        }
        fn registry(&self) -> &pe_sim::Registry {
            &self.1
        }
    }

    /// Another script's component goes by the id this world has for it, so its writes meet that script's, and one the
    /// world doesn't have meets nothing, never the hierarchy's `Node`.
    #[test]
    fn another_script_s_component_has_its_own_id_in_the_order() {
        let mut m = (*spin(OWN_V1).manifest).clone();
        let mut named = |n: &str| {
            let c = Component { name: n.into(), ..m.components[0].clone() };
            m.components.push(c);
        };
        named("door.Dial");
        named("door.Gone");
        named("door.Lost");
        let own = [pe_sim::ComponentDesc::new(OWN_V2, "Spin", vec![]).unwrap()];
        let ids = ids_of(&m, &own, &[pe_replica::logic::Other { name: "door.Dial".into(), id: TAG, tag: None }]);
        assert_eq!(ids[..3], [OWN_V2, T, TAG]);
        let known = [ComponentId::NODE, OWN_V2, T, TAG];
        assert!(ids[3] != ids[4] && !known.contains(&ids[3]) && !known.contains(&ids[4]), "{ids:?}");
    }

    /// Script [1; 32] with system `spin`, binding its own `Spin` (under `own`) and writing `pe.Transform`'s pos.
    fn spin(own: ComponentId) -> Decl {
        let comp = |n: &str| Component { name: n.into(), size: 4, align: 4, fields: Vec::new() };
        let system = System {
            name: "spin".into(),
            stage: Some(Stage::PrePhysics),
            bound: vec![("Spin".into(), Access::Read), ("pe.Transform".into(), Access::Write)],
            grain: vec![
                Grain::whole(Access::Read),
                Grain {
                    reads: pe_logic::manifest::Fields::none(),
                    writes: pe_logic::manifest::Fields::List(vec![1]),
                    prev: pe_logic::manifest::Fields::none(),
                },
            ],
            ..System::default()
        };
        let manifest = Manifest {
            abi: 1,
            sdk: 3,
            batch_addr: 0,
            batch_cap: 0,
            uses: vec![],
            components: vec![comp("Spin"), comp("pe.Transform")],
            systems: vec![system],
            modes: vec![],
            bytes: Arc::from([]),
        };
        Decl { key: Hash([1; 32]), born: 1, manifest: Arc::new(manifest), ids: vec![own, T], stopped: false }
    }

    fn physics_hide() -> Hide {
        Hide { mine: "spin".into(), other: None, fields: vec![(T, 1)], mine_stands: false }
    }

    fn preview_of(hides: Vec<Hide>, changes: Vec<Change>) -> Preview {
        Preview { hides, changes, ..Default::default() }
    }

    /// A new version of a running script counts the objects it runs on with the running version's tag and component
    /// ids, which a commit re-keys (fable's M1): an object with a body makes the PHYSICS line a warning.
    #[test]
    fn a_new_version_counts_with_the_running_versions_ids() {
        let o = ObjectId::from_u128(7);
        let view = Fake(
            BTreeMap::from([(o, vec![TAG, OWN_V1, T, pe_world::components::ids::RIGID_BODY])]),
            pe_sim::Registry::new(),
        );
        let (running, candidate) = (spin(OWN_V1), spin(OWN_V2));
        let p = preview_of(vec![physics_hide()], vec![]);
        let lines = render(&p, std::slice::from_ref(&running), &candidate, true, 0, &view);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].severity, Severity::Warning, "{lines:?}");
        assert!(lines[0].message.contains("on 1 object(s) with a body now"), "{lines:?}");
        // No body there: a note.
        let view = Fake(BTreeMap::from([(o, vec![TAG, OWN_V1, T])]), pe_sim::Registry::new());
        let lines = render(&p, std::slice::from_ref(&running), &candidate, true, 0, &view);
        assert_eq!(lines[0].severity, Severity::Note, "{lines:?}");
        assert!(lines[0].message.contains("on any object with a body"), "{lines:?}");
    }

    /// A script named `n` with system `run`, which calls `m()` of script `to`, and a method `m`, which does too if `on`.
    fn calling(n: u8, born: u64, to: u8, on: bool) -> Decl {
        use pe_logic::manifest::{Call, Context, Use};
        let call = Call { uses: 0, method: "m".into(), args: vec![], results: vec![] };
        let run = System {
            name: "run".into(),
            stage: Some(Stage::PrePhysics),
            calls: vec![call.clone()],
            ..System::default()
        };
        let calls = if on { vec![call] } else { vec![] };
        let m = System { name: "m".into(), context: Context::Method, calls, ..System::default() };
        let base = spin(OWN_V1);
        let uses = vec![Use { alias: "next".into(), asset: [to; 32] }];
        let manifest = Manifest { uses, systems: vec![run, m], ..(*base.manifest).clone() };
        Decl { key: Hash([n; 32]), born, manifest: Arc::new(manifest), ids: vec![], stopped: false }
    }

    /// A script that would close a circle of calls is an error that names the way round, method by method, whether it
    /// is the youngest or an old one's new version; a call to a method that isn't there is a warning. Scripts that call
    /// each other are no circle while no method comes back.
    #[test]
    fn a_circle_of_calls_is_an_error_and_a_missing_method_a_warning() {
        let a = |n: u8| format!("a:{}", hex(&[n; 32]));
        let world = [calling(1, 0, 2, true), calling(2, 1, 3, true)];
        for born in [u64::MAX, 0] {
            let lines = calls(&world, &calling(3, born, 1, true));
            let ring = format!(
                "circle: this script's run calls {}'s m, which calls {}'s m, which calls this script's m.",
                a(1),
                a(2)
            );
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert!(lines[0].severity == Severity::Error && lines[0].message.contains(&ring), "{lines:?}");
        }
        assert_eq!(calls(&[calling(1, 0, 3, false)], &calling(3, 9, 1, false)), [], "a pair that never goes round");
        // This one's method would bring another script's call back to it.
        let lines = calls(&[calling(1, 0, 3, false)], &calling(3, 9, 1, true));
        let ring = format!("{0}'s run calls this script's m, which calls {0}'s m.", a(1));
        assert!(lines.len() == 1 && lines[0].message.contains(&ring), "{lines:?}");
        let own = calls(&[], &calling(3, 5, 3, false));
        assert!(own[0].message.contains("circle: this script's run calls this script's m."), "{own:?}");
        // A commit's lines carry it, first.
        let (view, own) = (Fake(BTreeMap::new(), pe_sim::Registry::new()), calling(3, 5, 3, false));
        let lines = notes(&own.manifest, vec![OWN_V1, T], own.key, None, &OrderInputs::default(), &view);
        assert!(lines[0].severity == Severity::Error && lines[0].message.contains("in a circle"), "{lines:?}");
        // The world's own circle, elsewhere, isn't this commit's to refuse.
        let world = [calling(1, 0, 2, true), calling(2, 1, 1, true)];
        assert_eq!(calls(&world, &calling(3, 9, 1, false)), []);

        let gone = calls(&[], &calling(3, 9, 1, false));
        assert!(gone[0].severity == Severity::Warning && gone[0].message.contains("isn't running here"), "{gone:?}");
        let mut other = calling(1, 0, 2, false);
        Arc::make_mut(&mut other.manifest).systems[1].results = vec![(pe_logic::manifest::FieldKind::Bool, 1)];
        let differs = calls(&[other.clone()], &calling(3, 9, 1, false));
        assert!(differs[0].message.contains("another result"), "{differs:?}");
        Arc::make_mut(&mut other.manifest).systems.pop();
        let none = calls(&[other], &calling(3, 9, 1, false));
        assert!(none[0].message.contains("no such method"), "{none:?}");
    }

    /// At most CAP lines, warnings first, the notes that change how the rest reads ahead of the other notes, then
    /// "and N more".
    #[test]
    fn the_lines_are_capped_warnings_and_key_notes_first() {
        let view = Fake(BTreeMap::new(), pe_sim::Registry::new());
        let candidate = spin(OWN_V2);
        let other = |k: u8| Hide {
            mine: "spin".into(),
            other: Some((Hash([k; 32]), "x".into())),
            fields: vec![(T, 1)],
            mine_stands: true,
        };
        let change = |k: u8| Change {
            from: Some((Hash([k; 32]), "w".into())),
            to: Some((Hash([k; 32]), "r".into())),
            kind: Kind::Read,
            component: Some(T),
            now: true,
        };
        let p = preview_of((10..13).map(other).collect(), (20..45).map(change).collect());
        let lines = render(&p, &[], &candidate, false, 2, &view);
        assert_eq!(lines.len(), CAP + 1, "{lines:?}");
        assert!(lines[..3].iter().all(|l| l.severity == Severity::Warning), "{lines:?}");
        assert!(lines[3].message.contains("aren't running on this machine"), "{lines:?}");
        assert!(lines[CAP].message.contains("and 9 more"), "3 + 1 + 25 = 29 lines: {lines:?}");
    }
}
