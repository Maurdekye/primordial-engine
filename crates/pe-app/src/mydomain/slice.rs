//! The domain browsing services' globe slice (phase 2; app.md 4.1g): the shapes of a domain near a focus point, as
//! simple primitives for the armillary's wireframe globe (@astra-63's menu/armillary), each naming the entry of the
//! same [`super::index::View`] that a pick on it means.
//!
//! - **Axes and units** (@astra-63): the domain's own axes, metres relative to the focus, `xyzw` rotation, scale
//!   applied once by the drawer (`focus + pos + rot * (scale * local)`). The menu turns and clips the globe itself, so
//!   turning in place needs no new slice; only a new focus or radius does.
//! - **What a pick means:** a shape belongs to the listed object it is part of (a chair's leg to the chair). The
//!   ground is drawn and never picked (@coordinator-opus's ruling (b)): a running home's scenery, and the pieces of
//!   the courtyard, which is saved content; the courtyard is still on the list.
//! - **Markers:** an object with no shape, and every root of a browsed domain, is a marker. A folder with no shape of
//!   its own is seen by what it holds, and by its own marker only while it is selected.

use pe_sim::WorldTransform;
use pe_world::components::shape_kind;

use super::index::Entry;

/// The most wires one slice holds, the nearest first; past it, [`Slice::cut`] counts the rest.
pub const MAX_WIRES: usize = 512;
/// The radius [`focus_on`] frames a small object with, and the most it frames a large one with, in metres.
pub const FOCUS_RADIUS: [f64; 2] = [1.5, 16.0];

/// A primitive about its own origin, in its own (unscaled) metres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Prim {
    Box {
        half: [f32; 3],
    },
    Sphere {
        r: f32,
    },
    /// The segment runs `half_h` each way along the local y axis.
    Capsule {
        r: f32,
        half_h: f32,
    },
    /// A mesh or a hull, as its bounding box.
    Bounds {
        half: [f32; 3],
    },
    /// A point: an object with no shape, or whose shape isn't known here.
    Marker,
}

/// One shape of a domain, as a [`View`](super::index::View) keeps it: where it is from the domain's origin, the ball
/// that holds it, and whose it is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Piece {
    pub prim: Prim,
    pub at: [f64; 3],
    pub rot: [f32; 4],
    pub scale: [f32; 3],
    /// The radius about `at` that holds it.
    pub r: f64,
    /// The entry a pick on it means; `None` for the ground.
    pub entry: Option<usize>,
}

impl Piece {
    /// The shape `kind`, `size` (`pe_world::components::Shape`) of an object at `t`, which is `at` from the origin.
    pub fn shape(kind: u32, size: [f32; 3], at: [f64; 3], t: &WorldTransform, entry: Option<usize>) -> Piece {
        let [x, y, z] = size;
        let (prim, reach) = match kind {
            shape_kind::SPHERE => (Prim::Sphere { r: x }, f64::from(x)),
            shape_kind::CAPSULE => (Prim::Capsule { r: x, half_h: y }, f64::from(x) + f64::from(y)),
            k => {
                let reach = size.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>().sqrt();
                let half = [x, y, z];
                (if k == shape_kind::BOX { Prim::Box { half } } else { Prim::Bounds { half } }, reach)
            }
        };
        let most = t.scale.iter().map(|s| f64::from(s.abs())).fold(0.0, f64::max);
        Piece { prim, at, rot: t.rot, scale: t.scale, r: reach * most, entry }
    }

    pub fn marker(at: [f64; 3], entry: usize) -> Piece {
        Piece { prim: Prim::Marker, at, rot: [0.0, 0.0, 0.0, 1.0], scale: [1.0; 3], r: 0.0, entry: Some(entry) }
    }
}

/// One primitive of a slice.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wire {
    pub prim: Prim,
    /// Its origin relative to the slice's focus, in metres, in the domain's axes.
    pub pos: [f32; 3],
    /// `[x, y, z, w]`.
    pub rot: [f32; 4],
    pub scale: [f32; 3],
    /// The index in the view's entries of the object a pick on it means; `None` for the ground, which isn't picked.
    pub entry: Option<usize>,
}

/// The shapes of a domain that reach into a sphere.
#[derive(Clone, Debug, PartialEq)]
pub struct Slice {
    pub focus: [f64; 3],
    pub radius: f64,
    /// The nearest first, up to [`MAX_WIRES`] and the selected entry's marker.
    pub wires: Vec<Wire>,
    /// How many shapes in the sphere were left out.
    pub cut: usize,
}

fn apart(a: [f64; 3], b: [f64; 3]) -> f64 {
    a.iter().zip(b).map(|(x, y)| (x - y).powi(2)).sum::<f64>().sqrt()
}

/// The slice of `pieces` within `radius` of `focus`. `selected`, an entry, always has a wire in it: a marker at its
/// centre when none of its shapes made the cut.
pub(crate) fn slice(
    pieces: &[Piece],
    entries: &[Entry],
    focus: [f64; 3],
    radius: f64,
    selected: Option<usize>,
) -> Slice {
    // How far each shape's ball is from the focus: 0 for one that holds it.
    let mut near: Vec<(f64, usize)> = (pieces.iter().enumerate())
        .map(|(i, p)| ((apart(p.at, focus) - p.r).max(0.0), i))
        .filter(|(d, _)| *d <= radius)
        .collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let cut = near.len().saturating_sub(MAX_WIRES);
    near.truncate(MAX_WIRES);
    let wire = |p: &Piece| Wire {
        prim: p.prim,
        pos: [0, 1, 2].map(|k| (p.at[k] - focus[k]) as f32),
        rot: p.rot,
        scale: p.scale,
        entry: p.entry,
    };
    let mut wires: Vec<Wire> = near.iter().map(|&(_, i)| wire(&pieces[i])).collect();
    if let Some((i, e)) = selected.and_then(|i| Some((i, entries.get(i)?)))
        && !wires.iter().any(|w| w.entry == Some(i))
    {
        wires.push(wire(&Piece::marker(e.centre, i)));
    }
    Slice { focus, radius, wires, cut }
}

