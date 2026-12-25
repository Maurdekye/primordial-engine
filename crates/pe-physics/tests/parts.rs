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

fn all_of(i: &GroupedImage) -> Vec<u8> {
    i.part(&i.objects().collect::<Vec<_>>()).unwrap()
}

/// Two machines with the same state write the same bytes, also where the one got there by itself and the other had other things before and took the state over: their Box3D numbers the
/// contacts, joints and static bodies otherwise. So somebody who has most of a state is sent only what differs. Red with the contacts, or the static bodies, written in the order of
/// each world's own numbers.
#[test]
fn the_same_state_has_the_same_bytes_on_every_machine() {
    let (mut there, mut here) = (build(), build());
    donor(&mut there);
    mine(&mut here, 40);
    here.restore_keyframe(&Keyframe::Grouped(image(&mut there))).unwrap();
    for f in 0..120u32 {
        let (a, b) = (image(&mut there), image(&mut here));
        assert_eq!(a.physics_hash(), b.physics_hash(), "frame {f}");
        assert!(all_of(&a) == all_of(&b), "frame {f}: the same state in other bytes");
        for pw in [&mut there, &mut here] {
            // A pile that rests, and one that both took over.
            if f == 10 {
                pw.push(oid(103), Push::Impulse([1.0, 2.0, 0.0])).unwrap();
                pw.push(oid(2), Push::Impulse([0.0, 2.0, 1.0])).unwrap();
            }
            step(pw, [0.0, -1.0]);
        }
    }
}

/// The whole state goes through the bytes into a new world and into one that had other things before, and from there on both go on just like the one it came from, though what they read is in
/// another order there: piles that rest are pushed awake and come apart, a box on a mesh is pushed about, and everything comes to rest again (@engine-architect). Red with a contact left
/// out of the bytes.
#[test]
fn a_state_read_from_its_bytes_goes_on_the_same() {
    let mut there = build();
    // A plank on three boxes with another one on it: once it wakes, its contacts get their colours by their keys, not by their place in a list (@vdw-physics).
    const PLANK: u32 = 970;
    let low = (1..4).map(|n| (n, [f64::from(n) - 32.0, 0.4, -20.0], [0.4; 3]));
    for (n, at, half_extents) in
        low.chain([(0, [-30.0, 0.92, -20.0], [1.5, 0.1, 0.4]), (4, [-30.0, 1.44, -20.0], [0.4; 3])])
    {
        add(&mut there, PLANK + n, BodyKind::Dynamic, at, Geometry::Box { half_extents });
    }
    for _ in 0..150 {
        step(&mut there, [0.0; 2]);
    }
    donor(&mut there);
    let theirs = image(&mut there);
    // The anchor of what hangs on the world is no object of its own.
    let bytes = theirs.part(&theirs.objects().chain([ANCHOR]).collect::<Vec<_>>()).unwrap();
    let mut bare = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    // Nothing of it was here, so nothing stays as this side had it.
    let key = Keyframe::Grouped(image(&mut bare).with_part(&bytes).unwrap());
    let mut fresh = PhysicsWorld::from_keyframe_with(*bare.config(), &key, &bare.registry_snapshot()).unwrap();
    let mut here = build();
    mine(&mut here, 40);
    here.restore_keyframe(&key).unwrap();
    let (mut woke, mut rests) = (false, 0);
    for f in 0..400u32 {
        let hash = there.physics_hash().unwrap();
        assert_eq!([fresh.physics_hash().unwrap(), here.physics_hash().unwrap()], [hash; 2], "frame {f}");
        if f == 10 {
            assert!([50, 103, PLANK].iter().all(|n| !there.is_awake(oid(*n)).unwrap()), "they rest");
        }
        woke |= f == 12 && [50, 53, 103, PLANK, PLANK + 1].iter().all(|n| there.is_awake(oid(*n)).unwrap());
        rests += u32::from(f > 300 && (50..54).any(|n| !there.is_awake(oid(n)).unwrap()));
        for pw in [&mut there, &mut fresh, &mut here] {
            match f {
                // Of one pile a single one at the top, of the other all of them apart.
                10 => {
                    pw.push(oid(103), Push::Impulse([0.0, 2.0, 0.5])).unwrap();
                    pw.push(oid(PLANK + 2), Push::Impulse([0.1, 0.0, 0.4])).unwrap();
                    for n in 0..PER {
                        let to = [f32::from(n as u8 % 2) - 0.5, 0.5, f32::from(n as u8 / 2 % 2) - 0.5];
                        pw.push(oid(50 + n), Push::Impulse(to)).unwrap();
                    }
                }
                20 | 60 => pw.push(oid(801), Push::Impulse([-0.1, 0.1, 0.05])).unwrap(),
                _ => {}
            }
            step(pw, [0.0, -1.0]);
        }
    }
    assert!(woke && rests > 0, "awake after the push: {woke}, at rest again for {rests} frames");
}

