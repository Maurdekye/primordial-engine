//! A repair by parts ([`GroupedImage::part`], [`GroupedImage::with_part`]): one machine's state takes over from another's
//! only what differs, and is then the other's state; and bytes from anyone are refused or told by the hash, never a panic.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_physics::{
    BodyDesc, BodyKind, Digest, Geometry, GroupedImage, JointDesc, JointKey, Keyframe, Mesh, MoverInput, ObjectId,
    PLAYER, PartError, PhysicsConfig, PhysicsWorld, Push, ShapeDesc,
};

const DT: f32 = 1.0 / 60.0;
const ANCHOR: ObjectId = ObjectId::from_u128(u128::MAX);
const FLOOR: u32 = 900;
const WALL: u32 = 901;
const SHEET: u32 = 902;
const WALKER: u32 = 950;
const NEW: u32 = 960;
const PILES: u32 = 12;
const PER: u32 = 8;

fn oid(n: u32) -> ObjectId {
    ObjectId::from_u128(u128::from(n + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835))
}

fn add(pw: &mut PhysicsWorld, n: u32, kind: BodyKind, at: [f64; 3], shape: Geometry) {
    let density = if kind == BodyKind::Static { 0.0 } else { 1.0 };
    pw.add_body(oid(n), &BodyDesc::new(kind, at).with_shape(ShapeDesc::new(shape).with_density(density))).unwrap();
}

fn spot(pile: u32) -> [f64; 2] {
    [f64::from(pile % 4) * 4.0 - 6.0, f64::from(pile / 4) * 5.0]
}

/// Piles of boxes, balls and capsules, two of them close beside each other; a mesh sheet with a ball on it, a wall, a cube
/// that hangs on the world, two joined ones and a player. At rest but for the player.
fn build() -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    add(&mut pw, FLOOR, BodyKind::Static, [0.0, -1.0, 0.0], Geometry::Box { half_extents: [60.0, 1.0, 60.0] });
    add(&mut pw, WALL, BodyKind::Static, [-6.0, 0.5, -0.495], Geometry::Box { half_extents: [0.6, 0.5, 0.1] });
    let corners = [[-2.0, 0.0, -2.0], [2.0, 0.0, -2.0], [2.0, 0.0, 2.0], [-2.0, 0.0, 2.0]];
    let mesh = Mesh::new(&corners, &[[0, 3, 2], [0, 2, 1]]).unwrap();
    let sheet = Geometry::Mesh { mesh, scale: [1.0; 3], both_sides: true };
    add(&mut pw, SHEET, BodyKind::Static, [20.0, 1.0, 0.0], sheet);
    add(&mut pw, 800, BodyKind::Dynamic, [20.0, 1.3, 0.0], Geometry::Sphere { center: [0.0; 3], radius: 0.3 });
    add(&mut pw, 801, BodyKind::Dynamic, [20.8, 1.4, 0.4], Geometry::Box { half_extents: [0.3; 3] });
    for pile in 0..PILES {
        // Pile 1 stands close beside pile 0.
        let [x, z] = if pile == 1 { [spot(0)[0] + 2.15, spot(0)[1]] } else { spot(pile) };
        for n in 0..PER {
            let at = [x + 0.85 * f64::from(n % 2), 0.4 + 0.82 * f64::from(n / 4), z + 0.85 * f64::from((n / 2) % 2)];
            let shape = match (n / 4, n % 3) {
                (0, _) | (_, 0) => Geometry::Box { half_extents: [0.4; 3] },
                (_, 1) => Geometry::Sphere { center: [0.0; 3], radius: 0.38 },
                _ => Geometry::Capsule { center1: [-0.1, 0.0, 0.0], center2: [0.1, 0.0, 0.0], radius: 0.28 },
            };
            add(&mut pw, pile * 10 + n, BodyKind::Dynamic, at, shape);
        }
    }
    for (n, x) in [(810, -20.0), (811, -20.0), (812, -18.8)] {
        let at = if n == 810 { [x, 3.0, 5.0] } else { [x, 0.4, 0.0] };
        add(&mut pw, n, BodyKind::Dynamic, at, Geometry::Box { half_extents: [0.4; 3] });
    }
    let hangs = JointDesc::Spherical { a: oid(810), b: None, anchor_a: [0.0, 1.0, 0.0], anchor_b: [-20.0, 4.0, 5.0] };
    pw.add_joint(JointKey(1), &hangs).unwrap();
    let joined =
        JointDesc::Weld { a: oid(811), b: Some(oid(812)), anchor_a: [0.6, 0.0, 0.0], anchor_b: [-0.6, 0.0, 0.0] };
    pw.add_joint(JointKey(2), &joined).unwrap();
    pw.add_player(oid(WALKER), [0.0, 0.0, -8.0], &PLAYER).unwrap();
    for _ in 0..240 {
        step(&mut pw, [0.0; 2]);
    }
    assert!(!pw.is_awake(oid(30)).unwrap(), "the piles rest");
    pw
}

