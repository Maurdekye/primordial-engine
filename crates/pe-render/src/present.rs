//! The render thread's per-frame glue (render.md 3): the frame-view slot the simulation publishes into, and the
//! presenter that turns the newest view into a drawn scene and effect commands.
//!
//! - **The slot** keeps every view published since the reader last took, in order, each numbered, as a [`Batch`]
//!   (render.md 3; @coordinator-opus's ruling). A view's `CORRECTED` flags, `changes` and `retracted`
//!   hold since the last publication, so a reader that took only the newest would lose those of the views between
//!   (found by render.md 14 test 6). It keeps [`SLOT_SPAN`] (about 250 ms) of simulated time; past that the oldest go,
//!   and the reader sees the hole in the numbers as a gap. The simulation never waits on the render thread: both hold
//!   the slot's lock only to push or to drain.
//! - **The presenter** runs the display layer (D1-D5, D7) and the effect gate (D6) once per display frame, and builds
//!   the [`Scene`] every view of that frame draws.
//! - **The counters** (render.md 13): the presenter takes the display layer's counters every frame into its
//!   [`RenderCounters`], so `DisplayLayer::counters` reads only the current frame's; the caller reports each draw
//!   ([`Presenter::drawn`]) and each capture event, and pe-app reads [`Presenter::counters`].
//! - **The notices** (render.md 8.1): with [`Presenter::set_notices`], each new view's `changes` feed them, pe-app
//!   hands in agreement events ([`Presenter::agreement`]), and each [`PresentedFrame`] carries the lines to show.
//!   The caller turns them into `Scene::overlay` (`notices::StripCache`, then `window_overlay` or `Panel::place`).
//! - **The status line** ([`Presenter::set_status`]): a line pe-app keeps up while a state lasts ("Joining: catching
//!   up…" while a joiner simulates on to the present), carried as [`PresentedFrame::status`] for the caller to show
//!   above the notices.
//! - **Worlds** (pe-app's in-game Join and New session; app.md 4.1): one slot and one presenter serve every session a
//!   process runs. [`FrameSlot::begin_world`] starts the next world once the last one's simulation has stopped, and
//!   each [`Batch`] says its world. The presenter starts over at the first batch of a new world that holds a view
//!   ([`Presenter::frame_batch`]): nothing of the old world is blended into the new one, its effects stop, and it isn't
//!   counted as a gap. Until then it draws the old world's last view again, and counts those frames as held
//!   (`RunReport::held_for_swap`), not as display frames.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use arc_swap::ArcSwapOption;
use pe_seams::{AgreeEvent, FrameView, HostTime, MoveInput, RigTransform, StepRecord};

use crate::LocalPresentation;
use crate::camera::Camera;
use crate::counters::{CaptureEvent, RenderCounters, RunReport};
use crate::display::{DisplayFrame, DisplayLayer, DisplaySettings, FrameInput, OwnHands, OwnHandsSwitch};
use crate::drawn_time::DrawnTime;
use crate::effects::{EffectCommand, EffectGate, EffectSettings};
use crate::kept::SceneKeeper;
use crate::notices::{Line, Notices, StatusLine};
use crate::pacing::Quality;
use crate::rig::RigTrack;
use crate::scene::{Environment, FrameStats, Scene};

/// How much simulated time the slot keeps for a reader that hasn't taken: about 250 ms of publications at the
/// world's rate (8 at 30 Hz, 30 at 120 Hz).
pub const SLOT_SPAN: Duration = Duration::from_millis(250);
/// A cap on the count as well, for a replica that re-publishes one frame many times.
const SLOT_MAX: usize = 512;
/// How much simulated time the records of views that went unread are kept: as long as a notice shows, so one that comes
/// late tells of something the player may still wonder about.
const MISSED_SPAN: Duration = Duration::from_secs(5);
/// A cap on the views they are of as well, more than there are in that time at 120 Hz.
const MISSED_MAX: usize = 1024;

/// Where the simulation publishes frame views for the render thread.
#[derive(Default)]
pub struct FrameSlot {
    newest: ArcSwapOption<FrameView>,
    queue: Mutex<SlotQueue>,
}

#[derive(Default)]
struct SlotQueue {
    views: VecDeque<Arc<FrameView>>,
    /// The number the next publication gets; the queue's views are the ones just before it.
    next: u64,
    /// The `changes` of the views that went unread since the last take, each with its view's number and time.
    missed: VecDeque<(u64, HostTime, Vec<StepRecord>)>,
    /// None of them is missing from the view with this number on.
    missed_from: u64,
    /// The world publications go to now, from 0, and its start ([`FrameSlot::begin_world`]).
    world: u64,
    start: Option<WorldStart>,
    /// The world of `FrameSlot::newest`.
    newest_world: u64,
}

/// What the presenter takes from a new world (pe-app's next session): `Shown`'s delay is the session's, the opener's
/// choice in its genesis record (app.md 3).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WorldStart {
    pub display_delay: Duration,
    /// How the world looks, if not as [`Presenter::set_environment`] has it.
    pub look: Option<WorldLook>,
}

/// A world's own look (render.md 6).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorldLook {
    /// Its sky, light and fog. The void a world is entered from is still the presenter's own sky, so a dark world comes
    /// out of the same white as every other, darkening as it clears.
    pub environment: Environment,
    /// How long its reveal lasts, in seconds, where the presenter reveals worlds at all ([`Presenter::set_reveal`]).
    pub reveal_secs: f64,
}

/// The views published since the reader last took, oldest first.
#[derive(Clone, Debug, Default)]
pub struct Batch {
    /// The number of `views[0]`. Each publication gets the next number, from 0.
    pub first: u64,
    pub views: Vec<Arc<FrameView>>,
    /// The `changes` of the views before `first` that nobody took, oldest first: all of them from the view with the
    /// number `missed_from` on.
    pub missed: Vec<StepRecord>,
    pub missed_from: u64,
    /// The world the slot publishes to now, which every view here belongs to, and its start (`None` for world 0
    /// unless [`FrameSlot::begin_world`] gave one).
    pub world: u64,
    pub start: Option<WorldStart>,
}

impl Batch {
    /// The number the batch after this one starts at, if nothing is lost between.
    pub fn end(&self) -> u64 {
        self.first + self.views.len() as u64
    }
}

impl FrameSlot {
    pub fn new() -> FrameSlot {
        FrameSlot::default()
    }

