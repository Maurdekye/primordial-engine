//! Domain content and the home domain (pe-world `content`, `preset::home`; design domain-eng d1, 1.2-1.4): content
//! round-trips through its bytes and through a world, a home is deterministic, and malformed bytes never panic.

use std::collections::BTreeSet;

use pe_core::{Frame, LineId, MemberKey, ObjectId, Offset, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, Outcome};
use pe_sim::{ComponentId, Transform};
use pe_world::components::{Hand, Name, RigidBody, body_kind, ids};
use pe_world::content::{Content, ContentError, Item, KeptBack, LeftOut, MAGIC};
use pe_world::edit::{Actor, MAX_EDIT_BYTES, Op, Target, Transaction};
use pe_world::piles::{self, On, Pile};
use pe_world::preset::home::{self, Home, home_on, starter};
use pe_world::preset::{Preset, Session, find, genesis_line, m1_session_with, plane_names};
use pe_world::savelog::{At, Changed, State, encode, header, read};
use pe_world::{BlobStore, World, perm};

fn origin() -> Pos {
    Pos::ORIGIN.checked_add(Offset([3.0, 0.0, -2.0])).unwrap()
}

fn line() -> LineId {
    genesis_line(b"a home's record")
}

fn home(content: &Content) -> Home {
    home_on(line(), 5, BlobStore::default(), origin(), content).expect("the home")
}

/// Puts `c` into `w` at the origin, as world logic, under a chain of its own; what was left out.
fn put(w: &mut World, c: &Content, frame: Frame) -> Vec<LeftOut> {
    w.set_member(MemberKey::LOGIC, perm::EDITOR);
    c.place(w, frame, Pos::ORIGIN, &draft(w)).left
}

