//! Player bodies on the real replica (world-model.md 8.2; the friend test's locomotion, L3): pe-replica's drive walks
//! each member's body with pe-physics's mover once a frame, before the hands, and the view's rig and heads follow the
//! bodies. On the plane, which gives each member a body at its feet with its hands as children.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_replica::mock::MockClock;
use pe_replica::offloop::OffLoop;
use pe_replica::world::{WorldModel, apply_order};
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    Class, DomainId, EntrySource, Frame, Hash, HostTime, LineId, MemberKey, ObjectId, Offset, Pos, Replica,
    SignedEntry, ViewFlags,
};
use pe_sim::Transform;
use pe_world::components::{Collider, RigidBody, body_kind, shape_kind};
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::preset::{Preset, Session, m1_session};
use pe_world::{BlobStore, BodyHandPose, GENESIS, Input, MoveSample, PlayerKind, World, perm};

const LINE: LineId = LineId(Hash([7; 32]));
const K: u64 = 8;
const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_000_000_000) };
const HEAD: [f32; 3] = [0.0, 1.6, 0.0];

fn keys() -> TestKeys {
    TestKeys::new(3, 2)
}

fn member(i: usize) -> MemberKey {
    keys().key(i)
}

fn plane() -> World {
    let keys = keys();
    let s = Session {
        seed: 5,
        origin: Pos::ORIGIN,
        preset: Preset::Plane,
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: vec![(keys.key(0), perm::ADMIN | perm::EDITOR), (keys.key(1), perm::EDITOR)],
    };
    m1_session(&s, BlobStore::default()).expect("the plane")
}

/// The plane with physics-based players (world-model.md 6.6, config item 9), as a session of that kind is founded.
fn physical_plane() -> World {
    let mut w = plane();
    w.set_player_kind(PlayerKind::Physical);
    let hands: Vec<_> = w.store().iter::<pe_world::components::Hand>().map(|(id, h)| (id, *h)).collect();
    for (id, mut h) in hands {
        h.strength = PlayerKind::Physical.strength();
        w.insert(id, h).expect("a hand of the kind's strength");
    }
    w
}

fn replica_of(world: World, local: Option<MemberKey>) -> ReplicaImpl<PeWorld> {
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
    config.cut_every = K;
    config.local = local;
    ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica")
}

/// Agreement's stand-in: entries by frame, in chain and seq order, whatever order they arrive in.
#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
}

impl Source {
    /// Agreement voids `e`: it was stepped, and is no longer in the log.
    fn void(&mut self, e: &SignedEntry) {
        let f = e.entry.stamp;
        if let Some(at) = self.entries.get_mut(&f) {
            at.retain(|x| x.id() != e.id());
        }
        self.changed = Some(self.changed.map_or(f, |c| c.min(f)));
    }

    fn add(&mut self, e: SignedEntry) {
        let f = e.entry.stamp;
        let at = self.entries.entry(f).or_default();
        at.push(e);
        at.sort_by_key(|e| (e.entry.chain, e.entry.seq));
        self.changed = Some(self.changed.map_or(f, |c| c.min(f)));
    }
}

impl EntrySource for Source {
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        Some(self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        self.changed.take()
    }
}

/// The live history's root at every grid frame to `to` (`grid_root`: a re-step's left to the keyframe, E3).
fn roots(r: &mut ReplicaImpl<PeWorld>, to: u64) -> Vec<(u64, Hash)> {
    (0..=to).step_by(K as usize).filter_map(|f| r.grid_root(Frame(f)).map(|h| (f, h))).collect()
}

fn input(b: &mut EntryBuilder, at: u64, i: &Input) -> SignedEntry {
    b.next(Class::Input, Frame(at), Bytes::from(i.encode()))
}

fn sample(stick: [i8; 2], heading: u32, jumps: u32, head: [f32; 3]) -> MoveSample {
    MoveSample { stick, stick_yaw: 0, heading, jumps, head_pos: head, head_rot: [0.0, 0.0, 0.0, 1.0], tracked: true }
}

/// A Move of one sample, held `hold` frames more.
fn walk(body: ObjectId, stick: [i8; 2], jumps: u32, hold: u8) -> Input {
    Input::Move { body, samples: vec![sample(stick, 0, jumps, HEAD)], hold }
}

fn body_of(w: &World, i: usize) -> ObjectId {
    w.body_of(member(i)).expect("the plane gives each member a body")
}

fn feet(w: &World, body: ObjectId) -> [f64; 3] {
    (w.store().world_transform(body).expect("placed").pos - Pos::ORIGIN).0
}

fn place(w: &World, id: ObjectId) -> [f64; 3] {
    (w.store().world_transform(id).expect("placed").pos - Pos::ORIGIN).0
}

/// A box `half` in half-extents at `at`, of `kind`, in genesis (an engine-made object, as a preset's).
fn add_box(w: &mut World, id: u128, at: [f64; 3], half: [f32; 3], kind: u32, density: f32) -> ObjectId {
    let id = ObjectId::from_u128(id);
    w.create(id, None, MemberKey::LOGIC, GENESIS).expect("a box");
    w.insert(id, Transform::at(Pos::ORIGIN.checked_add(Offset(at)).unwrap())).expect("its place");
    w.insert(
        id,
        RigidBody { kind, friction: 0.6, gravity_scale: 1.0, may_sleep: 1, grabbable: 1, ..RigidBody::STATIC_DEFAULT },
    )
    .expect("its body");
    w.insert(id, Collider { kind: shape_kind::BOX, density, own_density: 1, size: half, ..Collider::default() })
        .expect("its shape");
    id
}

/// Full stick forward for 60 frames walks the body about 4 m along -Z on the plane, level, with no faults; its
/// hands go with it, so an engaged hand's body stays at its place in the body, within a centimetre.
#[test]
fn a_body_walks_where_its_stick_points_and_its_hands_go_with_it() {
    let world = plane();
    let body = body_of(&world, 0);
    let start = feet(&world, body);
    let hand = ObjectId::hand(LINE, member(0), 1, Frame(0));
    let offset = [0.3, 1.2, -0.4];
    let pose =
        BodyHandPose { offset: Offset(offset), rot: [0.0, 0.0, 0.0, 1.0], grip: 1.0, engaged: true, fingers: None };
    let mut b = EntryBuilder::on_line(&keys(), 0, LINE);
    let mut s = Source::default();
    s.add(input(&mut b, 1, &Input::BodyHand { hand, poses: vec![pose], hold: 200 }));
    s.add(input(&mut b, 1, &walk(body, [0, 127], 0, 59)));
    let mut r = replica_of(world, Some(member(0)));
    r.advance(Frame(61), &mut s);
    let w = r.world().world();
    let end = feet(w, body);
    let d = [end[0] - start[0], end[1] - start[1], end[2] - start[2]];
    assert!(d[2] < -3.0 && d[2] > -5.1, "about 4 m forward (-Z): {d:?}");
    assert!(d[0].abs() < 1e-3 && d[1].abs() < 0.01, "straight and level: {d:?}");
    // The hand's physics body is where the moved body puts it, not a frame behind (7 cm at 4 m/s).
    let p = r.physics().pose(hand).expect("an engaged hand has a body").position;
    let want = [end[0] + offset[0], end[1] + offset[1], end[2] + offset[2]];
    let gap = (0..3).map(|i| (p[i] - want[i]).powi(2)).sum::<f64>().sqrt();
    assert!(gap < 0.01, "the hand follows its body: {gap} m off ({p:?} vs {want:?})");
    let hw = place(w, hand);
    assert!((0..3).all(|i| (hw[i] - want[i]).abs() < 1e-6), "the world composes the body and the hand: {hw:?}");
    // After the pack runs out the stick is zero and the body stops.
    r.advance(Frame(150), &mut s);
    let rest = feet(r.world().world(), body);
    r.advance(Frame(170), &mut s);
    let still = feet(r.world().world(), body);
    assert!((0..3).all(|i| (rest[i] - still[i]).abs() < 1e-6), "at rest once the stick is zero: {rest:?} {still:?}");
    assert_eq!(r.faults(), 0);
}

/// The physics step writes only what the order's table says it writes (pe-replica `physics_fields`, logic.md 3.5): over
/// frames with no entries and no scripts, while a body walks and its hand follows, the only rows that change are the
/// table's writes (`Transform`'s chunk, pos and rot, field by field, and `BodyState`) and `Player`, whose `moved` and
/// `prev_feet` the world's `end_frame` writes.
#[cfg(feature = "logic")]
#[test]
fn the_physics_step_writes_only_the_order_s_physics_fields() {
    use pe_sim::ComponentId;
    let world = plane();
    let body = body_of(&world, 0);
    let hand = ObjectId::hand(LINE, member(0), 1, Frame(0));
    let pose = BodyHandPose {
        offset: Offset([0.3, 1.2, -0.4]),
        rot: [0.0, 0.0, 0.0, 1.0],
        grip: 1.0,
        engaged: true,
        fingers: None,
    };
    let mut b = EntryBuilder::on_line(&keys(), 0, LINE);
    let mut s = Source::default();
    s.add(input(&mut b, 1, &Input::BodyHand { hand, poses: vec![pose], hold: 200 }));
    s.add(input(&mut b, 1, &walk(body, [0, 127], 0, 59)));
    let mut r = replica_of(world, Some(member(0)));
    // The plane's only world body is the static ground (players and hands are the replica's own bodies), so its
    // `BodyState` never changes here; peworld.rs's grab-and-throw test checks that write.
    let mut moved = false;
    for f in 10..40u64 {
        r.advance(Frame(f), &mut s);
        let before = r.world().world().store().clone();
        r.advance(Frame(f + 1), &mut s);
        let after = r.world().world().store();
        let player: [ComponentId; 1] = [pe_world::components::ids::PLAYER];
        moved |= only_physics_writes(&before, after, &player).unwrap_or_else(|e| panic!("frame {f}: {e}"));
    }
    assert!(moved, "the body walked, so poses changed");
    assert_eq!(r.faults(), 0);
}

