//! The member list (logic.md 7.5): a shared script that hands a job on when the player who has it leaves.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::component::MemberKey;
use pe_sdk::prelude::*;

pe_sdk::component! {
    /// `by` has the job; the counts are what the script was told.
    pub struct Job { by: MemberKey, present: u32, joined: u32, left: u32 }
}

pe_sdk::component! {
    pub struct Sly { n: u32 }
}

pe_sdk::system! {
    fn hand_on(stage: PrePhysics, read: [], write: [j: Job], members: true) |ctx, me| {
        me.j.present = ctx.members().count() as u32;
        me.j.joined += ctx.joined().count() as u32;
        me.j.left += ctx.left().count() as u32;
        let by = me.j.by;
        if ctx.left().any(|m| m == by) {
            me.j.by = ctx.members().next().unwrap_or(MemberKey([0; 32]));
        }
    }
}

pe_sdk::system! {
    /// Reads the list without declaring it.
    fn sly(stage: PostPhysics, read: [], write: [s: Sly]) |ctx, me| {
        me.s.n = ctx.members().count() as u32;
    }
}

pe_sdk::script!(components: [Job, Sly], systems: [hand_on, sly]);
