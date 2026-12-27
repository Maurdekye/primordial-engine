//! The hash tree (world-model.md 6.2-6.6): the canonical trie, the walk a peer checks, export proofs, what the root
//! covers, and the byte layouts 6.6 fixes.

use pe_core::{Frame, Hash, MemberKey, ObjectId, Offset, Pos};
use pe_seams::{DomainId, LeafKey, Nibbles, Node, Tree, TreePath};
use pe_sim::Transform;
use pe_world::components::{Collider, RigidBody, shape_kind};
use pe_world::preset::{ball_pit, find, names};
use pe_world::tree::{table, table_hash};
use pe_world::{BlobStore, Claim, GENESIS, World, perm};

const D: DomainId = DomainId(7);

/// A deterministic spread of ids: a 64-bit LCG, widened, so prefixes collide at a few nibbles.
fn ids(n: usize, seed: u64) -> Vec<ObjectId> {
    let mut x = seed;
    (0..n)
        .map(|_| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let hi = x;
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ObjectId::from_u128(((hi as u128) << 64 | x as u128).max(1))
        })
        .collect()
}

fn at(x: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, 0.0, 0.0])).unwrap()
}

fn world_with(order: &[ObjectId]) -> World {
    let mut w = World::new(1, BlobStore::default());
    for (i, &id) in order.iter().enumerate() {
        w.create(id, None, MemberKey::LOGIC, GENESIS).unwrap();
        w.insert(id, Transform::at(at(i as f64 * 0.0 + 1.0))).unwrap();
    }
    w
}

#[test]
fn the_trie_depends_on_the_id_set_only() {
    let set = ids(300, 11);
    let mut rev = set.clone();
    rev.reverse();
    let mut shuffled = set.clone();
    shuffled.sort_by_key(|id| id.to_u128().rotate_left(37));
    let roots: Vec<Hash> = [&set, &rev, &shuffled].iter().map(|o| world_with(o).root_hash(D)).collect();
    assert_eq!(roots[0], roots[1]);
    assert_eq!(roots[0], roots[2]);
    // One id more or less changes it.
    assert_ne!(roots[0], world_with(&set[1..]).root_hash(D));
}

/// [`world_with`], its root by id.
fn by_id(order: &[ObjectId]) -> World {
    let mut w = world_with(order);
    w.go_by_cell(false);
    w
}

/// Walks the objects trie from the domain root, checking each node against the hash its parent named, as a peer does.
fn walk(t: &dyn Tree, prefix: Nibbles, expect: Hash, leaves: &mut Vec<ObjectId>) {
    let node = t.node(&TreePath::Objects { domain: D, prefix: prefix.clone() }).unwrap();
    assert_eq!(node.hash(), Some(expect), "node at {:?}", prefix.as_slice());
    match node {
        Node::Leaf { id, .. } => {
            assert!(Nibbles::of_id(id).starts_with(&prefix));
            leaves.push(id);
        }
        Node::Inner { prefix: p, children } => {
            assert!(p.starts_with(&prefix));
            assert!(children.len() >= 2, "the canonical trie has no one-child node");
            for (n, h) in children {
                walk(t, p.child(n).unwrap(), h, leaves);
            }
        }
        Node::Empty => assert_eq!(prefix.len(), 0),
        other => panic!("{other:?}"),
    }
}

#[test]
fn every_node_checks_against_its_parent_from_the_root() {
    let set = ids(500, 3);
    let w = by_id(&set);
    let t = w.tree(D);
    let world = t.node(&TreePath::World).unwrap();
    assert_eq!(world.hash(), Some(t.root()));
    let Node::World { tables, domains, frame, .. } = world else { panic!() };
    assert_eq!(frame, w.frame());
    assert_eq!(t.node(&TreePath::Tables).unwrap().hash(), Some(tables));
    assert_eq!(domains.len(), 1);
    let domain = t.node(&TreePath::Domain(D)).unwrap();
    assert_eq!(domain.hash(), Some(domains[0].1));
    let Node::Domain { objects, .. } = domain else { panic!() };
    let mut leaves = Vec::new();
    walk(&t, Nibbles::new(vec![]).unwrap(), objects, &mut leaves);
    let mut want = set.clone();
    want.sort();
    assert_eq!(leaves, want);
    assert!(t.node(&TreePath::Domain(DomainId(8))).is_none());
    // A prefix no id has is empty.
    let missing = (0..16u8).map(|n| Nibbles::new(vec![n, 15, 15, 15, 15, 15]).unwrap());
    assert!(missing.into_iter().any(|p| t.node(&TreePath::Objects { domain: D, prefix: p }) == Some(Node::Empty)));
}

