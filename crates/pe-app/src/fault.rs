//! A deliberate test fault on this machine only, for the M1 demo's step 7 (docs/refound-plan.md, M1;
//! @item:primordial-engine/pe-app-inject-fault-at-a-runtime-flag-that-alter; @coordinator-opus). Two flags arm it, and they exclude each other:
//! - `--arm-fault`: the console's typed `fault` fires it at the next frame the simulation steps, `F`. Without the flag
//!   the command is refused. The runbook uses this one, so the user fires it when the demo reaches step 7.
//! - `--inject-fault-at <F>`: it fires at session frame `F`, fixed at start.
//!
//! What it does once `F` is set:
//! - **What changes:** at the end of frame `F`, one ball's radius doubles in this machine's world (its `Collider` row):
//!   the highest dynamic sphere then, the lowest id among equals. The view draws it larger, and its leaf in the hash
//!   tree differs from every other machine's. Its physics body stays as it was, so it moves as before.
//! - **Every time frame `F` is stepped:** live, in a re-simulation, in rung 1's replay and in a root's re-step, as on
//!   a machine that computes `F` wrongly. At n = 2 every divergence is a root split (divergence.md 5), whose first
//!   step is rung 1 on every member: a fault that happened once would end there, and rung 2 would never run.
//! - **The self-test fails by injection:** from the fault's first firing, this machine reports its physics self-test
//!   `Failed` ([`crate::diverge`]), and the console and the bundles it writes say that the failure is injected. At
//!   n = 2 with both self-tests passing, which member repairs is an arbitrary pick (divergence.md 5, step 3). With
//!   it, the other member is the reference, and this machine's rung 2 walks the tree to the ball and imports the
//!   other's record of it.
//! - **Nothing is sent:** the log and the other machines are unchanged. The console says so when the flag is armed
//!   and when the fault fires.
//!
//! It is a runtime flag and never a cargo feature, so the shipped build meets the feature policy
//! (scripts/feature_policy.txt). Every replica pe-app makes is over [`FaultWorld`]. Without an armed fault it passes
//! each call to pe-replica's `PeWorld` and changes nothing.

use std::any::Any;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use pe_replica::world::{
    BaseRowsRec, BodyKind, BodyRow, BodyStateRow, ClaimRow, CutLeaves, CutRowsRec, Effects, EntryReads, HandRow,
    LogicFx, PhysicalMark, PhysicsPart, PhysicsSettings, Place, PlayerRow, SavedBodies, TableRowRec, Unbuildable,
    ViewChanged, ViewMark,
};
use pe_replica::{PeWorld, Phase, ScriptRunner, WorldModel};
use pe_seams::{
    Activation, CutImport, DomainId, Frame, Hash, ImportError, MemberKey, ObjectId, Offset, Outcome, Pos, SignedEntry,
    Stage, Tree, ViewObject,
};
use pe_world::components::{Collider, shape_kind};
use pe_world::{RowsOf, World};

/// This process's armed fault: main.rs arms it from `--arm-fault` or `--inject-fault-at`, before any replica is made.
/// It belongs to the first session only (app.md 4.1, D5): the first session change disarms it ([`disarm`]), so no
/// later session's replica or simulation takes it again.
static ARMED: std::sync::Mutex<Option<Arc<Fault>>> = std::sync::Mutex::new(None);
/// The fault was disarmed: the console's `fault` says it ended, rather than that none was armed.
static ENDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Arms this process's fault, and returns the console's line saying so. For main.rs only, once, before any replica or
/// simulation is made: every replica and simulation made afterwards takes it ([`armed`]). Tests never arm it; they
/// give a [`FaultWorld`] and a simulation their own [`Fault`].
pub fn arm(fault: Arc<Fault>) -> Result<String, String> {
    let line = fault.armed_line();
    let mut armed = ARMED.lock().unwrap_or_else(|e| e.into_inner());
    if armed.is_some() || ENDED.load(std::sync::atomic::Ordering::Acquire) {
        return Err("a fault is armed already".to_string());
    }
    *armed = Some(fault);
    Ok(line)
}

