//! The physics-based player (A4, @item:primordial-engine/reaction-forces-on-the-player-pushing-or-pulling): a dynamic
//! body that stands, walks and jumps by forces, so whatever it pushes pushes back. Nothing uses it yet; the walked
//! player is `player.rs`.
//!
//! * **The body** is a dynamic, upright capsule ([`PlayerParams::capsule`], [`PlayerParams::mass`]) floating the ride
//!   above its feet, as the walked player's does. Its rotation is locked and it has no friction. It touches the world
//!   with ordinary contacts, so walls stop it, bodies knock it and players push each other.
//! * **The legs** are one box3d-fork leg joint from the ground's body to the player, there while the
//!   probe finds ground: a push along the ground's normal that holds the ride, and a drive across it toward the walk
//!   asked for. Its forces are the solver's, equal and opposite on both bodies.
//! * **Light bodies at the feet** pass under the body, so the feet sweep them aside as the walked player's do, along
//!   the level only, and the player takes the opposite impulse. Anything higher the body pushes by contact, and gives
//!   it a room-scale step's speed the same way.
//! * **Its hands** ([`BodyDesc::part_of`](crate::BodyDesc::part_of)) never touch its own body. Another player's do.
//! * **The no-lift rule** (@fable-reviewer): nothing here moves a player upward without pushing something down, and no
//!   force without a reaction acts at all while there are legs. Three things have none, and none of them can lift:
//!   air control (horizontal, only without legs), the room-scale step (horizontal, exact) and the late jump
//!   ([`PlayerParams::coyote_time`]), whose push goes into the fixed ground the player just left; ground that can move
//!   gives no late jump.
//! * **No top falling speed**, unlike the walked player's [`PlayerParams::max_fall`]: holding a fall back takes a force
//!   with no reaction, upward. It shows only past a 30 m drop.
//! * **Standing still changes nothing:** the legs' target and plane are written only when they change, so a player at
//!   rest sleeps with what it stands on.

use std::collections::BTreeSet;

use box3d_rust::body::{
    body_apply_force_to_center, body_apply_linear_impulse, body_apply_linear_impulse_to_center,
    body_get_angular_velocity, body_get_linear_velocity, body_get_shapes, body_get_transform, body_get_type,
    body_get_world_center, body_set_awake, body_set_linear_velocity, body_set_transform, create_body,
};
use box3d_rust::geometry::compute_capsule_mass;
use box3d_rust::id::{BodyId, JointId};
use box3d_rust::joint::{
    create_leg_joint, joint_get_body_a, joint_get_body_b, joint_get_local_frame_a, joint_set_local_frame_a,
    joint_wake_bodies, leg_joint_get_target, leg_joint_set_target,
};
use box3d_rust::math_functions::{
    Aabb, Pos, QUAT_IDENTITY, Quat, Transform as BoxTransform, VEC3_ZERO, Vec3, add, cross, dot, inv_mul_quat,
    inv_rotate_vector, length_squared, max_float, mul_quat, mul_sv, neg, normalize_quat, offset_pos, rotate_vector,
    sub, sub_pos, transform_world_point,
};
use box3d_rust::park::WouldKind;
use box3d_rust::shape::{create_capsule_shape, shape_get_filter};
use box3d_rust::types::{BodyType, MotionLocks, default_body_def, default_leg_joint_def, default_shape_def};
use pe_core::ids::ObjectId;

use crate::desc::limits::MAX_PUSH;
use crate::desc::position;
use crate::error::PhysicsError;
use crate::player::{
    LightTouch, MoverInput, PLAYER_CATEGORY, PlayerParams, PlayerState, Probe, Solid, approach, cap, move_area,
    player_query_filter, press, shove_impulse,
};
use crate::world::{JointEntry, JointKey, JointKind, PhysicsWorld, Pose, pos};

