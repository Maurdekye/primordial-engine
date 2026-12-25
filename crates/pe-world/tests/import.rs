//! Import (world-model.md 6.5, 6.6): records checked against the agreed root before anything applies, the absent
//! leaves removed, bound bodies only with the physics image.

use pe_core::{Frame, Hash, MemberKey, Pos};
use pe_seams::{Cut, CutImport, CutRef, DomainId, ImportError, LeafKey, PhysicsImage, Tree};
use pe_world::components::Name;
use pe_world::preset::{ball_pit, find, names};
use pe_world::test_util::{Kind, divergence};
use pe_world::{BlobStore, World, perm};

const D: DomainId = DomainId(1);

fn cut(target: &World) -> Cut {
    Cut { at: CutRef { line: target.line(), height: 0, frame: target.frame() }, heads: Vec::new() }
}

fn pit() -> World {
    let mut w = ball_pit(4, BlobStore::default(), Pos::ORIGIN);
    w.admit(w.line(), MemberKey([5; 32]), perm::ADMIN | perm::EDITOR, Frame(0), Pos::ORIGIN).unwrap();
    w
}

/// A joiner's world before import (S2 v1.3): engine registry and default settings, as `PeWorld::empty` makes it.
fn bare(target: &World) -> World {
    World::new(0, target.blobs().clone())
}

/// Every object and table of `target`, and its config, as records, and its physics image stand-in.
fn full_import(target: &World) -> CutImport {
    let t = target.tree(D);
    let keys = pe_seams::all_keys(&t).expect("whole");
    let physics = PhysicsImage { domain: D, frame: target.frame(), global: Hash::ZERO, bytes: Default::default() };
    CutImport {
        blobs: vec![],
        cut: cut(target),
        target_root: t.root(),
        records: t.export(&keys),
        absent: Vec::new(),
        physics: Some(physics),
    }
}

#[test]
fn a_joiner_imports_the_whole_world_from_its_base() {
    let mut target = pit();
    // Config values a bare world does not have: they reach the joiner only through the config record.
    target.set_agree_settings(b"quorum 2/3, cuts every 250 ms");
    target.set_depth_limit(77);
    target.set_gravity([0.5, -3.0, 0.25]);
    target.set_origin(Pos::ORIGIN.checked_add(pe_core::Offset([100.0, 2.0, -7.0])).unwrap());
    let s = pe_world::InputSettings { claim_ms: 900, cooldown_ms: 50, push_budget: 1234, reach_mm: 700, slack_mm: 30 };
    target.set_input_settings(s).unwrap();
    target.set_blob_shapes(true);
    target.set_player_kind(pe_world::PlayerKind::Physical);
    let base = bare(&target);
    assert_ne!(base.root_hash(D), target.root_hash(D));
    let mut got = base.import(D, &full_import(&target)).unwrap();
    assert_eq!(got.root_hash(D), target.root_hash(D));
    assert_eq!(got.config_bytes(), target.config_bytes());
    assert_eq!(got.store().seed(), target.store().seed());
    assert_eq!(got.agree_settings(), target.agree_settings());
    assert_eq!(got.settings().gravity, target.settings().gravity);
    assert_eq!(got.input_settings(), target.input_settings());
    assert!(got.settings().blob_shapes);
    assert_eq!(got.settings().player_kind, pe_world::PlayerKind::Physical);
    assert_eq!(
        got.object_record(find(&got, "Ball 3").unwrap()),
        target.object_record(find(&target, "Ball 3").unwrap())
    );
    step_both(&mut target, &mut got, 3);
}

#[test]
fn a_tampered_record_is_refused_and_nothing_changes() {
    let target = pit();
    let base = bare(&target);
    let mut imp = full_import(&target);
    let i = 3;
    let mut bytes = imp.records[i].bytes.to_vec();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    imp.records[i].bytes = bytes.into();
    assert_eq!(base.import(D, &imp).err(), Some(ImportError::BadProof(i)));
    // A record checked against another root is refused too.
    let mut imp = full_import(&target);
    imp.target_root = Hash([9; 32]);
    assert_eq!(base.import(D, &imp).err(), Some(ImportError::BadProof(0)));
}

/// The rights every check reads are what the table of roles gives: a world where they differ isn't taken over, though its root
/// says so.
#[test]
fn rights_that_the_table_of_roles_does_not_give_are_refused() {
    let mut target = pit();
    let base = bare(&target);
    assert!(base.import(D, &full_import(&target)).is_ok());
    divergence(&mut target, Kind::Governance).expect("a member");
    assert!(matches!(base.import(D, &full_import(&target)), Err(ImportError::RootMismatch { .. })));
}

