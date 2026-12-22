//! Systems for pe-logic's physical-command tests (`tests/acts.rs`; world-model.md 7.9): each bound object's order
//! gives one command a frame, and each system has a different pair of flags, so the host's flag checks are seen.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::engine::Transform;
use pe_sdk::prelude::*;

pe_sdk::component! {
    /// One command, given once a frame while `kind` is set: 1 copy `target` to `at` with the launch, 2 set
    /// `target`'s velocity, 3 place player body `target`'s feet at `at`, 4 destroy `target`. `kind >> 8` makes the launch's z non-finite
    /// in the script (1 NaN, 2 infinity), since a row can't carry one.
    pub struct Order { kind: u32, _pad: u32, target: ObjectId, at: Pos, linear: [f32; 3], angular: [f32; 3] }
}

pe_sdk::component! {
    /// The same order, for the system that declares only `creates`.
    pub struct CreatesOnly { kind: u32, _pad: u32, target: ObjectId, at: Pos, linear: [f32; 3], angular: [f32; 3] }
}

pe_sdk::component! {
    /// The same order, for the system that declares only `physics`.
    pub struct PhysicsOnly { kind: u32, _pad: u32, target: ObjectId, at: Pos, linear: [f32; 3], angular: [f32; 3] }
}

pe_sdk::component! {
    /// Moves its object `by` metres along x each frame (a `Transform` write).
    pub struct Nudge { by: f32 }
}

pe_sdk::component! {
    /// An order for `tip`, on an object whose `Transform` `tip` and `settle` both write.
    pub struct Tip { kind: u32, _pad: u32, target: ObjectId, at: Pos }
}

/// Gives the order's command.
fn give(
    ctx: &mut Ctx<'_, '_>,
    kind: u32,
    target: ObjectId,
    at: Pos,
    linear: [f32; 3],
    angular: [f32; 3],
) -> Result<(), Full> {
    let linear = match kind >> 8 {
        1 => [linear[0], linear[1], f32::NAN],
        2 => [linear[0], linear[1], f32::INFINITY],
        _ => linear,
    };
    match kind & 0xff {
        1 => ctx.copy(target, at, [0.0, 0.0, 0.0, 1.0], linear, angular),
        2 => ctx.set_velocity(target, linear, angular),
        3 => ctx.place_player(target, at),
        4 => ctx.destroy(target),
        _ => Ok(()),
    }
}

pe_sdk::system! {
    fn fire(stage: PrePhysics, read: [o: Order], write: [], creates: true, physics: true) |ctx, me| {
        give(ctx, me.o.kind, me.o.target, me.o.at, me.o.linear, me.o.angular)?;
    }
}

pe_sdk::system! {
    fn fire_creates(stage: PrePhysics, read: [o: CreatesOnly], write: [], creates: true) |ctx, me| {
        give(ctx, me.o.kind, me.o.target, me.o.at, me.o.linear, me.o.angular)?;
    }
}

pe_sdk::system! {
    fn fire_physics(stage: PrePhysics, read: [o: PhysicsOnly], write: [], physics: true) |ctx, me| {
        give(ctx, me.o.kind, me.o.target, me.o.at, me.o.linear, me.o.angular)?;
    }
}

pe_sdk::system! {
    fn nudge(stage: PrePhysics, read: [n: Nudge], write: [t: Transform]) |_ctx, me| {
        let _ = me.t.translate(Offset::new(me.n.by, 0.0, 0.0));
    }
}

// Its command can move the very object it is bound to, after its rows are written.
pe_sdk::system! {
    fn tip(stage: PrePhysics, read: [o: Tip], write: [t: Transform], creates: true, physics: true) |ctx, me| {
        give(ctx, me.o.kind, me.o.target, me.o.at, [0.0; 3], [0.0; 3])?;
    }
}

// Binds what `tip` does, in the same places, and leaves it as it finds it.
pe_sdk::system! {
    fn settle(stage: PrePhysics, read: [o: Tip], write: [t: Transform]) |_ctx, me| {
        let _ = &me.t;
    }
}

pe_sdk::script!(
    components: [Order, CreatesOnly, PhysicsOnly, Nudge, Tip, Transform],
    systems: [fire, fire_creates, fire_physics, nudge, tip, settle]
);
