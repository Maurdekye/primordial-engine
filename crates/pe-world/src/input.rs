//! Inputs (world-model.md 8.1): a hand's pose packs, grabs and releases with their claims and cooldowns, and
//! pushes under a per-member budget. [`World::apply_input`] applies one input entry; [`World::end_frame`] expires
//! claims and cooldowns and writes each pending pack's next pose.
//!
//! The payload follows `edit`'s codec conventions: little-endian, one-byte tags, flags 0 or 1, `u32`-counted lists,
//! ids as `u128`, a `Pos` in its canonical encoding (4.5); decoding is total and strict, so `encode(decode(b)) == b`
//! for every accepted `b`.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use pe_core::{Frame, LineId, MemberKey, ObjectId, Pos};
use pe_seams::{Class, Note, Outcome, Reason, SignedEntry};

use crate::apply::{Footprint, Push, Thrown};
use crate::arrive::Arrive;
use crate::components::{Collider, Hand, RigidBody, shape_kind};
use crate::edit::{R, W};
use crate::fingers::{FINGERS_END, FingerSet, read_section, set_valid, write_section};
use crate::player::{BodyHandPose, MIN_BODY_POSE_BYTES, MIN_SAMPLE_BYTES, MoveSample, Pending};
use crate::world::{Claim, World};

/// The most poses one hand input may carry (8.1).
pub const MAX_POSES: usize = 16;

/// One pose of a hand pack: the hand's target, its grip, whether it is engaged, and its finger bends if they changed
/// (recorded fingers, [`crate::fingers`]): `None` holds the set before it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandPose {
    pub pos: Pos,
    pub rot: [f32; 4],
    pub grip: f32,
    pub engaged: bool,
    pub fingers: Option<FingerSet>,
}

/// An input entry's payload (8.1).
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    /// Frames `stamp ..= stamp + poses.len() - 1 + hold` of one hand (D73 (a)): pose `j` is the target at frame
    /// `stamp + j`; the last pose is then held `hold` more frames.
    Hand { hand: ObjectId, poses: Vec<HandPose>, hold: u8 },
    /// An impulse in newton seconds, in the world frame, at `at` (a world `Pos`) or the centre of mass.
    Push { object: ObjectId, impulse: [f32; 3], at: Option<Pos> },
    /// Claims `object` for the author's `hand` (7.2), or renews the author's claim on it. `None` for an agent with
    /// no hand, which then renews by repeating the `Grab`.
    Grab { object: ObjectId, hand: Option<ObjectId> },
    /// Ends the author's claim on `object`; without one it changes nothing and notes `NoEffect`.
    Release { object: ObjectId },
    /// A release that throws (8.1): ends the author's claim on `object` as `Release` does, and gives it the velocity
    /// the author's hand gave it as it let go, in the world frame: `linear` at its centre of mass, m/s, and `angular`,
    /// rad/s. Without the claim it changes nothing and notes `NoEffect`; a non-finite value refuses it (`Invalid`).
    Throw { object: ObjectId, linear: [f32; 3], angular: [f32; 3] },
    /// Sets the author's own `hand`'s mode ([`hand_mode`](crate::components::hand_mode)); the mode it already has
    /// changes nothing and notes `NoEffect`.
    HandMode { hand: ObjectId, mode: u8 },
    /// Frames `stamp ..= stamp + samples.len() - 1 + hold` of the author's own player `body` (8.2): sample `j` is what
    /// the step reads at frame `stamp + j`; the last is then held `hold` more frames, and after that the stick is zero.
    Move { body: ObjectId, samples: Vec<MoveSample>, hold: u8 },
    /// As `Hand`, for a hand whose parent is the author's player body: each pose is in the body's frame (8.2).
    BodyHand { hand: ObjectId, poses: Vec<BodyHandPose>, hold: u8 },
    /// The author's value of a decoupled field of `component` on `object` (logic.md 7.4): what a shared script's plain
    /// read of that field gathers. The value is the field's bytes, at most 64.
    Publish { object: ObjectId, component: pe_sim::ComponentId, field: u16, value: Vec<u8> },
    /// The author is away from this domain (the domain browser's B3): connected, but present in another. Its own
    /// player `body` is shown idle, where it stands: standing still, looking ahead, its hands open at their rest
    /// places and letting go of what they hold. The author's next `Move`, `Hand` or `BodyHand` brings it back.
    Away { body: ObjectId },
    /// An admin puts `key` on the domain's invited list (the Private item, [`crate::components::Invited`]), applied to
    /// the list as it stands at this frame, as invited by name: a key already on it by name changes nothing and notes
    /// `NoEffect`, one the turning Private put there is marked, and a full list refuses a new one (`Full`). Only an admin's applies (`NoPermission` otherwise); a world without an Access row refuses
    /// it (`Invalid`).
    Invite { key: MemberKey },
    /// An admin takes `key` off the invited list, as it stands at this frame: a key not on it changes nothing and notes
    /// `NoEffect`. It removes nobody from the domain: it stops that key's next join after it leaves.
    Uninvite { key: MemberKey },
    /// The author's own player `body` goes by `name` from now on ([`crate::components::PlayerName`]): UTF-8, at most 128
    /// bytes, empty for no name. The name it already has changes nothing and notes `NoEffect`; one the row can't hold
    /// is refused (`Invalid`), and so is any body but the author's (`NotYourHand`).
    SetName { body: ObjectId, name: Vec<u8> },
    /// Everything player `maker` made here goes ([`crate::cleared`], 7.8b), but what has something of somebody else's in it
    /// and what somebody holds. Only an admin's applies (`NoPermission` otherwise); nobody made what world logic did
    /// (`Invalid`).
    Clear { maker: MemberKey },
    /// Where the author is, so what they have in range (3.5b): the cell they are in, for every level they take part in. By a
    /// jump, if `jumps`: they didn't go there. In a world that is there whole for everybody it is refused (`Invalid`), and so
    /// is a place nobody gets to in that time without a jump, and a second jump within a second. `angle`: how small something may look to them, if they chose that
    /// themselves, thousandths of a degree, 0 for no limit; `None` goes by the domain's ([`crate::components::SimRange::angle`]), whatever that is by then.
    Present { centres: pe_seams::presence::Centres, jumps: bool, angle: Option<u16> },
    /// What the author knows of the end of somebody who is gone (3.5b): the last word on them follows from everybody's.
    Gone(crate::presence::Gone),
    /// Cells that begin without their real state, since nobody in the session has it, or one that the author has after all.
    Started(crate::presence::Started),
    /// The cells elsewhere that the author has too, since a script where they are asks something there: always all of them, in order
    /// (3.5b). No time runs there because of the author, and they may not act there. Refused (`Invalid`) before their first
    /// `Present`, within a quarter of a second after the last ones, and in a world that is there whole for everybody.
    Linked { cells: Vec<pe_core::coords::CellKey> },
    /// The author's machine is too slow, and lets go of its own part of the world to go on with that of the others (3.5b): its
    /// part ends with its statement number `until`. Everybody else says what they know of that end ([`Self::Gone`]). It stays a
    /// member, and acts on.
    ///
    /// `gives_up`: the others wait for them alone, who have settled nothing since they came. Then they had it until this very word, if everybody has all that they did up to it ([`pe_seams::statement::Ends::of_all`]), and
    /// nobody steps back to before they came. Not for whoever is too slow: they are behind and haven't stepped the time up to it themselves (@chunks-reviewer).
    Parts { until: u64, gives_up: bool },
    /// The author goes on from this frame. Refused (`Invalid`) until that end is known.
    GoesOn,
    /// What an object refers to and nobody in the session has, or what is here after all (3.5c).
    Looked(crate::sought::Looked),
    /// The author's body comes in, or their away body is here again ([`crate::arrive`], 8.2a).
    Arrive(Arrive),
    /// An admin's yes to joining two histories, or which of them stays ([`crate::agreed`], 3.5d).
    Agrees(crate::agreed::Agrees),
    /// These things go, wherever they are, but for those that the author's edit before it in the same frame brought back as they
    /// were ([`crate::called`], 7.8c). Only an admin's.
    Calls(crate::called::Calls),
    /// Whether anything settles for the author ([`crate::stands`], 3.5f): once all who are there say that nothing does, they begin anew from one frame. Refused (`Invalid`) before the
    /// author's first `Present`, between the last word that was missing and that frame, and with somebody named who doesn't hang.
    Stands(crate::stands::Stands),
}

const TAG_HAND: u8 = 0;
const TAG_PUSH: u8 = 1;
const TAG_GRAB: u8 = 2;
const TAG_RELEASE: u8 = 3;
const TAG_HAND_MODE: u8 = 4;
const TAG_THROW: u8 = 5;
const TAG_MOVE: u8 = 6;
const TAG_BODY_HAND: u8 = 7;
const TAG_PUBLISH: u8 = 8;
/// `Hand` and `BodyHand` with a finger section (recorded fingers): written when some pose carries a set.
const TAG_HAND_FINGERS: u8 = 9;
const TAG_BODY_HAND_FINGERS: u8 = 10;
const TAG_AWAY: u8 = 11;
const TAG_INVITE: u8 = 12;
const TAG_UNINVITE: u8 = 13;
const TAG_SET_NAME: u8 = 14;
const TAG_PRESENT: u8 = 15;
const TAG_GONE: u8 = 16;
const TAG_STARTED: u8 = 17;
const TAG_LINKED: u8 = 19;
const TAG_CLEAR: u8 = 20;
const TAG_PARTS: u8 = 22;
const TAG_GOES_ON: u8 = 23;
const TAG_LOOKED: u8 = 18;
const TAG_ARRIVE: u8 = 24;
const TAG_AGREES: u8 = 25;
pub(crate) const TAG_CALLS: u8 = 26;
const TAG_STANDS: u8 = 27;
/// `Parts` of somebody who gives up.
const TAG_GIVES_UP: u8 = 28;

