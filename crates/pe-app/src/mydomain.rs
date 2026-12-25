//! My Domain's map (design domain-eng d1, 1.5; the user's rulings, 11-27, and C11 "first one"): the
//! dash's My Domain page is a continuous top-down map of the home's floor. Each top-level object is an icon at its
//! x and z; moving an icon moves the object, and an object moved in the world moves its icon. One layout, two views.
//!
//! - **The projection:** the page's square is the floor, [`MAP_SIDE`] m on a side, centred on the home's origin. Up
//!   on the page is ahead (-z, where players face when they arrive), right is +x. An object off the floor sits on the
//!   map's edge.
//! - **Two sources:** in the home session the map reads the live world (its newest snapshot, [`live_items`]);
//!   anywhere else it reads the home's saved content ([`offline_items`]), and a move edits that content
//!   ([`move_offline`]) so the next time the home opens the object is there.
//! - **A move in the home is an edit** ([`move_tx`]): the object's position, relative to the world's origin, at the
//!   map's x and z and a little above the floor, from where it falls and settles (physics on by default).
//!
//! - **Connected domains** (domain browser M2, T1): each domain this machine is connected to in the background has
//!   a tab of its own, listing its top-level objects from its own newest snapshot ([`AwayWorld`]), read-only. Take out
//!   copies the picked one from that replica (`Content::from_world`, which leaves hands and bodies out) into the domain
//!   the player is present in, as Take out from the home does. An object someone else protected, or one under such an
//!   object, isn't copied (world-model.md 7.8; [`copy_blocked_by`] and the snapshot's `protected_by`).
//!
//! The page is drawn by pe-render's `page_map` (a Gnomon `PageView`); [`Screen`] here holds its selection, builds
//! what it shows from the host's [`Page`] and turns its hits into [`Act`]s for the host (crate::menu).

use pe_render::pose::WorldPose;
use pe_seams::world_api::Transaction;
use pe_seams::{ObjectId, Pos};
use pe_world::WorldSnapshot;
use pe_world::components::{ids, shape_kind};
use pe_world::content::Content;
use pe_world::preset::courtyard::on_the_court;
use serde_json::json;

use crate::home::Here;

pub mod index;
mod placement;
pub mod slice;
pub mod spot;

/// The map's side, in metres: the home's floor.
pub const MAP_SIDE: f64 = pe_world::preset::home::HOME_SIDE;
/// How high above the floor a moved object is put down, in metres, before it falls.
pub const DROP_HEIGHT: f64 = 0.3;

/// The head gives horizontal aim. When the player has a body, the rig gives its floor height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TakeOutPose {
    pub head: WorldPose,
    pub floor_y: Option<f64>,
}

/// What an icon shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph {
    Box,
    Sphere,
    Capsule,
    /// A folder (its contents are stored, not played).
    Folder,
    /// Anything else: a group of parts, or an object without a shape.
    Other,
}

/// Which object an icon stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// A root of the running home.
    Live(ObjectId),
    /// An item of the saved content (its index): a top-level one on the map, any on a browsing list.
    Saved(u32),
    /// A top-level object of the saved home by its number in the home's file, which stays the same between saves.
    Kept(u64),
    /// An item of the built-ins (its index in pe-world's `preset::home::starter`), as `Saved`.
    Builtin(u32),
    /// (T1) A root of the connected domain with this id.
    Away(u32, ObjectId),
    /// (Q6) A root on the list of the browse with this id (crate::browsing), by its id there.
    Browsed(u32, u128),
}

/// (T1) A domain this machine is connected to in the background, as My Domain's page reads it: the session's id
/// (`session::Connected::id`), its name, its pe-api state (its newest snapshot), whether its world is in (its join's
/// import ended), and the roots its page leaves out (a home's scenery, [`Service::exclude`]).
#[derive(Clone)]
pub struct AwayWorld {
    pub id: u32,
    pub label: String,
    pub shared: std::sync::Arc<crate::api::ApiShared>,
    pub ready: bool,
    pub exclude: Vec<ObjectId>,
}

/// (T1) The connected domains, kept by the session manager (`session::Kept`), read by every session's page.
pub type AwayWorlds = std::sync::Arc<std::sync::Mutex<Vec<AwayWorld>>>;

/// (T1) A connected domain's tab: its id, its name, whether its world is in, and its icons (none until it is).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AwayTab {
    pub id: u32,
    pub label: String,
    pub ready: bool,
    pub items: Vec<MapItem>,
}

/// (Q6) A domain browsed without joining it (crate::browsing), as its tab shows it: its list's icons, and what its
/// header says while it has none.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BrowseTab {
    pub id: u32,
    pub label: String,
    /// Its roots, once listed.
    pub items: Vec<MapItem>,
    /// The roots its list marks as not placeable (design 6: Take out is off on them, with the reason), and whether each
    /// is one for the files it holds.
    pub unplaceable: Vec<(u128, bool)>,
    /// Why it ended, if it has.
    pub ended: Option<String>,
    /// Its list has come.
    pub listed: bool,
    /// A take-out from it is under way.
    pub taking: bool,
}

impl BrowseTab {
    /// Why its root `r`, called `name`, can't be taken out, if its list says so.
    fn unplaceable(&self, r: u128, name: &str) -> Option<String> {
        let (_, files) = self.unplaceable.iter().find(|(id, _)| *id == r)?;
        let large = || format!("The {name} is too large to take out here");
        Some(if *files { crate::browsing::JOIN_FOR_FILES.into() } else { large() })
    }

    /// The page's view of a browse.
    pub fn of(t: &crate::browsing::Tab) -> BrowseTab {
        use crate::browsing::State;
        let mut b = BrowseTab { id: t.id, label: t.label.clone(), taking: t.taking, ..BrowseTab::default() };
        match &t.state {
            State::Opening => {}
            State::Ended(why) => b.ended = Some(why.clone()),
            State::Listed(roots) => {
                b.listed = true;
                for e in roots {
                    if !e.placeable {
                        b.unplaceable.push((e.id, e.files));
                    }
                    b.items.push(MapItem {
                        key: Key::Browsed(t.id, e.id),
                        name: e.name.clone(),
                        at: [f64::from(e.at_cm[0]) / 100.0, f64::from(e.at_cm[1]) / 100.0],
                        glyph: crate::serve::glyph_of(e.glyph),
                    });
                }
            }
        }
        b
    }
}

/// The built-ins domain's name as players see it: a local, read-only domain that ships with the game, which a player
/// enters as a sandbox that never saves (the user's ruling, 11-28).
pub const BUILTINS: &str = "Built-ins";
/// The label of the home a `--safe-mode` run opens: the courtyard as shipped, never saved.
pub const SAFE_MODE: &str = "My Domain (safe mode)";
/// The label of the same courtyard when the saved home couldn't be read or written, so it opened in its place.
pub const COURTYARD: &str = "Empty courtyard";
/// What a write to the saved home says there.
pub const COURTYARD_NO_WRITES: &str = "My Domain couldn't be opened, so it isn't changed from here";
/// What a write to the saved home says in safe mode.
pub const SAFE_MODE_NO_WRITES: &str = "Safe mode: your own My Domain isn't changed";
/// What the Sessions page calls the built-ins sandbox beside its invite, so a guest isn't surprised that nothing they
/// do there is kept (@gnosarium-ux; @coordinator-opus).
pub const BUILTINS_NOTE: &str = "Built-ins (a sandbox, nothing saves)";

/// The built-ins' icons: every top-level object that ships with the game, in its order.
pub fn builtin_items(builtins: &Content) -> Vec<MapItem> {
    offline_items(builtins)
        .into_iter()
        .map(|i| match i.key {
            Key::Saved(t) => MapItem { key: Key::Builtin(t), ..i },
            _ => i,
        })
        .collect()
}

/// One icon on the map.
#[derive(Clone, Debug, PartialEq)]
pub struct MapItem {
    pub key: Key,
    pub name: String,
    /// x and z relative to the home's origin, in metres.
    pub at: [f64; 2],
    pub glyph: Glyph,
}

/// The page position of `at` (x, z in metres): `u` from the left, `v` from the top, both in 0..1, clamped to the
/// map's edge.
pub fn to_uv(at: [f64; 2]) -> [f32; 2] {
    let u = (at[0] / MAP_SIDE + 0.5).clamp(0.0, 1.0);
    let v = (at[1] / MAP_SIDE + 0.5).clamp(0.0, 1.0);
    [u as f32, v as f32]
}

/// The floor position (x, z in metres) of page position `uv`.
pub fn from_uv(uv: [f32; 2]) -> [f64; 2] {
    let c = |t: f32| (f64::from(t.clamp(0.0, 1.0)) - 0.5) * MAP_SIDE;
    [c(uv[0]), c(uv[1])]
}

fn glyph_of_shape(kind: u32) -> Glyph {
    match kind {
        shape_kind::BOX => Glyph::Box,
        shape_kind::SPHERE => Glyph::Sphere,
        shape_kind::CAPSULE => Glyph::Capsule,
        _ => Glyph::Other,
    }
}

/// The running home's icons: every content root (not the scenery `exclude`, not a member's hand or body), in id order.
pub fn live_items(snap: &WorldSnapshot, exclude: &[ObjectId], origin: Pos) -> Vec<MapItem> {
    snap.content_roots(exclude)
        .into_iter()
        .filter_map(|id| {
            let wt = snap.world_transform(id)?;
            let d = wt.pos - origin;
            let comps = snap.components_on(id);
            let glyph = if comps.contains(&ids::FOLDER) {
                Glyph::Folder
            } else {
                snap.outline(id).map_or(Glyph::Other, |(kind, _)| glyph_of_shape(kind))
            };
            Some(MapItem { key: Key::Live(id), name: snap.name(id).unwrap_or_default(), at: [d.0[0], d.0[2]], glyph })
        })
        .collect()
}

/// The saved home's icons: every top-level item of `content`, in its order.
pub fn offline_items(content: &Content) -> Vec<MapItem> {
    content.tops().filter_map(|t| Some(item_of(Key::Saved(t), content.top_view(t)?))).collect()
}

/// The icon of the saved object `key`.
pub(crate) fn item_of(key: Key, v: pe_world::content::TopView) -> MapItem {
    let glyph = match (v.folder, v.shape) {
        (true, _) => Glyph::Folder,
        (false, Some(k)) => glyph_of_shape(k),
        (false, None) => Glyph::Other,
    };
    MapItem { key, name: v.name, at: [v.pos[0], v.pos[2]], glyph }
}

/// The edit that moves root `id` of the running home to `at` (x, z in metres from the origin), [`DROP_HEIGHT`] above
/// the home's ground at height `ground` ([`ground_of`]).
pub fn move_tx(id: ObjectId, at: [f64; 2], ground: f64) -> Transaction {
    let id = pe_seams::world_api::ObjectId::from(id).to_string();
    let offset = [at[0], ground + DROP_HEIGHT, at[1]];
    serde_json::from_value(json!({"label": "Move in My Domain", "ops": [{
        "op": "set", "id": id, "if_version": "any",
        "fields": {"Transform.position": {"relative_to": "world_origin", "offset": offset}}
    }]}))
    .expect("a move is a transaction")
}

/// The height things stand at in the world `snap` shows, in metres from its origin: its court floor where it has the
/// courtyard's (`World::court_y`, 3.9 m under the platform-top origin in a new home), else the origin. The rule
/// `pe_world::preset::home::ground_y` applies to saved content, so a move and a keep agree (@engine-architect's L1).
pub fn ground_of(snap: &WorldSnapshot) -> f64 {
    snap.court_y().unwrap_or(0.0)
}

/// Moves top-level item `top` of the saved `content` to `at` (x, z in metres), keeping its height, rotation and
/// scale. Returns whether it moved (an index that isn't a top-level item with a transform doesn't).
pub fn move_offline(content: &mut Content, top: u32, at: [f64; 2]) -> bool {
    content.move_top(top, at[0], at[1])
}

/// The icon the player picked, as the map showed it then. A saved object's key can be only its place in the list, and a
/// whole home saved over this one can give its number to another, so a home saved by another instance since can hold
/// another object there (@engine-architect, @design-reviewer).
#[derive(Clone, Debug, PartialEq)]
pub struct Picked {
    pub item: MapItem,
    /// Where the player's own moves of it have asked it to go since it was last seen: being there isn't a change.
    asked: Vec<[f64; 2]>,
}

impl Picked {
    pub fn new(item: MapItem) -> Picked {
        Picked { item, asked: Vec::new() }
    }

    /// Whether `now` is the picked object: its key, and for a saved one its name, glyph and place too (x, z; a home
    /// lowered at its open keeps those). Only those if one was picked before the home's first save as a growing file and
    /// the other is from after it. Two alike at one place are the same to the player.
    pub(crate) fn is(&self, now: &MapItem) -> bool {
        let p = &self.item;
        let renamed = matches!((p.key, now.key), (Key::Saved(_), Key::Kept(_)) | (Key::Kept(_), Key::Saved(_)));
        (now.key == p.key || renamed)
            && (!matches!(p.key, Key::Saved(_) | Key::Kept(_))
                || (now.name == p.name && now.glyph == p.glyph && (now.at == p.at || self.asked.contains(&now.at))))
    }

    /// The picked object in the saved home `content`, if it is still the one the map showed.
    fn found_in(&self, content: &Content) -> Option<u32> {
        let i = offline_items(content).into_iter().find(|i| self.is(i))?;
        match i.key {
            Key::Saved(t) => Some(t),
            _ => None,
        }
    }

    /// The map shows it as `now`: one of its own moves landed, if it is at a place they asked for.
    fn seen(&mut self, now: &MapItem) {
        if let Some(k) = self.asked.iter().position(|a| *a == now.at) {
            self.asked.drain(..=k);
        }
        self.item = now.clone();
    }
}

// ---- the screen (crate::menu's My Domain section) --------------------------------------------------------------

/// The page's buttons (crate::menu's ids for them; below `page_map::ICON_BASE`).
pub mod bid {
    pub const ENTER: u32 = 60;
    pub const TAKE_OUT: u32 = 61;
    pub const KEEP: u32 = 62;
    /// Switches between the My Domain and Built-ins tabs.
    pub const TAB: u32 = 63;
    /// "Add to My Domain" on the Built-ins tab.
    pub const ADD: u32 = 64;
    pub const CLEAR: u32 = 65;

    /// Whether a press is the page's: one of its buttons, or an icon.
    pub fn is_mine(b: u32) -> bool {
        (ENTER..=CLEAR).contains(&b) || b >= pe_render::page_map::ICON_BASE
    }
}

/// What the host shows on the page now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Page {
    /// Whether this machine is in its home: the map then shows the live world, and its moves are edits.
    pub here: bool,
    /// Whether this machine is in the built-ins sandbox.
    pub in_builtins: bool,
    /// Whether this machine is in `--safe-mode`'s courtyard: Enter would only open it again.
    pub in_safe: bool,
    pub items: Vec<MapItem>,
    /// The Built-ins tab's icons ([`builtin_items`]).
    pub builtins: Vec<MapItem>,
    /// The name of the object a hand holds, if any: what "Keep in My Domain" would keep (C9).
    pub holding: Option<String>,
    pub spawned: bool,
    /// What the player may do in the domain this machine is in.
    pub may: crate::may::May,
    /// The last write to the saved home: "…" while it runs, then its result (an act's line comes back at once; a write
    /// away from home runs off the menu's thread and reports here).
    pub status: Option<String>,
    /// (T1) The connected domains' tabs, oldest first.
    pub away: Vec<AwayTab>,
    /// (Q6) The domains browsed without joining them, oldest first.
    pub browse: Vec<BrowseTab>,
}

/// What the player asked for on the page: the host does it.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    /// Go to the home (app.md 4.1a).
    Enter,
    /// Go to the built-ins, a sandbox that never saves.
    EnterBuiltins,
    /// Put this icon's object at x, z.
    Move(Picked, [f64; 2]),
    /// Insert this saved top-level item into the domain this machine is in (C8).
    TakeOut(Picked),
    /// Copy the held object into the saved home (C9).
    Keep,
    /// Insert this built-in into the domain this machine is in (in the home, that adds it to the home).
    TakeOutBuiltin(u32),
    /// Copy this built-in into the saved home: a plain copy that never updates.
    AddBuiltin(u32),
    Clear,
    /// (T1) Insert this root of the connected domain with this id into the domain this machine is in.
    TakeOutFrom(u32, ObjectId),
    /// (Q6) Ask the browse with this id for a copy of this root, and insert it into the domain this machine is in.
    TakeOutBrowsed(u32, u128),
}

/// Which tab the page shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    /// The home: its map, Take out and Keep.
    #[default]
    Home,
    /// The built-ins that ship with the game: Enter (the sandbox), Take out and Add to My Domain.
    Builtins,
    /// (T1) The connected domain with this id: Take out.
    Away(u32),
    /// (Q6) The domain browsed with this id: Take out.
    Browse(u32),
}

/// The page's state: its selection, and the page the Gnomon draws.
pub struct Screen {
    selected: Option<Picked>,
    tab: Tab,
    page: std::sync::Arc<std::sync::Mutex<pe_render::page_map::MapPage>>,
}

impl Default for Screen {
    fn default() -> Self {
        let page = pe_render::page_map::MapPage::new(pe_render::page_map::MapContent::default());
        Screen { selected: None, tab: Tab::Home, page: std::sync::Arc::new(std::sync::Mutex::new(page)) }
    }
}

fn map_glyph(g: Glyph) -> pe_render::page_map::MapGlyph {
    use pe_render::page_map::MapGlyph as M;
    match g {
        Glyph::Box => M::Box,
        Glyph::Sphere => M::Sphere,
        Glyph::Capsule => M::Capsule,
        Glyph::Folder => M::Folder,
        Glyph::Other => M::Other,
    }
}

impl Screen {
    /// The page for the Gnomon (`Gnomon::set_custom`): it shows what [`Screen::show`] last set.
    pub fn view(&self) -> Box<dyn pe_render::gnomon::PageView> {
        Box::new(pe_render::page_map::SharedPage(self.page.clone()))
    }

