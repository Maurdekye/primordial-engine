//! The domain browsing services' index (@ticket:primordial-engine/domain-browsing-services-for-the-new-menu-search;
//! app.md 4.1g): one immutable [`View`] of a browsable domain per revision of its source, holding a searchable list of
//! its objects, for the menu's atlas and globe (@astra-63's menu/armillary).
//!
//! - **What it lists** (@coordinator-opus's ruling (a), 2026-12-21): every content root, and everything inside a
//!   folder, recursively; never the parts of another object (a chair's legs are the chair). The domain's scenery and
//!   members' hands and bodies stay out, as on the map.
//! - **One view per revision** (@astra-63): a [`View`] never changes once built, and [`Rev`] says which revision of
//!   its source it shows. A search's indices, and later the globe's picks, index its one unfiltered
//!   [`View::entries`], so a pick means the entry that was drawn. A take-out resolves the entry against the source as
//!   it is then and rechecks it (`Service::take_out`).
//! - **The engine facts:** it reads only this machine's own replica of a domain, its saved home, the built-ins it
//!   ships with, or a browse list already fetched over the existing transport. Nothing assumes a host, a shared now
//!   or anyone's authority.

use pe_seams::{ObjectId, Pos};
use pe_sim::WorldTransform;
use pe_world::WorldSnapshot;
use pe_world::components::{ids, shape_kind};
use pe_world::content::{Content, ItemView};

use super::Key;
use super::slice::{self, Piece, Slice};

/// The most entries one view holds; past it, [`View::cut`] counts what was left out.
pub const MAX_ENTRIES: usize = 16_384;
/// How deep folders inside folders are followed.
const MAX_DEPTH: usize = 32;

/// A browsable domain, as the menu names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Domain {
    /// The player's own home: the live world while they're in it, else its saved content.
    Home,
    /// The built-ins that ship with the game.
    Builtins,
    /// A domain this machine is connected to in the background, by its session id (`session::Connected::id`).
    Away(u32),
    /// A domain browsed without joining it, by its browse id (`crate::browsing`): its roots only, as markers, until
    /// @ticket:primordial-engine/shapes-in-the-browse-list-browsed-domains-carry-a.
    Browsed(u32),
}

/// What kind of object an entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A folder: its contents are stored, not played, and are listed after it.
    Folder,
    Box,
    Sphere,
    Capsule,
    /// A triangle mesh or a convex hull.
    Mesh,
    /// A group of parts with no shape of its own.
    Group,
    /// Anything else, or what a browse list doesn't say.
    Other,
}

impl Kind {
    /// The word a search matches and the menu shows where an entry is in no folder.
    pub fn word(self) -> &'static str {
        match self {
            Kind::Folder => "folder",
            Kind::Box => "box",
            Kind::Sphere => "sphere",
            Kind::Capsule => "capsule",
            Kind::Mesh => "mesh",
            Kind::Group => "group",
            Kind::Other => "object",
        }
    }

    fn of_shape(kind: u32) -> Kind {
        match kind {
            shape_kind::BOX => Kind::Box,
            shape_kind::SPHERE => Kind::Sphere,
            shape_kind::CAPSULE => Kind::Capsule,
            shape_kind::MESH | shape_kind::HULL => Kind::Mesh,
            _ => Kind::Other,
        }
    }
}

/// One object of a domain, as the list shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// Which object: what a take-out resolves. `Saved` and `Builtin` name an item of their content, top-level or not.
    pub key: Key,
    pub name: String,
    /// The names of the folders it sits in, outermost first; empty for a root.
    pub path: Vec<String>,
    pub kind: Kind,
    /// Where it is, from the domain's origin, in metres, in the domain's axes (a browsed root: y = 0).
    pub at: [f64; 3],
    /// The centre of its subtree's shapes' bounds, from the domain's origin: what the globe centres on.
    pub centre: [f64; 3],
    /// The radius of the sphere about `centre` that holds its subtree's shapes, in metres; 0 when not known.
    pub radius: f64,
    /// Whether Take out would copy it into the domain this machine is in, else why not, in player words.
    pub take_out: Result<(), String>,
}

impl Entry {
    /// What the menu shows beside the name (@astra-63): the nearest folder it sits in, else its kind's word.
    pub fn shelf(&self) -> &str {
        self.path.last().map_or_else(|| self.kind.word(), String::as_str)
    }

