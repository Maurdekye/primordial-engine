//! What the scene's shapes and meshes are drawn from (render.md 6, "The kept world"): one record per drawn thing on the
//! graphics card, and per picture a list of the records it draws.
//!
//! - **The kept world's records stay on the card** ([`Resting`]). Each is written when its object changes and at no
//!   other time, a moving head included: its place is relative to the middle of its region (regions.rs), and a picture
//!   gives each region it draws one offset from the frame's anchor.
//! - **A picture lists what lies in the regions it sees,** once for the views and once for the key light's shadow box.
//!   Regions out of both aren't looked at.
//! - **A far cell is drawn as one stand-in** (far.rs) of what has been at rest in it for a while; what hasn't is drawn on
//!   its own. As a thing in a stand-in changes, that one and all larger ones around it are gone, and their parts drawn
//!   again, in that same picture.
//! - **Everything else is loose:** hands, what they hold, cues, a capture's world. Written anew for each picture,
//!   relative to the anchor.
//! - **One draw per mesh and look** (and per [`PAGE`] of kept records), however many regions are in view. See-through things
//!   are the exception: they are drawn far to near ([`Pane`]).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, VecDeque};
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use bytemuck::{Pod, Zeroable};
use glam::{DMat3, DVec3, Vec3};
use pe_seams::idmap::IdMap;
use pe_seams::{BlobRef, MemberKey, ObjectId, Pos};

use crate::camera::ViewVolume;
use crate::faces::{FaceItem, Read};
use crate::far::{FEW, GIVES_WAY_PX, Part, StandIn, TAKES_OVER_PX};
use crate::kept::{Kept, KeptObject, Passing};
use crate::materials::{Dress, MAPS, maps_of};
use crate::pose::{WorldPose, offset_vec};
use crate::regions::{Made, Region, Regions, region_of};
use crate::scene::{DrawItem, LightItem, MeshKey};
use crate::simpler::Triangle;

/// The kept records in one buffer: 6 MB, far below what one binding may hold (128 MB). A larger world has more
/// buffers, so growing never copies.
pub(crate) const PAGE: u32 = 1 << 16;
/// Up to so many runs of changed records are handed to the card one by one; more go in one buffer, from which the card
/// puts each in its place. The graphics layer makes a buffer for every write: when 500 of 4,000 things move, scattered
/// over the records, a picture on a small laptop takes 2.2 ms in one write and 6 one by one (`kept_timing -- moving`).
const WRITTEN_SINGLY: usize = 8;
/// The box for a mesh file that isn't here yet is drawn only if every eye is so many times its sphere's radius from its
/// middle: from there a side of it is at most 64° wide. Nearer, or inside, it would be a wall that isn't there.
const LOOMS: f64 = 1.5;
/// The missing mesh files asked for in one picture.
const ASKED: usize = 16;
/// The kept objects each picture looks at though nothing says they changed ([`Resting::look_round`]).
const LOOKED_AT: usize = 4;
/// Pictures and cards this near are kept ready though they are out of view, m, so turning round shows them at once.
const FACES_READY: f64 = 16.0;
/// How long a thing has been as it is before a stand-in may hold it, and how long a cell's things before one is made. A
/// thing that changes more often, a blinking sign say, is always drawn on its own.
const QUIET: Duration = Duration::from_secs(2);
/// One that changes again within this many times its wait after it was at rest waits twice as long the next time, so its
/// cells aren't made anew each time; at most so long.
const AGAIN: u32 = 16;
const MOST_QUIET: Duration = Duration::from_secs(64);
const CELL_QUIET: Duration = Duration::from_millis(500);
/// The most things in one picture that come to rest, and that are gathered for a stand-in: so neither costs a frame.
const SETTLES: usize = 500;
const GATHERS: usize = 300;
/// The most cells looked at in one picture for the next stand-in to make, and the most that are being made.
const TRIES: usize = 32;
const MAKING: usize = 4;
/// The memory for stand-ins, bytes, as much on the card as beside it. Over it, those unused for a while go.
const MEMORY: usize = 128 << 20;
const UNUSED: Duration = Duration::from_secs(10);

/// How long what comes into view or leaves it with its place fades (scene.wgsl's `FADE`).
pub(crate) const FADE: Duration = Duration::from_millis(300);
/// One that comes waits this long for its mesh file, but not this near, m: a floor that is solid has to be seen.
const FADE_WAITS: Duration = Duration::from_secs(1);
const NEVER_WAITS: f64 = 16.0;
/// The most fades that are ended in one picture, so that a full place holds none up. The others are drawn as they are.
const FADES_ENDED: usize = 500;
/// The shader's clock starts again after this many seconds: an f32 of them is exact to half a millisecond.
const CLOCK_ROUND: f64 = 4096.0;

/// The time as the shader has it.
pub(crate) fn fade_clock(now: Duration) -> f32 {
    (now.as_secs_f64() % CLOCK_ROUND) as f32
}

/// How a thing comes into view or leaves it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Fade {
    /// When it begins: in a while, for one that waits for its mesh.
    from: Duration,
    leaves: bool,
    /// It is there, or gone.
    over: bool,
}

impl Fade {
    /// [`Instance::params`]' third: 0 for none.
    fn mark(self) -> f32 {
        let from = 1.0 + fade_clock(self.from);
        match (self.over, self.leaves) {
            (true, _) => 0.0,
            (false, false) => from,
            (false, true) => -from,
        }
    }

    /// The one that goes the other way from `now` on, from how much of the thing is there then.
    fn turned(self, now: Duration) -> Fade {
        let done = if self.over { FADE } else { now.saturating_sub(self.from).min(FADE) };
        Fade { from: now.saturating_sub(FADE - done), leaves: !self.leaves, over: false }
    }
}

/// scene.wgsl's `Instance`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Debug, PartialEq)]
pub(crate) struct Instance {
    /// The model matrix's three columns, and in their fourth numbers its translation: from the region's middle, or from
    /// the anchor for a loose one.
    pub model: [[f32; 4]; 3],
    pub color: [f32; 4],
    pub emissive_rough: [f32; 4],
    pub params: [f32; 4],
}

impl Instance {
    /// At `pose` and `size`, relative to `from`, white and matt.
    pub fn at(from: Pos, pose: &WorldPose, size: [f32; 3]) -> Instance {
        let r = DMat3::from_quat(pose.rot.normalize());
        let t = offset_vec(pose.pos - from);
        let column = |v: DVec3, k: f32, t: f64| {
            let c = v * f64::from(k);
            [c.x as f32, c.y as f32, c.z as f32, t as f32]
        };
        Instance {
            model: [column(r.x_axis, size[0], t.x), column(r.y_axis, size[1], t.y), column(r.z_axis, size[2], t.z)],
            color: [1.0; 4],
            emissive_rough: [0.0, 0.0, 0.0, 1.0],
            params: [0.0; 4],
        }
    }

    /// With `it`'s look, the rest of its material in `row` (materials.rs).
    pub fn looking(self, it: &DrawItem, row: u32) -> Instance {
        let a = &it.appearance;
        Instance {
            color: a.base_color,
            emissive_rough: [a.emissive[0], a.emissive[1], a.emissive[2], a.roughness],
            // Exact up to 2^24.
            params: [a.metalness, row as f32, 0.0, 0.0],
            ..self
        }
    }

    fn fading(mut self, fade: Option<Fade>) -> Instance {
        self.params[2] = fade.map_or(0.0, Fade::mark);
        self
    }

    /// Where this point of its mesh is.
    pub fn place_of(&self, p: Vec3) -> Vec3 {
        Vec3::from(self.model.map(|c| c[3])) + self.turned(p)
    }

    fn turned(&self, p: Vec3) -> Vec3 {
        let [x, y, z] = self.model.map(|[a, b, c, _]| Vec3::new(a, b, c));
        x * p.x + y * p.y + z * p.z
    }
}

/// Whether the box for `it`'s missing mesh file is too near one of `views` to be drawn ([`LOOMS`]). Then none of them shows
/// it: a wall for one eye alone is worse than one for both.
pub(crate) fn looms(it: &DrawItem, views: &[ViewVolume]) -> bool {
    views.iter().any(|v| v.distance_to_cube(it.pose.pos, 0.0) < LOOMS * f64::from(it.radius))
}

/// How an item is drawn: its mesh, the size the mesh is drawn at, and how far it then reaches from the item's place.
pub(crate) struct Fitted {
    pub mesh: MeshKey,
    pub size: [f32; 3],
    pub reach: f64,
    /// The mesh's radius at the largest of its three scales: which version of it will do goes by this.
    pub width: f64,
    /// The mesh file it waits for, while a stand-in is drawn.
    pub missing: Option<BlobRef>,
    pub dress: Dress,
    pub shadows: bool,
    /// The middle of the mesh, by which see-through things are sorted.
    pub middle: Vec3,
    /// No stand-in holds it: it has holes, or shows what is behind it.
    pub alone: bool,
    /// The average of the mesh's own colours, and whether the material's maps are drawn on it.
    pub tint: [f32; 3],
    pub mapped: bool,
}

impl Fitted {
    fn kind(&self, fade: Option<Fade>) -> Kind {
        (self.dress.look, self.mesh, self.shadows, fade.is_some_and(|f| !f.over))
    }
}

/// One draw: a look (materials.rs), a mesh in one of its versions, the page its records are in, or `None` for the loose
/// ones, and its part of the picture's list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Draw {
    pub look: u32,
    pub mesh: MeshKey,
    /// Which of the mesh's versions: 0 is the full one, higher ones are simpler.
    pub version: u8,
    pub page: Option<usize>,
    /// They come into view or leave it.
    pub fades: bool,
    pub list: Range<u32>,
}

/// A see-through thing. They are drawn after all that hides what is behind it, far to near.
#[derive(Clone, Debug)]
pub(crate) struct Pane {
    /// Its middle, from the anchor.
    pub at: Vec3,
    pub id: ObjectId,
    pub look: u32,
    pub mesh: MeshKey,
    pub version: u8,
    pub page: Option<usize>,
    pub fades: bool,
    pub entry: Listed,
    /// Drawn over the overlays, with the player's own hands.
    pub front: bool,
}

/// An entry of a picture's list, a vertex attribute (scene.wgsl): the record, and its region's offset.
pub(crate) type Listed = [u32; 2];

/// What a picture draws of the kept world.
pub(crate) struct Picked {
    /// Goes behind the loose records' own entries.
    pub list: Vec<Listed>,
    /// Each listed region's middle, from the anchor. The first is the loose records': nothing.
    pub offsets: Vec<[f32; 4]>,
    /// The plain things first.
    pub view: Vec<Draw>,
    pub shadow: Vec<Draw>,
    /// Of each look but the plain one, how wide its widest thing is for each metre it is away ([`Fitted::width`]), of what
    /// is in view, near, or casts a shadow there.
    pub widths: BTreeMap<u32, f64>,
    /// The see-through things, and once they are in order ([`Picked::sort_panes`]) their draws: in the world, and over the
    /// overlays.
    pub panes: Vec<Pane>,
    pub blended: [Vec<Draw>; 2],
    /// In view or near, each with its fade ([`Instance::params`]' third).
    pub faces: Vec<(FaceItem, f32)>,
    /// The cells drawn as their stand-ins: each one's middle from the anchor, and its step.
    pub far: Vec<(usize, [f32; 4])>,
    /// Far enough for a stand-in, but without one.
    pub wanted: Vec<usize>,
}

/// What the kept world is drawn with, asked of the renderer.
pub(crate) trait Models {
    fn fit(&mut self, it: &DrawItem) -> Fitted;
    /// The mesh as triangles, none further from the real ones than this part of its radius if there is a simpler version.
    /// `None` while that isn't known yet.
    fn triangles(&mut self, mesh: &MeshKey, off: f64) -> Option<Arc<[Triangle]>>;
    /// The average of what a face or a map shows, if it shows anything yet.
    fn average(&self, of: &Image) -> Option<[f32; 3]>;
}

/// An image that a stand-in has only the average of.
#[derive(Clone, Debug)]
pub(crate) enum Image {
    Face(FaceItem),
    /// A material's map, how it is read, and whose it is.
    Map(BlobRef, Read, Option<MemberKey>),
}

/// One content of one cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CellId {
    era: u64,
    node: usize,
    change: u64,
}

/// A stand-in whose parts are being gathered, a few in each picture.
struct Gather {
    cell: CellId,
    middle: Pos,
    step: f64,
    items: Vec<ObjectId>,
    faces: Vec<FaceItem>,
    parts: Vec<Part>,
    shown: Vec<Shown>,
    /// The averages of the maps in `shown`.
    maps: HashMap<(BlobRef, Read, Option<MemberKey>), Option<[f32; 3]>>,
    #[cfg(test)]
    holds: Vec<ObjectId>,
}

/// An image in a stand-in, and the average it has there.
type Shown = (Image, Option<[f32; 3]>);

/// A stand-in to be made, away from the picture's thread.
pub(crate) struct ToMake {
    pub cell: CellId,
    pub parts: Vec<Part>,
    pub step: f32,
    #[cfg(test)]
    holds: Vec<ObjectId>,
}

