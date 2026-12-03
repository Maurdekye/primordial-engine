//! L3: the keyframe ring on E10's grouped keyframes. A replica whose ring groups keyframes gives every root and live
//! root an all-whole ring gives, through rollbacks from late entries, over a ball pit that mostly sleeps.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_replica::mock::MockClock;
use pe_replica::{KeptPolicy, PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    ChainHead, Class, Cut, CutRef, DomainId, EntrySource, FinalCut, Finalized, Frame, HostTime, LineId, ObjectId, Pos,
    Replica, SignedEntry,
};
use pe_world::{BlobStore, Input, World, perm};

/// Agreement's stand-in: entries by frame, in a fixed order; nothing is trimmed.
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

const K: u64 = 8;
const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_234_567_891) };

fn keys() -> TestKeys {
    TestKeys::new(5, 2)
}

fn replica(world: World, min_resting: f64) -> ReplicaImpl<PeWorld> {
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    config.keyframe_min_resting = min_resting;
    ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica")
}

fn push(b: &mut EntryBuilder, at: u64, object: ObjectId, impulse: [f32; 3]) -> SignedEntry {
    b.next(Class::Input, Frame(at), Bytes::from(Input::Push { object, impulse, at: None }.encode()))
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

/// A 64-ball pit settles for 6 s, then A pokes one ball every 40 frames and B's pokes of another arrive 5 frames
/// late, so each rolls the live history back past it. The grouped ring and the all-whole ring take the same live
/// root at every cut frame and the same root at every cut, and the grouped one did hold grouped keyframes.
#[test]
fn a_grouped_ring_gives_every_root_an_all_whole_ring_gives_through_rollbacks() {
    let (settle, to, late) = (360u64, 600u64, 5u64);
    let keys = keys();
    let mut world = pe_world::preset::ball_pit_with(7, BlobStore::default(), Pos::ORIGIN, 64);
    world.set_member(keys.key(0), perm::EDIT);
    world.set_member(keys.key(1), perm::EDIT);
    let ball = |i: usize| pe_world::preset::find(&world, &format!("Ball {i}")).expect("a ball");
    let (poked, late_poked) = (ball(3), ball(40));
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let (mut grouped, mut whole) = (replica(world.clone(), pe_physics::GROUPED_MIN_RESTING), replica(world, 2.0));
    let (mut s_grouped, mut s_whole) = (Source::default(), Source::default());
    let mut known: Vec<SignedEntry> = Vec::new();
    let add = |e: SignedEntry, known: &mut Vec<SignedEntry>, sg: &mut Source, sw: &mut Source| {
        sg.add(e.clone());
        sw.add(e.clone());
        known.push(e);
    };
    let remote: Vec<SignedEntry> =
        (settle + 20..to).step_by(40).map(|f| push(&mut b, f, late_poked, [0.0, 0.05, 0.02])).collect();
    let (mut arrived, mut most_grouped, mut rooted) = (0, 0, 0);
    for present in 1..=to {
        if present > settle && present % 40 == 0 {
            add(push(&mut a, present, poked, [0.03, 0.04, 0.0]), &mut known, &mut s_grouped, &mut s_whole);
        }
        while remote.get(arrived).is_some_and(|e| e.entry.stamp.0 + late <= present) {
            add(remote[arrived].clone(), &mut known, &mut s_grouped, &mut s_whole);
            arrived += 1;
        }
        grouped.advance(Frame(present), &mut s_grouped);
        whole.advance(Frame(present), &mut s_whole);
        most_grouped = most_grouped.max(grouped.keyframe_kinds().0);
        let f = present.saturating_sub(2 * late);
        if f > 0 && f.is_multiple_of(K) {
            assert_eq!(grouped.live_root(Frame(f)), whole.live_root(Frame(f)), "the live root at {f}");
            let cut = cut_at(&known, f / K, f);
            let (g, w) = (grouped.root_at_cut(&cut, &mut s_grouped), whole.root_at_cut(&cut, &mut s_whole));
            assert_eq!(g, w, "the root at the cut at {f}");
            rooted += usize::from(g.is_ok());
            if std::env::var_os("PE_RING_TRACE").is_some() {
                eprintln!("f {f}: kinds {:?} rooted {}", grouped.keyframe_kinds(), g.is_ok());
            }
        }
    }
    assert!(most_grouped > 0, "the grouped ring held grouped keyframes");
    assert!(rooted >= 50, "roots taken at {rooted} cuts");
    assert_eq!(whole.keyframe_kinds().0, 0, "the other ring is all whole");
    assert_eq!((grouped.faults(), whole.faults()), (0, 0));
}

/// Kept cuts every this many frames, votes this far behind the present, finals this far: the ring trims between a
/// cut's vote and its finalize, as in a session.
const KEPT_EVERY: u64 = 32;
const VOTE_BEHIND: u64 = 8;
const FINAL_BEHIND: u64 = 64;

/// What became of each final cut: its frame, the ring keyframe's kind there right after its finalize, whether it was
/// kept, and the live keyframe's kind at its frame when it was voted.
type Finals = Vec<(u64, Option<bool>, bool, Option<bool>)>;

/// A pit of `balls` balls settles, then B's pushes on the floor (a static: nothing moves) arrive 5 frames late every 8
/// frames, each rolling the live history back, so every cut above is rooted by a vote's re-step (E3) and its keyframe
/// is owed. The ring keeps a keyframe every 8 frames and thins fast (one young spacing), so a keyframe the vote
/// settles is gone before its cut goes final. Each 8th frame's cut is voted `VOTE_BEHIND` frames later and goes final
/// `FINAL_BEHIND` frames later, except the first kept-due one at or above `skip_from`, which never goes final.
fn kept_pit(
    balls: usize,
    to: u64,
    skip_from: Option<u64>,
    max_bytes: usize,
) -> (ReplicaImpl<PeWorld>, Finals, Option<u64>) {
    let keys = keys();
    let mut world = pe_world::preset::ball_pit_with(7, BlobStore::default(), Pos::ORIGIN, balls);
    world.set_member(keys.key(0), perm::EDIT);
    world.set_member(keys.key(1), perm::EDIT);
    let floor = pe_world::preset::find(&world, "Floor").expect("the floor");
    let mut b = EntryBuilder::new(&keys, 1);
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    config.kept = KeptPolicy { every: KEPT_EVERY, window: 10_000, max_bytes };
    config.policy = pe_replica::ring::Policy { spacing: K, dense: 1 };
    let mut live = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    let (mut s, mut known, mut finals) = (Source::default(), Vec::new(), Vec::new());
    let remote: Vec<SignedEntry> = (380..to).step_by(8).map(|f| push(&mut b, f, floor, [0.0, 0.01, 0.0])).collect();
    let (mut arrived, mut voted, mut skipped) = (0, BTreeMap::new(), None);
    for present in 1..=to {
        while remote.get(arrived).is_some_and(|e| e.entry.stamp.0 + 5 <= present) {
            s.add(remote[arrived].clone());
            known.push(remote[arrived].clone());
            arrived += 1;
        }
        live.advance(Frame(present), &mut s);
        let v = present.saturating_sub(VOTE_BEHIND);
        if v > 0 && v.is_multiple_of(K) {
            let cut = cut_at(&known, v / K, v);
            let root = live.root_at_cut(&cut, &mut s).expect("a root");
            voted.insert(v, (cut, root, live.ring_key_grouped(Frame(v))));
        }
        let f = present.saturating_sub(FINAL_BEHIND);
        if let Some((cut, root, at_vote)) = voted.remove(&f).filter(|_| f > 0) {
            let due = live.kept_cuts().last().map_or(0, |k| k.0 + KEPT_EVERY);
            if skipped.is_none() && skip_from.is_some_and(|from| f >= from) && f >= due {
                skipped = Some(f);
                continue;
            }
            assert_eq!(live.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Agreed);
            let kind = live.ring_key_grouped(Frame(f));
            // The floor's keyframe has its rows (the held state's world), even where the live key's didn't (E3).
            let floor = live.floor_frame();
            assert!(!live.ring_without_rows().contains(&floor), "the floor's keyframe at {floor:?} lacks its rows");
            finals.push((f, kind, live.kept_cuts().last() == Some(&Frame(f)), at_vote));
            if std::env::var_os("PE_RING_TRACE").is_some() {
                let kept = finals.last().unwrap().2;
                eprintln!("final {f}: kind {kind:?} kept {kept} at vote {at_vote:?} unheld {}", live.kept_key_unheld());
            }
        }
    }
    assert_eq!(live.faults(), 0);
    (live, finals, skipped)
}

/// L4 proper's first piece (@engine-architect's rulings on the kept-cut trace): a kept final cut keeps the live
/// keyframe, grouped where the ring grouped it, instead of the held root's whole snapshot, when it has the held
/// state's vector (A); and a vote at or above the kept-due frame leaves that keyframe owed until the floor passes it,
/// so the ring's thinning between the vote and the finalize doesn't drop it (the hold). So a kept cut rooted by a
/// vote keeps a grouped keyframe wherever the live keyframe at its frame was grouped at the vote. In debug,
/// `move_floor` checks each kept live keyframe against the held root's physics hash. Red without the hold: those
/// kept cuts keep a whole snapshot (`kept_key_unheld` counts them).
#[test]
fn a_kept_cut_rooted_by_a_vote_keeps_the_live_grouped_keyframe() {
    let (live, finals, _) = kept_pit(12, 640, None, usize::MAX);
    let kept: Vec<_> = finals.iter().filter(|(f, _, k, v)| *f > 380 && *k && *v == Some(true)).collect();
    assert!(kept.len() >= 2, "kept cuts after the pokes began, grouped at the vote: {finals:?}");
    assert!(kept.iter().all(|(_, g, ..)| *g == Some(true)), "a kept cut kept a whole snapshot: {kept:?}");
    assert_eq!(live.kept_key_unheld(), 0);
    // Piece 2 (L4 design 1.6): each of them keeps that grouped keyframe as its image, beside its transfer.
    for (f, ..) in &kept {
        assert_eq!(live.kept_image_grouped(Frame(*f)), Some(true), "the kept cut at {f} keeps its image");
    }
    assert_eq!(live.kept_images_dropped(), 0);
}

/// Piece 2: a kept cut's image is optional. Under a byte cap the images go first, never a cut for its image: with a
/// cap below one transfer every image is dropped and counted, and the newest kept cut stays, a whole base on its
/// transfer.
#[test]
fn the_byte_cap_drops_kept_images_before_kept_cuts() {
    let (live, finals, _) = kept_pit(12, 640, None, 1);
    let kept = live.kept_cuts();
    assert!(!kept.is_empty(), "the newest kept cut stays: {finals:?}");
    assert!(kept.iter().all(|&f| live.kept_image_grouped(f) == Some(false)), "no image under the cap");
    assert!(live.kept_images_dropped() > 0, "the images were dropped and counted");
}

/// The control: the first kept-due cut after the pokes begin never goes final; the later kept cuts, voted while it was
/// due, keep their grouped keyframes too.
#[test]
fn a_later_kept_cut_after_an_unfinalized_due_one_keeps_its_grouped_keyframe() {
    let (live, finals, skipped) = kept_pit(12, 640, Some(440), usize::MAX);
    let skipped = skipped.expect("a due cut skipped");
    let later: Vec<_> = finals.iter().filter(|(f, _, k, v)| *f > skipped && *k && *v == Some(true)).collect();
    assert!(!later.is_empty(), "a later kept cut grouped at the vote: {finals:?}");
    assert!(later.iter().all(|(_, g, ..)| *g == Some(true)), "a later kept cut kept a whole snapshot: {later:?}");
    assert_eq!(live.kept_key_unheld(), 0);
}