/// Boxes all over an uneven mesh of 800 triangles, read from their bytes, are pushed so that each looks its triangles up anew: what is stored for those it keeps is found again, and all go on
/// just alike (@chunks-reviewer). Red with a contact's triangles written by their bytes, where 256 comes before 1.
#[test]
fn bodies_on_a_large_mesh_go_on_the_same_from_their_bytes() {
    const N: u32 = 20;
    let at = |x: u32, z: u32| x * (N + 1) + z;
    let half = N as f32 / 2.0;
    let points = (0..=N).flat_map(|x| (0..=N).map(move |z| (x, z)));
    let points: Vec<[f32; 3]> =
        points.map(|(x, z)| [x as f32 - half, ((x * 7 + z * 3) % 5) as f32 * 0.03, z as f32 - half]).collect();
    let cells = (0..N).flat_map(|x| (0..N).map(move |z| (x, z)));
    let triangles: Vec<[u32; 3]> = cells
        .flat_map(|(x, z)| {
            let (a, b, c, d) = (at(x, z), at(x + 1, z), at(x + 1, z + 1), at(x, z + 1));
            [[a, d, c], [a, c, b]]
        })
        .collect();
    assert_eq!(triangles.len(), 800);
    let mesh = Geometry::Mesh { mesh: Mesh::new(&points, &triangles).unwrap(), scale: [1.0; 3], both_sides: false };
    let mut there = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    add(&mut there, SHEET, BodyKind::Static, [0.0; 3], mesh);
    let spots: Vec<(u32, [f64; 3])> =
        (0..81).map(|n| (n, [f64::from(n / 9) * 2.0 - 8.0, 0.5, f64::from(n % 9) * 2.0 - 8.0])).collect();
    for &(n, spot) in &spots {
        add(&mut there, n, BodyKind::Dynamic, spot, Geometry::Box { half_extents: [0.8, 0.2, 0.8] });
    }
    for _ in 0..60 {
        there.step(DT).unwrap();
    }
    let mut bare = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let key = Keyframe::Grouped(image(&mut bare).with_part(&all_of(&image(&mut there))).unwrap());
    let mut fresh = PhysicsWorld::from_keyframe_with(*bare.config(), &key, &bare.registry_snapshot()).unwrap();
    for f in 0..120u32 {
        assert_eq!(fresh.physics_hash().unwrap(), there.physics_hash().unwrap(), "frame {f}");
        for pw in [&mut there, &mut fresh] {
            if f == 5 || f == 40 {
                let to = if f == 5 { [4.0, 0.0, 2.0] } else { [0.0, 0.0, 4.0] };
                spots.iter().for_each(|(n, _)| pw.push(oid(*n), Push::Impulse(to)).unwrap());
            }
            pw.step(DT).unwrap();
        }
    }
    let went = |(n, was): &(u32, [f64; 3])| {
        let is = there.pose(oid(*n)).unwrap().position;
        (is[0] - was[0]).hypot(is[2] - was[2])
    };
    let far = spots.iter().filter(|x| went(x) > 0.5).count();
    println!("{far} of {} went more than half a metre", spots.len());
    assert!(far > 60, "they slide");
}

/// Something new, with a shape that nothing else has and an id before all others: what is written of the others stays as it was. Red with the geometry named by its place.
#[test]
fn something_new_leaves_the_bytes_of_the_rest() {
    let mut pw = build();
    let was = all_of(&image(&mut pw));
    let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.21, 0.32, 0.43] }).with_density(0.0);
    let new = BodyDesc::new(BodyKind::Static, [0.0, -40.0, 0.0]).with_shape(shape);
    pw.add_body(ObjectId::from_u128(1), &new).unwrap();
    let is = all_of(&image(&mut pw));
    let same = was.iter().rev().zip(is.iter().rev()).take_while(|(a, b)| a == b).count();
    println!("{same} bytes of {} are the same up to the end", was.len());
    assert!(is.len() > was.len() && same > was.len() / 4 * 3, "{same} of {}", was.len());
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
