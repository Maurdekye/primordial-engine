//! The display layer (render.md 8; divergence.md 8, D1-D8): where each object is drawn between frame views.
//!
//! - **D1, two poses.** The simulated pose comes from S5; resolved to the drawn time (X8) it is the *target*. The
//!   drawn pose is the target composed with a correction offset that decays to zero. The simulation never reads it.
//! - **D2, an offset only from a change of prediction.** When a new frame view arrives, each object's old
//!   prediction and new prediction are both resolved to this display frame's `t_draw` (review M3). Their difference
//!   becomes a new blend component, so the drawn pose never moves at the instant a view arrives, and steady motion
//!   gets no offset at all. Components decay independently, each by a monotone smoothstep, so a further correction
//!   mid-blend never jumps, and the drawn pose reaches the target within one blend time of the last correction.
//! - **D3, by size and by view;** the cue (outline and ghost) marks only an in-view correction above `E_cue` that a
//!   rollback deeper than [`CUE_MIN_ROLLBACK`] caused; any other correction just blends to its place, uncued (user
//!   ruling, 2026-11-26: the cue showed whenever the other player started, stopped, turned or touched
//!   anything).
//! - **D4, never correct what the player holds:** the own hands and held objects get no offset, ever.
//! - **D5:** remote hands blend like any object.
//! - **D7:** a hold that ends by a lost race blends out of the hand, cued only under D3's rule.
//!
//! One-shot effects (D6) are in [`crate::effects`]. The capture bypasses this layer: it draws simulated poses.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use glam::{DQuat, DVec3};
use pe_seams::{
    EffectKind, Frame, FrameView, Hand, HostTime, MemberKey, ObjectId, Pos, RigTransform, ViewFlags, ViewHas,
    ViewObject, ViewObjects,
};

use crate::camera::ViewVolume;
use crate::drawn_time::{DrawnTime, extrapolate, resolve_from, resolve_head};
use crate::near::Near;
use crate::pose::{WorldPose, angle_of, offset_vec, rig_to_world};
use crate::{DisplayHand, LocalPresentation};

/// How many frame views the layer keeps for interpolation (X8 (b)). At 60 Hz, 8 views reach 117 ms back.
const HISTORY: usize = 8;
/// An object is in contact with an own hand when its centre is within the two radii plus this, m (the gap at contact).
const CONTACT_MARGIN: f64 = 0.02;
/// A change of prediction below this is float error, not an offset: 1 µm, 1 µrad.
const TOL_POS: f64 = 1e-6;
const TOL_ANG: f64 = 1e-6;
/// The shallowest rollback whose corrections carry the cue (D3): half a second of simulated time, strictly deeper
/// (user ruling: "only ... on rollbacks of more than half a second or so. otherwise remove the effect
/// entirely"). A view's depth is its `counters.deepest_rollback`, in frames, times the frame period between views.
pub const CUE_MIN_ROLLBACK: Duration = Duration::from_millis(500);
/// The frame period assumed before two views have shown one: 60 Hz.
const DEFAULT_FRAME_SECS: f64 = 1.0 / 60.0;
/// At most this many live blend components per object; past it the two oldest merge into one.
const MAX_COMPONENTS: usize = 12;

/// Where the own hands are drawn (D4; xr.md 5.6, X1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OwnHands {
    /// At the late-latched pose (`LocalPresentation::hands`); a held object at that pose times its grip offset.
    #[default]
    LateLatched,
    /// Where simulated (the other setting).
    Simulated,
}

/// Where the own hands are drawn, switchable while the presenter runs (the pull-ahead plan's 1.10: pe-app's console
/// `draw latched|simulated`, for the headset test's hand-feel comparison). Another thread sets it; the presenter reads
/// it once a frame ([`crate::present::Presenter::set_own_hands_switch`]).
#[derive(Debug, Default)]
pub struct OwnHandsSwitch(AtomicU8);

impl OwnHandsSwitch {
    pub fn new(own: OwnHands) -> OwnHandsSwitch {
        let s = OwnHandsSwitch::default();
        s.set(own);
        s
    }

    pub fn set(&self, own: OwnHands) {
        self.0.store(u8::from(own == OwnHands::Simulated), Ordering::Relaxed);
    }

    pub fn get(&self) -> OwnHands {
        if self.0.load(Ordering::Relaxed) == 1 { OwnHands::Simulated } else { OwnHands::LateLatched }
    }
}

/// The controls of render.md 8 ("controls that bite"): each switches off one protection, so a test can show the
/// counter that guards it rises. Never off in a shipped build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Controls {
    /// Blend corrections. Off: every correction snaps (`snaps_in_view` must rise).
    pub blend: bool,
    /// Attach the cue. Off: `cueless_large_corrections` must rise.
    pub cue: bool,
    /// Treat the own hands and held objects like any object (`own_error` must go non-zero).
    pub correct_own: bool,
}

impl Default for Controls {
    fn default() -> Self {
        Controls { blend: true, cue: true, correct_own: false }
    }
}

/// The display layer's numbers (render.md 8). The [I] values are starting values, tuned at the headset test.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplaySettings {
    pub drawn_time: DrawnTime,
    pub own_hands: OwnHands,
    /// `E_small`: 5 cm or 10° [I].
    pub e_small: f64,
    pub a_small: f64,
    /// `E_snap`: 1 m or 90°.
    pub e_snap: f64,
    pub a_snap: f64,
    /// `E_cue`: a hand's width, 10 cm [R].
    pub e_cue: f64,
    /// `T_blend`, 100 ms; `T_fast`, 40 ms (in view, above `E_snap`).
    pub t_blend: Duration,
    pub t_fast: Duration,
    /// The cue's length (R6): a 250 ms fading outline, plus a ghost at the pose the object left.
    pub t_cue: Duration,
    /// The ghost's opacity at its start; it fades with the outline.
    pub ghost_alpha: f32,
    /// Only corrections from a rollback deeper than this carry the cue ([`CUE_MIN_ROLLBACK`]). Zero cues every one
    /// above `E_cue`, the rule before 2026-11-26, which the ball-pit grid keeps checking the cue's coverage with.
    pub cue_min_rollback: Duration,
    pub controls: Controls,
}

impl Default for DisplaySettings {
    fn default() -> Self {
        DisplaySettings {
            drawn_time: DrawnTime::default(),
            own_hands: OwnHands::default(),
            e_small: 0.05,
            a_small: 10f64.to_radians(),
            e_snap: 1.0,
            a_snap: 90f64.to_radians(),
            e_cue: 0.10,
            t_blend: Duration::from_millis(100),
            t_fast: Duration::from_millis(40),
            t_cue: Duration::from_millis(250),
            ghost_alpha: 0.35,
            cue_min_rollback: CUE_MIN_ROLLBACK,
            controls: Controls::default(),
        }
    }
}