fn draft(w: &World) -> pe_world::Draft {
    let chain = pe_core::ChainId(pe_core::Hash::ZERO);
    pe_world::Draft { author: MemberKey::LOGIC, line: w.line(), chain, seq: 1 }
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
    use pe_world::components::ids::{COLLIDER, RIGID_BODY};
    for it in &c.items {
        if let Some((_, b)) = it.rows.iter().find(|r| r.0 == RIGID_BODY) {
            let b: RigidBody = bytemuck::pod_read_unaligned(b);
            assert_eq!((b.kind, b.grabbable), (body_kind::DYNAMIC, 1));
        }
    }
    // And every solid object has a body, or one above it (@api-eng's condition 3: an insert applies no physics
    // default, so the starter set must carry its own). No exceptions yet.
    let has = |i: usize, c_id| c.items[i].rows.iter().any(|r| r.0 == c_id);
    for (i, it) in c.items.iter().enumerate() {
        if !has(i, COLLIDER) {
            continue;
        }
        let mut at = Some(i);
        let mut bodied = false;
        while let Some(k) = at {
            bodied |= has(k, RIGID_BODY);
            at = c.items[k].parent.map(|p| p as usize);
        }
        assert!(bodied, "{} has a collider and no body above it", name_of(&c, it));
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
    assert_eq!(
        w.store().get::<RigidBody>(floor).map(|b| b.kind),
        Some(body_kind::STATIC),
        "the floor is explicitly static"
    );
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
    let saved = Content::from_world(&first.world, &first.world.content_roots(&first.scenery), origin(), None).unwrap();
    assert_eq!(saved.skipped_rows, 0);
    assert_eq!(saved.items.len(), starter().items.len());
    let again = home(&Content::decode(&saved.encode()).unwrap());
    let resaved =
        Content::from_world(&again.world, &again.world.content_roots(&again.scenery), origin(), None).unwrap();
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

/// `content` opened in a session of another line than [`home`]'s, as every opening's is.
fn reopened(content: &Content) -> Home {
    home_on(genesis_line(b"another session"), 5, BlobStore::default(), origin(), content).expect("the home")
}

/// Each named top-level object's id, and every object's.
fn ids_of(h: &Home) -> (Vec<ObjectId>, BTreeSet<ObjectId>) {
    let roots = h.world.content_roots(&h.scenery);
    let all = roots.iter().flat_map(|&r| h.world.store().subtree(r)).collect();
    (roots, all)
}

/// A saved home opens with the ids it had, scenery and all, in a session of its own line; a copy of an object has none.
#[test]
fn a_saved_home_opens_with_its_ids() {
    let first = home(&starter());
    let (roots, all) = ids_of(&first);
    let saved = Content::decode(&Content::whole(&first.world, &roots, origin(), None).unwrap().encode()).unwrap();
    let again = reopened(&saved);
    assert_eq!((&again.scenery, ids_of(&again).1), (&first.scenery, all));
    for &r in &roots {
        let name = |h: &Home| h.world.store().get::<Name>(r).map(|n| n.text);
        assert_eq!(name(&first), name(&again), "the same thing under it");
    }
    assert_eq!(home::content_ids(genesis_line(b"another session"), 5, &saved), saved.ids);
    let new = reopened(&starter());
    assert!(ids_of(&new).1.is_disjoint(&ids_of(&first).1), "without saved ids they are the session's");
    let copy = Content::from_world(&first.world, &roots[..1], origin(), None).unwrap();
    assert!(copy.ids.is_empty() && saved.subtree(0, None).unwrap().ids.is_empty());
    let mut both = saved.clone();
    both.append(&saved);
    let both = reopened(&both);
    assert!(both.left.whole());
    assert_eq!(ids_of(&both).1.len(), 2 * saved.items.len(), "an appended copy has ids of its own");
}

/// The piles in a home's file come out with the ids the home opens with, the scenery's among them; one that names what
/// isn't there doesn't.
#[test]
fn saved_piles_name_the_opened_things() {
    let first = home(&starter());
    let mut saved = Content::whole(&first.world, &ids_of(&first).0, origin(), None).unwrap();
    let pile = |members: &[u64], on: &[On], n| Pile { members: members.to_vec(), on: on.to_vec(), bytes: vec![n] };
    let far = saved.items.len() as u64;
    saved.piles = vec![
        pile(&[2, 0], &[On::Scenery(0), On::Thing(1)], 1),
        pile(&[3], &[On::Scenery(9)], 2),
        pile(&[far], &[], 3),
        pile(&[4], &[], 4),
    ];
    saved.ids[2] = ObjectId::NONE;
    let line = genesis_line(b"another session");
    let ids = home::content_ids(line, 5, &saved);
    let rows = home::content_piles(line, 5, &saved);
    let one = piles::Rows { members: vec![ids[2], ids[0]], on: vec![first.scenery[0], ids[1]], bytes: vec![1] };
    assert_eq!(rows, [one, piles::Rows { members: vec![ids[4]], on: vec![], bytes: vec![4] }]);
    let there = ids_of(&reopened(&saved)).1;
    assert!(rows.iter().flat_map(|r| &r.members).all(|x| there.contains(x)));
}

/// A reopened home counts its steps on, though the session begins at frame 0: what is made then comes last and is the newer
/// one, and what was there was made when it was. So too if the file has lost the count.
#[test]
fn what_is_made_in_a_reopened_home_goes_behind_what_was_there() {
    let keys = TestKeys::new(1, 1);
    let mut made = EntryBuilder::new(&keys, 0);
    let mut add = |h: &mut Home, table: ObjectId, frame: u64| {
        h.world.set_member(keys.key(0), perm::EDITOR);
        let op = Op::Create { new: 0, parent: Target::Existing(table), index: None, rows: vec![] };
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops: vec![op],
            blobs: vec![],
        };
        let e = made.next(Class::Edit, Frame(frame), tx.encode().into());
        let Outcome::Applied { created, .. } = h.world.apply_edit(Frame(frame), &e).0 else { panic!("refused") };
        assert_eq!(h.world.store().children(table).last(), Some(created[0]), "at step {frame}");
        (created[0], h.world.store().node(created[0]).made)
    };
    let mut first = home(&starter());
    let table = find(&first.world, plane_names::STACK).unwrap();
    let (one, made) = add(&mut first, table, 500);
    assert_eq!((first.world.store().node(table).made, made), (0, 7), "in 64 steps");
    first.world.set_frame(Frame(900));
    let saved = Content::whole(&first.world, &ids_of(&first).0, origin(), None).unwrap();
    assert_eq!(saved.steps, 900);
    let Changed { change, next, .. } = State::default().change_to(&saved);
    let mut file = header();
    file.extend(encode(&mut At::first([7; 8]), &change, next, 0, true));
    let read = read(&file).unwrap().state.content().0;
    for (steps, now) in [(900, 14), (0, 7)] {
        let mut again = reopened(&Content { steps, ..read.clone() });
        assert_eq!(again.world.store().node(one).made, made);
        assert_eq!(add(&mut again, table, 1).1, now, "{steps} steps saved");
        assert_eq!(again.world.store().node(table).made, 0, "from the beginning");
    }
}

/// A file can say anything: an id that is there twice, a scenery's, a player's hand's or body's, the physics' own or none leaves its object with a new
/// one, and the home opens whole.
#[test]
fn an_id_that_can_t_be_is_replaced() {
    let first = home(&starter());
    let mut saved = Content::whole(&first.world, &ids_of(&first).0, origin(), None).unwrap();
    let was = saved.ids.clone();
    let ann = MemberKey([9; 32]);
    let players = [ObjectId::hand(line(), ann, 0, Frame(40)), ObjectId::body(line(), ann, 1, Frame(40))];
    let bad = [was[0], first.scenery[0], ObjectId::from_u128(u128::MAX), ObjectId::NONE, players[0], players[1]];
    saved.ids[1..7].copy_from_slice(&bad);
    let again = reopened(&Content::decode(&saved.encode()).unwrap());
    assert!(again.left.whole(), "{:?}", again.left);
    let now = ids_of(&again).1;
    assert_eq!(now.len(), was.len());
    assert!(now.contains(&was[0]) && was[7..].iter().all(|id| now.contains(id)));
    assert!(bad[1..].iter().chain(&was[1..7]).all(|id| !now.contains(id)));
    // More or fewer of them than objects are none.
    saved.ids.truncate(3);
    assert_eq!(&home::content_ids(line(), 5, &saved)[..1], &was[..1]);
}

#[test]
fn content_keeps_its_placement_relative_to_the_origin() {
    let first = home(&starter());
    let elsewhere = Pos::ORIGIN.checked_add(Offset([-40.0, 2.0, 11.0])).unwrap();
    let saved = Content::from_world(&first.world, &first.world.content_roots(&first.scenery), origin(), None).unwrap();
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
        members: vec![(MemberKey([7; 32]), perm::ADMIN | perm::EDITOR)],
    };
    let starter = starter();
    let w = m1_session_with(&s, BlobStore::default(), Some(&starter)).unwrap();
    let hand_root = w
        .store()
        .roots()
        .find(|&r| w.store().subtree(r).iter().any(|&x| w.store().has::<Hand>(x)))
        .expect("the member's hands");
    assert!(!w.content_roots(&[]).contains(&hand_root));
    assert!(matches!(Content::from_world(&w, &[hand_root], origin(), None), Err(ContentError::MemberObject(_))));
    // Nor is a part of a hand or a body, copied on its own.
    let store = w.store();
    let member = |x: pe_seams::ObjectId| store.has::<Hand>(x) || store.has::<pe_world::components::Player>(x);
    let parts: Vec<_> =
        (store.subtree(hand_root).into_iter()).filter(|&x| !member(x) && store.parent(x).is_some_and(member)).collect();
    assert!(!parts.is_empty(), "a hand's or a body's drawn shape");
    for x in parts {
        let one = Content::object_from_world(&w, x, origin(), None);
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
            members: vec![(MemberKey([7; 32]), perm::ADMIN | perm::EDITOR)],
        };
        let w = m1_session_with(&s, BlobStore::default(), Some(&starter())).unwrap();
        let settings = find(&w, plane_names::SETTINGS).expect("the settings root");
        assert!(w.access().is_some() && w.store().roots().any(|r| r == settings), "{preset:?}");
        let roots = w.content_roots(&[]);
        assert!(!roots.contains(&settings), "{preset:?}");
        assert!(!roots.is_empty(), "the rest is still content: {preset:?}");
    }
}

