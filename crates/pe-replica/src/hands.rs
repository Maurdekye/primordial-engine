//! Hand bodies: each member's hands as pe-physics bodies that push what they touch (replica.md 3.3; world-model.md
//! 8.1; D18b).
//!
//! A hand object has no `Body` in the world model: its body is the replica's own, a kinematic sphere of
//! [`HAND_RADIUS`] under the hand object's id, driven towards the target its inputs write. Like everything the
//! replica does, it is a function of the world model's rows and the physics state, applied in id order inside each
//! frame's step, and nothing about it is kept outside the two. A rollback or a replay restores the physics image,
//! hand bodies included, and the next frames rebuild the rest, so they repeat exactly (8.1).
//!
//! - **When a hand is physical** is its mode (D18b, per member; @coordinator-opus):
//!   "closed hand" ([`hand_mode::CLOSED_HAND`], the default) while the hand is closed (its input's `engaged`, the
//!   grasp); "always within reach" ([`hand_mode::ALWAYS_WITHIN_REACH`]) always. A hand that holds something stays
//!   physical, so its grab has a body to hold by; so an open hand that holds something still pushes what it touches,
//!   by design. A hand that is not physical has no body, so it passes through everything.
//! - **A body that appears** (a hand closes, or its mode flips to always) is placed at its target, not swept there,
//!   and overlapping bodies are pushed out by Box3D's soft contacts at the world's contact speed (3 m/s), so a flip
//!   inside a pile moves its balls apart gently instead of throwing them (8.1).
//! - **Within an input's span** the body is driven to the target in one frame: `set_target`, so it pushes what it
//!   meets at the speed it moves. **A hand that holds something has no speed cap** (the user's ruling of 2026-11-26: "remove any maximum throw speed (for v1); the grip strength should be what governs maximum throw
//!   speed"): it reaches its target every frame, and its teleport test is a jump away from its own motion
//!   ([`jump_from_motion`]), so a fast swing is never mistaken for a teleport. **An empty hand** keeps the cap: the
//!   move is measured from where the body is to its target (world-model.md 8.1's cap by `max_push_speed`;
//!   @coordinator-opus, option (b)):
//!   - **faster than [`MAX_HAND_PUSH_SPEED`]:** the body moves only that far towards the target this frame, its
//!     position and turn scaled alike, so it pushes no faster than the cap. It trails its target and catches up when
//!     the hand slows;
//!   - **beyond the teleport distance** ([`teleport_distance`]: [`TELEPORT_DISTANCE`], or two frames at the cap at
//!     low rates; for a holding hand, the jump from its motion), a tracking glitch, a real teleport, or a body
//!     trailing that far: the body is put at the target
//!     with no velocity, moved but not swept, and each object the hand's claims hold goes with it, keeping its
//!     rotation relative to the hand, with no velocity too (@design-reviewer's Low on cc037c10): a light hold, whose
//!     force the object's mass caps ([`follows_tightly`]), to its place in the hand, and a heavy one keeping its
//!     offset, so a placement never lifts what the hand's strength can't ([`placed`]; @design-reviewer's L1 on
//!     980e6ba7, @coordinator-opus). So a body never trails its target by more than the teleport
//!     distance, and a hand kept faster than the cap trails, is placed and trails again: its contacts come in bursts,
//!     and a light held object never trails it by more than a cycle's lag. Only the claimed object moves: other bodies
//!     resting on it (cups on a held tray) stay where they were. A **trailing** placement (the body was slowed by the
//!     cap in the last frame, so it is catching up, not jumping) carries a held object only where no static geometry
//!     lies in its way ([`PhysicsWorld::static_in_way`]), so a held object never passes through a wall: one left
//!     behind stays where it is, held by its spring (@coordinator-opus). A real teleport carries it
//!     through.
//! - **A hold is tight, and its force is the grip's** ([`grab_spring`], world-model.md 8.1; the user's ruling of
//!   2026-11-26, option (c)): a stiff spring ([`HOLD_HZ`]) keeps a light held object within
//!   millimetres of its place in the hand through the fastest swing or twist, and its force is at most the holder's
//!   strength (its `Hand` row's), so a heavy object lags. Nothing else limits it, so a hold presses a light object
//!   into what blocks it with the whole grip, and one held against the floor or a wall can sink into it or go through
//!   (accepted for the 11-27 kit).
//! - **A hold's spring is bounded** ([`reaches`], world-model.md 8.1): for each step it sees at most the error its
//!   force can brake from, so a heavy object settles at its place instead of overshooting; the part of the error that
//!   holds the object up keeps up to the hold's [`support`]. The bound moves the joint's anchor on the hand for
//!   the step only ([`PhysicsWorld::step_holding`]), so it is never in an image.
//! - **After the span, with no newer input:** if the input came as part of a stream (within its predecessor's span
//!   plus [`COAST`]), the body coasts at its last velocity, at most [`COAST_SPEED`], until [`COAST`] after the span;
//!   then it goes back to the hand's target by the same rule as within a span, and stays there, so it never parks
//!   away from the hand everyone sees. Only the frames in the hand's row decide, so a re-simulation repeats them
//!   (3.3, D52).
//! - **Grabs mirror the claims** (3.3; world-model.md 7.2), after the hands are driven: a claim by a hand with a body
//!   on an object with one gets a grab joint from the hand to the object, keyed from the object's id, which holds
//!   the object by the point the hand took hold of (the user's ruling of 2026-11-27: "grab them by the
//!   point i grab"): the object's point nearest the hand's centre, the centre itself when the hand is inside it
//!   ([`PhysicsWorld::nearest_point`]), or the object's centre of mass when that point lies within
//!   [`CENTRE_HOLD_RADIUS`] (the hand's radius) of it, so an object that fits in the hand is held as a held ball
//!   always was. That point stays where it was in the hand when the joint was made: a spring
//!   pulls it to that place ([`grab_spring`]), so a heavy object the grip can't lift is pulled by that point,
//!   and an angular spring keeps its rotation relative to the hand with at most the grip's torque
//!   ([`grab_torque`], an angular spring). A grab joint whose claim has gone
//!   is removed, and one whose claim a renewing grab moved to another of its author's hands is made again from that
//!   hand, holding the object where it is (@design-reviewer's Medium on cc037c10). An agent's grab has no hand, so
//!   it gets no joint. The joints are in the physics image, so a rollback restores them with the bodies.
//! - **On a physics-based player** ([`crate::players`]; @item:primordial-engine/reaction-forces-on-the-player-pushing-or-pulling)
//!   the hands ride its body ([`drive_rider`]), and a hold is from the body, not the hand: the hand says where the
//!   object's place is and how it moves, and the pull back goes into the player ([`grabs_with_riders`]). Such a hold
//!   never places its object: a hand that jumps pulls it, so nothing the player holds moves without its reaction. The
//!   hands themselves push with at most [`RIDER_PUSH`] until they push back too.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use pe_physics::{
    BodyDesc, BodyKind, Carried, Geometry, GrabSpring, HoldReach, JointDesc, JointKey, JointKind, PhysicsError,
    PhysicsWorld, Pose, Push, Rider, ShapeDesc,
};
use pe_seams::Hasher;
use pe_seams::{Frame, MemberKey, ObjectId, Pos, SimRate, frames_ceil};

use crate::world::{ClaimRow, HAND_RADIUS, HandRow, PhysicalMark, PlayerRow, ThrowFx, WorldModel};

/// D18b's two modes, as pe-world's `Hand.mode` holds them (world-model.md 8.1).
pub mod hand_mode {
    /// "Closed hand": physical while the hand is closed, and while it holds something. The default.
    pub const CLOSED_HAND: u8 = 0;
    /// "Always within reach": always physical.
    pub const ALWAYS_WITHIN_REACH: u8 = 1;
}

/// The most a physics-based player's hand pushes what it touches with, N: a walked player's strength, whatever its own,
/// while a hand's push has no reaction on its player (at the full strength it would lift the crate the player stands
/// on, and the player with it).
pub const RIDER_PUSH: f32 = 110.0;

/// How long a hand coasts after its input's span, when the input came as part of a stream (replica.md 3.3).
pub const COAST: Duration = Duration::from_millis(100);
/// The fastest a coasting hand moves, m/s (replica.md 3.3).
pub const COAST_SPEED: f32 = 3.0;
/// The fastest a hand body, or anything it holds, moves when driven, m/s (world-model.md 8.1's `max_push_speed`, at
/// its default until pe-world holds the setting).
pub const MAX_HAND_PUSH_SPEED: f64 = 10.0;
/// M1's teleport distance, m: a hand's move longer than this in one frame is placed, not swept (@coordinator-opus).
pub const TELEPORT_DISTANCE: f64 = 0.5;

/// The teleport distance at `rate`: [`TELEPORT_DISTANCE`], or two frames at the cap where that is longer (below
/// 40 Hz), so a move between one frame at the cap and a teleport always exists to be slowed (@design-reviewer's Low
/// on world/hand-teleport 0913f962).
pub fn teleport_distance(rate: SimRate) -> f64 {
    TELEPORT_DISTANCE.max(2.0 * MAX_HAND_PUSH_SPEED / f64::from(rate.hz()))
}

/// A hold's spring stiffness, Hz: as stiff as stability allows (the user's rulings of 2026-11-19: "an
/// object that's light enough should keep it tightly constrained to your hand's position"; @coordinator-opus). It is Box3D's own stiffness for rigid joints at the engine's 1/240 s sub-step
/// (box3d-fork joint/solve.rs clamps a joint's hertz to a quarter of the sub-step rate, "to reduce jitter"). Measured
/// (pe-physics examples/hold_sweep.rs, an 18 g ball at world rates 30, 60 and 120 Hz): no jitter, overshoot or energy
/// gain at any stiffness up to 960 Hz; it sags `g / OMEGA^2` (0.07 mm), and trails a hand speeding up at 100 m/s^2 by
/// 3.6, 1.7 and 0.9 mm, where M1's 5 Hz trailed by 94 mm.
pub const HOLD_HZ: f32 = 60.0;