/// The tree a served state keeps (`World::into_tree`), shared, answers as the one built from the state each time.
#[test]
fn a_tree_that_owns_its_state_answers_as_the_state_s_own() {
    let set = ids(300, 5);
    let w = world_with(&set);
    let own: std::sync::Arc<dyn Tree + Send + Sync> = std::sync::Arc::new(w.clone().into_tree(D));
    let t = w.tree(D);
    assert_eq!((own.root(), own.frame()), (t.root(), t.frame()));
    let keys = pe_seams::all_keys(&*own).expect("whole");
    assert!(set.iter().all(|&id| keys.contains(&LeafKey::Placed(id))));
    assert_eq!(Some(&keys), pe_seams::all_keys(&t).as_ref());
    assert_eq!(own.export(&keys), t.export(&keys));
    assert_eq!(own.export_blobs(&keys), t.export_blobs(&keys));
    assert_eq!(own.object_hashes(&set), t.object_hashes(&set));
    assert!(own.verify().is_ok());
}

#[test]
fn an_empty_world_has_the_empty_trie() {
    let w = by_id(&[]);
    let t = w.tree(D);
    let Some(Node::Domain { objects, .. }) = t.node(&TreePath::Domain(D)) else { panic!() };
    assert_eq!(Some(objects), Node::Empty.hash());
    let prefix = Nibbles::new(vec![]).unwrap();
    assert_eq!(t.node(&TreePath::Objects { domain: D, prefix }), Some(Node::Empty));
}

#[test]
fn an_exported_record_proves_itself_against_the_root() {
    let mut w = ball_pit(5, BlobStore::default(), Pos::ORIGIN);
    w.go_by_cell(false);
    let t = w.tree(D);
    let ball = find(&w, "Ball 7").unwrap();
    let recs = t.export(&[LeafKey::Object(ball), LeafKey::Table(table::REGISTRY), LeafKey::Physics(D)]);
    assert_eq!(recs.len(), 2, "physics travels as the image, never as a record");
    // The object: its leaf from the bytes, then each proof node names the next, up to the root.
    let r = &recs[0];
    let object_hash = Hash::of("pe.obj", &r.bytes);
    assert_eq!(t.object_hashes(&[ball]), vec![(ball, Some(object_hash))]);
    let mut child = Node::Leaf { id: ball, object_hash }.hash().unwrap();
    assert_eq!(r.proof[0].hash(), Some(t.root()));
    for node in r.proof[2..].iter().rev() {
        let Node::Inner { prefix, children } = &**node else { panic!() };
        let n = Nibbles::of_id(ball).as_slice()[prefix.len()];
        assert_eq!(children.iter().find(|c| c.0 == n).map(|c| c.1), Some(child));
        child = node.hash().unwrap();
    }
    let Node::Domain { objects, .. } = &*r.proof[1] else { panic!() };
    assert_eq!(*objects, child);
    // The table: its hash from the bytes, named by the tables node.
    let r = &recs[1];
    let Node::Tables(hashes) = &*r.proof[1] else { panic!() };
    assert_eq!(hashes.len(), table::ALWAYS, "none of the later ones has a row");
    assert_eq!(Some(hashes[table::REGISTRY as usize]), table_hash(table::REGISTRY, &r.bytes));
    // An absent object gives no record.
    assert!(t.export(&[LeafKey::Object(ObjectId::from_u128(99))]).is_empty());
}