/// The cue on one drawn object (D3, R6).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cue {
    /// The outline's opacity, 1 at the correction, fading linearly to 0 over `t_cue`.
    pub outline: f32,
    /// A faint copy at the pose the object left, fading with the outline.
    pub ghost: WorldPose,
    pub ghost_alpha: f32,
}

/// One object as drawn this display frame.
#[derive(Clone, Debug, PartialEq)]
pub struct DrawnObject {
    pub id: ObjectId,
    pub pose: WorldPose,
    /// The target pose (the simulated pose at `t_draw`), for counters and tests.
    pub target: WorldPose,
    pub cue: Option<Cue>,
}

/// Another player's head as drawn this display frame (locomotion L4b): the view's head for `member` at `t_draw`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrawnHead {
    pub member: MemberKey,
    pub pose: WorldPose,
}

/// The display layer's counters (render.md 13; divergence.md 7). Cumulative; the caller reads and resets.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DisplayCounters {
    /// Changes of prediction on objects S5 marked `CORRECTED` (the `corrections_per_min` count).
    pub corrections: u64,
    /// Changes of prediction on objects S5 did not mark: extrapolation misses under X8 (a).
    pub extrapolation_misses: u64,
    /// The largest and the summed extrapolation miss, in metres (`extrapolation_error`).
    pub extrapolation_error_max: f64,
    pub extrapolation_error_sum: f64,
    /// Holds that ended (released, thrown, or lost). Those the player's own `Release` ended are hand-offs, below; the
    /// rest leave the hand as corrections (D7).
    pub hold_ends: u64,
    /// D4's hand-offs: holds the local player's own `Release` ended (`RELEASED_LOCAL`, not `CORRECTED`). Never counted
    /// as corrections, never cued, never blended: the object goes straight to its simulated pose.
    pub hand_offs: u64,
    /// The largest and the summed hand-off gap, in metres: how far the object's first free drawn pose was from where
    /// the hand would have drawn it at that moment. About the display lead × the hand's speed while the world is drawn
    /// at a different time from the hands (VR's Present), one display frame's motion or less on one clock.
    pub hand_off_gap_max: f64,
    pub hand_off_gap_sum: f64,
    /// Under Shown: display frames drawn past the newest frame view (the frame's lead exceeded the simulation's), each
    /// object moved from that view by its velocity; and the most a drawn time was past it, in seconds.
    pub drawn_past_newest: u64,
    pub drawn_past_newest_max: f64,
    /// Corrections shown in view with no blend at all (must stay 0 while blending is on).
    pub snaps_in_view: u64,
    /// Out-of-view corrections above `E_snap`, which jump by design.
    pub jumps_out_of_view: u64,
    pub cues: u64,
    /// In-view corrections above `E_cue` (or a hold lost, D7) that weren't cued because their rollback was no deeper
    /// than `cue_min_rollback`: blended to their place with no outline and no ghost (D3).
    pub cues_withheld: u64,
    /// In-view corrections above `E_cue` from a rollback deeper than `cue_min_rollback` with no cue: must be 0.
    pub cueless_large_corrections: u64,
    /// The largest offset ever applied to an own hand or a held object, in metres (or radians at the bounding
    /// radius): must be exactly 0.
    pub own_error: f64,
    /// Drawn against target, objects in view that aren't at rest: the largest, and the sum and count for a mean.
    pub visible_error_max: f64,
    pub visible_error_sum: f64,
    pub visible_samples: u64,
    /// Display frames, and frame views taken.
    pub display_frames: u64,
    pub views_taken: u64,
    /// Views that followed a gap: the views before them were lost, so every object blended from its drawn pose.
    pub gaps: u64,
    /// First contacts of an object with an own hand (its centre within the two radii plus 2 cm in a frame view), and
    /// the gap then between the drawn object and the drawn hand's sphere: centre distance minus both radii, m. The
    /// sphere is the simulation's hand (`HAND_RADIUS` at the view's scale), whatever the hand is drawn as. Below
    /// zero, the hand the player saw was already inside the object when the simulation first touched it
    /// (@coordinator-opus). Views that arrive at or within a gap don't update contacts: a contact that
    /// starts there counts at the next ordinary arrival, and one that starts and ends there isn't counted.
    pub own_contacts: u64,
    pub own_contact_gap_sum: f64,
    pub own_contact_gap_min: Option<f64>,
    pub own_contact_gap_max: Option<f64>,
}

#[derive(Clone, Copy, Debug)]
struct Component {
    d_pos: DVec3,
    d_rot: DQuat,
    start: HostTime,
    dur: Duration,
}

impl Component {
    /// The share of the component still applied at `now`: 1 at its start, 0 after `dur`, a monotone smoothstep.
    fn remaining(&self, now: HostTime) -> f64 {
        let d = self.dur.as_secs_f64();
        if d <= 0.0 {
            return 0.0;
        }
        let u = (now.secs_since(self.start) / d).clamp(0.0, 1.0);
        1.0 - u * u * (3.0 - 2.0 * u)
    }

    fn done(&self, now: HostTime) -> bool {
        now.secs_since(self.start) >= self.dur.as_secs_f64()
    }
}

#[derive(Clone, Copy, Debug)]
struct CueState {
    start: HostTime,
    ghost: WorldPose,
}

/// A correction under X8 (b), waiting until the drawn time reaches the corrected view (see `frame`).
#[derive(Clone, Debug)]
struct Pending {
    frame: Frame,
    at: HostTime,
    /// The object in the view before the corrected one, and that view's time: the old timeline, continued by its
    /// velocity, is the prediction the correction replaces.
    base: ViewObject,
    base_time: HostTime,
    /// The corrected view's rollback went deeper than `cue_min_rollback` (D3).
    deep: bool,
}

#[derive(Clone, Debug, Default)]
struct ObjState {
    components: Vec<Component>,
    cue: Option<CueState>,
    /// Held by, or a hand of, the local player in the newest view.
    own: bool,
    last_drawn: Option<WorldPose>,
    pending: Vec<Pending>,
    /// A first contact with an own hand that `frame` has yet to measure. An object the next `frame` doesn't draw keeps
    /// it, and is measured when it is next drawn, at that pose: rare, and accepted (@shader-reviewer's nit on 197fc122).
    contact_new: bool,
    /// The newest view in which it differed from the view before ([`DisplayLayer::taken`]).
    changed: u64,
    /// While held by an own hand and drawn there (D4): that hand and the object's grip offset in it, as last drawn.
    grip: Option<(ObjectId, DVec3)>,
    /// The local player's own `Release` ended the hold in the newest view (D4's hand-off): `frame` measures the gap,
    /// against where the hand would have drawn it now.
    hand_off: bool,
}