/// The tuning of the legs, on top of [`PlayerParams`]. Forces in newtons.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LegParams {
    /// The most the legs push up from the ground: the weight, whatever the hands lift, and a landing.
    pub push: f32,
    /// The most impulse a jump pushes off with, N s: its own speed, and what the player holds.
    pub jump: f32,
    /// The most they hold on to fixed ground with, so a walk downhill or down a step doesn't hop. None on ground that
    /// can move.
    pub hold: f32,
    /// The most they drive across the ground.
    pub drive: f32,
    /// On ground that can move, the drive is also at most this much of the push.
    pub footing: f32,
    /// How fast the ride closes an error, as a share of it, 1/s.
    pub ride_rate: f32,
    /// The share of the player's gravity a rise plans to stop with (at most 1, or it would overshoot).
    pub brake: f32,
}

/// The first tuning [I, to tune with the user]: 3,000 N across (40 m/s² on 75 kg, the walked player's), and a push that
/// lands a 0.9 m jump within a frame. The jump's 500 N s is that push for a sixtieth of a second: 5.2 m/s takes 390,
/// and the rest carries the frame's weight and a load.
pub const LEGS: LegParams =
    LegParams { push: 30_000.0, jump: 500.0, hold: 2_000.0, drive: 3_000.0, footing: 0.8, ride_rate: 15.0, brake: 0.8 };

impl LegParams {
    /// Refuse a tuning that isn't finite, is negative, or whose rise can't stop.
    pub fn validate(&self) -> Result<(), PhysicsError> {
        let p = self;
        let ok = [p.push, p.jump, p.hold, p.drive].iter().all(|v| v.is_finite() && (0.0..=MAX_PUSH).contains(v))
            && [p.footing, p.ride_rate].iter().all(|v| v.is_finite() && (0.0..=1000.0).contains(v))
            && (0.0..=1.0).contains(&p.brake);
        if ok { Ok(()) } else { Err(PhysicsError::InvalidValue("leg tuning")) }
    }
}

/// How far the ground's plane under the feet may differ from the legs' before they are moved to it: its height, m, and
/// one less the cosine between the normals (about 0.26 degrees).
const PLANE_HEIGHT: f32 = 2.0e-4;
const PLANE_TURN: f32 = 1.0e-5;
/// How far from a static body's origin the legs still stand on it for another static body underfoot, m: farther, the
/// plane's place on it rounds by enough to look moved.
const STAND_FAR: f32 = 256.0;
/// The fastest a player goes over the ground and still counts as standing still on it, m/s: over a real head's sway
/// (about 0.03), well under a walk's end or a room-scale step's.
const STILL: f32 = 0.2;

/// The turn that takes up (+y) to the unit normal `n`, whose upward part is positive. Exactly none for level ground.
fn up_to(n: Vec3) -> Quat {
    normalize_quat(Quat { v: Vec3 { x: n.z, y: 0.0, z: -n.x }, s: 1.0 + n.y })
}

/// Box3D's collision group of a physics-based player's own parts, negative: shapes that share one never touch. From the
/// player's id alone, so every machine gives the same; two players share one by chance about once in two billion.
pub(crate) fn player_group(id: ObjectId) -> i32 {
    let mut h = blake3::Hasher::new_derive_key("Primordial Engine 2026-12-22 pe-physics player collision group");
    h.update(&id.to_u128().to_le_bytes());
    let b = h.finalize();
    let b = b.as_bytes();
    -(i32::from_le_bytes([b[0], b[1], b[2], b[3]]) & i32::MAX).max(1)
}

/// The velocity of `body` at the world point `at`.
fn velocity_at(pw: &PhysicsWorld, body: BodyId, at: Pos) -> Vec3 {
    let arm = sub_pos(at, body_get_world_center(&pw.world, body));
    add(body_get_linear_velocity(&pw.world, body), cross(body_get_angular_velocity(&pw.world, body), arm))
}