impl ToMake {
    pub fn make(&self) -> StandIn {
        crate::far::stand_in(&self.parts, self.step)
    }
}

impl Default for Picked {
    fn default() -> Picked {
        Picked {
            list: Vec::new(),
            offsets: vec![[0.0; 4]],
            view: Vec::new(),
            shadow: Vec::new(),
            widths: BTreeMap::new(),
            panes: Vec::new(),
            blended: Default::default(),
            faces: Vec::new(),
            far: Vec::new(),
            wanted: Vec::new(),
        }
    }
}

impl Picked {
    /// Put the see-through things in the order they are drawn in, far to near from `eye` (from the anchor), those equally
    /// far by id. Neighbours that are alike are one draw, unless each has two sides to draw (`both_sides` of a look).
    pub fn sort_panes(&mut self, eye: Vec3, both_sides: impl Fn(u32) -> bool) {
        let mut panes = std::mem::take(&mut self.panes);
        let away = |p: &Pane| (p.at - eye).length_squared();
        panes.sort_by(|a, b| away(b).total_cmp(&away(a)).then(a.id.cmp(&b.id)));
        let alike = |a: &Pane, b: &Pane| {
            let of = |p: &Pane| (p.look, p.mesh, p.version, p.page, p.fades);
            of(a) == of(b) && !both_sides(a.look)
        };
        for (front, draws) in [false, true].into_iter().zip(&mut self.blended) {
            let these: Vec<&Pane> = panes.iter().filter(|p| p.front == front).collect();
            for run in these.chunk_by(|a, b| alike(a, b)) {
                let from = self.list.len() as u32;
                self.list.extend(run.iter().map(|p| p.entry));
                let Pane { look, mesh, version, page, fades, .. } = *run[0];
                draws.push(Draw { look, mesh, version, page, fades, list: from..self.list.len() as u32 });
            }
        }
    }
}

/// The key light's shadow box, round the anchor and turned to the light.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ShadowBox {
    pub anchor: Pos,
    /// Unit vectors: across, up, and along the light.
    pub axes: [DVec3; 3],
    /// How far it reaches along each, both ways.
    pub half: [f64; 3],
}

impl ShadowBox {
    fn touches(&self, middle: Pos, half: f64) -> bool {
        let c = offset_vec(middle - self.anchor);
        // A hair wider, for the shader's f32. An endless `half` touches.
        let apart = |a: &DVec3, h: f64| a.dot(c).abs() > h * 1.001 + half * a.abs().element_sum();
        !self.axes.iter().zip(self.half).any(|(a, h)| apart(a, h))
    }
}

/// What is listed and drawn together: a look (materials.rs), a mesh, whether it casts a shadow, and whether it fades. The
/// plain look is the first.
type Kind = (u32, MeshKey, bool, bool);
/// What one call draws: a look, a mesh, its version, a page of records, and whether they fade.
type Together = (u32, MeshKey, u8, u32, bool);

/// Where an object's parts are.
#[derive(Default)]
struct Place {
    /// Region, kind and record.
    item: Option<(usize, Kind, u32)>,
    /// Its material's row, and its middle from the region's.
    row: u32,
    middle: Vec3,
    missing: Option<BlobRef>,
    /// The light's region; `None` within for one that reaches everywhere.
    light: Option<Option<usize>>,
    /// The regions of its faces, in order.
    faces: Vec<usize>,
    /// Whether stand-ins may hold it, when it last changed and how long after that they may, and the time of its entry in
    /// the queue for that. Another entry is from before it was gone for a while.
    settled: bool,
    changed: Duration,
    wait: Duration,
    queued: Option<Duration>,
    fade: Option<Fade>,
}

/// `object`, if it is to be drawn: one that has left isn't, and without a fade it has left at once.
fn there(object: Option<&KeptObject>, fade: Option<Fade>) -> Option<&KeptObject> {
    object.filter(|o| o.passing != Passing::Leaves || fade.is_some_and(|f| !f.over))
}

/// The things in one region that are of one kind.
struct Alike {
    kind: Kind,
    /// The largest [`Fitted::width`] any of them ever had.
    width: f64,
    /// By id, with their records.
    ids: Vec<(ObjectId, u32)>,
}

/// The things drawn in one region. By id within a kind, so of two surfaces in the same place the same one always shows.
#[derive(Default)]
struct Things {
    items: Vec<Alike>,
    faces: Vec<(ObjectId, FaceItem)>,
    /// The objects no stand-in holds, with how many parts each has here.
    restless: BTreeMap<ObjectId, u32>,
}

impl Things {
    fn find(&self, kind: Kind) -> Result<usize, usize> {
        self.items.binary_search_by_key(&kind, |a| a.kind)
    }

    fn alike(&mut self, kind: Kind) -> Option<&mut Alike> {
        self.find(kind).ok().map(|k| &mut self.items[k])
    }

    fn is_empty(&self) -> bool {
        self.items.is_empty() && self.faces.is_empty()
    }
}

/// The kept world as the renderer holds it: where every object is, and what has to be written.
#[derive(Default)]
pub(crate) struct Resting {
    /// The kept world it was brought up to.
    last: IdMap<Kept>,
    places: HashMap<ObjectId, Place>,
    things: Regions<Things>,
    lights: Regions<Vec<(ObjectId, LightItem)>>,
    /// Lights without an end to their reach: every view looks at each.
    everywhere: BTreeMap<ObjectId, LightItem>,
    /// Records given back, the lowest first, and how many were ever given out.
    free: BinaryHeap<Reverse<u32>>,
    records: u32,
    writes: Vec<(u32, Instance)>,
    /// How many kept objects draw each mesh, have each look, and each row of a material.
    uses: BTreeMap<MeshKey, u32>,
    looks: BTreeMap<u32, u32>,
    rows: BTreeMap<u32, u32>,
    waiting: BTreeMap<BlobRef, BTreeSet<ObjectId>>,
    /// The missing file asked for last.
    asked: Option<BlobRef>,
    /// How far the rolling check has gone round, and the records it writes again.
    looked: usize,
    again: Vec<(u32, Instance)>,
    /// How often that check found something wrong; several objects in one picture are once.
    misses: u32,
    /// The time of the picture, and the changed objects by when to see whether they have been at rest for long enough.
    pub now: Duration,
    queue: VecDeque<(Duration, ObjectId)>,
    /// Whether what comes and goes with its place fades. If not, every object is simply there or gone.
    pub fades: bool,
    /// When each fade ends. Another entry of an object is from before it changed.
    ending: BinaryHeap<Reverse<(Duration, ObjectId)>>,
    /// Everything is being put in anew, so nothing begins to fade.
    anew: bool,
    /// It has taken in a world before. A new renderer hasn't: what came long ago is simply there.
    begun: bool,
    /// Where the player looks from.
    pub eye: Option<Pos>,
    /// Counts how often the whole world went, so that a stand-in made for an earlier one is known.
    era: u64,
    gathering: Option<Gather>,
    /// The stand-ins being made, and the faces in them.
    making: Vec<(CellId, Vec<Shown>)>,
    /// The cells that have a stand-in and the faces in it, some that had one, and which was looked at last. One that went
    /// to save memory stays if it has faces: a larger one around it still shows them.
    made: BTreeMap<usize, (CellId, Vec<Shown>)>,
    faces_looked: usize,
    /// Where the search for the next one starts.
    turn: usize,
    /// How many stand-ins the last picture wanted.
    wants: usize,
}

/// By their print too: a NaN isn't equal to itself.
fn alike<T: PartialEq + std::fmt::Debug>(a: &T, b: &T) -> bool {
    a == b || format!("{a:?}") == format!("{b:?}")
}

impl Resting {
    /// Whether the rolling check found something wrong a second time: every picture makes everything anew from there on,
    /// until the world is empty.
    pub fn off(&self) -> bool {
        self.misses > 1
    }

    /// Bring everything up to `now`. `fit` says how an item is drawn. This costs what differs from the last time.
    pub fn follow(&mut self, now: &IdMap<Kept>, fit: &mut dyn FnMut(&DrawItem) -> Fitted) {
        if self.off() {
            // Nothing is at rest for long, so no stand-ins are made either.
            *self = self.started_over();
        }
        self.anew |= !std::mem::replace(&mut self.begun, true);
        let last = std::mem::replace(&mut self.last, now.clone());
        now.diff(&last, |id, object, _| self.put(id, object.map(|o| &**o), fit));
        if self.last.is_empty() {
            *self = Resting { misses: 0, looked: 0, anew: false, ..self.started_over() };
        }
        self.anew = false;
        self.end_fades(fit);
    }

    /// With nothing in it, to be put in anew.
    fn started_over(&self) -> Resting {
        Resting {
            misses: self.misses,
            looked: self.looked,
            era: self.era + 1,
            now: self.now,
            fades: self.fades,
            eye: self.eye,
            anew: true,
            begun: true,
            ..Resting::default()
        }
    }

    /// What has come is drawn as anything else from here on, and what has left no more.
    fn end_fades(&mut self, fit: &mut dyn FnMut(&DrawItem) -> Fitted) {
        for _ in 0..FADES_ENDED {
            let Some(&Reverse((due, id))) = self.ending.peek().filter(|e| e.0.0 <= self.now) else { return };
            self.ending.pop();
            let fade = self.places.get_mut(&id).and_then(|p| p.fade.as_mut());
            if let Some(f) = fade.filter(|f| !f.over && f.from + FADE == due) {
                f.over = true;
                let object = self.last.get(&id).cloned();
                self.put(id, object.as_deref(), fit);
            }
        }
    }

    /// Draw the objects whose mesh file has come as themselves. `has`: whether a file is there.
    pub fn arrivals(&mut self, mut has: impl FnMut(&BlobRef) -> bool, fit: &mut dyn FnMut(&DrawItem) -> Fitted) {
        use std::ops::Bound::{Excluded, Unbounded};
        for _ in 0..self.waiting.len().min(ASKED) {
            let next = self.asked.and_then(|a| self.waiting.range((Excluded(a), Unbounded)).next());
            let Some((&blob, _)) = next.or_else(|| self.waiting.iter().next()) else { return };
            self.asked = Some(blob);
            if has(&blob) {
                for id in self.waiting.remove(&blob).into_iter().flatten() {
                    let object = self.last.get(&id).cloned();
                    self.put(id, object.as_deref(), fit);
                }
            }
        }
    }

    /// Look at another few objects, so that all come round, in every build of the game: is each listed where it is, and
    /// drawn as it is? Their records are written again, since what is on the card can't be read back cheaply. If one is
    /// wrong, or there is one too many, everything is made anew from the kept world, the only thing here that goes over
    /// all of it; after a second time every picture does that ([`Resting::off`]), and there is nothing left to check.
    /// Returns how many were wrong: each is a bug.
    pub fn look_round(&mut self, fit: &mut dyn FnMut(&DrawItem) -> Fitted) -> u32 {
        if self.off() {
            return 0;
        }
        let last = self.last.clone();
        let at = self.looked;
        self.looked = at.wrapping_add(LOOKED_AT);
        let mut wrong = u32::from(self.places.len() != last.len()) + u32::from(self.things.wrong);
        for k in 0..LOOKED_AT.min(last.len()) {
            let Some((id, object)) = last.nth(at.wrapping_add(k) % last.len()) else { break };
            match self.record_of(*id, object, fit) {
                Some(record) => self.again.extend(record),
                None => wrong += 1,
            }
        }
        if wrong > 0 {
            let misses = self.misses + 1;
            *self = Resting { misses, ..self.started_over() };
            self.follow(&last, fit);
        }
        wrong
    }

    /// `object`'s record, if it has one, or `None` if something of it isn't held as it is.
    fn record_of(
        &self,
        id: ObjectId,
        object: &KeptObject,
        fit: &mut dyn FnMut(&DrawItem) -> Fitted,
    ) -> Option<Option<(u32, Instance)>> {
        let place = self.places.get(&id)?;
        let nothing = KeptObject::default();
        let object = there(Some(object), place.fade).unwrap_or(&nothing);
        let light = match (&object.light, place.light) {
            (None, None) => true,
            (Some(l), Some(None)) => self.everywhere.get(&id).is_some_and(|o| alike(o, l)),
            (Some(l), Some(Some(region))) => {
                let lights = self.lights.get(region)?;
                let (middle, reach) = crate::lights::reach_of(l)?;
                self.lights.region(region) == region_of(middle, reach)
                    && lights.iter().any(|(o, held)| *o == id && alike(held, l))
            }
            _ => false,
        };
        let faces = object.faces.len() == place.faces.len()
            && object.faces.iter().zip(&place.faces).all(|(f, region)| {
                let held = self.things.get(*region).map_or(&[][..], |t| &t.faces);
                let own = &held[held.partition_point(|(o, _)| *o < id)..];
                own.iter().take_while(|(o, _)| *o == id).any(|(_, held)| alike(held, f))
            });
        // Counted as at rest or not in every region it is in, as it is here: a stand-in goes by that.
        let counted = place
            .item
            .iter()
            .map(|i| i.0)
            .chain(place.faces.iter().copied())
            .all(|region| self.things.get(region).is_some_and(|t| t.restless.contains_key(&id) != place.settled));
        if !light || !faces || !counted {
            return None;
        }
        match (&object.item, place.item) {
            (None, None) => Some(None),
            (Some(it), Some((region, kind, record))) => {
                let things = self.things.get(region)?;
                let ids = &things.items[things.find(kind).ok()?].ids;
                let listed = ids[ids.binary_search_by_key(&id, |(o, _)| *o).ok()?].1 == record;
                if place.missing.is_some() {
                    // Its file may have come without being asked for yet: `arrivals` makes it anew then.
                    return listed.then_some(None);
                }
                let d = fit(it);
                let right = listed
                    && kind == d.kind(place.fade)
                    && place.row == d.dress.row
                    && self.things.region(region) == region_of(it.pose.pos, d.reach);
                let at = Instance::at(self.things.middle(region), &it.pose, d.size);
                right.then(|| Some((record, at.looking(it, d.dress.row).fading(place.fade))))
            }
            _ => None,
        }
    }

