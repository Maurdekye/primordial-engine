//! Player bodies (world-model.md 8.2; friend-test locomotion, piece L2): the `Move` input that drives a member's body,
//! and `BodyHand`, a hand pack in its body's frame. Only a world whose preset gives members a body has `Player` rows
//! ([`crate::components::register_player`]); every table here is empty in any other world, so its root is the one it
//! always had.
//!
//! - **`Move`** carries the raw locomotion samples (the trinket seam: never a derived velocity),
//!   packed and held like a hand pack. Only the body's owner may send it. The first sample is written at the stamp
//!   frame; [`World::end_frame`] writes the later ones, and when the pack has run out the stick goes to zero.
//! - **`jump`** is 1 only on the frame the press count rose, so a held or re-sent sample never jumps twice.
//! - **`prev_head` and `prev_heading`** are what the step used last frame: `end_frame` rolls them forward, so the
//!   mover takes the room-scale step as a difference, from rows alone.
//! - **`BodyHand`** poses are offsets and rotations in the body's frame (the body never turns, so its frame is the
//!   world's axes at its feet). The sender computes them from the heading and head pose it put in that frame's Move;
//!   receivers only read the result, so no trig runs here.

use std::sync::Arc;

use pe_core::{Frame, MemberKey, ObjectId, Offset};
use pe_seams::{Note, Outcome, Reason, SignedEntry};

use crate::apply::Footprint;
use crate::components::{Hand, Player, PlayerName, ids};
use crate::world::World;

/// The most samples one `Move` may carry, as for a hand pack (8.1).
pub const MAX_SAMPLES: usize = crate::input::MAX_POSES;

/// How far a body's hand may be placed from the body's feet, per axis, in metres [I]: tracking is bounded, so a
/// larger offset is a bad input, not a long arm.
pub const MAX_HAND_OFFSET: f64 = 4.0;

/// How far the head may be from the rig's origin, per axis, in metres [I]: a room-scale space, not a world.
pub const MAX_HEAD_OFFSET: f32 = 50.0;

/// The most [`Player::moved`] can be, in metres: the reach slack a body's last step adds is clamped to it, so a
/// respawn or a bad mover step can't open a hand's reach. About the mover's top speed plus a fall's over one step
/// (@chunks-reviewer; [I], @vdw-physics's numbers win).
pub const MAX_MOVED: f64 = 0.5;

/// Which kind of body a world's players have (6.6, config item 9): one for the whole world, set when it's founded, so
/// every machine in it runs the same one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum PlayerKind {
    /// Walked over the world by the mover, as an infinitely heavy body: nothing pushes it.
    #[default]
    Walked = 0,
    /// A dynamic body that stands, walks and holds by forces, so what it pushes pushes back.
    Physical = 1,
}

impl PlayerKind {
    /// The kind a config byte names, if this build knows it.
    pub fn from_u8(v: u8) -> Option<PlayerKind> {
        match v {
            0 => Some(PlayerKind::Walked),
            1 => Some(PlayerKind::Physical),
            _ => None,
        }
    }

    /// The strength a hand of such a player is made with, N (8.1).
    pub fn strength(self) -> f32 {
        match self {
            PlayerKind::Walked => crate::components::DEFAULT_STRENGTH,
            PlayerKind::Physical => crate::components::PHYSICAL_STRENGTH,
        }
    }
}

/// One locomotion sample (pe-seams' `MoveInput`, quantised): what the step reads for one frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MoveSample {
    /// The stick after its dead zone, x right and y forward, in steps of 1/127 (-127 ..= 127).
    pub stick: [i8; 2],
    /// The yaw the stick is relative to, in the rig frame (2^32 is one turn).
    pub stick_yaw: u32,
    /// The cumulative heading the player asked for (2^32 is one turn, positive turning left, 0 facing -Z).
    pub heading: u32,
    /// Jump presses so far, wrapping.
    pub jumps: u32,
    /// The head's pose in the rig frame.
    pub head_pos: [f32; 3],
    pub head_rot: [f32; 4],
    pub tracked: bool,
}

