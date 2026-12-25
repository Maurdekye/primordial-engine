//! Work to order, for `tests/work.rs` (logic.md 4.5): each component asks for one kind of it, on its object.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::engine::Pose;
use pe_sdk::prelude::*;

pe_sdk::component! {
    /// Counts to `spins` in each stage, and adds up what it got in `sum`. Panics afterwards if `trips`.
    pub struct Busy { spins: u32, sum: u32, trips: u32 }
}

fn count(spins: u32, sum: u32) -> u32 {
    (0..spins).fold(sum, |x, k| x.wrapping_mul(1_664_525).rotate_left(5) ^ k)
}

pe_sdk::system! {
    fn early(stage: PrePhysics, read: [], write: [b: Busy]) |_ctx, me| {
        me.b.sum = count(me.b.spins, me.b.sum);
        assert!(me.b.trips == 0);
    }
}

pe_sdk::system! {
    fn late(stage: PostPhysics, read: [], write: [b: Busy]) |_ctx, me| {
        me.b.sum = count(me.b.spins, me.b.sum);
    }
}

pe_sdk::component! {
    /// Its row changes every step, and is wide.
    pub struct Wide { a: [u32; 32] }
}

pe_sdk::system! {
    fn widen(stage: PrePhysics, read: [], write: [w: Wide]) |_ctx, me| {
        me.w.a[0] = me.w.a[0].wrapping_add(1);
    }
}

pe_sdk::component! {
    /// Nothing is done with it.
    pub struct Idle { n: u32 }
}

pe_sdk::system! {
    fn idle(stage: PrePhysics, read: [i: Idle], write: []) |_ctx, me| {
        let _ = me.i.n;
    }
}

pe_sdk::component! {
    /// Makes `want` objects each step, which go again at the end of it.
    pub struct Maker { want: u32 }
}

pe_sdk::component! { pub struct Made { n: u32 } }

pe_sdk::system! {
    fn make(stage: PrePhysics, read: [m: Maker], write: [], creates: true) |ctx, me| {
        for n in 0..me.m.want {
            ctx.create(&Made { n })?;
        }
    }
}

pe_sdk::component! {
    /// Counts its steps, and makes `want` objects in each.
    pub struct Stamp { want: u32, steps: u32 }
}

pe_sdk::system! {
    fn stamp(stage: PrePhysics, read: [], write: [s: Stamp { want, mut steps }], creates: true) |ctx, me| {
        me.s.steps += 1;
        for n in 0..me.s.want {
            ctx.create(&Made { n })?;
        }
    }
}

pe_sdk::system! {
    fn sweep(stage: PostPhysics, read: [m: Made], write: [], creates: true) |ctx, me| {
        let _ = me.m.n;
        let id = ctx.me();
        ctx.destroy(id)?;
    }
}

pe_sdk::component! {
    /// Asks the engine `n` times: for the objects within `radius` (`what` 0), its own `Seek` (1), its pose (2) or a
    /// random number (3).
    pub struct Seek { what: u32, n: u32, radius: f32, got: u32 }
}

pe_sdk::system! {
    fn seek(stage: PrePhysics, read: [], write: [s: Seek], reads: [Idle, Seek, Pose]) |ctx, me| {
        let mut near = [Near::default(); 64];
        for k in 0..me.s.n {
            let got = match me.s.what {
                0 => ctx.near::<Pose>(me.s.radius, &mut near).len() as u32,
                1 => ctx.get::<Seek>(ctx.me()).is_some() as u32,
                2 => ctx.get::<Pose>(ctx.me()).is_some() as u32,
                _ => ctx.rand(k) as u32,
            };
            me.s.got = me.s.got.wrapping_add(got);
        }
    }
}

pe_sdk::component! { pub struct Dial { level: f32, by: f32 } }
pe_sdk::component! { pub struct Lamp { glow: f32 } }

pe_sdk::system! {
    fn turn(stage: PrePhysics, read: [], write: [d: Dial]) |_ctx, me| {
        me.d.level += me.d.by;
    }
}

pe_sdk::link! {
    fn glow(read: [d: Dial { level }], write: [l: Lamp { mut glow }]) |me| {
        me.l.glow = me.d.level * 2.0;
    }
}

pe_sdk::component! {
    /// What its object's lamp shows after the link, and whether the link is behind.
    pub struct Watch { glow: f32, late: u32 }
}

pe_sdk::system! {
    fn watch(stage: PostPhysics, read: [l: Lamp], write: [w: Watch]) |ctx, me| {
        me.w.glow = me.l.glow;
        me.w.late = ctx.late() as u32;
    }
}

pe_sdk::component! {
    /// Read with its object's pose, which its ancestors make up.
    pub struct Deep { n: u32 }
}

pe_sdk::system! {
    fn deep(stage: PrePhysics, read: [d: Deep, p: Pose], write: []) |_ctx, me| {
        let _ = (me.d.n, me.p.scale());
    }
}

pe_sdk::component! {
    /// Emits `n` events each step.
    pub struct Crier { n: u32 }
}

pe_sdk::system! {
    fn cry(stage: PrePhysics, read: [c: Crier], write: [], emits: ["cried"]) |ctx, me| {
        for k in 0..me.c.n {
            ctx.emit(0, &k.to_le_bytes())?;
        }
    }
}

pe_sdk::component! {
    /// Emits `n` events each step too, and counts those that didn't fit instead of failing.
    pub struct Murmur { n: u32, missed: u32 }
}

pe_sdk::system! {
    fn murmur(stage: PrePhysics, read: [], write: [m: Murmur { n, mut missed }], emits: ["murmured"]) |ctx, me| {
        for k in 0..me.m.n {
            me.m.missed += ctx.emit(0, &k.to_le_bytes()).is_err() as u32;
        }
    }
}

pe_sdk::component! {
    /// The place of its row in the script's memory.
    pub struct Place { at: u32 }
}

pe_sdk::system! {
    fn place(stage: PrePhysics, read: [], write: [p: Place]) |_ctx, me| {
        me.p.at = core::ptr::from_ref(&*me.p) as usize as u32;
    }
}

pe_sdk::script!(
    components: [Busy, Wide, Idle, Maker, Made, Seek, Dial, Lamp, Deep, Watch, Crier, Stamp, Murmur, Place, Pose],
    systems: [early, late, widen, idle, make, sweep, seek, turn, glow, deep, watch, cry, stamp, murmur, place],
);
