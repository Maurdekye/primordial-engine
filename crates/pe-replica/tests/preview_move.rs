//! A late `Move`'s preview (`ReplicaImpl::preview_late_moves`; pe-app's coalescer,
//! @ticket:primordial-engine/coalescer-a-late-move-holds-the-other-player-s-b): before an advance's steps, the live
//! state takes each held-back `Move` as stepping it at its stamp would have left its body's row, and the ordinary
//! mover carries the body from there. As with a late hand pose's preview (tests/preview.rs), no live root, keyframe or
//! transfer from there on is a cut's: a cut that leaves the late moves out roots as on a replica that never previewed
//! them, and the rollback that steps them makes the live history a cut's again.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    ChainHead, Class, Cut, CutRef, DomainId, EntrySource, Frame, Hash, HostTime, LineId, ObjectId, Pos, Replica,
    SignedEntry,
};
use pe_world::preset::{Preset, Session, m1_session};
use pe_world::{BlobStore, Input, MoveSample, World, perm};

const LINE: LineId = LineId(Hash([7; 32]));
const K: u64 = 8;
const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_000_000_000) };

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

fn keys() -> TestKeys {
    TestKeys::new(3, 2)
}

/// The plane: a body at each member's feet.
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

fn replica() -> ReplicaImpl<PeWorld> {
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
    config.cut_every = K;
    ReplicaImpl::new(PeWorld::new(plane(), DomainId(0)), config).expect("a replica")
}

fn body_of(r: &ReplicaImpl<PeWorld>) -> ObjectId {
    r.world().world().body_of(keys().key(1)).expect("B's body")
}

/// B's `Move` at frame `f`, as pe-app sends them: one sample and a hold of six frames. B walks forward, steering
/// left and right from frame 20, so a late move changes where its body goes.
fn step(b: &mut EntryBuilder, body: ObjectId, f: u64) -> SignedEntry {
    let x = if f < 20 { 0 } else { ((f % 7) as i8 - 3) * 20 };
    let s = MoveSample {
        stick: [x, 127],
        stick_yaw: 0,
        heading: 0,
        jumps: 0,
        head_pos: [0.0, 1.6, 0.0],
        head_rot: [0.0, 0.0, 0.0, 1.0],
        tracked: true,
    };
    let i = Input::Move { body, samples: vec![s], hold: 6 };
    b.next(Class::Input, Frame(f), Bytes::from(i.encode()))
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
    Cut { at: CutRef { line: LINE, height, frame: Frame(frame) }, heads: heads.into_values().collect() }
}

fn at(r: &ReplicaImpl<PeWorld>) -> Pos {
    r.world().world().store().world_transform(body_of(r)).expect("the body").pos
}

/// B's moves for frames 26 to 30 arrive late, at frame 33, and stay held back while both step on to 41: `set`
/// previews them and `plain` doesn't. The cut at 40 leaves them out, so its entries are exactly what both live
/// histories stepped, and its root must be a plain replay's: without the guard `set` takes its live root there, which
/// holds the preview. Then the hold lets go at the final cut's frame (the coalescer's raise): `set` rolls back to the
/// floor's state, which isn't its live keyframe, so its live history is a cut's once more, and the cut at 48 with every
/// entry roots as `plain`'s.
#[test]
fn a_cut_that_leaves_a_previewed_late_move_out_roots_as_a_plain_replay() {
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 1);
    let (mut set, mut plain) = (replica(), replica());
    let body = body_of(&set);
    let (mut s_set, mut s_plain) = (Source::default(), Source::default());
    let mut on_time = Vec::new();
    for f in 1..=33u64 {
        if f < 26 {
            let e = step(&mut b, body, f);
            s_set.add(e.clone());
            s_plain.add(e.clone());
            on_time.push(e);
        }
        set.advance(Frame(f), &mut s_set);
        plain.advance(Frame(f), &mut s_plain);
    }
    let late: Vec<SignedEntry> = (26..=30).map(|f| step(&mut b, body, f)).collect();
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
    assert!(previewed > 0 && from.is_some(), "the late moves were previewed: {previewed}, from {from:?}");
    assert_ne!(at(&set), at(&plain), "the preview moved the body");

    let cut = cut_at(&on_time, 1, 40);
    let mine = set.root_of_cut(&cut, &s_set).expect("set's root");
    let theirs = plain.root_of_cut(&cut, &s_plain).expect("plain's root");
    assert_eq!(mine, theirs, "a cut without the late moves roots as a plain replay");
    assert_eq!(set.root_of_cut(&cut, &s_set), Ok(theirs));
    assert_eq!(plain.root_of_cut(&cut, &s_plain), Ok(theirs));

    s_set.held = None;
    s_set.changed = Some(Frame(40));
    s_plain.changed = Some(Frame(40));
    for f in 42..=49 {
        set.advance(Frame(f), &mut s_set);
        plain.advance(Frame(f), &mut s_plain);
    }
    assert_eq!(set.previewed_poses().1, None, "the rollback that stepped them ended the preview");
    assert_eq!(at(&set), at(&plain));
    let all: Vec<SignedEntry> = on_time.iter().chain(&late).cloned().collect();
    let cut = cut_at(&all, 2, 48);
    let mine: Hash = set.root_of_cut(&cut, &s_set).expect("set's root");
    assert_eq!(mine, plain.root_of_cut(&cut, &s_plain).expect("plain's root"), "the cut with every entry");
}