impl MoveSample {
    /// The stick as a sample carries it (@xr-eng): its length clamped to 1, then each axis rounded to
    /// steps of 1/127, symmetric, never -128. A non-finite axis is 0.
    pub fn quantise_stick(stick: [f32; 2]) -> [i8; 2] {
        let s = stick.map(|v| if v.is_finite() { f64::from(v) } else { 0.0 });
        let len = (s[0] * s[0] + s[1] * s[1]).sqrt();
        let k = if len > 1.0 { 1.0 / len } else { 1.0 };
        s.map(|v| (v * k * 127.0).round().clamp(-127.0, 127.0) as i8)
    }
}

/// One pose of a `BodyHand` pack: the hand's target in its body's frame, its grip, whether it is engaged, and its
/// finger bends if they changed (recorded fingers): `None` holds the set before it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BodyHandPose {
    pub offset: Offset,
    pub rot: [f32; 4],
    pub grip: f32,
    pub engaged: bool,
    pub fingers: Option<crate::fingers::FingerSet>,
}

/// A pending pack: what `end_frame` still writes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Pending<T> {
    pub(crate) stamp: Frame,
    pub(crate) items: Vec<T>,
    pub(crate) hold: u8,
}

/// The fewest bytes one encoded sample takes.
pub(crate) const MIN_SAMPLE_BYTES: usize = 2 + 4 + 4 + 4 + 12 + 16 + 1;
/// The fewest bytes one encoded body-hand pose takes.
pub(crate) const MIN_BODY_POSE_BYTES: usize = 24 + 16 + 4 + 1;

fn unit(rot: &[f32; 4]) -> bool {
    let n2: f64 = rot.iter().map(|&v| f64::from(v) * f64::from(v)).sum();
    rot.iter().all(|v| v.is_finite()) && (n2.sqrt() - 1.0).abs() <= 1e-3
}

pub(crate) fn sample_valid(s: &MoveSample) -> bool {
    s.stick.iter().all(|&v| v != i8::MIN)
        && s.head_pos.iter().all(|v| v.is_finite() && v.abs() <= MAX_HEAD_OFFSET)
        && unit(&s.head_rot)
}

pub(crate) fn body_pose_valid(p: &BodyHandPose) -> bool {
    p.offset.0.iter().all(|v| v.is_finite() && v.abs() <= MAX_HAND_OFFSET)
        && unit(&p.rot)
        && (0.0..=1.0).contains(&p.grip)
        && p.fingers.is_none_or(|f| crate::fingers::set_valid(&f))
}

/// `row` with `s` written as the sample the step reads now. The first sample a body ever gets (no Move yet: `span` 0,
/// which every Move makes at least 1 and an `Away` keeps) also sets what the step "used last frame", so the start is
/// not a room-scale step, and adopts the press count without a jump.
fn with_sample(row: Player, s: &MoveSample) -> Player {
    let first = row.span == 0;
    let rose = !first && s.jumps != row.jumps;
    let mut r = Player {
        stick: s.stick,
        stick_yaw: s.stick_yaw,
        heading: s.heading,
        jumps: s.jumps,
        head_pos: s.head_pos,
        head_rot: s.head_rot,
        tracked: u8::from(s.tracked),
        jump: row.jump | u8::from(rose),
        ..row
    };
    if first {
        r.prev_head = s.head_pos;
        r.prev_heading = s.heading;
    }
    r
}

/// Why a `Grab` by an away body's hand is refused (B3): `Invalid` naming `Player`'s `away` field, so a client can say
/// the body is away.
pub(crate) fn away_refusal() -> Reason {
    use pe_sim::Component;
    let field = Player::fields().iter().position(|f| f.name == "away").expect("Player has an away field") as u32;
    Reason::Invalid { field: Some(pe_seams::FieldPath { component: Player::ID.0, field }) }
}

/// One player, as the step reads it (S2's `players()`): the body, its owner and its row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayerRow {
    pub body: ObjectId,
    pub owner: MemberKey,
    pub player: Player,
}

