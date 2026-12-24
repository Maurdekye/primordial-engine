//! Objects saved before renderers, materials and colliders were components of their own (world-model.md 3.2b), turned into
//! what they are now. Every read of content goes through here ([`crate::content::Content::decode`]), so nothing past it
//! meets an old row, and a home from any version opens looking, weighing and colliding as it did.
//!
//! | Old | New |
//! |---|---|
//! | `Shape` | a `Collider`; with an `Appearance` beside it, a `Renderer` of the same mesh and size too |
//! | `Appearance` | a `Material`, solid and one-sided as everything was drawn, and its `Standard` |
//! | the old `Body` | `Body`, switched on, with its shapes' density |
//! | the old `File` | `File`, its card on unless a picture on the same object showed it |
//! | `Picture` | a child with a flat `Renderer` and a cutout material of its own |
//!
//! The result always passes the edit path's checks for the new rows: an old row may hold what a new one may not.

use std::collections::BTreeMap;

use pe_core::ObjectId;
use pe_sim::{Component, ComponentId, Transform};

use crate::components::old::{self, Appearance, Body, Picture, Shape, picture_flags};
use crate::components::{
    BlobRef, BuiltinMesh, Collider, File, Material, Name, Renderer, RigidBody, Standard, blend, body_kind, shape_kind,
};
use crate::content::{Content, Item, Rows, at_item, each_row, item_at};
use crate::links::relink;

/// How far a converted picture stands off its box, metres, so the two never flicker through each other: as it was drawn.
const STAND_OFF: f32 = 0.0005;
/// The roughness pictures were drawn with.
const PICTURE_ROUGHNESS: f32 = 0.9;
/// The name of the child a picture becomes.
const PICTURE_NAME: &str = "Picture";

/// The components only old content holds.
const OLD: [ComponentId; 5] = old::IDS;

fn was<T: Component>(it: &Item) -> Option<T> {
    it.rows.iter().find(|r| r.0 == T::ID).and_then(|r| bytemuck::try_pod_read_unaligned(&r.1).ok())
}

fn put<T: Component>(rows: &mut Vec<(ComponentId, Vec<u8>)>, row: &T) {
    rows.push((T::ID, bytemuck::bytes_of(row).to_vec()));
}

/// `v`, or `or` in place of a number that isn't one; counted in `fixed`.
fn finite<const N: usize>(v: [f32; N], or: [f32; N], fixed: &mut bool) -> [f32; N] {
    std::array::from_fn(|k| {
        if v[k].is_finite() {
            v[k]
        } else {
            *fixed = true;
            or[k]
        }
    })
}