impl ObjState {
    /// Whether nothing moves or changes how `o` is drawn from here on, while its views stay as they are.
    fn rests(&self, o: &ViewObject) -> bool {
        self.components.is_empty()
            && self.cue.is_none()
            && self.pending.is_empty()
            && !(self.own || self.contact_new || self.hand_off)
            && !is_own(o)
            && o.linear_velocity == [0.0; 3]
            && o.angular_velocity == [0.0; 3]
    }

    fn offset(&self, now: HostTime) -> (DVec3, DQuat) {
        let mut p = DVec3::ZERO;
        let mut q = DQuat::IDENTITY;
        for c in &self.components {
            let r = c.remaining(now);
            p += c.d_pos * r;
            // Oldest outermost, newest innermost (review M1): a new component d = T_old·T_new⁻¹ goes right of
            // the rotation already applied, so Q_old·d·T_new = Q_old·T_old and nothing turns at arrival.
            q *= DQuat::IDENTITY.slerp(c.d_rot, r);
        }
        (p, q.normalize())
    }
}

fn apply(target: WorldPose, (p, q): (DVec3, DQuat)) -> WorldPose {
    target.moved(p).with_rot((q * target.rot).normalize())
}

/// The display layer's state, on the render thread. It survives a lost GPU context (render.md 4).
pub struct DisplayLayer {
    settings: DisplaySettings,
    /// Oldest first.
    history: VecDeque<Arc<FrameView>>,
    /// The views taken into the history so far: the newest one's number.
    taken: u64,
    /// The objects that aren't at rest: whatever changed within the history, but for what came and lies still, and whatever
    /// moves, is blended or cued, or is the local player's. Every other object has no state here and is drawn where the
    /// newest view has it, so a frame costs what is in here and a view what changed in it, however many objects rest
    /// (Isolation Invariance).
    objects: BTreeMap<ObjectId, ObjState>,
    /// Every object keeps its state ([`DisplayLayer::let_none_rest`]).
    none_rest: bool,
    /// Where the newest view's objects are, and which of them an own hand touches there.
    near: Near,
    touched: BTreeSet<ObjectId>,
    /// Under (b): per object, the old timeline's pose at a corrected view, used in place of that view's pose.
    substitutes: BTreeMap<(ObjectId, Frame), WorldPose>,
    counters: DisplayCounters,
    /// The next view follows a gap (see [`DisplayLayer::gap`]).
    gap: bool,
    /// A gap's batch is arriving: the drawn poses to blend from (and whether each was own), closed by `frame`.
    gap_open: bool,
    gap_drawn: BTreeMap<ObjectId, (WorldPose, bool)>,
    /// A view of the open gap's batch rolled back deeper than `cue_min_rollback` (D3): the gap's blend is cued.
    gap_deep: bool,
    /// The simulated time per frame, measured between the newest two views that differ in frame (D3's depth).
    frame_secs: f64,
    /// The last display frame's time, and the newest [`PERIOD_SAMPLES`] intervals between display frames, ns: the
    /// measured display period that Present's cap adds (render.md 7).
    last_display: Option<HostTime>,
    periods: VecDeque<i64>,
    /// Their median, clamped ([`DisplayLayer::display_period`]): computed once a display frame in `measure`, since
    /// every resolve reads it (@shader-reviewer's Low on 197fc122).
    period: Duration,
    /// The local rig at this display frame's drawn time (crate::rig, locomotion L4c), when the caller resolved one:
    /// the own hands are drawn through it. Else the newest view's.
    drawn_rig: Option<RigTransform>,
}

/// How many display intervals the measured period is the median of: a median of 15 shrugs off a first frame and up
/// to 7 hitches (render.md 7, @ballpit-viz).
const PERIOD_SAMPLES: usize = 15;
/// The plausible display periods, ns: 240 Hz to 40 Hz, about 4-25 ms. The measured period is clamped to them, so a
/// stall never inflates Present's cap past what a headset or monitor runs at (@coordinator-opus).
const PERIOD_MIN_NS: i64 = 1_000_000_000 / 240;
const PERIOD_MAX_NS: i64 = 1_000_000_000 / 40;

/// What one display frame resolves against.
pub struct FrameInput<'a> {
    /// The newest frame view in the publication slot. A view not seen before is an arrival.
    pub view: &'a Arc<FrameView>,
    pub display_time: HostTime,
    /// Every current view volume: both eyes, the window.
    pub volumes: &'a [ViewVolume],
    pub local: &'a LocalPresentation,
}

/// One display frame's result.
pub struct DisplayFrame {
    pub t_draw: HostTime,
    /// The extrapolation span used for the newest view, in seconds (render.md 7's counter).
    pub span: f64,
    /// The age of the newest frame view at the display time, in seconds.
    pub view_age: f64,
    /// The objects that aren't at rest, sorted by id. Every other object of the view is drawn where the view has it:
    /// [`DisplayFrame::object`] gives either.
    pub objects: Vec<DrawnObject>,
    /// The other players' heads, in the newest view's member order; never the local player's own.
    pub heads: Vec<DrawnHead>,
}

impl DisplayFrame {
    /// How `id` is drawn in this frame, which was made from `view`. `None` if the view hasn't got it.
    pub fn object(&self, view: &FrameView, id: ObjectId) -> Option<DrawnObject> {
        view.object(id).map(|o| self.of(o))
    }

    /// How `o`, an object of the view this frame was made from, is drawn in it.
    pub fn of(&self, o: &ViewObject) -> DrawnObject {
        self.unrested(o.id).cloned().unwrap_or_else(|| DrawnObject::at_rest(o))
    }

    /// `id`, if it isn't at rest.
    pub fn unrested(&self, id: ObjectId) -> Option<&DrawnObject> {
        self.objects.binary_search_by_key(&id, |d| d.id).ok().map(|i| &self.objects[i])
    }

    /// Every object of `view`, in id order. This goes over the whole world.
    pub fn all(&self, view: &FrameView) -> Vec<DrawnObject> {
        let mut own = self.objects.iter().peekable();
        (view.objects.iter())
            .map(|o| {
                while own.next_if(|d| d.id < o.id).is_some() {}
                own.next_if(|d| d.id == o.id).cloned().unwrap_or_else(|| DrawnObject::at_rest(o))
            })
            .collect()
    }
}

