//! The Index (the user's name): the inspector as an artifact
//! (@ticket:primordial-engine/m2-a1-inspector-panel-that-shows-an-object-s-fie; the user's artifacts principle;
//! @coordinator-opus's ruling, option a).
//!
//! - **An object, not a built-in panel.** The Index is a hand-held rod in the world, taken out from the menu's My
//!   Domain page (or the console's `spawn index`) as a copy of the box template, renamed [`INDEX_NAME`], made thin
//!   and gold. It has a body like any spawned object, so it is grabbed, thrown, dropped and seen by everyone as one.
//!   Nothing else marks it: any object named `Index` is an Index, wherever it is (a later instrument's hand-equip
//!   component, or a script on the same object, can replace the name test without rebuilding the object).
//! - **While a local hand holds it** ([`ViewFlags::HELD_LOCAL`]), that hand's pointer is the Index's ray: in VR the
//!   hand's aim, in the window the mouse's ray (the desktop hand). The nearest object the ray meets within [`REACH`]
//!   (by its bounding sphere in the frame view, the simulated pose; the player's own body and hands, the Index itself,
//!   and a sphere the ray starts inside are skipped) is the target.
//! - **Its panel** floats above the holding hand, facing the head, and shows the target's name, short id, creator and
//!   every component with every field, as `world_query` with `fields: ["*"]` returns them (a script's own components
//!   among them). Read-only: nothing here writes. It follows the target live: a worker thread queries it every
//!   [`REFRESH`], off the render thread, as this machine's member with the read scope only. Each session has its own
//!   worker over its own pe-api ([`install`], [`Index::stop`] in the session's stop). What it shows is the
//!   newest accepted state the query reads, so it may be a quarter of a second behind, and it can show a value
//!   that is later rolled back.
//! - Only this machine draws the panel and the ray. The other players see the Index held, and nothing else.

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use glam::DVec3;
use pe_render::menu::{LINK_MARK, MenuPanel, PanelSpec, Ui, UiInput, UiOutput, UiRay, cursor_overlay, ray_overlay};
use pe_render::near::Near;
use pe_render::pose::offset_vec;
use pe_seams::view::{FrameView, ViewFlags};
use pe_seams::world_api::{
    Caller, ConnectionId, DrivenField, Json, ObjRef, ObjectView, Producer, ProducerKind, Query, Schema, SchemaQuery,
    Scope, Selector, WorldApi,
};
use pe_seams::{MemberKey, ObjectId, Pos};

use crate::artifact::Named;

/// The name that makes an object an Index.
pub const INDEX_NAME: &str = pe_world::preset::home::INDEX;
/// Its box's half extents, m: a rod 16 cm long.
pub const INDEX_HALF: [f32; 3] = [0.015, 0.015, 0.08];
/// Its colour, linear RGBA: the skin's gold (violet is the agents').
pub const INDEX_COLOUR: [f32; 4] = [0.85, 0.62, 0.18, 1.0];
/// How far the ray reaches, m at a rig scale of 1.
pub const REACH: f64 = 20.0;
/// How often the worker reads the target again.
pub const REFRESH: Duration = Duration::from_millis(250);
/// How often it looks again whether what a hand holds is an Index.
const FIND_EVERY: Duration = Duration::from_secs(1);
/// How often a stopping worker, and [`Index::stop`] waiting for it, look again.
const STOP_POLL: Duration = Duration::from_millis(25);
/// The panel's lines at most; more are summed up in a last line.
pub const MAX_LINES: usize = 18;
/// The panel's size against a menu panel's (0.36 m wide at scale 1): 0.25 m.
const PANEL_SCALE: f64 = 0.5;
/// Above the hand, m at scale 1.
const ABOVE_HAND: f64 = 0.08;
/// Out to the holding hand's side, m at scale 1 (the right hand's to the right; the window's hand is a right one).
const ASIDE: f64 = 0.17;
/// The id the worker's queries go under.
const CONNECTION: ConnectionId = ConnectionId(u64::MAX - 8);

/// A field's value as one short line: numbers to three decimals at most, lists of numbers spaced, records as
/// `key value` pairs, strings as written.
pub fn value(v: &Json) -> String {
    match v {
        Json::Null => "-".into(),
        Json::Bool(b) => b.to_string(),
        Json::Number(n) => match (n.as_i64(), n.as_u64(), n.as_f64()) {
            (Some(i), ..) => i.to_string(),
            (_, Some(u), _) => u.to_string(),
            (.., Some(f)) => number(f),
            _ => n.to_string(),
        },
        Json::String(s) => s.clone(),
        Json::Array(a) => a.iter().map(value).collect::<Vec<_>>().join(" "),
        // A blob's reference (a name's text, a mesh): its size, not its hash.
        Json::Object(m) if m.len() == 2 && m.contains_key("hash") && m.get("len").is_some_and(Json::is_u64) => {
            format!("blob, {} bytes", m["len"])
        }
        Json::Object(m) => m.iter().map(|(k, v)| format!("{k} {}", value(v))).collect::<Vec<_>>().join(", "),
    }
}

