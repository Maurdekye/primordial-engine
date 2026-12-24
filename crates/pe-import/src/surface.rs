//! An imported model's real surface: one display mesh (pe-mesh, `PED1`) per material, beside the simplified collider.
//!
//! - **One mesh per material,** never merged, because a renderer has one material. Triangles before the first `usemtl`
//!   form a material with no name. One whose mesh would pass 16 MiB comes in several pieces.
//! - **Normals:** the file's own. Where it has none, triangles in a smoothing group (`s 1`) get the average of their
//!   neighbours' in that group, and the rest are flat, as the format says.
//! - **Texture coordinates** are turned to run down from the picture's top. A mesh with any gets tangents too, by the
//!   MikkTSpace method, which is what tools bake normal maps for.
//!   Not where very many triangles meet in one point ([`MAX_AROUND`]): there each gets some direction along it.
//! - **Each mesh is centred on its own middle** ([`Surface::offset`]), so a renderer's size, which is measured from the
//!   object's origin, fits it closely.
//! - **Never a refusal for a detail:** a normal or coordinate the file gets wrong counts as missing.
//!
//! Only the bytes travel, so this arithmetic needn't match across machines.

use std::collections::HashMap;

use pe_mesh::{DisplayMesh, MAX_BYTES, MeshError};

use crate::obj::{NONE, ObjMesh};
use crate::units::{Baked, Bounds};

/// The most triangles a surface may have [I]: about 60 MB of meshes when well joined, and about 300 MB of working memory.
pub const MAX_TRIANGLES: usize = 2_000_000;

/// The most corners at one point for which tangents are worked out [I]. The method calls itself once for each, and from
/// about 10,000 on the stack overflows, which ends the game.
const MAX_AROUND: u64 = 1_024;
/// The most work for a whole model: the squares of the corners at each point, summed, since its time grows so. About 2 s
/// [I]; an ordinary model of [`MAX_TRIANGLES`] needs a third of it.
const MAX_WORK: u64 = 100_000_000;

/// The part of a model with one material, ready to draw.
#[derive(Clone, Debug, PartialEq)]
pub struct Surface {
    /// The file's name for its material; empty if it gave none.
    pub material: String,
    /// Where its middle is in the baked model, in metres: its object's place under the model's.
    pub offset: [f32; 3],
    pub mesh: DisplayMesh,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceError {
    TooManyTriangles(usize),
    /// Every triangle is a line or a point.
    NoArea,
    Mesh(MeshError),
    /// The tangent library couldn't handle it.
    Failed,
}

impl std::fmt::Display for SurfaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SurfaceError::TooManyTriangles(n) => {
                write!(f, "it has {n} triangles; the most that can be drawn is {MAX_TRIANGLES}")
            }
            SurfaceError::NoArea => f.write_str("none of its triangles has any area"),
            SurfaceError::Mesh(e) => write!(f, "its surface can't be drawn: {e}"),
            SurfaceError::Failed => f.write_str("its surface couldn't be worked out"),
        }
    }
}

impl std::error::Error for SurfaceError {}

/// The drawn meshes of a model, in the order its file first uses each material. `baked` is `obj` baked.
pub fn compute(obj: &ObjMesh, baked: &Baked) -> Result<Vec<Surface>, SurfaceError> {
    if obj.triangles.len() > MAX_TRIANGLES {
        return Err(SurfaceError::TooManyTriangles(obj.triangles.len()));
    }
    // The file is a stranger's, and the engine's builds unwind.
    std::panic::catch_unwind(|| compute_unguarded(obj, baked, MAX_BYTES as u64)).unwrap_or(Err(SurfaceError::Failed))
}

fn compute_unguarded(obj: &ObjMesh, baked: &Baked, max_bytes: u64) -> Result<Vec<Surface>, SurfaceError> {
    let model = Model::new(obj, baked);
    // Each material's triangles that have an area, with their smoothing groups.
    let mut groups: Vec<Vec<Triangle>> = vec![Vec::new(); obj.materials.len()];
    for run in obj.runs() {
        let faces = run.triangles.map(|at| Triangle { at, smooth: run.smooth });
        groups[run.material].extend(faces.filter(|t| model.face_normal(t.at).is_some()));
    }
    let mut out = Vec::new();
    let mut work = MAX_WORK;
    for (name, triangles) in obj.materials.iter().zip(groups).filter(|(_, t)| !t.is_empty()) {
        Group::new(&model, triangles, &mut work).write(name, max_bytes, &mut out)?;
    }
    if out.is_empty() { Err(SurfaceError::NoArea) } else { Ok(out) }
}

