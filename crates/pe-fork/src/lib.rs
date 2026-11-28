//! Forks (logic.md 10.4.1): a private copy of the world on the author's machine. It is stepped, edited and rolled
//! back like the real one, and is never sent, voted on or hashed into anything shared.
//!
//! - **Start:** the live replica's agreed state at `Cv`, rebuilt exactly ([`ReplicaImpl::fork_at_agreed`]). A fork
//!   starts in the past by the confirmation delay, and holds none of the author's entries that are not final yet;
//!   every answer carries the fork's frame.
//! - **Entries:** the fork's own log. Edits and inputs of the local member are stamped at the fork's frame (the next it
//!   steps) and applied by pe-world's ordinary `apply`, so a fork refuses exactly what the world would.
//! - **Isolation, by construction:** this crate depends on neither pe-agree nor pe-net (tests/fork.rs reads the
//!   manifest), its entry source is private, and a [`Fork`] exports no entry, log or bytes, only reports and the
//!   world for reads. Its entries carry no signature, so any agreement would refuse even a copied one.
//! - **History:** the fork finalizes its own cuts as it steps (no votes) and keeps [`KEEP`] frames above its floor, so
//!   its memory is a live replica's over that span however long it runs; a rollback reaches back at most that far,
//!   never below the fork's start.

pub mod test;

use std::collections::BTreeMap;

use bytes::Bytes;
use pe_core::{ChainId, LineId, MemberKey};
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl, ScriptRunner};
use pe_seams::{
    ChainHead, Class, Cut, CutRef, Entry, EntryRef, EntrySource, FinalCut, Finalized, Frame, Hash, Outcome, Replica,
    Signature, SignedEntry,
};
use pe_world::World;
use pe_world::edit::Transaction;

/// The most frames one [`Fork::step`] call steps: 30 s at 60 Hz (logic.md 10.4.1).
pub const MAX_STEP: u64 = 1_800;
/// The frames a fork keeps above its floor, and so the farthest a rollback reaches: 10 s at 60 Hz.
pub const KEEP: u64 = 600;

/// Why a fork call was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForkError {
    /// More than [`MAX_STEP`] frames in one call.
    TooManyFrames { asked: u64, max: u64 },
    /// A rollback below what the fork keeps: its start, or [`KEEP`] frames back.
    NotKept { asked: Frame, lowest: Frame },
    /// A rollback to the fork's present or later: nothing to replay.
    NotPast { asked: Frame, frame: Frame },
}

/// The fork's own log: its entries by frame, and the cuts it finalized. Private, so nothing outside the fork can feed
/// or read it.
#[derive(Default)]
struct ForkSource {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
    final_cut: Option<FinalCut>,
}

impl ForkSource {
    fn add(&mut self, e: SignedEntry) {
        let f = e.entry.stamp;
        let at = self.entries.entry(f).or_default();
        at.push(e);
        at.sort_by_key(|e| (e.entry.chain, e.entry.seq));
        self.change_from(f);
    }

    fn change_from(&mut self, f: Frame) {
        self.changed = Some(self.changed.map_or(f, |c| c.min(f)));
    }
}

