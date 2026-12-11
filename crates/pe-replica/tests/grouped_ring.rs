//! L3: the keyframe ring on E10's grouped keyframes. A replica whose ring groups keyframes gives every root and live
//! root an all-whole ring gives, through rollbacks from late entries, over a ball pit that mostly sleeps.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    ChainHead, Class, Cut, CutRef, DomainId, EntrySource, FinalCut, Frame, HostTime, LineId, ObjectId, Pos, Replica,
    SignedEntry,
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
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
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
