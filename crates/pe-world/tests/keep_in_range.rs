//! Copying things out of a domain of which this machine has only a part (world-model.md 2.5): to keep them, to save them as a
//! file, and for a visitor who browses. Each thing comes whole or not at all.

use pe_core::coords::MAX_LEVEL;
use pe_core::{Frame, MemberKey, ObjectId, Offset, Pos};
use pe_sim::Transform;
use pe_world::components::{Collider, Material, Renderer, RigidBody, body_kind, shape_kind};
use pe_world::content::{Content, ContentError};
use pe_world::here::Here;
use pe_world::{BlobStore, GENESIS, World};

const ME: MemberKey = MemberKey([1; 32]);

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

/// A town that only groups, with a lamp (11) and far from it a box (12). A house with a wall 40 m off and a shelf, each a part of
/// it; on the shelf a small box (24), and in the house's yard, 200 m off, a chair (25). A box (30) painted with a material that
/// lies 500 m away (31). A car with a seat, and on that a crate (42).
fn world() -> World {
    let mut w = World::new(1, BlobStore::default());
    let (loose, fixed) = (Some(body_kind::DYNAMIC), Some(body_kind::STATIC));
    for (id, parent, x, body, solid) in [
        (10, None, 0.0, None, false),
        (11, Some(10), 5.0, loose, true),
        (12, Some(10), 1_000.0, loose, true),
        (20, None, 405.0, fixed, true),
        (22, Some(20), 40.0, None, true),
        (23, Some(20), 1.0, None, true),
        (24, Some(23), 0.5, loose, true),
        (25, Some(20), 200.0, loose, true),
        (30, None, 100.0, loose, true),
        (31, None, 600.0, None, false),
        (40, None, 50.0, loose, true),
        (41, Some(40), 1.0, None, true),
        (42, Some(41), 0.5, loose, true),
    ] {
        let at = Transform::at(Pos::ORIGIN.checked_add(Offset([x, 0.0, 5.0])).expect("in range"));
        let at = if parent.is_some() { Transform::local([x, 0.0, 0.0]) } else { at };
        w.create(oid(id), parent.map(oid), ME, GENESIS).expect("made");
        w.insert(oid(id), at).expect("placed");
        if solid {
            let shape = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
            w.insert(oid(id), shape).expect("a shape");
        }
        if let Some(kind) = body {
            w.insert(oid(id), RigidBody { kind, ..RigidBody::default() }).expect("a body");
        }
    }
    w.insert(oid(30), Renderer { material: oid(31), ..Renderer::default() }).expect("painted");
    w.insert(oid(31), Material::default()).expect("a material");
    w.settle_apart_anew();
    w
}

/// What a machine has of `w` that has only these things, each with whatever comes along with it.
fn part(w: &World, things: &[u128]) -> World {
    let mut p = w.part(things.iter().map(|&n| oid(n))).expect("a part");
    p.set_here(Here::only_from(MAX_LEVEL + 1));
    p
}

fn copy(w: &World, x: u128) -> Result<Content, ContentError> {
    Content::object_from_world(w, oid(x), Pos::ORIGIN, None)
}

/// How many objects a copy has, and whether more may stand loose on the original.
fn taken(w: &World, x: u128) -> (usize, bool) {
    let c = copy(w, x).expect("a copy");
    (c.items.len(), c.loose_left)
}