/// Whether `before` and `after` differ only in what `writes` (the physics table's) lists: a whole component, or the
/// named fields of one, compared field by field over the rows both stores hold.
#[cfg(feature = "logic")]
fn only_physics_writes(
    before: &pe_sim::SimStore,
    after: &pe_sim::SimStore,
    also: &[pe_sim::ComponentId],
) -> Result<bool, String> {
    let table = pe_replica::logic::physics_fields();
    let mut moved = false;
    for d in after.registry().iter() {
        let c = d.id();
        if before.same_rows(after, c) || also.contains(&c) || table.writes.contains(&(c, pe_logic::run::WHOLE)) {
            continue;
        }
        let written: Vec<u32> = table.writes.iter().filter(|f| f.0 == c).map(|f| f.1).collect();
        let (old, new) = (before.rows(c), after.rows(c));
        if written.is_empty() || !old.clone().map(|r| r.0).eq(new.clone().map(|r| r.0)) {
            return Err(format!("{} changed, and the physics table doesn't list it", d.name()));
        }
        for ((_, was), (o, is)) in old.zip(new) {
            for (i, f) in d.fields().iter().enumerate() {
                let at = f.offset as usize;
                let len = (f.kind.size() * f.count) as usize;
                if was[at..at + len] != is[at..at + len] {
                    if !written.contains(&(i as u32)) {
                        return Err(format!(
                            "{}.{} of {o:?} changed, and the physics table doesn't list it",
                            d.name(),
                            f.name
                        ));
                    }
                    moved |= c == pe_sim::ComponentId::TRANSFORM;
                }
            }
        }
    }
    Ok(moved)
}

/// A press (the press count rising) jumps once, about 0.9 m, and the body lands where it stood; the first sample a
/// body gets adopts its count without a jump, and a re-sent count never jumps again.
#[test]
fn a_press_jumps_once_and_lands() {
    let world = plane();
    let body = body_of(&world, 0);
    let ground = feet(&world, body)[1];
    let mut b = EntryBuilder::on_line(&keys(), 0, LINE);
    let mut s = Source::default();
    s.add(input(&mut b, 1, &walk(body, [0, 0], 5, 0)));
    s.add(input(&mut b, 30, &walk(body, [0, 0], 6, 0)));
    s.add(input(&mut b, 40, &walk(body, [0, 0], 6, 0)));
    let mut r = replica_of(world, None);
    let mut top = f64::MIN;
    let mut before = f64::MIN;
    for n in 2..=160u64 {
        r.advance(Frame(n), &mut s);
        let y = feet(r.world().world(), body)[1];
        if n <= 30 {
            before = before.max(y);
        }
        top = top.max(y);
    }
    assert!((before - ground).abs() < 0.01, "no jump from the first sample: {before} vs {ground}");
    assert!(top - ground > 0.6 && top - ground < 1.2, "one jump of about 0.9 m: {}", top - ground);
    let end = feet(r.world().world(), body)[1];
    assert!((end - ground).abs() < 0.01, "landed: {end} vs {ground}");
    assert_eq!(r.faults(), 0);
}

/// An obstacle put in a world before the walk, from the walker's feet: its id and where it is.
type Obstacle = dyn Fn(&mut World, [f64; 3]) -> (ObjectId, [f64; 3]);

/// A heavy crate (500 kg, over the mover's 40 kg) blocks the body and is not moved; a light box (4 kg) in its way is
/// shoved ahead of it (user 5c, @coordinator-opus). Two runs, one obstacle each.
#[test]
fn a_heavy_crate_blocks_the_body_and_a_light_box_is_shoved() {
    let walk_into = |obstacle: &Obstacle| {
        let mut world = plane();
        let body = body_of(&world, 0);
        let f0 = feet(&world, body);
        let (id, at) = obstacle(&mut world, f0);
        let mut b = EntryBuilder::on_line(&keys(), 0, LINE);
        let mut s = Source::default();
        s.add(input(&mut b, 1, &walk(body, [0, 127], 0, 90)));
        let mut r = replica_of(world, None);
        r.advance(Frame(100), &mut s);
        assert_eq!(r.faults(), 0);
        let w = r.world().world();
        (feet(w, body), at, place(w, id))
    };
    let heavy = |w: &mut World, f0: [f64; 3]| {
        let at = [f0[0], f0[1] + 0.5, f0[2] - 2.5];
        (add_box(w, 0xC0FFEE, at, [0.5, 0.5, 0.5], body_kind::DYNAMIC, 500.0), at)
    };
    let (end, at, c) = walk_into(&heavy);
    // The capsule's radius is 0.25 m: the feet stop at the crate's near face plus about that.
    let near_face = at[2] + 0.5;
    assert!(end[2] > near_face + 0.2 && end[2] < near_face + 0.4, "blocked: feet z {} vs face {near_face}", end[2]);
    assert!((0..3).all(|i| (c[i] - at[i]).abs() < 0.01), "the crate didn't move: {c:?} from {at:?}");
    let light = |w: &mut World, f0: [f64; 3]| {
        let at = [f0[0], f0[1] + 0.1, f0[2] - 1.0];
        (add_box(w, 0xC0FFEF, at, [0.1, 0.1, 0.1], body_kind::DYNAMIC, 500.0), at)
    };
    let (end, at, l) = walk_into(&light);
    assert!(end[2] < at[2] - 1.0, "the body walked on past where the box was: {end:?}");
    assert!(l[2] < at[2] - 0.2, "the light box was shoved ahead: {l:?} from {at:?}");
}

/// The user's 6(b): a head that walks into a wall moves the body only up to the wall, and the view's rig is pushed
/// back so the tracked head stays over the feet, out of the wall.
#[test]
fn a_head_walking_into_a_wall_pushes_the_body_and_the_view_out() {
    let mut world = plane();
    let body = body_of(&world, 0);
    let f0 = feet(&world, body);
    let wall_z = f0[2] - 0.6;
    add_box(&mut world, 0xBA11, [f0[0], f0[1] + 1.0, wall_z - 0.1], [2.0, 1.0, 0.1], body_kind::STATIC, 1000.0);
    let mut b = EntryBuilder::on_line(&keys(), 0, LINE);
    let mut s = Source::default();
    // The head walks 1 m forward in the room over 1 s (16 samples a pack, 4 packs), then stays.
    let mut k = 0u32;
    for pack in 0..4u64 {
        let samples = (0..16)
            .map(|_| {
                k += 1;
                let z = -(f64::from(k.min(60)) / 60.0) as f32;
                sample([0, 0], 0, 0, [0.0, 1.6, z])
            })
            .collect();
        s.add(input(&mut b, 1 + 16 * pack, &Input::Move { body, samples, hold: if pack == 3 { 100 } else { 0 } }));
    }
    let mut r = replica_of(world, Some(member(0)));
    r.advance(Frame(120), &mut s);
    let end = feet(r.world().world(), body);
    assert!(end[2] > wall_z + 0.2 && end[2] < wall_z + 0.3, "the body stops at the wall: {} vs {wall_z}", end[2]);
    let v = r.view();
    let rig = v.local_rig;
    // The head is 1 m forward in the room; the rig is pushed back so that it stands over the feet.
    let head_world = rig.pos.checked_add(Offset([0.0, 1.6, -1.0])).unwrap();
    let off = (head_world - Pos::ORIGIN).0;
    assert!((off[0] - end[0]).abs() < 1e-6 && (off[2] - end[2]).abs() < 1e-6, "head over the feet: {off:?} {end:?}");
    assert!(off[2] > wall_z, "the view is out of the wall");
    assert_eq!(r.faults(), 0);
}

/// Two members walking, one jumping and turning: a replica that hears one member's moves late rolls back and steps
/// the same roots at every cut as one that heard them in time.
#[test]
fn late_moves_roll_back_to_the_same_roots() {
    const TO: u64 = 200;
    let world = plane();
    let (b0, b1) = (body_of(&world, 0), body_of(&world, 1));
    let mut e0 = EntryBuilder::on_line(&keys(), 0, LINE);
    let mut e1 = EntryBuilder::on_line(&keys(), 1, LINE);
    let a: Vec<SignedEntry> = vec![
        input(&mut e0, 3, &walk(b0, [40, 127], 0, 40)),
        input(&mut e0, 50, &Input::Move { body: b0, samples: vec![sample([0, 90], 1 << 29, 1, HEAD)], hold: 30 }),
    ];
    let c: Vec<SignedEntry> =
        vec![input(&mut e1, 5, &walk(b1, [-127, 0], 2, 30)), input(&mut e1, 60, &walk(b1, [0, -127], 3, 50))];
    let mut on_time = Source::default();
    a.iter().chain(&c).cloned().for_each(|e| on_time.add(e));
    let mut one = replica_of(world.clone(), None);
    one.advance(Frame(TO + 1), &mut on_time);
    let mut late = Source::default();
    a.iter().cloned().for_each(|e| late.add(e));
    let mut two = replica_of(world, None);
    two.advance(Frame(100), &mut late);
    c.iter().cloned().for_each(|e| late.add(e));
    two.advance(Frame(TO + 1), &mut late);
    assert_eq!(roots(&mut two, TO), roots(&mut one, TO));
    let (w1, w2) = (one.world().world(), two.world().world());
    assert_eq!(feet(w1, b0), feet(w2, b0));
    assert_eq!(feet(w1, b1), feet(w2, b1));
    assert!(feet(w1, b1) != feet(&plane(), b1), "member 1 moved");
    assert_eq!((one.faults(), two.faults()), (0, 0));
}

