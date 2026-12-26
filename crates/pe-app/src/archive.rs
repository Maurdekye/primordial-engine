//! The Archive: the in-game file browser and `.obj` import, as an artifact (M3 A3,
//! @ticket:primordial-engine/m2-in-game-file-browser-vr-windows-and-linux-and; the user's artifacts principle; ruling
//! D1, @coordinator-opus). "Archive" is a placeholder name.
//!
//! - **An object, not a built-in panel.** One ships among the built-ins (pe-world `preset::home::starter`), so it is
//!   taken out or added to My Domain like any of them. Any object of its name is an Archive, as any named `Index` is an
//!   Index ([`crate::index`]).
//! - **While a local hand holds it** ([`crate::artifact::held`]), its panel floats beside that hand, facing the head,
//!   and the OTHER hand's pointer clicks it. In the window the mouse does, so there it stays in the hand without the button,
//!   and a click beside the panel puts it down ([`UiOutput::stays`]). It lists the places to start, then folders and
//!   the files something in the game can use, a page at a time ([`pe_import::browse`]).
//! - **Files only in folders the player allowed** ([`crate::folders`]). Anywhere else it shows folder names alone, with
//!   "Allow this folder"; an allowed folder has "Stop allowing".
//! - **An `.obj` opens a card**: its size, triangles and parts, the units (m, cm, mm, in; a guess is shown, never
//!   applied, ruling D3) and the collider (parts, one hull, or the exact mesh for a static object, ruling D2).
//!   **Import** works the collider out once and puts the object in front of the player ([`import_content`],
//!   [`Here::insert`]), in the domain they picked it in. It looks like the file, one part for each of its materials
//!   (whose colours come from the `.mtl` beside it), and collides as the simpler shape chosen. More than
//!   [`MANY_PARTS`] materials are asked about first. Any other file goes to the first [`crate::files::ImportSink`] that takes it.
//! - **One object as a file** (the user's answer, 2026-12-21): "Save an object" asks the player to point at one, and
//!   writes it whole into the folder shown, or the Gnosarium folder, as a `.peobject` file: pe-world's content bytes,
//!   the home's own format. Picking such a file puts a copy in front of the player, in any domain. Someone else's
//!   protected object is refused both ways, as Keep and Take out refuse it.
//! - **Saved domains** (the user, 2026-12-03: "exploring domains and saved objects"): My Domain is one of the first
//!   screen's places, and an allowed folder that holds a saved domain, such as a copy of My Domain's folder, offers "Show
//!   its objects". Either lists the domain's objects and what its folders hold, as the menu does ([`crate::mydomain`]'s
//!   index), and a click takes a copy out. It is only read, never written or entered; the menu enters My Domain.
//! - **Off the render thread:** a worker owns the browser's state, touches the disk and does the import. The panel is
//!   what the worker last published, and a click names the panel it was made on ([`Shown::version`]), so a click on a
//!   list that has since changed does nothing.
//! - **The disk is left alone until an Archive is held.** The places to look are found when a hand takes one, and again
//!   each time, so no drive is woken for a player who never does, and one plugged in later shows.
//! - **An import stays in its own domain** ([`Here`]): each session has its worker, and what it finishes after the
//!   player has left is dropped.
//! - **Only this machine's player browses** (ruling D5). The other players see the Archive held and what is imported,
//!   never the panel, a folder or a path.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pe_import::browse::{self, EntryKind, Listing, Root};
use pe_import::collider::{self, Collider, ColliderKind};
use pe_import::mtl;
use pe_import::obj::{self, ObjLimits, ObjMesh};
use pe_import::surface::{self, Surface};
use pe_import::units::{self, Bounds, Unit};
use pe_render::menu::{Button, MenuPanel, PanelSpec, Ui, UiInput, UiOutput, cursor_overlay, ray_overlay};
use pe_seams::view::FrameView;
use pe_seams::world_api::WorldApi;
use pe_seams::{MemberKey, ObjectId, Pos};
use pe_sim::{Component, Transform};
use pe_world::components::{Material, Renderer, RigidBody, Standard, blend, body_kind, shape_kind};
use pe_world::content::{Builder, Content, ContentError};
use pe_world::edit::Row;

use crate::artifact::Named;
use crate::files::{Here, Sinks, name_of};
use crate::folders::{Folders, Shared, Standing, shown};
use crate::may::May;
use crate::mydomain::index::{Entry, Kind, Listed};
use crate::mydomain::{Key, Service, TakeOutPose};

/// The name that makes an object an Archive.
pub const ARCHIVE_NAME: &str = pe_world::preset::home::ARCHIVE;
/// The colour of an imported surface whose material isn't known, linear RGBA: marble.
pub const IMPORT_COLOUR: [f32; 4] = [0.82, 0.80, 0.74, 1.0];
/// The extension of a file holding one saved object.
pub const OBJECT_EXT: &str = "peobject";
/// The most bytes of drawn meshes an import makes [I]: other players fetch them. With more it is drawn as its collider.
const MAX_SURFACE_BYTES: u64 = 64 << 20;
/// The largest object file, read or written: an import's drawn meshes, what one change carries (its rows and its collision
/// meshes, pe-world's `MAX_ROW_BYTES` and `MAX_CARRIED_BYTES`), and room for the names.
const MAX_OBJECT_BYTES: u64 = MAX_SURFACE_BYTES + (2 << 20);
/// The largest saved domain read from a folder: far more than a home holds, and little enough to hold in memory. Its file
/// can be larger ([`crate::home::file_limit`]).
const MAX_DOMAIN_BYTES: u64 = 256 << 20;
/// What the panel says over a saved domain whose file is damaged, so that nobody takes a part of a backup for all of it.
const PART_READ: &str = "Part of this file is damaged. This is what could still be read.";
/// The most materials brought in without asking: each becomes an object of its own.
pub const MANY_PARTS: usize = 64;
/// The most bytes of names an import's parts have together: one change takes 8 KiB of names (pe-api `INLINE_MAX`), the
/// object's own among them.
const PART_NAME_BYTES: usize = 6 << 10;
/// The most bytes of tiny meshes that ride in the change beside those names, out of the same 8 KiB. Further ones are made
/// long enough to be fetched as larger ones are ([`too_long_to_ride`]).
const TINY_MESH_BYTES: usize = 1 << 10;
/// Entries a page shows.
pub const PAGE: usize = 8;
/// Places the first screen shows.
const MAX_PLACES: usize = 24;
/// How often the worker looks again whether what a hand holds is an Archive.
const FIND_EVERY: Duration = Duration::from_secs(1);
/// How often it looks at a change it is waiting for.
const FOLLOW_EVERY: Duration = Duration::from_millis(100);
/// How long it waits for that change's result.
const FOLLOW_FOR: Duration = Duration::from_secs(30);
/// The panel's size against a menu panel's (0.36 m wide at scale 1): 0.2 m.
const PANEL_SCALE: f64 = 0.55;
/// Above the hand, and out to its side, m at scale 1.
const ABOVE_HAND: f64 = 0.18;
const ASIDE: f64 = 0.22;

// Button ids.
const PLACES: u32 = 1;
const UP: u32 = 2;
const PREV: u32 = 3;
const NEXT: u32 = 4;
const BACK: u32 = 5;
const IMPORT: u32 = 6;
const ALLOW: u32 = 7;
const FORGET: u32 = 8;
const SAVE: u32 = 9;
const UNIT0: u32 = 10;
const KIND0: u32 = 20;
const MINE: u32 = 30;
const OBJECTS: u32 = 31;
const ENTRY0: u32 = 100;

const KINDS: [ColliderKind; 3] = [ColliderKind::Decomposed, ColliderKind::SingleHull, ColliderKind::ExactMesh];

fn kind_label(k: ColliderKind) -> &'static str {
    match k {
        ColliderKind::Decomposed => "Parts",
        ColliderKind::SingleHull => "One hull",
        ColliderKind::ExactMesh => "Exact (static)",
    }
}

/// What was read of an `.obj`, for its card.
#[derive(Clone, Debug, PartialEq)]
pub struct FileInfo {
    pub vertices: usize,
    pub triangles: usize,
    pub parts: usize,
    /// How many it draws with, and whether the file has more than are kept.
    pub materials: usize,
    pub more_materials: bool,
    /// The bounding box's size in the file's own units.
    pub size: [f32; 3],
}

/// A saved domain as it was read, and its list: a pick names an object of this very content, whatever the disk holds by
/// then.
#[derive(Debug, PartialEq)]
pub struct SavedDomain {
    name: String,
    content: Arc<Content>,
    listed: Listed,
}

/// The browser's screen.
#[derive(Clone, Debug, PartialEq)]
pub enum Screen {
    Places(Vec<Root>),
    Folder {
        listing: Listing,
        page: usize,
        standing: Standing,
        /// It holds a saved domain ([`domain_file`]).
        domain: bool,
    },
    /// The objects of a saved domain.
    Domain {
        domain: Arc<SavedDomain>,
        page: usize,
        back: Box<Screen>,
    },
    /// Waiting for the player to point at the object to save, into `into` (the Gnosarium folder without one).
    Pick {
        into: Option<PathBuf>,
        back: Box<Screen>,
    },
    /// An `.obj`'s card: `read` is `None` until it has been read.
    File {
        path: PathBuf,
        read: Option<Result<FileInfo, String>>,
        unit: Unit,
        kind: ColliderKind,
        /// The player has been told that it has more than [`MANY_PARTS`] materials.
        asked: bool,
        back: Box<Screen>,
    },
}

/// What a press asks of the worker.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Places,
    List(PathBuf),
    /// The player allows this folder, or takes that back.
    Allow(PathBuf),
    Forget(PathBuf),
    /// Read an `.obj` for its card.
    Read(PathBuf),
    Import {
        path: PathBuf,
        unit: Unit,
        kind: ColliderKind,
    },
    /// Save the object this one belongs to, into `into`.
    Save {
        id: ObjectId,
        into: Option<PathBuf>,
    },
    /// Put a saved object's copy into the domain.
    Load(PathBuf),
    /// List My Domain's objects, or those of the saved domain in this folder.
    Mine,
    Objects(PathBuf),
    /// Put a copy of this entry of a saved domain's list into the domain.
    TakeOut(Arc<SavedDomain>, usize),
    /// Give this file to the sinks.
    Hand(PathBuf),
}

/// The browser's state and its panel's content. It touches neither the disk nor the world: a press gives the
/// [`Effect`] the worker carries out.
#[derive(Clone, Debug, PartialEq)]
pub struct Browser {
    pub screen: Screen,
    /// The last result, or what is under way.
    pub status: String,
}

/// How an object of a saved domain is listed: its name, and that it is a folder or which one it sits in.
fn entry_label(e: &Entry) -> String {
    let name = if e.name.is_empty() { "(no name)" } else { &e.name };
    match (e.kind, e.path.last()) {
        (Kind::Folder, _) => format!("{name}  (folder)"),
        (_, Some(f)) => format!("{name}  (in {f})"),
        _ => name.into(),
    }
}

fn size_line(b: u64) -> String {
    match b {
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b if b >= 1 << 10 => format!("{:.0} KB", b as f64 / 1024.0),
        b => format!("{b} B"),
    }
}

impl Browser {
    pub fn new(places: Vec<Root>) -> Browser {
        Browser { screen: Screen::Places(places), status: String::new() }
    }