#[test]
fn the_root_covers_rows_tables_config_and_physics() {
    let base = ball_pit(5, BlobStore::default(), Pos::ORIGIN);
    let r0 = base.root_hash(D);
    assert_eq!(base.clone().root_hash(D), r0);
    assert_ne!(base.root_hash(DomainId(8)), r0, "the domain id is in the root");
    let ball = find(&base, "Ball 0").unwrap();
    let mut changes: Vec<(&str, World)> = Vec::new();
    let mut w = base.clone();
    w.insert(ball, Collider { kind: shape_kind::SPHERE, density: 21.0, size: [0.06, 0.0, 0.0], ..Collider::default() })
        .unwrap();
    changes.push(("a row", w));
    let mut w = base.clone();
    w.insert(ball, RigidBody { friction: 0.7, ..*base.store().get::<RigidBody>(ball).unwrap() }).unwrap();
    changes.push(("another row", w));
    let mut w = base.clone();
    w.set_member(MemberKey([3; 32]), perm::EDITOR);
    changes.push(("governance", w));
    let mut w = base.clone();
    let claim = Claim { hand: ObjectId::NONE, member: MemberKey([3; 32]), since: Frame(0), until: Frame(30) };
    w.set_claim(ball, claim).unwrap();
    changes.push(("a claim", w));
    changes.push(("the seed", ball_pit(6, BlobStore::default(), Pos::ORIGIN)));
    let mut w = base.clone();
    w.set_depth_limit(100);
    changes.push(("a setting", w));
    let mut w = base.clone();
    w.set_agree_settings(b"quorum 2/3, cuts every 250 ms");
    changes.push(("agreement settings", w));
    let mut w = base.clone();
    w.write_physics(&[], Hash([2; 32]));
    changes.push(("physics_global", w));
    let mut w = base.clone();
    w.set_frame(Frame(1));
    changes.push(("the frame", w));
    for (what, w) in &changes {
        assert_ne!(w.root_hash(D), r0, "{what}");
    }
}

#[test]
fn the_record_layouts_are_the_formats() {
    let w = ball_pit(5, BlobStore::default(), Pos::ORIGIN);
    let root = find(&w, names::ROOT).unwrap();
    let rec = w.object_record(root).unwrap();
    assert_eq!(&rec[..16], &root.to_u128().to_le_bytes());
    // 6.6's Node record, field by field: the parent and the place as u128 LE (pe-sim stores an id high half first, so this
    // is not its memory layout), the creator, the version's entry, three u32: 108 bytes.
    let child = w.store().children(root).nth(1).unwrap();
    let node = w.store().node(child);
    let rec = w.object_record(child).unwrap();
    let n = &rec[16..124];
    assert_eq!(&n[0..16], &root.to_u128().to_le_bytes());
    assert_eq!(&n[16..32], &node.place.to_u128().to_le_bytes());
    assert_ne!(node.place, pe_sim::Place::NONE);
    assert_eq!(&n[32..64], &node.creator.0);
    assert_eq!(&n[64..96], &node.version_entry);
    assert_eq!(&n[96..100], &node.version_op.to_le_bytes());
    assert_eq!(&n[100..104], &node.made.to_le_bytes());
    assert_eq!(&n[104..108], &node.apart.to_le_bytes());
    let rows = u32::from_le_bytes(rec[124..128].try_into().unwrap());
    assert!(rows >= 2, "Transform and Name at least");
}

#[test]
fn the_tree_is_deterministic_for_the_ball_pit() {
    let a = ball_pit(9, BlobStore::default(), Pos::ORIGIN);
    let b = ball_pit(9, BlobStore::default(), Pos::ORIGIN);
    assert_eq!(a.root_hash(D), b.root_hash(D));
    assert_eq!(a.config_bytes(), b.config_bytes());
    for i in 0..table::COUNT as u8 {
        assert_eq!(a.table_entries(i), b.table_entries(i), "table {i}");
    }
}