fn step(pw: &mut PhysicsWorld, walk: [f32; 2]) {
    let input = MoverInput { walk, ..MoverInput::default() };
    pw.move_player(oid(WALKER), &input, &[], &PLAYER, DT).unwrap();
    pw.step(DT).unwrap();
}

/// What only the donor saw, over 40 frames: pile 0 pushed over onto pile 1, a cube more and one gone, a wall gone and
/// another come, a joint undone and one made, and the player elsewhere.
fn donor(pw: &mut PhysicsWorld) {
    for n in 0..PER {
        pw.push(oid(n), Push::Impulse([2.0, 0.3, 0.0])).unwrap();
    }
    pw.remove_body(oid(25)).unwrap();
    add(pw, NEW, BodyKind::Dynamic, [spot(3)[0], 3.0, spot(3)[1]], Geometry::Box { half_extents: [0.2, 0.3, 0.4] });
    pw.remove_body(oid(WALL)).unwrap();
    add(pw, NEW + 1, BodyKind::Static, [10.0, 0.5, -10.0], Geometry::Box { half_extents: [1.0, 0.5, 0.2] });
    pw.remove_joint(JointKey(2)).unwrap();
    let hangs = JointDesc::Spherical { a: oid(812), b: None, anchor_a: [0.0; 3], anchor_b: [-18.8, 0.4, 0.0] };
    pw.add_joint(JointKey(9), &hangs).unwrap();
    for _ in 0..40 {
        step(pw, [1.0, 0.0]);
    }
}

/// And what only the other saw, over `frames`: another pile pushed, a cube the donor doesn't have, one more gone.
fn mine(pw: &mut PhysicsWorld, frames: u32) {
    pw.push(oid(41), Push::Impulse([0.0, 2.0, 0.5])).unwrap();
    pw.remove_body(oid(52)).unwrap();
    add(pw, NEW + 2, BodyKind::Dynamic, [spot(6)[0], 2.5, spot(6)[1]], Geometry::Box { half_extents: [0.4; 3] });
    for _ in 0..frames {
        step(pw, [0.0, 1.0]);
    }
}

fn image(pw: &mut PhysicsWorld) -> GroupedImage {
    pw.save_grouped(None).unwrap().0
}

/// The objects whose groups' digests differ, and the statics either side changed: what a walk down two trees finds.
fn differ(a: &GroupedImage, b: &GroupedImage) -> BTreeSet<ObjectId> {
    let digests = |i: &GroupedImage| -> BTreeMap<ObjectId, (Vec<ObjectId>, Digest)> {
        let (_, _, groups) = i.physics_hash_and_groups().unwrap();
        groups.into_iter().map(|g| (g.key, (g.members, g.hash))).collect()
    };
    let (a, b) = (digests(a), digests(b));
    let one_way = |x: &BTreeMap<_, (Vec<ObjectId>, Digest)>, y: &BTreeMap<_, (Vec<ObjectId>, Digest)>| {
        x.iter().filter(|(k, v)| y.get(*k) != Some(*v)).flat_map(|(_, v)| v.0.clone()).collect::<Vec<ObjectId>>()
    };
    let mut out: BTreeSet<ObjectId> = one_way(&a, &b).into_iter().chain(one_way(&b, &a)).collect();
    out.extend([oid(WALL), oid(NEW + 1)]);
    out
}

/// `own` with what `theirs` has of `ids`, and of whatever else belongs to it. How often it had to ask, and the last part.
fn repaired(own: &GroupedImage, theirs: &GroupedImage, ids: BTreeSet<ObjectId>) -> (GroupedImage, u32, Vec<u8>) {
    let mut ids = ids;
    for asked in 1..20 {
        let part = theirs.part(&ids.iter().copied().collect::<Vec<_>>()).unwrap();
        match own.with_part(&part) {
            Ok(done) => return (done, asked, part),
            Err(PartError::NotClosed(more)) => {
                assert!(!more.is_empty() && more.iter().all(|m| ids.insert(*m)), "each answer asks for something new");
            }
            Err(e) => panic!("{e}"),
        }
    }
    panic!("no end of asking");
}

