//! A late pose's preview (`ReplicaImpl::preview_late_poses`; pe-app's coalescer,
//! @ticket:primordial-engine/pe-app-drain-strike-test-fails-on-a-loaded-machi): the live state takes the held-back
//! hand poses as stepping them would have, and from there no live root, keyframe or transfer is a cut's, as under my
//! own predicted code (C4; @fable-reviewer's condition). A cut that leaves the late poses out roots as on a replica
//! that never previewed them, and the rollback that steps them makes the live history a cut's again.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    ChainHead, Class, Cut, CutRef, DomainId, EntrySource, Frame, Hash, HostTime, LineId, ObjectId, Offset, Pos,
    Replica, SignedEntry,
};
use pe_sim::Transform;
use pe_world::components::Hand;
use pe_world::{BlobStore, HandPose, Input, World, perm};

/// Agreement's stand-in, with the coalescer's hold: entries by frame; a change is reported unless held back.
#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
    held: Option<Frame>,
}

impl Source {
    fn put(&mut self, e: SignedEntry) -> Frame {
        let f = e.entry.stamp;
        let at = self.entries.entry(f).or_default();
        at.push(e);
        at.sort_by_key(|e| (e.entry.chain, e.entry.seq));
        f
    }

    fn add(&mut self, e: SignedEntry) {
        let f = self.put(e);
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
    fn held_from(&self) -> Option<Frame> {
        self.held
    }
}

const K: u64 = 8;
const HAND: u128 = 0xB_0001;
const HAND_A: u128 = 0xA_0001;
const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_234_567_891) };

fn keys() -> TestKeys {
    TestKeys::new(5, 2)
}

/// The M1 ball pit with B's hand above the balls.
fn world() -> World {
    let keys = keys();
    let mut world = pe_world::preset::ball_pit_with(7, BlobStore::default(), Pos::ORIGIN, 12);
    world.set_member(keys.key(0), perm::EDITOR);
    world.set_member(keys.key(1), perm::EDITOR);
    let h = ObjectId::from_u128(HAND);
    world.create(h, None, keys.key(1), pe_world::GENESIS).expect("the hand");
    world.insert(h, Transform::at(at(0))).expect("its transform");
    world.insert(h, Hand { owner: keys.key(1), ..Hand::default() }).expect("its row");
    world
}

/// B's hand's point at frame `f`: sweeping along x, 1 cm a frame, half a metre up.
fn at(f: u64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([-0.3 + 0.01 * f as f64, 0.5, 0.2])).expect("in range")
}

fn pose(b: &mut EntryBuilder, f: u64) -> SignedEntry {
    let p = HandPose { pos: at(f), rot: [0.0, 0.0, 0.0, 1.0], grip: 0.5, engaged: false, fingers: None };
    let i = Input::Hand { hand: ObjectId::from_u128(HAND), poses: vec![p], hold: 2 };
    b.next(Class::Input, Frame(f), Bytes::from(i.encode()))
}

fn replica(world: World) -> ReplicaImpl<PeWorld> {
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
    config.cut_every = K;
    ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica")
}

/// The cut at `frame` over `entries`: per author, the last entry stamped below it.
fn cut_at(entries: &[SignedEntry], height: u64, frame: u64) -> Cut {
    let mut heads: BTreeMap<_, ChainHead> = BTreeMap::new();
    for e in entries.iter().filter(|e| e.entry.stamp.0 < frame) {
        let h = ChainHead { chain: e.entry.chain, author: e.entry.author, seq: e.entry.seq, entry: e.id() };
        if heads.get(&h.chain).is_none_or(|old| old.seq < h.seq) {
            heads.insert(h.chain, h);
        }
    }
    Cut { at: CutRef { line: LineId::origin(), height, frame: Frame(frame) }, heads: heads.into_values().collect() }
}

fn hand(r: &ReplicaImpl<PeWorld>) -> Pos {
    r.world().world().store().world_transform(ObjectId::from_u128(HAND)).expect("the hand").pos
}