/// L4 (b): roots don't move. These fixture roots were computed on 763d951db, before the masked root learned to take
/// table rows, and regenerated when the engine registry gained `Sound` (3.2, id 17), which moves every root, and when
/// `Player` gained `away` (B3), which moves the plane's (a world with bodies registers `Player`), and when the `Access`
/// row became reach, joinable, browsable and private (Q6; the user's 12-16 rulings), which moves the pit's and the
/// plane's (five kinds has no `Access` row), and when the config gained item 9, the player kind (6.6), which
/// moves every root, and when the plane began to build meshes and hulls (item 8), which moves the plane's, and when the
/// registry gained `File`, `Playback`, `Picture` and `Playlist` (3.2), which moves every root, and when the
/// deleted objects, field modes and published values got a leaf for each object (6.2), which moves every root, and when
/// the engine's links to files said what they take (3.6a), which moves every root, and when the root gained the table of
/// what guests made (table 13), and world logic two of the new rights (7.8a), which moves every root, and when the table of
/// roles came (5.4, table 12), which moves every root, and when renderers, materials and colliders became
/// components of their own (3.2b) and the registry gained `Active` (3.2c), which moves every root, and when an object's record lost
/// its siblings and children, and got its own place and when it was made (3.3), which moves every root, and when a material's shader
/// became a link of its own type (3.6a, 7.9c), which moves every root, and when the objects
/// went by cell (6.2a), which moves every root, and when an object's record said whether something below it comes by itself (3.5a)
/// and the root gained the tables of regions, which moves every root, and when a domain with a range knew every kind of the engine's
/// own from the start, which moves the root of such a domain, and when the place of a real state said what the cell rested on before
/// (3.5b), which moves the root of a domain with one, and when the ids of hands and bodies got a mark
/// (`ObjectId::of_player`), which moves the root of a world with any, and when the row that says how far things are there said how large they
/// may be, too (3.5), which moves the root of a domain with a range, and when whoever says how somebody's part ended said what
/// they have of their places, too (`Gone`, 3.5b), which moves the root of a world with such a word, here the one with five kinds, and when the end of somebody's part said since when they
/// had been there (`Left::came`), which moves the root of a world with such an end, here the one with five kinds again, and when the registry gained `Separate` (3.5a), which moves
/// every root, and when the table of who is present gained who says that nothing settles, and from where all began anew (3.5f), which moves the root of a world with such a
/// word, here the one with five kinds once more; the root, and the root
/// with nothing given (no leaves, no rows), are still the same bytes.
#[test]
fn fixture_roots_are_pinned_and_the_root_with_nothing_given_is_the_root() {
    let mut pit = ball_pit(9, BlobStore::default(), Pos::ORIGIN);
    let ball = find(&pit, "Ball 0").unwrap();
    pit.set_member(MemberKey([3; 32]), perm::EDITOR);
    let claim = Claim { hand: ObjectId::NONE, member: MemberKey([3; 32]), since: Frame(0), until: Frame(30) };
    pit.set_claim(ball, claim).unwrap();
    let five = pe_world::test_util::five_kinds();
    let plane = pe_world::preset::plane_on(pe_world::preset::m1_line(), 3, BlobStore::default(), Pos::ORIGIN);
    // All of them at once, so a change that moves them shows every new value.
    let mut moved = Vec::new();
    for (name, w, pinned) in [
        ("ball pit", &pit, "88c4466d029f2a201fddcfbad1b5984aedb0502cf7a04a4c63076422e40f0057"),
        ("five kinds", &five, "961bb36715b511388c164243180e83a110c3179ad977b2a2596cbfce487d5d55"),
        ("plane", &plane, "bb45dd1cb70cb449d4cbba31c0bb5502945fb7f4c2e2bea1a59818223b681651"),
    ] {
        let root = w.root_hash(D).to_string();
        if root != pinned {
            moved.push(format!("{name}: {root}, pinned {pinned}"));
        }
        assert_eq!(w.root_hash_with(D, &[]), w.root_hash(D), "{name}");
        assert_eq!(w.root_hash_with_rows(D, &[], &[]), w.root_hash(D), "{name}");
    }
    assert!(moved.is_empty(), "moved: {moved:#?}");
}

