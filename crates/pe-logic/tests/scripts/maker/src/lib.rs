//! Systems for `tests/made.rs` (logic.md 4.4): scripts that make many objects.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::prelude::*;

pe_sdk::component! {
    /// Asks for `want` new objects each step, or, if `careful`, for no more than there is room for, which it notes.
    pub struct Maker { want: u32, careful: u32, room: u32, gone: u32 }
}

pe_sdk::component! {
    /// One that was made. Destroyed at the end of its step if `gone`.
    pub struct Made { gone: u32 }
}

pe_sdk::component! {
    /// Makes another of itself each step.
    pub struct Twin { n: u32 }
}

pe_sdk::system! {
    fn make(stage: PrePhysics, read: [], write: [m: Maker], creates: true) |ctx, me| {
        me.m.room = ctx.room();
        let n = if me.m.careful != 0 { me.m.want.min(me.m.room) } else { me.m.want };
        for _ in 0..n {
            ctx.create(&Made { gone: me.m.gone })?;
        }
    }
}

pe_sdk::system! {
    fn double(stage: PrePhysics, read: [t: Twin], write: [], creates: true) |ctx, me| {
        // Past what its commands hold, too: it goes on.
        let _ = ctx.create(&Twin { n: me.t.n.wrapping_add(1) });
    }
}

pe_sdk::system! {
    fn sweep(stage: PostPhysics, read: [m: Made], write: [], creates: true) |ctx, me| {
        if me.m.gone != 0 {
            let id = ctx.me();
            ctx.destroy(id)?;
        }
    }
}

pe_sdk::script!(
    components: [Maker, Made, Twin],
    systems: [make, double, sweep],
);
