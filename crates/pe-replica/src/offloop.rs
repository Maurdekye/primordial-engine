//! S7 row 4b, piece 1: the off-loop copy of the replica (row4b-plan.md; pe-diverge's `Line`). The merge steps two
//! copies of the world from a restored base on its own threads, entry by entry, and never touches the live replica.
//! An [`OffLoop`] owns its state, so it is `Send` and can live on any thread. It steps exactly as the live replica
//! does: the same three parts of the frame step ([`ReplicaImpl::begin_frame`], `apply_one`, `finish_frame`) in the
//! same order, with `live = false`, so it records no history and takes no keyframes.
//!
//! The caller applies a frame's entries in apply order: the world model's phase ([`OffLoop::phase`]) first, then the
//! agreed order, as the live replica does ([`crate::world::apply_order`]; pe-diverge's `Line::phase`).

use std::collections::BTreeMap;
use std::sync::Arc;

use bytes::Bytes;
use pe_physics::PhysicsError;
use pe_seams::{ChainId, Cut, CutImport, LeafKey, LineId, PhysicsImage};
use pe_seams::{EntryRef, Frame, Hash, ObjectId, Outcome, SignedEntry, StepRecord};
use pe_world::branch::{BranchError, LineListPresent, Sealed, Tail};
use pe_world::{Read, World};

use crate::logic::ScriptRunner;
use crate::peworld::PeWorld;
use crate::replica::{FrameStep, ReplicaImpl};
use crate::world::{Phase, WorldModel};

/// Why an off-loop copy stopped. Never a verdict: the merge faults.
#[derive(Debug)]
pub enum OffLoopError {
    /// The physics refused to copy or rebuild its state.
    Physics(PhysicsError),
    /// The frame couldn't be stepped: a scripted world with no runner.
    NotStepped(Frame),
    /// The physics read under the root at this cut frame failed. The copy has no keyframe to catch its rows up from, so
    /// no state or root of its own from there on would be an in-order history's: it is done with.
    Unreadable(Frame),
}

impl From<PhysicsError> for OffLoopError {
    fn from(e: PhysicsError) -> Self {
        OffLoopError::Physics(e)
    }
}

/// One stepping copy of the world, off the live loop.
pub struct OffLoop<W: WorldModel + Clone> {
    r: ReplicaImpl<W>,
    /// The frame being stepped, once its first entry is applied.
    open: Option<FrameStep>,
    /// The root of the latest cut frame reached, with that frame.
    root: Option<(Frame, Hash)>,
    /// The change records its steps made, by entry, while kept ([`Self::keep_records`]; P4's swap installs them).
    records: Option<BTreeMap<EntryRef, (StepRecord, crate::replica::Seen)>>,
    /// The activation records its steps made, by frame, kept with the change records (P4b).
    acts: BTreeMap<Frame, Vec<pe_seams::Activation>>,
    /// (M2 A4) No record below this frame is kept: a job's copy can re-step from far below where the live replica's
    /// views began (its `notes_from`; a history job's always, an ordinary job's once a history fetch put the base
    /// there), and its swap notes nothing there, so its records there are dropped as they are made, on the job's
    /// thread (@engine-architect's (a) on the 180 s swap tick, and his ruling of 2026-12-10 for every job).
    records_from: Frame,
}

impl<W: WorldModel + Clone> OffLoop<W> {
    /// A copy of `live`'s present, at its frame, stepping its scripts with `runner` (a fork of the live runner over
    /// the same modules, pe-replica's `LogicRunner::fork`; `None` for a world without scripts).
    pub fn of_present(live: &ReplicaImpl<W>, runner: Option<Box<dyn ScriptRunner>>) -> Result<Self, OffLoopError> {
        let r = live.copy_present(runner)?;
        Ok(OffLoop { r, open: None, root: None, records: None, acts: BTreeMap::new(), records_from: Frame(0) })
    }