fn number(f: f64) -> String {
    let s = format!("{f:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

/// An id cut to its first eight hex digits.
fn short(id: &str) -> String {
    match id.split_once(':') {
        Some((p, hex)) if hex.len() > 8 => format!("{p}:{}…", &hex[..8]),
        _ => id.into(),
    }
}

/// A component's fields as a query returns them.
type Fields = BTreeMap<String, Json>;

/// How a driven field's line ends (logic.md 3.7; the user's choice): the link mark, the link's name and its script. It
/// says who sets the value, and that a hand edit won't.
fn driven_by(d: &DrivenField) -> String {
    format!("  {LINK_MARK} {} ({})", d.link, short(&d.script))
}

/// The panel's title and lines for one object as the query returned it: who made it, who holds or protects it, the
/// engine's components and their fields, then each script's (the user's D3: "lists an object's scripts
/// by name and shows their data fields"). `scripts` maps a component's key to the script that declares it
/// ([`Types::scripts_of`]); a key not in it is the engine's. A script has no name in the API yet (A4 brings one;
/// @engine-architect), so it is shown by its id, and a script attached with no fields isn't shown.
pub fn rows(o: &ObjectView, scripts: &BTreeMap<String, String>) -> (String, Vec<String>) {
    let mut lines = vec![format!("{} · made by {}", short(&o.id.to_string()), short(&o.creator.to_string()))];
    if let Some(h) = &o.held_by {
        lines.push(format!("held by {}", short(&h.to_string())));
    }
    if let Some(p) = &o.protected_by {
        lines.push(format!("protected by {}", short(&p.to_string())));
    }
    // The link that drives a field of the component `key` names, an engine one or `script`'s own.
    let link = |name: &str, script: Option<&str>, field: &str| {
        let of = script.map_or_else(|| name.to_string(), |s| format!("{name}@{s}"));
        o.driven.iter().find(|d| d.component == of && d.field == field).map(driven_by).unwrap_or_default()
    };
    let component = |lines: &mut Vec<String>, name: &str, script: Option<&str>, fields: &Fields, indent: &str| {
        lines.push(format!("{indent}{name}"));
        if fields.is_empty() {
            lines.push(format!("{indent}  (no fields)"));
        }
        for (f, v) in fields {
            lines.push(format!("{indent}  {f}  {}{}", value(v), link(name, script, f)));
        }
    };
    let mut by_script: BTreeMap<&str, Vec<(&str, &Fields)>> = BTreeMap::new();
    for (key, fields) in &o.components {
        match scripts.get(key) {
            None => component(&mut lines, key.strip_suffix("@engine").unwrap_or(key), None, fields, ""),
            Some(script) => by_script.entry(script).or_default().push((key.split('@').next().unwrap_or(key), fields)),
        }
    }
    // One that isn't running shows even without fields, with where to do something about it.
    for n in &o.scripts_not_running {
        by_script.entry(&n.script).or_default();
    }
    for (script, comps) in by_script {
        lines.push(format!("Script {}", short(script)));
        if let Some(n) = o.scripts_not_running.iter().find(|n| n.script == script) {
            lines.push(format!("  Not running: {}. See Domains, Scripts.", n.why.trim_end_matches('.')));
        }
        for (name, fields) in comps {
            component(&mut lines, name, Some(script), fields, "  ");
        }
    }
    let title = if o.name.is_empty() { "(no name)".to_string() } else { o.name.clone() };
    (title, lines)
}

/// Page `page` (from 0, wrapping) of `lines`: all of them when they fit in [`MAX_LINES`], else [`MAX_LINES`] - 1 of
/// them and a last line saying which page this is and how to turn it.
pub fn paged(lines: &[String], page: usize) -> Vec<String> {
    if lines.len() <= MAX_LINES {
        return lines.to_vec();
    }
    let per = MAX_LINES - 1;
    let pages = lines.len().div_ceil(per);
    let p = page % pages;
    let mut out: Vec<String> = lines[p * per..((p + 1) * per).min(lines.len())].to_vec();
    out.push(format!("page {}/{pages} · next: trigger, or R", p + 1));
    out
}

/// The nearest object a ray from `origin` along `dir` (unit) meets within `reach`, by bounding sphere, and how far
/// along: the player's own body and hands, `skip`, and spheres the ray starts inside are passed over. While the debug
/// markers are shown (`markers`; pe-render's `markers`, render.md 6), an object that draws nothing is picked by its
/// marker too, so the inspector reaches lights, groups and spawn points.
pub fn pick(
    near: &mut Near,
    view: &FrameView,
    origin: Pos,
    dir: DVec3,
    reach: f64,
    skip: ObjectId,
    markers: bool,
) -> Option<(ObjectId, f64)> {
    let mut best: Option<(ObjectId, f64)> = None;
    near.follow(&view.objects);
    for o in near.along(origin, dir, reach).into_iter().filter_map(|id| view.object(id)) {
        if o.id == skip || o.hand_of.is_some() || o.flags.contains(ViewFlags::OWN_BODY) {
            continue;
        }
        // What draws nothing (a collider without a look included) is reached only by its marker, while shown.
        let radius = match (pe_render::markers::kind_of(o).is_some(), markers) {
            (true, true) => o.seen_radius().max(pe_render::markers::MARKER_RADIUS),
            (true, false) => 0.0,
            (false, _) => o.seen_radius(),
        };
        if radius <= 0.0 {
            continue;
        }
        let oc = offset_vec(o.pos - origin);
        let r = f64::from(radius);
        let c2 = oc.length_squared();
        if c2 <= r * r {
            continue;
        }
        let t = oc.dot(dir);
        let d2 = c2 - t * t;
        if t <= 0.0 || d2 > r * r {
            continue;
        }
        let at = t - (r * r - d2).sqrt();
        if at <= reach && best.is_none_or(|b| at < b.1) {
            best = Some((o.id, at));
        }
    }
    best
}

/// The world's component types by name, each with the script that declares it (`None`: the engine's), from
/// `world_schema`'s list, read again only when its version moves.
#[derive(Clone, Debug, Default)]
pub struct Types {
    version: Option<String>,
    by_name: BTreeMap<String, Vec<Option<String>>>,
}

impl Types {
    /// Read the list again if the registry moved since.
    pub fn refresh(&mut self, api: &dyn WorldApi, c: &Caller) {
        let q = SchemaQuery { type_name: None, template: None, since: self.version.clone() };
        if let Ok(Schema::List { version, types, .. }) = api.schema(c, &q) {
            self.by_name.clear();
            for b in types {
                self.by_name.entry(b.name).or_default().push(b.script);
            }
            self.version = Some(version);
        }
    }

    /// Which of `o`'s components are a script's, and whose: a key qualified `Name@a:<hex>` names its script; a bare
    /// key is the one type of that name visible on the object (api.md 4.3). Where the world has more than one, only
    /// one resolves on this object, which `attached(key, script)` says (a query for `key@script`).
    pub fn scripts_of(&self, o: &ObjectView, attached: impl Fn(&str, &str) -> bool) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for key in o.components.keys() {
            if let Some((_, script)) = key.split_once('@') {
                if script.starts_with("a:") {
                    out.insert(key.clone(), script.to_string());
                }
                continue;
            }
            let Some(cands) = self.by_name.get(key) else { continue };
            let scripts: Vec<&String> = cands.iter().flatten().collect();
            let script = match (scripts.as_slice(), cands.len()) {
                ([one], 1) => Some((*one).clone()),
                (many, _) => many.iter().find(|s| attached(key, s)).map(|s| (*s).clone()),
            };
            if let Some(s) = script {
                out.insert(key.clone(), s);
            }
        }
        out
    }
}

/// What the worker last read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shown {
    pub target: Option<ObjectId>,
    pub title: String,
    pub lines: Vec<String>,
}

