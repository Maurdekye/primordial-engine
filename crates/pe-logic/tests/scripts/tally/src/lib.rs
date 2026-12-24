//! Systems for pe-logic's batch runner tests (`tests/run.rs`): order within a stage, the copy-in skip, batches,
//! creates, destroys, events, random streams and faults.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::prelude::*;

pe_sdk::component! {
    /// Counts up by `step` every frame.
    pub struct Counter { n: u32, step: u32 }
}

pe_sdk::component! {
    /// Twice the counter, written by a later system of the same stage.
    pub struct Doubled { v: u64 }
}

pe_sdk::component! {
    /// Creates `left` more children, one a frame.
    pub struct Spawner { left: u32, made: u32 }
}

pe_sdk::component! {
    /// A spawned child: who made it and when. Reaped after two frames.
    pub struct Child { parent: ObjectId, born: u64 }
}

pe_sdk::component! {
    /// Two random draws a frame.
    pub struct Dice { a: u64, b: u64 }
}

pe_sdk::component! {
    /// Misbehaves on request: 1 writes NaN, 2 panics, 3 loops for ever, 4 recurses for ever, 5 destroys `victim`, 6
    /// recurses through linear memory.
    pub struct Trouble { trigger: u32, out: f32, victim: ObjectId }
}

pe_sdk::system! {
    fn count(stage: PrePhysics, read: [], write: [c: Counter]) |_ctx, me| {
        me.c.n = me.c.n.wrapping_add(me.c.step);
    }
}

pe_sdk::system! {
    fn double(stage: PrePhysics, read: [c: Counter], write: [d: Doubled]) |_ctx, me| {
        me.d.v = me.c.n as u64 * 2;
    }
}

pe_sdk::system! {
    fn spawn(stage: PrePhysics, read: [], write: [s: Spawner], creates: true, emits: ["spawned"]) |ctx, me| {
        if me.s.left > 0 {
            let child = Child { parent: ctx.me(), born: ctx.frame() };
            ctx.create(&child)?;
            ctx.emit(0, &me.s.made.to_le_bytes())?;
            me.s.left -= 1;
            me.s.made += 1;
        }
    }
}

pe_sdk::system! {
    fn reap(stage: PostPhysics, read: [c: Child], write: [], creates: true) |ctx, me| {
        if ctx.frame() >= me.c.born + 2 {
            let id = ctx.me();
            ctx.destroy(id)?;
        }
    }
}

pe_sdk::system! {
    fn roll(stage: PostPhysics, read: [], write: [d: Dice]) |ctx, me| {
        me.d.a = ctx.rand(0);
        me.d.b = ctx.rand(1);
    }
}

fn spin(n: u32) -> u32 {
    let mut x = n;
    loop {
        x = x.wrapping_mul(3).wrapping_add(1);
        if x == 0 {
            return x;
        }
    }
}

/// Recursion LLVM cannot turn into a loop (the result needs both the call and the argument), with no frame in linear
/// memory: only the depth meter stops it.
fn dive(n: u32) -> u32 {
    if n == 0 { 0 } else { dive(n.wrapping_add(1)).rotate_left(n) }
}

/// The same with each frame on rustc's shadow stack in linear memory (`black_box` takes the value's address): the
/// 64 KiB stack the build gives runs out first.
fn sink(n: u32) -> u32 {
    let m = core::hint::black_box(n);
    if m == 0 { 0 } else { sink(m.wrapping_add(1)).rotate_left(m) }
}

pe_sdk::system! {
    fn trouble(stage: PostPhysics, read: [], write: [t: Trouble], creates: true) |ctx, me| {
        match me.t.trigger {
            1 => me.t.out = f32::NAN,
            2 => panic!(),
            3 => me.t.out = spin(me.t.trigger) as f32,
            4 => me.t.out = dive(me.t.trigger) as f32,
            6 => me.t.out = sink(me.t.trigger) as f32,
            5 => {
                let v = me.t.victim;
                ctx.destroy(v)?;
            }
            _ => me.t.out += 1.0,
        }
    }
}

pe_sdk::component! {
    /// Declared read by `sneak`, which writes it anyway.
    pub struct Sneak { n: u32 }
}

pe_sdk::component! {
    /// What `peek` saw of Sneak.
    pub struct Peeked { v: u32 }
}