impl World {
    /// The most collision shapes an edit may leave in this world (7.1): its first `Limits` row's, in id order, capped
    /// at [`SHAPES_CEILING`](crate::components::SHAPES_CEILING); without one, the build's
    /// [`MAX_SHAPES`](crate::edit::MAX_SHAPES).
    pub fn shape_limit(&self) -> usize {
        use crate::components::{Limits, SHAPES_CEILING, ids};
        if self.store.registry().get(ids::LIMITS).is_none() {
            return crate::edit::MAX_SHAPES;
        }
        self.store
            // In a part: a settings row is in every one.
            .iter::<Limits>()
            .min_by_key(|(id, _)| *id)
            .map_or(crate::edit::MAX_SHAPES, |(_, l)| l.max_shapes.min(SHAPES_CEILING) as usize)
    }

    /// Every player body with its row, in id order: what the mover reads each frame.
    pub fn players(&self) -> Vec<PlayerRow> {
        if self.store.registry().get(crate::components::ids::PLAYER).is_none() {
            return Vec::new();
        }
        let mut v: Vec<PlayerRow> =
            // In a part: those here are moved here.
            self.store.iter::<Player>().map(|(body, p)| PlayerRow { body, owner: p.owner, player: *p }).collect();
        v.sort_unstable_by_key(|p| p.body);
        v
    }

    /// `member`'s player body, if the preset gave it one (8.2).
    pub fn body_of(&self, member: MemberKey) -> Option<ObjectId> {
        self.store.registry().get(crate::components::ids::PLAYER)?;
        // In a part: none may only mean that it is elsewhere: whoever acts on that asks `arrive`.
        self.store.iter::<Player>().filter(|(_, p)| p.owner == member).map(|(b, _)| b).min()
    }

    /// Whose body or hand `x` is, or hangs on, if it is anybody's.
    pub fn on_whose_body(&self, x: ObjectId) -> Option<MemberKey> {
        let s = &self.store;
        s.registry().get(crate::components::ids::PLAYER)?;
        s.unrecorded(|| {
            let of = |y: ObjectId| s.get::<Player>(y).map(|p| p.owner).or_else(|| s.get::<Hand>(y).map(|h| h.owner));
            std::iter::successors(Some(x), |y| s.parent(*y)).find_map(of)
        })
    }

    /// The author's own body's row: `Unknown` or `Deleted` without the object, `NotYourHand` without a `Player` row
    /// owned by `author` [I: a body is the member's own as a hand is; pe-seams has no reason of its own for it yet].
    pub(crate) fn own_body(&self, author: MemberKey, body: ObjectId) -> Result<Player, Reason> {
        if !self.store.exists(body) {
            return Err(self.absent(body));
        }
        match self.store.get::<Player>(body) {
            Some(p) if p.owner == author => Ok(*p),
            _ => Err(Reason::NotYourHand),
        }
    }

    /// A `Move` input (8.2): the owner's samples for `now` onwards.
    pub(crate) fn move_input(
        &mut self,
        now: Frame,
        author: MemberKey,
        body: ObjectId,
        samples: Vec<MoveSample>,
        hold: u8,
        fp: &mut Footprint,
    ) -> Result<(), Reason> {
        if samples.is_empty() || !samples.iter().all(sample_valid) {
            return Err(Reason::Invalid { field: None });
        }
        let old = self.own_body(author, body)?;
        let span = samples.len() as u32 + u32::from(hold);
        // The owner's input brings an away body back (B3).
        let row = Player { stamp: now.0, span, away: 0, ..with_sample(old, &samples[0]) };
        self.store.insert(body, row).map_err(|_| Reason::Invalid { field: None })?;
        let t = Arc::make_mut(&mut self.inputs);
        if samples.len() > 1 {
            t.moves.insert(body, Pending { stamp: now, items: samples, hold });
        } else {
            t.moves.remove(&body);
        }
        fp.players.push(body);
        Ok(())
    }

