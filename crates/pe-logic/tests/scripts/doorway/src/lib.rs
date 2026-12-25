//! A door that opens while there is something with a `Knocks` within its reach, for pe-app's whole games (`sim.rs`): it looks around itself in every step.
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

pe_sdk::script!(components: [Knocks, Door], systems: [opens]);