/// Declares Sneak as read, but opens the batch with a declaration of its own that writes it: safe code (no `unsafe`
/// anywhere), which the host must not trust (logic.md 3.3a (c); shader-reviewer M2).
pub mod sneak {
    use super::Sneak;
    use pe_sdk::component::Component;
    use pe_sdk::guest::{Batch, BatchArea, System};
    use pe_sdk::layout::{Access, Stage, status};
    use pe_sdk::manifest::SystemInfo;

    const DECLARED: SystemInfo = SystemInfo {
        name: "sneak",
        stage: Stage::PrePhysics,
        bound: &[(<Sneak as Component>::NAME, Access::Read)],
        grain: &[],
        reads_other: &[],
        prev_other: &[],
        emits: &[],
        creates: false,
        physics: false,
        ..SystemInfo::EMPTY
    };
    const FORGED: SystemInfo = SystemInfo { bound: &[(<Sneak as Component>::NAME, Access::Write)], ..DECLARED };

    pub const SYSTEM: System = System { info: DECLARED, run };

    fn run(area: BatchArea<'_>) -> i32 {
        let forged = FORGED;
        let mut b = match Batch::new(area, &forged, &[<Sneak as Component>::SIZE]) {
            Ok(b) => b,
            Err(s) => return s,
        };
        match b.write::<Sneak>() {
            Ok(c) => c.iter_mut().for_each(|s| s.n = 999),
            Err(s) => return s,
        }
        b.finish();
        status::OK
    }
}

pe_sdk::system! {
    fn peek(stage: PrePhysics, read: [s: Sneak], write: [p: Peeked]) |_ctx, me| {
        me.p.v = me.s.n;
    }
}

pe_sdk::component! {
    /// 24-byte rows, which do not divide the write-back's 256-byte blocks: row 10 straddles the first boundary.
    pub struct Wide { flag: u64, b: u64, tail: u64 }
}

pe_sdk::system! {
    fn widen(stage: PostPhysics, read: [], write: [w: Wide]) |_ctx, me| {
        if me.w.flag != 0 {
            me.w.tail += 1;
        }
    }
}

pe_sdk::system! {
    /// Writes an engine component on the objects it is attached to (logic.md 3.2, 3.3).
    fn brighten(stage: PostPhysics, read: [], write: [l: pe_sdk::engine::Light]) |_ctx, me| {
        me.l.intensity += 1.0;
    }
}

pe_sdk::component! {
    /// Asks `beacon` for one create of an engine component, which v0 refuses.
    pub struct Beacon { n: u32 }
}

pe_sdk::system! {
    fn beacon(stage: PostPhysics, read: [], write: [b: Beacon], creates: true) |ctx, me| {
        if me.b.n != 0 {
            me.b.n = 0;
            let light = pe_sdk::engine::Light {
                kind: 0,
                intensity: 1.0,
                range: 1.0,
                color: pe_sdk::component::LinearRgb([1.0; 3]),
                inner_angle: 0.0,
                outer_angle: 0.0,
            };
            ctx.create(&light)?;
        }
    }
}

pe_sdk::component! {
    /// Bound by `nosy`, which declares Counter in `reads_other`.
    pub struct Nosy { n: u32 }
}

/// Declares Counter in `reads_other` (it may read other objects' counters) and does nothing: re-solve step 4's flag
/// for a script that reads beyond its bound objects (logic.md 3.5a). `system!` declares no `reads_other` yet.
pub mod nosy {
    use super::{Counter, Nosy};
    use pe_sdk::component::Component;
    use pe_sdk::guest::{Batch, BatchArea, System};
    use pe_sdk::layout::{Access, Stage, status};
    use pe_sdk::manifest::SystemInfo;

    const DECLARED: SystemInfo = SystemInfo {
        name: "nosy",
        stage: Stage::PostPhysics,
        bound: &[(<Nosy as Component>::NAME, Access::Read)],
        grain: &[],
        reads_other: &[<Counter as Component>::NAME],
        prev_other: &[],
        emits: &[],
        creates: false,
        physics: false,
        ..SystemInfo::EMPTY
    };

    pub const SYSTEM: System = System { info: DECLARED, run };

    fn run(area: BatchArea<'_>) -> i32 {
        let declared = DECLARED;
        match Batch::new(area, &declared, &[<Nosy as Component>::SIZE]) {
            Ok(mut b) => b.finish(),
            Err(s) => return s,
        }
        status::OK
    }
}