#[test]
fn a_bound_body_needs_the_physics_image() {
    let target = pit();
    let mut imp = full_import(&target);
    imp.physics = None;
    let base = bare(&target);
    assert!(matches!(base.import(D, &imp), Err(ImportError::NeedsPhysicsImage(_))));
    // Removing a bound body is a physics change too.
    let ball = find(&target, "Ball 0").unwrap();
    let imp = CutImport {
        blobs: vec![],
        cut: cut(&target),
        target_root: target.root_hash(D),
        records: Vec::new(),
        absent: vec![LeafKey::Placed(ball)],
        physics: None,
    };
    assert_eq!(target.import(D, &imp).err(), Some(ImportError::NeedsPhysicsImage(ball)));
}

#[test]
fn a_physics_free_object_patches_alone() {
    // Rung 2 by object: the lamp has no body, so its record alone repairs it.
    let target = pit();
    let lamp = find(&target, names::LAMP).unwrap();
    let mut diverged = target.clone();
    let other = diverged.blobs().put(b"Lamp?");
    diverged.insert(lamp, Name { text: other }).unwrap();
    assert_ne!(diverged.root_hash(D), target.root_hash(D));
    let t = target.tree(D);
    let imp = CutImport {
        blobs: vec![],
        cut: cut(&target),
        target_root: t.root(),
        records: t.export(&[LeafKey::Placed(lamp)]),
        absent: Vec::new(),
        physics: None,
    };
    let fixed = diverged.import(D, &imp).unwrap();
    assert_eq!(fixed.root_hash(D), target.root_hash(D));
}

#[test]
fn the_wrong_physics_image_is_refused() {
    let mut target = pit();
    target.write_physics(&[], Hash([4; 32]));
    let mut imp = full_import(&target);
    imp.physics.as_mut().unwrap().global = Hash([5; 32]);
    assert_eq!(bare(&target).import(D, &imp).err(), Some(ImportError::PhysicsCheck));
    imp.physics.as_mut().unwrap().global = Hash([4; 32]);
    let mut base = bare(&target);
    base.note_rows(Some(pe_world::RowsOf::new(())));
    let got = base.import(D, &imp).unwrap();
    assert_eq!(got.root_hash(D), target.root_hash(D));
    assert!(got.rows_of().is_none(), "the rows are the target's, not what this world's were noted to be from");
}

#[test]
fn the_config_record_checks_against_the_world_node() {
    let target = pit();
    let t = target.tree(D);
    let [rec] = t.export(&[LeafKey::Config]).try_into().unwrap();
    assert_eq!(rec.proof.len(), 1);
    assert_eq!(&rec.bytes[..], &target.config_bytes()[..]);
    // Without the config record, a joiner's root differs: the caller's root check catches it.
    let mut imp = full_import(&target);
    imp.records.retain(|r| r.key != LeafKey::Config);
    let got = bare(&target).import(D, &imp).unwrap();
    assert_ne!(got.root_hash(D), target.root_hash(D));
    // A tampered config, or one proved by another world node, is refused.
    let mut imp = full_import(&target);
    let i = imp.records.iter().position(|r| r.key == LeafKey::Config).unwrap();
    let mut bytes = imp.records[i].bytes.to_vec();
    bytes[0] ^= 1;
    imp.records[i].bytes = bytes.into();
    assert_eq!(bare(&target).import(D, &imp).err(), Some(ImportError::BadProof(i)));
    let mut imp = full_import(&target);
    let other = bare(&target);
    imp.records[i].proof = other.tree(D).export(&[LeafKey::Config])[0].proof.clone();
    assert_eq!(bare(&target).import(D, &imp).err(), Some(ImportError::BadProof(i)));
}

/// 6.6 rate check at import (coordinator item 3): a 30 Hz world into a 60 Hz bare joiner is refused,
/// before anything applies; the same world into a 30 Hz joiner imports and matches.
#[test]
fn a_30_hz_world_is_refused_by_a_60_hz_joiner() {
    let mut target = pit();
    let hz30 = pe_seams::SimRate::new(30).unwrap();
    target.set_rate(hz30);
    let imp = full_import(&target);
    let joiner = bare(&target);
    assert_eq!(joiner.rate().hz(), 60);
    assert_eq!(joiner.import(D, &imp).err(), Some(ImportError::RateMismatch { world: hz30, mine: joiner.rate() }));
    let mut joiner30 = bare(&target);
    joiner30.set_rate(hz30);
    let mut got = joiner30.import(D, &imp).unwrap();
    assert_eq!(got.rate(), hz30);
    assert_eq!(got.root_hash(D), target.root_hash(D));
    step_both(&mut target, &mut got, 3);
}

