//! Units baked into metres (ruling D3, @coordinator-opus). An `.obj` has no units: it is read as
//! metres, the import card offers m, cm, mm and in, and a size that looks wrong gets a guess shown beside the
//! choice, never applied by itself.
//!
//! Baking scales the vertices themselves, so the object's `Transform` scale stays 1. pe-physics refuses a mesh or
//! hull scale under 0.01 (world-model.md 3.2, the scale floor), so shrinking a centimetre model by scale would fail.
//! The baked mesh is also moved so its bounding box's base centre is the origin: it spawns resting on what it is
//! placed on.

use crate::obj::ObjMesh;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Unit {
    Metre,
    Centimetre,
    Millimetre,
    Inch,
}

impl Unit {
    pub const ALL: [Unit; 4] = [Unit::Metre, Unit::Centimetre, Unit::Millimetre, Unit::Inch];

    /// Metres per unit.
    pub fn metres(self) -> f32 {
        match self {
            Unit::Metre => 1.0,
            Unit::Centimetre => 0.01,
            Unit::Millimetre => 0.001,
            Unit::Inch => 0.0254,
        }
    }

    /// The card's short label.
    pub fn label(self) -> &'static str {
        match self {
            Unit::Metre => "m",
            Unit::Centimetre => "cm",
            Unit::Millimetre => "mm",
            Unit::Inch => "in",
        }
    }
}

/// The largest side, in metres, past which the card suggests a smaller unit.
pub const LARGE_SIDE_M: f32 = 20.0;
/// The largest side, in metres, under which the card suggests a larger unit.
pub const SMALL_SIDE_M: f32 = 0.02;

/// The axis-aligned bounds of a mesh's vertices.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl Bounds {
    pub fn of(points: &[[f32; 3]]) -> Option<Bounds> {
        let (first, rest) = points.split_first()?;
        let mut b = Bounds { min: *first, max: *first };
        for p in rest {
            for (a, &v) in p.iter().enumerate() {
                b.min[a] = b.min[a].min(v);
                b.max[a] = b.max[a].max(v);
            }
        }
        Some(b)
    }

    pub fn size(&self) -> [f32; 3] {
        [self.max[0] - self.min[0], self.max[1] - self.min[1], self.max[2] - self.min[2]]
    }

    pub fn largest_side(&self) -> f32 {
        let s = self.size();
        s[0].max(s[1]).max(s[2])
    }
}

/// The unit a size suggests when it looks wrong in `unit`: the one that brings the largest side closest to a
/// metre, if `unit` leaves it outside [`SMALL_SIDE_M`]..[`LARGE_SIDE_M`] and another doesn't.
pub fn guess(bounds: &Bounds, unit: Unit) -> Option<Unit> {
    let side = |u: Unit| bounds.largest_side() * u.metres();
    let ok = |s: f32| (SMALL_SIDE_M..=LARGE_SIDE_M).contains(&s);
    if ok(side(unit)) || bounds.largest_side() <= 0.0 {
        return None;
    }
    Unit::ALL
        .into_iter()
        .filter(|&u| u != unit && ok(side(u)))
        .min_by(|&a, &b| side(a).ln().abs().total_cmp(&side(b).ln().abs()))
}

/// A mesh in metres, its bounding box's base centre at the origin (y is up, as in the engine and most exporters).
#[derive(Clone, Debug, PartialEq)]
pub struct Baked {
    pub vertices: Vec<[f32; 3]>,
    pub triangles: Vec<[u32; 3]>,
    /// The baked bounds, in metres.
    pub bounds: Bounds,
    /// Where the file's origin went, in metres: `baked = file * unit + offset`.
    pub offset: [f32; 3],
}

/// Scales `mesh` into metres and centres it. Every vertex is used (ones no triangle names included), so the
/// bounds are the file's.
pub fn bake(mesh: &ObjMesh, unit: Unit) -> Option<Baked> {
    // In f64: a small mesh far from the file's origin keeps its shape, and no sum overflows.
    let k = f64::from(unit.metres());
    let b = Bounds::of(&mesh.vertices)?;
    let (min, max) = (b.min.map(f64::from), b.max.map(f64::from));
    let origin = [(min[0] + max[0]) * 0.5, min[1], (min[2] + max[2]) * 0.5];
    let vertices: Vec<[f32; 3]> =
        mesh.vertices.iter().map(|p| [0, 1, 2].map(|a| ((f64::from(p[a]) - origin[a]) * k) as f32)).collect();
    let bounds = Bounds::of(&vertices)?;
    let offset = origin.map(|o| (-o * k) as f32);
    Some(Baked { vertices, triangles: mesh.triangles.clone(), bounds, offset })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::obj::{ObjLimits, parse};

    fn mesh(side: f32) -> ObjMesh {
        let s = format!("v 0 0 0\nv {side} 0 0\nv 0 {side} 0\nv 0 0 {side}\nf 1 2 3\nf 1 3 4\n");
        parse(s.as_bytes(), &ObjLimits::default()).unwrap()
    }

    #[test]
    fn baking_scales_into_metres_and_rests_the_base_on_the_origin() {
        let b = bake(&mesh(50.0), Unit::Centimetre).unwrap();
        assert_eq!(b.bounds.min, [-0.25, 0.0, -0.25]);
        assert_eq!(b.bounds.max, [0.25, 0.5, 0.25]);
        assert_eq!(b.offset, [-0.25, 0.0, -0.25]);
        assert_eq!(b.triangles.len(), 2);
    }

    /// Coordinates near f32's end are refused by the reader; the largest it takes bake to finite numbers.
    #[test]
    fn huge_coordinates_are_refused_or_bake_to_finite_numbers() {
        let read = |x: &str| {
            let s = format!("v {x} 0 0\nv {x} 1 0\nv -{x} 0 1\nv {x} 1 1\nf 1 2 3\nf 1 3 4\n");
            parse(s.as_bytes(), &ObjLimits::default())
        };
        assert!(read("2e38").is_err() && read("inf").is_err() && read("nan").is_err());
        let b = bake(&read("1e12").unwrap(), Unit::Metre).unwrap();
        assert!(b.vertices.iter().flatten().chain(&b.offset).chain(&b.bounds.size()).all(|c| c.is_finite()), "{b:?}");
        // Baked by hand past the reader: still finite or refused by the collider, never a NaN in a blob.
        let mut far = mesh(1.0);
        far.vertices = vec![[2e38, 0.0, 0.0], [2e38, 1.0, 0.0], [2e38, 0.0, 1.0]];
        assert_eq!(bake(&far, Unit::Metre).unwrap().bounds.max, [0.0, 1.0, 0.5]);
    }

    #[test]
    fn a_size_that_looks_wrong_gets_a_guess_and_a_plausible_one_none() {
        let side = |s: f32| Bounds { min: [0.0; 3], max: [s, 0.0, 0.0] };
        assert_eq!(guess(&side(1.5), Unit::Metre), None);
        assert_eq!(guess(&side(150.0), Unit::Metre), Some(Unit::Centimetre));
        assert_eq!(guess(&side(1500.0), Unit::Metre), Some(Unit::Millimetre));
        assert_eq!(guess(&side(150.0), Unit::Centimetre), None);
        assert_eq!(guess(&side(0.5), Unit::Centimetre), Some(Unit::Metre));
        assert_eq!(guess(&side(0.0), Unit::Metre), None);
        // Nothing in range: no guess rather than a wrong one.
        assert_eq!(guess(&side(1.0e9), Unit::Metre), None);
    }
}