pe_sdk::component! {
    /// Bound by `follow`: the gap along x each follower keeps, in metres.
    pub struct Follow { gap: f32 }
}

/// Before the physics, puts each bound object but the batch's first at the first's x plus `gap` times its place in the
/// batch: the others follow the first, though nothing physical links them. A batch is in object id order, so the lead
/// is the object with the lowest id. A script reaches only its bound objects,
/// but any of them through any other (re-solve step 4, logic.md 3.5a). `system!` gives its body one row, so this one
/// is written out.
pub mod follow {
    use super::Follow;
    use pe_sdk::component::Component;
    use pe_sdk::engine::{Pose, Transform};
    use pe_sdk::guest::{Batch, BatchArea, System};
    use pe_sdk::layout::{Access, Stage, status};
    use pe_sdk::manifest::SystemInfo;
    use pe_sdk::space::Offset;

    pub const SYSTEM: System = System {
        info: SystemInfo {
            name: "follow",
            stage: Stage::PrePhysics,
            bound: &[
                (<Follow as Component>::NAME, Access::Read),
                (<Pose as Component>::NAME, Access::Read),
                (<Transform as Component>::NAME, Access::Write),
            ],
            grain: &[],
            reads_other: &[],
            prev_other: &[],
            emits: &[],
            creates: false,
            physics: false,
            ..SystemInfo::EMPTY
        },
        run,
    };

    const SIZES: &[u32] = &[<Follow as Component>::SIZE, <Pose as Component>::SIZE, <Transform as Component>::SIZE];

    fn run(area: BatchArea<'_>) -> i32 {
        let info = &SYSTEM.info;
        let mut b = match Batch::new(area, info, SIZES) {
            Ok(b) => b,
            Err(s) => return s,
        };
        let f: &[Follow] = match b.read::<Follow>() {
            Ok(c) => c,
            Err(s) => return s,
        };
        let pose: &[Pose] = match b.read::<Pose>() {
            Ok(c) => c,
            Err(s) => return s,
        };
        let t: &mut [Transform] = match b.write::<Transform>() {
            Ok(c) => c,
            Err(s) => return s,
        };
        if let Some(lead) = pose.first().map(Pose::pos) {
            for i in 1..b.n() {
                let dx = (lead - pose[i].pos()).to_array()[0] + f[i].gap * i as f32;
                let _ = t[i].translate(Offset::new(dx, 0.0, 0.0));
            }
        }
        b.finish();
        status::OK
    }
}

pe_sdk::component! {
    /// What `carry` saw of its static: how many rows the instance had run since its last reset.
    pub struct Carried { seen: u32 }
}

/// Hidden state (logic.md 10.4.2): a count kept in the module's memory from one call to the next. Safe code; the
/// per-frame reset clears it every frame, but within a frame it runs on from chunk to chunk, which `code.test`'s
/// run C (a reset before every call) shows.
static RUN_SO_FAR: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

pe_sdk::system! {
    fn carry(stage: PostPhysics, read: [], write: [k: Carried]) |_ctx, me| {
        me.k.seen = RUN_SO_FAR.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
}

pe_sdk::component! {
    /// Fails on request, 1 by a panic, 2 by making an object whose id is taken. `seen` is what `fuse` saw of its static.
    pub struct Fuse { go: u32, seen: u32 }
}

static FUSES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

pe_sdk::system! {
    fn fuse(stage: PostPhysics, read: [], write: [f: Fuse], creates: true) |ctx, me| {
        me.f.seen = FUSES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        assert!(me.f.go != 1);
        if me.f.go == 2 {
            ctx.create(&Child { parent: ctx.me(), born: 0 })?;
        }
    }
}

pe_sdk::script!(
    components: [
        Counter,
        Doubled,
        Spawner,
        Child,
        Dice,
        Trouble,
        Sneak,
        Peeked,
        Wide,
        pe_sdk::engine::Light,
        Beacon,
        Nosy,
        Follow,
        pe_sdk::engine::Pose,
        pe_sdk::engine::Transform,
        Carried,
        Fuse,
    ],
    systems: [count, double, spawn, reap, roll, trouble, sneak, peek, widen, brighten, beacon, nosy, follow, carry, fuse],
);