/// A member's leave removes its body from the world and its player from the physics; the other's stays.
#[test]
fn a_leave_removes_the_leaver_s_player() {
    let world = plane();
    let (b0, b1) = (body_of(&world, 0), body_of(&world, 1));
    let mut e1 = EntryBuilder::on_line(&keys(), 1, LINE);
    let mut s = Source::default();
    s.add(input(&mut e1, 2, &walk(b1, [0, 127], 0, 10)));
    s.add(e1.next(Class::Protocol, Frame(12), Bytes::from_static(pe_seams::LEAVE)));
    let mut r = replica_of(world, None);
    r.advance(Frame(10), &mut s);
    assert!(r.physics().is_player(b0) && r.physics().is_player(b1));
    r.advance(Frame(20), &mut s);
    assert!(r.world().world().body_of(member(1)).is_none(), "the leaver's body is gone");
    assert!(!r.physics().has_body(b1), "and its player");
    assert!(r.physics().is_player(b0), "the other's stays");
    assert_eq!(r.faults(), 0);
}

/// S5 v1.12: the view's rig follows the local member's body (the head over the feet, turned by the heading), one
/// head per body in member order with `own` on the local member's, and OWN_BODY only on the local member's body.
#[test]
fn the_view_s_rig_follows_my_body_and_carries_every_head() {
    let world = plane();
    let (b0, b1) = (body_of(&world, 0), body_of(&world, 1));
    let mut e0 = EntryBuilder::on_line(&keys(), 0, LINE);
    let mut e1 = EntryBuilder::on_line(&keys(), 1, LINE);
    let turned = 1u32 << 30; // a quarter turn left: forward is -X
    let head = [0.2, 1.5, -0.3];
    let mut s = Source::default();
    s.add(input(&mut e0, 1, &Input::Move { body: b0, samples: vec![sample([0, 127], turned, 0, head)], hold: 30 }));
    s.add(input(&mut e1, 1, &walk(b1, [0, 0], 0, 0)));
    let mut r = replica_of(world, Some(member(0)));
    r.advance(Frame(31), &mut s);
    let w = r.world().world();
    let f = feet(w, b0);
    assert!(f[0] < -1.0, "walked toward -X after the quarter turn: {f:?}");
    let v = r.view();
    let rig = v.local_rig;
    // The rig turned by the heading, so the head's rig-frame pose lands over the feet.
    let (c, sn) = pe_replica::players::turn(turned);
    let h = [c * f64::from(head[0]) + sn * f64::from(head[2]), -sn * f64::from(head[0]) + c * f64::from(head[2])];
    let at = (rig.pos.checked_add(Offset([h[0], 1.5, h[1]])).unwrap() - Pos::ORIGIN).0;
    assert!((at[0] - f[0]).abs() < 1e-5 && (at[2] - f[2]).abs() < 1e-5, "head over the feet: {at:?} vs {f:?}");
    assert_eq!(rig.rotation, pe_replica::players::heading_rotation(turned));
    let mut members = [member(0), member(1)];
    members.sort();
    assert_eq!(v.heads.iter().map(|h| h.member).collect::<Vec<_>>(), members, "one head per body, in member order");
    for hd in &v.heads {
        assert_eq!(hd.own, hd.member == member(0));
        let body = if hd.member == member(0) { b0 } else { b1 };
        let fb = feet(w, body);
        let hp = (hd.pos - Pos::ORIGIN).0;
        assert!((hp[0] - fb[0]).abs() < 1e-9 && (hp[2] - fb[2]).abs() < 1e-9, "a head over its feet");
    }
    for o in &v.objects {
        assert_eq!(o.flags.contains(ViewFlags::OWN_BODY), o.body_of == Some(member(0)), "{:?}", o.id);
        assert!(o.hand_of.is_none() || o.body_of.is_none(), "a hand is never a body part");
    }
    // Without a local member the rig stays at the origin.
    let mut none = replica_of(plane(), None);
    none.advance(Frame(4), &mut Source::default());
    assert_eq!(none.view().local_rig.pos, Pos::ORIGIN);
}

fn row<T: pe_sim::Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

/// An edit creating a heavy crate (a 1 m cube of 500 kg) centred at `at`.
fn crate_edit(b: &mut EntryBuilder, f: u64, at: [f64; 3]) -> SignedEntry {
    let rows = vec![
        row(Transform::at(Pos::ORIGIN.checked_add(Offset(at)).unwrap())),
        row(RigidBody {
            kind: body_kind::DYNAMIC,
            friction: 0.6,
            gravity_scale: 1.0,
            may_sleep: 1,
            grabbable: 1,
            ..RigidBody::STATIC_DEFAULT
        }),
        row(Collider {
            kind: shape_kind::BOX,
            density: 500.0,
            own_density: 1,
            size: [0.5, 0.5, 0.5],
            ..Collider::default()
        }),
    ];
    let t = Transaction {
        inline: vec![],
        actor: Actor::Person,
        label: None,
        preconditions: vec![],
        ops: vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }],
        blobs: vec![],
    };
    b.next(Class::Edit, Frame(f), Bytes::from(t.encode()))
}

/// The other machine's edit puts a heavy crate where I stand, and I hear of it late: my replica rolls back, the mover
/// pushes my body out of the crate (6(b)), both machines agree, and my view's rig moves by the push at once, with no
/// glide (user 1a: a correction snaps).
#[test]
fn a_late_crate_where_i_stand_pushes_me_out_and_my_view_snaps() {
    let world = plane();
    let me = body_of(&world, 0);
    let f0 = feet(&world, me);
    let mut eb = EntryBuilder::on_line(&keys(), 1, LINE);
    // Its near face 0.1 m past my feet: my capsule (0.25 m) is inside it.
    let crate_at = [f0[0] + 0.6, f0[1] + 0.5, f0[2]];
    let edit = crate_edit(&mut eb, 30, crate_at);
    let mut on_time = Source::default();
    on_time.add(edit.clone());
    let mut two = replica_of(world.clone(), None);
    two.advance(Frame(120), &mut on_time);
    let mut late = Source::default();
    let mut one = replica_of(world, Some(member(0)));
    one.advance(Frame(90), &mut late);
    let before = one.view().local_rig.pos;
    assert_eq!(feet(one.world().world(), me), f0, "nothing moved me yet");
    late.add(edit);
    one.advance(Frame(91), &mut late);
    let after = one.view().local_rig.pos;
    let pushed = (after - before).0;
    assert!(pushed[0] < -0.08, "my rig moved with the push, at once: {pushed:?}");
    one.advance(Frame(120), &mut late);
    assert_eq!(roots(&mut one, 112), roots(&mut two, 112), "both machines agree");
    let end = feet(one.world().world(), me);
    assert!(crate_at[0] - 0.5 - end[0] > 0.2, "out of the crate: feet {end:?}, crate at {crate_at:?}");
    assert_eq!(end, feet(two.world().world(), me));
    assert_eq!((one.faults(), two.faults()), (0, 0));
}

/// @fable-reviewer's edge case: my own Move stepped and then voided. The replica steps again without it, so my body
/// is where the machine that never had the Move has it, and the next Move heals the heading.
#[test]
fn a_voided_move_rolls_my_walk_back_to_the_other_machine_s() {
    let world = plane();
    let me = body_of(&world, 0);
    let mut b = EntryBuilder::on_line(&keys(), 0, LINE);
    let voided =
        input(&mut b, 5, &Input::Move { body: me, samples: vec![sample([0, 127], 1 << 29, 0, HEAD)], hold: 20 });
    let next = input(&mut b, 40, &Input::Move { body: me, samples: vec![sample([0, 0], 1 << 30, 0, HEAD)], hold: 0 });
    let mut s = Source::default();
    s.add(voided.clone());
    s.add(next.clone());
    let mut one = replica_of(world.clone(), Some(member(0)));
    one.advance(Frame(30), &mut s);
    assert!(feet(one.world().world(), me) != feet(&world, me), "the Move walked me");
    s.void(&voided);
    one.advance(Frame(60), &mut s);
    let mut other = Source::default();
    other.add(next);
    let mut two = replica_of(world.clone(), None);
    two.advance(Frame(60), &mut other);
    assert_eq!(feet(one.world().world(), me), feet(two.world().world(), me), "back where the other has me");
    assert_eq!(feet(one.world().world(), me), feet(&world, me), "which is where I stood");
    assert_eq!(roots(&mut one, 56), roots(&mut two, 56));
    let heading = |r: &ReplicaImpl<PeWorld>| r.view().heads.iter().find(|h| h.body == me).map(|h| h.rotation);
    assert_eq!(heading(&one), heading(&two), "the next Move's heading on both");
}

/// A player away (present in another domain) shows as such on their head in the view, on every member's machine, until
/// their next Move brings them back: what shuts and opens the drawn body's eyes (render.md 8.5).
#[test]
fn an_away_player_s_head_says_so_until_their_next_move() {
    let world = plane();
    let (b0, b1) = (body_of(&world, 0), body_of(&world, 1));
    let mut b = EntryBuilder::on_line(&keys(), 0, LINE);
    let mut s = Source::default();
    s.add(input(&mut b, 1, &walk(b0, [0, 0], 0, 0)));
    s.add(input(&mut b, 20, &Input::Away { body: b0 }));
    s.add(input(&mut b, 60, &walk(b0, [0, 0], 0, 0)));
    let mut mine = replica_of(world.clone(), Some(member(0)));
    let mut theirs = replica_of(world, Some(member(1)));
    for (frame, want) in [(10, false), (30, true), (50, true), (70, false)] {
        for r in [&mut mine, &mut theirs] {
            r.advance(Frame(frame), &mut s);
            let v = r.view();
            let away = |body| v.heads.iter().find(|h| h.body == body).map(|h| h.away);
            assert_eq!((away(b0), away(b1)), (Some(want), Some(false)), "at frame {frame}");
        }
    }
    assert_eq!((mine.faults(), theirs.faults()), (0, 0));
}