    /// A copy over `r`, a replica built off the live history ([`ReplicaImpl::rerun_copy`]; P3).
    pub(crate) fn of_replica(r: ReplicaImpl<W>) -> Self {
        OffLoop { r, open: None, root: None, records: None, acts: BTreeMap::new(), records_from: Frame(0) }
    }

    /// (M2 A4) Keep no change or activation record below `from` ([`Self::records_from`]'s field).
    pub(crate) fn with_records_from(mut self, from: Frame) -> Self {
        self.records_from = from;
        self
    }

    /// Keep the change records its steps make, by entry, the newest for each (P4).
    pub(crate) fn keep_records(&mut self) {
        self.records.get_or_insert_with(BTreeMap::new);
    }

    /// The next [`Self::end_frame`] gives no root at `at` ([`ReplicaImpl::leave_out_root`]).
    pub(crate) fn leave_out_root(&mut self, at: Option<Frame>) {
        self.r.leave_out_root(at);
    }

    /// The kept records, taken.
    pub(crate) fn take_records(&mut self) -> Vec<(StepRecord, crate::replica::Seen)> {
        self.records.as_mut().map(std::mem::take).unwrap_or_default().into_values().collect()
    }

    /// The kept activation records, by frame, taken (P4b).
    pub(crate) fn take_acts(&mut self) -> BTreeMap<Frame, Vec<pe_seams::Activation>> {
        std::mem::take(&mut self.acts)
    }

    /// A second copy at the same frame (`O` and `W` from one restore). Only between frames.
    pub fn fork(&self, runner: Option<Box<dyn ScriptRunner>>) -> Result<Self, OffLoopError> {
        assert!(self.open.is_none(), "fork between frames only");
        Ok(OffLoop {
            r: self.r.copy_present(runner)?,
            open: None,
            root: self.root,
            records: None,
            acts: BTreeMap::new(),
            records_from: self.records_from,
        })
    }

    /// The frame this copy steps next.
    pub fn frame(&self) -> Frame {
        self.r.next_frame()
    }

    /// An entry's phase: entries of a frame apply by phase, then in agreed order.
    pub fn phase(e: &SignedEntry) -> Phase {
        W::phase(e)
    }

    /// Applies one entry in the current frame, after the frame's earlier ones (apply order), with its physics effects.
    pub fn apply(&mut self, e: &SignedEntry) -> Result<Outcome, OffLoopError> {
        if self.open.is_none() {
            self.open = Some(self.r.begin_frame(false).ok_or(OffLoopError::NotStepped(self.r.next_frame()))?);
        }
        let acc = self.open.as_mut().expect("opened above");
        Ok(self.r.apply_one(acc, e, false))
    }

    /// Steps physics and scripts to the next frame. Returns the root if that frame is a cut frame. Refused where the
    /// physics read under that root failed ([`OffLoopError::Unreadable`]), but for a masked copy, whose job goes whole.
    pub fn end_frame(&mut self) -> Result<Option<Hash>, OffLoopError> {
        let acc = match self.open.take() {
            Some(acc) => acc,
            None => self.r.begin_frame(false).ok_or(OffLoopError::NotStepped(self.r.next_frame()))?,
        };
        // Asked before the step: a masked chase that ends in it is judged by its own end.
        let (masked, unreadable) = (self.r.is_masked(), self.r.unreadable_roots().count);
        let root = self.r.finish_frame(acc, false);
        if !masked && self.r.unreadable_since(unreadable) {
            return Err(OffLoopError::Unreadable(self.r.next_frame()));
        }
        if let Some(kept) = self.records.as_mut() {
            let from = self.records_from;
            kept.extend(self.r.take_scratch_records().into_iter().filter(|(_, (r, _))| r.frame >= from));
            self.acts.extend(self.r.take_scratch_acts().into_iter().filter(|(f, _)| *f >= from));
        }
        self.r.clear_scratch_records();
        if let Some(h) = root {
            self.root = Some((self.r.next_frame(), h));
        }
        Ok(root)
    }