/// `c` with every old row converted, and how many objects held something no new row may, put right on the way.
pub(crate) fn convert(mut c: Content) -> Content {
    if !c.items.iter().flat_map(|it| &it.rows).any(|r| OLD.contains(&r.0)) {
        return c;
    }
    let items = std::mem::take(&mut c.items);
    let density = densities(&items);
    let mut out = c;
    let (ids, makers) = (std::mem::take(&mut out.ids), std::mem::take(&mut out.makers));
    // A file with old rows is from before these two. Had it places, the items' order would say the same.
    out.places.clear();
    out.made.clear();
    // A picture's child goes after its top-level object's own items, so the items after it move up.
    let mut now: Vec<u32> = Vec::with_capacity(items.len());
    let mut children: Vec<(usize, Rows)> = Vec::new();
    let flush = |out: &mut Content, now: &[u32], children: &mut Vec<(usize, Rows)>| {
        for (i, rows) in children.drain(..) {
            // Whoever made the picture made it, so a guest's stays theirs to change and to delete.
            out.makers.extend(makers.get(&(i as u32)).map(|m| (out.items.len() as u32, *m)));
            out.items.push(Item { parent: Some(now[i]), rows });
        }
    };
    for (i, it) in items.iter().enumerate() {
        if it.parent.is_none() {
            flush(&mut out, &now, &mut children);
        }
        now.push(out.items.len() as u32);
        let mut rows: Vec<_> = it.rows.iter().filter(|r| !OLD.contains(&r.0)).cloned().collect();
        let mut fixed = false;
        let (shape, look) = (was::<Shape>(it), was::<Appearance>(it));
        let known = shape.filter(|s| (shape_kind::BOX..=shape_kind::HULL).contains(&s.kind));
        // One of a kind no build knew was neither solid nor drawn.
        fixed |= shape.is_some() && known.is_none();
        if let Some(s) = known {
            let size = finite(s.size, [0.0; 3], &mut fixed);
            let [own] = finite([s.density], [RigidBody::DEFAULT_DENSITY], &mut fixed);
            // It weighs what its body says, unless it said otherwise or has no body to say so.
            let own_density = u8::from(density[i].is_none_or(|b| b.to_bits() != own.to_bits()));
            put(
                &mut rows,
                &Collider { mesh: s.mesh, kind: s.kind, size, density: own, own_density, ..Collider::default() },
            );
            if look.is_some() {
                let mesh = BuiltinMesh::of_shape(s.kind).map_or(s.mesh, BuiltinMesh::blob);
                put(&mut rows, &Renderer { mesh, size, ..Renderer::default() });
            }
        }
        if let Some(a) = look {
            let usual = Standard::default();
            let [roughness, metalness] =
                finite([a.roughness, a.metalness], [usual.roughness, usual.metalness], &mut fixed);
            put(&mut rows, &Material::default());
            put(
                &mut rows,
                &Standard {
                    color: finite(a.base, usual.color, &mut fixed),
                    emissive: finite(a.emissive, usual.emissive, &mut fixed),
                    roughness,
                    metalness,
                    ..usual
                },
            );
        }
        let moves = was::<Body>(it);
        // One of a kind no build knew built nothing: its parts were not solid.
        fixed |= moves.is_some_and(|b| b.kind > body_kind::DYNAMIC);
        if let Some(b) = moves.filter(|b| b.kind <= body_kind::DYNAMIC) {
            put(&mut rows, &body(&b, density[i].unwrap_or(RigidBody::DEFAULT_DENSITY), &mut fixed));
        }
        // On one that drew nothing, the file's card showed.
        let shown = was::<Picture>(it).filter(Picture::drew);
        fixed |= shown.is_none() && was::<Picture>(it).is_some();
        if let Some(f) = was::<old::File>(it) {
            let card = u8::from(shown.is_none());
            put(&mut rows, &File { content: f.content, len: f.len, kind: f.kind, card, _pad: [0; 3] });
        }
        if let Some(p) = shown {
            // On a box it is on the front; on anything else, across the middle.
            let lift = known.filter(|s| s.kind == shape_kind::BOX).map_or(0.0, |s| s.size[2]);
            let [z] = finite([lift + STAND_OFF], [STAND_OFF], &mut fixed);
            children.push((i, picture(&mut out, &p, z)));
        }
        rows.sort_by_key(|r| r.0);
        out.items.push(Item { parent: it.parent.map(|p| now[p as usize]), rows });
        out.corrected += usize::from(fixed);
    }
    flush(&mut out, &now, &mut children);
    let to = |id: ObjectId| item_at(id).and_then(|i| now.get(i as usize)).map_or(ObjectId::NONE, |&i| at_item(i));
    for it in &mut out.items {
        each_row(&mut it.rows, |desc, row| relink(desc, row, to));
    }
    // Each keeps its maker and its id. A picture's child has no id yet, and gets one as the home opens.
    out.makers.extend(makers.iter().filter_map(|(&i, m)| Some((*now.get(i as usize)?, *m))));
    let mut moved = vec![ObjectId::NONE; out.items.len()];
    now.iter().zip(ids).for_each(|(&i, id)| moved[i as usize] = id);
    out.set_ids(moved);
    out.scripts.move_items(&now);
    // An old component's fields are nobody's own any more: its values are on the new ones.
    out.scripts.modes.retain(|k, _| !OLD.contains(&k.1));
    out
}