/// Rough cost of the root from scratch (11 item 15, "measured, not gated"), for deciding on 6.4's leaf cache. Run with
/// `cargo test --release -p pe-world --test tree -- --ignored --nocapture root_cost`; not a clean timing run.
#[test]
#[ignore]
fn root_cost() {
    use std::time::Instant;
    let w = pe_world::preset::ball_pit_with(4, pe_world::BlobStore::default(), pe_core::Pos::ORIGIN, 500);
    let d = pe_seams::DomainId(1);
    let n = w.store().objects().len();
    let _ = w.root_hash(d);
    let runs = 50;
    let t = Instant::now();
    for _ in 0..runs {
        std::hint::black_box(w.root_hash(d));
    }
    let per = t.elapsed() / runs;
    let ids: Vec<_> = w.store().objects().collect::<Vec<_>>();
    let t = Instant::now();
    for _ in 0..runs {
        for &id in &ids {
            std::hint::black_box(w.object_hash(id));
        }
    }
    let leaves = t.elapsed() / runs;
    let t = Instant::now();
    for _ in 0..runs {
        for &id in &ids {
            std::hint::black_box(w.object_record(id));
        }
    }
    let records = t.elapsed() / runs;
    let t = Instant::now();
    for _ in 0..runs {
        for i in 0..table::COUNT as u8 {
            std::hint::black_box(table_hash(i, &pe_world::tree::table_record(&w.table_entries(i))));
        }
    }
    let tables = t.elapsed() / runs;
    let mut c = w.clone();
    c.refresh_tree_cache();
    let t = Instant::now();
    for _ in 0..runs {
        std::hint::black_box(c.root_hash(d));
    }
    let cached = t.elapsed() / runs;
    println!(
        "MEASURED root_cost objects={n} per_root={per:?} leaves={leaves:?} records={records:?} tables={tables:?} \
         cached_root={cached:?}"
    );
}

/// 6.4's leaf cache (acceptance 10): random writes, refreshes and rollbacks. A world that refreshes its cache at random
/// points always has the root of an identical world that never refreshes (every leaf from scratch), and `verify`
/// finds no stale leaf.
#[test]
fn the_cached_root_equals_the_root_from_scratch() {
    use bytes::Bytes;
    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use pe_seams::{Class, CutImport, PhysicsImage};
    use pe_world::edit::{Actor, Op, Target, Transaction};
    let keys = TestKeys::new(1, 1);
    let mut author = EntryBuilder::new(&keys, 0);
    let mut cached = pe_world::preset::ball_pit_with(9, BlobStore::default(), Pos::ORIGIN, 60);
    cached.set_member(keys.key(0), perm::EDITOR);
    let mut scratch = cached.clone();
    let mut edit = |ops: Vec<Op>| {
        let t = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        author.next(Class::Edit, Frame(1), Bytes::from(t.encode()))
    };
    let balls: Vec<ObjectId> =
        cached.store().iter::<RigidBody>().map(|(id, _)| id).filter(|&id| cached.store().has::<Collider>(id)).collect();
    let fresh = ids(40, 77);
    let mut saved: Option<(World, World)> = None;
    let mut x: u64 = 12345;
    let mut next = |n: u64| {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (x >> 33) % n
    };
    for step in 0..400 {
        match next(11) {
            7 => {
                // A delete by edit: the subtree goes, and its neighbours' links change.
                let id = if next(2) == 0 {
                    fresh[next(fresh.len() as u64) as usize]
                } else {
                    balls[next(balls.len() as u64) as usize]
                };
                let e = edit(vec![Op::Delete { id: Target::Existing(id) }]);
                for w in [&mut cached, &mut scratch] {
                    w.apply_edit(Frame(1), &e);
                }
            }
            8 => {
                // A reparent by edit: only the moved object changes.
                let id = balls[next(balls.len() as u64) as usize];
                let parent = balls[next(balls.len() as u64) as usize];
                let e = edit(vec![Op::Reparent {
                    id: Target::Existing(id),
                    parent: Target::Existing(parent),
                    index: None,
                    keep_world: next(2) == 0,
                }]);
                for w in [&mut cached, &mut scratch] {
                    w.apply_edit(Frame(1), &e);
                }
            }
            9 | 10 => {
                // An import: a physics-free object's record from a diverged copy, or its removal as absent.
                let id = fresh[next(fresh.len() as u64) as usize];
                if !scratch.store().exists(id) || scratch.store().has::<RigidBody>(id) {
                    continue;
                }
                let mut other = scratch.clone();
                other.insert(id, Transform::at(at(next(30) as f64 * 0.1))).unwrap();
                let t = other.tree(D);
                let (records, absent) = if next(2) == 0 {
                    (t.export(&[LeafKey::Placed(id)]), Vec::new())
                } else {
                    (Vec::new(), vec![LeafKey::Placed(id)])
                };
                let imp = CutImport {
                    blobs: vec![],
                    cut: pe_seams::Cut {
                        at: pe_seams::CutRef { line: other.line(), height: 0, frame: other.frame() },
                        heads: Vec::new(),
                    },
                    target_root: t.root(),
                    records,
                    absent,
                    physics: None::<PhysicsImage>,
                };
                if let (Ok(c), Ok(s)) = (cached.import(D, &imp), scratch.import(D, &imp)) {
                    cached = c;
                    scratch = s;
                }
            }
            0 => {
                // A pose write, the replica's per-frame path.
                let b = balls[next(balls.len() as u64) as usize];
                let p = at(next(100) as f64 * 0.01);
                for w in [&mut cached, &mut scratch] {
                    w.write_poses(&[(b, p, [0.0, 0.0, 0.0, 1.0])]);
                }
            }
            1 => {
                // A new object under a random ball.
                let id = fresh[next(fresh.len() as u64) as usize];
                let parent = balls[next(balls.len() as u64) as usize];
                for w in [&mut cached, &mut scratch] {
                    let _ = w.create(id, Some(parent), MemberKey::LOGIC, GENESIS);
                }
            }
            2 => {
                let b = balls[next(balls.len() as u64) as usize];
                let t = Transform::at(at(1.0 + next(50) as f64 * 0.1));
                // Refused alike on both if the ball is gone or no longer a root.
                let r: Vec<bool> = [&mut cached, &mut scratch].into_iter().map(|w| w.insert(b, t).is_ok()).collect();
                assert_eq!(r[0], r[1]);
            }
            3 => {
                cached.refresh_tree_cache();
            }
            4 => saved = Some((cached.clone(), scratch.clone())),
            5 => {
                // A rollback to a saved state, cache and all.
                if let Some((c, s)) = saved.take() {
                    cached = c;
                    scratch = s;
                }
            }
            _ => {
                let mut f = cached.clone();
                f.set_frame(Frame(step));
                f.refresh_tree_cache();
            }
        }
        assert_eq!(cached.root_hash(D), scratch.root_hash(D), "step {step}");
        assert_eq!(cached.tree(D).verify(), Ok(()), "step {step}");
    }
    // The cache was used: after a refresh every live object has a cached leaf equal to its rows'.
    cached.refresh_tree_cache();
    for id in cached.store().objects() {
        assert_eq!(cached.store().cached_hash(id).map(Hash), scratch.object_hash(id));
    }
}

