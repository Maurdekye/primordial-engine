//! Where a newly saved object goes in the home (A1; the user, 2026-12-01: "a random location in your domain, placed so as
//! not to hang off of any ledges, clip into any walls, or be to close to any object. if you are precise, you can choose
//! where").
//!
//! - **Chosen once, then it is data:** the saving machine picks the place and writes it as the object's transform. No
//!   other machine works it out again, so there is nothing to agree on. It is repeatable all the same: the draw is
//!   seeded by the object's bytes and the home's object count.
//! - **The ground is read from the home's own shapes**, never from the shipped courtyard's plan, so it holds however
//!   the player rebuilds the home. At a point, every surface over it is listed from the bottom up. The object can stand
//!   on the lowest one that faces up, is static, and has nothing over it, or a ceiling (a surface facing down) at least
//!   [`HEADROOM`] up, so a player can get to it. A next surface that also faces up means the point is inside something:
//!   a terrace's hollow shell, a box, or under the pond's water, which is no ground itself (it has no body). It is
//!   colliders that are read; an object only drawn is kept clear of, unless it's a mesh.
//! - **A place is refused** when the ground under the footprint isn't one level within [`LEVEL`] (a ledge, a stair, a
//!   plot's edge), when the object would come within [`WALL_GAP`] of static geometry or [`GAP`] of another object, or
//!   when it would stand within [`ARRIVAL_CLEAR`] of where players arrive.
//! - **The search ends:** [`NEAR_TRIES`] draws near the arrival place, then [`RING_TRIES`] on each of [`RINGS`] wider
//!   rings, and then the object is put on top of whatever stands at the centre, or on the floor if that is past
//!   [`HIGHEST`].

use std::rc::Rc;
use std::sync::Arc;

use glam::{DVec2, DVec3};
use pe_seams::{ObjectId, Pos};
use pe_sim::transform::rotate;
use pe_sim::{Component, ComponentId, SimStore, WorldTransform};
use pe_world::components::{
    BlobRef, Collider, Renderer, RigidBody, body_kind, engine_registry, ids, outline, shape_kind,
};
use pe_world::content::Content;
use pe_world::preset::home::{HOME_SIDE, floor_top};

use super::placement::{shape_bounds, shape_extent};

/// How far the ground under a footprint may differ from its centre's, in metres.
pub const LEVEL: f64 = 0.02;
/// The room kept to other objects, in metres.
pub const GAP: f64 = 0.3;
/// The room kept to static geometry (walls, benches), in metres.
pub const WALL_GAP: f64 = 0.1;
/// The room kept around where players arrive, in metres.
pub const ARRIVAL_CLEAR: f64 = 1.5;
/// The least height under a ceiling, in metres: a player's, with a little over. The home's hidden floor, just under the
/// court, has far less.
pub const HEADROOM: f64 = 1.9;
/// The first draws' distance from the arrival place, in metres: the courtyard's rings.
const NEAR: f64 = 16.0;
const NEAR_TRIES: usize = 64;
const RINGS: usize = 8;
const RING_TRIES: usize = 16;
/// How far, and in how many steps, an asked-for place is looked around for one that fits.
const ASKED_REACH: f64 = 5.0;
const ASKED_TRIES: usize = 256;
/// The smallest footprint and height an object is given (one without a shape has none).
const LEAST: f64 = 0.05;
/// The highest an object is put, in metres, up or down: past it, what stands there isn't a real place (a box saved with
/// a huge size), and far enough past it the world can't hold the object.
const HIGHEST: f64 = 10_000.0;
/// Surfaces closer than this in height are one.
const SAME: f64 = 1e-4;

/// A triangle of the home, in metres from its origin.
#[derive(Clone, Copy)]
struct Tri {
    p: [DVec3; 3],
    /// Part of a static body; else drawn only (water).
    solid: bool,
}