    /// Whether it is a root of its domain (in no folder).
    pub fn is_root(&self) -> bool {
        self.path.is_empty()
    }
}

/// What a list says of a domain that nobody has all of (one with a range).
pub const AROUND: &str = "These are the things around you. More may be farther away.";

/// Which revision of its source a view shows. Two views of one domain with the same `Rev` hold the same entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Rev {
    /// A replica's snapshot: the service or connection it came from, and pe-api's published count, which grows with
    /// every published snapshot, a rollback's included.
    Snapshot { session: u64, count: u64 },
    /// The saved home's content, by a hash of its bytes.
    Saved { stamp: u64 },
    /// The built-ins, which never change while the game runs.
    Builtins,
    /// A browse's list, by its id and a hash of what it lists.
    Browse { id: u32, listing: u64 },
    /// No source: a connection or browse that is gone, or a world still coming in, by a hash of what the note says.
    Gone { note: u64 },
    /// Not read yet: what a domain shows until its first list is ready.
    Reading,
}

/// One revision of a domain's list: immutable, shared as `Arc<View>`.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub domain: Domain,
    /// The revision it was built from. A later one that lists the same entries keeps this view.
    pub rev: Rev,
    entries: Vec<Entry>,
    /// Its shapes, for [`View::slice`].
    pieces: Vec<Piece>,
    /// How many objects past [`MAX_ENTRIES`] were left out.
    pub cut: usize,
    /// What to say of the list, if anything: why it is empty (still coming in, the browse ended), or that the saved home
    /// can't be read just now, its entries being the last that could.
    pub note: Option<String>,
}

/// What a source lists: a view's entries and shapes, and how many objects were left out.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Listed {
    pub entries: Vec<Entry>,
    pub pieces: Vec<Piece>,
    pub cut: usize,
}

impl View {
    pub(crate) fn new(domain: Domain, rev: Rev, l: Listed, note: Option<String>) -> View {
        View { domain, rev, entries: l.entries, pieces: l.pieces, cut: l.cut, note }
    }

    /// Whether it shows what `other` shows, whichever revisions they were built from.
    pub(crate) fn shows_the_same(&self, other: &View) -> bool {
        (self.domain, self.cut, &self.note) == (other.domain, other.cut, &other.note)
            && self.entries == other.entries
            && self.pieces == other.pieces
    }

    /// The shapes that reach within `radius` metres of `focus` (from the domain's origin), for the globe
    /// ([`super::slice`]). `selected`, an entry, is always among them.
    pub fn slice(&self, focus: [f64; 3], radius: f64, selected: Option<usize>) -> Slice {
        slice::slice(&self.pieces, &self.entries, focus, radius, selected)
    }

    /// Every entry, in domain order: each root, and after a folder, what it holds.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// [`search`] over this view's entries.
    pub fn search(&self, query: &str) -> Vec<usize> {
        search(&self.entries, query)
    }
}

/// The entries matching `query`, as indices into `entries`, best first. Case doesn't matter. Each whitespace-separated
/// term must appear in the name, in a folder on its path, or at the start of its kind's word. Best first: the exact
/// name, then a name starting with the query, then every term starting a word of the name, then every term inside
/// the name, then a match through the path or the kind only; ties by name, then domain order. An empty query gives
/// every entry in domain order.
pub fn search(entries: &[Entry], query: &str) -> Vec<usize> {
    let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if terms.is_empty() {
        return (0..entries.len()).collect();
    }
    let whole = terms.join(" ");
    let mut hits: Vec<(u8, String, usize)> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| {
            let name = e.name.to_lowercase();
            let path: Vec<String> = e.path.iter().map(|p| p.to_lowercase()).collect();
            let in_name = |t: &String| name.contains(t.as_str());
            let anywhere = |t: &String| {
                in_name(t) || path.iter().any(|p| p.contains(t.as_str())) || e.kind.word().starts_with(t.as_str())
            };
            if !terms.iter().all(anywhere) {
                return None;
            }
            let words: Vec<&str> = name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
            let rank = if name == whole {
                0
            } else if name.starts_with(&whole) {
                1
            } else if terms.iter().all(|t| words.iter().any(|w| w.starts_with(t.as_str()))) {
                2
            } else if terms.iter().all(in_name) {
                3
            } else {
                4
            };
            Some((rank, name, i))
        })
        .collect();
    hits.sort();
    hits.into_iter().map(|(_, _, i)| i).collect()
}

