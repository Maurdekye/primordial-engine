//! A shared script that uses the component of another, local one (logic.md 7.5's two scripts): it reads `draw`'s dial
//! and hands it on. The test puts `draw`'s asset id in place of the zeros.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::component::MemberKey;
use pe_sdk::prelude::*;

pe_sdk::component! {
    /// `draw`'s, as it declares it.
    pub struct dial.Dial { by: MemberKey, angle: f32, passes: u32, steps: u32 }
}

pe_sdk::component! {
    pub struct Seen { angle: f32 }
}

pe_sdk::system! {
    fn copy(stage: PrePhysics, read: [d: Dial { angle }], write: [s: Seen]) |_ctx, me| {
        me.s.angle = me.d.angle;
    }
}

pe_sdk::system! {
    /// Past 1, nobody computes the dial.
    fn free(stage: PostPhysics, read: [s: Seen], write: [d: Dial { mut by }]) |_ctx, me| {
        if me.s.angle > 1.0 {
            me.d.by = MemberKey([0; 32]);
        }
    }
}

pe_sdk::script!(
    uses: [dial = "0000000000000000000000000000000000000000000000000000000000000000"],
    components: [Dial, Seen],
    systems: [copy, free],
);