/// For each item, the density of the body it belongs to, its own or the nearest above it: that of the body's object's own
/// shape, or else of the first shape in the content that is part of it. `None` for an item with no body.
fn densities(items: &[Item]) -> Vec<Option<f32>> {
    let mut of: Vec<Option<usize>> = Vec::with_capacity(items.len());
    let mut found: BTreeMap<usize, f32> = BTreeMap::new();
    for (i, it) in items.iter().enumerate() {
        // Parents come first, so the body's own object is the first of its parts.
        let body = was::<Body>(it).map(|_| i).or_else(|| it.parent.and_then(|p| of[p as usize]));
        of.push(body);
        if let (Some(b), Some(s)) = (body, was::<Shape>(it)) {
            found.entry(b).or_insert(s.density);
        }
    }
    let usual = RigidBody::DEFAULT_DENSITY;
    let known = |b: usize| found.get(&b).copied().filter(|d| d.is_finite()).unwrap_or(usual);
    of.into_iter().map(|b| b.map(known)).collect()
}

fn body(b: &Body, density: f32, fixed: &mut bool) -> RigidBody {
    let usual = RigidBody::default_of(b.kind);
    let [friction, restitution, linear_damping, angular_damping, rolling_resistance, gravity_scale] = finite(
        [b.friction, b.restitution, b.linear_damping, b.angular_damping, b.rolling_resistance, b.gravity_scale],
        [
            usual.friction,
            usual.restitution,
            usual.linear_damping,
            usual.angular_damping,
            usual.rolling_resistance,
            usual.gravity_scale,
        ],
        fixed,
    );
    let [bullet, may_sleep, grabbable] = [b.bullet, b.may_sleep, b.grabbable].map(|v| v.min(1));
    RigidBody {
        kind: b.kind,
        friction,
        restitution,
        linear_damping,
        angular_damping,
        rolling_resistance,
        gravity_scale,
        density,
        bullet,
        may_sleep,
        grabbable,
        active: 1,
    }
}

/// The rows of the child that shows picture `p`, `z` metres in front of its parent.
fn picture(out: &mut Content, p: &Picture, z: f32) -> Vec<(ComponentId, Vec<u8>)> {
    let text = BlobRef::of(PICTURE_NAME.as_bytes());
    out.blobs.entry(text.hash).or_insert_with(|| PICTURE_NAME.as_bytes().to_vec());
    let both_sides = u8::from(p.flags & picture_flags::BOTH_SIDES != 0);
    let mut rows = Vec::new();
    put(&mut rows, &Transform::local([0.0, 0.0, f64::from(z)]));
    put(&mut rows, &Name { text });
    let mesh = BuiltinMesh::Flat.blob();
    let [w, h] = p.size;
    put(&mut rows, &Renderer { mesh, size: [w / 2.0, h / 2.0, 0.0], shadows: 0, ..Renderer::default() });
    put(&mut rows, &Material { blend: blend::CUTOUT, both_sides, ..Material::default() });
    put(&mut rows, &Standard { color_map: p.content, roughness: PICTURE_ROUGHNESS, ..Standard::default() });
    rows.sort_by_key(|r| r.0);
    rows
}

#[cfg(test)]
mod tests {
    use pe_core::MemberKey;

    use super::*;
    use crate::guests::Maker;

    fn item(parent: Option<u32>, rows: Vec<(ComponentId, Vec<u8>)>) -> Item {
        let mut it = Item { parent, rows };
        it.rows.sort_by_key(|r| r.0);
        it
    }