/// The acceleration that makes a held object light, m/s^2 (A): an object of mass `m` whose `m (A + g)` is at most the
/// holder's strength follows the hand tightly ([`follows_tightly`]), so a placement carries it to its place in the
/// hand ([`placed`]), and the hold's [`support`] is the error at which the spring's pull on it reaches `m (A + g)`.
/// Until the user's ruling of 2026-11-26 (option (c)) it also capped every hold's force at `m (A + g)`;
/// a hold's force is now the grip's alone ([`grab_spring`]). That cap held a light object to 1.5 mm in the floor and
/// never through a wall, and kept an 18 g ball from following any arm swing faster than 12 m/s or a wrist twist past
/// about 40 rad/s (measured on 2026-11-26).
pub const HOLD_ACCELERATION: f32 = 200.0;

/// The largest strength a hand's row gives, N: a strength outside `0..=MAX_STRENGTH` is clamped into it before the
/// physics sees it.
pub const MAX_STRENGTH: f32 = 10_000.0;

/// The grab spring of a hold by a hand of `strength` N (world-model.md 8.1): it pulls the held object to its place in the hand at [`HOLD_HZ`], critically damped, with at
/// most the holder's strength. Nothing else limits it (the user's ruling of 2026-11-26, option (c):
/// "the grip strength should be what governs"; until then also `mass (A + g)`, [`HOLD_ACCELERATION`]). So a light
/// object follows the fastest swing or twist of a hand within millimetres, and a heavier one lags once the hand asks
/// for more than the strength. It also means a hold presses a light object into what blocks it with the whole strength,
/// so a held object pushed against the floor or a wall can sink into it or pass through (measured in
/// `measure_push_through_at_the_grip_s_strength`). Its angular part, at the same frequency, holds the rotation the
/// object was grabbed at relative to the hand (pe-physics's grab frame keeps it), with at most [`grab_torque`]: held by
/// a point off its centre, an object whose rotation lagged (a turn faster than Box3D's eighth of a turn a frame) would
/// otherwise stay turned, its centre off its place. The joint's velocity drives stay off: it is solved after the spring and is stiff, so it cancelled every velocity the spring gave, and a held
/// object only copied the hand's velocity, left wherever a jump or a knock put it (measured on cc037c10). [`hold`]
/// takes the force when it makes the joint.
pub fn grab_spring(strength: f32) -> GrabSpring {
    GrabSpring {
        hertz: HOLD_HZ,
        damping_ratio: 1.0,
        max_force: strength_of(strength),
        max_torque: grab_torque(strength),
    }
}

/// Whether a hand of `strength` N holds an object of `mass` kg tightly, under gravity of magnitude `g`: when its hold's
/// force cap comes from the object's mass, `mass (A + g)` at most the strength ([`grab_spring`]), so it follows a hand
/// speeding up at up to [`HOLD_ACCELERATION`]. A placement carries such a hold to its place in the hand ([`placed`]).
pub fn follows_tightly(strength: f32, mass: f32, g: f32) -> bool {
    follow(mass, g) <= strength_of(strength)
}

/// A hand row's strength as the physics takes it: clamped to `0..=MAX_STRENGTH`, NaN as 0.
fn strength_of(strength: f32) -> f32 {
    if strength.is_nan() { 0.0 } else { strength.clamp(0.0, MAX_STRENGTH) }
}

/// The force that makes an object of `mass` follow a hand speeding up at [`HOLD_ACCELERATION`] against gravity `g`.
fn follow(mass: f32, g: f32) -> f32 {
    mass.max(0.0) * (HOLD_ACCELERATION + g.max(0.0))
}

/// The lever of a grab's angular spring, m: the spring keeps the held object at the rotation it was grabbed at
/// relative to the hand ([`grab_spring`]), with at most the holder's strength times this lever
/// ([`grab_torque`]; the coordinator's ruling of 2026-11-27 on @fable-reviewer's suggestion, option (b)). So the
/// grip governs turning as it governs the pull: 33 N m at the default 110 N. An object whose weight turns it harder
/// about the held point than that (an 18 kg sack held by an edge, 35-53 N m) pivots from it; a 2 kg, 1 m plank held
/// by its end (9.8 N m) stays level. A mid-weight lifted by an edge doesn't tilt: lifting the edge needs half its
/// weight plus this torque over the lever (143 N for the 18 kg sack, measured flat), so it only drags. Named apart
/// from the strength so a test session can tune it.
pub const GRAB_LEVER: f32 = 0.3;

/// The most torque a grab's angular spring applies for a hand of `strength` N, N m: the strength as the physics takes
/// it times [`GRAB_LEVER`].
pub fn grab_torque(strength: f32) -> f32 {
    strength_of(strength) * GRAB_LEVER
}

/// The grab spring's angular frequency, 1/s: `2 pi` times [`HOLD_HZ`]. Its static sag under gravity `g` is
/// `g / OMEGA^2` (0.069 mm at 9.81 m/s^2; measured 0.07 mm at 30, 60 and 120 Hz).
pub const OMEGA: f64 = 2.0 * std::f64::consts::PI * HOLD_HZ as f64;
/// The support of a hold under gravity of magnitude `g`, m (world-model.md 8.1's `s_min`): the most of the error that
/// holds its object up the spring keeps seeing, whatever the hand's speed, `(A + g) / OMEGA^2`, the error at which the
/// spring's pull on its object reaches the hold's force cap `mass (A + g)` ([`grab_spring`]; 1.48 mm at 9.81 m/s^2).
/// So the support may use the hold's whole force to keep its object up when catching up takes the rest. It was 3
/// times the static sag, `3 g / OMEGA^2`, when the hold's force had no cap but 1,000 N (@design-reviewer); with the cap that floor starved the support while a hold sped its object back up after each
/// placement of a hand overrunning the cap, and the ball sank 4.3 cm below its place in 2 s, against 0.4 cm with this
/// one. Its excess over the cap is at most `s_min k`, 0.16 m/s at 60 Hz. In a world without gravity there is none.
pub fn support(g: f64) -> f64 {
    if g > 0.0 { (f64::from(HOLD_ACCELERATION) + g) / (OMEGA * OMEGA) } else { 0.0 }
}

/// Whether `hand`'s body is physical this frame.
pub fn is_physical(hand: &HandRow, holding: bool) -> bool {
    hand.mode == hand_mode::ALWAYS_WITHIN_REACH || hand.engaged || holding
}

/// What [`sync`] keeps from step to step to skip the passes that provably change nothing (E4, re-solve step 2;
/// diverge-eng/resolve-e4-design.md): the stale-body pass only over what can have become stale, and the grab pass only over
/// claimed objects and the objects of existing grab joints. Either way the same calls on the physics, in the same order,
/// so the same faults and the same state. Off ([`Passes::full`]), every step runs both passes over every body.
#[derive(Clone, Debug, Default)]
pub struct Passes {
    /// Whether the passes run on what is active.
    pub active: bool,
    /// Whether each active pass is checked against the full one beside it (tests): a disagreement adds to `misses`.
    pub check: bool,
    /// The disagreements [`Passes::check`] found: each body one pass takes for stale and the other doesn't, each grab the
    /// full pass would change outside the active set, and each grab joint not under its object's [`grab_key`].
    pub misses: u64,
    /// The steps whose stale-body pass was skipped, its inputs unchanged.
    pub skips: u64,
    /// (Regions) The hands for which time stands still in this step, and what they hold: nothing of theirs is driven, made or let
    /// go.
    pub still: BTreeSet<ObjectId>,
    /// What the latest stale-body pass left behind.
    clean: Option<Clean>,
}

/// The state a stale-body pass left: no bound body is stale but those in `owed`. A body is stale if it is none of the
/// world model's physical objects, the physical hands and the players. So a later pass has to look only at the bodies
/// added since, the objects that stopped being physical, the hands that were physical, and what is owed. That holds
/// between any two states, so a restore needs no clearing: the world model compares its rows, and the physics says which
/// bodies a restore put in, or that it can't.
#[derive(Clone, Debug)]
struct Clean {
    /// The world model's key: while this, the generation and the hands are the same, nothing can have become stale.
    key: [u64; 6],
    /// The physics' [`PhysicsWorld::bodies_gen`].
    bodies: u64,
    /// The physical hands, sorted.
    hands: Vec<ObjectId>,
    /// `None` where the model can't say what changed.
    world: Option<PhysicalMark>,
    /// Stale, and still there: parked ones, which are another history's for now, and any the physics refused to remove.
    owed: Vec<ObjectId>,
}

/// The world model's physical objects, as [`sync_with`] asks for them.
struct Listed<'a> {
    /// Whether an object is one.
    is: &'a dyn Fn(ObjectId) -> bool,
    /// All of them, sorted. Only the passes over every body ask, and the checks.
    all: &'a dyn Fn() -> Vec<ObjectId>,
    follow: Option<Follow<'a>>,
}

/// How the stale-body pass finds what changed in the world model.
struct Follow<'a> {
    key: [u64; 6],
    mark: &'a dyn Fn() -> Option<PhysicalMark>,
    changed: &'a dyn Fn(&PhysicalMark) -> Option<Vec<ObjectId>>,
}

impl Passes {
    /// Both passes over every body, every step.
    pub fn full() -> Passes {
        Passes::default()
    }