    /// Publish a view (the simulation thread). The view is never changed afterwards. Views older than [`SLOT_SPAN`]
    /// behind it, by simulated time, go unread; what they say of entries stays for [`MISSED_SPAN`].
    pub fn publish(&self, view: Arc<FrameView>) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        // Under the queue's lock, so `newest_current` never pairs this view with the world before it.
        self.newest.store(Some(view.clone()));
        q.newest_world = q.world;
        let newest = view.sim_time;
        q.views.push_back(view);
        q.next += 1;
        let span = SLOT_SPAN.as_nanos() as i64;
        while q.views.len() > SLOT_MAX || q.views.front().is_some_and(|v| newest.0 - v.sim_time.0 > span) {
            let Some(lost) = q.views.pop_front() else { break };
            if !lost.changes.is_empty() {
                let number = q.next - q.views.len() as u64 - 1;
                q.missed.push_back((number, lost.sim_time, lost.changes.clone()));
            }
        }
        let span = MISSED_SPAN.as_nanos() as i64;
        while q.missed.len() > MISSED_MAX || q.missed.front().is_some_and(|(_, t, _)| newest.0 - t.0 > span) {
            let Some((number, ..)) = q.missed.pop_front() else { break };
            q.missed_from = number + 1;
        }
    }

    /// Every view published since the last take (the render thread, once per display frame). A reader that draws
    /// takes batches; one that took only [`FrameSlot::newest`] would lose the flags, changes and retractions of the
    /// views between.
    pub fn take(&self) -> Batch {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let views: Vec<Arc<FrameView>> = q.views.drain(..).collect();
        let missed = q.missed.drain(..).flat_map(|(.., records)| records).collect();
        let (missed_from, next) = (q.missed_from, q.next);
        q.missed_from = next;
        Batch { first: next - views.len() as u64, views, missed, missed_from, world: q.world, start: q.start }
    }

    /// Starts the next world (pe-app, between sessions, once the last session's simulation thread has ended, so no
    /// view of the old world comes after): the views not yet taken are dropped, and the next publications are the new
    /// world's. `newest` is kept, so a reader that waits for a first view (the desktop window) goes on drawing the old
    /// world's last one until the new world publishes. Holds the lock as briefly as a publish does. The new world's
    /// number.
    pub fn begin_world(&self, start: WorldStart) -> u64 {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.views.clear();
        q.missed.clear();
        q.missed_from = q.next;
        q.world += 1;
        q.start = Some(start);
        q.world
    }

    /// The world publications go to now.
    pub fn world(&self) -> u64 {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).world
    }

    /// The newest view if it belongs to the current world: `None` between [`FrameSlot::begin_world`] and the new
    /// world's first view, so a reader that aims at objects (scripted hands) or captures them (a headless capture)
    /// never takes the old world for the new one.
    pub fn newest_current(&self) -> Option<Arc<FrameView>> {
        let q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.newest_world != q.world {
            return None;
        }
        self.newest.load_full()
    }

    /// The newest view (the render thread), or `None` before the first.
    /// The newest view, for "has anything been published?" and for tests. It doesn't take: the next batch still
    /// holds it.
    pub fn newest(&self) -> Option<Arc<FrameView>> {
        self.newest.load_full()
    }
}

/// One display frame, ready to draw.
pub struct PresentedFrame {
    pub scene: Scene,
    pub display: DisplayFrame,
    /// Plays and stops for the sinks: sounds to pe-app, haptics to pe-xr; particles are pe-render's.
    pub effects: Vec<EffectCommand>,
    /// The notices to show this frame, oldest first (empty without [`Presenter::set_notices`]).
    pub notices: Vec<Line>,
    /// The status line's text this frame, if one is up ([`Presenter::set_status`]).
    pub status: Option<String>,
}

/// Local trial observer of the finished display poses, newest publication,
/// publications just taken for this display frame, whether earlier ones were lost, the active camera(s), and the
/// veil this frame is drawn with (render.md 6: 1 white, 0 the world shown), so world sound can follow the reveal.
#[cfg(feature = "audio-trial")]
pub type AudioObserver = Box<dyn FnMut(&DisplayFrame, &FrameView, &[Arc<FrameView>], bool, &[Camera], f32) + Send>;

/// The display layer and the effect gate, on the render thread. Survives a lost GPU context.
pub struct Presenter {
    display: DisplayLayer,
    effects: EffectGate,
    environment: Environment,
    /// The current world's own look, in place of `environment` ([`WorldStart::look`]).
    look: Option<WorldLook>,
    sim_rate_hz: u32,
    last: Option<Arc<FrameView>>,
    /// The number the next batch should start at (none before the first batch).
    next: Option<u64>,
    gaps: u64,
    counters: RenderCounters,
    notices: Option<Notices>,
    status: Option<Arc<StatusLine>>,
    /// The physics groups by frame, for the group-tint debug view ([`Presenter::set_groups`]).
    groups: Option<(Arc<crate::groups::GroupSlot>, &'static std::sync::atomic::AtomicBool)>,
    /// Where the own hands are drawn, as another thread switches it ([`Presenter::set_own_hands_switch`]).
    own_hands: Option<Arc<OwnHandsSwitch>>,
    /// At the last switch: the mode it ended, and the run's counters until then ([`Presenter::take_own_hands_window`]).
    own_hands_ended: Option<(OwnHands, RunReport)>,
    /// The local rig of the views taken, and the one [`Presenter::drawn_rig`] resolved for the frame about to be drawn
    /// (crate::rig; locomotion L4c).
    rig: RigTrack,
    drawn: Option<RigTransform>,
    /// The world drawn ([`Batch::world`]), the `Stop`s the last world change owes the effect sinks, and whether the
    /// audio observer still has to hear of it (as a gap, so it drops its history).
    world: u64,
    world_stops: Vec<EffectCommand>,
    world_changed: bool,
    /// The white-void entry (render.md 6): how long the veil takes to lift, if the app asked for one, and when this
    /// world's lifting began (its first frame drawn), by this machine's display clock.
    reveal: Option<f64>,
    reveal_from: Option<HostTime>,
    /// The fog closing in (`crate::fog`), if the app may ask for it: how far it is, the current world
    /// ([`Batch::world`], its first view drawn or not), the last frame's veil, and whether the world drawn came out of
    /// shut fog, which its reveal then starts from.
    fog: Option<Arc<crate::fog::Fog>>,
    closing: crate::fog::Closing,
    current_world: u64,
    veil: f32,
    from_shut: bool,
    /// Where the renderer reads mesh blobs from, handed to each renderer made for this presenter.
    mesh_source: Option<Arc<dyn crate::mesh::MeshSource>>,
    /// What stays from one picture to the next (crate::kept).
    keeper: SceneKeeper,
    /// Where the local player's own values of what is drawn come from (crate::own_looks).
    own_looks: Option<crate::own_looks::OwnLooksSource>,
    /// Where local scripts place objects in the picture (crate::placements).
    placements: Option<crate::placements::PlacementsSource>,
    face_source: Option<Arc<dyn crate::faces::FaceSource>>,
    custom_source: Option<Arc<dyn crate::custom::CustomSource>>,
    /// The players' foxes (render.md 8.5), when the app draws them ([`Presenter::set_avatars`]).
    avatars: Option<crate::avatars::Avatars>,
    #[cfg(feature = "audio-trial")]
    audio_observer: Option<AudioObserver>,
}

/// How much of the world the veil hides `t` seconds into a reveal lasting `secs` (render.md 6; the user's choice of
/// VRChat's hold and time constant, kept within the reveal's length): held at 1 (white) for the first quarter, then an
/// exponential ease-out whose time constant is a quarter of the reveal, ending after three time constants and rescaled
/// so it is 1 at the hold's end and exactly 0 at the reveal's end. For 4 s: a 1 s hold, tau 1 s, done at 4 s, with
/// about a third left 2 s in. It falls fastest just after the hold and settles gently.
pub fn veil_at(t: f64, secs: f64) -> f32 {
    if secs <= 0.0 {
        return 0.0;
    }
    let (hold, tau) = (secs * 0.25, secs * 0.25);
    if t <= hold {
        return 1.0;
    }
    if t >= secs {
        return 0.0;
    }
    let floor = (-(secs - hold) / tau).exp();
    (((-(t - hold) / tau).exp() - floor) / (1.0 - floor)).clamp(0.0, 1.0) as f32
}

/// [`veil_at`] for a world that comes out of shut fog (a veil of 2, `crate::fog`): the fog thins to the void's during
/// the hold, and the rest is the same.
pub fn veil_from_shut(t: f64, secs: f64) -> f32 {
    let hold = secs * 0.25;
    if secs > 0.0 && t < hold { (2.0 - t.max(0.0) / hold) as f32 } else { veil_at(t, secs) }
}

impl Presenter {
    /// `sim_rate_hz` is the world's simulation rate (a world setting), used to place effects' frames in time.
    pub fn new(
        display: DisplaySettings,
        effects: EffectSettings,
        environment: Environment,
        sim_rate_hz: u32,
    ) -> Presenter {
        Presenter {
            display: DisplayLayer::new(display),
            effects: EffectGate::new(effects),
            environment,
            look: None,
            sim_rate_hz,
            last: None,
            next: None,
            gaps: 0,
            counters: RenderCounters::new(),
            notices: None,
            status: None,
            groups: None,
            own_hands: None,
            own_hands_ended: None,
            avatars: None,
            rig: RigTrack::default(),
            drawn: None,
            world: 0,
            world_stops: Vec::new(),
            world_changed: false,
            reveal: None,
            reveal_from: None,
            fog: None,
            closing: Default::default(),
            current_world: 0,
            veil: 0.0,
            from_shut: false,
            mesh_source: None,
            keeper: SceneKeeper::default(),
            own_looks: None,
            placements: None,
            face_source: None,
            custom_source: None,
            #[cfg(feature = "audio-trial")]
            audio_observer: None,
        }
    }