/// Re-solve step 4, L4 piece 4: a refresh lists what it refreshed; a root with some leaves given is the root of a
/// world holding those leaves (or lacking them, for `None`); and copying objects from another state of the world gives
/// that state's leaves.
#[test]
fn leaf_listing_root_with_given_leaves_and_copied_objects() {
    let objs = ids(40, 11);
    let mut a = by_id(&objs);
    let first = a.refresh_tree_cache();
    assert_eq!(first.len(), objs.len(), "the first refresh lists every object");
    assert!(first.windows(2).all(|w| w[0].0 < w[1].0), "in id order");
    assert!(a.refresh_tree_cache().is_empty(), "nothing written since");

    // B: A moved on, three objects moved.
    let mut b = a.clone();
    let mut moved = vec![objs[3], objs[17], objs[29]];
    moved.sort();
    for (i, &id) in moved.iter().enumerate() {
        b.insert(id, Transform::at(at(5.0 + i as f64))).unwrap();
    }
    let listed = b.refresh_tree_cache();
    assert_eq!(listed.iter().map(|l| l.0).collect::<Vec<_>>(), moved, "the written objects, in id order");
    assert!(listed.iter().all(|&(id, h)| h.is_some() && h == b.object_hash(id)), "each with its leaf now");

    // A's root with B's leaves for those objects is B's root (same tables and config).
    assert_eq!(a.root_hash_with(D, &[]), a.root_hash(D), "no leaves given: the root");
    assert_eq!(a.root_hash_with(D, &listed), b.root_hash(D), "B's leaves given: B's root");
    assert_ne!(a.root_hash_with(D, &listed[..1]), b.root_hash(D), "one leaf short: not B's");

    // A with B's objects copied in is B, and only they were written.
    let mut c = a.clone();
    c.copy_objects_from(&b, &moved).unwrap();
    assert_eq!(c.root_hash(D), b.root_hash(D), "copied objects: B's root");
    assert_eq!(c.refresh_tree_cache().iter().map(|l| l.0).collect::<Vec<_>>(), moved, "only they were written");

    // An object one world lacks: given as None, or copied from the world without it.
    let gone = objs[8];
    let without = by_id(&objs.iter().copied().filter(|&o| o != gone).collect::<Vec<_>>());
    assert_eq!(a.root_hash_with(D, &[(gone, None)]), without.root_hash(D), "a leaf given as absent");
    let mut d = a.clone();
    d.copy_objects_from(&without, &[gone]).unwrap();
    assert_eq!(d.root_hash(D), without.root_hash(D), "an object copied from a world without it is gone");
}

