//! What a renderer's mesh can be, as bytes (render.md 6, "Display meshes").
//!
//! - **A display mesh** (`PED1`, [`DisplayMesh`]): positions, normals and triangles, and optionally texture
//!   coordinates, tangents and vertex colours. Drawn only: physics never reads one, so it may be far larger than a
//!   collision mesh.
//! - **A collision mesh or hull** (`PEM1`, `PEH1`, world-model.md 3.2), which can be drawn as well. This crate only
//!   tells them apart ([`Kind::of`]); pe-physics reads them.

/// The first four bytes of a display mesh.
pub const DISPLAY_MAGIC: [u8; 4] = *b"PED1";
/// The first four bytes of a collision mesh (world-model.md 3.2).
pub const COLLISION_MAGIC: [u8; 4] = *b"PEM1";
/// The first four bytes of a collision hull (world-model.md 3.2).
pub const HULL_MAGIC: [u8; 4] = *b"PEH1";

/// The largest display mesh: the most one blob can be when it is fetched (pe-blobs `MAX_BLOB`).
pub const MAX_BYTES: usize = 16 << 20;
/// The largest coordinate, in metres.
pub const MAX_COORD: f32 = 1.0e6;

/// Flag: one set of texture coordinates.
const HAS_UV: u32 = 1;
// 1 << 1 is kept for a second set of texture coordinates. No reader takes it yet.
/// Flag: tangents.
const HAS_TANGENTS: u32 = 1 << 2;
/// Flag: vertex colours.
const HAS_COLOURS: u32 = 1 << 3;

/// The magic, the flags, the vertex count and the triangle count.
const HEADER: usize = 16;

/// What a mesh file is, by its first four bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Display,
    Collision,
    Hull,
}

impl Kind {
    /// `None` when the bytes are no kind of mesh this build knows.
    pub fn of(bytes: &[u8]) -> Option<Kind> {
        match *bytes.first_chunk::<4>()? {
            DISPLAY_MAGIC => Some(Kind::Display),
            COLLISION_MAGIC => Some(Kind::Collision),
            HULL_MAGIC => Some(Kind::Hull),
            _ => None,
        }
    }
}

/// Why bytes can't be drawn as a display mesh, or a mesh can't be written as one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeshError {
    TooLarge,
    NotDisplayMesh,
    /// It holds something this build doesn't know: a newer one wrote it.
    Newer,
    BadLength,
    Empty,
    /// A coordinate that isn't a number, or is past [`MAX_COORD`].
    BadPosition,
    /// A normal, or a tangent's direction, that isn't one unit long, or a tangent's sign that isn't 1 or -1.
    BadDirection,
    BadCoordinates,
    IndexOutOfRange,
}

impl std::fmt::Display for MeshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            MeshError::TooLarge => "a mesh over 16 MiB",
            MeshError::NotDisplayMesh => "not a display mesh (magic PED1)",
            MeshError::Newer => "a mesh from a newer version, with data this one can't read",
            MeshError::BadLength => "a mesh whose length differs from what its counts say",
            MeshError::Empty => "a mesh with no triangles",
            MeshError::BadPosition => "a mesh with a position that isn't a usable number",
            MeshError::BadDirection => "a mesh with a normal or tangent that isn't one unit long",
            MeshError::BadCoordinates => "a mesh with a texture coordinate that isn't a number",
            MeshError::IndexOutOfRange => "a mesh with a triangle that names a vertex it doesn't have",
        })
    }
}

impl std::error::Error for MeshError {}

/// A mesh to draw. Each optional list is empty or has one entry per vertex.
///
/// Its bytes, little-endian: the magic, `u32` flags, a `u32` vertex count, a `u32` triangle count, then each list whole,
/// in the order of the fields here. Exactly as long as the counts and flags say.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayMesh {
    /// Metres, in the object's own frame.
    pub positions: Vec<[f32; 3]>,
    /// One unit long.
    pub normals: Vec<[f32; 3]>,
    /// Texture coordinates, `v` downwards from the picture's top edge.
    pub uv: Vec<[f32; 2]>,
    /// The direction `u` grows in, one unit long, and the sign (1 or -1) of the third axis: `cross(normal, tangent) *
    /// sign` points up the picture, so a normal map's green counts upwards, as in glTF.
    pub tangents: Vec<[f32; 4]>,
    /// Linear red, green, blue and alpha, 255 = 1. Multiplies the material's colour.
    pub colours: Vec<[u8; 4]>,
    /// The front is the side its vertices run counter-clockwise.
    pub triangles: Vec<[u32; 3]>,
}