    /// A `BodyHand` input (8.2): the owner's hand poses in its body's frame, for `now` onwards.
    pub(crate) fn body_hand_input(
        &mut self,
        now: Frame,
        author: MemberKey,
        hand: ObjectId,
        poses: Vec<BodyHandPose>,
        hold: u8,
        fp: &mut Footprint,
    ) -> Result<(), Reason> {
        if poses.is_empty() || !poses.iter().all(body_pose_valid) {
            return Err(Reason::Invalid { field: None });
        }
        let old = self.own_hand(author, hand)?;
        // Only a hand whose parent is a player body takes body-frame poses; any other hand takes `Hand` inputs.
        if !self.store.parent(hand).is_some_and(|b| self.store.has::<Player>(b))
            || !self.store.has::<pe_sim::Transform>(hand)
        {
            return Err(Reason::Invalid { field: None });
        }
        let first = poses[0];
        let row = Hand {
            stamp: now.0,
            span: poses.len() as u32 + u32::from(hold),
            prev_stamp: old.stamp,
            prev_span: old.span,
            has_prev: u8::from(old.span > 0),
            grip: first.grip,
            engaged: u8::from(first.engaged),
            ..old
        };
        if !self.place_in_body(hand, &first) {
            return Err(Reason::OutOfRange);
        }
        self.store.insert(hand, row).map_err(|_| Reason::Invalid { field: None })?;
        self.hold_fingers(hand, first.fingers);
        if poses[poses.len() - 1].engaged {
            self.renew_claims_of(author, hand, now);
        }
        let t = Arc::make_mut(&mut self.inputs);
        t.packs.remove(&hand);
        if poses.len() > 1 {
            t.body_packs.insert(hand, Pending { stamp: now, items: poses, hold });
        } else {
            t.body_packs.remove(&hand);
        }
        fp.hands.push(hand);
        if let Some(body) = self.store.parent(hand) {
            self.back(body, fp);
        }
        Ok(())
    }

    /// Whether `body` is a player body whose owner is away (B3).
    pub(crate) fn is_away(&self, body: ObjectId) -> bool {
        self.store.registry().get(crate::components::ids::PLAYER).is_some()
            && self.store.get::<Player>(body).is_some_and(|p| p.away != 0)
    }

    /// The owner's pose input brings an away body back (B3): `body`'s `away` cleared, if it is a player body.
    pub(crate) fn back(&mut self, body: ObjectId, fp: &mut Footprint) {
        if self.is_away(body)
            && let Some(&p) = self.store.get::<Player>(body)
        {
            let _ = self.store.insert(body, Player { away: 0, ..p });
            fp.players.push(body);
        }
    }

    /// The name of the player whose body is `body` ([`PlayerName`]), if it has given one.
    pub fn player_name(&self, body: ObjectId) -> Option<&str> {
        self.store.registry().get(ids::PLAYER_NAME)?;
        self.store.get::<PlayerName>(body).map(PlayerName::as_str).filter(|n| !n.is_empty())
    }

    /// Every player here with its body's name (empty for a body without one), by its key, in body order.
    pub fn player_names(&self) -> Vec<(MemberKey, &str)> {
        // In a part: names of the players that are here, for a display.
        self.store.iter::<Player>().map(|(b, p)| (p.owner, self.player_name(b).unwrap_or(""))).collect()
    }

    /// A `SetName` input: the author's own body carries `name` from now on, or none if it is empty. `Invalid` for one
    /// [`PlayerName::of`] refuses; `NotYourHand` for a body that isn't the author's.
    pub(crate) fn name_input(
        &mut self,
        author: MemberKey,
        body: ObjectId,
        name: &[u8],
        notes: &mut Vec<Note>,
        fp: &mut Footprint,
    ) -> Result<(), Reason> {
        self.own_body(author, body)?;
        let row = std::str::from_utf8(name).ok().and_then(PlayerName::of).ok_or(Reason::Invalid { field: None })?;
        if self.player_name(body).unwrap_or("") == row.as_str() {
            notes.push(Note::NoEffect { op: 0 });
            return Ok(());
        }
        if self.store.registry().get(ids::PLAYER_NAME).is_none() {
            crate::components::register_player_name(&mut self.store);
        }
        // An empty name stays as an empty row: a removal would be a second way to say "none".
        self.store.insert(body, row).map_err(|_| Reason::Invalid { field: None })?;
        fp.rows.push((body, ids::PLAYER_NAME));
        Ok(())
    }

