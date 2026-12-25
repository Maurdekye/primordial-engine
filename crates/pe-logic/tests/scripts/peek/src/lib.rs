//! A script that describes `pe.BodyState` with a type of its own, to read the hash that pe-sdk's keeps to itself
//! (docs/spec/logic.md 3.2). Every way a row reaches a script gives zeros there: the row it binds, another object's, and
//! a pure link's.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::component::{Component, FieldDesc, decode_field};
use pe_sdk::engine::BodyState;
use pe_sdk::prelude::*;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Raw {
    linear: [f32; 3],
    rest: [u8; 20],
    hash: [u8; 32],
}

impl Component for Raw {
    fn __pe_made() {}
    const NAME: &'static str = BodyState::NAME;
    const FIELDS: &'static [FieldDesc] = BodyState::FIELDS;
    fn decode_row(b: &[u8]) -> Option<Raw> {
        Some(Raw { linear: decode_field(b, 0)?, rest: decode_field(b, 12)?, hash: decode_field(b, 32)? })
    }
}

/// How many bytes of the hash aren't zero.
fn seen(r: &Raw) -> u32 {
    r.hash.iter().filter(|&&b| b != 0).count() as u32
}

pe_sdk::component! {
    /// What each way gave: the hash's bytes that aren't zero, and the speed along x, which does come through.
    pub struct Seen { own: u32, other: u32, speed: f32, other_speed: f32 }
}

pe_sdk::component! {
    pub struct Linked { hash: u32, speed: f32 }
}

pe_sdk::system! {
    fn look(stage: PrePhysics, read: [b: Raw], write: [s: Seen], reads: [Raw]) |ctx, me| {
        me.s.own = seen(me.b);
        me.s.speed = me.b.linear[0];
        if let Some(b) = ctx.get::<Raw>(ctx.me()) {
            me.s.other = seen(&b);
            me.s.other_speed = b.linear[0];
        }
    }
}

pe_sdk::link! {
    fn follow(read: [b: Raw], write: [l: Linked]) |me| {
        me.l.hash = seen(me.b);
        me.l.speed = me.b.linear[0];
    }
}

pe_sdk::script!(components: [Raw, Seen, Linked], systems: [look, follow]);
