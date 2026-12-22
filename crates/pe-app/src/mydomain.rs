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

mod placement;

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
    /// A top-level item of the saved content (its index).
    Saved(u32),
    /// A top-level item of the built-ins (its index in pe-world's `preset::home::starter`).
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
    /// The roots its list marks as too large to place (design 6: Take out is off on them, with the reason).
    pub unplaceable: Vec<u128>,
    /// Why it ended, if it has.
    pub ended: Option<String>,
    /// Its list has come.
    pub listed: bool,
    /// A take-out from it is under way.
    pub taking: bool,
}

impl BrowseTab {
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
                        b.unplaceable.push(e.id);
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
            } else if comps.contains(&ids::SHAPE) {
                match snap.fields(id, "Shape").and_then(|f| f.into_iter().find(|(k, _)| k == "kind")) {
                    Some((_, pe_world::Value::U(k))) => glyph_of_shape(u32::try_from(k).unwrap_or(u32::MAX)),
                    _ => Glyph::Other,
                }
            } else {
                Glyph::Other
            };
            Some(MapItem { key: Key::Live(id), name: snap.name(id).unwrap_or_default(), at: [d.0[0], d.0[2]], glyph })
        })
        .collect()
}

/// The saved home's icons: every top-level item of `content`, in its order.
pub fn offline_items(content: &Content) -> Vec<MapItem> {
    content
        .tops()
        .filter_map(|t| {
            let v = content.top_view(t)?;
            let glyph = match (v.folder, v.shape) {
                (true, _) => Glyph::Folder,
                (false, Some(k)) => glyph_of_shape(k),
                (false, None) => Glyph::Other,
            };
            Some(MapItem { key: Key::Saved(t), name: v.name, at: [v.pos[0], v.pos[2]], glyph })
        })
        .collect()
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

/// The icon the player picked, as the map showed it then. A saved object's key is only its place in the list, so a
/// home saved by another instance since can hold another object there (@engine-architect, @design-reviewer).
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
    /// lowered at its open keeps those). Two alike at one place are the same to the player.
    fn is(&self, now: &MapItem) -> bool {
        let p = &self.item;
        now.key == p.key
            && (!matches!(p.key, Key::Saved(_))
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
    pub items: Vec<MapItem>,
    /// The Built-ins tab's icons ([`builtin_items`]).
    pub builtins: Vec<MapItem>,
    /// The name of the object a hand holds, if any: what "Keep in My Domain" would keep (C9).
    pub holding: Option<String>,
    pub spawned: bool,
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
        let away_label = match self.tab {
            Tab::Away(id) => p.away.iter().find(|a| a.id == id).map(|a| a.label.clone()).unwrap_or_default(),
            _ => String::new(),
        };
        let ready = |id| p.away.iter().any(|a| a.id == id && a.ready);
        // (Q6) The browse this tab shows, and the selected root's name if its list marks it too large to place.
        let browse = self.browse_id().and_then(|id| p.browse.iter().find(|b| b.id == id));
        let too_large = match (browse, self.selected()) {
            (Some(b), Some(Key::Browsed(_, r))) if b.unplaceable.contains(&r) => {
                items.iter().find(|i| i.key == Key::Browsed(b.id, r)).map(|i| i.name.clone())
            }
            _ => None,
        };
        let header = match (self.tab, &p.holding) {
            (Tab::Browse(_), _) => match browse {
                Some(b) if b.ended.is_some() => b.ended.clone().unwrap_or_default(),
                Some(b) if !b.listed => format!("{} · browsing · asking for its objects…", b.label),
                Some(b) if b.items.is_empty() => format!("{} · browsing · nothing to take out", b.label),
                // Take out is off on it, and why (design 6; fable's condition 5).
                Some(_) if too_large.is_some() => {
                    format!("The {} is too large to take out here", too_large.clone().unwrap_or_default())
                }
                Some(b) => format!("{} · browsing · pick one to take out", b.label),
                None => String::new(),
            },
            (Tab::Away(id), _) if !ready(id) => format!("{away_label} · connecting · its world is still coming in"),
            (Tab::Away(_), _) if items.is_empty() => format!("{away_label} · connected · nothing to take out"),
            (Tab::Away(_), _) => format!("{away_label} · connected · pick one to take out"),
            (Tab::Builtins, _) if p.in_builtins => "You're in Built-ins · changes here aren't saved".to_string(),
            (Tab::Builtins, _) => "Built-ins ship with the game · pick one to take out or add".to_string(),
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
                let mut b =
                    vec![enable(Button::new(bid::ENTER, if p.here { "You're here" } else { "Enter" }), !p.here)];
                if !p.here {
                    b.push(enable(Button::new(bid::TAKE_OUT, "Take out"), picked));
                }
                b.push(enable(Button::new(bid::KEEP, "Keep in My Domain"), !p.here && p.holding.is_some()));
                b.push(Button::new(bid::TAB, &tab_label));
                b
            }
            // (T1) A connected domain: Take out, into the domain this machine is in (the home included).
            Tab::Away(_) => {
                vec![enable(Button::new(bid::TAKE_OUT, "Take out"), picked), Button::new(bid::TAB, &tab_label)]
            }
            // (Q6) A browsed domain: Take out, off on a root too large to place and while one is under way.
            Tab::Browse(_) => {
                let on = picked && too_large.is_none() && browse.is_some_and(|b| !b.taking && b.ended.is_none());
                vec![enable(Button::new(bid::TAKE_OUT, "Take out"), on), Button::new(bid::TAB, &tab_label)]
            }
            Tab::Builtins => {
                let enter = if p.in_builtins { "You're here" } else { "Enter" };
                let mut b = vec![enable(Button::new(bid::ENTER, enter), !p.in_builtins)];
                // In the home, taking a built-in out is adding it: one button.
                if !p.here {
                    b.push(enable(Button::new(bid::TAKE_OUT, "Take out"), picked));
                }
                b.push(enable(Button::new(bid::ADD, "Add to My Domain"), picked));
                b.push(Button::new(bid::TAB, &tab_label));
                b
            }
        };
        let clear = if p.here { "Clear what I added" } else { "Clear spawned" };
        buttons.push(enable(Button::new(bid::CLEAR, clear), p.here || p.spawned));
        pe_render::page_map::MapContent {
            header,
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
        c.note = note.map(str::to_string);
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
            PageHit::Button(bid::TAKE_OUT) if away => match self.selected()? {
                Key::Away(id, o) => Some(Act::TakeOutFrom(id, o)),
                // (Q6) Not on a root the list marks too large to place, nor while a take-out is under way.
                Key::Browsed(id, r) => {
                    let b = p.browse.iter().find(|b| b.id == id)?;
                    (!b.unplaceable.contains(&r) && !b.taking && b.ended.is_none())
                        .then_some(Act::TakeOutBrowsed(id, r))
                }
                _ => None,
            },
            PageHit::Button(_) if away => None,
            PageHit::Point(uv) => {
                let at = from_uv([uv[0] as f32, uv[1] as f32]);
                let picked = self.selected.as_mut()?;
                let act = Act::Move(picked.clone(), at);
                if matches!(picked.item.key, Key::Saved(_)) {
                    picked.asked.push(at);
                }
                Some(act)
            }
            PageHit::Button(bid::ENTER) if builtins => (!p.in_builtins).then_some(Act::EnterBuiltins),
            PageHit::Button(bid::ENTER) => (!p.here).then_some(Act::Enter),
            PageHit::Button(bid::TAKE_OUT) if p.here => None,
            PageHit::Button(bid::TAKE_OUT) => match self.selected()? {
                Key::Saved(_) if !builtins => self.selected.clone().map(Act::TakeOut),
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

/// My Domain for the session running now: whether it is the home, the home's files, and the session's newest
/// snapshots (for the live map and a take-out's layouts).
pub struct Service {
    here: bool,
    /// Whether this session is the built-ins sandbox.
    in_builtins: bool,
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
    /// The saved home as last read, with its file's modification time: read again only when the file changes.
    saved: std::sync::Mutex<Option<(Option<std::time::SystemTime>, Content)>>,
    /// Why the saved home couldn't be read at the last try, if it couldn't.
    unreadable: std::sync::Mutex<Option<String>>,
    /// What [`Page::status`] says.
    status: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    /// (T1) The connected domains (the session manager's list).
    away: AwayWorlds,
    /// A standing warning, shown when there's no status (the home session runs unsaved).
    warning: std::sync::Mutex<Option<String>>,
    /// The one write to the saved home that may be running (off the menu's thread; @shader-reviewer's M2).
    writer: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    show_clear: std::sync::atomic::AtomicBool,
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
        Service {
            here,
            in_builtins: false,
            builtins,
            builtin_items,
            store,
            shared,
            exclude,
            me,
            cache: std::sync::Mutex::new(None),
            saved: std::sync::Mutex::new(None),
            unreadable: std::sync::Mutex::new(None),
            status: std::sync::Arc::default(),
            away: AwayWorlds::default(),
            warning: std::sync::Mutex::new(None),
            writer: std::sync::Mutex::new(None),
            show_clear: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// The first object this machine's hands hold, if any.
    fn held(&self, snap: &WorldSnapshot) -> Option<ObjectId> {
        snap.held_by_member(self.me?, snap.frame()).into_iter().next()
    }

    fn snapshot(&self) -> std::sync::Arc<WorldSnapshot> {
        self.shared.wait_newer(0, std::time::Duration::ZERO).1
    }

    /// Shows `line` on the page whenever no act's result is showing (the session's lasting state, such as a home
    /// that isn't being saved); `None` once it is over.
    pub fn warn(&self, line: Option<String>) {
        *self.warning.lock().unwrap_or_else(|e| e.into_inner()) = line;
    }

    /// Whether this session is the built-ins sandbox.
    /// Whether this page's session is the player's home (its page reads and moves the running home).
    pub fn is_home(&self) -> bool {
        self.here
    }

    pub fn is_builtins(&self) -> bool {
        self.in_builtins
    }

    /// The service of the built-ins sandbox.
    pub fn in_builtins(self) -> Service {
        Service { in_builtins: true, ..self }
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
    /// domain this machine is in, with its name.
    fn take_out_from(&self, id: u32, o: ObjectId, head: Option<TakeOutPose>) -> Result<(String, Transaction), String> {
        let away = self.away.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let a = away.into_iter().find(|a| a.id == id).ok_or("That domain isn't connected any more")?;
        if !a.ready {
            return Err(format!("{}'s world is still coming in", a.label));
        }
        let there = a.shared.wait_newer(0, std::time::Duration::ZERO).1;
        let name = there.name(o).unwrap_or_else(|| "The object".into());
        if a.exclude.contains(&o) {
            return Err(format!("{name} is part of {}'s ground and can't be taken out", a.label));
        }
        if let Some(owner) = there.protected_by(o).filter(|owner| Some(*owner) != self.me) {
            return Err(format!(
                "{name} is protected by {}: only they can take out a copy of it",
                crate::leave::player(owner)
            ));
        }
        let piece = there.content(&[o], Pos::ORIGIN).map_err(|e| format!("{name} can't be taken out: {e:?}"))?;
        if let Some(why) = copy_refused(&piece, self.me, &name, "take out") {
            return Err(why);
        }
        let snap = self.snapshot();
        let parent = (!self.here && self.has_spawned(&snap)).then_some(crate::spawn::SPAWNED);
        let tx = take_out_tx(&piece, 0, &snap, parent, head)
            .ok_or_else(|| format!("{name} can't be taken out: it has no place here"))?;
        Ok((name, tx))
    }

    /// The saved home, read without writing ([`crate::home::Store::peek`]) and kept until its file changes, so the
    /// page's refresh costs a stat, not a decode (@shader-reviewer's M2). A read that fails isn't kept: the last one
    /// that worked shows meanwhile, the page says so, and the next refresh tries again, or
    /// finds the kept file back (@design-reviewer).
    fn saved(&self) -> Content {
        let mut c = self.saved.lock().unwrap_or_else(|e| e.into_inner());
        let now = self.store.modified();
        let mut why = None;
        if !c.as_ref().is_some_and(|(at, _)| at.is_some() && *at == now) {
            match self.store.peek() {
                Ok(read) => *c = Some(read),
                // Another build saved it, and this one can't read it (`crate::home::Refused`): what was shown before isn't
                // this home any more, and another try won't help.
                Err(e) if crate::home::refusal(&e).is_some() => {
                    *c = None;
                    why = Some(format!("My Domain can't be shown: {e}"));
                }
                Err(e) => why = Some(format!("My Domain couldn't be read just now: {e}")),
            }
        }
        *self.unreadable.lock().unwrap_or_else(|e| e.into_inner()) = why;
        c.as_ref().map(|(_, s)| s.clone()).unwrap_or_default()
    }

    /// Runs `write` (a change to the saved home) on its own thread, one at a time; its result goes to
    /// [`Page::status`]. The line for the page now.
    fn write(
        &self,
        what: &str,
        write: impl FnOnce(&crate::home::Store) -> Result<String, String> + Send + 'static,
    ) -> Result<String, String> {
        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if w.as_ref().is_some_and(|t| !t.is_finished()) {
            return Err("Still saving My Domain; try again in a moment".into());
        }
        let line = format!("{what}…");
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = Some(line.clone());
        let (store, status) = (self.store.clone(), self.status.clone());
        let t = std::thread::Builder::new().name("pe-mydomain-write".into()).spawn(move || {
            // One writer of the home at a time (crate::home::LOCK): another instance's home session saves over
            // anything written here.
            let done = match store.try_lock() {
                Ok(Some(_lock)) => write(&store).unwrap_or_else(|e| e),
                Ok(None) => format!("My Domain wasn't changed: {}", crate::home::LOCKED),
                Err(e) => format!("My Domain wasn't saved: {e}"),
            };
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

    /// The page now: the live home's roots while here, else the saved home's; re-read at most every [`REFRESH`].
    pub fn page(&self) -> Page {
        let snap = self.snapshot();
        let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let fresh = c.as_ref().is_some_and(|(at, _)| at.elapsed() < REFRESH);
        if !fresh {
            let items =
                if self.here { live_items(&snap, &self.exclude, Pos::ORIGIN) } else { offline_items(&self.saved()) };
            *c = Some((std::time::Instant::now(), items));
        }
        let holding = if self.here {
            None
        } else {
            self.held(&snap).map(|id| snap.name(id).unwrap_or_else(|| "an object".into()))
        };
        let items = c.as_ref().map(|(_, i)| i.clone()).unwrap_or_default();
        let status = self.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let status = status
            .or_else(|| {
                if self.show_clear.load(std::sync::atomic::Ordering::Relaxed) {
                    crate::spawn::installed()?.clear_status()
                } else {
                    None
                }
            })
            .or_else(|| self.unreadable.lock().unwrap_or_else(|e| e.into_inner()).clone())
            .or_else(|| self.warning.lock().unwrap_or_else(|e| e.into_inner()).clone());
        Page {
            here: self.here,
            in_builtins: self.in_builtins,
            items,
            builtins: self.builtin_items.clone(),
            holding,
            spawned: !self.here && self.has_spawned(&snap),
            status,
            away: self.away_tabs(),
            browse: crate::browsing::installed()
                .map_or_else(Vec::new, |b| b.tabs().iter().map(BrowseTab::of).collect()),
        }
    }

    /// (Q6) Insert `piece`, a browsed root's copy named `name`, into the domain this machine is in (T1's path), unless
    /// someone else protected it: its line, which the page shows too.
    pub fn insert_copy(&self, name: &str, piece: &Content, head: Option<TakeOutPose>) -> String {
        let line = match copy_refused(piece, self.me, name, "take out") {
            Some(why) => why,
            None => {
                let snap = self.snapshot();
                let parent = (!self.here && self.has_spawned(&snap)).then_some(crate::spawn::SPAWNED);
                match take_out_tx(piece, 0, &snap, parent, head) {
                    Some(tx) => self.queue(format!("Taking out {name}"), tx, self.here),
                    None => format!("{name} can't be taken out: it has no place here"),
                }
            }
        };
        self.say(line.clone());
        line
    }

    /// Shows `line` as the page's last result.
    pub fn say(&self, line: String) {
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = Some(line);
        self.forget();
    }

    /// Queues `tx` as `what`: added to the home while here (`add_home`), else a change to the domain this machine is in.
    fn queue(&self, what: String, tx: Transaction, add_home: bool) -> String {
        use crate::spawn::Job;
        let job = if add_home { Job::AddHome(what.clone(), tx) } else { Job::Tx(what.clone(), tx) };
        match crate::spawn::installed() {
            Some(s) if s.ask(job) => format!("{what}…"),
            _ => format!("{what}: this session takes no changes"),
        }
    }

    /// Do `act` (all but Enter, which is the session manager's). Take out uses the player's head pose for placement.
    pub fn act(&self, act: Act, head: Option<TakeOutPose>) -> String {
        use crate::spawn::Job;
        let add_home = self.here && matches!(act, Act::AddBuiltin(_) | Act::TakeOutBuiltin(_) | Act::TakeOutFrom(..));
        let queue = |what: String, tx: Transaction| {
            let job = if add_home { Job::AddHome(what.clone(), tx) } else { Job::Tx(what.clone(), tx) };
            match crate::spawn::installed() {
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
                if crate::spawn::installed().is_some_and(|s| s.ask(job)) {
                    self.show_clear.store(true, std::sync::atomic::Ordering::Relaxed);
                    Ok("Clearing…".into())
                } else {
                    Err("Clear: this session takes no changes".into())
                }
            }
            Act::Move(picked, at) => match picked.item.key {
                Key::Live(id) if self.here => Ok(queue("Move".into(), move_tx(id, at, ground_of(&self.snapshot())))),
                Key::Saved(_) if !self.here => self.write("Moving", move |store| {
                    let mut s = store.load().map_err(|e| format!("My Domain couldn't be read: {e}"))?.content;
                    // The object must still be the one the player picked (pe-review-astra's area 07, 1), or the move
                    // would land on another.
                    let i = picked.found_in(&s).ok_or(CHANGED)?;
                    if !move_offline(&mut s, i, at) {
                        return Err("That object has no place to move".into());
                    }
                    store.save(&s).map_err(|e| format!("My Domain wasn't saved: {e}"))?;
                    Ok("Moved in My Domain".into())
                }),
                _ => Err("That object isn't on this map any more".into()),
            },
            Act::TakeOut(picked) if !self.here => {
                let snap = self.snapshot();
                let parent = (!self.here && self.has_spawned(&snap)).then_some(crate::spawn::SPAWNED);
                let saved = self.saved();
                let Some(i) = picked.found_in(&saved) else {
                    self.say(CHANGED.into());
                    return CHANGED.into();
                };
                // (T3) A protected object kept before protections were checked, or someone else's, isn't copied out.
                let refused = saved.subtree(i, snap.registry()).and_then(|one| {
                    let name = offline_items(&one).first().map_or_else(|| "That object".into(), |i| i.name.clone());
                    copy_refused(&one, self.me, &name, "take out")
                });
                match refused {
                    Some(why) => Err(why),
                    None => take_out_tx(&saved, i, &snap, parent, head)
                        .map(|tx| queue("Take out".into(), tx))
                        .ok_or_else(|| "That object isn't in My Domain any more".into()),
                }
            }
            Act::TakeOut(_) => Err("You're in My Domain: everything here is already out".into()),
            Act::Keep if !self.here => {
                let snap = self.snapshot();
                match self.held(&snap) {
                    None => Err("Hold the object you want to keep".into()),
                    Some(id) => {
                        let name = snap.name(id).unwrap_or_else(|| "The object".into());
                        let piece =
                            snap.content(&[id], Pos::ORIGIN).map_err(|e| format!("{name} can't be kept: {e:?}"));
                        // (T3) Someone else's protected object, or one holding one, isn't kept.
                        let piece = piece.and_then(|p| copy_refused(&p, self.me, &name, "keep").map_or(Ok(p), Err));
                        piece.and_then(|piece| {
                            self.write(&format!("Keeping {name}"), move |store| {
                                keep(store, &piece).map_err(|e| format!("My Domain wasn't saved: {e}"))?;
                                Ok(format!("{name}: kept in My Domain{}", scripts_note(&piece)))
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
            Act::AddBuiltin(i) => {
                let snap = self.snapshot();
                match self.builtins.subtree(i, snap.registry()) {
                    None => Err("That isn't a built-in".into()),
                    Some(piece) => {
                        let name = offline_items(&piece).first().map(|i| i.name.clone()).unwrap_or_default();
                        self.write(&format!("Adding {name}"), move |store| {
                            keep(store, &piece).map_err(|e| format!("My Domain wasn't saved: {e}"))?;
                            Ok(format!("{name}: added to My Domain"))
                        })
                    }
                }
            }
        };
        self.forget();
        r.unwrap_or_else(|e| e)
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
        let item = self.builtin_items.iter().find(|b| b.key == Key::Builtin(i));
        item.map_or_else(|| "The object".into(), |b| b.name.clone())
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
        take_out_tx(&self.builtins, i, &snap, parent, head)
            .map(|tx| queue(what.into(), tx))
            .ok_or_else(|| "That isn't a built-in".into())
    }

    fn has_spawned(&self, snap: &WorldSnapshot) -> bool {
        snap.roots().iter().any(|&r| snap.name(r).as_deref() == Some(crate::spawn::SPAWNED.trim_start_matches('/')))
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
    // The row is read as its owner's 32 bytes: a change to `Protection`'s layout (7.8's later lock flag) must come
    // here first, or every row would block, the owner's included (@engine-architect's Low on 875939d57).
    const _: () = assert!(std::mem::size_of::<pe_world::components::Protection>() == 32);
    (content.items.iter().flat_map(|it| &it.rows))
        .filter(|(c, _)| *c == ids::PROTECTION)
        .map(|(_, b)| <[u8; 32]>::try_from(b.as_slice()).map_or(pe_seams::MemberKey([0; 32]), pe_seams::MemberKey))
        .find(|owner| Some(*owner) != me)
}

/// Why `name` (one object and its subtree, `content`) can't be copied by `me` as `what` ("take out", "keep"):
/// [`copy_blocked_by`], in player words.
pub fn copy_refused(content: &Content, me: Option<pe_seams::MemberKey>, name: &str, what: &str) -> Option<String> {
    copy_blocked_by(content, me).map(|owner| {
        format!("{name} is protected by {}: only they can {what} a copy of it", crate::leave::player(owner))
    })
}

/// "Take out": the change that inserts top-level item `top` of `content` (with its subtree) under `parent` (a path,
/// such as `/Spawned` on the plane; `None` makes it a new root, as in a home). Places its footprint in front of the
/// player's head at floor level. The destination snapshot gives the rows' layouts, so only the subtree's blobs travel.
pub fn take_out_tx(
    content: &Content,
    top: u32,
    snap: &WorldSnapshot,
    parent: Option<&str>,
    head: Option<TakeOutPose>,
) -> Option<Transaction> {
    let one = content.subtree(top, snap.registry())?;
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

/// Where the next kept object goes in `content`: along [`KEPT_ROW_Z`], one step past the kept objects already there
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

/// "Keep in My Domain" (C9, from any domain): `piece` (one object and its subtree, from the domain this machine is
/// in) appended to the saved home at [`next_kept_spot`], resting on the home's ground (the court floor, 3.9 m under
/// the origin, in the courtyard; `pe_world::preset::home::ground_y`) whatever height it had where it was kept.
/// Returns where it went.
pub fn keep(store: &crate::home::Store, piece: &Content) -> std::io::Result<[f64; 2]> {
    let mut home = store.load()?.content;
    let at = next_kept_spot(&home);
    let base = u32::try_from(home.items.len()).unwrap_or(u32::MAX);
    for (k, it) in piece.items.iter().enumerate() {
        let mut it = it.clone();
        it.parent = it.parent.map(|p| p + base);
        home.items.push(it);
        if k == 0 {
            let top = base;
            if !move_offline(&mut home, top, at) {
                return Err(std::io::Error::other("the kept object has no transform"));
            }
        }
    }
    let ground = pe_world::preset::home::ground_y(&home);
    let top = base;
    if let (Some(rest), Some(v)) = (placement::resting_y(piece, ground), home.top_view(top)) {
        home.raise_top(top, rest - v.pos[1]);
    }
    home.blobs.extend(piece.blobs.iter().map(|(h, b)| (*h, b.clone())));
    store.save(&home)?;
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
        assert!(bid::is_mine(ICON_BASE) && bid::is_mine(bid::ADD) && !bid::is_mine(crate::menu::id::QUIT));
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
        let sphere = home.subtree(1, snap.registry()).unwrap();
        let a = keep(&store, &sphere).unwrap();
        let b = keep(&store, &sphere).unwrap();
        assert_eq!(a[1], KEPT_ROW_Z);
        assert!((b[0] - a[0] - KEPT_STEP).abs() < 1e-9, "{a:?} {b:?}");
        // Every kept spot is on the court's clear ground, however many are taken (v0.2.0).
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
        // A copy kept from another domain, held 1.5 m up there (@neon-reviewer's 1): it rests on the court floor, 3.9 m
        // under the origin, as the starter sphere rests on its own floor; in a home without the courtyard, on the
        // plain floor at the origin.
        let mut held = starter().subtree(1, snap.registry()).unwrap();
        assert!(held.raise_top(0, 1.5));
        let on_its_floor = starter().top_view(1).unwrap().pos[1];
        keep(&store, &held).unwrap();
        let saved = store.load().unwrap().content;
        let kept = saved.tops().last().unwrap();
        let rests = on_its_floor + pe_world::preset::courtyard::COURT_FLOOR_Y;
        assert!((saved.top_view(kept).unwrap().pos[1] - rests).abs() < 1e-6, "{:?}", saved.top_view(kept));
        let bare = crate::home::Store::at(dir.join("bare"));
        bare.save(&Content::default()).unwrap();
        let mut given = crate::home::Settings::default();
        given.set("courtyard", "1");
        bare.save_settings(&given).unwrap();
        keep(&bare, &held).unwrap();
        let saved = bare.load().unwrap().content;
        let kept = saved.tops().last().unwrap();
        assert!((saved.top_view(kept).unwrap().pos[1] - on_its_floor).abs() < 1e-6, "{:?}", saved.top_view(kept));
        let tx = take_out_tx(&home, 1, &snap, Some("/Spawned"), None).unwrap();
        assert_eq!(tx.ops.len(), 1);
        assert!(take_out_tx(&home, 9999, &snap, None, None).is_none());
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
        let page = as_ana.page();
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
        let scenery = pe_world::preset::home::scenery_ids(line, 1).to_vec();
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
        let page = s.page();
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
        let page = s.page();
        assert_eq!((page.away[0].ready, page.away[0].items.len()), (false, 0));
        assert_eq!(s.act(Act::TakeOutFrom(4, free), None), "Sam's domain's world is still coming in");
        let _ = std::fs::remove_dir_all(dir);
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
        let page = s.page();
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
        assert!(s.page().status.unwrap().contains(crate::home::LOCKED));
        assert_eq!(store.load().unwrap().content.tops().count(), ground + 1, "nothing written");
        drop(held);
        let copy = offline_items(&added).pop().unwrap();
        assert_eq!(copy.name, page.builtins[1].name);
        assert_eq!(copy.at[1], KEPT_ROW_Z);
        store.save(&starter()).unwrap();
        s.forget(); // the page above cached the one-object home for REFRESH
        let line = s.act(Act::Move(Picked::new(s.page().items[1].clone()), [3.0, -5.0]), None);
        assert_eq!(line, "Moving…");
        s.finish();
        assert_eq!(s.page().status.as_deref(), Some("Moved in My Domain"));
        assert_eq!(offline_items(&store.load().unwrap().content)[1].at, [3.0, -5.0]);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(s.page().items[1].at, [3.0, -5.0], "the page sees the written file");
        let _ = std::fs::remove_dir_all(dir);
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
        store.save(&Content::default()).unwrap();
        std::fs::remove_file(dir.join(crate::home::CONTENT)).unwrap();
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
        let items = s.page().items;
        assert_eq!(items.len(), starter().tops().count(), "the map shows the older save");
        let picked = Picked::new(items[1].clone());
        assert_eq!(s.act(Act::Move(picked.clone(), [3.0, -5.0]), None), "Moving…");
        s.finish();
        assert_eq!(s.page().status.as_deref(), Some("Moved in My Domain"));
        let now = offline_items(&store.load().unwrap().content);
        assert_eq!(now.len(), starter().tops().count(), "no courtyard was made");
        let moved = now.iter().find(|i| i.name == picked.item.name).expect("the picked object");
        assert_eq!(moved.at, [3.0, -5.0], "the picked object moved: {now:?}");
        // Another instance saves the home, so that another object is at the picked one's place in the list, between the
        // pick and the tap: the move and the take-out are refused, and the file stays as it was.
        let mut other = Content::default();
        let whole = starter();
        for t in whole.tops().collect::<Vec<_>>().into_iter().rev() {
            other.append(&whole.subtree(t, s.snapshot().registry()).expect("a top-level object"));
        }
        s.forget();
        let shown = s.page().items;
        store.save(&other).unwrap();
        let bytes = std::fs::read(dir.join(crate::home::CONTENT)).unwrap();
        let (i, now) = (shown.iter().zip(offline_items(&other)).enumerate())
            .find(|(_, (a, b))| a.key == b.key && a.name != b.name)
            .map(|(i, (_, b))| (i, b))
            .expect("another object at the same place in the list");
        let stale = Picked::new(shown[i].clone());
        assert_ne!(stale.item.name, now.name);
        assert_eq!(s.act(Act::Move(stale.clone(), [1.0, 1.0]), None), "Moving…");
        s.finish();
        assert_eq!(s.page().status.as_deref(), Some(CHANGED));
        assert_eq!(s.act(Act::TakeOut(stale), None), CHANGED);
        assert_eq!(std::fs::read(dir.join(crate::home::CONTENT)).unwrap(), bytes, "nothing written");
        // A home that can't be read just now (here, a folder in the file's place): the page keeps what it last showed
        // and says so, until the same file is back or another can be read.
        s.forget();
        let before = s.page().items;
        *s.status.lock().unwrap() = None;
        std::fs::rename(dir.join(crate::home::CONTENT), dir.join("aside")).unwrap();
        std::fs::create_dir(dir.join(crate::home::CONTENT)).unwrap();
        s.forget();
        let p = s.page();
        assert_eq!(p.items, before, "not an empty home");
        assert!(p.status.is_some_and(|l| l.contains("couldn't be read")));
        std::fs::remove_dir(dir.join(crate::home::CONTENT)).unwrap();
        std::fs::rename(dir.join("aside"), dir.join(crate::home::CONTENT)).unwrap();
        s.forget();
        let p = s.page();
        assert_eq!((p.items, p.status), (before, None), "the same file is back");
        std::fs::write(dir.join(crate::home::CONTENT), starter().encode()).unwrap();
        s.forget();
        let p = s.page();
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
            assert!(!s.page().items.is_empty(), "this version's own home shows");
            std::fs::write(dir.join(crate::home::CONTENT), &bytes).unwrap();
            s.forget();
            says(s.page());
        }
        s.act(Act::AddBuiltin(0), None);
        s.finish();
        let line = s.page().status.expect("the press's result");
        assert!(line.starts_with("My Domain wasn't saved: a newer version"), "{line}");
        // The next press clears that line, and the page says it again.
        s.act(Act::Enter, None);
        says(s.page());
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
        };
        let tab = |state| BrowseTab::of(&Browse::for_test(7, "Ana's domain", state));
        let mut sc = Screen::default();
        sc.show_browse(7);
        let opening = Page { browse: vec![tab(State::Opening)], ..Page::default() };
        assert_eq!(sc.content(&opening).header, "Ana's domain · browsing · asking for its objects…");
        let listed = Page {
            browse: vec![tab(State::Listed(vec![entry(1, "Lamp", true), entry(2, "Statue", false)]))],
            ..Page::default()
        };
        let c = sc.content(&listed);
        assert_eq!(c.icons.len(), 2);
        assert_eq!(c.header, "Ana's domain · browsing · pick one to take out");
        let take_out =
            |c: &pe_render::page_map::MapContent| c.buttons.iter().find(|b| b.id == bid::TAKE_OUT).unwrap().enabled;
        // The statue: too large to place.
        assert_eq!(sc.hit(&listed, PageHit::Button(pe_render::page_map::ICON_BASE + 1)), None);
        let c = sc.content(&listed);
        assert_eq!(c.header, "The Statue is too large to take out here");
        assert!(!take_out(&c));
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
}