/// This process's armed fault, if a flag armed one and the first session hasn't ended.
pub fn armed() -> Option<Arc<Fault>> {
    ARMED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Ends the armed fault with the first session (app.md 4.1, D5): later replicas and simulations get none. `true` if
/// one was armed, for the console's line saying so.
pub fn disarm() -> bool {
    let was = ARMED.lock().unwrap_or_else(|e| e.into_inner()).take().is_some();
    if was {
        ENDED.store(true, std::sync::atomic::Ordering::Release);
    }
    was
}

/// The console's word for a test fault that ended with the first session.
pub const FAULT_ENDED: &str = "`fault` is refused: the test fault ended with session 1";

/// What the console answers to a typed `fault` ([`Fault::request`]): its line, and whether it went in.
pub fn on_command(fault: Option<&Fault>) -> Result<String, String> {
    if fault.is_none() && ENDED.load(std::sync::atomic::Ordering::Acquire) {
        return Err(FAULT_ENDED.into());
    }
    let fault = fault.ok_or_else(|| "`fault` is refused: this machine wasn't started with --arm-fault".to_string())?;
    fault.request()?;
    Ok("FAULT: injecting the test fault at the next frame this machine steps (--arm-fault)".into())
}

/// One armed fault: the world that injects it and the simulation, whose self-test it fails, share it.
#[derive(Debug)]
pub struct Fault {
    /// The frame at whose end the ball changes: set when armed (`--inject-fault-at`), or by the simulation thread on
    /// the console's typed `fault` (`--arm-fault`). Set once.
    at: OnceLock<Frame>,
    /// Armed for the typed command (`--arm-fault`).
    typed: bool,
    /// A typed `fault` waiting for the simulation thread to name its frame ([`Fault::take_request`]).
    requested: AtomicBool,
    /// The ball the first firing changed. Set once, so [`Fault::fired`] stays true.
    ball: OnceLock<ObjectId>,
    /// How many times frame `at` was stepped with the fault: live, re-simulated, replayed or re-stepped for a root.
    steps: AtomicU64,
    /// The console's line for the first firing, until the simulation takes it ([`Fault::take_announcement`]).
    announce: std::sync::Mutex<Option<String>>,
    /// Whether the console has said that frame `at` had no ball to change.
    no_ball: AtomicBool,
    /// A test's: it also fires at this frame, until [`Fault::pass`].
    passing: Option<Frame>,
    passed: AtomicBool,
}

impl Fault {
    /// A fault at session frame `at` (`--inject-fault-at`).
    pub fn new(at: Frame) -> Arc<Fault> {
        let fault = Fault::make(false);
        let _ = fault.at.set(at);
        Arc::new(fault)
    }

    /// The same, and one at `passing` that is over once [`Fault::pass`] is called, as on a machine that goes wrong for a moment. It has to last
    /// until no action that comes a little late has that frame stepped again, or that would put it right.
    #[cfg(test)]
    pub fn with_passing(at: Option<Frame>, passing: Frame) -> Arc<Fault> {
        let fault = Fault { passing: Some(passing), ..Fault::make(false) };
        at.into_iter().for_each(|at| _ = fault.at.set(at));
        Arc::new(fault)
    }

    /// The one that passes is over.
    #[cfg(test)]
    pub fn pass(&self) {
        self.passed.store(true, Ordering::Relaxed);
    }

    /// Whether it changes the ball at the end of `frame`.
    fn is_at(&self, frame: Frame) -> bool {
        self.at() == Some(frame) || self.passing == Some(frame) && !self.passed.load(Ordering::Relaxed)
    }

    /// A fault the console's typed `fault` fires at the next frame (`--arm-fault`).
    pub fn typed() -> Arc<Fault> {
        Arc::new(Fault::make(true))
    }

    fn make(typed: bool) -> Fault {
        Fault {
            at: OnceLock::new(),
            typed,
            requested: AtomicBool::new(false),
            ball: OnceLock::new(),
            steps: AtomicU64::new(0),
            announce: std::sync::Mutex::new(None),
            no_ball: AtomicBool::new(false),
            passing: None,
            passed: AtomicBool::new(false),
        }
    }

    /// The frame it fires at, once set.
    pub fn at(&self) -> Option<Frame> {
        self.at.get().copied()
    }

    /// The flag that armed it, with its frame once set, for every line that names the fault.
    pub fn source(&self) -> String {
        match (self.typed, self.at()) {
            (false, Some(at)) => format!("--inject-fault-at {}", at.0),
            (true, Some(at)) => format!("--arm-fault, typed for frame {}", at.0),
            (_, None) => "--arm-fault".into(),
        }
    }

    /// The console's line at start, when a flag arms it.
    pub fn armed_line(&self) -> String {
        let when = match (self.typed, self.at()) {
            (false, Some(at)) => format!("At frame {}", at.0),
            _ => "Once `fault` is typed in this window (and Enter), at the next frame".into(),
        };
        format!(
            "FAULT INJECTION ARMED ({}): a deliberate test fault, not a real one. {when} this machine doubles one ball's \
             radius in its own state only, and again whenever it steps that frame again. Nothing is sent: the log and \
             the other machines are unchanged. From then on this machine reports its physics self-test as failed, by \
             injection, so it repairs toward the other member.",
            self.source()
        )
    }

    /// The console's typed `fault` (`--arm-fault`): the simulation thread fires it at the next frame it steps. Refused
    /// for a fault `--inject-fault-at` set, and once its frame is set.
    pub fn request(&self) -> Result<(), String> {
        if let Some(at) = self.at() {
            return Err(format!("`fault` is refused: the fault is set for frame {} already ({})", at.0, self.source()));
        }
        if !self.typed {
            return Err("`fault` is refused: this machine wasn't started with --arm-fault".into());
        }
        if self.requested.swap(true, Ordering::AcqRel) {
            return Err("`fault` is refused: it's typed already, waiting for the next frame".into());
        }
        Ok(())
    }

    /// The simulation thread, once a tick: a typed `fault` waiting for its frame gets `next`, the next frame the
    /// replica steps, and the console says so. `None` without one.
    pub fn take_request(&self, next: Frame) -> Option<Frame> {
        if !self.requested.swap(false, Ordering::AcqRel) || self.at.set(next).is_err() {
            return None;
        }
        Some(next)
    }

    /// Whether the fault has fired. From then on this machine reports its self-test as failed.
    pub fn fired(&self) -> bool {
        self.ball.get().is_some()
    }

    /// The ball the first firing changed.
    pub fn ball(&self) -> Option<ObjectId> {
        self.ball.get().copied()
    }

    /// How many times frame `at` was stepped with the fault.
    pub fn steps(&self) -> u64 {
        self.steps.load(Ordering::Relaxed)
    }

    /// The console's line for the first firing, once: the simulation thread prints it with its other notices.
    pub fn take_announcement(&self) -> Option<String> {
        self.announce.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// Doubles the ball's radius in `w` (module doc). Called at the end of every step of frame `at`.
    fn inject(&self, w: &mut PeWorld) {
        let Some((ball, mut shape)) = target(w) else {
            if !self.no_ball.swap(true, Ordering::Relaxed) {
                *self.announce.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!(
                    "FAULT INJECTION ({}): that frame had no ball to change, so nothing changed",
                    self.source()
                ));
            }
            return;
        };
        shape.size[0] *= 2.0;
        if let Err(e) = w.world_mut().insert(ball, shape) {
            *self.announce.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(format!("FAULT INJECTION ({}): ball {ball:?} can't change: {e:?}", self.source()));
            return;
        }
        self.steps.fetch_add(1, Ordering::Relaxed);
        if self.ball.set(ball).is_ok() {
            *self.announce.lock().unwrap_or_else(|e| e.into_inner()) = Some(self.fired_line(ball, shape.size[0]));
        }
    }

    /// The console's line when the fault first fires.
    fn fired_line(&self, ball: ObjectId, radius: f32) -> String {
        format!(
            "FAULT INJECTED ({}): a deliberate test fault. At frame {} this machine doubled the radius of ball {:x} to \
             {radius} m in its own state only. Its next cut's root differs, and from now on this machine reports its \
             physics self-test as failed, by injection, not because its physics failed.",
            self.source(),
            self.at().map_or(0, |f| f.0),
            ball.to_u128()
        )
    }
}

/// The ball the fault changes, with its `Collider` row: the highest dynamic sphere that isn't a hand, by its body's world
/// position, and the lowest id among equals. It reads only the state, so every step of the frame picks the same one.
fn target(w: &PeWorld) -> Option<(ObjectId, Collider)> {
    let hands: BTreeSet<ObjectId> = w.hands().iter().map(|h| h.hand).collect();
    let mut best: Option<(f64, ObjectId, Collider)> = None;
    // `physical` is in id order, and only a strictly higher ball replaces the best, so the lowest id wins a tie.
    for id in w.physical() {
        if hands.contains(&id) {
            continue;
        }
        let Ok(Some(row)) = w.body(id) else { continue };
        let Some(shape) = w.world().store().get::<Collider>(id).copied() else { continue };
        if row.kind != BodyKind::Dynamic || shape.kind != shape_kind::SPHERE {
            continue;
        }
        let y = (row.pos - Pos::ORIGIN).0[1];
        if best.as_ref().is_none_or(|(top, _, _)| y > *top) {
            best = Some((y, id, shape));
        }
    }
    best.map(|(_, id, shape)| (id, shape))
}

/// pe-replica's `PeWorld` with this machine's injected fault, if one is armed. Every call but `end_frame` is
/// `PeWorld`'s own, and `end_frame` is too when no fault is armed or it is another frame. A trait method this impl
/// doesn't name runs the trait's default, not `PeWorld`'s, so each one `PeWorld` implements is forwarded here, but
/// for the script rows (`script_activations`, `module_sources`), left to their defaults, which keep the app's script
/// vote holds off (`tests/fault_world.rs` lists every method and fails on a new one).
#[derive(Clone)]
pub struct FaultWorld {
    inner: PeWorld,
    fault: Option<Arc<Fault>>,
    /// This process's deliberate slowdown (`--slow-frame`, [`crate::slowframe`]): each simulated frame waits it out.
    slow: Option<Arc<crate::slowframe::SlowFrame>>,
    /// A test seam, never set in the app ([`FaultWorld::with_stray_write`]).
    stray: Option<(Frame, ObjectId)>,
    /// The same ([`FaultWorld::with_guess_of`]).
    guess: Option<(Frame, MemberKey)>,
    /// What a test does with the world at the end of each frame, each time it is stepped.
    #[cfg(test)]
    #[allow(clippy::type_complexity, reason = "it is only written here")]
    at_end: Option<Arc<dyn Fn(Frame, &mut World) + Send + Sync>>,
    /// The edits that name this are refused here alone, as if their author stood too far away.
    #[cfg(test)]
    refuses: Option<ObjectId>,
}

impl FaultWorld {
    /// `inner` with `fault`, and this process's armed slowdown, if any ([`crate::slowframe::armed`]).
    pub fn new(inner: PeWorld, fault: Option<Arc<Fault>>) -> FaultWorld {
        FaultWorld {
            inner,
            fault,
            slow: crate::slowframe::armed(),
            stray: None,
            guess: None,
            #[cfg(test)]
            at_end: None,
            #[cfg(test)]
            refuses: None,
        }
    }

    /// The same with `slow` in place of the process's slowdown: a test slows one replica.
    pub fn with_slow(mut self, slow: Option<Arc<crate::slowframe::SlowFrame>>) -> FaultWorld {
        self.slow = slow;
        self
    }

    /// `inner` with this process's armed fault, if any ([`armed`]).
    pub fn armed(inner: PeWorld) -> FaultWorld {
        FaultWorld::new(inner, armed())
    }

    /// The world itself.
    pub fn world(&self) -> &World {
        self.inner.world()
    }

    /// Test seam for L4's default-on piece 3's red, never used in the app: at the end of frame `at`'s step (its
    /// `maintain_transforms`), `body`'s pose moves along x by the world root's first byte in tenths of a millimetre.
    /// A write outside the frame's entries that reads the whole world, so a history that differs anywhere writes a
    /// different pose.
    #[doc(hidden)]
    pub fn with_stray_write(mut self, at: Frame, body: ObjectId) -> FaultWorld {
        self.stray = Some((at, body));
        self
    }

    /// Test seam, never used in the app: at the end of frame `at`, each time it is stepped, the body of `who` and all on it are a guess here, as if it had touched something that isn't known here.
    #[doc(hidden)]
    pub fn with_guess_of(mut self, at: Frame, who: MemberKey) -> FaultWorld {
        self.guess = Some((at, who));
        self
    }

    /// Test seam: `does` at the end of each frame, each time it is stepped.
    #[cfg(test)]
    pub(crate) fn with_at_end(mut self, does: impl Fn(Frame, &mut World) + Send + Sync + 'static) -> FaultWorld {
        self.at_end = Some(Arc::new(does));
        self
    }

    /// Test seam: the edits that name `x` are refused here, as where it lies too far from their author.
    #[cfg(test)]
    pub(crate) fn that_refuses(mut self, x: Option<ObjectId>) -> FaultWorld {
        self.refuses = x;
        self
    }
}

impl WorldModel for FaultWorld {
    type Saved = World;

    fn domain(&self) -> DomainId {
        self.inner.domain()
    }
    fn phase(entry: &SignedEntry) -> Phase {
        <PeWorld as WorldModel>::phase(entry)
    }
    fn is_pose(entry: &SignedEntry) -> bool {
        <PeWorld as WorldModel>::is_pose(entry)
    }
    fn apply(&mut self, frame: Frame, entry: &SignedEntry) -> (Outcome, Effects) {
        #[cfg(test)]
        if let Some(object) = self.refuses.filter(|x| pe_world::here::named_by(entry).contains(x))
            && entry.entry.class == pe_seams::Class::Edit
        {
            let reason = pe_seams::Reason::TooFar { object };
            return (Outcome::Refused { op: None, reason }, Effects::default());
        }
        self.inner.apply(frame, entry)
    }
    fn asks_physics(&self, frame: Frame, entry: &SignedEntry) -> Option<pe_world::arrive::ArrivalAsk> {
        self.inner.asks_physics(frame, entry)
    }
    fn physics_said(&mut self, found: Option<usize>) {
        self.inner.physics_said(found);
    }
    fn end_frame(&mut self, frame: Frame) -> Vec<Activation> {
        let acts = self.inner.end_frame(frame);
        if let Some(fault) = self.fault.as_ref().filter(|f| f.is_at(frame)) {
            fault.inject(&mut self.inner);
        }
        if let Some((_, who)) = self.guess.filter(|(at, _)| *at == frame)
            && let Some(w) = self.inner.part_world_mut()
            && let Some(body) = w.body_of(who)
        {
            w.mark_open(w.with_all_below([body]), frame.next());
            w.follow_open();
        }
        #[cfg(test)]
        if let Some((does, w)) = self.at_end.clone().zip(self.inner.part_world_mut()) {
            does(frame, w);
        }
        // Every frame stepped, live or re-simulated, pays the slowdown: wall time only (crate::slowframe).
        if let Some(slow) = &self.slow {
            slow.spin();
        }
        acts
    }
    fn scripted(&self) -> bool {
        self.inner.scripted()
    }
    // (M2 F6 E) The script rows, forwarded: the replica's module hold (signatures and final reads stop at an activation
    // this machine's runner lacks), its late-module replay and `Replica::module_sources` all read them. Left to the
    // defaults (no modules), every one of those was off in every build (F5 owed row 1).
    fn script_activations(&self) -> Vec<(pe_world::script::AssetId, Hash, Frame)> {
        self.inner.script_activations()
    }
    fn module_sources(&self) -> Vec<(Hash, u64)> {
        self.inner.module_sources()
    }
    fn report_touches(&mut self, on: bool) {
        self.inner.report_touches(on)
    }
    fn set_elsewhere(&mut self, said: Option<std::sync::Arc<pe_replica::logic::Elsewhere>>) {
        self.inner.set_elsewhere(said)
    }
    fn scripts_miss_nothing(&mut self) {
        self.inner.scripts_miss_nothing();
    }
    fn logic_stage(&mut self, frame: Frame, stage: Stage, runner: &mut dyn ScriptRunner) -> LogicFx {
        self.inner.logic_stage(frame, stage, runner)
    }
    fn set_local(&mut self, local: Option<MemberKey>) {
        self.inner.set_local(local)
    }
    fn take_replay_from(&mut self) -> Option<Frame> {
        self.inner.take_replay_from()
    }
    fn predicted_from(&self) -> Option<Frame> {
        self.inner.predicted_from()
    }
    fn preview_pose(&mut self, stamp: Frame, next: Frame, entry: &pe_seams::SignedEntry) -> Option<pe_seams::ObjectId> {
        self.inner.preview_pose(stamp, next, entry)
    }
    fn preview_move(&mut self, stamp: Frame, next: Frame, entry: &pe_seams::SignedEntry) -> Option<pe_seams::ObjectId> {
        self.inner.preview_move(stamp, next, entry)
    }
    fn set_canonical(&mut self, canonical: bool) {
        self.inner.set_canonical(canonical)
    }
    fn set_scratch(&mut self, scratch: bool) {
        self.inner.set_scratch(scratch)
    }
    fn body(&self, id: ObjectId) -> Result<Option<BodyRow>, Unbuildable> {
        self.inner.body(id)
    }
    fn physical(&self) -> Vec<ObjectId> {
        self.inner.physical()
    }
    fn physical_key(&self) -> Option<[u64; 6]> {
        self.inner.physical_key()
    }
    fn is_physical(&self, id: ObjectId) -> bool {
        self.inner.is_physical(id)
    }
    fn physical_mark(&self) -> Option<PhysicalMark> {
        self.inner.physical_mark()
    }
    fn physical_changed(&self, mark: &PhysicalMark) -> Option<Vec<ObjectId>> {
        self.inner.physical_changed(mark)
    }
    fn hands(&self) -> Vec<HandRow> {
        self.inner.hands()
    }
    fn claims(&self) -> Vec<ClaimRow> {
        self.inner.claims()
    }
    fn players(&self) -> Vec<PlayerRow> {
        self.inner.players()
    }
    fn respawn_point(&self) -> Option<Pos> {
        self.inner.respawn_point()
    }
    fn settings(&self) -> PhysicsSettings {
        self.inner.settings()
    }
    fn physical_players(&self) -> bool {
        self.inner.physical_players()
    }
    fn pe_world(&self) -> Option<&World> {
        self.inner.pe_world()
    }
    fn pe_world_mut(&mut self) -> Option<&mut World> {
        self.inner.pe_world_mut()
    }

    fn saved_world(saved: &Self::Saved) -> Option<&World> {
        PeWorld::saved_world(saved)
    }

    fn in_parts(&self) -> bool {
        self.inner.in_parts()
    }
    fn put_answer(&mut self, a: &pe_world::sought::Answer) {
        self.inner.put_answer(a)
    }
    fn end_presence(&mut self, who: MemberKey) {
        self.inner.end_presence(who)
    }
    fn count_in(&mut self, all: &[pe_world::guests::Change]) {
        self.inner.count_in(all)
    }
    fn ends(&self) -> pe_seams::statement::Ends {
        self.inner.ends()
    }
    fn part(&self) -> Option<Arc<dyn pe_seams::Part>> {
        self.inner.part()
    }
    fn saved_world_mut(saved: &mut Self::Saved) -> Option<&mut World> {
        PeWorld::saved_world_mut(saved)
    }
    fn set_here(&mut self, here: pe_world::here::Here) {
        self.inner.set_here(here);
    }
    fn part_world(&self) -> Option<&World> {
        self.inner.part_world()
    }
    fn part_world_mut(&mut self) -> Option<&mut World> {
        self.inner.part_world_mut()
    }
    fn check_kept(&mut self) -> (u64, u64) {
        self.inner.check_kept()
    }
    fn view_objects(&self) -> Vec<ViewObject> {
        self.inner.view_objects()
    }
    fn view_mark(&self, again: Option<&[ObjectId]>) -> Option<ViewMark> {
        self.inner.view_mark(again)
    }
    fn view_changed(&self, mark: &ViewMark) -> Option<ViewChanged> {
        self.inner.view_changed(mark)
    }
    fn place_in_view(&self, id: ObjectId) -> Option<Place> {
        self.inner.place_in_view(id)
    }
    fn view_placed(&self, n: usize) -> Option<ObjectId> {
        self.inner.view_placed(n)
    }
    fn view_some(&self, ids: &[ObjectId]) -> Vec<ViewObject> {
        self.inner.view_some(ids)
    }
    fn snapshot(&self, final_frame: Frame) -> Option<Arc<dyn Any + Send + Sync>> {
        self.inner.snapshot(final_frame)
    }
    fn snapshot_of(saved: &World, final_frame: Frame) -> Option<Arc<dyn Any + Send + Sync>> {
        <PeWorld as WorldModel>::snapshot_of(saved, final_frame)
    }
    fn saved_any(saved: &World) -> Option<Arc<dyn Any + Send + Sync>> {
        <PeWorld as WorldModel>::saved_any(saved)
    }
    fn write_poses(&mut self, poses: &[(ObjectId, Pos, [f32; 4])]) -> Vec<ObjectId> {
        self.inner.write_poses(poses)
    }
    fn write_grounds(&mut self, grounds: &[(ObjectId, Option<ObjectId>)]) {
        self.inner.write_grounds(grounds)
    }
    fn maintain_transforms(&mut self) -> u32 {
        if let Some((_, body)) = self.stray.filter(|&(at, _)| self.inner.world().frame() == at) {
            let shift = f64::from(self.inner.root().0[0]) * 1e-4;
            if let Ok(Some(row)) = self.inner.body(body)
                && let Ok(pos) = row.pos.checked_add(Offset([shift, 0.0, 0.0]))
            {
                self.inner.write_poses(&[(body, pos, row.rotation)]);
            }
        }
        self.inner.maintain_transforms()
    }
    fn write_physics(&mut self, rows: &[(ObjectId, BodyStateRow)], physics: &PhysicsPart) {
        self.inner.write_physics(rows, physics)
    }
    fn write_physics_since(
        &mut self,
        last: &World,
        rows: &[(ObjectId, Option<BodyStateRow>)],
        physics: &PhysicsPart,
        bodies: &dyn SavedBodies,
    ) -> bool {
        self.inner.write_physics_since(last, rows, physics, bodies)
    }
    fn take_kept_check(&self) -> (u64, u64) {
        self.inner.take_kept_check()
    }
    fn write_motion(&mut self, rows: &[(ObjectId, BodyStateRow)], at: Frame) {
        self.inner.write_motion(rows, at)
    }
    fn write_motion_of(&mut self, rows: &[(ObjectId, Option<BodyStateRow>)], at: Frame) {
        self.inner.write_motion_of(rows, at)
    }
    fn motion_is(&self, rows: &[(ObjectId, BodyStateRow)]) -> bool {
        self.inner.motion_is(rows)
    }
    fn motion_row_is(&self, id: ObjectId, row: Option<BodyStateRow>) -> bool {
        self.inner.motion_row_is(id, row)
    }
    fn motion_rows_after(&self, after: Option<ObjectId>, most: usize) -> Vec<ObjectId> {
        self.inner.motion_rows_after(after, most)
    }
    fn motion_at(&self) -> Option<Frame> {
        self.inner.motion_at()
    }
    fn rows_of(&self) -> Option<&RowsOf> {
        self.inner.rows_of()
    }
    fn note_rows(&mut self, of: Option<RowsOf>) {
        self.inner.note_rows(of)
    }
    fn pushed_out(&self) -> u64 {
        self.inner.pushed_out()
    }
    fn brought_back(&self) -> Arc<BTreeSet<ObjectId>> {
        self.inner.brought_back()
    }
    fn note_brought_back(&mut self, ids: Arc<BTreeSet<ObjectId>>) {
        self.inner.note_brought_back(ids)
    }
    fn forget_rows_of(saved: &mut World, keep: &dyn Fn(&RowsOf) -> bool) {
        PeWorld::forget_rows_of(saved, keep)
    }
    fn root(&self) -> Hash {
        self.inner.root()
    }
    fn root_anew(&self) -> Hash {
        self.inner.root_anew()
    }
    fn save(&self) -> World {
        self.inner.save()
    }
    fn restore(&mut self, saved: &World) {
        self.inner.restore(saved)
    }
    fn tree<'a>(&'a self, saved: &'a World) -> Box<dyn Tree + 'a> {
        self.inner.tree(saved)
    }
    fn own_tree(&self, saved: World) -> pe_replica::world::OwnedTree {
        self.inner.own_tree(saved)
    }
    fn empty(&self) -> World {
        self.inner.empty()
    }
    fn import(&self, saved: &World, import: &CutImport) -> Result<World, ImportError> {
        self.inner.import(saved, import)
    }
    fn import_part(&self, import: &CutImport) -> Result<Result<World, Vec<ObjectId>>, ImportError> {
        self.inner.import_part(import)
    }
    fn start(&self, common: &[u8]) -> Result<World, ImportError> {
        self.inner.start(common)
    }
    fn bodies_to_come(&self, physics: &PhysicsPart) -> Result<Vec<ObjectId>, ImportError> {
        self.inner.bodies_to_come(physics)
    }
    fn exists(&self, id: ObjectId) -> bool {
        self.inner.exists(id)
    }

    // Re-solve step 4's L4 hooks (masked re-run jobs and the live root log): `PeWorld`'s, as every other method.
    fn declared_touches(&self, entry: &SignedEntry) -> Vec<ObjectId> {
        self.inner.declared_touches(entry)
    }
    fn nesting_of(&self, bodies: &[ObjectId]) -> Option<Vec<ObjectId>> {
        self.inner.nesting_of(bodies)
    }
    fn ancestry(&self, id: ObjectId) -> Vec<ObjectId> {
        self.inner.ancestry(id)
    }
    fn reports_owners(&self) -> bool {
        self.inner.reports_owners()
    }
    fn begin_reads(&mut self) -> bool {
        self.inner.begin_reads()
    }
    fn reports_reads(&self) -> bool {
        self.inner.reports_reads()
    }
    fn end_reads(&mut self) -> Option<EntryReads> {
        self.inner.end_reads()
    }
    fn reports_writes(&self) -> bool {
        self.inner.reports_writes()
    }
    fn take_cut_leaves(&mut self) -> Option<Arc<CutLeaves>> {
        self.inner.take_cut_leaves()
    }
    fn goes_by_cell(&self) -> bool {
        self.inner.goes_by_cell()
    }
    fn root_with(&self, leaves: &[(ObjectId, Option<Hash>)], rows: &[TableRowRec]) -> Option<Hash> {
        self.inner.root_with(leaves, rows)
    }
    fn leaves_of(saved: &World) -> Option<Vec<(ObjectId, Hash)>> {
        PeWorld::leaves_of(saved)
    }
    fn copy_objects_from(&mut self, from: &World, ids: &[ObjectId]) -> bool {
        self.inner.copy_objects_from(from, ids)
    }
    fn copy_table_rows_from(&mut self, from: &World, ids: &[ObjectId]) -> bool {
        self.inner.copy_table_rows_from(from, ids)
    }
    fn take_cut_rows(&mut self, at: Frame) -> Option<CutRowsRec> {
        self.inner.take_cut_rows(at)
    }
    fn cut_base_rows_of(saved: &World) -> Option<BaseRowsRec> {
        PeWorld::cut_base_rows_of(saved)
    }
    fn object_rows_of(saved: &World) -> Option<Vec<TableRowRec>> {
        PeWorld::object_rows_of(saved)
    }
    fn object_ids(&self) -> Vec<ObjectId> {
        self.inner.object_ids()
    }
    fn objects_in(saved: &World) -> Vec<ObjectId> {
        PeWorld::objects_in(saved)
    }
    fn ancestry_in(saved: &World, id: ObjectId) -> Vec<ObjectId> {
        PeWorld::ancestry_in(saved, id)
    }
    fn reports_non_entry_writes(&self) -> bool {
        self.inner.reports_non_entry_writes()
    }
    fn written_since(&self, before: &World, check: &dyn Fn(ObjectId) -> bool) -> Option<Vec<ObjectId>> {
        self.inner.written_since(before, check)
    }
    fn record_diff(&self, before: &World, other: &World, id: ObjectId) -> Vec<String> {
        self.inner.record_diff(before, other, id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_world::BlobStore;

    fn pit() -> PeWorld {
        PeWorld::new(pe_world::preset::ball_pit_with(5, BlobStore::default(), Pos::ORIGIN, 8), DomainId(0))
    }

    fn radius(w: &World, id: ObjectId) -> f32 {
        w.store().get::<Collider>(id).expect("a shape").size[0]
    }

    /// The fault doubles one ball's radius at the end of its frame, and only there: beside a `PeWorld` stepped alike,
    /// the root is the same after another frame and differs after the fault's, where only that ball's radius differs.
    #[test]
    fn the_fault_doubles_one_balls_radius_at_its_frame() {
        let fault = Fault::new(Frame(3));
        let mut w = FaultWorld::new(pit(), Some(fault.clone()));
        let mut plain = pit();
        w.end_frame(Frame(2));
        plain.end_frame(Frame(2));
        assert!(!fault.fired(), "not at another frame");
        assert_eq!(w.root(), plain.root(), "another frame changes nothing");
        w.end_frame(Frame(3));
        plain.end_frame(Frame(3));
        let ball = fault.ball().expect("it fired");
        assert_ne!(w.root(), plain.root(), "the ball's leaf moved the root");
        assert_eq!(radius(w.world(), ball), 2.0 * radius(plain.world(), ball), "doubled");
        let changed: Vec<ObjectId> = (plain.world().store().iter::<Collider>())
            .filter(|(id, s)| w.world().store().get::<Collider>(*id) != Some(*s))
            .map(|(id, _)| id)
            .collect();
        assert_eq!(changed, vec![ball], "one ball");
        assert_eq!(fault.steps(), 1);
        let line = fault.take_announcement().expect("announced");
        assert!(line.starts_with("FAULT INJECTED (--inject-fault-at 3): a deliberate test fault."), "{line}");
        assert_eq!(fault.take_announcement(), None, "once");
    }

    /// The fault repeats each time its frame is stepped, as on a machine that computes it wrongly: restoring the state
    /// from before the frame and stepping it again gives the same root, so a replay from the last verified cut
    /// computes the fault again (rung 1 can't cure it). The ball it picks is the highest, and the first firing's.
    #[test]
    fn stepping_the_frame_again_repeats_the_fault() {
        let fault = Fault::new(Frame(3));
        let mut w = FaultWorld::new(pit(), Some(fault.clone()));
        let saved = w.save();
        w.end_frame(Frame(3));
        let (once, ball) = (w.root(), fault.ball().expect("fired"));
        w.restore(&saved);
        w.end_frame(Frame(3));
        assert_eq!(w.root(), once, "the same fault again");
        assert_eq!((fault.ball(), fault.steps()), (Some(ball), 2));
        // The highest ball: no other dynamic sphere's body is above it.
        let top = |id: ObjectId| (w.body(id).expect("a body").expect("physical").pos - Pos::ORIGIN).0[1];
        let highest = (w.physical().into_iter())
            .filter(|&id| w.world().store().get::<Collider>(id).is_some_and(|s| s.kind == shape_kind::SPHERE))
            .all(|id| top(id) <= top(ball));
        assert!(highest, "the highest ball");
    }

    /// `--arm-fault`'s typed `fault`: nothing fires until it's typed, then the simulation thread names the next frame
    /// and the fault fires there. A second `fault`, one without `--arm-fault`, and one for a fault `--inject-fault-at`
    /// set are refused.
    #[test]
    fn a_typed_fault_waits_for_its_command_then_fires_at_the_next_frame() {
        let fault = Fault::typed();
        let mut w = FaultWorld::new(pit(), Some(fault.clone()));
        let mut plain = pit();
        assert_eq!(fault.take_request(Frame(2)), None, "nothing typed");
        w.end_frame(Frame(2));
        plain.end_frame(Frame(2));
        assert!(!fault.fired() && fault.at().is_none(), "not before it's typed");
        assert_eq!(w.root(), plain.root());
        on_command(Some(&fault)).expect("typed");
        assert!(on_command(Some(&fault)).is_err(), "typed twice");
        assert_eq!(fault.take_request(Frame(3)), Some(Frame(3)), "the next frame");
        assert_eq!(fault.take_request(Frame(4)), None, "taken once");
        assert!(on_command(Some(&fault)).is_err(), "its frame is set");
        w.end_frame(Frame(3));
        plain.end_frame(Frame(3));
        assert!(fault.fired(), "fired at its frame");
        assert_ne!(w.root(), plain.root());
        assert_eq!(fault.source(), "--arm-fault, typed for frame 3");
        assert!(on_command(None).is_err(), "refused without --arm-fault");
        assert!(on_command(Some(&Fault::new(Frame(9)))).is_err(), "refused for --inject-fault-at's fault");
    }

    /// Without a fault, or at another frame, the wrapper is `PeWorld`: the same roots step for step.
    #[test]
    fn without_a_fault_the_world_is_pe_worlds() {
        let mut plain = pit();
        let mut wrapped = FaultWorld::new(pit(), None);
        for f in 0..4 {
            plain.end_frame(Frame(f));
            wrapped.end_frame(Frame(f));
            assert_eq!(wrapped.root(), plain.root(), "frame {f}");
        }
        assert!(armed().is_none(), "no test arms the process's fault");
    }
}
