//! (Regions, step 4; replica.md 6.7) A part of the others' world put together beside the live one, for somebody whose machine can't
//! keep up and who goes on where the others are ([`Replica::start_beside`]). It is a replica of its own that starts as any newcomer's
//! does ([`super::starting`]) and is fetched for as for anybody who walks ([`super::walking`]). Then it takes the live one's place, with
//! all that it has worked out, so nothing is stepped a second time.
//!
//! - **The old world goes on for the eye** until then, with what time the new one leaves it. If the fetching fails, nothing has begun.
//! - **Of the old one the stated frames stay** until it has been asked for what nobody else has ([`Places::left_behind`]). What went on
//!   there counts up to the last frame of theirs that the world has named, and not a step further.
//! - **Or it is only looked at** ([`Replica::start_to_look`]): whoever comes back is among the others at once, while this machine works out
//!   what both sides did. That world doesn't take the live one's place, and goes when the live one has all of it.
//! - **The machine's own things change hands:** the scripts' runner, the probes, and what was counted since the start.

use pe_core::coords::{CellKey, MIN_LEVEL};
use pe_seams::agree::{Cut, VoidReason};
use pe_seams::presence::walking::{Came, Left, NotTaken};
use pe_seams::{ChainRead, LeftBehind, LineId, PathAt, Sealed, Started};
use pe_world::World;
use pe_world::here::{CellState, Known};

use super::cells::Arrival;
use super::*;

/// [`empty`], for a replica that knows its world can be cloned.
pub(super) type Empty<W> = fn(&ReplicaImpl<W>) -> Option<Box<ReplicaImpl<W>>>;

/// A replica set up as `of` is, for a world that starts in it. `None` if the scripts' runner can't be had twice.
pub(super) fn empty<W: WorldModel + Clone + 'static>(of: &ReplicaImpl<W>) -> Option<Box<ReplicaImpl<W>>> {
    let with = physics_config(of.config.physics, &of.world.settings(), of.rate).ok()?;
    let mut r = Box::new(ReplicaImpl::over(of.world.clone(), of.config.clone(), PhysicsWorld::new(with).ok()?));
    r.runner = of.copy_runner()?;
    (r.rerun_start, r.history_seed, r.aside, r.places) = (of.rerun_start, of.history_seed, of.aside, of.places);
    (r.rerun_install, r.swap_within, r.swap_at_floor) = (of.rerun_install, of.swap_within, of.swap_at_floor);
    (r.rerun_thread, r.hold_thread, r.make_state) = (of.rerun_thread, of.hold_thread, of.make_state);
    r.sig_roots.like(&of.sig_roots);
    (r.note_budget, r.set_fold_time, r.fold_budget) = (of.note_budget, of.set_fold_time, of.fold_budget);
    (r.root_allow, r.budget) = (of.root_allow, of.budget);
    // What was answered of the live world's states isn't said of this one's.
    (r.epoch, r.lineage) = (of.epoch + 1, of.lineage + 1);
    Some(r)
}

/// A world that is only looked at.
pub(super) struct Look {
    /// Its first frame.
    from: Frame,
    /// Whether the player is in it.
    pub(super) on: bool,
}

/// The entries for the world beside: what changed was asked for already, and what is let go of the live one still reads.
struct Too<'a> {
    source: &'a mut dyn EntrySource,
    changed: Option<Frame>,
    members: Option<Frame>,
    /// For a world that is only looked at, its first frame: what is stamped before that isn't told of. Much of it is what this side did
    /// apart, which the others' world doesn't have, and rightly.
    only_from: Frame,
}

impl Too<'_> {
    fn counts(&self, stamp: Frame) -> bool {
        stamp >= self.only_from
    }
}