/// A recentre (@design-reviewer's drive-side guard): the head jumps 2 m in the rig frame in one sample. The body takes
/// no room step and stays where it stood; the view's rig moves instead, so the tracked head is still over the feet.
#[test]
fn a_recentre_s_head_jump_moves_the_rig_not_the_body() {
    let world = plane();
    let me = body_of(&world, 0);
    let f0 = feet(&world, me);
    let mut b = EntryBuilder::on_line(&keys(), 0, LINE);
    let mut s = Source::default();
    s.add(input(&mut b, 1, &Input::Move { body: me, samples: vec![sample([0, 0], 0, 0, HEAD)], hold: 0 }));
    let jumped = [2.0, 1.6, 0.0];
    s.add(input(&mut b, 20, &Input::Move { body: me, samples: vec![sample([0, 0], 0, 0, jumped)], hold: 40 }));
    let mut r = replica_of(world, Some(member(0)));
    r.advance(Frame(19), &mut s);
    let rig0 = r.view().local_rig.pos;
    r.advance(Frame(60), &mut s);
    let end = feet(r.world().world(), me);
    assert!((0..3).all(|i| (end[i] - f0[i]).abs() < 1e-6), "the body stayed: {end:?} from {f0:?}");
    let moved = (r.view().local_rig.pos - rig0).0;
    assert!((moved[0] + 2.0).abs() < 1e-6 && moved[2].abs() < 1e-6, "the rig took the jump: {moved:?}");
    assert_eq!(r.faults(), 0);
}

/// The friend test of 11-27: players are walls to each other. Member 0 walks right into member 1, who
/// stands in the next slot; it stops at member 1's body and member 1 stays.
#[test]
fn a_body_walking_into_another_stops_at_it() {
    let world = plane();
    let (b0, b1) = (body_of(&world, 0), body_of(&world, 1));
    let (start0, start1) = (feet(&world, b0), feet(&world, b1));
    let mut e0 = EntryBuilder::on_line(&keys(), 0, LINE);
    let mut s = Source::default();
    s.add(input(&mut e0, 2, &walk(b0, [127, 0], 0, 80)));
    let mut r = replica_of(world, None);
    r.advance(Frame(90), &mut s);
    let w = r.world().world();
    let (a, b) = (feet(w, b0), feet(w, b1));
    let gap = 2.0 * f64::from(pe_physics::PLAYER.radius);
    assert!(start1[0] - start0[0] > gap, "the slots start apart: {start0:?} {start1:?}");
    assert!(b[0] - a[0] > gap - 0.01 && b[0] - a[0] < gap + 0.05, "member 0 stopped at member 1: {a:?} {b:?}");
    assert!((b[0] - start1[0]).abs() < 1e-3 && (b[2] - start1[2]).abs() < 1e-3, "member 1 stayed: {b:?}");
    assert_eq!(r.faults(), 0);
}

/// The two walkers' frames for [`bumping_under_lag`]: member 0 walks right from frame 2, member 1 walks left from
/// frame 3, both sending a Move every 4 frames held 8 (so each bridges the next), for 60 frames.
fn bumpers(b0: ObjectId, b1: ObjectId) -> (Vec<SignedEntry>, Vec<SignedEntry>) {
    let mut e0 = EntryBuilder::on_line(&keys(), 0, LINE);
    let mut e1 = EntryBuilder::on_line(&keys(), 1, LINE);
    let mine = (0..15).map(|k| input(&mut e0, 2 + 4 * k, &walk(b0, [127, 0], 0, 8))).collect();
    let theirs = (0..15).map(|k| input(&mut e1, 3 + 4 * k, &walk(b1, [-127, 0], 0, 8))).collect();
    (mine, theirs)
}

/// A measurement for the friend test of 11-27 (the coordinator asked for it before landing player-player collisions):
/// two members walk into each other while the other's Moves reach this machine `late` frames after their stamps
/// (one-way network delay; 3 frames is 50 ms at 60 Hz). Returns, for this machine's own body and the other's, the
/// largest correction a rollback made to where it was shown (shown at frame f, against the same frame once every
/// Move is in), and the number of frames shown more than 5 cm off.
fn bumping_under_lag(late: u64) -> ([f64; 2], [u32; 2]) {
    const TO: u64 = 90;
    let world = plane();
    let (b0, b1) = (body_of(&world, 0), body_of(&world, 1));
    let (mine, theirs) = bumpers(b0, b1);
    let mut all = Source::default();
    mine.iter().chain(&theirs).cloned().for_each(|e| all.add(e));
    let mut truth = replica_of(world.clone(), Some(member(0)));
    let mut final_at = Vec::new();
    for f in 1..=TO {
        truth.advance(Frame(f), &mut all);
        let w = truth.world().world();
        final_at.push([feet(w, b0), feet(w, b1)]);
    }
    let mut s = Source::default();
    mine.iter().cloned().for_each(|e| s.add(e));
    let mut r = replica_of(world, Some(member(0)));
    let (mut worst, mut off) = ([0.0f64; 2], [0u32; 2]);
    for f in 1..=TO {
        theirs.iter().filter(|e| e.entry.stamp.0 + late == f).cloned().for_each(|e| s.add(e));
        r.advance(Frame(f), &mut s);
        let w = r.world().world();
        for (k, body) in [b0, b1].into_iter().enumerate() {
            let (shown, real) = (feet(w, body), final_at[(f - 1) as usize][k]);
            let d = ((shown[0] - real[0]).powi(2) + (shown[2] - real[2]).powi(2)).sqrt();
            worst[k] = worst[k].max(d);
            off[k] += u32::from(d > 0.05);
        }
    }
    let w = r.world().world();
    let (a, b) = (feet(w, b0), feet(w, b1));
    assert!(b[0] - a[0] > 2.0 * f64::from(pe_physics::PLAYER.radius) - 0.01, "never through each other: {a:?} {b:?}");
    assert_eq!(roots(&mut r, TO), roots(&mut truth, TO), "the late machine ends where the on-time one does");
    (worst, off)
}

/// Prints the measurement (run with `--ignored --nocapture`): the largest correction to my own body and to the
/// other's, and the frames shown more than 5 cm off, at 0, 50, 100 and 133 ms of one-way delay.
#[test]
#[ignore = "a measurement; prints its numbers"]
fn bumping_under_lag_is_measured() {
    for late in [0, 3, 6, 8] {
        let (worst, off) = bumping_under_lag(late);
        println!(
            "late {late} frames ({} ms): my body worst {:.3} m, {} frames > 5 cm; theirs worst {:.3} m, {} frames > 5 cm",
            late * 1000 / 60,
            worst[0],
            off[0],
            worst[1],
            off[1]
        );
    }
}

/// With no delay nothing is ever corrected, and under delay the late machine still ends exactly where the on-time one
/// does, the two bodies never through each other.
#[test]
fn bumping_under_lag_converges() {
    assert_eq!(bumping_under_lag(0), ([0.0, 0.0], [0, 0]));
    let _ = bumping_under_lag(6);
}

/// `world` with member `i`'s body moved to `at` (from the origin), as if it had walked there.
fn standing_at(mut world: World, i: usize, at: [f64; 3]) -> World {
    let body = body_of(&world, i);
    world.insert(body, Transform::at(Pos::ORIGIN.checked_add(Offset(at)).unwrap())).expect("its place");
    world
}

/// The friend test's void: a body off the plane's edge falls, and once its feet are more than
/// `VOID_DEPTH` below the origin it is put back at the lowest free spawn slot, at rest, with its hands; never deeper
/// than one frame's fall past the depth. Two replicas, one fed the fall's frames late, agree on the roots.
#[test]
fn a_body_that_falls_into_the_void_is_put_back_at_the_spawn_at_rest() {
    let edge = pe_world::preset::PLANE_SIDE / 2.0;
    let world = standing_at(plane(), 0, [edge + 5.0, 0.0, 0.0]);
    let body = body_of(&world, 0);
    // Slot 0 is free: member 0's hands went with its body.
    let spawn = (world.join_spawn() - Pos::ORIGIN).0;
    assert_eq!(spawn, [0.0, 0.0, 1.5]);
    let hand = ObjectId::hand(LINE, member(0), 1, Frame(0));
    let mut r = replica_of(world.clone(), None);
    let (mut low, mut back) = (f64::MAX, None);
    for n in 1..=240u64 {
        r.advance(Frame(n), &mut Source::default());
        let y = feet(r.world().world(), body)[1];
        low = low.min(y);
        if back.is_none() && low < -5.0 && y > -1.0 {
            back = Some(n);
        }
    }
    let back = back.expect("put back");
    // A fall of 30 m at 15 m/s² takes 2 s (120 frames).
    assert!((110..=135).contains(&back), "put back at frame {back}");
    assert!(low > -pe_replica::players::VOID_DEPTH - 0.6, "never deeper than a frame's fall past the depth: {low}");
    let w = r.world().world();
    let end = feet(w, body);
    assert!((0..3).all(|i| (end[i] - spawn[i]).abs() < 0.01), "at the spawn: {end:?}");
    let h = place(w, hand);
    assert!((h[1] - end[1] - 1.2).abs() < 0.05 && (h[2] - end[2]).abs() < 0.5, "its hand came with it: {h:?}");
    assert!(r.physics().is_player(body), "still a player");
    assert_eq!(r.faults(), 0);
    // At rest: it doesn't keep its fall.
    r.advance(Frame(300), &mut Source::default());
    let still = feet(r.world().world(), body);
    assert!((0..3).all(|i| (still[i] - spawn[i]).abs() < 0.01), "still at the spawn: {still:?}");
    // The same fall on a replica that rolls back across the respawn (a late, empty-handed Move of the other member).
    let mut s = Source::default();
    let mut one = replica_of(world.clone(), None);
    let b1 = body_of(&world, 1);
    let mut e1 = EntryBuilder::on_line(&keys(), 1, LINE);
    let late = input(&mut e1, 100, &walk(b1, [0, 127], 0, 10));
    s.add(late.clone());
    one.advance(Frame(241), &mut s);
    let mut t = Source::default();
    let mut two = replica_of(world, None);
    two.advance(Frame(200), &mut t);
    t.add(late);
    two.advance(Frame(241), &mut t);
    assert_eq!(roots(&mut two, 240), roots(&mut one, 240));
    assert_eq!(feet(two.world().world(), body), feet(one.world().world(), body));
    assert_eq!((one.faults(), two.faults()), (0, 0));
}

