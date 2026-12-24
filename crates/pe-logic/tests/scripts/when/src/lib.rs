//! Systems that wait for a change, for pe-logic's tests (`tests/when.rs`, logic.md 3.5b).
//!
//! `ring` counts the changes of `Bell.pulls`. `climb` writes the field it waits for. `any` waits for a whole component.
//! `pass` reads another object's `Cell`, which may be written in the same pass. `pop` makes an object, and panics at 666. `grow` writes the
//! scale it waits for. `heavy0` to `heavy7` do nothing but take time.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::engine::Transform;
use pe_sdk::prelude::*;

pe_sdk::component! { pub struct Bell { pulls: u32, size: u32 } }
pe_sdk::component! { pub struct Rung { times: u32, heard: u32 } }

pe_sdk::system! {
    fn ring(stage: PrePhysics, when: [Bell { pulls }], read: [b: Bell], write: [r: Rung]) |_ctx, me| {
        me.r.times += 1;
        me.r.heard = me.b.pulls;
    }
}

pe_sdk::component! { pub struct Climb { n: u32, runs: u32 } }

pe_sdk::system! {
    fn climb(stage: PrePhysics, when: [Climb { n }], read: [], write: [c: Climb]) |_ctx, me| {
        me.c.n += 10;
        me.c.runs += 1;
    }
}

pe_sdk::component! { pub struct Pair { a: u32, b: u32 } }
pe_sdk::component! { pub struct Seen { times: u32 } }

pe_sdk::system! {
    fn any(stage: PostPhysics, when: [Pair], read: [_p: Pair], write: [s: Seen]) |_ctx, me| {
        me.s.times += 1;
    }
}

pe_sdk::component! { pub struct Cell { next: ObjectId, go: u32, v: u32 } }

pe_sdk::system! {
    fn pass(stage: PrePhysics, when: [Cell { go }], read: [], write: [c: Cell { next, go, mut v }], reads: [Cell]) |ctx, me| {
        me.c.v = 1 + ctx.get::<Cell>(me.c.next).map_or(0, |c| c.v);
    }
}

pe_sdk::component! { pub struct Pop { n: u32 } }

pe_sdk::system! {
    fn pop(stage: PrePhysics, when: [Pop { n }], read: [p: Pop], write: [], creates: true) |ctx, me| {
        assert!(me.p.n != 666);
        ctx.create(&Seen { times: me.p.n })?;
    }
}

pe_sdk::component! { pub struct Grown { times: u32 } }

pe_sdk::system! {
    fn grow(stage: PrePhysics, when: [Transform { scale }], read: [], write: [t: Transform, g: Grown]) |_ctx, me| {
        let [x, y, z] = me.t.scale();
        me.t.set_scale([2.0 * x, 2.0 * y, 2.0 * z]);
        me.g.times += 1;
    }
}

pe_sdk::component! {
    /// Each `heavy` system counts to `spins` when `go` changes.
    pub struct Load { go: u32, spins: u32 }
}

macro_rules! heavy {
    ($($name:ident)*) => { $(
        pe_sdk::system! {
            fn $name(stage: PrePhysics, when: [Load { go }], read: [l: Load], write: []) |_ctx, me| {
                let sum = (0..me.l.spins).fold(me.l.go, |x, k| x.wrapping_mul(1_664_525).rotate_left(5) ^ k);
                assert!(sum != 1);
            }
        }
    )* };
}
heavy! { heavy0 heavy1 heavy2 heavy3 heavy4 heavy5 heavy6 heavy7 }

pe_sdk::script!(
    components: [Bell, Rung, Climb, Pair, Seen, Cell, Pop, Grown, Load, Transform],
    systems: [
        ring, climb, any, pass, pop, grow, heavy0, heavy1, heavy2, heavy3, heavy4, heavy5, heavy6, heavy7
    ],
);