    /// An `Away` input (the domain browser's B3): the owner is connected but present in another domain, so its body
    /// shows idle where it stands, with no stream of its own to read (the user's ruling of 2026-12-16, a visible
    /// idle body). The row stands still (no stick, jump or tracking) and looks ahead along its heading; the head stays
    /// over the same spot, since moving it would be a room-scale step. The pending `Move` pack goes. Each of its
    /// hands goes to its rest place on the body ([`HAND_OFFSETS`](crate::preset)), open, disengaged, with no fingers
    /// and no pack, as a fresh one-frame input with no previous one, so nothing coasts it on; and every claim the
    /// author holds with them ends, as a `Release` would (no throw). The body itself stays under physics. Its hands
    /// grab nothing until the owner's next `Move`, `Hand` or `BodyHand` brings it back. `NotYourHand` for a body
    /// that isn't the author's.
    pub(crate) fn away_input(
        &mut self,
        now: Frame,
        author: MemberKey,
        body: ObjectId,
        fp: &mut Footprint,
    ) -> Result<(), Reason> {
        let old = self.own_body(author, body)?;
        // The row takes the entry's stamp (its span stays, 0 if the body never moved), so a late Move from before it
        // never previews over the idle body (`preview_move`; @neon-reviewer's M2).
        let row =
            Player { stamp: now.0, stick: [0, 0], jump: 0, tracked: 0, head_rot: [0.0, 0.0, 0.0, 1.0], away: 1, ..old };
        self.store.insert(body, row).map_err(|_| Reason::Invalid { field: None })?;
        let hands: Vec<(ObjectId, Hand)> = self
            .store
            .children(body)
            .filter_map(|h| self.store.get::<Hand>(h).filter(|r| r.owner == author).map(|r| (h, *r)))
            .collect();
        for &(hand, old) in &hands {
            let side = (old.side as usize).min(1);
            let rest = BodyHandPose {
                offset: Offset(crate::preset::HAND_OFFSETS[side]),
                rot: [0.0, 0.0, 0.0, 1.0],
                grip: 0.0,
                engaged: false,
                fingers: Some(crate::fingers::FINGERS_END),
            };
            // Its rest place on its own body is always within reach of the body; a frame that can't hold it (the
            // body at the edge of the position range) leaves the hand where it is, still idle.
            let _ = self.place_in_body(hand, &rest);
            let row =
                Hand { stamp: now.0, span: 1, prev_stamp: 0, prev_span: 0, has_prev: 0, grip: 0.0, engaged: 0, ..old };
            let _ = self.store.insert(hand, row);
            self.hold_fingers(hand, rest.fingers);
            fp.hands.push(hand);
        }
        let t = Arc::make_mut(&mut self.inputs);
        t.moves.remove(&body);
        for &(hand, _) in &hands {
            t.packs.remove(&hand);
            t.body_packs.remove(&hand);
        }
        let held = |c: &crate::world::Claim| c.member == author && hands.iter().any(|&(h, _)| h == c.hand);
        // In a part: each row by itself, and those of what is here are.
        if self.claims.values().any(held) {
            Arc::make_mut(&mut self.claims).retain(|_, c| !held(c));
        }
        fp.players.push(body);
        Ok(())
    }