    /// The sky, light and fog the scene is drawn with. The veil is the reveal's while one is set
    /// ([`Presenter::set_reveal`]).
    pub fn set_environment(&mut self, environment: Environment) {
        self.environment = environment;
    }

    /// Enter each world from the white void (render.md 6): its first frame is all sky, and the fog recedes to the
    /// environment's over `secs` seconds of this machine's display time. A display effect only: it reads no simulated
    /// time and changes nothing simulated. `None` (the default) leaves the environment's veil as it is set.
    pub fn set_reveal(&mut self, secs: Option<f64>) {
        self.reveal = secs;
        self.reveal_from = None;
    }

    /// Close the fog in when `fog` asks for it, before a change of world (render.md 6, `crate::fog`).
    pub fn set_fog(&mut self, fog: Arc<crate::fog::Fog>) {
        self.fog = Some(fog);
    }

    /// Where mesh blobs are read from (mesh.rs): the app's blob store. The code that makes this presenter's renderer
    /// hands it on ([`Presenter::mesh_source`]).
    pub fn set_mesh_source(&mut self, source: Arc<dyn crate::mesh::MeshSource>) {
        self.mesh_source = Some(source);
    }

    /// Draw the local player's own values of per-player fields (render.md 7.1), asked of `source` once per frame.
    pub fn set_own_looks(&mut self, source: crate::own_looks::OwnLooksSource) {
        self.own_looks = Some(source);
    }

    /// Draw objects where this machine's local scripts place them (render.md 7.1), asked of `source` once per frame.
    pub fn set_placements(&mut self, source: crate::placements::PlacementsSource) {
        self.placements = Some(source);
    }

    /// Draw every player as the fox (render.md 8.5) in place of their capsule and head sphere, or stop. With two
    /// cameras (a headset) the local player sees their own fox, its head hidden; with one (the desktop) they don't.
    /// The players' hand spheres are not drawn on their foxes (avatars.rs).
    pub fn set_avatars(&mut self, on: bool) {
        if on != self.avatars.is_some() {
            self.avatars = on.then(crate::avatars::Avatars::default);
        }
    }

    /// Keep drawing the hand spheres of players drawn as the fox, and an own tracked hand's joints (a debug view).
    pub fn set_hand_spheres(&mut self, keep: bool) {
        if let Some(a) = &mut self.avatars {
            a.set_hand_spheres(keep);
        }
    }

    /// Where the images on objects come from (faces.rs), handed on as [`Presenter::set_mesh_source`]'s is.
    pub fn set_face_source(&mut self, source: Arc<dyn crate::faces::FaceSource>) {
        self.face_source = Some(source);
    }

    /// Where players' shaders come from (custom.rs), handed on as [`Presenter::set_mesh_source`]'s is.
    pub fn set_custom_source(&mut self, source: Arc<dyn crate::custom::CustomSource>) {
        self.custom_source = Some(source);
    }

    pub fn custom_source(&self) -> Option<Arc<dyn crate::custom::CustomSource>> {
        self.custom_source.clone()
    }

    pub fn face_source(&self) -> Option<Arc<dyn crate::faces::FaceSource>> {
        self.face_source.clone()
    }

    pub fn mesh_source(&self) -> Option<Arc<dyn crate::mesh::MeshSource>> {
        self.mesh_source.clone()
    }

    /// The world drawn now ([`Batch::world`]).
    pub fn world(&self) -> u64 {
        self.world
    }

    /// At the first batch of a new world that holds a view, start over: a new display layer with the same settings
    /// (`Shown` takes the world's delay; an explicit other rule is kept), the effects stopped, the notices and the rig
    /// track cleared, and the last view forgotten, so nothing of the old world is drawn, blended or counted as a gap.
    /// The run's counters go on. Returns whether it started over.
    fn enter_world(&mut self, batch: &Batch) -> bool {
        self.current_world = batch.world;
        if batch.world == self.world || batch.views.is_empty() {
            return false;
        }
        let mut settings = *self.display.settings();
        if let (DrawnTime::Shown { l_max, .. }, Some(start)) = (settings.drawn_time, batch.start) {
            settings.drawn_time = DrawnTime::Shown { delay: start.display_delay, l_max };
        }
        self.display = DisplayLayer::new(settings);
        self.keeper = SceneKeeper::default();
        self.world_stops.extend(self.effects.new_world());
        if let Some(n) = &mut self.notices {
            n.new_world();
        }
        self.rig.clear();
        self.last = None;
        self.next = None;
        self.drawn = None;
        self.look = batch.start.and_then(|s| s.look);
        self.world = batch.world;
        self.world_changed = true;
        self.reveal_from = None;
        self.from_shut = self.veil > 1.0;
        self.closing = Default::default();
        true
    }

    /// A batch of a newer world than the one drawn, with no view of it yet: the old world's last view is drawn again.
    fn held(&self, batch: &Batch) -> bool {
        batch.world != self.world && batch.views.is_empty()
    }

    /// The local rig for the display frame about to be drawn over `batch` at `display_time` (render.md 7; crate::rig;
    /// locomotion L4c): the views' rigs resolved at the rule's drawn time, between views or moved on past the newest,
    /// then turned about the head by `local`'s heading lead while the newest view has the local player's own body. Call
    /// it before building the frame's cameras, with the same batch and display time as [`Presenter::frame_batch`],
    /// which then draws the own hands and their joints through it too. `local` is the move feed's newest sample, or
    /// `None` without one. `None` before any view.
    pub fn drawn_rig(
        &mut self,
        batch: &Batch,
        display_time: HostTime,
        local: Option<&MoveInput>,
    ) -> Option<RigTransform> {
        self.enter_world(batch);
        // A gap (views lost between batches, render.md 3) starts the track over (@design-reviewer's L2 on L4c).
        if !batch.views.is_empty() && self.next.is_some_and(|n| n != batch.first) {
            self.rig.clear();
        }
        for v in &batch.views {
            self.rig.push(v);
        }
        if let Some(l) = batch.views.last().or(self.last.as_ref()) {
            self.rig.push(l);
        }
        let rule = self.display.settings().drawn_time;
        let rig = self.rig.resolve(rule.t_draw(display_time), rule.l_max())?;
        let own = batch.views.last().or(self.last.as_ref()).is_some_and(|v| v.heads.iter().any(|h| h.own));
        let rig = match local {
            Some(m) if own => crate::rig::pivot(&rig, m),
            _ => rig,
        };
        self.drawn = Some(rig);
        Some(rig)
    }

    pub fn display(&self) -> &DisplayLayer {
        &self.display
    }

    #[cfg(feature = "audio-trial")]
    pub fn set_audio_observer(&mut self, observer: AudioObserver) {
        self.audio_observer = Some(observer);
    }

    pub fn display_mut(&mut self) -> &mut DisplayLayer {
        &mut self.display
    }

    pub fn effects(&self) -> &EffectGate {
        &self.effects
    }