impl DrawnObject {
    /// `o`, where its view has it.
    pub fn at_rest(o: &ViewObject) -> DrawnObject {
        let pose = WorldPose::of(o);
        DrawnObject { id: o.id, pose, target: pose, cue: None }
    }
}

impl DisplayLayer {
    pub fn new(settings: DisplaySettings) -> DisplayLayer {
        DisplayLayer {
            settings,
            history: VecDeque::new(),
            taken: 0,
            objects: BTreeMap::new(),
            none_rest: false,
            near: Near::default(),
            touched: BTreeSet::new(),
            substitutes: BTreeMap::new(),
            counters: DisplayCounters::default(),
            gap: false,
            gap_open: false,
            gap_drawn: BTreeMap::new(),
            gap_deep: false,
            frame_secs: DEFAULT_FRAME_SECS,
            last_display: None,
            periods: VecDeque::new(),
            period: Duration::from_nanos(PERIOD_MAX_NS.unsigned_abs()),
            drawn_rig: None,
        }
    }

    /// Go over every object in every frame, as if none ever came to rest: for a test that both draw alike, and to
    /// measure what resting objects would cost. Before the first view.
    #[doc(hidden)]
    pub fn let_none_rest(&mut self) {
        self.none_rest = true;
    }

    /// The measured display period: the median of the newest intervals between display frames, clamped to 240-40 Hz.
    /// Before the first interval, the clamp's top: the first frames' cap is generous rather than tight.
    pub fn display_period(&self) -> Duration {
        self.period
    }

    /// The drawn-time rule in force. Present's cap is the setting's (two simulation frames) plus the measured display
    /// period: D2 resolves the previous view at the new display frame's drawn time, when it can be one simulation
    /// frame, the publication delay and one display frame old. Capped at two frames alone, it would be clamped there
    /// while the new view isn't, and steady motion would hitch wherever a display frame is longer than a simulation
    /// frame (render.md 7; @coordinator-opus).
    fn rule(&self) -> DrawnTime {
        match self.settings.drawn_time {
            DrawnTime::Present { l_max } => DrawnTime::Present { l_max: l_max + self.display_period() },
            other => other,
        }
    }

    /// Records a display frame's time for [`DisplayLayer::display_period`], after the frame, so every call within one
    /// display frame (a batch's `take`s and its `frame`) uses the same cap.
    fn measure(&mut self, now: HostTime) {
        if let Some(last) = self.last_display
            && now.0 > last.0
        {
            if self.periods.len() == PERIOD_SAMPLES {
                self.periods.pop_front();
            }
            self.periods.push_back(now.0 - last.0);
            let mut p: Vec<i64> = self.periods.iter().copied().collect();
            p.sort_unstable();
            let ns = p[p.len() / 2].clamp(PERIOD_MIN_NS, PERIOD_MAX_NS);
            self.period = Duration::from_nanos(ns.unsigned_abs());
        }
        if self.last_display.is_none_or(|l| now.0 > l.0) {
            self.last_display = Some(now);
        }
    }

    pub fn settings(&self) -> &DisplaySettings {
        &self.settings
    }

    /// Switches the drawn-time rule from the next display frame on (pe-app's simulate-ahead switch, render.md 7): every
    /// frame reads the rule, and the frame views already held are resolved by the new one. A switch between an
    /// interpolating rule and one that isn't drops the corrections still waiting for the drawn time (`Pending`) and
    /// their stand-in poses: only an interpolating rule drains them, so after a switch away and back they would
    /// extrapolate over the whole time between (@neon-reviewer). Their objects show the corrected views as they are.
    pub fn set_drawn_time(&mut self, drawn_time: DrawnTime) {
        if drawn_time.interpolates() != self.settings.drawn_time.interpolates() {
            self.substitutes.clear();
            for st in self.objects.values_mut() {
                st.pending.clear();
            }
        }
        self.settings.drawn_time = drawn_time;
    }

    /// Where the own hands are drawn from the next frame on ([`OwnHandsSwitch`]). Every frame reads the setting, so a
    /// switch needs nothing else: a held object follows its hand to wherever the hand is now drawn.
    pub fn set_own_hands(&mut self, own: OwnHands) {
        self.settings.own_hands = own;
    }

    /// The local rig the next frame draws the own hands through (crate::rig; locomotion L4c), or `None` for the newest
    /// view's.
    pub fn set_drawn_rig(&mut self, rig: Option<RigTransform>) {
        self.drawn_rig = rig;
    }

    pub fn counters(&self) -> DisplayCounters {
        self.counters
    }

    pub fn take_counters(&mut self) -> DisplayCounters {
        std::mem::take(&mut self.counters)
    }

    /// The newest frame view taken, if any.
    pub fn newest(&self) -> Option<&Arc<FrameView>> {
        self.history.back()
    }

    /// Where `n`, an object of the newest view of `hist`, is at `t_draw`.
    fn resolve_in(&self, hist: &[&FrameView], n: &ViewObject, t_draw: HostTime) -> (Option<WorldPose>, f64) {
        let subs = &self.substitutes;
        let pose_of = |v: &FrameView, o: &ViewObject| subs.get(&(o.id, v.frame)).copied().unwrap_or(WorldPose::of(o));
        let r = resolve_from(&self.rule(), hist, n, t_draw, &pose_of);
        (r.pose, r.span)
    }

    /// The next view follows a gap: the views between it and the last one taken are lost, with their `CORRECTED`
    /// flags (render.md 3). The history and every pending correction start over from it, and at the display frame
    /// that took it every object blends from where it was drawn to that frame's target, by D3's rules (the cue
    /// included).
    pub fn gap(&mut self) {
        self.gap = true;
    }

    /// Take a view without drawing: a batch's earlier views (render.md 3), each an arrival at this display frame's
    /// `t_draw`, as `frame` takes the newest.
    pub fn take(&mut self, view: &Arc<FrameView>, display_time: HostTime, volumes: &[ViewVolume]) {
        if self.history.back().is_none_or(|v| !Arc::ptr_eq(v, view)) {
            let t_draw = self.settings.drawn_time.t_draw(display_time);
            self.arrive(view.clone(), t_draw, display_time, volumes);
        }
    }