/// The bytes one vertex takes with these flags.
fn vertex_bytes(flags: u32) -> u64 {
    let on = |flag, bytes| if flags & flag != 0 { bytes } else { 0 };
    24 + on(HAS_UV, 8) + on(HAS_TANGENTS, 16) + on(HAS_COLOURS, 4)
}

fn length(flags: u32, vertices: u64, triangles: u64) -> u64 {
    // Both counts are below 2^32, so this can't overflow.
    HEADER as u64 + vertices * vertex_bytes(flags) + triangles * 12
}

fn unit(v: &[f32]) -> bool {
    // A NaN fails the comparison.
    (v.iter().map(|c| c * c).sum::<f32>() - 1.0).abs() <= 0.01
}

/// Takes the next `n` arrays of four-byte numbers off the front of `rest`, which the length check says are there.
fn take<T, const N: usize>(rest: &mut &[u8], n: usize, number: fn([u8; 4]) -> T) -> Vec<[T; N]> {
    let (now, later) = rest.split_at(n * N * 4);
    *rest = later;
    now.chunks_exact(N * 4)
        .map(|c| std::array::from_fn(|k| number([c[4 * k], c[4 * k + 1], c[4 * k + 2], c[4 * k + 3]])))
        .collect()
}

impl DisplayMesh {
    fn flags(&self) -> u32 {
        let on = |has: bool, flag| if has { flag } else { 0 };
        on(!self.uv.is_empty(), HAS_UV)
            | on(!self.tangents.is_empty(), HAS_TANGENTS)
            | on(!self.colours.is_empty(), HAS_COLOURS)
    }

    /// How many bytes [`DisplayMesh::to_bytes`] gives, so an importer can split a mesh before it writes one.
    pub fn byte_len(&self) -> u64 {
        length(self.flags(), self.positions.len() as u64, self.triangles.len() as u64)
    }

    /// The rules every display mesh keeps, written or read.
    fn check(&self) -> Result<(), MeshError> {
        let n = self.positions.len();
        let fits = |len: usize| len == 0 || len == n;
        if self.normals.len() != n || !fits(self.uv.len()) || !fits(self.tangents.len()) || !fits(self.colours.len()) {
            return Err(MeshError::BadLength);
        }
        if self.triangles.is_empty() {
            return Err(MeshError::Empty);
        }
        // A NaN isn't at most anything, so it is refused too.
        if !self.positions.iter().flatten().all(|c| c.abs() <= MAX_COORD) {
            return Err(MeshError::BadPosition);
        }
        if !self.normals.iter().all(|v| unit(v)) || !self.tangents.iter().all(|t| unit(&t[..3]) && t[3].abs() == 1.0) {
            return Err(MeshError::BadDirection);
        }
        if !self.uv.iter().flatten().all(|c| c.is_finite()) {
            return Err(MeshError::BadCoordinates);
        }
        if self.triangles.iter().flatten().any(|&i| i as usize >= n) {
            return Err(MeshError::IndexOutOfRange);
        }
        Ok(())
    }

    /// The mesh as a file. The same mesh always gives the same bytes.
    pub fn to_bytes(&self) -> Result<Vec<u8>, MeshError> {
        let len = self.byte_len();
        if len > MAX_BYTES as u64 {
            return Err(MeshError::TooLarge);
        }
        self.check()?;
        let mut b = Vec::with_capacity(len as usize);
        b.extend(DISPLAY_MAGIC);
        for n in [self.flags(), self.positions.len() as u32, self.triangles.len() as u32] {
            b.extend(n.to_le_bytes());
        }
        b.extend(self.positions.iter().flatten().flat_map(|c| c.to_le_bytes()));
        b.extend(self.normals.iter().flatten().flat_map(|c| c.to_le_bytes()));
        b.extend(self.uv.iter().flatten().flat_map(|c| c.to_le_bytes()));
        b.extend(self.tangents.iter().flatten().flat_map(|c| c.to_le_bytes()));
        b.extend(self.colours.iter().flatten());
        b.extend(self.triangles.iter().flatten().flat_map(|i| i.to_le_bytes()));
        Ok(b)
    }