type V3 = [f64; 3];

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// `None` when it is too short to have a direction, or isn't a number.
fn unit(v: V3) -> Option<V3> {
    let len = dot(v, v).sqrt();
    (len > 1e-30 && len.is_finite()).then(|| v.map(|c| c / len))
}

#[derive(Clone, Copy)]
struct Triangle {
    at: usize,
    /// Its smoothing group; 0 is none.
    smooth: u32,
}

struct Model<'a> {
    obj: &'a ObjMesh,
    baked: &'a Baked,
    /// The sum of the face normals round a vertex, by vertex and smoothing group, each weighted by its corner's angle.
    smooth: HashMap<(u32, u32), V3>,
}

impl Model<'_> {
    fn new<'a>(obj: &'a ObjMesh, baked: &'a Baked) -> Model<'a> {
        let mut m = Model { obj, baked, smooth: HashMap::new() };
        for run in obj.runs().filter(|r| r.smooth != 0) {
            for at in run.triangles {
                let Some(n) = m.face_normal(at) else { continue };
                let p = m.points(at);
                for k in 0..3 {
                    let (a, b) = (unit(sub(p[(k + 1) % 3], p[k])), unit(sub(p[(k + 2) % 3], p[k])));
                    let (Some(a), Some(b)) = (a, b) else { continue };
                    let angle = dot(a, b).clamp(-1.0, 1.0).acos();
                    let sum = m.smooth.entry((obj.triangles[at][k], run.smooth)).or_default();
                    *sum = std::array::from_fn(|i| sum[i] + n[i] * angle);
                }
            }
        }
        m
    }

    fn points(&self, at: usize) -> [V3; 3] {
        self.obj.triangles[at].map(|i| self.baked.vertices[i as usize].map(f64::from))
    }

    /// `None` for a triangle with no area.
    fn face_normal(&self, at: usize) -> Option<V3> {
        let [a, b, c] = self.points(at);
        unit(cross(sub(b, a), sub(c, a)))
    }

    /// The file's own normal for a corner, if it gave a usable one.
    fn own_normal(&self, at: usize, k: usize) -> Option<V3> {
        let i = self.obj.normal_corners.get(at)?[k];
        unit(self.obj.normals.get(i as usize)?.map(f64::from))
    }

    fn normal(&self, t: Triangle, k: usize) -> [f32; 3] {
        let averaged = || unit(*self.smooth.get(&(self.obj.triangles[t.at][k], t.smooth))?);
        let n = self.own_normal(t.at, k).or_else(averaged).or_else(|| self.face_normal(t.at));
        n.unwrap_or([0.0, 1.0, 0.0]).map(|c| c as f32)
    }

    /// The corner's texture coordinate as the file has it, `v` upwards.
    fn uv(&self, at: usize, k: usize) -> Option<[f32; 2]> {
        let i = self.obj.uv_corners.get(at)?[k];
        self.obj.uvs.get(i as usize).copied().filter(|uv| i != NONE && uv.iter().all(|c| c.is_finite()))
    }
}

/// One material's triangles.
struct Group<'a> {
    model: &'a Model<'a>,
    triangles: Vec<Triangle>,
    centre: V3,
    /// Three to a triangle; empty when no corner has a texture coordinate.
    tangents: Vec<[f32; 4]>,
}

/// A corner as drawn, bit for bit but for the sign of 0: corners with equal ones share a vertex.
type Corner = ([u32; 3], [u32; 3], [u32; 2], [u32; 4]);

