//! The home courtyard on the real replica (v0.2.0; pe-world `preset::courtyard`): its mesh pieces build as static
//! colliders, and a member arriving on the court floor walks into the pond's shallow basin and out again, then up the
//! stairs onto the first terrace and the second and out onto the 1 km platform, with no faults. Each leg logs where the feet went.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::Replica;
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    Class, DomainId, EntrySource, FinalCut, Frame, Hash, HostTime, LineId, MemberKey, ObjectId, Pos, SignedEntry,
};
use pe_world::preset::courtyard::{ARRIVAL_AT, BASIN_FLOOR_Y, COURT_FLOOR_Y, courtyard};
use pe_world::preset::{Preset, Session, m1_session_with};
use pe_world::{BlobStore, Input, MoveSample, World, perm};

const LINE: LineId = LineId(Hash([9; 32]));
const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_000_000_000) };

fn keys() -> TestKeys {
    TestKeys::new(3, 2)
}

fn home() -> World {
    home_with(&courtyard())
}

fn home_with(content: &pe_world::content::Content) -> World {
    let s = Session {
        seed: 5,
        origin: Pos::ORIGIN,
        preset: Preset::Home,
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: vec![(keys().key(0), perm::ADMIN | perm::EDIT)],
    };
    m1_session_with(&s, BlobStore::default(), Some(content)).expect("the courtyard home")
}

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
}