/// More than one edit holds, all in one folder or each at the top: a saved home has no limit of size (the user: saved
/// homes always open).
#[test]
fn a_home_larger_than_an_edit_opens_whole() {
    let one = starter();
    let bx = one.items[0].clone();
    for foldered in [false, true] {
        let mut c = Content { blobs: one.blobs.clone(), ..Content::default() };
        if foldered {
            c.items.push(Item { parent: None, rows: vec![(ids::FOLDER, vec![0; 4])] });
        }
        for k in 0..6000 {
            let mut it = bx.clone();
            let t = Transform::local([(k % 50) as f64 * 0.3, 0.1, -((k / 50) as f64) * 0.3]);
            let at = it.rows.iter().position(|r| r.0 == ComponentId::TRANSFORM).unwrap();
            it.rows[at].1 = bytemuck::bytes_of(&t).to_vec();
            it.parent = foldered.then_some(0);
            c.items.push(it);
        }
        assert!(c.encode().len() > MAX_EDIT_BYTES);
        let h = home(&c);
        assert!(h.left.whole(), "{:?}", h.left);
        let roots = h.world.content_roots(&h.scenery);
        let all: usize = roots.iter().map(|&r| h.world.store().subtree(r).len()).sum();
        assert_eq!((roots.len(), all), if foldered { (1, 6001) } else { (6000, 6000) });
    }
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
    let stack_at = c.tops().find(|&t| name_of(&c, &c.items[t as usize]) == plane_names::STACK).unwrap();
    let stack = c.subtree(stack_at, None).unwrap();
    assert_eq!(stack.tops().count(), 1);
    assert_eq!(stack.items.len(), 1 + plane_names::STACK_BOXES);
    assert_eq!(stack.blobs.len(), 1 + plane_names::STACK_BOXES, "only its own names");
    assert!(c.subtree(stack_at + 1, None).is_none(), "a child is not a top");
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

/// A home at its first frame with a file of `n` bytes in it, named "song.ogg", taken in to `store` first.
fn with_file(store: &BlobStore, n: usize) -> (pe_world::World, pe_core::ObjectId, pe_world::BlobRef) {
    use pe_world::components::{File, file_kind};
    let bytes: Vec<u8> = (0..n).map(|i| (i * 31 + i / 251 + (i >> 20) * 7) as u8).collect();
    let (content, len) = pe_world::file::take_in(&mut &bytes[..], store).expect("taken in");
    let mut w = pe_world::World::new(1, store.clone());
    let id = pe_core::ObjectId::from_u128(9);
    w.create(id, None, MemberKey([1; 32]), pe_world::GENESIS).expect("an object");
    w.insert(id, Transform::at(Pos::ORIGIN)).expect("placed");
    let text = store.put(b"song.ogg");
    w.insert(id, Name { text }).expect("named");
    w.insert(id, File { content, len, kind: file_kind::SOUND, card: 1, _pad: [0; 3] }).expect("a file");
    (w, id, content)
}

/// A file is saved with every chunk, comes back with them, and keeps them when its object alone is taken out.
#[test]
fn a_saved_file_keeps_its_chunks() {
    use pe_world::file::{CHUNK, Manifest};
    let store = BlobStore::default();
    let n = 2 * CHUNK as usize + 99;
    let (w, id, content) = with_file(&store, n);
    let c = Content::from_world(&w, &[id], Pos::ORIGIN, None).expect("saved");
    assert_eq!((c.missing, c.blobs.len()), (0, 5), "its name, its manifest and three chunks");
    let back = Content::decode(&c.encode()).expect("reads back");
    assert_eq!(back, c);
    assert_eq!(back.subtree(0, None).expect("a top"), c, "alone, with its chunks");
    let elsewhere = BlobStore::default();
    let mut there = pe_world::World::new(1, elsewhere.clone());
    assert_eq!(put(&mut there, &back, Frame(0)), []);
    let m = Manifest::of(&elsewhere, &content).expect("its manifest");
    assert_eq!(m.held(&elsewhere), n as u64, "every byte is in the other store");
    let shape = Content::shape_in_world(&w, id).expect("its shape");
    assert!(shape.files, "a copy names a file");
    assert_eq!(shape.blobs.len(), 2, "its name and its manifest; the chunks aren't listed");
}

/// A home holding a file still on its way saves: the file's row stays, and what isn't here is counted. A missing
/// simulation blob still refuses, since a copy without it would be another shape.
#[test]
fn a_home_with_a_file_still_downloading_saves() {
    use pe_world::components::{Collider, File, shape_kind};
    use pe_world::file::CHUNK;
    let (_, _, content) = with_file(&BlobStore::default(), CHUNK as usize + 9);
    // Another machine: it has the object, whose manifest came in the entry, and one of the two chunks.
    let full = BlobStore::default();
    let (w, id, _) = with_file(&full, CHUNK as usize + 9);
    let here = BlobStore::default();
    here.put(&full.get(&content).expect("the manifest"));
    let first = pe_world::file::Manifest::of(&full, &content).unwrap().chunks().next().unwrap();
    here.put(&full.get(&first).unwrap());
    let mut mine = pe_world::World::new(1, here);
    mine.create(id, None, MemberKey([1; 32]), pe_world::GENESIS).expect("an object");
    mine.insert(id, Transform::at(Pos::ORIGIN)).expect("placed");
    let row = *w.store().get::<File>(id).unwrap();
    mine.insert(id, row).expect("a file");
    let c = Content::from_world(&mine, &[id], Pos::ORIGIN, None).expect("saves");
    assert_eq!((c.missing, c.blobs.len()), (1, 2), "the manifest and one chunk; the other is still coming");
    let kept = c.items[0].rows.iter().find(|r| r.0 == pe_world::components::ids::FILE).expect("the file's row");
    assert_eq!(kept.1, bytemuck::bytes_of(&row), "it still names the file");

    let mesh = pe_world::BlobRef::of(&[5; 300]);
    mine.insert(id, Collider { kind: shape_kind::MESH, mesh, size: [1.0; 3], ..Collider::default() }).expect("a shape");
    assert_eq!(Content::from_world(&mine, &[id], Pos::ORIGIN, None), Err(ContentError::MissingBlob(mesh)));
}

/// A list's files are all saved, not only the first, and its shape names files whichever slot holds one.
#[test]
fn a_playlist_keeps_every_file_s_chunks() {
    use pe_world::components::Playlist;
    use pe_world::file::take_in;
    let store = BlobStore::default();
    let mut w = pe_world::World::new(1, store.clone());
    let id = pe_core::ObjectId::from_u128(9);
    w.create(id, None, MemberKey([1; 32]), pe_world::GENESIS).expect("an object");
    let mut l = Playlist::default();
    for k in 0..3 {
        let song = vec![k as u8; 1000 * (k + 1)];
        (l.clips[k], l.lengths[k]) = (take_in(&mut &song[..], &store).expect("taken in").0, 1_000_000);
    }
    w.insert(id, l).expect("a list");
    let c = Content::from_world(&w, &[id], Pos::ORIGIN, None).expect("saved");
    assert_eq!((c.missing, c.blobs.len()), (0, 6), "three manifests and their chunks");
    assert_eq!(c.subtree(0, None).expect("a top").blobs.len(), 6);
    let shape = Content::shape_in_world(&w, id).expect("its shape");
    assert_eq!((shape.files, shape.blobs.len()), (true, 3));
}

/// Two saves of a home where only a song played on compare equal; a pause or anything else doesn't.
#[test]
fn a_song_that_only_plays_on_is_no_change() {
    use pe_world::components::Playback;
    let store = BlobStore::default();
    let (mut w, id, _) = with_file(&store, 10);
    let p = Playback { position: 0, anchor: 0, duration: 9_000_000, period: 0, playing: 1, _pad: 0 };
    w.insert(id, p).expect("playing");
    let save = |w: &pe_world::World| Content::from_world(w, &[id], Pos::ORIGIN, None).expect("saved");
    let a = save(&w);
    w.set_frame(pe_core::Frame(120));
    let b = save(&w);
    assert_ne!(a, b, "two seconds on");
    assert!(a.plays());
    assert_eq!(a.at_rest(), b.at_rest());
    w.insert(id, Playback { playing: 0, ..p }).expect("paused");
    let c = save(&w);
    assert!(!c.plays());
    assert_ne!(c.at_rest(), a.at_rest());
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
    // Its placement: a quarter turn about y takes local +x to -z, and the folder's scale doubles the offset.
    let p = c.placement(compass).unwrap();
    assert!(near(p.pos, [5.0, 0.0, -2.0]), "{:?}", p.pos);
    assert_eq!((p.chunk, p.scale), ([0; 3], [2.0; 3]));
    let one = c.subtree_of(compass, None).unwrap();
    let names: Vec<String> = one.items.iter().map(|it| name_of(&one, it)).collect();
    assert_eq!(names, ["Compass", "Needle", "Lid"], "it and its subtree, not its sibling");
    assert_eq!(one.items.iter().map(|it| it.parent).collect::<Vec<_>>(), [None, Some(0), Some(0)]);
    assert_eq!(c.subtree_of(map, None).unwrap().items.len(), 1);
    let top = one.item_view(0).unwrap();
    assert_eq!(top.transform, p, "standing where it stood");
    assert_eq!(one.item_view(1).unwrap().transform, Transform::local([0.0, 0.1, 0.0]), "its child keeps its own");
    assert_eq!(c.subtree_of(tools, None), c.subtree(tools, None));
    assert_eq!(c.subtree_of(99, None), None);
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
    assert!(matches!(Content::from_world(w, &[part], origin(), None), Err(ContentError::NotRoot(_))));
    let one = Content::object_from_world(w, part, origin(), None).unwrap();
    assert_eq!(one.items[0].parent, None);
    assert_eq!(one.items.len(), w.store().subtree(part).len());
    let wt = w.store().world_transform(part).unwrap();
    let t = one.item_view(0).unwrap().transform;
    assert!(near(t.pos, (wt.pos - origin()).0) && t.chunk == [0; 3], "{t:?} {wt:?}");
    assert_eq!((t.rot, t.scale), (wt.rot, wt.scale));
    // A root's copy is `from_world`'s.
    assert_eq!(
        Content::object_from_world(w, root, origin(), None).unwrap(),
        Content::from_world(w, &[root], origin(), None).unwrap()
    );
}

/// A part taken out by itself, from a running world or a saved one, weighs what it did in its body; the whole object stays
/// as it is.
#[test]
fn a_part_taken_out_of_its_body_weighs_what_it_did() {
    use pe_world::GENESIS;
    use pe_world::components::Collider;
    let id = ObjectId::from_u128;
    let mut w = World::new(1, BlobStore::default());
    for (n, parent) in [(1, None), (2, Some(1)), (3, Some(2)), (4, Some(2))] {
        w.create(id(n), parent.map(id), MemberKey([1; 32]), GENESIS).unwrap();
        w.insert(id(n), Transform::IDENTITY).unwrap();
        w.insert(id(n), Collider::default()).unwrap();
    }
    w.insert(id(1), RigidBody { density: 11_000.0, ..RigidBody::default() }).unwrap();
    w.insert(id(4), RigidBody { density: 50.0, ..RigidBody::default() }).unwrap();
    let of = |c: &Content| -> Vec<(u8, f32)> {
        let row = |it: &Item| it.rows.iter().find(|r| r.0 == ids::COLLIDER).expect("a collider").1.clone();
        (c.items.iter().map(|it| bytemuck::pod_read_unaligned::<Collider>(&row(it))))
            .map(|c| (c.own_density, c.density))
            .collect()
    };
    let (lead, plain) = ((1, 11_000.0), (0, RigidBody::DEFAULT_DENSITY));
    let whole = Content::from_world(&w, &[id(1)], Pos::ORIGIN, None).unwrap();
    assert_eq!(of(&whole), [plain; 4]);
    let live = Content::object_from_world(&w, id(2), Pos::ORIGIN, None).unwrap();
    assert_eq!(of(&live), [lead, lead, plain]);
    assert_eq!(whole.subtree_of(1, None).unwrap(), live, "the same from the saved one");
    assert_eq!(of(&whole.subtree_of(3, None).unwrap()), [plain], "a body itself");
}

/// Equal to within f32 rotation's rounding.
fn near(a: [f64; 3], b: [f64; 3]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5)
}