impl<'a> Group<'a> {
    fn new(model: &'a Model<'a>, triangles: Vec<Triangle>, work: &mut u64) -> Group<'a> {
        let used: Vec<[f32; 3]> =
            triangles.iter().flat_map(|t| model.points(t.at)).map(|p| p.map(|c| c as f32)).collect();
        let centre = Bounds::of(&used).map_or([0.0; 3], |b| {
            std::array::from_fn(|k| f64::from(((f64::from(b.min[k]) + f64::from(b.max[k])) * 0.5) as f32))
        });
        let mut g = Group { model, triangles, centre, tangents: Vec::new() };
        if g.triangles.iter().any(|t| (0..3).any(|k| model.uv(t.at, k).is_some())) {
            g.tangents = vec![[0.0; 4]; 3 * g.triangles.len()];
            if g.is_ordinary(work) {
                // It has no errors to give, only a type for them.
                let _ = bevy_mikktspace::generate_tangents(&mut g);
            }
        }
        g
    }

    /// Whether the tangent library can take it: within [`MAX_AROUND`] and what is left of [`MAX_WORK`], which it then
    /// uses up.
    fn is_ordinary(&self, left: &mut u64) -> bool {
        let mut at: HashMap<[u32; 3], u64> = HashMap::new();
        for t in 0..self.triangles.len() {
            // Its own test for the same place calls 0 and -0 equal, too.
            (0..3).for_each(|k| *at.entry(self.point(t, k).map(|c| (c + 0.0).to_bits())).or_default() += 1);
        }
        let work = at.values().map(|n| n * n).sum::<u64>();
        let fits = at.values().all(|n| *n <= MAX_AROUND) && work <= *left;
        if fits {
            *left -= work;
        }
        fits
    }

    fn point(&self, t: usize, k: usize) -> [f32; 3] {
        let i = self.model.obj.triangles[self.triangles[t].at][k];
        sub(self.model.baked.vertices[i as usize].map(f64::from), self.centre).map(|c| c as f32)
    }

    fn tangent(&self, t: usize, k: usize, normal: [f32; 3]) -> [f32; 4] {
        let [x, y, z, sign] = self.tangents[3 * t + k];
        if let Some(d) = unit([x, y, z].map(f64::from)) {
            return [d[0] as f32, d[1] as f32, d[2] as f32, if sign < 0.0 { -1.0 } else { 1.0 }];
        }
        // None could be worked out, as where a triangle has no area in the picture: any direction along the surface.
        let n = normal.map(f64::from);
        let axis = if n[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] };
        let d = unit(cross(axis, n)).unwrap_or([1.0, 0.0, 0.0]);
        [d[0] as f32, d[1] as f32, d[2] as f32, 1.0]
    }

    /// Its meshes, each at most `max_bytes` long.
    fn write(&self, name: &str, max_bytes: u64, out: &mut Vec<Surface>) -> Result<(), SurfaceError> {
        let textured = !self.tangents.is_empty();
        let mut mesh = DisplayMesh::default();
        let mut known: HashMap<Corner, u32> = HashMap::new();
        let mut finish = |mesh: DisplayMesh| -> Result<(), SurfaceError> {
            let offset = self.centre.map(|c| c as f32);
            // Written here once so a caller never meets a mesh that can't be.
            mesh.to_bytes().map_err(SurfaceError::Mesh)?;
            out.push(Surface { material: name.to_string(), offset, mesh });
            Ok(())
        };
        for t in 0..self.triangles.len() {
            // Three new vertices of at most 24 + 8 + 16 bytes, and the triangle.
            if !mesh.triangles.is_empty() && mesh.byte_len() + 3 * 48 + 12 > max_bytes {
                known.clear();
                finish(std::mem::take(&mut mesh))?;
            }
            let triangle = std::array::from_fn(|k| {
                let (p, n) = (self.point(t, k), self.model.normal(self.triangles[t], k));
                let [u, v] = self.model.uv(self.triangles[t].at, k).unwrap_or_default();
                let uv = [u, 1.0 - v];
                let tangent = if textured { self.tangent(t, k, n) } else { [0.0; 4] };
                // 0 and -0 are one place and one direction: a flat face's triangles may get either in their normals.
                let bits = |c: f32| (c + 0.0).to_bits();
                let bits = (p.map(bits), n.map(bits), uv.map(bits), tangent.map(bits));
                *known.entry(bits).or_insert_with(|| {
                    mesh.positions.push(p);
                    mesh.normals.push(n);
                    if textured {
                        mesh.uv.push(uv);
                        mesh.tangents.push(tangent);
                    }
                    mesh.positions.len() as u32 - 1
                })
            });
            mesh.triangles.push(triangle);
        }
        finish(mesh)
    }
}

