//! A Wavefront `.obj` reader: positions and faces, which the collider is made from, and what the drawn surface needs.
//!
//! - **Read:** `v x y z` (a fourth `w` and any vertex colours after it are ignored), `f` with any number of
//!   corners as `i`, `i/t`, `i//n` or `i/t/n`, indices 1-based or negative (relative to the vertices read so
//!   far), and `o`/`g`, which start a new part.
//! - **For drawing only:** `vt u v`, `vn x y z`, `usemtl` and `s` (smoothing group). None of them can have a file
//!   refused: a number or index that is wrong counts as missing.
//! - **Named, not opened:** `mtllib`, the files its materials are in ([`crate::mtl`]).
//! - **Ignored:** everything else (`l`, `p`, curves), comments and blank lines.
//! - **Polygons** are fanned from their first corner, which is right for the convex faces exporters write.
//! - **Refused, never a panic:** a file, vertex or triangle count past [`ObjLimits`], a number that doesn't parse or
//!   isn't finite, an index of 0 or out of range, and a file with no triangles. Each refusal names its line.
//! - **Dropped and counted:** faces of fewer than three corners, and triangles that repeat a vertex.

use std::collections::HashMap;
use std::fmt;

/// The largest coordinate read, in the file's own units: far past 10 km in millimetres, and small enough that no sum or
/// size worked out from it overflows. NaN and infinity fail the comparison too.
pub const MAX_COORD: f32 = 1.0e12;

/// The most an import reads. A file past any of them is refused before it costs more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObjLimits {
    pub max_bytes: usize,
    pub max_vertices: usize,
    pub max_triangles: usize,
}

impl Default for ObjLimits {
    fn default() -> Self {
        // A 256 MiB file is about 8 M vertices; the collider is reduced from whatever is read, and the drawn surface
        // has its own cap (`surface::MAX_TRIANGLES`).
        ObjLimits { max_bytes: 256 << 20, max_vertices: 8_000_000, max_triangles: 16_000_000 }
    }
}

/// A named group of triangles, from an `o` or `g` line (or the file's start, named "").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub name: String,
    pub first_triangle: usize,
    pub triangle_count: usize,
}

/// The most `.mtl` files kept [I]; files name one.
pub const MAX_LIBRARIES: usize = 8;
/// The most materials kept [I]: each becomes an object, and one change must hold them all. Triangles with a further one
/// get the last of these.
pub const MAX_MATERIALS: usize = 1_024;
/// The most parts kept [I]; the triangles of further ones belong to the last.
pub const MAX_PARTS: usize = 1 << 16;

/// A texture coordinate or normal a corner doesn't have.
pub const NONE: u32 = u32::MAX;

/// Triangles in a row with one material and smoothing group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    /// In [`ObjMesh::triangles`].
    pub triangles: std::ops::Range<usize>,
    /// In [`ObjMesh::materials`].
    pub material: usize,
    /// 0 is none: its edges are sharp.
    pub smooth: u32,
}

/// What a file held, in its own units and frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ObjMesh {
    pub vertices: Vec<[f32; 3]>,
    pub triangles: Vec<[u32; 3]>,
    /// The parts that have triangles, in file order.
    pub parts: Vec<Part>,
    /// Texture coordinates, `v` upwards; not always finite.
    pub uvs: Vec<[f32; 2]>,
    /// Normals as the file has them: any length, not always finite.
    pub normals: Vec<[f32; 3]>,
    /// Each triangle's corners in `uvs`, or [`NONE`]; not always in range. Shorter than `triangles` when the last ones
    /// have none, and empty when none do.
    pub uv_corners: Vec<[u32; 3]>,
    /// The same in `normals`.
    pub normal_corners: Vec<[u32; 3]>,
    /// The materials' names, in the order triangles first use them; "" for triangles before any `usemtl`.
    pub materials: Vec<String>,
    /// It has more than [`MAX_MATERIALS`].
    pub more_materials: bool,
    /// The `.mtl` files it names, as it writes them, with `/` between folders; at most [`MAX_LIBRARIES`].
    pub libraries: Vec<String>,
    /// Where the material or the smoothing group changes: the first triangle of each run.
    starts: Vec<(usize, usize, u32)>,
    /// Faces of fewer than three corners, dropped.
    pub short_faces: usize,
    /// Triangles that named one vertex twice, dropped.
    pub degenerate_triangles: usize,
}