/// The fewest bytes one encoded pose takes: a `Pos` (three one-byte varints and three `f64`), a rotation, a grip and
/// a flag.
const MIN_POSE_BYTES: usize = 3 * (1 + 8) + 16 + 4 + 1;

impl W {
    fn f32(&mut self, v: f32) {
        self.raw(&v.to_le_bytes());
    }
    fn f64(&mut self, v: f64) {
        self.raw(&v.to_le_bytes());
    }
    fn pos(&mut self, p: &Pos) {
        p.encode(&mut self.0);
    }
}

impl R<'_> {
    fn f32(&mut self) -> Option<f32> {
        Some(f32::from_le_bytes(self.arr()?))
    }
    fn f64(&mut self) -> Option<f64> {
        Some(f64::from_le_bytes(self.arr()?))
    }
    fn f32s<const N: usize>(&mut self) -> Option<[f32; N]> {
        let mut v = [0.0; N];
        for x in v.iter_mut() {
            *x = self.f32()?;
        }
        Some(v)
    }
    fn pos(&mut self) -> Option<Pos> {
        let (p, n) = Pos::decode(self.b).ok()?;
        self.take(n)?;
        Some(p)
    }
    /// A finger section for `n` poses ([`read_section`]).
    fn fingers(&mut self, n: usize) -> Option<Vec<Option<FingerSet>>> {
        let (sets, used) = read_section(self.b, n)?;
        self.take(used)?;
        Some(sets)
    }
    fn input(&mut self) -> Option<Input> {
        Some(match self.u8()? {
            tag @ (TAG_HAND | TAG_HAND_FINGERS) => {
                let hand = self.id()?;
                let n = self.count(MIN_POSE_BYTES, MAX_POSES)?;
                if n == 0 {
                    return None;
                }
                let mut poses = Vec::with_capacity(n);
                for _ in 0..n {
                    let pos = self.pos()?;
                    let rot = [self.f32()?, self.f32()?, self.f32()?, self.f32()?];
                    let grip = self.f32()?;
                    let engaged = self.flag()?;
                    poses.push(HandPose { pos, rot, grip, engaged, fingers: None });
                }
                if tag == TAG_HAND_FINGERS {
                    for (p, f) in poses.iter_mut().zip(self.fingers(n)?) {
                        p.fingers = f;
                    }
                }
                Input::Hand { hand, poses, hold: self.u8()? }
            }
            TAG_PUSH => {
                let object = self.id()?;
                let impulse = [self.f32()?, self.f32()?, self.f32()?];
                let at = if self.flag()? { Some(self.pos()?) } else { None };
                Input::Push { object, impulse, at }
            }
            TAG_GRAB => {
                let object = self.id()?;
                let hand = if self.flag()? { Some(self.id()?) } else { None };
                Input::Grab { object, hand }
            }
            TAG_RELEASE => Input::Release { object: self.id()? },
            TAG_THROW => {
                let object = self.id()?;
                let linear = [self.f32()?, self.f32()?, self.f32()?];
                let angular = [self.f32()?, self.f32()?, self.f32()?];
                Input::Throw { object, linear, angular }
            }
            TAG_HAND_MODE => {
                let hand = self.id()?;
                let mode = self.u8()?;
                if mode > crate::components::hand_mode::MAX {
                    return None;
                }
                Input::HandMode { hand, mode }
            }
            TAG_MOVE => {
                let body = self.id()?;
                let n = self.count(MIN_SAMPLE_BYTES, crate::player::MAX_SAMPLES)?;
                if n == 0 {
                    return None;
                }
                let mut samples = Vec::with_capacity(n);
                for _ in 0..n {
                    let stick = [self.u8()? as i8, self.u8()? as i8];
                    let (stick_yaw, heading, jumps) = (self.u32()?, self.u32()?, self.u32()?);
                    let head_pos = self.f32s::<3>()?;
                    let head_rot = self.f32s::<4>()?;
                    let tracked = self.flag()?;
                    samples.push(MoveSample { stick, stick_yaw, heading, jumps, head_pos, head_rot, tracked });
                }
                Input::Move { body, samples, hold: self.u8()? }
            }
            tag @ (TAG_BODY_HAND | TAG_BODY_HAND_FINGERS) => {
                let hand = self.id()?;
                let n = self.count(MIN_BODY_POSE_BYTES, MAX_POSES)?;
                if n == 0 {
                    return None;
                }
                let mut poses = Vec::with_capacity(n);
                for _ in 0..n {
                    let offset = pe_core::Offset([self.f64()?, self.f64()?, self.f64()?]);
                    let rot = self.f32s::<4>()?;
                    let grip = self.f32()?;
                    let engaged = self.flag()?;
                    poses.push(BodyHandPose { offset, rot, grip, engaged, fingers: None });
                }
                if tag == TAG_BODY_HAND_FINGERS {
                    for (p, f) in poses.iter_mut().zip(self.fingers(n)?) {
                        p.fingers = f;
                    }
                }
                Input::BodyHand { hand, poses, hold: self.u8()? }
            }
            TAG_PUBLISH => {
                let object = self.id()?;
                let component = self.component()?;
                let field = self.u16()?;
                let n = self.u8()? as usize;
                if n == 0 || n > crate::per_player::MAX_VALUE {
                    return None;
                }
                Input::Publish { object, component, field, value: self.take(n)?.to_vec() }
            }
            TAG_AWAY => Input::Away { body: self.id()? },
            TAG_INVITE => Input::Invite { key: self.key()? },
            TAG_UNINVITE => Input::Uninvite { key: self.key()? },
            TAG_CLEAR => Input::Clear { maker: self.key()? },
            TAG_SET_NAME => {
                let body = self.id()?;
                let n = self.u8()? as usize;
                if n > crate::components::PlayerName::MAX_BYTES {
                    return None;
                }
                Input::SetName { body, name: self.take(n)?.to_vec() }
            }
            TAG_PRESENT => {
                let flags = self.u8()?;
                if flags > 3 {
                    return None;
                }
                let angle = match flags & 2 {
                    0 => None,
                    _ => Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?)),
                };
                if angle.is_some_and(|a| u32::from(a) > pe_seams::presence::Reach::MOST_ANGLE) {
                    return None;
                }
                Input::Present {
                    centres: pe_seams::presence::Centres::decode(&mut self.b)?,
                    jumps: flags & 1 != 0,
                    angle,
                }
            }
            TAG_GONE => Input::Gone(crate::presence::Gone::decode(&mut self.b)?),
            TAG_STARTED => Input::Started(crate::presence::Started::decode(&mut self.b)?),
            TAG_LINKED => Input::Linked { cells: crate::presence::read_links(&mut self.b)? },
            tag @ (TAG_PARTS | TAG_GIVES_UP) => {
                Input::Parts { until: u64::from_le_bytes(self.arr()?), gives_up: tag == TAG_GIVES_UP }
            }
            TAG_GOES_ON => Input::GoesOn,
            TAG_AGREES => Input::Agrees(crate::agreed::Agrees::decode(&mut self.b)?),
            TAG_CALLS => Input::Calls(crate::called::decode(&mut self.b)?),
            TAG_STANDS => Input::Stands(crate::stands::Stands::decode(&mut self.b)?),
            TAG_LOOKED => {
                let since = if self.flag()? { Some(Frame(u64::from_le_bytes(self.arr()?))) } else { None };
                let reader = self.id()?;
                let cell = pe_seams::presence::read_cell(&mut self.b)?;
                let ids = (0..self.u8()?).map(|_| self.id()).collect::<Option<_>>()?;
                Input::Looked(
                    Some(crate::sought::Looked { reader, cell, since, ids }).filter(crate::sought::Looked::valid)?,
                )
            }
            TAG_ARRIVE => {
                let body = if self.flag()? { Some(self.id()?) } else { None };
                let place = if self.flag()? { Some(self.pos()?) } else { None };
                let heading = u32::from_le_bytes(self.arr()?);
                Input::Arrive(match body {
                    Some(body) => Arrive::Wakes { body, place, heading },
                    None => Arrive::Anew { place, heading },
                })
            }
            _ => return None,
        })
    }
}

impl Input {
    /// The objects the input names: its hand, body or target, and a grab's hand. Applying it affects these directly,
    /// and through a hand what it holds, which the replica adds from the claims (the bodies a hand then moves by
    /// contact are not named). For the replica's declared touches (re-solve step 4,
    /// L4's seeds): a hint, never a bound, as the replica checks every touch it steps.
    pub fn named_objects(&self) -> Vec<ObjectId> {
        match self {
            Input::Hand { hand, .. } | Input::HandMode { hand, .. } | Input::BodyHand { hand, .. } => vec![*hand],
            Input::Push { object, .. }
            | Input::Release { object }
            | Input::Throw { object, .. }
            | Input::Publish { object, .. } => vec![*object],
            Input::Grab { object, hand } => [Some(*object), *hand].into_iter().flatten().collect(),
            Input::Move { body, .. } | Input::Away { body } | Input::SetName { body, .. } => vec![*body],
            Input::Invite { .. } | Input::Uninvite { .. } | Input::Clear { .. } => Vec::new(),
            Input::Present { .. } | Input::Gone(_) | Input::Started(_) | Input::Stands(_) => Vec::new(),
            Input::Linked { .. } | Input::Parts { .. } | Input::GoesOn => Vec::new(),
            // It changes nothing at its own frame, and by then the reader may be gone.
            Input::Looked(_) => Vec::new(),
            Input::Arrive(Arrive::Wakes { body, .. }) => vec![*body],
            Input::Arrive(Arrive::Anew { .. }) | Input::Agrees(_) | Input::Calls(_) => Vec::new(),
        }
    }