/// The case that decides (@diverge-eng): the result is the donor's state and stays it, though the two sides grouped
/// their bodies differently, and in a world at another step.
#[test]
fn a_repair_by_parts_gives_the_donors_state_and_its_future() {
    let mut there = build();
    donor(&mut there);
    let theirs = image(&mut there);
    let at = there.physics_hash().unwrap();
    assert_eq!(theirs.physics_hash(), Some(at));
    for frames in [40, 31, 57] {
        let mut here = build();
        mine(&mut here, frames);
        let own = image(&mut here);
        assert!(theirs.group_of(oid(0)).unwrap().members.iter().any(|m| (10..18).any(|n| *m == oid(n))), "0 on 1");
        assert!(!own.group_of(oid(0)).unwrap().members.contains(&oid(10)), "but not here");

        let ids = differ(&own, &theirs);
        let (done, _, part) = repaired(&own, &theirs, ids.clone());
        assert_eq!(done.physics_hash(), Some(at), "{frames}: the donor's state");
        assert_eq!(done.step, theirs.step);
        let whole = there.save_transfer().unwrap().to_bytes().len();
        println!("{frames}: a part of {} bytes for {} objects, the whole state {whole}", part.len(), ids.len());
        assert!(part.len() * 2 < whole);
        // A pile nobody touched is still this side's own image.
        let kept = own.group_of(oid(100)).unwrap();
        assert!(Arc::ptr_eq(kept, done.group_of(oid(100)).unwrap()) && !part.is_empty());

        // Into the world that was wrong, into a new one, and the donor beside them.
        let key = Keyframe::Grouped(done);
        let mut fresh = PhysicsWorld::from_keyframe_with(*here.config(), &key, &here.registry_snapshot()).unwrap();
        here.restore_keyframe(&key).unwrap();
        let mut straight = build();
        donor(&mut straight);
        for f in 0..200u32 {
            let hash = straight.physics_hash().unwrap();
            assert_eq!([here.physics_hash().unwrap(), fresh.physics_hash().unwrap()], [hash; 2], "{frames}: frame {f}");
            for pw in [&mut here, &mut fresh, &mut straight] {
                if f == 60 {
                    pw.push(oid(103), Push::Impulse([0.0, 2.0, 0.0])).unwrap();
                }
                step(pw, [0.0, -1.0]);
            }
        }
    }
}

/// Asked for one body of a group that differs, a part says what else belongs to it, until it is whole; the donor's group
/// reaches further than one's own, and one's own further than the donor's. A static it leans on is named too.
#[test]
fn a_part_that_isnt_closed_names_what_is_missing() {
    let (mut there, mut here) = (build(), build());
    donor(&mut there);
    mine(&mut here, 40);
    let (theirs, own) = (image(&mut there), image(&mut here));
    // The donor never had this side's new cube, which is in one group with pile 6 here.
    let Err(PartError::NotClosed(more)) = own.with_part(&theirs.part(&[oid(NEW + 2)]).unwrap()) else {
        panic!("this side's new cube lies on pile 6")
    };
    assert!(more.contains(&oid(60)) && !more.contains(&oid(NEW + 2)), "{more:?}");
    // The other way round: piles 0 and 1 are one group there, and the wall that pile 0 stands by here went.
    let Err(PartError::NotClosed(more)) = theirs.with_part(&own.part(&[oid(0)]).unwrap()) else {
        panic!("piles 0 and 1 are one group there")
    };
    assert!(more.contains(&oid(10)) && more.contains(&oid(WALL)) && !more.contains(&oid(0)), "{more:?}");
    let (_, asked, _) = repaired(&theirs, &own, BTreeSet::from([oid(0)]));
    assert!(asked > 1);

    // A joint to the world, whose anchor this side never had.
    let mut bare = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let empty = image(&mut bare);
    let Err(PartError::NotClosed(more)) = empty.with_part(&theirs.part(&[oid(810)]).unwrap()) else {
        panic!("it hangs on the anchor")
    };
    assert_eq!(more, [ANCHOR]);
    // From nothing at all, asking until it is whole.
    let all: BTreeSet<ObjectId> = there.objects().collect();
    let (done, _, _) = repaired(&empty, &theirs, all);
    assert_eq!(done.physics_hash(), Some(there.physics_hash().unwrap()));
    let key = Keyframe::Grouped(done);
    let made = PhysicsWorld::from_keyframe_with(*bare.config(), &key, &bare.registry_snapshot()).unwrap();
    assert_eq!(made.physics_hash().unwrap(), there.physics_hash().unwrap());
}