impl ObjMesh {
    /// Every triangle, in file order, in runs of one material and smoothing group.
    pub fn runs(&self) -> impl Iterator<Item = Run> + '_ {
        self.starts.iter().enumerate().map(|(i, &(first, material, smooth))| {
            let end = self.starts.get(i + 1).map_or(self.triangles.len(), |next| next.0);
            Run { triangles: first..end, material, smooth }
        })
    }
}

/// A number only drawing needs: NaN when it is missing or isn't one.
fn loose(word: Option<&str>) -> f32 {
    word.and_then(|w| w.parse().ok()).unwrap_or(f32::NAN)
}

/// An index only drawing needs, into a list with `so_far` entries: [`NONE`] when it is missing or can't be one.
fn loose_index(word: Option<&str>, so_far: usize) -> u32 {
    let at = match word.and_then(|w| w.parse::<i64>().ok()) {
        Some(i) if i > 0 => i - 1,
        Some(i) if i < 0 => so_far as i64 + i,
        _ => return NONE,
    };
    u32::try_from(at).unwrap_or(NONE)
}

/// Sets a triangle's corners in a list that stays empty until a triangle has any.
fn set_corners(list: &mut Vec<[u32; 3]>, triangle: usize, corners: [u32; 3]) {
    if corners != [NONE; 3] {
        list.resize(triangle, [NONE; 3]);
        list.push(corners);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObjError {
    TooLarge { bytes: usize, max: usize },
    TooManyVertices { line: usize, max: usize },
    TooManyTriangles { line: usize, max: usize },
    BadNumber { line: usize },
    BadIndex { line: usize },
    NoTriangles,
}

impl fmt::Display for ObjError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ObjError::TooLarge { bytes, max } => {
                write!(f, "the file is {bytes} bytes; the most an import reads is {max}")
            }
            ObjError::TooManyVertices { line, max } => write!(f, "line {line}: more than {max} vertices"),
            ObjError::TooManyTriangles { line, max } => write!(f, "line {line}: more than {max} triangles"),
            ObjError::BadNumber { line } => write!(f, "line {line}: a coordinate that isn't a finite number"),
            ObjError::BadIndex { line } => write!(f, "line {line}: a face names a vertex that doesn't exist"),
            ObjError::NoTriangles => write!(f, "the file has no faces"),
        }
    }
}

impl std::error::Error for ObjError {}