/// The home as the search sees it.
pub(crate) struct Scene {
    tris: Vec<Tri>,
    /// Each object's run of `tris` with its bounds, so a place reads only the objects near it.
    runs: Vec<(DVec3, DVec3, std::ops::Range<usize>)>,
    /// Every other object's bounds.
    others: Vec<(DVec3, DVec3)>,
    /// Where players arrive.
    arrival: DVec2,
    /// The bounds of what each item of the content added, if anything.
    bounds: Vec<Option<(DVec3, DVec3)>>,
}

/// The piece's bounds with its root at the origin, at least [`LEAST`] in size.
struct Piece {
    min: DVec3,
    max: DVec3,
}

/// Where `piece`'s top object goes in the home `content`: near `wanted` (x and z) when asked for, else anywhere that
/// fits (module doc). In metres from the home's origin; the height is its own rest height there.
pub fn find(content: &Content, piece: &Content, wanted: Option<[f64; 2]>) -> [f64; 3] {
    let whole = Whole { scene: Rc::new(Scene::of(content)), floor: floor_top(content), objects: content.items.len() };
    find_in(&whole, piece, wanted)
}

/// A home as the search asks for it.
pub(crate) trait Home {
    /// Where players arrive.
    fn arrival(&self) -> DVec2;
    /// The plain floor's top ([`floor_top`]).
    fn floor(&self) -> f64;
    /// How many objects it holds.
    fn objects(&self) -> usize;
    /// At least everything that reaches over the box from `lo` to `hi`, seen from above.
    fn around(&self, lo: DVec2, hi: DVec2) -> Rc<Scene>;
}

/// A home read whole.
struct Whole {
    scene: Rc<Scene>,
    floor: f64,
    objects: usize,
}

impl Home for Whole {
    fn arrival(&self) -> DVec2 {
        self.scene.arrival
    }

    fn floor(&self) -> f64 {
        self.floor
    }

    fn objects(&self) -> usize {
        self.objects
    }

    fn around(&self, _: DVec2, _: DVec2) -> Rc<Scene> {
        self.scene.clone()
    }
}

/// [`find`] in any [`Home`].
pub(crate) fn find_in(home: &impl Home, piece: &Content, wanted: Option<[f64; 2]>) -> [f64; 3] {
    let (min, max) = shape_bounds(piece).unwrap_or((DVec3::ZERO, DVec3::ZERO));
    let mid = (min + max) / 2.0;
    let half = ((max - min) / 2.0).max(DVec3::splat(LEAST / 2.0));
    let piece_box = Piece { min: mid - half, max: mid + half };
    let mut draw = Draw::new(home.objects(), piece);
    // What is near the footprint at `at`, the room it needs included.
    let around = |at: DVec2| {
        let room = DVec2::splat(GAP.max(WALL_GAP));
        let (lo, hi) = (piece_box.min, piece_box.max);
        home.around(at + DVec2::new(lo.x, lo.z) - room, at + DVec2::new(hi.x, hi.z) + room)
    };
    let fits = |at: DVec2| if clear(&piece_box, at, home.arrival()) { around(at).fits(&piece_box, at) } else { None };
    let place = |at: DVec2, y: f64| [at.x, y - min.y, at.y];
    if let Some(w) = wanted {
        let w = DVec2::from_array(w);
        // A sunflower spiral, its nearest point first: the closest place that fits, to about a third of a metre.
        let mut spiral = (0..ASKED_TRIES).map(|k| {
            let r = ASKED_REACH * (k as f64 / ASKED_TRIES as f64).sqrt();
            w + DVec2::from_angle(k as f64 * 2.399_963_229_728_653) * r
        });
        if let Some((at, y)) = spiral.find_map(|at| Some((at, fits(at)?))) {
            return place(at, y);
        }
    }
    for ring in 0..=RINGS {
        let (from, to, tries) = match ring {
            0 => (0.0, NEAR, NEAR_TRIES),
            k => (NEAR * k as f64, NEAR * (k + 1) as f64, RING_TRIES),
        };
        for _ in 0..tries {
            let at = home.arrival() + draw.in_ring(from, to);
            if let Some(y) = fits(at) {
                return place(at, y);
            }
        }
    }
    let at = wanted.map_or(home.arrival() + DVec2::new(0.0, -2.0 * ARRIVAL_CLEAR), DVec2::from_array);
    place(at, around(at).top_at(&piece_box, at).filter(|y| y.abs() < HIGHEST).unwrap_or(home.floor()))
}

