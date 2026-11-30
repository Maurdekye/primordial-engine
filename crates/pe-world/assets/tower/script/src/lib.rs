//! The tower-and-cannon game (the user's second test world): world logic over the fixtures that pe-world's
//! `preset::tower` builds and the install attaches this script to.
//!
//! One system, `round`, bound to the game root, runs the game. The root stands at the world's origin, unturned and
//! unscaled, so a `near` query from it returns every hand and player in the arena as an offset from the root, and the
//! fixtures' places are constants here (kept equal to the preset's by pe-world's tower tests).
//!
//! - **Lobby** (phase 0): a gripping hand at a pedestal picks that tower; a gripping hand at the start button, after
//!   the button was seen free (edge-triggered), starts a round. The presser becomes the cannon player. Up to four
//!   other players standing in the lobby are seated on the tower, in rotation by player id from the round number. With
//!   none, the round is a practice round.
//! - **Round** (phase 1): the picked tower is copied onto the base, the seated players are placed on its top and the
//!   cannon player on the deck. The cannon fires a ball where its player looks, on a grip, at most once a second. A
//!   seated player below the base's top by [`VOID`] is out. One who stands on the base's top for [`HOLD_S`] wins for
//!   every tower player; when all are out the cannon wins. A practice round ends after [`PRACTICE_S`].
//! - **Result** (phase 2): the result lamp shows the winner for [`RESULT_S`], then everyone in the round goes back to
//!   the lobby, and `sweep` removes the round's tower and balls.
//!
//! Results are shown by light (v1). Everything the game does is world logic: no app code runs the game.
#![no_std]
#![forbid(unsafe_code)]

use pe_sdk::engine::{Hand, Light, Player, Pose};
use pe_sdk::prelude::*;

pe_sdk::component! {
    /// The round's state, on the game root. `since`: the frame the phase began. `last_shot`: the cannon's last shot.
    /// `on_base`: the frame each seat first stood on the base's top this stretch, 0 if not on it. The template ids are
    /// written once by the install, in pick order, then the cannonball. `cannon` and `s0`..`s3`: this round's cannon
    /// player and seated players (player bodies). `phase`: 0 lobby, 1 playing, 2 showing the result. `pick`: the
    /// chosen tower, 0 jenga, 1 scaffolding, 2 crate pyramid. `rounds`: rounds begun. `winner`: the last round's, 0
    /// none (a practice round or an abandoned one), 1 the tower's players, 2 the cannon's. `seated`: how many seats
    /// this round fills. `out`: a bit per seat that has fallen or left. `armed`: 1 once the button was seen free.
    /// `trigger`: 1 while the cannon player's grip is held, so a held grip fires once. Fields run widest first, so the
    /// row has no padding (pe-logic's manifest refuses any).
    pub struct Round {
        since: u64, last_shot: u64, on_base: [u64; 4],
        jenga: ObjectId, scaffold: ObjectId, pyramid: ObjectId, ball: ObjectId,
        cannon: ObjectId, s0: ObjectId, s1: ObjectId, s2: ObjectId, s3: ObjectId,
        phase: u32, pick: u32, rounds: u32, winner: u32, seated: u32, out: u32, armed: u32, trigger: u32
    }
}

pe_sdk::component! {
    /// Marks the start button's cap, a fixture. `root`: the game root. `armed` and `spare` are unused since the round
    /// reads the button's place directly; they keep the row a whole number of 8 bytes (no padding).
    pub struct Button { root: ObjectId, armed: u32, spare: u32 }
}

pe_sdk::component! {
    /// Marks a picker pedestal, a fixture. `kind`: the tower it picks, as [`Round::pick`]. `spare`: unused.
    pub struct Pedestal { root: ObjectId, kind: u32, spare: u32 }
}

pe_sdk::component! {
    /// A lamp the game drives. `role`: 0 a pedestal's lamp (`kind` is its tower), 1 the result lamp.
    pub struct Lamp { root: ObjectId, role: u32, kind: u32 }
}

