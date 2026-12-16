//! `KvSeamReplica`: the key-value stand-in ([`crate::kv::KvReplica`]) behind S2 v1's [`pe_seams::Replica`], so
//! pe-agree's tests and the probes run without physics (DESIGN.md 3.3; @world-chunks).
//!
//! - **Entries:** an entry's payload is a list of [`Op`]s in the mock's codec ([`payload`]). A payload that does not
//!   decode is refused as `Malformed`; nothing panics. Authors are the session's member keys, sorted.
//! - **Frames:** `frame()` is the next frame to step. The state at the start of frame `f` is kept for every `f` from
//!   the floor up, so `advance` re-simulates from the source's earliest changed frame, never below the floor.
//! - **Cuts:** a cut at frame `f` covers the entries stamped below `f`. `root_at_cut` replays from the floor with
//!   exactly the cut's entries and leaves the live state alone. `finalize` is the only call that moves the floor and
//!   `Cv`. `replay_to` is rung 1: from `Cv`, to the cut with its entries, then on to the present.
//! - **Frame signatures** (M2 F6 H): with a signature interval set ([`KvSeamReplica::with_sig_interval`]), the
//!   replica signs its state at each signature frame below the source's horizon h (settled there) that it has
//!   stepped: [`Replica::sig_points_due`] gives the frame, the set digest of the entries it applied below it and its
//!   root. [`KvSeamReplica::root_at`] answers the root of a kept signature frame (piece E's proposed method,
//!   @vdw-physics).
//! - **Not in this stand-in yet:** the state tree, physics images and imports (rung 2). `tree` and `physics_image`
//!   hold nothing, and `import_at_cut` answers `NotKept`. They come when pe-diverge's tests need them (DESIGN.md 12).
//! - **Faults:** test_util's [`pe_seams::test_util::Corrupt`] changes a field outside any entry.

use std::collections::BTreeMap;
use std::sync::Arc;

use pe_seams::{
    Advance, ChainId, Cut, CutImport, DomainId, EntryRef, EntrySource, FinalCut, Finalized, Frame, FrameView, GroupSel,
    Hash, HostTime, ImportError, MemberKey, ObjectId, Outcome, PhysicsImage, Pos, Reason, Replica, RigTransform,
    RootError, SigPoint, SignedEntry, Tree, ViewCounters, is_sig_frame, set_digest,
};

use pe_replica::{Phase, apply_order};

use crate::kv::{self, KvEntry, KvReplica, Op, Template};

/// A two-phase world like pe-replica's `MockWorld`: a frame's `Class::Input` entries apply before the rest. It reads
/// only the entry, never state (coordinator).
#[must_use]
pub fn inputs_first(e: &SignedEntry) -> Phase {
    if e.entry.class == pe_seams::Class::Input { Phase::First } else { Phase::Second }
}

/// An entry payload carrying `ops`, in the mock's codec.
pub fn payload(ops: &[Op]) -> bytes::Bytes {
    bytes::Bytes::from(crate::mock::encode(0, 0, ops))
}

fn decode(bytes: &[u8]) -> Option<Vec<Op>> {
    crate::mock::decode(bytes).map(|(_, _, ops)| ops)
}

fn reason(r: kv::Reason, op: &Op) -> Reason {
    let obj = ObjectId::from_u128;
    match (r, op) {
        (kv::Reason::NoPermission | kv::Reason::NotMember, _) => Reason::NoPermission,
        (kv::Reason::NoSuchObject, Op::Delete { obj: o } | Op::Set { obj: o, .. } | Op::Add { obj: o, .. }) => {
            Reason::Unknown(obj(*o))
        }
        (kv::Reason::AlreadyExists, Op::Create { obj: o }) => Reason::Exists(obj(*o)),
        _ => Reason::Invalid { field: None },
    }
}