    /// The passes over what is active, and with `check`, the full ones beside them.
    pub fn active(check: bool) -> Passes {
        Passes { active: true, check, ..Passes::default() }
    }

    /// Goes on with what `copy` found, whose physics world comes with it (a swap): the inputs name that world's
    /// generation, so the next step finds them unchanged and goes over no body. The settings and the counts stay.
    pub fn go_on_from(&mut self, copy: Passes) {
        let Passes { active: _, check: _, misses, skips: _, still: _, clean } = copy;
        self.misses += misses;
        self.clean = clean;
    }

    /// What was found, for whoever goes on with the physics world ([`Self::go_on_from`]). Nothing stays here.
    pub(crate) fn hand_on(&mut self) -> Passes {
        Passes { clean: self.clean.take(), ..Passes::default() }
    }
}

/// Bring the hand bodies in line with the world model's hands, before a frame's step: a body for every physical
/// hand, driven towards its target, and no other body that the world model does not list as physical. `hands` is
/// the world model's [`WorldModel::hands`], in id order. Returns the number of refused physics calls (faults, 3.1),
/// and how the holds are stepped, for [`Holds::step`]. With `grab_ns`, adds the
/// time the grab joints' pass took (the replay costs, crate::costs). `passes` says whether the passes run over every
/// body or over what is active, and keeps what the latter reuses.
#[allow(clippy::too_many_arguments)]
pub fn sync<W: WorldModel + ?Sized>(
    world: &W,
    physics: &mut PhysicsWorld,
    hands: &[HandRow],
    origin: Pos,
    rate: SimRate,
    frame: Frame,
    grab_ns: Option<&mut u64>,
    passes: &mut Passes,
) -> (u64, Holds) {
    let claims = world.claims();
    let owners = if world.physical_players() { player_bodies(&world.players()) } else { Vec::new() };
    let physical_hands = physical_hands(hands, &claims);
    // A body the world model lists neither as a physical object nor as a physical hand: a hand that opened, changed
    // mode or is gone. Players are crate::players's, synced before the hands.
    let Some(key) = passes.active.then(|| world.physical_key()).flatten() else {
        passes.clean = None;
        let mut bodies = world.physical();
        bodies.sort_unstable();
        return sync_with(
            world.settings().gravity,
            physics,
            hands,
            &owners,
            &claims,
            &physical_hands,
            &Listed { is: &|id| bodies.binary_search(&id).is_ok(), all: &|| bodies.clone(), follow: None },
            origin,
            rate,
            frame,
            grab_ns,
            passes,
        );
    };
    let all = || {
        let mut bodies = world.physical();
        bodies.sort_unstable();
        bodies
    };
    let (mark, changed) = (|| world.physical_mark(), |m: &PhysicalMark| world.physical_changed(m));
    let listed = Listed {
        is: &|id| world.is_physical(id),
        all: &all,
        follow: Some(Follow { key, mark: &mark, changed: &changed }),
    };
    sync_with(
        world.settings().gravity,
        physics,
        hands,
        &owners,
        &claims,
        &physical_hands,
        &listed,
        origin,
        rate,
        frame,
        grab_ns,
        passes,
    )
}

/// Each member's player body, for the hands that ride one ([`Rider`]).
pub(crate) fn player_bodies(rows: &[PlayerRow]) -> Vec<(MemberKey, ObjectId)> {
    rows.iter().map(|r| (r.owner, r.body)).collect()
}

/// How this frame's holds are stepped ([`sync`]): each grab's reach, and for physics-based players, the holds on their
/// bodies and the hands that ride them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Holds {
    pub reaches: Vec<(JointKey, HoldReach)>,
    pub carried: Vec<Carried>,
    pub riders: Vec<Rider>,
}

impl Holds {
    /// The frame's physics step with them.
    pub fn step(&self, physics: &mut PhysicsWorld, dt: f32) -> Result<(), PhysicsError> {
        physics.step_carrying(dt, &self.reaches, &self.carried, &self.riders)
    }
}

/// Of `hands`, those whose bodies are physical this frame ([`is_physical`]), with what `claims` holds.
fn physical_hands<'a>(hands: &'a [HandRow], claims: &[ClaimRow]) -> Vec<&'a HandRow> {
    let mut holding: Vec<ObjectId> = claims.iter().map(|c| c.hand).filter(|&h| h != ObjectId::NONE).collect();
    holding.sort_unstable();
    holding.dedup();
    hands.iter().filter(|h| is_physical(h, holding.binary_search(&h.hand).is_ok())).collect()
}

/// What [`sync`] reads from the world model besides its hands: its claims, its physical objects and gravity. Track R's
/// shadow group replay (crate::reach_probe) records them per frame, to drive a scratch world's hands as [`sync`] would.
#[derive(Clone, Debug)]
pub(crate) struct SyncInputs {
    /// Each physics-based player's body, by its member; empty in a world of walked players.
    pub owners: Vec<(MemberKey, ObjectId)>,
    pub claims: Vec<ClaimRow>,
    pub physical: Vec<ObjectId>,
    pub gravity: [f32; 3],
}

/// [`sync`] from recorded world model inputs, with the full passes (the shadow's scratch world: crate::reach_probe).
pub(crate) fn sync_recorded(
    inputs: &SyncInputs,
    physics: &mut PhysicsWorld,
    hands: &[HandRow],
    origin: Pos,
    rate: SimRate,
    frame: Frame,
) -> (u64, Holds) {
    let physical_hands = physical_hands(hands, &inputs.claims);
    let mut bodies = inputs.physical.clone();
    bodies.sort_unstable();
    let mut passes = Passes::full();
    let (claims, owners, gravity) = (&inputs.claims, &inputs.owners, inputs.gravity);
    let hold = &physical_hands;
    let listed = Listed { is: &|id| bodies.binary_search(&id).is_ok(), all: &|| bodies.clone(), follow: None };
    sync_with(gravity, physics, hands, owners, claims, hold, &listed, origin, rate, frame, None, &mut passes)
}

/// The stale bodies ([`Clean`]) among those that can be, in id order, parked ones too: `None` where nothing can have
/// become stale since the latest pass. It goes over every body where it can't be told which can.
fn stale_bodies(
    physics: &PhysicsWorld,
    physical_hands: &[&HandRow],
    hand_ids: &[ObjectId],
    listed: &Listed,
    clean: Option<&Clean>,
) -> Option<Vec<ObjectId>> {
    let stale = |id: &ObjectId, physical: &dyn Fn(ObjectId) -> bool| {
        !physical(*id) && !physical_hands.iter().any(|h| h.hand == *id) && !physics.is_player(*id)
    };
    let since = |c: &Clean| -> Option<Vec<ObjectId>> {
        let follow = listed.follow.as_ref()?;
        let mut ids = if c.key == follow.key { Vec::new() } else { (follow.changed)(c.world.as_ref()?)? };
        if c.bodies != physics.bodies_gen() {
            ids.extend(physics.bodies_added_since(c.bodies)?);
        }
        ids.extend(c.hands.iter().chain(&c.owed));
        ids.sort_unstable();
        ids.dedup();
        ids.retain(|id| physics.has_body(*id) && stale(id, listed.is));
        Some(ids)
    };
    if physics.is_poisoned() {
        let all = (listed.all)();
        return Some(physics.objects().filter(|id| stale(id, &|id| all.binary_search(&id).is_ok())).collect());
    }
    if let Some(c) = clean {
        let same = listed.follow.as_ref().is_some_and(|f| f.key == c.key) && c.bodies == physics.bodies_gen();
        if same && c.hands == hand_ids && c.owed.is_empty() {
            return None;
        }
        if let Some(ids) = since(c) {
            return Some(ids);
        }
    }
    let all = (listed.all)();
    Some(physics.objects().filter(|id| stale(id, &|id| all.binary_search(&id).is_ok())).collect())
}