    pub fn spec(&self) -> PanelSpec {
        let mut b = Vec::new();
        let mut lines = Vec::new();
        let title;
        match &self.screen {
            Screen::Places(roots) => {
                title = format!("{ARCHIVE_NAME}: places");
                if roots.is_empty() {
                    lines.push("Looking for folders…".into());
                }
                for (i, r) in roots.iter().enumerate().take(MAX_PLACES) {
                    b.push(Button::new(ENTRY0 + i as u32, r.label.clone()));
                }
                b.push(Button::new(MINE, "My Domain"));
                b.push(Button::new(SAVE, "Save an object"));
            }
            Screen::Pick { into, .. } => {
                title = "Save an object".into();
                b.push(Button::new(BACK, "Cancel"));
                lines.push("Point at an object and click it".into());
                let folder = into.as_deref().map_or_else(|| crate::folders::GAME_FOLDER.into(), name_of);
                lines.push(format!("It is saved in {folder}"));
            }
            Screen::Domain { domain, page, .. } => {
                title = domain.name.clone();
                let entries = &domain.listed.entries;
                let pages = entries.len().div_ceil(PAGE).max(1);
                b.push(Button::new(BACK, "Back"));
                b.push(Button { enabled: *page > 0, ..Button::new(PREV, "Previous") });
                b.push(Button { enabled: page + 1 < pages, ..Button::new(NEXT, "Next") });
                for (i, e) in entries.iter().enumerate().skip(page * PAGE).take(PAGE) {
                    b.push(Button::new(ENTRY0 + i as u32, entry_label(e)));
                }
                if entries.is_empty() {
                    lines.push("It holds no objects".into());
                } else {
                    lines.push("Click an object to take out a copy".into());
                    lines.push(format!("Page {} of {pages}", page + 1));
                }
                if domain.listed.cut > 0 {
                    lines.push(format!("{} more objects not shown", domain.listed.cut));
                }
            }
            Screen::Folder { listing, page, standing, domain } => {
                title = name_of(&listing.dir);
                b.push(Button::new(PLACES, "Places"));
                b.push(Button { enabled: listing.parent.is_some(), ..Button::new(UP, "Up") });
                let pages = listing.entries.len().div_ceil(PAGE).max(1);
                b.push(Button { enabled: *page > 0, ..Button::new(PREV, "Previous") });
                b.push(Button { enabled: page + 1 < pages, ..Button::new(NEXT, "Next") });
                match standing {
                    Standing::Outside => b.push(Button::new(ALLOW, "Allow this folder")),
                    Standing::Allowed => b.push(Button::new(FORGET, "Stop allowing this folder")),
                    Standing::Inside | Standing::Never => {}
                }
                if matches!(standing, Standing::Inside | Standing::Allowed) {
                    b.push(Button::new(SAVE, "Save an object here"));
                }
                if *domain {
                    b.push(Button::new(OBJECTS, "Show its objects"));
                    lines.push("This folder holds a saved domain".into());
                }
                if files_shown(*standing) && listing.entries.iter().any(|e| e.kind == EntryKind::File) {
                    lines.push(EVERYONE.into());
                }
                for (i, e) in listing.entries.iter().enumerate().skip(page * PAGE).take(PAGE) {
                    let label = match (e.kind, e.bytes) {
                        (EntryKind::Folder, _) => format!("{}/", e.name),
                        (EntryKind::File, Some(n)) => format!("{}  ({})", e.name, size_line(n)),
                        (EntryKind::File, None) => e.name.clone(),
                    };
                    b.push(Button::new(ENTRY0 + i as u32, label));
                }
                match &listing.error {
                    Some(e) => lines.push(format!("Can't open this folder: {e}")),
                    None if *standing == Standing::Never => lines.push("The game's own data; it stays private".into()),
                    None if listing.entries.is_empty() && *standing == Standing::Outside => {
                        lines.push("No folders in here".into());
                    }
                    None if listing.entries.is_empty() && *domain => {}
                    None if listing.entries.is_empty() => lines.push("Nothing here the game can use".into()),
                    None => lines.push(format!("Page {} of {pages}", page + 1)),
                }
                match (standing, listing.other_files) {
                    (Standing::Outside, _) => lines.push("Its files stay hidden until you allow it".into()),
                    (_, 0) => {}
                    (_, n) => lines.push(format!("{n} other files not shown")),
                }
                if listing.unreadable > 0 {
                    lines.push(format!("{} entries couldn't be read", listing.unreadable));
                }
                if listing.truncated {
                    lines.push(format!("Only the first {} entries are shown", browse::MAX_ENTRIES));
                }
            }
            Screen::File { path, read, unit, kind, asked, .. } => {
                title = name_of(path);
                b.push(Button::new(BACK, "Back"));
                for (i, u) in Unit::ALL.iter().enumerate() {
                    let mark = if u == unit { "> " } else { "" };
                    b.push(Button::new(UNIT0 + i as u32, format!("{mark}Units: {}", u.label())));
                }
                for (i, k) in KINDS.iter().enumerate() {
                    let mark = if k == kind { "> " } else { "" };
                    b.push(Button::new(KIND0 + i as u32, format!("{mark}Collider: {}", kind_label(*k))));
                }
                match read {
                    None => lines.push("Reading…".into()),
                    Some(Err(e)) => lines.push(format!("Can't import it: {e}")),
                    Some(Ok(f)) => {
                        let m = f.size.map(|s| s * unit.metres());
                        lines.push(format!("{} vertices, {} triangles, {} parts", f.vertices, f.triangles, f.parts));
                        lines.push(format!("Size: {:.3} x {:.3} x {:.3} m", m[0], m[1], m[2]));
                        let bounds = Bounds { min: [0.0; 3], max: f.size };
                        if let Some(g) = units::guess(&bounds, *unit) {
                            lines.push(format!("That looks wrong: maybe {}?", g.label()));
                        }
                        if f.triangles > surface::MAX_TRIANGLES {
                            lines.push(format!(
                                "It has more than {} triangles, so it will look like its collider",
                                surface::MAX_TRIANGLES
                            ));
                        } else if f.more_materials {
                            lines.push(format!("Only its first {} materials are kept", f.materials));
                        }
                        let label = if *asked { format!("Import all {} parts", f.materials) } else { "Import".into() };
                        b.push(Button::new(IMPORT, label));
                    }
                }
            }
        }
        lines.extend(self.status.lines().map(String::from));
        PanelSpec { left: true, title: Some(title), buttons: b, lines }
    }

    /// Whether button `id` would put something into the domain.
    fn brings(&self, id: u32) -> bool {
        match self.screen {
            Screen::File { .. } => id == IMPORT,
            Screen::Domain { .. } => id >= ENTRY0,
            _ => false,
        }
    }

    /// A button pressed: what it asks of the worker, if anything.
    pub fn press(&mut self, id: u32) -> Option<Effect> {
        match (&mut self.screen, id) {
            (_, PLACES) => return Some(Effect::Places),
            (Screen::Places(_), MINE) => return Some(Effect::Mine),
            (Screen::Folder { listing, domain: true, .. }, OBJECTS) => {
                return Some(Effect::Objects(listing.dir.clone()));
            }
            (Screen::Domain { page, .. }, PREV) => *page = page.saturating_sub(1),
            (Screen::Domain { domain, page, .. }, NEXT) => {
                if (*page + 1) * PAGE < domain.listed.entries.len() {
                    *page += 1;
                }
            }
            (Screen::Domain { domain, .. }, i) if i >= ENTRY0 => {
                return Some(Effect::TakeOut(domain.clone(), (i - ENTRY0) as usize));
            }
            (Screen::Places(roots), i) if i >= ENTRY0 => {
                return roots.get((i - ENTRY0) as usize).map(|r| Effect::List(r.path.clone()));
            }
            (Screen::Folder { listing, .. }, UP) => return listing.parent.clone().map(Effect::List),
            (Screen::Folder { page, .. }, PREV) => *page = page.saturating_sub(1),
            (Screen::Folder { listing, standing: Standing::Outside, .. }, ALLOW) => {
                return Some(Effect::Allow(listing.dir.clone()));
            }
            (Screen::Folder { listing, standing: Standing::Allowed, .. }, FORGET) => {
                return Some(Effect::Forget(listing.dir.clone()));
            }
            (Screen::Folder { listing, page, .. }, NEXT) => {
                if (*page + 1) * PAGE < listing.entries.len() {
                    *page += 1;
                }
            }
            (Screen::Folder { listing, .. }, i) if i >= ENTRY0 => {
                let e = listing.entries.get((i - ENTRY0) as usize)?.clone();
                if e.kind == EntryKind::Folder {
                    return Some(Effect::List(e.path));
                }
                match browse::extension(&e.name).as_str() {
                    "obj" => {}
                    OBJECT_EXT => return Some(Effect::Load(e.path)),
                    _ => return Some(Effect::Hand(e.path)),
                }
                self.status.clear();
                let back = Box::new(self.screen.clone());
                self.screen = Screen::File {
                    path: e.path.clone(),
                    read: None,
                    unit: Unit::Metre,
                    kind: ColliderKind::Decomposed,
                    asked: false,
                    back,
                };
                return Some(Effect::Read(e.path));
            }
            (Screen::Places(_) | Screen::Folder { .. }, SAVE) => {
                let into = match &self.screen {
                    Screen::Folder { listing, standing: Standing::Inside | Standing::Allowed, .. } => {
                        Some(listing.dir.clone())
                    }
                    Screen::Folder { .. } => return None,
                    _ => None,
                };
                self.status.clear();
                self.screen = Screen::Pick { into, back: Box::new(self.screen.clone()) };
            }
            (Screen::File { back, .. } | Screen::Pick { back, .. } | Screen::Domain { back, .. }, BACK) => {
                self.screen = (**back).clone();
                self.status.clear();
            }
            (Screen::File { unit, .. }, i) if (UNIT0..UNIT0 + 4).contains(&i) => {
                *unit = Unit::ALL[(i - UNIT0) as usize];
            }
            (Screen::File { kind, .. }, i) if (KIND0..KIND0 + 3).contains(&i) => *kind = KINDS[(i - KIND0) as usize],
            (Screen::File { read: Some(Ok(f)), asked: asked @ false, .. }, IMPORT) if f.materials > MANY_PARTS => {
                *asked = true;
                self.status = format!(
                    "It has {} materials, and each becomes an object of its own. That many can be slow to draw. Import it \
                     anyway?",
                    f.materials
                );
            }
            (Screen::File { path, read: Some(Ok(_)), unit, kind, .. }, IMPORT) => {
                return Some(Effect::Import { path: path.clone(), unit: *unit, kind: *kind });
            }
            _ => {}
        }
        None
    }
}

impl Browser {
    /// An object clicked while the panel waits for one.
    pub fn pick(&mut self, id: ObjectId) -> Option<Effect> {
        match &self.screen {
            Screen::Pick { into, .. } => Some(Effect::Save { id, into: into.clone() }),
            _ => None,
        }
    }
}

/// What stands below a folder's files. Choosing one asks nothing more.
const EVERYONE: &str = "Files you choose are shared with everyone here, with their names.";

/// Whether the files of a folder standing so may be shown.
fn files_shown(standing: Standing) -> bool {
    matches!(standing, Standing::Inside | Standing::Allowed)
}

/// Whether the Archive imports files with this extension itself.
fn importable(ext: &str) -> bool {
    ext == "obj" || ext == OBJECT_EXT
}

/// The first screen: the allowed folders, then where to look for others.
fn places(folders: &Folders) -> Vec<Root> {
    let allowed = folders.list().into_iter().map(|path| Root { label: name_or_path(&path), path });
    let elsewhere = browse::roots().into_iter().map(|r| Root { label: format!("Look in {}", r.label), ..r });
    allowed.chain(elsewhere).collect()
}

/// A folder's name, or the whole path where it has none (a drive).
fn name_or_path(path: &Path) -> String {
    if path.file_name().is_some() { name_of(path) } else { shown(path) }
}

/// The object's name from its file: the stem, without `/` (a path's separator, api.md 5.1), at most 64 characters.
pub fn object_name(path: &Path) -> String {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let n: String = stem.replace('/', "_").chars().take(64).collect();
    if n.trim().is_empty() { "Imported".into() } else { n }
}

fn row<T: Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

/// The name of a part drawn with the material `name`, at most `most` bytes: what pe-api takes as a name.
fn part_name(name: &str, most: usize) -> String {
    let mut out = String::new();
    for c in name.chars().map(|c| if c == '/' || c.is_control() { '_' } else { c }) {
        if out.len() + c.len_utf8() > most {
            break;
        }
        out.push(c);
    }
    if out.trim().is_empty() { "Surface".into() } else { out }
}

/// The two rows of a file's material; marble without one. Its pictures aren't brought in yet: @shader-lang's textures.
fn material_rows(m: Option<&mtl::Material>) -> [Row; 2] {
    let Some(m) = m else {
        return [
            row(Material::default()),
            row(Standard { color: IMPORT_COLOUR, roughness: 0.6, ..Standard::default() }),
        ];
    };
    let [red, green, blue] = m.color;
    let blend = if m.opacity < 1.0 { blend::BLENDED } else { blend::SOLID };
    let standard = Standard {
        color: [red, green, blue, m.opacity],
        emissive: m.emissive,
        roughness: m.roughness,
        metalness: m.metalness,
        ..Standard::default()
    };
    [row(Material { blend, ..Material::default() }), row(standard)]
}

/// The mesh as bytes that don't ride in a change: a tiny one gets corners that nothing uses.
fn too_long_to_ride(mut m: pe_mesh::DisplayMesh) -> Result<Vec<u8>, pe_mesh::MeshError> {
    fn again<T: Copy>(list: &mut Vec<T>) {
        list.extend(list.first().copied());
    }
    while m.byte_len() <= pe_world::inline::MAX_INLINE_BLOB as u64 && !m.positions.is_empty() {
        again(&mut m.positions);
        again(&mut m.normals);
        again(&mut m.uv);
        again(&mut m.tangents);
        again(&mut m.colours);
    }
    m.to_bytes()
}