    pub fn selected(&self) -> Option<Key> {
        self.selected.as_ref().map(|p| p.item.key)
    }

    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// The icons the current tab shows.
    fn items<'p>(&self, p: &'p Page) -> &'p [MapItem] {
        match self.tab {
            Tab::Home => &p.items,
            Tab::Builtins => &p.builtins,
            Tab::Away(id) => p.away.iter().find(|a| a.id == id).map_or(&[], |a| &a.items),
            Tab::Browse(id) => p.browse.iter().find(|b| b.id == id).map_or(&[], |b| &b.items),
        }
    }

    /// (Q6) The browse this tab shows, if it is a browse's.
    pub fn browse_id(&self) -> Option<u32> {
        match self.tab {
            Tab::Browse(id) => Some(id),
            _ => None,
        }
    }

    /// (T1) The tab after the current one: My Domain, Built-ins, each connected domain, (Q6) each browsed domain, then
    /// My Domain again. A tab that has gone counts as the last.
    fn next_tab(&self, p: &Page) -> Tab {
        let tabs: Vec<Tab> = [Tab::Home, Tab::Builtins]
            .into_iter()
            .chain(p.away.iter().map(|a| Tab::Away(a.id)))
            .chain(p.browse.iter().map(|b| Tab::Browse(b.id)))
            .collect();
        let i = tabs.iter().position(|t| *t == self.tab);
        i.and_then(|i| tabs.get(i + 1)).copied().unwrap_or(Tab::Home)
    }

    /// (Q6) Show the browse with this id (the Sessions page's Browse opens it).
    pub fn show_browse(&mut self, id: u32) {
        (self.tab, self.selected) = (Tab::Browse(id), None);
    }

    /// (T1) What the tab button says: the tab it shows next.
    fn tab_label(&self, p: &Page) -> String {
        match self.next_tab(p) {
            Tab::Home => "Show My Domain".into(),
            Tab::Builtins => "Show Built-ins".into(),
            Tab::Away(id) => format!("Show {}", p.away.iter().find(|a| a.id == id).map_or("", |a| a.label.as_str())),
            Tab::Browse(id) => {
                format!("Show {}", p.browse.iter().find(|b| b.id == id).map_or("", |b| b.label.as_str()))
            }
        }
    }

    /// What the page shows for `p`, the selection dropped if its object is gone, or if another is in its place in the
    /// saved home's list ([`Picked`]).
    pub fn content(&mut self, p: &Page) -> pe_render::page_map::MapContent {
        use pe_render::menu::Button;
        // A connected domain's tab whose domain went: back to My Domain.
        if let Tab::Away(id) = self.tab
            && !p.away.iter().any(|a| a.id == id)
        {
            (self.tab, self.selected) = (Tab::Home, None);
        }
        // (Q6) Likewise a browse that has gone (closed, or past its 5 minutes).
        if let Tab::Browse(id) = self.tab
            && !p.browse.iter().any(|b| b.id == id)
        {
            (self.tab, self.selected) = (Tab::Home, None);
        }
        let tab_label = self.tab_label(p);
        let items = self.items(p);
        match self.selected.as_mut().map(|s| (items.iter().find(|i| s.is(i)), s)) {
            Some((Some(now), s)) => s.seen(now),
            Some((None, _)) => self.selected = None,
            None => {}
        }
        let picked = self.selected.is_some();
        let brings = picked && p.may.bring;
        let away_label = match self.tab {
            Tab::Away(id) => p.away.iter().find(|a| a.id == id).map(|a| a.label.clone()).unwrap_or_default(),
            _ => String::new(),
        };
        let ready = |id| p.away.iter().any(|a| a.id == id && a.ready);
        // (Q6) The browse this tab shows, and why the selected root can't be placed, if its list says so.
        let browse = self.browse_id().and_then(|id| p.browse.iter().find(|b| b.id == id));
        let unplaceable = match (browse, self.selected()) {
            (Some(b), Some(Key::Browsed(_, r))) => {
                let picked = items.iter().find(|i| i.key == Key::Browsed(b.id, r));
                picked.and_then(|i| b.unplaceable(r, &i.name))
            }
            _ => None,
        };
        let header = match (self.tab, &p.holding) {
            _ if picked && !p.here && !p.may.bring => crate::may::NO_BRINGING.into(),
            (Tab::Browse(_), _) => match browse {
                Some(b) if b.ended.is_some() => b.ended.clone().unwrap_or_default(),
                Some(b) if !b.listed => format!("{} · browsing · asking for its objects…", b.label),
                Some(b) if b.items.is_empty() => format!("{} · browsing · nothing to take out", b.label),
                // Take out is off on it, and why (design 6; fable's condition 5).
                Some(_) if unplaceable.is_some() => unplaceable.clone().unwrap_or_default(),
                Some(b) => format!("{} · browsing · pick one to take out", b.label),
                None => String::new(),
            },
            (Tab::Away(id), _) if !ready(id) => format!("{away_label} · connecting · its world is still coming in"),
            (Tab::Away(_), _) if items.is_empty() => format!("{away_label} · connected · nothing to take out"),
            (Tab::Away(_), _) => format!("{away_label} · connected · pick one to take out"),
            (Tab::Builtins, _) if p.in_builtins => "You're in Built-ins · changes here aren't saved".to_string(),
            (Tab::Builtins, _) => "Built-ins ship with the game · pick one to take out or add".to_string(),
            (Tab::Home, _) if p.in_safe => "Safe mode · My Domain can be looked at, not changed".to_string(),
            (Tab::Home, _) if items.is_empty() => "My Domain is empty · add objects from Built-ins".to_string(),
            (Tab::Home, _) if p.here => "You're in My Domain · pick an object, then a spot".to_string(),
            (Tab::Home, Some(n)) => format!("Holding {n}"),
            (Tab::Home, None) => "Pick an object, then a spot to move it".to_string(),
        };
        let enable = |b: Button, on: bool| Button { enabled: on, ..b };
        let mut buttons = match self.tab {
            // The tab button names what it shows, not a place to go (@gnosarium-ux's M1); Take out is hidden where it
            // can't apply, in the home (L1).
            Tab::Home => {
                let enter = match (p.here, p.in_safe) {
                    (true, _) => "You're here",
                    (_, true) => "Safe mode",
                    _ => "Enter",
                };
                let mut b = vec![enable(Button::new(bid::ENTER, enter), !p.here && !p.in_safe)];
                if !p.here {
                    b.push(enable(Button::new(bid::TAKE_OUT, "Take out"), brings));
                }
                b.push(enable(Button::new(bid::KEEP, "Keep in My Domain"), !p.here && p.holding.is_some()));
                b.push(Button::new(bid::TAB, &tab_label));
                b
            }
            // (T1) A connected domain: Take out, into the domain this machine is in (the home included).
            Tab::Away(_) => {
                vec![enable(Button::new(bid::TAKE_OUT, "Take out"), brings), Button::new(bid::TAB, &tab_label)]
            }
            // (Q6) A browsed domain: Take out, off on a root that can't be placed and while one is under way.
            Tab::Browse(_) => {
                let on = brings && unplaceable.is_none() && browse.is_some_and(|b| !b.taking && b.ended.is_none());
                vec![enable(Button::new(bid::TAKE_OUT, "Take out"), on), Button::new(bid::TAB, &tab_label)]
            }
            Tab::Builtins => {
                let enter = if p.in_builtins { "You're here" } else { "Enter" };
                let mut b = vec![enable(Button::new(bid::ENTER, enter), !p.in_builtins)];
                // In the home, taking a built-in out is adding it: one button.
                if !p.here {
                    b.push(enable(Button::new(bid::TAKE_OUT, "Take out"), brings));
                }
                b.push(enable(Button::new(bid::ADD, "Add to My Domain"), picked));
                b.push(Button::new(bid::TAB, &tab_label));
                b
            }
        };
        // A guest's takes only what is theirs (crate::spawn).
        let clear = if p.here || !p.may.others { "Clear what I added" } else { "Clear spawned" };
        buttons.push(enable(Button::new(bid::CLEAR, clear), p.here || p.spawned));
        pe_render::page_map::MapContent {
            // Lines name players by key; the page shows their names.
            header: crate::player_name::dress(&header),
            note: None,
            icons: items
                .iter()
                .map(|i| pe_render::page_map::MapIcon {
                    glyph: map_glyph(i.glyph),
                    name: i.name.clone(),
                    uv: to_uv(i.at),
                })
                .collect(),
            catalogue: self.tab == Tab::Builtins,
            selected: self.selected().and_then(|k| items.iter().position(|i| i.key == k)),
            buttons,
        }
    }

    /// Updates the page the Gnomon draws to `p`, with `note` (the last act's result) in place of the header while set.
    pub fn show(&mut self, p: &Page, note: Option<&str>) {
        let mut c = self.content(p);
        c.note = note.map(crate::player_name::dress);
        self.page.lock().unwrap_or_else(|e| e.into_inner()).set(c);
    }

    /// A hit on the page: an icon (de)selects, a spot moves the selection there (not on the Built-ins tab, which is
    /// read-only), the tab button switches tabs, another button asks for its act.
    pub fn hit(&mut self, p: &Page, h: pe_render::gnomon::PageHit) -> Option<Act> {
        use pe_render::gnomon::PageHit;
        use pe_render::page_map::ICON_BASE;
        let builtins = self.tab == Tab::Builtins;
        let away = matches!(self.tab, Tab::Away(_) | Tab::Browse(_));
        match h {
            PageHit::Button(bid::TAB) => {
                self.tab = self.next_tab(p);
                self.selected = None;
                None
            }
            PageHit::Button(b) if b >= ICON_BASE => {
                let item = self.items(p).get((b - ICON_BASE) as usize)?.clone();
                self.selected = (self.selected() != Some(item.key)).then(|| Picked::new(item));
                None
            }
            PageHit::Point(_) if builtins || away => None,
            PageHit::Button(bid::TAKE_OUT) if !p.here && !p.may.bring => None,
            PageHit::Button(bid::TAKE_OUT) if away => match self.selected()? {
                Key::Away(id, o) => Some(Act::TakeOutFrom(id, o)),
                // (Q6) Not on a root the list marks as not placeable, nor while a take-out is under way.
                Key::Browsed(id, r) => {
                    let b = p.browse.iter().find(|b| b.id == id)?;
                    (b.unplaceable(r, "").is_none() && !b.taking && b.ended.is_none())
                        .then_some(Act::TakeOutBrowsed(id, r))
                }
                _ => None,
            },
            PageHit::Button(_) if away => None,
            PageHit::Point(uv) => {
                let at = from_uv([uv[0] as f32, uv[1] as f32]);
                let picked = self.selected.as_mut()?;
                let act = Act::Move(picked.clone(), at);
                if matches!(picked.item.key, Key::Saved(_) | Key::Kept(_)) {
                    picked.asked.push(at);
                }
                Some(act)
            }
            PageHit::Button(bid::ENTER) if builtins => (!p.in_builtins).then_some(Act::EnterBuiltins),
            PageHit::Button(bid::ENTER) => (!p.here && !p.in_safe).then_some(Act::Enter),
            PageHit::Button(bid::TAKE_OUT) if p.here => None,
            PageHit::Button(bid::TAKE_OUT) => match self.selected()? {
                Key::Saved(_) | Key::Kept(_) if !builtins => self.selected.clone().map(Act::TakeOut),
                Key::Builtin(i) if builtins => Some(Act::TakeOutBuiltin(i)),
                _ => None,
            },
            PageHit::Button(bid::CLEAR) if p.here || p.spawned => Some(Act::Clear),
            PageHit::Button(bid::KEEP) if !builtins && !p.here && p.holding.is_some() => Some(Act::Keep),
            PageHit::Button(bid::ADD) if builtins => match self.selected()? {
                Key::Builtin(i) => Some(Act::AddBuiltin(i)),
                _ => None,
            },
            PageHit::Button(_) => None,
        }
    }
}

// ---- the session's service (crate::session installs it; crate::menu's AppHost reads it) -------------------------

/// Why a picked saved object isn't moved or taken out: the home was saved meanwhile, and another is in its place.
const CHANGED: &str = "That object isn't where the map showed it any more; look again";

/// How often the page re-reads the world or the saved home.
const REFRESH: std::time::Duration = std::time::Duration::from_millis(250);

/// How long a domain's list rests after a read that took `took`: [`REFRESH`], or ten times as long as the read if that
/// is longer, so listing a big running home (80 ms for 16,000 objects) never takes more than about a tenth of a core
/// (@engine-architect).
fn rest_after(took: std::time::Duration) -> std::time::Duration {
    REFRESH.max(took * 10)
}

/// A read of the saved home: which state of its file it was, the content, and the content's stamp (a view's revision).
type SavedRead = (Option<crate::home::Mark>, std::sync::Arc<Content>, u64);