/// [`sync`] on the world model's physical objects as `listed` gives them, under the world model's `gravity`.
#[allow(clippy::too_many_arguments)]
fn sync_with(
    gravity: [f32; 3],
    physics: &mut PhysicsWorld,
    hands: &[HandRow],
    owners: &[(MemberKey, ObjectId)],
    claims: &[ClaimRow],
    physical_hands: &[&HandRow],
    listed: &Listed,
    origin: Pos,
    rate: SimRate,
    frame: Frame,
    grab_ns: Option<&mut u64>,
    passes: &mut Passes,
) -> (u64, Holds) {
    // L4's masked chase: a parked hand or body is the replaced history's (at P0) and is never written, so the sync
    // drives and grabs the reach only. `listed` keeps the parked ones: only what a hand holds is asked about below.
    let kept_hands: Vec<&HandRow>;
    let physical_hands = if physics.parked().is_some() {
        kept_hands = physical_hands.iter().copied().filter(|h| !physics.is_parked(h.hand)).collect();
        &kept_hands[..]
    } else {
        physical_hands
    };
    let mut hand_ids: Vec<ObjectId> = physical_hands.iter().map(|h| h.hand).collect();
    hand_ids.sort_unstable();
    let mut faults: u64 = 0;
    let found = stale_bodies(physics, physical_hands, &hand_ids, listed, passes.clean.as_ref());
    if passes.check {
        let full = stale_bodies(physics, physical_hands, &hand_ids, listed, None).unwrap_or_default();
        let found = found.as_deref().unwrap_or_default();
        let one = |a: &[ObjectId], b: &[ObjectId]| a.iter().filter(|id| b.binary_search(id).is_err()).count() as u64;
        passes.misses += one(&full, found) + one(found, &full);
    }
    match found {
        None => passes.skips += 1,
        Some(stale) => {
            let mut owed = Vec::new();
            for id in stale {
                // L4's in-place replay: a parked body (another member's hand outside the reach) is the live world's at p,
                // so it stays for now.
                if physics.is_parked(id) {
                    owed.push(id);
                } else if physics.remove_body(id).is_err() {
                    faults += 1;
                    owed.push(id);
                }
            }
            passes.clean = listed.follow.as_ref().map(|f| Clean {
                key: f.key,
                bodies: physics.bodies_gen(),
                hands: hand_ids,
                world: (f.mark)(),
                owed,
            });
        }
    }
    // Only now: a hand whose time stands still is no hand that is gone.
    let physical_hands: Vec<&HandRow> =
        physical_hands.iter().copied().filter(|h| !passes.still.contains(&h.hand)).collect();
    let still = &passes.still;
    let claims: Vec<ClaimRow> = claims.iter().copied().filter(|c| !still.contains(&c.hand)).collect();
    let (claims, moves) = (&claims[..], |id: ObjectId| (listed.is)(id) && !still.contains(&id));
    let g = (gravity[0] * gravity[0] + gravity[1] * gravity[1] + gravity[2] * gravity[2]).sqrt();
    let mut riders: Vec<Rider> = Vec::new();
    for hand in physical_hands {
        let body = owners.iter().find(|(m, _)| *m == hand.owner).map(|&(_, b)| b);
        if let Some(player) = body.filter(|&b| physics.is_legged_player(b)) {
            let holding = claims.iter().any(|c| c.hand == hand.hand && physics.has_body(c.object));
            match drive_rider(physics, hand, player, holding, origin, rate, frame) {
                Ok(()) => riders.push(Rider { hand: hand.hand, player }),
                Err(_) => faults += 1,
            }
            faults += u64::from(physics.set_contact_cap(hand.hand, Some(RIDER_PUSH)).is_err());
            continue;
        }
        let held: Vec<ObjectId> =
            claims.iter().filter(|c| c.hand == hand.hand && physics.has_body(c.object)).map(|c| c.object).collect();
        faults += u64::from(drive(physics, hand, &held, origin, rate, frame, g).is_err());
        // The hand pushes with at most its strength (the user's ruling of 2026-11-27: "apply at most an impulse of
        // 110N when hands collide with an object"), set every frame from its row, as the physics keeps it in no image.
        faults += u64::from(physics.set_contact_cap(hand.hand, Some(strength_of(hand.strength))).is_err());
    }
    let t = grab_ns.is_some().then(std::time::Instant::now);
    if !owners.is_empty() {
        faults += grabs_with_riders(physics, claims, &moves, hands, &riders, still);
    } else if passes.active && !physics.is_poisoned() {
        let held = held_objects(physics, claims, &moves);
        if passes.check {
            let all: Vec<ObjectId> = (listed.all)().into_iter().filter(|x| !still.contains(x)).collect();
            passes.misses += grab_misses(physics, claims, &all, &held);
        }
        faults += grabs(physics, claims, &held, hands);
        debug_assert_eq!(passes.misses, 0, "the hand sync's active passes disagree with the full ones at {frame:?}");
    } else {
        let all: Vec<ObjectId> = (listed.all)().into_iter().filter(|x| !still.contains(x)).collect();
        faults += grabs(physics, claims, &all, hands);
    }
    if let (Some(ns), Some(t)) = (grab_ns, t) {
        *ns += crate::costs::since(t);
    }
    let reaches = reaches_with(physics, claims, &riders, 1.0 / rate.hz() as f32, gravity);
    let mut carried: Vec<Carried> = Vec::new();
    if !riders.is_empty() {
        for c in claims.iter().filter(|c| player_of(&riders, c.hand).is_some()) {
            let hold = body_hold_key(c.object, c.hand);
            if reaches.iter().any(|&(k, _)| k == hold) && carried.iter().all(|x| x.hold != hold) {
                carried.push(Carried { hold, hand: c.hand });
            }
        }
    }
    (faults, Holds { reaches, carried, riders })
}

/// The player whose body `hand` rides, if it does.
fn player_of(riders: &[Rider], hand: ObjectId) -> Option<ObjectId> {
    riders.iter().find(|r| r.hand == hand).map(|r| r.player)
}

