//! A Wavefront `.obj` reader: positions and faces only, which is what a collider and a first drawing need.
//!
//! - **Read:** `v x y z` (a fourth `w` and any vertex colours after it are ignored), `f` with any number of
//!   corners as `i`, `i/t`, `i//n` or `i/t/n` (only `i` is used), indices 1-based or negative (relative to the
//!   vertices read so far), and `o`/`g`, which start a new part.
//! - **Ignored:** everything else (`vt`, `vn`, `usemtl`, `mtllib`, `s`, `l`, `p`, curves), comments and blank lines.
//! - **Polygons** are fanned from their first corner, which is right for the convex faces exporters write.
//! - **Refused, never a panic:** a file, vertex or triangle count past [`ObjLimits`], a number that doesn't parse or
//!   isn't finite, an index of 0 or out of range, and a file with no triangles. Each refusal names its line.
//! - **Dropped and counted:** faces of fewer than three corners, and triangles that repeat a vertex.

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
        // A 256 MiB file is about 8 M vertices; the collider is reduced from whatever is read, and the visual mesh
        // (a later slice) has its own cap.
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

/// What a file held, in its own units and frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ObjMesh {
    pub vertices: Vec<[f32; 3]>,
    pub triangles: Vec<[u32; 3]>,
    /// The parts that have triangles, in file order.
    pub parts: Vec<Part>,
    /// Faces of fewer than three corners, dropped.
    pub short_faces: usize,
    /// Triangles that named one vertex twice, dropped.
    pub degenerate_triangles: usize,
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
    let mut corners: Vec<u32> = Vec::new();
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
                    let first = w.split('/').next().unwrap_or("");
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
                    corners.push(at);
                }
                if corners.len() < 3 {
                    m.short_faces += 1;
                    continue;
                }
                for k in 1..corners.len() - 1 {
                    let t = [corners[0], corners[k], corners[k + 1]];
                    if t[0] == t[1] || t[1] == t[2] || t[0] == t[2] {
                        m.degenerate_triangles += 1;
                        continue;
                    }
                    if m.triangles.len() >= limits.max_triangles {
                        return Err(ObjError::TooManyTriangles { line, max: limits.max_triangles });
                    }
                    m.triangles.push(t);
                    part.triangle_count += 1;
                }
            }
            Some("o") | Some("g") => {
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
    fn crlf_comments_and_non_utf8_bytes_are_read() {
        let mut b = b"v 0 0 0 # here\r\nv 1 0 0\r\nv 0 1 0 1.0 0.5 0.5 0.5\r\n# \xff\xfe\r\nf 1 2 3\r\n".to_vec();
        b.extend_from_slice(b"o \xe9t\xe9\r\nf 3 2 1\r\n");
        let m = parse(&b, &ObjLimits::default()).unwrap();
        assert_eq!(m.triangles.len(), 2);
        assert_eq!(m.parts.len(), 2);
    }
}