    /// The canonical encoding.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W(Vec::new());
        match self {
            Input::Hand { hand, poses, hold } => {
                let sets: Vec<Option<FingerSet>> = poses.iter().map(|p| p.fingers).collect();
                w.u8(if sets.iter().any(Option::is_some) { TAG_HAND_FINGERS } else { TAG_HAND });
                w.id(*hand);
                w.len(poses.len());
                for p in poses {
                    w.pos(&p.pos);
                    for r in p.rot {
                        w.f32(r);
                    }
                    w.f32(p.grip);
                    w.u8(u8::from(p.engaged));
                }
                write_section(&mut w.0, &sets);
                w.u8(*hold);
            }
            Input::Push { object, impulse, at } => {
                w.u8(TAG_PUSH);
                w.id(*object);
                for v in impulse {
                    w.f32(*v);
                }
                match at {
                    None => w.u8(0),
                    Some(p) => {
                        w.u8(1);
                        w.pos(p);
                    }
                }
            }
            Input::Grab { object, hand } => {
                w.u8(TAG_GRAB);
                w.id(*object);
                match hand {
                    None => w.u8(0),
                    Some(h) => {
                        w.u8(1);
                        w.id(*h);
                    }
                }
            }
            Input::Release { object } => {
                w.u8(TAG_RELEASE);
                w.id(*object);
            }
            Input::Throw { object, linear, angular } => {
                w.u8(TAG_THROW);
                w.id(*object);
                for v in linear.iter().chain(angular) {
                    w.f32(*v);
                }
            }
            Input::HandMode { hand, mode } => {
                w.u8(TAG_HAND_MODE);
                w.id(*hand);
                w.u8(*mode);
            }
            Input::Move { body, samples, hold } => {
                w.u8(TAG_MOVE);
                w.id(*body);
                w.len(samples.len());
                for s in samples {
                    w.u8(s.stick[0] as u8);
                    w.u8(s.stick[1] as u8);
                    w.u32(s.stick_yaw);
                    w.u32(s.heading);
                    w.u32(s.jumps);
                    for v in s.head_pos.iter().chain(&s.head_rot) {
                        w.f32(*v);
                    }
                    w.u8(u8::from(s.tracked));
                }
                w.u8(*hold);
            }
            Input::BodyHand { hand, poses, hold } => {
                let sets: Vec<Option<FingerSet>> = poses.iter().map(|p| p.fingers).collect();
                w.u8(if sets.iter().any(Option::is_some) { TAG_BODY_HAND_FINGERS } else { TAG_BODY_HAND });
                w.id(*hand);
                w.len(poses.len());
                for p in poses {
                    for v in p.offset.0 {
                        w.f64(v);
                    }
                    for r in p.rot {
                        w.f32(r);
                    }
                    w.f32(p.grip);
                    w.u8(u8::from(p.engaged));
                }
                write_section(&mut w.0, &sets);
                w.u8(*hold);
            }
            Input::Publish { object, component, field, value } => {
                w.u8(TAG_PUBLISH);
                w.id(*object);
                w.u128(component.0);
                w.u16(*field);
                // At most 64 bytes, so one length byte (a longer value encodes, and decodes as malformed).
                w.u8(value.len().min(255) as u8);
                w.raw(value);
            }
            Input::Away { body } => {
                w.u8(TAG_AWAY);
                w.id(*body);
            }
            Input::Invite { key } | Input::Uninvite { key } => {
                w.u8(if matches!(self, Input::Invite { .. }) { TAG_INVITE } else { TAG_UNINVITE });
                w.raw(&key.0);
            }
            Input::Clear { maker } => {
                w.u8(TAG_CLEAR);
                w.raw(&maker.0);
            }
            Input::SetName { body, name } => {
                w.u8(TAG_SET_NAME);
                w.id(*body);
                // At most 128 bytes, so one length byte (a longer name encodes, and decodes as malformed).
                w.u8(name.len().min(255) as u8);
                w.raw(name);
            }
            Input::Present { centres, jumps, angle } => {
                w.u8(TAG_PRESENT);
                w.u8(u8::from(*jumps) | u8::from(angle.is_some()) << 1);
                angle.iter().for_each(|a| w.raw(&a.to_le_bytes()));
                centres.encode(&mut w.0);
            }
            Input::Gone(g) => {
                w.u8(TAG_GONE);
                g.encode(&mut w.0);
            }
            Input::Started(s) => {
                w.u8(TAG_STARTED);
                s.encode(&mut w.0);
            }
            Input::Linked { cells } => {
                w.u8(TAG_LINKED);
                crate::presence::write_links(&mut w.0, cells);
            }
            Input::Parts { until, gives_up } => {
                w.u8(if *gives_up { TAG_GIVES_UP } else { TAG_PARTS });
                w.raw(&until.to_le_bytes());
            }
            Input::GoesOn => w.u8(TAG_GOES_ON),
            Input::Agrees(a) => {
                w.u8(TAG_AGREES);
                a.encode(&mut w.0);
            }
            Input::Calls(c) => {
                w.u8(TAG_CALLS);
                crate::called::encode(c, &mut w.0);
            }
            Input::Stands(s) => {
                w.u8(TAG_STANDS);
                s.encode(&mut w.0);
            }
            Input::Looked(l) => {
                w.u8(TAG_LOOKED);
                w.u8(u8::from(l.since.is_some()));
                l.since.iter().for_each(|f| w.raw(&f.0.to_le_bytes()));
                w.id(l.reader);
                pe_seams::presence::write_cell(&mut w.0, &l.cell);
                w.u8(l.ids.len().min(255) as u8);
                l.ids.iter().for_each(|id| w.id(*id));
            }
            Input::Arrive(a) => {
                w.u8(TAG_ARRIVE);
                let (body, Arrive::Anew { place, heading } | Arrive::Wakes { place, heading, .. }) = (
                    match a {
                        Arrive::Wakes { body, .. } => Some(*body),
                        Arrive::Anew { .. } => None,
                    },
                    a,
                );
                w.u8(u8::from(body.is_some()));
                body.iter().for_each(|b| w.id(*b));
                w.u8(u8::from(place.is_some()));
                place.iter().for_each(|p| w.pos(p));
                w.raw(&heading.to_le_bytes());
            }
        }
        w.0
    }

    /// Decodes canonical bytes; `None` for anything else (`Malformed`). Values are not checked here: a non-finite
    /// float decodes, and is refused as `Invalid` when applied.
    pub fn decode(bytes: &[u8]) -> Option<Input> {
        let mut r = R { b: bytes, row_bytes: 0 };
        let input = r.input()?;
        r.b.is_empty().then_some(input)
    }
}

/// Where an entry goes in its frame (8.1, "Order within a frame"): 0 for a hand input (`Hand`, `BodyHand`), a
/// `Move` (8.2) or an entry of who is present (`Present`, `Linked`, `Parts`, `GoesOn`; 3.5b: whoever comes into a cell may act there at
/// once), 1 for everything else. A
/// frame applies its entries stably sorted by this, so all hand inputs stamped `f` apply before `f`'s grabs,
/// releases, pushes and edits (8.1, "The apply order of a frame"). Read from the class and the payload's first byte
/// alone, never world state, so it is total and costs no decode. Exactly two phases; changing this is a world-format
/// version change.
pub fn input_phase(entry: &SignedEntry) -> u8 {
    let e = &entry.entry;
    // Who is there comes before what is done there.
    let first = matches!(
        e.payload.first(),
        Some(
            &(TAG_HAND
                | TAG_MOVE
                | TAG_BODY_HAND
                | TAG_HAND_FINGERS
                | TAG_BODY_HAND_FINGERS
                | TAG_PRESENT
                | TAG_LINKED
                | TAG_PARTS
                | TAG_GIVES_UP
                | TAG_GOES_ON)
        )
    );
    u8::from(!(e.class == Class::Input && first))
}

/// Whether applying `entry` looks at every object, whatever it changes: an admin's `Clear`; or asks the physics what lies
/// somewhere: a body that comes in. What it read is then no list of objects, so whoever steps only part of a world (replica.md, L4) has to step all of it for this one.
pub fn reads_all(entry: &SignedEntry) -> bool {
    entry.entry.class == Class::Input && matches!(entry.entry.payload.first(), Some(&(TAG_CLEAR | TAG_ARRIVE)))
}

// ---- settings -----------------------------------------------------------------------------------------------------

/// The world settings inputs use (8.1), each an integer within its bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputSettings {
    /// How long a claim lasts after its newest renewal, in milliseconds (100 ..= 5,000).
    pub claim_ms: u32,
    /// How long a holder waits after a claim expires before claiming the object again, in ms (0 ..= 2,000).
    pub cooldown_ms: u32,
    /// The most impulse one member's pushes may sum to in one second, in mN·s (0 ..= 1,000,000; 0: no pushes).
    pub push_budget: u32,
    /// A hand's reach, from its target to an object's bounding sphere, in millimetres (0 ..= 2,000) (7.2).
    pub reach_mm: u32,
    /// The reach slack (7.2), also added to an object's bounding radius for a push's `at`, in mm (0 ..= 1,000).
    pub slack_mm: u32,
}

impl Default for InputSettings {
    fn default() -> Self {
        InputSettings { claim_ms: 500, cooldown_ms: 166, push_budget: 2_000, reach_mm: 100, slack_mm: 50 }
    }
}