/// A song and a file inside a folder, each taken out on its own: from a running home and from a saved one it keeps every
/// chunk, and the song goes on from where the folder stopped it. One whose bytes never all came says so.
#[test]
fn a_song_taken_out_of_a_folder_keeps_its_chunks_and_its_place() {
    use pe_world::components::{File, Folder, Playback, ids};
    use pe_world::file::CHUNK;
    let store = BlobStore::default();
    let n = 2 * CHUNK as usize + 99;
    let (mut w, song, _) = with_file(&store, n);
    w.register_folders();
    let folder = pe_core::ObjectId::from_u128(10);
    w.create(folder, None, MemberKey([1; 32]), pe_world::GENESIS).expect("a folder");
    w.insert(folder, Transform::at(Pos::ORIGIN)).expect("placed");
    w.insert(folder, Folder::default()).expect("a folder");
    let plain = pe_core::ObjectId::from_u128(11);
    w.create(plain, Some(folder), MemberKey([1; 32]), pe_world::GENESIS).expect("a file in it");
    let row = *w.store().get::<File>(song).unwrap();
    w.insert(plain, row).expect("a file");
    let inside = pe_core::ObjectId::from_u128(12);
    w.create(inside, Some(folder), MemberKey([1; 32]), pe_world::GENESIS).expect("a song in it");
    w.insert(inside, row).expect("a file");
    let p = Playback { position: 3_000_000, anchor: 0, duration: 9_000_000, period: 0, playing: 1, _pad: 0 };
    w.insert(inside, p).expect("stored playing");
    w.set_frame(pe_core::Frame(600));
    let saved = Content::from_world(&w, &[folder], Pos::ORIGIN, None).expect("saved");
    let saved = Content::decode(&saved.encode()).expect("reads back");
    let place = |c: &Content| {
        let row = c.items[0].rows.iter().find(|r| r.0 == ids::PLAYBACK)?;
        Some(bytemuck::pod_read_unaligned::<Playback>(&row.1))
    };
    for (id, playing) in [(plain, None), (inside, Some(p))] {
        let live = Content::object_from_world(&w, id, Pos::ORIGIN, None).expect("taken out of the running home");
        let item = saved
            .items
            .iter()
            .position(|it| it.parent.is_some() && it.rows.iter().any(|r| r.0 == ids::PLAYBACK) == playing.is_some());
        let kept = saved.subtree_of(item.expect("it is saved") as u32, None).expect("taken out of the saved one");
        for c in [&live, &kept] {
            assert_eq!((c.items.len(), c.missing, c.blobs.len()), (1, 0, 4), "its manifest and three chunks");
            assert_eq!(place(c), playing, "a folder stops time");
        }
    }
    let mut part = saved.clone();
    let chunk = pe_world::file::Manifest::of(&store, &row.content).unwrap().chunks().next().unwrap();
    part.blobs.remove(&chunk.hash).expect("it was there");
    assert_eq!(part.subtree_of(1, None).expect("still an object").missing, 1);
    assert_eq!(part.subtree(0, None).expect("the folder").missing, 2, "both objects lack it");
}

