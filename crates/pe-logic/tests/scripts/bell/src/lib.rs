//! A script that only tells another's method something and never asks (`ctx.tell`, logic.md 3.8a), for pe-logic's `tests/calls.rs`.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::prelude::*;

pe_sdk::methods_of! {
    door {
        fn open(force: f32) -> bool;
    }
}

pe_sdk::component! { pub struct Bell { door: ObjectId, force: f32, unused: u32 } }

pe_sdk::system! {
    fn ring(stage: PrePhysics, read: [b: Bell], write: [], calls: [door::open]) |ctx, me| {
        ctx.tell(door::open, me.b.door, (me.b.force,));
    }
}

pe_sdk::script!(
    uses: [door = "0000000000000000000000000000000000000000000000000000000000000000"],
    components: [Bell],
    systems: [ring],
);