/// B streams a pose a frame. Its poses for frames 26 to 30 arrive late, at frame 33, and stay held back while both
/// step on to 41: `set` previews them (its live state from 34 has them) and `plain` doesn't. The cut at 40, above the
/// preview, leaves them out (B's head is its pose at 25), so its entries are exactly what both live histories stepped,
/// and its root must be a plain replay's: without the guard `set` takes its live root there, which holds the preview.
/// Then the hold lets go at the final cut's frame, as the coalescer raises a hold that finality passed (coalesce.rs,
/// `clamped`): `set` rolls back to the floor's state, which `move_floor` took from the cut's root and not from its live
/// keyframe, so its live history is a cut's once more, and the cut at 48 with every entry roots as `plain`'s.
#[test]
fn a_cut_that_leaves_a_previewed_late_pose_out_roots_as_a_plain_replay() {
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 1);
    let (mut set, mut plain) = (replica(world()), replica(world()));
    let (mut s_set, mut s_plain) = (Source::default(), Source::default());
    let mut on_time = Vec::new();
    for f in 1..=33u64 {
        if f < 26 {
            let e = pose(&mut b, f);
            s_set.add(e.clone());
            s_plain.add(e.clone());
            on_time.push(e);
        }
        set.advance(Frame(f), &mut s_set);
        plain.advance(Frame(f), &mut s_plain);
    }
    let late: Vec<SignedEntry> = (26..=30).map(|f| pose(&mut b, f)).collect();
    for e in &late {
        s_set.put(e.clone());
        s_plain.put(e.clone());
    }
    s_set.held = Some(Frame(26));
    for f in 34..=41 {
        set.advance(Frame(f), &mut s_set);
        plain.advance(Frame(f), &mut s_plain);
    }
    let (previewed, from) = set.previewed_poses();
    assert!(previewed > 0 && from.is_some(), "the late poses were previewed: {previewed}, from {from:?}");
    // Nothing from there on settles, in a world of cells neither.
    assert_eq!((Replica::first_withheld(&set), Replica::first_withheld(&plain)), (from, None));
    assert_ne!(hand(&set), hand(&plain), "the preview moved the hand");

    let cut = cut_at(&on_time, 1, 40);
    let mine = set.root_of_cut(&cut, &s_set).expect("set's root");
    let theirs = plain.root_of_cut(&cut, &s_plain).expect("plain's root");
    assert_eq!(mine, theirs, "a cut without the late poses roots as a plain replay");
    assert_eq!(set.root_of_cut(&cut, &s_set), Ok(theirs));
    assert_eq!(plain.root_of_cut(&cut, &s_plain), Ok(theirs));

    // The hold lets go, raised to the final cut's frame.
    s_set.held = None;
    s_set.changed = Some(Frame(40));
    s_plain.changed = Some(Frame(40));
    for f in 42..=49 {
        set.advance(Frame(f), &mut s_set);
        plain.advance(Frame(f), &mut s_plain);
    }
    assert_eq!(set.previewed_poses().1, None, "the rollback that stepped them ended the preview");
    assert_eq!(Replica::first_withheld(&set), None);
    assert_eq!(hand(&set), hand(&plain));
    let all: Vec<SignedEntry> = on_time.iter().chain(&late).cloned().collect();
    let cut = cut_at(&all, 2, 48);
    let mine: Hash = set.root_of_cut(&cut, &s_set).expect("set's root");
    assert_eq!(mine, plain.root_of_cut(&cut, &s_plain).expect("plain's root"), "the cut with every entry");
}

