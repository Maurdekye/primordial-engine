//! A door that opens while there is something with a `Knocks` within its reach, for pe-app's whole games (`sim.rs`): it looks around itself in every step.
//! And keys for it: one that comes from far away, and one that is made on the spot.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::engine::{Pose, Transform};
use pe_sdk::prelude::*;

pe_sdk::component! {
    /// What opens a door.
    pub struct Knocks { n: u32 }
}

pe_sdk::component! {
    /// `open`: whether it is, by what lies there now alone. `times` it has opened, and for how many `steps` it was open in all: these go by all that was before, too.
    pub struct Door { reach: f32, open: u32, times: u32, steps: u32 }
}

pe_sdk::system! {
    fn opens(stage: PrePhysics, read: [], write: [d: Door { reach, mut open, mut times, mut steps }], reads: [Knocks]) |ctx, me| {
        let mut out = [Near::default(); 4];
        let open = !ctx.near::<Knocks>(me.d.reach, &mut out).is_empty() as u32;
        me.d.times += (open > me.d.open) as u32;
        me.d.steps += open;
        me.d.open = open;
    }
}

pe_sdk::component! {
    /// Moves its object by `by` metres along z in each of the `steps` steps from `at` on, and back from `back` on.
    pub struct Comes { at: u64, back: u64, steps: u32, by: f32 }
}

pe_sdk::component! {
    /// Makes a copy of `mould` where its object is, in the step `at`.
    pub struct Smith { mould: ObjectId, at: u64 }
}

pe_sdk::component! {
    /// Its object is gone after so many steps.
    pub struct Fades { left: u32 }
}

pe_sdk::system! {
    fn comes(stage: PrePhysics, read: [c: Comes], write: [t: Transform { mut pos }]) |ctx, me| {
        let (now, steps) = (ctx.frame(), me.c.steps as u64);
        let is_in = |from: u64| (from..from + steps).contains(&now);
        let by = is_in(me.c.at) as i32 - is_in(me.c.back) as i32;
        if by != 0 {
            let _ = me.t.translate(Offset::new(0.0, 0.0, me.c.by * by as f32));
        }
    }
}

pe_sdk::system! {
    fn makes(stage: PrePhysics, read: [s: Smith, p: Pose], write: [], creates: true) |ctx, me| {
        if ctx.frame() == me.s.at {
            ctx.copy(me.s.mould, me.p.pos(), [0.0, 0.0, 0.0, 1.0], [0.0; 3], [0.0; 3])?;
        }
    }
}

pe_sdk::system! {
    fn fades(stage: PrePhysics, read: [], write: [f: Fades], creates: true) |ctx, me| {
        me.f.left = me.f.left.saturating_sub(1);
        if me.f.left == 0 {
            let id = ctx.me();
            ctx.destroy(id)?;
        }
    }
}

pe_sdk::script!(components: [Knocks, Door, Comes, Smith, Fades, Pose, Transform], systems: [opens, comes, makes, fades]);