impl PhysicsWorld {
    /// Make `id`'s body a physics-based player standing with its feet at `feet` (module docs). Like
    /// [`Self::add_player`], refused for `ObjectId::NONE`, a bound object or a bad tuning, with nothing created. Its
    /// own gravity is a share of the world's, so in a world without gravity it has none.
    pub fn add_legged_player(
        &mut self,
        id: ObjectId,
        feet: [f64; 3],
        params: &PlayerParams,
    ) -> Result<(), PhysicsError> {
        if id.is_none() {
            return Err(PhysicsError::NoneObject);
        }
        if self.bodies.contains_key(&id) {
            return Err(PhysicsError::AlreadyBound(id));
        }
        self.usable()?;
        params.validate()?;
        position(&feet, "player position")?;
        let capsule = params.capsule();
        let volume = compute_capsule_mass(&capsule, 1.0).mass;
        if params.mass <= 0.0 || volume <= 0.0 {
            return Err(PhysicsError::InvalidValue("player tuning"));
        }
        let [gx, gy, gz] = self.config.gravity;
        let g = (gx * gx + gy * gy + gz * gz).sqrt();
        let mut def = default_body_def();
        def.type_ = BodyType::Dynamic;
        def.position = pos(feet);
        def.gravity_scale = if g > 0.0 { params.gravity / g } else { 0.0 };
        def.motion_locks = MotionLocks { angular_x: true, angular_y: true, angular_z: true, ..MotionLocks::default() };
        let body = create_body(&mut self.world, &def);
        let mut sd = default_shape_def();
        sd.density = params.mass / volume;
        sd.base_material.friction = 0.0;
        // Hit events on every shape, the rule of the physics version (see `add_body`).
        sd.enable_hit_events = true;
        sd.filter.category_bits = PLAYER_CATEGORY;
        sd.filter.group_index = player_group(id);
        create_capsule_shape(&mut self.world, body, &sd, &capsule);
        self.bodies.insert(id, body);
        self.objects.insert(body.index1, id);
        self.players.insert(id, PlayerState::default());
        self.bodies_changed(&[id]);
        self.key_added(id, body);
        self.wrote(id);
        self.parked_add();
        Ok(())
    }

    /// Whether `id`'s body is a physics-based player ([`Self::add_legged_player`]), not a walked one.
    pub fn is_legged_player(&self, id: ObjectId) -> bool {
        self.players.contains_key(&id)
            && self.bodies.get(&id).is_some_and(|&b| body_get_type(&self.world, b) == BodyType::Dynamic)
    }

    /// Put physics-based player `id` at `feet`, at rest, its ground, coyote time and press buffer as a new one's: a
    /// respawn or a teleport. Its own parts ([`BodyDesc::part_of`](crate::BodyDesc::part_of)) and what it holds
    /// ([`Self::add_hold`]) go with it, each at the same place around it and at rest, so every hold keeps its grip. Its
    /// legs go, for the next drive to make again, and so do another player's that stand on anything moved.
    pub fn place_legged_player(
        &mut self,
        id: ObjectId,
        feet: [f64; 3],
        params: &PlayerParams,
    ) -> Result<(), PhysicsError> {
        self.usable()?;
        params.validate()?;
        position(&feet, "player position")?;
        if !self.is_legged_player(id) {
            return Err(PhysicsError::NotAPlayer(id));
        }
        let from = self.pose(id)?.position;
        let group = player_group(id);
        let part = |b: BodyId| {
            let shape = body_get_shapes(&self.world, b, 1).first().copied();
            shape.is_some_and(|s| shape_get_filter(&self.world, s).group_index == group)
        };
        let mut moved: BTreeSet<ObjectId> = self.bodies.iter().filter(|&(_, &b)| part(b)).map(|(&o, _)| o).collect();
        let held = self.grab_joints().filter_map(|k| self.joint_objects(k));
        moved.extend(held.filter_map(|(a, b)| b.filter(|_| a == Some(id))));
        moved.insert(id);
        let ends = |k: JointKey| self.joint_objects(k).map_or([None; 2], |(a, b)| [a, b]);
        let on = |k: &JointKey| ends(*k).iter().flatten().any(|o| moved.contains(o));
        let legs: Vec<JointKey> = self.joints_of(JointKind::Leg).filter(on).collect();
        moved.remove(&id);
        for key in legs {
            self.remove_joint(key)?;
        }
        for object in moved {
            let mut pose = self.pose(object)?;
            for (p, (to, from)) in pose.position.iter_mut().zip(feet.iter().zip(&from)) {
                *p += to - from;
            }
            self.set_state(object, pose, [0.0; 3], [0.0; 3])?;
        }
        self.set_state(id, Pose { position: feet, rotation: [0.0, 0.0, 0.0, 1.0] }, [0.0; 3], [0.0; 3])?;
        self.players.insert(id, PlayerState::default());
        self.grounds.remove(&id);
        Ok(())
    }