/// The common case: the hold lets go before finality passes it. `set` rolls back from below the preview's first frame
/// and steps the late poses, as `plain` does when it hears of them, and both live histories and roots are the same.
#[test]
fn the_rollback_that_steps_the_previewed_poses_ends_the_preview() {
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 1);
    let (mut set, mut plain) = (replica(world()), replica(world()));
    let (mut s_set, mut s_plain) = (Source::default(), Source::default());
    let mut all = Vec::new();
    for f in 1..=33u64 {
        if f < 26 {
            let e = pose(&mut b, f);
            s_set.add(e.clone());
            s_plain.add(e.clone());
            all.push(e);
        }
        set.advance(Frame(f), &mut s_set);
        plain.advance(Frame(f), &mut s_plain);
    }
    for f in 26..=30 {
        let e = pose(&mut b, f);
        s_set.put(e.clone());
        s_plain.add(e.clone());
        all.push(e);
    }
    s_set.held = Some(Frame(26));
    for f in 34..=37 {
        set.advance(Frame(f), &mut s_set);
        plain.advance(Frame(f), &mut s_plain);
        assert_eq!(hand(&set), hand(&plain), "the preview at {f} is where stepping put the hand");
    }
    assert!(set.previewed_poses().1.is_some());
    s_set.held = None;
    s_set.changed = Some(Frame(26));
    for f in 38..=41 {
        set.advance(Frame(f), &mut s_set);
        plain.advance(Frame(f), &mut s_plain);
    }
    assert_eq!(set.previewed_poses().1, None, "the rollback ended the preview");
    let cut = cut_at(&all, 1, 40);
    let mine = set.root_of_cut(&cut, &s_set).expect("set's root");
    assert_eq!(mine, plain.root_of_cut(&cut, &s_plain).expect("plain's root"));
}

/// `RerunCounts::above_preview`: B's poses for frames 26 to 30 are held back and previewed from frame 34, and one for
/// frame 35 comes late on its own. The rollback for it takes the preview back to a state above 26, and so doesn't step
/// the held ones: counted. pe-app's coalescer would have let them go with it, from 26, as the release at the end does:
/// that rollback steps them, and isn't counted.
#[test]
fn a_rollback_above_a_previewed_pose_is_counted_and_its_release_is_not() {
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 1);
    let mut r = replica(world());
    let mut s = Source::default();
    for f in 1..=33u64 {
        if f < 26 {
            s.add(pose(&mut b, f));
        }
        r.advance(Frame(f), &mut s);
    }
    for f in 26..=30 {
        s.put(pose(&mut b, f));
    }
    s.held = Some(Frame(26));
    for f in 34..=37 {
        r.advance(Frame(f), &mut s);
    }
    assert!(r.previewed_poses().1.is_some());
    assert_eq!(r.reruns().above_preview, 0, "no rollback yet");

    let f = 35;
    s.add(pose(&mut b, f));
    let k = r.advance(Frame(38), &mut s).rolled_back_to.expect("the late one rolls back");
    assert!(k > Frame(26), "the case: a state above the held ones, not {k:?}");
    assert_eq!(r.reruns().above_preview, 1);

    s.held = None;
    s.changed = Some(Frame(26));
    let k = r.advance(Frame(39), &mut s).rolled_back_to.expect("the release rolls back");
    assert!(k <= Frame(26), "{k:?}");
    r.advance(Frame(40), &mut s);
    assert_eq!(r.previewed_poses().1, None);
    assert_eq!(r.reruns().above_preview, 1, "the release steps what the preview wrote");
}

/// A closed hand's pose (its body is physical) at `p`, one frame and no hold, as pe-app sends them.
fn closed(b: &mut EntryBuilder, f: u64, p: [f64; 3]) -> SignedEntry {
    let pos = Pos::ORIGIN.checked_add(Offset(p)).expect("in range");
    let pose = HandPose { pos, rot: [0.0, 0.0, 0.0, 1.0], grip: 1.0, engaged: true, fingers: None };
    let i = Input::Hand { hand: ObjectId::from_u128(HAND), poses: vec![pose], hold: 0 };
    b.next(Class::Input, Frame(f), Bytes::from(i.encode()))
}

/// A's hand, beside B's ([`world`]).
fn world_with_a_s_hand() -> World {
    let (mut world, a) = (world(), ObjectId::from_u128(HAND_A));
    world.create(a, None, keys().key(0), pe_world::GENESIS).expect("A's hand");
    world.insert(a, Transform::at(at(0))).expect("its transform");
    world.insert(a, Hand { owner: keys().key(0), ..Hand::default() }).expect("its row");
    world
}