    /// pe-render's counters, per second and over the run (render.md 13).
    pub fn counters(&self) -> &RenderCounters {
        &self.counters
    }

    /// Report a draw of the last presented frame, at `at` (host time), at `quality`. Once per presented frame: a
    /// stereo frame is one draw, not one per eye.
    pub fn drawn(&mut self, at: pe_seams::HostTime, stats: &FrameStats, quality: Quality) {
        self.counters.drawn(at, stats, quality);
        if stats.kept_wrong > 0 {
            self.counters.looked_round(0, u64::from(stats.kept_wrong));
            eprintln!(
                "the graphics card's list had {} objects wrong, a bug, please report it. {}",
                stats.kept_wrong,
                if stats.kept_off {
                    "Keeping it is switched off for this session: large worlds will cost more"
                } else {
                    "It is built anew once"
                }
            );
        }
    }

    /// Tell the local player's notices from here on (render.md 8.1).
    pub fn set_notices(&mut self, notices: Notices) {
        self.notices = Some(notices);
    }

    /// Show `status`'s line, while it holds one, in every frame from here on.
    pub fn set_status(&mut self, status: Arc<StatusLine>) {
        self.status = Some(status);
    }

    /// Show `text` on the status line for `life`, if there is one ([`Presenter::set_status`]).
    pub fn note(&self, text: &str, life: Duration) {
        if let Some(s) = &self.status {
            s.note(text, life);
        }
    }

    /// While the group-tint view is on ([`crate::groups::shown`]), tint each frame's objects by the groups `slot` holds
    /// for that frame's view, and leave a frame whose view has none untinted.
    pub fn set_groups(&mut self, slot: Arc<crate::groups::GroupSlot>) {
        self.groups = Some((slot, crate::groups::shown()));
    }

    /// Draw the own hands where `switch` says, read at every frame from here on (1.10's `draw latched|simulated`).
    pub fn set_own_hands_switch(&mut self, switch: Arc<OwnHandsSwitch>) {
        self.own_hands = Some(switch);
    }

    /// Once after each switch of where the own hands are drawn: the mode it ended, and the run's counters until then.
    /// The run's counters mix the modes, so a reader takes each mode's window as the difference between these
    /// (@ballpit-viz's L1 on 9057acd0).
    pub fn take_own_hands_window(&mut self) -> Option<(OwnHands, RunReport)> {
        self.own_hands_ended.take()
    }

    pub fn notices_mut(&mut self) -> Option<&mut Notices> {
        self.notices.as_mut()
    }

    /// An agreement event from pe-app: voids of the local member's entries become notices.
    pub fn agreement(&mut self, e: &AgreeEvent, now: HostTime) {
        if let Some(n) = &mut self.notices {
            n.agreement(e, now);
        }
    }

    /// Report a capture's progress (the capture port, render.md 11).
    pub fn capture_event(&mut self, at: pe_seams::HostTime, e: CaptureEvent) {
        self.counters.capture(at, e);
    }

    /// Batches that didn't follow the one before (views lost to the slot's span, or taken by another reader).
    pub fn gaps(&self) -> u64 {
        self.gaps
    }

    /// One display frame over `batch`, the views published since the last frame (`FrameSlot::take`), seen through
    /// `cameras` (both eyes, or the window). Every view in it feeds the display layer, the effect gate and the
    /// notices, in order; the frame draws the newest. An empty batch draws the last view again. `None` before any
    /// view.
    ///
    /// A batch that doesn't start where the last one ended is a gap (render.md 3): the display layer blends every
    /// object from where it was drawn, and the effect gate stops what it can no longer know is still on. The notices read
    /// the lost views' records, and drop what they held pending if some of those are gone.
    pub fn frame_batch(
        &mut self,
        batch: &Batch,
        local: &LocalPresentation,
        cameras: &[Camera],
    ) -> Option<PresentedFrame> {
        self.enter_world(batch);
        let held = self.held(batch);
        let gap = !batch.views.is_empty() && self.next.is_some_and(|n| n != batch.first);
        if let (true, Some(n)) = (gap, &mut self.notices) {
            if self.next.is_some_and(|next| batch.missed_from > next) {
                n.gap();
            }
            n.missed(&batch.missed, local.display_time);
        }
        if !batch.views.is_empty() {
            self.next = Some(batch.end());
        }
        let newest = batch.views.last().or(self.last.as_ref())?.clone();
        Some(self.present(&batch.views, gap, held, &newest, local, cameras))
    }

    /// One display frame against `view` alone, seen through `cameras`: the views published between this and the last
    /// call are never read, nor their flags, changes or retractions. For tests and for callers not yet on
    /// [`Presenter::frame_batch`].
    pub fn frame(&mut self, view: &Arc<FrameView>, local: &LocalPresentation, cameras: &[Camera]) -> PresentedFrame {
        let new = self.last.as_ref().is_none_or(|l| !Arc::ptr_eq(l, view));
        let views = if new { std::slice::from_ref(view) } else { &[] };
        self.present(views, false, false, view, local, cameras)
    }

