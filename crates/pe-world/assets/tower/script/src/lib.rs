//! The tower-and-cannon game (the user's second test world): world logic over the fixtures that pe-world's
//! `preset::tower` builds and the install attaches this script to. Each system binds one role component, so it runs
//! over exactly its fixtures and needs no lookup by name.
//!
//! Step B's first part: the roles, the round state and the lamps. While the script isn't live the lamps keep the
//! preset's unlit colour, which means "not ready"; once it runs they show the lobby. Reading players and hands (the
//! start button, the picker, seating, the win and lose checks) comes with scripts' reads of other objects (G1);
//! seating and towers with logic placing and copying bodies (G2, G3).
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::engine::Light;
use pe_sdk::prelude::*;

pe_sdk::component! {
    /// The round's state, on the game root. `since`: the frame the phase began. The ids are written once by the
    /// install: the tower templates in pick order, and the cannonball template. `phase`: 0 lobby, 1 playing, 2
    /// showing the result. `pick`: the chosen tower, 0 jenga, 1 scaffolding, 2 crate pyramid. `rounds`: rounds begun.
    /// `winner`: the last round's, 0 none yet, 1 the tower's player, 2 the cannon's. Fields run widest first, so the
    /// row has no padding (pe-logic's manifest refuses any).
    pub struct Round { since: u64, jenga: ObjectId, scaffold: ObjectId, pyramid: ObjectId, ball: ObjectId, phase: u32, pick: u32, rounds: u32, winner: u32 }
}

pe_sdk::component! {
    /// The start button's cap. `root`: the game root. `armed`: 1 once the script has seen the cap with no hand on it,
    /// so a hand already pressing when the script goes live doesn't start a round (edge-triggered). `spare`: unused,
    /// it keeps the row a whole number of 8 bytes (no padding).
    pub struct Button { root: ObjectId, armed: u32, spare: u32 }
}

pe_sdk::component! {
    /// A picker pedestal. `kind`: the tower it picks, as [`Round::pick`]. `spare`: unused (no padding, as Button).
    pub struct Pedestal { root: ObjectId, kind: u32, spare: u32 }
}

pe_sdk::component! {
    /// A lamp the game drives. `role`: 0 a pedestal's lamp (`kind` is its tower), 1 the result lamp.
    pub struct Lamp { root: ObjectId, role: u32, kind: u32 }
}

/// The pedestal lamps' lobby glow: intensity and colour.
const LOBBY: (f32, [f32; 3]) = (0.6, [1.0, 1.0, 1.0]);

pe_sdk::system! {
    /// Lights the lamps for the lobby: each pedestal's lamp glows, the result lamp stays dark.
    fn lamps(stage: PrePhysics, read: [l: Lamp], write: [light: Light]) |_ctx, me| {
        let (intensity, rgb) = if me.l.role == 0 { LOBBY } else { (0.0, [1.0, 1.0, 1.0]) };
        me.light.intensity = intensity;
        me.light.color = LinearRgb::new(rgb);
    }
}

pe_sdk::system! {
    /// The round state. Until scripts can read players, the game stays in the lobby.
    fn round(stage: PrePhysics, read: [], write: [r: Round]) |ctx, me| {
        if me.r.phase != 0 {
            me.r.phase = 0;
            me.r.since = ctx.frame();
        }
    }
}

pe_sdk::script!(components: [Round, Button, Pedestal, Lamp, Light], systems: [lamps, round]);
