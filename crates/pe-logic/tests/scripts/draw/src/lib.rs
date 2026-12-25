//! A local script for pe-logic's local runner tests (`tests/local.rs`): per-frame systems, a step system, a write no
//! local script may make, and faults on request.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::component::MemberKey;
use pe_sdk::engine::{Light, Renderer};
use pe_sdk::prelude::*;

pe_sdk::component! {
    /// `by` computes `angle`; every player counts its own passes and steps.
    pub struct Dial {
        by: MemberKey,
        #[decoupled]
        angle: f32,
        #[desynchronized]
        passes: u32,
        #[desynchronized]
        steps: u32,
    }
}

pe_sdk::component! {
    /// 1 writes NaN, 2 panics after writing.
    pub struct Trouble { #[desynchronized] go: u32, #[desynchronized] out: f32 }
}

pe_sdk::system! {
    /// One radian a second, on the computing player's machine only.
    fn turn(stage: Frame, read: [], write: [d: Dial { by, mut angle, mut passes }]) |ctx, me| {
        if me.d.by == ctx.local_user() {
            me.d.angle += ctx.elapsed_s();
        }
        me.d.passes += 1;
    }
}

pe_sdk::system! {
    /// Runs after `turn`: the light's range shows this player's angle, its intensity the published one.
    fn show(stage: Frame, read: [d: Dial { angle }], write: [l: Light { mut intensity, mut range }], reads: [Dial]) |ctx, me| {
        me.l.range = me.d.angle;
        let id = ctx.me();
        me.l.intensity = ctx.published::<Dial>(id).map_or(-1.0, |d| d.angle);
    }
}

pe_sdk::system! {
    fn step(stage: PostPhysics, read: [], write: [d: Dial { mut steps }]) |_ctx, me| {
        me.d.steps += 1;
    }
}

pe_sdk::system! {
    fn trouble(stage: Frame, read: [], write: [t: Trouble { go, mut out }]) |_ctx, me| {
        me.t.out = if me.t.go == 1 { f32::NAN } else { 5.0 };
        assert!(me.t.go != 2);
    }
}

pe_sdk::component! {
    /// What this player's machine was told of who is here.
    pub struct Crowd { #[desynchronized] present: u32, #[desynchronized] joined: u32, #[desynchronized] left: u32 }
}

pe_sdk::system! {
    fn crowd(stage: Frame, read: [], write: [c: Crowd], members: true) |ctx, me| {
        me.c.present = ctx.members().count() as u32;
        me.c.joined += ctx.joined().count() as u32;
        me.c.left += ctx.left().count() as u32;
    }
}

pe_sdk::component! {
    /// Asks `place` for a placement: 1 own, 2 following `of`, 3 attached to it, 4 in the world, 5 a bad scale.
    pub struct Stage { how: u32, _pad: u32, of: ObjectId }
}

pe_sdk::system! {
    fn place(stage: Frame, read: [s: Stage], write: [], draws: true) |ctx, me| {
        let half = core::f32::consts::FRAC_1_SQRT_2;
        match me.s.how {
            1 => ctx.draw(Placement::own(Offset::new(0.0, 1.0, 0.0)).turned([0.0, half, 0.0, half]))?,
            2 => ctx.draw(Placement::following(me.s.of, Offset::new(0.0, 2.0, 0.0)))?,
            3 => ctx.draw(Placement::attached(me.s.of, Offset::new(0.0, 3.0, 0.0)).scaled(0.5))?,
            4 => ctx.draw(Placement::at(ORIGIN))?,
            5 => ctx.draw(Placement::at(ORIGIN).scaled(-1.0))?,
            _ => {}
        }
    }
}

pe_sdk::system! {
    /// After `place`, by its place in the list: the later placement wins.
    fn place_again(stage: Frame, read: [s: Stage], write: [], draws: true) |ctx, me| {
        if me.s.how == 4 {
            ctx.draw(Placement::own(Offset::new(4.0, 0.0, 0.0)))?;
        }
    }
}

pe_sdk::component! {
    /// The step and the time this player's machine was told.
    pub struct Clock { #[desynchronized] step: u64, #[desynchronized] time: f64 }
}

pe_sdk::system! {
    fn clock(stage: Frame, read: [], write: [c: Clock]) |ctx, me| {
        me.c.step = ctx.frame();
        me.c.time = ctx.time();
    }
}

pe_sdk::component! {
    /// `hide` switches the object's drawing for this player. `runs` counts where the object has one, and `sees` is whether that
    /// is on.
    pub struct Tint { show: u32, #[desynchronized] runs: u32, #[desynchronized] sees: u32 }
}

pe_sdk::system! {
    fn hide(stage: Frame, read: [t: Tint { show }], write: [r: Renderer { mut active }]) |_ctx, me| {
        me.r.active = me.t.show != 0;
    }
}

pe_sdk::system! {
    fn tint(stage: Frame, read: [_r: Renderer { shadows }], write: [t: Tint { mut runs }]) |_ctx, me| {
        me.t.runs += 1;
    }
}

pe_sdk::system! {
    fn glance(stage: Frame, read: [], write: [t: Tint { mut sees }], reads: [Renderer]) |ctx, me| {
        let id = ctx.me();
        me.t.sees = ctx.has_on::<Renderer>(id) as u32;
    }
}

pe_sdk::script!(
    components: [Dial, Trouble, Light, Crowd, Stage, Clock, Renderer, Tint],
    systems: [turn, show, step, trouble, crowd, place, place_again, clock, hide, tint, glance]
);