#[derive(Default)]
struct State {
    indexes: Named,
    target: Option<ObjectId>,
    shown: Shown,
}

/// The worker's handle: which of the held objects are Indexes, and the target's fields as last read.
pub struct Index {
    state: Arc<Mutex<State>>,
    /// Set by [`Index::stop`]: the worker reads nothing more and ends.
    stop: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

/// The current session's worker: a slot, since each session has its own over its own pe-api (app.md 4.1), and a
/// process changes sessions in place (an in-game join). Like the spawner's (spawn.rs).
static INSTALLED: Mutex<Option<Arc<Index>>> = Mutex::new(None);

/// The session's Index worker over `api`, as `member`. It takes the place of any worker installed before, which the
/// caller has stopped ([`uninstall_if`]).
pub fn install(api: Arc<dyn WorldApi>, member: MemberKey) -> Option<Arc<Index>> {
    let l = Index::start(api, member)?;
    *INSTALLED.lock().unwrap_or_else(|e| e.into_inner()) = Some(l.clone());
    Some(l)
}

/// Make `l`, started earlier ([`Index::start`]), the installed worker: the domain this machine travelled to (B2).
pub fn put(l: &Arc<Index>) {
    *INSTALLED.lock().unwrap_or_else(|e| e.into_inner()) = Some(l.clone());
}

/// Takes the installed worker out only if it is `mine`: a session ending leaves another session's in place (in tests
/// an opener and a joiner share one process). `true` if `mine` was the installed one.
pub fn uninstall_if(mine: &Arc<Index>) -> bool {
    let mut slot = INSTALLED.lock().unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_some_and(|l| Arc::ptr_eq(l, mine)) {
        *slot = None;
        true
    } else {
        false
    }
}

/// The worker [`install`] made for the current session, if any.
pub fn installed() -> Option<Arc<Index>> {
    INSTALLED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The worker's caller: this machine's member, the read scope only.
pub fn reader(member: MemberKey) -> Caller {
    Caller {
        connection: CONNECTION,
        principal: "person".into(),
        member: member.into(),
        scopes: [Scope::Read].into_iter().collect(),
        producer: Producer { kind: ProducerKind::Hand, harness: None, principal: None, requested_by: None },
        confirm: false,
    }
}

impl Index {
    /// A worker, not installed (for a test, or a second world).
    pub fn start(api: Arc<dyn WorldApi>, member: MemberKey) -> Option<Arc<Index>> {
        let state = Arc::new(Mutex::new(State::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (st, c, halt) = (state.clone(), reader(member), stop.clone());
        let started = std::thread::Builder::new().name("pe-index".into()).spawn(move || {
            let mut found: Option<Instant> = None;
            let mut types = Types::default();
            // Ends when its session stops it ([`Index::stop`]); the panel reads only the newest result.
            while !halt.load(Ordering::Acquire) {
                let asked = || st.lock().unwrap_or_else(|e| e.into_inner()).indexes.asked;
                if asked() {
                    Named::look(&st, |s| &mut s.indexes, &*api, &c, INDEX_NAME);
                }
                if found.is_none_or(|t| t.elapsed() >= FIND_EVERY) {
                    found = Some(Instant::now());
                    // One held may have been renamed.
                    Named::look(&st, |s| &mut s.indexes, &*api, &c, INDEX_NAME);
                    types.refresh(&*api, &c);
                }
                let target = st.lock().unwrap_or_else(|e| e.into_inner()).target;
                let shown = target.map(|t| read(&*api, &c, t, &types)).unwrap_or_default();
                let mut s = st.lock().unwrap_or_else(|e| e.into_inner());
                // A read for a target since let go of is dropped.
                if s.target == target {
                    s.shown = shown;
                }
                drop(s);
                let next = Instant::now() + REFRESH;
                while Instant::now() < next && !halt.load(Ordering::Acquire) && !asked() {
                    std::thread::sleep(STOP_POLL);
                }
            }
        });
        let worker = match started {
            Ok(h) => h,
            Err(e) => {
                crate::err!("pe-app: the Index won't show anything: its thread didn't start ({e})");
                return None;
            }
        };
        Some(Arc::new(Index { state, stop, worker: Mutex::new(Some(worker)) }))
    }

    /// Stops the worker (its session ending): it reads nothing more, and the read it is in ends within pe-api's wait
    /// for it. Waits up to `within` for the thread; `false` if it was left behind (it then ends by itself, its pe-api
    /// refusing as the session closes).
    pub fn stop(&self, within: Duration) -> bool {
        self.stop.store(true, Ordering::Release);
        let Some(h) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take() else { return true };
        let until = Instant::now() + within;
        while !h.is_finished() {
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(STOP_POLL);
        }
        let _ = h.join();
        true
    }

    /// Those of the objects the local hands hold in `view` that are named [`INDEX_NAME`]. The worker looks at one a hand
    /// has just taken within [`STOP_POLL`].
    pub fn indexes(&self, view: &FrameView) -> HashSet<ObjectId> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).indexes.among(view)
    }

    /// Point the worker at `target` (or at nothing), and get what it last read for it.
    pub fn aim(&self, target: Option<ObjectId>) -> Shown {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.target != target {
            s.target = target;
            s.shown = Shown { target, title: String::new(), lines: vec!["reading…".into()] };
        }
        s.shown.clone()
    }
}

/// The target's fields, as the panel shows them.
pub fn read(api: &dyn WorldApi, c: &Caller, target: ObjectId, types: &Types) -> Shown {
    let id = pe_seams::world_api::ObjectId::from(target).to_string();
    let q = Query {
        select: Some(Selector::Id(ObjRef(id.clone()))),
        // The panel shows every component the object has, whether it is on or not.
        include_disabled: true,
        fields: Some(vec!["*".into()]),
        limit: Some(1),
        ..Default::default()
    };
    match api.query(c, &q) {
        Ok(r) => match r.objects.first() {
            Some(o) => {
                let attached = |key: &str, script: &str| {
                    let q = Query {
                        select: Some(Selector::Id(ObjRef(id.clone()))),
                        fields: Some(vec![format!("{key}@{script}")]),
                        limit: Some(1),
                        ..Default::default()
                    };
                    api.query(c, &q).is_ok_and(|r| r.objects.first().is_some_and(|o| !o.components.is_empty()))
                };
                let (title, lines) = rows(o, &types.scripts_of(o, attached));
                Shown { target: Some(target), title, lines }
            }
            None => Shown { target: Some(target), title: short(&id), lines: vec!["not in the domain any more".into()] },
        },
        Err(e) => {
            Shown { target: Some(target), title: short(&id), lines: vec![format!("can't read it: {}", e.message)] }
        }
    }
}

/// The menu (or nothing) with the Index: its panel, ray and cursor while a local hand holds one.
pub struct IndexUi {
    inner: Option<Box<dyn Ui>>,
    index: Option<Arc<Index>>,
    panel: Option<MenuPanel>,
    /// The page shown, and the target it is of (back to the first page for a new one).
    page: (Option<ObjectId>, usize),
    /// Ids taken as Indexes besides the world's (a staged render's, examples/index_png.rs).
    staged: HashSet<ObjectId>,
    /// The worker given at construction ([`IndexUi::staged`]), kept; otherwise the installed one, looked up each frame
    /// (a session swap installs another).
    fixed: bool,
    near: Near,
}

impl IndexUi {
    /// Over the installed worker ([`install`]); without one the Index shows nothing.
    pub fn new(inner: Option<Box<dyn Ui>>) -> IndexUi {
        IndexUi {
            inner,
            index: None,
            panel: None,
            page: (None, 0),
            staged: HashSet::new(),
            fixed: false,
            near: Near::default(),
        }
    }

    /// Over `index`, also taking `staged` as Indexes: for a render that stages the hold (examples/index_png.rs).
    pub fn staged(inner: Option<Box<dyn Ui>>, index: Arc<Index>, staged: HashSet<ObjectId>) -> IndexUi {
        IndexUi { inner, index: Some(index), panel: None, page: (None, 0), staged, fixed: true, near: Near::default() }
    }
}

impl Ui for IndexUi {
    fn frame(&mut self, input: &UiInput) -> UiOutput {
        let mut out = self.inner.as_mut().map(|u| u.frame(input)).unwrap_or_default();
        if !self.fixed {
            let now = installed();
            if !match (&now, &self.index) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            } {
                // Another session's worker (or none): its world's targets and pages aren't this one's.
                self.panel = None;
                self.page = (None, 0);
                self.index = now;
            }
        }
        let (Some(index), Some(view)) = (&self.index, &input.view) else { return out };
        let Some((id, hand)) = crate::artifact::held(view, &(&index.indexes(view) | &self.staged)) else {
            if self.panel.take().is_some() {
                index.aim(None);
            }
            return out;
        };
        // The hand's pointer; in the window the mouse's ray is the desktop hand's.
        let ray: Option<&UiRay> =
            input.rays.iter().find(|r| r.pointer == hand).or_else(|| input.rays.iter().find(|r| r.pointer == 2));
        let Some(ray) = ray else { return out };
        let reach = REACH * input.scale;
        let markers = pe_render::markers::shown().load(std::sync::atomic::Ordering::Relaxed);
        let hit = pick(&mut self.near, view, ray.origin, ray.dir, reach, id, markers);
        let shown = index.aim(hit.map(|h| h.0));
        // A page turn: the window's R, or in VR the holding hand's trigger (the squeeze holds), which is the Index's.
        let mut turns = input.turns;
        if input.draw_rays && ray.pointer == hand {
            turns += ray.clicks;
            out.took[hand] |= ray.clicks > 0 || ray.pressed;
        }
        if self.page.0 != shown.target {
            self.page = (shown.target, 0);
        }
        self.page.1 += turns as usize;
        let spec = match shown.target {
            None => PanelSpec {
                left: true,
                title: Some(INDEX_NAME.into()),
                buttons: Vec::new(),
                lines: vec!["Point at something".into()],
            },
            Some(_) => PanelSpec {
                left: true,
                title: Some(shown.title),
                buttons: Vec::new(),
                lines: paged(&shown.lines, self.page.1),
            },
        };
        let scale = PANEL_SCALE * input.scale;
        let aside = if hand == 0 { -ASIDE } else { ASIDE };
        let pose = crate::artifact::beside_hand(ray.origin, &input.head, ABOVE_HAND, aside, input.scale);
        let p = self.panel.get_or_insert_with(|| MenuPanel::new(spec.clone(), pose, scale));
        (p.spec, p.pose, p.scale) = (spec, pose, scale);
        out.overlays.push(p.overlay(None, None));
        let eye = input.head.pos;
        let end = ray.at(hit.map_or(reach, |h| h.1));
        if input.draw_rays
            && let Some(o) = ray_overlay(ray.origin, end, eye, 0.002 * input.scale)
        {
            out.overlays.push(o);
        }
        if hit.is_some() {
            out.overlays.push(cursor_overlay(end, eye, 0.015 * input.scale));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::DQuat;
    use pe_render::pose::WorldPose;
    use pe_seams::view::Hand;
    use serde_json::json;

    /// The home's Index and the plane's are the same rod.
    #[test]
    fn the_built_in_index_is_the_spawned_one() {
        let (_, half, [r, g, b]) = pe_world::preset::home::ARTIFACTS[0];
        assert_eq!((half, [r, g, b, 1.0]), (INDEX_HALF, INDEX_COLOUR));
    }

    #[test]
    fn values_read_as_one_short_line() {
        assert_eq!(value(&json!(1.0)), "1");
        assert_eq!(value(&json!(0.80000001)), "0.8");
        assert_eq!(value(&json!(-0.0001)), "0");
        assert_eq!(value(&json!(7)), "7");
        assert_eq!(value(&json!([0.0, 0.8, 1.25])), "0 0.8 1.25");
        assert_eq!(
            value(&json!({"relative_to": "parent", "offset": [0, 0.8, 0]})),
            "offset 0 0.8 0, relative_to parent"
        );
        assert_eq!(value(&json!(null)), "-");
        assert_eq!(value(&json!("Box")), "Box");
        assert_eq!(value(&json!({"hash": "02ab", "len": 3})), "blob, 3 bytes");
    }

    #[test]
    fn an_object_shows_each_component_and_field() {
        let o: ObjectView = serde_json::from_value(json!({
            "id": format!("o:{}", "ab".repeat(16)), "name": "Ball", "version": "v:1",
            "creator": format!("m:{}", "cd".repeat(32)),
            "components": {"Body": {"kind": 1, "mass": 2.4}, "Score": {"points": 3}, "Tag": {}}
        }))
        .unwrap();
        let (title, lines) = rows(&o, &BTreeMap::new());
        assert_eq!(title, "Ball");
        assert_eq!(
            lines,
            [
                "o:abababab… · made by m:cdcdcdcd…",
                "Body",
                "  kind  1",
                "  mass  2.4",
                "Score",
                "  points  3",
                "Tag",
                "  (no fields)"
            ]
        );
    }

    /// D3: the engine's components first, then each script's under its id. A bare name only one script declares is
    /// that script's; one two scripts declare is the attached one's; a qualified key carries its script.
    #[test]
    fn a_scripts_fields_are_listed_under_the_script() {
        let (a, b) = (format!("a:{}", "1a".repeat(32)), format!("a:{}", "2b".repeat(32)));
        let mut types = Types::default();
        types.by_name.insert("Transform".into(), vec![None]);
        types.by_name.insert("Score".into(), vec![Some(a.clone())]);
        types.by_name.insert("Spin".into(), vec![Some(a.clone()), Some(b.clone())]);
        let o: ObjectView = serde_json::from_value(json!({
            "id": format!("o:{}", "ab".repeat(16)), "name": "Bin", "version": "v:1",
            "creator": format!("m:{}", "cd".repeat(32)),
            "components": {
                "Transform": {"scale": [1, 1, 1]},
                "Score": {"points": 3},
                "Spin": {"rate": 0.5},
                format!("Glow@{b}"): {"on": true},
            }
        }))
        .unwrap();
        let scripts = types.scripts_of(&o, |key, script| key == "Spin" && script == b);
        assert_eq!(scripts.get("Score"), Some(&a));
        assert_eq!(scripts.get("Spin"), Some(&b), "the attached one of the two");
        assert_eq!(scripts.get(&format!("Glow@{b}")), Some(&b));
        assert_eq!(scripts.get("Transform"), None);
        let (_, lines) = rows(&o, &scripts);
        assert_eq!(
            lines[1..],
            [
                "Transform",
                "  scale  1 1 1",
                "Script a:1a1a1a1a…",
                "  Score",
                "    points  3",
                "Script a:2b2b2b2b…",
                "  Glow",
                "    on  true",
                "  Spin",
                "    rate  0.5",
            ]
        );
    }

    /// A script that isn't running says why and where to go, also when it has no fields on the object.
    #[test]
    fn a_script_that_isnt_running_says_so() {
        let (a, b) = (format!("a:{}", "ab".repeat(32)), format!("a:{}", "cd".repeat(32)));
        let not = |s: &str, why: &str| json!({"script": s, "since_frame": 0, "why": why});
        let o: ObjectView = serde_json::from_value(json!({
            "id": format!("o:{}", "ab".repeat(16)), "name": "Ball", "version": "v:1",
            "creator": format!("m:{}", "cd".repeat(32)),
            "components": {"Score": {"points": 3}},
            "scripts_not_running": [not(&a, "it is being built"), not(&b, "its build here failed: no.")]
        }))
        .unwrap();
        let (_, lines) = rows(&o, &BTreeMap::from([("Score".to_string(), a)]));
        assert_eq!(
            lines[1..],
            [
                "Script a:abababab…",
                "  Not running: it is being built. See Domains, Scripts.",
                "  Score",
                "    points  3",
                "Script a:cdcdcdcd…",
                "  Not running: its build here failed: no. See Domains, Scripts.",
            ]
        );
    }

    /// A driven field's line ends with the link mark, the link and its script; the other fields' lines are as before.
    #[test]
    fn a_driven_field_names_its_link_and_script() {
        let a = format!("a:{}", "1a".repeat(32));
        let mut types = Types::default();
        types.by_name.insert("Light".into(), vec![None]);
        types.by_name.insert("Dial".into(), vec![Some(a.clone())]);
        let o: ObjectView = serde_json::from_value(json!({
            "id": format!("o:{}", "ab".repeat(16)), "name": "Lamp", "version": "v:1",
            "creator": format!("m:{}", "cd".repeat(32)),
            "components": {"Light": {"intensity": 0.5, "range": 4}, "Dial": {"level": 0.5, "shown": 1}},
            "driven": [
                {"component": "Light", "field": "intensity", "script": a, "link": "glow"},
                {"component": format!("Dial@{a}"), "field": "shown", "script": a, "link": "shows"},
            ]
        }))
        .unwrap();
        let (_, lines) = rows(&o, &types.scripts_of(&o, |_, _| false));
        assert_eq!(
            lines[1..],
            [
                "Light".to_string(),
                format!("  intensity  0.5  {LINK_MARK} glow (a:1a1a1a1a…)"),
                "  range  4".into(),
                "Script a:1a1a1a1a…".into(),
                "  Dial".into(),
                "    level  0.5".into(),
                format!("    shown  1  {LINK_MARK} shows (a:1a1a1a1a…)"),
            ]
        );
    }

    #[test]
    fn long_objects_are_shown_a_page_at_a_time() {
        let lines: Vec<String> = (0..40).map(|i| i.to_string()).collect();
        let per = MAX_LINES - 1;
        let first = paged(&lines, 0);
        assert_eq!(first.len(), MAX_LINES);
        assert_eq!((first[0].as_str(), first[per - 1].clone()), ("0", (per - 1).to_string()));
        assert_eq!(first[per], "page 1/3 · next: trigger, or R");
        let last = paged(&lines, 2);
        assert_eq!(last[0], (2 * per).to_string());
        assert_eq!(last[last.len() - 2], "39");
        assert_eq!(last[last.len() - 1], "page 3/3 · next: trigger, or R");
        assert_eq!(paged(&lines, 3), first, "wraps");
        assert_eq!(paged(&["a".to_string()], 5), ["a"], "one page has no page line");
    }

    fn at(x: f64, y: f64, z: f64) -> Pos {
        Pos::ORIGIN.checked_add(pe_seams::Offset([x, y, z])).unwrap()
    }

    fn obj(n: u128, pos: Pos, radius: f32) -> pe_seams::ViewObject {
        pe_seams::ViewObject {
            id: ObjectId::from_u128(n),
            class: pe_seams::ObjectClass::World,
            pos,
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
            linear_velocity: [0.0; 3],
            angular_velocity: [0.0; 3],
            // A drawn ball, as the presets' are (render.md 6).
            shape: Some(pe_seams::Shape::Sphere { radius }),
            light: None,
            sound: None,
            drawn: Some(pe_seams::Drawn::plain(pe_seams::Shape::Sphere { radius }, radius)),
            face: None,
            file: None,
            radius,
            hand_of: None,
            body_of: None,
            held_by: None,
            grip: None,
            fingers: None,
            flags: ViewFlags::default(),
            version: None,
        }
    }

    fn view(objects: Vec<pe_seams::ViewObject>) -> FrameView {
        FrameView {
            frame: pe_seams::Frame(1),
            domain: pe_seams::DomainId(0),
            sim_time: pe_seams::HostTime::from_millis(0),
            final_frame: None,
            health: pe_seams::Health::Agreed,
            local_rig: pe_seams::RigTransform { pos: Pos::ORIGIN, rotation: [0.0, 0.0, 0.0, 1.0], scale: 1.0 },
            objects: objects.into(),
            effects: vec![],
            retracted: vec![],
            counters: pe_seams::ViewCounters::default(),
            changes: vec![],
            activations: vec![],
            activations_retracted: vec![],
            hits: vec![],
            hits_from: None,
            unlisted_corrections: None,
            heads: vec![],
            places: None,
        }
    }

    /// The ray meets the nearest sphere ahead within reach; behind, beside, too far, the Index itself, a hand, the own
    /// body and a sphere the ray starts in (the floor under the player) are passed over.
    #[test]
    fn the_ray_picks_the_nearest_thing_ahead() {
        let me = MemberKey([7; 32]);
        let mut hand = obj(10, at(0.0, 1.0, -0.5), 0.05);
        hand.hand_of = Some((me, Hand::Right));
        let mut body = obj(11, at(0.0, 1.0, -0.8), 0.3);
        body.flags = ViewFlags::OWN_BODY;
        let objects = vec![
            obj(1, at(0.0, 1.0, -3.0), 0.1),  // ahead, 3 m
            obj(2, at(0.0, 1.0, -2.0), 0.1),  // ahead, 2 m: the nearest
            obj(3, at(0.0, 1.0, 2.0), 0.1),   // behind
            obj(4, at(1.0, 1.0, -2.0), 0.1),  // beside
            obj(5, at(0.0, 1.0, -30.0), 0.1), // past the reach
            obj(6, at(0.0, -0.5, 0.0), 40.0), // the floor, around the origin
            obj(9, at(0.0, 1.0, -1.0), 0.1),  // the Index
            hand,
            body,
        ];
        let v = view(objects);
        let (id, d) =
            pick(&mut Near::default(), &v, at(0.0, 1.0, 0.0), DVec3::NEG_Z, REACH, ObjectId::from_u128(9), false)
                .unwrap();
        assert_eq!(id, ObjectId::from_u128(2));
        assert!((d - 1.9).abs() < 1e-6, "{d}");
        assert_eq!(
            pick(&mut Near::default(), &v, at(0.0, 1.0, 0.0), DVec3::Z, 1.0, ObjectId::NONE, false),
            None,
            "behind, out of a 1 m reach"
        );
    }

    /// Inspector reach (render.md 6, "Debug markers"): an object that draws nothing (a group, a spawn point, a light)
    /// has no bounding sphere of its own, so the ray passes it, until the debug markers are shown; then it is picked
    /// by its marker, ahead of what lies behind it. A collider without a look draws nothing either: with the markers
    /// off the ray passes it too, though it has a radius (@neon-reviewer's Low).
    #[test]
    fn with_the_markers_shown_the_ray_picks_what_draws_nothing() {
        let group = pe_seams::ViewObject { shape: None, drawn: None, ..obj(2, at(0.0, 1.0, -1.5), 0.0) };
        let collider = pe_seams::ViewObject { drawn: None, ..obj(3, at(0.0, 1.0, -2.0), 0.3) };
        // A ball 3 m ahead; a group or spawn point 1.5 m ahead (no shape, no radius); a trigger 2 m ahead.
        let v = view(vec![obj(1, at(0.0, 1.0, -3.0), 0.1), group, collider]);
        let origin = at(0.0, 1.0, 0.0);
        let hit = |markers| {
            pick(&mut Near::default(), &v, origin, DVec3::NEG_Z, REACH, ObjectId::NONE, markers).map(|(id, _)| id)
        };
        assert_eq!(hit(false), Some(ObjectId::from_u128(1)), "markers off: the ray passes what draws nothing");
        assert_eq!(hit(true), Some(ObjectId::from_u128(2)), "markers on: picked by its marker");
        let v = view(vec![
            obj(1, at(0.0, 1.0, -3.0), 0.1),
            pe_seams::ViewObject { drawn: None, ..obj(3, at(0.0, 1.0, -2.0), 0.3) },
        ]);
        let hit = |markers| {
            pick(&mut Near::default(), &v, origin, DVec3::NEG_Z, REACH, ObjectId::NONE, markers).map(|(id, _)| id)
        };
        assert_eq!(hit(true), Some(ObjectId::from_u128(3)), "markers on: the trigger, by its own radius");
    }

    /// Choosing something to edit goes by what is seen: a renderer's bounds, not the solid shape's, and with none solid too.
    #[test]
    fn the_ray_picks_what_is_seen_not_what_is_solid() {
        let look = |radius| pe_seams::Drawn::plain(pe_seams::Shape::Sphere { radius }, radius);
        let bare = |n, z| pe_seams::ViewObject { shape: None, drawn: None, ..obj(n, at(0.0, 1.0, z), 0.0) };
        // 0.2 m off the ray: a solid that would be hit but looks smaller, and behind it a look that isn't solid.
        let small = pe_seams::ViewObject { drawn: Some(look(0.1)), ..obj(1, at(0.0, 1.0, -2.0), 0.5) };
        let ghost = pe_seams::ViewObject { drawn: Some(look(0.5)), ..bare(2, -3.0) };
        let v = view(vec![small, ghost]);
        let hit = pick(&mut Near::default(), &v, at(0.2, 1.0, 0.0), DVec3::NEG_Z, REACH, ObjectId::NONE, false)
            .map(|(id, _)| id);
        assert_eq!(hit, Some(ObjectId::from_u128(2)));
    }

    #[test]
    fn a_index_counts_only_in_a_local_hand() {
        let me = MemberKey([7; 32]);
        let mut left = obj(10, at(-0.2, 1.0, -0.4), 0.05);
        left.hand_of = Some((me, Hand::Left));
        let mut index = obj(9, at(-0.2, 1.0, -0.45), 0.08);
        index.held_by = Some(pe_seams::Holder { member: me, hand: ObjectId::from_u128(10) });
        let indexes: HashSet<ObjectId> = [ObjectId::from_u128(9)].into();
        // Held, but not by this machine's hand: not the player's Index.
        assert_eq!(crate::artifact::held(&view(vec![left.clone(), index.clone()]), &indexes), None);
        index.flags = ViewFlags::HELD_LOCAL;
        assert_eq!(
            crate::artifact::held(&view(vec![left.clone(), index.clone()]), &indexes),
            Some((ObjectId::from_u128(9), 0))
        );
        // Not named Index: nothing.
        assert_eq!(crate::artifact::held(&view(vec![left, index]), &HashSet::new()), None);
    }

    /// Through pe-api on the plane: no Index yet, and the box template read as the panel shows it, every component.
    #[test]
    fn the_worker_reads_an_object_through_the_api() {
        let me = MemberKey([1; 32]);
        let line = pe_seams::LineId(pe_seams::Hash([7; 32]));
        let mut w = pe_world::preset::plane_on(line, 5, pe_world::BlobStore::default(), Pos::ORIGIN);
        w.set_member(me, pe_world::perm::EDITOR);
        w.set_frame(pe_seams::Frame(4));
        let facts =
            crate::api::Facts { world_name: "Plane".into(), line, rate: pe_seams::SimRate::DEFAULT, me: Some(me) };
        let ports = crate::api::Ports::new(w.snapshot(pe_seams::Frame(4)), facts, || {});
        let api = ports.api();
        let c = reader(me);
        let q = Query { select: Some(Selector::Name("Box".into())), ..Default::default() };
        let id = ObjectId::from(api.query(&c, &q).unwrap().objects[0].id);
        let mut types = Types::default();
        types.refresh(&*api, &c);
        assert!(types.version.is_some() && types.by_name.contains_key("Transform"));
        let shown = read(&*api, &c, id, &types);
        assert_eq!((shown.target, shown.title.as_str()), (Some(id), "Box"));
        for want in
            ["Transform", "Body", "Collider", "  grabbable  true", "  size  0.1 0.1 0.1", "  text  blob, 3 bytes"]
        {
            assert!(shown.lines.iter().any(|l| l == want), "{want:?} in {:#?}", shown.lines);
        }
        let gone = read(&*api, &c, ObjectId::from_u128(0xdead), &types);
        assert_eq!(gone.lines, ["not in the domain any more"]);

        // The worker itself: aimed, it reads the target; stopped (its session ending), its thread ends in bound.
        let index = Index::start(api, me).expect("the worker");
        let until = Instant::now() + Duration::from_secs(10);
        while index.aim(Some(id)).title != "Box" {
            assert!(Instant::now() < until, "no read within 10 s");
            std::thread::sleep(Duration::from_millis(10));
        }
        let t = Instant::now();
        // A box in the hand isn't an Index, and what isn't held isn't asked about. (The plane has no Index, so the name
        // looked for here is the box's.)
        let mut held = pe_seams::ViewObject { id, flags: ViewFlags::HELD_LOCAL, ..obj(1, Pos::ORIGIN, 0.1) };
        let names = Mutex::new(Named::default());
        let look = |name: &str| Named::look(&names, |n| n, &*ports.api(), &c, name);
        assert!(names.lock().unwrap().among(&view(vec![held.clone()])).is_empty(), "not looked at yet");
        assert!(names.lock().unwrap().asked);
        look("Box");
        assert_eq!(names.lock().unwrap().among(&view(vec![held.clone()])), [id].into());
        assert!(!names.lock().unwrap().asked, "looked at");
        look(INDEX_NAME);
        assert!(names.lock().unwrap().among(&view(vec![held.clone()])).is_empty());
        look("Box");
        held.flags = ViewFlags::default();
        assert!(names.lock().unwrap().among(&view(vec![held.clone()])).is_empty(), "let go of");
        // The worker looks by itself, soon after a hand has taken something.
        held.flags = ViewFlags::HELD_LOCAL;
        let held = view(vec![held]);
        assert!(index.indexes(&held).is_empty());
        while index.state.lock().unwrap().indexes.asked {
            assert!(Instant::now() < until, "not looked at within 10 s");
            std::thread::sleep(Duration::from_millis(5));
        }

        assert!(index.stop(Duration::from_secs(2)), "the worker ended");
        assert!(t.elapsed() < Duration::from_secs(1), "promptly: {:?}", t.elapsed());
        assert!(index.stop(Duration::ZERO), "a second stop has nothing to wait for");
    }

    #[test]
    fn the_panel_faces_the_head_above_the_hand() {
        let head = WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY };
        let hand = WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY }.moved(DVec3::new(0.0, -0.3, -0.5)).pos;
        let p = crate::artifact::beside_hand(hand, &head, ABOVE_HAND, ASIDE, 1.0);
        let up = offset_vec(p.pos - hand);
        assert!((up - DVec3::new(ASIDE, ABOVE_HAND, 0.0)).length() < 1e-9, "above and to the right: {up:?}");
        let left = crate::artifact::beside_hand(hand, &head, ABOVE_HAND, -ASIDE, 1.0);
        assert!(offset_vec(left.pos - hand).x < 0.0);
        // Its face (+Z) points back at the head, level.
        let face = p.rot * DVec3::Z;
        let back = offset_vec(head.pos - p.pos);
        let back = DVec3::new(back.x, 0.0, back.z).normalize();
        assert!((face - back).length() < 1e-9, "{face:?} vs {back:?}");
    }
}