impl EntrySource for Too<'_> {
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        self.source.entries_at(frame)
    }
    fn entries_of_set(&self, cut: &Cut, frame: Frame) -> Option<Vec<SignedEntry>> {
        self.source.entries_of_set(cut, frame)
    }
    fn kept_from(&self) -> Frame {
        self.source.kept_from()
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        self.changed.take()
    }
    fn take_members_from(&mut self) -> Option<Frame> {
        self.members.take()
    }
    fn member_changes(&self) -> Option<BTreeSet<(ChainId, u64)>> {
        self.source.member_changes()
    }
    fn horizon(&self) -> Option<Frame> {
        self.source.horizon()
    }
    fn horizon_holder(&self) -> Option<(MemberKey, Frame)> {
        self.source.horizon_holder()
    }
    fn on_loop_lag(&self) -> Option<u64> {
        self.source.on_loop_lag()
    }
    fn void_reason(&self, entry: &EntryRef) -> Option<VoidReason> {
        self.source.void_reason(entry)
    }
    fn voided_on(&self, chain: &ChainId, after: u64, through: u64) -> u64 {
        self.source.voided_on(chain, after, through)
    }
    fn held_on(&self, chain: &ChainId, after: u64, through: u64) -> u64 {
        self.source.held_on(chain, after, through)
    }
    fn path_id(&self, chain: &ChainId, author: &MemberKey, seq: u64) -> PathAt {
        self.source.path_id(chain, author, seq)
    }
    fn entries_spilled(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
        self.source.entries_spilled(frame)
    }
    fn keeps(&self, frame: Frame) -> bool {
        self.source.keeps(frame)
    }
    fn entries_held(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
        self.source.entries_held(frame)
    }
    fn entries_past(&self, heads: &[ChainHead], below: Frame) -> Option<Vec<(ChainId, u64, Frame)>> {
        let mut past = self.source.entries_past(heads, below)?;
        past.retain(|(.., stamp)| self.counts(*stamp));
        Some(past)
    }
    fn entries_past_from(&self, reads: &[ChainRead], below: Frame) -> Option<Vec<(MemberKey, ChainId, u64, Frame)>> {
        let mut past = self.source.entries_past_from(reads, below)?;
        past.retain(|(.., stamp)| self.counts(*stamp));
        Some(past)
    }
    fn arrived_at(&self, entry: &EntryRef) -> Option<pe_seams::HostTime> {
        self.source.arrived_at(entry)
    }
    fn held_from(&self) -> Option<Frame> {
        self.source.held_from()
    }
}

/// How many frames of the world beside may be stepped in one advance, though the live one may take fewer: it begins some seconds back,
/// with next to nothing in it.
const AT_ONCE: u64 = 8;

impl<W: WorldModel> ReplicaImpl<W> {
    /// [`Replica::start_beside`], and [`Replica::start_to_look`] with `look`.
    pub(super) fn begin_beside(
        &mut self,
        came: &Came<'_>,
        of: (LineId, Hash),
        source: &mut dyn EntrySource,
        look: bool,
    ) -> Result<Started, NotTaken> {
        self.give_up_beside();
        let empty = self.aside.as_ref().ok_or(NotTaken::Whole)?.empty;
        let mut r = empty(self).ok_or(NotTaken::Wrong("scripts that can't run twice"))?;
        let only_from = if look { came.at } else { Frame(0) };
        let started = r.start_common(came, of, &Too { source, changed: None, members: None, only_from })?;
        self.beside = Some(r);
        self.look = look.then_some(Look { from: came.at, on: false });
        Ok(started)
    }

    pub(super) fn give_up_beside(&mut self) {
        self.look = None;
        if let Some(b) = self.beside.take() {
            self.free_replica(b);
        }
    }

    /// Its states go on a thread where there is one: they are the most of it.
    #[allow(clippy::boxed_local)]
    fn free_replica(&self, mut b: Box<ReplicaImpl<W>>) {
        let mut kept = std::mem::take(&mut b.derived);
        kept.extend(std::mem::take(&mut b.given).into_iter().map(|(f, (key, _))| (f, key)));
        let (ring, states) = (std::mem::take(&mut b.ring), std::mem::take(&mut b.rerun_states));
        self.free_beside(Some(Old::Line(ring, b.first.take(), kept, states)));
    }

    /// Steps the world beside up to `present`, before the live one. What is left of `budget`, at least a little.
    pub(super) fn step_beside(
        &mut self,
        present: Frame,
        source: &mut dyn EntrySource,
        (changed, members): (Option<Frame>, Option<Frame>),
        budget: u64,
    ) -> u64 {
        let Some(b) = self.beside.as_deref_mut() else { return budget };
        b.budget = budget.max(AT_ONCE);
        let only_from = self.look.as_ref().map_or(Frame(0), |l| l.from);
        let since = |f: Option<Frame>| f.map(|f| f.max(only_from));
        let (changed, members) = (since(changed), since(members));
        let did = b.advance(present, &mut Too { source, changed, members, only_from });
        if changed.is_some() || members.is_some() || present.0.is_multiple_of(60) {
            println!("TRACE beside at {present:?}, changed {changed:?} {members:?}, {did:?}: {}", b.trace_lacks());
        }
        budget.saturating_sub(did.stepped + did.resimulated).max(1)
    }

