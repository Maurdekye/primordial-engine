//! The game's physics default (user: "everything is physics enabled by default in the game (can still
//! be turned off explicitly)"; rulings @coordinator-opus, api.md 5.3).
//!
//! One policy, called by the two places that make objects for a person or a script: pe-api, for every create through
//! the API (MCP, pe-app's panels), and pe-logic's command buffer, for a script's plain create. It is never called
//! when an entry is applied: the bodies it decides are rows written into the entry, so every machine, a replay and a
//! raw transaction all see exactly what the author's machine wrote. pe-world itself stays a store of what it is given.
//!
//! The rules, over the objects one call makes (a forest: each made object's parent is made in the same call, or
//! already exists):
//! - A made object that gets no Body of its own and has no Body above it, but has a Shape, or made descendants with
//!   shapes that would join it, gets the default body, and those parts join its compound. So a model made of parts in
//!   one call is one body; objects made by separate calls are separate bodies.
//! - The default is [`Body::DYNAMIC_DEFAULT`], or [`Body::STATIC_DEFAULT`] when a shape that would join it is a mesh
//!   (a mesh has no mass, and never collides with another mesh).
//! - A Body above (made in the call, or existing) takes in the shapes below it, so nothing below gets one by default;
//!   under a static body, that compound stays static.
//! - An object whose author turned physics off ([`Said::Off`], `"Body": null`) gets none, and its shape isn't counted
//!   for the objects above. With no body above, its made children decide for themselves. If a body above would
//!   still take in its shape, that contradicts the author, and the call is refused ([`Conflict`]).
//! - An object kept as copied ([`Said::Kept`]: a template's copy, which carries the template's own rows) gets none.

use crate::components::{Body, shape_kind};

/// What the author said about one made object's physics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    /// Nothing: the default decides.
    Unsaid,
    /// It has a Body (given in the create, or added in the same call).
    Given,
    /// `"Body": null`: no Body.
    Off,
    /// Its rows are a copy's (a template's), kept as they are, with no Body.
    Kept,
}

/// One object a call makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Made {
    /// Its parent, when the same call makes it: an index into the same slice.
    pub parent: Option<usize>,
    /// For an object whose parent exists already (`parent` is `None`): whether that parent, or an object above it,
    /// has a Body. Ignored otherwise.
    pub covered: bool,
    /// Its Shape's kind, if it has one.
    pub shape: Option<u32>,
    pub said: Said,
}

/// An object whose author turned physics off has a shape that a body above it would take in. `body` is the made
/// object that gets the default body, or `None` when the body above exists already.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub off: usize,
    pub body: Option<usize>,
}