/// How long a tower player must stand on the base's top for the tower to win, s (the user's 5 s).
pub const HOLD_S: u64 = 5;
/// A practice round's length, s (one player, nobody seated; the user's ruling 3b, 2026-11-28).
pub const PRACTICE_S: u64 = 60;
/// How long the result shows before everyone goes back to the lobby, s.
pub const RESULT_S: u64 = 5;
/// The least time between two shots, s (the user's "about 1 shot per second").
pub const RELOAD_S: u64 = 1;
/// The cannonball's speed, m/s.
pub const BALL_SPEED: f32 = 25.0;
/// How far below the base's top a seated player is out (fallen into the void), m.
pub const VOID: f32 = 3.0;

/// Where things are, relative to the game root (pe-world `preset::tower`; its tests check these against the preset).
/// The base's top centre.
pub const BASE_TOP: [f32; 3] = [0.0, 0.0, -14.0];
/// The base's half extents on x and z, m.
pub const BASE_HALF_XZ: f32 = 1.05;
/// The cannon player's place on the deck, and the cannon's muzzle (in front of the cannon block, at shoulder height).
pub const DECK_STAND: [f32; 3] = [0.0, 1.0, -26.3];
pub const MUZZLE: [f32; 3] = [0.0, 1.9, -24.3];
/// The start button's cap and the pedestals' tops (where a hand touches them).
pub const START_CAP: [f32; 3] = [-1.0, 1.05, -1.0];
pub const PEDESTALS: [[f32; 3]; 3] = [[2.5, 0.9, -1.0], [4.0, 0.9, -1.0], [5.5, 0.9, -1.0]];
/// How near a hand must be to press the button or a pedestal, m.
pub const TOUCH: f32 = 0.35;
/// The lobby floor: x, then z, from and to; feet must be within 1 m of its top (y 0).
pub const LOBBY_X: [f32; 2] = [-2.5, 10.5];
pub const LOBBY_Z: [f32; 2] = [-2.0, 6.0];
/// Where players go back to in the lobby: the spawn row, 1.5 m apart.
pub const LOBBY_SPOTS: [[f32; 3]; 5] = [[0.0, 0.0, 1.5], [1.5, 0.0, 1.5], [3.0, 0.0, 1.5], [4.5, 0.0, 1.5], [6.0, 0.0, 1.5]];
/// Each tower's height above the base's top and its seats' spacing (`preset::tower::seats`).
pub const TOWER_TOP: [f32; 3] = [1.8, 4.0, 1.5];
pub const SEAT_GRID: [f32; 3] = [0.3, 0.35, 0.3];
/// The radius the round searches for hands and players: the whole arena, the void below the base included.
pub const ARENA: f32 = 64.0;

const NONE: ObjectId = ObjectId([0; 16]);
const GRIP: f32 = 0.5;

fn off(v: [f32; 3]) -> Offset<Own> {
    Offset::new(v[0], v[1], v[2])
}

/// True when `a` is within `r` of `b` (the SDK's `within`, no square root).
fn within(a: [f32; 3], b: [f32; 3], r: f32) -> bool {
    Offset::<World>::new(a[0] - b[0], a[1] - b[1], a[2] - b[2]).within(r)
}

/// `sin` and `cos` of `x` in `[-pi/2, pi/2]`, by their series to the 11th power (error under 1e-6 there): plain `f32`
/// arithmetic in a fixed order, the same on every machine.
fn sin_cos(x: f32) -> (f32, f32) {
    let x2 = x * x;
    let s = x * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0 * (1.0 - x2 / 72.0 * (1.0 - x2 / 110.0)))));
    let c = 1.0 - x2 / 2.0 * (1.0 - x2 / 12.0 * (1.0 - x2 / 30.0 * (1.0 - x2 / 56.0 * (1.0 - x2 / 90.0))));
    (s, c)
}

/// `a * b`, quaternions `[x, y, z, w]`.
fn qmul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

/// `v` turned by the unit quaternion `q`.
fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let p = qmul(qmul(q, [v[0], v[1], v[2], 0.0]), [-q[0], -q[1], -q[2], q[3]]);
    [p[0], p[1], p[2]]
}

