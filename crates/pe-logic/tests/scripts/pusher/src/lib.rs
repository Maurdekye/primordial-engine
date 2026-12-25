//! A button that pushes something of another script, whatever that is, and names nothing but its method `open`, for pe-replica's
//! tests (`tests/telling.rs`). The test puts the asset id of the script it calls in place of the zeros.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::prelude::*;

pe_sdk::methods_of! {
    door {
        fn open(force: f32) -> bool;
    }
}

pe_sdk::component! { pub struct Button { door: ObjectId, does: u32, force: f32 } }

/// `Button.does` of `button`: it neither asks nor looks what comes of it.
pub const TELLS_ONLY: u32 = 14;

pe_sdk::system! {
    fn press(stage: PrePhysics, read: [b: Button], write: [], calls: [door::open]) |ctx, me| {
        if me.b.does == TELLS_ONLY {
            ctx.tell(door::open, me.b.door, (me.b.force,));
        }
    }
}

pe_sdk::script!(
    uses: [door = "0000000000000000000000000000000000000000000000000000000000000000"],
    components: [Button],
    systems: [press],
);