    /// One display frame: take the newest view if it is new, then compute every object's drawn pose.
    pub fn frame(&mut self, input: FrameInput<'_>) -> DisplayFrame {
        let now = input.display_time;
        let t_draw = self.settings.drawn_time.t_draw(now);
        self.counters.display_frames += 1;

        let arrived = self.history.back().is_none_or(|v| !Arc::ptr_eq(v, input.view));
        if arrived {
            self.arrive(input.view.clone(), t_draw, now, input.volumes);
        }
        let newest = self.history.back().cloned().expect("a view was taken");
        let owned: Vec<Arc<FrameView>> = self.history.iter().cloned().collect();
        let hist: Vec<&FrameView> = owned.iter().map(|v| &**v).collect();
        if self.gap_open {
            self.close_gap(&hist, &newest, t_draw, now, input.volumes);
        }

        // Under (b) and Shown, corrections wait until the drawn time reaches the corrected view.
        if self.settings.drawn_time.interpolates() {
            self.activate_pending(&hist, &newest, t_draw, now, input.volumes);
        }

        // The own hands' drawn poses first: held objects follow them.
        let mut hand_drawn: BTreeMap<ObjectId, WorldPose> = BTreeMap::new();
        // And where the simulation has each own hand at the drawn time: a held object's grip offset is measured
        // against it, both resolved to the same moment. Under Shown the newest view runs ahead of the drawn time, and
        // a grip read there would carry the spring's slip from a later moment of the swing.
        let mut hand_target: BTreeMap<ObjectId, WorldPose> = BTreeMap::new();
        let mut out = Vec::with_capacity(self.objects.len());
        let span = match self.rule() {
            DrawnTime::Extrapolate { l_max } | DrawnTime::Present { l_max } => {
                let cap = l_max.as_secs_f64();
                t_draw.secs_since(newest.sim_time).clamp(-cap, cap)
            }
            DrawnTime::InterpolateLate { .. } => 0.0,
            DrawnTime::Shown { l_max, .. } => t_draw.secs_since(newest.sim_time).clamp(0.0, l_max.as_secs_f64()),
        };
        if matches!(self.settings.drawn_time, DrawnTime::Shown { .. }) && t_draw > newest.sim_time {
            // A frame whose lead exceeds the simulation's: drawn from the newest view by velocity, not interpolated.
            let past = t_draw.secs_since(newest.sim_time);
            self.counters.drawn_past_newest += 1;
            self.counters.drawn_past_newest_max = self.counters.drawn_past_newest_max.max(past);
        }
        let unrested: Vec<ObjectId> = self.objects.keys().copied().collect();
        for o in unrested.iter().filter_map(|id| newest.object(*id)) {
            let (target, _) = self.resolve_in(&hist, o, t_draw);
            let Some(target) = target else { continue };
            let st = self.objects.get_mut(&o.id).expect("among them");
            st.components.retain(|c| !c.done(now));
            if st.cue.is_some_and(|c| now.secs_since(c.start) >= self.settings.t_cue.as_secs_f64()) {
                st.cue = None;
            }
            let own = is_own(o) && !self.settings.controls.correct_own;
            let pose = if is_own(o) && o.hand_of.is_some() {
                let rig = self.drawn_rig.unwrap_or(newest.local_rig);
                let p = own_hand_pose(&self.settings, o, &rig, input.local).unwrap_or(target);
                hand_drawn.insert(o.id, p);
                hand_target.insert(o.id, target);
                if own { p } else { apply(p, st.offset(now)) }
            } else if own {
                target
            } else {
                apply(target, st.offset(now))
            };
            if is_own(o) {
                // Measured whatever the control: the offset applied to an own hand or held object (D4).
                let (p, q) = st.offset(now);
                let e = p.length().max(angle_of(q) * f64::from(o.seen_radius()));
                self.counters.own_error = self.counters.own_error.max(e);
            }
            out.push((o, pose, target));
        }
        // Held objects at the hand's drawn pose times their offset from the simulated hand (D4), unless something
        // blocks one away from its place in the hand (D4's break-away, `HELD_BLOCKED`): that one is drawn where
        // simulated, the `own` target above. One away only because it lags its place keeps the drawn hand, at its
        // lagging offset: drawn where simulated it would follow the simulated hand, which runs up to the display's
        // lead ahead and overshoots every stop (@item:primordial-engine/friend-test-11-27-feedback-held-object-arc-still).
        let mut objects = Vec::with_capacity(out.len());
        for (o, mut pose, target) in out {
            let mut gripped = None;
            if o.flags.contains(ViewFlags::HELD_LOCAL)
                && !o.flags.contains(ViewFlags::HELD_BLOCKED)
                && !self.settings.controls.correct_own
                && self.settings.own_hands == OwnHands::LateLatched
                && let Some(h) = o.held_by
                && let (Some(hd), Some(&hs)) = (hand_drawn.get(&h.hand), hand_target.get(&h.hand))
            {
                let grip_pos = hs.rot.inverse() * offset_vec(target.pos - hs.pos);
                let grip_rot = hs.rot.inverse() * target.rot;
                pose = hd.moved(hd.rot * grip_pos).with_rot((hd.rot * grip_rot).normalize());
                gripped = Some((h.hand, grip_pos));
            }
            let st = self.objects.get_mut(&o.id).expect("among them");
            if std::mem::take(&mut st.hand_off) {
                // Where the hand would have drawn it now, from the grip it was last drawn at; else where it was drawn.
                let would = st
                    .grip
                    .and_then(|(hand, g)| hand_drawn.get(&hand).map(|hd| hd.moved(hd.rot * g).pos))
                    .or(st.last_drawn.map(|p| p.pos));
                if let Some(w) = would {
                    let gap = offset_vec(pose.pos - w).length();
                    self.counters.hand_off_gap_max = self.counters.hand_off_gap_max.max(gap);
                    self.counters.hand_off_gap_sum += gap;
                }
            }
            st.grip = gripped;
            st.last_drawn = Some(pose);
            if std::mem::take(&mut st.contact_new) {
                // The first contact: the drawn object against the nearest drawn own hand's sphere.
                let gap = (newest.objects.having(ViewHas::flag(ViewFlags::OWN_HAND)).into_iter())
                    .filter(|h| h.id != o.id)
                    .map(|h| {
                        let hp = hand_drawn.get(&h.id).copied().unwrap_or_else(|| WorldPose::of(h));
                        offset_vec(pose.pos - hp.pos).length() - f64::from(o.radius) - f64::from(h.radius)
                    })
                    .reduce(f64::min);
                if let Some(g) = gap {
                    let c = &mut self.counters;
                    c.own_contacts += 1;
                    c.own_contact_gap_sum += g;
                    c.own_contact_gap_min = Some(c.own_contact_gap_min.map_or(g, |m| m.min(g)));
                    c.own_contact_gap_max = Some(c.own_contact_gap_max.map_or(g, |m| m.max(g)));
                }
            }
            let cue = st.cue.map(|c| {
                let f = (1.0 - now.secs_since(c.start) / self.settings.t_cue.as_secs_f64()).clamp(0.0, 1.0) as f32;
                Cue { outline: f, ghost: c.ghost, ghost_alpha: self.settings.ghost_alpha * f }
            });
            // Only what has a shape or a look is sampled: a light or a marker-only entry (S5 v1.16) is a point, not seen.
            if !is_own(o)
                && (o.shape.is_some() || o.drawn.is_some())
                && input.volumes.iter().any(|v| v.touches_sphere(pose.pos, o.seen_radius() as f64))
            {
                let e = offset_vec(pose.pos - target.pos).length();
                self.counters.visible_error_max = self.counters.visible_error_max.max(e);
                self.counters.visible_error_sum += e;
                self.counters.visible_samples += 1;
            }
            objects.push(DrawnObject { id: o.id, pose, target, cue });
        }
        // What has been the same throughout the history, stands still and has nothing left to blend is at rest: every
        // rule then resolves it to its place in the view.
        let oldest = self.taken + 1 - self.history.len() as u64;
        self.objects.retain(|id, st| {
            // One that is gone has no state since the view it went with (`takes`).
            self.none_rest || st.changed > oldest || newest.object(*id).is_some_and(|o| !st.rests(o))
        });
        let rule = self.rule();
        let heads = newest
            .heads
            .iter()
            .filter(|h| !h.own)
            .filter_map(|h| Some(DrawnHead { member: h.member, pose: resolve_head(&rule, &hist, h.member, t_draw)? }))
            .collect();
        self.measure(now);
        DisplayFrame { t_draw, span, view_age: now.secs_since(newest.sim_time), objects, heads }
    }