/// The objects [`grabs`] can act on, sorted: of the `physical` ones that aren't parked, those a claim names with a hand, and those
/// with a grab joint (each joint's `b`, so a key that is not its object's [`grab_key`] is still found, and checked as the
/// full pass checks it). Every arm of `grabs` needs a grab joint under the object's key or a claim with a hand, so `grabs` over
/// these makes the same calls, in the same order, as over every body (@design-reviewer).
fn held_objects(physics: &PhysicsWorld, claims: &[ClaimRow], physical: &dyn Fn(ObjectId) -> bool) -> Vec<ObjectId> {
    let joined = physics.grab_joints().filter_map(|k| physics.joint_objects(k).and_then(|(_, b)| b));
    let mut ids: Vec<ObjectId> = claims
        .iter()
        .filter(|c| c.hand != ObjectId::NONE)
        .map(|c| c.object)
        .chain(joined)
        .filter(|&id| physical(id) && !physics.is_parked(id))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// The check beside the grab pass over `held` ([`Passes::check`]): each unparked object of `bodies` outside `held` that
/// the full pass would act on, and each grab joint not under its object's [`grab_key`] (only [`hold`] makes grab joints,
/// always under that key).
fn grab_misses(physics: &PhysicsWorld, claims: &[ClaimRow], bodies: &[ObjectId], held: &[ObjectId]) -> u64 {
    let hand_of = |id: ObjectId| claims.iter().find(|c| c.object == id && c.hand != ObjectId::NONE).map(|c| c.hand);
    let acts = |object: ObjectId| {
        let key = grab_key(object);
        let hand = hand_of(object).filter(|&hand| physics.has_body(hand) && physics.has_body(object));
        match (physics.joint_kind(key), hand) {
            (Some(JointKind::Grab), None) | (None, Some(_)) => true,
            (Some(JointKind::Grab), Some(hand)) => physics.joint_objects(key).map(|(a, _)| a) != Some(Some(hand)),
            _ => false,
        }
    };
    let missed = |o: ObjectId| held.binary_search(&o).is_err() && !physics.is_parked(o) && acts(o);
    let outside = bodies.iter().filter(|&&o| missed(o)).count() as u64;
    let misplaced = physics
        .grab_joints()
        .filter(|&k| physics.joint_objects(k).and_then(|(_, b)| b).map(grab_key) != Some(k))
        .count();
    outside + misplaced as u64
}

/// How far from its place each held object's spring sees it in this frame's step, m, for
/// [`PhysicsWorld::step_holding`]: world-model.md 8.1's hold bound (@coordinator-opus). The spring asks for a speed of about [`PhysicsWorld::grab_spring_rate`] (`k`) times the error it
/// sees, relative to the hand, so the error is bounded by the room the hand's own speed at the hold (`v_hold`, its
/// turn included) leaves under [`MAX_HAND_PUSH_SPEED`]: `(max_push_speed - v_hold) / k`. A held object kept from its
/// place (pinned by a wall) comes back no faster than the cap however far it was kept, and one that lags a hand moving
/// at the cap catches up only once the hand slows. And it is bounded by the speed the hold can brake from (the tight
/// hold): its spring's force is capped ([`grab_spring`]), so it asks for no more than `sqrt(2 a e)` towards its place,
/// with `e` the object's distance from its place and `a` the deceleration its force cap gives the object along the way
/// it comes, gravity's part included (`F / m + g (up . e^)`, at least 0). Without it a spring capped near its object's
/// weight would ask for a speed it can't stop from: an 8 kg ball lifted by a hand of 110 N came up at 2.6 m/s, went
/// 12 cm past its place and fell 54 cm below it before rising again. The upward part of the error, which holds the
/// object up against gravity, keeps up to the hold's [`support`], so a held object never sags out of the hand; in a
/// world without gravity it has none. With a stiff spring (`k dt` over 1) the spring closes the error it sees within
/// a frame, so a held object kept far from its place comes back at about its reach a frame, below the cap (measured at
/// 60 Hz: 4.65 m/s for a pinned pit ball). Every grab joint of `claims`, keyed once.
pub fn reaches(physics: &PhysicsWorld, claims: &[ClaimRow], dt: f32, gravity: [f32; 3]) -> Vec<(JointKey, HoldReach)> {
    reaches_with(physics, claims, &[], dt, gravity)
}

/// [`reaches`] with the hands that ride a player's body: their holds keep the object's place in the hand all the same.
fn reaches_with(
    physics: &PhysicsWorld,
    claims: &[ClaimRow],
    riders: &[Rider],
    dt: f32,
    gravity: [f32; 3],
) -> Vec<(JointKey, HoldReach)> {
    // The rate depends on the spring's stiffness and damping alone, not its force.
    let per_metre = f64::from(physics.grab_spring_rate(grab_spring(0.0), dt));
    let g = f64::from((gravity[0] * gravity[0] + gravity[1] * gravity[1] + gravity[2] * gravity[2]).sqrt());
    let up = if g > 0.0 { gravity.map(|c| -f64::from(c) / g) } else { [0.0; 3] };
    let support = support(g);
    let mut out: Vec<(JointKey, HoldReach)> = Vec::with_capacity(claims.len());
    let masked = physics.parked().is_some();
    for c in claims {
        let key = match player_of(riders, c.hand) {
            Some(_) => body_hold_key(c.object, c.hand),
            None => grab_key(c.object),
        };
        if physics.joint_kind(key) != Some(JointKind::Grab) || out.iter().any(|&(k, _)| k == key) {
            continue;
        }
        // L4's masked chase: a parked hold is the replaced history's, read at P0; the step leaves it alone.
        if masked && (physics.is_parked(c.object) || physics.is_parked(c.hand)) {
            continue;
        }
        let poses =
            (physics.pose(c.hand), physics.grab_anchor(key), physics.pose(c.object), physics.grab_object_anchor(key));
        let error = match poses {
            (Ok(hand), Ok(anchor), Ok(object), Ok(on)) => {
                let (r, s) = (rotate(hand.rotation, anchor), rotate(object.rotation, on));
                [0usize, 1, 2].map(|i| hand.position[i] + f64::from(r[i]) - object.position[i] - f64::from(s[i]))
            }
            _ => [0.0; 3],
        };
        let e = error.iter().map(|c| c * c).sum::<f64>().sqrt();
        let brake = match (physics.grab_force(key), physics.mass(c.object)) {
            (Ok(force), Ok(mass)) if e > 0.0 && mass > 0.0 => {
                let along = (0..3).map(|i| up[i] * error[i]).sum::<f64>() / e;
                let a = (f64::from(force) / f64::from(mass) + g * along).max(0.0);
                (2.0 * a * e).sqrt()
            }
            _ => f64::INFINITY,
        };
        // A holding hand has no speed cap (the user's ruling of 2026-11-26), so the hold's own force, the speed it
        // can brake from, is the only bound: a held object kept from its place comes back as fast as its grip pulls.
        // At most the error itself, which is all the spring sees anyway: the brake bound is infinite for an object at
        // its place (or one whose force or mass can't be read), and pe-physics refuses a step with an infinite reach.
        let reach = (brake / per_metre).min(e);
        out.push((key, HoldReach { reach: reach as f32, support: support as f32 }));
    }
    out
}

/// One physical hand's body for `frame`: made at its target if it has none, else driven, coasting or holding.
/// `held` are the objects its claims hold, in id order, which a jump carries with it; `g` is gravity's magnitude.
fn drive(
    physics: &mut PhysicsWorld,
    hand: &HandRow,
    held: &[ObjectId],
    origin: Pos,
    rate: SimRate,
    frame: Frame,
    g: f32,
) -> Result<(), PhysicsError> {
    // A late pose's preview drives the body where the step of the pose and the coast since would have left it
    // ([`HandRow::body_target`]), instead of coasting it on at the velocity the last re-step left.
    let target = Pose { position: (hand.body_target.unwrap_or(hand.target) - origin).0, rotation: hand.rotation };
    if !physics.has_body(hand.hand) {
        let shape = ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: HAND_RADIUS });
        let desc = BodyDesc::new(BodyKind::Kinematic, target.position).with_rotation(target.rotation).with_shape(shape);
        return physics.add_body(hand.hand, &desc);
    }
    let dt = 1.0 / rate.hz() as f32;
    if hand.body_target.is_none() && coasts(hand, rate, frame) {
        let (linear, angular) = physics.velocity(hand.hand)?;
        let speed = linear.iter().map(|v| v * v).sum::<f32>().sqrt();
        let scale = if speed > COAST_SPEED { COAST_SPEED / speed } else { 1.0 };
        return physics.set_velocity(hand.hand, linear.map(|v| v * scale), angular);
    }
    // Within the span, or after it and any coast: to the target. After a coast that is back to where the world's
    // hand is, so a body never parks away from the hand everyone sees (@design-reviewer's Low on 52575b48).
    let now = physics.pose(hand.hand)?;
    let mut carried = Vec::with_capacity(held.len());
    for &object in held {
        let at = physics.pose(object)?;
        carried.push((object, at, carry(&now, &target, &at)));
    }
    // The move's farthest point: the hand's own, or that of something it holds.
    let farthest = carried
        .iter()
        .map(|(_, at, to)| distance(at.position, to.position))
        .fold(distance(now.position, target.position), f64::max);
    // A hand that holds something has no speed cap (the user's ruling of 2026-11-26: "remove any
    // maximum throw speed (for v1); the grip strength should be what governs maximum throw speed"), so its move in a
    // frame can't tell a teleport from a fast swing. What tells them apart is a jump away from the hand's own motion:
    // how far the move lands from where the hand's velocity would have taken it and what it holds.
    let holding = !held.is_empty();
    let jump = if holding {
        jump_from_motion(physics.velocity(hand.hand)?, &now, &target, &carried, f64::from(dt))
    } else {
        farthest
    };
    if jump > teleport_distance(rate) {
        // A body slowed by the cap in the last frame trails its target, so this is a trailing placement: it carries a
        // held object only where no static geometry lies in its way, so a held object never passes through a wall
        // (@coordinator-opus); one left behind stays where it is, held by its spring. A body that was
        // not slowed reached its target, so the move is the target's own jump, a teleport, which carries what the
        // hand holds through whatever lies between (world-model.md 8.1).
        let trailing = was_slowed(physics, hand.hand, &now, &carried)?;
        // Placed, not swept, with no velocity: a body placed into others while moving would hit them at its speed
        // plus the push-out (measured: 14.8 m/s at a 10 m/s cap when velocities were kept).
        physics.set_state(hand.hand, target, [0.0; 3], [0.0; 3])?;
        for (object, _, carried) in carried {
            let to = placed(physics, hand, &target, object, carried, g)?;
            if trailing && physics.static_in_way(object, &to)? {
                continue;
            }
            physics.set_state(object, to, [0.0; 3], [0.0; 3])?;
        }
        return Ok(());
    }
    if holding {
        return physics.set_target(hand.hand, target, dt, true);
    }
    let cap = MAX_HAND_PUSH_SPEED * f64::from(dt);
    let to = if farthest > cap { towards(&now, &target, cap / farthest) } else { target };
    physics.set_target(hand.hand, to, dt, true)
}

/// One physical hand of a physics-based player for `frame`, riding `player`'s body: driven to where the hand's place on
/// the body will be if the player goes on at its velocity, which [`Holds::step`] corrects after the step by what the
/// step changed. Its own motion is the one relative to the player, so [`drive`]'s rules read as there with the player
/// standing still: the span and the coast, the cap for a hand that holds nothing, and the teleport. A room-scale step
/// shows up as the hand's own motion, since the step gives the body no velocity: that is what pulls a held object along
/// when a player walks around their room. A teleport places
/// the hand alone. What it holds stays where it is, and the hold pulls it, so nothing held ever moves without a reaction.
/// A late pose's preview ([`HandRow::body_target`]) isn't used here.
fn drive_rider(
    physics: &mut PhysicsWorld,
    hand: &HandRow,
    player: ObjectId,
    holding: bool,
    origin: Pos,
    rate: SimRate,
    frame: Frame,
) -> Result<(), PhysicsError> {
    let place = Pose { position: (hand.target - origin).0, rotation: hand.rotation };
    let (body, _) = physics.velocity(player)?;
    if !physics.has_body(hand.hand) {
        let shape = ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: HAND_RADIUS });
        let desc = BodyDesc::new(BodyKind::Kinematic, place.position)
            .with_rotation(place.rotation)
            .with_shape(shape)
            .part_of(player);
        physics.add_body(hand.hand, &desc)?;
        return physics.set_velocity(hand.hand, body, [0.0; 3]);
    }
    let dt = 1.0 / rate.hz() as f32;
    let (linear, angular) = physics.velocity(hand.hand)?;
    let own = [0usize, 1, 2].map(|i| linear[i] - body[i]);
    if coasts(hand, rate, frame) {
        let speed = own.iter().map(|v| v * v).sum::<f32>().sqrt();
        let scale = if speed > COAST_SPEED { COAST_SPEED / speed } else { 1.0 };
        return physics.set_velocity(hand.hand, [0usize, 1, 2].map(|i| body[i] + own[i] * scale), angular);
    }
    let now = physics.pose(hand.hand)?;
    let led = |v: [f32; 3]| [0usize, 1, 2].map(|i| now.position[i] + f64::from(v[i]) * f64::from(dt));
    let jump = if holding { distance(led(own), place.position) } else { distance(now.position, place.position) };
    if jump > teleport_distance(rate) {
        return physics.set_state(hand.hand, place, body, [0.0; 3]);
    }
    let cap = MAX_HAND_PUSH_SPEED * f64::from(dt);
    let far = distance(now.position, place.position);
    let mut to = if !holding && far > cap { towards(&now, &place, cap / far) } else { place };
    to.position = [0usize, 1, 2].map(|i| to.position[i] + f64::from(body[i]) * f64::from(dt));
    physics.set_target(hand.hand, to, dt, true)
}

/// Whether a hand coasts in `frame`: past its newest input's span, within [`COAST`] of it, and the input came as part of
/// a stream (within its predecessor's span plus [`COAST`]).
fn coasts(hand: &HandRow, rate: SimRate, frame: Frame) -> bool {
    let span_end = hand.stamp.0.saturating_add(u64::from(hand.span));
    let coast = frames_ceil(COAST, rate.hz());
    let streamed = hand
        .previous
        .is_some_and(|(stamp, span)| hand.stamp.0 <= stamp.0.saturating_add(u64::from(span)).saturating_add(coast));
    frame.0 >= span_end && streamed && frame.0 < span_end.saturating_add(coast)
}

