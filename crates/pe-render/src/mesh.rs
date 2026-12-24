//! Real mesh drawing (render.md 6): a world object's `Shape::Mesh` blob drawn as its own triangles.
//!
//! - **A display mesh** (`PED1`, pe-mesh): drawn with the normals it holds, smooth or faceted, up to 16 MiB.
//! - **A collision mesh:** mesh v1 (world-model.md 3.2): the magic `PEM1`, a `u32` vertex count, the vertices as `f32 x3`, a
//!   `u32` triangle count, the triangles as `u32 x3`, little-endian, exactly as long as its counts say, at most
//!   960 KiB. A triangle's front is the side its vertices run counter-clockwise. The same bytes are the physics
//!   collider, so what is drawn is what collides.
//! - **Flat shading of a collision mesh:** each triangle gets its own three vertices and its face normal, so a low-poly model draws
//!   faceted, as it was modelled. A triangle with no area is left out.
//! - **Where the bytes come from:** a [`MeshSource`] the app gives the renderer, backed by its blob store. A blob it
//!   doesn't have yet, or one that can't be read, is drawn as the bounding stand-in until it can.

use std::sync::Arc;

use pe_seams::BlobRef;

/// The largest mesh blob (world-model.md 3.2's cap on a simulated blob).
pub const MAX_MESH_BYTES: usize = 960 * 1024;

/// Where the renderer reads mesh blobs from: the app's blob store. `None` while the blob isn't held.
pub trait MeshSource: Send + Sync {
    fn mesh(&self, blob: &BlobRef) -> Option<Arc<[u8]>>;
}

/// A mesh read from its blob, ready to upload: positions and face normals, three vertices per triangle.
#[derive(Clone, Debug, PartialEq)]
pub struct FlatMesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    /// The radius of the smallest origin-centred sphere holding every vertex, in the mesh's own units.
    pub radius: f32,
}

/// Any mesh blob read for drawing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DrawnMesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    /// As [`pe_mesh::DisplayMesh`] has them: one for each vertex, or none at all.
    pub uv: Vec<[f32; 2]>,
    pub tangents: Vec<[f32; 4]>,
    pub colours: Vec<[u8; 4]>,
    pub triangles: Vec<[u32; 3]>,
}

/// Reads a display mesh or a collision mesh, told apart by their first four bytes.
pub fn read_drawn(bytes: &[u8]) -> Result<DrawnMesh, MeshError> {
    if pe_mesh::Kind::of(bytes) == Some(pe_mesh::Kind::Display) {
        let m = pe_mesh::DisplayMesh::read(bytes).map_err(MeshError::Display)?;
        let pe_mesh::DisplayMesh { positions, normals, uv, tangents, colours, triangles } = m;
        return Ok(DrawnMesh { positions, normals, uv, tangents, colours, triangles });
    }
    Ok(read_mesh(bytes)?.indexed())
}

impl FlatMesh {
    pub fn indexed(self) -> DrawnMesh {
        let triangles = (0..self.positions.len() as u32 / 3).map(|t| [3 * t, 3 * t + 1, 3 * t + 2]).collect();
        DrawnMesh { positions: self.positions, normals: self.normals, triangles, ..Default::default() }
    }
}

/// Why a blob can't be drawn as a mesh.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeshError {
    TooLarge,
    NotMesh,
    Truncated,
    BadLength,
    NotFinite,
    IndexOutOfRange,
    Empty,
    /// A display mesh, and what is wrong with it.
    Display(pe_mesh::MeshError),
}

impl std::fmt::Display for MeshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            MeshError::TooLarge => "a mesh blob over 960 KiB",
            MeshError::NotMesh => "not a mesh v1 blob (magic PEM1)",
            MeshError::Truncated => "a mesh blob's vertices run past its end",
            MeshError::BadLength => "a mesh blob's length differs from what its counts say",
            MeshError::NotFinite => "a mesh blob has a coordinate that isn't finite",
            MeshError::IndexOutOfRange => "a mesh blob's triangle names a vertex it doesn't have",
            MeshError::Empty => "a mesh blob has no triangle with any area",
            MeshError::Display(e) => return e.fmt(f),
        })
    }
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn f32_at(b: &[u8], at: usize) -> f32 {
    f32::from_bits(u32_at(b, at))
}