/// Whether the piece at `at` leaves players room to arrive.
fn clear(piece: &Piece, at: DVec2, arrival: DVec2) -> bool {
    let (lo, hi) = (at + DVec2::new(piece.min.x, piece.min.z), at + DVec2::new(piece.max.x, piece.max.z));
    arrival.clamp(lo, hi).distance(arrival) >= ARRIVAL_CLEAR
}

/// What each item of `content` takes up in the search, if anything.
pub(crate) fn bounds(content: &Content) -> Vec<Option<(DVec3, DVec3)>> {
    Scene::with(content, 0.0, DVec2::ZERO).bounds
}

/// The seeded draw (splitmix64).
struct Draw(u64);

impl Draw {
    fn new(objects: usize, piece: &Content) -> Draw {
        let h = BlobRef::of(&piece.encode()).hash;
        Draw(u64::from_le_bytes(h[..8].try_into().expect("eight bytes")) ^ objects as u64)
    }

    /// In [0, 1).
    fn unit(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Even over the ring's area.
    fn in_ring(&mut self, from: f64, to: f64) -> DVec2 {
        let r = (from * from + self.unit() * (to * to - from * from)).sqrt();
        DVec2::from_angle(self.unit() * std::f64::consts::TAU) * r
    }
}

impl Scene {
    fn of(content: &Content) -> Scene {
        let mut views = content.tops().filter_map(|t| content.top_view(t));
        let arrival = views.find(|v| v.name == pe_world::preset::ARRIVAL);
        let arrival = arrival.map_or(DVec2::ZERO, |v| DVec2::new(v.pos[0], v.pos[2]));
        Scene::with(content, floor_top(content), arrival)
    }

    /// The shapes of `content` over the plain floor, whose top is at `floor`.
    pub(crate) fn with(content: &Content, floor: f64, arrival: DVec2) -> Scene {
        let mut s = Scene { tris: Vec::new(), runs: Vec::new(), others: Vec::new(), arrival, bounds: Vec::new() };
        // The plain floor every home has, which isn't in its content.
        let side = HOME_SIDE / 2.0;
        push_box(&mut s.tris, |p| DVec3::new(p.x * side, floor - 0.5 + p.y * 0.5, p.z * side));
        s.end_run(0);
        let mut store = SimStore::new(Arc::new(engine_registry()), 0);
        let id = |i: usize| ObjectId::from_u128(i as u128 + 1);
        for (i, it) in content.items.iter().enumerate() {
            let made = store.create(id(i)).is_ok()
                && it.parent.is_none_or(|p| store.set_parent(id(i), Some(id(p as usize)), None).is_ok());
            if !made {
                continue;
            }
            let read = [ComponentId::TRANSFORM, ids::COLLIDER, ids::RENDERER, RigidBody::ID];
            for (c, b) in it.rows.iter().filter(|(c, _)| read.contains(c)) {
                let _ = store.insert_raw(*c, id(i), b);
            }
        }
        // Whether each item stands still: its own body's word, else its parent's; `None` with no body over it.
        let mut fixed: Vec<Option<bool>> = Vec::with_capacity(content.items.len());
        for (i, it) in content.items.iter().enumerate() {
            let body = store.get::<RigidBody>(id(i)).filter(|b| b.active != 0).map(|b| b.kind == body_kind::STATIC);
            fixed.push(body.or_else(|| it.parent.and_then(|p| fixed.get(p as usize).copied().flatten())));
        }
        for (i, fixed) in fixed.iter().enumerate() {
            let Some(t) = store.world_transform(id(i)) else {
                s.bounds.push(None);
                continue;
            };
            let (from, runs, others) = (s.tris.len(), s.runs.len(), s.others.len());
            if let Some(c) = store.get::<Collider>(id(i)).filter(|c| c.active != 0) {
                s.add(content, c, &t, *fixed);
            } else if let Some(o) = outline(store.get::<Renderer>(id(i)), None).filter(|o| o.0 != shape_kind::MESH) {
                // Drawn alone, so nothing stands on it, but nothing goes into it either. A mesh is left out: its bounds
                // may hold a whole room, and what's solid of it is a collider's.
                s.keep_clear(o, &t);
            }
            s.end_run(from);
            let run = s.runs.get(runs).map(|r| (r.0, r.1));
            let bounds = run.or_else(|| s.others.get(others).copied());
            s.bounds.push(bounds);
        }
        s
    }