    fn rows(put_in: impl Fn(&mut Vec<(ComponentId, Vec<u8>)>)) -> Vec<(ComponentId, Vec<u8>)> {
        let mut r = Vec::new();
        put(&mut r, &Transform::IDENTITY);
        put_in(&mut r);
        r
    }

    fn converted(items: Vec<Item>) -> Content {
        let c = convert(Content { items, ..Content::default() });
        assert_eq!(convert(c.clone()), c, "once is enough");
        for (c, row) in c.items.iter().flat_map(|it| &it.rows) {
            assert!(!OLD.contains(c));
            assert_eq!(crate::apply::row_rules(*c, row), Ok(()));
            let desc = crate::saved::saved_desc(*c).expect("a component a save holds");
            assert_eq!(desc.invalid_field(row), None);
        }
        c
    }

    const BOX: Shape =
        Shape { kind: shape_kind::BOX, density: 700.0, size: [0.5, 0.4, 0.3], _pad: 0, mesh: BlobRef::NONE };

    const MOVES: Body = Body {
        kind: body_kind::DYNAMIC,
        friction: 0.6,
        restitution: 0.0,
        linear_damping: 0.1,
        angular_damping: 0.3,
        rolling_resistance: 0.05,
        gravity_scale: 1.0,
        bullet: 0,
        may_sleep: 1,
        grabbable: 1,
        _pad: 0,
    };

    /// A picture becomes an object of its own, so the objects after it stand one place later: their ids and makers, a
    /// script's rows, its links and the per-player settings go along with them. A setting of an old component goes. The new
    /// object has no id yet, and is whoever's the picture was.
    #[test]
    fn ids_and_what_scripts_hold_move_with_the_objects() {
        use crate::per_player::{Mode, ModeRow, Selector};
        use crate::saved_scripts::{SavedScript, Scripts};
        use pe_sim::{ComponentDesc, FieldDesc, FieldKind};
        let id = ComponentId(ComponentId::FIRST_USER + 1);
        let owner = ComponentDesc::new(id, "Owner", vec![FieldDesc::new("owner", FieldKind::ObjectRef, 0, 1)]).unwrap();
        let link = |i: u32| bytemuck::bytes_of(&at_item(i)).to_vec();
        let own = ModeRow { mode: Mode::Decoupled, selector: Selector::Latest };
        let script = SavedScript {
            asset: [1; 32],
            source: BlobRef::of(b"its source"),
            kind: crate::script::Kind::Shared,
            components: vec![owner],
            declared: vec![],
            ran: None,
            by: crate::script::Author::LOGIC,
        };
        let scripts = Scripts {
            scripts: vec![script.clone()],
            rows: vec![(0, id, link(1)), (1, id, link(0))],
            modes: [((1, id, 0), own), ((1, Appearance::ID, 0), own)].into(),
            ..Scripts::default()
        };
        let p = Picture { content: BlobRef::of(b"p"), size: [1.0; 2], flags: 0, _pad: 0 };
        let items = vec![item(None, rows(|r| put(r, &p))), item(None, rows(|_| ()))];
        let id_of = |n: u128| ObjectId::from_u128(n);
        let who = |n: u8| Maker { key: MemberKey([n; 32]), guest: Some([0, 0, i64::from(n)]) };
        let makers = [(0, who(1)), (1, who(2))].into();
        let c = convert(Content { items, scripts, ids: vec![id_of(7), id_of(8)], makers, ..Content::default() });
        assert_eq!(c.makers, [(0, who(1)), (1, who(1)), (2, who(2))].into());
        assert_eq!(c.ids, [id_of(7), ObjectId::NONE, id_of(8)]);
        assert_eq!(c.items.iter().map(|it| it.parent).collect::<Vec<_>>(), [None, Some(0), None]);
        assert_eq!(c.scripts.scripts, [script]);
        assert_eq!(c.scripts.rows, [(0, id, link(2)), (2, id, link(0))]);
        assert_eq!(c.scripts.modes, [((2, id, 0), own)].into());
    }

