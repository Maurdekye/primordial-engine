//! What scripts do where something is switched off, for pe-logic's tests (`tests/switch.rs`, logic.md 3.2).
//!
//! `count` runs in every step, `ring` where its bell's `pulls` changed. `look` reads and searches for other objects, and the
//! link `follows` reads one through a reference. `give` destroys an object or sets its velocity.
//!
//! `paint` binds its object's drawing, and `blink` and the link `hides` switch it.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::engine::{Pose, Renderer};
use pe_sdk::prelude::*;

pe_sdk::component! { pub struct Count { n: u32 } }

pe_sdk::system! {
    fn count(stage: PrePhysics, read: [], write: [c: Count]) |_ctx, me| {
        me.c.n += 1;
    }
}

pe_sdk::component! { pub struct Bell { pulls: u32 } }
pe_sdk::component! { pub struct Rung { times: u32 } }

pe_sdk::system! {
    fn ring(stage: PrePhysics, when: [Bell { pulls }], read: [_b: Bell], write: [r: Rung]) |_ctx, me| {
        me.r.times += 1;
    }
}

// `has`: 1 if `at` has a `Count`, 2 if it has a pose, 4 if it is on, and 8 if its `Count` is. `near`: how many with a `Count` are within 10 m; `all`: with those
// that are off.
pe_sdk::component! { pub struct Look { at: ObjectId, has: u32, near: u32, all: u32, pad: u32 } }

pe_sdk::system! {
    fn look(stage: PrePhysics, read: [], write: [l: Look { at, mut has, mut near, mut all }], reads: [Count, Pose]) |ctx, me| {
        let count = ctx.get::<Count>(me.l.at).is_some() as u32;
        me.l.has = count + 2 * ctx.get::<Pose>(me.l.at).is_some() as u32;
        me.l.has += 4 * ctx.is_on(me.l.at) as u32 + 8 * ctx.has_on::<Count>(me.l.at) as u32;
        let mut out = [Near::default(); 16];
        me.l.near = ctx.near::<Count>(10.0, &mut out).len() as u32;
        me.l.all = ctx.near_with::<Count>(10.0, Search { include_disabled: true }, &mut out).len() as u32;
    }
}

pe_sdk::component! { pub struct Follow { to: ObjectId, shows: u32, runs: u32 } }

pe_sdk::link! {
    fn follows(read: [], through: [f.to -> b: Bell { pulls }], write: [f: Follow { to, mut shows }]) |me| {
        me.f.shows = me.b.map_or(999, |b| b.pulls);
    }
}

// `kind`: 1 destroys `target`, 2 gives it a velocity.
pe_sdk::component! { pub struct Order { target: ObjectId, kind: u32, pad: u32 } }

pe_sdk::system! {
    fn give(stage: PrePhysics, read: [o: Order], write: [], creates: true, physics: true) |ctx, me| {
        match me.o.kind {
            1 => ctx.destroy(me.o.target)?,
            2 => ctx.set_velocity(me.o.target, [1.0, 0.0, 0.0], [0.0; 3])?,
            _ => {}
        }
    }
}

pe_sdk::component! { pub struct Paint { runs: u32 } }

pe_sdk::system! {
    fn paint(stage: PrePhysics, read: [_r: Renderer { shadows }], write: [p: Paint]) |_ctx, me| {
        me.p.runs += 1;
    }
}

pe_sdk::component! { pub struct Blink { runs: u32 } }

pe_sdk::system! {
    fn blink(stage: PrePhysics, read: [], write: [b: Blink, r: Renderer { mut active }]) |_ctx, me| {
        me.r.active = !me.r.active;
        me.b.runs += 1;
    }
}

pe_sdk::component! { pub struct Hide { shown: bool } }

pe_sdk::link! {
    fn hides(read: [h: Hide], write: [r: Renderer { mut active }]) |me| {
        me.r.active = me.h.shown;
    }
}

pe_sdk::script!(
    components: [Count, Bell, Rung, Look, Follow, Order, Paint, Blink, Hide, Pose, Renderer],
    systems: [count, ring, look, follows, give, paint, blink, hides]
);