    /// It is `now`: what has been at rest for a while may go into stand-ins, and one whose face shows something else goes.
    /// First of all in each picture: once it is picked, the stand-ins it draws must stay.
    pub fn rest(&mut self, now: Duration, models: &dyn Models) {
        self.now = now;
        self.look_at_faces(models);
        for _ in 0..SETTLES {
            let Some((due, id)) = self.queue.front().copied().filter(|(due, _)| *due <= now) else { return };
            self.queue.pop_front();
            let Some(place) = self.places.get_mut(&id).filter(|p| p.queued == Some(due)) else { continue };
            if place.changed + place.wait > now {
                // It changed since, or waits longer. Looked at again after the shortest wait, so the queue stays in order.
                place.queued = Some(now + QUIET);
                self.queue.push_back((now + QUIET, id));
                continue;
            }
            place.queued = None;
            self.settle(id, true);
        }
    }

    /// Stand-ins may hold `id`'s parts from now on, or no longer.
    fn settle(&mut self, id: ObjectId, settled: bool) {
        let Some(place) = self.places.get_mut(&id).filter(|p| p.settled != settled) else { return };
        place.settled = settled;
        let regions: Vec<usize> = place.item.iter().map(|i| i.0).chain(place.faces.iter().copied()).collect();
        for region in regions {
            let restless = &mut self.things.get_mut(region).expect("a part is in it").restless;
            if settled {
                restless.remove(&id);
                self.things.count_parts(region, 1, -1, self.now);
            } else {
                *restless.entry(id).or_default() += 1;
                self.things.count_parts(region, -1, 1, self.now);
            }
        }
    }

    /// One more part of `id`, which isn't settled, is in `region`, or one less.
    fn part(&mut self, id: ObjectId, region: usize, more: bool) {
        let restless = &mut self.things.get_mut(region).expect("the part is in it").restless;
        let n = restless.entry(id).or_default();
        let counted = more || *n > 0;
        *n = if more { *n + 1 } else { n.saturating_sub(1) };
        if *n == 0 {
            restless.remove(&id);
        }
        self.things.wrong |= !counted;
        self.things.count_parts(region, 0, if more { 1 } else { -1 }, self.now);
    }

    /// Whether a kept object draws this mesh.
    pub fn draws(&self, mesh: &MeshKey) -> bool {
        self.uses.contains_key(mesh)
    }

    /// Whether a kept object has this look, or this row.
    pub fn has_look(&self, look: u32) -> bool {
        self.looks.contains_key(&look)
    }

    pub fn has_row(&self, row: u32) -> bool {
        self.rows.contains_key(&row)
    }

    /// The records to write since the last call, in order, none twice.
    fn written(&mut self) -> Vec<(u32, Instance)> {
        let mut w = std::mem::take(&mut self.writes);
        // The latest of each first.
        w.reverse();
        w.sort_by_key(|(k, _)| *k);
        w.dedup_by_key(|(k, _)| *k);
        w
    }

    /// The pages the records need.
    fn pages(&self) -> usize {
        self.records.div_ceil(PAGE) as usize
    }

    fn put(&mut self, id: ObjectId, object: Option<&KeptObject>, fit: &mut dyn FnMut(&DrawItem) -> Fitted) {
        let was_settled = self.places.get(&id).is_some_and(|p| p.settled);
        self.settle(id, false);
        let mut old = self.places.remove(&id).unwrap_or_default();
        let (had_item, old_look) = (old.item.is_some(), old.item.map_or(0, |(_, kind, _)| kind.0));
        let wait = if old.wait.is_zero() || was_settled && self.now >= old.changed + old.wait * AGAIN {
            QUIET
        } else if was_settled {
            (old.wait * 2).min(MOST_QUIET)
        } else {
            old.wait
        };
        let (kept, mut fade) = (object.is_some(), self.fade_of(object, &old));
        let object = there(object, fade);
        let fitted = object.and_then(|o| o.item.as_ref()).map(|it| (it, fit(it)));
        if let Some(f) = fade.as_mut().filter(|f| !f.over) {
            // One that comes begins once its mesh is there.
            let near = |it: &DrawItem, d: &Fitted| {
                self.eye.is_some_and(|eye| offset_vec(it.pose.pos - eye).length() <= NEVER_WAITS + d.reach)
            };
            let waits = !f.leaves && fitted.as_ref().is_some_and(|(it, d)| d.missing.is_some() && !near(it, d));
            if waits && old.fade.is_none() {
                f.from = self.now + FADE_WAITS;
            } else if !waits {
                f.from = f.from.min(self.now);
            }
            self.ending.push(Reverse((f.from + FADE, id)));
        }
        // One that no stand-in may hold never comes to rest.
        let alone = fitted.as_ref().is_some_and(|(_, d)| d.alone);
        let queued = old.queued.or(object.map(|_| self.now + QUIET)).filter(|_| !alone);
        let mut new = Place { changed: self.now, wait, queued, fade, ..Default::default() };
        if object.is_some() && old.queued.is_none() && !alone {
            self.queue.push_back((self.now + QUIET, id));
        }
        if let Some(blob) = old.missing.take()
            && let Some(ids) = self.waiting.get_mut(&blob)
        {
            ids.remove(&id);
            if ids.is_empty() {
                self.waiting.remove(&blob);
            }
        }
        if let Some((it, d)) = fitted {
            let kind = d.kind(fade);
            let (region, _) = self.things.put(region_of(it.pose.pos, d.reach), d.reach);
            let record = match old.item {
                Some((r, was, record)) if (r, was) == (region, kind) => {
                    old.item = None;
                    record
                }
                _ => self.put_in(id, region, kind),
            };
            let alike = self.things.get_mut(region).expect("just put").alike(kind).expect("just put");
            alike.width = alike.width.max(d.width);
            let at = Instance::at(self.things.middle(region), &it.pose, d.size);
            self.writes.push((record, at.looking(it, d.dress.row).fading(fade)));
            new.item = Some((region, kind, record));
            (new.row, new.middle) = (d.dress.row, at.place_of(d.middle));
            // Before the old one is given back: the same one stays in use.
            count(&mut self.looks, kind.0, true);
            count(&mut self.rows, new.row, true);
            new.missing = d.missing;
            if let Some(blob) = d.missing {
                self.waiting.entry(blob).or_default().insert(id);
            }
        }
        for f in object.map_or(&[][..], |o| &o.faces) {
            let reach = f64::from(f.size[0]).hypot(f64::from(f.size[1])) / 2.0;
            let (region, things) = self.things.put(region_of(f.pose.pos, reach), reach);
            // Behind the same object's old ones, which are taken out below, the first first.
            things.faces.insert(things.faces.partition_point(|(o, _)| *o <= id), (id, f.clone()));
            self.part(id, region, true);
            new.faces.push(region);
        }
        // Before the new light goes in: both are found by the id alone.
        match old.light.take() {
            None => {}
            Some(None) => {
                self.everywhere.remove(&id);
            }
            Some(Some(region)) => {
                let lights = self.lights.get_mut(region).expect("the light is in it");
                lights.retain(|(o, _)| *o != id);
                if lights.is_empty() {
                    self.lights.emptied(region);
                }
            }
        }
        if let Some(l) = object.and_then(|o| o.light) {
            new.light = Some(match crate::lights::reach_of(&l) {
                None => {
                    self.everywhere.insert(id, l);
                    None
                }
                Some((middle, reach)) => {
                    let (region, lights) = self.lights.put(region_of(middle, reach), reach);
                    lights.push((id, l));
                    Some(region)
                }
            });
        }
        if had_item {
            count(&mut self.looks, old_look, false);
            count(&mut self.rows, old.row, false);
        }
        self.take_out(id, old);
        // One that has left too, until the kept world has it no more.
        if kept {
            self.places.insert(id, new);
        }
    }

    /// The fade of `object`, which was in `old`.
    fn fade_of(&self, object: Option<&KeptObject>, old: &Place) -> Option<Fade> {
        let leaves = match object?.passing {
            Passing::Came if self.fades => false,
            Passing::Leaves if self.fades => true,
            _ => return None,
        };
        let known = old.item.is_some() || old.light.is_some() || !old.faces.is_empty();
        match old.fade {
            Some(f) if f.leaves == leaves => Some(f),
            Some(f) => Some(f.turned(self.now)),
            // One that is there already, or came while nothing faded.
            None => Some(Fade { from: self.now, leaves, over: self.anew || known && !leaves }),
        }
    }

    /// Give `id` a record, listed in `region`.
    fn put_in(&mut self, id: ObjectId, region: usize, kind: Kind) -> u32 {
        let record = match self.free.pop() {
            Some(Reverse(k)) => k,
            None => {
                self.records += 1;
                self.records - 1
            }
        };
        let things = self.things.get_mut(region).expect("just put");
        let k = things.find(kind).unwrap_or_else(|k| {
            things.items.insert(k, Alike { kind, width: 0.0, ids: Vec::new() });
            k
        });
        let ids = &mut things.items[k].ids;
        ids.insert(ids.partition_point(|(o, _)| *o < id), (id, record));
        count(&mut self.uses, kind.1, true);
        self.part(id, region, true);
        record
    }

    /// Take out the item and the faces `old` says `id` had.
    fn take_out(&mut self, id: ObjectId, old: Place) {
        if let Some((region, kind, record)) = old.item {
            self.free.push(Reverse(record));
            let things = self.things.get_mut(region).expect("the item is in it");
            let k = things.find(kind).expect("the item's kind");
            let ids = &mut things.items[k].ids;
            // One changed from one kind to another is in two lists, never twice in one.
            ids.remove(ids.binary_search_by_key(&id, |(o, _)| *o).expect("the item"));
            if ids.is_empty() {
                things.items.remove(k);
            }
            count(&mut self.uses, kind.1, false);
            self.part(id, region, false);
            self.tidy(region);
        }
        for region in old.faces {
            let faces = &mut self.things.get_mut(region).expect("the face is in it").faces;
            faces.remove(faces.partition_point(|(o, _)| *o < id));
            self.part(id, region, false);
            self.tidy(region);
        }
    }

    fn tidy(&mut self, region: usize) {
        if self.things.get(region).is_some_and(Things::is_empty) {
            self.things.emptied(region);
        }
    }

    /// The kept lights that may reach one of `views`, and those that reach everywhere, by id.
    pub fn lights_for(&self, views: &[ViewVolume]) -> Vec<LightItem> {
        let mut found: Vec<(ObjectId, LightItem)> = self.everywhere.iter().map(|(id, l)| (*id, *l)).collect();
        self.lights.search(
            |m, h| views.iter().any(|v| v.touches_cube(m, h)),
            |i, _, _| found.extend_from_slice(self.lights.get(i).expect("found")),
        );
        found.sort_by_key(|(id, _)| *id);
        found.into_iter().map(|(_, l)| l).collect()
    }