/// `RerunCounts::above_preview`: B's moves for frames 26 to 30 are held back and previewed from frame 34, and one for
/// frame 35 comes late on its own. The rollback for it takes the preview back to a state above 26, and so doesn't step
/// the held ones: counted. pe-app's coalescer would have let them go with it, from 26, as the release at the end does:
/// that rollback steps them, and isn't counted.
#[test]
fn a_rollback_above_a_previewed_move_is_counted_and_its_release_is_not() {
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 1);
    let mut r = replica();
    let body = body_of(&r);
    let mut s = Source::default();
    for f in 1..=33u64 {
        if f < 26 {
            s.add(step(&mut b, body, f));
        }
        r.advance(Frame(f), &mut s);
    }
    for f in 26..=30 {
        s.put(step(&mut b, body, f));
    }
    s.held = Some(Frame(26));
    for f in 34..=37 {
        r.advance(Frame(f), &mut s);
    }
    assert!(r.previewed_poses().1.is_some());
    assert_eq!(r.reruns().above_preview, 0, "no rollback yet");

    let f = 35;
    s.add(step(&mut b, body, f));
    let k = r.advance(Frame(38), &mut s).rolled_back_to.expect("the late one rolls back");
    assert!(k > Frame(26), "the case: a state above the held ones, not {k:?}");
    assert_eq!(r.reruns().above_preview, 1);
    assert!(r.previewed_poses().1.is_some(), "previewed again on the re-stepped state");

    s.held = None;
    s.changed = Some(Frame(26));
    let k = r.advance(Frame(39), &mut s).rolled_back_to.expect("the release rolls back");
    assert!(k <= Frame(26), "{k:?}");
    r.advance(Frame(40), &mut s);
    assert_eq!(r.previewed_poses().1, None);
    assert_eq!(r.reruns().above_preview, 1, "the release steps what the preview wrote");
}