    /// `held`: the frame draws the old world's last view while a new world's first is awaited, so it is counted as
    /// held, not as a display frame (its view only ages).
    fn present(
        &mut self,
        new: &[Arc<FrameView>],
        gap: bool,
        held: bool,
        newest: &Arc<FrameView>,
        local: &LocalPresentation,
        cameras: &[Camera],
    ) -> PresentedFrame {
        let now = local.display_time;
        if let Some(own) = self.own_hands.as_ref().map(|s| s.get())
            && own != self.display.settings().own_hands
        {
            self.own_hands_ended = Some((self.display.settings().own_hands, self.counters.run()));
            self.display.set_own_hands(own);
        }
        let volumes: Vec<_> = cameras.iter().map(Camera::volume).collect();
        let mut effects = std::mem::take(&mut self.world_stops);
        // The audio observer hears a new world as a gap: it drops what it held of the old one.
        #[cfg_attr(not(feature = "audio-trial"), allow(unused_variables))]
        let observer_gap = gap || std::mem::take(&mut self.world_changed);
        if gap {
            self.gaps += 1;
            self.display.gap();
            effects.extend(self.effects.gap(newest));
        }
        // The batch's earlier views arrive first; `frame` takes the newest.
        for v in new.iter().take(new.len().saturating_sub(1)) {
            self.display.take(v, now, &volumes);
        }
        // The own hands and their joints are drawn through this frame's drawn rig, when the caller resolved one
        // ([`Presenter::drawn_rig`]); else through the newest view's.
        let rig = self.drawn.take();
        self.display.set_drawn_rig(rig);
        let display = self.display.frame(FrameInput { view: newest, display_time: now, volumes: &volumes, local });
        // The white void's veil this frame (render.md 6), from this world's first frame drawn, or the closing fog's
        // where that is thicker. The old world drawn while the new one's first view is awaited stays in it.
        let reveal = match self.reveal {
            Some(secs) => {
                let secs = self.look.map_or(secs, |l| l.reveal_secs);
                let t = now.secs_since(*self.reveal_from.get_or_insert(now));
                if self.from_shut { veil_from_shut(t, secs) } else { veil_at(t, secs) }
            }
            None => self.environment.veil,
        };
        let veil = match &self.fog {
            Some(fog) => {
                let to_shut = fog.closing(self.current_world) || (held && self.veil > 1.0);
                let veil = reveal.max(self.closing.veil(to_shut, now));
                fog.drew(self.current_world, self.closing.is_shut());
                veil
            }
            None => reveal,
        };
        self.veil = veil;
        #[cfg(feature = "audio-trial")]
        if let Some(observe) = &mut self.audio_observer {
            observe(&display, newest, new, observer_gap, cameras, veil);
        }
        let taken = self.display.take_counters();
        if held {
            self.counters.held_for_swap(now);
        } else {
            self.counters.display_frame(now, &taken, &display, now);
        }
        // `take` also releases what is due; between arrivals, only the waits run. The gate runs on the drawn time, so
        // under Shown an effect waits for the frame that shows it.
        for v in new {
            if let Some(n) = &mut self.notices {
                n.observe(v, now);
            }
            effects.extend(self.effects.take(v, self.sim_rate_hz, display.t_draw));
        }
        if new.is_empty() {
            effects.extend(self.effects.due(display.t_draw));
        }
        self.last = Some(newest.clone());
        let notices = self.notices.as_mut().map(|n| n.lines(now)).unwrap_or_default();
        let own = self.own_looks.map(|f| f()).unwrap_or_default();
        let placed = self.placements.map(|f| f()).unwrap_or_default();
        self.keeper.set_edge(crate::edge::Edge::of(newest));
        let mut scene = self.keeper.picture(newest, &display, &own, &placed);
        let missed = std::mem::take(&mut self.keeper.missed);
        self.counters.looked_round(std::mem::take(&mut self.keeper.compared), missed);
        if missed > 0 {
            eprintln!(
                "the picture had {missed} objects wrong at view {:?}, a bug, please report it. {}",
                newest.frame,
                if self.keeper.off() {
                    "Keeping it is switched off for this session: large worlds will cost more"
                } else {
                    "It is built anew once"
                }
            );
        }
        if let Some(g) = (self.groups.as_ref())
            .filter(|(_, on)| on.load(std::sync::atomic::Ordering::Relaxed))
            .and_then(|(slot, _)| slot.at(newest.frame))
        {
            scene.tint_groups(&g);
        }
        if crate::markers::shown().load(std::sync::atomic::Ordering::Relaxed) {
            crate::markers::add(&mut scene, newest, Some(&display));
        }
        if let Some(a) = &mut self.avatars {
            let own = match cameras {
                [l, r] => crate::avatars::OwnFox::HeadHidden(crate::pose::WorldPose {
                    pos: l
                        .pose
                        .pos
                        .checked_add(pe_seams::Offset(
                            (crate::pose::offset_vec(r.pose.pos - l.pose.pos) * 0.5).to_array(),
                        ))
                        .unwrap_or(l.pose.pos),
                    rot: l.pose.rot,
                }),
                _ => crate::avatars::OwnFox::Hidden,
            };
            a.set_own_fingers(&local.hands);
            a.apply(&mut scene, newest, &display, own);
        }
        // After the foxes: a tracked hand's joints stand in for its hand sphere, so a hand drawn as the fox's (its sphere
        // gone, avatars.rs) gets no joints either, unless the debug view keeps the spheres.
        if self.display.settings().own_hands == OwnHands::LateLatched {
            crate::hands::draw_tracked_joints(&mut scene, newest, local, &rig.unwrap_or(newest.local_rig));
        }
        scene.environment = self.environment;
        if let Some(l) = &self.look {
            scene.environment = l.environment;
            // The fog is the sky's colour: the void's white, thinning to the world's own as the veil lifts.
            let white = veil.clamp(0.0, 1.0);
            for (own, void) in scene.environment.sky.iter_mut().zip(self.environment.sky) {
                *own += (void - *own) * white;
            }
        }
        scene.environment.veil = veil;
        // Where the views stop coming, the shaders stop with the things they are on.
        let ahead = display.t_draw.secs_since(newest.sim_time).min(display.span.max(0.0));
        scene.time = crate::scene::shader_time(newest.frame, ahead, self.sim_rate_hz);
        let status = self.status.as_ref().and_then(|s| s.get());
        PresentedFrame { scene, display, effects, notices, status }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::{DomainId, Frame, HostTime, Pos, RigTransform, ViewCounters};

    fn view(f: u64) -> Arc<FrameView> {
        Arc::new(FrameView {
            frame: Frame(f),
            domain: DomainId(0),
            sim_time: HostTime::from_millis(f as i64 * 16),
            final_frame: None,
            health: pe_seams::Health::Agreed,
            local_rig: RigTransform { pos: Pos::ORIGIN, rotation: [0.0, 0.0, 0.0, 1.0], scale: 1.0 },
            objects: Default::default(),
            effects: vec![],
            retracted: vec![],
            counters: ViewCounters::default(),
            changes: vec![],
            activations: Vec::new(),
            activations_retracted: Vec::new(),
            hits: Vec::new(),
            hits_from: None,
            unlisted_corrections: None,
            heads: Vec::new(),
            places: None,
        })
    }

    /// What the newest view says of the places around the player is in its picture, and nothing of an earlier one's.
    #[test]
    fn a_picture_goes_by_the_places_of_its_view() {
        let mut p = Presenter::new(DisplaySettings::default(), EffectSettings::default(), Environment::default(), 60);
        let me = Pos::at_chunk([3, 0, 0]).expect("a chunk");
        let places = pe_seams::ViewPlaces {
            ends: Default::default(),
            me,
            ranged: true,
            around: 4,
            cells: Arc::default(),
            with_place: Arc::default(),
        };
        let part = Arc::new(FrameView { places: Some(places), ..(*view(1)).clone() });
        let local = LocalPresentation { display_time: HostTime::from_millis(100), hands: [None, None] };
        let edge = p.frame(&part, &local, &[]).scene.edge;
        assert_eq!((edge.is_one, edge.me, edge.around), (true, me, 4));
        assert!(!p.frame(&view(2), &local, &[]).scene.edge.is_one);
    }

    #[test]
    fn the_slot_gives_the_newest_view() {
        let s = FrameSlot::new();
        assert!(s.newest().is_none());
        s.publish(view(1));
        s.publish(view(2));
        assert_eq!(s.newest().unwrap().frame, Frame(2));
    }

    /// (render.md 6.3) Players' shaders see the world's time: the same on every machine for the same moment of the world,
    /// whatever its clock says, moving on between two views, and standing still with the world.
    #[test]
    fn shaders_see_the_time_of_the_world() {
        let presenter = || {
            let display = DisplaySettings {
                drawn_time: DrawnTime::Present { l_max: Duration::from_millis(100) },
                ..DisplaySettings::default()
            };
            Presenter::new(display, EffectSettings::default(), Environment::default(), 60)
        };
        // Frame `f`, which began at `began` ms by the machine's own clock, drawn `after` ms later.
        let time = |p: &mut Presenter, f, began: i64, after: i64| {
            let v = Arc::new(FrameView { sim_time: HostTime::from_millis(began), ..(*view(f)).clone() });
            let at = LocalPresentation { display_time: HostTime::from_millis(began + after), hands: [None, None] };
            p.frame(&v, &at, &[]).scene.time
        };
        let near = |a: f32, b: f32| assert!((a - b).abs() < 1e-3, "{a} s, not {b} s");
        near(time(&mut presenter(), 90, 1_500, 0), 1.5);
        near(time(&mut presenter(), 90, 987_654_321, 0), 1.5);
        near(time(&mut presenter(), 90, 1_500, 10), 1.51);
        near(time(&mut presenter(), 3_600 * 60 + 90, 5_000, 0), 1.5);
        near(Scene::simulated(&view(90)).time, 1.5);
        let p = &mut presenter();
        near(time(p, 90, 1_500, 0), 1.5);
        // No further than anything else is drawn past the last view: 0.1 s and a picture's length.
        let stood = time(p, 90, 1_500, 5_000);
        assert!((1.6..1.7).contains(&stood), "{stood} s");
        assert_eq!(time(p, 90, 1_500, 9_000), stood, "it stands still with the world");
    }

    /// The white-void entry: the first frame drawn is all veil, which lifts over the reveal's length by the display
    /// clock, starting at that first frame, however late it comes; with no reveal set the environment's veil stays.
    #[test]
    fn the_veil_lifts_over_the_reveal_from_the_first_frame_drawn() {
        let mut p = Presenter::new(DisplaySettings::default(), EffectSettings::default(), Environment::default(), 60);
        let v = view(3);
        let at = |ms: i64| LocalPresentation { display_time: HostTime::from_millis(ms), hands: [None, None] };
        assert_eq!(p.frame(&v, &at(1_000), &[]).scene.environment.veil, 0.0, "no reveal: the environment's veil");
        p.set_reveal(Some(4.0));
        let veil = |p: &mut Presenter, ms| p.frame(&v, &at(ms), &[]).scene.environment.veil;
        assert_eq!(veil(&mut p, 7_000), 1.0, "the first frame is the white void");
        assert_eq!(veil(&mut p, 8_000), 1.0, "held white for the first second");
        assert!((veil(&mut p, 9_000) - 0.334_76).abs() < 1e-4, "then it falls fast");
        assert!(veil(&mut p, 10_000) < 0.1);
        assert_eq!(veil(&mut p, 11_000), 0.0);
        assert_eq!(veil(&mut p, 60_000), 0.0, "and stays lifted");
        assert_eq!(veil_at(0.0, 0.0), 0.0, "a zero-length reveal shows the world at once");
    }

    /// (Enter, render.md 6) The fog closes over the world drawn when it is asked to, stays shut while the next world's
    /// first view is awaited, and that world's reveal starts from it: no frame shows either world at the change. Called
    /// off, it recedes where it is.
    #[test]
    fn the_fog_closes_over_a_world_and_the_next_one_comes_out_of_it() {
        let mut p = Presenter::new(DisplaySettings::default(), EffectSettings::default(), Environment::default(), 60);
        let fog = Arc::new(crate::fog::Fog::default());
        p.set_reveal(Some(4.0));
        p.set_fog(fog.clone());
        let batch = |world, views: Vec<Arc<FrameView>>| Batch { views, world, ..Default::default() };
        let mut ms = 0;
        let mut draw = |p: &mut Presenter, b: &Batch| {
            ms += 11;
            let local = LocalPresentation { display_time: HostTime::from_millis(ms), hands: [None, None] };
            p.frame_batch(b, &local, &[]).expect("a view was drawn").scene.environment
        };
        let old = batch(1, Vec::new());
        assert_eq!(draw(&mut p, &batch(1, vec![view(3)])).veil, 1.0, "world 1's own reveal");
        while draw(&mut p, &old).veil > 0.0 {}
        // Called off half way: it recedes, no frame thicker than the one before.
        fog.close(1);
        let mut last = 0.0;
        for _ in 0..60 {
            let v = draw(&mut p, &old).veil;
            assert!(v >= last, "it closes in: {last} to {v}");
            last = v;
        }
        assert!(last > 0.3 && !fog.shut(1), "{last}");
        fog.open();
        for _ in 0..70 {
            let v = draw(&mut p, &old).veil;
            assert!(v <= last, "it recedes: {last} to {v}");
            last = v;
        }
        assert_eq!(last, 0.0);
        // Asked again, it shuts in its 1.5 s: under 1 % of a surface 0.2 m away is left.
        fog.close(1);
        let mut frames = 0;
        while !fog.shut(1) {
            draw(&mut p, &old);
            frames += 1;
            assert!(frames < 200, "it never shut");
        }
        assert!((130..=140).contains(&frames), "{frames} frames of 11 ms");
        let e = draw(&mut p, &old);
        assert_eq!(e.veil, 2.0);
        assert!((-(e.drawn_fog_density() * 0.2f32).powi(2)).exp() < 0.01);
        // World 2 begins: its first view is awaited in shut fog, and its reveal goes on from there.
        for _ in 0..100 {
            assert_eq!(draw(&mut p, &batch(2, Vec::new())).veil, 2.0, "no frame shows the old world again");
        }
        assert_eq!(draw(&mut p, &batch(2, vec![view(1)])).veil, 2.0, "world 2's first frame");
        last = 2.0;
        let mut t = 0.0;
        while t < 4.0 {
            t += 0.011;
            let v = draw(&mut p, &batch(2, Vec::new())).veil;
            assert!(v <= last, "it lifts");
            if t > 1.0 {
                assert!((v - veil_at(t, 4.0)).abs() < 1e-3, "from the hold's end, the reveal as it always is ({t} s)");
            }
            last = v;
        }
        assert_eq!(last, 0.0);
    }

    /// World sound follows the reveal (steam-audio-trial.md, "World sound"): the audio observer is given exactly the
    /// veil the frame draws, frame by frame, through the hold and the ease.
    #[cfg(feature = "audio-trial")]
    #[test]
    fn the_audio_observer_hears_the_veil_the_frame_draws() {
        let mut p = Presenter::new(DisplaySettings::default(), EffectSettings::default(), Environment::default(), 60);
        let heard = Arc::new(std::sync::atomic::AtomicU32::new(u32::MAX));
        let h = heard.clone();
        p.set_audio_observer(Box::new(move |_, _, _, _, _, veil| {
            h.store(veil.to_bits(), std::sync::atomic::Ordering::Relaxed)
        }));
        p.set_reveal(Some(4.0));
        let v = view(3);
        for ms in [7_000, 8_000, 8_500, 9_000, 10_000, 11_000, 12_000] {
            let local = LocalPresentation { display_time: HostTime::from_millis(ms), hands: [None, None] };
            let drawn = p.frame(&v, &local, &[]).scene.environment.veil;
            assert_eq!(f32::from_bits(heard.load(std::sync::atomic::Ordering::Relaxed)), drawn, "at {ms} ms");
        }
    }

    /// The reveal's curve (the user's choice, after VRChat's): white held for the first quarter, then an exponential
    /// ease-out whose time constant is a quarter of the reveal, ending after three time constants, scaled to reach
    /// exactly 0. For 4 s: a 1 s hold, tau 1 s, done at 4 s. Continuous at the hold's end, never rising, and 0 from the
    /// end on.
    #[test]
    fn the_veil_holds_white_then_eases_out_exponentially() {
        let curve = |t: f64| ((-(t - 1.0)).exp() - (-3.0f64).exp()) / (1.0 - (-3.0f64).exp());
        for t in [0.0, 0.5, 0.999, 1.0] {
            assert_eq!(veil_at(t, 4.0), 1.0, "held at {t} s");
        }
        for t in [1.25, 1.5, 2.0, 2.5, 3.0, 3.5, 3.9] {
            assert!((veil_at(t, 4.0) as f64 - curve(t)).abs() < 1e-6, "at {t} s: {} vs {}", veil_at(t, 4.0), curve(t));
        }
        assert!((veil_at(2.0, 4.0) - 0.334_76).abs() < 1e-4, "one tau into the ease, about a third is left");
        for t in [4.0, 4.5, 100.0] {
            assert_eq!(veil_at(t, 4.0), 0.0, "lifted at {t} s");
        }
        assert_eq!(veil_at(-1.0, 4.0), 1.0, "before the first frame: white");
        // It scales with the reveal's length: the same shape at twice the time.
        assert_eq!(veil_at(1.9, 8.0), 1.0);
        assert!((veil_at(4.0, 8.0) - veil_at(2.0, 4.0)).abs() < 1e-6);
        // Monotone, and continuous at the hold's end: no step larger than the fastest slope allows.
        let mut last = 1.0f32;
        for i in 0..=4_000 {
            let v = veil_at(i as f64 * 1e-3, 4.0);
            assert!(v <= last, "rises at {i} ms");
            assert!(last - v < 1.1e-3 * 1.06, "jumps at {i} ms: {last} -> {v}");
            last = v;
        }
    }

    #[test]
    fn a_view_is_taken_once_however_many_display_frames_draw_it() {
        let mut p = Presenter::new(DisplaySettings::default(), EffectSettings::default(), Environment::default(), 60);
        let v = view(3);
        let local = LocalPresentation { display_time: HostTime::from_millis(50), hands: [None, None] };
        for _ in 0..3 {
            p.frame(&v, &local, &[]);
        }
        let run = p.counters().run();
        assert_eq!(run.display.views_taken, 1);
        assert_eq!(run.display.display_frames, 3);
        assert_eq!(run.view_age_ms.count, 3);
    }

    /// The status line: shown while its holder has one up.
    #[test]
    fn presented_frames_carry_the_status_line_while_it_is_up() {
        let mut p = Presenter::new(DisplaySettings::default(), EffectSettings::default(), Environment::default(), 60);
        let local = LocalPresentation { display_time: HostTime(0), hands: [None, None] };
        assert_eq!(p.frame(&view(1), &local, &[]).status, None, "no status line set");
        let status = Arc::new(StatusLine::default());
        p.set_status(status.clone());
        assert_eq!(p.frame(&view(2), &local, &[]).status, None, "set, but nothing up");
        status.set(Some("Joining: catching up…".into()));
        assert_eq!(p.frame(&view(3), &local, &[]).status.as_deref(), Some("Joining: catching up…"));
        status.set(None);
        assert_eq!(p.frame(&view(4), &local, &[]).status, None, "taken down");
    }

    /// The group tint: on, a view is tinted with the groups read at its own frame, and a view whose frame has none is
    /// drawn as it is; off, nothing is tinted.
    #[test]
    fn the_group_tint_uses_only_the_view_s_own_frame_and_only_while_on() {
        use pe_seams::{ObjectClass, PhysicsGroup, PhysicsGroups, Shape, ViewFlags, ViewObject};
        static ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let ball = pe_seams::ObjectId::from_u128(7);
        let with_ball = |f: u64| {
            let mut v = (*view(f)).clone();
            v.objects.put(ViewObject {
                id: ball,
                class: ObjectClass::World,
                pos: Pos::ORIGIN,
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0; 3],
                linear_velocity: [0.0; 3],
                angular_velocity: [0.0; 3],
                shape: Some(Shape::Sphere { radius: 0.2 }),
                light: None,
                sound: None,
                drawn: Some(pe_seams::Drawn::plain(Shape::Sphere { radius: 0.2 }, 0.2)),
                face: None,
                file: None,
                radius: 0.2,
                hand_of: None,
                body_of: None,
                held_by: None,
                grip: None,
                fingers: None,
                flags: ViewFlags::default(),
                version: None,
            });
            Arc::new(v)
        };
        let mut p = Presenter::new(DisplaySettings::default(), EffectSettings::default(), Environment::default(), 60);
        let slot = Arc::new(crate::groups::GroupSlot::default());
        p.groups = Some((slot.clone(), &ON));
        slot.push(PhysicsGroups {
            frame: Frame(3),
            groups: vec![PhysicsGroup { members: vec![ball], asleep: false }],
            statics: vec![],
        });
        let local = LocalPresentation { display_time: HostTime::from_millis(50), hands: [None, None] };
        let tinted = crate::groups::group_color(ball, false);
        let rgb = |f: &PresentedFrame| f.scene.flat().items[0].appearance.base_color[..3].to_vec();
        assert_ne!(rgb(&p.frame(&with_ball(3), &local, &[])), tinted, "off");
        ON.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(rgb(&p.frame(&with_ball(3), &local, &[])), tinted, "on, the view's frame");
        assert_ne!(rgb(&p.frame(&with_ball(4), &local, &[])), tinted, "no groups read at frame 4");
    }