pub struct KvSeamReplica {
    domain: DomainId,
    members: Vec<MemberKey>,
    /// The live state; its `frame()` is the next frame to step.
    live: KvReplica,
    /// The state at the start of each frame, from the floor up to the live frame.
    starts: BTreeMap<u64, KvReplica>,
    floor: u64,
    /// The last agreed cut's frame and its state.
    cv: (u64, KvReplica),
    outcomes: BTreeMap<EntryRef, (Frame, Outcome)>,
    /// Re-simulate from here at the next `advance` (set by `finalize`).
    dirty_from: Option<u64>,
    view: Arc<FrameView>,
    /// S2 v1.1's budget, kept and unused (see `set_budget`).
    budget: std::time::Duration,
    /// The in-frame apply order (coordinator): every frame's entries go through pe-replica's
    /// `apply_order` with this phase. Every entry is `First` by default, which keeps the agreed order.
    phase: fn(&SignedEntry) -> Phase,
    /// The signature interval (M2 F6 H): 0 signs nothing.
    sig_interval: u64,
    /// The newest frame signed, if any.
    signed: Option<u64>,
    /// The set digest's heads (chain, last applied seq and id) of the entries below `heads_to`, for signing.
    heads: BTreeMap<ChainId, (u64, EntryRef)>,
    heads_to: u64,
}

impl KvSeamReplica {
    /// A world at frame 0: `members` (sorted here) under `template`, with `objects`. Member `i` of the sorted keys
    /// is the core's member `i + 1`.
    pub fn new(mut members: Vec<MemberKey>, template: &Template, objects: &[u128]) -> Self {
        members.sort();
        let ids: Vec<u32> = (1..=members.len() as u32).collect();
        let genesis = KvReplica::new(&ids, template, objects);
        Self {
            domain: DomainId(0),
            members,
            starts: [(0, genesis.clone())].into(),
            cv: (0, genesis.clone()),
            live: genesis,
            floor: 0,
            outcomes: BTreeMap::new(),
            dirty_from: None,
            view: Arc::new(Self::empty_view(0)),
            budget: std::time::Duration::MAX,
            phase: |_| Phase::First,
            sig_interval: 0,
            signed: None,
            heads: BTreeMap::new(),
            heads_to: 0,
        }
    }

    /// The same replica, signing its state every `interval` frames (M2 F6 H; `pe_seams::is_sig_frame`).
    #[must_use]
    pub fn with_sig_interval(mut self, interval: u64) -> Self {
        self.sig_interval = interval;
        self
    }

    /// Sign every `interval` frames from here on (0: never).
    pub fn set_sig_interval(&mut self, interval: u64) {
        self.sig_interval = interval;
    }

    /// The root of my kept history at signature frame `frame`: the state at its start, which stepped every frame
    /// below it with the entries I applied (piece E's proposed `Replica::root_at`, @vdw-physics; the
    /// trait gains it in E's first commit). `NotYetSimulated` above my present; `NotKept` when the frame isn't a
    /// signature frame or its state is no longer held.
    pub fn root_at(&mut self, frame: Frame, _source: &mut dyn EntrySource) -> Result<Hash, RootError> {
        if !is_sig_frame(frame, self.sig_interval) {
            return Err(RootError::NotKept);
        }
        if frame.0 > self.live.frame() {
            return Err(RootError::NotYetSimulated);
        }
        self.starts.get(&frame.0).map(|s| Hash(s.root_hash())).ok_or(RootError::NotKept)
    }

    /// The same replica with a two-phase world, or any other phase function (the order tests use it).
    #[must_use]
    pub fn with_phase(mut self, phase: fn(&SignedEntry) -> Phase) -> Self {
        self.phase = phase;
        self
    }

    /// This replica's phase function: the order its own frames apply in, and so the order P2's replay must use.
    pub fn phase(&self) -> fn(&SignedEntry) -> Phase {
        self.phase
    }

    fn empty_view(frame: u64) -> FrameView {
        FrameView {
            frame: Frame(frame),
            domain: DomainId(0),
            sim_time: HostTime(0),
            final_frame: None,
            health: pe_seams::Health::Agreed,
            local_rig: RigTransform { pos: Pos::ORIGIN, rotation: [0.0, 0.0, 0.0, 1.0], scale: 1.0 },
            objects: Vec::new(),
            effects: Vec::new(),
            retracted: Vec::new(),
            counters: ViewCounters::default(),
            changes: Vec::new(),
            activations: Vec::new(),
            activations_retracted: Vec::new(),
            hits: Vec::new(),
            hits_from: None,
            unlisted_corrections: None,
            heads: Vec::new(),
        }
    }