/// The centre of the box about `balls` (centres and radii) and the radius about it that holds them all; `at` and 0 with
/// none.
fn bounds(balls: &[([f64; 3], f64)], at: [f64; 3]) -> ([f64; 3], f64) {
    match balls {
        [] => return (at, 0.0),
        [one] => return *one,
        _ => {}
    }
    let edge = |k: usize, sign: f64| balls.iter().map(|(p, r)| sign * p[k] + r).fold(f64::NEG_INFINITY, f64::max);
    let c = [0, 1, 2].map(|k| (edge(k, 1.0) - edge(k, -1.0)) / 2.0);
    let r = balls.iter().map(|(p, r)| (0..3).map(|k| (p[k] - c[k]).powi(2)).sum::<f64>().sqrt() + r);
    (c, r.fold(0.0, f64::max))
}

/// Whether a root called `name` is the ground: the courtyard, whose pieces the globe draws and doesn't pick.
fn is_ground(name: &str, path: &[String]) -> bool {
    path.is_empty() && name == pe_world::preset::courtyard::ROOT
}

/// The entries of the world `snap` shows: its content roots (not `exclude`), and what its folders hold. `key` names
/// an object; `verdict` says whether Take out would copy it. With the number left out past [`MAX_ENTRIES`].
pub(crate) fn snapshot_entries(
    snap: &WorldSnapshot,
    exclude: &[ObjectId],
    origin: Pos,
    key: &dyn Fn(ObjectId) -> Key,
    verdict: &dyn Fn(ObjectId, &str) -> Result<(), String>,
) -> Listed {
    let mut out = Listed::default();
    let shape = |x: ObjectId, entry: Option<usize>| {
        let ((kind, size), t) = (snap.outline(x)?, snap.world_transform(x)?);
        Some(Piece::shape(kind, size, (t.pos - origin).0, &t, entry))
    };
    let under = |id: ObjectId| {
        let (mut all, mut stack) = (Vec::new(), vec![id]);
        while let Some(x) = stack.pop() {
            all.push(x);
            stack.extend(snap.children(x));
        }
        all
    };
    // An object without a transform is where what holds it is, as saved content has it; `None` out of range.
    let place = |id: ObjectId| {
        let mut x = id;
        while !snap.components_on(x).contains(&pe_sim::ComponentId::TRANSFORM) {
            let Some(p) = snap.parent(x) else { return Some([0.0; 3]) };
            x = p;
        }
        Some((snap.world_transform(x)?.pos - origin).0)
    };
    let mut todo: Vec<(ObjectId, Vec<String>)> =
        snap.content_roots(exclude).into_iter().rev().map(|r| (r, Vec::new())).collect();
    while let Some((id, path)) = todo.pop() {
        if out.entries.len() >= MAX_ENTRIES {
            out.cut += 1;
            continue;
        }
        let Some(at) = place(id) else { continue };
        let comps = snap.components_on(id);
        let folder = comps.contains(&ids::FOLDER);
        let kids = snap.children(id);
        let kind = match (folder, snap.outline(id)) {
            (true, _) => Kind::Folder,
            (false, Some((k, _))) => Kind::of_shape(k),
            (false, None) if !kids.is_empty() => Kind::Group,
            (false, None) => Kind::Other,
        };
        let name = snap.name(id).unwrap_or_default();
        let all: Vec<(ObjectId, Piece)> = under(id).into_iter().filter_map(|x| Some((x, shape(x, None)?))).collect();
        let (centre, radius) = bounds(&all.iter().map(|(_, p)| (p.at, p.r)).collect::<Vec<_>>(), at);
        let open = folder && path.len() < MAX_DEPTH;
        let mine = (!is_ground(&name, &path)).then_some(out.entries.len());
        let own = all.iter().filter(|(x, _)| !open || *x == id).map(|(_, p)| Piece { entry: mine, ..*p });
        let had = out.pieces.len();
        out.pieces.extend(own);
        if out.pieces.len() == had && !open {
            out.pieces.push(Piece::marker(at, out.entries.len()));
        }
        let take_out = verdict(id, &name);
        if open {
            let mut inner = path.clone();
            inner.push(name.clone());
            todo.extend(kids.into_iter().rev().map(|c| (c, inner.clone())));
        }
        out.entries.push(Entry { key: key(id), name, path, kind, at, centre, radius, take_out });
    }
    // The world's scenery, drawn and not picked.
    for &root in exclude {
        out.pieces.extend(under(root).into_iter().filter_map(|x| shape(x, None)));
    }
    out
}