/// Objects by `(id, parent, material link)`, each a renderer, in a world of its own; those in `mats` are materials whose
/// colour's red is their number.
fn looks(objects: &[(u128, Option<u128>, u128)], mats: &[u128]) -> World {
    use pe_world::components::{Material, Renderer, Standard};
    let mut w = World::new(1, BlobStore::default());
    let oid = ObjectId::from_u128;
    for &(id, parent, to) in objects {
        w.create(oid(id), parent.map(oid), MemberKey([1; 32]), pe_world::GENESIS).expect("an object");
        w.insert(oid(id), Transform::IDENTITY).expect("placed");
        if mats.contains(&id) {
            w.insert(oid(id), Material::default()).expect("a material");
            w.insert(oid(id), Standard { color: [id as f32, 0.0, 0.0, 1.0], ..Standard::default() }).expect("inputs");
        } else {
            w.insert(oid(id), Renderer { material: oid(to), ..Renderer::default() }).expect("a renderer");
        }
    }
    w
}

/// The colour's red of the material each renderer of `w` draws with, in id order; `None` for an empty or a dead link.
fn reds(w: &World) -> Vec<Option<f32>> {
    use pe_world::components::{Renderer, Standard};
    let mut all: Vec<_> = w.store().iter::<Renderer>().map(|(_, r)| r.material).collect();
    all.sort();
    all.iter().map(|&m| w.store().get::<Standard>(m).map(|s| s.color[0])).collect()
}