    /// `view` goes into the history. Gives the objects its arrival can mean anything for, in id order: those that differ
    /// from the view before, and those not at rest. Every other object is drawn where both views have it. Each of them
    /// has a state from here on, and in an open gap the pose it was last drawn at, if it was at rest until now.
    fn takes(&mut self, view: &Arc<FrameView>) -> Vec<ObjectId> {
        let nothing = ViewObjects::new();
        let last = self.history.back().cloned();
        let last = last.as_ref().map_or(&nothing, |v| &v.objects);
        self.taken += 1;
        view.objects.diff(last, |d| {
            let Some(o) = d.now else {
                self.objects.remove(&d.id);
                self.gap_drawn.remove(&d.id);
                return;
            };
            if self.gap_open
                && !self.objects.contains_key(&o.id)
                && let Some(was) = d.was
            {
                self.gap_drawn.insert(o.id, (WorldPose::of(was), false));
            }
            // New, still, and in no view kept: every rule draws it where it is, so it is at rest from the start. A place
            // that comes into view is thousands of such things.
            let quiet = d.was.is_none() && !self.gap_open && !self.none_rest && o.flags == ViewFlags::default();
            if quiet && ObjState::default().rests(o) && self.history.iter().all(|v| v.object(o.id).is_none()) {
                return;
            }
            self.objects.entry(o.id).or_default().changed = self.taken;
        });
        self.history.push_back(view.clone());
        while self.history.len() > HISTORY {
            self.history.pop_front();
        }
        self.objects.keys().copied().collect()
    }

    /// The objects an own hand touches in `view`, the newest, for the first time since the view before: each has a state
    /// from here on, for `frame` to measure.
    fn touch(&mut self, view: &FrameView) {
        let hands = own_hands(view);
        let mut now = BTreeSet::new();
        if !hands.is_empty() {
            self.near.follow(&view.objects);
        }
        for (_, at, r) in &hands {
            self.near.around(*at, r + CONTACT_MARGIN, |id| {
                if view.object(id).is_some_and(|o| !is_own(o) && touches(o, &hands)) {
                    now.insert(id);
                }
            });
        }
        // Kept until `frame` measures it: a batch's later view mustn't clear a first contact (@ballpit-viz).
        for id in now.difference(&self.touched) {
            self.objects.entry(*id).or_default().contact_new = true;
        }
        self.touched = now;
    }