/// The entries of saved `content` (the home's, or the built-ins): its top-level items, and what its folders hold.
/// `key` names an item; `verdict` says whether Take out would copy it. With the number left out past
/// [`MAX_ENTRIES`].
pub(crate) fn content_entries(
    content: &Content,
    key: &dyn Fn(u32) -> Key,
    verdict: &dyn Fn(u32, &str) -> Result<(), String>,
) -> Listed {
    // Every item's facts, place and children in one pass: a parent always comes before its children.
    let views: Vec<ItemView> = (0..content.items.len() as u32).filter_map(|i| content.item_view(i)).collect();
    let mut places: Vec<Option<WorldTransform>> = Vec::with_capacity(views.len());
    let mut kids: Vec<Vec<u32>> = vec![Vec::new(); views.len()];
    for (i, v) in views.iter().enumerate() {
        places.push(match v.parent {
            None => WorldTransform::root(&v.transform),
            Some(p) => places[p as usize].and_then(|w: WorldTransform| w.compose(&v.transform)),
        });
        if let Some(p) = v.parent {
            kids[p as usize].push(i as u32);
        }
    }
    let under = |item: u32| {
        let (mut all, mut stack) = (Vec::new(), vec![item]);
        while let Some(x) = stack.pop() {
            all.push(x);
            stack.extend(kids[x as usize].iter().rev());
        }
        all
    };
    let mut out = Listed::default();
    let tops: Vec<u32> = content.tops().collect();
    let mut todo: Vec<(u32, Vec<String>)> = tops.into_iter().rev().map(|t| (t, Vec::new())).collect();
    while let Some((item, path)) = todo.pop() {
        if out.entries.len() >= MAX_ENTRIES {
            out.cut += 1;
            continue;
        }
        let v = &views[item as usize];
        let Some(wt) = places[item as usize] else { continue };
        let kind = match (v.folder, v.shape) {
            (true, _) => Kind::Folder,
            (false, Some((k, _))) => Kind::of_shape(k),
            (false, None) if !kids[item as usize].is_empty() => Kind::Group,
            (false, None) => Kind::Other,
        };
        let at = (wt.pos - Pos::ORIGIN).0;
        let shape = |x: u32| {
            let ((kind, size), t) = (views[x as usize].shape?, places[x as usize]?);
            Some((x, Piece::shape(kind, size, (t.pos - Pos::ORIGIN).0, &t, None)))
        };
        let all: Vec<(u32, Piece)> = under(item).into_iter().filter_map(shape).collect();
        let (centre, radius) = bounds(&all.iter().map(|(_, p)| (p.at, p.r)).collect::<Vec<_>>(), at);
        let open = v.folder && path.len() < MAX_DEPTH;
        let mine = (!is_ground(&v.name, &path)).then_some(out.entries.len());
        let own = all.iter().filter(|(x, _)| !open || *x == item).map(|(_, p)| Piece { entry: mine, ..*p });
        let had = out.pieces.len();
        out.pieces.extend(own);
        if out.pieces.len() == had && !open {
            out.pieces.push(Piece::marker(at, out.entries.len()));
        }
        let take_out = verdict(item, &v.name);
        if open {
            let mut inner = path.clone();
            inner.push(v.name.clone());
            todo.extend(kids[item as usize].iter().rev().map(|&c| (c, inner.clone())));
        }
        out.entries.push(Entry { key: key(item), name: v.name.clone(), path, kind, at, centre, radius, take_out });
    }
    out
}

/// The entries of a browse's list: its roots, as markers at their [x, z] (y = 0, radius unknown), Take out off on a
/// root the list marks too large to place, and on all of them while one is being taken out.
pub(crate) fn browse_entries(tab: &super::BrowseTab) -> Listed {
    let entries: Vec<Entry> = tab
        .items
        .iter()
        .map(|i| {
            let kind = match i.glyph {
                super::Glyph::Box => Kind::Box,
                super::Glyph::Sphere => Kind::Sphere,
                super::Glyph::Capsule => Kind::Capsule,
                super::Glyph::Folder => Kind::Folder,
                super::Glyph::Other => Kind::Other,
            };
            let unplaceable = match i.key {
                Key::Browsed(_, r) => tab.unplaceable(r, &i.name),
                _ => None,
            };
            let take_out = match tab.ended.clone().or(unplaceable) {
                Some(why) => Err(why),
                None if tab.taking => Err(format!("A take-out from {} is under way", tab.label)),
                None => Ok(()),
            };
            let at = [i.at[0], 0.0, i.at[1]];
            Entry { key: i.key, name: i.name.clone(), path: Vec::new(), kind, at, centre: at, radius: 0.0, take_out }
        })
        .collect();
    let pieces = entries.iter().enumerate().map(|(i, e)| Piece::marker(e.at, i)).collect();
    Listed { entries, pieces, cut: 0 }
}