    /// What pictures of `views` draw, relative to `anchor`, with the shadow of what is in `shadow`.
    ///
    /// - `version`: which version of a mesh will do for a thing with this look and this wide ([`Fitted::width`]) for each
    ///   metre it is away.
    /// - `blends`: whether what is behind a look shows through it.
    /// - `sharp`: how many pixels a metre covers at a metre's distance, for the stand-ins; without it there are none.
    pub fn pick(
        &self,
        views: &[ViewVolume],
        anchor: Pos,
        shadow: Option<&ShadowBox>,
        version: &dyn Fn(&MeshKey, u32, f64) -> u8,
        blends: &dyn Fn(u32) -> bool,
        sharp: Option<f64>,
    ) -> Picked {
        let seen = |m, h| views.iter().any(|v| v.touches_cube(m, h));
        let shades = |m, h| shadow.is_some_and(|s| s.touches(m, h));
        let near = |m: Pos, h: f64| offset_vec(m - anchor).abs().max_element() <= FACES_READY + h;
        let mut picked = Picked::default();
        // Always in the same order, as within a region.
        let mut regions: BTreeMap<Region, Found> = BTreeMap::new();
        // The view's: from the outside in, down to where a stand-in holds all but what is restless.
        let mut open: Vec<(usize, bool)> = self.things.outermost().iter().map(|i| (*i, false)).collect();
        while let Some((i, mut held)) = open.pop() {
            let n = self.things.node_at(i).expect("a region in use");
            let bounds = n.bounds();
            if held && n.far.restless == 0 || !seen(n.middle, bounds) {
                continue;
            }
            if !held
                && n.wide()
                && n.far.settled >= FEW
                && let Some(sharp) = sharp
            {
                let away = views.iter().map(|v| v.distance_to_cube(n.middle, bounds)).fold(f64::INFINITY, f64::min);
                let made = n.far.made.as_ref();
                let step = made.map_or(n.step(), |m| f64::from(m.model.step));
                let limit = if made.is_some_and(|m| m.drawn.get()) { GIVES_WAY_PX } else { TAKES_OVER_PX };
                let small = step * sharp <= limit * away;
                match made {
                    Some(m) => {
                        m.drawn.set(small);
                        if small {
                            m.used.set(self.now);
                            let o = offset_vec(n.middle - anchor).as_vec3();
                            picked.far.push((i, [o.x, o.y, o.z, m.model.step]));
                            held = true;
                        }
                    }
                    None if small => picked.wanted.push(i),
                    None => {}
                }
            }
            if let Some(h) = n.own.as_ref().map(|(_, reach)| self.things.half(i) + reach)
                && seen(n.middle, h)
            {
                regions.insert(self.things.region(i), Found { i, half: h, seen: true, held, ..Default::default() });
            }
            open.extend(n.within.iter().map(|k| (*k, held)));
        }
        self.things.search(
            |m, h| shades(m, h) || near(m, h),
            |i, m, h| {
                let r = regions.entry(self.things.region(i)).or_insert(Found { i, half: h, ..Default::default() });
                (r.shades, r.near) = (shades(m, h), near(m, h));
            },
        );
        let mut lists: [BTreeMap<Together, Vec<Listed>>; 2] = Default::default();
        for f in regions.into_values() {
            let things = self.things.get(f.i).expect("found");
            let fade = |id: &ObjectId| self.places.get(id).and_then(|p| p.fade).map_or(0.0, Fade::mark);
            if f.near || f.seen && !f.held {
                picked.faces.extend(things.faces.iter().map(|(id, f)| (f.clone(), fade(id))));
            } else if f.seen && !things.faces.is_empty() {
                let restless = things.faces.iter().filter(|(id, _)| things.restless.contains_key(id));
                picked.faces.extend(restless.map(|(id, f)| (f.clone(), fade(id))));
            }
            let middle = self.things.middle(f.i);
            let away = views.iter().map(|v| v.distance_to_cube(middle, f.half)).fold(f64::INFINITY, f64::min);
            for alike in things.items.iter().filter(|a| a.kind.0 != 0) {
                let most = picked.widths.entry(alike.kind.0).or_default();
                // Within a thing's own width it covers the view.
                *most = most.max(alike.width / away.max(alike.width));
            }
            let some = f.seen && f.held && !things.restless.is_empty();
            if things.items.is_empty() || !(f.seen && !f.held || f.shades || some) {
                continue;
            }
            let o = offset_vec(middle - anchor);
            let at = picked.offsets.len() as u32;
            picked.offsets.push([o.x as f32, o.y as f32, o.z as f32, 0.0]);
            let from = Vec3::new(o.x as f32, o.y as f32, o.z as f32);
            // A see-through thing: it casts no shadow, so only the view draws it.
            let mut pane = |id: ObjectId, (look, mesh, _, fades): Kind, version: u8, k: u32| {
                let Some(place) = self.places.get(&id) else { return };
                let (page, entry) = (Some((k / PAGE) as usize), [k % PAGE, at]);
                picked.panes.push(Pane {
                    at: from + place.middle,
                    id,
                    look,
                    mesh,
                    version,
                    page,
                    fades,
                    entry,
                    front: false,
                });
            };
            // The box for a missing mesh file, with an eye too near it: it isn't drawn, and casts no shadow.
            let hidden = |id: &ObjectId, mesh: MeshKey| {
                mesh == MeshKey::Bounds
                    && self.places.get(id).is_some_and(|p| p.missing.is_some())
                    && self.last.get(id).and_then(|o| o.item.as_ref()).is_some_and(|it| looms(it, views))
            };
            for alike in &things.items {
                // Its shadow is the same version's: none falls on itself from a surface that isn't drawn.
                let (look, mesh, casts, fades) = alike.kind;
                let version = version(&mesh, look, alike.width / away);
                if blends(look) {
                    for (id, k) in alike.ids.iter().filter(|(id, _)| f.seen && !f.held && !hidden(id, mesh)) {
                        pane(*id, alike.kind, version, *k);
                    }
                    continue;
                }
                for (list, _) in
                    lists.iter_mut().zip([f.seen && !f.held, f.shades && casts]).filter(|(_, listed)| *listed)
                {
                    // Neighbours are mostly in one page.
                    for run in alike.ids.chunk_by(|a, b| a.1 / PAGE == b.1 / PAGE) {
                        let list = list.entry((look, mesh, version, run[0].1 / PAGE, fades)).or_default();
                        list.extend(run.iter().filter(|(id, _)| !hidden(id, mesh)).map(|(_, k)| [k % PAGE, at]));
                    }
                }
            }
            for id in things.restless.keys().filter(|_| some) {
                let Some((region, kind, k)) = self.places.get(id).and_then(|p| p.item) else { continue };
                if region == f.i && !hidden(id, kind.1) {
                    let k0 = things.find(kind).expect("the item's kind");
                    let (look, mesh, _, fades) = kind;
                    let version = version(&mesh, look, things.items[k0].width / away);
                    if blends(look) {
                        pane(*id, kind, version, k);
                    } else {
                        lists[0].entry((look, mesh, version, k / PAGE, fades)).or_default().push([k % PAGE, at]);
                    }
                }
            }
        }
        let [view, shadow] = lists;
        for (lists, draws) in [(view, &mut picked.view), (shadow, &mut picked.shadow)] {
            for ((look, mesh, version, page, fades), list) in lists.into_iter().filter(|(_, l)| !l.is_empty()) {
                let from = picked.list.len() as u32;
                picked.list.extend(list);
                let list = from..picked.list.len() as u32;
                draws.push(Draw { look, mesh, version, page: Some(page as usize), fades, list });
            }
        }
        picked
    }

    /// Go on with the next stand-in of those a picture `wanted`: its parts, once they are all gathered.
    pub fn next_stand_in(&mut self, wanted: &[usize], models: &mut dyn Models) -> Option<ToMake> {
        self.wants = wanted.len();
        if self.gathering.as_ref().is_some_and(|g| !self.is_now(g.cell)) {
            self.gathering = None;
        }
        if self.gathering.is_none() && self.making.len() < MAKING {
            let tries = wanted.len().min(TRIES);
            let next = (0..tries).find_map(|k| self.first_to_make(wanted[(self.turn + k) % wanted.len()]));
            self.turn = self.turn.wrapping_add(tries);
            self.gathering = next.map(|i| self.gather(i));
        }
        let mut g = self.gathering.take()?;
        for _ in 0..GATHERS {
            if let Some(id) = g.items.pop() {
                let Some(it) = self.last.get(&id).and_then(|o| o.item.as_ref()) else {
                    // A settled part of no object: a bug, and all is made anew in the next picture.
                    self.things.wrong = true;
                    return None;
                };
                let d = models.fit(it);
                let Some(model) = models.triangles(&d.mesh, g.step / (2.0 * d.width.max(1e-9))) else {
                    // Its simpler versions are on their way: later.
                    self.things.node_at_mut(g.cell.node).expect("it is as it was").far.changed = self.now;
                    return None;
                };
                let mut at = Instance::at(g.middle, &it.pose, d.size).looking(it, 0);
                (0..3).for_each(|k| at.color[k] *= d.tint[k]);
                if let Some(m) = it.material.as_deref() {
                    for (k, file) in maps_of(m).into_iter().enumerate().filter(|_| d.mapped) {
                        let Some((file, read)) = file else { continue };
                        let key = (file, read, m.by);
                        let known = g.maps.entry(key).or_insert_with(|| {
                            let image = Image::Map(file, read, m.by);
                            let average = models.average(&image);
                            g.shown.push((image, average));
                            average
                        });
                        at = averaged(at, k, known.unwrap_or([1.0; 3]));
                    }
                    if m.unlit {
                        at = glowing(at);
                    }
                    if m.both_sides {
                        g.parts.push(Part::Thing(turned(&model), at));
                    }
                }
                g.parts.push(Part::Thing(model, at));
                #[cfg(test)]
                g.holds.push(id);
            } else if let Some(f) = g.faces.pop() {
                let both = matches!(f.face.shows, pe_seams::Shows::Picture { both_sides: true, .. });
                let (pose, size) = (f.pose, [f.size[0], f.size[1], 1.0]);
                let image = Image::Face(f);
                let color = models.average(&image);
                if let Some(c) = color {
                    let square = models.triangles(&MeshKey::Square(false), 1.0).expect("a built-in mesh");
                    let at = Instance {
                        color: [c[0], c[1], c[2], 1.0],
                        emissive_rough: [0.0, 0.0, 0.0, crate::scene::FACE_ROUGHNESS],
                        ..Instance::at(g.middle, &pose, size)
                    };
                    if both {
                        g.parts.push(Part::Thing(turned(&square), at));
                    }
                    g.parts.push(Part::Thing(square, at));
                }
                g.shown.push((image, color));
            } else {
                self.making.push((g.cell, g.shown));
                return Some(ToMake {
                    cell: g.cell,
                    parts: g.parts,
                    step: g.step as f32,
                    #[cfg(test)]
                    holds: g.holds,
                });
            }
        }
        self.gathering = Some(g);
        None
    }

    /// Whether a cell still has the content it had.
    fn is_now(&self, cell: CellId) -> bool {
        cell.era == self.era && self.things.node_at(cell.node).is_some_and(|n| n.far.change == cell.change)
    }

    fn cell(&self, node: usize) -> CellId {
        let change = self.things.node_at(node).expect("a region in use").far.change;
        CellId { era: self.era, node, change }
    }

    /// The stand-in to make first for one of cell `i`: its own, or one within it that it is made of. `None` while there's
    /// nothing to do but wait.
    fn first_to_make(&self, i: usize) -> Option<usize> {
        let n = self.things.node_at(i)?;
        // The cells within it have been quiet for as long.
        if n.far.made.is_some()
            || self.now < n.far.changed + CELL_QUIET
            || self.making.iter().any(|(c, _)| *c == self.cell(i))
        {
            return None;
        }
        if !n.smallest() {
            let mut missing = n
                .within
                .iter()
                .filter(|k| self.things.node_at(**k).is_some_and(|n| n.far.settled > 0 && n.far.made.is_none()));
            if missing.clone().next().is_some() {
                return missing.find_map(|k| self.first_to_make(*k));
            }
        }
        Some(i)
    }

    /// Begin a stand-in for cell `i`, whose cells have theirs.
    fn gather(&self, i: usize) -> Gather {
        let n = self.things.node_at(i).expect("a region in use");
        let (middle, step) = (n.middle, n.step());
        let mut g = Gather {
            cell: self.cell(i),
            middle,
            step,
            items: Vec::new(),
            faces: Vec::new(),
            parts: Vec::new(),
            shown: Vec::new(),
            maps: HashMap::new(),
            #[cfg(test)]
            holds: Vec::new(),
        };
        let mut open = vec![i];
        while let Some(k) = open.pop() {
            let n = self.things.node_at(k).expect("a region in use");
            if k != i
                && n.wide()
                && let Some(m) = &n.far.made
            {
                m.used.set(self.now);
                g.parts.push(Part::Cell(m.model.clone(), offset_vec(n.middle - middle)));
                #[cfg(test)]
                g.holds.extend(&m.model.holds);
                continue;
            }
            if n.far.settled == 0 {
                continue;
            }
            if let Some((things, _)) = &n.own {
                let settled = |id: &ObjectId| !things.restless.contains_key(id);
                g.items.extend(things.items.iter().flat_map(|a| &a.ids).map(|(id, _)| *id).filter(settled));
                g.faces.extend(things.faces.iter().filter(|(id, _)| settled(id)).map(|(_, f)| f.clone()));
            }
            open.extend_from_slice(&n.within);
        }
        g
    }

    /// A stand-in is made, with its corners on the card: it is drawn from the next picture on, if its cell is as it was.
    pub fn made(&mut self, cell: CellId, model: StandIn, corners: Option<wgpu::Buffer>) {
        let Some(k) = self.making.iter().position(|(c, _)| *c == cell) else { return };
        let (_, shown) = self.making.swap_remove(k);
        if !self.is_now(cell) {
            return;
        }
        self.made.insert(cell.node, (cell, shown));
        let made = Made { model: Arc::new(model), corners, drawn: false.into(), used: self.now.into() };
        self.things.node_at_mut(cell.node).expect("it is as it was").far.made = Some(made);
        // Only as one is made is there more to hold.
        let mut held: Vec<(Duration, usize, usize)> = Vec::new();
        self.made.retain(|i, (cell, shown)| {
            let Some(n) = self.things.node_at(*i).filter(|n| cell.era == self.era && n.far.change == cell.change)
            else {
                return false;
            };
            let m = n.far.made.as_ref();
            held.extend(m.map(|m| (m.used.get(), *i, std::mem::size_of_val(m.model.corners.as_slice()))));
            m.is_some() || !shown.is_empty()
        });
        let mut all: usize = held.iter().map(|h| h.2).sum();
        held.sort_unstable();
        for (used, i, bytes) in held {
            if all <= MEMORY || used + UNUSED > self.now {
                break;
            }
            self.things.node_at_mut(i).expect("just seen").far.made = None;
            all -= bytes;
        }
    }