    /// Its steps log their entries ([`crate::replica::LiveEntryLog`]) when its replica keeps one (masked jobs on): a
    /// masked job's dry run compares the copy's log with the live history's.
    pub(crate) fn log_entries(&mut self) {
        self.r.log_entries_off_loop();
    }

    /// Its physics world, for the live replica to go on with, between frames at `at` where it just took `root`. This copy
    /// has no state afterwards. `None` where it stands elsewhere or can't be saved.
    pub(crate) fn hand_over(&mut self, at: Frame, root: Hash) -> Option<crate::rerun::Handed> {
        let here = self.open.is_none() && self.r.next_frame() == at && self.root == Some((at, root));
        here.then(|| self.r.hand_over(root)).flatten()
    }

    /// The root of its state as it stands, between frames, with its frame. `None` where the physics can't be read.
    pub(crate) fn take_root(&mut self) -> Option<(Frame, Hash)> {
        if self.open.is_some() {
            return None;
        }
        let at = self.r.next_frame();
        self.root = self.r.take_root_at(at).map(|root| (at, root));
        self.root
    }

    /// The root of the latest cut frame this copy reached, with that frame.
    pub fn root(&self) -> Option<(Frame, Hash)> {
        self.root
    }

    /// The faults this copy's steps counted (each a physics or world refusal that live counts too, or a wrong row, which it collects).
    pub fn faults(&self) -> u64 {
        self.r.faults()
    }

    /// The replica this copy steps, for reads.
    pub fn replica(&self) -> &ReplicaImpl<W> {
        &self.r
    }

    /// Its physics by group, between frames ([`ReplicaImpl::save_by_group`]).
    pub(crate) fn save_by_group(&mut self, prev: Option<&pe_physics::Keyframe>) -> Option<Arc<pe_physics::Keyframe>> {
        if self.open.is_some() {
            return None;
        }
        self.r.save_by_group(prev)
    }

    /// The copy's state between frames: its world save and physics keyframe (the re-run's own kept states, P3).
    pub(crate) fn save_state(&mut self) -> Option<(W::Saved, Arc<pe_physics::Keyframe>)> {
        if self.open.is_some() {
            return None;
        }
        self.r.save_state()
    }

    /// Back to a state this copy saved at frame `k` ([`Self::save_state`]), with the vector it had there.
    pub(crate) fn restore_state(
        &mut self,
        k: Frame,
        world: &W::Saved,
        image: &Arc<pe_physics::Keyframe>,
        vector: &crate::vector::Vector,
    ) -> Result<(), OffLoopError> {
        assert!(self.open.is_none(), "restore between frames only");
        self.r.restore_state(k, world, image, vector)?;
        self.root = None;
        if let Some(kept) = self.records.as_mut() {
            kept.retain(|_, (r, _)| r.frame < k);
        }
        self.acts.retain(|f, _| *f < k);
        Ok(())
    }

    /// A masked copy's own state, between frames (L4 piece 5).
    pub(crate) fn save_masked_state(&mut self) -> Option<crate::replica::MaskedState<W::Saved>> {
        if self.open.is_some() {
            return None;
        }
        self.r.save_masked_state()
    }

    /// A masked copy's rewind to `g` ([`ReplicaImpl::rewind_masked`]): what it stepped from there on is replaced.
    pub(crate) fn rewind_masked(
        &mut self,
        g: Frame,
        state: &crate::replica::MaskedState<W::Saved>,
        join: &std::collections::BTreeSet<ObjectId>,
    ) -> Result<crate::replica::Rewound, &'static str> {
        assert!(self.open.is_none(), "rewind between frames only");
        let r = self.r.rewind_masked(g, state, join)?;
        self.root = None;
        if let Some(kept) = self.records.as_mut() {
            kept.retain(|_, (r, _)| r.frame < g);
        }
        self.acts.retain(|f, _| *f < g);
        Ok(r)
    }
}

