//! pe-app's world model (`FaultWorld`, which wraps pe-replica's `PeWorld` in the app and its harnesses) keeps the
//! player ground rule (world-model.md 8.1, `Supports`; the 2026-11-28 live test): the step's grounds reach the world,
//! so a grab of the platform a player stands on is refused there as it is on `PeWorld`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_app::fault::FaultWorld;
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    Class, DomainId, EntrySource, FinalCut, Frame, Hash, HostTime, LineId, MemberKey, ObjectId, Offset, Pos, Replica,
    SignedEntry,
};
use pe_sim::Transform;
use pe_world::components::{Body, Shape, body_kind, shape_kind};
use pe_world::preset::{Preset, Session, m1_session};
use pe_world::{BlobStore, GENESIS, Input, World, perm};

const LINE: LineId = LineId(Hash([7; 32]));
const K: u64 = 8;
const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_000_000_000) };

fn keys() -> TestKeys {
    TestKeys::new(3, 2)
}

fn member(i: usize) -> MemberKey {
    keys().key(i)
}

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
}

impl Source {
    fn add(&mut self, e: SignedEntry) {
        let f = e.entry.stamp;
        let at = self.entries.entry(f).or_default();
        at.push(e);
        at.sort_by_key(|e| (e.entry.chain, e.entry.seq));
        self.changed = Some(self.changed.map_or(f, |c| c.min(f)));
    }
}

impl EntrySource for Source {
    fn final_cut(&self) -> Option<&FinalCut> {
        None
    }
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        Some(self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn keep_final_from(&mut self, _cv: Frame, _floor: Frame) {}
    fn take_changed_from(&mut self) -> Option<Frame> {
        self.changed.take()
    }
}

/// The friend test's plane, two members with bodies; member 0 standing on a 2 x 0.3 x 2 m platform of 240 kg (heavy
/// enough to be ground), member 1 on the plane 4 m off.
fn on_a_platform() -> (World, ObjectId, ObjectId) {
    let s = Session {
        seed: 5,
        origin: Pos::ORIGIN,
        preset: Preset::Plane,
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: vec![(member(0), perm::ADMIN | perm::EDIT), (member(1), perm::EDIT)],
    };
    let mut world = m1_session(&s, BlobStore::default()).expect("the plane");
    let body = world.body_of(member(0)).expect("member 0's body");
    let f0 = (world.store().world_transform(body).expect("placed").pos - Pos::ORIGIN).0;
    let platform = ObjectId::from_u128(0x91A7F0);
    world.create(platform, None, MemberKey::LOGIC, GENESIS).expect("the platform");
    let at = Pos::ORIGIN.checked_add(Offset([f0[0], f0[1] + 0.15, f0[2]])).unwrap();
    world.insert(platform, Transform::at(at)).expect("its place");
    let b = Body {
        kind: body_kind::DYNAMIC,
        friction: 0.6,
        gravity_scale: 1.0,
        may_sleep: 1,
        grabbable: 1,
        ..Body::default()
    };
    world.insert(platform, b).expect("its body");
    world
        .insert(platform, Shape { kind: shape_kind::BOX, density: 40.0, size: [1.0, 0.15, 1.0], ..Shape::default() })
        .expect("its shape");
    for (i, d) in [(0usize, [0.0, 0.3, 0.0]), (1, [4.0, 0.0, 0.0])] {
        let b = world.body_of(member(i)).expect("a body");
        let at = Pos::ORIGIN.checked_add(Offset([f0[0] + d[0], f0[1] + d[1], f0[2] + d[2]])).unwrap();
        world.insert(b, Transform::at(at)).expect("its place");
    }
    (world, body, platform)
}

/// The 2026-11-28 rule through pe-app's world model: member 0's hand grabs the platform it stands on at 20, and the
/// grab is refused (`Supports`), as on `PeWorld`. Red: `FaultWorld` without `write_grounds` (the step's grounds never
/// reach the world, so the grab takes the platform).
#[test]
fn through_pe_app_s_world_a_grab_of_the_platform_you_stand_on_is_refused() {
    let (world, _body, platform) = on_a_platform();
    let mut hands: Vec<ObjectId> = (world.store().iter::<pe_world::components::Hand>())
        .filter(|(_, h)| h.owner == member(0))
        .map(|(id, _)| id)
        .collect();
    hands.sort();
    let mut b0 = EntryBuilder::on_line(&keys(), 0, LINE);
    let mut s = Source::default();
    let grab = Input::Grab { object: platform, hand: Some(hands[0]) };
    s.add(b0.next(Class::Input, Frame(20), Bytes::from(grab.encode())));
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    let mut r = ReplicaImpl::new(FaultWorld::new(PeWorld::new(world, DomainId(0)), None), config).expect("a replica");
    for n in 2..=29u64 {
        r.advance(Frame(n), &mut s);
    }
    let claims: Vec<ObjectId> = r.world().world().claims().map(|(o, _)| o).collect();
    assert!(!claims.contains(&platform), "the grab of the ground is refused: {claims:?}");
    assert_eq!(r.faults(), 0);
}
