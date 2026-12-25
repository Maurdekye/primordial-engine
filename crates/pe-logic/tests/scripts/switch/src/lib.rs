//! What scripts do where something is switched off, for pe-logic's tests (`tests/switch.rs`, logic.md 3.2).
//!
//! `count` runs in every step, `ring` where its bell's `pulls` changed. `look` reads and searches for other objects, and the
//! link `follows` reads one through a reference. `give` destroys an object or sets its velocity.
//!
//! `paint` binds its object's drawing, and `blink` and the link `hides` switch it.
//!
//! `press` and `again` set fields of other objects (3.3b), and `watch`, though it stands first, reads one of them afterwards.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::engine::{Pose, Renderer, Transform};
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

pe_sdk::component! { pub struct Lamp { level: u32, glow: u32, secret: u32, heat: f32 } }
pe_sdk::component! { pub struct Seen { level: u32 } }

pe_sdk::system! {
    fn watch(stage: PrePhysics, read: [l: Lamp { level }], write: [s: Seen]) |_ctx, me| {
        me.s.level = me.l.level;
    }
}

// `kind`: 1 adds to the target's level, 2 the same and changes the fields it doesn't set, 3 turns its drawing on or off, 4
// the same and panics, 5 moves it, 6 gives it a heat that isn't a number. `result`: 100, or why it did nothing.
pe_sdk::component! { pub struct Button { target: ObjectId, kind: u32, pad: u32 } }
pe_sdk::component! { pub struct Pressed { result: u32, glow: u32, secret: u32 } }
pe_sdk::component! { pub struct Again { target: ObjectId } }

pub fn result(r: Result<(), SetError>) -> u32 {
    match r {
        Ok(()) => 100,
        Err(SetError::Gone) => 1,
        Err(SetError::Missing) => 2,
        Err(SetError::NotMarked) => 3,
        Err(SetError::NotYours) => 4,
        Err(_) => 5,
    }
}

pe_sdk::system! {
    fn press(stage: PrePhysics, read: [b: Button], write: [p: Pressed], sets: [Lamp { mut level, glow, mut heat }, Renderer { mut active }, Transform { mut pos }]) |ctx, me| {
        let (target, kind) = (me.b.target, me.b.kind);
        me.p.result = result(match kind {
            1 | 2 => ctx.set::<Lamp>(target, |l| {
                (me.p.glow, me.p.secret) = (l.glow, l.secret);
                l.level += 1;
                if kind == 2 {
                    (l.glow, l.secret) = (99, 99);
                }
            }),
            3 | 4 => ctx.set::<Renderer>(target, |r| r.active = !r.active),
            5 => ctx.set::<Transform>(target, |t| _ = t.translate(Offset::new(1.0, 0.0, 0.0))),
            _ => ctx.set::<Lamp>(target, |l| l.heat = f32::NAN),
        });
        assert!(kind != 4);
    }
}

pe_sdk::system! {
    fn again(stage: PrePhysics, read: [a: Again], write: [], sets: [Renderer { mut active }]) |ctx, me| {
        let _ = ctx.set::<Renderer>(me.a.target, |r| r.active = !r.active);
    }
}

pe_sdk::script!(
    components: [Count, Bell, Rung, Look, Follow, Order, Paint, Blink, Hide, Lamp, Seen, Button, Pressed, Again, Pose, Renderer, Transform],
    systems: [count, ring, look, follows, give, paint, blink, hides, watch, press, again]
);