/// A stable 64-bit hash of `bytes` (FNV-1a): a revision stamp, never sent anywhere.
pub(crate) fn stamp(bytes: impl IntoIterator<Item = u8>) -> u64 {
    bytes.into_iter().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_world::test_util::{big_home, shelves};

    /// (@coordinator-opus's ruling (a)) The roots and, inside folders, everything they hold, at their composed
    /// places and with their folder path; never a group's parts. Each entry's verdict says whether it is a root.
    #[test]
    fn the_list_holds_the_roots_and_what_folders_hold_but_not_a_group_s_parts() {
        let c = shelves();
        let verdict = |item: u32, _: &str| if item == 3 { Err("refused".to_string()) } else { Ok(()) };
        let l = content_entries(&c, &Key::Saved, &verdict);
        assert_eq!(l.cut, 0);
        let e = l.entries;
        let names: Vec<&str> = e.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Garden lantern", "Tools", "Brass compass", "Seed bag", "Blue iris", "Reading chair"]);
        let kinds: Vec<Kind> = e.iter().map(|e| e.kind).collect();
        use Kind::*;
        assert_eq!(kinds, [Box, Folder, Sphere, Folder, Capsule, Group]);
        assert_eq!(e[4].path, ["Tools", "Seed bag"]);
        assert_eq!((e[4].shelf(), e[0].shelf(), e[5].shelf()), ("Seed bag", "box", "group"));
        assert_eq!(e[4].at, [5.0, 0.0, 2.0], "composed down from the folder");
        assert_eq!(e[2].at, [6.0, 0.5, 0.0]);
        assert_eq!(e[0].key, Key::Saved(0));
        // Each entry carries its own verdict: item 3 is the seed bag.
        let refused: Vec<bool> = e.iter().map(|e| e.take_out.is_err()).collect();
        assert_eq!(refused, [false, false, false, true, false, false]);
        // A box's bounds: its half extents' length about its centre.
        assert_eq!(e[0].centre, e[0].at);
        assert!((e[0].radius - 0.75f64.sqrt()).abs() < 1e-9, "{}", e[0].radius);
        // A group with no shape of its own is bounded by its parts: the centre is theirs, not its origin.
        assert!(e[5].centre != e[5].at && e[5].radius > 0.5, "{:?}", e[5]);
        // A folder's bounds hold what it holds.
        assert!(e[1].radius > 1.0, "{:?}", e[1]);
    }

    /// A running home lists what its saved content lists: the same names, folder paths, kinds, places and bounds, with
    /// the home's scenery left out.
    #[test]
    fn a_running_home_lists_what_its_saved_content_lists() {
        let origin = Pos::ORIGIN.checked_add(pe_seams::Offset([3.0, 0.0, -2.0])).unwrap();
        lists_the_same(&shelves(), origin);
        // A folder without a transform is listed with what it holds, too (@neon-reviewer).
        let mut c = shelves();
        c.items[1].rows.retain(|r| r.0 != pe_sim::ComponentId::TRANSFORM);
        lists_the_same(&c, Pos::ORIGIN);
    }

    fn lists_the_same(c: &Content, origin: Pos) {
        let line = pe_world::preset::genesis_line(b"shelves");
        let h = pe_world::preset::home::home_on(line, 5, pe_world::BlobStore::default(), origin, c).expect("the home");
        let snap = h.world.snapshot(pe_seams::Frame(0));
        let l = snapshot_entries(&snap, &h.scenery, origin, &Key::Live, &|_, _| Ok(()));
        let s = content_entries(c, &Key::Saved, &|_, _| Ok(()));
        let picked = |l: &Listed| l.pieces.iter().filter(|p| p.entry.is_some()).count();
        assert_eq!(picked(&l), picked(&s), "the same shapes to pick");
        assert!(l.pieces.iter().any(|p| p.entry.is_none()), "the scenery is drawn and not picked");
        let (live, saved) = (l.entries, s.entries);
        assert_eq!(live.len(), saved.len(), "{live:?}");
        let near = |a: [f64; 3], b: [f64; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5);
        for e in &saved {
            let l = live.iter().find(|l| l.name == e.name).expect("the same object");
            assert_eq!((&l.path, l.kind), (&e.path, e.kind), "{}", e.name);
            assert!(near(l.at, e.at) && near(l.centre, e.centre), "{l:?} {e:?}");
            assert!((l.radius - e.radius).abs() < 1e-5, "{l:?} {e:?}");
        }
    }

    fn entry(name: &str, path: &[&str], kind: Kind) -> Entry {
        Entry {
            key: Key::Saved(0),
            name: name.into(),
            path: path.iter().map(|p| (*p).to_string()).collect(),
            kind,
            at: [0.0; 3],
            centre: [0.0; 3],
            radius: 0.0,
            take_out: Ok(()),
        }
    }

    /// Search: every term must match the name, a folder on the path or the kind's word; the exact name first, then a
    /// prefix, then word starts, then anywhere in the name, then path or kind only; ties by name, then order.
    #[test]
    fn search_ranks_the_exact_name_then_prefixes_word_starts_inside_and_path_matches() {
        let e = vec![
            entry("White paper lantern", &[], Kind::Other),
            entry("Lantern", &[], Kind::Box),
            entry("Lanterns of the court", &[], Kind::Group),
            entry("Garden lantern", &["Lighting"], Kind::Box),
            entry("Candle", &["Lanterns"], Kind::Capsule),
            entry("Sunlanterne", &[], Kind::Sphere),
            entry("Brass compass", &["Tools"], Kind::Sphere),
        ];
        assert_eq!(search(&e, "  "), (0..e.len()).collect::<Vec<_>>(), "no query: everything, in order");
        assert_eq!(search(&e, "LANTERN"), [1, 2, 3, 0, 5, 4]);
        assert_eq!(search(&e, "lantern garden"), [3]);
        assert_eq!(search(&e, "tools"), [6], "through the path");
        assert_eq!(search(&e, "sphere"), [6, 5], "through the kind's word, by name");
        assert_eq!(search(&e, "lighting box"), [3]);
        assert!(search(&e, "anvil").is_empty());
    }

    /// What a list costs for a big home: 10,000 loose objects and 100 folders of 60. Not gated: run with
    /// `--release --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement"]
    fn a_big_home_s_list_cost() {
        let c = big_home(10_000, 100, 60);
        let time = |what: &str, f: &mut dyn FnMut()| {
            let mut all: Vec<f64> = (0..9)
                .map(|_| {
                    let t = std::time::Instant::now();
                    f();
                    t.elapsed().as_secs_f64() * 1e3
                })
                .collect();
            all.sort_by(f64::total_cmp);
            println!("{what}: median {:.2} ms, worst {:.2} ms", all[4], all[8]);
        };
        let line = pe_world::preset::genesis_line(b"big");
        let h = pe_world::preset::home::home_on(line, 5, pe_world::BlobStore::default(), Pos::ORIGIN, &c)
            .expect("the home");
        let snap = h.world.snapshot(pe_seams::Frame(0));
        let ok = |_: ObjectId, _: &str| Ok(());
        time("a running home's list", &mut || {
            std::hint::black_box(snapshot_entries(&snap, &h.scenery, Pos::ORIGIN, &Key::Live, &ok));
        });
        time("a saved home's list", &mut || {
            std::hint::black_box(content_entries(&c, &Key::Saved, &|_, _| Ok(())));
        });
        let list = || View::new(Domain::Home, Rev::Builtins, content_entries(&c, &Key::Saved, &|_, _| Ok(())), None);
        let (v, same) = (list(), list());
        assert_eq!((v.entries().len(), v.cut), (16_100, 0));
        time("a comparison", &mut || assert!(std::hint::black_box(&v).shows_the_same(&same)));
        time("a search", &mut || {
            std::hint::black_box(v.search("garden lan"));
        });
        time("a slice", &mut || {
            std::hint::black_box(v.slice([50.0, 0.0, 50.0], 16.0, None));
        });
    }

    #[test]
    fn a_stamp_is_stable_and_sees_a_change() {
        assert_eq!(stamp(*b"pe"), stamp(*b"pe"));
        assert_ne!(stamp(*b"pe"), stamp(*b"ep"));
    }
}
