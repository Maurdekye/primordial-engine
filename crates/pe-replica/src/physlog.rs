//! Re-solve step 4, L4 piece 5: the live history's physics log, what a masked job grows its reach and moves its
//! ghosts from (`step4-l4-design-d1.md` section 3).
//!
//! With masked jobs on, every step of the live history (and of an off-loop copy that logs, whose log a swap puts in)
//! records, by frame: the pairs whose coupling began and the transient dependencies of player moves and swept pairs
//! (pe-physics [`pe_physics::Couplings`]'s `began` and `read`, each pair (lesser, greater), sorted, once), and the
//! proxy-move log's rows ([`pe_physics::ShapeMove`], sorted by (object, place)). A frame's rows are its step's: the
//! moves its pair update noted (the boxes a step's end enlarged come as the next frame's rows, when the pair test reads
//! them). So the row at `f` is what step `f`'s pair test (the broad phase's pair update at the start of that step's
//! collide) read for each moved shape, and a masked copy that sets its ghosts' boxes from the row at `f` just before
//! stepping `f` (`ReplicaImpl::step`, [`crate::l4mask::Masked::ghost_rows`]) has that same pair test read the same
//! boxes. Rows set one frame late or early would be read by the wrong step: the ghost row (`restore.rs`, a ghost
//! follows the replaced history) fails then. It is kept under the entry log's rules (C1, @engine-architect): the same coverage (`entry_log_from`), from the
//! tail, spliced from a swapped-in copy over what it re-stepped, reset by an import, charged and capped.

use std::collections::BTreeMap;
use std::sync::Arc;

use pe_core::ids::ObjectId;
use pe_physics::ShapeMove;
use pe_seams::Frame;

/// One frame's physics log.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PhysFrame {
    /// Pairs that began a coupling or were read (a player move's or a swept pair's dependency), (lesser, greater),
    /// sorted, each once.
    pub links: Vec<(ObjectId, ObjectId)>,
    /// The proxy-move log's rows, sorted by (object, place).
    pub moves: Vec<ShapeMove>,
}

impl PhysFrame {
    /// The frame's log from a step's couplings and moves.
    pub fn of(couplings: &pe_physics::Couplings, moves: Vec<ShapeMove>) -> PhysFrame {
        let mut links: Vec<(ObjectId, ObjectId)> =
            couplings.began.iter().chain(&couplings.read).map(|&(a, b)| if a < b { (a, b) } else { (b, a) }).collect();
        links.sort_unstable();
        links.dedup();
        PhysFrame { links, moves }
    }

    fn is_empty(&self) -> bool {
        self.links.is_empty() && self.moves.is_empty()
    }

    fn bytes(&self) -> usize {
        self.links.len() * size_of::<(ObjectId, ObjectId)>() + self.moves.len() * size_of::<ShapeMove>()
    }
}

/// The physics log by frame ([module docs](self)); a frame with nothing logged has no entry.
#[derive(Clone, Debug, Default)]
pub(crate) struct PhysLog {
    frames: BTreeMap<Frame, Arc<PhysFrame>>,
    bytes: usize,
}

impl PhysLog {
    /// The step of `f` logged this; a later record of the same frame replaces it.
    pub fn record(&mut self, f: Frame, frame: PhysFrame) {
        if let Some(old) = self.frames.remove(&f) {
            self.bytes -= old.bytes();
        }
        if !frame.is_empty() {
            self.bytes += frame.bytes();
            self.frames.insert(f, Arc::new(frame));
        }
    }

    /// What the step of `f` logged (`None`: nothing).
    pub fn at(&self, f: Frame) -> Option<&PhysFrame> {
        self.frames.get(&f).map(|a| &**a)
    }

    /// Drops the frames below `to`.
    pub fn trim_below(&mut self, to: Frame) {
        let keep = self.frames.split_off(&to);
        self.bytes -= self.frames.values().map(|f| f.bytes()).sum::<usize>();
        self.frames = keep;
    }

    /// The oldest frame with a record.
    pub fn first_frame(&self) -> Option<Frame> {
        self.frames.keys().next().copied()
    }

    /// Its bytes (the charge against its cap).
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// The frames in `[from, to)` become `other`'s there (a swapped-in copy's re-step replaced that history).
    pub fn splice(&mut self, from: Frame, to: Frame, other: &PhysLog) {
        let mut above = self.frames.split_off(&from);
        let rest = above.split_off(&to);
        self.frames.extend(other.frames.range(from..to).map(|(f, a)| (*f, Arc::clone(a))));
        self.frames.extend(rest);
        self.bytes = self.frames.values().map(|f| f.bytes()).sum();
    }

    /// Every object a move row names, removal rows included (a ghost's lifetime: L4 piece 5).
    pub fn objects_moved(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.frames.values().flat_map(|f| f.moves.iter().map(|m| m.object))
    }

    /// The frames in `[from, to)`, sharing their records: what a re-run job is handed (it reads no live state).
    pub fn slice(&self, from: Frame, to: Frame) -> PhysLog {
        let frames: BTreeMap<Frame, Arc<PhysFrame>> =
            self.frames.range(from..to).map(|(f, a)| (*f, Arc::clone(a))).collect();
        let bytes = frames.values().map(|f| f.bytes()).sum();
        PhysLog { frames, bytes }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    #[test]
    fn a_frame_keeps_its_pairs_ordered_and_once() {
        let c = pe_physics::Couplings {
            began: vec![(id(3), id(1)), (id(1), id(2))],
            ended: vec![(id(5), id(6))],
            read: vec![(id(1), id(3)), (id(2), id(4))],
            areas: Vec::new(),
        };
        let f = PhysFrame::of(&c, Vec::new());
        assert_eq!(f.links, vec![(id(1), id(2)), (id(1), id(3)), (id(2), id(4))]);
    }

    #[test]
    fn splice_slice_and_trim_keep_the_charge() {
        let frame = |n: u128| PhysFrame { links: vec![(id(n), id(n + 1))], moves: Vec::new() };
        let mut log = PhysLog::default();
        for f in 0..6 {
            log.record(Frame(f), frame(f as u128));
        }
        let one = frame(0).bytes();
        assert_eq!(log.bytes(), 6 * one);
        let mut other = PhysLog::default();
        other.record(Frame(2), frame(20));
        log.splice(Frame(2), Frame(4), &other);
        assert_eq!(log.at(Frame(2)), Some(&frame(20)));
        assert_eq!(log.at(Frame(3)), None);
        assert_eq!(log.bytes(), 5 * one);
        let s = log.slice(Frame(1), Frame(3));
        assert_eq!((s.first_frame(), s.bytes()), (Some(Frame(1)), 2 * one));
        log.trim_below(Frame(4));
        assert_eq!((log.first_frame(), log.bytes()), (Some(Frame(4)), 2 * one));
        log.record(Frame(5), PhysFrame::default());
        assert_eq!(log.bytes(), one);
    }
}
