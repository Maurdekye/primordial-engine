//! Systems for pe-logic's position tests (`tests/positions.rs`): pe-sdk's `Pos` arithmetic in wasm, cross-checked
//! by the host against pe-core's; `pe.Pose` and the `Transform` accessors over a real store.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::engine::{Hand, Place, Player, Pose, Transform};
use pe_sdk::prelude::*;

pe_sdk::component! {
    /// One case of the cross-check. In: `a`, `b`, `d`. Out: `sum = a + d` and `ok = 1`, or `ok = 0` when out of
    /// range; `diff = a - b`; `dist`, the distance from `a` to `b`.
    pub struct PosCase { a: Pos, b: Pos, sum: Pos, d: [f32; 3], diff: [f32; 3], dist: f32, ok: u32 }
}

pe_sdk::component! {
    /// More of the cross-check. In: `a`, `b`. Out: `a.blend(b, t)` for t = 0, 0.5, 1 (bit k of `ok` set when blend k
    /// is in range), and `a.cell(level)` for each of [`LEVELS`], each axis's `i128` as its low then high `u64`.
    pub struct More { a: Pos, b: Pos, blends: [Pos; 3], ok: u32, _pad: u32, cells: [u64; 36] }
}

/// The levels `cells` covers: both ends of the range and both sides of the chunk.
pub const LEVELS: [i32; 6] = [-60, -1, 0, 1, 63, 64];

pe_sdk::component! {
    /// What `locate` saw: the pose's position, the point `aim` ahead of it, whether the object is a root, and its
    /// place (the offset from its parent for a child, the difference from the pose's position for a root). `step` is
    /// the move `walk` makes each frame.
    pub struct Where {
        home: Pos,
        ahead: Pos,
        aim: OffsetFrom<Own>,
        root: u32,
        place: [f32; 3],
        step: OffsetFrom<Parent>,
    }
}

pe_sdk::component! {
    /// Where `seen` found the object, in the same stage as `walk` moved it.
    pub struct Seen { at: Pos }
}

pe_sdk::component! {
    /// Moves `p` by `by` metres along x each frame with the trapping `+`.
    pub struct Far { p: Pos, by: f32, _pad: u32 }
}

pe_sdk::system! {
    fn cases(stage: PrePhysics, read: [], write: [c: PosCase]) |_ctx, me| {
        match me.c.a.checked_add(Offset::<World>::from_array(me.c.d)) {
            Ok(s) => {
                me.c.sum = s;
                me.c.ok = 1;
            }
            Err(OutOfRange) => {
                me.c.sum = ORIGIN;
                me.c.ok = 0;
            }
        }
        me.c.diff = (me.c.a - me.c.b).to_array();
        me.c.dist = me.c.a.distance(me.c.b);
    }
}

pe_sdk::system! {
    fn more(stage: PrePhysics, read: [], write: [m: More]) |_ctx, me| {
        me.m.ok = 0;
        for (k, t) in [0.0f32, 0.5, 1.0].into_iter().enumerate() {
            match me.m.a.blend(me.m.b, t) {
                Ok(p) => {
                    me.m.blends[k] = p;
                    me.m.ok |= 1 << k;
                }
                Err(OutOfRange) => me.m.blends[k] = ORIGIN,
            }
        }
        for (i, level) in LEVELS.into_iter().enumerate() {
            let c = me.m.a.cell(level).map_or([0; 3], |c| c.c);
            for a in 0..3 {
                me.m.cells[6 * i + 2 * a] = c[a] as u64;
                me.m.cells[6 * i + 2 * a + 1] = (c[a] >> 64) as u64;
            }
        }
    }
}

pe_sdk::system! {
    fn walk(stage: PrePhysics, read: [w: Where], write: [t: Transform]) |_ctx, me| {
        let _ = me.t.translate(me.w.step.get());
    }
}

pe_sdk::system! {
    // After `walk` in the manifest, so in the same stage it sees `walk`'s writes (3.5).
    fn seen(stage: PrePhysics, read: [pose: Pose], write: [s: Seen]) |_ctx, me| {
        me.s.at = me.pose.pos();
    }
}

pe_sdk::system! {
    fn locate(stage: PostPhysics, read: [pose: Pose, t: Transform], write: [w: Where]) |_ctx, me| {
        me.w.home = me.pose.pos();
        me.w.ahead = me.pose.at(me.w.aim.get()).unwrap_or(ORIGIN);
        me.w.root = me.pose.is_root() as u32;
        me.w.place = match me.t.place(me.pose) {
            Place::Root(p) => (p - me.pose.pos()).to_array(),
            Place::Child(o) => o.to_array(),
        };
    }
}

pe_sdk::system! {
    fn overflow(stage: PrePhysics, read: [], write: [f: Far]) |_ctx, me| {
        me.f.p = me.f.p + Offset::new(me.f.by, 0.0, 0.0);
    }
}

pe_sdk::component! {
    pub struct Target { value: u32 }
}

pe_sdk::component! {
    pub struct Nearby {
        ids: [ObjectId; 2],
        offsets: [f32; 6],
        count: u32,
        sum: u32,
        radius: f32,
        missing_pose: u32,
        without_transform: ObjectId,
    }
}

pe_sdk::system! {
    fn nearby(stage: PrePhysics, read: [], write: [result: Nearby, transform: Transform],
              reads: [Target, Pose]) |ctx, me| {
        if me.result.without_transform != ObjectId::default() {
            me.transform.translate(Offset::new(200.0, 0.0, 0.0)).unwrap();
        }
        let mut out = [Near::default(); 2];
        if me.result.radius == 0.0 {
            let _ = ctx.get::<Hand>(ctx.me());
        }
        let hits = ctx.near::<Target>(me.result.radius, &mut out);
        me.result.count = hits.len() as u32;
        me.result.sum = 0;
        me.result.missing_pose = ctx.get::<Pose>(me.result.without_transform).is_none() as u32;
        for (i, hit) in hits.iter().enumerate() {
            me.result.ids[i] = hit.id;
            me.result.offsets[3*i..3*i+3].copy_from_slice(&hit.offset.to_array());
            me.result.sum += ctx.get::<Target>(hit.id).unwrap().value;
            assert!(ctx.get::<Pose>(hit.id).is_some());
        }
    }
}

pe_sdk::component! {
    pub struct HandRead {
        player: ObjectId,
        hand: ObjectId,
        grip: f32,
        same_owner: u32,
    }
}

pe_sdk::system! {
    fn read_hand(stage: PrePhysics, read: [], write: [result: HandRead], reads: [Hand, Player]) |ctx, me| {
        let player = ctx.get::<Player>(me.result.player).unwrap();
        let hand = ctx.get::<Hand>(me.result.hand).unwrap();
        me.result.grip = hand.grip;
        me.result.same_owner = (hand.owner == player.owner) as u32;
    }
}

pe_sdk::script!(
    components: [PosCase, More, Where, Seen, Far, Pose, Transform, Target, Nearby, Hand, Player, HandRead],
    systems: [cases, more, walk, seen, locate, overflow, nearby, read_hand]
);