/// Walk member 0's body from `at` with `stick` for `frames` frames on the plane: its feet at the end and the highest
/// they reached (sampled every 10 frames).
fn walk_course(at: [f64; 3], stick: [i8; 2], frames: u64) -> ([f64; 3], f64) {
    let world = standing_at(plane(), 0, at);
    let body = body_of(&world, 0);
    let mut b = EntryBuilder::on_line(&keys(), 0, LINE);
    let mut s = Source::default();
    let mut f = 1;
    while f < frames {
        let hold = (frames - f).min(200) as u8;
        s.add(input(&mut b, f, &walk(body, stick, 0, hold)));
        f += u64::from(hold) + 1;
    }
    let mut r = replica_of(world, None);
    let mut top = f64::MIN;
    for n in (10..=frames + 30).step_by(10) {
        r.advance(Frame(n), &mut s);
        top = top.max(feet(r.world().world(), body)[1]);
    }
    assert_eq!(r.faults(), 0);
    (feet(r.world().world(), body), top)
}

/// The course's slopes on the mover (pe-world `preset::course`): the 30° slope walks up onto the 1.5 m plateau, the
/// 55° one (past the mover's 50°) doesn't. Stick +x is right with heading 0.
#[test]
fn the_course_s_30_degree_slope_climbs_to_the_plateau_and_the_55_degree_one_doesn_t() {
    use pe_world::preset::course::{SLOPE_H, SLOPE_TANS};
    let z = |k: usize| (k as f64 - 3.0) * 3.0;
    // 70 frames at 5 m/s is about 5.8 m: past the slope's 2.6 m run and onto the 4 m plateau.
    let (end, top) = walk_course([24.0 - SLOPE_H / SLOPE_TANS[2] - 2.0, 0.0, z(2)], [127, 0], 70);
    assert!(end[0] > 24.0 && end[0] < 28.0, "on the plateau: {end:?}");
    assert!((end[1] - SLOPE_H).abs() < 0.05 && top < SLOPE_H + 0.05, "up the 30° slope, {SLOPE_H} m: {end:?}");
    let (end, top) = walk_course([24.0 - SLOPE_H / SLOPE_TANS[5] - 2.0, 0.0, z(5)], [127, 0], 240);
    assert!(end[0] < 24.0 && top < 0.6, "not up the 55° slope: {end:?}, top {top}");
}

/// The course's stairs: the 0.2 m flight walks up to the 1.2 m landing, the 0.4 m one (past the 0.3 m step-up)
/// stops at its first step. Stick -x walks towards the landing.
#[test]
fn the_course_s_0_2_m_stairs_climb_to_the_landing_and_the_0_4_m_ones_don_t() {
    use pe_world::preset::course::STAIRS_H;
    let z = |k: usize| -1.5 + (k as f64 - 1.5) * 3.0;
    // The flight is 2 m long from x -16: 120 frames at 5 m/s, 10 m on from -10, is on the 3 m landing.
    let (end, _) = walk_course([-10.0, 0.0, z(1)], [-127, 0], 120);
    assert!(end[0] < -18.0 && end[0] > -21.0, "on the landing: {end:?}");
    assert!((end[1] - STAIRS_H).abs() < 0.05, "up the 0.2 m stairs, {STAIRS_H} m: {end:?}");
    let (end, top) = walk_course([-10.0, 0.0, z(3)], [-127, 0], 240);
    assert!(end[0] > -17.0 && top < 0.1, "not up the 0.4 m stairs: {end:?}, top {top}");
}

/// The Mercaz with member 0's body at `at`, walked with full `stick` for `frames` frames: its feet every 5 frames.
fn walk_the_city(world: &World, at: [f64; 3], stick: [i8; 2], frames: u64) -> Vec<[f64; 3]> {
    let world = standing_at(world.clone(), 0, at);
    let body = body_of(&world, 0);
    let mut b = EntryBuilder::on_line(&keys(), 0, LINE);
    let mut s = Source::default();
    for f in (1..frames).step_by(200) {
        s.add(input(&mut b, f, &walk(body, stick, 0, 199)));
    }
    let mut r = replica_of(world, None);
    let path = (5..=frames)
        .step_by(5)
        .map(|n| {
            r.advance(Frame(n), &mut s);
            feet(r.world().world(), body)
        })
        .collect();
    assert_eq!(r.faults(), 0);
    path
}

fn the_city() -> World {
    m1_session(&Session { preset: Preset::Mercaz, ..session() }, BlobStore::default()).expect("the city")
}

/// Every one of The Mercaz's 24 stairs and ramps is climbed on foot, from its foot to its top, with no slope laid over it
/// (pe-world `preset::mercaz`): 10 m up at 45 degrees.
#[test]
fn every_stair_and_ramp_of_the_mercaz_is_climbed() {
    let world = the_city();
    let flights = pe_world::preset::mercaz::flights();
    assert_eq!(flights.len(), 24);
    let mut failed = Vec::new();
    for f in &flights {
        let (dx, dz) = (f.top[0] - f.foot[0], f.top[2] - f.foot[2]);
        // They run along the street grid.
        let stick =
            if dx.abs() > dz.abs() { [127.0f64.copysign(dx) as i8, 0] } else { [0, -127.0f64.copysign(dz) as i8] };
        // 14 m of ground at 5 m/s is under 3 s; up a slope it is slower.
        let path = walk_the_city(&world, [f.foot[0], f.foot[1] + 0.05, f.foot[2]], stick, 400);
        let top = path.iter().map(|p| p[1]).fold(f64::MIN, f64::max);
        eprintln!("{}: from {:?} to {top:.2} m of {:.2}", f.name, f.foot, f.top[1]);
        if top < f.top[1] - 0.05 {
            failed.push((f.name, path.last().copied()));
        }
    }
    assert!(failed.is_empty(), "not climbed: {failed:?}");
}

/// Every one of The Mercaz's 7 rooms has a floor to stand on and a way out on foot, and so a way in: straight from under its
/// lamp in one of 16 directions, or round one corner: its door needn't be in line with the lamp.
#[test]
fn every_room_of_the_mercaz_has_a_floor_and_a_door() {
    let world = the_city();
    let rooms = pe_world::preset::mercaz::room_lamps();
    assert_eq!(rooms.len(), 7);
    let mut shut = Vec::new();
    for lamp in &rooms {
        let start = walk_the_city(&world, [lamp[0], lamp[1] - 2.0, lamp[2]], [0, 0], 60).pop().expect("walked");
        assert!(lamp[1] - start[1] < 5.0, "a floor under {lamp:?}: {start:?}");
        let leg = |from: [f64; 3], k: i32| {
            let a = f64::from(k) * std::f64::consts::TAU / 16.0;
            let stick = [(127.0 * a.cos()) as i8, (127.0 * a.sin()) as i8];
            walk_the_city(&world, from, stick, 200)
        };
        let is_out = |end: &[f64; 3]| (end[0] - start[0]).hypot(end[2] - start[2]) > 9.0 && end[1] > -0.1;
        let first: Vec<_> = (0..16).map(|k| leg(start, k)).collect();
        let out = first.iter().position(|p| is_out(p.last().expect("walked"))).map(|k| vec![k as i32]).or_else(|| {
            // From where each of those legs stood after 1 and 2 m and at its end, against a wall as a rule.
            first.iter().zip(0..).find_map(|(p, k)| {
                [2, 4, p.len() - 1].into_iter().find_map(|at| {
                    (0..16).find(|&j| is_out(leg(p[at], j).last().expect("walked"))).map(|j| vec![k, at as i32, j])
                })
            })
        });
        if out.is_none() {
            eprintln!("legs end at {:?}", first.iter().map(|p| p[p.len() - 1]).collect::<Vec<_>>());
        }
        eprintln!("room at {lamp:?}: floor {start:?}, out by direction {out:?}");
        if out.is_none() {
            shut.push(*lamp);
        }
    }
    assert!(shut.is_empty(), "no way out of {shut:?}");
}

/// Member `i`'s hands (the plane makes two, children of its body), in id order.
fn hands_of(w: &World, i: usize) -> Vec<ObjectId> {
    w.store().iter::<pe_world::components::Hand>().filter(|(_, h)| h.owner == member(i)).map(|(id, _)| id).collect()
}

/// The friend test's Platform (2 x 0.3 x 2 m, 240 kg) under member 0's feet, member 0 standing on its middle, and
/// member 1 on the plane 4 m off (its spawn slot is next to member 0's, on the platform).
fn on_a_platform() -> (World, ObjectId, ObjectId) {
    let mut world = plane();
    let body = body_of(&world, 0);
    let f0 = feet(&world, body);
    let platform =
        add_box(&mut world, 0x91A7F0, [f0[0], f0[1] + 0.15, f0[2]], [1.0, 0.15, 1.0], body_kind::DYNAMIC, 40.0);
    let world = standing_at(world, 0, [f0[0], f0[1] + 0.3, f0[2]]);
    let world = standing_at(world, 1, [f0[0] + 4.0, f0[1], f0[2]]);
    (world, body, platform)
}