    /// 1.10's `draw latched|simulated`: a switch another thread sets reaches the display layer at the next frame, and
    /// back again; without a switch the setting stays as built.
    #[test]
    fn the_own_hands_switch_reaches_the_display_layer_at_the_next_frame() {
        let mut p = Presenter::new(DisplaySettings::default(), EffectSettings::default(), Environment::default(), 60);
        let local = LocalPresentation { display_time: HostTime(0), hands: [None, None] };
        p.frame(&view(1), &local, &[]);
        assert_eq!(p.display().settings().own_hands, OwnHands::LateLatched, "the default, with no switch");
        let switch = Arc::new(OwnHandsSwitch::new(OwnHands::LateLatched));
        p.set_own_hands_switch(switch.clone());
        switch.set(OwnHands::Simulated);
        assert_eq!(p.display().settings().own_hands, OwnHands::LateLatched, "not before a frame");
        p.frame(&view(2), &local, &[]);
        assert_eq!(p.display().settings().own_hands, OwnHands::Simulated);
        let (ended, run) = p.take_own_hands_window().expect("a window at the switch");
        assert_eq!(ended, OwnHands::LateLatched, "the mode the switch ended");
        assert_eq!(run.display.display_frames, 1, "the run until the switch: frame 1 only");
        assert!(p.take_own_hands_window().is_none(), "taken once");
        switch.set(OwnHands::LateLatched);
        p.frame(&view(3), &local, &[]);
        assert_eq!(p.display().settings().own_hands, OwnHands::LateLatched, "and back");
        assert_eq!(p.take_own_hands_window().map(|w| w.0), Some(OwnHands::Simulated));
    }

