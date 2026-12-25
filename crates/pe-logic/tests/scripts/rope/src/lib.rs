//! Systems for what isn't here (logic.md 3.6a, 3.6b), for pe-logic's `tests/calls.rs`: `pull` waits for a change and opens a door,
//! `look` asks for another object and calls nothing, and `twist` turns its own door while it opens another one.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::prelude::*;

pe_sdk::methods_of! {
    door {
        fn open(force: f32) -> bool;
    }
}

pe_sdk::component! { pub struct Rope { door: ObjectId, pulls: u32, unused: u32 } }
pe_sdk::component! { pub struct Look { at: ObjectId } }
pe_sdk::component! { pub struct Saw { how_often: u32 } }
pe_sdk::component! { pub struct Twist { on: ObjectId } }
// 1: it opened; 2: it was in use; 3: anything else.
pe_sdk::component! { pub struct Twisted { result: u32 } }
pe_sdk::component! { pub struct door.Door { angle: f32, opened: u32 } }

pe_sdk::system! {
    fn pull(stage: PrePhysics, when: [Rope { pulls }], read: [r: Rope], write: [], calls: [door::open]) |ctx, me| {
        let _ = ctx.call(door::open, me.r.door, (1.0,));
    }
}

pe_sdk::system! {
    fn look(stage: PrePhysics, read: [l: Look], write: [s: Saw], reads: [Look]) |ctx, me| {
        me.s.how_often += u32::from(ctx.get::<Look>(me.l.at).is_some());
    }
}

pe_sdk::system! {
    fn twist(stage: PrePhysics, read: [t: Twist], write: [w: Twisted, d: Door { mut angle }], calls: [door::open]) |ctx, me| {
        me.w.result = match ctx.call(door::open, me.t.on, (1.0,)) {
            Ok(true) => 1,
            Err(CallError::Busy) => 2,
            _ => 3,
        };
        me.d.angle += 0.125;
    }
}

pe_sdk::script!(
    uses: [door = "0000000000000000000000000000000000000000000000000000000000000000"],
    components: [Rope, Look, Saw, Twist, Twisted, Door],
    systems: [pull, look, twist],
);