    /// Ends the run of triangles one object added, from `from` on.
    fn end_run(&mut self, from: usize) {
        let points = || self.tris[from..].iter().flat_map(|t| t.p);
        if let (Some(lo), Some(hi)) = (points().reduce(DVec3::min), points().reduce(DVec3::max)) {
            self.runs.push((lo, hi, from..self.tris.len()));
        }
    }

    /// The bounds of a shape no kept object may come near, of which nothing more is known.
    fn keep_clear(&mut self, shape: (u32, [f32; 3]), t: &WorldTransform) {
        let (c, e) = (DVec3::from_array((t.pos - Pos::ORIGIN).0), shape_extent(shape, t));
        if (c - e).is_finite() && (c + e).is_finite() {
            self.others.push((c - e, c + e));
        }
    }

    fn add(&mut self, content: &Content, shape: &Collider, t: &WorldTransform, fixed: Option<bool>) {
        let at = (t.pos - Pos::ORIGIN).0;
        if !(at.iter().all(|v| v.is_finite()) && t.scale.iter().chain(&t.rot).all(|v| v.is_finite())) {
            return;
        }
        // A mirrored object's triangles wind the other way: turned back, so each still says which way it faces.
        let turned = t.scale.iter().filter(|s| **s < 0.0).count() % 2 == 1;
        let from = self.tris.len();
        let place = |p: DVec3| {
            let scaled = p * DVec3::from_array(t.scale.map(f64::from));
            DVec3::from_array(rotate(t.rot, scaled.to_array())) + DVec3::from_array(at)
        };
        match shape.kind {
            shape_kind::MESH if fixed != Some(false) => {
                let Some(mesh) = content.blobs.get(&shape.mesh.hash).and_then(|b| triangles(b)) else { return };
                self.tris.extend(mesh.map(|p| Tri { p: p.map(place), solid: fixed == Some(true) }));
            }
            shape_kind::BOX if fixed == Some(true) => {
                let half = DVec3::from_array(shape.size.map(f64::from));
                if !half.is_finite() {
                    return;
                }
                push_box(&mut self.tris, |p| place(p * half));
            }
            _ => self.keep_clear((shape.kind, shape.size), t),
        }
        if turned {
            self.tris[from..].iter_mut().for_each(|t| t.p.swap(1, 2));
        }
    }

    /// The triangles of the objects whose bounds reach over the box from `lo` to `hi`, seen from above.
    fn near(&self, lo: DVec3, hi: DVec3) -> impl Iterator<Item = &Tri> {
        (self.runs.iter())
            .filter(move |(a, b, _)| a.x <= hi.x && b.x >= lo.x && a.z <= hi.z && b.z >= lo.z)
            .flat_map(|(_, _, run)| &self.tris[run.clone()])
    }