impl InputSettings {
    /// Whether every setting is within its bound.
    pub fn valid(&self) -> bool {
        (100..=5_000).contains(&self.claim_ms)
            && self.cooldown_ms <= 2_000
            && self.push_budget <= 1_000_000
            && self.reach_mm <= 2_000
            && self.slack_mm <= 1_000
    }
}

/// Where a grab's reach is measured from, and how far past an object's bounding spheres it extends (7.2, 8.1).
#[derive(Clone, Copy, Debug)]
enum ReachFrom {
    /// The hand's target in the world, with reach plus slack: a `Grab` as it applies.
    Hand,
    /// The target a client is about to send for the hand, with reach alone: pe-app's pick, which leaves the slack for
    /// prediction error ([`World::pick_grab`]).
    Target(Pos),
}

/// What a `Grab` that passes its checks does (8.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Grabbed {
    /// Renews the author's own unexpired claim, moving it to the grab's hand if that differs.
    Renews,
    /// Takes a new claim.
    Takes,
}

/// `ms` as frames at `hz`: `ceil(ms × hz / 1000)`, in integer arithmetic (8.1).
pub fn frames(ms: u32, hz: u32) -> u64 {
    (u64::from(ms) * u64::from(hz)).div_ceil(1000)
}

// ---- the world tables ---------------------------------------------------------------------------------------------

/// A hand's pending pack (8.1): what `end_frame` still writes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Pack {
    pub(crate) stamp: Frame,
    pub(crate) poses: Vec<HandPose>,
    pub(crate) hold: u8,
}

/// The input tables (8.1), all in the root: cooldowns, pending hand packs, and each member's pushes in the last
/// second (stamp and `|impulse|`, oldest first).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct InputTables {
    pub(crate) cooldowns: BTreeMap<(MemberKey, ObjectId), Frame>,
    pub(crate) packs: BTreeMap<ObjectId, Pack>,
    pub(crate) pushes: BTreeMap<MemberKey, VecDeque<(Frame, f64)>>,
    /// Pending `BodyHand` packs, by hand (8.2): empty in a world without player bodies.
    pub(crate) body_packs: BTreeMap<ObjectId, Pending<BodyHandPose>>,
    /// Pending `Move` packs of more than one sample, by body (8.2).
    pub(crate) moves: BTreeMap<ObjectId, Pending<MoveSample>>,
    /// Each hand's newest finger set (recorded fingers, [`crate::fingers`]): only while it has one, so a world
    /// without fingers has the tables it always had.
    pub(crate) fingers: BTreeMap<ObjectId, FingerSet>,
    /// The dynamic body each player body last stood on, and the last frame it still counts as that body's ground
    /// (8.1's `Supports`; [`crate::player::GROUND_MS`]): only while one is unexpired, so a world where nobody stands on
    /// a dynamic body has the table it always had.
    pub(crate) grounds: BTreeMap<ObjectId, (ObjectId, Frame)>,
}

/// A put-back's copy of one object's input-table entries (`crate::putback`): its cooldowns, its pending hand,
/// body-hand and move packs and its ground become `from`'s, or none. No copy of the tables if nothing differs. A member's push window
/// is the member's, not the object's, and stays.
/// `member`'s cooldown on `x` becomes `from`'s, or goes (a put-back's cooldown record).
pub(crate) fn copy_cooldown(tables: &mut Arc<InputTables>, from: &InputTables, member: MemberKey, x: ObjectId) {
    let theirs = from.cooldowns.get(&(member, x)).copied();
    if tables.cooldowns.get(&(member, x)).copied() == theirs {
        return;
    }
    let t = Arc::make_mut(tables);
    match theirs {
        Some(f) => {
            t.cooldowns.insert((member, x), f);
        }
        None => {
            t.cooldowns.remove(&(member, x));
        }
    }
}

pub(crate) fn copy_object(tables: &mut Arc<InputTables>, from: &InputTables, x: ObjectId) {
    let cooldowns = |t: &InputTables| -> Vec<((MemberKey, ObjectId), Frame)> {
        // In a part: those of an object that is here.
        t.cooldowns.iter().filter(|((_, o), _)| *o == x).map(|(k, f)| (*k, *f)).collect()
    };
    let same = cooldowns(tables) == cooldowns(from)
        && tables.packs.get(&x) == from.packs.get(&x)
        && tables.body_packs.get(&x) == from.body_packs.get(&x)
        && tables.moves.get(&x) == from.moves.get(&x)
        && tables.grounds.get(&x) == from.grounds.get(&x)
        && tables.fingers.get(&x) == from.fingers.get(&x);
    if same {
        return;
    }
    let t = Arc::make_mut(tables);
    t.cooldowns.retain(|(_, o), _| *o != x);
    t.cooldowns.extend(cooldowns(from));
    fn put<V: Clone>(m: &mut BTreeMap<ObjectId, V>, from: &BTreeMap<ObjectId, V>, x: ObjectId) {
        match from.get(&x) {
            Some(v) => {
                m.insert(x, v.clone());
            }
            None => {
                m.remove(&x);
            }
        }
    }
    put(&mut t.packs, &from.packs, x);
    put(&mut t.body_packs, &from.body_packs, x);
    put(&mut t.moves, &from.moves, x);
    put(&mut t.grounds, &from.grounds, x);
    put(&mut t.fingers, &from.fingers, x);
}

fn invalid() -> Reason {
    Reason::Invalid { field: None }
}

fn finite(v: &[f32]) -> bool {
    v.iter().all(|x| x.is_finite())
}

/// `|v|`, from the `f32` components, computed in `f64` (correctly rounded, so the same on every machine).
fn norm(v: [f32; 3]) -> f64 {
    let [x, y, z] = v.map(f64::from);
    (x * x + y * y + z * z).sqrt()
}

/// A pose's values (8.1): a finite rotation whose norm is within `1 ± 1e-3`, and a grip in [0, 1]. Its `Pos` is in
/// range by construction.
fn pose_valid(p: &HandPose) -> bool {
    let n2: f64 = p.rot.iter().map(|&v| f64::from(v) * f64::from(v)).sum();
    finite(&p.rot)
        && (n2.sqrt() - 1.0).abs() <= 1e-3
        && (0.0..=1.0).contains(&p.grip)
        && p.fingers.is_none_or(|f| set_valid(&f))
}

impl World {
    pub fn input_settings(&self) -> InputSettings {
        self.input_settings
    }

    /// Sets the input settings (trusted: genesis, governance). Refused, changing nothing, outside their bounds.
    pub fn set_input_settings(&mut self, s: InputSettings) -> Result<(), InputSettings> {
        if !s.valid() {
            return Err(s);
        }
        self.input_settings = s;
        Ok(())
    }

    /// The author's cooldown on `object`, if one is in the table: the frame it ends at.
    pub fn cooldown(&self, member: MemberKey, object: ObjectId) -> Option<Frame> {
        self.inputs.cooldowns.get(&(member, object)).copied()
    }

    /// A hand's pending pack (8.1): its stamp, poses and `hold`, while `end_frame` still has frames of it to cover.
    pub fn hand_pack(&self, hand: ObjectId) -> Option<(Frame, &[HandPose], u8)> {
        self.inputs.packs.get(&hand).map(|p| (p.stamp, p.poses.as_slice(), p.hold))
    }

    /// A claim's expiry from `now`, at the rate in effect.
    fn claim_until(&self, now: Frame) -> Frame {
        Frame(now.0.saturating_add(frames(self.input_settings.claim_ms, self.rate.hz())))
    }

    /// Applies one input entry at `frame`, its stamp frame (8.1). Total: any entry gives an outcome, and a refused one
    /// changes nothing, but that a push within the budget is spent all the same. An applied input creates nothing and has no inverse.
    pub fn apply_input(&mut self, frame: Frame, entry: &SignedEntry) -> (Outcome, Footprint) {
        // Of a new body everybody knows that it counts, and those who have its place where it is: nobody waits for a verdict.
        if entry.entry.payload.first_chunk() == Some(&[TAG_ARRIVE, 0]) {
            return self.input_here(frame, entry);
        }
        let traced = crate::happened::leaves_a_trace(entry).then(|| entry.id());
        self.judged(
            frame,
            || crate::here::named_by(entry),
            crate::here::Judge::Input(traced),
            |w| w.input_here(frame, entry),
        )
    }

    /// How many inputs of `frame` were applied so far.
    pub(crate) fn applied_in(&self, frame: Frame) -> u32 {
        if self.input_seq.0 == frame { self.input_seq.1 } else { 0 }
    }

    /// Where a value that `author` publishes in `frame` stands among the others' of that frame (logic.md 7.4). Where everybody gets
    /// every action it is the input's index in the frame's applied order: every machine applies a frame's inputs in one order,
    /// so that is a function of the agreed log.
    ///
    /// **Where everybody has a part** nobody has all of a frame's inputs, and the index would say how many somebody has got. There
    /// it is the author's rank in the frame, by which that order goes: of a field each member has one value alone.
    pub(crate) fn index_in(&self, frame: Frame, line: LineId, author: &MemberKey) -> u32 {
        match self.in_parts() {
            true => (pe_seams::tie_rank(line, frame, author) >> 32) as u32,
            false => self.applied_in(frame),
        }
    }