    /// Notices: each new view's `changes` feed them once, and every presented frame carries the lines.
    #[test]
    fn presented_frames_carry_the_notices() {
        use crate::notices::NoticeSettings;
        use pe_seams::{Class, EntryRef, Hash, MemberKey, Outcome, Reason, StepRecord};
        let me = MemberKey([1; 32]);
        let mut p = Presenter::new(DisplaySettings::default(), EffectSettings::default(), Environment::default(), 60);
        let local = LocalPresentation { display_time: HostTime::from_millis(50), hands: [None, None] };
        assert!(p.frame(&view(1), &local, &[]).notices.is_empty(), "no notices set");
        p.set_notices(Notices::new(NoticeSettings::default(), me, 60));
        let mut v = (*view(4)).clone();
        v.final_frame = Some(Frame(4));
        v.changes = vec![StepRecord {
            entry: EntryRef(Hash([9; 32])),
            author: me,
            class: Class::Input,
            frame: Frame(3),
            outcome: Outcome::Refused { op: None, reason: Reason::OutOfReach },
            corrected: false,
        }];
        let v = Arc::new(v);
        for _ in 0..3 {
            let f = p.frame(&v, &local, &[]);
            assert_eq!(f.notices.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["Out of reach."]);
        }
        assert_eq!(p.notices_mut().unwrap().told_total(), 1, "the view was read once");
    }

    /// The slot keeps every view since the last take, in order and numbered, and about 250 ms of them at most.
    #[test]
    fn the_slot_hands_over_every_view_since_the_last_take() {
        let s = FrameSlot::new();
        assert!(s.take().views.is_empty());
        for f in 1..=3 {
            s.publish(view(f));
        }
        let b = s.take();
        assert_eq!((b.first, b.views.iter().map(|v| v.frame.0).collect::<Vec<_>>()), (0, vec![1, 2, 3]));
        assert!(s.take().views.is_empty() && s.take().first == 3, "taken once");
        // A re-publication of one frame is a view of its own.
        s.publish(view(3));
        s.publish(view(4));
        assert_eq!(s.take().views.iter().map(|v| v.frame.0).collect::<Vec<_>>(), [3, 4]);
        // A reader away for 1 s (62 views at 16 ms): only the last 250 ms stay, and the numbers show the hole.
        for f in 5..=66 {
            s.publish(view(f));
        }
        let b = s.take();
        assert_eq!(b.end(), 67);
        assert!(b.first > 5, "the oldest went");
        let span = b.views.last().unwrap().sim_time.0 - b.views[0].sim_time.0;
        assert!(span <= SLOT_SPAN.as_nanos() as i64, "{span} ns kept");
        assert_eq!(b.views.len(), 16, "250 ms at 16 ms a view, both ends included");
    }