    /// A shared file keeps its card; on a picture's object the picture shows it, and it has none.
    #[test]
    fn a_file_has_a_card_unless_a_picture_shows_it() {
        let f = old::File { content: BlobRef::of(b"m"), len: 5, kind: 1, _pad: 0 };
        let p = Picture { content: f.content, size: [1.0; 2], flags: 0, _pad: 0 };
        let c = converted(vec![
            item(None, rows(|r| put(r, &f))),
            item(
                None,
                rows(|r| {
                    put(r, &f);
                    put(r, &p);
                }),
            ),
        ]);
        let of = |i: usize| was::<File>(&c.items[i]).map(|f| (f.len, f.kind, f.card));
        assert_eq!([of(0), of(1)], [Some((5, 1, 1)), Some((5, 1, 0))]);
    }

    #[test]
    fn a_solid_drawn_object_gets_a_part_for_each() {
        let look = Appearance { base: [0.1, 0.2, 0.3, 0.5], roughness: 0.7, metalness: 0.2, ..Appearance::default() };
        let c = converted(vec![item(
            None,
            rows(|r| {
                put(r, &BOX);
                put(r, &look);
                put(r, &MOVES);
            }),
        )]);
        let it = &c.items[0];
        let solid = Collider { kind: BOX.kind, size: BOX.size, density: 700.0, ..Collider::default() };
        assert_eq!(was::<Collider>(it), Some(solid), "its body says the density");
        let drawn = Renderer { mesh: BuiltinMesh::Box.blob(), size: BOX.size, ..Renderer::default() };
        assert_eq!(was::<Renderer>(it), Some(drawn), "with its own material");
        assert_eq!(was::<Material>(it), Some(Material::default()), "solid, whatever its alpha");
        let s = was::<Standard>(it).unwrap();
        assert_eq!((s.color, s.roughness, s.metalness), (look.base, 0.7, 0.2));
        assert_eq!(was::<RigidBody>(it), Some(RigidBody { density: 700.0, ..RigidBody::default() }));
        assert_eq!(c.corrected, 0);
    }

    /// A shape alone stays invisible, a look alone draws nothing, and without a body nothing becomes solid: the pond.
    #[test]
    fn nothing_starts_to_show_or_to_stop_things() {
        let c =
            converted(vec![item(None, rows(|r| put(r, &BOX))), item(None, rows(|r| put(r, &Appearance::default())))]);
        let [solid, look] = &c.items[..] else { panic!() };
        assert!(was::<Renderer>(solid).is_none() && was::<RigidBody>(solid).is_none());
        assert_eq!(
            was::<Collider>(solid).map(|c| (c.own_density, c.density)),
            Some((1, 700.0)),
            "kept, for a body later"
        );
        assert!(was::<Renderer>(look).is_none() && was::<Collider>(look).is_none() && was::<Material>(look).is_some());
    }

    /// Every part weighs what it did: the body takes its own shape's density, or its first part's, and a part that
    /// differs says so itself. A part with a body of its own is no part.
    #[test]
    fn every_part_keeps_its_density() {
        let part = |d| move |r: &mut Vec<_>| put(r, &Shape { density: d, ..BOX });
        let with_body = |r: &mut Vec<_>| put(r, &MOVES);
        let c = converted(vec![
            item(None, rows(with_body)),
            item(Some(0), rows(part(50.0))),
            item(Some(0), rows(part(60.0))),
            item(
                Some(2),
                rows(|r| {
                    part(90.0)(r);
                    with_body(r);
                }),
            ),
            item(Some(3), rows(part(90.0))),
        ]);
        assert_eq!([0, 3].map(|i| was::<RigidBody>(&c.items[i]).unwrap().density), [50.0, 90.0]);
        let of = |i: usize| was::<Collider>(&c.items[i]).unwrap();
        let bodies = [50.0, 50.0, 90.0, 90.0];
        assert_eq!([1, 2, 3, 4].map(|i| of(i).density_on(bodies[i - 1])), [50.0, 60.0, 90.0, 90.0]);
        assert_eq!([1, 2, 3, 4].map(|i| of(i).own_density), [0, 1, 0, 0]);
    }