/// The preview's own writes are seeds of a reach (`ReplicaImpl::previewed_ids`). B's closed hand sweeps on time to
/// frame 25; its poses for 26 to 30 are held back and previewed from 34; then a pose of A's for 35 comes late. The
/// rollback for it starts above B's held poses, takes the preview back, and so gives B's hand other states than it had,
/// though no entry of B's changed. The observer's check finds none of that outside the reach. The set empties at the
/// release, which leaves no state with a preview.
#[test]
fn a_rollback_above_a_previewed_pose_reaches_the_hand_the_preview_wrote() {
    let (hand_a, hand_b) = (ObjectId::from_u128(HAND_A), ObjectId::from_u128(HAND));
    let p = |f: u64| [-0.3 + 0.01 * f as f64, 0.6, 0.2];
    let keys = keys();
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let probe = pe_replica::reach_probe::probe();
    let mut r = replica(world_with_a_s_hand()).with_reach_probe(probe.clone(), true);
    let mut s = Source::default();
    for f in 1..=33u64 {
        if f < 26 {
            s.add(closed(&mut b, f, p(f)));
        }
        r.advance(Frame(f), &mut s);
    }
    assert!(r.previewed_ids().is_empty());
    for f in 26..=30 {
        s.put(closed(&mut b, f, p(f)));
    }
    s.held = Some(Frame(26));
    for f in 34..=37 {
        r.advance(Frame(f), &mut s);
    }
    assert_eq!(r.previewed_ids().iter().copied().collect::<Vec<_>>(), [hand_b]);

    let far = Pos::ORIGIN.checked_add(Offset([3.0, 1.5, 3.0])).expect("in range");
    let pose = HandPose { pos: far, rot: [0.0, 0.0, 0.0, 1.0], grip: 0.0, engaged: false, fingers: None };
    let i = Input::Hand { hand: hand_a, poses: vec![pose], hold: 0 };
    s.add(a.next(Class::Input, Frame(35), Bytes::from(i.encode())));
    let before = probe.lock().unwrap().clone();
    let k = r.advance(Frame(38), &mut s).rolled_back_to.expect("A's pose rolls back");
    assert!(k > Frame(26), "the case: a state above the held poses, not {k:?}");
    r.advance(Frame(39), &mut s);
    let t = probe.lock().unwrap().clone();
    assert_eq!(t.replays, before.replays + 1, "the replay closed");
    assert!(t.checked_body_frames > before.checked_body_frames, "and was checked");
    assert_eq!(t.escapes, before.escapes, "no body outside the reach differs: {:?}", t.first_escapes);
    assert_eq!(r.previewed_ids().iter().copied().collect::<Vec<_>>(), [hand_b], "still held back");

    s.held = None;
    s.changed = Some(Frame(26));
    r.advance(Frame(40), &mut s).rolled_back_to.expect("the release rolls back");
    assert!(r.previewed_ids().is_empty(), "stepped now, not previewed");
}

/// The hand body's place and velocity.
fn body(r: &ReplicaImpl<PeWorld>) -> ([f64; 3], [f32; 3]) {
    let id = ObjectId::from_u128(HAND);
    (r.physics().pose(id).expect("a body").position, r.physics().velocity(id).expect("a body").0)
}