/// Links between saved objects hold wherever the content goes, also to one later in the save or in another object saved
/// with it, and through bytes, one more content appended, and a top taken on its own.
#[test]
fn links_go_with_what_is_saved() {
    let w = looks(&[(1, None, 3), (2, Some(1), 5), (3, Some(1), 0), (5, None, 0), (6, None, 3)], &[3, 5]);
    let oid = ObjectId::from_u128;
    let c = Content::from_world(&w, &[oid(1), oid(5), oid(6)], Pos::ORIGIN, None).expect("saved");
    assert_eq!((c.items.len(), c.kept_back.len()), (5, 0), "nothing had to come along");
    let targets = |c: &Content| {
        (0..c.items.len() as u32).map(|i| c.links_of(i).iter().map(|l| l.3).collect()).collect::<Vec<Vec<u32>>>()
    };
    assert_eq!(targets(&c), [vec![2], vec![3], vec![], vec![], vec![2]]);
    let mut twice = Content::decode(&c.encode()).expect("reads back");
    assert_eq!(twice, c);
    twice.append(&c);
    assert_eq!(targets(&twice)[5..], [vec![7], vec![8], vec![], vec![], vec![7]], "each half links to itself");
    let mut there = looks(&[], &[]);
    assert_eq!(put(&mut there, &twice, Frame(0)), []);
    let mut want = [Some(3.0), Some(5.0), Some(3.0)].repeat(2);
    let mut got = reds(&there);
    want.sort_by(|a, b| a.partial_cmp(b).unwrap());
    got.sort_by(|a, b| a.partial_cmp(b).unwrap());
    assert_eq!(got, want);
    // Content that names an item it doesn't have is damaged.
    let mut bad = c.clone();
    bad.items.truncate(3);
    assert_eq!(Content::decode(&bad.encode()), Err(ContentError::Malformed("link")));
}