/// The 2026-11-28 live test ("if im standing on fop of a heavy object and hold down grip, i call thrpugh it"): a
/// player's move ignores what it holds, so a claim of the platform it stands on dropped it through. A grab of its
/// own ground is refused (`Supports`, world-model.md 8.1), by its hand or with none (an embodied agent's API claim),
/// and the player stays on top. Another member, standing elsewhere, may claim it. A crate on the platform is claimed.
#[test]
fn a_grab_of_the_platform_you_stand_on_is_refused_and_you_stay_on_it() {
    let (mut world, body, platform) = on_a_platform();
    let top = feet(&world, body)[1];
    let f0 = feet(&world, body);
    let crate_box =
        add_box(&mut world, 0x91A7F1, [f0[0] + 0.7, f0[1] + 0.1, f0[2] + 0.7], [0.1; 3], body_kind::DYNAMIC, 500.0);
    let hand = hands_of(&world, 0)[0];
    let mut b0 = EntryBuilder::on_line(&keys(), 0, LINE);
    let mut b1 = EntryBuilder::on_line(&keys(), 1, LINE);
    let mut s = Source::default();
    s.add(input(&mut b0, 20, &Input::Grab { object: platform, hand: Some(hand) }));
    s.add(input(&mut b0, 25, &Input::Grab { object: platform, hand: None }));
    // The crate is beyond the hand's reach, so this is an API claim too: the refusal is of the ground only.
    s.add(input(&mut b0, 30, &Input::Grab { object: crate_box, hand: None }));
    let mut r = replica_of(world, None);
    let mut lowest = f64::MAX;
    for n in 2..=29u64 {
        r.advance(Frame(n), &mut s);
        lowest = lowest.min(feet(r.world().world(), body)[1]);
    }
    let claimed = |r: &ReplicaImpl<PeWorld>| r.world().world().claims().map(|(o, c)| (o, c.member)).collect::<Vec<_>>();
    assert!(claimed(&r).is_empty(), "neither grab of the ground took it: {:?}", claimed(&r));
    assert!((lowest - top).abs() < 0.02, "the player stayed on the platform: lowest {lowest} vs {top}");
    for n in 30..=40u64 {
        r.advance(Frame(n), &mut s);
    }
    assert_eq!(claimed(&r), vec![(crate_box, member(0))], "the crate on the platform is claimed");
    assert!((feet(r.world().world(), body)[1] - top).abs() < 0.02, "still on the platform");
    // Another member's grab, with no hand (an API claim; its body stands on the plane), takes the platform.
    s.add(input(&mut b1, 45, &Input::Grab { object: platform, hand: None }));
    for n in 41..=50u64 {
        r.advance(Frame(n), &mut s);
    }
    assert!(claimed(&r).contains(&(platform, member(1))), "another member may claim it: {:?}", claimed(&r));
    assert_eq!(r.faults(), 0);
}

/// The ground counts for `GROUND_MS` (250 ms, 15 frames at 60 Hz) after the move last stood on it: a grip just after a
/// jump off the platform is still refused, and one after the player has stood on the plane for longer than that
/// takes it.
#[test]
fn a_grab_just_after_jumping_off_your_platform_is_refused_and_a_later_one_takes_it() {
    let (world, body, platform) = on_a_platform();
    let hand = hands_of(&world, 0)[0];
    let mut b = EntryBuilder::on_line(&keys(), 0, LINE);
    let mut s = Source::default();
    // Jump at 20 and grab 5 frames into the jump; then walk off the edge and grab once landed long enough.
    s.add(input(&mut b, 20, &walk(body, [0, 0], 1, 0)));
    s.add(input(&mut b, 25, &Input::Grab { object: platform, hand: Some(hand) }));
    s.add(input(&mut b, 60, &walk(body, [0, 127], 1, 30)));
    s.add(input(&mut b, 140, &Input::Grab { object: platform, hand: None }));
    let mut r = replica_of(world, None);
    let held = |r: &ReplicaImpl<PeWorld>| r.world().world().claims().any(|(o, _)| o == platform);
    for n in 2..=59u64 {
        r.advance(Frame(n), &mut s);
        assert!(!held(&r), "frame {n}: a grab within 250 ms of standing on it is refused");
    }
    for n in 60..=150u64 {
        r.advance(Frame(n), &mut s);
    }
    let f = feet(r.world().world(), body);
    assert!(held(&r), "off the platform for longer than 250 ms, the grab takes it (feet {f:?})");
    assert_eq!(r.faults(), 0);
}

/// S7 row 4b, piece 1 (@design-reviewer's T1): an off-loop copy forked while a player walks with a body held in its
/// hand has the live replica's root at every cut from the fork on. That covers the parts of the replica's state a fresh
/// copy rebuilds: the hold's joint from the transfer, the hand passes' cached lists, the mover's per-player state and
/// the ground. Member 0's hand holds a crate from 5 while the body walks from 10. The copy forks at 24, the hand lets
/// go at 40 and grips again at 50. The copy's active passes miss nothing (`check_active_passes`, on in debug).
#[test]
fn an_off_loop_copy_forked_while_a_player_walks_holding_a_body_has_the_live_root_at_every_cut() {
    off_loop_copy_while_holding(plane());
}

/// The same with a physics-based player: its legs, the hold on its body and the hands that ride it are in the state the
/// copy starts from too.
#[test]
fn an_off_loop_copy_of_a_physical_player_holding_a_body_has_the_live_root_at_every_cut() {
    off_loop_copy_while_holding(physical_plane());
}

fn off_loop_copy_while_holding(mut world: World) {
    let body = body_of(&world, 0);
    let f0 = feet(&world, body);
    let hand = ObjectId::hand(LINE, member(0), 1, Frame(0));
    let offset = [0.3, 1.2, -0.4];
    let at = [f0[0] + offset[0], f0[1] + offset[1], f0[2] + offset[2]];
    let crate_box = add_box(&mut world, 0x0FF100, at, [0.08; 3], body_kind::DYNAMIC, 300.0);
    let pose =
        BodyHandPose { offset: Offset(offset), rot: [0.0, 0.0, 0.0, 1.0], grip: 1.0, engaged: true, fingers: None };
    let mut b = EntryBuilder::on_line(&keys(), 0, LINE);
    let mut s = Source::default();
    s.add(input(&mut b, 1, &Input::BodyHand { hand, poses: vec![pose], hold: 200 }));
    s.add(input(&mut b, 5, &Input::Grab { object: crate_box, hand: Some(hand) }));
    s.add(input(&mut b, 10, &walk(body, [0, 127], 0, 50)));
    s.add(input(&mut b, 40, &Input::Release { object: crate_box }));
    s.add(input(&mut b, 50, &Input::Grab { object: crate_box, hand: Some(hand) }));
    let mut live = replica_of(world, Some(member(0)));
    live.advance(Frame(24), &mut s);
    let held = |r: &ReplicaImpl<PeWorld>| r.world().world().claims().any(|(o, _)| o == crate_box);
    assert!(held(&live), "the hand holds the crate at the fork");
    let mut copy = OffLoop::of_present(&live, None).expect("a copy");
    live.advance(Frame(72), &mut s);
    let want: Vec<(u64, Hash)> =
        (32..=72).step_by(K as usize).map(|f| (f, live.grid_root(Frame(f)).expect("a live root"))).collect();
    let mut got = Vec::new();
    let mut released = false;
    while copy.frame().0 < 72 {
        let entries = s.entries_at(copy.frame()).unwrap_or_default();
        for e in apply_order(entries.iter(), <PeWorld as WorldModel>::phase) {
            copy.apply(e).expect("applied");
        }
        if let Some(root) = copy.end_frame().expect("stepped") {
            got.push((copy.frame().0, root));
        }
        released |= !held(copy.replica());
    }
    assert!(released, "the copy stepped the release");
    assert_eq!(got, want, "the copy's roots are live's at every cut from the fork on");
    assert_eq!(copy.replica().active_misses(), 0, "the copy's active passes missed nothing");
    assert_eq!((copy.faults(), live.faults()), (0, 0));
}

/// Invisible by default (render.md 6): a collider is drawn only by a renderer beside it, so a shipped world's solid
/// objects must each have one, or the world ships an invisible wall with no test failing (@fable-reviewer). Every
/// preset, with its players admitted: each object of the view with a shape is drawn with a material of its own, or is a
/// hand (whose sphere is the view's own, drawn by its own rule).
#[test]
fn every_shipped_preset_s_solid_objects_are_drawn() {
    let homes =
        [("starter", pe_world::preset::home::starter()), ("courtyard", pe_world::preset::courtyard::courtyard())];
    let mut worlds: Vec<(String, World)> = Vec::new();
    for preset in
        [Preset::BallPit { balls: pe_world::preset::BALLS }, Preset::Plane, Preset::Tower, Preset::Gym, Preset::Mercaz]
    {
        let s = Session { preset, ..session() };
        worlds.push((format!("{preset:?}"), m1_session(&s, BlobStore::default()).expect("the preset")));
    }
    for (name, content) in &homes {
        let s = Session { preset: Preset::Home, ..session() };
        let w = pe_world::preset::m1_session_with(&s, BlobStore::default(), Some(content)).expect("the home");
        worlds.push((format!("Home ({name})"), w));
    }
    for (name, world) in worlds {
        let mut r = replica_of(world, Some(member(0)));
        r.advance(Frame(1), &mut Source::default());
        let view = r.view();
        let marker_only = view.objects.iter().filter(|o| o.shape.is_none() && o.light.is_none() && o.hand_of.is_none());
        // The marker-only entries this world adds to every view (S5 v1.16), for the record (@fable-reviewer).
        eprintln!("{name}: {} view entries, {} marker-only", view.objects.len(), marker_only.count());
        let snapshot = r.world().world().snapshot(Frame(1));
        let shaped: Vec<_> = view.objects.iter().filter(|o| o.shape.is_some()).collect();
        assert!(shaped.len() > 1, "{name}: a world with shapes");
        for o in shaped {
            let own = o.drawn.as_ref().is_some_and(|d| d.material.source == Some(o.id));
            // The Mercaz's colliders are apart from the pieces they are of, which draw the same triangles.
            let solid = name == "Mercaz" && snapshot.name(o.id).as_deref() == Some(pe_world::preset::mercaz::SOLID);
            assert!(own || o.hand_of.is_some() || solid, "{name}: {:?} is solid and not drawn", o.id);
        }
    }
}

