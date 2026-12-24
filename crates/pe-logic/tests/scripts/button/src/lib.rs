//! A script that calls another's methods, for pe-logic's tests (`tests/calls.rs`, logic.md 3.8). The test puts the asset
//! id of the script it calls in place of the zeros.
//!
//! `press` opens the door its button names and records what came of it. `wedge` writes the door's angle itself, so its own
//! call to open that door is refused. `nudge` opens a door it only reads, and `gauge` reads it after. `open` has `door`'s signature and passes the call on, so a button can stand between
//! another button and a door.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::engine::Transform;
use pe_sdk::prelude::*;

pe_sdk::methods_of! {
    door {
        fn open(force: f32) -> bool;
        fn angle() -> f32;
        fn grow(by: f32);
        fn knock(kind: u32);
        fn clock() -> u32;
        fn nth() -> u32;
        fn lock_up(other: ObjectId) -> u32;
    }
}

pe_sdk::component! { pub struct Button { door: ObjectId, does: u32, force: f32 } }
// `result`: 100 opened, 101 not opened, otherwise why not (`why`). `through`: the angle by `ctx.get`.
pe_sdk::component! { pub struct Pressed { result: u32, angle: f32, through: f32 } }
pe_sdk::component! { pub struct Wedge { result: u32 } }
pe_sdk::component! { pub struct Gauge { result: u32, angle: f32 } }
pe_sdk::component! { pub struct Tip { door: ObjectId } }
pe_sdk::component! { pub struct door.Door { angle: f32, opened: u32 } }

/// `Button.does`: nothing, open, open and then panic, or grow. `KNOCKS` and `KNOCKS_AND_PANICS` have the knock's kind
/// from bit 8 up.
pub const OPENS: u32 = 1;
pub const PANICS: u32 = 2;
pub const GROWS: u32 = 3;
pub const KNOCKS: u32 = 4;
pub const KNOCKS_AND_PANICS: u32 = 5;
/// `open` opens and grows its own door, then panics.
pub const BREAKS: u32 = 6;
/// Opens with a force that isn't a number.
pub const FORCES_NAN: u32 = 7;
/// Knocks, then makes an object of its own.
pub const KNOCKS_AND_MAKES: u32 = 8;
/// Asks the door for the step it is told, and its own is `angle`.
pub const CLOCKS: u32 = 9;
/// Asks the door how often it was asked, and then may panic.
pub const ASKS: u32 = 10;
pub const ASKS_AND_PANICS: u32 = 11;
/// Has the door shut the lock on the button's own object.
pub const LOCKS_UP: u32 = 12;

fn why(e: CallError) -> u32 {
    match e {
        CallError::Gone => 1,
        CallError::NoMethod => 2,
        CallError::Stopped => 3,
        CallError::Busy => 4,
        CallError::Circle => 5,
        CallError::TooDeep => 6,
        CallError::Off => 7,
    }
}

fn result(r: Result<bool, CallError>) -> u32 {
    r.map_or_else(why, |ok| if ok { 100 } else { 101 })
}

pe_sdk::system! {
    fn press(stage: PrePhysics, read: [b: Button], write: [p: Pressed], reads: [Door], creates: true, emits: ["pressed"], calls: [door::open, door::angle, door::grow, door::knock, door::clock, door::nth, door::lock_up]) |ctx, me| {
        match me.b.does & 0xff {
            OPENS | PANICS => {
                me.p.result = result(ctx.call(door::open, me.b.door, (me.b.force,)));
                me.p.angle = ctx.call(door::angle, me.b.door, ()).unwrap_or(-1.0);
                me.p.through = ctx.get::<Door>(me.b.door).map_or(-1.0, |d| d.angle);
                assert!(me.b.does != PANICS);
            }
            FORCES_NAN => me.p.result = result(ctx.call(door::open, me.b.door, (f32::NAN,))),
            LOCKS_UP => {
                let other = ctx.me();
                me.p.result = ctx.call(door::lock_up, me.b.door, (other,)).unwrap_or_else(why);
            }
            CLOCKS => {
                me.p.result = ctx.call(door::clock, me.b.door, ()).unwrap_or_else(why);
                me.p.angle = ctx.frame() as f32;
            }
            does @ (ASKS | ASKS_AND_PANICS) => {
                me.p.result = ctx.call(door::nth, me.b.door, ()).unwrap_or_else(why);
                assert!(does != ASKS_AND_PANICS);
            }
            GROWS => me.p.result = ctx.call(door::grow, me.b.door, (me.b.force,)).map_or_else(why, |()| 100),
            does @ (KNOCKS | KNOCKS_AND_PANICS | KNOCKS_AND_MAKES) => {
                ctx.emit(0, &[])?;
                me.p.result = ctx.call(door::knock, me.b.door, (me.b.does >> 8,)).map_or_else(why, |()| 100);
                assert!(does != KNOCKS_AND_PANICS);
                if does == KNOCKS_AND_MAKES {
                    ctx.create(&Gauge { result: 1, angle: 0.0 })?;
                }
            }
            _ => {}
        }
    }
}

pe_sdk::system! {
    fn wedge(stage: PrePhysics, read: [], write: [w: Wedge, d: Door { mut angle }], calls: [door::open]) |ctx, me| {
        let target = ctx.me();
        me.w.result = result(ctx.call(door::open, target, (1.0,)));
        me.d.angle += 0.125;
    }
}

// Both bind the door's row on the same objects; between them the first one's call has turned the door.
pe_sdk::system! {
    fn nudge(stage: PrePhysics, read: [d: Door { angle }], write: [g: Gauge { mut result }], calls: [door::open]) |ctx, me| {
        let target = ctx.me();
        me.g.result = result(ctx.call(door::open, target, (1.0 + me.d.angle,)));
    }
}

pe_sdk::system! {
    fn gauge(stage: PrePhysics, read: [d: Door { angle }], write: [g: Gauge { mut angle }]) |_ctx, me| {
        me.g.angle = me.d.angle;
    }
}

// Both bind the object's `Transform` in the same place; between them the first one's call has destroyed a door, which
// moves what stood on it.
pe_sdk::system! {
    fn tip(stage: PrePhysics, read: [o: Tip], write: [t: Transform], calls: [door::knock]) |ctx, me| {
        let _ = &me.t;
        // 3: `door`'s `DESTROYS`.
        let _ = ctx.call(door::knock, me.o.door, (3,));
    }
}

pe_sdk::system! {
    fn settle(stage: PrePhysics, read: [o: Tip], write: [t: Transform]) |_ctx, me| {
        let _ = &me.t;
    }
}

pe_sdk::method! {
    fn open(force: f32) -> bool, read: [b: Button { door, does }], write: [], calls: [door::open, door::grow] |ctx, me| {
        let opened = ctx.call(door::open, me.b.door, (force,)) == Ok(true);
        if me.b.does == BREAKS {
            let _ = ctx.call(door::grow, me.b.door, (2.0,));
            panic!();
        }
        opened
    }
}

pe_sdk::method! {
    fn angle() -> f32, read: [], write: [] |_ctx, _me| { 0.0 }
}

pe_sdk::script!(
    uses: [door = "0000000000000000000000000000000000000000000000000000000000000000"],
    components: [Button, Pressed, Wedge, Gauge, Tip, Door, Transform],
    systems: [press, wedge, nudge, gauge, tip, settle, open, angle],
);
