//! The collider, computed once at import and shipped as the world's blobs (world-model.md 3.2; ruling D2,
//! @coordinator-opus). Only the bytes travel, so nothing here needs to be the same on every machine:
//! each machine builds the hull or mesh from the blob with the fork's own builder.
//!
//! - **Decomposed** (the default): parry3d's V-HACD splits the mesh into at most [`MAX_HULLS`] convex parts.
//! - **Single hull:** the convex hull of every vertex.
//! - **Exact mesh** (static objects only, a `Shape` of kind mesh): the triangles as they are, in a `PEM1` blob.
//!
//! Every hull is reduced to at most [`MAX_HULL_POINTS`] points (a `PEH1` blob's limit) by keeping its extreme points
//! first and then, one at a time, the point farthest outside the hull of those kept, so the reduced hull lies inside
//! the true one and misses as little of it as a greedy choice can. The engine's physics then builds it, and what is
//! written is that built hull's own vertices ([`pe_physics::hull_vertices`]). So a part no machine could build is found
//! here, not in the world, where one such part would leave the whole object without a body; and no machine has to
//! simplify a round hull again each time it builds the body.

use std::fmt;

use parry3d::math::Vector;
use parry3d::transformation::try_convex_hull;
use parry3d::transformation::vhacd::{VHACD, VHACDParameters};

use crate::units::{Baked, Bounds};

/// Most hulls a decomposition keeps (ruling D2).
pub const MAX_HULLS: usize = 16;
/// Most points a hull v1 blob holds (world-model.md 3.2; pe-physics `MAX_HULL_BLOB_POINTS`).
pub const MAX_HULL_POINTS: usize = 64;
/// The fewest points a hull blob is written with: 8 + 12 x 22 = 272 B, over the inline class's 256 B.
pub const MIN_HULL_BLOB_POINTS: usize = 22;
/// The largest blob an import writes: pe-api's limit on a change's carried bytes (api.md, "Meshes and hulls travel
/// inside the entry too": 768 KiB), under pe-world's 960 KiB `MAX_CARRIED_BLOB`.
pub const MAX_BLOB_BYTES: usize = 768 * 1024;
/// A hull thinner than this on any axis is refused: Box3D can't build a flat hull (pe-physics `BadHull`).
pub const MIN_HULL_THICKNESS_M: f32 = 1.0e-3;
/// The largest hull coordinate (pe-physics `limits::MAX_SIZE`).
pub const MAX_COORD_M: f32 = 1.0e4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColliderKind {
    Decomposed,
    SingleHull,
    /// The triangles themselves: a static object's.
    ExactMesh,
}

/// One part of a collider: a blob for one `Shape` row and that shape's `size` (half extents of its bounding box
/// about the object's origin, world-model.md 8.1).
#[derive(Clone, Debug, PartialEq)]
pub struct ShapeBlob {
    pub bytes: Vec<u8>,
    pub half_extents: [f32; 3],
    /// The points or vertices it holds, for the import card.
    pub points: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Collider {
    pub kind: ColliderKind,
    /// `PEH1` blobs for the hull kinds (one per part), one `PEM1` blob for the exact mesh.
    pub shapes: Vec<ShapeBlob>,
    /// Parts of a decomposition left out, too thin to be solid.
    pub dropped: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColliderError {
    /// The mesh (or a part of it) is flat or too thin to be a hull; exact mesh on a static object still works.
    Flat,
    /// A coordinate past [`MAX_COORD_M`] after baking.
    TooLarge,
    /// The exact mesh's blob would pass [`MAX_BLOB_BYTES`].
    MeshTooBig { bytes: usize },
    /// V-HACD found nothing it could hull (an open sheet or a mesh with no inside).
    NoParts,
    /// parry3d panicked on the mesh. An odd file must not take the game down with it ([`compute`]).
    Failed,
}

impl fmt::Display for ColliderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ColliderError::Flat => write!(f, "it's too flat for a convex collider (exact mesh works when static)"),
            ColliderError::TooLarge => write!(f, "it's over 10 km across"),
            ColliderError::MeshTooBig { bytes } => {
                write!(
                    f,
                    "its exact mesh is {} KiB; the most a change carries is {} KiB",
                    bytes / 1024,
                    MAX_BLOB_BYTES / 1024
                )
            }
            ColliderError::NoParts => write!(f, "the decomposition found no solid parts (try single hull)"),
            ColliderError::Failed => write!(f, "its collider couldn't be worked out (try another collider kind)"),
        }
    }
}