    /// A new frame view: D2's change of prediction for every object, at this display frame's `t_draw`.
    fn arrive(&mut self, view: Arc<FrameView>, t_draw: HostTime, now: HostTime, volumes: &[ViewVolume]) {
        if std::mem::take(&mut self.gap) && !self.history.is_empty() {
            self.open_gap(view);
            return;
        }
        // Under (a) the gap's blend aims at the newest prediction, so the batch's other views are history only. Under
        // (b) the drawn time reaches them later: a `CORRECTED` one among them waits as usual (`activate_pending`).
        if self.gap_open && !self.settings.drawn_time.interpolates() {
            self.arrive_in_gap(view);
            return;
        }
        self.counters.views_taken += 1;
        let old: Vec<Arc<FrameView>> = self.history.iter().cloned().collect();
        let ids = self.takes(&view);
        let oldest = self.history.front().map(|v| v.frame).unwrap_or_default();
        self.substitutes.retain(|(_, f), _| *f >= oldest);
        let Some(prev) = old.last().cloned() else {
            for o in ids.iter().filter_map(|id| view.object(*id)) {
                self.objects.entry(o.id).or_default().own = is_own(o);
            }
            return;
        };
        self.touch(&view);
        let old_hist: Vec<&FrameView> = old.iter().map(|v| &**v).collect();
        let new_owned: Vec<Arc<FrameView>> = self.history.iter().cloned().collect();
        let new_hist: Vec<&FrameView> = new_owned.iter().map(|v| &**v).collect();
        let lost: Vec<ObjectId> =
            view.effects.iter().filter(|e| e.key.kind == EffectKind::GrabLost).map(|e| e.key.object).collect();
        let interpolating = self.settings.drawn_time.interpolates();
        let frames = view.frame.0.saturating_sub(prev.frame.0);
        let secs = view.sim_time.secs_since(prev.sim_time);
        if frames > 0 && secs > 0.0 {
            self.frame_secs = secs / frames as f64;
        }
        let deep = self.deep(&view);
        // Under (b) a gap's batch arrives here: its blend (`close_gap`) is cued if any of its views was deep.
        self.gap_deep |= self.gap_open && deep;
        for o in ids.iter().filter_map(|id| view.object(*id)) {
            let own_now = is_own(o) && !self.settings.controls.correct_own;
            let corrected = o.flags.contains(ViewFlags::CORRECTED);
            let was = self.objects.get(&o.id).cloned();
            let st = self.objects.entry(o.id).or_default();
            let was_own = was.as_ref().is_some_and(|w| w.own);
            st.own = own_now;
            if own_now {
                // D4: a hold starting snaps to the hand; own objects never carry an offset.
                st.components.clear();
                st.cue = None;
                st.pending.clear();
                continue;
            }
            // New to the view: nothing to correct from.
            let Some(before) = prev.object(o.id) else { continue };
            let (target_now, _) = self.resolve_in(&new_hist, o, t_draw);
            let Some(target_now) = target_now else { continue };
            if was_own
                && o.flags.contains(ViewFlags::RELEASED_LOCAL)
                && !corrected
                && !lost.contains(&o.id)
                && !self.settings.controls.correct_own
            {
                // D4's hand-off: the player let go. The object goes straight to its simulated pose, with no blend
                // and no cue, and is never counted as a correction; `frame` measures the gap.
                self.counters.hold_ends += 1;
                self.counters.hand_offs += 1;
                let st = self.objects.get_mut(&o.id).expect("made above");
                st.components.clear();
                st.cue = None;
                st.pending.clear();
                st.hand_off = true;
                continue;
            }
            let (drawn_before, old_target) = if was_own {
                // D4: a hold ended some other way (a lost race, a lapsed claim, a correction): the object leaves
                // the hand from its last drawn pose, as a correction (D7).
                self.counters.hold_ends += 1;
                let last = was.and_then(|w| w.last_drawn).unwrap_or(target_now);
                (last, last)
            } else if interpolating {
                // Under (b), only a correction moves the prediction, and it shows only once the drawn time
                // reaches this view. Its pose there is replaced by the old timeline's continuation; the
                // difference blends from that moment (activate_pending).
                if corrected {
                    let base = before.clone();
                    let cont = extrapolate(&base, view.sim_time.secs_since(prev.sim_time));
                    let st = self.objects.get_mut(&o.id).expect("made above");
                    st.pending.push(Pending {
                        frame: view.frame,
                        at: view.sim_time,
                        base,
                        base_time: prev.sim_time,
                        deep,
                    });
                    self.substitutes.insert((o.id, view.frame), cont);
                }
                continue;
            } else {
                let (old_target, _) = {
                    let subs = &self.substitutes;
                    let pose_of =
                        |v: &FrameView, x: &ViewObject| subs.get(&(x.id, v.frame)).copied().unwrap_or(WorldPose::of(x));
                    let rule = self.rule();
                    let r = resolve_from(&rule, &old_hist, before, t_draw, &pose_of);
                    (r.pose, r.span)
                };
                let Some(old_target) = old_target else { continue };
                let st = &self.objects[&o.id];
                (apply(old_target, st.offset(now)), old_target)
            };
            let force_cue = was_own && lost.contains(&o.id);
            self.correct(o, old_target, drawn_before, target_now, corrected || was_own, force_cue, deep, now, volumes);
        }
    }

    /// A view after a gap (see [`DisplayLayer::gap`]): the history and every pending correction start over from it,
    /// and each object's drawn pose is kept. The blend waits for `close_gap`, at this display frame, once the whole
    /// batch has arrived: a blend aimed at this view's pose would leave the batch's later views to move the target
    /// unblended (test 6 found a 54 cm drop under X8 (b)).
    fn open_gap(&mut self, view: Arc<FrameView>) {
        self.counters.views_taken += 1;
        self.counters.gaps += 1;
        self.gap_deep = self.deep(&view);
        self.gap_drawn.clear();
        // Before anything of this view: what was at rest and differs in it blends from where the last view has it.
        self.gap_open = true;
        let ids = self.takes(&view);
        // Only this view is history from here on.
        self.history.drain(..self.history.len() - 1);
        self.substitutes.clear();
        for o in ids.iter().filter_map(|id| view.object(*id)) {
            let own_now = is_own(o) && !self.settings.controls.correct_own;
            let st = self.objects.get_mut(&o.id).expect("each has a state");
            st.pending.clear();
            if own_now {
                self.gap_drawn.remove(&o.id);
                st.components.clear();
                st.cue = None;
            } else if let Some(drawn) = st.last_drawn {
                self.gap_drawn.insert(o.id, (drawn, st.own));
            }
            st.own = own_now;
        }
    }

    /// The rest of a batch after a gap, under X8 (a): history only, no change of prediction (the blend in `close_gap`
    /// carries all).
    fn arrive_in_gap(&mut self, view: Arc<FrameView>) {
        self.counters.views_taken += 1;
        self.gap_deep |= self.deep(&view);
        let ids = self.takes(&view);
        for o in ids.iter().filter_map(|id| view.object(*id)) {
            let own_now = is_own(o) && !self.settings.controls.correct_own;
            let st = self.objects.entry(o.id).or_default();
            if own_now && !st.own {
                st.components.clear();
                st.cue = None;
                self.gap_drawn.remove(&o.id);
            }
            st.own = own_now;
        }
    }

    /// After a gap, at the display frame that took the batch: every object kept by `open_gap` blends from where it
    /// was drawn to this frame's target, as a correction by D3's rules (the cue included).
    fn close_gap(
        &mut self,
        hist: &[&FrameView],
        newest: &FrameView,
        t_draw: HostTime,
        now: HostTime,
        volumes: &[ViewVolume],
    ) {
        self.gap_open = false;
        let deep = std::mem::take(&mut self.gap_deep);
        let kept = std::mem::take(&mut self.gap_drawn);
        for (id, (drawn, was_own)) in kept {
            let Some(o) = newest.object(id) else { continue };
            if self.objects.get(&o.id).is_none_or(|st| st.own) {
                continue;
            }
            if was_own {
                self.counters.hold_ends += 1;
            }
            let (Some(target_now), _) = self.resolve_in(hist, o, t_draw) else { continue };
            // The old components were offsets from targets that no longer exist; the new one carries the whole
            // difference from the drawn pose, so nothing moves now.
            self.objects.get_mut(&o.id).expect("checked").components.clear();
            self.correct(o, drawn, drawn, target_now, true, false, deep, now, volumes);
        }
    }