impl Source {
    fn add(&mut self, e: SignedEntry) {
        let f = e.entry.stamp;
        self.entries.entry(f).or_default().push(e);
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

struct Walker {
    r: ReplicaImpl<PeWorld>,
    s: Source,
    b: EntryBuilder,
    body: ObjectId,
    frame: u64,
    log: Vec<String>,
}

const STEP: u64 = 4;

impl Walker {
    fn new() -> Walker {
        let world = home();
        let me: MemberKey = keys().key(0);
        let body = world.body_of(me).expect("a home gives its member a body");
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
        config.on_loop_cap = u64::MAX;
        config.cut_every = 8;
        config.local = Some(me);
        let r = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
        Walker { r, s: Source::default(), b: EntryBuilder::on_line(&keys(), 0, LINE), body, frame: 0, log: Vec::new() }
    }

    fn feet(&self) -> [f64; 3] {
        (self.r.world().world().store().world_transform(self.body).expect("placed").pos - Pos::ORIGIN).0
    }

    /// Settles for `frames` frames with the stick at rest.
    fn settle(&mut self, frames: u64) {
        self.frame += frames;
        self.r.advance(Frame(self.frame), &mut self.s);
    }

    /// Walks toward `to` (x, z), steering every few frames with the heading fixed (facing -Z: the stick's y is -Z, its x
    /// +X), until within 0.3 m or `max` frames pass. Returns where the feet ended, and logs the leg.
    fn walk_to(&mut self, leg: &str, to: [f64; 2], max: u64) -> [f64; 3] {
        let start = self.feet();
        let mut peak = start[1];
        let end = self.frame + max;
        while self.frame < end {
            let p = self.feet();
            peak = peak.max(p[1]);
            let (dx, dz) = (to[0] - p[0], to[1] - p[2]);
            let d = (dx * dx + dz * dz).sqrt();
            if d < 0.3 {
                break;
            }
            let k = 127.0 / d;
            let stick = [(dx * k).round() as i8, (-dz * k).round() as i8];
            let sample = MoveSample {
                stick,
                stick_yaw: 0,
                heading: 0,
                jumps: 0,
                head_pos: [0.0, 1.6, 0.0],
                head_rot: [0.0, 0.0, 0.0, 1.0],
                tracked: true,
            };
            let input = Input::Move { body: self.body, samples: vec![sample], hold: (STEP - 1) as u8 };
            let e = self.b.next(Class::Input, Frame(self.frame + 1), Bytes::from(input.encode()));
            self.s.add(e);
            self.frame += STEP;
            self.r.advance(Frame(self.frame), &mut self.s);
        }
        self.settle(30);
        let p = self.feet();
        let line = format!(
            "{leg}: from ({:.2}, {:.2}, {:.2}) to ({:.2}, {:.2}, {:.2}), highest y {:.2}, frame {}",
            start[0], start[1], start[2], p[0], p[1], p[2], peak, self.frame
        );
        println!("{line}");
        self.log.push(line);
        p
    }
}

/// Arrival, the pond, the three terraces (the item's acceptance, logged positions): the feet land on the court floor
/// at the arrival marker, wade down onto the basin floor (the water surface doesn't hold them), climb back out over
/// the kerb, and climb each stair flight onto its terrace, 1.3 m, 2.6 m and 3.9 m above the court, the third level
/// with the platform at the origin's height (y 0; the court floor is at `COURT_FLOOR_Y`, m8). No faults: every mesh
/// piece built.
#[test]
fn a_member_arrives_on_the_court_wades_the_pond_and_climbs_the_terraces() {
    let mut w = Walker::new();
    w.settle(60);
    let court = COURT_FLOOR_Y;
    let p = w.feet();
    println!("arrival: ({:.2}, {:.2}, {:.2})", p[0], p[1], p[2]);
    assert!((p[0] - ARRIVAL_AT[0]).abs() < 0.05 && (p[2] - ARRIVAL_AT[2]).abs() < 0.05, "at the marker: {p:?}");
    assert!((p[1] - court).abs() < 0.05, "standing on the court floor, 3.9 m below the origin: {p:?}");

    let p = w.walk_to("into the pond", [0.0, 0.0], 400);
    // The basin floor's y is in the pond's frame, which stands on the court floor.
    assert!((p[1] - (court + f64::from(BASIN_FLOOR_Y))).abs() < 0.05, "on the basin floor, under the water: {p:?}");
    let p = w.walk_to("out of the pond", [0.0, 3.2], 400);
    assert!((p[1] - court).abs() < 0.05 && p[2] > 2.5, "back on the court floor over the kerb: {p:?}");

    // The south-east flights: the first from the court's corner (8 m out on the diagonal) up 2.24 m outward to the
    // first terrace, the second from there to the second, the third to the third.
    let p = w.walk_to("to the first flight's foot", [5.0, 5.0], 600);
    assert!((p[1] - court).abs() < 0.1, "still on the court: {p:?}");
    // The first terrace's landing runs from the first flight's top (7.24 m along each axis) to the second's foot
    // (8.06 m): its middle, not onto the second flight's first step (1.46 m).
    let p = w.walk_to("up to the first terrace", [7.65, 7.65], 600);
    assert!((p[1] - (court + 1.3)).abs() < 0.1, "on the first terrace, 1.3 m up: {p:?}");
    // The second terrace's landing: from the second flight's top (9.64 m) to the third's foot (10.47 m).
    let p = w.walk_to("up to the second terrace", [10.0, 10.0], 600);
    assert!((p[1] - (court + 2.6)).abs() < 0.1, "on the second terrace, 2.6 m up: {p:?}");
    // The third terrace's landing: from the third flight's top (12.05 m) to its outer edge (12.87 m on the diagonal).
    let p = w.walk_to("up to the third terrace", [12.45, 12.45], 600);
    assert!(p[1].abs() < 0.1, "on the third terrace, 3.9 m up, at the origin's height: {p:?}");
    let p = w.walk_to("out onto the platform", [18.0, 18.0], 600);
    assert!(p[1].abs() < 0.1, "on the platform the courtyard is recessed in, level with the top terrace: {p:?}");
    assert_eq!(w.r.faults(), 0, "every piece built: {:?}", w.log);
}

/// The blob-shapes setting's criteria, (2) and (3), on the courtyard (world-model.md 6.6 item 8, @coordinator-opus's
/// point 4): every one of its mesh pieces builds, with no fault; a piece whose blob this machine lacks is counted
/// apart as absent, a local condition, while the rest build; and the physics transfer a joiner gets is measured
/// against the bulk-message cap (transport.md `L_bulk`, 64 MiB).
#[test]
fn every_piece_builds_an_absent_blob_is_local_and_the_join_transfer_is_small() {
    use pe_world::components::{BlobRef, Shape};
    use pe_world::preset::find;
    let world = home();
    let me: MemberKey = keys().key(0);
    let replica = |w: World| {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
        config.on_loop_cap = u64::MAX;
        config.local = Some(me);
        ReplicaImpl::new(PeWorld::new(w, DomainId(0)), config).expect("a replica")
    };
    let r = replica(world.clone());
    assert_eq!((r.faults(), r.absent_blobs().count), (0, 0), "every piece builds");
    let physical = world.physical().len();
    assert_eq!(
        physical,
        99 + 2 + 1,
        "99 solid pieces, the pond's basin wall and floor, and the home's floor under them (the member has no body          before it arrives)"
    );
    let transfer = r.physics().save_transfer().expect("a transfer").to_bytes().len();
    let blobs: usize = pe_world::preset::courtyard::MESHES.iter().flat_map(|m| m.1).map(|p| p.blob.len()).sum();
    println!("courtyard: {physical} bodies, {blobs} blob bytes, a joiner's physics transfer {transfer} bytes");
    assert!(transfer < 1 << 20, "well under the bulk cap (64 MiB): {transfer} bytes");

    // A machine without the bench's blob: the bench pieces are absent, here, and nothing is a fault.
    let mut lacking = world.clone();
    let bench = find(&lacking, "bench_court_N").expect("a bench");
    let part = lacking.store().children(bench).next().expect("its part");
    let shape = *lacking.store().get::<Shape>(part).expect("its shape");
    let missing = BlobRef::of(b"bytes no machine stored");
    lacking.insert(part, Shape { mesh: missing, ..shape }).expect("the shape names a blob this machine lacks");
    let r = replica(lacking);
    assert_eq!(r.faults(), 0, "an absent blob is not a fault");
    assert_eq!(r.absent_blobs().count, 1, "counted apart, for the one bench");
}

/// An older home given the courtyard (@vdw-physics's M1, @coordinator-opus's row). pe-app moves its objects that were
/// off the court onto the kept rows on the court's clear ground, keeping their heights over the old floor, and lowers
/// the whole home by the court's depth (`COURT_FLOOR_Y`, the origin at the platform's top; pe-app `home::tests`): there
/// they rest on the court. One left where it stood on the old floor, now inside a terrace's hollow shell at (-12,
/// -2.5) (the earliest kept copies' row), lands on the home's floor under the courtyard: nothing falls into the void.
#[test]
fn an_older_home_s_objects_rest_on_the_court_and_none_falls_into_the_void() {
    use pe_world::preset::{find, home::FLOOR_UNDER, home::starter, plane_names as n};
    let mut old = starter();
    let top = |c: &pe_world::content::Content, name: &str| {
        c.tops().find(|&t| c.top_view(t).is_some_and(|v| v.name == name)).expect(name)
    };
    // As pe-app leaves them: two moved onto the kept rows, the slab (6.15 m out, in the east bench) too; the capsule
    // not moved, inside the shell.
    for (name, at) in
        [(n::BOX, [-4.5, -2.5]), (n::SPHERE, [3.9, -4.3]), (n::SLAB, [-3.3, -3.1]), (n::CAPSULE, [-12.0, -2.5])]
    {
        let t = top(&old, name);
        assert!(old.move_top(t, at[0], at[1]));
    }
    // The old floor's top was the origin; the court floor is 3.9 m below it.
    assert_eq!(old.raise(COURT_FLOOR_Y), starter().tops().count());
    old.append(&courtyard());
    let world = home_with(&old);
    let at = |w: &World, name: &str| {
        (w.store().world_transform(find(w, name).expect(name)).expect("placed").pos - Pos::ORIGIN).0
    };
    let names = [n::BOX, n::SPHERE, n::SLAB, n::CAPSULE, n::BIG_CRATE, n::PLATFORM];
    let before: Vec<[f64; 3]> = names.iter().map(|m| at(&world, m)).collect();
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
    config.local = Some(keys().key(0));
    let mut r = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    r.advance(Frame(240), &mut Source::default());
    let w = r.world().world();
    for (name, b) in names.iter().zip(&before) {
        let p = at(w, name);
        println!("{name}: from ({:.2}, {:.2}, {:.2}) to ({:.2}, {:.2}, {:.2})", b[0], b[1], b[2], p[0], p[1], p[2]);
        if *name == n::CAPSULE {
            let floor = COURT_FLOOR_Y - FLOOR_UNDER;
            assert!(p[1] > floor && p[1] < b[1], "on the floor under the courtyard, inside the shell: {p:?}");
        } else {
            assert!((p[1] - b[1]).abs() < 0.1, "{name} rests on the court: {b:?} -> {p:?}");
        }
    }
    assert_eq!(r.faults(), 0);
}

/// A home given the courtyard by v0.2.0, once lowered (the coordinator's ruling A, 2026-12-08; pe-app `home::tests`):
/// its two rings kept, its platform's level at the origin and its court 2.6 m below. Its objects on the court rest
/// there.
#[test]
fn an_older_courtyard_lowered_keeps_its_two_rings_and_its_objects_rest_on_its_court() {
    use pe_world::preset::courtyard::{RING_RISE, top_y, v0_2_0_courtyard};
    use pe_world::preset::{find, home::starter, plane_names as n};
    let mut old = v0_2_0_courtyard();
    let mut objects = starter();
    objects.items.truncate(1);
    // Onto the court's clear ground, off the pond (the starter row's box stands where the pond is).
    assert!(objects.move_top(0, -4.5, -2.5));
    old.append(&objects);
    let top = top_y(&old).expect("its pieces");
    assert!((top - 2.0 * RING_RISE).abs() < 1e-6, "two rings: {top}");
    old.raise(-top);
    let court = -2.0 * RING_RISE;
    let world = home_with(&old);
    assert!(world.court_y().is_some_and(|y| (y - court).abs() < 1e-6), "{:?}", world.court_y());
    let at = |w: &World, name: &str| {
        (w.store().world_transform(find(w, name).expect(name)).expect("placed").pos - Pos::ORIGIN).0
    };
    let before = at(&world, n::BOX);
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.local = Some(keys().key(0));
    let mut r = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    r.advance(Frame(240), &mut Source::default());
    let p = at(r.world().world(), n::BOX);
    assert!((p[1] - before[1]).abs() < 0.1, "the box rests on its court: {before:?} -> {p:?}");
    assert_eq!(r.faults(), 0);
}