    /// The ground's height when the piece fits with its root at `at` (module doc).
    fn fits(&self, piece: &Piece, at: DVec2) -> Option<f64> {
        let (lo, hi) = (piece.min + DVec3::new(at.x, 0.0, at.y), piece.max + DVec3::new(at.x, 0.0, at.y));
        // Only what is over or beside the footprint matters from here on.
        let room = DVec3::new(WALL_GAP, 0.0, WALL_GAP);
        let (rlo, rhi) = (lo - room, hi + room);
        let here: Vec<&Tri> = (self.near(rlo, rhi))
            .filter(|t| {
                let (a, b) = (t.p[0].min(t.p[1]).min(t.p[2]), t.p[0].max(t.p[1]).max(t.p[2]));
                a.x <= rhi.x && b.x >= rlo.x && a.z <= rhi.z && b.z >= rlo.z
            })
            .collect();
        let tall = piece.max.y - piece.min.y;
        let ground = |x: f64, z: f64| standable(&here, x, z, (tall + LEVEL).max(HEADROOM));
        let (mx, mz) = ((lo.x + hi.x) / 2.0, (lo.z + hi.z) / 2.0);
        let y = ground(mx, mz).filter(|y| y.abs() < HIGHEST)?;
        for x in [lo.x, mx, hi.x] {
            for z in [lo.z, mz, hi.z] {
                if (ground(x, z)? - y).abs() > LEVEL {
                    return None;
                }
            }
        }
        // From just over the ground, so the ground itself doesn't count.
        let (blo, bhi) = (DVec3::new(rlo.x, y + 1.5 * LEVEL, rlo.z), DVec3::new(rhi.x, y + tall + LEVEL, rhi.z));
        if here.iter().any(|t| t.solid && touches(t, blo, bhi)) {
            return None;
        }
        let gap = DVec3::splat(GAP);
        let (olo, ohi) = (DVec3::new(lo.x, y, lo.z) - gap, DVec3::new(hi.x, y + tall, hi.z) + gap);
        let near = |(a, b): &(DVec3, DVec3)| a.cmple(ohi).all() && b.cmpge(olo).all();
        (!self.others.iter().any(near)).then_some(y)
    }