    /// The core's member id for a key, if it is a member.
    fn member(&self, key: &MemberKey) -> u32 {
        self.members.binary_search(key).map_or(u32::MAX, |i| i as u32 + 1)
    }

    /// The live state, for tests.
    pub fn state(&self) -> &KvReplica {
        &self.live
    }

    /// Steps `state` one frame with `entries`, in apply order (the one path every replay and advance takes),
    /// recording outcomes if asked.
    fn step(
        &self,
        state: &mut KvReplica,
        entries: &[SignedEntry],
        outcomes: Option<&mut BTreeMap<EntryRef, (Frame, Outcome)>>,
    ) {
        let frame = Frame(state.frame());
        let mut batch = Vec::new();
        let mut results: Vec<(EntryRef, Option<Op>)> = Vec::new();
        for e in apply_order(entries, self.phase) {
            let author = self.member(&e.entry.author);
            match decode(&e.entry.payload) {
                Some(ops) => {
                    for op in ops {
                        results.push((e.id(), Some(op.clone())));
                        batch.push(KvEntry { author, op });
                    }
                }
                None => results.push((e.id(), None)),
            }
        }
        let applied = state.step(&batch);
        if let Some(out) = outcomes {
            let mut it = applied.into_iter();
            for (id, op) in results {
                let o = match op {
                    None => Outcome::Refused { op: None, reason: Reason::Malformed },
                    Some(op) => match it.next() {
                        Some(kv::Outcome::Refused(r)) => Outcome::Refused { op: Some(0), reason: reason(r, &op) },
                        _ => Outcome::Applied {
                            created: Vec::new(),
                            overwrote: Vec::new(),
                            notes: Vec::new(),
                            inverse: None,
                        },
                    },
                };
                out.insert(id, (frame, o));
            }
        }
    }

    /// The state at `to` from `base` (the state at the start of `from`), with exactly the cut's entries.
    ///
    /// It does not check that every head appears in `entries_at`: a cut may cover a void entry (back-stamped, or
    /// stamped below the previous cut's frame), which the source rightly leaves out, so a replica cannot tell
    /// "missing" from "void" there. The d1 rule is the agreement's, through `wants_roots` and `final_cut`.
    ///
    /// A frame no longer kept is never stepped empty (S3 v1.2). Below the floor only a replay from `Cv` meets one:
    /// `NotKept`, and rung 2 is next. At or above it the root cannot be taken: `Damaged`, and rung 2 is due at once.
    /// Every cut path (a root, `finalize`'s check and rung 1's replay to the cut) steps S3's answer for the cut,
    /// `entries_for_cut` (S3 v1.4): exactly what the final log would hold at each frame were the cut final, from the
    /// cut's own ancestry. Never `entries_at` filtered by the cut's heads: a pipelining S3 may hold entries there that
    /// the cut voids (the pipelined-void defect).
    fn replay_cut(&self, mut base: KvReplica, cut: &Cut, source: &dyn EntrySource) -> Result<KvReplica, RootError> {
        while base.frame() < cut.at.frame.0 {
            let Some(mine) = source.entries_for_cut(cut, Frame(base.frame())) else {
                return Err(if base.frame() < self.floor { RootError::NotKept } else { RootError::Damaged });
            };
            self.step(&mut base, &mine, None);
        }
        Ok(base)
    }

    fn resimulate_from(&mut self, from: u64, source: &mut dyn EntrySource) -> u64 {
        let to = self.live.frame();
        let from = from.max(self.floor);
        let Some(start) = self.starts.get(&from).cloned() else { return 0 };
        self.starts.retain(|&f, _| f <= from);
        self.live = start;
        let mut outcomes = std::mem::take(&mut self.outcomes);
        while self.live.frame() < to {
            let f = self.live.frame();
            // S3 v1.2: a frame no longer kept is never stepped empty; the replica stops there.
            let Some(entries) = source.entries_at(Frame(f)).map(<[SignedEntry]>::to_vec) else { break };
            let mut live = self.live.clone();
            self.step(&mut live, &entries, Some(&mut outcomes));
            self.live = live;
            self.starts.insert(self.live.frame(), self.live.clone());
        }
        self.outcomes = outcomes;
        self.live.frame() - from
    }
}

