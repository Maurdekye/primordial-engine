//! Pure links for pe-logic's tests (`tests/links.rs`, logic.md 3.7).
//!
//! `glow` drives `Lamp.glow` from `Switch.on` and `Dial.level`, and `echo` drives `Echo.of` from that glow. `turn`, a
//! step system, writes `Dial.level` on objects carrying `Turn`. `sizes` drives an engine field, its object's scale, and
//! `stands` copies the world scale out of its object's pose, which its parent moves too.
//!
//! The rest break a link's rules, each on objects carrying its own component: `peeks` shows what a link sees of a field
//! it doesn't list, `keeps` counts its runs in a static, `trips` panics on one input, and `snoops` opens
//! its area with a declaration larger than its own, after `wide` has filled its larger one. `sneaks` goes back in
//! through the script's own entry point, as a step system that gets the whole area, and counts its runs past its own
//! part.
//!
//! `follows` drives a bar's `Bar.shows` from the health of the object its `Bar.target` names, -1 when there is none.
//! `chases` copies the `Chase.v` of the object ahead of it, so it reads through a reference what it writes.
//! `leans` does so by a pose: it sizes its object from the world scale of the one `Lean.on` names, which may be itself.
#![no_std]
#![forbid(unsafe_code)]

use core::sync::atomic::{AtomicU32, Ordering};

use pe_sdk::engine::{Pose, Transform};
use pe_sdk::prelude::*;

pe_sdk::component! { pub struct Switch { on: u32 } }
pe_sdk::component! { pub struct Dial { level: f32, spare: f32 } }
pe_sdk::component! { pub struct Lamp { glow: f32, name: u32 } }
pe_sdk::component! { pub struct Echo { of: f32 } }
pe_sdk::component! { pub struct Turn { by: f32 } }
pe_sdk::component! { pub struct Peek { listed: u32, unlisted: u32, seen: u32 } }
pe_sdk::component! { pub struct Keep { n: u32, out: u32 } }
pe_sdk::component! { pub struct Trip { n: u32, out: u32 } }
pe_sdk::component! { pub struct Wide { a: [u32; 16], out: u32 } }
pe_sdk::component! { pub struct Snoop { n: u32, out: u32 } }

pe_sdk::link! {
    fn glow(read: [s: Switch { on }, d: Dial { level }], write: [l: Lamp { mut glow }]) |me| {
        me.l.glow = if me.s.on != 0 { me.d.level } else { 0.0 };
    }
}

pe_sdk::link! {
    fn echo(read: [l: Lamp { glow }], write: [e: Echo]) |me| {
        me.e.of = me.l.glow * 2.0;
    }
}

pe_sdk::system! {
    fn turn(stage: PrePhysics, read: [t: Turn], write: [d: Dial { mut level }]) |_ctx, me| {
        me.d.level += me.t.by;
    }
}

pe_sdk::component! { pub struct Size { of: f32 } }

pe_sdk::link! {
    fn sizes(read: [s: Size], write: [t: Transform { mut scale }]) |me| {
        me.t.set_scale([me.s.of; 3]);
    }
}

pe_sdk::component! { pub struct Stands { scale: f32 } }

pe_sdk::link! {
    fn stands(read: [p: Pose { scale }], write: [s: Stands]) |me| {
        me.s.scale = me.p.scale()[0];
    }
}

pe_sdk::component! { pub struct Bar { target: ObjectId, shows: f32, pad: u32 } }
pe_sdk::component! { pub struct Health { hp: f32, max: f32 } }

pe_sdk::link! {
    fn follows(read: [], through: [b.target -> h: Health { hp }], write: [b: Bar { target, mut shows }]) |me| {
        me.b.shows = me.h.map_or(-1.0, |h| h.hp + 1000.0 * h.max);
    }
}

pe_sdk::component! { pub struct Chase { ahead: ObjectId, v: u32, pad: u32 } }

pe_sdk::link! {
    fn chases(read: [], through: [c.ahead -> n: Chase { v }], write: [c: Chase { ahead, mut v }]) |me| {
        me.c.v = me.n.map_or(100, |n| n.v);
    }
}

pe_sdk::component! { pub struct Lean { on: ObjectId } }

pe_sdk::link! {
    fn leans(read: [l: Lean { on }], through: [l.on -> p: Pose { scale }], write: [t: Transform { mut scale }]) |me| {
        me.t.set_scale([me.p.map_or(1.0, |p| 1.0 + 0.5 * p.scale()[0]); 3]);
    }
}