    /// Set player `id`'s legs for this frame's step of `dt` seconds. Called once a frame for each such player, in
    /// object-id order, before the step. `legs` is the key its leg joint is kept under, the player's own for good.
    /// `ignore` lists what everything here treats as absent (the hands). `held` lists what the player holds: a
    /// room-scale step goes through it and the feet don't sweep it, but the player may stand on it, since the hold's
    /// pull on it comes back through the legs.
    ///
    /// 1. **The room-scale step:** the capsule slides by [`MoverInput::room`], exactly, its velocity kept.
    /// 2. **The ground:** the walked player's probe. It holds a player already on its legs, or one not moving off it.
    /// 3. **The legs:** made on ground that holds, moved when the ground is another body, removed without it. They
    ///    drive toward the walk asked for, over the ground. A jump is one frame of their lift.
    /// 4. **In the air:** the walk velocity moves toward the one asked for at [`PlayerParams::air_accel`].
    /// 5. **Light bodies at the feet** are swept aside, on the ground or not, and push back.
    #[allow(clippy::too_many_arguments)]
    pub fn drive_player(
        &mut self,
        id: ObjectId,
        legs: JointKey,
        input: &MoverInput,
        ignore: &[ObjectId],
        held: &[ObjectId],
        params: &PlayerParams,
        tuning: &LegParams,
        dt: f32,
    ) -> Result<(), PhysicsError> {
        self.writable(id)?;
        self.grounds.remove(&id);
        self.usable()?;
        params.validate()?;
        tuning.validate()?;
        input.validate()?;
        if !(1.0e-3..=1.0).contains(&dt) {
            return Err(PhysicsError::InvalidValue("move time step"));
        }
        let state = *self.players.get(&id).ok_or(PhysicsError::NotAPlayer(id))?;
        let body = self.live_body(id)?;
        if body_get_type(&self.world, body) != BodyType::Dynamic {
            return Err(PhysicsError::NotAPlayer(id));
        }
        let old = self.joints.get(&legs).copied();
        if old.is_some_and(|j| j.kind != JointKind::Leg || joint_get_body_b(&self.world, j.id) != body) {
            return Err(PhysicsError::JointExists(legs.0));
        }
        let mut ignored: BTreeSet<i32> = ignore.iter().filter_map(|o| self.bodies.get(o)).map(|b| b.index1).collect();
        let standing = ignored.clone();
        ignored.extend(held.iter().filter_map(|o| self.bodies.get(o)).map(|b| b.index1));
        let solid = Solid { heavy_mass: params.heavy_mass, ignored: &ignored };
        let ground_solid = Solid { heavy_mass: params.heavy_mass, ignored: &standing };
        let start = body_get_transform(&self.world, body).p;
        let velocity = body_get_linear_velocity(&self.world, body);
        #[cfg(debug_assertions)]
        let watch = self.watch_reads();

        // 1. The room-scale step.
        let room = cap(input.room, params.max_room_step);
        let step = Vec3 { x: room[0], y: 0.0, z: room[1] };
        let mut at = start;
        if step != VEC3_ZERO {
            at = self.slide(start, step, params, &solid, true).0;
            if at != start {
                // The move leaves the velocity alone, so by it the body rests: without this a player walking around
                // its room would fall asleep, and a sleeping body meets nothing that sleeps.
                body_set_awake(&mut self.world, body, true);
                body_set_transform(&mut self.world, body, at, QUAT_IDENTITY);
                self.wrote(id);
            }
        }

        // 2. The ground.
        let fall = max_float(0.0, params.gravity * dt - velocity.y) * dt;
        let below = params.snap + fall;
        let want = cap(input.walk, params.max_walk);
        // Standing still, the legs stay on the body they are on: over the seam between two crates they would change
        // crate at every tremble, and never let the pile rest. A walk, by the stick or around the real room, takes the
        // closest ground, wherever it leads, and so does coasting to a stop.
        let still = |on: &BodyId| {
            let over = add(sub(velocity, velocity_at(self, *on, at)), mul_sv(1.0 / dt, sub_pos(at, start)));
            want == [0.0; 2] && length_squared(Vec3 { y: 0.0, ..over }) <= STILL * STILL
        };
        let on = old.map(|j| joint_get_body_a(&self.world, j.id)).filter(still);
        let found = self.probe(at, params, &ground_solid, below, on).filter(|p| p.ground.rise >= -params.snap);
        let _area = self.note_drive_reads(id, body, start, step, at, params, below);
        let ground = found.filter(|p| {
            let n = p.ground.normal;
            let leaving = dot(sub(velocity, velocity_at(self, p.body, p.point)), Vec3 { x: n[0], y: n[1], z: n[2] });
            state.grounded || leaving <= 0.0
        });
        let fixed = ground.is_some_and(|p| body_get_type(&self.world, p.body) != BodyType::Dynamic);
        let coyote = match ground {
            Some(_) if fixed => params.coyote_time,
            Some(_) => 0.0,
            None => max_float(state.coyote - dt, 0.0),
        };
        let (coyote, buffer, jump) = press(params, coyote, ground.is_some(), state.buffer, input.jump, dt);

        // 3. and 4. The legs, or the air.
        match ground {
            Some(p) => {
                let joint = self.stand(body, legs, old, &p, params, tuning)?;
                let n = p.ground.normal;
                // Along the ground, at the speed asked for across the level.
                let along = Vec3 { x: want[0], y: -(n[0] * want[0] + n[2] * want[1]) / n[1], z: want[1] };
                let target = (along, if jump { params.jump_speed } else { 0.0 });
                if leg_joint_get_target(&self.world, joint) != target {
                    leg_joint_set_target(&mut self.world, joint, target.0, target.1);
                    joint_wake_bodies(&mut self.world, joint);
                    self.wrote_joint(joint.index1 - 1);
                }
                if !fixed && let Some(&on) = self.objects.get(&p.body.index1) {
                    self.grounds.insert(id, on);
                }
            }
            None => {
                if old.is_some() {
                    self.remove_joint(legs)?;
                }
                if jump {
                    // A late jump, off the fixed ground just left.
                    let up = Vec3 { y: params.jump_speed, ..velocity };
                    body_set_linear_velocity(&mut self.world, body, up);
                    self.wrote(id);
                }
                let now = [velocity.x, velocity.z];
                let to = approach(now, want, params.air_accel * dt);
                let push =
                    Vec3 { x: params.mass * (to[0] - now[0]) / dt, y: 0.0, z: params.mass * (to[1] - now[1]) / dt };
                if push != VEC3_ZERO {
                    body_apply_force_to_center(&mut self.world, body, push, true);
                    self.wrote(id);
                }
            }
        }

        self.sweep_feet(id, body, at, sub_pos(at, start), input, params, &ignored, dt);
        #[cfg(debug_assertions)]
        crate::looked::check_reads(watch, _area);

        // The body's velocity is the player's: the state keeps none.
        let next = PlayerState { velocity: [0.0; 3], grounded: ground.is_some() && !jump, coyote, buffer };
        if next != state {
            self.players.insert(id, next);
            self.wrote(id);
        }
        Ok(())
    }