    /// Reads a file. Nothing is set aside for a mesh before its length is known to match its counts.
    pub fn read(bytes: &[u8]) -> Result<DisplayMesh, MeshError> {
        if bytes.len() > MAX_BYTES {
            return Err(MeshError::TooLarge);
        }
        if !bytes.starts_with(&DISPLAY_MAGIC) {
            return Err(MeshError::NotDisplayMesh);
        }
        let Some((header, mut rest)) = bytes.split_at_checked(HEADER) else { return Err(MeshError::BadLength) };
        let word = |at: usize| u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
        let (flags, vertices, triangles) = (word(4), word(8), word(12));
        if flags & !(HAS_UV | HAS_TANGENTS | HAS_COLOURS) != 0 {
            return Err(MeshError::Newer);
        }
        if length(flags, vertices.into(), triangles.into()) != bytes.len() as u64 {
            return Err(MeshError::BadLength);
        }
        let n = |flag| if flags & flag != 0 { vertices as usize } else { 0 };
        let mesh = DisplayMesh {
            positions: take(&mut rest, vertices as usize, f32::from_le_bytes),
            normals: take(&mut rest, vertices as usize, f32::from_le_bytes),
            uv: take(&mut rest, n(HAS_UV), f32::from_le_bytes),
            tangents: take(&mut rest, n(HAS_TANGENTS), f32::from_le_bytes),
            colours: take::<_, 1>(&mut rest, n(HAS_COLOURS), |c| c).into_iter().map(|[c]| c).collect(),
            triangles: take(&mut rest, triangles as usize, u32::from_le_bytes),
        };
        mesh.check()?;
        Ok(mesh)
    }

    /// The radius of the smallest sphere round the object's origin that holds every vertex.
    pub fn radius(&self) -> f32 {
        self.positions.iter().map(|p| p.iter().map(|c| c * c).sum::<f32>()).fold(0.0, f32::max).sqrt()
    }