/// For each of `made`, the Body it gets by default, if any. A parent index that isn't an earlier or later entry of
/// `made`, or a cycle, is the caller's bug and panics: give each create's own parent, never a later move's, and
/// refer only to objects made earlier (pe-api's and pe-logic's rule).
pub fn bodies(made: &[Made]) -> Result<Vec<Option<Body>>, Conflict> {
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); made.len()];
    let mut roots = Vec::new();
    for (i, m) in made.iter().enumerate() {
        match m.parent {
            Some(p) => children[p].push(i),
            None => roots.push(i),
        }
    }
    // Post-order: whether each object's subtree holds a shape that would join a body on it, and whether one is a mesh.
    let order = preorder(&roots, &children);
    assert_eq!(order.len(), made.len(), "every made object hangs from a root");
    let mut free = vec![(false, false); made.len()];
    for &i in order.iter().rev() {
        if made[i].said != Said::Unsaid {
            continue;
        }
        let own = made[i].shape.map(|k| (true, k == shape_kind::MESH)).unwrap_or_default();
        free[i] = children[i].iter().fold(own, |(any, mesh), c| (any || free[*c].0, mesh || free[*c].1));
    }
    let mut out = vec![None; made.len()];
    // Each object with what is above it: the made object whose default body covers it, or the covering state.
    let mut stack: Vec<(usize, Cover)> =
        roots.iter().rev().map(|&r| (r, if made[r].covered { Cover::Existing } else { Cover::None })).collect();
    while let Some((i, cover)) = stack.pop() {
        let below = match (made[i].said, cover) {
            (Said::Given, _) => Cover::Given,
            (Said::Kept, c) => c,
            (Said::Off, c) => {
                if made[i].shape.is_some() && c != Cover::None {
                    let body = match c {
                        Cover::Default(j) => Some(j),
                        _ => None,
                    };
                    return Err(Conflict { off: i, body });
                }
                c
            }
            (Said::Unsaid, Cover::None) if free[i].0 => {
                out[i] = Some(if free[i].1 { Body::STATIC_DEFAULT } else { Body::DYNAMIC_DEFAULT });
                Cover::Default(i)
            }
            (Said::Unsaid, c) => c,
        };
        stack.extend(children[i].iter().rev().map(|&c| (c, below)));
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cover {
    None,
    Existing,
    Given,
    Default(usize),
}

fn preorder(roots: &[usize], children: &[Vec<usize>]) -> Vec<usize> {
    let mut out = Vec::with_capacity(children.len());
    let mut stack: Vec<usize> = roots.iter().rev().copied().collect();
    while let Some(i) = stack.pop() {
        out.push(i);
        stack.extend(children[i].iter().rev());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::shape_kind::{BOX, CAPSULE, HULL, MESH, SPHERE};

    fn m(parent: Option<usize>, shape: Option<u32>, said: Said) -> Made {
        Made { parent, covered: false, shape, said }
    }

    const DYN: Option<Body> = Some(Body::DYNAMIC_DEFAULT);
    const STAT: Option<Body> = Some(Body::STATIC_DEFAULT);

    #[test]
    fn a_shape_made_alone_is_dynamic_and_a_mesh_static() {
        for k in [BOX, SPHERE, CAPSULE, HULL] {
            assert_eq!(bodies(&[m(None, Some(k), Said::Unsaid)]), Ok(vec![DYN]), "kind {k}");
        }
        assert_eq!(bodies(&[m(None, Some(MESH), Said::Unsaid)]), Ok(vec![STAT]));
    }

    #[test]
    fn an_object_without_a_shape_gets_no_body() {
        assert_eq!(bodies(&[m(None, None, Said::Unsaid)]), Ok(vec![None]));
    }

    #[test]
    fn a_model_made_in_one_call_is_one_body_on_its_topmost_object() {
        // A folder, two parts under it, a part under a part.
        let made = [
            m(None, None, Said::Unsaid),
            m(Some(0), Some(BOX), Said::Unsaid),
            m(Some(0), Some(SPHERE), Said::Unsaid),
            m(Some(1), Some(CAPSULE), Said::Unsaid),
        ];
        assert_eq!(bodies(&made), Ok(vec![DYN, None, None, None]));
        // A mesh among the parts makes the compound static.
        let mut with_mesh = made;
        with_mesh[3].shape = Some(MESH);
        assert_eq!(bodies(&with_mesh), Ok(vec![STAT, None, None, None]));
    }

    #[test]
    fn a_body_above_takes_the_parts_in() {
        // Under an existing body (dynamic or static): nothing by default.
        let under = Made { covered: true, ..m(None, Some(BOX), Said::Unsaid) };
        assert_eq!(bodies(&[under]), Ok(vec![None]));
        // Under a body given in the same call.
        let made = [m(None, Some(BOX), Said::Given), m(Some(0), Some(SPHERE), Said::Unsaid)];
        assert_eq!(bodies(&made), Ok(vec![None, None]));
    }

    #[test]
    fn parts_with_their_own_bodies_leave_their_folder_without_one() {
        let made =
            [m(None, None, Said::Unsaid), m(Some(0), Some(BOX), Said::Given), m(Some(0), Some(BOX), Said::Given)];
        assert_eq!(bodies(&made), Ok(vec![None, None, None]));
        // One given, one not: the folder takes the other in.
        let made =
            [m(None, None, Said::Unsaid), m(Some(0), Some(BOX), Said::Given), m(Some(0), Some(BOX), Said::Unsaid)];
        assert_eq!(bodies(&made), Ok(vec![DYN, None, None]));
    }

    #[test]
    fn physics_off_gets_no_body_and_its_children_decide_for_themselves() {
        assert_eq!(bodies(&[m(None, Some(BOX), Said::Off)]), Ok(vec![None]));
        let made = [m(None, None, Said::Off), m(Some(0), Some(BOX), Said::Unsaid), m(Some(0), Some(BOX), Said::Unsaid)];
        assert_eq!(bodies(&made), Ok(vec![None, DYN, DYN]));
    }

    #[test]
    fn a_shape_turned_off_under_a_body_is_refused() {
        // The folder would get a body for its box, and take in the shape its author turned off.
        let made = [m(None, None, Said::Unsaid), m(Some(0), Some(BOX), Said::Unsaid), m(Some(0), Some(BOX), Said::Off)];
        assert_eq!(bodies(&made), Err(Conflict { off: 2, body: Some(0) }));
        // Under an existing body.
        let under = Made { covered: true, ..m(None, Some(BOX), Said::Off) };
        assert_eq!(bodies(&[under]), Err(Conflict { off: 0, body: None }));
        // Without a shape it is no contradiction.
        let under = Made { covered: true, ..m(None, None, Said::Off) };
        assert_eq!(bodies(&[under]), Ok(vec![None]));
    }

    #[test]
    fn a_kept_copy_gets_nothing_and_isn_t_counted_for_the_objects_above() {
        let made = [m(None, None, Said::Unsaid), m(Some(0), Some(BOX), Said::Kept)];
        assert_eq!(bodies(&made), Ok(vec![None, None]));
    }

    #[test]
    fn separate_roots_are_separate_bodies_in_any_order() {
        let made =
            [m(Some(2), Some(BOX), Said::Unsaid), m(None, Some(SPHERE), Said::Unsaid), m(None, None, Said::Unsaid)];
        assert_eq!(bodies(&made), Ok(vec![None, DYN, DYN]));
    }

    #[test]
    fn the_defaults_fill_by_kind() {
        use crate::components::body_kind::{DYNAMIC, KINEMATIC, STATIC};
        assert_eq!(Body::default_of(STATIC), Body::STATIC_DEFAULT);
        assert_eq!(Body::default_of(DYNAMIC), Body::DYNAMIC_DEFAULT);
        assert_eq!(Body::default_of(KINEMATIC), Body { kind: KINEMATIC, ..Body::DYNAMIC_DEFAULT });
        assert_eq!((Body::STATIC_DEFAULT.grabbable, Body::STATIC_DEFAULT.gravity_scale), (0, 0.0));
    }

    /// The presets' bytes don't move (@world-model): the constants equal the literals they replaced.
    #[test]
    fn the_constants_equal_the_preset_literals_they_replaced() {
        use crate::components::body_kind;
        let dynamic = Body {
            kind: body_kind::DYNAMIC,
            friction: 0.6,
            linear_damping: 0.1,
            angular_damping: 0.3,
            rolling_resistance: 0.05,
            gravity_scale: 1.0,
            may_sleep: 1,
            grabbable: 1,
            ..Body::default()
        };
        assert_eq!(bytemuck::bytes_of(&dynamic), bytemuck::bytes_of(&Body::DYNAMIC_DEFAULT));
        let fixed = Body { kind: body_kind::STATIC, friction: 0.6, ..Body::default() };
        assert_eq!(bytemuck::bytes_of(&fixed), bytemuck::bytes_of(&Body::STATIC_DEFAULT));
        assert_eq!(crate::components::Shape::DEFAULT_DENSITY.to_bits(), 300.0f32.to_bits());
    }
}
