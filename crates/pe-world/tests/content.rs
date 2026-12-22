//! Domain content and the home domain (pe-world `content`, `preset::home`; design domain-eng d1, 1.2-1.4): content
//! round-trips through its bytes and through a world, a home is deterministic, and malformed bytes never panic.

use pe_core::{LineId, MemberKey, Offset, Pos};
use pe_sim::{ComponentId, Transform};
use pe_world::components::{Body, Hand, Name, body_kind};
use pe_world::content::{Content, ContentError, Item, MAGIC};
use pe_world::edit::{Actor, MAX_EDIT_BYTES, Target};
use pe_world::preset::home::{self, Home, home_on, starter};
use pe_world::preset::{Preset, Session, find, genesis_line, m1_session_with, plane_names};
use pe_world::{BlobStore, perm};

fn origin() -> Pos {
    Pos::ORIGIN.checked_add(Offset([3.0, 0.0, -2.0])).unwrap()
}

fn line() -> LineId {
    genesis_line(b"a home's record")
}

fn home(content: &Content) -> Home {
    home_on(line(), 5, BlobStore::default(), origin(), content).expect("the home")
}

fn name_of(c: &Content, item: &Item) -> String {
    let (_, row) = item.rows.iter().find(|r| r.0 == pe_world::components::ids::NAME).expect("a name");
    let n: Name = bytemuck::pod_read_unaligned(row);
    String::from_utf8(c.blobs[&n.text.hash].clone()).unwrap()
}

#[test]
fn the_starter_set_is_top_level_physical_objects_in_one_row() {
    let c = starter();
    let names: Vec<String> = c.tops().map(|i| name_of(&c, &c.items[i as usize])).collect();
    let n = plane_names::BOX;
    assert_eq!(names[0], n, "{names:?}");
    assert!(names.contains(&plane_names::STACK.to_string()), "{names:?}");
    assert_eq!(
        names.len(),
        10,
        "box, sphere, capsule, stack, three heavy objects, two artifacts, pool table: {names:?}"
    );
    assert!(home::ARTIFACTS.iter().all(|a| names.iter().any(|n| n == a.0)), "{names:?}");
    assert_eq!(names[9], pe_world::preset::pool::names::ROOT, "{names:?}");
    // Every body is dynamic and grabbable (physics on by default).
    use pe_world::components::ids::{BODY, SHAPE};
    for it in &c.items {
        if let Some((_, b)) = it.rows.iter().find(|r| r.0 == BODY) {
            let b: Body = bytemuck::pod_read_unaligned(b);
            assert_eq!((b.kind, b.grabbable), (body_kind::DYNAMIC, 1));
        }
    }
    // And every shaped object has a body, or one above it (@api-eng's condition 3: an insert applies no physics
    // default, so the starter set must carry its own). No exceptions yet.
    let has = |i: usize, c_id| c.items[i].rows.iter().any(|r| r.0 == c_id);
    for (i, it) in c.items.iter().enumerate() {
        if !has(i, SHAPE) {
            continue;
        }
        let mut at = Some(i);
        let mut bodied = false;
        while let Some(k) = at {
            bodied |= has(k, BODY);
            at = c.items[k].parent.map(|p| p as usize);
        }
        assert!(bodied, "{} has a shape and no body above it", name_of(&c, it));
    }
}

#[test]
fn content_round_trips_through_its_bytes() {
    let c = starter();
    let bytes = c.encode();
    assert!(bytes.starts_with(MAGIC));
    assert_eq!(Content::decode(&bytes).unwrap(), c);
    assert_eq!(Content::decode(&bytes).unwrap().encode(), bytes, "canonical");
}