impl std::error::Error for ColliderError {}

/// Computes the collider of a baked mesh. A panic inside parry3d, on a mesh it can't handle, is an error here: the
/// file is a stranger's, and the engine's builds unwind.
pub fn compute(mesh: &Baked, kind: ColliderKind) -> Result<Collider, ColliderError> {
    std::panic::catch_unwind(|| compute_unguarded(mesh, kind)).unwrap_or(Err(ColliderError::Failed))
}

fn compute_unguarded(mesh: &Baked, kind: ColliderKind) -> Result<Collider, ColliderError> {
    if mesh.vertices.iter().flatten().any(|c| !c.is_finite() || c.abs() > MAX_COORD_M) {
        return Err(ColliderError::TooLarge);
    }
    let mut dropped = 0;
    let shapes = match kind {
        ColliderKind::SingleHull => vec![hull_blob(&mesh.vertices)?],
        ColliderKind::ExactMesh => vec![mesh_blob(&mesh.vertices, &mesh.triangles)?],
        ColliderKind::Decomposed => {
            let points: Vec<Vector> = mesh.vertices.iter().map(|p| Vector::new(p[0], p[1], p[2])).collect();
            let params = VHACDParameters { max_convex_hulls: MAX_HULLS as u32, ..VHACDParameters::default() };
            let parts = VHACD::decompose(&params, &points, &mesh.triangles, false).compute_convex_hulls(4);
            let mut parts: Vec<Vec<[f32; 3]>> = parts
                .into_iter()
                .map(|(pts, _)| pts.into_iter().map(|v| [v.x, v.y, v.z]).collect::<Vec<_>>())
                .collect();
            let found = parts.len();
            // V-HACD's own cap merges down to it; keep the largest parts if it ever returns more.
            if parts.len() > MAX_HULLS {
                parts.sort_by(|a, b| volume_of_box(b).total_cmp(&volume_of_box(a)));
                parts.truncate(MAX_HULLS);
            }
            let shapes: Vec<ShapeBlob> = parts.iter().filter_map(|p| hull_blob(p).ok()).collect();
            if shapes.is_empty() {
                return Err(ColliderError::NoParts);
            }
            dropped = found - shapes.len();
            shapes
        }
    };
    Ok(Collider { kind, shapes, dropped })
}

fn volume_of_box(points: &[[f32; 3]]) -> f32 {
    Bounds::of(points).map_or(0.0, |b| b.size().iter().product())
}

fn half_extents(points: &[[f32; 3]]) -> [f32; 3] {
    let mut h = [0f32; 3];
    for p in points {
        for (a, v) in p.iter().enumerate() {
            h[a] = h[a].max(v.abs());
        }
    }
    h
}

/// The convex hull of `points`, reduced to at most [`MAX_HULL_POINTS`] and built, as a `PEH1` blob of its vertices.
pub fn hull_blob(points: &[[f32; 3]]) -> Result<ShapeBlob, ColliderError> {
    let mut kept = reduced_hull(points)?;
    let built = pe_physics::hull_vertices(&kept).map_err(|_| ColliderError::Flat)?;
    // Its own vertices build too; should rounding ever say otherwise, the points that did build are written.
    if pe_physics::check_hull(&built).is_ok() {
        kept = built;
    }
    // A blob of 256 B or less is of the inline class (world-model.md 3.4), which pe-api holds a change to 8 KiB of
    // (its "bytes of names"), so many small hulls would crowd out the names. Repeating points (the hull is the same; the fork's
    // builder welds duplicates) makes every hull blob at least MIN_HULL_BLOB_POINTS points, over 256 B: carried.
    let written: Vec<[f32; 3]> = kept.iter().cycle().take(kept.len().max(MIN_HULL_BLOB_POINTS)).copied().collect();
    let mut bytes = Vec::with_capacity(8 + 12 * written.len());
    bytes.extend_from_slice(b"PEH1");
    bytes.extend_from_slice(&(written.len() as u32).to_le_bytes());
    for p in &written {
        for c in p {
            bytes.extend_from_slice(&c.to_le_bytes());
        }
    }
    Ok(ShapeBlob { half_extents: half_extents(&kept), points: kept.len(), bytes })
}