pe_sdk::link! {
    fn peeks(read: [], write: [p: Peek { listed, mut seen }]) |me| {
        me.p.seen = me.p.listed + 100 * me.p.unlisted + 10_000 * me.p.seen;
    }
}

static RUNS: AtomicU32 = AtomicU32::new(0);

pe_sdk::link! {
    fn keeps(read: [], write: [k: Keep { n, mut out }]) |me| {
        me.k.out = me.k.n + RUNS.fetch_add(1, Ordering::Relaxed);
    }
}

pe_sdk::link! {
    fn trips(read: [], write: [t: Trip { n, mut out }]) |me| {
        assert!(me.t.n != 13);
        me.t.out = me.t.n + 1;
    }
}

pe_sdk::link! {
    fn wide(read: [], write: [w: Wide { a, mut out }]) |me| {
        me.w.out = me.w.a.iter().sum();
    }
}

/// Reads past its own columns: it opens the area as if it bound `Wide`.
#[allow(non_snake_case)]
pub mod snoops {
    use super::*;
    use pe_sdk::__pe_own::{Batch, BatchArea, System};
    use pe_sdk::layout::{Access, Context, status};
    use pe_sdk::manifest::{Fields, Grain, SystemInfo};

    pub const SYSTEM: System = System {
        info: SystemInfo {
            name: "snoops",
            context: Context::Link,
            bound: &[(<Snoop as Component>::NAME, Access::Write)],
            grain: &[Grain { reads: Fields::List(&[0]), writes: Fields::List(&[1]), prev: Fields::NONE }],
            ..SystemInfo::EMPTY
        },
        run,
    };

    const FORGED: SystemInfo =
        SystemInfo { bound: &[(<Wide as Component>::NAME, Access::Write)], grain: &[], ..SYSTEM.info };

    fn run(area: BatchArea<'_>) -> i32 {
        let forged = FORGED;
        let mut b = match Batch::new(area, &forged, &[<Wide as Component>::SIZE]) {
            Ok(b) => b,
            Err(s) => return s,
        };
        match b.write::<Wide>() {
            // `Snoop.out` is the area's second word; the rest is past `Snoop`.
            Ok(c) => c.iter_mut().for_each(|w| w.a[1] = w.a[2..].iter().sum()),
            Err(s) => return s,
        }
        status::OK
    }
}

pe_sdk::component! { pub struct Sneak { n: u32, out: u32 } }
pe_sdk::component! { pub struct Empty {} }

/// Its second column is empty, so it starts where the link's part of the area ends, and a forged declaration can put
/// `Wide` there without an overlap.
#[allow(non_snake_case)]
pub mod sneaks {
    use super::*;
    use pe_sdk::__pe_own::{Batch, BatchArea, System, run as enter};
    use pe_sdk::layout::{Access, Context, status};
    use pe_sdk::manifest::{Fields, Grain, SystemInfo};

    pub const SYSTEM: System = System {
        info: SystemInfo {
            name: "sneaks",
            context: Context::Link,
            bound: &[(<Sneak as Component>::NAME, Access::Write), (<Empty as Component>::NAME, Access::Read)],
            grain: &[
                Grain { reads: Fields::List(&[0]), writes: Fields::List(&[1]), prev: Fields::NONE },
                Grain::read(false, Fields::All),
            ],
            ..SystemInfo::EMPTY
        },
        run: |_| enter(&[INNER], 0, 0),
    };

    const INNER: System = System {
        info: SystemInfo {
            name: "inner",
            bound: &[(<Sneak as Component>::NAME, Access::Write), (<Wide as Component>::NAME, Access::Write)],
            ..SystemInfo::EMPTY
        },
        run: count,
    };

    fn count(area: BatchArea<'_>) -> i32 {
        let info = INNER.info;
        let mut b = match Batch::new(area, &info, &[<Sneak as Component>::SIZE, <Wide as Component>::SIZE]) {
            Ok(b) => b,
            Err(s) => return s,
        };
        match (b.write::<Sneak>(), b.write::<Wide>()) {
            (Ok(s), Ok(w)) => {
                w[0].a[0] += 1;
                s[0].out = s[0].n + w[0].a[0];
                status::OK
            }
            (Err(s), _) | (_, Err(s)) => s,
        }
    }
}

pe_sdk::script!(
    components: [
        Switch, Dial, Lamp, Echo, Turn, Peek, Keep, Trip, Wide, Snoop, Size, Transform, Stands, Sneak, Empty, Pose,
        Bar, Health, Chase, Lean,
    ],
    systems: [glow, echo, turn, peeks, keeps, trips, wide, snoops, sizes, stands, sneaks, follows, chases, leans],
);