#[test]
fn malformed_bytes_are_refused_never_a_panic() {
    let bytes = starter().encode();
    for n in 0..bytes.len() {
        assert!(Content::decode(&bytes[..n]).is_err(), "a prefix of {n} bytes decoded");
    }
    let mut long = bytes.clone();
    long.push(0);
    assert_eq!(Content::decode(&long), Err(ContentError::Malformed("hash")));
    pe_world::test_util::rehash(&mut long);
    assert_eq!(Content::decode(&long), Err(ContentError::Malformed("trailing bytes")));
    let mut magic = bytes.clone();
    magic[0] ^= 1;
    assert_eq!(Content::decode(&magic), Err(ContentError::Malformed("magic")));
    // Any one byte flipped after the version is damage, and said to be: never other content, nor another build's.
    for i in 18..bytes.len() {
        let mut b = bytes.clone();
        b[i] ^= 0x5a;
        assert_eq!(Content::decode(&b), Err(ContentError::Malformed("hash")), "byte {i}");
        // The same behind a sound hash, as someone else could send it: other content or refused, never a panic.
        pe_world::test_util::rehash(&mut b);
        let _ = Content::decode(&b);
    }
    // Format 1 has no hash. A row of the wrong length for its component is refused there too, not left for the world.
    let mut c = starter();
    c.items[0].rows[0].1.pop();
    for b in [c.encode(), pe_world::test_util::format_1(&c)] {
        assert_eq!(Content::decode(&b), Err(ContentError::Malformed("row size")));
    }
}

#[test]
fn a_home_is_deterministic_and_holds_its_scenery_and_content() {
    let (a, b) = (home(&starter()), home(&starter()));
    assert_eq!(a.world.root(), b.world.root());
    assert_eq!(a.scenery, b.scenery);
    assert_ne!(a.world.root(), home(&Content::default()).world.root(), "the content is in the root");
    let w = &a.world;
    for n in [home::names::FLOOR, home::names::LAMP, home::names::SETTINGS] {
        let id = find(w, n).unwrap_or_else(|| panic!("{n}"));
        assert!(a.scenery.contains(&id), "{n}");
    }
    let floor = find(w, home::names::FLOOR).unwrap();
    assert_eq!(w.store().get::<Body>(floor).map(|b| b.kind), Some(body_kind::STATIC), "the floor is explicitly static");
    let roots = w.content_roots(&a.scenery);
    assert_eq!(roots.len(), starter().tops().count());
    // The box sits where the starter set put it, relative to the origin.
    let bx = find(w, plane_names::BOX).unwrap();
    let t = w.store().get::<Transform>(bx).unwrap();
    let d = t.root_pos().unwrap() - origin();
    assert!((d.0[2] - home::STARTER_ROW_Z).abs() < 1e-12, "{d:?}");
}

/// Each top-level object's subtree as (name, rows without the top's transform, top's offset), sorted by name: what a
/// save keeps, independent of the order and ids the world gave the objects.
type Rows = Vec<(ComponentId, Vec<u8>)>;