/// How far a holding hand's move from `now` to `target` lands from where its velocity `(v, w)` (the physics', which a
/// kinematic body keeps from its last move) would have taken it in a frame of `dt` s, m: at the hand itself and at
/// each held object (`carried`: its pose now, and where the move carries it). A steady swing at any speed lands where
/// its motion leads, so only a jump is far from it: a tracking glitch, a teleport, or a body made or placed at rest
/// whose hand is already moving fast.
fn jump_from_motion(
    (v, w): ([f32; 3], [f32; 3]),
    now: &Pose,
    target: &Pose,
    carried: &[(ObjectId, Pose, Pose)],
    dt: f64,
) -> f64 {
    let led = |p: [f64; 3], to: [f64; 3]| {
        let r = [0usize, 1, 2].map(|i| (p[i] - now.position[i]) as f32);
        distance(to, [0usize, 1, 2].map(|i| p[i] + point_velocity(v, w, r)[i] * dt))
    };
    carried.iter().map(|(_, at, to)| led(at.position, to.position)).fold(led(now.position, target.position), f64::max)
}

/// Where a placement of `hand`'s body at `target` puts `object`, which `carried` would put at its offset in the hand
/// (@design-reviewer's L1 on 980e6ba7, @coordinator-opus): a light hold ([`follows_tightly`]) at its
/// place in the hand, the grab's anchor on the object at its anchor on the hand at `target`, since the hand could lift it there anyway and a light object
/// that lagged would otherwise keep its lag through every placement (a hand kept at 1.5 times the cap for 2 s left a
/// pit ball 1.1-3.3 m behind; now about 0.2 m); a heavy one, or one with no grab joint from this hand yet, at
/// `carried`, so a placement never lifts what the strength can't. Its rotation relative to the hand is `carried`'s
/// either way.
fn placed(
    physics: &PhysicsWorld,
    hand: &HandRow,
    target: &Pose,
    object: ObjectId,
    carried: Pose,
    g: f32,
) -> Result<Pose, PhysicsError> {
    let key = grab_key(object);
    if physics.joint_kind(key) != Some(JointKind::Grab)
        || physics.joint_objects(key).map(|(a, _)| a) != Some(Some(hand.hand))
        || !follows_tightly(hand.strength, physics.mass(object)?, g)
    {
        return Ok(carried);
    }
    let r = rotate(target.rotation, physics.grab_anchor(key)?);
    let s = rotate(carried.rotation, physics.grab_object_anchor(key)?);
    Ok(Pose {
        position: [0usize, 1, 2].map(|i| target.position[i] + f64::from(r[i]) - f64::from(s[i])),
        rotation: carried.rotation,
    })
}

/// Whether the hand's body moved at the cap in the last frame, at itself or at a held object (`carried`: each held
/// object, where it is, where the hand would carry it): then it was slowed, and trails its target. A kinematic body
/// keeps the velocity its last move gave it until the next, so this reads only the physics state, which a rollback
/// restores. A margin of 0.1 % keeps a move at exactly the cap counted through rounding.
fn was_slowed(
    physics: &PhysicsWorld,
    hand: ObjectId,
    now: &Pose,
    carried: &[(ObjectId, Pose, Pose)],
) -> Result<bool, PhysicsError> {
    let (v, w) = physics.velocity(hand)?;
    let limit = 0.999 * MAX_HAND_PUSH_SPEED;
    let fast = |r: [f32; 3]| point_speed(v, w, r) >= limit;
    Ok(fast([0.0; 3])
        || carried.iter().any(|(_, at, _)| fast([0usize, 1, 2].map(|i| (at.position[i] - now.position[i]) as f32))))
}

/// The speed of the point `r` from a body's origin, for the body's linear and angular velocity `v` and `w`.
fn point_speed(v: [f32; 3], w: [f32; 3], r: [f32; 3]) -> f64 {
    let at = point_velocity(v, w, r);
    (at[0] * at[0] + at[1] * at[1] + at[2] * at[2]).sqrt()
}

/// The velocity of the point `r` from a body's origin, `v + w x r`, for the body's linear and angular velocity.
fn point_velocity(v: [f32; 3], w: [f32; 3], r: [f32; 3]) -> [f64; 3] {
    [v[0] + w[1] * r[2] - w[2] * r[1], v[1] + w[2] * r[0] - w[0] * r[2], v[2] + w[0] * r[1] - w[1] * r[0]]
        .map(f64::from)
}

/// The pose a fraction `f` of the way from `from` to `to`: the position along the straight line, the rotation along
/// the straight line between the two quaternions (the shorter way round), normalized. It needs no transcendental
/// function, so every machine computes the same bits.
fn towards(from: &Pose, to: &Pose, f: f64) -> Pose {
    let a = from.rotation;
    let mut b = to.rotation;
    if a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3] < 0.0 {
        b = b.map(|c| -c);
    }
    let g = f as f32;
    Pose {
        position: [0usize, 1, 2].map(|i| from.position[i] + f * (to.position[i] - from.position[i])),
        rotation: normalized([0usize, 1, 2, 3].map(|i| a[i] + g * (b[i] - a[i]))),
    }
}

/// Whether `id` is a hand's: the bodies [`sync`] made, which never write poses or `BodyState` rows back to the
/// world model. `hands` is in id order.
pub fn is_hand(hands: &[HandRow], id: ObjectId) -> bool {
    hands.binary_search_by_key(&id, |h| h.hand).is_ok()
}

/// The key of the grab joint that holds `object`: one per object, as a claim is (world-model.md 7.2).
pub fn grab_key(object: ObjectId) -> JointKey {
    let mut h = Hasher::new("pe-replica.grab");
    h.write_u128(object.to_u128());
    let bytes = h.finish().0;
    JointKey(u64::from_le_bytes(bytes[..8].try_into().expect("8 bytes")))
}

/// The grab joints for `claims`, after the hands are driven: one for each claim by a hand with a body on an object
/// with one, and none other. `bodies` are the world model's physical objects, in id order: every object a grab
/// joint can hold, so probing their keys finds every grab joint (a removed body takes its joints with it). A parked
/// one's joint is the replaced history's and stays. `hands` are the world model's, in id order, for each holder's
/// strength.
fn grabs(physics: &mut PhysicsWorld, claims: &[ClaimRow], bodies: &[ObjectId], hands: &[HandRow]) -> u64 {
    let mut faults = 0;
    let held = |id: ObjectId| claims.iter().find(|c| c.object == id && c.hand != ObjectId::NONE).map(|c| c.hand);
    // A hand with a body is one of `hands` (`sync` removes any other), so a missing one never holds.
    let strength = |hand: ObjectId| hands.binary_search_by_key(&hand, |h| h.hand).map_or(0.0, |i| hands[i].strength);
    for &object in bodies {
        if physics.is_parked(object) {
            continue;
        }
        let key = grab_key(object);
        let joint = physics.joint_kind(key);
        let hand = held(object).filter(|&hand| physics.has_body(hand) && physics.has_body(object));
        match (joint, hand) {
            (Some(JointKind::Grab), None) => faults += u64::from(physics.remove_joint(key).is_err()),
            (None, Some(hand)) => faults += u64::from(hold(physics, key, hand, object, strength(hand)).is_err()),
            // A renewing grab that names another of its author's hands moves the claim to it (world-model.md 7.2), so
            // the joint is made again from that hand, holding the object where it is (@design-reviewer's Medium on
            // cc037c10).
            (Some(JointKind::Grab), Some(hand)) if physics.joint_objects(key).map(|(a, _)| a) != Some(Some(hand)) => {
                faults += u64::from(physics.remove_joint(key).is_err());
                faults += u64::from(hold(physics, key, hand, object, strength(hand)).is_err());
            }
            _ => {}
        }
    }
    faults
}

/// The key of the hold of `object` by `hand` on its physics-based player's body. The hand is in it because the joint is
/// from the body, whichever of the player's hands holds, and its frame is that hand's.
pub fn body_hold_key(object: ObjectId, hand: ObjectId) -> JointKey {
    let mut h = Hasher::new("pe-replica.hold");
    h.write_u128(object.to_u128());
    h.write_u128(hand.to_u128());
    let bytes = h.finish().0;
    JointKey(u64::from_le_bytes(bytes[..8].try_into().expect("8 bytes")))
}

/// The key of the joint that keeps `object` and the hand holding it apart: that hand's body never pushes what it holds.
fn apart_key(object: ObjectId) -> JointKey {
    let mut h = Hasher::new("pe-replica.apart");
    h.write_u128(object.to_u128());
    let bytes = h.finish().0;
    JointKey(u64::from_le_bytes(bytes[..8].try_into().expect("8 bytes")))
}