/// The body's target (@fable-reviewer's row, ruling @coordinator-opus): in free space, after a late pose's preview,
/// the hand's body is where, and moves as, it is on a replica that stepped the pose at its stamp
/// and has coasted since: for a pose 1, 2 and 3 frames late that turns the hand, and for two late poses that stop it.
#[test]
fn a_previewed_pose_drives_the_body_where_stepping_it_and_coasting_since_would() {
    let p = |f: u64| [-0.3 + 0.01 * f as f64, 0.6, 0.2];
    let turned = |f: u64| [-0.3 + 0.01 * 19.0, 0.6, 0.2 + 0.012 * (f - 19) as f64];
    for (late, age) in [(vec![20], 1), (vec![20], 2), (vec![20], 3), (vec![20, 21], 2)] {
        let still = late.len() == 2;
        let keys = keys();
        let mut b = EntryBuilder::new(&keys, 1);
        let (mut set, mut stepped) = (replica(world()), replica(world()));
        let (mut s_set, mut s_stepped) = (Source::default(), Source::default());
        let last = *late.last().expect("a late pose");
        let present = last + age;
        let mut held = Vec::new();
        for f in 1..=present {
            if f < 20 {
                let e = closed(&mut b, f, p(f));
                s_set.add(e.clone());
                s_stepped.add(e);
            } else if late.contains(&f) {
                let e = closed(&mut b, f, if still { p(19) } else { turned(f) });
                s_stepped.add(e.clone());
                held.push(e);
            }
            set.advance(Frame(f), &mut s_set);
            stepped.advance(Frame(f), &mut s_stepped);
        }
        // The late poses reach `set` at the present, after it stepped their frames, and are held back: an advance with
        // nothing to step previews them.
        for e in held.drain(..) {
            s_set.put(e);
        }
        s_set.held = Some(Frame(20));
        set.advance(Frame(present), &mut s_set);
        stepped.advance(Frame(present), &mut s_stepped);
        assert!(set.previewed_poses().0 > 0, "previewed: late {late:?}, age {age}");
        let what = format!("late {late:?}, {age} frame(s) late");
        for f in [present + 1, present + 2] {
            set.advance(Frame(f), &mut s_set);
            stepped.advance(Frame(f), &mut s_stepped);
            let ((a, va), (b, vb)) = (body(&set), body(&stepped));
            let gap = (0..3).map(|i| (a[i] - b[i]).abs()).fold(0.0, f64::max);
            assert!(gap < 1e-4, "{what}: the body {gap} m off at {f} ({a:?} against {b:?})");
            {
                let dv = (0..3).map(|i| (va[i] - vb[i]).abs()).fold(0.0, f32::max);
                assert!(dv < 1e-3, "{what}: the body's velocity at {f}: {va:?} against {vb:?}");
            }
        }
    }
}

/// M2 F1, @fable-reviewer's A1 control: a frame signature at a frame a late pose's preview reaches is never the
/// previewed live state's. The same run as above with signatures every 8 frames: at 40 the live state holds the
/// preview, so its live root there isn't a cut's; the signed root is the plain replay's.
#[test]
fn a_frame_signature_under_a_preview_is_the_plain_replay_s() {
    let sig_replica = |world: World| {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
        config.on_loop_cap = u64::MAX;
        config.cut_every = K;
        config.sig_every = K;
        ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica")
    };
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 1);
    let (mut set, mut plain) = (sig_replica(world()), sig_replica(world()));
    let (mut s_set, mut s_plain) = (Source::default(), Source::default());
    for f in 1..=33u64 {
        if f < 26 {
            let e = pose(&mut b, f);
            s_set.add(e.clone());
            s_plain.add(e);
        }
        set.advance(Frame(f), &mut s_set);
        plain.advance(Frame(f), &mut s_plain);
    }
    for f in 26..=30 {
        let e = pose(&mut b, f);
        s_set.put(e.clone());
        s_plain.put(e);
    }
    s_set.held = Some(Frame(26));
    for f in 34..=41 {
        set.advance(Frame(f), &mut s_set);
        plain.advance(Frame(f), &mut s_plain);
    }
    assert!(set.previewed_poses().1.is_some_and(|p| p <= Frame(40)), "the preview reaches 40");
    let signed = |r: &mut ReplicaImpl<PeWorld>, s: &Source| {
        let mut points = Vec::new();
        loop {
            let p = r.sig_points(Frame(41), None, 10, s);
            if p.is_empty() {
                break points;
            }
            points.extend(p);
        }
    };
    let (mine, theirs) = (signed(&mut set, &s_set), signed(&mut plain, &s_plain));
    let at40 = |ps: &[pe_seams::SigPoint]| ps.iter().find(|p| p.frame == Frame(40)).copied().expect("signed at 40");
    assert_eq!(at40(&mine), at40(&theirs), "the signature at 40 is the plain replay's");
    assert_ne!(set.grid_root(Frame(40)), Some(at40(&theirs).root), "the live root at 40 holds the preview");
    assert_eq!(mine, theirs, "every signature is the plain replay's");
}
