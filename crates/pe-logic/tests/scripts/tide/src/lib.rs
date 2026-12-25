//! A shared script that moves an input of a player's shader (logic.md 7.5). The test puts the shader's asset id in place of
//! the zeros.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::prelude::*;

pe_sdk::component! {
    /// The shader's inputs, all of them and in its order.
    pub struct water.Water { speed: f32 }
}

pe_sdk::component! {
    pub struct Tide { rise: f32 }
}

pe_sdk::system! {
    fn turn(stage: PrePhysics, read: [t: Tide], write: [w: Water { mut speed }]) |_ctx, me| {
        me.w.speed += me.t.rise;
    }
}

pe_sdk::script!(
    uses: [water = "0000000000000000000000000000000000000000000000000000000000000000"],
    components: [Water, Tide],
    systems: [turn],
);