    /// The corners of a cell's stand-in, and how many.
    pub fn stand_in(&self, i: usize) -> Option<(&wgpu::Buffer, u32)> {
        let m = self.things.node_at(i)?.far.made.as_ref()?;
        Some((m.corners.as_ref()?, m.model.corners.len() as u32))
    }

    /// Whether everything far away is drawn as it will be if nothing changes.
    pub fn at_rest(&self) -> bool {
        self.queue.is_empty() && self.wants == 0 && self.making.is_empty() && self.gathering.is_none()
    }

    /// Look at the faces of one stand-in: if one shows something else by now, it is made anew.
    fn look_at_faces(&mut self, models: &dyn Models) {
        use std::ops::Bound::{Excluded, Unbounded};
        let next = self.made.range((Excluded(self.faces_looked), Unbounded)).next().or_else(|| self.made.iter().next());
        let Some((&i, (cell, shown))) = next else { return };
        self.faces_looked = i;
        if !self.is_now(*cell) {
            self.made.remove(&i);
            return;
        }
        let other = |(f, was): &Shown| match (was, models.average(f)) {
            (None, None) => false,
            // A clock's hand or the bar of something that plays is no reason.
            (Some(a), Some(b)) => (0..3).any(|k| (a[k].sqrt() - b[k].sqrt()).abs() > 0.1),
            _ => true,
        };
        if shown.iter().any(other) {
            self.things.forget(i, self.now);
        }
    }
}

/// One more of `k`, or one less.
fn count<K: Ord>(of: &mut BTreeMap<K, u32>, k: K, more: bool) {
    if more {
        *of.entry(k).or_default() += 1;
    } else if let std::collections::btree_map::Entry::Occupied(mut n) = of.entry(k) {
        *n.get_mut() -= 1;
        if *n.get() == 0 {
            n.remove();
        }
    }
}

/// `at` with map `k` of its material ([`maps_of`]) as if it were this one colour.
fn averaged(mut at: Instance, k: usize, of: [f32; 3]) -> Instance {
    const _: () = assert!(MAPS == 6);
    match k {
        0 => (0..3).for_each(|k| at.color[k] *= of[k]),
        2 => at.emissive_rough[3] *= of[1],
        3 => at.params[0] *= of[2],
        5 => (0..3).for_each(|k| at.emissive_rough[k] *= of[k]),
        // From afar the bumps are gone, and the little less ambient light too.
        _ => {}
    }
    at
}

/// A surface that shows its colour whatever light falls on it, for a stand-in, where all are lit: black, and with the glow
/// that the tone map (lit.wgsl) makes this colour of.
fn glowing(at: Instance) -> Instance {
    let glow = |y: f32| {
        let y = y.clamp(0.0, 1.0);
        let (a, b, c) = (2.51 - 2.43 * y, 0.03 - 0.59 * y, -0.14 * y);
        ((b * b - 4.0 * a * c).max(0.0).sqrt() - b) / (2.0 * a)
    };
    let [r, g, b, alpha] = at.color;
    Instance { color: [0.0, 0.0, 0.0, alpha], emissive_rough: [glow(r), glow(g), glow(b), 1.0], params: [0.0; 4], ..at }
}

/// The back sides of `model`.
fn turned(model: &[Triangle]) -> Arc<[Triangle]> {
    model.iter().map(|t| Triangle { at: [t.at[0], t.at[2], t.at[1]], normal: -t.normal, ..*t }).collect()
}

/// A region that a picture looks into.
#[derive(Default)]
struct Found {
    i: usize,
    /// Half the width of a cube round what lies in it.
    half: f64,
    /// In view; and if so, whether a stand-in holds what is at rest in it.
    seen: bool,
    held: bool,
    shades: bool,
    near: bool,
}

/// The records and lists on the card, and bind group 0 for each page of records: the view's uniforms, the regions'
/// offsets, and the page.
pub(crate) struct InstanceGpu {
    pub bgl: wgpu::BindGroupLayout,
    /// One view's uniforms, in bytes.
    view: wgpu::BufferSize,
    loose: Room,
    lists: Room,
    places: Room,
    offsets: Room,
    pages: Vec<wgpu::Buffer>,
    /// The loose records' first, then the pages'. Empty while a buffer in them is new.
    binds: Vec<wgpu::BindGroup>,
}

/// A buffer written anew for each picture, made larger when one needs more.
struct Room {
    label: &'static str,
    usage: wgpu::BufferUsages,
    buffer: wgpu::Buffer,
}

impl Room {
    fn new(device: &wgpu::Device, label: &'static str, usage: wgpu::BufferUsages, size: u64) -> Room {
        Room { label, usage, buffer: buffer(device, label, usage, size) }
    }

    /// Whether the buffer is a new one.
    fn write(&mut self, ctx: &crate::gpu::GpuContext, bytes: &[u8]) -> bool {
        let new = bytes.len() as u64 > self.buffer.size();
        if new {
            self.buffer = buffer(&ctx.device, self.label, self.usage, (bytes.len() as u64).next_power_of_two());
        }
        if !bytes.is_empty() {
            ctx.queue.write_buffer(&self.buffer, 0, bytes);
        }
        new
    }
}

fn buffer(device: &wgpu::Device, label: &str, usage: wgpu::BufferUsages, size: u64) -> wgpu::Buffer {
    let usage = usage | wgpu::BufferUsages::COPY_DST;
    device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage, mapped_at_creation: false })
}

const RECORD: u64 = std::mem::size_of::<Instance>() as u64;

impl InstanceGpu {
    /// `view`: the size of one view's uniforms.
    pub fn new(device: &wgpu::Device, view: wgpu::BufferSize) -> InstanceGpu {
        let entry = |binding, visibility, ty, has_dynamic_offset, size| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty: wgpu::BindingType::Buffer { ty, has_dynamic_offset, min_binding_size: size },
            count: None,
        };
        let read = wgpu::BufferBindingType::Storage { read_only: true };
        let (vertex, both) = (wgpu::ShaderStages::VERTEX, wgpu::ShaderStages::VERTEX_FRAGMENT);
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("view and instances"),
            entries: &[
                entry(0, both, wgpu::BufferBindingType::Uniform, true, Some(view)),
                entry(1, vertex, read, false, wgpu::BufferSize::new(16)),
                entry(2, vertex, read, false, wgpu::BufferSize::new(RECORD)),
            ],
        });
        use wgpu::BufferUsages as U;
        InstanceGpu {
            bgl,
            view,
            loose: Room::new(device, "loose instances", U::STORAGE, 1024 * RECORD),
            lists: Room::new(device, "instance lists", U::VERTEX, 4096 * std::mem::size_of::<Listed>() as u64),
            places: Room::new(device, "stand-ins", U::VERTEX, 256 * 16),
            offsets: Room::new(device, "region offsets", U::STORAGE, 256 * 16),
            pages: Vec::new(),
            binds: Vec::new(),
        }
    }

    /// The views' uniforms are in another buffer now.
    pub fn unbind(&mut self) {
        self.binds.clear();
    }

    /// Write a picture's loose records and its list: those records in order, then `picked`'s entries. Then the kept
    /// records that changed, and return how many, without those the rolling check writes again, and in how many writes
    /// all went to the card. `picked`'s draws count from the end of the loose ones: they are moved to where they are in
    /// the whole list.
    pub fn write(
        &mut self,
        ctx: &crate::gpu::GpuContext,
        loose: &[Instance],
        picked: &mut Picked,
        resting: &mut Resting,
    ) -> (u32, u32) {
        let n = loose.len() as u32;
        let list: Vec<Listed> = (0..n).map(|k| [k, 0]).chain(picked.list.iter().copied()).collect();
        for d in picked.view.iter_mut().chain(&mut picked.shadow).chain(picked.blended.iter_mut().flatten()) {
            d.list = d.list.start + n..d.list.end + n;
        }
        self.lists.write(ctx, bytemuck::cast_slice(&list));
        let places: Vec<[f32; 4]> = picked.far.iter().map(|(_, p)| *p).collect();
        self.places.write(ctx, bytemuck::cast_slice(&places));
        let mut new = self.loose.write(ctx, bytemuck::cast_slice(loose));
        new |= self.offsets.write(ctx, bytemuck::cast_slice(&picked.offsets));
        while self.pages.len() < resting.pages() {
            let size = u64::from(PAGE) * RECORD;
            self.pages.push(buffer(&ctx.device, "kept instances", wgpu::BufferUsages::STORAGE, size));
            new = true;
        }
        if resting.pages() == 0 && !self.pages.is_empty() {
            self.pages.clear();
            new = true;
        }
        if new {
            self.binds.clear();
        }
        let written = resting.written();
        // What the rolling check writes again is as it is now, so it may come after the changes.
        let again = std::mem::take(&mut resting.again);
        let runs: Vec<&[(u32, Instance)]> =
            written.chunk_by(|a, b| a.0 + 1 == b.0 && b.0 % PAGE != 0).chain(again.chunks(1)).collect();
        let place = |run: &[(u32, Instance)]| {
            (&self.pages[(run[0].0 / PAGE) as usize], u64::from(run[0].0 % PAGE) * RECORD, run.len() as u64 * RECORD)
        };
        let records: Vec<Instance> = runs.iter().copied().flatten().map(|(_, i)| *i).collect();
        let bytes: &[u8] = bytemuck::cast_slice(&records);
        let mut from = 0;
        if runs.len() <= WRITTEN_SINGLY {
            for run in &runs {
                let (page, at, size) = place(run);
                ctx.queue.write_buffer(page, at, &bytes[from as usize..(from + size) as usize]);
                from += size;
            }
            return (written.len() as u32, runs.len() as u32);
        }
        let all = crate::gpu::init_buffer(&ctx.device, "changed instances", bytes, wgpu::BufferUsages::COPY_SRC);
        let mut enc = ctx.device.create_command_encoder(&Default::default());
        for run in &runs {
            let (page, at, size) = place(run);
            enc.copy_buffer_to_buffer(&all, from, page, at, size);
            from += size;
        }
        // Before the picture's own commands, whatever becomes of those.
        ctx.queue.submit([enc.finish()]);
        (written.len() as u32, 1)
    }

    /// Make the bind groups that are missing, with this buffer of the views' uniforms. Before anything is drawn.
    pub fn bind(&mut self, device: &wgpu::Device, globals: &wgpu::Buffer) {
        if !self.binds.is_empty() {
            return;
        }
        let part = |buffer, size| wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer, offset: 0, size });
        self.binds = std::iter::once(&self.loose.buffer)
            .chain(&self.pages)
            .map(|records| {
                let entries = [part(globals, Some(self.view)), part(&self.offsets.buffer, None), part(records, None)];
                let mut binding = 0;
                let entries = entries.map(|resource| {
                    binding += 1;
                    wgpu::BindGroupEntry { binding: binding - 1, resource }
                });
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("view and instances"),
                    layout: &self.bgl,
                    entries: &entries,
                })
            })
            .collect();
    }

    /// Bind group 0 with the loose records.
    pub fn loose(&self) -> &wgpu::BindGroup {
        &self.binds[0]
    }

    /// Bind group 0 with a page of kept records, or with the loose ones.
    pub fn page(&self, page: Option<usize>) -> &wgpu::BindGroup {
        &self.binds[page.map_or(0, |p| 1 + p)]
    }

    /// The places of the picture's stand-ins, their instances' vertex buffer.
    pub fn places(&self) -> wgpu::BufferSlice<'_> {
        self.places.buffer.slice(..)
    }

    /// The picture's list, the instances' vertex buffer.
    pub fn list(&self) -> wgpu::BufferSlice<'_> {
        self.lists.buffer.slice(..)
    }
}