/// Where the globe looks to show `e`: the centre of its shapes, and a radius that frames it with some of what is
/// around it.
pub fn focus_on(e: &Entry) -> ([f64; 3], f64) {
    (e.centre, (3.0 * e.radius).clamp(FOCUS_RADIUS[0], FOCUS_RADIUS[1]))
}

#[cfg(test)]
mod tests {
    use super::super::Key;
    use super::super::index::{Domain, Rev, View, content_entries};
    use super::*;
    use pe_world::test_util::shelves;

    fn shelves_view() -> View {
        View::new(Domain::Home, Rev::Builtins, content_entries(&shelves(), &Key::Saved, &|_, _| Ok(())), None)
    }

    /// Every shape near the focus is there once, relative to it, and names the listed object it is part of: a group's
    /// parts the group, a folder's content itself. What is out of reach isn't there; what reaches in is.
    #[test]
    fn a_slice_holds_the_shapes_that_reach_into_it_each_naming_its_listed_object() {
        let v = shelves_view();
        let names =
            |s: &Slice| -> Vec<&str> { s.wires.iter().map(|w| v.entries()[w.entry.unwrap()].name.as_str()).collect() };
        let all = v.slice([0.0; 3], 100.0, None);
        let mut seen = names(&all);
        seen.sort_unstable();
        assert_eq!(
            seen,
            ["Blue iris", "Brass compass", "Garden lantern", "Reading chair", "Reading chair"],
            "five shapes: the folders have none of their own"
        );
        // Focused on the compass (at 6, 0.5, 0), 1 m about it: the iris, 2.3 m off, isn't there.
        let (focus, r) = focus_on(&v.entries()[2]);
        assert_eq!((focus, r), ([6.0, 0.5, 0.0], 1.5), "a small object is framed with its surroundings");
        let near = v.slice(focus, 1.0, None);
        assert_eq!(names(&near), ["Brass compass"]);
        assert_eq!(near.wires[0].pos, [0.0; 3], "relative to the focus");
        assert_eq!(near.wires[0].prim, Prim::Sphere { r: 0.1 });
        // The lantern's half-metre box, centred 2 m off, reaches a 1.5 m sphere's edge and is drawn.
        assert_eq!(names(&v.slice([1.0, 0.0, 0.0], 1.5, None)), ["Garden lantern"]);
        assert!(v.slice([1.0, 0.0, 0.0], 1.0, None).wires.is_empty());
        // A large group is framed about its shapes, not its origin.
        let chair = &v.entries()[5];
        assert!(focus_on(chair).0[1] > 0.5 && focus_on(chair).1 > 1.5, "{chair:?}");
    }

    /// The wires stop at the cap, the nearest kept; the selected entry is always there, as a marker if its shapes
    /// were cut or lie outside.
    #[test]
    fn past_the_cap_the_nearest_stay_and_the_selected_one_is_always_there() {
        let v = shelves_view();
        let far = v.slice([1.0, 0.0, 2.0], 0.1, Some(4));
        assert_eq!(far.wires.len(), 2, "the lantern it is in, and the selected iris: {far:?}");
        assert_eq!((far.wires[1].prim, far.wires[1].entry), (Prim::Marker, Some(4)));
        let on = v.slice(v.entries()[4].centre, 0.1, Some(4));
        assert!(on.wires.iter().filter(|w| w.entry == Some(4)).all(|w| w.prim != Prim::Marker), "{on:?}");
        let many: Vec<Piece> =
            (0..MAX_WIRES + 10).rev().map(|i| Piece::marker([i as f64 * 0.001, 0.0, 0.0], 0)).collect();
        let s = slice(&many, v.entries(), [0.0; 3], 10.0, None);
        assert_eq!((s.wires.len(), s.cut), (MAX_WIRES, 10));
        assert!(s.wires.iter().all(|w| w.pos[0] < 0.001 * MAX_WIRES as f32), "the nearest");
        assert_eq!(s.wires[0].pos[0], 0.0);
    }

    /// (@coordinator-opus's ruling (b)) The courtyard's pieces are drawn and aren't picked; the courtyard is still on
    /// the list, and its dawn ambience, which has no shape, is a marker.
    #[test]
    fn the_courtyard_is_drawn_and_not_picked() {
        let c = pe_world::preset::courtyard::courtyard();
        let v = View::new(Domain::Home, Rev::Builtins, content_entries(&c, &Key::Saved, &|_, _| Ok(())), None);
        assert!(v.entries().iter().any(|e| e.name == pe_world::preset::courtyard::ROOT));
        let s = v.slice([0.0; 3], 500.0, None);
        let ground = s.wires.iter().filter(|w| w.entry.is_none()).count();
        assert!(ground >= 64, "the pieces are drawn: {ground}");
        for w in s.wires.iter().filter(|w| w.entry.is_some()) {
            assert_eq!(w.prim, Prim::Marker, "only the shapeless are picked here: {w:?}");
        }
        let dawn = v.search(pe_world::preset::courtyard::AMBIENCE)[0];
        assert!(s.wires.iter().any(|w| w.entry == Some(dawn)));
    }
}