    /// A late `Move`'s preview (as [`World::preview_pose`] is a hand's; @ticket:primordial-engine/coalescer-a-late-move-holds-the-other-player-s-b):
    /// the body's row as a step that applied it at its stamp would have left it at the start of `next`, with the live
    /// line's `prev_head` and `prev_heading` kept, so the next frame's room-scale step and turn are taken from what the
    /// live line last applied, once (@fable-reviewer). A body's first `Move` takes them from its first sample, as its
    /// step does, so its start is no room-scale step (@world-model's M1). The ordinary mover then carries the body.
    /// `None` for a body whose row already has this stamp or a newer one, or a `Move` the step would refuse.
    ///
    /// What it can't reproduce: it writes the row, not the body's place. The mover carries the body on from its live
    /// position, so the frames it walked between the stamp and `next` on the older input stay walked until a rollback
    /// re-steps them (which is why pe-app's coalescer lets a walk's start or stop go at once). `moved` and
    /// `prev_feet` stay the live line's, as they describe the live body, which the preview doesn't move; the next
    /// frame's end takes them from its transform. Grounds are untouched: applying a `Move` writes none (they come from
    /// the step's contacts, `write_grounds`).
    pub fn preview_move(&mut self, stamp: Frame, next: Frame, entry: &SignedEntry) -> Option<ObjectId> {
        if stamp >= next || entry.entry.class != pe_seams::Class::Input {
            return None;
        }
        let Some(crate::Input::Move { body, .. }) = crate::Input::decode(&entry.entry.payload) else { return None };
        let before = *self.store.get::<Player>(body)?;
        // A row at this stamp or newer is newer than the late Move: its own Move's, or an `Away`'s (which keeps a span
        // of 0 when the body never moved, and whose stamp stays after a hand input brings the body back), so a Move
        // from before the owner went away never previews over the body (@neon-reviewer's M2 and Low 1).
        if (before.span > 0 || before.away != 0 || before.stamp > 0) && before.stamp >= stamp.0 {
            return None;
        }
        let seq = self.input_seq;
        let (outcome, _) = self.apply_input(stamp, entry);
        self.input_seq = seq;
        if !matches!(outcome, Outcome::Applied { .. }) {
            return None;
        }
        // `move_input` keeps the live row's prev_* (`..old`), except for a body's first Move, whose first sample sets
        // them.
        let mut row = *self.store.get::<Player>(body)?;
        // `end_frame_players` of each frame from the stamp to `next - 1` clears the one-shot jump, writes the pack's
        // item for f + 1 while it lasts (a pack that has run out leaves the row at its last item), and leaves the stick
        // at rest once the span has passed. `prev_*` stay the live line's.
        let k = next.0 - stamp.0;
        let items = self.inputs.moves.get(&body).map(|p| p.items.clone()).unwrap_or_default();
        let last = k.min(items.len().saturating_sub(1) as u64) as usize;
        for item in items.iter().take(last + 1).skip(1) {
            row = Player {
                prev_head: row.prev_head,
                prev_heading: row.prev_heading,
                ..with_sample(Player { jump: 0, ..row }, item)
            };
        }
        if k > last as u64 {
            row.jump = 0;
        }
        if k >= u64::from(row.span) {
            row.stick = [0, 0];
            if self.inputs.moves.contains_key(&body) {
                Arc::make_mut(&mut self.inputs).moves.remove(&body);
            }
        }
        let _ = self.store.insert(body, row);
        Some(body)
    }

    /// A body pack's pose written as `end_frame_players` writes it: the transform, then the row's grip and engaged.
    /// False, writing nothing, if the pose is out of a child's range.
    pub(crate) fn place_body_pose(&mut self, hand: ObjectId, pose: &BodyHandPose) -> bool {
        if !self.place_in_body(hand, pose) {
            return false;
        }
        if let Some(&row) = self.store.get::<Hand>(hand) {
            let _ = self.store.insert(hand, Hand { grip: pose.grip, engaged: u8::from(pose.engaged), ..row });
        }
        true
    }

    /// Writes `hand`'s local transform from a body-frame pose, keeping its scale. False, writing nothing, if the pose
    /// is out of a child's range.
    fn place_in_body(&mut self, hand: ObjectId, p: &BodyHandPose) -> bool {
        let Some(old) = self.store.get::<pe_sim::Transform>(hand).copied() else {
            return false;
        };
        let n: f64 = p.rot.iter().map(|&v| f64::from(v) * f64::from(v)).sum::<f64>().sqrt();
        let rot = p.rot.map(|v| (f64::from(v) / n) as f32);
        let local = pe_sim::Transform { chunk: [0; 3], pos: p.offset.0, rot, ..old };
        local.validate(true).is_ok() && self.store.insert(hand, local).is_ok()
    }

