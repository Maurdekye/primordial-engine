//! Systems for pe-logic's order tests (`tests/order.rs`, logic.md 3.5). `look` reads what `bump` writes but comes
//! first in the manifest, so only the field order runs `bump` first. `glow` writes the engine's light from the
//! script's own mark: two copies of this script on one object both write it, and the younger's write stands.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::prelude::*;

pe_sdk::component! {
    /// Counts up by one every frame.
    pub struct Source { n: u32 }
}

pe_sdk::component! {
    /// What `look` saw of the source this frame.
    pub struct Seen { n: u32 }
}

pe_sdk::component! {
    /// The intensity this copy of the script gives the light.
    pub struct Mark { v: f32 }
}

pe_sdk::system! {
    fn look(stage: PrePhysics, read: [s: Source], write: [o: Seen]) |_ctx, me| {
        me.o.n = me.s.n;
    }
}

// It reads the mark only to have something another script can write: `a_stopped_script_...` puts it on a cycle.
pe_sdk::system! {
    fn bump(stage: PrePhysics, read: [_m: Mark], write: [s: Source]) |_ctx, me| {
        me.s.n = me.s.n.wrapping_add(1);
    }
}

pe_sdk::system! {
    fn glow(stage: PrePhysics, read: [m: Mark], write: [l: pe_sdk::engine::Light]) |_ctx, me| {
        me.l.intensity = me.m.v;
    }
}

pe_sdk::script!(
    components: [Source, Seen, Mark, pe_sdk::engine::Light],
    systems: [look, bump, glow],
);