/// Worked out with `v` upwards, so the third axis points up the picture, as pe-mesh says.
impl bevy_mikktspace::Geometry for Group<'_> {
    fn num_faces(&self) -> usize {
        self.triangles.len()
    }

    fn num_vertices_of_face(&self, _: usize) -> usize {
        3
    }

    fn position(&self, face: usize, vert: usize) -> [f32; 3] {
        self.point(face, vert)
    }

    fn normal(&self, face: usize, vert: usize) -> [f32; 3] {
        self.model.normal(self.triangles[face], vert)
    }

    fn tex_coord(&self, face: usize, vert: usize) -> [f32; 2] {
        self.model.uv(self.triangles[face].at, vert).unwrap_or_default()
    }

    fn set_tangent(&mut self, tangent: Option<bevy_mikktspace::TangentSpace>, face: usize, vert: usize) {
        self.tangents[3 * face + vert] = tangent.map_or([0.0; 4], |t| t.tangent_encoded());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::obj::{ObjLimits, parse};
    use crate::units::{Unit, bake};

    fn surfaces(s: &str) -> Vec<Surface> {
        let obj = parse(s.as_bytes(), &ObjLimits::default()).expect("reads");
        let baked = bake(&obj, Unit::Metre).expect("bakes");
        compute(&obj, &baked).expect("has a surface")
    }

    /// Two squares folded at a right angle along the edge from vertex 1 to 2: one facing +Z, one facing +Y.
    const FOLD: &str = "v 0 0 0\nv 1 0 0\nv 1 -1 0\nv 0 -1 0\nv 0 0 -1\nv 1 0 -1\n";
    const FACES: &str = "f 4 3 2 1\nf 1 2 6 5\n";

    #[test]
    fn without_normals_or_a_smoothing_group_it_is_flat() {
        for s in ["", "s off\n", "s 0\n"] {
            let m = surfaces(&format!("{FOLD}{s}{FACES}"));
            assert_eq!(m.len(), 1);
            let m = &m[0].mesh;
            assert_eq!((m.positions.len(), m.triangles.len()), (8, 4), "the edge's corners aren't shared: {s:?}");
            assert_eq!(m.normals[..4], [[0.0, 0.0, 1.0]; 4]);
            assert_eq!(m.normals[4..], [[0.0, 1.0, 0.0]; 4]);
            assert!(m.uv.is_empty() && m.tangents.is_empty() && m.colours.is_empty());
        }
    }

    #[test]
    fn a_smoothing_group_rounds_its_own_edges_only() {
        let m = surfaces(&format!("{FOLD}s 1\n{FACES}"));
        let m = &m[0].mesh;
        assert_eq!(m.positions.len(), 6, "the edge's corners are shared");
        let edge = std::f32::consts::FRAC_1_SQRT_2;
        let rounded = m.normals.iter().filter(|n| (n[1] - edge).abs() < 1e-6 && (n[2] - edge).abs() < 1e-6).count();
        assert_eq!(rounded, 2, "{:?}", m.normals);
        let apart = surfaces(&format!("{FOLD}s 1\nf 4 3 2 1\ns 2\nf 1 2 6 5\n"));
        assert_eq!(apart[0].mesh.positions.len(), 8, "two groups don't blend");
    }

    #[test]
    fn the_file_s_own_normals_win_and_a_broken_one_counts_as_missing() {
        let own = surfaces("v 0 0 0\nv 1 0 0\nv 0 1 0\nvn 0 3 4\nvn 0 0 0\ns 1\nf 1//1 2//2 3//9\n");
        let n = &own[0].mesh.normals;
        assert!((n[0][1] - 0.6).abs() < 1e-6 && (n[0][2] - 0.8).abs() < 1e-6, "one unit long: {n:?}");
        assert_eq!(n[1..], [[0.0, 0.0, 1.0]; 2], "a zero normal and one that isn't there");
    }

    #[test]
    fn each_material_is_a_mesh_centred_on_its_own_middle() {
        let s = "v 0 0 0\nv 2 0 0\nv 2 2 0\nv 10 0 0\nv 12 0 0\nv 12 2 0\n\
usemtl red paint\nf 1 2 3\nusemtl blue\nf 4 5 6\nusemtl red paint\nf 3 2 1\n";
        let m = surfaces(s);
        let named: Vec<_> = m.iter().map(|s| (s.material.as_str(), s.mesh.triangles.len(), s.offset)).collect();
        // The model is 12 m wide and centred, so the file's x = 1 is at -5 and 11 at 5.
        assert_eq!(named, [("red paint", 2, [-5.0, 1.0, 0.0]), ("blue", 1, [5.0, 1.0, 0.0])]);
        for s in &m {
            assert_eq!(s.mesh.half_extents(), [1.0, 1.0, 0.0]);
        }
    }

    #[test]
    fn texture_coordinates_run_down_and_tangents_follow_them() {
        // A square facing +Z whose picture is upright: u to the right, v up in the file.
        let s = "v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nvt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\nf 1/1 2/2 3/3 4/4\n";
        let m = surfaces(s);
        let m = &m[0].mesh;
        assert_eq!(m.positions.len(), 4);
        assert_eq!(m.uv, [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]]);
        for t in &m.tangents {
            assert!((t[0] - 1.0).abs() < 1e-5 && t[3] == 1.0, "right along u, and up on the third axis: {t:?}");
        }
        // The same picture mirrored: u grows to the left, so the third axis needs the other sign to point up.
        let mirrored = surfaces(&s.replace("f 1/1 2/2 3/3 4/4", "f 1/2 2/1 3/4 4/3"));
        for t in &mirrored[0].mesh.tangents {
            assert!((t[0] + 1.0).abs() < 1e-5 && t[3] == -1.0, "{t:?}");
        }
        // Every corner at one point of the picture, or some corners with none: still a mesh that can be written.
        for f in ["f 1/1 2/1 3/1 4/1", "f 1/1 2 3/99 4/4"] {
            let m = surfaces(&s.replace("f 1/1 2/2 3/3 4/4", f));
            assert!(m[0].mesh.to_bytes().is_ok(), "{f}");
        }
    }

    /// A disc of very many triangles round one point, as separate faces or as one: a cylinder's cap can be that. It has
    /// ended the game.
    #[test]
    fn a_disc_of_very_many_triangles_is_no_danger() {
        for n in [1_000, 10_000, 300_000] {
            let mut s = String::from("v 0 0 0\nvt 0.5 0.5\n");
            for k in 0..n {
                let (y, x) = (std::f64::consts::TAU * k as f64 / n as f64).sin_cos();
                s += &format!("v {x} {y} 0\nvt {x} {y}\n");
            }
            let rim = |k: usize| k % n + 2;
            let fan: String = (0..n).map(|k| format!("f 1/1 {0}/{0} {1}/{1}\n", rim(k), rim(k + 1))).collect();
            let face: String = (0..n).map(|k| format!(" {0}/{0}", rim(k))).collect();
            for (faces, count) in [(fan, n), (format!("f{face}\n"), n - 2)] {
                let m = surfaces(&format!("{s}{faces}"));
                let triangles: usize = m.iter().map(|s| s.mesh.triangles.len()).sum();
                assert!(triangles <= count && triangles * 10 > count * 9, "{triangles} of {count}");
                assert!(m.iter().all(|s| s.mesh.tangents.len() == s.mesh.positions.len()));
            }
        }
    }

    /// The work for tangents is limited for the whole model, not for each of its materials.
    #[test]
    fn all_materials_share_one_limit_of_work() {
        let obj = parse(b"v 0 0 0\nv 1 0 0\nv 0 1 0\nvt 0 0\nf 1/1 2/1 3/1\n", &ObjLimits::default()).expect("reads");
        let baked = bake(&obj, Unit::Metre).expect("bakes");
        let model = Model::new(&obj, &baked);
        // One corner at each of three points.
        let mut left = 7;
        let took =
            [(); 3].map(|()| Group::new(&model, vec![Triangle { at: 0, smooth: 0 }], &mut 0).is_ordinary(&mut left));
        assert_eq!((took, left), ([true, true, false], 1));
    }

    #[test]
    fn a_mesh_past_the_size_limit_comes_in_pieces() {
        let n = 40;
        let mut s = String::from("usemtl one\n");
        for k in 0..n {
            s += &format!("v {k} 0 0\nv {k} 1 0\n");
        }
        for k in 0..n - 1 {
            let a = 2 * k + 1;
            s += &format!("f {} {} {} {}\n", a, a + 2, a + 3, a + 1);
        }
        let obj = parse(s.as_bytes(), &ObjLimits::default()).expect("reads");
        let baked = bake(&obj, Unit::Metre).expect("bakes");
        let whole = compute_unguarded(&obj, &baked, MAX_BYTES as u64).expect("one");
        assert_eq!(whole.len(), 1);
        let pieces = compute_unguarded(&obj, &baked, 1000).expect("pieces");
        assert!(pieces.len() > 2, "{} pieces", pieces.len());
        assert!(pieces.iter().all(|p| p.material == "one" && p.mesh.byte_len() <= 1000));
        let triangles: usize = pieces.iter().map(|p| p.mesh.triangles.len()).sum();
        assert_eq!(triangles, 2 * (n - 1), "every triangle is in one piece");
    }

    #[test]
    fn a_model_with_no_area_has_no_surface() {
        let obj = parse(b"v 0 0 0\nv 1 0 0\nv 2 0 0\nf 1 2 3\n", &ObjLimits::default()).expect("reads");
        let baked = bake(&obj, Unit::Metre).expect("bakes");
        assert_eq!(compute(&obj, &baked), Err(SurfaceError::NoArea));
    }
}