    /// A picture becomes a child on the front of its box, drawn as it was; what comes after it keeps its parent and its
    /// links.
    #[test]
    fn a_picture_is_a_child_on_the_front() {
        let p = Picture { content: BlobRef::of(b"m"), size: [0.4, 0.2], flags: picture_flags::BOTH_SIDES, _pad: 0 };
        let c = converted(vec![
            item(
                None,
                rows(|r| {
                    put(r, &BOX);
                    put(r, &Appearance::default());
                    put(r, &p);
                }),
            ),
            item(Some(0), rows(|_| {})),
            item(None, rows(|_| {})),
            item(Some(2), rows(|r| put(r, &Renderer { material: at_item(2), ..Renderer::default() }))),
        ]);
        assert_eq!(c.items.iter().map(|it| it.parent).collect::<Vec<_>>(), [None, Some(0), Some(0), None, Some(3)]);
        let it = &c.items[2];
        assert!((was::<Transform>(it).unwrap().pos[2] - 0.3005).abs() < 1e-6);
        let r = was::<Renderer>(it).unwrap();
        assert_eq!((BuiltinMesh::named(&r.mesh), r.size, r.shadows), (Some(BuiltinMesh::Flat), [0.2, 0.1, 0.0], 0));
        let m = was::<Material>(it).unwrap();
        assert_eq!((m.blend, m.both_sides), (blend::CUTOUT, 1));
        assert_eq!(was::<Standard>(it).unwrap().color_map, p.content);
        assert_eq!(c.links_of(4)[0].3, 3, "the item it named moved up by one");
        assert!(was::<Collider>(&c.items[0]).is_some(), "the box is still there");
    }

    /// What no new row may hold is put right, and counted once an object; nothing is lost with it.
    #[test]
    fn an_old_row_no_new_one_may_hold_is_put_right() {
        let c = converted(vec![
            item(
                None,
                rows(|r| {
                    put(r, &Shape { kind: 77, ..BOX });
                    put(r, &Body { kind: 9, ..MOVES });
                    put(
                        r,
                        &Appearance {
                            base: [f32::NAN, 0.5, 0.5, 1.0],
                            emissive: [f32::INFINITY; 3],
                            ..Appearance::default()
                        },
                    );
                }),
            ),
            item(None, rows(|r| put(r, &BOX))),
        ]);
        assert_eq!(c.corrected, 1);
        let it = &c.items[0];
        assert!(was::<Collider>(it).is_none() && was::<RigidBody>(it).is_none(), "neither did anything");
        assert_eq!(was::<Standard>(it).unwrap().color, [1.0, 0.5, 0.5, 1.0]);
    }

    /// A picture that drew nothing, with no file or no size, doesn't turn into one that does; the card it left to the
    /// object's file stays.
    #[test]
    fn a_picture_that_drew_nothing_is_left_out() {
        let f = old::File { content: BlobRef::of(b"m"), len: 5, kind: 1, _pad: 0 };
        for (content, size) in
            [(BlobRef::NONE, [1.0; 2]), (f.content, [0.0, 1.0]), (f.content, [1.0, f32::NAN]), (f.content, [-1.0, 1.0])]
        {
            let c = converted(vec![item(
                None,
                rows(|r| {
                    put(r, &f);
                    put(r, &Picture { content, size, flags: 0, _pad: 0 });
                }),
            )]);
            assert_eq!((c.items.len(), c.corrected), (1, 1), "{size:?}");
            assert_eq!(was::<File>(&c.items[0]).unwrap().card, 1);
        }
    }
}