/// What a frame costs in a world where nothing happens, run as pe-app runs a session (`world::threaded`), in The Mercaz,
/// the home and the plane, with one player and with two: an idle city should cost close to an empty world. In the city also
/// with the players at the top of a flight, and on a box 200 m above it, where nothing of the city is near them. The worlds
/// take turns of 60 frames without a pause, so whatever slows the machine down slows them all. A measurement: it prints,
/// and fails for nothing.
#[test]
#[ignore = "a measurement"]
fn measure_a_quiet_city() {
    let starter = pe_world::preset::home::starter();
    let top = pe_world::preset::mercaz::flights()[0].top;
    let high = [0.0, 200.5, 0.0];
    let cases = [
        (Preset::Plane, "where they arrive", None),
        (Preset::Home, "where they arrive", None),
        (Preset::Mercaz, "where they arrive", None),
        (Preset::Mercaz, "at the top of a flight", Some(top)),
        (Preset::Mercaz, "on a box above the city", Some(high)),
        (Preset::Plane, "on a box above the plane", Some(high)),
    ];
    let mut worlds = Vec::new();
    for players in [1, 2] {
        for (preset, place, spot) in cases {
            let mut s = Session { preset, ..session() };
            s.members.truncate(players);
            let content = (preset == Preset::Home).then_some(&starter);
            let mut w = pe_world::preset::m1_session_with(&s, BlobStore::default(), content).expect("the world");
            if spot == Some(high) {
                add_box(&mut w, 77, [0.0, 200.0, 0.0], [5.0, 0.5, 5.0], body_kind::STATIC, 0.0);
            }
            for (i, at) in (0..players).filter_map(|i| spot.map(|at| (i, at))) {
                w = standing_at(w, i, [at[0] + 1.5 * i as f64, at[1] + 0.02, at[2]]);
            }
            let objects = w.store().iter::<Transform>().count();
            let mut config =
                ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
            (config.on_loop_cap, config.cut_every, config.local) = (60, K, Some(member(0)));
            (config.skip_unsigned_roots, config.skip_replay_roots) = (true, true);
            let r = ReplicaImpl::new(PeWorld::new(w, DomainId(0)), config).expect("a replica");
            let r = r.with_threaded_reruns(None).with_swaps(15).with_sig_thread(None);
            let what = format!("{preset:?}, {players} player(s) {place}, {objects} objects");
            worlds.push((what, r, Source::default(), Vec::<f64>::new()));
        }
    }
    // 5 s first, for whatever falls to come to rest.
    for (_, r, source, _) in &mut worlds {
        for f in 1..=300 {
            r.advance(Frame(f), source);
        }
    }
    for turn in 0..40 {
        for (_, r, source, took) in &mut worlds {
            for f in 1..=60 {
                let t = std::time::Instant::now();
                r.advance(Frame(300 + 60 * turn + f), source);
                took.push(t.elapsed().as_secs_f64() * 1000.0);
            }
        }
    }
    for (what, r, _, mut took) in worlds {
        took.sort_by(f64::total_cmp);
        let at = |q: usize| took[(took.len() - 1) * q / 100];
        assert_eq!(r.faults(), 0);
        eprintln!("==== {what}: {:.4} ms (p10 {:.4}, p95 {:.4}, most {:.3})", at(50), at(10), at(95), at(100));
    }
}

/// The plane's session, as [`plane`] builds it.
fn session() -> Session {
    let keys = keys();
    Session {
        seed: 5,
        origin: Pos::ORIGIN,
        preset: Preset::Plane,
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: vec![(keys.key(0), perm::ADMIN | perm::EDITOR), (keys.key(1), perm::EDITOR)],
    }
}

/// Marker-only entries (replica.md, S5 v1.16; render.md 6, "Debug markers"): an object that draws nothing and has no
/// light or hand (an empty group) is in the view with no shape and radius 0, so the debug markers and the inspector
/// can reach it; a player's body root, which the avatar stands for, stays out; and the world's root is unchanged.
#[test]
fn the_view_carries_what_draws_nothing_as_marker_only_entries() {
    let world = plane();
    let spawned = pe_world::preset::find(&world, pe_world::preset::plane_names::SPAWNED).expect("the Spawned group");
    let root = world.root_hash(DomainId(0));
    let mut r = replica_of(world, Some(member(0)));
    r.advance(Frame(1), &mut Source::default());
    let view = r.view();
    let group = view.object(spawned).expect("the empty group is in the view");
    assert_eq!((group.shape, group.light, group.hand_of, group.radius), (None, None, None, 0.0));
    assert!(
        view.objects.iter().filter(|o| o.body_of.is_some()).all(|o| o.shape.is_some()),
        "no body root: a body's entries are its drawn parts"
    );
    let mut again = replica_of(plane(), Some(member(0)));
    again.advance(Frame(1), &mut Source::default());
    assert_eq!(root, plane().root_hash(DomainId(0)), "the same world from the same session");
    let (read, unread) = (roots(&mut r, 0), roots(&mut again, 0));
    assert!(!read.is_empty(), "a root at frame 0");
    assert_eq!(read, unread, "the same root with or without reading the view");
}

/// A hand of member 0's engaged at `offset` on its body, and a crate there of `density` (0.16 m a side).
fn a_crate_at_hand(world: &mut World, offset: [f64; 3], density: f32) -> (ObjectId, BodyHandPose) {
    let f0 = feet(world, body_of(world, 0));
    let at = [f0[0] + offset[0], f0[1] + offset[1], f0[2] + offset[2]];
    let id = add_box(world, 0x0FF200, at, [0.08; 3], body_kind::DYNAMIC, density);
    let pose =
        BodyHandPose { offset: Offset(offset), rot: [0.0, 0.0, 0.0, 1.0], grip: 1.0, engaged: true, fingers: None };
    (id, pose)
}

/// `hand` holds `object` through `from..to`: grabbed, and renewed before the claim lapses.
fn hold_through(b: &mut EntryBuilder, s: &mut Source, object: ObjectId, hand: ObjectId, from: u64, to: u64) {
    for f in (from..to).step_by(10) {
        s.add(input(b, f, &Input::Grab { object, hand: Some(hand) }));
    }
}

/// A physics-based player walks as far as a walked one and as level, its row following the body the step moved, and its
/// hand's body stays at its place on it, not a frame behind.
#[test]
fn a_physical_player_walks_and_its_hands_go_with_it() {
    let world = physical_plane();
    let body = body_of(&world, 0);
    let start = feet(&world, body);
    let hand = ObjectId::hand(LINE, member(0), 1, Frame(0));
    let offset = [0.3, 1.2, -0.4];
    let pose =
        BodyHandPose { offset: Offset(offset), rot: [0.0, 0.0, 0.0, 1.0], grip: 1.0, engaged: true, fingers: None };
    let mut b = EntryBuilder::on_line(&keys(), 0, LINE);
    let mut s = Source::default();
    s.add(input(&mut b, 1, &Input::BodyHand { hand, poses: vec![pose], hold: 200 }));
    s.add(input(&mut b, 1, &walk(body, [0, 127], 0, 59)));
    let mut r = replica_of(world, Some(member(0)));
    let mut worst = 0.0f64;
    for n in 2..=61u64 {
        r.advance(Frame(n), &mut s);
        let at = feet(r.world().world(), body);
        let in_physics = r.physics().pose(body).expect("a player").position;
        assert!(
            (0..3).all(|i| (at[i] - in_physics[i]).abs() < 1e-6),
            "frame {n}: the row {at:?}, the body {in_physics:?}"
        );
        let p = r.physics().pose(hand).expect("an engaged hand has a body").position;
        worst = worst.max((0..3).map(|i| (p[i] - at[i] - offset[i]).abs()).fold(0.0, f64::max));
    }
    assert!(r.physics().is_legged_player(body), "a physics-based body");
    let end = feet(r.world().world(), body);
    let d = [end[0] - start[0], end[1] - start[1], end[2] - start[2]];
    println!("PHYSICAL walk: {d:?}, the hand {worst} m off its place");
    assert!(d[2] < -3.0 && d[2] > -5.1, "about 4 m forward (-Z): {d:?}");
    assert!(d[0].abs() < 1e-3 && d[1].abs() < 0.01, "straight and level: {d:?}");
    assert!(worst < 1e-3, "the hand is {worst} m off its place on the body");
    r.advance(Frame(150), &mut s);
    let rest = feet(r.world().world(), body);
    r.advance(Frame(170), &mut s);
    let still = feet(r.world().world(), body);
    assert!((0..3).all(|i| (rest[i] - still[i]).abs() < 1e-4), "at rest once the stick is zero: {rest:?} {still:?}");
    assert_eq!(r.faults(), 0);
}