/// Where a player looks, a unit vector in the world: the head's rig-frame rotation turned by the heading (2^32 is a
/// turn, positive turning left, 0 facing -Z; pe-replica `players::heading_rotation`).
pub fn look(p: &Player) -> [f32; 3] {
    let half = (p.heading as i32) as f32 * (core::f32::consts::PI / 4_294_967_296.0);
    let (s, c) = sin_cos(half);
    let d = rotate(qmul([0.0, s, 0.0, c], p.head_rot), [0.0, 0.0, -1.0]);
    let l = Offset::<World>::from_array(d).length(); // the SDK's correctly rounded root
    if l > 1e-6 { [d[0] / l, d[1] / l, d[2] / l] } else { [0.0, 0.0, -1.0] }
}

fn seat(r: &Round, i: usize) -> ObjectId {
    [r.s0, r.s1, r.s2, r.s3][i]
}

fn set_seat(r: &mut Round, i: usize, id: ObjectId) {
    match i {
        0 => r.s0 = id,
        1 => r.s1 = id,
        2 => r.s2 = id,
        _ => r.s3 = id,
    }
}

/// Up to 32 nearby objects: hands or players.
struct Found {
    near: [Near; 32],
    n: usize,
}

impl Found {
    fn of<C: Component>(ctx: &Ctx<'_, '_>) -> Found {
        let mut near = [Near::default(); 32];
        let n = ctx.near::<C>(ARENA, &mut near).len();
        Found { near, n }
    }

    fn all(&self) -> &[Near] {
        &self.near[..self.n]
    }
}

/// A gripping hand within [`TOUCH`] of `at`: its owner.
fn pressed(ctx: &Ctx<'_, '_>, hands: &Found, at: [f32; 3]) -> Option<pe_sdk::component::MemberKey> {
    hands.all().iter().find_map(|n| {
        let h = ctx.get::<Hand>(n.id)?;
        (h.grip >= GRIP && within(n.offset.to_array(), at, TOUCH)).then_some(h.owner)
    })
}

/// Starts a round: the presser `owner`'s body runs the cannon, and the lobby's other players are seated.
fn start(ctx: &mut Ctx<'_, '_>, r: &mut Round, root: &Pose, owner: pe_sdk::component::MemberKey) -> Result<(), Full> {
    let players = Found::of::<Player>(ctx);
    let mut cannon = NONE;
    let mut lobby = [NONE; 32];
    let mut n = 0;
    for p in players.all() {
        let Some(row) = ctx.get::<Player>(p.id) else { continue };
        if row.owner == owner && cannon == NONE {
            cannon = p.id;
            continue;
        }
        let o = p.offset.to_array();
        let inside = o[0] >= LOBBY_X[0] && o[0] <= LOBBY_X[1] && o[2] >= LOBBY_Z[0] && o[2] <= LOBBY_Z[1];
        if inside && o[1].abs() <= 1.0 {
            lobby[n] = p.id;
            n += 1;
        }
    }
    if cannon == NONE {
        return Ok(());
    }
    // Seating: the lobby's players by id, starting at the round number (the ruling's rotation; no per-player state).
    lobby[..n].sort_unstable();
    let seated = n.min(4);
    for i in 0..4 {
        set_seat(r, i, if i < seated { lobby[(r.rounds as usize + i) % n.max(1)] } else { NONE });
    }
    let pick = (r.pick as usize).min(2);
    let template = [r.jenga, r.scaffold, r.pyramid][pick];
    if let Ok(at) = root.at(off(BASE_TOP)) {
        ctx.copy(template, at, [0.0, 0.0, 0.0, 1.0], [0.0; 3], [0.0; 3])?;
    }
    let (top, d) = (TOWER_TOP[pick] + 0.05, SEAT_GRID[pick]);
    let grid = [[-d, -d], [d, -d], [-d, d], [d, d]];
    for (i, g) in grid.iter().enumerate().take(seated) {
        let spot = [BASE_TOP[0] + g[0], BASE_TOP[1] + top, BASE_TOP[2] + g[1]];
        if let Ok(at) = root.at(off(spot)) {
            ctx.place_player(seat(r, i), at)?;
        }
    }
    if let Ok(at) = root.at(off(DECK_STAND)) {
        ctx.place_player(cannon, at)?;
    }
    r.cannon = cannon;
    r.seated = seated as u32;
    r.out = 0;
    r.on_base = [0; 4];
    r.trigger = 1; // the presser's grip is still held: the cannon fires on its next grip
    r.last_shot = 0;
    r.winner = 0;
    r.rounds = r.rounds.wrapping_add(1);
    r.phase = 1;
    r.since = ctx.frame();
    Ok(())
}