/// How a list is read: an entry per instance.
pub(crate) const LIST_LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: std::mem::size_of::<Listed>() as u64,
    step_mode: wgpu::VertexStepMode::Instance,
    attributes: &wgpu::vertex_attr_array![2 => Uint32x2],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::{Camera, DepthRange, Fov};
    use crate::lights::testing::{Rng, at};
    use crate::scene::DEFAULT_APPEARANCE;
    use pe_seams::{Light, LightKind, Shape};

    fn id(n: usize) -> ObjectId {
        ObjectId::from_u128(n as u128 * 0x9e37_79b9_7f4a_7c15 + 1)
    }

    fn ball(n: usize, p: DVec3, radius: f32) -> Kept {
        let pose = WorldPose { pos: at(p), rot: glam::DQuat::IDENTITY };
        let item = DrawItem {
            id: id(n),
            pose,
            scale: [1.0; 3],
            shape: Shape::Sphere { radius },
            appearance: DEFAULT_APPEARANCE,
            material: None,
            radius,
            outline: None,
            ghost: None,
            shadows: true,
        };
        KeptObject { item: Some(item), ..Default::default() }.into()
    }

    /// Spheres as they are, and as boxes those whose radius is over 1.
    fn fit(it: &DrawItem) -> Fitted {
        let Shape::Sphere { radius: r } = it.shape else { panic!("only balls here") };
        let mesh = if r > 1.0 { MeshKey::Box(false) } else { MeshKey::Sphere(false) };
        Fitted {
            mesh,
            size: [r; 3],
            reach: f64::from(r) * 3f64.sqrt(),
            width: 1.0,
            missing: None,
            dress: Dress::default(),
            shadows: it.shadows,
            middle: Vec3::ZERO,
            alone: false,
            tint: [1.0; 3],
            mapped: false,
        }
    }

    fn looking(from: DVec3, yaw: f64) -> Camera {
        let pose = WorldPose { pos: at(from), rot: glam::DQuat::from_rotation_y(yaw) };
        Camera::placed(pose, Fov::symmetric(1.0, 1.5), DepthRange::DESKTOP)
    }

    /// The card's kept records, as the writes leave them.
    #[derive(Default)]
    struct Card(BTreeMap<u32, Instance>);

    impl Card {
        fn take(&mut self, r: &mut Resting) -> usize {
            let w = r.written();
            let n = w.len();
            self.0.extend(w);
            n
        }

        /// Where the draws put things, and how large: from the anchor, metres.
        fn places(&self, p: &Picked, draws: &[Draw]) -> Vec<([f32; 3], f32)> {
            let mut out = Vec::new();
            for d in draws {
                for [k, region] in &p.list[d.list.start as usize..d.list.end as usize] {
                    let m = self.0[&(k + d.page.expect("kept") as u32 * PAGE)].model;
                    let o = p.offsets[*region as usize];
                    out.push((std::array::from_fn(|a| m[a][3] + o[a]), m[0][0]));
                }
            }
            out
        }
    }

    fn close(a: &([f32; 3], f32), b: &([f32; 3], f32)) -> bool {
        a.1 == b.1 && (0..3).all(|k| (a.0[k] - b.0[k]).abs() <= 1e-4 + b.0[k].abs() * 1e-6)
    }

    /// After any edits, a picture draws every object in view where it is and as large as it is, once, and its shadow
    /// everything in the light's box that casts one. What was taken out is gone, and leaves nothing behind.
    #[test]
    fn a_picture_draws_what_the_world_holds_after_any_edits() {
        let mut rng = Rng(3);
        let mut world = IdMap::<Kept>::default();
        let (mut r, mut card) = (Resting::default(), Card::default());
        let (mut compared, mut without) = (0, 0);
        for round in 0..60 {
            for _ in 0..40 {
                let n = (rng.f() * 300.0) as usize;
                if rng.f() < 0.25 {
                    world.remove(&id(n));
                } else {
                    let spread = if rng.f() < 0.5 { 30.0 } else { 2_000.0 };
                    let radius = 10f64.powf(rng.within(-2.0, 1.5)) as f32;
                    let mut o = ball(n, rng.point(spread), radius).take();
                    o.item.as_mut().unwrap().shadows = rng.f() < 0.7;
                    world.insert(id(n), o.into());
                }
            }
            r.follow(&world, &mut fit);
            card.take(&mut r);
            let cam = looking(rng.point(40.0), rng.within(0.0, 6.0));
            let (anchor, views) = (cam.pose.pos, [cam.volume()]);
            let along = rng.point(1.0).normalize();
            let across = along.cross(DVec3::Y).normalize();
            let light = ShadowBox { anchor, axes: [across, across.cross(along), along], half: [20.0, 20.0, 40.0] };
            let p = r.pick(&views, anchor, Some(&light), &|_, _, _| 0, &|_| false, None);
            let (seen, shades) = (card.places(&p, &p.view), card.places(&p, &p.shadow));
            for (_, o) in &world {
                let it = o.item.as_ref().unwrap();
                let d = fit(it);
                let rel = offset_vec(it.pose.pos - anchor);
                let here = (rel.as_vec3().to_array(), d.size[0]);
                let times = |all: &[([f32; 3], f32)]| all.iter().filter(|a| close(a, &here)).count();
                if views[0].touches_sphere(it.pose.pos, d.reach) {
                    assert_eq!(times(&seen), 1, "round {round}: {here:?} in view");
                    compared += 1;
                }
                let r = d.reach;
                if (0..3).all(|a| light.axes[a].dot(rel).abs() <= light.half[a] + r) {
                    let casts = usize::from(it.shadows);
                    assert_eq!(times(&shades), casts, "round {round}: {here:?} in the light's box");
                    compared += 1;
                    without += 1 - casts;
                }
            }
            for a in seen.iter().chain(&shades) {
                let real = world.iter().any(|(_, o)| {
                    let it = o.item.as_ref().unwrap();
                    let rel = offset_vec(it.pose.pos - anchor).as_vec3().to_array();
                    close(a, &(rel, fit(it).size[0]))
                });
                assert!(real, "round {round}: {a:?} isn't in the world");
            }
        }
        assert!(compared > 1_000 && without > 100, "{compared}, {without} without a shadow");
        for n in 0..300 {
            world.remove(&id(n));
        }
        // One stays, so the tables are emptied by hand and not all at once.
        world.insert(id(999), ball(999, DVec3::ZERO, 0.1));
        r.follow(&world, &mut fit);
        assert_eq!((r.places.len(), r.uses.len()), (1, 1));
        let (region, _) = r.things.put(region_of(at(DVec3::ZERO), 0.1 * 3f64.sqrt()), 0.0);
        assert_eq!(r.things.get(region).unwrap().items.len(), 1);
        world.remove(&id(999));
        r.follow(&world, &mut fit);
        assert_eq!(r.things.count() + r.records as usize, 0);
    }

    /// Isolation Invariance: with a hundred times as many objects lying elsewhere, one that moves in view costs the
    /// same writes and the same list, and a resting world costs no write at all.
    #[test]
    fn what_rests_elsewhere_costs_nothing() {
        let cost = |elsewhere: usize| {
            let mut world: IdMap<Kept> = (0..50)
                .map(|n| (id(n), ball(n, DVec3::new(n as f64 * 0.3 - 7.0, 0.0, -20.0), 0.1)))
                .chain((0..elsewhere).map(|k| {
                    let p = DVec3::new((k % 100) as f64, 0.0, 30_000.0 + (k / 100) as f64);
                    (id(1_000 + k), ball(1_000 + k, p, 0.1))
                }))
                .collect();
            let (mut r, mut card) = (Resting::default(), Card::default());
            r.follow(&world, &mut fit);
            assert_eq!(card.take(&mut r), 50 + elsewhere);
            let mut costs = Vec::new();
            for step in 0..3 {
                if step > 0 {
                    world.insert(id(7), ball(7, DVec3::new(0.0, step as f64, -20.0), 0.1));
                }
                r.follow(&world, &mut fit);
                let cam = looking(DVec3::new(0.0, step as f64, 0.0), 0.0);
                let p = r.pick(&[cam.volume()], cam.pose.pos, None, &|_, _, _| 0, &|_| false, None);
                costs.push((card.take(&mut r), p.list.len(), p.offsets.len(), p.view.len()));
            }
            costs
        };
        let few = cost(100);
        assert_eq!(few, cost(10_000));
        assert_eq!((few[0].0, few[1].0, few[0].1), (0, 1, 50));
    }

    /// Something of the store or the card went wrong, and nothing says so: the rolling check comes round to it within a
    /// quarter as many pictures as there are objects, counts it, and all is as it should be again. It finds nothing in
    /// a world that is right.
    #[test]
    fn what_went_wrong_is_found_by_looking_round() {
        let lamp = |n: usize, range: f32| {
            let light = Light { kind: LightKind::Point, color: [1.0; 3], intensity: 1.0, range };
            let pose = WorldPose { pos: at(DVec3::new(0.0, 0.0, -10.0)), rot: glam::DQuat::IDENTITY };
            Kept::from(KeptObject { light: Some(LightItem { id: id(n), pose, light }), ..Default::default() })
        };
        let world: IdMap<Kept> = (0..100)
            .map(|n| (id(n), ball(n, DVec3::new(0.0, n as f64 * 0.01, -20.0), 0.1)))
            .chain([(id(200), lamp(200, 3.0)), (id(201), lamp(201, 0.0))])
            .collect();
        let cam = looking(DVec3::ZERO, 0.0);
        let round = |r: &mut Resting, card: &mut Card| {
            r.follow(&world, &mut fit);
            let wrong = r.look_round(&mut fit);
            card.take(r);
            card.0.extend(std::mem::take(&mut r.again));
            wrong
        };
        let shown = |r: &Resting, card: &Card| {
            let p = r.pick(&[cam.volume()], cam.pose.pos, None, &|_, _, _| 0, &|_| false, None);
            let mut all: Vec<String> = card.places(&p, &p.view).iter().map(|a| format!("{a:?}")).collect();
            all.sort();
            (all, r.lights_for(&[cam.volume()]).len())
        };
        let (mut r, mut card) = (Resting::default(), Card::default());
        for _ in 0..60 {
            assert_eq!(round(&mut r, &mut card), 0);
        }
        let right = shown(&r, &card);
        assert_eq!((right.0.len(), right.1), (100, 2));
        type Spoil = fn(&mut Resting, &mut Card);
        let spoils: [(&str, u32, Spoil); 8] = [
            ("a record on the card", 0, |r, card| {
                let k = r.places[&id(7)].item.unwrap().2;
                card.0.get_mut(&k).unwrap().model[1][3] += 1.0;
            }),
            ("an object that isn't listed", 1, |r, _| {
                let region = r.places[&id(7)].item.unwrap().0;
                r.things.get_mut(region).unwrap().items[0].ids.retain(|(o, _)| *o != id(7));
            }),
            ("an object nobody knows", 1, |r, _| {
                r.places.remove(&id(7));
            }),
            ("one that is gone", 1, |r, _| {
                r.places.insert(id(300), Place::default());
            }),
            ("one counted as at rest", 1, |r, _| {
                r.places.get_mut(&id(7)).unwrap().settled = true;
            }),
            ("a part too few", 1, |r, _| {
                let region = r.places[&id(7)].item.unwrap().0;
                r.things.count_parts(region, -1_000, 0, r.now);
            }),
            ("a lamp", 1, |r, _| {
                let region = r.places[&id(200)].light.unwrap().unwrap();
                r.lights.get_mut(region).unwrap().clear();
            }),
            ("a lamp without an end", 1, |r, _| r.everywhere.clear()),
        ];
        for (what, count, spoil) in spoils {
            r.misses = 0;
            spoil(&mut r, &mut card);
            let found: u32 = (0..26).map(|_| round(&mut r, &mut card)).sum();
            // A missing place is seen by the count at once, and by the object itself if its turn is in that picture.
            assert!(found == count || what == "an object nobody knows" && found == 2, "{what}: {found}");
            assert_eq!(shown(&r, &card), right, "{what}");
        }
        // The lamp was the first. After a second, each picture makes all anew: whatever goes wrong is right in the next.
        assert!(!r.off());
        r.places.remove(&id(7));
        assert!(round(&mut r, &mut card) > 0 && r.off());
        for _ in 0..3 {
            r.places.remove(&id(7));
            r.everywhere.clear();
            card.0.clear();
            assert_eq!(round(&mut r, &mut card), 0);
            assert_eq!(shown(&r, &card), right);
        }
        r.follow(&IdMap::default(), &mut fit);
        assert!(!r.off(), "another world starts anew");
    }

    /// Things in one place are always listed in the same order, whatever comes and goes around them and wherever the
    /// head is: two equal faces never swap which one shows.
    #[test]
    fn the_order_never_changes() {
        let mut world: IdMap<Kept> = (0..200).map(|n| (id(n), ball(n, DVec3::new(0.0, 0.0, -9.0), 0.5))).collect();
        let mut r = Resting::default();
        let mut rng = Rng(5);
        let order = |r: &Resting, cam: Camera| {
            let p = r.pick(&[cam.volume()], cam.pose.pos, None, &|_, _, _| 0, &|_| false, None);
            let records: Vec<u32> = p.list.iter().map(|[k, _]| *k).collect();
            let of = |n: usize| {
                let record = r.places[&id(n)].item.unwrap().2;
                records.iter().position(|k| *k == record).unwrap()
            };
            (0..20).map(|k| of(k * 10) < of(k * 10 + 1)).collect::<Vec<_>>()
        };
        r.follow(&world, &mut fit);
        let first = order(&r, looking(DVec3::ZERO, 0.0));
        for _ in 0..50 {
            for _ in 0..30 {
                let n = (rng.f() * 200.0) as usize;
                if n % 10 > 1 {
                    let p = DVec3::new(0.0, 0.0, if rng.f() < 0.5 { -9.0 } else { 300.0 });
                    world.insert(id(n), ball(n, p, 0.5));
                }
            }
            r.follow(&world, &mut fit);
            let from = DVec3::new(rng.within(-1.0, 1.0), rng.within(-1.0, 1.0), 0.0);
            assert_eq!(order(&r, looking(from, rng.within(-0.1, 0.1))), first);
        }
    }

    /// A light is found where it reaches the view, one without an end always, and none twice.
    #[test]
    fn the_lights_that_reach_a_view_are_found() {
        let lamp = |n: usize, p: DVec3, range: f32| {
            let light = Light { kind: LightKind::Point, color: [1.0; 3], intensity: 1.0, range };
            let pose = WorldPose { pos: at(p), rot: glam::DQuat::IDENTITY };
            Kept::from(KeptObject { light: Some(LightItem { id: id(n), pose, light }), ..Default::default() })
        };
        let mut world = IdMap::<Kept>::default();
        world.insert(id(1), lamp(1, DVec3::new(0.0, 0.0, -10.0), 3.0));
        world.insert(id(2), lamp(2, DVec3::new(0.0, 0.0, 100.0), 3.0));
        world.insert(id(3), lamp(3, DVec3::new(0.0, 0.0, 100.0), 0.0));
        let mut r = Resting::default();
        let ids = |r: &Resting| {
            let found = r.lights_for(&[looking(DVec3::ZERO, 0.0).volume()]);
            let mut ids: Vec<ObjectId> = found.iter().map(|l| l.id).collect();
            ids.sort();
            ids
        };
        let some = |ns: &[usize]| {
            let mut ids: Vec<ObjectId> = ns.iter().map(|n| id(*n)).collect();
            ids.sort();
            ids
        };
        r.follow(&world, &mut fit);
        assert_eq!(ids(&r), some(&[1, 3]));
        // Moved in, moved out, given an end, and gone.
        world.insert(id(2), lamp(2, DVec3::new(1.0, 0.0, -10.0), 3.0));
        world.insert(id(1), lamp(1, DVec3::new(0.0, 0.0, 200.0), 3.0));
        world.insert(id(3), lamp(3, DVec3::new(0.0, 0.0, 100.0), 5.0));
        r.follow(&world, &mut fit);
        assert_eq!(ids(&r), some(&[2]));
        world.remove(&id(2));
        r.follow(&world, &mut fit);
        assert_eq!(ids(&r), some(&[]));
    }

    /// Fades cost two writes for each thing, and nothing in between; many end over several pictures; and the rolling check
    /// finds everything as it should be all the while.
    #[test]
    fn a_fade_is_written_when_it_begins_and_when_it_ends() {
        let count = 1_200;
        let mut world: IdMap<Kept> = [(id(0), ball(0, DVec3::new(0.0, 0.0, -5.0), 0.3))].into_iter().collect();
        let mut r = Resting { fades: true, now: Duration::from_secs(5), ..Default::default() };
        r.follow(&world, &mut fit);
        assert_eq!(r.written().len(), 1);
        let mark = |world: &mut IdMap<Kept>, passing: Passing| {
            for n in 1..=count {
                let mut o = KeptObject::clone(&ball(n, DVec3::new(n as f64 * 0.01, 0.0, -5.0), 0.3));
                o.passing = passing;
                world.insert(id(n), o.into());
            }
        };
        let step = |r: &mut Resting, world: &IdMap<Kept>, ms: u64| {
            r.rest(Duration::from_secs(5) + Duration::from_millis(ms), &Boxes(None));
            r.follow(world, &mut fit);
            assert_eq!(r.look_round(&mut fit), 0, "after {ms} ms");
            let p =
                r.pick(&[looking(DVec3::ZERO, 0.0).volume()], at(DVec3::ZERO), None, &|_, _, _| 0, &|_| false, None);
            let drawn = |fades: bool| p.view.iter().filter(|d| d.fades == fades).map(|d| d.list.len()).sum::<usize>();
            let marks: Vec<f32> = r.written().iter().map(|(_, i)| i.params[2]).collect();
            (drawn(true), drawn(false), marks)
        };
        mark(&mut world, Passing::Came);
        let (fading, still, marks) = step(&mut r, &world, 0);
        assert_eq!((fading, still, marks.len()), (count, 1, count));
        assert!(marks.iter().all(|m| *m == 6.0), "it begins now");
        assert_eq!(step(&mut r, &world, 100), (count, 1, vec![]));
        assert_eq!(step(&mut r, &world, 299), (count, 1, vec![]));
        for (ms, left) in [(300, 700), (310, 200), (320, 0)] {
            let (fading, still, marks) = step(&mut r, &world, ms);
            assert_eq!((fading, still), (left, 1 + count - left), "after {ms} ms");
            assert!(marks.iter().all(|m| *m == 0.0));
        }
        assert_eq!(step(&mut r, &world, 400), (0, 1 + count, vec![]));
        mark(&mut world, Passing::Leaves);
        let (fading, _, marks) = step(&mut r, &world, 1_000);
        assert_eq!((fading, marks.len()), (count, count));
        assert!(marks.iter().all(|m| *m == -7.0));
        (0..3).for_each(|k| drop(step(&mut r, &world, 1_300 + k)));
        assert_eq!(step(&mut r, &world, 1_400), (0, 1, vec![]));
        // Let go of, nothing is left behind.
        (1..=count).for_each(|n| drop(world.remove(&id(n))));
        assert_eq!(step(&mut r, &world, 1_500), (0, 1, vec![]));
        assert_eq!(r.places.len(), 1);
        // Where everything is made anew, nothing fades again.
        mark(&mut world, Passing::Came);
        step(&mut r, &world, 2_000);
        r.places.insert(id(9_999), Place::default());
        r.rest(Duration::from_secs(8), &Boxes(None));
        r.follow(&world, &mut fit);
        assert_eq!(r.look_round(&mut fit), 1);
        assert_eq!(step(&mut r, &world, 3_100).0, 0);
    }

    /// One that comes and waits for its mesh file begins to fade once it is there, after a second at the latest; near the
    /// player it doesn't wait. In a new renderer nothing fades that was there before.
    #[test]
    fn what_comes_waits_for_its_mesh_but_not_near_the_player() {
        let blob = BlobRef(pe_seams::Hash([3; 32]));
        let mut without = |it: &DrawItem| Fitted { missing: Some(blob), ..fit(it) };
        let came = |n: usize, z: f64| {
            let mut o = KeptObject::clone(&ball(n, DVec3::new(0.0, 0.0, z), 0.5));
            o.passing = Passing::Came;
            (id(n), Kept::from(o))
        };
        let marks = |r: &mut Resting| r.written().iter().map(|(_, i)| i.params[2]).collect::<Vec<_>>();
        let mut world: IdMap<Kept> = [came(1, -5.0), came(2, -90.0)].into_iter().collect();
        let mut r = Resting { fades: true, eye: Some(at(DVec3::ZERO)), ..Default::default() };
        r.rest(Duration::from_secs(5), &Boxes(None));
        r.follow(&world, &mut without);
        assert_eq!(marks(&mut r), [0.0, 0.0], "both were there before");
        world.insert_all([came(3, -10.0), came(4, -60.0)]);
        r.follow(&world, &mut without);
        let mut found = marks(&mut r);
        found.sort_by(f32::total_cmp);
        assert_eq!(found, [6.0, 7.0], "the near one now, the far one in a second");
        // Its mesh is there.
        r.rest(Duration::from_millis(5_250), &Boxes(None));
        r.arrivals(|_| true, &mut fit);
        assert!(marks(&mut r).contains(&6.25), "the far one from now on");
    }

    /// See-through things are drawn far to near, those equally far by id, and neighbours that are alike in one draw, but
    /// for those with two sides. The player's own come apart.
    #[test]
    fn panes_are_drawn_far_to_near() {
        let pane = |n: u128, z: f32, look: u32, front: bool| Pane {
            at: Vec3::new(0.0, 0.0, z),
            id: ObjectId::from_u128(n),
            look,
            mesh: MeshKey::Box(false),
            version: 0,
            page: Some(0),
            fades: false,
            entry: [n as u32, 0],
            front,
        };
        let mut p = Picked { list: vec![[9, 9]], ..Picked::default() };
        p.panes = vec![
            pane(1, -1.0, 1, false),
            pane(5, -4.0, 1, false),
            pane(3, -3.0, 1, false),
            pane(4, -4.0, 1, false),
            pane(6, -8.0, 2, false),
            pane(7, 9.0, 2, false),
            pane(8, -2.0, 1, true),
        ];
        p.sort_panes(Vec3::ZERO, |look| look == 2);
        let entries: Vec<u32> = p.list.iter().map(|e| e[0]).collect();
        assert_eq!(entries, [9, 7, 6, 4, 5, 3, 1, 8]);
        let draws = p.blended.map(|d| d.into_iter().map(|d| (d.look, d.list)).collect::<Vec<_>>());
        assert_eq!(draws, [vec![(2, 1..2), (2, 2..3), (1, 3..7)], vec![(1, 7..8)]]);
    }

    /// What a stand-in has of a material: its maps' averages, and for a surface that needs no light the glow that is tone
    /// mapped to its colour.
    #[test]
    fn a_stand_in_has_the_averages_of_the_maps() {
        let at =
            Instance { color: [0.5; 4], emissive_rough: [2.0, 2.0, 2.0, 0.8], params: [1.0; 4], ..Zeroable::zeroed() };
        let all = (0..MAPS).fold(at, |at, k| averaged(at, k, [0.5, 0.25, 0.125]));
        assert_eq!(all.color, [0.25, 0.125, 0.0625, 0.5]);
        assert_eq!((all.emissive_rough, all.params[0]), ([1.0, 0.5, 0.25, 0.2], 0.125));
        // lit.wgsl's `tone_map`.
        let tone = |x: f32| (x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14);
        for y in [0.0, 0.01, 0.2, 0.5, 0.9, 1.0] {
            let i = glowing(Instance { color: [y, y, y, 1.0], ..at });
            assert!((tone(i.emissive_rough[0]) - y).abs() < 1e-3, "{y}: {:?}", i.emissive_rough);
            assert_eq!(i.color[0], 0.0);
        }
    }

    /// A thing with holes, or one that shows what is behind it, is never in a stand-in, and doesn't keep the picture from
    /// coming to rest. Made solid it goes into one like any other.
    #[test]
    fn a_thing_with_holes_never_comes_to_rest() {
        let mut r = Resting::default();
        let mut world: IdMap<Kept> = [(id(1), ball(1, DVec3::ZERO, 0.5))].into_iter().collect();
        let mut alone = |it: &DrawItem| Fitted { alone: true, ..fit(it) };
        r.follow(&world, &mut alone);
        r.rest(QUIET * 100, &Boxes(None));
        assert!(!r.places[&id(1)].settled && r.queue.is_empty());
        world.insert(id(1), ball(1, DVec3::X, 0.5));
        r.follow(&world, &mut fit);
        assert!(!r.queue.is_empty());
        r.rest(QUIET * 300, &Boxes(None));
        assert!(r.places[&id(1)].settled);
        assert_eq!((r.has_look(0), r.has_row(0)), (true, true));
        r.follow(&IdMap::new(), &mut fit);
        assert_eq!((r.has_look(0), r.has_row(0)), (false, false));
    }

    /// Balls as boxes, for the stand-ins, and what every face shows.
    struct Boxes(Option<[f32; 3]>);

    impl Models for Boxes {
        fn fit(&mut self, it: &DrawItem) -> Fitted {
            fit(it)
        }
        fn triangles(&mut self, _: &MeshKey, _: f64) -> Option<Arc<[Triangle]>> {
            Some(crate::simpler::cube(glam::Vec3::ZERO, glam::Vec3::ONE).into())
        }
        fn average(&self, _: &Image) -> Option<[f32; 3]> {
            self.0
        }
    }

    /// Pictures of a kept world with stand-ins, 10 a second.
    struct Pictures {
        world: IdMap<Kept>,
        resting: Resting,
        card: Card,
        now: Duration,
        /// Made, but not back from their thread.
        coming: VecDeque<(CellId, StandIn)>,
        made: usize,
        shows: Option<[f32; 3]>,
    }

    impl Pictures {
        fn new(world: IdMap<Kept>) -> Pictures {
            let (resting, card) = Default::default();
            Pictures { world, resting, card, now: Duration::ZERO, coming: VecDeque::new(), made: 0, shows: None }
        }

        fn picture(&mut self, cam: Camera, shadow: Option<&ShadowBox>) -> Picked {
            let r = &mut self.resting;
            self.now += Duration::from_millis(100);
            if self.coming.len() > 1 {
                let (cell, model) = self.coming.pop_front().unwrap();
                r.made(cell, model, None);
            }
            r.rest(self.now, &Boxes(self.shows));
            r.follow(&self.world, &mut fit);
            self.card.take(r);
            let p = r.pick(&[cam.volume()], cam.pose.pos, shadow, &|_, _, _| 0, &|_| false, Some(100.0));
            let job = r.next_stand_in(&p.wanted, &mut Boxes(self.shows));
            let there = |i: usize| r.things.node_at(i).is_some_and(|n| n.far.made.is_some());
            assert!(p.far.iter().all(|(i, _)| there(*i)), "a stand-in went after it was picked");
            if let Some(job) = job {
                self.coming.push_back((job.cell, StandIn { holds: job.holds.clone(), ..job.make() }));
                self.made += 1;
            } else if let Some((cell, model)) = self.coming.pop_front() {
                r.made(cell, model, None);
            }
            p
        }

        /// The objects the picture's stand-ins hold.
        fn held(&self, p: &Picked) -> Vec<ObjectId> {
            let made = |i: usize| self.resting.things.node_at(i).unwrap().far.made.as_ref().unwrap();
            p.far.iter().flat_map(|(i, _)| made(*i).model.holds.clone()).collect()
        }

        /// Pictures until nothing is left to make, at most 100 s of them.
        fn settled(&mut self, cam: Camera) -> Picked {
            for _ in 0..1_000 {
                let p = self.picture(cam, None);
                if self.resting.at_rest() && self.coming.is_empty() {
                    return p;
                }
            }
            panic!("the stand-ins are never done");
        }
    }

    /// In every picture, whatever changes: each object in view is drawn once, by itself where it is now or by one
    /// stand-in, which holds it only if it has been as it is for a while. The shadow has all of them, as themselves.
    #[test]
    fn each_thing_is_drawn_once_with_stand_ins_too() {
        let mut rng = Rng(8);
        let place = |rng: &mut Rng| rng.point(40.0) * DVec3::new(1.0, 0.2, 1.0);
        let world = (0..1_000).map(|n| (id(n), ball(n, place(&mut rng), rng.within(0.05, 0.6) as f32))).collect();
        let mut all = Pictures::new(world);
        // Pictures that show something else from time to time.
        for n in 0..5 {
            let pos = at(place(&mut rng));
            all.world.insert(id(2_000 + n), KeptObject { faces: vec![picture_at(pos)], ..Default::default() }.into());
        }
        let mut changed = HashMap::new();
        let (mut held, mut alone) = (0, 0);
        for round in 0..300 {
            // Bursts of changes with quiet between them; one thing changes all the time.
            let changes = if round % 100 < 3 { 2 } else { 0 };
            all.shows = (round / 60 % 2 == 1).then_some([1.0, 0.0, 0.0]);
            let some: Vec<usize> = (0..changes).map(|_| (rng.f() * 1_000.0) as usize).chain([3]).collect();
            for n in some {
                if rng.f() < 0.2 {
                    all.world.remove(&id(n));
                } else {
                    all.world.insert(id(n), ball(n, place(&mut rng), rng.within(0.05, 0.6) as f32));
                }
                changed.insert(id(n), all.now);
            }
            let (a, d) = (f64::from(round / 50) * 1.1, 45.0);
            let cam = looking(DVec3::new(a.sin() * d, 2.0, a.cos() * d), a);
            let anchor = cam.pose.pos;
            let light =
                ShadowBox { anchor, axes: DMat3::IDENTITY.to_cols_array_2d().map(DVec3::from), half: [20.0; 3] };
            let p = all.picture(cam, Some(&light));
            let holds = all.held(&p);
            let mut times: HashMap<ObjectId, u32> = HashMap::new();
            holds.iter().for_each(|id| *times.entry(*id).or_default() += 1);
            for id in &holds {
                assert!(all.world.get(id).is_some(), "round {round}: one that is gone is still drawn");
                let at = changed.get(id).copied().unwrap_or_default();
                assert!(all.now - at >= QUIET, "round {round}: a stand-in holds what just changed");
            }
            // By their sizes, which are all different.
            let by_size = |places: Vec<([f32; 3], f32)>| {
                let mut all: HashMap<u32, Vec<_>> = HashMap::new();
                places.into_iter().for_each(|a| all.entry(a.1.to_bits()).or_default().push(a));
                all
            };
            let seen = by_size(all.card.places(&p, &p.view));
            let shades = by_size(all.card.places(&p, &p.shadow));
            let times_in = |all: &HashMap<u32, Vec<_>>, here: &([f32; 3], f32)| {
                all.get(&here.1.to_bits()).map_or(0, |a| a.iter().filter(|a| close(a, here)).count() as u32)
            };
            for (id, o) in &all.world {
                let Some(it) = &o.item else { continue };
                let d = fit(it);
                let rel = offset_vec(it.pose.pos - anchor);
                let here = (rel.as_vec3().to_array(), d.size[0]);
                let own = times_in(&seen, &here);
                let by_others = times.get(id).copied().unwrap_or_default();
                if cam.volume().touches_sphere(it.pose.pos, d.reach) {
                    assert_eq!(own + by_others, 1, "round {round}: {id:?} by itself {own} times, held {by_others}");
                    held += by_others;
                    alone += own;
                } else {
                    assert!(own + by_others <= 1);
                }
                if (0..3).all(|a| rel[a].abs() <= 20.0 + d.reach) {
                    assert_eq!(times_in(&shades, &here), 1, "round {round}: its shadow");
                }
            }
        }
        eprintln!("{held} times held, {alone} alone, {} stand-ins made", all.made);
        assert!(held > 50_000 && alone > 5_000, "{held} held, {alone} alone");
    }

    /// A far crowd costs at most so many triangles for each 16 m cell it lies in, however many things there are, and none
    /// is drawn on its own. Until its cells are that full, the cost still grows with the crowd, but by less.
    #[test]
    fn a_far_crowd_costs_what_it_covers() {
        let cost = |n: usize| {
            let mut rng = Rng(2);
            let place =
                |rng: &mut Rng| DVec3::new(rng.within(-20.0, 20.0), rng.within(-2.0, 2.0), rng.within(-110.0, -70.0));
            let mut all = Pictures::new((0..n).map(|k| (id(k), ball(k, place(&mut rng), 0.3))).collect());
            let p = all.settled(looking(DVec3::ZERO, 0.0));
            let corner =
                |i: usize| all.resting.things.node_at(i).unwrap().far.made.as_ref().unwrap().model.corners.len();
            (p.list.len(), p.far.len(), p.far.iter().map(|(i, _)| corner(*i) / 3).sum::<usize>())
        };
        let (few, many) = (cost(15_000), cost(45_000));
        eprintln!("1,500: {:?}, 15,000: {few:?}, 45,000: {many:?} listed, stand-ins, triangles", cost(1_500));
        assert_eq!((few.0, many.0), (0, 0), "some are drawn on their own");
        // It lies in 4 x 2 x 3 cells.
        assert!(many.1 <= 24 && many.2 <= many.1 * crate::far::MOST);
        assert!(many.2 < few.2 * 5 / 2, "three times as many things cost {} triangles instead of {}", many.2, few.2);
    }

    /// One that changes over and over is drawn on its own, and has its cell made anew once and not each time.
    #[test]
    fn what_keeps_changing_stays_out_of_the_stand_ins() {
        let mut rng = Rng(6);
        let world = (0..200).map(|k| (id(k), ball(k, rng.point(6.0) + DVec3::new(8.0, 8.0, -72.0), 0.3))).collect();
        let mut all = Pictures::new(world);
        let cam = looking(DVec3::new(8.0, 8.0, 0.0), 0.0);
        assert!(all.settled(cam).list.is_empty());
        let before = all.made;
        for k in 0..100 {
            if k % 5 == 0 {
                all.world.insert(id(0), ball(0, DVec3::new(8.0, 8.0, -72.0), 0.3 + k as f32 * 1e-3));
            }
            let p = all.picture(cam, None);
            if k > 30 {
                assert_eq!((p.list.len(), all.held(&p).len()), (1, 199), "picture {k}");
            }
        }
        // The cell and those around it that are wanted.
        assert!(all.made - before <= 8, "{} made anew", all.made - before);
        assert!(all.settled(cam).list.is_empty(), "it stays alone when it no longer changes");
    }

    /// One that changes every 3 s, so that it would be at rest in between, isn't put into its cell's stand-in each time.
    #[test]
    fn what_changes_now_and_then_is_drawn_on_its_own() {
        let mut rng = Rng(6);
        let world = (0..200).map(|k| (id(k), ball(k, rng.point(6.0) + DVec3::new(8.0, 8.0, -72.0), 0.3))).collect();
        let mut all = Pictures::new(world);
        let cam = looking(DVec3::new(8.0, 8.0, 0.0), 0.0);
        assert!(all.settled(cam).list.is_empty());
        let mut before = 0;
        for k in 0..600 {
            if k % 30 == 0 {
                all.world.insert(id(0), ball(0, DVec3::new(8.0, 8.0, -72.0), 0.3 + k as f32 * 1e-4));
            }
            let p = all.picture(cam, None);
            if k == 100 {
                before = all.made;
            }
            if k >= 100 {
                assert_eq!((p.list.len(), all.held(&p).len()), (1, 199), "picture {k}");
            }
        }
        assert_eq!(all.made, before, "made anew though it stays alone");
        assert!(all.settled(cam).list.is_empty(), "it stays alone when it no longer changes");
    }

    /// One that comes and goes all the time is in the queue for being at rest by its last return alone.
    #[test]
    fn what_comes_and_goes_does_not_fill_the_queue() {
        let mut all = Pictures::new(IdMap::default());
        let cam = looking(DVec3::new(8.0, 8.0, 0.0), 0.0);
        all.world.insert(id(1), ball(1, DVec3::new(8.0, 8.0, -72.0), 0.3));
        for k in 0..400 {
            // Gone in every third picture, so its entries from before come up while it is there.
            if k % 3 != 2 {
                all.world.insert(id(0), ball(0, DVec3::new(8.0, 8.0, -72.0), 0.3));
            } else {
                all.world.remove(&id(0));
            }
            all.picture(cam, None);
            // Those of the last 2 s, 10 pictures a second.
            assert!(all.resting.queue.len() <= 12, "{} in picture {k}", all.resting.queue.len());
        }
        all.settled(cam);
        assert!(all.resting.places.values().all(|p| p.settled));
    }

    /// A picture 4 m wide.
    fn picture_at(pos: Pos) -> FaceItem {
        let face = pe_seams::Face {
            shows: pe_seams::Shows::Picture { file: BlobRef(pe_seams::Hash([5; 32])), both_sides: false },
            size: [4.0, 3.0],
            lift: 0.0,
            by: pe_seams::MemberKey([0; 32]),
        };
        let pose = WorldPose { pos, rot: glam::DQuat::IDENTITY };
        FaceItem { face: Arc::new(face), pose, size: [4.0, 3.0], front: false }
    }

    /// A picture in a far cell that comes later, or shows something else, is in its stand-in soon after, which is then left
    /// as it is.
    #[test]
    fn a_far_picture_that_changes_has_its_stand_in_made_anew() {
        let mut rng = Rng(12);
        let mut world: IdMap<Kept> =
            (0..100).map(|k| (id(k), ball(k, rng.point(6.0) + DVec3::new(8.0, 8.0, -72.0), 0.3))).collect();
        let face = picture_at(at(DVec3::new(8.0, 8.0, -65.0)));
        world.insert(id(500), KeptObject { faces: vec![face], ..Default::default() }.into());
        let mut all = Pictures::new(world);
        let cam = looking(DVec3::new(8.0, 8.0, 0.0), 0.0);
        let red = |all: &Pictures, p: &Picked| {
            let made = |i: usize| all.resting.things.node_at(i).unwrap().far.made.as_ref().unwrap().model.clone();
            p.far.iter().any(|(i, _)| made(*i).reds() > 0)
        };
        let p = all.settled(cam);
        assert!(!p.far.is_empty() && !red(&all, &p));
        for shows in [Some([1.0, 0.0, 0.0]), None, Some([1.0, 0.0, 0.0])] {
            all.shows = shows;
            (0..20).for_each(|_| drop(all.picture(cam, None)));
            let p = all.settled(cam);
            assert!(!p.far.is_empty());
            assert_eq!(red(&all, &p), shows.is_some());
            let made = all.made;
            (0..100).for_each(|_| drop(all.picture(cam, None)));
            assert_eq!(all.made, made, "made again though nothing changed");
        }
    }

    /// Between the two distances a cell stays as it was drawn, whichever side one comes from.
    #[test]
    fn a_cell_does_not_change_back_and_forth() {
        let mut rng = Rng(7);
        let world = (0..100).map(|k| (id(k), ball(k, rng.point(6.0) + DVec3::new(8.0, 8.0, -8.0), 0.3))).collect();
        let mut all = Pictures::new(world);
        let from = |d: f64| looking(DVec3::new(8.0, 8.0, d), 0.0);
        all.settled(from(60.0));
        // From the cell's bounds, which end this far nearer than the cell.
        let mut drawn = |away: f64| !all.picture(from(away + 0.3 * 3f64.sqrt()), None).far.is_empty();
        let edge = 0.25 * 100.0 / TAKES_OVER_PX;
        let middle = edge * 0.92;
        assert!(drawn(edge * 1.1) && drawn(middle) && drawn(middle));
        assert!(!drawn(edge * 0.7) && !drawn(middle) && !drawn(middle));
        assert!(drawn(edge * 1.1));
    }
}