    fn input_here(&mut self, frame: Frame, entry: &SignedEntry) -> (Outcome, Footprint) {
        let e = &entry.entry;
        let input = match (e.class, Input::decode(&e.payload)) {
            (Class::Input, Some(i)) => i,
            _ => return (Outcome::Refused { op: None, reason: Reason::Malformed }, Footprint::default()),
        };
        let mut fp = Footprint::default();
        let mut notes = Vec::new();
        let index = self.index_in(frame, e.line, &e.author);
        self.input_seq = (frame, self.applied_in(frame).saturating_add(1));
        let r = match input {
            Input::Hand { hand, poses, hold } => self.hand_input(frame, e.author, hand, poses, hold, &mut fp),
            Input::Grab { object, hand } => self.grab(frame, e.author, object, hand, &mut fp),
            Input::Release { object } => {
                self.release(e.author, object, &mut notes);
                Ok(())
            }
            Input::Throw { object, linear, angular } => {
                self.throw(e.author, object, linear, angular, &mut notes, &mut fp)
            }
            Input::Push { object, impulse, at } => self.push(frame, e.author, object, impulse, at, &mut fp),
            Input::HandMode { hand, mode } => self.set_hand_mode(e.author, hand, mode, &mut notes),
            Input::Move { body, samples, hold } => self.move_input(frame, e.author, body, samples, hold, &mut fp),
            Input::BodyHand { hand, poses, hold } => self.body_hand_input(frame, e.author, hand, poses, hold, &mut fp),
            Input::Publish { object, component, field, value } => {
                self.publish(frame, index, e.author, object, component, field, value)
            }
            Input::Away { body } => self.away_input(frame, e.author, body, &mut fp),
            Input::Invite { key } => self.invite_input(e.author, key, true, &mut notes, &mut fp),
            Input::Uninvite { key } => self.invite_input(e.author, key, false, &mut notes, &mut fp),
            Input::SetName { body, name } => self.name_input(e.author, body, &name, &mut notes, &mut fp),
            Input::Clear { maker } => self.clear_input(frame, e.author, entry.id(), maker, &mut fp),
            Input::Present { centres, jumps, angle } => {
                let done = self.present_input(frame, e.author, centres, jumps);
                if done.is_ok() {
                    self.present.at.choose(e.author, angle);
                }
                done
            }
            Input::Gone(g) => self.gone_input(frame, e.author, g),
            Input::Started(s) => self.started_input(frame, e.author, s),
            Input::Linked { cells } => self.link_input(frame, e.author, &cells),
            Input::Parts { until, gives_up } => {
                let r = self.parts_input(frame, e.author, until);
                if gives_up && r.is_ok() {
                    self.present.let_go_by(e.author, frame, entry.id());
                }
                r
            }
            Input::GoesOn => self.go_on_input(frame, e.author),
            Input::Agrees(a) => self.agrees_input(frame, e.author, entry.id(), a),
            Input::Calls(c) => self.calls_input(frame, e.author, &c, &mut fp),
            Input::Stands(s) => self.stands_input(frame, e.author, s),
            Input::Looked(l) => self.looked_input(frame, e.author, &l),
            Input::Arrive(a) => self.arrive_input(frame, (e.author, e.line, entry.id()), a, &mut notes, &mut fp),
        };
        match r {
            Ok(()) => {
                let created = fp.created.clone();
                (Outcome::Applied { created, overwrote: Vec::new(), notes, inverse: None }, fp)
            }
            Err(reason) => (Outcome::Refused { op: None, reason }, Footprint::default()),
        }
    }

    /// A late hand pose's preview (pe-app's coalescer, @ticket:primordial-engine/pe-app-drain-strike-test-fails-on-a-loaded-machi):
    /// the rows a step would have left at the start of frame `next` had `entry`, stamped `stamp` below `next`, been
    /// applied at its stamp. The hand's row takes the input's stamp, span and `previous` as [`Self::apply_input`] writes
    /// them, its transform takes the pose its pack would have placed for `next`, and the pack is left as `end_frame`
    /// would have left it, so the frames after `next` go on as if it had been stepped. Only a `Hand` or `BodyHand`
    /// input: anything else, a stamp at or past `next`, a hand whose row already has this stamp or a newer one, or an
    /// input the step would refuse changes nothing (`None`; else the hand written). The frame's input order is
    /// untouched.
    ///
    /// A prediction only: the replica that calls it marks its live history from here as no cut's (C4's guard), and a
    /// rollback that re-steps the entry replaces what it wrote. It renews claims at the stamp as the step would, but
    /// can't bring back a claim `end_frame` already ended (with its cooldown) between the stamp and `next`: with a
    /// short claim length a held object can leave the previewed hand until that rollback (@world-model's note).
    pub fn preview_pose(&mut self, stamp: Frame, next: Frame, entry: &SignedEntry) -> Option<ObjectId> {
        if stamp >= next || entry.entry.class != Class::Input {
            return None;
        }
        let (hand, body) = match Input::decode(&entry.entry.payload) {
            Some(Input::Hand { hand, .. }) => (hand, false),
            Some(Input::BodyHand { hand, .. }) => (hand, true),
            _ => return None,
        };
        if self.store.get::<Hand>(hand).is_some_and(|h| h.span > 0 && h.stamp >= stamp.0) {
            return None;
        }
        let seq = self.input_seq;
        let (outcome, _) = self.apply_input(stamp, entry);
        self.input_seq = seq;
        if !matches!(outcome, Outcome::Applied { .. }) {
            return None;
        }
        // `end_frame` of each frame f from the stamp to `next - 1` writes the pack's item for f + 1 (k = f + 1 - stamp)
        // while k is below its length, and drops the pack once k reaches its length plus its hold.
        let k = next.0 - stamp.0;
        if body {
            let Some(p) = self.inputs.body_packs.get(&hand).cloned() else { return Some(hand) };
            let len = p.items.len() as u64;
            let last = k.min(len - 1);
            let placed = last == 0 || {
                let pose = p.items[last as usize];
                self.place_body_pose(hand, &pose)
            };
            // The fingers as `end_frame` would have left them: each later pose's set up to `next`'s, in order.
            if placed {
                for q in &p.items[1..=last as usize] {
                    self.hold_fingers(hand, q.fingers);
                }
            }
            if !placed || k >= len + u64::from(p.hold) {
                Arc::make_mut(&mut self.inputs).body_packs.remove(&hand);
            }
        } else {
            let Some(p) = self.inputs.packs.get(&hand).cloned() else { return Some(hand) };
            let len = p.poses.len() as u64;
            let last = k.min(len - 1);
            let placed = last == 0 || {
                let pose = p.poses[last as usize];
                self.place(hand, pose.pos, pose.rot) && {
                    if let Some(&row) = self.store.get::<Hand>(hand) {
                        let _ =
                            self.store.insert(hand, Hand { grip: pose.grip, engaged: u8::from(pose.engaged), ..row });
                    }
                    true
                }
            };
            if placed {
                for q in &p.poses[1..=last as usize] {
                    self.hold_fingers(hand, q.fingers);
                }
            }
            if !placed || k >= len + u64::from(p.hold) {
                Arc::make_mut(&mut self.inputs).packs.remove(&hand);
            }
        }
        Some(hand)
    }