/// What a signed frame's root costs by cell against by id (6.2a), for some of the objects moving, each a cell further now
/// and then. Run with `cargo test --release -p pe-world --test tree -- --ignored --nocapture root_by_cell_cost`.
#[test]
#[ignore]
fn root_by_cell_cost() {
    use std::time::Instant;
    let ball = Collider { kind: shape_kind::SPHERE, size: [0.25, 0.0, 0.0], ..Collider::default() };
    let made = |n: usize, by_cell: bool| {
        let mut w = World::new(1, BlobStore::default());
        w.go_by_cell(by_cell);
        for (i, &id) in ids(n, 5).iter().enumerate() {
            w.create(id, None, MemberKey::LOGIC, GENESIS).unwrap();
            let x = Offset([(i % 100) as f64, 0.5, (i / 100) as f64]);
            w.insert(id, Transform::at(Pos::ORIGIN.checked_add(x).unwrap())).unwrap();
            w.insert(id, ball).unwrap();
            w.insert(id, RigidBody::default()).unwrap();
        }
        w
    };
    let median = |mut t: Vec<u128>| {
        t.sort_unstable();
        t[t.len() / 2] as f64 / 1000.0
    };
    for n in [250, 1_000, 4_000, 20_000] {
        for moving in [0, 2, 250.min(n), n] {
            let cost = [false, true].map(|by_cell| {
                let (mut w, all) = (made(n, by_cell), ids(n, 5));
                let _ = w.root_hash(D);
                let mut took = Vec::new();
                for round in 0..40 {
                    for (i, &id) in all.iter().take(moving).enumerate() {
                        let x = Offset([(i % 100) as f64 + f64::from(round) * 0.9, 0.5, (i / 100) as f64]);
                        w.insert(id, Transform::at(Pos::ORIGIN.checked_add(x).unwrap())).unwrap();
                    }
                    w.refresh_tree_cache();
                    let t = Instant::now();
                    std::hint::black_box(w.root_hash(D));
                    took.push(t.elapsed().as_nanos());
                }
                median(took)
            });
            println!("MEASURED objects={n} moving={moving} by_id={:.1}us by_cell={:.1}us", cost[0], cost[1]);
        }
    }
    // One thing with 10,000 parts that crosses a border at every root.
    let cost = [false, true].map(|by_cell| {
        let mut w = made(250, by_cell);
        let all = ids(10_251, 5);
        for &part in &all[250..10_250] {
            w.create(part, Some(all[0]), MemberKey::LOGIC, GENESIS).unwrap();
        }
        let _ = w.root_hash(D);
        let mut took = Vec::new();
        for round in 0..40 {
            w.insert(all[0], Transform::at(at(f64::from(round) * 40.0))).unwrap();
            w.refresh_tree_cache();
            let t = Instant::now();
            std::hint::black_box(w.root_hash(D));
            took.push(t.elapsed().as_nanos());
        }
        median(took)
    });
    println!("MEASURED a thing with 10,000 parts crosses a border by_id={:.1}us by_cell={:.1}us", cost[0], cost[1]);
}
