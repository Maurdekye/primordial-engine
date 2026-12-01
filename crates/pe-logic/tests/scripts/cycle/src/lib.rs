//! Systems for pe-logic's pinned-break tests (`tests/order.rs`, logic.md 3.5): `a` writes X from Y and `b` writes Y
//! from X, a cycle. By default the older system, `a`, runs first and reads Y one step late; a pin on `b`'s read of X
//! cuts the cycle there instead.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::prelude::*;

pe_sdk::component! {
    /// One more than the Y `a` saw.
    pub struct X { n: u32 }
}

pe_sdk::component! {
    /// Twice the X `b` saw.
    pub struct Y { n: u32 }
}

pe_sdk::system! {
    fn a(stage: PrePhysics, read: [y: Y], write: [x: X]) |_ctx, me| {
        me.x.n = me.y.n.wrapping_add(1);
    }
}

pe_sdk::system! {
    fn b(stage: PrePhysics, read: [x: X], write: [y: Y]) |_ctx, me| {
        me.y.n = me.x.n.wrapping_mul(2);
    }
}

pe_sdk::script!(
    components: [X, Y],
    systems: [a, b],
);