    /// A member's publish (logic.md 7.4): the object live, the author a member, the field decoupled on the object
    /// (not synchronized, not locked), and the value the field's size, valid for its kind as a row write would be. A
    /// later publish of the same field by the same member replaces it, so the frame's last one is what stays.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn publish(
        &mut self,
        frame: Frame,
        index: u32,
        author: MemberKey,
        object: ObjectId,
        component: pe_sim::ComponentId,
        field: u16,
        value: Vec<u8>,
    ) -> Result<(), Reason> {
        use crate::per_player::{FeedKey, FeedValue, Mode};
        if !self.store.exists(object) {
            return Err(self.absent(object));
        }
        // Read for the put-back (divergence.md 9.3), as `World::permits` notes it.
        self.note_table(crate::putback::Read::Member(author));
        if !self.members.contains_key(&author) {
            return Err(Reason::NoPermission);
        }
        if self.mode_of(object, component, field).is_none_or(|m| m.mode != Mode::Decoupled) {
            return Err(invalid());
        }
        self.check_feed_value(object, component, field, &value)?;
        self.acts_within(author, object)?;
        let key = FeedKey { object, component, field, member: author };
        Arc::make_mut(&mut self.per_player).feed.insert(key, FeedValue { value, frame, index });
        Ok(())
    }

    /// Whether `value` may be a member's value of field `field` of `component` on `object` (logic.md 7.4): the field's
    /// size, valid for its kind, and keeping the row's own rules, checked on the object's row with the value patched
    /// in, as an edit of the row would be (a non-finite float, a bool byte of 2 and a spot angle past pi/2 are
    /// refused). A publish and a `RestoreFeed` both check it.
    pub(crate) fn check_feed_value(
        &self,
        object: ObjectId,
        component: pe_sim::ComponentId,
        field: u16,
        value: &[u8],
    ) -> Result<(), Reason> {
        let desc = self.store.registry().get(component).ok_or_else(invalid)?;
        let f = desc.fields().get(field as usize).ok_or_else(invalid)?;
        let len = (f.kind.size() as usize).saturating_mul(f.count as usize);
        if value.len() != len {
            return Err(invalid());
        }
        let mut row = self.store.get_raw(component, object).ok_or_else(invalid)?.to_vec();
        row.get_mut(f.offset as usize..f.offset as usize + len).ok_or_else(invalid)?.copy_from_slice(value);
        // The row's own rules, as an edit of it would be checked: a published spot angle past pi/2 is refused.
        if desc.invalid_field(&row).is_some() || crate::apply::row_rules(component, &row).is_err() {
            return Err(invalid());
        }
        Ok(())
    }

    /// `Unknown`, or `Deleted` if a tombstone names the object.
    pub(crate) fn absent(&self, id: ObjectId) -> Reason {
        match self.tombstone(id) {
            Some(t) => Reason::Deleted { object: id, by: t.by },
            None => Reason::Unknown(id),
        }
    }

    /// The author's own hand's row: `Unknown` or `Deleted` without the object, `NotYourHand` without a `Hand` row
    /// owned by `author`.
    pub(crate) fn own_hand(&self, author: MemberKey, hand: ObjectId) -> Result<Hand, Reason> {
        if !self.store.exists(hand) {
            return Err(self.absent(hand));
        }
        match self.store.get::<Hand>(hand) {
            Some(h) if h.owner == author => Ok(*h),
            _ => Err(Reason::NotYourHand),
        }
    }

    fn hand_input(
        &mut self,
        now: Frame,
        author: MemberKey,
        hand: ObjectId,
        poses: Vec<HandPose>,
        hold: u8,
        fp: &mut Footprint,
    ) -> Result<(), Reason> {
        if !poses.iter().all(pose_valid) {
            return Err(invalid());
        }
        let old = self.own_hand(author, hand)?;
        // A hand with no `Transform`, or whose frame has no world pose, cannot take a target: `Invalid`, not
        // `OutOfRange` (@chunks-reviewer's Low 1). `OutOfRange` is then only a pose its frame cannot hold.
        let framed = match self.store.frame_of(hand) {
            Some(f) => self.store.world_transform(f).is_some(),
            None => true,
        };
        if !self.store.has::<pe_sim::Transform>(hand) || !framed {
            return Err(invalid());
        }
        self.hand_within(author, hand, poses.iter().map(|p| p.pos))?;
        let first = poses[0];
        let span = poses.len() as u32 + u32::from(hold);
        let row = Hand {
            stamp: now.0,
            span,
            prev_stamp: old.stamp,
            prev_span: old.span,
            has_prev: u8::from(old.span > 0),
            grip: first.grip,
            engaged: u8::from(first.engaged),
            ..old
        };
        self.store.insert(hand, row).map_err(|_| invalid())?;
        if !self.place(hand, first.pos, first.rot) {
            let _ = self.store.insert(hand, old);
            return Err(Reason::OutOfRange);
        }
        self.hold_fingers(hand, first.fingers);
        // Implicit renewal (8.1): the newest pose engaged renews every claim this hand holds.
        if poses[poses.len() - 1].engaged {
            self.renew_claims_of(author, hand, now);
        }
        let t = Arc::make_mut(&mut self.inputs);
        t.body_packs.remove(&hand);
        t.packs.insert(hand, Pack { stamp: now, poses, hold });
        fp.hands.push(hand);
        if let Some(body) = self.store.parent(hand) {
            self.back(body, fp);
        }
        Ok(())
    }

    /// Implicit renewal (8.1): every claim `author` holds with `hand` lasts at least until `now`'s claim length. But not on what
    /// lies out of their range, or a hand that is somewhere else could keep it from everybody there: that claim ends in its time.
    pub(crate) fn renew_claims_of(&mut self, author: MemberKey, hand: ObjectId, now: Frame) {
        // In a part: what this hand holds here. What it holds elsewhere lasts longer there.
        let held = self.claims.iter().filter(|(_, c)| c.hand == hand && c.member == author).map(|(&x, _)| x);
        let held: Vec<ObjectId> = held.filter(|&x| self.holds_on_within(author, x).is_ok()).collect();
        if held.is_empty() {
            return;
        }
        let until = self.claim_until(now);
        let claims = Arc::make_mut(&mut self.claims);
        for x in held {
            if let Some(c) = claims.get_mut(&x) {
                c.until = c.until.max(until);
            }
        }
    }

    /// A pose's finger set becomes `hand`'s (recorded fingers): the empty set ends its fingers, and no set holds them.
    pub(crate) fn hold_fingers(&mut self, hand: ObjectId, set: Option<FingerSet>) {
        let Some(s) = set else { return };
        let new = (s != FINGERS_END).then_some(s);
        if self.inputs.fingers.get(&hand).copied() == new {
            return;
        }
        let t = Arc::make_mut(&mut self.inputs);
        match new {
            Some(s) => {
                t.fingers.insert(hand, s);
            }
            None => {
                t.fingers.remove(&hand);
            }
        }
    }

    /// `hand`'s newest finger set (recorded fingers), if it has one. pe-replica publishes it in the view.
    pub fn hand_fingers(&self, hand: ObjectId) -> Option<FingerSet> {
        self.inputs.fingers.get(&hand).copied()
    }

    /// The mode of `hand` (8.1), if it is a hand. pe-replica reads it each frame when it places hand bodies.
    pub fn hand_mode(&self, hand: ObjectId) -> Option<u8> {
        self.store.get::<Hand>(hand).map(|h| h.mode)
    }

    /// An admin's `Invite` (`add`) or `Uninvite` of `key`, on the invited list as it stands now.
    fn invite_input(
        &mut self,
        author: MemberKey,
        key: MemberKey,
        add: bool,
        notes: &mut Vec<Note>,
        fp: &mut Footprint,
    ) -> Result<(), Reason> {
        if !self.permits(author, crate::perm::ADMIN) {
            return Err(Reason::NoPermission);
        }
        // The all-zero key is world logic's, which no player signs, and the list's padding (@world-model's L3).
        if key == MemberKey::LOGIC {
            return Err(Reason::Invalid { field: None });
        }
        let changed = if add { self.invite_by_name(key)? } else { self.remove_invited(key) };
        match self.settings_object().filter(|_| changed) {
            Some(at) => fp.rows.push((at, crate::components::ids::INVITED)),
            None => notes.push(Note::NoEffect { op: 0 }),
        }
        Ok(())
    }

    fn set_hand_mode(
        &mut self,
        author: MemberKey,
        hand: ObjectId,
        mode: u8,
        notes: &mut Vec<Note>,
    ) -> Result<(), Reason> {
        let old = self.own_hand(author, hand)?;
        if old.mode == mode {
            notes.push(Note::NoEffect { op: 0 });
            return Ok(());
        }
        self.store.insert(hand, Hand { mode, ..old }).map_err(|_| invalid())?;
        Ok(())
    }

    fn grab(
        &mut self,
        now: Frame,
        author: MemberKey,
        object: ObjectId,
        hand: Option<ObjectId>,
        fp: &mut Footprint,
    ) -> Result<(), Reason> {
        let until = self.claim_until(now);
        let does = self.grab_check(now, author, object, hand, ReachFrom::Hand)?;
        // A renewal too, or somebody could go away and keep it from everybody there ([`World::renew_claims_of`]).
        match does {
            Grabbed::Renews => self.holds_on_within(author, object)?,
            Grabbed::Takes => self.acts_within(author, object)?,
        }
        match does {
            Grabbed::Renews => {
                let c = Arc::make_mut(&mut self.claims).get_mut(&object).expect("grab_check found the author's claim");
                c.until = c.until.max(until);
                if let Some(h) = hand {
                    c.hand = h;
                }
            }
            Grabbed::Takes => {
                let claim = Claim { hand: hand.unwrap_or(ObjectId::NONE), member: author, since: now, until };
                Arc::make_mut(&mut self.claims).insert(object, claim);
                fp.grabs.push(object);
            }
        }
        Ok(())
    }

    /// A `Grab`'s checks (8.1's "Order of checks"), changing nothing: what a `Grab` by `author` with `hand` on
    /// `object` at `now` would do, or why it would be refused. `grab` applies through it, with the reach measured from
    /// the hand's target; [`World::pick_grab`] asks through it with the target a client is about to send, so a
    /// client's choice and the world's rule are one code path (@coordinator-opus, after
    /// @fable-reviewer).
    fn grab_check(
        &self,
        now: Frame,
        author: MemberKey,
        object: ObjectId,
        hand: Option<ObjectId>,
        from: ReachFrom,
    ) -> Result<Grabbed, Reason> {
        if !self.store.exists(object) {
            return Err(self.absent(object));
        }
        if let Some(h) = hand {
            self.own_hand(author, h)?;
            // An away body's hands are idle (B3): it grabs again once its owner's pose input brings it back.
            if self.store.parent(h).is_some_and(|b| self.is_away(b)) {
                return Err(crate::player::away_refusal());
            }
        }
        if RigidBody::on(&self.store, object).is_none() {
            return Err(invalid());
        }
        // A template is never in play, so never in reach (`crate::templates`).
        if self.inert(object) {
            return Err(Reason::OutOfReach);
        }
        if let Some(until) = self.cooldown_of(author, object)
            && until > now
        {
            return Err(Reason::Cooldown { until });
        }
        // Renewing the author's own unexpired claim checks only the hand and the cooldown (8.1); a renewal that moves
        // the claim to another hand is a new hold for that hand, so its reach is checked, but not `Held`
        // (@design-reviewer's Low 1).
        if let Some(c) = self.claim_of(object)
            && c.member == author
            && c.until > now
        {
            if let Some(h) = hand
                && h != c.hand
            {
                self.in_reach(h, object, from)?;
            }
            return Ok(Grabbed::Renews);
        }
        // Another member's claim on the object or anything in its subtree; the first in id order names the holder.
        // While recording (`crate::putback`), the same verdict by walking the subtree down and reading each claim in
        // it, so the reads are the subtree's records, all of them (a scan's whole range), and never another held
        // object's chain. So too where many objects are held, so a grab doesn't cost more the more others hold. And in a part of
        // a world, where something held that is a guess is to count only for a grab of what it hangs below.
        if self.store.recording() || self.claims.len() > FEW_CLAIMS || !self.here().is_all() {
            let mut inside = self.store.subtree(object);
            inside.sort_unstable();
            let holder = inside
                .into_iter()
                .filter_map(|d| self.claim_of(d))
                .filter(|c| c.member != author && c.until > now)
                .map(|c| c.member)
                .collect::<Vec<_>>();
            if let Some(&by) = holder.first() {
                return Err(Reason::Held { by });
            }
        } else {
            // In a part: it goes the other way, above.
            for (&held, c) in self.claims.iter() {
                if c.member != author && c.until > now && (held == object || self.is_ancestor(object, held)) {
                    return Err(Reason::Held { by: c.member });
                }
            }
        }
        // What the author's player body stands on (the 2026-11-28 live test; @coordinator-opus's ruling after
        // @fable-reviewer): a player's move ignores what it holds, so a claim of its own ground would drop it through.
        if self.supports(author, object) {
            return Err(Reason::Supports);
        }
        if let Some(h) = hand {
            self.in_reach(h, object, from)?;
        }
        Ok(Grabbed::Takes)
    }

    /// Whether `object` is, or is an ancestor of, a ground one of `author`'s player bodies stood on recently enough to
    /// still count (8.1's `Supports`, [`crate::player::GROUND_MS`]). Walks up from each ground, never down a subtree.
    /// An entry is in the table only while it counts. While recording (`crate::putback`) it walks every entry and
    /// notes each as a `Pack(body, KEY_GROUND)` read, beside the body's `Player` row and the ground's chain, so an
    /// entry only O has, or only W has, is in `R` or `R_W` and comes back by its key.
    fn supports(&self, author: MemberKey, object: ObjectId) -> bool {
        // In a part of a world, what they stand on is known only with their body, and is a guess if that is one.
        if !self.here().is_all()
            && let Some(a) = self.arrivals.get(&author)
        {
            let _ = self.store.exists(a.body);
        }
        if self.inputs.grounds.is_empty() {
            return false;
        }
        // Whose body it is never changes, so another's is no read, a guess or not.
        let owner = |b: &ObjectId| self.store.get::<crate::components::Player>(*b).map(|p| p.owner);
        let others = |b: &ObjectId| !self.store.recording() && self.store.unrecorded(|| owner(b)) != Some(author);
        let stands = |(&body, &(ground, _)): (&ObjectId, &(ObjectId, Frame))| {
            if others(&body) {
                return false;
            }
            self.note_table(crate::putback::Read::Pack(body, crate::player::KEY_GROUND));
            self.store.get::<crate::components::Player>(body).is_some_and(|p| p.owner == author)
                && (ground == object || self.is_ancestor(object, ground))
        };
        if self.store.recording() {
            // In a part: the author's body is asked for above.
            self.inputs.grounds.iter().map(stands).fold(false, |a, b| a | b)
        } else {
            self.inputs.grounds.iter().any(stands)
        }
    }

    /// The object a close of `author`'s `hand` would grab, with the hand's target at `target` in a `Grab` stamped
    /// `now` (pe-app's pick, app.md 3.1 step 2; @coordinator-opus, and its 11-27 ruling after
    /// @fable-reviewer). Of the objects whose `Body` is marked grabbable, hands excepted, it considers those a
    /// `Grab` would claim ([`World::grab_check`]: not held by another member, nothing in their subtree held by one,
    /// not under the author's cooldown; and in the author's range) whose **real shape** is within `reach_mm` alone of `target`. The slack is left
    /// for prediction error. Real shapes are a sphere, a capsule, and an oriented box of `size` for boxes, hulls and
    /// meshes, and they sit inside the bounding spheres, so a pick is always in a `Grab`'s reach. Their order:
    /// 1. the gap between the hand's sphere ([`HAND_RADIUS`] about `target`) and the shape, 0 for anything it touches;
    /// 2. the smaller bounding radius, so a ball in the hand beats the platform under it;
    /// 3. the nearer centre;
    /// 4. the lower id.
    ///
    /// `None` when none is in reach. Changes nothing. It looks only at the bodies near `target` ([`crate::near`]);
    /// debug builds compare it with [`World::pick_grab_among_all`].
    pub fn pick_grab(&self, now: Frame, author: MemberKey, hand: ObjectId, target: Pos) -> Option<ObjectId> {
        let reach = f64::from(self.input_settings.reach_mm) / 1000.0;
        let Some(near) = self.near.of(self, target, reach) else {
            return self.pick_grab_among_all(now, author, hand, target);
        };
        let pick = self.pick_among(near, now, author, hand, target);
        debug_assert_eq!(pick, self.pick_grab_among_all(now, author, hand, target), "a pick near {target:?}");
        pick
    }

    /// [`World::pick_grab`] with no index: it goes over every body of the world. The measure of what that saves, and what
    /// it is checked against.
    pub fn pick_grab_among_all(&self, now: Frame, author: MemberKey, hand: ObjectId, target: Pos) -> Option<ObjectId> {
        // In a part: for the author alone, among what they have.
        self.pick_among(self.store.iter::<RigidBody>().map(|(id, _)| id), now, author, hand, target)
    }

    /// The best pick among `bodies`, in whatever order they come.
    fn pick_among(
        &self,
        bodies: impl IntoIterator<Item = ObjectId>,
        now: Frame,
        author: MemberKey,
        hand: ObjectId,
        target: Pos,
    ) -> Option<ObjectId> {
        let reach = f64::from(self.input_settings.reach_mm) / 1000.0;
        // Worked out once, and only if something can be taken. This is asked on other threads than the one that steps.
        let mut places = None;
        let mut within = |id, does| {
            !self.in_parts() || {
                let places = places.get_or_insert_with(|| self.places_aside());
                match does {
                    Grabbed::Renews => self.held_lies_within(author, id, places),
                    Grabbed::Takes => self.lies_within(author, id, places),
                }
            }
        };
        let mut best: Option<(Pick, ObjectId)> = None;
        for id in bodies {
            if !self.grabbable(id) {
                continue;
            }
            let Some(d) = self.shape_distance(id, target).filter(|&d| d <= reach) else { continue };
            let Some(centre) = self.placed(id).map(|w| w.pos) else { continue };
            let radius = self.bounds(id).iter().map(|&(c, r)| c.dist2(&centre).sqrt() + r).fold(0.0, f64::max);
            let key = Pick { gap: (d - f64::from(HAND_RADIUS)).max(0.0), radius, centre: centre.dist2(&target) };
            if best.as_ref().is_some_and(|(b, bid)| b.cmp(&key).then(bid.cmp(&id)).is_le()) {
                continue;
            }
            let does = self.grab_check(now, author, id, Some(hand), ReachFrom::Target(target));
            if does.is_ok_and(|does| within(id, does)) {
                best = Some((key, id));
            }
        }
        best.map(|(_, id)| id)
    }

    /// Whether a closing hand can take `id` at all: a body that is on and marked so, and isn't a hand.
    pub(crate) fn grabbable(&self, id: ObjectId) -> bool {
        RigidBody::on(&self.store, id).is_some_and(|b| b.grabbable != 0) && !self.store.has::<Hand>(id)
    }

    /// The distance from `p` to a body's real shape: its own `Collider` and each compound child's (as [`World::bounds`]
    /// walks them), 0 inside one. `None` for a body with no shape it can place.
    fn shape_distance(&self, body: ObjectId, p: Pos) -> Option<f64> {
        let mut best: Option<f64> = None;
        let mut stack = vec![body];
        while let Some(x) = stack.pop() {
            if let (Some(s), Some(w)) = (self.solid(x), self.placed(x)) {
                let d = shape_distance(s, &w, p);
                if d.is_finite() {
                    best = Some(best.map_or(d, |b| b.min(d)));
                }
            }
            stack.extend(self.store.children(x).filter(|&c| RigidBody::on(&self.store, c).is_none()));
        }
        best
    }

    fn release(&mut self, author: MemberKey, object: ObjectId, notes: &mut Vec<Note>) {
        if self.claim_of(object).is_some_and(|c| c.member == author) {
            Arc::make_mut(&mut self.claims).remove(&object);
        } else {
            notes.push(Note::NoEffect { op: 0 });
        }
    }

    /// A release that throws (8.1): only the holder's ends the claim and reaches the physics, as [`Thrown`].
    fn throw(
        &mut self,
        author: MemberKey,
        object: ObjectId,
        linear: [f32; 3],
        angular: [f32; 3],
        notes: &mut Vec<Note>,
        fp: &mut Footprint,
    ) -> Result<(), Reason> {
        if !finite(&linear) || !finite(&angular) {
            return Err(invalid());
        }
        if self.claim_of(object).is_some_and(|c| c.member == author) {
            Arc::make_mut(&mut self.claims).remove(&object);
            fp.throws.push(Thrown { object, linear, angular, author });
        } else {
            notes.push(Note::NoEffect { op: 0 });
        }
        Ok(())
    }

    fn push(
        &mut self,
        now: Frame,
        author: MemberKey,
        object: ObjectId,
        impulse: [f32; 3],
        at: Option<Pos>,
        fp: &mut Footprint,
    ) -> Result<(), Reason> {
        if !finite(&impulse) {
            return Err(invalid());
        }
        // The budget first, and spent whatever becomes of the push: so the sum follows from this member's own pushes alone, and
        // a machine that lacks the object has the same one (world-model.md 8.1). One over the budget isn't spent, or who
        // pushes too hard all the time would never get one through.
        let budget = self.input_settings.push_budget;
        let hz = u64::from(self.rate.hz());
        let n = norm(impulse);
        self.note_table(crate::putback::Read::Push(author));
        let spent: f64 = self
            .inputs
            .pushes
            .get(&author)
            .map_or(0.0, |q| q.iter().filter(|(s, _)| s.0 + hz > now.0).map(|&(_, m)| m).sum());
        if budget == 0 || (spent + n) * 1000.0 > f64::from(budget) {
            return Err(invalid());
        }
        Arc::make_mut(&mut self.inputs).pushes.entry(author).or_default().push_back((now, n));

        if !self.store.exists(object) {
            return Err(self.absent(object));
        }
        if RigidBody::on(&self.store, object).is_none() {
            return Err(invalid());
        }
        if self.inert(object) {
            return Err(Reason::OutOfReach);
        }
        if let Some(c) = self.claim_of(object)
            && c.member != author
            && c.until > now
        {
            return Err(Reason::Held { by: c.member });
        }
        if let Some(at) = at {
            let centre = self.placed(object).ok_or_else(invalid)?.pos;
            let radius = self.bounds(object).iter().map(|&(c, r)| c.dist2(&centre).sqrt() + r).fold(0.0, f64::max);
            let bound = radius + f64::from(self.input_settings.slack_mm) / 1000.0;
            if at.dist2(&centre) > bound * bound {
                return Err(invalid());
            }
        }
        self.acts_within(author, object)?;
        fp.pushes.push(Push { object, impulse, at, author });
        Ok(())
    }

    /// `OutOfReach` unless the reach `from` measures is within one of `object`'s bounding spheres (7.2): `hand`'s target
    /// with reach plus slack, as a `Grab` applies, or a client's target with reach alone ([`ReachFrom`]).
    fn in_reach(&self, hand: ObjectId, object: ObjectId, from: ReachFrom) -> Result<(), Reason> {
        let s = self.input_settings;
        let (target, reach_mm) = match from {
            ReachFrom::Hand => (self.store.world_transform(hand).ok_or_else(invalid)?.pos, s.reach_mm + s.slack_mm),
            ReachFrom::Target(t) => (t, s.reach_mm),
        };
        // A body's hand (8.2): plus how far the body moved over the last step, since the grab is judged before this
        // frame's step moves it (|v|·dt, @engine-architect).
        let carried = match from {
            ReachFrom::Hand => self
                .store
                .parent(hand)
                .and_then(|b| self.store.get::<crate::components::Player>(b))
                .map_or(0.0, |p| f64::from(p.moved)),
            ReachFrom::Target(_) => 0.0,
        };
        let reach = f64::from(reach_mm) / 1000.0 + carried;
        let within = self.bounds(object).iter().any(|&(c, r)| c.dist2(&target) <= (reach + r) * (reach + r));
        if within { Ok(()) } else { Err(Reason::OutOfReach) }
    }

    /// Whether `a` is a strict ancestor of `x`.
    fn is_ancestor(&self, a: ObjectId, x: ObjectId) -> bool {
        let mut at = x;
        let mut d = 0;
        while let Some(p) = self.store.parent(at) {
            if p == a {
                return true;
            }
            d += 1;
            if d > crate::world::DEPTH_LIMIT_MAX {
                return false;
            }
            at = p;
        }
        false
    }

    /// An object's world pose: its own, or its frame's if it has no `Transform` (3.3).
    pub(crate) fn placed(&self, id: ObjectId) -> Option<pe_sim::WorldTransform> {
        self.store.world_transform(id).or_else(|| self.store.frame_of(id).and_then(|f| self.store.world_transform(f)))
    }

    /// A body's bounding spheres (7.2): for its own `Collider` and each compound child's (a descendant reached without
    /// passing another `Body`), the shape's world centre and a radius covering it, scaled by the largest axis of its
    /// world scale. A box, mesh or hull is bounded by its `size` read as half extents.
    pub fn bounds(&self, body: ObjectId) -> Vec<(Pos, f64)> {
        let mut out = Vec::new();
        let mut stack = vec![body];
        while let Some(x) = stack.pop() {
            if let (Some(s), Some(w)) = (self.solid(x), self.placed(x)) {
                let k = w.scale.iter().fold(0.0f64, |m, v| m.max(f64::from(v.abs())));
                let [a, b, c] = s.size.map(|v| f64::from(v.abs()));
                let r = match s.kind {
                    shape_kind::SPHERE => a * k,
                    shape_kind::CAPSULE => (a + b) * k,
                    _ => (a * a + b * b + c * c).sqrt() * k,
                };
                if r.is_finite() {
                    out.push((w.pos, r));
                }
            }
            stack.extend(self.store.children(x).filter(|&c| RigidBody::on(&self.store, c).is_none()));
        }
        out
    }

    /// The input part of [`World::end_frame`] (8.1): cooldowns that ended drop; claims whose `until <= f + 1` end, each
    /// holder getting a cooldown on its object; pushes older than a second leave the windows; then each pending pack
    /// writes its pose for `f + 1`, and a pack past its coverage, or whose hand is gone, is dropped.
    pub(crate) fn end_frame_inputs(&mut self, f: Frame) {
        let g = f.next();
        let cool = frames(self.input_settings.cooldown_ms, self.rate.hz());
        let hz = u64::from(self.rate.hz());
        // In a part: each row by itself, and those of what is here are.
        if self.inputs.cooldowns.values().any(|&u| u <= g) {
            Arc::make_mut(&mut self.inputs).cooldowns.retain(|_, u| *u > g);
        }
        if self.claims.values().any(|c| c.until <= g) {
            // In a part: here too.
            let ended: Vec<(ObjectId, MemberKey)> =
                self.claims.iter().filter(|(_, c)| c.until <= g).map(|(&o, c)| (o, c.member)).collect();
            Arc::make_mut(&mut self.claims).retain(|_, c| c.until > g);
            if cool > 0 {
                let t = Arc::make_mut(&mut self.inputs);
                for (o, m) in ended {
                    t.cooldowns.insert((m, o), Frame(g.0.saturating_add(cool)));
                }
            }
        }
        if self.inputs.pushes.values().any(|q| q.front().is_some_and(|(s, _)| s.0 + hz <= g.0)) {
            let t = Arc::make_mut(&mut self.inputs);
            for q in t.pushes.values_mut() {
                while q.front().is_some_and(|(s, _)| s.0 + hz <= g.0) {
                    q.pop_front();
                }
            }
            t.pushes.retain(|_, q| !q.is_empty());
        }
        // A finger set whose hand is gone, by whatever path (leave removes its own; an edit's delete doesn't),
        // leaves the table (@engine-architect's Low): at most two rows a player to look at.
        let orphans: Vec<ObjectId> =
            self.inputs.fingers.keys().copied().filter(|h| !self.store.has::<Hand>(*h)).collect();
        if !orphans.is_empty() {
            let t = Arc::make_mut(&mut self.inputs);
            for h in orphans {
                t.fingers.remove(&h);
            }
        }
        if self.inputs.packs.is_empty() {
            return;
        }
        let mut writes = Vec::new();
        let mut done = Vec::new();
        for (&hand, p) in self.inputs.packs.iter() {
            let k = g.0.saturating_sub(p.stamp.0);
            let len = p.poses.len() as u64;
            if k >= len + u64::from(p.hold) || !self.store.has::<Hand>(hand) {
                done.push(hand);
            } else if k < len {
                writes.push((hand, p.poses[k as usize]));
            }
        }
        // A pose that cannot be placed (its frame moved so it is out of range, or the hand lost its `Transform`)
        // drops the pack, writing nothing of that pose: the hand keeps the last pose and row actually written, as past
        // coverage (@design-reviewer's ruling on @chunks-reviewer's Low 2).
        for (hand, pose) in writes {
            if !self.place(hand, pose.pos, pose.rot) {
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
                t.packs.remove(&h);
            }
        }
    }
}