/// The preview's own writes are seeds of a reach (`ReplicaImpl::previewed_ids`), for a body: B's moves for frames 26
/// to 30 are held back and previewed from 34, and then a move of A's for 35 comes late. The rollback for it starts above
/// B's held moves, so B's body gets other states than it had, though no entry of B's changed. The observer's check finds
/// none of that outside the reach, and the release empties the set.
#[test]
fn a_rollback_above_a_previewed_move_reaches_the_body_the_preview_wrote() {
    let keys = keys();
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let probe = pe_replica::reach_probe::probe();
    let mut r = replica().with_reach_probe(probe.clone(), true);
    let (body_a, body_b) = (r.world().world().body_of(keys.key(0)).expect("A's body"), body_of(&r));
    let mut s = Source::default();
    for f in 1..=33u64 {
        if f < 26 {
            s.add(step(&mut b, body_b, f));
        }
        r.advance(Frame(f), &mut s);
    }
    for f in 26..=30 {
        s.put(step(&mut b, body_b, f));
    }
    s.held = Some(Frame(26));
    for f in 34..=37 {
        r.advance(Frame(f), &mut s);
    }
    assert_eq!(r.previewed_ids().iter().copied().collect::<Vec<_>>(), [body_b]);

    s.add(step(&mut a, body_a, 35));
    let before = probe.lock().unwrap().clone();
    let k = r.advance(Frame(38), &mut s).rolled_back_to.expect("A's move rolls back");
    assert!(k > Frame(26), "the case: a state above the held moves, not {k:?}");
    r.advance(Frame(39), &mut s);
    let t = probe.lock().unwrap().clone();
    assert_eq!(t.replays, before.replays + 1, "the replay closed");
    assert!(t.checked_body_frames > before.checked_body_frames, "and was checked");
    assert_eq!(t.escapes, before.escapes, "no body outside the reach differs: {:?}", t.first_escapes);

    s.held = None;
    s.changed = Some(Frame(26));
    r.advance(Frame(40), &mut s).rolled_back_to.expect("the release rolls back");
    assert!(r.previewed_ids().is_empty(), "stepped now, not previewed");
}

/// The common case: the hold lets go before finality passes it. `set` rolls back from below the preview's first frame
/// and steps the late moves, as `plain` does when it hears of them, so the body, the live histories and the roots are
/// the same. While held, the preview carries the body on the late moves' stick, so it lands nearer the stepped place
/// than `held`, which holds the last move it stepped. What the mark cost is printed: roots taken from the live
/// history (reused) against frames re-stepped for roots, for `set` and for a replica that never previewed.
#[test]
fn the_rollback_that_steps_the_previewed_moves_ends_the_preview() {
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 1);
    let (mut set, mut held, mut plain) = (replica(), replica(), replica());
    let body = body_of(&set);
    let (mut s_set, mut s_held, mut s_plain) = (Source::default(), Source::default(), Source::default());
    let mut all = Vec::new();
    for f in 1..=33u64 {
        if f < 26 {
            let e = step(&mut b, body, f);
            for s in [&mut s_set, &mut s_held, &mut s_plain] {
                s.add(e.clone());
            }
            all.push(e);
        }
        set.advance(Frame(f), &mut s_set);
        held.advance(Frame(f), &mut s_held);
        plain.advance(Frame(f), &mut s_plain);
    }
    for f in 26..=30 {
        let e = step(&mut b, body, f);
        s_set.put(e.clone());
        s_held.put(e.clone());
        s_plain.add(e.clone());
        all.push(e);
    }
    s_set.held = Some(Frame(26));
    for f in 34..=37 {
        set.advance(Frame(f), &mut s_set);
        held.advance(Frame(f), &mut s_held);
        plain.advance(Frame(f), &mut s_plain);
    }
    let gap = |r: &ReplicaImpl<PeWorld>| {
        let (a, p) = (at(r), at(&plain));
        let d = (a - p).0;
        (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
    };
    assert!(set.previewed_poses().1.is_some());
    assert!(gap(&set) < gap(&held), "previewed {:.4} m from the stepped place, held {:.4} m", gap(&set), gap(&held));
    s_set.held = None;
    s_set.changed = Some(Frame(26));
    s_held.changed = Some(Frame(26));
    for f in 38..=41 {
        set.advance(Frame(f), &mut s_set);
        held.advance(Frame(f), &mut s_held);
        plain.advance(Frame(f), &mut s_plain);
    }
    assert_eq!(set.previewed_poses().1, None, "the rollback ended the preview");
    assert_eq!(at(&set), at(&plain));
    let cut = cut_at(&all, 1, 40);
    let mine = set.root_of_cut(&cut, &s_set).expect("set's root");
    assert_eq!(mine, plain.root_of_cut(&cut, &s_plain).expect("plain's root"));
    assert_eq!(mine, held.root_of_cut(&cut, &s_held).expect("held's root"));
    let (s, h) = (set.scratch(), held.scratch());
    println!(
        "roots reused / frames re-stepped: previewed {} / {}, held {} / {}",
        s.reused, s.frames, h.reused, h.frames
    );
}