/// The saved home as the page shows it, for a session somewhere else. The page's thread draws, so it never waits for a
/// read of the file: a thread of its own reads ([`SavedHome::refresh`]), and what it last read is shown meanwhile.
struct SavedHome {
    store: crate::home::Store,
    /// As last read: read again only when its file changes.
    last: std::sync::Mutex<Option<SavedRead>>,
    /// What the map shows.
    shown: std::sync::Mutex<Shown>,
    /// Why it couldn't be read at the last try, if it couldn't.
    unreadable: std::sync::Mutex<Option<String>>,
    reader: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

/// Where the saved home's icons come from.
#[derive(Default)]
enum Shown {
    /// Nothing was read yet.
    #[default]
    Unread,
    /// The store's list ([`crate::home::Store::icons`]), which each save changes by what it saved.
    Listed,
    /// The home read whole, since its file is in the old form or damaged, or there is none; and its icons.
    Read(std::sync::Arc<Content>, Vec<MapItem>),
}

impl SavedHome {
    /// Brings what the map shows to the home as its file is now. A growing file costs what was added to it. Gives the
    /// content where that was read whole.
    fn look(&self, fresh: bool) -> Option<std::sync::Arc<Content>> {
        let listed = || {
            let yes = matches!(self.store.listed(), Ok(true));
            if yes {
                *self.shown.lock().unwrap_or_else(|e| e.into_inner()) = Shown::Listed;
                *self.unreadable.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
            yes
        };
        if listed() {
            return None;
        }
        let (content, _, why) = self.read(fresh);
        if why.is_none() && listed() {
            // From here on the list is enough.
            *self.last.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return None;
        }
        let mut shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
        let same = matches!(&*shown, Shown::Read(c, _) if std::sync::Arc::ptr_eq(c, &content));
        if why.is_none() && !same {
            let items = offline_items(&content);
            *shown = Shown::Read(content.clone(), items);
        }
        Some(content)
    }

    /// Why the home couldn't be read when it was last looked at, if it couldn't.
    fn unread(&self) -> Option<String> {
        self.unreadable.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Reads it on a thread of its own, unless one is reading already.
    fn refresh(self: &std::sync::Arc<Self>) {
        let mut reader = self.reader.lock().unwrap_or_else(|e| e.into_inner());
        if reader.as_ref().is_none_or(|t| t.is_finished()) {
            let me = self.clone();
            let read = move || drop(me.look(false));
            *reader = std::thread::Builder::new().name("pe-mydomain-read".into()).spawn(read).ok();
        }
    }

    /// The saved home whole, for a domain's list (`index`) and for a home that isn't listed: read without writing
    /// ([`crate::home::Store::peek`]) and kept until its file changes, so a refresh costs a look at the file, not a
    /// decode (@shader-reviewer's M2). A read that fails isn't kept: the last one
    /// that worked shows meanwhile, the page says so, and the next refresh tries again, or finds the kept file back
    /// (@design-reviewer).
    ///
    /// With a hash of its bytes, taken when it is read (a saved view's [`index::Rev`]), and why the file couldn't be read
    /// just now, if it couldn't. `fresh`, for a pick's check, reads the file again where only its time says that it is the
    /// same: two writes within one tick of the file clock have one time (@neon-reviewer).
    fn read(&self, fresh: bool) -> (std::sync::Arc<Content>, u64, Option<String>) {
        use crate::home::Mark;
        let mut c = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let now = self.store.mark();
        let same = c.as_ref().is_some_and(|(at, _, _)| at.is_some() && *at == now);
        let mut why = None;
        if !same || (fresh && !matches!(now, Some(Mark::Pieces(_)))) {
            match self.store.peek() {
                Ok((at, content)) => {
                    let stamp = index::stamp(content.encode());
                    *c = Some((at, std::sync::Arc::new(content), stamp));
                }
                // Another build saved it, and this one can't read it (`crate::home::Refused`): what was shown before isn't
                // this home any more, and another try won't help.
                Err(e) if crate::home::refusal(&e).is_some() => {
                    *c = None;
                    *self.shown.lock().unwrap_or_else(|e| e.into_inner()) = Shown::Read(Default::default(), Vec::new());
                    why = Some(format!("My Domain can't be shown: {e}"));
                }
                Err(e) => why = Some(format!("My Domain couldn't be read just now: {e}")),
            }
        }
        self.unreadable.lock().unwrap_or_else(|e| e.into_inner()).clone_from(&why);
        let (content, stamp) = c.as_ref().map(|(_, s, h)| (s.clone(), *h)).unwrap_or_default();
        (content, stamp, why)
    }
}

/// My Domain for the session running now: whether it is the home, the home's files, and the session's newest
/// snapshots (for the live map and a take-out's layouts).
pub struct Service {
    here: bool,
    /// Whether this session is the built-ins sandbox.
    in_builtins: bool,
    /// Whether this session is safe mode's courtyard.
    in_safe: bool,
    /// Why the saved home is read here, never written: a run in safe mode (`--safe-mode`), or the courtyard that opened
    /// in place of a home that couldn't be read.
    read_only: Option<&'static str>,
    /// The built-ins (pe-world's `preset::home::starter`) and their icons.
    builtins: Content,
    builtin_items: Vec<MapItem>,
    store: crate::home::Store,
    shared: std::sync::Arc<crate::api::ApiShared>,
    /// The home's fixed scenery, never on the map (empty elsewhere).
    exclude: Vec<ObjectId>,
    /// This machine's member, whose held object "Keep" keeps.
    me: Option<pe_seams::MemberKey>,
    cache: std::sync::Mutex<Option<(std::time::Instant, Vec<MapItem>)>>,
    saved: std::sync::Arc<SavedHome>,
    /// (The domain browsing services) This service's number, unique in the process: half of a live view's
    /// [`index::Rev`].
    serial: u64,
    /// The newest [`index::View`] of each domain asked for.
    views: std::sync::Mutex<Vec<Listing>>,
    /// What [`Page::status`] says.
    status: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    /// (T1) The connected domains (the session manager's list).
    away: AwayWorlds,
    /// A standing warning, shown when there's no status (the home session runs unsaved).
    warning: std::sync::Mutex<Option<String>>,
    /// What is worth knowing here all the time, shown when there's nothing else to say.
    note: std::sync::Mutex<Option<String>>,
    /// The one write to the saved home that may be running (off the menu's thread; @shader-reviewer's M2).
    writer: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    show_clear: std::sync::atomic::AtomicBool,
    /// This session's own spawner, which its changes go through whichever session is present by then.
    spawner: std::sync::OnceLock<std::sync::Arc<crate::spawn::Spawner>>,
    scripts: std::sync::OnceLock<std::sync::Arc<crate::script_list::Scripts>>,
}

static INSTALLED: std::sync::Mutex<Option<std::sync::Arc<Service>>> = std::sync::Mutex::new(None);

/// Make `s` the current session's service.
pub fn install(s: Service) -> std::sync::Arc<Service> {
    let s = std::sync::Arc::new(s);
    *INSTALLED.lock().unwrap_or_else(|e| e.into_inner()) = Some(s.clone());
    s
}

/// Make `s`, made earlier, the current session's service: the domain this machine travelled to (B2).
pub fn put(s: &std::sync::Arc<Service>) {
    *INSTALLED.lock().unwrap_or_else(|e| e.into_inner()) = Some(s.clone());
}

/// Remove `mine` if it is still the current one (a test's two sessions in one process each remove their own).
pub fn uninstall_if(mine: &std::sync::Arc<Service>) {
    let mut slot = INSTALLED.lock().unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_some_and(|s| std::sync::Arc::ptr_eq(s, mine)) {
        *slot = None;
    }
}

/// The current session's service, if any.
pub fn installed() -> Option<std::sync::Arc<Service>> {
    INSTALLED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

impl Service {
    pub fn new(
        here: bool,
        store: crate::home::Store,
        shared: std::sync::Arc<crate::api::ApiShared>,
        exclude: Vec<ObjectId>,
        me: Option<pe_seams::MemberKey>,
    ) -> Service {
        let builtins = pe_world::preset::home::starter();
        let builtin_items = builtin_items(&builtins);
        // What is kept or moved from here goes into a home that isn't running.
        let store = store.remembering();
        let saved = std::sync::Arc::new(SavedHome {
            store: store.clone(),
            last: Default::default(),
            shown: Default::default(),
            unreadable: Default::default(),
            reader: Default::default(),
        });
        Service {
            here,
            in_builtins: false,
            in_safe: false,
            read_only: None,
            builtins,
            builtin_items,
            store,
            shared,
            exclude,
            me,
            cache: std::sync::Mutex::new(None),
            saved,
            serial: SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            views: std::sync::Mutex::default(),
            status: std::sync::Arc::default(),
            away: AwayWorlds::default(),
            warning: std::sync::Mutex::new(None),
            note: std::sync::Mutex::new(None),
            writer: std::sync::Mutex::new(None),
            show_clear: std::sync::atomic::AtomicBool::new(false),
            spawner: std::sync::OnceLock::new(),
            scripts: std::sync::OnceLock::new(),
        }
    }

    /// This machine's member in its session, if it is one.
    pub fn me(&self) -> Option<pe_seams::MemberKey> {
        self.me
    }

    /// Its changes go through `s`, its own session's spawner. Without one it takes no changes.
    pub fn use_spawner(&self, s: std::sync::Arc<crate::spawn::Spawner>) {
        let _ = self.spawner.set(s);
    }

    /// The menu's pages read its scripts, and change them, through `s`: its own session's.
    pub fn use_scripts(&self, s: std::sync::Arc<crate::script_list::Scripts>) {
        let _ = self.scripts.set(s);
    }

    /// This session's scripts, and whether they are held back (their `switch`, [`crate::held`]).
    pub fn scripts(&self) -> Option<&std::sync::Arc<crate::script_list::Scripts>> {
        self.scripts.get()
    }

    /// The last result of its session's changes ([`crate::spawn::Spawner::status`]).
    pub fn change_status(&self) -> Option<String> {
        self.spawner.get()?.status()
    }

    /// The first object this machine's hands hold, if any.
    fn held(&self, snap: &WorldSnapshot) -> Option<ObjectId> {
        snap.held_by_member(self.me?, snap.frame()).into_iter().next()
    }

    /// The store of the domain this machine is in: where a file brought in puts its bytes (crate::media).
    pub fn blobs(&self) -> pe_world::BlobStore {
        self.snapshot().blob_store().clone()
    }

    fn snapshot(&self) -> std::sync::Arc<WorldSnapshot> {
        self.shared.wait_newer(0, std::time::Duration::ZERO).1
    }

    /// Shows `line` on the page whenever no act's result is showing (the session's lasting state, such as a home
    /// that isn't being saved); `None` once it is over.
    pub fn warn(&self, line: Option<String>) {
        *self.warning.lock().unwrap_or_else(|e| e.into_inner()) = line;
    }

    /// Shows `line` on the page whenever neither an act's result nor a [`Service::warn`] is showing; `None` once it no
    /// longer holds.
    pub fn note(&self, line: Option<String>) {
        *self.note.lock().unwrap_or_else(|e| e.into_inner()) = line;
    }

    /// Whether this session is the built-ins sandbox.
    /// Whether this page's session is the player's home (its page reads and moves the running home).
    pub fn is_home(&self) -> bool {
        self.here
    }

    /// Same state as the Inventory page, without reading its contents.
    pub fn is_safe_courtyard(&self) -> bool {
        self.in_safe
    }

    pub fn is_builtins(&self) -> bool {
        self.in_builtins
    }

    /// The service of the built-ins sandbox.
    pub fn in_builtins(self) -> Service {
        Service { in_builtins: true, ..self }
    }

    /// The service of `--safe-mode`'s courtyard.
    pub fn in_safe_courtyard(self) -> Service {
        Service { in_safe: true, ..self }
    }

    /// The service of a `--safe-mode` run: it refuses every write to the saved home. Taking an object out of it is a
    /// copy, so that still works.
    pub fn in_safe_mode(self) -> Service {
        Service { read_only: Some(SAFE_MODE_NO_WRITES), ..self }
    }

    /// The service of the courtyard that opened because the saved home couldn't: that home is never written from it.
    /// Enter stays on, since it tries the home again.
    pub fn in_place_of_the_home(self) -> Service {
        Service { read_only: Some(COURTYARD_NO_WRITES), ..self }
    }

    /// The roots this page leaves out: a home's scenery (the floor and the rest of the plane), never taken out.
    pub fn exclude(&self) -> &[ObjectId] {
        &self.exclude
    }

    /// (T1) This page's connected domains: the session manager's list.
    pub fn with_away(self, away: AwayWorlds) -> Service {
        Service { away, ..self }
    }

    /// (T1) The connected domains' tabs: each one's roots from its newest snapshot.
    fn away_tabs(&self) -> Vec<AwayTab> {
        let away = self.away.lock().unwrap_or_else(|e| e.into_inner()).clone();
        away.into_iter()
            .map(|a| {
                if !a.ready {
                    return AwayTab { id: a.id, label: a.label, ready: false, items: Vec::new() };
                }
                let snap = a.shared.wait_newer(0, std::time::Duration::ZERO).1;
                let items = live_items(&snap, &a.exclude, Pos::ORIGIN)
                    .into_iter()
                    .filter_map(|i| match i.key {
                        Key::Live(o) => Some(MapItem { key: Key::Away(a.id, o), ..i }),
                        _ => None,
                    })
                    .collect();
                AwayTab { id: a.id, label: a.label, ready: true, items }
            })
            .collect()
    }

    /// (T1) Take out `o` of the connected domain `id`: its copy from that domain's newest snapshot, refused while that
    /// domain's world is still coming in, for a root its page leaves out (a home's scenery, so a stale page can't ask
    /// for one), and for an object someone else protected or one under it; as the change that inserts it into the
    /// domain this machine is in, with its name and [`kept_back_note`].
    fn take_out_from(&self, id: u32, o: ObjectId, head: Option<TakeOutPose>) -> Result<(String, Transaction), String> {
        let away = self.away.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let a = away.into_iter().find(|a| a.id == id).ok_or("That domain isn't connected any more")?;
        if !a.ready {
            return Err(format!("{}'s world is still coming in", a.label));
        }
        let there = a.shared.wait_newer(0, std::time::Duration::ZERO).1;
        if !there.exists(o) {
            return Err("That object isn't there any more".into());
        }
        let name = there.name(o).unwrap_or_else(|| "The object".into());
        let mut root = o;
        while let Some(p) = there.parent(root) {
            root = p;
        }
        if a.exclude.contains(&root) {
            return Err(format!("{name} is part of {}'s ground and can't be taken out", a.label));
        }
        if let Some(owner) = there.protected_by(o).filter(|owner| Some(*owner) != self.me) {
            return Err(format!(
                "{name} is protected by {}: only they can take out a copy of it",
                crate::leave::player(owner)
            ));
        }
        let piece = there.object_content(o, Pos::ORIGIN, self.me).map_err(|e| no_copy(&name, "taken out", &e))?;
        if let Some(why) = copy_refused(&piece, self.me, &name, "take out") {
            return Err(why);
        }
        let snap = self.snapshot();
        let parent = (!self.here && self.has_spawned(&snap)).then_some(crate::spawn::SPAWNED);
        let tx = take_out_tx(&piece, 0, &snap, parent, head, self.me)
            .ok_or_else(|| format!("{name} can't be taken out: it has no place here"))?;
        Ok((name + &kept_back_note(&piece), tx))
    }

    /// Runs `write` (a change to the saved home) on its own thread, one at a time; its result goes to
    /// [`Page::status`]. The line for the page now.
    fn write(
        &self,
        what: &str,
        write: impl FnOnce(&crate::home::Store) -> Result<String, String> + Send + 'static,
    ) -> Result<String, String> {
        if let Some(why) = self.read_only {
            return Err(why.into());
        }
        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if w.as_ref().is_some_and(|t| !t.is_finished()) {
            return Err("Still saving My Domain; try again in a moment".into());
        }
        let line = format!("{what}…");
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = Some(line.clone());
        let (store, status, saved) = (self.store.clone(), self.status.clone(), self.saved.clone());
        let t = std::thread::Builder::new().name("pe-mydomain-write".into()).spawn(move || {
            // One writer of the home at a time (crate::home::LOCK): another instance's home session saves over
            // anything written here.
            let done = match store.try_lock() {
                Ok(Some(_lock)) => write(&store).unwrap_or_else(|e| e),
                Ok(None) => format!("My Domain wasn't changed: {}", crate::home::LOCKED),
                Err(e) => format!("My Domain wasn't saved: {e}"),
            };
            let done = if store.was_mended() { format!("{done}. {}", crate::session::MENDED) } else { done };
            // The map shows it by the time the line says so.
            saved.look(false);
            *status.lock().unwrap_or_else(|e| e.into_inner()) = Some(done);
        });
        *w = Some(t.map_err(|e| format!("My Domain wasn't saved: {e}"))?);
        Ok(line)
    }

    /// Waits for a write to the saved home that is still running (the session's stop).
    pub fn finish(&self) {
        if let Some(t) = self.writer.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = t.join();
        }
    }

    fn forget(&self) {
        *self.cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// The page now: the live home's roots while here, else the saved home's as last read ([`SavedHome`]); re-read at most
    /// every [`REFRESH`].
    pub fn page(&self) -> Page {
        let snap = self.snapshot();
        let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let fresh = c.as_ref().is_some_and(|(at, _)| at.elapsed() < REFRESH);
        if !fresh {
            let items = if self.here {
                live_items(&snap, &self.exclude, Pos::ORIGIN)
            } else {
                self.saved.refresh();
                Vec::new()
            };
            *c = Some((std::time::Instant::now(), items));
        }
        let holding = if self.here {
            None
        } else {
            self.held(&snap).map(|id| snap.name(id).unwrap_or_else(|| "an object".into()))
        };
        let mut reading = false;
        let items = if self.here {
            c.as_ref().map(|(_, i)| i.clone()).unwrap_or_default()
        } else {
            match &*self.saved.shown.lock().unwrap_or_else(|e| e.into_inner()) {
                Shown::Unread => {
                    reading = true;
                    Vec::new()
                }
                Shown::Listed => self.store.icons(),
                Shown::Read(_, items) => items.clone(),
            }
        };
        let status = self.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let status = status
            .or_else(|| {
                if self.show_clear.load(std::sync::atomic::Ordering::Relaxed) {
                    self.spawner.get()?.clear_status()
                } else {
                    None
                }
            })
            .or_else(|| self.saved.unreadable.lock().unwrap_or_else(|e| e.into_inner()).clone())
            .or_else(|| self.warning.lock().unwrap_or_else(|e| e.into_inner()).clone())
            .or_else(|| self.note.lock().unwrap_or_else(|e| e.into_inner()).clone())
            .or_else(|| reading.then(|| "Reading My Domain…".into()));
        Page {
            here: self.here,
            in_builtins: self.in_builtins,
            in_safe: self.in_safe,
            items,
            builtins: self.builtin_items.clone(),
            holding,
            spawned: !self.here && self.has_spawned(&snap),
            may: crate::may::May::here(self.me),
            status,
            away: self.away_tabs(),
            browse: crate::browsing::installed()
                .map_or_else(Vec::new, |b| b.tabs().iter().map(BrowseTab::of).collect()),
        }
    }

    /// [`Self::page`] as it is now, waiting for its read.
    #[cfg(test)]
    pub(crate) fn page_now(&self) -> Page {
        self.page();
        if let Some(t) = self.saved.reader.lock().unwrap().take() {
            t.join().unwrap();
        }
        self.page()
    }

    /// (Q6) Insert `piece`, a browsed root's copy named `name`, into the domain this machine is in (T1's path), unless
    /// someone else protected it: its line, which the page shows too.
    pub fn insert_copy(&self, name: &str, piece: &Content, head: Option<TakeOutPose>) -> String {
        let line = match copy_refused(piece, self.me, name, "take out") {
            Some(why) => why,
            None => self.insert_made("Taking out", name, piece, head).unwrap_or_else(|e| e),
        };
        self.say(line.clone());
        line
    }

    /// Insert `piece`, one object made on this machine (an import), into this session's domain, in front of the
    /// player ([`crate::files::Here`] checks that they are still in it): its line, "`doing` `name`…" once the change is
    /// queued. The spawner's status then follows that change by the same words ([`crate::spawn::Spawner::status`]). An
    /// error when nothing was queued.
    pub fn insert_made(
        &self,
        doing: &str,
        name: &str,
        piece: &Content,
        head: Option<TakeOutPose>,
    ) -> Result<String, String> {
        let snap = self.snapshot();
        let parent = (!self.here && self.has_spawned(&snap)).then_some(crate::spawn::SPAWNED);
        let tx = take_out_tx(piece, 0, &snap, parent, head, self.me)
            .ok_or_else(|| format!("{name}: it has no place here"))?;
        let what = format!("{doing} {name}");
        self.queue(what.clone(), tx, self.here).ok_or_else(|| format!("{what}: this session takes no changes"))
    }

    /// A copy of the object `id` belongs to, for a file: the whole top-level object, however small the part named, with
    /// its name. Refused as Keep refuses it, and for this domain's own ground and settings.
    pub fn copy_of(&self, id: ObjectId) -> Result<(String, Content), String> {
        let snap = self.snapshot();
        let mut top = id;
        while let Some(up) = snap.parent(top) {
            top = up;
        }
        let name = snap.name(top).filter(|n| !n.is_empty()).unwrap_or_else(|| "The object".into());
        // The domain's own ground and settings, and players' hands and bodies, are never content.
        if !snap.content_roots(&self.exclude).contains(&top) {
            return Err(format!("{name} is part of the domain itself, or a player's"));
        }
        // The plane keeps what is spawned in a folder, and a copy is made of a top-level object alone so far.
        if top != id && name == crate::spawn::SPAWNED.trim_start_matches('/') {
            return Err("objects can't be saved from the test plane yet".into());
        }
        let piece = snap.content(&[top], Pos::ORIGIN, self.me).map_err(|e| no_copy(&name, "copied", &e))?;
        match copy_refused(&piece, self.me, &name, "save") {
            Some(why) => Err(why),
            None => Ok((name, piece)),
        }
    }

    /// Shows `line` as the page's last result.
    pub fn say(&self, line: String) {
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = Some(line);
        self.forget();
    }

    /// Queues `tx` as `what`: added to the home while here (`add_home`), else a change to the domain this machine is in.
    /// Its line, or `None` when this session takes no changes.
    fn queue(&self, what: String, tx: Transaction, add_home: bool) -> Option<String> {
        use crate::spawn::Job;
        let job = if add_home { Job::AddHome(what.clone(), tx) } else { Job::Tx(what.clone(), tx) };
        self.spawner.get().is_some_and(|s| s.ask(job)).then(|| format!("{what}…"))
    }

    /// Do `act` (all but Enter, which is the session manager's). Take out uses the player's head pose for placement.
    pub fn act(&self, act: Act, head: Option<TakeOutPose>) -> String {
        use crate::spawn::Job;
        let add_home = self.here && matches!(act, Act::AddBuiltin(_) | Act::TakeOutBuiltin(_) | Act::TakeOutFrom(..));
        let queue = |what: String, tx: Transaction| {
            let job = if add_home { Job::AddHome(what.clone(), tx) } else { Job::Tx(what.clone(), tx) };
            match self.spawner.get() {
                Some(s) if s.ask(job) => format!("{what}…"),
                _ => format!("{what}: this session takes no changes"),
            }
        };
        self.show_clear.store(false, std::sync::atomic::Ordering::Relaxed);
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let r = match act {
            Act::Enter | Act::EnterBuiltins => Err("Enter is the session manager's".to_string()),
            Act::Clear => {
                let job = if self.here { Job::ClearHome } else { Job::Clear };
                if self.spawner.get().is_some_and(|s| s.ask(job)) {
                    self.show_clear.store(true, std::sync::atomic::Ordering::Relaxed);
                    Ok("Clearing…".into())
                } else {
                    Err("Clear: this session takes no changes".into())
                }
            }
            Act::Move(picked, at) => match picked.item.key {
                Key::Live(id) if self.here => Ok(queue("Move".into(), move_tx(id, at, ground_of(&self.snapshot())))),
                Key::Saved(_) | Key::Kept(_) if !self.here => self.write("Moving", move |store| {
                    let unread = |e| format!("My Domain couldn't be read: {e}");
                    // The object must still be the one the player picked (pe-review-astra's area 07, 1), or the move
                    // would land on another.
                    let moved = match store.current().map_err(unread)? {
                        Here::Listed => {
                            let n = store.find(&picked).map_err(unread)?.ok_or(CHANGED)?;
                            store.move_top(n, at)
                        }
                        Here::Read(mut home) => {
                            let i = picked.found_in(&home).ok_or(CHANGED)?;
                            if move_offline(&mut home, i, at) { store.save(&home).map(|()| true) } else { Ok(false) }
                        }
                    };
                    if !moved.map_err(|e| format!("My Domain wasn't saved: {e}"))? {
                        return Err("That object has no place to move".into());
                    }
                    Ok("Moved in My Domain".into())
                }),
                _ => Err("That object isn't on this map any more".into()),
            },
            Act::TakeOut(picked) if !self.here => {
                let unread = |e| format!("My Domain couldn't be read just now: {e}");
                let found = match self.saved.look(true) {
                    // An empty home, when it couldn't be read and nothing of it is kept.
                    Some(home) => match (picked.found_in(&home), self.saved.unread()) {
                        (Some(i), _) => Ok((home, i)),
                        (None, Some(why)) => Err(why),
                        (None, None) => Err(CHANGED.into()),
                    },
                    None => (self.store.find(&picked))
                        .and_then(|n| n.map(|n| self.store.part(n, self.me)).transpose())
                        .map_err(unread)
                        .and_then(|part| Ok((std::sync::Arc::new(part.ok_or(CHANGED)?), 0))),
                };
                match found {
                    Ok((saved, i)) => self.take_out_saved(&saved, i, head),
                    Err(why) => {
                        self.say(why.clone());
                        Err(why)
                    }
                }
            }
            Act::TakeOut(_) => Err("You're in My Domain: everything here is already out".into()),
            Act::Keep if !self.here => {
                let snap = self.snapshot();
                match self.held(&snap) {
                    None => Err("Hold the object you want to keep".into()),
                    Some(id) => {
                        let name = snap.name(id).unwrap_or_else(|| "The object".into());
                        let piece = snap.content(&[id], Pos::ORIGIN, self.me).map_err(|e| no_copy(&name, "kept", &e));
                        // (T3) Someone else's protected object, or one holding one, isn't kept.
                        let piece = piece.and_then(|p| copy_refused(&p, self.me, &name, "keep").map_or(Ok(p), Err));
                        piece.and_then(|piece| {
                            self.write(&format!("Keeping {name}"), move |store| {
                                keep(store, &piece, None).map_err(|e| format!("My Domain wasn't saved: {e}"))?;
                                Ok(format!(
                                    "{name}: kept in My Domain{}{}",
                                    scripts_note(&piece),
                                    kept_back_note(&piece)
                                ))
                            })
                        })
                    }
                }
            }
            Act::Keep => Err("You're in My Domain: it keeps what's here by itself".into()),
            Act::TakeOutBuiltin(i) => self.take_out_builtin(i, head, "Take out", &queue),
            Act::TakeOutFrom(id, o) => {
                self.take_out_from(id, o, head).map(|(name, tx)| queue(format!("Taking out {name}"), tx))
            }
            // (Q6) Asked of the browsed domain; its reply is inserted by whichever page is installed then.
            Act::TakeOutBrowsed(id, root) => self.take_out_browsed(id, root, head),
            // In the home, adding a built-in is taking it out there.
            Act::AddBuiltin(i) if self.here => {
                let name = self.builtin_name(i);
                self.take_out_builtin(i, head, &format!("Adding {name} in front of you"), &queue)
            }
            Act::AddBuiltin(i) => match self.builtins.subtree_of(i, self.me) {
                None => Err("That isn't a built-in".into()),
                Some(piece) => {
                    let name = offline_items(&piece).first().map(|i| i.name.clone()).unwrap_or_default();
                    self.write(&format!("Adding {name}"), move |store| {
                        keep(store, &piece, None).map_err(|e| format!("My Domain wasn't saved: {e}"))?;
                        Ok(format!("{name}: added to My Domain"))
                    })
                }
            },
        };
        self.forget();
        r.unwrap_or_else(|e| e)
    }

    /// Take out item `i` of `saved`, the saved home as it was just read and checked against the pick. (T3) A protected
    /// object kept before protections were checked, or someone else's, isn't copied out.
    fn take_out_saved(&self, saved: &Content, i: u32, head: Option<TakeOutPose>) -> Result<String, String> {
        let name = saved.item_view(i).map(|v| v.name).filter(|n| !n.is_empty());
        if let Some(why) = item_refused(saved, i, self.me, name.as_deref().unwrap_or("That object")) {
            return Err(why);
        }
        let snap = self.snapshot();
        let gone = || "That object isn't in My Domain any more".to_string();
        let piece = saved.subtree_of(i, self.me).ok_or_else(gone)?;
        if piece.missing > 0 {
            let name = name.as_deref().unwrap_or("That object");
            return Err(format!("{name} can't be taken out: part of its file had never arrived when it was saved"));
        }
        let parent = self.has_spawned(&snap).then_some(crate::spawn::SPAWNED);
        let tx = take_out_tx(&piece, 0, &snap, parent, head, self.me).ok_or_else(gone)?;
        self.queue(format!("Take out{}", kept_back_note(&piece)), tx, false)
            .ok_or_else(|| "Take out: this session takes no changes".into())
    }

    /// (Q6) Ask browse `id` for a copy of `root`: its reply goes to the page installed when it comes
    /// ([`Service::insert_copy`]), or its refusal to that page's line.
    fn take_out_browsed(&self, id: u32, root: u128, head: Option<TakeOutPose>) -> Result<String, String> {
        let browsing = crate::browsing::installed().ok_or("Browsing isn't running")?;
        let tab = browsing.tabs().into_iter().find(|t| t.id == id).ok_or("That browse has ended")?;
        let name = match &tab.state {
            crate::browsing::State::Listed(roots) => roots.iter().find(|e| e.id == root).map(|e| e.name.clone()),
            _ => None,
        }
        .ok_or("That object isn't on the list any more")?;
        let done: crate::browsing::Done = Box::new(move |r| match (r, installed()) {
            (Ok((name, piece)), Some(s)) => {
                let _ = s.insert_copy(&name, &piece, head);
            }
            (Err(why), Some(s)) => s.say(why),
            (_, None) => {}
        });
        if browsing.take_out(id, root, name.clone(), done) {
            Ok(format!("Asking {} for the {name}…", tab.label))
        } else {
            Err(format!("{} isn't listed now", tab.label))
        }
    }

    /// Built-in `i`'s name.
    fn builtin_name(&self, i: u32) -> String {
        self.builtins.item_view(i).map_or_else(|| "The object".into(), |v| v.name)
    }

    /// Built-in `i` inserted into the domain this machine is in, in front of the player, as `what`.
    fn take_out_builtin(
        &self,
        i: u32,
        head: Option<TakeOutPose>,
        what: &str,
        queue: &dyn Fn(String, Transaction) -> String,
    ) -> Result<String, String> {
        let snap = self.snapshot();
        let parent = (!self.here && self.has_spawned(&snap)).then_some(crate::spawn::SPAWNED);
        take_out_tx(&self.builtins, i, &snap, parent, head, self.me)
            .map(|tx| queue(what.into(), tx))
            .ok_or_else(|| "That isn't a built-in".into())
    }

    fn has_spawned(&self, snap: &WorldSnapshot) -> bool {
        snap.roots().iter().any(|&r| snap.name(r).as_deref() == Some(crate::spawn::SPAWNED.trim_start_matches('/')))
    }
}

// ---- the domain browsing services (mydomain::index; the new menu's atlas and globe) ------------------------------

/// The next [`Service`]'s number.
static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// Set in a connected domain's [`index::Rev::Snapshot`] session, beside its id, so it never equals a service's number.
const AWAY_SESSION: u64 = 1 << 63;

/// Why a pick from a list of the saved home that has changed since does nothing.
const LIST_CHANGED: &str = "My Domain changed since this list was shown: pick the object again";

/// A domain's list as [`Service::view`] keeps it.
struct Listing {
    domain: index::Domain,
    view: std::sync::Arc<index::View>,
    /// When its source was last read, or a read of it began.
    read: Option<std::time::Instant>,
    /// How long after `read` the next read waits ([`rest_after`]).
    rest: std::time::Duration,
    /// The thread reading it now, if any.
    reading: Option<std::thread::JoinHandle<()>>,
}

/// A domain's source as it is now, read once for a view.
enum Source {
    Live(u64, std::sync::Arc<WorldSnapshot>),
    /// With why the file couldn't be read just now, if it couldn't: the content is then the last that could, or none.
    Saved(u64, std::sync::Arc<Content>, Option<String>),
    Builtins,
    Away(AwayWorld, u64, std::sync::Arc<WorldSnapshot>),
    Browse(BrowseTab),
    /// Nothing to list, and why.
    Gone(String),
}

impl Source {
    /// Which revision it is, for the service numbered `serial`.
    fn rev(&self, serial: u64) -> index::Rev {
        use index::{Rev, stamp};
        match self {
            Source::Live(count, _) => Rev::Snapshot { session: serial, count: *count },
            Source::Saved(stamp, ..) => Rev::Saved { stamp: *stamp },
            Source::Builtins => Rev::Builtins,
            Source::Away(a, count, _) => Rev::Snapshot { session: AWAY_SESSION | u64::from(a.id), count: *count },
            // All of the tab: its note comes from its name and whether its list has come, as well as from its roots.
            Source::Browse(b) => Rev::Browse { id: b.id, listing: stamp(format!("{b:?}").into_bytes()) },
            Source::Gone(note) => Rev::Gone { note: stamp(note.bytes()) },
        }
    }

    /// What its view's note says.
    fn note(&self) -> Option<String> {
        match self {
            Source::Saved(_, _, unreadable) => unreadable.clone(),
            Source::Browse(b) if b.ended.is_some() => b.ended.clone(),
            Source::Browse(b) => (!b.listed).then(|| format!("{} · asking for its objects…", b.label)),
            Source::Gone(note) => Some(note.clone()),
            Source::Live(_, snap) | Source::Away(_, _, snap) => (!snap.has_everything()).then(|| index::AROUND.into()),
            Source::Builtins => None,
        }
    }
}

impl Service {
    fn source(&self, d: index::Domain) -> Source {
        use index::Domain;
        match d {
            Domain::Home if self.here => {
                let (count, snap) = self.shared.wait_newer(0, std::time::Duration::ZERO);
                Source::Live(count, snap)
            }
            Domain::Home => {
                let (content, stamp, unreadable) = self.saved.read(false);
                Source::Saved(stamp, content, unreadable)
            }
            Domain::Builtins => Source::Builtins,
            Domain::Away(id) => {
                let away = self.away.lock().unwrap_or_else(|e| e.into_inner()).clone();
                match away.into_iter().find(|a| a.id == id) {
                    None => Source::Gone("That domain isn't connected any more".into()),
                    Some(a) if !a.ready => Source::Gone(format!("{}'s world is still coming in", a.label)),
                    Some(a) => {
                        let (count, snap) = a.shared.wait_newer(0, std::time::Duration::ZERO);
                        Source::Away(a, count, snap)
                    }
                }
            }
            Domain::Browsed(id) => {
                let tab = crate::browsing::installed().and_then(|b| b.tabs().into_iter().find(|t| t.id == id));
                match tab {
                    None => Source::Gone("That domain isn't being browsed any more".into()),
                    Some(t) => Source::Browse(BrowseTab::of(&t)),
                }
            }
        }
    }

    /// Why `me` can't take out a copy of `id` in `snap` (with its subtree): someone else protected it or something
    /// in it (world-model.md 7.8), in player words.
    fn protected_in(&self, snap: &WorldSnapshot, id: ObjectId, name: &str) -> Result<(), String> {
        let mut stack = vec![id];
        while let Some(x) = stack.pop() {
            if let Some(owner) = snap.protected_by(x).filter(|o| Some(*o) != self.me) {
                return Err(protected_line(name, owner, "take out"));
            }
            stack.extend(snap.children(x));
        }
        Ok(())
    }

    /// (The domain browsing services) Domain `d`'s list: the same `Arc` while it lists the same entries, a new one when
    /// they changed (`index`'s module doc). For every frame the page shows, on the thread that draws: the source is
    /// read, listed and compared on a thread of its own, at most every [`REFRESH`] (less often if that takes long,
    /// [`rest_after`]), and the last list is handed out meanwhile (@engine-architect's M2; a big home's list takes longer
    /// than a frame has to spare). A domain asked for the first time is an empty list that says so
    /// ([`index::Rev::Reading`]).
    pub fn view(self: &std::sync::Arc<Self>, d: index::Domain) -> std::sync::Arc<index::View> {
        use index::{Rev, View};
        let mut views = self.views.lock().unwrap_or_else(|e| e.into_inner());
        let i = views.iter().position(|l| l.domain == d).unwrap_or_else(|| {
            let none = View::new(d, Rev::Reading, index::Listed::default(), Some("Reading the list…".into()));
            let view = std::sync::Arc::new(none);
            views.push(Listing { domain: d, view, read: None, rest: REFRESH, reading: None });
            views.len() - 1
        });
        let l = &mut views[i];
        let due = l.read.is_none_or(|at| at.elapsed() >= l.rest)
            && l.view.rev != Rev::Builtins
            && l.reading.as_ref().is_none_or(|t| t.is_finished());
        if due {
            l.read = Some(std::time::Instant::now());
            let me = self.clone();
            l.reading = std::thread::Builder::new().name("domain-list".into()).spawn(move || me.read_view(d)).ok();
        }
        l.view.clone()
    }

    /// Reads domain `d`'s source into its [`Listing`], and drops the listings of the domains that have gone.
    fn read_view(&self, d: index::Domain) {
        use index::{Domain, Rev};
        let lock = || self.views.lock().unwrap_or_else(|e| e.into_inner());
        let began = std::time::Instant::now();
        let source = self.source(d);
        let rev = source.rev(self.serial);
        let away: Vec<u32> = self.away.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|a| a.id).collect();
        let browsed: Vec<u32> =
            crate::browsing::installed().map_or_else(Vec::new, |b| b.tabs().iter().map(|t| t.id).collect());
        let last = {
            let mut views = lock();
            views.retain(|l| match l.domain {
                Domain::Away(id) => l.domain == d || away.contains(&id),
                Domain::Browsed(id) => l.domain == d || browsed.contains(&id),
                Domain::Home | Domain::Builtins => true,
            });
            views.iter().find(|l| l.domain == d).map(|l| l.view.clone())
        };
        let Some(last) = last else { return };
        // The note too: the saved home can stop being readable, its last content and revision still shown.
        let view = if last.rev == rev && last.note == source.note() {
            last
        } else {
            let view = self.list(d, rev, source);
            let running = match (last.rev, rev) {
                (Rev::Snapshot { session: a, .. }, Rev::Snapshot { session: b, .. }) => a == b,
                _ => false,
            };
            if running && last.shows_the_same(&view) { last } else { std::sync::Arc::new(view) }
        };
        if let Some(l) = lock().iter_mut().find(|l| l.domain == d) {
            (l.view, l.read, l.rest) = (view, Some(std::time::Instant::now()), rest_after(began.elapsed()));
        }
    }

    /// The view of domain `d` that `source`, at `rev`, gives.
    fn list(&self, d: index::Domain, rev: index::Rev, source: Source) -> index::View {
        let note = source.note();
        let l = match source {
            Source::Live(_, snap) => {
                let here =
                    |_: ObjectId, _: &str| Err("You're in My Domain: everything here is already out".to_string());
                index::snapshot_entries(&snap, &self.exclude, Pos::ORIGIN, &Key::Live, &here)
            }
            Source::Saved(_, content, _) => self.saved_entries(&content),
            Source::Builtins => index::content_entries(&self.builtins, &Key::Builtin, &|_, _| Ok(())),
            Source::Away(a, _, snap) => {
                let verdict = |o: ObjectId, name: &str| self.protected_in(&snap, o, name);
                let key = |o: ObjectId| Key::Away(a.id, o);
                index::snapshot_entries(&snap, &a.exclude, Pos::ORIGIN, &key, &verdict)
            }
            Source::Browse(b) => index::browse_entries(&b),
            Source::Gone(_) => index::Listed::default(),
        };
        index::View::new(d, rev, l, note)
    }

    /// The entries of a saved domain's `content`, keyed [`Key::Saved`], and which of them this player may take out.
    pub(crate) fn saved_entries(&self, content: &Content) -> index::Listed {
        let owners = kept_from(content, self.me);
        let verdict =
            |i: u32, name: &str| owners[i as usize].map_or(Ok(()), |o| Err(protected_line(name, o, "take out")));
        index::content_entries(content, &Key::Saved, &verdict)
    }

    /// (The Archive) My Domain as it is on disk now, for a list; an error in player words in My Domain itself, and when
    /// it can't be read.
    pub(crate) fn saved_home(&self) -> Result<std::sync::Arc<Content>, String> {
        if self.here {
            return Err("You're in My Domain: everything here is already out".into());
        }
        let (content, _, why) = self.saved.read(true);
        why.map_or(Ok(content), Err)
    }

    /// (The Archive) Object `i` of a saved domain's `content` with its subtree, and its name, to put into this domain;
    /// refused as Take out refuses it.
    pub(crate) fn saved_piece(&self, content: &Content, i: u32) -> Result<(String, Content), String> {
        let name = content.item_view(i).map(|v| v.name).filter(|n| !n.is_empty());
        let name = name.unwrap_or_else(|| "The object".into());
        if let Some(why) = item_refused(content, i, self.me, &name) {
            return Err(why);
        }
        let piece = content.subtree_of(i, self.me);
        piece.map(|p| (name.clone(), p)).ok_or_else(|| format!("{name}: it has no place here"))
    }

    /// [`Self::view`] of domain `d` as it is now, waiting for its read.
    #[cfg(test)]
    fn view_now(self: &std::sync::Arc<Self>, d: index::Domain) -> std::sync::Arc<index::View> {
        let wait = |again: bool| {
            let mut views = self.views.lock().unwrap();
            let l = views.iter_mut().find(|l| l.domain == d);
            let t = l.and_then(|l| l.reading.take());
            drop(views);
            if let Some(t) = t {
                t.join().unwrap();
            }
            if let Some(l) = self.views.lock().unwrap().iter_mut().find(|l| again && l.domain == d) {
                l.read = None;
            }
        };
        wait(true);
        self.view(d);
        wait(false);
        self.view(d)
    }

    /// (The domain browsing services) Take out entry `entry` of `view`, a view this page drew, checked against the
    /// domain as it is now, so a pick never takes out an object other than the one drawn (@astra-63). An entry named by
    /// its place in saved content is refused once that content changed; one named by its id must still be there and
    /// still allowed. Only the entry is checked, not the whole list again. The line for the page.
    pub fn take_out(&self, view: &index::View, entry: usize, head: Option<TakeOutPose>) -> String {
        let Some(e) = view.entries().get(entry) else { return "That object isn't on the list any more".into() };
        if let Err(why) = &e.take_out {
            return why.clone();
        }
        match e.key {
            Key::Saved(i) => {
                let (saved, now, _) = self.saved.read(true);
                if self.here || view.rev != (index::Rev::Saved { stamp: now }) {
                    return LIST_CHANGED.into();
                }
                self.take_out_saved(&saved, i, head).unwrap_or_else(|why| why)
            }
            Key::Builtin(i) => self.act(Act::TakeOutBuiltin(i), head),
            Key::Away(id, o) => self.act(Act::TakeOutFrom(id, o), head),
            Key::Browsed(id, r) => {
                let tab = crate::browsing::installed().and_then(|b| b.tabs().into_iter().find(|t| t.id == id));
                let now = tab.map(|t| index::browse_entries(&BrowseTab::of(&t)).entries).unwrap_or_default();
                match now.into_iter().find(|n| n.key == e.key).map(|n| n.take_out) {
                    None => format!("{} isn't there any more", e.name),
                    Some(Err(why)) => why,
                    Some(Ok(())) => self.act(Act::TakeOutBrowsed(id, r), head),
                }
            }
            Key::Live(_) => "You're in My Domain: everything here is already out".into(),
            // The map's key; a domain's list names what is in the saved home by its place (`Key::Saved`).
            Key::Kept(_) => LIST_CHANGED.into(),
        }
    }

    /// (The domain browsing services) Add built-in entry `entry` of `view` to the home ("Add to My Domain"): in front of
    /// the player there, else to the saved home. The built-ins never change, so its place in them still names it.
    pub fn add(&self, view: &index::View, entry: usize, head: Option<TakeOutPose>) -> String {
        match view.entries().get(entry).map(|e| e.key) {
            Some(Key::Builtin(i)) => self.act(Act::AddBuiltin(i), head),
            _ => "Only a built-in is added to My Domain".into(),
        }
    }
}

// ---- taking out and keeping (C8, C9) --------------------------------------------------------------------------

/// The z of the row where kept objects are put down in the saved home, relative to its origin.
pub const KEPT_ROW_Z: f64 = -2.5;
/// The spacing of that row.
pub const KEPT_STEP: f64 = 0.6;
/// How far either side of the origin kept rows run, and how far back they go: on the courtyard's clear ground
/// (`courtyard::on_the_court`, v0.2.0), so a kept object lands on the court, never in a bench, a flight or a wall.
pub const KEPT_HALF_WIDTH: f64 = 4.5;

pub(crate) const TAKEN_OUT_REF: &str = "$t";

/// (Domain browser M2, T3; world-model.md 7.8) The owner of a `Protection` row in `content` that isn't `me`, if any:
/// a protected object, or a subtree holding one, which only its owner may copy, so neither Take out nor Keep makes a
/// copy of it for anyone else. With no member known (`None`), every `Protection` blocks. A row that isn't an owner's
/// key blocks too, as an owner nobody is.
pub fn copy_blocked_by(content: &Content, me: Option<pe_seams::MemberKey>) -> Option<pe_seams::MemberKey> {
    content.items.iter().filter_map(protector).find(|owner| Some(*owner) != me)
}

/// The owner in `it`'s own `Protection` row, if it has one; an owner nobody is for a row that isn't an owner's key.
fn protector(it: &pe_world::content::Item) -> Option<pe_seams::MemberKey> {
    // The row is read as its owner's 32 bytes: a change to `Protection`'s layout (7.8's later lock flag) must come
    // here first, or every row would block, the owner's included (@engine-architect's Low on 875939d57).
    const _: () = assert!(std::mem::size_of::<pe_world::components::Protection>() == 32);
    let (_, b) = it.rows.iter().find(|(c, _)| *c == ids::PROTECTION)?;
    Some(<[u8; 32]>::try_from(b.as_slice()).map_or(pe_seams::MemberKey([0; 32]), pe_seams::MemberKey))
}

/// For each item of saved `content`, whose protection keeps `me` from copying it with its subtree, if anyone's: the
/// nearest protection at or above each object in it decides (world-model.md 7.8), as in a running world
/// (`WorldSnapshot::protected_by`).
fn kept_from(content: &Content, me: Option<pe_seams::MemberKey>) -> Vec<Option<pe_seams::MemberKey>> {
    // A parent always comes before its children: down for the nearest, then up for what a subtree holds.
    let mut out: Vec<Option<pe_seams::MemberKey>> = Vec::with_capacity(content.items.len());
    for it in &content.items {
        out.push(protector(it).or_else(|| it.parent.and_then(|p| out[p as usize])));
    }
    for owner in &mut out {
        *owner = owner.filter(|o| Some(*o) != me);
    }
    for (i, it) in content.items.iter().enumerate().rev() {
        if let (Some(owner), Some(p)) = (out[i], it.parent) {
            out[p as usize].get_or_insert(owner);
        }
    }
    out
}

/// Why `name` (one object and its subtree, `content`) can't be copied by `me` as `what` ("take out", "keep"):
/// [`copy_blocked_by`], in player words; or part of a file in it isn't on this machine yet, so the copy would be broken.
pub fn copy_refused(content: &Content, me: Option<pe_seams::MemberKey>, name: &str, what: &str) -> Option<String> {
    if content.missing > 0 {
        return Some(format!("{name} is still being downloaded: {what} a copy of it once it's here"));
    }
    copy_blocked_by(content, me).map(|owner| protected_line(name, owner, what))
}

fn protected_line(name: &str, owner: pe_seams::MemberKey, what: &str) -> String {
    format!("{name} is protected by {}: only they can {what} a copy of it", crate::leave::player(owner))
}

/// Why item `item` of saved `content`, called `name`, can't be taken out by `me`: [`kept_from`], or it isn't there.
fn item_refused(content: &Content, item: u32, me: Option<pe_seams::MemberKey>, name: &str) -> Option<String> {
    match kept_from(content, me).get(item as usize) {
        None => Some("That object isn't in My Domain any more".into()),
        Some(owner) => owner.map(|o| protected_line(name, o, "take out")),
    }
}

/// "Take out": the change that inserts item `top` of `content`, top-level or not (with its subtree), under `parent` (a
/// path, such as `/Spawned` on the plane; `None` makes it a new root, as in a home). Places its footprint in front of
/// the player's head at floor level. As `me` may have it ([`Content::kept_back`]).
pub fn take_out_tx(
    content: &Content,
    top: u32,
    snap: &WorldSnapshot,
    parent: Option<&str>,
    head: Option<TakeOutPose>,
    me: Option<pe_seams::MemberKey>,
) -> Option<Transaction> {
    let one = content.subtree_of(top, me)?;
    let at = placement::take_out_at(&one, head, ground_of(snap))?;
    let name = offline_items(&one).first().map(|i| i.name.clone()).unwrap_or_default();
    let mut op = json!({
        "op": "insert", "content": one.to_text(), "as": TAKEN_OUT_REF,
        "components": {"Transform": {"position": {"relative_to": "world_origin", "offset": at}}}
    });
    if let Some(p) = parent {
        op["parent"] = json!(p);
    } else {
        op["root"] = json!(true);
    }
    serde_json::from_value(json!({"label": format!("Take out {name}"), "ops": [op]})).ok()
}

/// (For [`onto_the_court`] only: a newly kept object's place is [`spot::find`]'s.) Where the next one goes in `content`:
/// along [`KEPT_ROW_Z`], one step past the kept objects already there
/// (those on the court; one off it, waiting for [`onto_the_court`], holds no place),
/// wrapping onto a further row each time [`KEPT_HALF_WIDTH`]'s width is used up.
pub fn next_kept_spot(content: &Content) -> [f64; 2] {
    let on_row = |z: f64| {
        let row = |i: &&MapItem| (i.at[1] - z).abs() < KEPT_STEP / 2.0 && on_the_court(i.at[0], i.at[1]);
        offline_items(content).iter().filter(row).count()
    };
    let per_row = (2.0 * KEPT_HALF_WIDTH / KEPT_STEP) as usize;
    let mut z = KEPT_ROW_Z;
    loop {
        let n = on_row(z);
        if n < per_row {
            return [-KEPT_HALF_WIDTH + n as f64 * KEPT_STEP, z];
        }
        z -= KEPT_STEP;
        if z < -KEPT_HALF_WIDTH {
            return [0.0, KEPT_ROW_Z];
        }
    }
}

/// What a kept line adds when the object's scripts weren't kept (content v1 keeps engine components only;
/// @shader-reviewer's L1).
fn scripts_note(piece: &Content) -> &'static str {
    if piece.skipped_rows > 0 { " (its scripts aren't kept yet)" } else { "" }
}

/// What a line adds when a copy left materials behind because someone else protects them ([`Content::kept_back`]): what
/// used them is plain grey in the copy.
/// And when more may stand loose on the original than what came along ([`Content::loose_left`]).
pub fn kept_back_note(piece: &Content) -> String {
    let mut loose = String::new();
    if piece.materials_away > 0 {
        let (some, are) = if piece.materials_away == 1 { ("one", "isn't") } else { ("some", "aren't") };
        loose += &format!(" ({some} of its materials {are} here, so that part is plain grey in your copy)");
    }
    if piece.loose_left {
        loose += " (anything loose on it farther away isn't in your copy)";
    }
    let what = match piece.kept_back.as_slice() {
        [] => return loose,
        [k] if k.name.is_empty() => format!("one of its materials, protected by {}", crate::leave::player(k.owner)),
        [k] => format!("its material {}, protected by {}", k.name, crate::leave::player(k.owner)),
        all => format!("{} of its materials, protected by other players", all.len()),
    };
    format!(" (without {what}, so that part is plain grey){loose}")
}

/// Moves every top-level object of `content` that isn't over the court's clear ground (`courtyard::on_the_court`)
/// onto the kept rows ([`next_kept_spot`]), keeping its height, rotation and scale; returns how many moved. For a home
/// saved before the courtyard (v0.2.0), as it is given it: its objects stood anywhere on the old 32 m floor, and
/// outside the court that is now inside a terrace's hollow shell or under the platform (@vdw-physics's M1).
pub fn onto_the_court(content: &mut Content) -> usize {
    let off: Vec<u32> =
        content.tops().filter(|&t| content.top_view(t).is_some_and(|v| !on_the_court(v.pos[0], v.pos[2]))).collect();
    let mut moved = 0;
    for t in off {
        let at = next_kept_spot(content);
        moved += usize::from(move_offline(content, t, at));
    }
    moved
}

/// Why there is no copy of `name`, so that it can't be `done`.
fn no_copy(name: &str, done: &str, e: &pe_world::content::ContentError) -> String {
    match e {
        // Of a domain of which only a part is loaded, or that is still arriving (world-model.md 2.5).
        pe_world::content::ContentError::Part => format!("Not all of {name} is here. Go closer and try again."),
        pe_world::content::ContentError::Guess => format!("{name} may still change. Try again in a moment."),
        e => format!("{name} can't be {done}: {e:?}"),
    }
}

/// "Keep in My Domain" (C9, from any domain): `piece` (one object and its subtree, from the domain this machine is
/// in) added to the saved home where [`spot::find`] puts it: near `wanted` (x and z) if a place was asked for,
/// else at a random place that fits, resting on the ground there whatever height it had where it was kept. Returns
/// where it went.
pub fn keep(store: &crate::home::Store, piece: &Content, wanted: Option<[f64; 2]>) -> std::io::Result<[f64; 3]> {
    let home = store.current()?;
    let at = match &home {
        Here::Listed => store.place(piece, wanted)?,
        Here::Read(c) => spot::find(c, piece, wanted),
    };
    let mut kept = piece.clone();
    if !kept.items.is_empty() && !move_offline(&mut kept, 0, [at[0], at[2]]) {
        return Err(std::io::Error::other("the kept object has no transform"));
    }
    if let Some(v) = kept.top_view(0) {
        kept.raise_top(0, at[1] - v.pos[1]);
    }
    match home {
        Here::Listed => store.add(&kept)?,
        Here::Read(mut c) => {
            c.append(&kept);
            store.save(&c)?;
        }
    }
    Ok(at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_world::preset::home::{STARTER_ROW_Z, starter};

    /// (12-17, the coordinator's ruling) My Domain's tabs, the present domain's and a connected one's alike
    /// ([`live_items`]), leave the domain's settings root off: it's no object to move or take out.
    #[test]
    fn the_tab_leaves_the_settings_root_off() {
        let snap = crate::serve::tests::plane();
        let settings = crate::serve::tests::settings_of(&snap);
        let items = live_items(&snap, &[], pe_seams::Pos::ORIGIN);
        assert!(!items.is_empty() && items.iter().all(|i| i.key != Key::Live(settings)), "{items:?}");
    }

    #[test]
    fn the_map_is_the_floor_ahead_is_up_and_off_the_floor_is_the_edge() {
        assert_eq!(to_uv([0.0, 0.0]), [0.5, 0.5]);
        let ahead = to_uv([0.0, -4.0]);
        assert!(ahead[1] < 0.5, "ahead (-z) is up the page: {ahead:?}");
        assert_eq!(to_uv([100.0, -100.0]), [1.0, 0.0]);
        for at in [[1.5, -2.25], [-7.0, 3.0], [0.0, 0.0]] {
            let back = from_uv(to_uv(at));
            assert!((back[0] - at[0]).abs() < 1e-4 && (back[1] - at[1]).abs() < 1e-4, "{at:?} {back:?}");
        }
    }

    #[test]
    fn the_saved_starter_set_shows_each_top_level_object_on_its_row() {
        let c = starter();
        let items = offline_items(&c);
        assert_eq!(items.len(), c.tops().count());
        assert_eq!(items[0].name, pe_world::preset::plane_names::BOX);
        assert_eq!(items[0].glyph, Glyph::Box);
        // Every top-level object stands on the starter row, except the pool table on its own spot ahead of it.
        let pool = pe_world::preset::pool::names::ROOT;
        assert!(items.iter().filter(|i| i.name != pool).all(|i| (i.at[1] - STARTER_ROW_Z).abs() < 1e-9), "{items:?}");
        let table = items.iter().find(|i| i.name == pool).expect("the starter pool table");
        let spot = pe_world::preset::home::POOL_TABLE_AT;
        assert!((table.at[0] - spot[0]).abs() < 1e-9 && (table.at[1] - spot[2]).abs() < 1e-9, "{table:?}");
        let stack = items.iter().find(|i| i.name == pe_world::preset::plane_names::STACK).unwrap();
        assert_eq!(stack.glyph, Glyph::Other, "a group of parts");
    }

    #[test]
    fn the_screen_selects_moves_and_offers_only_what_fits_where_you_are() {
        use pe_render::gnomon::PageHit;
        use pe_render::page_map::ICON_BASE;
        let dir = std::env::temp_dir().join(format!("pe-mydomain-screen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = crate::home::Store::at(dir.clone());
        store.save(&starter()).unwrap();
        let items = offline_items(&store.load().unwrap().content);
        let _ = std::fs::remove_dir_all(dir);
        let builtins = builtin_items(&starter());
        let away = Page { items: items.clone(), builtins: builtins.clone(), ..Page::default() };
        let mut s = Screen::default();
        let c = s.content(&away);
        assert_eq!(c.icons.len(), items.len());
        let on = |c: &pe_render::page_map::MapContent, id| c.buttons.iter().find(|b| b.id == id).unwrap().enabled;
        assert!(on(&c, bid::ENTER) && !on(&c, bid::TAKE_OUT) && !on(&c, bid::KEEP) && on(&c, bid::TAB));
        assert_eq!(s.hit(&away, PageHit::Point([0.5, 0.5])), None, "nothing selected");
        assert_eq!(s.hit(&away, PageHit::Button(ICON_BASE + 1)), None);
        assert_eq!(s.selected(), Some(items[1].key));
        assert!(on(&s.content(&away), bid::TAKE_OUT));
        assert_eq!(
            s.hit(&away, PageHit::Point([0.5, 0.5])),
            Some(Act::Move(Picked::new(items[1].clone()), [0.0, 0.0]))
        );
        // The player's own move isn't another object in its place: before the map shows it, and once it does.
        let Some(Act::TakeOut(p)) = s.hit(&away, PageHit::Button(bid::TAKE_OUT)) else { panic!("take out") };
        let mut moved = away.clone();
        moved.items[1].at = [0.0, 0.0];
        assert!(p.is(&away.items[1]) && p.is(&moved.items[1]));
        s.content(&moved);
        assert_eq!(s.selected(), Some(items[1].key), "still picked, at its new place");
        // Another object at that place in the list, or this one put elsewhere by someone else: no longer picked.
        for change in [|i: &mut MapItem| i.name = "Another".into(), |i: &mut MapItem| i.at = [7.0, 7.0]] {
            let mut s = Screen::default();
            s.hit(&away, PageHit::Button(ICON_BASE + 1));
            let mut other = away.clone();
            change(&mut other.items[1]);
            s.content(&other);
            assert_eq!(s.selected(), None);
        }
        assert_eq!(s.hit(&away, PageHit::Button(bid::KEEP)), None, "nothing held");
        assert_eq!(s.hit(&away, PageHit::Button(bid::CLEAR)), None);
        let plane = Page { spawned: true, ..away.clone() };
        assert_eq!(s.hit(&plane, PageHit::Button(bid::CLEAR)), Some(Act::Clear));
        let holding = Page { holding: Some("Ball".into()), ..away.clone() };
        assert_eq!(s.hit(&holding, PageHit::Button(bid::KEEP)), Some(Act::Keep));
        // In the home: no Enter, no Take out, no Keep; the selection goes when its object does.
        let here = Page { here: true, items: items[..1].to_vec(), builtins: builtins.clone(), ..Page::default() };
        let c = s.content(&here);
        assert!(!on(&c, bid::ENTER) && c.selected.is_none());
        let ids: Vec<u32> = c.buttons.iter().map(|b| b.id).collect();
        assert_eq!(ids, [bid::ENTER, bid::KEEP, bid::TAB, bid::CLEAR], "no Take out in the home");
        assert_eq!(s.hit(&here, PageHit::Button(bid::ENTER)), None);
        assert_eq!(s.hit(&here, PageHit::Button(bid::CLEAR)), Some(Act::Clear));
        // In safe mode's courtyard: no Enter, which would only open it again; a copy can still be taken out.
        let safe = Page { in_safe: true, ..away.clone() };
        assert_eq!(s.hit(&safe, PageHit::Button(ICON_BASE + 1)), None);
        let c = s.content(&safe);
        assert!(!on(&c, bid::ENTER) && on(&c, bid::TAKE_OUT) && c.header.contains("Safe mode"), "{}", c.header);
        assert_eq!(s.hit(&safe, PageHit::Button(bid::ENTER)), None);
        assert!(bid::is_mine(ICON_BASE) && bid::is_mine(bid::ADD) && !bid::is_mine(crate::menu::id::QUIT));
    }

    /// Who may not bring things in reads why once something is picked, and can still arrange and fill their own home. A guest's
    /// Clear says that it takes only what is theirs.
    #[test]
    fn who_may_not_bring_things_in_has_no_take_out() {
        use pe_render::gnomon::PageHit;
        use pe_render::page_map::ICON_BASE;
        let away = Page { items: builtin_items(&starter()), spawned: true, ..Page::default() };
        let button = |c: &pe_render::page_map::MapContent, id| c.buttons.iter().find(|b| b.id == id).unwrap().clone();
        let mut s = Screen::default();
        s.hit(&away, PageHit::Button(ICON_BASE));
        let c = s.content(&away);
        assert!(button(&c, bid::TAKE_OUT).enabled && button(&c, bid::CLEAR).label == "Clear spawned");
        let guest = Page { may: crate::may::May { others: false, admin: false, bring: true }, ..away.clone() };
        let c = s.content(&guest);
        assert!(button(&c, bid::TAKE_OUT).enabled && button(&c, bid::CLEAR).label == "Clear what I added");
        let none = Page { may: crate::may::May { others: false, admin: false, bring: false }, ..away };
        let c = s.content(&none);
        assert!(!button(&c, bid::TAKE_OUT).enabled && c.header == crate::may::NO_BRINGING, "{}", c.header);
        assert_eq!(s.hit(&none, PageHit::Button(bid::TAKE_OUT)), None);
        assert!(matches!(s.hit(&none, PageHit::Point([0.5, 0.5])), Some(Act::Move(..))), "their own home");
    }

    /// The Built-ins tab (the user's ruling, 11-28): read-only icons; Enter goes to the sandbox, Take out puts a built-in into the
    /// world you're in, Add to My Domain copies it into the home (in the home, one button does both).
    #[test]
    fn the_built_ins_tab_enters_the_sandbox_takes_out_and_adds() {
        use pe_render::gnomon::PageHit;
        use pe_render::page_map::ICON_BASE;
        let builtins = builtin_items(&starter());
        assert_eq!(builtins.len(), starter().tops().count());
        assert!(builtins.iter().all(|i| matches!(i.key, Key::Builtin(_))));
        let away = Page { builtins: builtins.clone(), ..Page::default() };
        let mut s = Screen::default();
        let c = s.content(&away);
        assert!(c.header.contains("empty"), "an empty home points at Built-ins: {}", c.header);
        assert_eq!(s.hit(&away, PageHit::Button(bid::TAB)), None);
        assert_eq!(s.tab(), Tab::Builtins);
        let c = s.content(&away);
        assert_eq!(c.icons.len(), builtins.len());
        assert!(c.catalogue);
        let ids: Vec<u32> = c.buttons.iter().map(|b| b.id).collect();
        assert_eq!(ids, [bid::ENTER, bid::TAKE_OUT, bid::ADD, bid::TAB, bid::CLEAR]);
        assert_eq!(s.hit(&away, PageHit::Button(bid::ENTER)), Some(Act::EnterBuiltins));
        assert_eq!(s.hit(&away, PageHit::Button(bid::ADD)), None, "nothing picked");
        assert_eq!(s.hit(&away, PageHit::Button(ICON_BASE + 2)), None);
        let Key::Builtin(i) = builtins[2].key else { panic!() };
        assert_eq!(s.hit(&away, PageHit::Point([0.5, 0.5])), None, "the built-ins don't move");
        assert_eq!(s.hit(&away, PageHit::Button(bid::TAKE_OUT)), Some(Act::TakeOutBuiltin(i)));
        assert_eq!(s.hit(&away, PageHit::Button(bid::ADD)), Some(Act::AddBuiltin(i)));
        // In the home: no separate Take out.
        let here = Page { here: true, ..away.clone() };
        let ids: Vec<u32> = s.content(&here).buttons.iter().map(|b| b.id).collect();
        assert_eq!(ids, [bid::ENTER, bid::ADD, bid::TAB, bid::CLEAR]);
        assert_eq!(s.hit(&here, PageHit::Button(bid::TAKE_OUT)), None);
        // In the sandbox: Enter is "You're here".
        let sandbox = Page { in_builtins: true, ..away.clone() };
        let c = s.content(&sandbox);
        assert!(!c.buttons[0].enabled && c.header.contains("aren't saved"), "{}", c.header);
        assert_eq!(s.hit(&sandbox, PageHit::Button(bid::ENTER)), None);
        // Switching back drops the selection.
        assert_eq!(s.hit(&away, PageHit::Button(bid::TAB)), None);
        assert_eq!((s.tab(), s.selected()), (Tab::Home, None));
    }

    #[test]
    fn a_kept_object_lands_on_the_kept_row_and_the_next_one_beside_it() {
        let dir = std::env::temp_dir().join(format!("pe-mydomain-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = crate::home::Store::at(dir.clone());
        store.save(&starter()).unwrap();
        let home = store.load().unwrap().content;
        let snap = pe_world::preset::home::home_on(
            pe_seams::LineId(pe_seams::Hash([1; 32])),
            1,
            pe_world::BlobStore::default(),
            Pos::ORIGIN,
            &Content::default(),
        )
        .unwrap()
        .world
        .snapshot(pe_seams::Frame(0));
        let sphere = home.subtree(1, None).unwrap();
        let a = keep(&store, &sphere, None).unwrap();
        let b = keep(&store, &sphere, None).unwrap();
        assert!((a[0] - b[0]).hypot(a[2] - b[2]) > spot::GAP, "clear of each other: {a:?} {b:?}");
        // Every row spot is on the court's clear ground, however many are taken (v0.2.0).
        let mut full = Content::default();
        full.append(&sphere);
        for _ in 0..80 {
            let at = next_kept_spot(&full);
            assert!(on_the_court(at[0], at[1]), "{at:?}");
            let top = u32::try_from(full.items.len()).unwrap();
            full.append(&sphere);
            assert!(move_offline(&mut full, top, at));
        }
        let saved = store.load().unwrap().content;
        let after = offline_items(&saved);
        assert_eq!(after.len(), home.tops().count() + 2);
        // A copy kept from another domain, held 1.5 m up there (@neon-reviewer's 1): it rests on the ground where it was
        // put, as the starter sphere rests on its own floor; in a home without the courtyard, on the plain floor at the
        // origin.
        let mut held = starter().subtree(1, None).unwrap();
        assert!(held.raise_top(0, 1.5));
        let on_its_floor = starter().top_view(1).unwrap().pos[1];
        let at = keep(&store, &held, None).unwrap();
        let saved = store.load().unwrap().content;
        let kept = saved.tops().last().unwrap();
        let rests = on_its_floor + spot::ground_at(&saved, at[0], at[2]).expect("ground under it");
        assert!((saved.top_view(kept).unwrap().pos[1] - rests).abs() < 1e-6, "{:?}", saved.top_view(kept));
        let bare = crate::home::Store::at(dir.join("bare"));
        bare.save(&Content::default()).unwrap();
        let mut given = crate::home::Settings::default();
        given.set("courtyard", "1");
        bare.save_settings(&given).unwrap();
        keep(&bare, &held, None).unwrap();
        let saved = bare.load().unwrap().content;
        let kept = saved.tops().last().unwrap();
        assert!((saved.top_view(kept).unwrap().pos[1] - on_its_floor).abs() < 1e-6, "{:?}", saved.top_view(kept));
        let tx = take_out_tx(&home, 1, &snap, Some("/Spawned"), None, None).unwrap();
        assert_eq!(tx.ops.len(), 1);
        assert!(take_out_tx(&home, 9999, &snap, None, None, None).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_move_on_the_page_moves_the_saved_object_and_nothing_else() {
        let mut c = starter();
        let before = offline_items(&c);
        let Key::Saved(t) = before[1].key else { panic!() };
        assert!(move_offline(&mut c, t, [3.0, -5.0]));
        let after = offline_items(&c);
        assert_eq!(after[1].at, [3.0, -5.0]);
        assert_eq!((&after[0], &after[2]), (&before[0], &before[2]));
        assert!(!move_offline(&mut c, t + 100, [0.0, 0.0]));
        let tx = move_tx(ObjectId::from_u128(5), [1.0, 2.0], pe_world::preset::courtyard::COURT_FLOOR_Y);
        assert_eq!(tx.ops.len(), 1);
        // Put down DROP_HEIGHT over the ground it is given (@neon-reviewer's 1).
        let v = serde_json::to_value(&tx).unwrap();
        let offset = &v["ops"][0]["fields"]["Transform.position"]["offset"];
        let want = [1.0, pe_world::preset::courtyard::COURT_FLOOR_Y + DROP_HEIGHT, 2.0];
        let got: Vec<f64> = offset.as_array().expect("an offset").iter().map(|x| x.as_f64().unwrap()).collect();
        assert_eq!(got, want, "{v}");
    }

    /// The running home's ground (`ground_of`, @neon-reviewer's 1): the court floor in a courtyard home, read from the
    /// world, wherever its owner moved it; the origin in a home without it.
    #[test]
    fn a_move_in_the_home_drops_over_its_court_or_its_floor() {
        use pe_world::preset::courtyard::{COURT_FLOOR_Y, courtyard};
        let line = pe_seams::LineId(pe_seams::Hash([1; 32]));
        let snap = |c: &Content| {
            let h = pe_world::preset::home::home_on(line, 1, pe_world::BlobStore::default(), Pos::ORIGIN, c).unwrap();
            h.world.snapshot(pe_seams::Frame(0))
        };
        assert!((ground_of(&snap(&courtyard())) - COURT_FLOOR_Y).abs() < 1e-6);
        let mut raised = courtyard();
        assert!(raised.raise_top(0, 1.0));
        assert!((ground_of(&snap(&raised)) - (COURT_FLOOR_Y + 1.0)).abs() < 1e-6);
        assert_eq!(ground_of(&snap(&starter())), 0.0);
    }

    /// (T3; world-model.md 7.8) A protected object, or a subtree holding one, is copied only by its owner: anyone else
    /// is refused, saying whose it is, as is a machine with no member known; a malformed row blocks too.
    #[test]
    fn a_protected_object_is_copied_only_by_its_owner() {
        use pe_seams::MemberKey;
        use pe_world::content::Item;
        let (ana, sam) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let plain = Content {
            items: vec![Item { parent: None, rows: Vec::new() }, Item { parent: Some(0), rows: Vec::new() }],
            ..Content::default()
        };
        assert_eq!(copy_blocked_by(&plain, Some(ana)), None);
        let mut held = plain.clone();
        held.items[1].rows.push((ids::PROTECTION, sam.0.to_vec()));
        assert_eq!(copy_blocked_by(&held, Some(ana)), Some(sam), "a subtree holding a protected object");
        assert_eq!(copy_blocked_by(&held, Some(sam)), None, "its owner copies it");
        assert_eq!(copy_blocked_by(&held, None), Some(sam), "no member known");
        let mut bad = plain.clone();
        bad.items[0].rows.push((ids::PROTECTION, vec![1, 2, 3]));
        assert!(copy_blocked_by(&bad, Some(ana)).is_some(), "a row that isn't a key blocks");
        let why = copy_refused(&held, Some(ana), "The lamp", "keep").unwrap();
        assert!(
            why.starts_with("The lamp is protected by ") && why.ends_with("only they can keep a copy of it"),
            "{why}"
        );
    }

    /// (T3) Away from home, Take out of a saved object someone else protected is refused before anything is asked of
    /// the session, saying whose it is; its owner's own Take out goes on to the session as before.
    #[test]
    fn take_out_refuses_a_saved_object_someone_else_protected() {
        use pe_seams::MemberKey;
        let (ana, sam) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let dir = std::env::temp_dir().join(format!("pe-mydomain-protected-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = crate::home::Store::at(dir.clone());
        let mut home = starter();
        let top = home.tops().nth(1).expect("a starter object");
        home.items[top as usize].rows.push((ids::PROTECTION, sam.0.to_vec()));
        home.items[top as usize].rows.sort_by_key(|r| r.0);
        store.save(&home).unwrap();
        let service = |me: MemberKey| {
            let mut w = pe_world::World::new(0, pe_world::BlobStore::default());
            w.set_frame(pe_seams::Frame(1));
            let facts = crate::api::Facts {
                world_name: "Plane".into(),
                line: pe_seams::LineId(pe_seams::Hash([1; 32])),
                rate: pe_seams::SimRate::DEFAULT,
                me: Some(me),
            };
            let ports = crate::api::Ports::new(w.snapshot(pe_seams::Frame(0)), facts, || {});
            Service::new(false, store.clone(), ports.shared.clone(), Vec::new(), Some(me))
        };
        let as_ana = service(ana);
        let page = as_ana.page_now();
        let name = offline_items(&home)[top as usize].name.clone();
        let t = Picked::new(page.items.iter().find(|i| i.name == name).expect("the protected object").clone());
        let line = as_ana.act(Act::TakeOut(t.clone()), None);
        assert!(line.contains("is protected by") && line.contains("take out"), "{line}");
        let line = service(sam).act(Act::TakeOut(t), None);
        assert!(!line.contains("protected"), "its owner's Take out goes on: {line}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// (T1) The tab button goes My Domain, Built-ins, then each connected domain, then My Domain again. A connected
    /// domain's tab is read-only (no move) and its Take out asks for that domain's object; when the domain goes, the
    /// page is back on My Domain.
    #[test]
    fn a_connected_domain_has_a_tab_whose_take_out_copies_from_it() {
        use pe_render::gnomon::PageHit;
        let o = ObjectId::from_u128(42);
        let item = |key| MapItem { key, name: "Lamp".into(), at: [1.0, 2.0], glyph: Glyph::Other };
        let mut p = Page {
            away: vec![AwayTab {
                id: 4,
                label: "Sam's domain".into(),
                ready: true,
                items: vec![item(Key::Away(4, o))],
            }],
            ..Page::default()
        };
        let mut s = Screen::default();
        let tab =
            |s: &mut Screen, p: &Page| s.content(p).buttons.iter().find(|b| b.id == bid::TAB).unwrap().label.clone();
        assert_eq!(tab(&mut s, &p), "Show Built-ins");
        s.hit(&p, PageHit::Button(bid::TAB));
        assert_eq!((s.tab(), tab(&mut s, &p)), (Tab::Builtins, "Show Sam's domain".into()));
        s.hit(&p, PageHit::Button(bid::TAB));
        assert_eq!((s.tab(), tab(&mut s, &p)), (Tab::Away(4), "Show My Domain".into()));
        let c = s.content(&p);
        assert!(c.header.starts_with("Sam's domain · connected"), "{}", c.header);
        assert_eq!(s.hit(&p, PageHit::Button(pe_render::page_map::ICON_BASE)), None, "picks the lamp");
        assert_eq!(s.hit(&p, PageHit::Point([0.5, 0.5])), None, "read-only: no move");
        assert_eq!(s.hit(&p, PageHit::Button(bid::TAKE_OUT)), Some(Act::TakeOutFrom(4, o)));
        assert_eq!(s.hit(&p, PageHit::Button(bid::KEEP)), None);
        // Still coming in: the header says so, and there's nothing to pick.
        p.away[0] = AwayTab { ready: false, items: Vec::new(), ..p.away[0].clone() };
        let c = s.content(&p);
        assert_eq!(c.header, "Sam's domain · connecting · its world is still coming in");
        assert!(c.buttons.iter().any(|b| b.id == bid::TAKE_OUT && !b.enabled), "Take out off");
        // The domain disconnects: back to My Domain.
        p.away.clear();
        let _ = s.content(&p);
        assert_eq!((s.tab(), s.selected()), (Tab::Home, None));
    }

    /// (T1) Take out from a connected domain copies the object from that domain's own snapshot into the domain this
    /// machine is in, as a take-out there; an object someone else protected is refused before anything is asked,
    /// saying whose it is. A connected home's tab leaves its scenery out and refuses to take it out (@engine-architect's
    /// and @design-reviewer's Medium on T1), and a domain still coming in has an empty tab and refuses.
    #[test]
    fn take_out_from_a_connected_domain_copies_from_its_replica_and_refuses_a_protected_one() {
        use pe_seams::MemberKey;
        let (ana, sam) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let line = pe_seams::LineId(pe_seams::Hash([3; 32]));
        let facts = |me| crate::api::Facts { world_name: "Plane".into(), line, rate: pe_seams::SimRate::DEFAULT, me };
        // Sam's domain: the starter objects, its second one protected by its creator (the world's genesis author, the
        // zero key: only an object's creator may protect it), who isn't Ana.
        let mut content = starter();
        let protected = content.tops().nth(1).unwrap();
        content.items[protected as usize].rows.push((ids::PROTECTION, vec![0; 32]));
        content.items[protected as usize].rows.sort_by_key(|r| r.0);
        let protected_name = offline_items(&content)[protected as usize].name.clone();
        let sams = pe_world::preset::home::home_on(line, 1, pe_world::BlobStore::default(), Pos::ORIGIN, &content)
            .unwrap()
            .world
            .snapshot(pe_seams::Frame(0));
        let there = crate::api::Ports::new(sams, facts(Some(sam)), || {});
        let away: AwayWorlds = std::sync::Arc::default();
        let scenery = pe_world::preset::home::scenery_ids().to_vec();
        let sams = |ready| AwayWorld {
            id: 4,
            label: "Sam's domain".into(),
            shared: there.shared.clone(),
            ready,
            exclude: scenery.clone(),
        };
        away.lock().unwrap().push(sams(true));
        // Ana, present in a plane of her own.
        let dir = std::env::temp_dir().join(format!("pe-mydomain-away-{}", std::process::id()));
        let mut w = pe_world::World::new(0, pe_world::BlobStore::default());
        w.set_frame(pe_seams::Frame(1));
        let here = crate::api::Ports::new(w.snapshot(pe_seams::Frame(0)), facts(Some(ana)), || {});
        let s = Service::new(false, crate::home::Store::at(dir.clone()), here.shared.clone(), Vec::new(), Some(ana))
            .with_away(away.clone());
        let page = s.page_now();
        assert_eq!(page.away.len(), 1);
        let tab = &page.away[0];
        assert_eq!((tab.label.as_str(), tab.ready), ("Sam's domain", true));
        assert!(
            there.shared.wait_newer(0, std::time::Duration::ZERO).1.name(scenery[0]).is_some(),
            "the floor is there"
        );
        let listed: Vec<_> =
            tab.items.iter().filter_map(|i| if let Key::Away(_, o) = i.key { Some(o) } else { None }).collect();
        assert!(!listed.is_empty() && !listed.iter().any(|o| scenery.contains(o)), "no scenery listed: {listed:?}");
        let line = s.act(Act::TakeOutFrom(4, scenery[0]), None);
        assert!(line.contains("ground and can't be taken out"), "{line}");
        let key = |name: &str| tab.items.iter().find(|i| i.name == name).map(|i| i.key);
        let Some(Key::Away(4, locked)) = key(&protected_name) else { panic!("the protected object's icon: {tab:?}") };
        let free = tab.items.iter().find_map(|i| match i.key {
            Key::Away(4, o) if o != locked => Some((o, i.name.clone())),
            _ => None,
        });
        let (free, free_name) = free.expect("an object nobody protected");
        let line = s.act(Act::TakeOutFrom(4, locked), None);
        assert!(line.contains("is protected by") && line.contains("take out"), "{line}");
        // Nobody's: the copy goes to this session (which takes no changes in this test, and says so).
        let line = s.act(Act::TakeOutFrom(4, free), None);
        assert!(line.starts_with(&format!("Taking out {free_name}")), "{line}");
        assert!(!line.contains("protected"), "{line}");
        assert_eq!(s.act(Act::TakeOutFrom(9, free), None), "That domain isn't connected any more");
        // Still coming in: an empty tab, and Take out refused.
        *away.lock().unwrap() = vec![sams(false)];
        let page = s.page_now();
        assert_eq!((page.away[0].ready, page.away[0].items.len()), (false, 0));
        assert_eq!(s.act(Act::TakeOutFrom(4, free), None), "Sam's domain's world is still coming in");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// (v0.3.0; @coordinator-opus) A folder of eight songs just under 7 MiB is taken out of one domain and into another
    /// whole, its pieces in the new one's store, and one undo takes it away. Each song's manifest is the longest that
    /// travels in the change (236 bytes, blobs.md 2a), so together they are past the 1 KiB a change carried before.
    #[test]
    fn a_folder_of_eight_songs_is_taken_out_whole() {
        use pe_seams::MemberKey;
        use pe_seams::test_util::{EntryBuilder, TestKeys};
        use pe_world::components::{File, Name, Playlist, file_kind};
        use pe_world::file::{Manifest, take_in};
        let store = pe_world::BlobStore::default();
        let mut w = pe_world::World::new(1, store.clone());
        let mut put = |id: u128, parent: Option<u128>, name: &str| {
            let id = ObjectId::from_u128(id);
            w.create(id, parent.map(ObjectId::from_u128), MemberKey([1; 32]), pe_world::GENESIS).unwrap();
            w.insert(id, pe_sim::Transform::local([0.0; 3])).unwrap();
            w.insert(id, Name { text: store.put(name.as_bytes()) }).unwrap();
            id
        };
        let album = put(1, None, "Album");
        let songs: Vec<ObjectId> = (0..8).map(|k| put(2 + k, Some(1), &format!("Song {k}.flac"))).collect();
        // The songs differ in their last piece only, so the test holds little.
        let start = vec![0u8; 6 << 20];
        let mut list = Playlist::default();
        for (k, &id) in songs.iter().enumerate() {
            let mut bytes = std::io::Read::chain(&start[..], std::io::Read::take(std::io::repeat(k as u8 + 1), 1000));
            let (content, len) = take_in(&mut bytes, &store).expect("taken in");
            assert_eq!(content.len, 236);
            w.insert(id, File { content, len, kind: file_kind::SOUND, ..File::default() }).unwrap();
            (list.clips[k], list.lengths[k]) = (content, 1_000_000);
        }
        w.insert(album, list).unwrap();
        let piece = w.snapshot(pe_seams::Frame(0)).object_content(album, Pos::ORIGIN, None).expect("a copy");

        let keys = TestKeys::new(1, 1);
        let there = pe_world::BlobStore::default();
        let mut other = pe_world::World::new(2, there.clone());
        other.set_member(keys.key(0), pe_world::perm::ADMIN | pe_world::perm::EDITOR);
        let snap = other.snapshot(pe_seams::Frame(0));
        let take = take_out_tx(&piece, 0, &snap, None, None, None).expect("a take-out change");
        let view = pe_api::world::WorldView::new(snap.clone(), None);
        let resolved = pe_api::resolve::resolve_tx(&view, &take, &|_| None).expect("resolved");
        let edit =
            pe_api::edit::to_world(&resolved, pe_world::edit::Actor::Person, &snap, None).expect("in one change");
        // The pieces go into this machine's store with the change, for the others to fetch.
        for b in &edit.blobs {
            there.put(b);
        }
        let mut author = EntryBuilder::new(&keys, 0);
        let mut apply = |w: &mut pe_world::World, tx: Vec<u8>| {
            let entry = author.next(pe_seams::Class::Edit, pe_seams::Frame(0), bytes::Bytes::from(tx));
            match w.apply_edit(pe_seams::Frame(0), &entry).0 {
                pe_seams::Outcome::Applied { created, inverse, .. } => (created, inverse),
                o => panic!("{o:?}"),
            }
        };
        let (made, undo) = apply(&mut other, edit.tx.encode());
        assert_eq!(made.len(), 9, "the album and its songs");
        let got: Playlist = *other.store().get(made[0]).expect("its list");
        assert_eq!(got, list);
        for c in &got.clips {
            let m = Manifest::of(&there, c).expect("its manifest");
            assert_eq!(m.held(&there), (6 << 20) + 1000, "every piece is here");
        }
        apply(&mut other, undo.expect("an undo").to_vec());
        assert!(made.iter().all(|&id| !other.store().exists(id)), "one undo takes the whole folder away");
    }

    /// (@engine-architect's M1 and Low 3) A connected domain's list refuses what someone else's protected folder holds,
    /// on the list and at the pick; its note follows the domain as it comes in, arrives and goes, and a domain that has
    /// gone leaves nothing behind once another is read. Red with notes that aren't part of the revision.
    #[test]
    fn a_connected_domain_s_list_keeps_a_protected_folder_whole_and_its_note_follows_it() {
        use index::Domain;
        use pe_seams::MemberKey;
        let line = pe_seams::LineId(pe_seams::Hash([3; 32]));
        let ana = MemberKey([1; 32]);
        let facts = |me| crate::api::Facts { world_name: "Plane".into(), line, rate: pe_seams::SimRate::DEFAULT, me };
        // The folder "Tools" is protected by its creator (the genesis author, the zero key), who isn't Ana.
        let mut content = pe_world::test_util::shelves();
        content.items[1].rows.push((ids::PROTECTION, vec![0; 32]));
        content.items[1].rows.sort_by_key(|r| r.0);
        let home = pe_world::preset::home::home_on(line, 1, pe_world::BlobStore::default(), Pos::ORIGIN, &content);
        // Ana's own compass is in it, protected before the folder was: the nearest protection decides (world-model.md
        // 7.8; @coordinator-opus's ruling), so she may take it out, and saved content says the same.
        let mut world = home.unwrap().world;
        let w = world.snapshot(pe_seams::Frame(0));
        let tools = w.roots().into_iter().find(|&r| w.name(r).as_deref() == Some("Tools")).unwrap();
        let compass = w.children(tools).into_iter().find(|&c| w.name(c).as_deref() == Some("Brass compass")).unwrap();
        world.insert(compass, pe_world::components::Protection { owner: ana }).unwrap();
        content.items[2].rows.push((ids::PROTECTION, ana.0.to_vec()));
        let there = crate::api::Ports::new(world.snapshot(pe_seams::Frame(0)), facts(None), || {});
        let sams = |ready| AwayWorld {
            id: 4,
            label: "Sam's domain".into(),
            shared: there.shared.clone(),
            ready,
            exclude: pe_world::preset::home::scenery_ids().to_vec(),
        };
        let away: AwayWorlds = std::sync::Arc::new(std::sync::Mutex::new(vec![sams(false)]));
        let dir = std::env::temp_dir().join(format!("pe-mydomain-away-list-{}", std::process::id()));
        let mut w = pe_world::World::new(0, pe_world::BlobStore::default());
        w.set_frame(pe_seams::Frame(1));
        let here = crate::api::Ports::new(w.snapshot(pe_seams::Frame(0)), facts(Some(ana)), || {});
        let s = Service::new(false, crate::home::Store::at(dir), here.shared.clone(), Vec::new(), Some(ana))
            .with_away(away.clone());
        let s = std::sync::Arc::new(s);
        let d = Domain::Away(4);
        assert_eq!(s.view_now(d).note.as_deref(), Some("Sam's domain's world is still coming in"));
        *away.lock().unwrap() = vec![sams(true)];
        let v = s.view_now(d);
        assert_eq!(v.note, None);
        for e in v.entries() {
            let item = (0..6).find(|&i| content.item_view(i).unwrap().name == e.name).unwrap();
            let saved = item_refused(&content, item, Some(ana), &e.name);
            assert_eq!(e.take_out, saved.map_or(Ok(()), Err), "{} is refused as the saved home refuses it", e.name);
        }
        for name in ["Tools", "Seed bag", "Blue iris"] {
            let i = v.entries().iter().position(|e| e.name == name).unwrap();
            assert!(v.entries()[i].take_out.is_err(), "{name} on the list");
            let Key::Away(_, o) = v.entries()[i].key else { panic!("a connected object") };
            for line in [s.take_out(&v, i, None), s.act(Act::TakeOutFrom(4, o), None)] {
                assert!(line.contains("is protected by"), "{name}: {line}");
            }
        }
        assert!(s.take_out(&v, v.search("compass")[0], None).starts_with("Taking out Brass compass"));
        let lantern = v.search("lantern")[0];
        assert!(s.take_out(&v, lantern, None).starts_with("Taking out Garden lantern"));
        *away.lock().unwrap() = vec![sams(false)];
        assert_eq!(s.view_now(d).note.as_deref(), Some("Sam's domain's world is still coming in"));
        away.lock().unwrap().clear();
        assert_eq!(s.view_now(d).note.as_deref(), Some("That domain isn't connected any more"));
        assert_eq!(s.take_out(&v, lantern, None), "That domain isn't connected any more");
        s.view_now(Domain::Builtins);
        assert!(s.views.lock().unwrap().iter().all(|l| l.domain != d), "a domain that has gone is dropped");
    }

    /// (@engine-architect's M1) A browsed domain with no objects stops asking once its list has come. Red with a
    /// revision of its roots only.
    #[test]
    fn an_empty_browsed_domain_stops_asking_once_listed() {
        use crate::browsing::{State, Tab as Browse};
        let source = |state| Source::Browse(BrowseTab::of(&Browse::for_test(7, "Ana's domain", state)));
        let (asking, listed) = (source(State::Opening), source(State::Listed(Vec::new())));
        assert_ne!(asking.rev(1), listed.rev(1), "a new revision, so the list and its note are made again");
        let w = pe_world::World::new(0, pe_world::BlobStore::default());
        let facts = crate::api::Facts {
            world_name: "Plane".into(),
            line: pe_seams::LineId(pe_seams::Hash([1; 32])),
            rate: pe_seams::SimRate::DEFAULT,
            me: None,
        };
        let ports = crate::api::Ports::new(w.snapshot(pe_seams::Frame(0)), facts, || {});
        let dir = std::env::temp_dir().join(format!("pe-mydomain-asking-{}", std::process::id()));
        let s = Service::new(false, crate::home::Store::at(dir), ports.shared.clone(), Vec::new(), None);
        let note = |src: Source| s.list(index::Domain::Browsed(7), src.rev(1), src).note;
        assert_eq!(note(asking).as_deref(), Some("Ana's domain · asking for its objects…"));
        assert_eq!(note(listed), None);
    }

    /// Away from home, the page reads the saved home without writing anything, and a move is written off the
    /// caller's thread, reporting on the page when done (@shader-reviewer's M2).
    #[test]
    fn away_from_home_the_page_only_reads_and_a_move_reports_when_written() {
        let dir = std::env::temp_dir().join(format!("pe-mydomain-service-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = crate::home::Store::at(dir.clone());
        let mut w = pe_world::World::new(0, pe_world::BlobStore::default());
        w.set_frame(pe_seams::Frame(1));
        let facts = crate::api::Facts {
            world_name: "Plane".into(),
            line: pe_seams::LineId(pe_seams::Hash([1; 32])),
            rate: pe_seams::SimRate::DEFAULT,
            me: None,
        };
        let ports = crate::api::Ports::new(w.snapshot(pe_seams::Frame(0)), facts, || {});
        let s = Service::new(false, store.clone(), ports.shared.clone(), Vec::new(), None);
        let page = s.page_now();
        assert!(page.items.is_empty(), "no home on disk yet: an empty one");
        assert_eq!(page.builtins.len(), starter().tops().count());
        assert!(!dir.exists(), "reading the page wrote nothing");
        // Adding a built-in away from home writes a plain copy into the saved home, off the caller's thread.
        let Key::Builtin(b) = page.builtins[1].key else { panic!("a built-in") };
        assert!(s.act(Act::AddBuiltin(b), None).starts_with("Adding "));
        s.finish();
        let added = store.load().unwrap().content;
        let ground = pe_world::preset::courtyard::courtyard().tops().count();
        assert_eq!(added.tops().count(), ground + 1, "the new home's courtyard and the copy");
        // While another instance holds the home, a write is refused and says why (@shader-reviewer's L4).
        let held = store.try_lock().unwrap().expect("the lock");
        s.act(Act::AddBuiltin(b), None);
        s.finish();
        assert!(s.page_now().status.unwrap().contains(crate::home::LOCKED));
        assert_eq!(store.load().unwrap().content.tops().count(), ground + 1, "nothing written");
        drop(held);
        let copy = offline_items(&added).pop().unwrap();
        assert_eq!(copy.name, page.builtins[1].name);
        assert!(spot::ground_at(&added, copy.at[0], copy.at[1]).is_some(), "on the home's ground: {:?}", copy.at);
        store.save(&starter()).unwrap();
        s.forget(); // the page above cached the one-object home for REFRESH
        let line = s.act(Act::Move(Picked::new(s.page_now().items[1].clone()), [3.0, -5.0]), None);
        assert_eq!(line, "Moving…");
        s.finish();
        assert_eq!(s.page_now().status.as_deref(), Some("Moved in My Domain"));
        assert_eq!(offline_items(&store.load().unwrap().content)[1].at, [3.0, -5.0]);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(s.page_now().items[1].at, [3.0, -5.0], "the page sees the written file");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// (@engine-architect; Isolation Invariance) Keeping and moving objects from elsewhere reads the whole home once in a
    /// visit, the page's own read included. After that a keep reads the same few bytes in a home of 10 objects and of
    /// 4,000, and it still takes in what another instance saved meanwhile. Neither it nor a move, a take-out or the map
    /// after them goes over more objects in the larger home. Red with [`crate::home::Store::load`] in [`keep`], and with
    /// [`crate::home::Store::save`] in either.
    #[test]
    fn a_second_keep_reads_the_same_few_bytes_in_a_home_of_any_size() {
        let read = [10, 4000].map(|n| {
            let dir = std::env::temp_dir().join(format!("pe-mydomain-reads-{n}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let other = crate::home::Store::at(dir.clone());
            let mut settings = crate::home::Settings::default();
            settings.set(crate::home::COURTYARD_KEY, "1");
            other.save_settings(&settings).unwrap();
            other.save(&pe_world::test_util::big_home(n, 0, 0)).unwrap();
            let size = std::fs::metadata(dir.join(crate::home::CONTENT)).unwrap().len();
            let mut w = pe_world::World::new(0, pe_world::BlobStore::default());
            w.set_frame(pe_seams::Frame(1));
            let facts = crate::api::Facts {
                world_name: "Plane".into(),
                line: pe_seams::LineId(pe_seams::Hash([1; 32])),
                rate: pe_seams::SimRate::DEFAULT,
                me: None,
            };
            let ports = crate::api::Ports::new(w.snapshot(pe_seams::Frame(0)), facts, || {});
            let s = Service::new(false, other.clone(), ports.shared.clone(), Vec::new(), None);
            assert_eq!(s.page_now().items.len(), n as usize);
            let add = || {
                s.act(Act::AddBuiltin(0), None);
                s.finish();
                let said = s.status.lock().unwrap().clone().unwrap();
                assert!(said.ends_with(": added to My Domain"), "{said}");
            };
            add();
            let first = s.store.bytes_read();
            assert!((size..size + 4000).contains(&first), "the whole home once: {first} of {size}");
            add();
            let second = s.store.bytes_read() - first;
            let looked = s.store.looked_at();
            add();
            let last = s.page_now().items.pop().unwrap();
            s.act(Act::Move(Picked::new(last), [3.0, -5.0]), None);
            s.finish();
            let moved = s.page_now().items.pop().unwrap();
            assert_eq!((moved.at, s.page_now().status.as_deref()), ([3.0, -5.0], Some("Moved in My Domain")));
            let line = s.act(Act::TakeOut(Picked::new(moved)), None);
            assert_eq!(line, "Take out: this session takes no changes", "found, and ready to go out");
            let looked = s.store.looked_at() - looked;
            let mut theirs = other.load().unwrap().content;
            assert!(theirs.move_top(0, 777.0, 0.0));
            other.save(&theirs).unwrap();
            add();
            let items = s.page_now().items;
            assert_eq!(items.len(), n as usize + 4);
            assert!(s.store.list_is_right());
            assert!(items.iter().any(|i| i.at == [777.0, 0.0]), "what was saved meanwhile is taken in");
            assert_eq!(unkeyed(offline_items(&other.load().unwrap().content)), unkeyed(items));
            let _ = std::fs::remove_dir_all(dir);
            (second, looked)
        });
        // Not to the byte: the page can look at the file's end once more or less, which is 130 bytes.
        assert!(read.iter().all(|r| r.0 < 2000 && r.1 < 300), "{read:?}");
    }

    /// Icons without their keys, which differ between the home's list and its content.
    fn unkeyed(items: Vec<MapItem>) -> Vec<(String, [f64; 2], Glyph)> {
        items.into_iter().map(|i| (i.name, i.at, i.glyph)).collect()
    }

    /// (@coordinator-opus) The list kept beside a remembered home is the one built from the whole home, and shows what
    /// the content does, after any mix of keeps and moves here and of another instance's saves: objects added, moved, put
    /// under others and taken away, a new file in this one's place.
    #[test]
    fn the_kept_list_is_the_one_built_from_the_whole_home() {
        let dir = std::env::temp_dir().join(format!("pe-mydomain-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let other = crate::home::Store::at(dir.clone());
        let mut settings = crate::home::Settings::default();
        settings.set(crate::home::COURTYARD_KEY, "1");
        other.save_settings(&settings).unwrap();
        let mut start = pe_world::preset::courtyard::courtyard();
        start.append(&pe_world::test_util::shelves());
        other.save(&start).unwrap();
        let store = other.clone().remembering();
        let one = starter().subtree(1, None).unwrap();
        let mut seed = 0x9e37_79b9_u64;
        let mut roll = |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % n
        };
        let theirs = |f: &mut dyn FnMut(&mut Content)| {
            let mut c = other.load().unwrap().content;
            f(&mut c);
            other.save(&c).unwrap();
        };
        // Sizes and places no real object has (@design-reviewer): far too large, further away than
        // any world reaches, far away, mirrored, and nothing at all.
        let odd = |k: usize| {
            use pe_sim::{Component, Transform};
            use pe_world::components::{Collider, RigidBody, body_kind, shape_kind};
            let mut t = Transform::local([[2.0, 1e18, 1e6, 2.0, 2.0][k], 0.5, 2.0]);
            if k == 3 {
                t.scale = [-2.0, 1.0, 1.0];
            }
            let size = [[1e38; 3], [0.5; 3], [0.5; 3], [0.5; 3], [0.0; 3]][k];
            let shape = Collider { kind: shape_kind::BOX, size, ..Collider::default() };
            let row = |c, bytes: &[u8]| pe_world::edit::Row { component: c, instance: 0, bytes: bytes.to_vec() };
            let mut b = pe_world::content::Builder::default();
            let rows = [
                row(Transform::ID, bytemuck::bytes_of(&t)),
                row(Collider::ID, bytemuck::bytes_of(&shape)),
                row(RigidBody::ID, bytemuck::bytes_of(&RigidBody::default_of(body_kind::STATIC))),
            ];
            b.top(&rows, "Odd");
            b.finish()
        };
        let mut did = [0; 7];
        for round in 0..130 {
            let place = [roll(90) as f64 / 10.0 - 4.5, -(roll(50) as f64) / 10.0];
            // At the end each odd one comes, and goes again as the last object there is.
            let what = match round {
                0..120 => [0, 0, 1, 1, 2, 3, 4, 5][roll(8)],
                _ if round % 2 == 0 => 6,
                _ => 3,
            };
            did[what] += 1;
            match what {
                0 => drop(keep(&store, &one, (roll(2) == 0).then_some(place)).unwrap()),
                1 => {
                    assert!(matches!(store.current().unwrap(), Here::Listed));
                    let icons = store.icons();
                    let picked = Picked::new(icons[roll(icons.len())].clone());
                    let n = store.find(&picked).unwrap().expect("what the list shows");
                    assert!(store.move_top(n, place).unwrap());
                }
                2 => theirs(&mut |c| {
                    let tops: Vec<u32> = c.tops().collect();
                    assert!(c.move_top(tops[roll(tops.len())], place[0], place[1]));
                    c.append(&pe_world::test_util::big_home(1, 1, 2));
                }),
                // The last top-level object goes, with all it holds.
                3 => theirs(&mut |c| {
                    let last = c.tops().last().unwrap() as usize;
                    if c.tops().count() > 3 {
                        c.items.truncate(last);
                    }
                }),
                // It goes under the first, behind what is there.
                4 => theirs(&mut |c| {
                    if c.tops().count() < 3 {
                        return;
                    }
                    let last = c.tops().last().unwrap();
                    let mut under = c.items.split_off(last as usize);
                    let to = c.tops().nth(1).unwrap();
                    let len = under.len() as u32;
                    under.iter_mut().for_each(|it| it.parent = it.parent.map(|p| p - last + to));
                    under[0].parent = Some(0);
                    for it in &mut c.items[to as usize..] {
                        it.parent = it.parent.map(|p| p + len);
                    }
                    c.items.splice(to as usize..to as usize, under);
                }),
                6 => theirs(&mut |c| c.append(&odd((round - 120) / 2))),
                // Another file, with numbers of its own.
                _ => {
                    let c = other.load().unwrap().content;
                    std::fs::remove_file(dir.join(crate::home::CONTENT)).unwrap();
                    other.save(&c).unwrap();
                }
            }
            let whole = other.load().unwrap().content;
            assert!(matches!(store.current().unwrap(), Here::Listed), "round {round}");
            assert!(store.list_is_right(), "round {round}, after {what}");
            assert_eq!(unkeyed(store.icons()), unkeyed(offline_items(&whole)), "round {round}, after {what}");
            // The next object goes where it goes with the whole home before it.
            for wanted in [None, Some(place), Some([1e18, 2.0]), Some([1e6, 2.0])] {
                let at = store.place(&one, wanted).unwrap();
                assert_eq!(at, spot::find(&whole, &one, wanted), "round {round}, after {what}, {wanted:?}");
            }
            // Taken out of the list or of the whole content, an object is the same one.
            let icons = store.icons();
            let k = roll(icons.len());
            let n = store.find(&Picked::new(icons[k].clone())).unwrap().unwrap();
            let top = whole.tops().nth(k).unwrap();
            assert!(store.part(n, None).unwrap() == whole.subtree(top, None).unwrap(), "round {round}");
        }
        assert!(did.iter().all(|n| *n > 3), "every kind of change came up: {did:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An object taken out of a home that isn't open brings the material it is drawn with, which stands elsewhere in the
    /// home, as one taken out of the whole content does. Red without `State::materials_of` in the list's `subtree`.
    #[test]
    fn an_object_taken_out_of_the_list_brings_its_material() {
        use pe_sim::{Component, Transform};
        use pe_world::components::{Material, Renderer, Standard};
        let dir = std::env::temp_dir().join(format!("pe-mydomain-material-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut settings = crate::home::Settings::default();
        settings.set(crate::home::COURTYARD_KEY, "1");
        let store = crate::home::Store::at(dir.clone()).remembering();
        store.save_settings(&settings).unwrap();
        let row = |c, bytes: &[u8]| pe_world::edit::Row { component: c, instance: 0, bytes: bytes.to_vec() };
        let at = |x| Transform::local([x, 0.5, 2.0]);
        let mut b = pe_world::content::Builder::default();
        // A link in content is the item's place plus one: the third item, under a shelf of its own.
        let look = Renderer { material: ObjectId::from_u128(3), ..Renderer::default() };
        let ball = [row(Transform::ID, bytemuck::bytes_of(&at(1.0))), row(Renderer::ID, bytemuck::bytes_of(&look))];
        b.top(&ball, "Ball");
        let shelf = b.top(&[row(Transform::ID, bytemuck::bytes_of(&at(3.0)))], "Shelf");
        let red = [
            row(Material::ID, bytemuck::bytes_of(&Material::default())),
            row(Standard::ID, bytemuck::bytes_of(&Standard { roughness: 0.1, ..Standard::default() })),
        ];
        assert_eq!(b.child(shelf, &red, "Red"), 2);
        store.save(&b.finish()).unwrap();
        let whole = store.load().unwrap().content;
        assert!(matches!(store.current().unwrap(), Here::Listed));
        let icon = store.icons().into_iter().find(|i| i.name == "Ball").unwrap();
        let n = store.find(&Picked::new(icon)).unwrap().unwrap();
        let taken = store.part(n, None).unwrap();
        assert_eq!(taken, whole.subtree(0, None).unwrap());
        assert_eq!(taken.items.len(), 2, "the ball and its material, without the shelf");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Times one keep and one move, the map brought up to date included, in homes of 4,000 and 100,000 objects, without
    /// and with 200 MB of bytes that something in the home names:
    /// `cargo test --release -p pe-app --lib -- --ignored --nocapture how_long_a_keep_takes`.
    #[test]
    #[ignore = "a measurement"]
    fn how_long_a_keep_takes() {
        for (n, mb) in [(4_000, 0), (100_000, 0), (4_000, 200)] {
            let dir = std::env::temp_dir().join(format!("pe-mydomain-times-{n}-{mb}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let store = crate::home::Store::at(dir.clone());
            let mut settings = crate::home::Settings::default();
            settings.set(crate::home::COURTYARD_KEY, "1");
            store.save_settings(&settings).unwrap();
            let mut home = pe_world::preset::courtyard::courtyard();
            home.append(&pe_world::test_util::big_home(n, 0, 0));
            // Boxes that name a large mesh stand for the home's pictures.
            for k in 0..mb {
                let mut one = pe_world::test_util::big_home(1, 0, 0);
                let bytes = vec![k as u8; 1 << 20];
                let r = pe_world::components::BlobRef::of(&bytes);
                let row = one.items[0].rows.iter_mut().find(|r| r.0 == ids::COLLIDER).unwrap();
                let shape: pe_world::components::Collider = bytemuck::pod_read_unaligned(&row.1);
                row.1 = bytemuck::bytes_of(&pe_world::components::Collider { mesh: r, ..shape }).to_vec();
                one.blobs.insert(r.hash, bytes);
                home.append(&one);
            }
            store.save(&home).unwrap();
            let w = pe_world::World::new(0, pe_world::BlobStore::default());
            let facts = crate::api::Facts {
                world_name: "Plane".into(),
                line: pe_seams::LineId(pe_seams::Hash([1; 32])),
                rate: pe_seams::SimRate::DEFAULT,
                me: None,
            };
            let ports = crate::api::Ports::new(w.snapshot(pe_seams::Frame(0)), facts, || {});
            let s = Service::new(false, store, ports.shared.clone(), Vec::new(), None);
            let time = |what: &str, f: &mut dyn FnMut()| {
                let mut all: Vec<f64> = (0..15)
                    .map(|_| {
                        let t = std::time::Instant::now();
                        f();
                        t.elapsed().as_secs_f64() * 1000.0
                    })
                    .collect();
                let first = all[0];
                all.sort_by(f64::total_cmp);
                let (mid, max) = (all[7], all[14]);
                println!("{n} objects, {mb} MB, {what}: first {first:.2} ms, median {mid:.2}, longest {max:.2}");
            };
            time("a keep", &mut || {
                s.act(Act::AddBuiltin(0), None);
                s.finish();
            });
            let mut x = 0.0;
            time("a move", &mut || {
                x += 0.1;
                let last = s.store.icons().pop().unwrap();
                s.act(Act::Move(Picked::new(last), [x, -5.0]), None);
                s.finish();
            });
            assert!(s.page_now().status.is_some_and(|l| l.contains("Moved")));
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// (pe-review-astra's area 07, 1) With the home's `home.bin` missing, the map shows the newest older save and
    /// an offline move goes to the object picked there, not into a new courtyard; an object that isn't where the map
    /// showed it is refused, not moved.
    #[test]
    fn with_the_current_file_missing_an_offline_move_lands_on_the_object_the_map_showed() {
        let dir = std::env::temp_dir().join(format!("pe-mydomain-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = crate::home::Store::at(dir.clone());
        let mut settings = crate::home::Settings::default();
        settings.set(crate::home::COURTYARD_KEY, "1");
        std::fs::create_dir_all(&dir).unwrap();
        store.save_settings(&settings).unwrap();
        store.save(&starter()).unwrap();
        std::fs::rename(dir.join(crate::home::CONTENT), dir.join(format!("{}.1", crate::home::CONTENT))).unwrap();
        let mut w = pe_world::World::new(0, pe_world::BlobStore::default());
        w.set_frame(pe_seams::Frame(1));
        let facts = crate::api::Facts {
            world_name: "Plane".into(),
            line: pe_seams::LineId(pe_seams::Hash([1; 32])),
            rate: pe_seams::SimRate::DEFAULT,
            me: None,
        };
        let ports = crate::api::Ports::new(w.snapshot(pe_seams::Frame(0)), facts, || {});
        let s = Service::new(false, store.clone(), ports.shared.clone(), Vec::new(), None);
        let items = s.page_now().items;
        assert_eq!(items.len(), starter().tops().count(), "the map shows the older save");
        let picked = Picked::new(items[1].clone());
        assert_eq!(s.act(Act::Move(picked.clone(), [3.0, -5.0]), None), "Moving…");
        s.finish();
        assert_eq!(s.page_now().status.as_deref(), Some("Moved in My Domain"));
        let now = offline_items(&store.load().unwrap().content);
        assert_eq!(now.len(), starter().tops().count(), "no courtyard was made");
        let moved = now.iter().find(|i| i.name == picked.item.name).expect("the picked object");
        assert_eq!(moved.at, [3.0, -5.0], "the picked object moved: {now:?}");
        // Another instance saves the home without the picked object, whose number another can have then, between the pick
        // and the tap: the move and the take-out are refused, and the file stays as it was.
        let mut other = Content::default();
        let whole = starter();
        for t in whole.tops().skip(1) {
            other.append(&whole.subtree(t, None).expect("a top-level object"));
        }
        s.forget();
        let shown = s.page_now().items;
        store.save(&other).unwrap();
        let bytes = std::fs::read(dir.join(crate::home::CONTENT)).unwrap();
        let stale = Picked::new(shown[0].clone());
        assert!(offline_items(&other).iter().all(|i| i.name != stale.item.name), "gone from the home");
        assert_eq!(s.act(Act::Move(stale.clone(), [1.0, 1.0]), None), "Moving…");
        s.finish();
        assert_eq!(s.page_now().status.as_deref(), Some(CHANGED));
        assert_eq!(s.act(Act::TakeOut(stale), None), CHANGED);
        assert_eq!(std::fs::read(dir.join(crate::home::CONTENT)).unwrap(), bytes, "nothing written");
        // A home that can't be read just now (here, a folder in the file's place): the page keeps what it last showed
        // and says so, until the same file is back or another can be read.
        s.forget();
        let before = s.page_now().items;
        *s.status.lock().unwrap() = None;
        std::fs::rename(dir.join(crate::home::CONTENT), dir.join("aside")).unwrap();
        std::fs::create_dir(dir.join(crate::home::CONTENT)).unwrap();
        s.forget();
        let p = s.page_now();
        assert_eq!(p.items, before, "not an empty home");
        assert!(p.status.is_some_and(|l| l.contains("couldn't be read")));
        std::fs::remove_dir(dir.join(crate::home::CONTENT)).unwrap();
        std::fs::rename(dir.join("aside"), dir.join(crate::home::CONTENT)).unwrap();
        s.forget();
        let p = s.page_now();
        assert_eq!((p.items, p.status), (before, None), "the same file is back");
        std::fs::write(dir.join(crate::home::CONTENT), starter().encode()).unwrap();
        s.forget();
        let p = s.page_now();
        assert_eq!((p.items, p.status), (offline_items(&starter()), None), "read again");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// (Release compatibility, A9) A home a later version saved isn't shown as an empty one: the page says why, and
    /// goes on saying it once the line of a press after that has gone (@world-model). A press can't write to it.
    #[test]
    fn a_newer_version_s_home_says_so_for_as_long_as_it_is_there() {
        let dir = std::env::temp_dir().join(format!("pe-mydomain-newer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bytes = crate::home::newer_home();
        let mut w = pe_world::World::new(0, pe_world::BlobStore::default());
        w.set_frame(pe_seams::Frame(1));
        let facts = crate::api::Facts {
            world_name: "Plane".into(),
            line: pe_seams::LineId(pe_seams::Hash([1; 32])),
            rate: pe_seams::SimRate::DEFAULT,
            me: None,
        };
        let ports = crate::api::Ports::new(w.snapshot(pe_seams::Frame(0)), facts, || {});
        let s = Service::new(false, crate::home::Store::at(dir.clone()), ports.shared.clone(), Vec::new(), None);
        let says = |p: Page| {
            let line = p.status.expect("a line");
            assert!(p.items.is_empty() && line.starts_with("My Domain can't be shown: a newer version"), "{line}");
        };
        // A later version saves over this one's: the old one isn't shown on (@neon-reviewer), even when both were written
        // within one tick of the file clock (15.6 ms on Windows) and are the same length.
        for _ in 0..20 {
            std::fs::write(dir.join(crate::home::CONTENT), starter().encode()).unwrap();
            s.forget();
            assert!(!s.page_now().items.is_empty(), "this version's own home shows");
            std::fs::write(dir.join(crate::home::CONTENT), &bytes).unwrap();
            s.forget();
            says(s.page_now());
        }
        s.act(Act::AddBuiltin(0), None);
        s.finish();
        let line = s.page_now().status.expect("the press's result");
        assert!(line.starts_with("My Domain wasn't saved: a newer version"), "{line}");
        // The next press clears that line, and the page says it again.
        s.act(Act::Enter, None);
        says(s.page_now());
        assert_eq!(std::fs::read(dir.join(crate::home::CONTENT)).unwrap(), bytes);
        let mut names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, [crate::home::CONTENT, crate::home::LOCK], "nothing else written");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// (Q6 slice 3b) A browse's tab: its header while it asks, its list's icons once listed, and Take out off, with the
    /// reason, on a root the list marks too large to place; a placeable root's Take out asks the browse for it. A browse
    /// that has gone sends the page back to My Domain. Red with no browse tab.
    #[test]
    fn a_browse_tab_lists_its_roots_and_takes_out_only_what_it_can_place() {
        use crate::browsing::{State, Tab as Browse};
        use pe_render::gnomon::PageHit;
        let entry = |id: u128, name: &str, placeable| pe_net::browse::Entry {
            id,
            name: name.into(),
            at_cm: [100, -50],
            glyph: 1,
            protected: false,
            placeable,
            files: id == 3,
        };
        let tab = |state| BrowseTab::of(&Browse::for_test(7, "Ana's domain", state));
        let mut sc = Screen::default();
        sc.show_browse(7);
        let opening = Page { browse: vec![tab(State::Opening)], ..Page::default() };
        assert_eq!(sc.content(&opening).header, "Ana's domain · browsing · asking for its objects…");
        let listed = Page {
            browse: vec![tab(State::Listed(vec![
                entry(1, "Lamp", true),
                entry(2, "Statue", false),
                entry(3, "Radio", false),
            ]))],
            ..Page::default()
        };
        let c = sc.content(&listed);
        assert_eq!(c.icons.len(), 3);
        assert_eq!(c.header, "Ana's domain · browsing · pick one to take out");
        let take_out =
            |c: &pe_render::page_map::MapContent| c.buttons.iter().find(|b| b.id == bid::TAKE_OUT).unwrap().enabled;
        // The statue: too large to place.
        assert_eq!(sc.hit(&listed, PageHit::Button(pe_render::page_map::ICON_BASE + 1)), None);
        let c = sc.content(&listed);
        assert_eq!(c.header, "The Statue is too large to take out here");
        assert!(!take_out(&c));
        assert_eq!(sc.hit(&listed, PageHit::Button(bid::TAKE_OUT)), None);
        // The radio, which holds a song: only a member gets its file.
        assert_eq!(sc.hit(&listed, PageHit::Button(pe_render::page_map::ICON_BASE + 2)), None);
        assert_eq!(sc.content(&listed).header, "Join this domain to take out an object with files");
        assert_eq!(sc.hit(&listed, PageHit::Button(bid::TAKE_OUT)), None);
        // The lamp: Take out asks the browse for it.
        assert_eq!(sc.hit(&listed, PageHit::Button(pe_render::page_map::ICON_BASE)), None);
        assert!(take_out(&sc.content(&listed)));
        assert_eq!(sc.hit(&listed, PageHit::Button(bid::TAKE_OUT)), Some(Act::TakeOutBrowsed(7, 1)));
        let ended =
            Page { browse: vec![tab(State::Ended("Ana's domain can't be browsed now".into()))], ..Page::default() };
        assert_eq!(sc.content(&ended).header, "Ana's domain can't be browsed now");
        sc.content(&Page::default());
        assert_eq!(sc.tab(), Tab::Home, "its browse went: back to My Domain");
    }

    /// A domain's list is read again after 250 ms, or after ten times what the last read took if that is longer.
    #[test]
    fn a_slow_list_rests_ten_times_as_long_as_it_took() {
        let ms = std::time::Duration::from_millis;
        assert_eq!([0, 25, 26, 80].map(|t| rest_after(ms(t))), [250, 250, 260, 800].map(ms));
    }

    /// (The domain browsing services; @astra-63) A view is the same `Arc` while the saved home is unchanged, so the
    /// page's picks index the list it drew; a take-out from a view drawn before the home changed is refused, never
    /// resolved to whatever is at that place now.
    #[test]
    fn a_view_lasts_while_the_home_is_unchanged_and_a_stale_pick_is_refused() {
        use index::Domain;
        let dir = std::env::temp_dir().join(format!("pe-mydomain-view-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = crate::home::Store::at(dir.clone());
        store.save(&pe_world::test_util::shelves()).unwrap();
        let mut w = pe_world::World::new(0, pe_world::BlobStore::default());
        w.set_frame(pe_seams::Frame(1));
        let facts = crate::api::Facts {
            world_name: "Plane".into(),
            line: pe_seams::LineId(pe_seams::Hash([1; 32])),
            rate: pe_seams::SimRate::DEFAULT,
            me: None,
        };
        let ports = crate::api::Ports::new(w.snapshot(pe_seams::Frame(0)), facts, || {});
        let s = std::sync::Arc::new(Service::new(false, store.clone(), ports.shared.clone(), Vec::new(), None));
        let first = s.view(Domain::Home);
        assert_eq!((first.rev, first.entries().len()), (index::Rev::Reading, 0), "read on a thread of its own");
        assert!(first.note.is_some());
        let v = s.view_now(Domain::Home);
        assert!(std::sync::Arc::ptr_eq(&v, &s.view_now(Domain::Home)), "the same view while nothing changed");
        let names: Vec<&str> = v.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names[..3], ["Garden lantern", "Tools", "Brass compass"]);
        assert_eq!(v.search("compass"), [2]);
        // A folder's content is taken out on its own (@coordinator-opus's ruling (a)): this session takes no
        // changes, so the line says so, which shows the pick resolved and passed its checks.
        let no_changes = "Take out: this session takes no changes";
        assert_eq!(s.take_out(&v, 2, None), no_changes);
        assert_eq!(s.take_out(&v, 0, None), no_changes);
        // The home changes (another object is first now): the old view's first entry is refused, not taken out, even
        // if the file's time is the same, as after two writes within one tick of the clock (@neon-reviewer).
        let content = dir.join(crate::home::CONTENT);
        let at = std::fs::metadata(&content).unwrap().modified().unwrap();
        store.save(&starter()).unwrap();
        std::fs::File::options().write(true).open(&content).unwrap().set_modified(at).unwrap();
        let line = s.take_out(&v, 0, None);
        assert!(line.contains("changed since this list was shown"), "{line}");
        let now = s.view_now(Domain::Home);
        assert!(!std::sync::Arc::ptr_eq(&v, &now) && now.rev != v.rev);
        assert_eq!(s.take_out(&v, 99, None), "That object isn't on the list any more");
        // A home that can't be read just now (here, a folder in the file's place) keeps its list, whose note says why,
        // until it can be again; one never read isn't an empty home without a word.
        std::fs::remove_file(&content).unwrap();
        std::fs::create_dir(&content).unwrap();
        let kept = s.view_now(Domain::Home);
        assert_eq!((kept.rev, kept.entries()), (now.rev, now.entries()));
        let says = |v: &index::View| v.note.as_ref().is_some_and(|n| n.contains("couldn't be read"));
        assert!(says(&kept), "{:?}", kept.note);
        let other = Service::new(false, store.clone(), ports.shared.clone(), Vec::new(), None);
        let never = std::sync::Arc::new(other).view_now(Domain::Home);
        assert!(never.entries().is_empty() && says(&never), "{:?}", never.note);
        std::fs::remove_dir(&content).unwrap();
        store.save(&starter()).unwrap();
        let again = s.view_now(Domain::Home);
        assert_eq!((again.rev, &again.note), (now.rev, &None));
        // The built-ins' list is fixed, and a live home's entries are already out.
        let b = s.view_now(Domain::Builtins);
        assert_eq!(b.rev, index::Rev::Builtins);
        assert!(b.entries().iter().filter(|e| e.is_root()).count() == starter().tops().count());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// (The domain browsing services; world-model.md 7.8) A protection covers its object's whole subtree, so one object
    /// inside someone else's protected folder can't be taken out on its own either; its owner may, and what is
    /// beside the folder is free.
    #[test]
    fn what_a_protected_folder_holds_is_not_taken_out_on_its_own_by_anyone_else() {
        let mut c = pe_world::test_util::shelves();
        let (me, other) = (pe_seams::MemberKey([1; 32]), pe_seams::MemberKey([2; 32]));
        // Item 1 is the folder "Tools"; 2 its compass; 3 the bag in it, holding 4; 0 and 5 stand beside it.
        c.items[1].rows.push((ids::PROTECTION, other.0.to_vec()));
        let refused = |me| (0..6).map(|i| item_refused(&c, i, Some(me), "It").is_some()).collect::<Vec<_>>();
        assert_eq!(refused(me), [false, true, true, true, true, false]);
        assert_eq!(refused(other), [false; 6]);
        // The nearest protection decides, as in a running world: my own compass in their folder is mine to copy, and
        // the folder, which holds it, is no longer all theirs.
        c.items[2].rows.push((ids::PROTECTION, me.0.to_vec()));
        let refused = |me| (0..6).map(|i| item_refused(&c, i, Some(me), "It").is_some()).collect::<Vec<_>>();
        assert_eq!(refused(me), [false, true, false, true, true, false]);
        assert_eq!(refused(other), [false, true, true, false, false, false]);
        assert!(item_refused(&c, 99, Some(me), "It").unwrap().contains("isn't in My Domain any more"));
    }
}