/// [`grabs`] in a world of physics-based players: a claim by a hand that rides a body gets a hold from that body
/// ([`PhysicsWorld::add_hold`]) and a joint that keeps the object and the hand's own body apart, any other hand the
/// grab [`grabs`] gives it, and every other hold goes, but for those of what is `still`. Over the joints there are and the claims, in key and id order.
fn grabs_with_riders(
    physics: &mut PhysicsWorld,
    claims: &[ClaimRow],
    physical: &dyn Fn(ObjectId) -> bool,
    hands: &[HandRow],
    riders: &[Rider],
    still: &BTreeSet<ObjectId>,
) -> u64 {
    let mut faults = 0;
    // Each held object's hand, by its first claim, as `grabs` takes it.
    let mut held: BTreeMap<ObjectId, ObjectId> = BTreeMap::new();
    let there = |id: ObjectId| physical(id) && !physics.is_parked(id);
    for c in claims.iter().filter(|c| c.hand != ObjectId::NONE && there(c.object)) {
        if physics.has_body(c.hand) && physics.has_body(c.object) {
            held.entry(c.object).or_insert(c.hand);
        }
    }
    let key_of = |object: ObjectId, hand: ObjectId| match player_of(riders, hand) {
        Some(_) => body_hold_key(object, hand),
        None => grab_key(object),
    };
    let stale = |physics: &PhysicsWorld, kind: JointKind, key: JointKey| {
        let Some((a, Some(object))) = physics.joint_objects(key) else { return true };
        if still.contains(&object) {
            return false;
        }
        let Some(&hand) = held.get(&object) else { return true };
        match kind {
            JointKind::Apart => key != apart_key(object) || a != Some(hand) || player_of(riders, hand).is_none(),
            _ => key != key_of(object, hand) || a != player_of(riders, hand).or(Some(hand)),
        }
    };
    for kind in [JointKind::Grab, JointKind::Apart] {
        let gone: Vec<JointKey> = physics.joints_of(kind).filter(|&k| stale(physics, kind, k)).collect();
        for key in gone {
            faults += u64::from(physics.remove_joint(key).is_err());
        }
    }
    let strength = |hand: ObjectId| hands.binary_search_by_key(&hand, |h| h.hand).map_or(0.0, |i| hands[i].strength);
    for (&object, &hand) in &held {
        let key = key_of(object, hand);
        let Some(player) = player_of(riders, hand) else {
            if physics.joint_kind(key).is_none() {
                faults += u64::from(hold(physics, key, hand, object, strength(hand)).is_err());
            }
            continue;
        };
        if physics.joint_kind(key).is_none() {
            let spring = grab_spring(strength(hand));
            let made = hold_points(physics, hand, object).and_then(|(on_hand, on_object)| {
                physics.add_hold(key, player, hand, object, on_hand, on_object, spring)
            });
            faults += u64::from(made.is_err());
        }
        let apart = apart_key(object);
        if physics.joint_kind(apart).is_none() {
            faults += u64::from(physics.add_joint(apart, &JointDesc::Apart { a: hand, b: object }).is_err());
        }
    }
    faults
}

/// How near its centre of mass, m, the point a hand takes hold of must be for the object to be held by that centre
/// instead of the point: the hand's radius, so an object that fits in the hand (a pit ball, 3 cm from its centre to
/// the point) is held as a held ball always was (@coordinator-opus's ruling of 2026-11-28, after @fable-reviewer).
/// Held by a point off its centre, such an object follows a fast hand loosely: its rotation leads its centre, and a
/// spin past Box3D's eighth of a turn a frame turns the point away (measured on a pit ball: a 0.6 m arc at 20 m/s
/// 10 mm from its place, a 60 rad/s twist 35 mm, against 1.8 mm and 9.4 mm by its centre). Larger objects, the user's
/// ruling's ("grab them by the point i grab"), are held by the point. The centre of mass, not the origin: held there,
/// a compound object's weight doesn't turn it (for a single shape at its origin the two are the same).
pub const CENTRE_HOLD_RADIUS: f32 = crate::world::HAND_RADIUS;

/// A grab joint from `hand` to `object`, holding the object where it is now in the hand, with the spring
/// [`grab_spring`] gives for the hand's `strength`.
fn hold(
    physics: &mut PhysicsWorld,
    key: JointKey,
    hand: ObjectId,
    object: ObjectId,
    strength: f32,
) -> Result<(), PhysicsError> {
    let (anchor_a, anchor_b) = hold_points(physics, hand, object)?;
    let desc = JointDesc::Grab {
        a: Some(hand),
        b: object,
        anchor_a,
        anchor_b,
        max_force: 0.0,
        max_torque: 0.0,
        spring: Some(grab_spring(strength)),
    };
    physics.add_joint(key, &desc)
}

/// Where `hand` holds `object`, taking hold of it where both are now: the place in the hand and the point on the object.
fn hold_points(physics: &PhysicsWorld, hand: ObjectId, object: ObjectId) -> Result<([f32; 3], [f32; 3]), PhysicsError> {
    let h = physics.pose(hand)?;
    let o = physics.pose(object)?;
    // Held by the point the hand took hold of (the user's ruling of 2026-11-27): the object's point
    // nearest the hand's centre, the centre itself when the hand is inside the object; by its centre of mass when
    // that point is within [`CENTRE_HOLD_RADIUS`] of it (an object that fits in the hand).
    let point = physics.nearest_point(object, h.position)?;
    let centre = physics.local_center(object)?;
    let near = (0..3).map(|i| (point[i] - centre[i]).powi(2)).sum::<f32>() <= CENTRE_HOLD_RADIUS * CENTRE_HOLD_RADIUS;
    let anchor_b = if near { centre } else { point };
    let at = rotate(o.rotation, anchor_b);
    let offset = [0usize, 1, 2].map(|i| o.position[i] + f64::from(at[i]) - h.position[i]);
    Ok((inverse_rotate(h.rotation, offset.map(|c| c as f32)), anchor_b))
}

/// Where `p` goes when what holds it moves rigidly from `from` to `to`: its place and rotation relative to `from`,
/// kept relative to `to`.
fn carry(from: &Pose, to: &Pose, p: &Pose) -> Pose {
    let offset = [p.position[0] - from.position[0], p.position[1] - from.position[1], p.position[2] - from.position[2]];
    let moved = rotate(to.rotation, inverse_rotate(from.rotation, offset.map(|c| c as f32)));
    Pose {
        position: [0usize, 1, 2].map(|i| to.position[i] + f64::from(moved[i])),
        rotation: normalized(mul(to.rotation, mul(conjugate(from.rotation), p.rotation))),
    }
}

fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f64>().sqrt()
}

/// `v` turned by the unit quaternion `q` (x, y, z, w).
fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let u = [q[0], q[1], q[2]];
    let w = q[3];
    let cross =
        |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let t = cross(u, v).map(|c| 2.0 * c);
    let ut = cross(u, t);
    [v[0] + w * t[0] + ut[0], v[1] + w * t[1] + ut[1], v[2] + w * t[2] + ut[2]]
}

/// `v` turned by the inverse of the unit quaternion `q`: into `q`'s frame.
fn inverse_rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    rotate(conjugate(q), v)
}