/// (Case 12) The same state is the same bytes: stepped again from a kept state, and in a world where other things happened before. What players tell each other of a thing goes by the hash of its
/// part, so what differs only in Box3D's slots was told anew after every step done again, and each time all others took it for something new. Red with the contacts, the joints, the islands or
/// the static bodies as Box3D has them.
#[test]
fn the_same_state_is_the_same_bytes_whatever_happened_before() {
    let mut one = build();
    donor(&mut one);
    let kept = Keyframe::Grouped(image(&mut one));
    // Every group by itself, as one is told, and what each of them says of the static bodies it leans on.
    let told = |pw: &mut PhysicsWorld| -> (Digest, BTreeMap<ObjectId, Vec<u8>>) {
        let state = image(pw);
        let (_, _, groups) = state.physics_hash_and_groups().unwrap();
        let parts = groups.into_iter().map(|g| (g.key, state.part(&g.members).unwrap())).collect();
        (pw.physics_hash().unwrap(), parts)
    };
    let on = |pw: &mut PhysicsWorld| {
        let mut all = Vec::new();
        for f in 0..90u32 {
            if f == 5 {
                (30..34).for_each(|n| pw.push(oid(n), Push::Impulse([1.5, 0.5, 1.0])).unwrap());
            }
            step(pw, [0.0, -1.0]);
            all.push(told(pw));
        }
        all
    };
    let first = on(&mut one);
    let mut other = build();
    mine(&mut other, 57);
    for (pw, what) in [(&mut one, "stepped again"), (&mut other, "where other things happened")] {
        pw.restore_keyframe(&kept).unwrap();
        for (f, ((hash, parts), (was, before))) in on(pw).into_iter().zip(&first).enumerate() {
            assert_eq!(hash, *was, "{what}: the same state after {f}");
            assert_eq!(parts.len(), before.len());
            let differ: Vec<_> = parts.iter().filter(|(k, v)| before.get(k) != Some(v)).map(|(k, _)| *k).collect();
            assert!(differ.is_empty(), "{what}, after {f}: {} of {} groups in other bytes", differ.len(), parts.len());
        }
    }
}

/// Asked about what didn't change, this side keeps its own images; an object neither side has is no trouble.
#[test]
fn what_comes_out_the_same_stays_shared() {
    let (mut a, mut b) = (build(), build());
    let (own, theirs) = (image(&mut a), image(&mut b));
    let ids: Vec<ObjectId> = a.objects().chain([ANCHOR, oid(5000), ObjectId::NONE]).collect();
    let done = own.with_part(&theirs.part(&ids).unwrap()).unwrap();
    let mut changed = Vec::new();
    own.groups.diff(&done.groups, |id, _, _| changed.push(id));
    assert!(changed.is_empty(), "{changed:?}");
    assert_eq!(done.statics_gen, own.statics_gen, "the same statics");
    assert_eq!(done.physics_hash(), own.physics_hash());
}

/// Every byte of a part changed, and the part cut short at every length: refused, or an image whose hash tells, or one
/// that is the donor's state in every way that counts (the bytes of a slot nobody reads).
/// Never a panic. Debug builds take every seventh.
#[test]
fn any_bytes_are_refused_or_told_by_the_hash() {
    let (mut there, mut here) = (build(), build());
    donor(&mut there);
    mine(&mut here, 40);
    let (theirs, own) = (image(&mut there), image(&mut here));
    let signed = theirs.physics_hash();
    // A small world to hash, with each kind of thing in the part.
    let ids: Vec<ObjectId> = [800, 801, 810, 811, 812, WALKER, SHEET, NEW + 1, 5000].map(oid).to_vec();
    let part = theirs.part(&ids).unwrap();
    let honest = own.with_part(&part).unwrap().physics_hash();
    assert_ne!(honest, signed, "the piles are still this side's");
    let every = if cfg!(debug_assertions) { 7 } else { 1 };
    let (mut refused, mut told, mut same) = (0, 0, 0);
    let mut check = |bytes: &[u8], what: &str| match own.with_part(bytes) {
        Err(_) => refused += 1,
        Ok(i) if i.physics_hash() != honest => told += 1,
        Ok(i) => {
            same += 1;
            let key = Keyframe::Grouped(i);
            let pw = PhysicsWorld::from_keyframe_with(*here.config(), &key, &here.registry_snapshot());
            assert_eq!(pw.unwrap().physics_hash().ok(), honest, "{what}");
        }
    };
    let mut r = 0x1234_5678_9abc_def1u64;
    for at in (0..part.len()).step_by(every) {
        r = r.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        for with in [1 << (r >> 61), 0xff, (r >> 40) as u8 | 1] {
            let mut bytes = part.clone();
            bytes[at] ^= with;
            check(&bytes, &format!("byte {at} ^ {with:#x}"));
        }
        check(&part[..at], &format!("cut at {at}"));
    }
    println!("{} bytes: {refused} refused, {told} told by the hash, {same} the same state", part.len());
    assert!(refused > part.len() / every && told > 1000 / every && same < told);
}

/// A part of a state with other settings is refused, whatever it holds.
#[test]
fn other_settings_are_refused() {
    let mut a = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let mut b = PhysicsWorld::new(PhysicsConfig { gravity: [0.0, -5.0, 0.0], ..PhysicsConfig::engine() }).unwrap();
    let (own, theirs) = (image(&mut a), image(&mut b));
    assert!(matches!(own.with_part(&theirs.part(&[]).unwrap()), Err(PartError::Bad(_))));
    assert!(own.with_part(&own.part(&[]).unwrap()).is_ok());
}
