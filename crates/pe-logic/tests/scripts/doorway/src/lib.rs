//! A door that opens while there is something with a `Knocks` within its reach, for pe-app's whole games (`sim.rs`): it looks around itself in every step.
//! `Names` asks for another object by its id in every step. `Sends` puts a thing down far away.
#![no_std]
#![forbid(unsafe_code)]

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
    /// How often it was `asked` whether the object `at` has a `Knocks`, and how often it `had` one.
    pub struct Names { at: ObjectId, asked: u32, had: u32 }
}

pe_sdk::system! {
    fn asks(stage: PrePhysics, read: [], write: [n: Names { at, mut asked, mut had }], reads: [Knocks]) |ctx, me| {
        me.n.had += ctx.get::<Knocks>(me.n.at).is_some() as u32;
        me.n.asked += 1;
    }
}

pe_sdk::component! {
    /// Puts a copy of `what` down at `at` once something with a `Knocks` is within its reach, and only then: `sent` is 1 after that.
    pub struct Sends { what: ObjectId, at: Pos, reach: f32, sent: u32 }
}

pe_sdk::system! {
    fn sends(stage: PrePhysics, read: [], write: [s: Sends { what, at, reach, mut sent }], reads: [Knocks], creates: true, physics: true) |ctx, me| {
        let mut out = [Near::default(); 4];
        if me.s.sent == 0 && !ctx.near::<Knocks>(me.s.reach, &mut out).is_empty() {
            me.s.sent = 1;
            ctx.copy(me.s.what, me.s.at, [0.0, 0.0, 0.0, 1.0], [0.0; 3], [0.0; 3])?;
        }
    }
}

pe_sdk::script!(components: [Knocks, Door, Names, Sends], systems: [opens, asks, sends]);