    /// Under (b): a corrected view's difference starts blending when the drawn time reaches it.
    fn activate_pending(
        &mut self,
        hist: &[&FrameView],
        newest: &FrameView,
        t_draw: HostTime,
        now: HostTime,
        volumes: &[ViewVolume],
    ) {
        let due: Vec<(ObjectId, Pending)> = self
            .objects
            .iter_mut()
            .flat_map(|(id, st)| {
                let (due, keep): (Vec<Pending>, Vec<Pending>) = st.pending.drain(..).partition(|p| p.at <= t_draw);
                st.pending = keep;
                due.into_iter().map(move |p| (*id, p))
            })
            .collect();
        for (id, p) in due {
            let Some(o) = newest.object(id) else {
                self.substitutes.remove(&(id, p.frame));
                continue;
            };
            // Both predictions at this t_draw: the old timeline continued from the view before the correction, and
            // the views as published. Their difference is the offset, so nothing moves now. (The views after the
            // corrected one are on the new timeline too, so the old prediction can't be read from them.)
            self.substitutes.remove(&(id, p.frame));
            let old_target = extrapolate(&p.base, t_draw.secs_since(p.base_time));
            let (Some(new_target), _) = self.resolve_in(hist, o, t_draw) else { continue };
            let drawn_before = apply(old_target, self.objects[&id].offset(now));
            self.correct(o, old_target, drawn_before, new_target, true, false, p.deep, now, volumes);
        }
    }

    /// Whether `view`'s rollback went deeper than `cue_min_rollback` (D3): more of its `deepest_rollback` frames than
    /// the threshold is whole frames at the measured period (30 at 60 Hz), so a period's rounding to the nanosecond
    /// can't tip an exact half second over. A zero threshold makes every correction deep.
    fn deep(&self, view: &FrameView) -> bool {
        let min = self.settings.cue_min_rollback;
        min.is_zero() || view.counters.deepest_rollback as f64 > (min.as_secs_f64() / self.frame_secs).round()
    }

    /// Add one change of prediction as a blend component, by D3's rules.
    #[allow(clippy::too_many_arguments)]
    fn correct(
        &mut self,
        o: &ViewObject,
        old_target: WorldPose,
        drawn_before: WorldPose,
        target_now: WorldPose,
        corrected: bool,
        force_cue: bool,
        deep: bool,
        now: HostTime,
        volumes: &[ViewVolume],
    ) {
        let d_pos = offset_vec(old_target.pos - target_now.pos);
        let d_rot = (old_target.rot * target_now.rot.inverse()).normalize();
        let (e_pos, e_ang) = (d_pos.length(), angle_of(d_rot));
        if e_pos <= TOL_POS && e_ang <= TOL_ANG && !force_cue {
            return;
        }
        let s = self.settings;
        let r = f64::from(o.seen_radius());
        let e = e_pos.max(e_ang * r);
        if corrected {
            self.counters.corrections += 1;
        } else {
            self.counters.extrapolation_misses += 1;
            self.counters.extrapolation_error_max = self.counters.extrapolation_error_max.max(e_pos);
            self.counters.extrapolation_error_sum += e_pos;
        }
        let in_view =
            volumes.iter().any(|v| v.touches_sphere(drawn_before.pos, r) || v.touches_sphere(target_now.pos, r));
        let big = e_pos > s.e_snap || e_ang > s.a_snap;
        let st = self.objects.get_mut(&o.id).expect("state exists");
        let mut cued = false;
        // D3: the cue only for a rollback deeper than `cue_min_rollback`; any other correction blends uncued.
        if in_view && (e > s.e_cue || force_cue) && !deep {
            self.counters.cues_withheld += 1;
        } else if in_view && (e > s.e_cue || force_cue) && s.controls.cue {
            st.cue = Some(CueState { start: now, ghost: drawn_before });
            self.counters.cues += 1;
            cued = true;
        }
        if in_view && e > s.e_cue && deep && !cued {
            self.counters.cueless_large_corrections += 1;
        }
        if !in_view && big {
            // Out of every view and very large: jump.
            st.components.clear();
            self.counters.jumps_out_of_view += 1;
            return;
        }
        if !s.controls.blend {
            st.components.clear();
            if in_view {
                self.counters.snaps_in_view += 1;
            }
            return;
        }
        // Below E_small, and between E_small and E_snap out of view, both blend over T_blend (D3); E_small
        // separates the two only for the counters' and the tuning's sake.
        let dur = if in_view && big { s.t_fast } else { s.t_blend };
        st.components.push(Component { d_pos, d_rot, start: now, dur });
        if st.components.len() > MAX_COMPONENTS {
            // Merge the two oldest at their current share, restarting at now: the drawn pose doesn't move.
            let (a, b) = (st.components[0], st.components[1]);
            let (ra, rb) = (a.remaining(now), b.remaining(now));
            let m = Component {
                d_pos: a.d_pos * ra + b.d_pos * rb,
                // The older outer, as in `offset`.
                d_rot: (DQuat::IDENTITY.slerp(a.d_rot, ra) * DQuat::IDENTITY.slerp(b.d_rot, rb)).normalize(),
                start: now,
                dur: a.dur.max(b.dur),
            };
            st.components.splice(0..2, [m]);
        }
    }
}

/// The own hands in `view`: id, simulated position and radius.
fn own_hands(view: &FrameView) -> Vec<(ObjectId, Pos, f64)> {
    (view.objects.having(ViewHas::flag(ViewFlags::OWN_HAND)).iter())
        .map(|h| (h.id, h.pos, f64::from(h.radius)))
        .collect()
}

/// Whether `o` (simulated) is within contact distance of one of `hands`. Only something with a shape can be touched:
/// a light or a marker-only entry (S5 v1.16) is not.
fn touches(o: &ViewObject, hands: &[(ObjectId, Pos, f64)]) -> bool {
    o.shape.is_some()
        && hands.iter().any(|&(id, pos, r)| {
            id != o.id && offset_vec(o.pos - pos).length() <= f64::from(o.radius) + r + CONTACT_MARGIN
        })
}

fn is_own(o: &ViewObject) -> bool {
    o.flags.contains(ViewFlags::OWN_HAND) || o.flags.contains(ViewFlags::HELD_LOCAL)
}

/// The own hand's drawn pose: late-latched from `local` (VR, or the desktop hand's current input pose).
fn own_hand_pose(
    s: &DisplaySettings,
    o: &ViewObject,
    rig: &RigTransform,
    local: &LocalPresentation,
) -> Option<WorldPose> {
    if s.own_hands != OwnHands::LateLatched || !o.flags.contains(ViewFlags::OWN_HAND) {
        return None;
    }
    let (_, hand) = o.hand_of?;
    let h: &DisplayHand = local.hands[match hand {
        Hand::Left => 0,
        Hand::Right => 1,
    }]
    .as_ref()?;
    Some(rig_to_world(rig, &h.pose))
}