/// Steps host and joiner alike (the adapter's convention: `end_frame(f)`, then the next frame) and compares roots
/// after each frame.
fn step_both(host: &mut World, joiner: &mut World, frames: u64) {
    for _ in 0..frames {
        for w in [&mut *host, &mut *joiner] {
            let f = w.frame();
            w.end_frame(f);
            w.set_frame(Frame(f.0 + 1));
        }
        assert_eq!(joiner.root_hash(D), host.root_hash(D));
    }
}

/// (Regions, step 2) A part of a world, whatever is missing of it: it comes only with all that is above it, its lists go on over
/// the children that aren't here, in the order the whole world has where that can be told, and nothing dangles. All of the
/// records are then still the whole world. Red with the links taken as they came: a list ends at the first gap.
#[test]
fn a_part_s_lists_go_on_over_what_is_missing() {
    let me = MemberKey([1; 32]);
    let oid =
        |n: u64| pe_core::ObjectId::from_u128(u128::from(n).wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835));
    let mut target = World::new(1, BlobStore::default());
    target.register_folders();
    target.go_by_cell(true);
    let at = |x: f64| pe_sim::Transform::at(Pos::ORIGIN.checked_add(pe_core::Offset([x, 0.0, 0.0])).expect("in range"));
    // Three folders in one another, each with twenty children.
    for (n, parent) in [(1, None), (2, Some(1)), (3, Some(2))] {
        target.create(oid(n), parent.map(oid), me, pe_world::GENESIS).expect("made");
        target.insert(oid(n), at(n as f64)).expect("placed");
        for k in 0..20 {
            target.create(oid(100 * n + k), Some(oid(n)), me, pe_world::GENESIS).expect("made");
            target.insert(oid(100 * n + k), at((40 * k) as f64)).expect("placed");
        }
    }
    target.settle_apart_anew();
    let full = full_import(&target);
    let mut base = bare(&target);
    base.go_by_cell(true);
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = move |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let id = |k: &LeafKey| if let LeafKey::Placed(id) = k { Some(*id) } else { None };
    let (mut refused, mut taken) = (0, 0);
    for round in 0..200 {
        let mut part = full.clone();
        let most = 1 + next(10);
        part.records.retain(|r| id(&r.key).is_none_or(|x| (1..=3).any(|n| oid(n) == x) || next(10) < most));
        if next(4) == 0 {
            part.records.retain(|r| id(&r.key) != Some(oid(2)));
        }
        let here: std::collections::BTreeSet<_> = part.records.iter().filter_map(|r| id(&r.key)).collect();
        let got = match base.import_part(D, &part).expect("each record is right") {
            Err(above) => {
                assert_eq!(above, [oid(2)], "round {round}: all that is missing above one that is here");
                assert!(!here.contains(&oid(2)));
                refused += 1;
                continue;
            }
            Ok(w) => w,
        };
        taken += 1;
        assert_eq!(got.store().objects().collect::<std::collections::BTreeSet<_>>(), here, "round {round}");
        // What hangs under a mere group may not be all here, so no copy is made of it.
        let copy = got.snapshot(pe_core::Frame(0)).content(&[oid(1)], Pos::ORIGIN, None);
        assert!(got.is_part() && copy == Err(pe_world::content::ContentError::Part), "round {round}: {copy:?}");
        for n in (1..=3).map(oid).filter(|n| here.contains(n)) {
            let children = |w: &World| w.store().children(n).collect::<Vec<_>>();
            let (mine, whole) = (children(&got), children(&target));
            let mut sorted = mine.clone();
            sorted.sort_unstable();
            let mut want: Vec<_> = whole.iter().copied().filter(|c| here.contains(c)).collect();
            // What stands side by side in the whole list does here too.
            for w in whole.windows(2).filter(|w| w.iter().all(|c| here.contains(c))) {
                let at = |c| mine.iter().position(|x| *x == c).expect("a child of it");
                assert_eq!(at(w[0]) + 1, at(w[1]), "round {round}");
            }
            want.sort_unstable();
            assert_eq!(sorted, want, "round {round}: every child that is here, once");
        }
    }
    assert!(refused > 10 && taken > 100, "{refused}, {taken}");
    let whole = base.import(D, &full).expect("the whole");
    assert_eq!((whole.root_hash(D), whole.is_part()), (target.root_hash(D), false));
}