/// A material outside what is copied comes along once, whoever uses it: on a new child of the top object, or as an object
/// of its own beside several. Only the material does, not the object it was on; a link to nothing is emptied.
#[test]
fn a_material_outside_comes_along() {
    let w =
        looks(&[(1, None, 9), (2, Some(1), 9), (3, Some(1), 77), (4, None, 9), (9, None, 0), (10, Some(9), 0)], &[9]);
    let oid = ObjectId::from_u128;
    let live = Content::from_world(&w, &[oid(1)], Pos::ORIGIN, None).expect("copied");
    let whole = Content::from_world(&w, &[oid(1), oid(4), oid(9)], Pos::ORIGIN, None).expect("saved");
    let kept = whole.subtree(0, None).expect("the first top");
    for c in [&live, &kept] {
        assert_eq!(c.items.len(), 4, "three objects and one material");
        assert_eq!(c.items[3].parent, Some(0));
        let rows: Vec<_> = c.items[3].rows.iter().map(|r| r.0).collect();
        assert_eq!(rows, [ComponentId::TRANSFORM, ids::MATERIAL, ids::STANDARD]);
        let to: Vec<_> = (0..4).map(|i| c.links_of(i).first().map(|l| l.3)).collect();
        assert_eq!(to, [Some(3), Some(3), None, None]);
    }
    let two = Content::from_world(&w, &[oid(1), oid(4)], Pos::ORIGIN, None).expect("two");
    assert_eq!((two.items.len(), two.items[4].parent), (5, None), "beside them");
    assert_eq!(two.links_of(3)[0].3, 4);
}