    /// Notices and the gap: every view of a batch feeds the notices, so a refusal in a view the newest replaced is
    /// told; so is one that was pending as the reader stalled past the slot's span, once.
    #[test]
    fn a_batch_feeds_every_view_and_a_hole_is_a_gap() {
        use crate::notices::NoticeSettings;
        use pe_seams::{Class, EntryRef, Hash, MemberKey, Outcome, Reason, StepRecord};
        let me = MemberKey([1; 32]);
        let refused = |e: u8, f: u64| StepRecord {
            entry: EntryRef(Hash([e; 32])),
            author: me,
            class: Class::Input,
            frame: Frame(f),
            outcome: Outcome::Refused { op: None, reason: Reason::OutOfReach },
            corrected: false,
        };
        let with = |f: u64, fin: Option<u64>, changes: Vec<StepRecord>| {
            let mut v = (*view(f)).clone();
            v.final_frame = fin.map(Frame);
            v.changes = changes;
            Arc::new(v)
        };
        let mut p = Presenter::new(DisplaySettings::default(), EffectSettings::default(), Environment::default(), 60);
        p.set_notices(Notices::new(NoticeSettings::default(), me, 60));
        let local = LocalPresentation { display_time: HostTime::from_millis(100), hands: [None, None] };
        let slot = FrameSlot::new();
        assert!(p.frame_batch(&slot.take(), &local, &[]).is_none(), "nothing yet");
        // The refusal rides on view 2, which view 3 replaces before the frame; it is final at view 3.
        slot.publish(with(1, None, vec![]));
        slot.publish(with(2, None, vec![refused(7, 2)]));
        slot.publish(with(3, Some(3), vec![]));
        let f = p.frame_batch(&slot.take(), &local, &[]).expect("a frame");
        assert_eq!(f.notices.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["Out of reach."]);
        assert_eq!(p.gaps(), 0);
        // An empty batch draws the last view again.
        assert!(p.frame_batch(&slot.take(), &local, &[]).is_some());
        // Refused at view 4, not yet final; then the reader stalls past the slot's span: a gap.
        slot.publish(with(4, Some(3), vec![refused(8, 4)]));
        p.frame_batch(&slot.take(), &local, &[]);
        for f in 5..=40 {
            slot.publish(with(f, Some(f), vec![]));
        }
        let f = p.frame_batch(&slot.take(), &local, &[]).expect("a frame");
        assert_eq!(p.gaps(), 1);
        let notices = p.notices_mut().unwrap();
        assert_eq!((notices.dropped_at_gaps(), notices.told_total()), (0, 2));
        assert_eq!(f.notices.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["Out of reach. (×2)"]);
    }

    /// What the lost views say of the player's entries is told once each, as it was decided last. After a stall longer
    /// than their records are kept, what was pending before it goes untold, and the later ones are told.
    #[test]
    fn the_verdicts_of_lost_views_are_told_once_and_as_last_decided() {
        use crate::notices::NoticeSettings;
        use pe_seams::{Class, EntryRef, Hash, MemberKey, Outcome, Reason, VoidReason};
        let me = MemberKey([1; 32]);
        let record = |e: u8, f: u64, outcome: Outcome| StepRecord {
            entry: EntryRef(Hash([e; 32])),
            author: me,
            class: Class::Input,
            frame: Frame(f),
            outcome,
            corrected: false,
        };
        let refused = |e, f, reason| record(e, f, Outcome::Refused { op: None, reason });
        let done = Outcome::Applied { created: vec![], overwrote: vec![], notes: vec![], inverse: None };
        let applied = |e, f| record(e, f, done.clone());
        let undone = |e, f| record(e, f, Outcome::Dropped { reason: VoidReason::Fork });
        let slot = FrameSlot::new();
        let publish = |f: u64, fin: u64, changes: Vec<StepRecord>| {
            let mut v = (*view(f)).clone();
            v.final_frame = Some(Frame(fin));
            v.changes = changes;
            slot.publish(Arc::new(v));
        };
        let mut p = Presenter::new(DisplaySettings::default(), EffectSettings::default(), Environment::default(), 60);
        p.set_notices(Notices::new(NoticeSettings::default(), me, 60));
        let mut frame = |ms: i64| -> (Vec<String>, u64, u64) {
            let local = LocalPresentation { display_time: HostTime::from_millis(ms), hands: [None, None] };
            let lines = p.frame_batch(&slot.take(), &local, &[]).expect("a frame").notices;
            let n = p.notices_mut().unwrap();
            (lines.into_iter().map(|l| l.text).collect(), n.told_total(), n.dropped_at_gaps())
        };
        const UNDONE: &str = "An action of yours was undone.";
        // Before the stall: one refused for good and told, two refused but not final.
        publish(1, 0, vec![refused(1, 1, Reason::Supports)]);
        let (reach, limit) = (Reason::OutOfReach, Reason::TooManyClaims { limit: 2 });
        publish(9, 5, vec![refused(2, 9, limit.clone()), refused(3, 9, reach.clone())]);
        assert_eq!(frame(100), (vec!["You can't pick up what you're standing on.".to_string()], 1, 0));
        // In it: the told one is undone; the second applied after all; the third is refused again. A new one is
        // refused, then undone; another is refused.
        publish(10, 5, vec![undone(1, 1), applied(2, 9)]);
        publish(11, 5, vec![refused(3, 9, reach.clone()), refused(4, 11, limit.clone()), refused(5, 11, limit)]);
        publish(12, 5, vec![undone(4, 11)]);
        for f in 13..=60 {
            publish(f, 40, vec![]);
        }
        let lines =
            [format!("{UNDONE} (×2)"), "Out of reach.".to_string(), "You can hold 2 things at once.".to_string()];
        assert_eq!(frame(200), (lines.to_vec(), 4, 0));
        publish(61, 60, vec![]);
        assert_eq!(frame(210), (lines.to_vec(), 4, 0), "nothing twice");
        // Pending as a stall of 8 s begins, whose first seconds aren't kept: it applied in them.
        publish(62, 60, vec![refused(6, 62, reach.clone())]);
        frame(220);
        publish(63, 60, vec![applied(6, 62)]);
        for f in 64..=500 {
            publish(f, f, vec![]);
        }
        publish(501, 500, vec![refused(7, 500, reach)]);
        for f in 502..=560 {
            publish(f, f, vec![]);
        }
        assert_eq!(frame(8_300), (vec!["Out of reach.".to_string()], 5, 1));
    }

    /// Another reader took views in between (a handoff between the window and the XR thread): a gap too.
    #[test]
    fn views_taken_by_another_reader_make_a_gap() {
        let mut a = Presenter::new(DisplaySettings::default(), EffectSettings::default(), Environment::default(), 60);
        let mut b = Presenter::new(DisplaySettings::default(), EffectSettings::default(), Environment::default(), 60);
        let local = LocalPresentation { display_time: HostTime::from_millis(100), hands: [None, None] };
        let slot = FrameSlot::new();
        slot.publish(view(1));
        a.frame_batch(&slot.take(), &local, &[]);
        slot.publish(view(2));
        b.frame_batch(&slot.take(), &local, &[]);
        assert_eq!(b.gaps(), 0, "a new reader starts fresh");
        slot.publish(view(3));
        a.frame_batch(&slot.take(), &local, &[]);
        assert_eq!(a.gaps(), 1, "view 2 went to the other reader");
    }
}