/// The triangles as a `PEM1` blob (world-model.md 3.2), vertices no triangle names left out.
pub fn mesh_blob(vertices: &[[f32; 3]], triangles: &[[u32; 3]]) -> Result<ShapeBlob, ColliderError> {
    let mut remap = vec![u32::MAX; vertices.len()];
    let mut used: Vec<[f32; 3]> = Vec::new();
    let tris: Vec<[u32; 3]> = triangles
        .iter()
        .map(|t| {
            t.map(|i| {
                let r = &mut remap[i as usize];
                if *r == u32::MAX {
                    *r = used.len() as u32;
                    used.push(vertices[i as usize]);
                }
                *r
            })
        })
        .collect();
    let len = 4 + 4 + 12 * used.len() + 4 + 12 * tris.len();
    if len > MAX_BLOB_BYTES {
        return Err(ColliderError::MeshTooBig { bytes: len });
    }
    let mut bytes = Vec::with_capacity(len);
    bytes.extend_from_slice(b"PEM1");
    bytes.extend_from_slice(&(used.len() as u32).to_le_bytes());
    for c in used.iter().flatten() {
        bytes.extend_from_slice(&c.to_le_bytes());
    }
    bytes.extend_from_slice(&(tris.len() as u32).to_le_bytes());
    for i in tris.iter().flatten() {
        bytes.extend_from_slice(&i.to_le_bytes());
    }
    Ok(ShapeBlob { half_extents: half_extents(&used), points: used.len(), bytes })
}