/// Someone else's protected material stays behind, and the copy says whose it is; its owner's copy has it.
#[test]
fn a_protected_material_comes_along_for_its_owner_only() {
    use pe_world::components::Protection;
    let mut w = looks(&[(1, None, 9), (8, None, 0), (9, Some(8), 0)], &[9]);
    let oid = ObjectId::from_u128;
    let owner = MemberKey([4; 32]);
    w.insert(oid(8), Protection { owner }).expect("protected");
    let text = w.blobs().put(b"Gold");
    w.insert(oid(9), Name { text }).expect("named");
    let whole = Content::from_world(&w, &[oid(1), oid(8)], Pos::ORIGIN, None).expect("saved");
    for (taker, items) in [(None, 1), (Some(MemberKey([5; 32])), 1), (Some(owner), 2)] {
        let live = Content::from_world(&w, &[oid(1)], Pos::ORIGIN, taker).expect("copied");
        for c in [live, whole.subtree(0, taker).expect("a top")] {
            assert_eq!(c.items.len(), items);
            let back = if items == 1 { vec![KeptBack { name: "Gold".into(), owner }] } else { vec![] };
            assert_eq!(c.kept_back, back);
            assert_eq!(c.links_of(0).len(), items - 1, "grey without it");
        }
    }
}

/// What somebody protects is there when the saved home opens again, protected by them as before, also inside something that another one
/// protects. Red with the rule for edits, by which only whoever makes a thing may protect it: a home is opened by nobody, so all of that
/// was left out.
#[test]
fn what_is_protected_in_a_home_opens_with_it() {
    use pe_world::components::Protection;
    let keys = TestKeys::new(6, 2);
    let mut first = home(&starter()).world;
    let roots = first.content_roots(&home::scenery_ids());
    let inner = ObjectId::from_u128(0xb0b << 96);
    first.create(inner, Some(roots[0]), keys.key(1), pe_world::GENESIS).expect("made");
    first.insert(inner, Transform::local([0.0, 0.1, 0.0])).expect("placed");
    let owners = [(roots[0], keys.key(0)), (inner, keys.key(1))];
    for (x, owner) in owners {
        first.insert(x, Protection { owner }).expect("protected");
    }
    let saved = Content::decode(&Content::whole(&first, &roots, origin(), None).unwrap().encode()).unwrap();
    let again = reopened(&saved);
    assert_eq!(again.left.left, []);
    for (x, owner) in owners {
        assert_eq!(again.world.store().get::<Protection>(x), Some(&Protection { owner }));
    }
    // Nobody can do so by an edit.
    let mut w = again.world;
    w.set_member(keys.key(0), perm::EDITOR);
    let protect = bytemuck::bytes_of(&Protection { owner: keys.key(1) }).to_vec();
    let rows = vec![pe_world::edit::Row { component: ids::PROTECTION, instance: 0, bytes: protect }];
    let ops = vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }];
    let (actor, label, preconditions) = (Actor::Person, None, vec![]);
    let tx = Transaction { actor, label, preconditions, ops, blobs: vec![], inline: vec![] };
    let e = EntryBuilder::new(&keys, 0).next(Class::Edit, Frame(1), bytes::Bytes::from(tx.encode()));
    let out = w.apply_edit(Frame(1), &e).0;
    assert!(matches!(out, Outcome::Refused { reason: pe_seams::Reason::Protected { .. }, .. }), "{out:?}");
}

/// One object the world refuses is left out with what is under it. Everything else opens under the id it would have had,
/// so links worked out before still hold.
#[test]
fn a_home_opens_without_what_the_world_refuses() {
    use pe_world::components::{Light, Material, Standard};
    let w = looks(&[(1, None, 6), (2, Some(1), 6), (3, Some(2), 6), (4, Some(1), 6), (6, None, 0)], &[6]);
    let oid = ObjectId::from_u128;
    let mut c = Content::from_world(&w, &[oid(1), oid(6)], Pos::ORIGIN, None).expect("saved");
    let mut good = looks(&[], &[]);
    assert_eq!(put(&mut good, &c, Frame(0)), []);
    let bad = Light { kind: 99, inner_angle: 1.0, ..Light::default() };
    c.items[1].rows.push((ids::LIGHT, bytemuck::bytes_of(&bad).to_vec()));
    c.items[1].rows.sort_by_key(|r| r.0);
    let mut w = looks(&[], &[]);
    let left = put(&mut w, &c, Frame(0));
    assert_eq!(left.iter().map(|l| l.item).collect::<Vec<_>>(), [1], "its child isn't named");
    assert_eq!(w.store().objects().len(), 3);
    for id in w.store().objects() {
        assert!(good.store().exists(id), "the same id as in the whole home");
    }
    assert_eq!(reds(&w), [Some(6.0); 2]);
    // A material the world refuses takes only itself away.
    let at = c.items[4].rows.iter().position(|r| r.0 == ids::MATERIAL).unwrap();
    c.items[4].rows[at].1 = bytemuck::bytes_of(&Material { blend: 9, ..Material::default() }).to_vec();
    let mut w = looks(&[], &[]);
    assert_eq!(put(&mut w, &c, Frame(0)).len(), 2);
    assert_eq!(reds(&w), [None; 2]);
    assert_eq!(w.store().count(<Standard as pe_sim::Component>::ID), 0);
}