impl Replica for KvSeamReplica {
    fn domain(&self) -> DomainId {
        self.domain
    }

    fn frame(&self) -> Frame {
        Frame(self.live.frame())
    }

    /// The stand-in steps in microseconds, so it keeps the budget but never needs it: every call catches up.
    fn set_budget(&mut self, simulated: std::time::Duration) {
        self.budget = simulated;
    }

    fn advance(&mut self, present: Frame, source: &mut dyn EntrySource) -> Advance {
        let mut adv = Advance::default();
        let changed = source.take_changed_from().map(|f| f.0);
        let from = match (changed, self.dirty_from.take()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        if let Some(c) = from
            && c < self.live.frame()
        {
            let back = c.max(self.floor);
            adv.rolled_back_to = Some(Frame(back));
            adv.changed_from = changed.map(Frame);
            adv.resimulated = self.resimulate_from(back, source);
        }
        let mut outcomes = std::mem::take(&mut self.outcomes);
        let mut stopped = false;
        while self.live.frame() < present.0 {
            let f = self.live.frame();
            // S3 v1.2: never stepped empty. The stand-in steps only from its floor up here, and replays rung 1 within
            // one call, so no trim lands in a running replay: a stop is the at-or-above-the-floor case.
            let Some(entries) = source.entries_at(Frame(f)).map(<[SignedEntry]>::to_vec) else {
                stopped = true;
                break;
            };
            let mut live = self.live.clone();
            self.step(&mut live, &entries, Some(&mut outcomes));
            self.live = live;
            self.starts.insert(self.live.frame(), self.live.clone());
            adv.stepped += 1;
        }
        self.outcomes = outcomes;
        adv.caught_up = !stopped;
        if adv.stepped > 0 || adv.resimulated > 0 {
            self.view = Arc::new(Self::empty_view(self.live.frame()));
        }
        adv
    }

    fn outcome(&self, entry: &EntryRef) -> Option<(Frame, Outcome)> {
        self.outcomes.get(entry).cloned()
    }

    fn root_at(&mut self, frame: Frame, source: &mut dyn EntrySource) -> Result<Hash, RootError> {
        KvSeamReplica::root_at(self, frame, source)
    }

    fn root_at_cut(&mut self, cut: &Cut, source: &mut dyn EntrySource) -> Result<Hash, RootError> {
        let f = cut.at.frame.0;
        if f < self.floor {
            return Err(RootError::NotKept);
        }
        if f > self.live.frame() {
            return Err(RootError::NotYetSimulated);
        }
        let base = self.starts.get(&self.floor).cloned().ok_or(RootError::NotKept)?;
        let state = self.replay_cut(base, cut, source)?;
        Ok(Hash(state.root_hash()))
    }

    fn finalize(&mut self, cut: &FinalCut, source: &mut dyn EntrySource) -> Finalized {
        let mine = match self.root_at_cut(&cut.cut, source) {
            Ok(h) => h,
            // S3 v1.2: a frame from my floor up is no longer kept, and waiting will not change that: rung 2 at once.
            Err(RootError::Damaged) => return Finalized::Damaged,
            Err(_) => return Finalized::NotReady,
        };
        let f = cut.cut.at.frame.0;
        let Some(base) = self.starts.get(&self.floor).cloned() else { return Finalized::NotReady };
        let Ok(exact) = self.replay_cut(base, &cut.cut, source) else { return Finalized::NotReady };
        // The cut's exact state becomes the floor; frames above it are re-simulated from it at the next advance.
        self.floor = f;
        self.starts.retain(|&k, _| k >= f);
        self.starts.insert(f, exact.clone());
        if f < self.live.frame() {
            self.dirty_from = Some(self.dirty_from.map_or(f, |d| d.min(f)));
        } else {
            self.live = exact.clone();
        }
        let verdict = if mine == cut.root {
            self.cv = (f, exact);
            Finalized::Agreed
        } else {
            Finalized::Diverged { mine }
        };
        // S3 v1.2: what this replica still needs, `Cv` for rung 1 and the floor for re-simulation.
        source.keep_final_from(Frame(self.cv.0), Frame(self.floor));
        verdict
    }

    fn replay_to(&mut self, cut: &Cut, source: &mut dyn EntrySource) -> Result<Hash, RootError> {
        let (cv_frame, cv) = self.cv.clone();
        // S3 v1.2: below `kept_from` the entries from `Cv` on are gone; refused before anything is restored.
        if cut.at.frame.0 < cv_frame || Frame(cv_frame) < source.kept_from() {
            return Err(RootError::NotKept);
        }
        let at = self.replay_cut(cv, cut, source)?;
        let root = Hash(at.root_hash());
        // On to the present with the source's entries: the new live state, whatever the root.
        let present = self.live.frame();
        self.starts.insert(cut.at.frame.0, at.clone());
        self.live = at;
        let mut outcomes = std::mem::take(&mut self.outcomes);
        while self.live.frame() < present {
            // S3 v1.2: a frame no longer kept, past the cut, stops the replay; the root is taken already.
            let Some(entries) = source.entries_at(Frame(self.live.frame())).map(<[SignedEntry]>::to_vec) else {
                break;
            };
            let mut live = self.live.clone();
            self.step(&mut live, &entries, Some(&mut outcomes));
            self.live = live;
            self.starts.insert(self.live.frame(), self.live.clone());
        }
        self.outcomes = outcomes;
        Ok(root)
    }

    /// (M2 F6 H.) Each signature frame above the last signed one, below the source's horizon (settled there, so no
    /// rollback can change it) and stepped here, oldest first, at most `max`: its frame, the set digest of the
    /// entries served below it (what this replica applied) and its root.
    fn sig_points_due(&mut self, horizon: Option<Frame>, max: usize, source: &dyn EntrySource) -> Vec<SigPoint> {
        let (Some(h), true) = (horizon, self.sig_interval > 0) else { return Vec::new() };
        let mut out = Vec::new();
        let top = h.0.min(self.live.frame());
        let mut f = self.signed.map_or(0, |s| s + self.sig_interval);
        while f <= top && out.len() < max {
            let Some(state) = self.starts.get(&f) else { break };
            let root = Hash(state.root_hash());
            while self.heads_to < f {
                let Some(es) = source.entries_at(Frame(self.heads_to)) else { return out };
                for e in es {
                    let c = e.entry.chain;
                    if self.heads.get(&c).is_none_or(|&(s, _)| s < e.entry.seq) {
                        self.heads.insert(c, (e.entry.seq, e.id()));
                    }
                }
                self.heads_to += 1;
            }
            let digest = set_digest(self.heads.iter().map(|(c, &(s, id))| (*c, s, id)));
            out.push(SigPoint { frame: Frame(f), digest, root });
            self.signed = Some(f);
            f += self.sig_interval;
        }
        out
    }

    fn tree(&self, _root: &Hash) -> Option<Box<dyn Tree + '_>> {
        None
    }

    fn physics_image(&self, _root: &Hash) -> Option<PhysicsImage> {
        None
    }

    fn import_at_cut(
        &mut self,
        _group: &GroupSel,
        _import: CutImport,
        _source: &mut dyn EntrySource,
    ) -> Result<Hash, ImportError> {
        Err(ImportError::NotKept)
    }

    fn view(&self) -> Arc<FrameView> {
        self.view.clone()
    }
}

impl pe_seams::test_util::Corrupt for KvSeamReplica {
    fn corrupt(&mut self, object: ObjectId, field: u32) -> bool {
        let Ok(field) = u16::try_from(field) else { return false };
        let v = self.live.field(object.to_u128(), field).unwrap_or(0);
        self.live.corrupt(object.to_u128(), field, v.wrapping_add(1));
        true
    }
}