/// An imported object as content (pe-world `content`): a body, with a child that collides for each of the collider's
/// shapes and one that is drawn for each of the file's materials. Without any `surfaces` it looks like its collider. The
/// exact mesh's body is static; the others are ordinary physics objects (the user: imports are physical by default).
pub fn import_content(
    name: &str,
    c: &Collider,
    surfaces: &[Surface],
    materials: &HashMap<String, mtl::Material>,
) -> Result<Content, String> {
    use pe_world::components::Collider as Solid;
    let exact = c.kind == ColliderKind::ExactMesh;
    let mut b = Builder::default();
    let body = RigidBody::default_of(if exact { body_kind::STATIC } else { body_kind::DYNAMIC });
    let top = b.top(&[row(Transform::IDENTITY), row(body)], name);
    for s in &c.shapes {
        let kind = if exact { shape_kind::MESH } else { shape_kind::HULL };
        let solid = Solid { kind, size: s.half_extents, mesh: b.blob(&s.bytes), ..Solid::default() };
        let mut rows = vec![row(Transform::IDENTITY), row(solid)];
        if surfaces.is_empty() {
            rows.push(row(Renderer { mesh: solid.mesh, size: solid.size, ..Renderer::default() }));
            rows.extend(material_rows(None));
        }
        // One name for all of them, which a change carries once.
        b.child(top, &rows, "Collision shape");
    }
    let most = (PART_NAME_BYTES / surfaces.len().max(1)).min(64);
    let mut tiny = 0;
    for s in surfaces {
        let mut mesh = s.mesh.to_bytes();
        if let Ok(m) = &mesh
            && m.len() <= pe_world::inline::MAX_INLINE_BLOB
        {
            tiny += m.len();
            if tiny > TINY_MESH_BYTES {
                mesh = too_long_to_ride(s.mesh.clone());
            }
        }
        let mesh = mesh.map_err(|e| format!("its surface can't be drawn: {e}"))?;
        let look = Renderer { mesh: b.blob(&mesh), size: s.mesh.half_extents(), ..Renderer::default() };
        let at = Transform::local(s.offset.map(f64::from));
        let [material, standard] = material_rows(materials.get(&s.material));
        b.child(top, &[row(at), row(look), material, standard], &part_name(&s.material, most));
    }
    Ok(b.finish())
}

/// The materials an `.obj` at `path` names, from the `.mtl` files beside it: those in folders the player allowed. The first
/// to describe a material counts. One that isn't there, or can't be read, leaves its materials unknown.
fn read_materials(folders: &Folders, path: &Path, libraries: &[String]) -> HashMap<String, mtl::Material> {
    use std::io::Read;
    let mut all = HashMap::new();
    for name in libraries {
        // The name first: a stranger's file could name a server.
        let Some(at) = crate::folders::beside(path, name) else { continue };
        let Ok(picked) = folders.open(&at) else { continue };
        let mut bytes = Vec::new();
        if picked.file.take(mtl::MAX_BYTES as u64).read_to_end(&mut bytes).is_err() {
            continue;
        }
        for (name, m) in mtl::parse(&bytes) {
            all.entry(name).or_insert(m);
        }
    }
    all
}

/// Reads an `.obj`, up to the importer's limit whatever the file's length says (it can grow while it is read).
fn read_obj(folders: &Folders, path: &Path) -> Result<ObjMesh, String> {
    use std::io::Read;
    let limits = ObjLimits::default();
    let picked = folders.open(path)?;
    let most = limits.max_bytes as u64;
    let mut bytes = Vec::new();
    if picked.len <= most {
        picked.file.take(most + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    }
    if picked.len > most || bytes.len() as u64 > most {
        return Err(format!("it's {}; the most an import reads is {}", size_line(picked.len), size_line(most)));
    }
    obj::parse(&bytes, &limits).map_err(|e| e.to_string())
}

/// The file of the saved domain that `dir` holds, if it does: My Domain's own, or the one an older version kept, by its
/// first bytes, so another program's `content.bin` isn't one. Only in a folder the player allowed.
fn domain_file(folders: &Folders, dir: &Path) -> Option<PathBuf> {
    use std::io::Read;
    [crate::home::CONTENT, crate::home::BEFORE].iter().map(|f| dir.join(f)).find(|at| {
        let mut head = [0; pe_world::content::MAGIC.len()];
        let read = folders.open(at).is_ok_and(|mut p| p.file.read_exact(&mut head).is_ok());
        read && head[..] == pe_world::content::MAGIC[..]
    })
}

/// Reads the saved domain in `dir`, only reading, and whether its file is damaged, so that this is only part of it.
fn read_domain(folders: &Folders, dir: &Path) -> Result<(Content, bool), String> {
    use std::io::Read;
    let at = domain_file(folders, dir).ok_or("it holds no saved domain any more")?;
    let mut head = Vec::new();
    folders.open(&at)?.file.take(pe_world::savelog::HEADER as u64).read_to_end(&mut head).map_err(|e| e.to_string())?;
    let most = crate::home::file_limit(&head, MAX_DOMAIN_BYTES);
    let too_large = || format!("its file is over {}, the most the Archive reads", size_line(most));
    let (mut c, damaged) = read_content(folders, &at, most, &too_large, "a saved domain", crate::home::read_copy)?;
    // As the home's own read does (`crate::home::Store::peek`).
    c.strip_settings();
    Ok((c, damaged))
}

/// Whether a saved object of `bytes` is small enough to bring in.
fn fits(bytes: u64) -> Result<(), String> {
    if bytes > MAX_OBJECT_BYTES { Err(too_large()) } else { Ok(()) }
}

fn too_large() -> String {
    format!("it's over {}, the most one object can bring in", size_line(MAX_OBJECT_BYTES))
}

/// Reads the content in the file at `path`, `what` it should hold, up to `most` bytes whatever the file's length says.
fn read_content<T>(
    folders: &Folders,
    path: &Path,
    most: u64,
    too_large: &dyn Fn() -> String,
    what: &str,
    decode: fn(&[u8]) -> Result<T, ContentError>,
) -> Result<T, String> {
    use std::io::Read;
    let picked = folders.open(path)?;
    let mut bytes = Vec::new();
    if picked.len <= most {
        picked.file.take(most + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    }
    if picked.len > most || bytes.len() as u64 > most {
        return Err(too_large());
    }
    decode(&bytes).map_err(|e| match e {
        ContentError::Newer(_) => {
            "a newer version of the game saved it. It hasn't been changed; updating the game opens it".to_string()
        }
        e if e.other_build() => format!("{e}. It hasn't been changed"),
        _ => format!("it isn't {what}, or it's damaged"),
    })
}

/// Reads a saved object: exactly one, whoever wrote the file (pe-world's decoder checks every byte, and the change that
/// puts it in the world is checked as any edit is).
fn read_object(folders: &Folders, path: &Path) -> Result<Content, String> {
    let c = read_content(folders, path, MAX_OBJECT_BYTES, &too_large, "a saved object", Content::decode)?;
    if c.tops().count() != 1 {
        return Err("it doesn't hold exactly one object".into());
    }
    Ok(c)
}

fn info(m: &ObjMesh) -> FileInfo {
    FileInfo {
        vertices: m.vertices.len(),
        triangles: m.triangles.len(),
        parts: m.parts.len(),
        materials: m.materials.len(),
        more_materials: m.more_materials,
        size: Bounds::of(&m.vertices).map_or([0.0; 3], |b| b.size()),
    }
}

/// The panel as the worker last published it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shown {
    /// Moves with every change of `spec`.
    pub version: u64,
    pub spec: PanelSpec,
    /// The panel waits for an object: a click on one is a [`On::Object`].
    pub picking: bool,
    /// The buttons that would bring something into the domain, by their place in `spec`.
    pub brings: Vec<usize>,
}

impl Shown {
    /// The panel for a player who can't bring anything into this domain.
    fn not_here(&mut self) {
        for &i in &self.brings {
            self.spec.buttons[i].enabled = false;
        }
        self.spec.lines.push(crate::may::NO_BRINGING.into());
    }
}

/// What a click was on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum On {
    Button(u32),
    Object(ObjectId),
}

/// A click: what it was on, the [`Shown::version`] of the panel it was made with, and where the player stands.
#[derive(Clone, Copy, Debug)]
pub struct Click {
    pub on: On,
    pub version: u64,
    pub from: TakeOutPose,
}

#[derive(Default)]
struct State {
    archives: Named,
    shown: Shown,
}

/// What the panel tells the worker.
enum Ask {
    /// A hand took an Archive: find the places to look.
    Open,
    /// The hands hold something else than before: is it an Archive?
    Look,
    Click(Click),
}