    /// The top of whatever stands under or in the piece's footprint at `at`, solid ground included.
    fn top_at(&self, piece: &Piece, at: DVec2) -> Option<f64> {
        let (lo, hi) = (piece.min + DVec3::new(at.x, 0.0, at.y), piece.max + DVec3::new(at.x, 0.0, at.y));
        let over = |a: DVec3, b: DVec3| a.x <= hi.x && b.x >= lo.x && a.z <= hi.z && b.z >= lo.z;
        let solid = self.near(lo, hi).filter(|t| t.solid).filter_map(|t| {
            let (a, b) = (t.p[0].min(t.p[1]).min(t.p[2]), t.p[0].max(t.p[1]).max(t.p[2]));
            over(a, b).then_some(b.y)
        });
        let others = self.others.iter().filter(|(a, b)| over(*a, *b)).map(|(_, b)| b.y);
        solid.chain(others).reduce(f64::max)
    }
}

/// The lowest height at (`x`, `z`) with `room` over it that an object can stand at, among `tris` (module doc).
fn standable(tris: &[&Tri], x: f64, z: f64, room: f64) -> Option<f64> {
    let mut hits: Vec<(f64, bool, bool)> = tris.iter().filter_map(|t| cross(t, x, z)).collect();
    // The same whatever order the objects come in.
    hits.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    // A point on an edge two triangles share is crossed twice.
    hits.dedup_by(|b, a| {
        let same = b.0 - a.0 < SAME && b.1 == a.1;
        a.2 |= same && b.2;
        same
    });
    hits.iter().enumerate().find_map(|(i, &(y, up, solid))| {
        // At one height, a surface facing up and one facing down are a thing standing on the ground: both count.
        let level = |h: &&(f64, bool, bool)| (h.0 - y).abs() < SAME && h.1 != up;
        let open =
            !hits.iter().any(|h| level(&h)) && hits.get(i + 1).is_none_or(|&(n, n_up, _)| !n_up && n - y >= room);
        (up && solid && open).then_some(y)
    })
}

/// Where the vertical line at (`x`, `z`) crosses `t`: the height, whether the surface faces up, whether it is solid.
fn cross(t: &Tri, x: f64, z: f64) -> Option<(f64, bool, bool)> {
    let [a, b, c] = t.p;
    let edge = |p: DVec3, q: DVec3| (q.x - p.x) * (z - p.z) - (q.z - p.z) * (x - p.x);
    let (ab, bc, ca) = (edge(a, b), edge(b, c), edge(c, a));
    let area = ab + bc + ca;
    // Upright, or as good as: a wall is met by `touches`, not from above.
    if area.abs() < 1e-12 || [ab, bc, ca].iter().any(|e| e * area < 0.0) {
        return None;
    }
    let y = (a.y * bc + b.y * ca + c.y * ab) / area;
    Some((y, area < 0.0, t.solid))
}

/// Whether `t` meets the box from `lo` to `hi`: no axis separates them (the box's three, the triangle's normal, and the
/// nine products of their edges).
fn touches(t: &Tri, lo: DVec3, hi: DVec3) -> bool {
    let (mid, half) = ((lo + hi) / 2.0, (hi - lo) / 2.0);
    let p = t.p.map(|v| v - mid);
    let edges = [p[1] - p[0], p[2] - p[1], p[0] - p[2]];
    let axes = [DVec3::X, DVec3::Y, DVec3::Z];
    let apart = |axis: DVec3| {
        let d = p.map(|v| v.dot(axis));
        let r = half.dot(axis.abs());
        d[0].min(d[1]).min(d[2]) > r || d[0].max(d[1]).max(d[2]) < -r
    };
    let products = axes.iter().flat_map(|a| edges.iter().map(move |e| a.cross(*e)));
    !axes.iter().copied().chain([edges[0].cross(edges[1])]).chain(products).any(apart)
}

/// A box's twelve triangles, facing out, its corners (each coordinate -1 or 1) placed by `at`.
fn push_box(out: &mut Vec<Tri>, at: impl Fn(DVec3) -> DVec3) {
    for (n, u) in [(DVec3::X, DVec3::Y), (DVec3::Y, DVec3::Z), (DVec3::Z, DVec3::X)] {
        for side in [1.0, -1.0] {
            let (n, v) = (n * side, (n * side).cross(u));
            let [a, b, c, d] = [-u - v, u - v, u + v, v - u].map(|c| at(n + c));
            out.push(Tri { p: [a, b, c], solid: true });
            out.push(Tri { p: [a, c, d], solid: true });
        }
    }
}

/// A mesh v1 blob's triangles (world-model.md 3.2), or `None` when it isn't one or a corner isn't a finite number.
fn triangles(blob: &[u8]) -> Option<impl Iterator<Item = [DVec3; 3]>> {
    let word = |at: usize| Some(u32::from_le_bytes(blob.get(at..at + 4)?.try_into().ok()?));
    if blob.get(..4)? != b"PEM1" {
        return None;
    }
    let points = 12usize.checked_mul(word(4)? as usize)?;
    let vertices = blob.get(8..8usize.checked_add(points)?)?;
    let rest = 8 + points;
    let faces = blob.get(rest + 4..(rest + 4).checked_add(12usize.checked_mul(word(rest)? as usize)?)?)?;
    let vertex = |i: u32| {
        let b = vertices.get(12 * i as usize..12 * i as usize + 12)?;
        let v = DVec3::from_array([0, 4, 8].map(|k| f64::from(f32::from_le_bytes(b[k..k + 4].try_into().unwrap()))));
        v.is_finite().then_some(v)
    };
    let faces: Option<Vec<[DVec3; 3]>> = (faces.as_chunks::<12>().0.iter())
        .map(|f| {
            let i = [0, 4, 8].map(|k| u32::from_le_bytes(f[k..k + 4].try_into().unwrap()));
            Some([vertex(i[0])?, vertex(i[1])?, vertex(i[2])?])
        })
        .collect();
    faces.map(Vec::into_iter)
}

/// The ground at (`x`, `z`) in the home `content`, read as the search reads it.
#[cfg(test)]
pub fn ground_at(content: &Content, x: f64, z: f64) -> Option<f64> {
    let scene = Scene::of(content);
    standable(&scene.tris.iter().collect::<Vec<_>>(), x, z, HEADROOM)
}

#[cfg(test)]
mod tests;