impl EntrySource for ForkSource {
    fn final_cut(&self) -> Option<&FinalCut> {
        self.final_cut.as_ref()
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

/// The nonce of every fork chain: no live chain uses it, so a fork chain's id is never a live one's.
const FORK_NONCE: [u8; 32] = *b"pe.fork chain, never on the line";

/// One member's chain in the fork's log.
struct Chain {
    chain: ChainId,
    seq: u64,
    prev: Option<EntryRef>,
    /// The chain's head after each of its entries, in stamp order (stamps never go down), from the newest one below
    /// the floor up.
    heads: Vec<(Frame, ChainHead)>,
}

/// A fork: a private replica of the world, with its own log.
pub struct Fork {
    replica: ReplicaImpl<PeWorld>,
    source: ForkSource,
    start: Frame,
    line: LineId,
    author: MemberKey,
    /// The fork's chains: the local member's, and those of other members on whose behalf the fork stamps an entry
    /// (`code.test`'s attestations), each from [`FORK_NONCE`].
    chains: BTreeMap<MemberKey, Chain>,
    height: u64,
    cut_every: u64,
    /// Local finalizes that failed because the fork's root at a cut wasn't its live root.
    stuck: u64,
}

impl Fork {
    /// A fork of `live` at its agreed state, for the local member `author` on `line`, running scripts with `runner`
    /// (a replica without one refuses to step a world with scripts). `None` before `live`'s first agreed finalize
    /// (see [`ReplicaImpl::fork_at_agreed`]).
    pub fn at_agreed(
        live: &ReplicaImpl<PeWorld>,
        config: ReplicaConfig,
        line: LineId,
        author: MemberKey,
        runner: Option<Box<dyn ScriptRunner>>,
    ) -> Option<Fork> {
        let cut_every = config.cut_every;
        let mut replica = live.fork_at_agreed(config)?;
        if let Some(runner) = runner {
            replica = replica.with_runner(runner);
        }
        let start = replica.frame();
        Some(Fork {
            replica,
            source: ForkSource::default(),
            start,
            line,
            author,
            chains: BTreeMap::new(),
            height: 0,
            cut_every,
            stuck: 0,
        })
    }

    /// The next frame the fork steps, where its new entries are stamped.
    pub fn frame(&self) -> Frame {
        self.replica.frame()
    }

    /// The frame the fork started at (`Cv`'s).
    pub fn start(&self) -> Frame {
        self.start
    }

    /// The fork's world, for reads.
    pub fn world(&self) -> &World {
        self.replica.world().world()
    }

    /// The fork's replica, for reads (its roots, faults and counts).
    pub fn replica(&self) -> &ReplicaImpl<PeWorld> {
        &self.replica
    }

    /// Local finalizes that failed: the fork's root at a cut differed from its own live root there. A fork agrees
    /// with itself, so any count here is an engine fault, and the fork's history then grows past [`KEEP`].
    pub fn stuck_finalizes(&self) -> u64 {
        self.stuck
    }

    /// The fork's root at a cut-grid frame, while it keeps it. A rollback's re-step of an unscripted world takes no
    /// root (E3); this takes it then from the keyframe saved there, as a vote would ([`ReplicaImpl::grid_root`]).
    pub fn root_at(&mut self, frame: Frame) -> Option<Hash> {
        self.replica.grid_root(frame)
    }

    /// Queues `tx` at the fork's frame. Its outcome is known once that frame is stepped ([`Fork::outcome`]).
    pub fn apply(&mut self, tx: &Transaction) -> EntryRef {
        self.entry(self.author, Class::Edit, Bytes::from(tx.encode()))
    }

    /// Queues `tx` at the fork's frame as `member`'s: only `code.test`, for the attestations a fork's other voters
    /// would give. A fork's entries are unsigned and never leave it, so this is a private stand-in, never a forgery
    /// any agreement could accept.
    pub(crate) fn apply_as(&mut self, member: MemberKey, tx: &Transaction) -> EntryRef {
        self.entry(member, Class::Edit, Bytes::from(tx.encode()))
    }

    /// Queues one input of the local member (pe-world's `Input`, encoded) at the fork's frame.
    pub fn input(&mut self, input: &pe_world::Input) -> EntryRef {
        self.entry(self.author, Class::Input, Bytes::from(input.encode()))
    }

    /// What became of an entry, once stepped.
    pub fn outcome(&self, e: &EntryRef) -> Option<(Frame, Outcome)> {
        self.replica.outcome(e)
    }

    /// Steps `n` frames, at most [`MAX_STEP`], finalizing the fork's own cuts so it keeps [`KEEP`] frames.
    pub fn step(&mut self, n: u64) -> Result<(), ForkError> {
        if n > MAX_STEP {
            return Err(ForkError::TooManyFrames { asked: n, max: MAX_STEP });
        }
        let to = Frame(self.frame().0 + n);
        // In steps of at most KEEP / 2, so the floor follows within one keep window.
        while self.frame() < to {
            let next = Frame((self.frame().0 + KEEP / 2).min(to.0));
            self.replica.advance(next, &mut self.source);
            self.finalize_kept();
        }
        Ok(())
    }

    /// Rewinds to `to` and replays to where the fork was: the frames from `to` are stepped again from the fork's
    /// own history, as a late entry would make a live replica do.
    pub fn rollback(&mut self, to: Frame) -> Result<(), ForkError> {
        let frame = self.frame();
        if to >= frame {
            return Err(ForkError::NotPast { asked: to, frame });
        }
        let lowest = self.lowest_rollback();
        if to < lowest {
            return Err(ForkError::NotKept { asked: to, lowest });
        }
        self.source.change_from(to);
        self.replica.advance(frame, &mut self.source);
        Ok(())
    }

    /// The lowest frame [`Fork::rollback`] reaches: the fork's floor, or its start before the first local finalize.
    pub fn lowest_rollback(&self) -> Frame {
        self.start.max(self.replica.floor_frame())
    }

    fn entry(&mut self, author: MemberKey, class: Class, payload: Bytes) -> EntryRef {
        let (line, domain, stamp) = (self.line, self.replica.domain(), self.frame());
        let c = self.chains.entry(author).or_insert_with(|| Chain {
            chain: ChainId::new(line, author, FORK_NONCE),
            seq: 0,
            prev: None,
            heads: Vec::new(),
        });
        c.seq += 1;
        let entry = Entry {
            line,
            author,
            chain: c.chain,
            seq: c.seq,
            prev: c.prev,
            nonce: (c.seq == 1).then_some(FORK_NONCE),
            domain,
            stamp,
            class,
            payload,
        };
        let id = entry.id();
        c.prev = Some(id);
        c.heads.push((stamp, ChainHead { chain: c.chain, author, seq: c.seq, entry: id }));
        // No signature: the replica checks none, and nothing on the line would accept this entry.
        self.source.add(SignedEntry { entry, sig: Signature([0; 64]) });
        id
    }

    /// Finalizes the newest cut-grid frame at least [`KEEP`] frames below the present, above the current floor.
    fn finalize_kept(&mut self) {
        let Some(below) = self.frame().0.checked_sub(KEEP) else { return };
        let f = below - below % self.cut_every;
        if f <= self.lowest_rollback().0 {
            return;
        }
        // After a rollback of an unscripted world the re-stepped frames hold no live root (E3): take it from the keyframe.
        let Some(root) = self.replica.grid_root(Frame(f)) else { return };
        self.height += 1;
        let heads = self.heads_below(Frame(f));
        let cut = Cut { at: CutRef { line: self.line, height: self.height, frame: Frame(f) }, heads };
        if self.replica.root_at_cut(&cut, &mut self.source) != Ok(root) {
            self.stuck += 1;
            debug_assert!(false, "a fork's root at its own cut is its live root (frame {f})");
            return;
        }
        let fin = FinalCut { cut, root, voters: vec![] };
        self.source.final_cut = Some(fin.clone());
        let done = self.replica.finalize(&fin, &mut self.source);
        debug_assert_eq!(done, Finalized::Agreed, "a fork agrees with itself");
        // Entries below the floor are never stepped again; of the heads below it, only the newest is still needed.
        self.source.entries = self.source.entries.split_off(&Frame(f));
        for c in self.chains.values_mut() {
            let below = c.heads.partition_point(|(stamp, _)| *stamp < Frame(f));
            c.heads.drain(..below.saturating_sub(1));
        }
    }

    /// Each fork chain's head among its entries stamped below `f`.
    fn heads_below(&self, f: Frame) -> Vec<ChainHead> {
        let mut heads: Vec<ChainHead> = (self.chains.values())
            .filter_map(|c| c.heads.partition_point(|(stamp, _)| *stamp < f).checked_sub(1).map(|i| c.heads[i].1))
            .collect();
        heads.sort();
        heads
    }
}