/// The cannon: on a new grip by the cannon player, at most once per [`RELOAD_S`], a ball where they look.
fn cannon(ctx: &mut Ctx<'_, '_>, r: &mut Round, root: &Pose, hands: &Found) -> Result<(), Full> {
    let Some(player) = ctx.get::<Player>(r.cannon) else { return Ok(()) };
    let gripping = hands.all().iter().any(|n| ctx.get::<Hand>(n.id).is_some_and(|h| h.owner == player.owner && h.grip >= GRIP));
    let fresh = gripping && r.trigger == 0;
    r.trigger = u32::from(gripping);
    let rate = u64::from(ctx.rate_hz());
    if !fresh || (r.last_shot != 0 && ctx.frame() < r.last_shot + RELOAD_S * rate) {
        return Ok(());
    }
    let d = look(&player);
    let at = [MUZZLE[0] + 0.3 * d[0], MUZZLE[1] + 0.3 * d[1], MUZZLE[2] + 0.3 * d[2]];
    if let Ok(at) = root.at(off(at)) {
        ctx.copy(r.ball, at, [0.0, 0.0, 0.0, 1.0], d.map(|c| c * BALL_SPEED), [0.0; 3])?;
        r.last_shot = ctx.frame();
    }
    Ok(())
}

/// The seats: who is out, and whether one has held the base's top long enough. Returns the winner, if decided.
fn judge(ctx: &Ctx<'_, '_>, r: &mut Round, root: &Pose) -> Option<u32> {
    let rate = u64::from(ctx.rate_hz());
    for i in 0..r.seated.min(4) as usize {
        if r.out & (1 << i) != 0 {
            continue;
        }
        let Some(p) = ctx.get::<Pose>(seat(r, i)) else {
            r.out |= 1 << i; // the player left
            continue;
        };
        let o = (p.pos() - root.pos()).to_array();
        let rel = [o[0] - BASE_TOP[0], o[1] - BASE_TOP[1], o[2] - BASE_TOP[2]];
        if rel[1] < -VOID {
            r.out |= 1 << i;
            r.on_base[i] = 0;
            continue;
        }
        let edge = BASE_HALF_XZ + 0.3;
        let on_base = rel[0].abs() <= edge && rel[2].abs() <= edge && rel[1] >= -0.3 && rel[1] < 0.15;
        if !on_base {
            r.on_base[i] = 0;
        } else if r.on_base[i] == 0 {
            r.on_base[i] = ctx.frame();
        } else if ctx.frame() >= r.on_base[i] + HOLD_S * rate {
            return Some(1);
        }
    }
    if r.seated > 0 && r.out.count_ones() >= r.seated {
        return Some(2);
    }
    None
}

/// Everyone in the round back to the lobby's spawn row.
fn home(ctx: &mut Ctx<'_, '_>, r: &Round, root: &Pose) -> Result<(), Full> {
    let ids = [r.cannon, r.s0, r.s1, r.s2, r.s3];
    for (k, id) in ids.iter().enumerate() {
        if *id == NONE || ctx.get::<Player>(*id).is_none() {
            continue;
        }
        if let Ok(at) = root.at(off(LOBBY_SPOTS[k])) {
            ctx.place_player(*id, at)?;
        }
    }
    Ok(())
}