/// Read a mesh v1 blob into flat-shaded triangles.
pub fn read_mesh(bytes: &[u8]) -> Result<FlatMesh, MeshError> {
    if bytes.len() > MAX_MESH_BYTES {
        return Err(MeshError::TooLarge);
    }
    if bytes.len() < 12 || &bytes[..4] != b"PEM1" {
        return Err(MeshError::NotMesh);
    }
    let vertex_count = u32_at(bytes, 4) as usize;
    if vertex_count > (bytes.len() - 12) / 12 {
        return Err(MeshError::Truncated);
    }
    let at = 8 + 12 * vertex_count;
    let triangle_count = u32_at(bytes, at) as usize;
    if (at + 4) as u64 + 12 * triangle_count as u64 != bytes.len() as u64 {
        return Err(MeshError::BadLength);
    }
    let vertices: Vec<[f32; 3]> = (0..vertex_count).map(|i| [0, 4, 8].map(|k| f32_at(bytes, 8 + 12 * i + k))).collect();
    if vertices.iter().flatten().any(|c| !c.is_finite()) {
        return Err(MeshError::NotFinite);
    }
    let mut positions = Vec::with_capacity(3 * triangle_count);
    let mut normals = Vec::with_capacity(3 * triangle_count);
    let mut radius2 = 0f32;
    for t in 0..triangle_count {
        let idx = [0, 4, 8].map(|k| u32_at(bytes, at + 4 + 12 * t + k) as usize);
        if idx.iter().any(|&i| i >= vertex_count) {
            return Err(MeshError::IndexOutOfRange);
        }
        let [a, b, c] = idx.map(|i| glam::Vec3::from(vertices[i]));
        let n = (b - a).cross(c - a);
        let len = n.length();
        // No area (or too little to give a direction): nothing to draw, and no normal to light it with (NaN too).
        if len.is_nan() || len <= 1e-12 {
            continue;
        }
        let n = (n / len).to_array();
        for p in [a, b, c] {
            radius2 = radius2.max(p.length_squared());
            positions.push(p.to_array());
            normals.push(n);
        }
    }
    if positions.is_empty() {
        return Err(MeshError::Empty);
    }
    Ok(FlatMesh { positions, normals, radius: radius2.sqrt() })
}

/// Whether a scale mirrors what it scales: an odd number of negative axes, which reverses a triangle's winding.
pub fn mirrors(scale: [f32; 3]) -> bool {
    scale.iter().filter(|s| **s < 0.0).count() % 2 == 1
}

#[cfg(test)]
pub(crate) fn blob(vertices: &[[f32; 3]], triangles: &[[u32; 3]]) -> Vec<u8> {
    let mut b = b"PEM1".to_vec();
    b.extend((vertices.len() as u32).to_le_bytes());
    for v in vertices {
        for c in v {
            b.extend(c.to_le_bytes());
        }
    }
    b.extend((triangles.len() as u32).to_le_bytes());
    for t in triangles {
        for i in t {
            b.extend(i.to_le_bytes());
        }
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUAD: [[f32; 3]; 4] = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]];

    #[test]
    fn a_quad_reads_as_two_flat_triangles_facing_its_counter_clockwise_side() {
        let m = read_mesh(&blob(&QUAD, &[[0, 1, 2], [0, 2, 3]])).expect("reads");
        assert_eq!(m.positions.len(), 6);
        assert!(m.normals.iter().all(|n| *n == [0.0, 0.0, 1.0]), "{:?}", m.normals);
        assert!((m.radius - 2f32.sqrt()).abs() < 1e-6);
    }

    #[test]
    fn a_triangle_without_area_is_left_out() {
        let m = read_mesh(&blob(&QUAD, &[[0, 1, 2], [0, 0, 3], [1, 1, 1]])).expect("reads");
        assert_eq!(m.positions.len(), 3);
        assert_eq!(read_mesh(&blob(&QUAD, &[[0, 0, 1]])), Err(MeshError::Empty));
    }

    #[test]
    fn a_bad_blob_is_refused_with_its_reason() {
        let good = blob(&QUAD, &[[0, 1, 2]]);
        assert_eq!(read_mesh(b"PEH1\x04\0\0\0"), Err(MeshError::NotMesh));
        assert_eq!(read_mesh(&good[..good.len() - 1]), Err(MeshError::BadLength));
        let mut longer = good.clone();
        longer.push(0);
        assert_eq!(read_mesh(&longer), Err(MeshError::BadLength));
        assert_eq!(read_mesh(&blob(&QUAD, &[[0, 1, 4]])), Err(MeshError::IndexOutOfRange));
        assert_eq!(
            read_mesh(&blob(&[[f32::NAN, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]], &[[0, 1, 2]])),
            Err(MeshError::NotFinite)
        );
        assert_eq!(read_mesh(b"PEM1\xff\xff\xff\x0f\0\0\0\0"), Err(MeshError::Truncated));
        assert_eq!(read_mesh(&vec![0; MAX_MESH_BYTES + 1]), Err(MeshError::TooLarge));
    }

    #[test]
    fn an_odd_number_of_negative_axes_mirrors() {
        assert!(!mirrors([1.0, 2.0, 3.0]));
        assert!(mirrors([-1.0, 2.0, 3.0]));
        assert!(!mirrors([-1.0, -2.0, 3.0]));
        assert!(mirrors([-1.0, -2.0, -3.0]));
    }
}