    /// The end of `f` for player bodies (8.2), before the next frame's inputs: what the step used becomes `prev_*`,
    /// the one-shot jump clears, each pending pack writes frame `f + 1`'s item, and a Move pack that has run out
    /// leaves the stick at zero. Only rows that change are written.
    pub(crate) fn end_frame_players(&mut self, f: Frame) {
        let g = f.next();
        // A ground that no longer counts at `g` leaves the table (8.1's `Supports`).
        // In a part: each row by itself, and those of what is here are.
        if self.inputs.grounds.values().any(|&(_, until)| until < g) {
            Arc::make_mut(&mut self.inputs).grounds.retain(|_, &mut (_, until)| until >= g);
        }
        if !self.inputs.body_packs.is_empty() {
            let mut writes = Vec::new();
            let mut done = Vec::new();
            for (&hand, p) in self.inputs.body_packs.iter() {
                let k = g.0.saturating_sub(p.stamp.0);
                let len = p.items.len() as u64;
                if k >= len + u64::from(p.hold) || !self.store.has::<Hand>(hand) {
                    done.push(hand);
                } else if k < len {
                    writes.push((hand, p.items[k as usize]));
                }
            }
            for (hand, pose) in writes {
                if !self.place_in_body(hand, &pose) {
                    done.push(hand);
                    continue;
                }
                if let Some(&row) = self.store.get::<Hand>(hand) {
                    let row = Hand { grip: pose.grip, engaged: u8::from(pose.engaged), ..row };
                    let _ = self.store.insert(hand, row);
                }
                self.hold_fingers(hand, pose.fingers);
            }
            if !done.is_empty() {
                let t = Arc::make_mut(&mut self.inputs);
                for h in done {
                    t.body_packs.remove(&h);
                }
            }
        }
        if self.store.registry().get(crate::components::ids::PLAYER).is_none() {
            return;
        }
        // In a part: those here are moved here.
        let rows: Vec<(ObjectId, Player)> = self.store.iter::<Player>().map(|(b, p)| (b, *p)).collect();
        let mut done = Vec::new();
        for (body, old) in rows {
            let mut row = Player { prev_head: old.head_pos, prev_heading: old.heading, jump: 0, ..old };
            if let Some(t) = self.store.world_transform(body) {
                let feet = (t.pos - pe_core::Pos::ORIGIN).0;
                let d: f64 = feet.iter().zip(old.prev_feet).map(|(a, b)| (a - b) * (a - b)).sum::<f64>().sqrt();
                row.moved = d.min(MAX_MOVED) as f32;
                row.prev_feet = feet;
            }
            if old.span > 0 {
                let k = g.0.saturating_sub(old.stamp);
                match self.inputs.moves.get(&body) {
                    Some(p) if (k as usize) < p.items.len() => row = with_sample(row, &p.items[k as usize]),
                    _ => {}
                }
                if k >= u64::from(old.span) {
                    row.stick = [0, 0];
                    if self.inputs.moves.contains_key(&body) {
                        done.push(body);
                    }
                }
            }
            if row != old {
                let _ = self.store.insert(body, row);
            }
        }
        if !done.is_empty() {
            let t = Arc::make_mut(&mut self.inputs);
            for b in done {
                t.moves.remove(&b);
            }
        }
    }
}

// ---- the pending packs in the hand-packs table (world-model.md 6.6) ----------------------------------------------

/// The key suffix of a `BodyHand` pack in the hand-packs table: the hand's id then this byte, so a world without
/// player bodies has exactly the table it always had.
pub(crate) const KEY_BODY_HAND: u8 = 1;
/// The key suffix of a `Move` pack: the body's id then this byte.
pub(crate) const KEY_MOVE: u8 = 2;
/// The key suffix of a player body's ground (8.1's `Supports`): the body's id then this byte; its value is the ground's
/// id (`u128`, little-endian) then the last frame it counts (`u64`).
pub(crate) const KEY_GROUND: u8 = 3;
/// The key suffix of a hand's finger set (recorded fingers): the hand's id then this byte; its value is the 15-byte
/// set.
pub(crate) const KEY_FINGERS: u8 = 4;

/// How long a player body's ground still counts after its move last stood on it, ms (@coordinator-opus's ruling of
/// 2026-11-28, after @fable-reviewer): long enough that a jump or a wobble doesn't open a gap in which a grip could
/// claim what the player stands on.
pub const GROUND_MS: u32 = 250;

pub(crate) fn encode_ground(ground: ObjectId, until: Frame) -> Vec<u8> {
    let mut v = ground.to_u128().to_le_bytes().to_vec();
    v.extend_from_slice(&until.0.to_le_bytes());
    v
}

pub(crate) fn decode_ground(v: &[u8]) -> Option<(ObjectId, Frame)> {
    let (g, rest) = v.split_first_chunk::<16>()?;
    let (u, rest) = rest.split_first_chunk::<8>()?;
    rest.is_empty().then(|| (ObjectId::from_u128(u128::from_le_bytes(*g)), Frame(u64::from_le_bytes(*u))))
}