fn conjugate(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

/// The quaternion product `a b` (x, y, z, w): `b`'s turn, then `a`'s.
fn mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

/// `q` at unit length, as Box3D's exact setters take it.
fn normalized(q: [f32; 4]) -> [f32; 4] {
    let n = q.iter().map(|c| c * c).sum::<f32>().sqrt();
    q.map(|c| c / n)
}

/// How far `object` is from its place in `hand`, m: from the object's anchor to where its grab joint holds it on the
/// hand's body (the joint's anchor on the hand). `None` without such a joint. The view's [`pe_seams::ViewFlags::
/// HELD_AWAY`] reads it (render.md 8, D4's break-away).
pub fn hold_gap(physics: &PhysicsWorld, object: ObjectId, hand: ObjectId) -> Option<f64> {
    let on_body = body_hold_key(object, hand);
    let key = if physics.joint_kind(on_body) == Some(JointKind::Grab) {
        on_body
    } else {
        let key = grab_key(object);
        if physics.joint_kind(key) != Some(JointKind::Grab) || physics.joint_objects(key)?.0 != Some(hand) {
            return None;
        }
        key
    };
    let (h, o, anchor) = (physics.pose(hand).ok()?, physics.pose(object).ok()?, physics.grab_anchor(key).ok()?);
    let (r, s) = (rotate(h.rotation, anchor), rotate(o.rotation, physics.grab_object_anchor(key).ok()?));
    Some(distance(
        [0usize, 1, 2].map(|i| o.position[i] + f64::from(s[i])),
        [0usize, 1, 2].map(|i| h.position[i] + f64::from(r[i])),
    ))
}

/// Whether a held object `gap` from its place in the hand is drawn where it is simulated (render.md 8, D4's
/// break-away): over [`pe_seams::BREAK_AWAY`], or, when it already was (`was_away`), still over
/// [`pe_seams::BREAK_BACK`], so a gap hovering near the threshold doesn't flicker. No gap, no break-away.
pub fn held_away(was_away: bool, gap: Option<f64>) -> bool {
    let bound = if was_away { pe_seams::BREAK_BACK } else { pe_seams::BREAK_AWAY };
    gap.is_some_and(|gap| gap > bound)
}

/// How many publications a [`pe_seams::ViewFlags::HELD_BLOCKED`] object stays blocked after its last touching contact
/// (about 130 ms at 60 Hz; provisional, @shader-reviewer's Medium on the held-object draw): a scrape along a table makes
/// and breaks contact from frame to frame, and each flip would move the drawn object by the hand's display lead.
pub const BLOCKED_HOLD: u8 = 8;

/// Whether an away held object is blocked at this publication, and the publications it then holds for: set at once
/// while `touching` (to [`BLOCKED_HOLD`]); without a touch, one less than `was` (its count at the last publication),
/// and no longer once that runs out.
pub fn blocked_hold(was: Option<u8>, touching: bool) -> Option<u8> {
    if touching {
        return Some(BLOCKED_HOLD);
    }
    was.and_then(|n| n.checked_sub(1)).filter(|&n| n > 0)
}

/// A throw (world-model.md 8.1; @item:primordial-engine/friend-test-11-27-hold-and-release-unfiltered-th): if
/// `t.object` is held by a hand's grab joint, it leaves with the throw's velocity, as far as the hold's force could have
/// changed its velocity in a frame of `dt` s: the change from its solver velocity is at most `F dt / m`, `F` the hold's
/// force, the holder's strength ([`grab_spring`]). There is no speed cap (the user's ruling of 2026-11-26: "the grip strength should be what governs maximum throw speed"): a light object a hand carries leaves
/// at the hand's velocity, and a heavy one that lags it keeps most of what its hold gave it. Nothing else gates it: not
/// how far the object is from its place, nor a wall between them ("keep it straightforward and
/// predictable"). The spin is the throw's, under Box3D's own limit of an eighth of a turn a frame. With no joint from a
/// hand the object keeps its solver velocity, as a `Release` leaves it. Whether the velocity was set. The test is the
/// physics' alone, the same on every replica. A physics-based player takes the opposite of the impulse the throw gives.
pub fn throw(physics: &mut PhysicsWorld, t: &ThrowFx, dt: f32) -> Result<bool, PhysicsError> {
    let mut key = grab_key(t.object);
    if physics.joint_kind(key).is_none() {
        // Held from a player's body, under a key that names the hand, which a throw doesn't.
        let holds = |&k: &JointKey| physics.joint_objects(k).is_some_and(|(_, b)| b == Some(t.object));
        match physics.grab_joints().find(holds) {
            Some(k) => key = k,
            None => return Ok(false),
        }
    }
    let Some((Some(holder), _)) = physics.joint_objects(key) else { return Ok(false) };
    if physics.joint_kind(key) != Some(JointKind::Grab) {
        return Ok(false);
    }
    let (v, _) = physics.velocity(t.object)?;
    let mass = physics.mass(t.object)?;
    let most = if mass > 0.0 { physics.grab_force(key)? * dt / mass } else { f32::INFINITY };
    let change = capped([0usize, 1, 2].map(|i| t.linear[i] - v[i]), most);
    // Box3D's own limits, which it would clamp to in the step anyway: its top linear speed (400 m/s, box3d-fork's
    // `maximum_linear_speed`, which pe-physics never changes) and an eighth of a turn a frame. Bounding here keeps a
    // wild input (a very light object, a huge spin) inside what `set_velocity` takes, instead of a fault.
    let linear = capped([0usize, 1, 2].map(|i| v[i] + change[i]), BOX3D_TOP_SPEED);
    let angular = capped(t.angular, 0.25 * std::f32::consts::PI / dt);
    physics.set_velocity(t.object, linear, angular)?;
    if physics.is_legged_player(holder) {
        physics.push(holder, Push::Impulse([0usize, 1, 2].map(|i| mass * (v[i] - linear[i]))))?;
    }
    Ok(true)
}

/// Box3D's top linear speed, m/s (box3d-fork `WorldDef::maximum_linear_speed`; pe-physics never changes it).
const BOX3D_TOP_SPEED: f32 = 400.0;

/// `v` scaled down to length `max`, its direction kept.
fn capped(v: [f32; 3], max: f32) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len > max && len > 0.0 { v.map(|c| c * (max / len)) } else { v }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is parked is another history's: its hold stays when its claim is gone, and no hand of the reach takes it. What
    /// isn't parked is held and let go as ever. Alike with the passes over every body and over what is active.
    #[test]
    fn a_parked_hold_is_left_alone() {
        use pe_physics::PhysicsConfig;
        let id = |n: u128| ObjectId::from_u128((9 << 32) | n);
        let me = MemberKey([7; 32]);
        let (crates, by) = ([id(1), id(2)], [id(3), id(4)]);
        for active in [true, false] {
            let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
            for (n, crate_) in crates.into_iter().enumerate() {
                let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.1; 3] });
                let at = [4.0 * n as f64, 1.0, 0.0];
                pw.add_body(crate_, &BodyDesc::new(BodyKind::Dynamic, at).with_shape(shape)).unwrap();
            }
            let rows: Vec<HandRow> = (by.into_iter().enumerate())
                .map(|(n, hand)| HandRow {
                    hand,
                    owner: me,
                    target: Pos::ORIGIN.checked_add(pe_seams::Offset([4.0 * n as f64, 1.0, 0.3])).unwrap(),
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    grip: 1.0,
                    engaged: true,
                    stamp: Frame(0),
                    span: 1,
                    previous: None,
                    mode: hand_mode::CLOSED_HAND,
                    strength: 1500.0,
                    body_target: None,
                })
                .collect();
            let claim = |object, hand| ClaimRow { object, hand, member: me, since: Frame(0) };
            let sync = |pw: &mut PhysicsWorld, claims: &[ClaimRow]| {
                let mut passes = if active { Passes::active(true) } else { Passes::full() };
                let (hold, gravity) = (physical_hands(&rows, claims), [0.0, -9.81, 0.0]);
                let rate = SimRate::DEFAULT;
                let listed = Listed { is: &|id| crates.contains(&id), all: &|| crates.to_vec(), follow: None };
                let (faults, _) = sync_with(
                    gravity,
                    pw,
                    &rows,
                    &[],
                    claims,
                    &hold,
                    &listed,
                    Pos::ORIGIN,
                    rate,
                    Frame(0),
                    None,
                    &mut passes,
                );
                assert_eq!((faults, passes.misses), (0, 0));
                crates.map(|c| pw.joint_kind(grab_key(c)) == Some(JointKind::Grab))
            };
            let both = [claim(crates[0], by[0]), claim(crates[1], by[1])];
            assert_eq!(sync(&mut pw, &both), [true, true]);
            pw.park_except(&[crates[0], by[0]]).unwrap();
            assert_eq!(sync(&mut pw, &both), [true, true]);
            assert_eq!(sync(&mut pw, &both[..1]), [true, true], "the parked hold stays without its claim");
            assert_eq!(sync(&mut pw, &[claim(crates[1], by[0])]), [false, true], "nor does the other hand take it");
            assert_eq!(sync(&mut pw, &both), [true, true], "the hand holds its own again");
        }
    }

    /// (@physics-2) A physics-based player put 0.3 m aside while it holds a crate, too near for its hand to be placed
    /// anew, still holds it exactly where it did. Red with the hand left behind and the hold made again: 0.3 m off.
    #[test]
    fn a_player_placed_a_little_aside_keeps_its_grip() {
        use pe_physics::{LEGS, MoverInput, PLAYER, PhysicsConfig};
        let id = |n: u128| ObjectId::from_u128((9 << 32) | n);
        let (body, hand, held, floor, me) = (id(1), id(2), id(3), id(4), MemberKey([7; 32]));
        let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
        let boxed = |half: [f32; 3]| ShapeDesc::new(Geometry::Box { half_extents: half });
        let desc = BodyDesc::new(BodyKind::Static, [0.0, -0.5, 0.0]).with_shape(boxed([20.0, 0.5, 20.0]));
        pw.add_body(floor, &desc).unwrap();
        pw.add_legged_player(body, [0.0; 3], &PLAYER).unwrap();
        // 8 kg.
        let shape = boxed([0.1; 3]).with_density(1000.0);
        pw.add_body(held, &BodyDesc::new(BodyKind::Dynamic, [0.3, 1.2, -0.6]).with_shape(shape)).unwrap();
        let claims = [ClaimRow { object: held, hand, member: me, since: Frame(0) }];
        let rate = SimRate::DEFAULT;
        let dt = 1.0 / rate.hz() as f32;
        let frame = |pw: &mut PhysicsWorld, f: u64| {
            pw.drive_player(body, JointKey(5), &MoverInput::default(), &[hand], &[held], &PLAYER, &LEGS, dt).unwrap();
            let feet = pw.pose(body).unwrap().position;
            let on_body = [0.3, 1.2, -0.4];
            let target = Pos::ORIGIN.checked_add(pe_seams::Offset([0usize, 1, 2].map(|i| feet[i] + on_body[i])));
            let row = HandRow {
                hand,
                owner: me,
                target: target.unwrap(),
                rotation: [0.0, 0.0, 0.0, 1.0],
                grip: 1.0,
                engaged: true,
                stamp: Frame(f),
                span: 1,
                previous: None,
                mode: hand_mode::CLOSED_HAND,
                strength: 1500.0,
                body_target: None,
            };
            let mut inputs = SyncInputs {
                owners: vec![(me, body)],
                claims: claims.to_vec(),
                physical: vec![held, floor],
                gravity: [0.0, -9.81, 0.0],
            };
            inputs.physical.sort_unstable();
            let (faults, holds) = sync_recorded(&inputs, pw, &[row], Pos::ORIGIN, rate, Frame(f));
            assert_eq!(faults, 0, "frame {f}");
            holds.step(pw, dt).unwrap();
        };
        let place = |pw: &PhysicsWorld| {
            let (h, o) = (pw.pose(hand).unwrap().position, pw.pose(held).unwrap().position);
            [0usize, 1, 2].map(|i| o[i] - h[i])
        };
        (0..60).for_each(|f| frame(&mut pw, f));
        let (before, feet) = (place(&pw), pw.pose(body).unwrap().position);
        crate::players::respawn(&mut pw, body, [feet[0] + 0.3, feet[1], feet[2]]).unwrap();
        (60..120).for_each(|f| frame(&mut pw, f));
        let after = place(&pw);
        assert!((0..3).all(|i| (after[i] - before[i]).abs() < 2.0e-3), "held at {before:?}, then at {after:?}");
        assert!(hold_gap(&pw, held, hand).is_some_and(|g| g < 5.0e-3), "{:?}", hold_gap(&pw, held, hand));
    }

    /// A scrape: contact on and off every other publication keeps it blocked throughout; it clears only after
    /// `BLOCKED_HOLD` publications with no touch (@shader-reviewer's Medium).
    #[test]
    fn a_flickering_contact_holds_blocked_and_it_clears_after_the_hold() {
        let mut state = None;
        for k in 0..20 {
            state = blocked_hold(state, k % 2 == 0);
            assert!(state.is_some(), "blocked at publication {k}");
        }
        let mut held = 0;
        while state.is_some() {
            state = blocked_hold(state, false);
            held += u8::from(state.is_some());
        }
        assert_eq!(held, BLOCKED_HOLD - 2, "the last touch was at publication 18, one untouched publication since");
        assert_eq!(blocked_hold(None, false), None, "never touched, never blocked");
    }
}
