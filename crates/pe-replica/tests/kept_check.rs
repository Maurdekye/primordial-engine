//! The check that goes round during play compares what the world keeps beside its rows with them ([`World::check_kept`]):
//! a running replica makes it in each new frame, and a wrong entry is counted, is a fault, and is put right.

use std::sync::Arc;
use std::time::Duration;

use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::{DomainId, EntrySource, Frame, HostTime, ObjectId, Pos, Replica, SignedEntry};
use pe_world::{BlobStore, World};

/// No entries, ever.
struct Nothing;

impl EntrySource for Nothing {
    fn entries_at(&self, _: Frame) -> Option<&[SignedEntry]> {
        Some(&[])
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        None
    }
}

fn replica(world: World) -> ReplicaImpl<PeWorld> {
    let clock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_000_000_000) };
    let config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(clock));
    ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica")
}

#[test]
fn every_new_frame_checks_what_is_kept_beside_the_rows() {
    let world = pe_world::preset::ball_pit_with(7, BlobStore::default(), Pos::ORIGIN, 8);
    let mut wrong = world.clone();
    wrong.fault_a_root(ObjectId::from_u128(1));
    for (world, faults) in [(world, 0), (wrong, 1)] {
        let mut r = replica(world);
        let mut before = 0;
        for f in 1..=60 {
            r.advance(Frame(f), &mut Nothing);
            let checked = r.resim_report().routing.kept_checked;
            // A round that ends just at a frame's last object leaves the next frame none.
            if f % 2 == 0 {
                assert!(checked > before, "frames {} and {f} compared nothing", f - 1);
                before = checked;
            }
        }
        assert_eq!(r.resim_report().routing.kept_wrong, faults, "found once, then it is right");
        assert_eq!(r.faults(), faults);
    }
}