pe_sdk::system! {
    /// Removes the round's copies (its tower and balls) once the game is back in the lobby, and, at any time, any copy
    /// out of the arena's reach ([`ARENA`] from the game root), which finds no Round and so counts as in the lobby: a
    /// ball or piece that fell far into the void. Every object carrying the script's tag is bound (`_p` only binds it,
    /// by its pose); the fixtures, which carry a role row, are left alone. It doesn't depend on running before or after
    /// `round`: a return to the lobby is swept the same frame or the next.
    fn sweep(stage: PrePhysics, read: [_p: Pose], write: [], reads: [Round, Button, Pedestal, Lamp], creates: true) |ctx, me| {
        let id = ctx.me();
        let fixture = ctx.get::<Round>(id).is_some()
            || ctx.get::<Button>(id).is_some()
            || ctx.get::<Pedestal>(id).is_some()
            || ctx.get::<Lamp>(id).is_some();
        if fixture {
            return Ok(());
        }
        let mut near = [Near::default(); 1];
        let found = ctx.near::<Round>(ARENA, &mut near);
        let lobby = found.first().and_then(|n| ctx.get::<Round>(n.id)).is_none_or(|r| r.phase == 0);
        if lobby {
            ctx.destroy(id)?;
        }
        let _ = me;
    }
}

pe_sdk::system! {
    /// The game: the lobby's picker and button, the round's seating, cannon and judging, and the return.
    fn round(stage: PrePhysics, read: [root: Pose], write: [r: Round], reads: [Player, Hand, Pose], creates: true, physics: true) |ctx, me| {
        let rate = u64::from(ctx.rate_hz());
        let hands = Found::of::<Hand>(ctx);
        match me.r.phase {
            0 => {
                for (k, at) in PEDESTALS.iter().enumerate() {
                    if pressed(ctx, &hands, *at).is_some() {
                        me.r.pick = k as u32;
                    }
                }
                match pressed(ctx, &hands, START_CAP) {
                    None => me.r.armed = 1,
                    Some(owner) if me.r.armed == 1 => {
                        me.r.armed = 0;
                        start(ctx, me.r, me.root, owner)?;
                    }
                    Some(_) => {}
                }
            }
            1 => {
                if ctx.get::<Player>(me.r.cannon).is_none() {
                    // The cannon player left: the round ends with no winner.
                    me.r.winner = 0;
                    me.r.phase = 2;
                    me.r.since = ctx.frame();
                    return Ok(());
                }
                cannon(ctx, me.r, me.root, &hands)?;
                let practice_over = me.r.seated == 0 && ctx.frame() >= me.r.since + PRACTICE_S * rate;
                let winner = if practice_over { Some(0) } else { judge(ctx, me.r, me.root) };
                if let Some(w) = winner {
                    me.r.winner = w;
                    me.r.phase = 2;
                    me.r.since = ctx.frame();
                }
            }
            _ => {
                if ctx.frame() >= me.r.since + RESULT_S * rate {
                    home(ctx, me.r, me.root)?;
                    me.r.phase = 0;
                    me.r.armed = 0;
                    me.r.since = ctx.frame();
                }
            }
        }
    }
}

/// The pedestal lamps: the picked tower's bright, the others dim.
const PICKED: f32 = 1.5;
const UNPICKED: f32 = 0.3;

pe_sdk::system! {
    /// The lamps show the game: each pedestal's lamp glows, the picked one brightest, and the result lamp is green
    /// when the tower's players won, red when the cannon did, and dark otherwise.
    fn lamps(stage: PrePhysics, read: [l: Lamp], write: [light: Light], reads: [Round]) |ctx, me| {
        let Some(r) = ctx.get::<Round>(me.l.root) else { return Ok(()) };
        let (intensity, rgb) = match me.l.role {
            0 => (if me.l.kind == r.pick { PICKED } else { UNPICKED }, [1.0, 1.0, 1.0]),
            _ => match (r.phase, r.winner) {
                (2, 1) => (6.0, [0.1, 1.0, 0.2]),
                (2, 2) => (6.0, [1.0, 0.1, 0.1]),
                _ => (0.0, [1.0, 1.0, 1.0]),
            },
        };
        me.light.intensity = intensity;
        me.light.color = LinearRgb::new(rgb);
    }
}

pe_sdk::script!(
    components: [Round, Button, Pedestal, Lamp, Light, Player, Hand, Pose],
    systems: [sweep, round, lamps]
);