    /// The legs under `key` standing `body` on the ground `p`: the joint there already if it is on the same body, its
    /// plane moved if the ground's under the feet differs, else a new one. Static ground is one body to the legs,
    /// whichever they were made on, while that is near: it never moves, so a floor of many bodies is walked without
    /// remaking them. (The
    /// world anchor would do too, but it's no object, and a group joined to it can't be saved.)
    fn stand(
        &mut self,
        body: BodyId,
        key: JointKey,
        old: Option<JointEntry>,
        p: &Probe,
        params: &PlayerParams,
        tuning: &LegParams,
    ) -> Result<JointId, PhysicsError> {
        let kind = body_get_type(&self.world, p.body);
        let movable = kind == BodyType::Dynamic;
        let had = old.map(|e| joint_get_body_a(&self.world, e.id));
        let same = |had: BodyId| {
            let near =
                |b| length_squared(sub_pos(p.point, body_get_transform(&self.world, b).p)) < STAND_FAR * STAND_FAR;
            let fixed = |b| body_get_type(&self.world, b) == BodyType::Static;
            had == p.body || (kind == BodyType::Static && fixed(had) && near(had))
        };
        let on = had.filter(|&b| same(b)).unwrap_or(p.body);
        let xf = body_get_transform(&self.world, on);
        let [x, y, z] = p.ground.normal;
        let normal = Vec3 { x, y, z };
        let frame =
            BoxTransform { p: inv_rotate_vector(xf.q, sub_pos(p.point, xf.p)), q: inv_mul_quat(xf.q, up_to(normal)) };
        if let Some(entry) = old {
            if had == Some(on) {
                let feet = body_get_transform(&self.world, body).p;
                let had = joint_get_local_frame_a(&self.world, entry.id);
                let had_normal = rotate_vector(mul_quat(xf.q, had.q), Vec3 { x: 0.0, y: 1.0, z: 0.0 });
                let had_height = dot(sub_pos(feet, transform_world_point(xf, had.p)), had_normal);
                let height = dot(sub_pos(feet, p.point), normal);
                if (had_height - height).abs() > PLANE_HEIGHT || dot(had_normal, normal) < 1.0 - PLANE_TURN {
                    joint_set_local_frame_a(&mut self.world, entry.id, frame);
                    joint_wake_bodies(&mut self.world, entry.id);
                    self.wrote_joint(entry.id.index1 - 1);
                }
                return Ok(entry.id);
            }
            self.remove_joint(key)?;
        }
        let mut def = default_leg_joint_def();
        def.base.body_id_a = on;
        def.base.body_id_b = body;
        def.base.local_frame_a = frame;
        def.max_push_force = tuning.push;
        def.max_lift_impulse = tuning.jump;
        def.max_pull_force = if movable { 0.0 } else { tuning.hold };
        def.max_drive_force = tuning.drive;
        def.enable_footing = movable;
        def.footing = tuning.footing;
        def.ride_rate = tuning.ride_rate;
        def.max_rise_speed = params.rise_speed;
        def.max_drop_speed = params.drop_speed;
        def.rise_brake = tuning.brake * params.gravity;
        let id = create_leg_joint(&mut self.world, &def);
        self.joints.insert(key, JointEntry { id, kind: JointKind::Leg });
        self.world.joints[(id.index1 - 1) as usize].canonical_key = key.0;
        self.wrote_joint(id.index1 - 1);
        self.drain_couplings();
        Ok(id)
    }