/// Reads an `.obj` file's bytes. Text that isn't UTF-8 is read lossily: only ASCII keywords and numbers matter.
pub fn parse(bytes: &[u8], limits: &ObjLimits) -> Result<ObjMesh, ObjError> {
    if bytes.len() > limits.max_bytes {
        return Err(ObjError::TooLarge { bytes: bytes.len(), max: limits.max_bytes });
    }
    let text = String::from_utf8_lossy(bytes);
    let mut m = ObjMesh::default();
    let mut part = Part { name: String::new(), first_triangle: 0, triangle_count: 0 };
    // Positive indices may name a vertex written later in the file (some exporters do); they are checked at the end.
    let mut highest_positive: Option<(u32, usize)> = None;
    // Each corner's vertex, texture coordinate and normal.
    let mut corners: Vec<[u32; 3]> = Vec::new();
    let mut known: HashMap<String, usize> = HashMap::new();
    let mut material = String::new();
    let mut smooth = 0;
    // Whether the next triangle starts a run.
    let mut changed = true;
    for (i, raw) in text.lines().enumerate() {
        let line = i + 1;
        let body = raw.split('#').next().unwrap_or("");
        let mut words = body.split_ascii_whitespace();
        match words.next() {
            Some("v") => {
                if m.vertices.len() >= limits.max_vertices {
                    return Err(ObjError::TooManyVertices { line, max: limits.max_vertices });
                }
                let mut p = [0f32; 3];
                for c in &mut p {
                    *c = words
                        .next()
                        .and_then(|w| w.parse::<f32>().ok())
                        .filter(|v| v.abs() <= MAX_COORD)
                        .ok_or(ObjError::BadNumber { line })?;
                }
                m.vertices.push(p);
            }
            Some("f") => {
                corners.clear();
                for w in words {
                    let mut parts = w.split('/');
                    let first = parts.next().unwrap_or("");
                    let idx: i64 = first.parse().map_err(|_| ObjError::BadIndex { line })?;
                    let at = if idx > 0 {
                        let k = u32::try_from(idx - 1).map_err(|_| ObjError::BadIndex { line })?;
                        if highest_positive.is_none_or(|(h, _)| k > h) {
                            highest_positive = Some((k, line));
                        }
                        k
                    } else if idx < 0 {
                        let k = m.vertices.len() as i64 + idx;
                        if k < 0 {
                            return Err(ObjError::BadIndex { line });
                        }
                        k as u32
                    } else {
                        return Err(ObjError::BadIndex { line });
                    };
                    let uv = loose_index(parts.next(), m.uvs.len());
                    corners.push([at, uv, loose_index(parts.next(), m.normals.len())]);
                }
                if corners.len() < 3 {
                    m.short_faces += 1;
                    continue;
                }
                for k in 1..corners.len() - 1 {
                    let face = [corners[0], corners[k], corners[k + 1]];
                    let t = face.map(|c| c[0]);
                    if t[0] == t[1] || t[1] == t[2] || t[0] == t[2] {
                        m.degenerate_triangles += 1;
                        continue;
                    }
                    if m.triangles.len() >= limits.max_triangles {
                        return Err(ObjError::TooManyTriangles { line, max: limits.max_triangles });
                    }
                    if std::mem::take(&mut changed) {
                        let at = known.get(&material).copied().unwrap_or_else(|| {
                            if m.materials.len() < MAX_MATERIALS {
                                known.insert(material.clone(), m.materials.len());
                                m.materials.push(material.clone());
                            } else {
                                m.more_materials = true;
                            }
                            m.materials.len() - 1
                        });
                        if m.starts.last().is_none_or(|s| (s.1, s.2) != (at, smooth)) {
                            m.starts.push((m.triangles.len(), at, smooth));
                        }
                    }
                    set_corners(&mut m.uv_corners, m.triangles.len(), face.map(|c| c[1]));
                    set_corners(&mut m.normal_corners, m.triangles.len(), face.map(|c| c[2]));
                    m.triangles.push(t);
                    part.triangle_count += 1;
                }
            }
            // Past as many as there may be vertices, the rest count as missing.
            Some("vt") if m.uvs.len() < limits.max_vertices => {
                let u = loose(words.next());
                // A picture one pixel high needs no v.
                m.uvs.push([u, words.next().map_or(0.0, |w| loose(Some(w)))]);
            }
            Some("vn") if m.normals.len() < limits.max_vertices => {
                m.normals.push(std::array::from_fn(|_| loose(words.next())))
            }
            // One name to a line, which may hold spaces: files that list several on one line are rare.
            Some("mtllib") if m.libraries.len() < MAX_LIBRARIES => {
                let name = body.trim().trim_start_matches("mtllib").trim().trim_matches('"').replace('\\', "/");
                if !name.is_empty() && !m.libraries.contains(&name) {
                    m.libraries.push(name);
                }
            }
            Some("usemtl") => {
                material = words.collect::<Vec<_>>().join(" ");
                changed = true;
            }
            Some("s") => {
                smooth = words.next().and_then(|w| w.parse().ok()).unwrap_or(0);
                changed = true;
            }
            Some("o") | Some("g") if m.parts.len() < MAX_PARTS => {
                let name = words.collect::<Vec<_>>().join(" ");
                let next = Part { name, first_triangle: m.triangles.len(), triangle_count: 0 };
                let done = std::mem::replace(&mut part, next);
                if done.triangle_count > 0 {
                    m.parts.push(done);
                }
            }
            _ => {}
        }
    }
    if part.triangle_count > 0 {
        m.parts.push(part);
    }
    if let Some((h, line)) = highest_positive
        && h as usize >= m.vertices.len()
    {
        return Err(ObjError::BadIndex { line });
    }
    if m.triangles.is_empty() {
        return Err(ObjError::NoTriangles);
    }
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Result<ObjMesh, ObjError> {
        parse(s.as_bytes(), &ObjLimits::default())
    }

    const CUBE: &str = "# a unit cube\nmtllib x.mtl\no Cube\nv 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nv 0 0 1\nv 1 0 1\n\
v 1 1 1\nv 0 1 1\nvt 0 0\nvn 0 0 1\nusemtl m\ns off\nf 1/1/1 4/1/1 3/1/1 2/1/1\nf 5//1 6//1 7//1 8//1\n\
f 1 2 6 5\nf 2 3 7 6\nf 3 4 8 7\nf 4 1 5 8\n";

    #[test]
    fn a_cube_of_quads_is_twelve_triangles() {
        let m = p(CUBE).unwrap();
        assert_eq!(m.vertices.len(), 8);
        assert_eq!(m.triangles.len(), 12);
        assert_eq!(m.triangles[0], [0, 3, 2]);
        assert_eq!(m.triangles[1], [0, 2, 1]);
        assert_eq!(m.parts, vec![Part { name: "Cube".into(), first_triangle: 0, triangle_count: 12 }]);
    }

    #[test]
    fn negative_indices_count_back_from_the_vertices_so_far() {
        let m = p("v 0 0 0\nv 1 0 0\nv 0 1 0\nf -3 -2 -1\nv 0 0 1\nf -4 -1 -2\n").unwrap();
        assert_eq!(m.triangles, vec![[0, 1, 2], [0, 3, 2]]);
    }

    #[test]
    fn a_forward_positive_index_is_allowed_if_the_vertex_comes() {
        assert!(p("f 1 2 3\nv 0 0 0\nv 1 0 0\nv 0 1 0\n").is_ok());
        assert_eq!(p("v 0 0 0\nv 1 0 0\nf 1 2 3\n"), Err(ObjError::BadIndex { line: 3 }));
    }

    #[test]
    fn bad_input_is_refused_with_its_line() {
        assert_eq!(p("v 0 0\nf 1 1 1\n"), Err(ObjError::BadNumber { line: 1 }));
        assert_eq!(p("v 0 0 nan\n"), Err(ObjError::BadNumber { line: 1 }));
        assert_eq!(p("v 0 0 1e39\n"), Err(ObjError::BadNumber { line: 1 }));
        assert_eq!(p("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 0 1 2\n"), Err(ObjError::BadIndex { line: 4 }));
        assert_eq!(p("v 0 0 0\nf -2 -1 -1\n"), Err(ObjError::BadIndex { line: 2 }));
        assert_eq!(p("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 x\n"), Err(ObjError::BadIndex { line: 4 }));
        assert_eq!(p("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 99999999999\n"), Err(ObjError::BadIndex { line: 4 }));
        assert_eq!(p("v 0 0 0\n"), Err(ObjError::NoTriangles));
        assert_eq!(p(""), Err(ObjError::NoTriangles));
    }

    #[test]
    fn short_and_degenerate_faces_are_dropped_and_counted() {
        let m = p("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2\nf 1 1 2\nf 1 2 3\n").unwrap();
        assert_eq!((m.short_faces, m.degenerate_triangles, m.triangles.len()), (1, 1, 1));
    }

    #[test]
    fn limits_refuse_early() {
        let l = ObjLimits { max_bytes: 10, ..ObjLimits::default() };
        assert_eq!(parse(CUBE.as_bytes(), &l), Err(ObjError::TooLarge { bytes: CUBE.len(), max: 10 }));
        let l = ObjLimits { max_vertices: 2, ..ObjLimits::default() };
        assert_eq!(parse(CUBE.as_bytes(), &l), Err(ObjError::TooManyVertices { line: 6, max: 2 }));
        let l = ObjLimits { max_triangles: 3, ..ObjLimits::default() };
        assert_eq!(parse(CUBE.as_bytes(), &l), Err(ObjError::TooManyTriangles { line: 17, max: 3 }));
    }

    #[test]
    fn parts_follow_o_and_g_and_empty_ones_are_skipped() {
        let m = p("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\ng empty\no second part\nf 3 2 1\nf 1 3 2\n").unwrap();
        let names: Vec<_> = m.parts.iter().map(|p| (p.name.as_str(), p.first_triangle, p.triangle_count)).collect();
        assert_eq!(names, vec![("", 0, 1), ("second part", 1, 2)]);
    }

    #[test]
    fn what_drawing_needs_is_read_and_never_refuses_a_file() {
        let m = p(CUBE).unwrap();
        assert_eq!((m.uvs.as_slice(), m.normals.as_slice()), (&[[0.0, 0.0]][..], &[[0.0, 0.0, 1.0]][..]));
        assert_eq!(m.uv_corners, [[0; 3]; 2], "only the first face has texture coordinates");
        assert_eq!(m.normal_corners, [[0; 3]; 4]);
        assert_eq!(
            (m.materials.as_slice(), m.libraries.as_slice()),
            (&["m".to_string()][..], &["x.mtl".to_string()][..])
        );
        assert_eq!(m.runs().collect::<Vec<_>>(), [Run { triangles: 0..12, material: 0, smooth: 0 }]);

        let m = p("v 0 0 0\nv 1 0 0\nv 0 1 0\nvt x\nvt 0.5\nvn 1 nan\nf 1/-1/x 2/0/-9 3/7/1\n").unwrap();
        assert!(m.uvs[0][0].is_nan() && m.uvs[1] == [0.5, 0.0] && m.normals[0][2].is_nan());
        assert_eq!((m.uv_corners[0], m.normal_corners[0]), ([1, NONE, 6], [NONE, NONE, 0]));
    }

    #[test]
    fn runs_follow_materials_and_smoothing_groups() {
        let f = "f 1 2 3\n";
        let m = p(&format!("v 0 0 0\nv 1 0 0\nv 0 1 0\n{f}usemtl a b\ns 2\n{f}{f}usemtl c\nusemtl a b\ns off\n{f}"))
            .unwrap();
        assert_eq!(m.materials, ["", "a b"], "one no triangle uses isn't kept");
        let runs: Vec<_> = m.runs().map(|r| (r.triangles, r.material, r.smooth)).collect();
        assert_eq!(runs, [(0..1, 0, 0), (1..3, 1, 2), (3..4, 1, 0)]);
    }

    /// A file can't have more kept than it may have vertices or materials, and what is past that never refuses it.
    #[test]
    fn what_drawing_needs_has_limits_too() {
        let few = ObjLimits { max_vertices: 3, ..ObjLimits::default() };
        let corners = "v 0 0 0\nv 1 0 0\nv 0 1 0\n";
        let s = format!("{corners}{}{}f 1/1/1 2/9/9 3\n", "vt 0 0\n".repeat(9), "vn 0 0 1\n".repeat(9));
        let m = parse(s.as_bytes(), &few).expect("reads");
        assert_eq!((m.uvs.len(), m.normals.len()), (3, 3));

        let many: String = (0..MAX_MATERIALS + 5).map(|k| format!("usemtl {k}\nf 1 2 3\n")).collect();
        let m = p(&format!("{corners}{many}usemtl 0\nf 1 2 3\n")).expect("reads");
        assert!(m.materials.len() == MAX_MATERIALS && m.more_materials);
        let runs: Vec<_> = m.runs().collect();
        assert_eq!(runs.len(), MAX_MATERIALS + 1, "those past the limit are one run with the last");
        assert_eq!((runs[MAX_MATERIALS - 1].triangles.len(), runs[MAX_MATERIALS].material), (6, 0));
        assert!(!p(&format!("{corners}usemtl a\nf 1 2 3\n")).expect("reads").more_materials);
    }

    #[test]
    fn crlf_comments_and_non_utf8_bytes_are_read() {
        let mut b = b"v 0 0 0 # here\r\nv 1 0 0\r\nv 0 1 0 1.0 0.5 0.5 0.5\r\n# \xff\xfe\r\nf 1 2 3\r\n".to_vec();
        b.extend_from_slice(b"o \xe9t\xe9\r\nf 3 2 1\r\n");
        let m = parse(&b, &ObjLimits::default()).unwrap();
        assert_eq!(m.triangles.len(), 2);
        assert_eq!(m.parts.len(), 2);
    }
}
