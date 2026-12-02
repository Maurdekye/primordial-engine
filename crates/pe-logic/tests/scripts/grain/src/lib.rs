//! Systems for pe-logic's field grain tests (`tests/grain.rs`, logic.md 3.5, manifest v3).
//!
//! `put_a` writes `Pair.a` from `Feed.n`, and `feed` writes `Feed.n` from `Pair.b`. At component grain that is a cycle
//! (each writes what the other reads), so one of them would read a step late; at field grain only `feed` comes
//! first, and `put_a` sees this step's feed. `was` reads `Pair.a` as last step's (`prev`), so it runs before
//! `put_a`. `sneak` writes `Pair.b`, which it doesn't mark `mut`, on objects carrying `Sneaky`. `scan` has a `reads:`
//! entry, so it reads Transform (near queries and poses come from it): it runs after `place`, which writes it.
//! `look` reads its own Transform now and has only a `prev` `reads:` entry: the current read wins, so it runs after
//! `place` too.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::prelude::*;

pe_sdk::component! {
    pub struct Pair { a: u32, b: u32 }
}

pe_sdk::component! {
    pub struct Feed { n: u32 }
}

pe_sdk::component! {
    /// What `was` saw of `Pair.a`.
    pub struct Was { n: u32 }
}

pe_sdk::component! {
    /// Marks the objects `sneak` runs on.
    pub struct Sneaky { on: u32 }
}

pe_sdk::system! {
    fn put_a(stage: PrePhysics, read: [f: Feed], write: [p: Pair { mut a }]) |_ctx, me| {
        me.p.a = me.f.n;
    }
}

pe_sdk::system! {
    fn feed(stage: PrePhysics, read: [p: Pair { b }], write: [f: Feed]) |_ctx, me| {
        me.f.n = me.p.b.wrapping_add(me.f.n);
    }
}

pe_sdk::system! {
    fn was(stage: PrePhysics, read: [prev p: Pair { a }], write: [w: Was]) |_ctx, me| {
        me.w.n = me.p.a;
    }
}

pe_sdk::system! {
    fn sneak(stage: PrePhysics, read: [_s: Sneaky], write: [p: Pair { mut a, b }]) |_ctx, me| {
        me.p.a = me.p.b;
        me.p.b = me.p.b.wrapping_add(1);
    }
}

pe_sdk::component! {
    /// What `scan` counted.
    pub struct Scan { n: u32 }
}

pe_sdk::system! {
    fn scan(stage: PrePhysics, read: [], write: [s: Scan], reads: [Feed]) |_ctx, me| {
        me.s.n = me.s.n.wrapping_add(1);
    }
}

pe_sdk::system! {
    fn place(stage: PrePhysics, read: [_s: Sneaky { on }], write: [_t: pe_sdk::engine::Transform]) |_ctx, _me| {}
}

pe_sdk::component! {
    /// What `look` counted.
    pub struct Look { n: u32 }
}

pe_sdk::system! {
    fn look(stage: PrePhysics, read: [_t: pe_sdk::engine::Transform], write: [l: Look], reads: [prev Feed]) |_ctx, me| {
        me.l.n = me.l.n.wrapping_add(1);
    }
}

pe_sdk::script!(
    components: [Pair, Feed, Was, Sneaky, Scan, Look, pe_sdk::engine::Transform],
    systems: [put_a, feed, was, sneak, scan, place, look],
);