    /// [`Replica::go_over_beside`].
    pub(super) fn become_beside(&mut self) -> bool {
        // One to look at lacks what this side did.
        if self.look.is_some() {
            return false;
        }
        let Some(mut old) = self.beside.take() else { return false };
        if let Some(b) = self.behind.take() {
            self.free_replica(b);
        }
        self.cancel_rerun();
        std::mem::swap(self, &mut *old);
        // This machine's, not the world's.
        macro_rules! keep {
            ($($f:ident),*) => { $( std::mem::swap(&mut self.$f, &mut old.$f); )* };
        }
        keep!(runner, costs, resims, play, reaper, rerun_wrap, counters, reruns, root_stats, budget);
        keep!(sig_counts, script_counts, cell_counts, interactions, absent, not_run, own_feet);
        self.faults += old.faults;
        self.play.imported();
        self.behind = Some(old);
        true
    }
}

impl<W: WorldModel<Saved = World> + Clone + 'static> ReplicaImpl<W> {
    /// [`pe_seams::Places::left_behind`].
    pub(super) fn had_behind(
        &mut self,
        last: Frame,
        now: Frame,
        of: &dyn Fn(&CellKey, bool, Frame) -> Left,
    ) -> Option<LeftBehind> {
        let b = self.behind.take()?;
        let left = b.had(last, now, of);
        self.free_replica(b);
        left
    }

    fn had(&self, last: Frame, now: Frame, of: &dyn Fn(&CellKey, bool, Frame) -> Left) -> Option<LeftBehind> {
        let (world, _) = self.state_of(last)?;
        // A machine that had all of the world had no map, and lets all the same go but what was its player's.
        let mut world = world.clone();
        if world.here().is_all() {
            world.set_here(super::wakes::map_of_whole(&world, last));
        }
        let world = &world;
        let mut sorts =
            Sorts { world, of, last, runs: BTreeMap::new(), stands: BTreeMap::new(), kept: BTreeMap::new() };
        world.known_cells(true).into_iter().for_each(|(c, known)| sorts.look(c, known));
        let place = |cells: Vec<(CellKey, Known)>, at: Frame| -> Option<Option<Sealed>> {
            let named: Vec<_> = cells.iter().map(|&(c, k)| (c, k.within)).collect();
            let named = world.things_in(&named).into_iter().chain(world.gone_in(&named));
            // Cells with nothing in them are known to be empty, and that counts as well.
            let a = self.things_then(last, named)?;
            Some((!cells.is_empty()).then(|| Box::new(Arrival { cells, at, ..a }) as Sealed))
        };
        let stands = |(c, k): (CellKey, Known)| (c, Known { state: CellState::Whole { since: now }, ..k });
        let still = sorts.stands.into_iter().map(stands).collect();
        let (runs, stands) = (place(sorts.runs.into_iter().collect(), last)?, place(still, now)?);
        Some(LeftBehind { runs, stands, kept: place(sorts.kept.into_iter().collect(), last)? })
    }
}

/// Goes through what is known of a world, from the large cubes down where not all in one is the same.
struct Sorts<'a> {
    world: &'a World,
    of: &'a dyn Fn(&CellKey, bool, Frame) -> Left,
    last: Frame,
    runs: BTreeMap<CellKey, Known>,
    stands: BTreeMap<CellKey, Known>,
    /// Each right as of the frame it is named with.
    kept: BTreeMap<CellKey, Known>,
}

impl Sorts<'_> {
    fn look(&mut self, c: CellKey, known: Known) {
        // One that is partly a guess was never right.
        let since = match known.state {
            CellState::Whole { since } | CellState::Started { since } => since,
            CellState::Coming => return,
        };
        let guess = self.world.open().cells.contains_key(&c);
        let left = (self.of)(&c, known.within, since);
        let as_of = match left {
            Left::Runs => Some(self.last),
            Left::Stands => Some(since),
            Left::Begun(at) => Some(at),
            _ => None,
        };
        // One that began without its real state is none itself.
        if let Some(since) = as_of.filter(|_| !guess && !self.world.used_in(&c, known.within)) {
            self.kept.insert(c, Known { state: CellState::Whole { since }, ..known });
        }
        match left {
            Left::Runs if !guess => drop(self.runs.insert(c, known)),
            Left::Stands if !guess => drop(self.stands.insert(c, known)),
            Left::Parts => {
                self.look(c, Known { within: false, ..known });
                if c.level > MIN_LEVEL {
                    for n in 0..8i128 {
                        let part = CellKey {
                            level: c.level - 1,
                            c: [2 * c.c[0] + (n & 1), 2 * c.c[1] + (n >> 1 & 1), 2 * c.c[2] + (n >> 2)],
                        };
                        // What is said of it by itself goes before what is said of all around it.
                        if self.world.here().known(&part) == Some(known) {
                            self.look(part, known);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}