    /// Sweep the light bodies at the feet of player `id` aside, its feet at `at` after a room-scale step of `moved`: each
    /// gets the walked player's shove ([`PhysicsWorld::shove`]), but only its level part, and the player the opposite, so
    /// the two's momentum along the level is kept and neither is lifted.
    ///
    /// The body's own contacts push whatever is higher up, but they see no speed in a room-scale step: they would push a
    /// light body only once it is well inside the player (0.14 m at 1.2 m/s). So a step's speed is given to it here.
    #[allow(clippy::too_many_arguments)]
    fn sweep_feet(
        &mut self,
        id: ObjectId,
        player: BodyId,
        at: Pos,
        moved: Vec3,
        input: &MoverInput,
        params: &PlayerParams,
        ignored: &BTreeSet<i32>,
        dt: f32,
    ) {
        // The hand points come from the pose before the move; the hands go with the body.
        let hands: Vec<Pos> = input.hands.iter().flatten().map(|&h| offset_pos(pos(h), moved)).collect();
        let step = mul_sv(1.0 / dt, moved);
        let mut touched: Vec<(ObjectId, LightTouch, bool)> = Vec::new();
        for (object, touch) in self.light_touched(at, &[params.push_capsule()], params, ignored, &hands) {
            touched.push((object, touch, true));
        }
        if moved != VEC3_ZERO {
            for (object, touch) in self.light_touched(at, &[params.capsule()], params, ignored, &hands) {
                // The contacts take up how deep it is.
                touched.push((object, LightTouch { depth: 0.0, ..touch }, false));
            }
        }
        for (object, mut touch, feet) in touched {
            let level = Vec3 { y: 0.0, ..touch.away };
            let across = length_squared(level).sqrt();
            if across < 1.0e-3 {
                continue;
            }
            touch.away = mul_sv(1.0 / across, level);
            touch.depth *= across;
            let body = self.bodies[&object];
            let own = body_get_linear_velocity(&self.world, player);
            let velocity = if feet { add(Vec3 { y: 0.0, ..own }, step) } else { step };
            if let Some(impulse) = shove_impulse(&self.world, body, &touch, velocity, params, dt) {
                let impulse = mul_sv(impulse, touch.away);
                body_apply_linear_impulse(&mut self.world, body, impulse, touch.point, true);
                body_apply_linear_impulse_to_center(&mut self.world, player, neg(impulse), true);
                self.wrote(object);
                self.wrote(id);
            }
        }
    }