/// `O` just before an entry (pe-diverge's `Line::Snapshot`): what a put-back copies from (9.3).
#[derive(Clone, Debug)]
pub struct Snapshot {
    /// The world, a copy-on-write clone taken before the entry applied (after the frame's earlier entries).
    pub world: World,
    /// The linear and angular velocity, as they were before the entry, of each body its reads name that the physics
    /// holds, by id. The entry's own effects reach physics after these are taken.
    pub motion: BTreeMap<ObjectId, ([f32; 3], [f32; 3])>,
}

impl OffLoop<PeWorld> {
    /// `O`'s recorded apply (pe-diverge's `Line::apply_recorded`): [`Self::apply`], with the entry's read set and the
    /// [`Snapshot`] of `O` just before it. The reads are the world apply's own: recording stops before its effects are
    /// derived, and the watch for a predicted commit reads nothing of the store.
    pub fn apply_recorded(&mut self, e: &SignedEntry) -> Result<(Outcome, Vec<Read>, Snapshot), OffLoopError> {
        if self.open.is_none() {
            self.open = Some(self.r.begin_frame(false).ok_or(OffLoopError::NotStepped(self.r.next_frame()))?);
        }
        let world = self.r.world().world().clone();
        self.r.world_mut().begin_recorded();
        let (mut reads, mut motion) = (Vec::new(), BTreeMap::new());
        let acc = self.open.as_mut().expect("opened above");
        let outcome = self.r.apply_one_with(acc, e, false, |w, physics| {
            reads = w.end_recorded();
            for id in reads.iter().filter_map(Read::object) {
                if physics.has_body(id)
                    && let Ok(v) = physics.velocity(id)
                {
                    motion.insert(id, v);
                }
            }
        });
        Ok((outcome, reads, Snapshot { world, motion }))
    }
}

/// An agreed `Branch` record's parts (divergence.md 4.7; F3's n = 2 branch): the line the world continues on, the line it
/// branched from, each chain's head at the branch's frame, and the originals above those heads that may be re-issued.
/// The merge job's adapter builds it from the agreed record (pe-diverge's `Line::Branch`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchRecord {
    pub line: LineId,
    pub parent: LineId,
    pub tails: Vec<Tail>,
    pub sealed: Vec<Sealed>,
}

/// Why [`OffLoop::apply_branch`] refused a record. The copy is unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyBranchError {
    /// Not between frames: a `Branch` takes effect at the top of its frame, before any entry of it.
    MidFrame,
    /// The record names the copy's own line, or a parent other than the copy's line.
    WrongLine { at: LineId },
    /// pe-world refused the record.
    Refused(BranchError),
}

impl OffLoop<PeWorld> {
    /// S7 row 4b, piece 5 (pe-diverge's `Line::apply_branch`): a `Branch` main took inside the gap, at the top of its
    /// frame, as the live line took it: the world switches to `b.line` (`World::switch_line`), then records the
    /// branch at the new line's genesis (`World::begin_branch`). Its parent must be the copy's line. Atomic: on a
    /// refusal the copy is as it was.
    pub fn apply_branch(&mut self, b: &BranchRecord) -> Result<(), ApplyBranchError> {
        if self.open.is_some() {
            return Err(ApplyBranchError::MidFrame);
        }
        let at = self.r.world().world().line();
        if b.parent != at || b.line == at {
            return Err(ApplyBranchError::WrongLine { at });
        }
        let w = self.r.world_mut().world_mut();
        let before = w.clone();
        w.switch_line(b.line);
        if let Err(e) = w.begin_branch(b.parent, &b.tails, &b.sealed) {
            *w = before;
            return Err(ApplyBranchError::Refused(e));
        }
        Ok(())
    }