fn summary(c: &Content) -> Vec<(String, Vec<Rows>, [f64; 3])> {
    let tops: Vec<u32> = c.tops().collect();
    let mut out = Vec::new();
    for (t, &top) in tops.iter().enumerate() {
        let end = tops.get(t + 1).copied().unwrap_or(c.items.len() as u32);
        let mut rows = Vec::new();
        let mut at = [0.0; 3];
        for i in top..end {
            let mut r = c.items[i as usize].rows.clone();
            if i == top {
                let k = r.iter().position(|x| x.0 == ComponentId::TRANSFORM).unwrap();
                let t: Transform = bytemuck::pod_read_unaligned(&r.remove(k).1);
                at = t.pos;
            }
            rows.push(r);
        }
        out.push((name_of(c, &c.items[top as usize]), rows, at));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn close(a: [f64; 3], b: [f64; 3]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-9)
}

#[test]
fn saving_a_home_and_opening_it_again_keeps_every_object() {
    let first = home(&starter());
    let saved = Content::from_world(&first.world, &first.world.content_roots(&first.scenery), origin()).unwrap();
    assert_eq!(saved.skipped_rows, 0);
    assert_eq!(saved.items.len(), starter().items.len());
    let again = home(&Content::decode(&saved.encode()).unwrap());
    let resaved = Content::from_world(&again.world, &again.world.content_roots(&again.scenery), origin()).unwrap();
    let (a, b, s) = (summary(&saved), summary(&resaved), summary(&starter()));
    assert_eq!(a.len(), s.len());
    for ((x, y), z) in a.iter().zip(&b).zip(&s) {
        assert_eq!((&x.0, &x.1), (&y.0, &y.1), "the rows a save keeps are the rows it opens with");
        // The world keeps every row of the starter set; it may add its defaults (a `SimSize`, 3.5).
        assert_eq!(x.0, z.0);
        for (have, want) in x.1.iter().zip(&z.1) {
            assert!(want.iter().all(|r| have.contains(r)), "{}: {want:?} not within {have:?}", x.0);
        }
        assert!(close(x.2, y.2) && close(x.2, z.2), "{}: {:?} {:?} {:?}", x.0, x.2, y.2, z.2);
    }
}

#[test]
fn content_keeps_its_placement_relative_to_the_origin() {
    let first = home(&starter());
    let elsewhere = Pos::ORIGIN.checked_add(Offset([-40.0, 2.0, 11.0])).unwrap();
    let saved = Content::from_world(&first.world, &first.world.content_roots(&first.scenery), origin()).unwrap();
    let moved = home_on(line(), 5, BlobStore::default(), elsewhere, &saved).unwrap();
    for n in [plane_names::BOX, plane_names::STACK] {
        let p = |w: &pe_world::World, o: Pos| {
            let id = find(w, n).unwrap();
            w.store().get::<Transform>(id).unwrap().root_pos().unwrap() - o
        };
        let (a, b) = (p(&first.world, origin()).0, p(&moved.world, elsewhere).0);
        assert!(close(a, b), "{n}: {a:?} {b:?}");
    }
}

#[test]
fn a_members_hand_is_never_content() {
    let s = Session {
        seed: 5,
        origin: origin(),
        preset: Preset::Home,
        line: line(),
        rate: pe_seams::SimRate::new(60).unwrap(),
        gravity: [0.0, -9.81, 0.0],
        agree: vec![],
        members: vec![(MemberKey([7; 32]), perm::ADMIN | perm::EDIT)],
    };
    let starter = starter();
    let w = m1_session_with(&s, BlobStore::default(), Some(&starter)).unwrap();
    let hand_root = w
        .store()
        .roots()
        .find(|&r| w.store().subtree(r).iter().any(|&x| w.store().has::<Hand>(x)))
        .expect("the member's hands");
    assert!(!w.content_roots(&[]).contains(&hand_root));
    assert!(matches!(Content::from_world(&w, &[hand_root], origin()), Err(ContentError::MemberObject(_))));
    // Nor is a part of a hand or a body, copied on its own.
    let store = w.store();
    let member = |x: pe_seams::ObjectId| store.has::<Hand>(x) || store.has::<pe_world::components::Player>(x);
    let parts: Vec<_> =
        (store.subtree(hand_root).into_iter()).filter(|&x| !member(x) && store.parent(x).is_some_and(member)).collect();
    assert!(!parts.is_empty(), "a hand's or a body's drawn shape");
    for x in parts {
        let one = Content::object_from_world(&w, x, origin());
        assert!(matches!(one, Err(ContentError::MemberObject(_))), "{one:?}");
    }
}

/// (12-17, the coordinator's ruling) A domain's settings root (`World settings`, its Limits and Access rows) is never
/// content: no list offers it and no copy takes it, in the plane as in a home.
#[test]
fn a_domains_settings_root_is_never_content() {
    for preset in [Preset::Plane, Preset::Home] {
        let s = Session {
            seed: 6,
            origin: origin(),
            preset,
            line: line(),
            rate: pe_seams::SimRate::new(60).unwrap(),
            gravity: [0.0, -9.81, 0.0],
            agree: vec![],
            members: vec![(MemberKey([7; 32]), perm::ADMIN | perm::EDIT)],
        };
        let w = m1_session_with(&s, BlobStore::default(), Some(&starter())).unwrap();
        let settings = find(&w, plane_names::SETTINGS).expect("the settings root");
        assert!(w.access().is_some() && w.store().roots().any(|r| r == settings), "{preset:?}");
        let roots = w.content_roots(&[]);
        assert!(!roots.contains(&settings), "{preset:?}");
        assert!(!roots.is_empty(), "the rest is still content: {preset:?}");
    }
}

#[test]
fn large_content_splits_into_edits_that_each_fit_one_entry() {
    // Many copies of the starter box, each top-level.
    let one = starter();
    let bx = one.items[0].clone();
    let mut c = Content { blobs: one.blobs.clone(), ..Content::default() };
    for k in 0..3000 {
        let mut it = bx.clone();
        let t = Transform::local([(k % 50) as f64 * 0.3, 0.1, -((k / 50) as f64) * 0.3]);
        let at = it.rows.iter().position(|r| r.0 == ComponentId::TRANSFORM).unwrap();
        it.rows[at].1 = bytemuck::bytes_of(&t).to_vec();
        c.items.push(it);
    }
    let w = home(&Content::default()).world;
    let txs = c
        .transactions(w.store().registry(), &BlobStore::default(), Target::Root, origin(), Actor::Person, "test")
        .unwrap();
    assert!(txs.len() > 1, "{} transaction(s)", txs.len());
    assert!(txs.iter().all(|t| t.encode().len() <= MAX_EDIT_BYTES));
    assert_eq!(txs.iter().map(|t| t.ops.len()).sum::<usize>(), 3000);
    let h = home(&c);
    assert_eq!(h.world.content_roots(&h.scenery).len(), 3000);
}

#[test]
fn the_text_form_round_trips_and_a_subtree_stands_alone() {
    let c = starter();
    let text = c.to_text();
    assert!(text.starts_with(pe_world::content::TEXT_PREFIX));
    assert_eq!(Content::from_text(&text).unwrap(), c);
    let first = include_bytes!("data/home-v0.2.0.bin");
    let hex: String = first.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(Content::from_text(&format!("pe1c:{hex}")), Content::decode(first), "format 1's text form too");
    assert!(Content::from_text("pe1c:0").is_err() && Content::from_text("pe1c:zz").is_err());
    assert!(Content::from_text(&text[1..]).is_err(), "no prefix");
    let reg = home(&Content::default()).world.store().registry().clone();
    let stack_at = c.tops().find(|&t| name_of(&c, &c.items[t as usize]) == plane_names::STACK).unwrap();
    let stack = c.subtree(stack_at, &reg).unwrap();
    assert_eq!(stack.tops().count(), 1);
    assert_eq!(stack.items.len(), 1 + plane_names::STACK_BOXES);
    assert_eq!(stack.blobs.len(), 1 + plane_names::STACK_BOXES, "only its own names");
    assert!(c.subtree(stack_at + 1, &reg).is_none(), "a child is not a top");
}

#[test]
fn an_item_whose_parent_is_before_the_latest_top_is_refused() {
    // Box (top), Sphere (top), then a child of the box: out of order.
    let c = starter();
    let mut bad = Content { blobs: c.blobs.clone(), ..Content::default() };
    bad.items.push(c.items[0].clone());
    bad.items.push(c.items[1].clone());
    let mut child = c.items[0].clone();
    child.parent = Some(0);
    bad.items.push(child);
    assert_eq!(Content::decode(&bad.encode()), Err(ContentError::Malformed("parent")));
}

/// (The domain browsing services, phase 1b; @coordinator-opus's ruling (a)) One object inside a folder is copied on its
/// own: `subtree_of` gives it and its subtree as content of its own, standing where it stood (its transform composed
/// down from its top-level ancestor's, rotation included); a top-level item's is `subtree`'s.
#[test]
fn one_item_inside_another_is_copied_on_its_own_where_it_stood() {
    use pe_world::components::Folder;
    use pe_world::content::Builder;
    use pe_world::edit::Row;
    let row = |c: ComponentId, b: &[u8]| Row { component: c, instance: 0, bytes: b.to_vec() };
    let quarter = [0.0, std::f32::consts::FRAC_1_SQRT_2, 0.0, std::f32::consts::FRAC_1_SQRT_2];
    let shelf = Transform::local([5.0, 0.0, 0.0]).with_rot(quarter).with_scale([2.0; 3]);
    let mut b = Builder::default();
    b.top(&[row(ComponentId::TRANSFORM, bytemuck::bytes_of(&Transform::local([0.0; 3])))], "Lantern");
    let tools = b.top(
        &[
            row(ComponentId::TRANSFORM, bytemuck::bytes_of(&shelf)),
            row(pe_world::components::ids::FOLDER, bytemuck::bytes_of(&Folder::default())),
        ],
        "Tools",
    );
    let compass = b.child(
        tools,
        &[row(ComponentId::TRANSFORM, bytemuck::bytes_of(&Transform::local([1.0, 0.0, 0.0])))],
        "Compass",
    );
    b.child(compass, &[row(ComponentId::TRANSFORM, bytemuck::bytes_of(&Transform::local([0.0, 0.1, 0.0])))], "Needle");
    let map = b.child(tools, &[], "Map");
    // A second part of the compass, after its sibling: decoding allows it, though a saved world never writes it.
    b.child(compass, &[], "Lid");
    let c = b.finish();
    assert_eq!(Content::decode(&c.encode()).as_ref(), Ok(&c));
    let registry = home(&starter()).world.store().registry().clone();
    // Its placement: a quarter turn about y takes local +x to -z, and the folder's scale doubles the offset.
    let p = c.placement(compass).unwrap();
    assert!(near(p.pos, [5.0, 0.0, -2.0]), "{:?}", p.pos);
    assert_eq!((p.chunk, p.scale), ([0; 3], [2.0; 3]));
    let one = c.subtree_of(compass, &registry).unwrap();
    let names: Vec<String> = one.items.iter().map(|it| name_of(&one, it)).collect();
    assert_eq!(names, ["Compass", "Needle", "Lid"], "it and its subtree, not its sibling");
    assert_eq!(one.items.iter().map(|it| it.parent).collect::<Vec<_>>(), [None, Some(0), Some(0)]);
    assert_eq!(c.subtree_of(map, &registry).unwrap().items.len(), 1);
    let top = one.item_view(0).unwrap();
    assert_eq!(top.transform, p, "standing where it stood");
    assert_eq!(one.item_view(1).unwrap().transform, Transform::local([0.0, 0.1, 0.0]), "its child keeps its own");
    assert_eq!(c.subtree_of(tools, &registry), c.subtree(tools, &registry));
    assert_eq!(c.subtree_of(99, &registry), None);
}

/// (The domain browsing services, phase 1b) An object that isn't a root is copied out of a world at its world pose:
/// `from_world` still refuses it, `object_from_world` takes it, relative to the origin, with its subtree.
#[test]
fn an_object_under_another_is_copied_out_of_a_world_at_its_world_pose() {
    let h = home(&starter());
    let w = &h.world;
    let (part, root) = w
        .content_roots(&h.scenery)
        .into_iter()
        .find_map(|r| w.store().children(r).next().map(|c| (c, r)))
        .expect("a starter object with a part");
    assert!(matches!(Content::from_world(w, &[part], origin()), Err(ContentError::NotRoot(_))));
    let one = Content::object_from_world(w, part, origin()).unwrap();
    assert_eq!(one.items[0].parent, None);
    assert_eq!(one.items.len(), w.store().subtree(part).len());
    let wt = w.store().world_transform(part).unwrap();
    let t = one.item_view(0).unwrap().transform;
    assert!(near(t.pos, (wt.pos - origin()).0) && t.chunk == [0; 3], "{t:?} {wt:?}");
    assert_eq!((t.rot, t.scale), (wt.rot, wt.scale));
    // A root's copy is `from_world`'s.
    assert_eq!(
        Content::object_from_world(w, root, origin()).unwrap(),
        Content::from_world(w, &[root], origin()).unwrap()
    );
}

/// Equal to within f32 rotation's rounding.
fn near(a: [f64; 3], b: [f64; 3]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5)
}