/// A thing at the edge of what is here is copied as in the whole domain. A house comes with every part of it, however far they
/// reach, and with what stands loose on it here; that more may stand there is said. Where only something on it is here, and not
/// its walls, there is no copy of it, but one of that. Red with a refusal of whatever is a part, without a look at what is alone,
/// and with nothing said of what is loose. Asked while the domain still arrives, before there is a map, the answers are the same.
#[test]
fn a_thing_is_copied_whole_from_a_part() {
    let w = world();
    assert_eq!(
        [10, 20, 24, 30, 40].map(|x| taken(&w, x)),
        [(3, false), (5, false), (1, false), (2, false), (3, false)]
    );
    let p = part(&w, &[11, 20, 40]);
    assert_eq!(copy(&p, 11), copy(&w, 11));
    assert!(!p.store().exists(oid(24)) && !p.store().exists(oid(25)));
    assert_eq!(taken(&p, 20), (3, true), "its parts, without what stands on them elsewhere");
    let p = part(&w, &[20, 24]);
    assert_eq!(taken(&p, 20), (4, true), "with the box on its shelf, without the chair");
    // What can move brings all that is on it, so nothing can be missing there, mark or not.
    let p = part(&w, &[42]);
    assert_eq!(copy(&p, 40), copy(&w, 40));
    let mut p = part(&w, &[11, 20]);
    p.set_here(Here::default());
    p.set_part(true);
    assert_eq!((taken(&p, 20), copy(&p, 10)), ((3, true), Err(ContentError::Part)));
    // The box on the shelf came with the house and the shelf above it, and those without the wall.
    let p = part(&w, &[24]);
    assert!(p.store().exists(oid(20)) && !p.store().exists(oid(22)));
    assert_eq!([copy(&p, 20), copy(&p, 23)], [Err(ContentError::Part), Err(ContentError::Part)]);
    assert_eq!(copy(&p, 24), copy(&w, 24));
}

/// What a mere group holds may lie anywhere, so none is copied from a part, but each thing in it is. Red with a group taken for all
/// that is here of it.
#[test]
fn a_mere_group_isnt_copied_from_a_part() {
    let w = world();
    let p = part(&w, &[11]);
    assert_eq!(copy(&p, 10), Err(ContentError::Part));
    assert_eq!(copy(&p, 11), copy(&w, 11));
}

/// A material that isn't here isn't left out in silence; nor is the thing refused, which it would be for good if the material was
/// deleted long ago. One that is a guess is. Red without a word of it.
#[test]
fn a_thing_is_copied_without_a_material_that_isnt_here_and_says_so() {
    let w = world();
    let without = copy(&part(&w, &[30]), 30).expect("a copy");
    assert_eq!((without.items.len(), without.materials_away), (1, 1));
    assert!(without.links_of(0).is_empty(), "a link to nothing");
    let mut p = part(&w, &[30, 31]);
    p.mark_open([oid(31)], Frame(1));
    assert_eq!(copy(&p, 30), Err(ContentError::Guess));
    assert_eq!(copy(&part(&w, &[30, 31]), 30), copy(&w, 30));
    // One that is gone is nowhere: what it painted is copied plain, as in the whole domain.
    let mut gone = w.clone();
    gone.delete_for_test(oid(31), Frame(1));
    let mut p = part(&w, &[30, 31]);
    p.delete_for_test(oid(31), Frame(1));
    assert_eq!(copy(&p, 30), copy(&gone, 30));
}

/// A guess would be the truth where it goes, so none is copied, nor anything with one on it. Red without a look at the marks.
#[test]
fn a_guess_isnt_copied() {
    let w = world();
    let mut p = part(&w, &[11, 20, 24]);
    p.mark_open([oid(24)], Frame(1));
    assert_eq!([copy(&p, 24), copy(&p, 20)], [Err(ContentError::Guess), Err(ContentError::Guess)]);
    assert_eq!(copy(&p, 11), copy(&w, 11));
}

/// What a copy would hold, asked beforehand, is refused for the same reasons. And a domain is saved whole only by whoever has it whole.
#[test]
fn its_shape_is_refused_as_the_copy_is() {
    let w = world();
    let mut p = part(&w, &[11, 24, 30, 40]);
    p.mark_open([oid(40)], Frame(1));
    assert!(Content::shape_in_world(&p, oid(30)).is_ok(), "as the copy: without its material");
    for (x, why) in [(10, ContentError::Part), (20, ContentError::Part), (40, ContentError::Guess)] {
        assert_eq!(Content::shape_in_world(&p, oid(x)), Err(why.clone()), "{x}");
        assert_eq!(copy(&p, x), Err(why), "{x}");
    }
    let p = part(&w, &[20, 30, 31]);
    for x in [20, 30] {
        assert_eq!(Content::shape_in_world(&p, oid(x)), Content::shape_in_world(&w, oid(x)), "{x}");
    }
    assert_eq!(Content::whole(&p, &[oid(20)], Pos::ORIGIN, None), Err(ContentError::Part));
}