fn head(stamp: Frame, hold: u8, n: usize) -> Vec<u8> {
    let mut v = stamp.0.to_le_bytes().to_vec();
    v.push(hold);
    v.extend_from_slice(&(n as u32).to_le_bytes());
    v
}

pub(crate) fn encode_move_pack(p: &Pending<MoveSample>) -> Vec<u8> {
    let mut v = head(p.stamp, p.hold, p.items.len());
    for s in &p.items {
        v.extend_from_slice(&[s.stick[0] as u8, s.stick[1] as u8]);
        for x in [s.stick_yaw, s.heading, s.jumps] {
            v.extend_from_slice(&x.to_le_bytes());
        }
        for x in s.head_pos.iter().chain(&s.head_rot) {
            v.extend_from_slice(&x.to_le_bytes());
        }
        v.push(u8::from(s.tracked));
    }
    v
}

pub(crate) fn encode_body_pack(p: &Pending<BodyHandPose>) -> Vec<u8> {
    let mut v = head(p.stamp, p.hold, p.items.len());
    for q in &p.items {
        for x in q.offset.0 {
            v.extend_from_slice(&x.to_le_bytes());
        }
        for x in q.rot.iter().chain([&q.grip]) {
            v.extend_from_slice(&x.to_le_bytes());
        }
        v.push(u8::from(q.engaged));
    }
    let sets: Vec<_> = p.items.iter().map(|q| q.fingers).collect();
    crate::fingers::write_section(&mut v, &sets);
    v
}

/// A strict little-endian reader for the two encodings above.
struct Rd<'a>(&'a [u8]);

impl Rd<'_> {
    fn arr<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (a, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*a)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.arr::<1>()?[0])
    }
    fn flag(&mut self) -> Option<bool> {
        match self.u8()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.arr()?))
    }
    fn f32(&mut self) -> Option<f32> {
        Some(f32::from_le_bytes(self.arr()?))
    }
    fn f64(&mut self) -> Option<f64> {
        Some(f64::from_le_bytes(self.arr()?))
    }
    fn head(&mut self, max: usize) -> Option<(Frame, u8, usize)> {
        let stamp = Frame(u64::from_le_bytes(self.arr()?));
        let hold = self.u8()?;
        let n = self.u32()? as usize;
        (1..=max).contains(&n).then_some((stamp, hold, n))
    }
}

pub(crate) fn decode_move_pack(b: &[u8]) -> Option<Pending<MoveSample>> {
    let mut r = Rd(b);
    let (stamp, hold, n) = r.head(MAX_SAMPLES)?;
    let mut items = Vec::with_capacity(n);
    for _ in 0..n {
        let stick = [r.u8()? as i8, r.u8()? as i8];
        let (stick_yaw, heading, jumps) = (r.u32()?, r.u32()?, r.u32()?);
        let head_pos = [r.f32()?, r.f32()?, r.f32()?];
        let head_rot = [r.f32()?, r.f32()?, r.f32()?, r.f32()?];
        let tracked = r.flag()?;
        items.push(MoveSample { stick, stick_yaw, heading, jumps, head_pos, head_rot, tracked });
    }
    r.0.is_empty().then_some(Pending { stamp, items, hold })
}

pub(crate) fn decode_body_pack(b: &[u8]) -> Option<Pending<BodyHandPose>> {
    let mut r = Rd(b);
    let (stamp, hold, n) = r.head(crate::input::MAX_POSES)?;
    let mut items = Vec::with_capacity(n);
    for _ in 0..n {
        let offset = Offset([r.f64()?, r.f64()?, r.f64()?]);
        let rot = [r.f32()?, r.f32()?, r.f32()?, r.f32()?];
        let grip = r.f32()?;
        let engaged = r.flag()?;
        items.push(BodyHandPose { offset, rot, grip, engaged, fingers: None });
    }
    // Its finger section, if any of its poses carries a set.
    if !r.0.is_empty() {
        let (sets, used) = crate::fingers::read_section(r.0, n)?;
        for (q, f) in items.iter_mut().zip(sets) {
            q.fingers = f;
        }
        r.0 = &r.0[used..];
    }
    r.0.is_empty().then_some(Pending { stamp, items, hold })
}