/// Physics-based players' late inputs roll back to the in-order roots: one walks and jumps with a crate in its hand, the
/// other, heard late, walks into it, so the late steps push the first player and what it holds.
#[test]
fn physical_players_late_moves_roll_back_to_the_same_roots() {
    const TO: u64 = 200;
    let mut world = physical_plane();
    let (b0, b1) = (body_of(&world, 0), body_of(&world, 1));
    let hand = ObjectId::hand(LINE, member(0), 1, Frame(0));
    let (crate_box, pose) = a_crate_at_hand(&mut world, [0.3, 1.2, -0.4], 2000.0);
    let (f0, f1) = (feet(&world, b0), feet(&world, b1));
    let toward = |from: [f64; 3], to: [f64; 3]| {
        let (x, z) = (to[0] - from[0], to[2] - from[2]);
        let far = (x * x + z * z).sqrt();
        [(127.0 * x / far) as i8, (-127.0 * z / far) as i8]
    };
    let mut e0 = EntryBuilder::on_line(&keys(), 0, LINE);
    let mut e1 = EntryBuilder::on_line(&keys(), 1, LINE);
    let mut held = Source::default();
    held.add(input(&mut e0, 1, &Input::BodyHand { hand, poses: vec![pose], hold: 200 }));
    hold_through(&mut e0, &mut held, crate_box, hand, 5, 50);
    held.add(input(&mut e0, 50, &walk(b0, [0, 90], 0, 30)));
    hold_through(&mut e0, &mut held, crate_box, hand, 52, 100);
    held.add(input(&mut e0, 100, &walk(b0, [0, 0], 1, 0)));
    held.add(input(&mut e0, 105, &Input::Grab { object: crate_box, hand: Some(hand) }));
    let throw = Input::Throw { object: crate_box, linear: [0.0, 1.0, -6.0], angular: [0.0; 3] };
    held.add(input(&mut e0, 110, &throw));
    let a: Vec<SignedEntry> = held.entries.into_values().flatten().collect();
    let c: Vec<SignedEntry> = vec![input(&mut e1, 5, &walk(b1, toward(f1, f0), 0, 120))];
    let mut on_time = Source::default();
    a.iter().chain(&c).cloned().for_each(|e| on_time.add(e));
    let mut one = replica_of(world.clone(), None);
    one.advance(Frame(TO + 1), &mut on_time);
    let mut alone = Source::default();
    a.iter().cloned().for_each(|e| alone.add(e));
    let mut two = replica_of(world, Some(member(0)));
    two.advance(Frame(90), &mut alone);
    assert_eq!(two.own_feet().corrections, 0, "nothing late yet");
    let before = feet(two.world().world(), b0);
    assert!(pe_replica::hands::hold_gap(two.physics(), crate_box, hand).is_some(), "it holds the crate");
    c.iter().cloned().for_each(|e| alone.add(e));
    two.advance(Frame(90), &mut alone);
    let after = feet(two.world().world(), b0);
    let pushed = (0..3).map(|i| (after[i] - before[i]).powi(2)).sum::<f64>().sqrt();
    println!("PHYSICAL late: the late walk moved the other player {pushed} m");
    assert!(pushed > 0.01, "the late player pushed the first: {before:?} to {after:?}");
    let own = two.own_feet();
    assert!(own.corrections == 1 && own.large == 1, "one snap: {own:?}");
    assert!(pe_seams::Replica::physical_players(&two), "the world's kind");
    assert!((own.max_m - pushed).abs() < 1e-9 && own.total_m == own.max_m, "as far as it moved: {own:?}, {pushed}");
    two.advance(Frame(TO + 1), &mut alone);
    assert_eq!(roots(&mut two, TO), roots(&mut one, TO));
    assert_eq!((one.faults(), two.faults()), (0, 0));
}

/// A crate handed from one hand to the other stays held where it is, and only by the second hand.
#[test]
fn a_crate_goes_from_one_hand_of_a_physical_player_to_the_other() {
    let mut world = physical_plane();
    let [left, right] = [0, 1].map(|side| ObjectId::hand(LINE, member(0), side, Frame(0)));
    let offset = [0.1, 1.2, -0.4];
    let (crate_box, pose) = a_crate_at_hand(&mut world, offset, 2000.0);
    let near = BodyHandPose { offset: Offset([-0.05, 1.2, -0.4]), ..pose };
    let mut b = EntryBuilder::on_line(&keys(), 0, LINE);
    let mut s = Source::default();
    s.add(input(&mut b, 1, &Input::BodyHand { hand: right, poses: vec![pose], hold: 200 }));
    s.add(input(&mut b, 1, &Input::BodyHand { hand: left, poses: vec![near], hold: 200 }));
    hold_through(&mut b, &mut s, crate_box, right, 5, 40);
    hold_through(&mut b, &mut s, crate_box, left, 40, 80);
    s.add(input(&mut b, 80, &Input::Release { object: crate_box }));
    let mut r = replica_of(world, Some(member(0)));
    let gap = |r: &ReplicaImpl<PeWorld>, hand| pe_replica::hands::hold_gap(r.physics(), crate_box, hand);
    r.advance(Frame(39), &mut s);
    let held = place(r.world().world(), crate_box);
    assert!(gap(&r, right).is_some_and(|g| g < 0.005) && gap(&r, left).is_none(), "in the right hand");
    r.advance(Frame(75), &mut s);
    assert!(gap(&r, left).is_some_and(|g| g < 0.005) && gap(&r, right).is_none(), "in the left hand");
    let now = place(r.world().world(), crate_box);
    assert!((0..3).all(|i| (now[i] - held[i]).abs() < 0.01), "where it was: {held:?}, now {now:?}");
    r.advance(Frame(120), &mut s);
    assert!(gap(&r, left).is_none() && gap(&r, right).is_none(), "let go");
    assert!(place(r.world().world(), crate_box)[1] < held[1] - 0.5, "and it fell");
    assert_eq!(r.faults(), 0);
}

/// A throw in the air pushes a physics-based player back: what it adds to the thrown crate's speed, its player loses.
#[test]
fn a_throw_in_the_air_pushes_a_physical_player_back() {
    let mut world = physical_plane();
    let body = body_of(&world, 0);
    let hand = ObjectId::hand(LINE, member(0), 1, Frame(0));
    // 8 kg.
    let (crate_box, pose) = a_crate_at_hand(&mut world, [0.0, 1.2, -0.4], 2000.0);
    let mut b = EntryBuilder::on_line(&keys(), 0, LINE);
    let mut s = Source::default();
    s.add(input(&mut b, 1, &Input::BodyHand { hand, poses: vec![pose], hold: 200 }));
    s.add(input(&mut b, 1, &walk(body, [0, 0], 0, 0)));
    hold_through(&mut b, &mut s, crate_box, hand, 5, 30);
    s.add(input(&mut b, 30, &walk(body, [0, 0], 1, 0)));
    hold_through(&mut b, &mut s, crate_box, hand, 32, 45);
    s.add(input(&mut b, 45, &Input::Throw { object: crate_box, linear: [0.0, 0.0, -3.0], angular: [0.0; 3] }));
    let mut r = replica_of(world, None);
    r.advance(Frame(45), &mut s);
    let z = |r: &ReplicaImpl<PeWorld>, id| r.physics().velocity(id).expect("a body").0[2];
    let before = (z(&r, body), z(&r, crate_box));
    r.advance(Frame(46), &mut s);
    let after = (z(&r, body), z(&r, crate_box));
    println!("PHYSICAL throw: player {} to {} m/s, crate {} to {} m/s", before.0, after.0, before.1, after.1);
    let mass = 2000.0 * 0.16f32.powi(3);
    let thrown = mass * (before.1 - after.1);
    assert!(thrown > 10.0, "the crate was thrown: {thrown} N s");
    // The frame's air control takes back at most 10 m/s² of the push.
    let kept = pe_physics::PLAYER.mass * (after.0 - before.0);
    let braked = pe_physics::PLAYER.mass * pe_physics::PLAYER.air_accel / 60.0;
    assert!(kept > thrown - braked - 0.1 && kept < thrown + 0.1, "the player took {kept} of {thrown} N s");
    assert_eq!(r.faults(), 0);
}

/// The gym's players are physics-based, with hands of that kind's strength, and stand on its floor; every crate weighs
/// what its name says and lies still.
#[test]
fn the_gym_s_players_are_physics_based_and_its_crates_weigh_what_they_say() {
    use pe_world::preset::{find, gym};
    let s = Session { preset: Preset::Gym, ..session() };
    let world = m1_session(&s, BlobStore::default()).expect("the gym");
    let body = body_of(&world, 0);
    let start = feet(&world, body);
    assert!(world.store().iter::<pe_world::components::Hand>().all(|(_, h)| h.strength == 1500.0), "strong hands");
    let crates: Vec<_> = gym::CRATES.map(|(n, _, kg)| (find(&world, n).expect("a crate"), kg)).to_vec();
    let at: Vec<_> = crates.iter().map(|&(id, _)| place(&world, id)).collect();
    let mut r = replica_of(world, Some(member(0)));
    r.advance(Frame(120), &mut Source::default());
    assert!(r.physics().is_legged_player(body));
    let end = feet(r.world().world(), body);
    assert!((0..3).all(|i| (end[i] - start[i]).abs() < 2e-3), "it stands: {start:?} to {end:?}");
    for (&(id, kg), at) in crates.iter().zip(&at) {
        let mass = r.physics().mass(id).expect("a body");
        assert!((mass - kg).abs() < 0.01 * kg, "{mass} kg, not {kg}");
        let now = place(r.world().world(), id);
        assert!((0..3).all(|i| (now[i] - at[i]).abs() < 5e-3), "the {kg} kg crate moved: {at:?} to {now:?}");
    }
    assert_eq!(r.faults(), 0);
}