    /// Half the size of the smallest box round the object's origin that holds every vertex: a renderer's size.
    pub fn half_extents(&self) -> [f32; 3] {
        self.positions.iter().fold([0.0; 3], |h, p| std::array::from_fn(|k| h[k].max(p[k].abs())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad(uv: bool, tangents: bool, colours: bool) -> DisplayMesh {
        let positions = vec![[-1.0, -2.0, 0.0], [1.0, -2.0, 0.0], [1.0, 2.0, 0.5], [-1.0, 2.0, 0.0]];
        DisplayMesh {
            normals: vec![[0.0, 0.0, 1.0]; 4],
            uv: if uv { vec![[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]] } else { vec![] },
            tangents: if tangents { vec![[1.0, 0.0, 0.0, -1.0]; 4] } else { vec![] },
            colours: if colours { vec![[1, 2, 3, 4], [5, 6, 7, 8], [9, 10, 11, 12], [255; 4]] } else { vec![] },
            triangles: vec![[0, 1, 2], [0, 2, 3]],
            positions,
        }
    }

    #[test]
    fn a_mesh_reads_back_as_written_with_any_of_its_optional_lists() {
        for k in 0..8 {
            let m = quad(k & 1 != 0, k & 2 != 0, k & 4 != 0);
            let b = m.to_bytes().expect("writes");
            assert_eq!(b.len() as u64, m.byte_len());
            assert_eq!(Kind::of(&b), Some(Kind::Display));
            assert_eq!(DisplayMesh::read(&b).expect("reads"), m, "lists {k:03b}");
        }
    }

    /// Homes hold these bytes: a change of layout needs a new magic, never a new reading of this one.
    #[test]
    fn the_layout_is_fixed() {
        let b = quad(true, true, true).to_bytes().expect("writes");
        assert_eq!(b[..16], *b"PED1\x0d\0\0\0\x04\0\0\0\x02\0\0\0");
        let f = |at: usize| f32::from_le_bytes(b[at..at + 4].try_into().expect("four bytes"));
        assert_eq!(f(16 + 4), -2.0, "the first position's y");
        assert_eq!(f(64 + 8), 1.0, "the first normal's z");
        assert_eq!(f(112 + 4), 1.0, "the first texture coordinate's v");
        assert_eq!(f(144 + 12), -1.0, "the first tangent's sign");
        assert_eq!(b[208..212], [1, 2, 3, 4], "the first colour");
        assert_eq!(b[224..228], [0; 4], "the first triangle");
        assert_eq!(b.len(), 224 + 24);
    }

    #[test]
    fn a_bad_file_is_refused_with_its_reason() {
        let good = quad(true, false, false).to_bytes().expect("writes");
        assert_eq!(DisplayMesh::read(b"PEM1"), Err(MeshError::NotDisplayMesh));
        assert_eq!(DisplayMesh::read(b"PED1\0\0"), Err(MeshError::BadLength));
        assert_eq!(DisplayMesh::read(&good[..good.len() - 1]), Err(MeshError::BadLength));
        assert_eq!(DisplayMesh::read(&[&good[..], &[0]].concat()), Err(MeshError::BadLength));
        assert_eq!(DisplayMesh::read(&vec![0; MAX_BYTES + 1]), Err(MeshError::TooLarge));
        // Counts that claim far more than is there are refused by the length, before anything is set aside for them.
        let mut huge = good.clone();
        huge[8..16].fill(0xff);
        assert_eq!(DisplayMesh::read(&huge), Err(MeshError::BadLength));
        for flag in [1 << 1, 1 << 4, 1 << 31] {
            let mut newer = good.clone();
            newer[4..8].copy_from_slice(&(HAS_UV | flag).to_le_bytes());
            assert_eq!(DisplayMesh::read(&newer), Err(MeshError::Newer), "flag {flag:#x}");
        }
        let mut index = good.clone();
        let at = index.len() - 4;
        index[at] = 4;
        assert_eq!(DisplayMesh::read(&index), Err(MeshError::IndexOutOfRange));
        let mut nan = good.clone();
        nan[16..20].copy_from_slice(&f32::NAN.to_le_bytes());
        assert_eq!(DisplayMesh::read(&nan), Err(MeshError::BadPosition));
    }

    #[test]
    fn a_mesh_that_breaks_a_rule_is_not_written() {
        let with = |f: fn(&mut DisplayMesh)| {
            let mut m = quad(true, true, true);
            f(&mut m);
            m.to_bytes().expect_err("refused")
        };
        assert_eq!(with(|m| m.positions[1][2] = 2.0 * MAX_COORD), MeshError::BadPosition);
        assert_eq!(with(|m| m.normals[2] = [0.0; 3]), MeshError::BadDirection);
        assert_eq!(with(|m| m.normals[2][0] = f32::NAN), MeshError::BadDirection);
        assert_eq!(with(|m| m.tangents[0][3] = 0.0), MeshError::BadDirection);
        assert_eq!(with(|m| m.uv[3][0] = f32::INFINITY), MeshError::BadCoordinates);
        assert_eq!(with(|m| m.colours.truncate(3)), MeshError::BadLength);
        assert_eq!(with(|m| m.triangles.clear()), MeshError::Empty);
        assert_eq!(with(|m| m.triangles = vec![[0; 3]; MAX_BYTES / 12]), MeshError::TooLarge);
    }

    #[test]
    fn other_mesh_files_are_told_apart() {
        assert_eq!(Kind::of(b"PEM1..."), Some(Kind::Collision));
        assert_eq!(Kind::of(b"PEH1..."), Some(Kind::Hull));
        assert_eq!(Kind::of(b"\x89PNG"), None);
        assert_eq!(Kind::of(b"PE"), None);
    }

    #[test]
    fn its_size_is_measured_from_the_object_s_origin() {
        let m = quad(false, false, false);
        assert_eq!(m.half_extents(), [1.0, 2.0, 0.5]);
        assert!((m.radius() - 5.25f32.sqrt()).abs() < 1e-6);
    }
}