/// The hull's own vertices, at most [`MAX_HULL_POINTS`] of them (see the module's notes).
fn reduced_hull(points: &[[f32; 3]]) -> Result<Vec<[f32; 3]>, ColliderError> {
    let b = Bounds::of(points).ok_or(ColliderError::Flat)?;
    if b.size().iter().any(|&s| s < MIN_HULL_THICKNESS_M) {
        return Err(ColliderError::Flat);
    }
    let vs: Vec<Vector> = points.iter().map(|p| Vector::new(p[0], p[1], p[2])).collect();
    let (hull, _) = try_convex_hull(&vs).map_err(|_| ColliderError::Flat)?;
    if hull.len() < 4 {
        return Err(ColliderError::Flat);
    }
    if hull.len() <= MAX_HULL_POINTS {
        return Ok(hull.iter().map(|v| [v.x, v.y, v.z]).collect());
    }
    // Seed with the extreme points along the axes and the four body diagonals: up to 14, de-duplicated.
    let dirs: [[f32; 3]; 7] = [
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [1.0, 1.0, 1.0],
        [1.0, 1.0, -1.0],
        [1.0, -1.0, 1.0],
        [-1.0, 1.0, 1.0],
    ];
    let mut kept: Vec<usize> = Vec::new();
    for d in dirs {
        let d = Vector::new(d[0], d[1], d[2]);
        for sign in [1.0f32, -1.0] {
            let best = (0..hull.len()).max_by(|&i, &j| (hull[i].dot(d) * sign).total_cmp(&(hull[j].dot(d) * sign)));
            if let Some(i) = best
                && !kept.contains(&i)
            {
                kept.push(i);
            }
        }
    }
    while kept.len() < MAX_HULL_POINTS {
        let sub: Vec<Vector> = kept.iter().map(|&i| hull[i]).collect();
        let Ok((sv, st)) = try_convex_hull(&sub) else { break };
        // The point farthest outside the kept hull: the largest distance past any of its face planes.
        let planes: Vec<(Vector, f32)> = st
            .iter()
            .filter_map(|t| {
                let (a, b, c) = (sv[t[0] as usize], sv[t[1] as usize], sv[t[2] as usize]);
                let n = (b - a).cross(c - a);
                let l = n.length();
                (l > 0.0).then(|| (n / l, (n / l).dot(a)))
            })
            .collect();
        let outside = |v: Vector| planes.iter().map(|(n, d)| n.dot(v) - d).fold(f32::MIN, f32::max);
        let far = (0..hull.len())
            .filter(|i| !kept.contains(i))
            .max_by(|&i, &j| outside(hull[i]).total_cmp(&outside(hull[j])));
        match far {
            Some(i) if outside(hull[i]) > 0.0 => kept.push(i),
            _ => break,
        }
    }
    Ok(kept.into_iter().map(|i| [hull[i].x, hull[i].y, hull[i].z]).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::obj::{ObjLimits, parse};
    use crate::units::{Unit, bake};

    fn baked(obj: &str) -> Baked {
        bake(&parse(obj.as_bytes(), &ObjLimits::default()).unwrap(), Unit::Metre).unwrap()
    }

    /// A UV sphere of `n` rings and `2n` segments, radius 0.5: many more hull points than a blob holds.
    fn sphere(n: usize) -> String {
        let mut s = String::from("v 0 0.5 0\nv 0 -0.5 0\n");
        for r in 1..n {
            let t = std::f32::consts::PI * r as f32 / n as f32;
            for k in 0..2 * n {
                let p = std::f32::consts::PI * k as f32 / n as f32;
                s += &format!("v {} {} {}\n", 0.5 * t.sin() * p.cos(), 0.5 * t.cos(), 0.5 * t.sin() * p.sin());
            }
        }
        let ring = |r: usize, k: usize| 3 + (r - 1) * 2 * n + k % (2 * n);
        for k in 0..2 * n {
            s += &format!("f 1 {} {}\n", ring(1, k + 1), ring(1, k));
            s += &format!("f 2 {} {}\n", ring(n - 1, k), ring(n - 1, k + 1));
            for r in 1..n - 1 {
                s += &format!("f {} {} {} {}\n", ring(r, k), ring(r, k + 1), ring(r + 1, k + 1), ring(r + 1, k));
            }
        }
        s
    }

    /// An L of two unit boxes: concave, so a decomposition should find two parts.
    const L: &str = "v 0 0 0\nv 2 0 0\nv 2 1 0\nv 1 1 0\nv 1 2 0\nv 0 2 0\nv 0 0 1\nv 2 0 1\nv 2 1 1\nv 1 1 1\nv 1 2 1\nv 0 2 1\n\
f 1 6 5 4\nf 1 4 3 2\nf 7 8 9 10\nf 7 10 11 12\nf 1 2 8 7\nf 2 3 9 8\nf 3 4 10 9\nf 4 5 11 10\nf 5 6 12 11\nf 6 1 7 12\n";

    fn hull_points(b: &[u8]) -> Vec<[f32; 3]> {
        pe_physics::hull_points_from_blob(b).expect("a valid PEH1 blob")
    }

    #[test]
    fn a_dense_sphere_reduces_to_a_blob_sized_hull_that_still_fills_its_bounds() {
        let c = compute(&baked(&sphere(24)), ColliderKind::SingleHull).unwrap();
        assert_eq!(c.shapes.len(), 1);
        let pts = hull_points(&c.shapes[0].bytes);
        assert!((MIN_HULL_BLOB_POINTS..=44).contains(&pts.len()), "simplified once, here: {} points", pts.len());
        let b = Bounds::of(&pts).unwrap();
        for a in 0..3 {
            assert!(b.size()[a] > 0.9, "axis {a}: {:?}", b.size());
        }
    }

    #[test]
    fn a_small_hull_keeps_its_own_vertices() {
        let c = compute(&baked(L), ColliderKind::SingleHull).unwrap();
        assert_eq!(c.shapes[0].points, 10, "the L's hull drops its two inner corners");
        assert_eq!(c.shapes[0].half_extents, [1.0, 2.0, 0.5]);
    }

    #[test]
    fn the_l_decomposes_into_parts_within_the_cap() {
        let c = compute(&baked(L), ColliderKind::Decomposed).unwrap();
        assert!((2..=MAX_HULLS).contains(&c.shapes.len()), "{} parts", c.shapes.len());
        for s in &c.shapes {
            assert!(hull_points(&s.bytes).len() <= MAX_HULL_POINTS);
            assert!(s.bytes.len() > 256, "carried, not inline-class: {} B", s.bytes.len());
        }
    }

    #[test]
    fn flat_and_huge_meshes_are_refused_and_flat_ones_still_go_as_exact_meshes() {
        let flat = baked("v 0 0 0\nv 1 0 0\nv 1 0 1\nv 0 0 1\nf 1 2 3 4\n");
        assert_eq!(compute(&flat, ColliderKind::SingleHull), Err(ColliderError::Flat));
        let c = compute(&flat, ColliderKind::ExactMesh).unwrap();
        let m = pe_physics::Mesh::from_blob(&c.shapes[0].bytes).expect("a valid PEM1 blob");
        assert_eq!(m.blob_triangle_count(), 2);
        let huge = baked("v 0 0 0\nv 20001 0 0\nv 0 1 0\nv 0 0 1\nf 1 2 3\nf 1 3 4\n");
        assert_eq!(compute(&huge, ColliderKind::SingleHull), Err(ColliderError::TooLarge));
    }

    #[test]
    fn an_exact_mesh_past_the_carried_cap_is_refused() {
        let m = baked(&sphere(160));
        assert!(matches!(compute(&m, ColliderKind::ExactMesh), Err(ColliderError::MeshTooBig { .. })));
    }

    #[test]
    fn every_hull_builds_in_pe_physics() {
        use pe_physics::{BodyDesc, BodyKind, Geometry, ObjectId, PhysicsConfig, PhysicsWorld, ShapeDesc};
        let mut pw = PhysicsWorld::new(PhysicsConfig::default()).unwrap();
        let cases = [(sphere(24), ColliderKind::SingleHull), (L.to_string(), ColliderKind::Decomposed)];
        for (n, (obj, kind)) in (1u128..).zip(cases) {
            let c = compute(&baked(&obj), kind).unwrap();
            let shapes =
                c.shapes.iter().map(|s| ShapeDesc::new(Geometry::Hull { points: hull_points(&s.bytes) })).collect();
            let body = BodyDesc { shapes, ..BodyDesc::new(BodyKind::Dynamic, [0.0, 3.0 * n as f64, 0.0]) };
            pw.add_body(ObjectId::from_u128((1 << 32) | n), &body).unwrap();
        }
    }

    /// Rough meshes (scattered points, slabs flat and diagonal, repeated points, sheets, far away) give a collider or a
    /// refusal, never a panic, and every hull that comes back builds in the engine's physics.
    #[test]
    fn rough_meshes_give_a_buildable_collider_or_a_refusal() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 40) as f32 / (1u64 << 24) as f32
        };
        let (mut built, mut dropped, mut failed) = (0, 0, 0);
        let half = std::f32::consts::FRAC_1_SQRT_2;
        for case in 0..60 {
            let n = 4 + (next() * 40.0) as usize;
            let squash = [1.0, [1.0, 1e-3, 1e-6, 0.0][case % 4], 1.0];
            let far = [0.0, 0.0, 500.0][case % 3];
            let mut v: Vec<[f32; 3]> = (0..n).map(|_| squash.map(|s| next() * s)).collect();
            // Every other four stand diagonally: a slab then has some thickness along each axis.
            for p in &mut v {
                if case / 4 % 2 == 1 {
                    let [x, y, z] = *p;
                    let (x, y) = ((x - y) * half, (x + y) * half);
                    *p = [x, (y - z) * half, (y + z) * half];
                }
                *p = p.map(|c| c + far);
            }
            if case % 5 == 0 {
                let first = v[0];
                v[1..n / 2].fill(first);
            }
            let t: Vec<[u32; 3]> = (0..2 * n).map(|_| [0; 3].map(|_| (next() * n as f32) as u32)).collect();
            let bounds = Bounds::of(&v).unwrap();
            let mesh = Baked { vertices: v, triangles: t, bounds, offset: [0.0; 3] };
            for kind in [ColliderKind::Decomposed, ColliderKind::SingleHull, ColliderKind::ExactMesh] {
                match compute(&mesh, kind) {
                    Ok(c) if kind != ColliderKind::ExactMesh => {
                        dropped += c.dropped;
                        for s in &c.shapes {
                            let points = hull_points(&s.bytes);
                            assert!(points.len() <= MAX_HULL_POINTS && points.iter().flatten().all(|c| c.is_finite()));
                            assert_eq!(pe_physics::check_hull(&points), Ok(()), "case {case}, {kind:?}");
                            built += 1;
                        }
                    }
                    Err(ColliderError::Failed) => failed += 1,
                    _ => {}
                }
            }
        }
        eprintln!("{built} hulls built, {dropped} parts dropped, {failed} parry3d panics caught");
        assert!(built > 20, "{built} hulls built");
    }
}