    /// What the drive read, for the coupling log and for parked bodies, as [`Self::move_player`] notes its own.
    #[allow(clippy::too_many_arguments)]
    fn note_drive_reads(
        &mut self,
        id: ObjectId,
        body: BodyId,
        start: Pos,
        step: Vec3,
        at: Pos,
        params: &PlayerParams,
        below: f32,
    ) -> Option<Aabb> {
        if !(self.notes_reads() || self.world.park.is_some()) {
            return None;
        }
        let area = move_area(start, step, at, VEC3_ZERO, params, below);
        if self.world.park.is_some() {
            let mask = player_query_filter().mask_bits;
            box3d_rust::park::note_ghost_reads(&mut self.world, body.index1 - 1, area, mask, WouldKind::Mover);
        }
        if self.notes_reads() {
            self.note_move_reads(id, area, &[]);
        }
        Some(area)
    }

    /// The legs' forces in the latest sub-step under `key`: the push and the pull along the ground's normal, and the
    /// size of the drive across it, N. `None` without legs there. For measuring, never for play.
    pub fn leg_forces(&self, key: JointKey) -> Option<[f32; 3]> {
        let joint = self.joints.get(&key).filter(|j| j.kind == JointKind::Leg && !self.poisoned)?;
        let (push, pull) = box3d_rust::joint::leg_joint_get_ride_force(&self.world, joint.id);
        let all = length_squared(box3d_rust::joint::joint_get_constraint_force(&self.world, joint.id));
        let ride = push - pull;
        Some([push, pull, max_float(all - ride * ride, 0.0).sqrt()])
    }
}