/// Up to this many claims, a grab looks for one below its object by walking up from each.
const FEW_CLAIMS: usize = 16;

/// The radius of a hand's body, m: the pick measures from its surface (pe-replica builds the hand body with the same
/// value, `pe_replica::world::HAND_RADIUS`).
pub const HAND_RADIUS: f32 = 0.09;

/// A pick's order key ([`World::pick_grab`]), compared field by field; distances are finite.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Pick {
    gap: f64,
    radius: f64,
    /// The squared distance from the target to the body's centre.
    centre: f64,
}

impl Pick {
    fn cmp(&self, o: &Pick) -> std::cmp::Ordering {
        (self.gap.total_cmp(&o.gap)).then(self.radius.total_cmp(&o.radius)).then(self.centre.total_cmp(&o.centre))
    }
}

/// The distance from `p` to one shape placed at `w`, 0 inside: a sphere of radius `size[0]` and a capsule of radius
/// `size[0]` about a segment of half length `size[1]` on the local y axis, both scaled by the largest axis of the
/// world scale (as the bounds are); a box, hull or mesh as the oriented box of half extents `size` times the scale
/// on each axis.
fn shape_distance(s: &Collider, w: &pe_sim::WorldTransform, p: Pos) -> f64 {
    let d = (p - w.pos).0;
    let k = w.scale.iter().fold(0.0f64, |m, v| m.max(f64::from(v.abs())));
    let [a, b, c] = s.size.map(|v| f64::from(v.abs()));
    let len = |v: [f64; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    // Into the shape's own axes: the inverse rotation.
    let inverse = [-w.rot[0], -w.rot[1], -w.rot[2], w.rot[3]];
    let q = pe_sim::transform::rotate(inverse, d);
    match s.kind {
        shape_kind::SPHERE => (len(d) - a * k).max(0.0),
        shape_kind::CAPSULE => {
            let h = b * k;
            (len([q[0], q[1] - q[1].clamp(-h, h), q[2]]) - a * k).max(0.0)
        }
        _ => {
            let half = [a, b, c];
            let out = |i: usize| (q[i].abs() - half[i] * f64::from(w.scale[i].abs())).max(0.0);
            len([out(0), out(1), out(2)])
        }
    }
}