/// The worker's handle.
pub struct Archive {
    state: Arc<Mutex<State>>,
    asks: Mutex<Sender<Ask>>,
    /// Whether [`Archive::open`] has been called.
    opened: AtomicBool,
    stop: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

/// The present session's worker, a slot like the Index's: a process changes sessions in place.
static INSTALLED: Mutex<Option<Arc<Archive>>> = Mutex::new(None);

pub fn put(a: &Arc<Archive>) {
    *INSTALLED.lock().unwrap_or_else(|e| e.into_inner()) = Some(a.clone());
}

/// Takes the installed worker out only if it is `mine`. `true` if it was.
pub fn uninstall_if(mine: &Arc<Archive>) -> bool {
    let mut slot = INSTALLED.lock().unwrap_or_else(|e| e.into_inner());
    let was = slot.as_ref().is_some_and(|a| Arc::ptr_eq(a, mine));
    if was {
        *slot = None;
    }
    was
}

pub fn installed() -> Option<Arc<Archive>> {
    INSTALLED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

impl Archive {
    /// A session's worker, over its world as `member` and its own `domain`, looking in `folders` and handing files it
    /// doesn't import itself to `sinks`.
    pub fn start(
        api: Arc<dyn WorldApi>,
        member: MemberKey,
        domain: Arc<Service>,
        folders: Shared,
        sinks: Sinks,
    ) -> Option<Arc<Archive>> {
        let state = Arc::new(Mutex::new(State::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let (st, halt) = (state.clone(), stop.clone());
        let started = std::thread::Builder::new().name("pe-archive".into()).spawn(move || {
            let (here, browser) = (Here::new(domain, halt.clone()), Browser::new(Vec::new()));
            Worker { api, member, here, folders, sinks, st, browser, parsed: None, follow: None }.run(&rx, &halt);
        });
        match started {
            Ok(h) => Some(Arc::new(Archive {
                state,
                asks: Mutex::new(tx),
                opened: AtomicBool::new(false),
                stop,
                worker: Mutex::new(Some(h)),
            })),
            Err(e) => {
                crate::err!("pe-app: the Archive won't show anything: its thread didn't start ({e})");
                None
            }
        }
    }

    /// Stops the worker (its session ending), waiting up to `within`; `false` if it was left behind, in a long read or
    /// a collider's work, to end by itself.
    pub fn stop(&self, within: Duration) -> bool {
        self.stop.store(true, Ordering::Release);
        // The worker's wait for a click ends at once: its channel closes.
        *self.asks.lock().unwrap_or_else(|e| e.into_inner()) = channel().0;
        let Some(h) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take() else { return true };
        let until = Instant::now() + within;
        while !h.is_finished() {
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = h.join();
        true
    }

    /// Those of the objects the local hands hold in `view` that are Archives. The worker looks at once at one a hand has
    /// just taken.
    pub fn archives(&self, view: &FrameView) -> HashSet<ObjectId> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let asked = s.archives.asked;
        let are = s.archives.among(view);
        let ask = s.archives.asked && !asked;
        drop(s);
        if ask {
            self.ask(Ask::Look);
        }
        are
    }

    pub fn shown(&self) -> Shown {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).shown.clone()
    }

    pub fn click(&self, c: Click) {
        self.ask(Ask::Click(c));
    }

    /// A hand took an Archive.
    pub fn open(&self) {
        self.opened.store(true, Ordering::Relaxed);
        self.ask(Ask::Open);
    }

    fn ask(&self, a: Ask) {
        let _ = self.asks.lock().unwrap_or_else(|e| e.into_inner()).send(a);
    }
}

struct Worker {
    api: Arc<dyn WorldApi>,
    member: MemberKey,
    /// This session's domain, the only one the worker changes.
    here: Here,
    folders: Shared,
    sinks: Sinks,
    st: Arc<Mutex<State>>,
    browser: Browser,
    /// The `.obj` last read and its materials, kept for its import.
    parsed: Option<(PathBuf, ObjMesh, HashMap<String, mtl::Material>)>,
    /// The change an import is waiting on: the start of the spawner's line about it, since when, and what to add to
    /// that line.
    follow: Option<(String, Instant, String)>,
}

impl Worker {
    fn run(mut self, rx: &Receiver<Ask>, halt: &AtomicBool) {
        self.publish();
        let mut found: Option<Instant> = None;
        while !halt.load(Ordering::Acquire) {
            if found.is_none_or(|t| t.elapsed() >= FIND_EVERY) {
                found = Some(Instant::now());
                self.find();
            }
            self.followed();
            let wait = if self.follow.is_some() { FOLLOW_EVERY } else { FIND_EVERY };
            match rx.recv_timeout(wait) {
                Ok(Ask::Open) => {
                    if let Screen::Places(_) = self.browser.screen {
                        self.browser.screen = Screen::Places(places(&self.folders()));
                        self.publish();
                    }
                }
                Ok(Ask::Look) => self.find(),
                Ok(Ask::Click(c)) if c.version == self.version() => {
                    let effect = match c.on {
                        On::Button(b) => self.browser.press(b),
                        On::Object(id) => self.browser.pick(id),
                    };
                    if let Some(e) = effect {
                        self.publish();
                        self.carry_out(e, c.from);
                    }
                    self.publish();
                }
                // Made on a panel that has changed since: the button may be another by now.
                Ok(Ask::Click(_)) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// The allowed folders as they are now. A copy, so another session's worker never waits
    /// while this one lists, reads or writes; only an allow or a forget holds the list as it saves it.
    fn folders(&self) -> Folders {
        self.folders.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn version(&self) -> u64 {
        self.st.lock().unwrap_or_else(|e| e.into_inner()).shown.version
    }

    fn publish(&self) {
        let spec = self.browser.spec();
        let mut s = self.st.lock().unwrap_or_else(|e| e.into_inner());
        if s.shown.spec != spec || s.shown.version == 0 {
            let picking = matches!(self.browser.screen, Screen::Pick { .. });
            let brings = (spec.buttons.iter().enumerate().filter(|(_, b)| self.browser.brings(b.id))).map(|(i, _)| i);
            let brings = brings.collect();
            s.shown = Shown { version: s.shown.version + 1, spec, picking, brings };
        }
    }

    fn say(&mut self, status: String) {
        self.browser.status = status;
        self.publish();
    }

    fn find(&self) {
        let c = crate::index::reader(self.member);
        Named::look(&self.st, |s| &mut s.archives, &*self.api, &c, ARCHIVE_NAME);
    }

    /// `line` is [`Here::insert`]'s, "Importing cube…": from now on, look for that change's result, which the spawner says
    /// as "Importing cube: …".
    /// `note` is added to it.
    fn queued(&mut self, line: String, note: String) -> String {
        self.follow = Some((format!("{}:", line.trim_end_matches('…')), Instant::now(), note));
        line
    }

    /// The import's change was made or refused: say so.
    fn followed(&mut self) {
        let Some((what, since, note)) = &self.follow else { return };
        let line = self.here.domain().change_status().filter(|l| l.starts_with(what.as_str()));
        match line {
            Some(line) => {
                let line = line + note;
                self.follow = None;
                self.say(line);
            }
            // Another change's line took its place first: the object says it for itself.
            None if since.elapsed() >= FOLLOW_FOR => self.follow = None,
            None => {}
        }
    }

    fn carry_out(&mut self, e: Effect, from: TakeOutPose) {
        match e {
            Effect::Places => self.browser = Browser::new(places(&self.folders())),
            Effect::List(dir) => self.browser = self.list(&dir, String::new()),
            Effect::Allow(dir) => {
                let line = match self.folders.lock().unwrap_or_else(|e| e.into_inner()).allow(&dir) {
                    Ok(()) => format!("{} is allowed", name_of(&dir)),
                    Err(e) => format!("{} isn't allowed: {e}", name_of(&dir)),
                };
                crate::out!("archive: {line}");
                self.browser = self.list(&dir, line);
            }
            Effect::Forget(dir) => {
                let line = match self.folders.lock().unwrap_or_else(|e| e.into_inner()).forget(&dir) {
                    Ok(()) => format!("{} isn't allowed any more", name_of(&dir)),
                    Err(e) => e,
                };
                crate::out!("archive: {line}");
                self.browser = self.list(&dir, line);
            }
            Effect::Read(path) => {
                let got = read_obj(&self.folders(), &path);
                if let Screen::File { path: at, read, .. } = &mut self.browser.screen
                    && *at == path
                {
                    *read = Some(got.as_ref().map(info).map_err(Clone::clone));
                }
                self.parsed = got.ok().map(|m| {
                    let materials = read_materials(&self.folders(), &path, &m.libraries);
                    (path, m, materials)
                });
            }
            Effect::Import { path, unit, kind } => {
                self.say(format!("Working out {}'s shape…", object_name(&path)));
                let line = self.import(&path, unit, kind, from);
                self.say(line);
            }
            Effect::Save { id, into } => {
                let line = self.save(id, into.as_deref()).unwrap_or_else(|e| format!("Not saved: {e}"));
                crate::out!("archive: {line}");
                self.browser = match into {
                    Some(dir) => self.list(&dir, line),
                    None => Browser { screen: Screen::Places(places(&self.folders())), status: line },
                };
            }
            Effect::Load(path) => {
                let line = match self.load(&path, from) {
                    Ok(line) => line,
                    Err(e) => format!("{}: {e}", name_of(&path)),
                };
                self.say(line);
            }
            Effect::Mine => {
                let got = self.here.domain().saved_home();
                self.show_domain("My Domain".into(), got);
            }
            Effect::Objects(dir) => {
                let got = read_domain(&self.folders(), &dir);
                let damaged = got.as_ref().is_ok_and(|g| g.1);
                self.show_domain(name_of(&dir), got.map(|g| Arc::new(g.0)));
                if damaged {
                    self.say(PART_READ.into());
                }
            }
            Effect::TakeOut(domain, entry) => {
                let line = self.take_out(&domain, entry, from).unwrap_or_else(|e| e);
                self.say(line);
            }
            Effect::Hand(path) => {
                let name = name_of(&path);
                self.say(format!("Bringing in {name}…"));
                let line = self.hand(&path, from).unwrap_or_else(|e| format!("{name}: {e}"));
                self.say(line);
            }
        }
    }

    /// `dir` as the browser shows it: its folders, and its files only where the player allowed them.
    fn list(&self, dir: &Path, status: String) -> Browser {
        let folders = self.folders();
        folders.prepare(dir);
        let standing = folders.standing(dir);
        let domain = files_shown(standing) && domain_file(&folders, dir).is_some();
        let sinks = &self.sinks;
        let files = files_shown(standing);
        let listing = match standing {
            Standing::Never => Listing::empty(dir),
            _ => {
                let mut l = browse::list(dir, &|x| files && (importable(x) || sinks.iter().any(|s| s.takes(x))));
                folders.hide(&mut l);
                l
            }
        };
        Browser { screen: Screen::Folder { listing, page: 0, standing, domain }, status }
    }

    /// Shows the objects of the saved domain `name`, or why it can't.
    fn show_domain(&mut self, name: String, got: Result<Arc<Content>, String>) {
        match got {
            Ok(content) => {
                let listed = self.here.domain().saved_entries(&content);
                let domain = Arc::new(SavedDomain { name, content, listed });
                let back = Box::new(self.browser.screen.clone());
                self.browser = Browser { screen: Screen::Domain { domain, page: 0, back }, status: String::new() };
            }
            Err(e) => self.browser.status = e,
        }
    }

    /// Puts a copy of entry `entry` of a saved domain's list in front of the player.
    fn take_out(&mut self, d: &SavedDomain, entry: usize, from: TakeOutPose) -> Result<String, String> {
        let Some(Key::Saved(i)) = d.listed.entries.get(entry).map(|e| e.key) else {
            return Err("That object isn't on the list any more".into());
        };
        let (name, piece) = self.here.domain().saved_piece(&d.content, i)?;
        let line = self.here.insert("Taking out", &name, &piece, from)?;
        Ok(self.queued(line, String::new()))
    }

    fn import(&mut self, path: &Path, unit: Unit, kind: ColliderKind, from: TakeOutPose) -> String {
        let name = object_name(path);
        let Some((_, mesh, materials)) = self.parsed.as_ref().filter(|(p, ..)| p == path) else {
            return format!("{name}: it has to be read again");
        };
        let Some(baked) = units::bake(mesh, unit) else { return format!("{name}: it has no vertices") };
        let c = match collider::compute(&baked, kind) {
            Ok(c) => c,
            Err(e) => return format!("{name}: {e}"),
        };
        let bytes = |s: &[Surface]| s.iter().map(|s| s.mesh.byte_len()).sum::<u64>();
        let (surfaces, plain) = match surface::compute(mesh, &baked) {
            Ok(s) if bytes(&s) <= MAX_SURFACE_BYTES => (s, String::new()),
            Ok(_) => (Vec::new(), " (it looks like its collider: its surface is too large)".into()),
            Err(e) => (Vec::new(), format!(" (it looks like its collider: {e})")),
        };
        let mut content = match import_content(&name, &c, &surfaces, materials) {
            Ok(content) => content,
            Err(e) => return format!("{name}: {e}"),
        };
        // So that it can be moved whole in a large domain too, if it isn't too large (world-model.md 3.5). Only here: what
        // is taken out or brought back stays as it was kept, also when somebody had taken it apart.
        content.make_one(0);
        let line = self.here.insert("Importing", &name, &content, from);
        let note = match c.dropped {
            0 => String::new(),
            1 => " (1 part is too thin to be solid)".into(),
            n => format!(" ({n} parts are too thin to be solid)"),
        } + &plain;
        line.map(|l| self.queued(l, note)).unwrap_or_else(|e| e)
    }

    /// Writes the object `id` belongs to into `into`, or the game's own folder: the line that says where.
    fn save(&self, id: ObjectId, into: Option<&Path>) -> Result<String, String> {
        let (name, piece) = self.here.domain().copy_of(id)?;
        let bytes = piece.encode();
        fits(bytes.len() as u64).map_err(|e| format!("{name}: {e}"))?;
        // A name of dots and spaces alone, or ending in a slash, would leave only the extension.
        let stem = name.replace(['/', '\\'], "_");
        let stem = if stem.trim_matches(['.', ' ']).is_empty() { "Object" } else { stem.as_str() };
        let at = self.folders().write(into, &format!("{stem}.{OBJECT_EXT}"), &bytes)?;
        let scripts = if piece.skipped_rows > 0 { " (its scripts aren't saved yet)" } else { "" };
        Ok(format!("Saved {}{scripts}{}", name_of(&at), crate::mydomain::kept_back_note(&piece)))
    }

    /// Puts a copy of the object saved at `path` in front of the player.
    fn load(&mut self, path: &Path, from: TakeOutPose) -> Result<String, String> {
        let piece = read_object(&self.folders(), path)?;
        let name = piece.top_view(0).map(|v| v.name).filter(|n| !n.is_empty()).unwrap_or_else(|| object_name(path));
        if let Some(why) = crate::mydomain::copy_refused(&piece, Some(self.member), &name, "take out") {
            return Err(why);
        }
        let line = self.here.insert("Bringing in", &name, &piece, from)?;
        Ok(self.queued(line, String::new()))
    }

    fn hand(&mut self, path: &Path, from: TakeOutPose) -> Result<String, String> {
        let ext = browse::extension(&name_of(path));
        let file = self.folders().open(path)?;
        let sink = self.sinks.iter_mut().find(|s| s.takes(&ext)).ok_or("nothing in the game uses it")?;
        let line = sink.picked(vec![file], &self.here, from).pop().unwrap_or(Err("nothing took it".into()))?;
        // Below the line, and below the result that takes its place.
        let below = sink.still_tells().map(|t| format!("\n{t}")).unwrap_or_default();
        Ok(self.queued(line, below.clone()) + &below)
    }
}

/// The panel's last line in the window, where the button that took the Archive presses its panel too.
const PUT_DOWN: &str = "To put it down, click beside this panel";

/// The menu (or nothing) with the Archive: its panel, clicked by the other hand, while a local hand holds one.
pub struct ArchiveUi {
    inner: Option<Box<dyn Ui>>,
    panel: Option<MenuPanel>,
    near: pe_render::near::Near,
}

impl ArchiveUi {
    pub fn new(inner: Option<Box<dyn Ui>>) -> ArchiveUi {
        ArchiveUi { inner, panel: None, near: Default::default() }
    }
}

impl Ui for ArchiveUi {
    fn frame(&mut self, input: &UiInput) -> UiOutput {
        let mut out = self.inner.as_mut().map(|u| u.frame(input)).unwrap_or_default();
        let (Some(archive), Some(view)) = (installed(), &input.view) else {
            self.panel = None;
            return out;
        };
        let Some(held) = crate::artifact::held(view, &archive.archives(view)) else {
            self.panel = None;
            return out;
        };
        self.held(&archive, held, view, input, &mut out);
        out
    }
}

impl ArchiveUi {
    /// The panel of the Archive `held` by the hand with the pointer `hand`.
    fn held(
        &mut self,
        archive: &Archive,
        (held, hand): (ObjectId, usize),
        view: &FrameView,
        input: &UiInput,
        out: &mut UiOutput,
    ) {
        // The holding hand's place: its own pointer's origin, or (in the window) the mouse's.
        let of = |p: usize| input.rays.iter().find(|r| r.pointer == p);
        let Some(own) = of(hand).or_else(|| of(2)) else { return };
        out.stays |= !input.draw_rays;
        let aside = if hand == 0 { -ASIDE } else { ASIDE };
        // Just taken, or held as the player arrived in this domain.
        if self.panel.is_none() || !archive.opened.load(Ordering::Relaxed) {
            archive.open();
        }
        let mut shown = archive.shown();
        if !shown.brings.is_empty() && !May::here(crate::mydomain::installed().and_then(|s| s.me())).bring {
            shown.not_here();
        }
        if !input.draw_rays {
            shown.spec.lines.push(PUT_DOWN.into());
        }
        let scale = PANEL_SCALE * input.scale;
        let p = self.panel.get_or_insert_with(|| MenuPanel::new(shown.spec.clone(), input.head, scale));
        (p.spec, p.scale) = (shown.spec, scale);
        crate::artifact::place(p, own.origin, input, ABOVE_HAND, aside);
        // The clicking pointer: the other hand in VR, the mouse in the window. A press the menu took isn't the panel's.
        let clicker = if input.draw_rays { of(1 - hand) } else { of(2) };
        let mut hover = None;
        let clicker = clicker.filter(|r| !out.took[r.pointer]);
        // The whole panel takes its presses, also between its buttons, and nothing behind it is pointed at.
        let on_panel = clicker.filter(|r| p.hit(r.origin, r.dir).is_some());
        if let Some(r) = on_panel {
            out.took[r.pointer] = r.clicks > 0 || r.pressed;
            out.over |= !input.draw_rays;
        }
        // What it points at: a button, or, while the panel waits for one, the nearest object.
        let aimed = clicker.and_then(|r| {
            let button = p.aimed(r.origin, r.dir).map(|(id, hit)| (r, On::Button(id), hit.distance));
            button.or_else(|| {
                let reach = crate::index::REACH * input.scale;
                let markers = pe_render::markers::shown().load(Ordering::Relaxed);
                let hit = (shown.picking && on_panel.is_none())
                    .then(|| crate::index::pick(&mut self.near, view, r.origin, r.dir, reach, held, markers))?;
                hit.map(|(id, at)| (r, On::Object(id), at))
            })
        });
        if let Some((r, on, distance)) = aimed {
            if let On::Button(id) = on {
                hover = Some(id);
            }
            out.took[r.pointer] = r.clicks > 0 || r.pressed;
            let (eye, end) = (input.head.pos, r.at(distance));
            if input.draw_rays
                && let Some(o) = ray_overlay(r.origin, end, eye, 0.002 * input.scale)
            {
                out.overlays.push(o);
            }
            out.overlays.push(cursor_overlay(end, eye, 0.012 * input.scale));
            let live = match on {
                On::Button(id) => p.spec.buttons.iter().any(|b| b.id == id && b.enabled),
                On::Object(_) => true,
            };
            if r.clicks > 0 && live {
                let floor_y = (view.heads.iter().any(|h| h.own)).then(|| (view.local_rig.pos - Pos::ORIGIN).0[1]);
                let from = TakeOutPose { head: input.head, floor_y };
                archive.click(Click { on, version: shown.version, from });
            }
        }
        out.overlays.push(p.overlay(hover, None));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUBE: &str = "v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nv 0 0 1\nv 1 0 1\nv 1 1 1\nv 0 1 1\n\
f 1 4 3 2\nf 5 6 7 8\nf 1 2 6 5\nf 2 3 7 6\nf 3 4 8 7\nf 4 1 5 8\n";

    /// An L of two boxes (concave: a decomposition finds parts).
    const L: &str = "v 0 0 0\nv 2 0 0\nv 2 1 0\nv 1 1 0\nv 1 2 0\nv 0 2 0\nv 0 0 1\nv 2 0 1\nv 2 1 1\nv 1 1 1\n\
v 1 2 1\nv 0 2 1\nf 1 6 5 4\nf 1 4 3 2\nf 7 8 9 10\nf 7 10 11 12\nf 1 2 8 7\nf 2 3 9 8\nf 3 4 10 9\nf 4 5 11 10\n\
f 5 6 12 11\nf 6 1 7 12\n";

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pe-app-archive-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("models")).unwrap();
        std::fs::write(d.join("models").join("cube.obj"), CUBE).unwrap();
        std::fs::write(d.join("models").join("song.ogg"), b"abc").unwrap();
        d
    }

    fn labels(s: &PanelSpec) -> Vec<String> {
        s.buttons.iter().map(|b| b.label.clone()).collect()
    }

    fn collider_of(obj: &str, kind: ColliderKind) -> Collider {
        let m = obj::parse(obj.as_bytes(), &ObjLimits::default()).unwrap();
        collider::compute(&units::bake(&m, Unit::Metre).unwrap(), kind).unwrap()
    }

    /// An `.obj` as an import makes it.
    fn imported(obj: &str, kind: ColliderKind, materials: &str) -> Content {
        named("L", obj, kind, materials)
    }

    fn named(name: &str, obj: &str, kind: ColliderKind, materials: &str) -> Content {
        let m = obj::parse(obj.as_bytes(), &ObjLimits::default()).unwrap();
        let surfaces = surface::compute(&m, &units::bake(&m, Unit::Metre).unwrap()).unwrap();
        import_content(name, &collider_of(obj, kind), &surfaces, &mtl::parse(materials.as_bytes())).unwrap()
    }

    fn row_of<T: Component>(c: &Content, item: usize) -> Option<T> {
        let (_, bytes) = c.items[item].rows.iter().find(|(id, _)| *id == T::ID)?;
        bytemuck::try_pod_read_unaligned(bytes).ok()
    }

    #[test]
    fn the_browser_walks_into_a_folder_picks_a_file_and_imports_with_the_choices() {
        let d = scratch("walk");
        let list = |dir: &Path| Screen::Folder {
            listing: browse::list(dir, &|e| e == "obj" || e == "ogg"),
            page: 0,
            standing: Standing::Inside,
            domain: false,
        };
        let mut b = Browser::new(vec![Root { label: "Here".into(), path: d.clone() }]);
        assert_eq!(labels(&b.spec()), ["Here", "My Domain", "Save an object"]);
        assert_eq!(b.press(ENTRY0), Some(Effect::List(d.clone())));
        b.screen = list(&d);
        assert_eq!(labels(&b.spec())[4..], ["Save an object here", "models/"]);
        let models = d.join("models");
        assert_eq!(b.press(ENTRY0), Some(Effect::List(models.clone())));
        b.screen = list(&models);
        // A file the Archive doesn't import goes to the sinks, and the listing stays.
        assert_eq!(b.press(ENTRY0 + 1), Some(Effect::Hand(models.join("song.ogg"))));
        let cube = models.join("cube.obj");
        assert_eq!(b.press(ENTRY0), Some(Effect::Read(cube.clone())));
        // No Import until the file has been read; a read error is shown, and an import offered only after a good one.
        assert_eq!(b.press(IMPORT), None);
        let mut told = |r| {
            if let Screen::File { read, .. } = &mut b.screen {
                *read = Some(r);
            }
            b.spec()
        };
        let bad = told(Err("bad".into()));
        assert!(bad.lines.iter().any(|l| l.contains("bad")) && !labels(&bad).contains(&"Import".to_string()));
        let small =
            FileInfo { vertices: 8, triangles: 12, parts: 1, materials: 1, more_materials: false, size: [100.0; 3] };
        let s = told(Ok(small));
        assert!(s.lines.iter().any(|l| l.contains("maybe cm")), "{:?}", s.lines);
        b.press(UNIT0 + 1);
        b.press(KIND0 + 1);
        assert!(!b.spec().lines.iter().any(|l| l.contains("maybe")), "{:?}", b.spec().lines);
        assert_eq!(
            b.press(IMPORT),
            Some(Effect::Import { path: cube, unit: Unit::Centimetre, kind: ColliderKind::SingleHull })
        );
        b.press(BACK);
        assert_eq!(b.press(UP), Some(Effect::List(d.clone())));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn who_may_not_bring_things_in_reads_why() {
        let buttons = vec![Button::new(BACK, "Back"), Button::new(IMPORT, "Import")];
        let spec = PanelSpec { left: true, title: None, buttons, lines: Vec::new() };
        let mut s = Shown { version: 1, spec, picking: false, brings: vec![1] };
        s.not_here();
        assert_eq!(s.spec.buttons.iter().map(|b| b.enabled).collect::<Vec<_>>(), [true, false]);
        assert_eq!(s.spec.lines, [crate::may::NO_BRINGING]);
        let mut b = Browser::new(Vec::new());
        assert!(!b.brings(ENTRY0), "a place");
        b.screen = Screen::Pick { into: None, back: Box::new(b.screen.clone()) };
        assert!(!b.brings(ENTRY0) && !b.brings(IMPORT));
    }

    /// Outside the allowed folders the panel names folders and no file; allowing one shows its files, and an allowed
    /// folder can be given back.
    #[test]
    fn a_folder_outside_shows_no_files_and_offers_to_be_allowed() {
        let d = scratch("outside");
        let models = d.join("models");
        let shown = |standing, takes: bool| {
            let mut b = Browser::new(Vec::new());
            b.screen = Screen::Folder { listing: browse::list(&models, &|_| takes), page: 0, standing, domain: false };
            b
        };
        let mut out = shown(Standing::Outside, false);
        assert_eq!(labels(&out.spec())[4..], ["Allow this folder"]);
        assert!(out.spec().lines.iter().any(|l| l.contains("until you allow it")), "{:?}", out.spec().lines);
        let says_who = |b: &Browser| b.spec().lines.iter().any(|l| l == EVERYONE);
        assert!(!says_who(&out) && !says_who(&shown(Standing::Allowed, false)), "no file to choose");
        assert_eq!(out.press(FORGET), None);
        assert_eq!(out.press(ALLOW), Some(Effect::Allow(models.clone())));
        let mut on = shown(Standing::Allowed, true);
        assert_eq!(labels(&on.spec())[4], "Stop allowing this folder");
        assert_eq!(labels(&on.spec()).len(), 8, "with Save an object here, and its two files");
        assert!(says_who(&on) && says_who(&shown(Standing::Inside, true)));
        assert_eq!(on.press(ALLOW), None);
        assert_eq!(on.press(FORGET), Some(Effect::Forget(models)));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A body whose children collide or are drawn, never both: what it looks like is the file's own surface, in the file's
    /// materials.
    #[test]
    fn an_import_collides_by_its_parts_and_is_drawn_by_its_materials() {
        use pe_world::components::Collider as Solid;
        let c = collider_of(L, ColliderKind::Decomposed);
        assert!(c.shapes.len() > 1);
        let obj = L.replacen("f 1 6 5 4", "f 1 6 5 4\nusemtl a/glass", 1);
        let content = imported(&obj, ColliderKind::Decomposed, "newmtl a/glass\nKd 0 0.5 1\nd 0.25\nPr 0.1\n");
        assert_eq!(content.tops().count(), 1);
        assert_eq!(content.items.len(), 1 + c.shapes.len() + 2);
        let body = row_of::<RigidBody>(&content, 0).expect("the top is the body");
        assert_eq!(body.kind, body_kind::DYNAMIC);
        assert!(row_of::<Solid>(&content, 0).is_none() && row_of::<Renderer>(&content, 0).is_none());
        let (solid, drawn): (Vec<_>, Vec<_>) =
            (1..content.items.len()).partition(|&i| row_of::<Solid>(&content, i).is_some());
        assert_eq!((solid.len(), drawn.len()), (c.shapes.len(), 2));
        assert!(solid.iter().all(|&i| row_of::<Renderer>(&content, i).is_none()));
        assert!((1..content.items.len()).all(|i| row_of::<RigidBody>(&content, i).is_none()), "one body");
        assert!(c.shapes.iter().all(|s| content.blobs.values().any(|b| *b == s.bytes)));
        // The face before any `usemtl` is marble, the rest what the `.mtl` says.
        let look = |i: usize| (row_of::<Material>(&content, i).unwrap(), row_of::<Standard>(&content, i).unwrap());
        assert_eq!((look(drawn[0]).0.blend, look(drawn[0]).1.color), (blend::SOLID, IMPORT_COLOUR));
        let (material, glass) = look(drawn[1]);
        assert_eq!((material.blend, glass.color, glass.roughness), (blend::BLENDED, [0.0, 0.5, 1.0, 0.25], 0.1));
        let names: Vec<_> = drawn.iter().map(|&i| content.item_view(i as u32).unwrap().name).collect();
        assert_eq!(names, ["Surface", "a_glass"]);
        // Each mesh is where the file has it: its place and its size reach the model's own bounds, 2 m by 2 m by 1 m.
        for &i in &drawn {
            let (r, t) = (row_of::<Renderer>(&content, i).unwrap(), row_of::<Transform>(&content, i).unwrap());
            let mesh = pe_mesh::DisplayMesh::read(&content.blobs[&r.mesh.hash]).expect("a display mesh");
            assert_eq!(mesh.half_extents(), r.size);
            assert!((0..3).all(|k| t.pos[k].abs() + f64::from(r.size[k]) <= 2.0 + 1e-6), "{t:?} {:?}", r.size);
        }
        assert_eq!(row_of::<RigidBody>(&imported(L, ColliderKind::ExactMesh, ""), 0).unwrap().kind, body_kind::STATIC);
    }

    /// Past 64 materials Import asks, and a second press does it; the names of that many parts still fit one change.
    #[test]
    fn many_materials_are_asked_about_first() {
        let info = |materials| FileInfo {
            vertices: 8,
            triangles: 12,
            parts: 1,
            materials,
            more_materials: false,
            size: [1.0; 3],
        };
        let path = PathBuf::from("many.obj");
        let card = |materials| Browser {
            screen: Screen::File {
                path: path.clone(),
                read: Some(Ok(info(materials))),
                unit: Unit::Metre,
                kind: ColliderKind::SingleHull,
                asked: false,
                back: Box::new(Screen::Places(Vec::new())),
            },
            status: String::new(),
        };
        let import = Some(Effect::Import { path: path.clone(), unit: Unit::Metre, kind: ColliderKind::SingleHull });
        assert_eq!(card(MANY_PARTS).press(IMPORT), import);
        let mut many = card(MANY_PARTS + 1);
        assert_eq!(many.press(IMPORT), None);
        assert!(many.spec().lines.iter().any(|l| l.contains("65 materials")), "{:?}", many.spec().lines);
        assert!(labels(&many.spec()).contains(&"Import all 65 parts".to_string()));
        assert_eq!(many.press(IMPORT), import);

        let faces: String = (0..200).map(|k| format!("usemtl {k:03}{}\nf 1 2 3\n", "é".repeat(60))).collect();
        let content = imported(&format!("{CUBE}{faces}"), ColliderKind::SingleHull, "");
        let small: usize = content.blobs.values().map(Vec::len).filter(|&n| n <= 256).sum();
        assert!(small <= pe_api::edit::INLINE_MAX, "{small} bytes of names");
    }

    /// A file of far more materials than are kept, each on a tiny mesh of its own, is still one change the home accepts,
    /// with a collider of many hulls in it too.
    #[test]
    fn a_model_of_very_many_tiny_parts_is_accepted_in_the_home() {
        use pe_seams::world_api::{ApplyOpts, Mode, Status};
        let faces: String = (0..1_100)
            .map(|k| {
                let (x, z) = (k as f32 * 0.01, 0.3 + k as f32 * 0.001);
                format!("v {x} 0 0\nv {x} 1 0\nv {x} 0 {z}\nusemtl {k}\nf -3 -2 -1\n")
            })
            .collect();
        let m = obj::parse(format!("{CUBE}{faces}").as_bytes(), &ObjLimits::default()).unwrap();
        let surfaces = surface::compute(&m, &units::bake(&m, Unit::Metre).unwrap()).unwrap();
        // As many hulls as a collider has at most, of as many corners each, and no two alike.
        let ball = |k: usize| -> String {
            let at = |i: usize| {
                let y: f64 = 1.0 - (2 * i + 1) as f64 / 64.0;
                let (r, a) = ((1.0 - y * y).sqrt(), i as f64 * 2.399_963);
                let size = 1.0 + k as f64 * 0.05;
                format!("v {} {} {}\n", r * a.cos() * size, y * size, r * a.sin() * size)
            };
            (0..64).map(at).chain((0..62).map(|i| format!("f 1 {} {}\n", i + 2, i + 3))).collect()
        };
        let hulls = (0..16).map(|k| collider_of(&ball(k), ColliderKind::SingleHull));
        let mut c = hulls.reduce(|mut a, b| {
            a.shapes.extend(b.shapes);
            a
        });
        let c = c.as_mut().unwrap();
        c.kind = ColliderKind::Decomposed;
        assert_eq!(c.shapes.len(), 16);
        let content = import_content(&"é".repeat(60), c, &surfaces, &HashMap::new()).unwrap();
        assert_eq!(content.items.len(), 1 + 16 + obj::MAX_MATERIALS);
        let me = MemberKey([1; 32]);
        let snap = home(&[me], pe_world::BlobStore::default()).snapshot(pe_seams::Frame(0));
        let head = pe_render::pose::WorldPose { pos: Pos::ORIGIN, rot: glam::DQuat::IDENTITY };
        let from = TakeOutPose { head: head.moved(glam::DVec3::Y * 1.6), floor_y: Some(1.0) };
        let tx = crate::mydomain::take_out_tx(&content, 0, &snap, None, Some(from), None).expect("a place");
        let line = pe_world::preset::m1_line();
        let facts =
            crate::api::Facts { world_name: "Home".into(), line, rate: pe_seams::SimRate::DEFAULT, me: Some(me) };
        let api = crate::api::Ports::new(snap.clone(), facts, || {}).api();
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        let o = api.apply(&crate::spawn::person(me), tx, &dry).expect("an answer");
        assert_eq!(o.status, Status::Accepted, "{:?}", o.refusal);
    }

    /// A model too detailed to draw, or with nothing to draw, still comes in, and looks like its collider.
    #[test]
    fn a_model_without_a_surface_looks_like_its_collider() {
        use pe_world::components::Collider as Solid;
        let c = collider_of(L, ColliderKind::Decomposed);
        let content = import_content("L", &c, &[], &HashMap::new()).unwrap();
        assert_eq!(content.items.len(), 1 + c.shapes.len());
        for i in 1..content.items.len() {
            let (solid, look) = (row_of::<Solid>(&content, i).unwrap(), row_of::<Renderer>(&content, i).unwrap());
            assert_eq!((look.mesh, look.size), (solid.mesh, solid.size));
            assert_eq!(row_of::<Standard>(&content, i).unwrap().color, IMPORT_COLOUR);
        }
        let mut b = Browser::new(Vec::new());
        let huge = FileInfo {
            vertices: 8,
            triangles: surface::MAX_TRIANGLES + 1,
            parts: 1,
            materials: 1,
            more_materials: false,
            size: [1.0; 3],
        };
        b.screen = Screen::File {
            path: "huge.obj".into(),
            read: Some(Ok(huge)),
            unit: Unit::Metre,
            kind: ColliderKind::Decomposed,
            asked: false,
            back: Box::new(Screen::Places(Vec::new())),
        };
        assert!(b.spec().lines.iter().any(|l| l.contains("look like its collider")), "it is said before Import");
        assert!(labels(&b.spec()).contains(&"Import".to_string()));
    }

    /// The `.mtl` beside the file is read, and one outside the folders the player allowed isn't.
    #[test]
    fn materials_come_from_beside_the_file_and_only_from_allowed_folders() {
        let d = scratch("mtl");
        let (data, models) = (d.join("data"), d.join("models"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(models.join("a b.mtl"), "newmtl red\nKd 1 0 0\n").unwrap();
        std::fs::write(d.join("out.mtl"), "newmtl blue\nKd 0 0 1\n").unwrap();
        let mut folders = Folders::load(&data);
        folders.allow(&models).unwrap();
        let named = ["gone.mtl", "a b.mtl", "../out.mtl"].map(String::from);
        let got = read_materials(&folders, &models.join("cube.obj"), &named);
        assert_eq!(got.keys().collect::<Vec<_>>(), ["red"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// "Save an object" waits for one: a click on it asks for the save into the folder shown, Cancel goes back, and a
    /// folder that isn't allowed never offers it.
    #[test]
    fn saving_waits_for_an_object_and_goes_into_the_folder_shown() {
        let id = ObjectId::from_u128(7);
        let d = PathBuf::from("models");
        let folder = |standing| Screen::Folder { listing: Listing::empty(&d), page: 0, standing, domain: false };
        let mut b = Browser::new(Vec::new());
        assert_eq!(b.pick(id), None, "not waiting");
        b.press(SAVE);
        assert_eq!(b.pick(id), Some(Effect::Save { id, into: None }));
        b.screen = folder(Standing::Allowed);
        b.press(SAVE);
        assert_eq!(labels(&b.spec()), ["Cancel"]);
        assert_eq!(b.pick(id), Some(Effect::Save { id, into: Some(d.clone()) }));
        b.press(BACK);
        assert_eq!(b.screen, folder(Standing::Allowed));
        b.screen = folder(Standing::Outside);
        b.press(SAVE);
        assert_eq!(b.screen, folder(Standing::Outside));
    }

    /// An object saved to a file reads back the same; a stranger's bytes, a file of several objects and a file outside
    /// the allowed folders are refusals.
    #[test]
    fn a_saved_object_reads_back_and_a_bad_file_is_refused() {
        let d = scratch("object");
        let mut folders = Folders::load(&d.join("data"));
        folders.allow(&d.join("models")).unwrap();
        let chair = named("Chair", L, ColliderKind::Decomposed, "");
        let at = folders.write(Some(&d.join("models")), "Chair.peobject", &chair.encode()).unwrap();
        assert_eq!(read_object(&folders, &at), Ok(chair.clone()));
        let mut two = chair.clone();
        two.append(&chair);
        for (name, bytes) in
            [("two", two.encode()), ("cut", chair.encode()[..200].to_vec()), ("not", b"hello".to_vec())]
        {
            let at = folders.write(Some(&d.join("models")), &format!("{name}.peobject"), &bytes).unwrap();
            assert!(read_object(&folders, &at).is_err(), "{name}");
        }
        assert!(folders.write(Some(&d), "Chair.peobject", b"x").is_err(), "not an allowed folder");
        std::fs::write(d.join("Chair.peobject"), chair.encode()).unwrap();
        assert!(read_object(&folders, &d.join("Chair.peobject")).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A file saved by a later version, whose format has a higher number, says so and is left as it was.
    #[test]
    fn an_object_a_newer_version_saved_is_refused_as_that_and_left_alone() {
        let d = scratch("newer");
        let mut folders = Folders::load(&d.join("data"));
        folders.allow(&d.join("models")).unwrap();
        let mut bytes = named("Chair", CUBE, ColliderKind::SingleHull, "").encode();
        // The format's number: two bytes after the 16 of the magic.
        bytes[16..18].copy_from_slice(&u16::MAX.to_le_bytes());
        let at = d.join("models").join("Chair.peobject");
        std::fs::write(&at, &bytes).unwrap();
        let why = read_object(&folders, &at).unwrap_err();
        assert!(why.contains("a newer version of the game saved it") && why.contains("updating"), "{why}");
        assert_eq!(std::fs::read(&at).unwrap(), bytes);
        // Another build's, in this format: its first component (after the magic, the number, the hash and the table's
        // count) is in another layout.
        let mut bytes = named("Chair", CUBE, ColliderKind::SingleHull, "").encode();
        bytes[16 + 2 + 32 + 8 + 16] ^= 1;
        pe_world::test_util::rehash(&mut bytes);
        std::fs::write(&at, &bytes).unwrap();
        let why = read_object(&folders, &at).unwrap_err();
        assert!(why.contains("another version of the game made it") && why.contains("hasn't been changed"), "{why}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn names_come_from_the_file() {
        assert_eq!(object_name(Path::new("/x/My Chair.obj")), "My Chair");
        assert_eq!(object_name(Path::new("/x/.obj")), ".obj");
    }

    /// The worker over the plane's world, that world's ports, and the test's folder.
    fn started(tag: &str) -> (Arc<Archive>, crate::api::Ports, PathBuf) {
        let snap = crate::serve::tests::plane();
        let me = MemberKey([1; 32]);
        let facts = crate::api::Facts {
            world_name: "Plane".into(),
            line: pe_seams::LineId(pe_seams::Hash([7; 32])),
            rate: pe_seams::SimRate::DEFAULT,
            me: Some(me),
        };
        let d = scratch(tag);
        let ports = crate::api::Ports::new(snap, facts, || {});
        let domain = Service::new(false, crate::home::Store::at(d.clone()), ports.shared.clone(), Vec::new(), Some(me));
        let folders = Arc::new(Mutex::new(Folders::load(&d)));
        (Archive::start(ports.api(), me, Arc::new(domain), folders, Vec::new()).expect("started"), ports, d)
    }

    /// In the window the Archive is taken with the button that presses its panel: it stays in the hand as the button goes up
    /// and as the pointer crosses the panel, a click on a button presses it, and one beside the panel puts it down.
    #[test]
    fn in_the_window_the_panel_is_pressed_while_the_archive_is_held() {
        let (a, _ports, d) = started("window");
        let until = Instant::now() + Duration::from_secs(20);
        let version = |past: u64| {
            while a.shown().version <= past {
                assert!(Instant::now() < until, "{:?}", a.shown());
                std::thread::sleep(Duration::from_millis(10));
            }
            a.shown().version
        };
        let unopened = version(0);
        let head = pe_render::pose::WorldPose { pos: Pos::ORIGIN, rot: glam::DQuat::IDENTITY };
        let view = crate::index::tests::view(Vec::new());
        let (mut ui, mut grip) = (ArchiveUi::new(None), pe_render::desktop_hand::MouseGrip::default());
        // One frame with the button `left`, `clicks` times pressed since the last one: whether the hand is closed.
        let mut frame = |ui: &mut ArchiveUi, dir: glam::DVec3, left: bool, clicks: u32| {
            let ray = pe_render::menu::UiRay { pointer: 2, origin: head.pos, dir, pressed: left, clicks };
            let input = UiInput {
                parent: head,
                camera_parent: true,
                now: pe_seams::HostTime(0),
                head,
                scale: 1.0,
                aspect: 16.0 / 9.0,
                rays: vec![ray],
                toggled: false,
                wrist: None,
                draw_rays: false,
                view: None,
                turns: 0,
                typed: Vec::new(),
                keyboard: true,
            };
            let mut out = UiOutput::default();
            ui.held(&a, (ObjectId::from_u128(5), 1), &view, &input, &mut out);
            // The hand stays where it was while the pointer is on the panel, or what it holds would lie over the buttons.
            assert_eq!(out.over, ui.panel.as_ref().is_some_and(|p| p.hit(head.pos, dir).is_some()));
            grip.closed(left, clicks, Some(&out))
        };
        let ahead = glam::DVec3::NEG_Z;
        // Just taken, which opens it.
        assert!(frame(&mut ui, ahead, true, 0));
        let first = version(unopened);
        assert!(frame(&mut ui, ahead, true, 0));
        let panel = ui.panel.as_ref().expect("its panel");
        assert_eq!(panel.spec.lines.last().map(String::as_str), Some(PUT_DOWN));
        let at = |k: i32| f64::from(k) * 0.01;
        let mut rays =
            (-150..150).flat_map(|x| (-150..150).map(move |y| glam::DVec3::new(at(x), at(y), -1.0).normalize()));
        let aimed = |d: &glam::DVec3| panel.aimed(head.pos, *d).map(|(id, _)| id);
        let save = rays.clone().find(|d| aimed(d) == Some(SAVE)).expect("the button can be aimed at");
        let between = rays.clone().find(|d| aimed(d).is_none() && panel.hit(head.pos, *d).is_some()).expect("its edge");
        let beside = rays.find(|d| panel.hit(head.pos, *d).is_none()).expect("somewhere beside it");
        assert!(frame(&mut ui, save, true, 0), "the pointer crosses the panel");
        assert!(frame(&mut ui, save, false, 0), "the button goes up");
        assert!(!a.shown().picking, "nothing was pressed yet");
        assert!(frame(&mut ui, between, true, 1), "a click between its buttons");
        assert!(frame(&mut ui, save, false, 0));
        assert!(frame(&mut ui, save, true, 1), "a click on the panel");
        version(first);
        assert!(a.shown().picking, "\"Save an object\" was pressed: {:?}", a.shown());
        assert!(frame(&mut ui, beside, false, 0));
        assert!(!frame(&mut ui, beside, true, 1), "a click beside it puts it down");
        assert!(a.stop(Duration::from_secs(5)));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A click made on a panel that has changed since does nothing: its button may stand for another file by now.
    #[test]
    fn a_click_on_an_older_panel_is_dropped() {
        let (a, _ports, d) = started("stale");
        let until = Instant::now() + Duration::from_secs(20);
        let wait = |want: &dyn Fn(&Shown) -> bool| {
            while !want(&a.shown()) {
                assert!(Instant::now() < until, "{:?}", a.shown());
                std::thread::sleep(Duration::from_millis(10));
            }
            a.shown()
        };
        let unopened = wait(&|s| s.version > 0);
        assert_eq!(
            labels(&unopened.spec),
            ["My Domain", "Save an object"],
            "no drive is looked for until an Archive is held"
        );
        a.open();
        let first = wait(&|s| s.version > unopened.version);
        let head = pe_render::pose::WorldPose { pos: Pos::ORIGIN, rot: glam::DQuat::IDENTITY };
        let from = TakeOutPose { head, floor_y: None };
        // The last place: a drive, or `/`; the first would make the Gnosarium folder on the machine that runs this.
        let mut places = first.spec.buttons.iter().filter(|b| b.id >= ENTRY0);
        let last = places.next_back().expect("somewhere to look").id;
        a.click(Click { on: On::Button(last), version: first.version, from });
        let folder = wait(&|s| s.version > first.version);
        assert!(labels(&folder.spec).contains(&"Allow this folder".to_string()), "{folder:?}");
        // The old panel's click, then a good one: only the good one counts.
        a.click(Click { on: On::Button(last), version: first.version, from });
        a.click(Click { on: On::Button(PLACES), version: folder.version, from });
        let back = wait(&|s| s.version > folder.version);
        assert_eq!(back.spec, first.spec);
        assert!(a.stop(Duration::from_secs(5)));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A session on the plane, `me`'s home being in `d/home`.
    fn session(d: &Path, me: MemberKey, line: u8) -> (crate::api::Ports, Arc<Service>, Arc<crate::spawn::Spawner>) {
        let facts = crate::api::Facts {
            world_name: "Plane".into(),
            line: pe_seams::LineId(pe_seams::Hash([line; 32])),
            rate: pe_seams::SimRate::DEFAULT,
            me: Some(me),
        };
        let ports = crate::api::Ports::new(crate::serve::tests::plane(), facts, || {});
        let store = crate::home::Store::at(d.join("home"));
        let domain = Arc::new(Service::new(false, store, ports.shared.clone(), Vec::new(), Some(me)));
        let spawner = crate::spawn::Spawner::start(&ports, me).expect("started");
        domain.use_spawner(spawner.clone());
        (ports, domain, spawner)
    }

    /// A copy of a home's folder in an allowed folder lists its objects, and what its folders hold, and one is taken out
    /// of it into the domain the player is in; so is one of My Domain's. What someone else protected stays, and nothing on
    /// the disk changes. Another program's `content.bin`, a damaged copy and a folder not allowed are no domains.
    #[test]
    fn a_saved_domain_in_an_allowed_folder_lists_its_objects_and_gives_copies() {
        let _slot = crate::spawn::test_slot::checks_the_slot();
        let d = scratch("domain");
        let me = MemberKey([1; 32]);
        let s = session(&d, me, 1);
        let mut folders = Folders::load(&d.join("data"));
        folders.allow(&d.join("models")).unwrap();
        let models = std::fs::canonicalize(d.join("models")).unwrap();
        // "Tools" (1) is someone else's, with all it holds; the lantern (0) and the chair (5) are free.
        let mut c = pe_world::test_util::shelves();
        let protection = pe_world::components::Protection::ID;
        c.items[1].rows.push((protection, vec![2; 32]));
        c.items[1].rows.sort_by_key(|r| r.0);
        let put = |at: &Path, file: &str, bytes: &[u8]| {
            std::fs::create_dir_all(at).unwrap();
            std::fs::write(at.join(file), bytes).unwrap();
        };
        let (backup, older) = (models.join("Backup"), models.join("Older"));
        // As the home writes it now; the others in one piece.
        crate::home::Store::at(backup.clone()).save(&c).unwrap();
        put(&older, crate::home::BEFORE, &c.encode());
        put(&models.join("Program"), crate::home::BEFORE, b"another program's settings");
        put(&models.join("Damaged"), crate::home::CONTENT, &c.encode()[..200]);
        put(&d.join("Outside"), crate::home::CONTENT, &c.encode());
        put(&d.join("home"), crate::home::CONTENT, &c.encode());
        let mut w = Worker {
            api: s.0.api(),
            member: me,
            here: Here::new(s.1.clone(), Arc::default()),
            folders: Arc::new(Mutex::new(folders)),
            sinks: Vec::new(),
            st: Arc::default(),
            browser: Browser::new(Vec::new()),
            parsed: None,
            follow: None,
        };
        let head = pe_render::pose::WorldPose { pos: Pos::ORIGIN, rot: glam::DQuat::IDENTITY };
        let from = TakeOutPose { head, floor_y: None };
        crate::mydomain::put(&s.1);
        let offers =
            |w: &Worker, dir: &Path| labels(&w.list(dir, String::new()).spec()).contains(&"Show its objects".into());
        assert!(offers(&w, &backup) && offers(&w, &older));
        assert!(!offers(&w, &models) && !offers(&w, &models.join("Program")) && !offers(&w, &d.join("Outside")));
        assert!(read_domain(&w.folders(), &d.join("Outside")).is_err(), "asked for all the same");
        w.carry_out(Effect::Objects(models.join("Damaged")), from);
        assert!(w.browser.status.contains("damaged"), "{}", w.browser.status);

        // A backup of which a part is lost shows the rest, and says so. Red when the reader drops the damage.
        let hurt = models.join("Hurt");
        let store = crate::home::Store::at(hurt.clone());
        store.save(&c).unwrap();
        for x in [70.0, 80.0] {
            let mut moved = c.clone();
            assert!(moved.move_top(0, x, 0.0));
            store.save(&moved).unwrap();
        }
        let at = hurt.join(crate::home::CONTENT);
        let mut b = std::fs::read(&at).unwrap();
        let ends: Vec<usize> = pe_world::savelog::saves(&b).iter().map(|s| s.1).collect();
        assert_eq!(ends.len(), 3, "a base and two saves behind it");
        b[ends[1] - 1] ^= 1;
        std::fs::write(&at, &b).unwrap();
        w.carry_out(Effect::Objects(hurt.clone()), from);
        assert!(matches!(w.browser.screen, Screen::Domain { .. }), "{}", w.browser.status);
        assert_eq!(w.browser.status, PART_READ);
        assert_eq!(std::fs::read(&at).unwrap(), b, "only read");
        w.carry_out(Effect::Objects(backup.clone()), from);
        assert_eq!(w.browser.status, "", "a whole one says nothing");

        w.browser = w.list(&backup, String::new());
        let folder = w.browser.screen.clone();
        let press = |w: &mut Worker, id: u32| {
            if let Some(e) = w.browser.press(id) {
                w.carry_out(e, from);
            }
        };
        press(&mut w, OBJECTS);
        let listed = ["Garden lantern", "Tools  (folder)", "Brass compass  (in Tools)", "Seed bag  (folder)"];
        assert_eq!(labels(&w.browser.spec())[3..7], listed);
        // The copy is deleted meanwhile: what was listed is still what is taken out.
        std::fs::remove_dir_all(&backup).unwrap();
        press(&mut w, ENTRY0 + 2);
        assert!(w.browser.status.contains("is protected by"), "{}", w.browser.status);
        assert_eq!(s.2.status(), None, "nothing was queued");
        press(&mut w, ENTRY0);
        assert_eq!(w.browser.status, "Taking out Garden lantern…");
        assert!(s.2.status().is_some_and(|l| l.starts_with("Taking out Garden lantern")));
        press(&mut w, BACK);
        assert_eq!(w.browser.screen, folder);

        w.browser = Browser::new(Vec::new());
        press(&mut w, MINE);
        assert_eq!(labels(&w.browser.spec())[3..7], listed);
        press(&mut w, ENTRY0 + 2);
        assert!(w.browser.status.contains("is protected by"), "{}", w.browser.status);
        for at in [older.join(crate::home::BEFORE), d.join("home").join(crate::home::CONTENT)] {
            assert_eq!(std::fs::read(&at).unwrap(), c.encode());
        }
        assert_eq!(std::fs::read_dir(&older).unwrap().count(), 1, "nothing written beside it");
        crate::mydomain::uninstall_if(&s.1);
        s.0.close();
        s.2.stop(Duration::from_secs(5));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A long list goes a page at a time, and a pick on a later page is that page's.
    #[test]
    fn a_saved_domain_s_list_goes_by_pages() {
        let mut b = pe_world::content::Builder::default();
        for i in 0..PAGE + 3 {
            b.top(&[row(Transform::IDENTITY)], &format!("Box {i}"));
        }
        let content = Arc::new(b.finish());
        let listed = crate::mydomain::index::content_entries(&content, &Key::Saved, &|_, _| Ok(()));
        let domain = Arc::new(SavedDomain { name: "Backup".into(), content, listed });
        let back = Box::new(Screen::Places(Vec::new()));
        let mut b = Browser::new(Vec::new());
        b.screen = Screen::Domain { domain: domain.clone(), page: 0, back };
        assert_eq!(labels(&b.spec()).len(), 3 + PAGE);
        b.press(NEXT);
        b.press(NEXT);
        assert_eq!(
            labels(&b.spec())[3..],
            ["Box 8", "Box 9", "Box 10"],
            "the last page, however often Next is pressed"
        );
        let last = b.spec().buttons.last().unwrap().id;
        assert_eq!(b.press(last), Some(Effect::TakeOut(domain, PAGE + 2)));
    }

    /// Choosing a file shares it, whatever it may still say of whoever made it. If it may, that is said afterwards, also once
    /// the change is through.
    #[test]
    fn a_file_is_shared_at_once_and_what_it_may_still_say_is_told_after() {
        let _slot = crate::spawn::test_slot::checks_the_slot();
        let d = scratch("at-once");
        let me = MemberKey([1; 32]);
        let s = session(&d, me, 1);
        let models = std::fs::canonicalize(d.join("models")).unwrap();
        std::fs::write(models.join("sea.dng"), b"II*\0 and the rest of a camera's raw file").unwrap();
        std::fs::write(models.join("sea.jpg"), include_bytes!("../../pe-world/testdata/told/photo.jpg")).unwrap();
        let mut folders = Folders::load(&d.join("data"));
        folders.allow(&d.join("models")).unwrap();
        crate::mydomain::put(&s.1);
        let mut w = Worker {
            api: s.0.api(),
            member: me,
            here: Here::new(s.1.clone(), Arc::default()),
            folders: Arc::new(Mutex::new(folders)),
            sinks: vec![Box::new(crate::media::Bring::default())],
            st: Arc::default(),
            browser: Browser::new(Vec::new()),
            parsed: None,
            follow: None,
        };
        let head = pe_render::pose::WorldPose { pos: Pos::ORIGIN, rot: glam::DQuat::IDENTITY };
        let from = TakeOutPose { head, floor_y: None };
        for (name, below) in [("sea.dng", Some(crate::media::ONE_TELLS)), ("sea.jpg", None)] {
            w.carry_out(Effect::Hand(models.join(name)), from);
            // Only a change that was queued says this.
            let lines: Vec<String> =
                [format!("Sharing with everyone here: {name}…")].into_iter().chain(below.map(String::from)).collect();
            assert!(w.browser.spec().lines.ends_with(&lines), "{name}: {:?}", w.browser.spec().lines);
            assert_eq!(w.browser.status.lines().count(), lines.len(), "{name}");
            assert_eq!(w.follow.as_ref().map(|f| f.2.trim_start()), Some(below.unwrap_or_default()), "{name}");
        }
        crate::mydomain::uninstall_if(&s.1);
        s.0.close();
        s.2.stop(Duration::from_secs(5));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Two sessions in one process: the player travels to the other while a file is being brought in. Neither domain gets
    /// the object, whichever way it was coming in; one brought in with nobody travelling goes to its own domain.
    #[test]
    fn an_import_finished_after_the_player_left_goes_nowhere() {
        /// Travels to `to` in the middle of its work.
        struct Traveller {
            to: Arc<Service>,
            piece: Content,
        }
        impl crate::files::ImportSink for Traveller {
            fn takes(&self, ext: &str) -> bool {
                ext == "ogg"
            }
            fn picked(
                &mut self,
                files: Vec<crate::files::Picked>,
                here: &Here,
                from: TakeOutPose,
            ) -> Vec<Result<String, String>> {
                assert!(here.present());
                crate::mydomain::put(&self.to);
                files.iter().map(|f| here.insert("Bringing in", &f.name, &self.piece, from)).collect()
            }
        }
        // The present session's slot is the process's: no test's session may be open meanwhile.
        let _slot = crate::spawn::test_slot::checks_the_slot();
        let d = scratch("travel");
        let me = MemberKey([1; 32]);
        let (a, b) = (session(&d, me, 1), session(&d, me, 2));
        let mut folders = Folders::load(&d.join("data"));
        folders.allow(&d.join("models")).unwrap();
        let piece = named("Cube", CUBE, ColliderKind::SingleHull, "");
        let halt = Arc::new(AtomicBool::new(false));
        let mut w = Worker {
            api: a.0.api(),
            member: me,
            here: Here::new(a.1.clone(), halt.clone()),
            folders: Arc::new(Mutex::new(folders)),
            sinks: vec![Box::new(Traveller { to: b.1.clone(), piece: piece.clone() })],
            st: Arc::default(),
            browser: Browser::new(Vec::new()),
            parsed: None,
            follow: None,
        };
        let models = std::fs::canonicalize(d.join("models")).unwrap();
        let (cube, saved) = (models.join("cube.obj"), models.join("Cube.peobject"));
        std::fs::write(&saved, piece.encode()).unwrap();
        let head = pe_render::pose::WorldPose { pos: Pos::ORIGIN, rot: glam::DQuat::IDENTITY };
        let from = TakeOutPose { head, floor_y: None };
        let import = |cube: &Path| Effect::Import {
            path: cube.to_path_buf(),
            unit: Unit::Metre,
            kind: ColliderKind::SingleHull,
        };
        crate::mydomain::put(&a.1);
        w.browser.screen = Screen::File {
            path: cube.clone(),
            read: None,
            unit: Unit::Metre,
            kind: ColliderKind::SingleHull,
            asked: false,
            back: Box::new(Screen::Places(Vec::new())),
        };
        w.carry_out(Effect::Read(cube.clone()), from);
        // The sink travels to the other session half way through; the player then stays there.
        for e in [Effect::Hand(models.join("song.ogg")), import(&cube), Effect::Load(saved.clone())] {
            w.carry_out(e.clone(), from);
            assert!(w.browser.status.contains("You left before"), "{e:?}: {}", w.browser.status);
            assert_eq!((a.2.status(), b.2.status()), (None, None), "{e:?}: nothing was queued in either domain");
        }
        // Back, and staying: the object goes to the worker's own domain. Not once its session is stopping.
        crate::mydomain::put(&a.1);
        halt.store(true, Ordering::Release);
        w.carry_out(import(&cube), from);
        assert!(w.browser.status.contains("You left before"), "{}", w.browser.status);
        halt.store(false, Ordering::Release);
        w.carry_out(import(&cube), from);
        assert_eq!(w.browser.status, "Importing cube…");
        assert!(a.2.status().is_some_and(|s| s.starts_with("Importing cube")) && b.2.status().is_none());
        crate::mydomain::uninstall_if(&a.1);
        for (ports, _, spawner) in [&a, &b] {
            ports.close();
            spawner.stop(Duration::from_secs(5));
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The home, empty, with `members` its editors, at frame 0.
    fn home(members: &[MemberKey], store: pe_world::BlobStore) -> pe_world::World {
        let line = pe_world::preset::m1_line();
        let mut w = pe_world::preset::home::home_on(line, 1, store, Pos::ORIGIN, &Content::default()).unwrap().world;
        for &m in members {
            w.set_member(m, pe_world::perm::EDITOR | pe_world::perm::ADMIN);
        }
        w
    }

    /// The plane, with `members` its editors, at frame 0.
    fn plane(members: &[MemberKey], store: pe_world::BlobStore) -> pe_world::World {
        let mut w = pe_world::preset::plane_on(pe_world::preset::m1_line(), 1, store, Pos::ORIGIN);
        for &m in members {
            w.set_member(m, pe_world::perm::EDITOR | pe_world::perm::ADMIN);
        }
        w
    }

    /// The change an import makes in the home (no parent), its place taken from a head 1.6 m up.
    fn home_tx(kind: ColliderKind, snap: &pe_world::WorldSnapshot) -> pe_seams::world_api::Transaction {
        import_tx(kind, snap, None)
    }

    fn import_tx(
        kind: ColliderKind,
        snap: &pe_world::WorldSnapshot,
        parent: Option<&str>,
    ) -> pe_seams::world_api::Transaction {
        let head = pe_render::pose::WorldPose { pos: Pos::ORIGIN, rot: glam::DQuat::IDENTITY };
        let head = head.moved(glam::DVec3::Y * 1.6);
        let from = TakeOutPose { head, floor_y: Some(1.0) };
        crate::mydomain::take_out_tx(&imported(L, kind, ""), 0, snap, parent, Some(from), None).expect("a place")
    }

    /// Every collider kind's import is a change pe-api accepts in the home (a dry run: blobs, children and all).
    #[test]
    fn every_kind_of_import_is_accepted_in_the_home() {
        use pe_seams::world_api::{ApplyOpts, Mode, Status};
        let me = MemberKey([1; 32]);
        let snap = home(&[me], pe_world::BlobStore::default()).snapshot(pe_seams::Frame(0));
        let line = pe_world::preset::m1_line();
        let facts =
            crate::api::Facts { world_name: "Home".into(), line, rate: pe_seams::SimRate::DEFAULT, me: Some(me) };
        let api = crate::api::Ports::new(snap.clone(), facts, || {}).api();
        let dry = ApplyOpts { mode: Mode::DryRun, ..Default::default() };
        for kind in KINDS {
            let o = api.apply(&crate::spawn::person(me), home_tx(kind, &snap), &dry).expect("an answer");
            assert_eq!(o.status, Status::Accepted, "{kind:?}: {:?}", o.refusal);
        }
    }

    #[test]
    fn an_import_reaches_the_other_member_with_its_hulls_and_falls() {
        an_import_falls_on_both(home, None);
    }

    /// The same on the plane, whose blob-shapes setting makes it a physics object there too (world-model.md 6.6).
    #[test]
    fn an_import_on_the_plane_falls_on_both_members() {
        an_import_falls_on_both(plane, Some(crate::spawn::SPAWNED));
    }

    /// Two members over the in-process network, each with its own blob store, in one domain. A imports the L as parts.
    /// B holds every hull without fetching one (they ride in the entry), sees every part, and the object falls and
    /// comes to rest at the same place on both: it is a physics object (the user's ruling).
    fn an_import_falls_on_both(domain: fn(&[MemberKey], pe_world::BlobStore) -> pe_world::World, parent: Option<&str>) {
        use crate::clock::LocalClock;
        use crate::sim::Sim;
        use crate::sim::tests::{Hub, Port, RATE, StillHands, runner, steady};
        use pe_agree::Node;
        use pe_render::present::FrameSlot;
        use pe_seams::agree::{Cut, CutRef};
        use pe_seams::test_util::TestKeys;
        use pe_seams::world_api::{ApplyOpts, Status, Wait};
        use pe_seams::{Frame, FrameClock, HostTime};
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let keys = TestKeys::new(23, 2);
        let members = keys.sorted_keys();
        let line = pe_world::preset::m1_line();
        let hub = Hub::default();
        let mut sims: Vec<(Sim, pe_world::BlobStore)> = Vec::new();
        let mut ports_a = None;
        for i in 0..2 {
            let me = keys.key(i);
            let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
            let config = crate::genesis::world_node(line, members.clone(), genesis);
            let node = Node::new(config, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
            let store = pe_world::BlobStore::default();
            let world = domain(&members, store.clone());
            let replica =
                crate::world::ball_pit(world, &members, me, RATE, clock.clone(), runner()).expect("a replica");
            let slot = Arc::new(FrameSlot::new());
            let mut sim = Sim::new(Box::new(node), replica, clock.clone(), slot, steady())
                .with_local(me, keys.nonce(i, 0), Arc::new(StillHands([3.0 - i as f32, 1.0, 3.0])))
                .with_transport(Box::new(Port::new(me, hub.clone())), None)
                .with_linked(vec![keys.key(1 - i)]);
            if i == 0 {
                let snap = crate::api::snapshot_of(sim.replica_for_tests()).expect("a pe-world replica");
                let facts = crate::api::Facts { world_name: "Home".into(), line, rate: RATE, me: Some(me) };
                let ports = crate::api::Ports::new(snap, facts, || {});
                sim = sim.with_api(ports.clone());
                ports_a = Some(ports);
            }
            sims.push((sim, store));
        }
        let ports = ports_a.expect("A's ports");
        let mut f = 0u64;
        let mut run = |sims: &mut Vec<(Sim, pe_world::BlobStore)>, n: u64| {
            for _ in 0..n {
                f += 1;
                let now = clock.host_time_of(Frame(f));
                hub.now.store(now.0, Ordering::SeqCst);
                for (s, _) in sims.iter_mut() {
                    s.tick(now).expect("ticked");
                }
            }
        };
        run(&mut sims, 10);
        let c = collider_of(L, ColliderKind::Decomposed);
        let snap = crate::api::snapshot_of(sims[0].0.replica_for_tests()).expect("a pe-world replica");
        // Not waited for here: the simulation that applies it is ticked by this very thread.
        let opts = ApplyOpts { wait: Wait::None, ..Default::default() };
        let o = ports
            .api()
            .apply(&crate::spawn::person(keys.key(0)), import_tx(c.kind, &snap, parent), &opts)
            .expect("an answer");
        assert_ne!(o.status, Status::Refused, "{:?}", o.refusal);
        let held = |s: &pe_world::BlobStore| {
            c.shapes.iter().filter(|p| s.get(&pe_world::BlobRef::of(&p.bytes)).is_some()).count()
        };
        // The surface is only drawn: B plays on without it and fetches it.
        let drawn = |s: &pe_world::BlobStore| {
            let made = imported(L, c.kind, "");
            (1..made.items.len()).filter_map(|i| row_of::<Renderer>(&made, i)).all(|r| s.get(&r.mesh).is_some())
        };
        let mut waited = 0;
        while (held(&sims[1].1) < c.shapes.len() || !drawn(&sims[1].1)) && waited < 600 {
            run(&mut sims, 1);
            waited += 1;
        }
        assert_eq!(held(&sims[1].1), c.shapes.len(), "B holds every hull after {waited} frames");
        assert!(drawn(&sims[1].1), "and its surface after {waited} frames");
        assert_eq!(sims[1].0.stats().blobs.fetched, 1, "the hulls rode in the entry, the surface didn't");
        run(&mut sims, 2);
        // The heights of its parts, which move together.
        let parts = |s: &Sim| -> Vec<f64> {
            let v = s.replica_for_tests().view();
            let is_mesh = |s: pe_seams::Shape| matches!(s, pe_seams::Shape::Mesh(_));
            let part = |o: &&pe_seams::ViewObject| o.shape.or(o.drawn.as_ref().map(|d| d.mesh)).is_some_and(is_mesh);
            v.objects.iter().filter(part).map(|o| (o.pos - Pos::ORIGIN).0[1]).collect()
        };
        let before: Vec<_> = sims.iter().map(|(s, _)| parts(s)).collect();
        assert!(before.iter().all(|p| p.len() == c.shapes.len() + 1), "every part is in both views: {before:?}");
        run(&mut sims, 240);
        let after: Vec<_> = sims.iter().map(|(s, _)| parts(s)).collect();
        for m in 0..2 {
            let fell = before[m][0] - after[m][0];
            assert!(fell > 0.8 && after[m][0] > -0.05, "member {m}'s falls and rests: {before:?} {after:?}");
        }
        assert_eq!(after[0], after[1], "at the same place on both");
    }
}
