//! The script whose methods others call, for pe-logic's tests (`tests/calls.rs`, logic.md 3.8).
//!
//! `open` turns a door unless its lock is shut; other values of the lock make it break in the ways a method can. `watch`,
//! a step system that reads the angle, shows where in the step the callers' writes land.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::engine::Transform;
use pe_sdk::prelude::*;

pe_sdk::component! { pub struct Door { angle: f32, opened: u32 } }
pe_sdk::component! { pub struct Lock { state: u32 } }
pe_sdk::component! { pub struct Seen { angle: f32 } }
// What a knock leaves behind.
pe_sdk::component! { pub struct Knock { kind: u32 } }

pub const SHUT: u32 = 1;
pub const PANICS: u32 = 2;
pub const HANGS: u32 = 3;
pub const SPOILS: u32 = 4;
/// Counts the opening and leaves the angle alone.
pub const COUNTS: u32 = 5;
/// A door opened this often has no angle to give.
pub const WORN: u32 = 1000;

pe_sdk::method! {
    fn open(force: f32) -> bool, read: [l: Lock], write: [d: Door { mut angle, mut opened }] |_ctx, me| {
        if me.l.state == SHUT {
            return false;
        }
        me.d.opened += 1;
        if me.l.state == COUNTS {
            return true;
        }
        me.d.angle += force;
        match me.l.state {
            PANICS => panic!(),
            HANGS => loop {
                core::hint::black_box(());
            },
            SPOILS => me.d.angle = f32::NAN,
            _ => {}
        }
        true
    }
}

pe_sdk::method! {
    fn angle() -> f32, read: [d: Door { angle, opened }], write: [] |_ctx, me| {
        // Not a value a row may hold, to see what comes of a method that gives one.
        if me.d.opened == WORN { f32::NAN } else { me.d.angle }
    }
}

pe_sdk::method! {
    /// Moves an engine field, which a hold keeps.
    fn grow(by: f32), read: [], write: [t: Transform { mut scale }] |_ctx, me| { me.t.set_scale([by; 3]); }
}

/// `knock`'s kinds: leave a `Knock`; the same and panic; destroy the door; throw it up; leave more than a script may in a
/// step.
pub const LEAVES: u32 = 1;
pub const LEAVES_AND_PANICS: u32 = 2;
pub const DESTROYS: u32 = 3;
pub const THROWS: u32 = 4;
pub const LEAVES_TOO_MANY: u32 = 5;

pe_sdk::method! {
    /// Gives the commands a method may; each counts as an opening. The second event names the kind.
    fn knock(kind: u32), read: [], write: [d: Door { mut opened }], creates: true, physics: true, emits: ["early", "knocked"] |ctx, me| {
        me.d.opened += 1;
        let door = ctx.me();
        match kind {
            LEAVES | LEAVES_AND_PANICS => ctx.create(&Knock { kind }).unwrap(),
            DESTROYS => ctx.destroy(door).unwrap(),
            LEAVES_TOO_MANY => (0..1030).for_each(|_| ctx.create(&Knock { kind }).unwrap()),
            THROWS => ctx.set_velocity(door, [0.0, 3.0, 0.0], [0.0; 3]).unwrap(),
            _ => {}
        }
        ctx.emit(1, &[kind as u8]).unwrap();
        assert!(kind != LEAVES_AND_PANICS);
    }
}

pe_sdk::method! {
    /// The step this method is told.
    fn clock() -> u32, read: [], write: [] |ctx, _me| { ctx.frame() as u32 }
}

static ASKED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

pe_sdk::method! {
    /// How often it was asked before in this step, by its static.
    fn nth() -> u32, read: [], write: [] |_ctx, _me| { ASKED.fetch_add(1, core::sync::atomic::Ordering::Relaxed) }
}

pe_sdk::system! {
    fn watch(stage: PrePhysics, read: [d: Door { angle }], write: [s: Seen]) |_ctx, me| {
        me.s.angle = me.d.angle;
    }
}

pe_sdk::method! {
    /// Shuts the lock of `other`, a door too, from this one: 100, or why it can't.
    fn lock_up(other: ObjectId) -> u32, read: [], write: [], sets: [Lock { mut state }] |ctx, _me| {
        match ctx.set::<Lock>(other, |l| l.state = SHUT) {
            Ok(()) => 100,
            Err(SetError::NotYours) => 4,
            Err(_) => 5,
        }
    }
}

pe_sdk::script!(
    components: [Door, Lock, Seen, Knock, Transform],
    systems: [open, angle, grow, knock, watch, clock, nth, lock_up]
);