    /// The branch record's key-1 row (`Line::branch_row`): `None` for a world that never branched.
    pub fn branch_row(&self) -> Result<Option<Vec<u8>>, LineListPresent> {
        Ok(self.r.world().world().branch_rows()?.branch)
    }

    /// The branch record's sealed rows, in key order (`Line::sealed`).
    pub fn sealed(&self) -> Result<Vec<Sealed>, LineListPresent> {
        Ok(self.r.world().world().branch_rows()?.sealed)
    }

    /// Removes one sealed original from the branch record, as an applied re-issue of it would (`Line::remove_sealed`).
    /// Whether it was there.
    pub fn remove_sealed(&mut self, chain: ChainId, seq: u64) -> Result<bool, LineListPresent> {
        self.r.world_mut().world_mut().remove_sealed(chain, seq)
    }
}

/// Why [`OffLoop::cut_import`] couldn't build the staged switch's import.
#[derive(Debug)]
pub enum InstallError {
    /// The copy isn't exactly at the cut's frame between frames, with its root there.
    NotAtCut { frame: Frame, cut: Frame },
    /// The physics refused its transfer.
    Physics(PhysicsError),
}

impl From<PhysicsError> for InstallError {
    fn from(e: PhysicsError) -> Self {
        InstallError::Physics(e)
    }
}

impl OffLoop<PeWorld> {
    /// pe-world's difference between this copy and `live` (pe-diverge's `Line::diff`): the objects, records and
    /// tables in which they differ (`World::changed_since`), by the hash tree.
    pub fn diff_from(&self, live: &World) -> pe_world::tree::StateDiff {
        self.r.world().world().changed_since(live)
    }

    /// S7 row 4b, piece 4, the staged switch: the import that makes the live replica's state at `cut` (`A`) this
    /// copy's, `S_A`, through an import at `A` (its root check, epoch and ring reset, then the re-simulation to the
    /// present). The copy must be at `A` between frames, with its root there, which is the import's target root.
    ///
    /// With `live` (the live replica's own state at `A`), the import carries only the objects that
    /// differ: each one this copy has, with its proof, and each one it lacks as `absent`. Without it (a member with no
    /// state of its own at `A`: a joiner, or one that answered `Damaged` there), it carries every object, which is
    /// the import from empty. Either way it carries every table and the config record (small, and a table is one leaf
    /// whatever row of it differs), and the whole physics image.
    pub fn cut_import(&self, cut: &Cut, live: Option<&World>) -> Result<CutImport, InstallError> {
        let a = cut.at.frame;
        let root = match self.root {
            Some((f, h)) if f == a && self.frame() == a && self.open.is_none() => h,
            _ => return Err(InstallError::NotAtCut { frame: self.frame(), cut: a }),
        };
        let w = self.r.world().world();
        let objects: Vec<ObjectId> = match live {
            Some(l) => w.changed_since(l).objects,
            None => w.store().objects().collect::<Vec<_>>(),
        };
        let (mine, gone): (Vec<ObjectId>, Vec<ObjectId>) = objects.into_iter().partition(|&x| w.store().exists(x));
        let mut keys: Vec<LeafKey> = mine.into_iter().map(LeafKey::Object).collect();
        keys.extend((0..pe_world::tree::table::COUNT as u8).map(LeafKey::Table));
        keys.push(LeafKey::Config);
        let saved = self.r.world().save();
        let tree = self.r.world().tree(&saved);
        let records = tree.export(&keys);
        let blobs = tree.export_blobs(&keys);
        let transfer = self.r.physics().save_transfer()?;
        let physics = Some(PhysicsImage {
            domain: self.r.domain(),
            frame: a,
            global: Hash(self.r.physics().physics_hash()?),
            bytes: Bytes::from(transfer.to_bytes()),
        });
        let absent = gone.into_iter().map(LeafKey::Object).collect();
        Ok(CutImport { cut: cut.clone(), target_root: root, records, absent, physics, blobs })
    }
}
