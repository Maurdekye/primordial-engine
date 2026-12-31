//! The local player's input (app.md 3, step 2; xr.md 5.2): both hands at a frame's host time, through the rig, as
//! pe-world's hand inputs, each submitted through agreement on this member's chain.
//!
//! The floating-point work here runs only on the author's machine. Every peer steps the encoded, signed input, so
//! determinism needs nothing from it (xr.md 5.2).

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use pe_seams::acting::{ActAt, Acting};
use pe_seams::agree::SubmitError;
use pe_seams::presence::Centres;
use pe_seams::{
    Agreement, Before, ChainId, Class, DomainId, Entry, EntryRef, Frame, FrameView, Hand, HandFeed, HandInput,
    HandSource, HostTime, LineId, MemberKey, MoveFeed, MoveInput, ObjectId, Offset, Pos, RigTransform, SignedEntry,
};
use pe_world::input::{HandPose, Input};
use pe_world::{BodyHandPose, MoveSample};

/// What step 2 asks the world when a hand's grasp changes (app.md 3.1, step 2): the object a close grabs, and what an
/// opening hand holds. pe-app answers from the replica's present world (pe-world's `pick_grab` and claims).
pub trait Grasps {
    /// The object a close of `author`'s `hand` grabs, with the hand's target at `target` in a `Grab` stamped `now`, if
    /// one is in reach.
    fn pick(&self, author: MemberKey, hand: ObjectId, target: Pos, now: Frame) -> Option<ObjectId>;
    /// The objects `hand` holds at `now`.
    fn held(&self, hand: ObjectId, now: Frame) -> Vec<ObjectId>;
}

/// Each hand's grasp as step 2 last sent it, left then right.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Grasp {
    /// The `engaged` last sent. A grasp's edges are changes of what was sent, never of the raw sample.
    pub sent: [bool; 2],
    /// The object the hand's last close named in a `Grab`, until it opens: released at the open even when no view
    /// shows the claim yet.
    pub grabbed: [Option<ObjectId>; 2],
    /// A desktop hand's last paced pose ([`pace_desktop`]): its time, its rig-frame position and its discontinuity.
    pub paced: [Option<(HostTime, [f32; 3], u32)>; 2],
    /// The finger set last signed for each hand (recorded fingers): `None` before the first, and after an empty set.
    pub fingers_sent: [Option<pe_world::fingers::FingerSet>; 2],
}

/// The finger set a hand input carries (world-model.md 8.1, "Fingers"), and the hand's last signed set if it is
/// signed: a tracked hand's quantised bends when they differ from the last set signed (a lossless skip: the first
/// after none always carries one); nothing while a tracked hand has lost tracking or its joints for a frame (its set
/// holds, as its pose does: @coordinator-opus's ruling on @fable-reviewer's F1); the empty set when the hand becomes a
/// controller or the desktop hand after a set.
pub fn finger_set(
    h: &HandInput,
    last: Option<pe_world::fingers::FingerSet>,
) -> (Option<pe_world::fingers::FingerSet>, Option<pe_world::fingers::FingerSet>) {
    use pe_world::fingers::{FINGERS_END, quantise};
    match (h.fingers.filter(|_| h.tracked), h.source == HandSource::Tracked) {
        (Some(b), true) => {
            let q = b.map(quantise);
            if last == Some(q) { (None, last) } else { (Some(q), Some(q)) }
        }
        (None, true) => (None, last),
        _ => match last {
            Some(_) => (Some(FINGERS_END), None),
            None => (None, None),
        },
    }
}

/// How long a desktop hand may go unsampled before its pacing starts over, s: a gap, not a frame's motion.
const PACE_GAP_S: f64 = 0.25;

/// A desktop hand's rig-frame position moved from its last paced one by at most [`DESKTOP_THROW_CAP`] × the time
/// since (@vdw-physics's review of dacec91e5): a mouse flick moves the hand hundreds of m/s, and a held light object
/// follows the hand at its speed (the hold's force is the grip's, with no speed cap), so capping only the `Throw`
/// would still launch it. The hand catches the cursor up at the cap. A gap of [`PACE_GAP_S`] or a new discontinuity
/// (a jump that isn't motion, such as a scripted hand's return) starts over at the sample.
///
/// The gap rule is deliberate (@vdw-physics, L1): after a hitch over [`PACE_GAP_S`] the hand snaps to the cursor in
/// one frame. That's a teleport, and a hold carries its object along placed, not flung, so it launches nothing.
/// Only position is paced (L2): a desktop hand's rotation isn't, but a desktop `Throw` carries no spin, and
/// pe-replica's `hands::throw` keeps a throw's spin under Box3D's limit of an eighth of a turn a frame.
fn pace_desktop(paced: &mut Option<(HostTime, [f32; 3], u32)>, at: HostTime, h: &HandInput) -> [f32; 3] {
    let p = h.pose.position;
    let out = match *paced {
        Some((t0, p0, d0)) if d0 == h.discontinuity => {
            let dt = at.secs_since(t0);
            if !(0.0..=PACE_GAP_S).contains(&dt) {
                p
            } else {
                let d = [p[0] - p0[0], p[1] - p0[1], p[2] - p0[2]];
                let step = cap_speed(d, DESKTOP_THROW_CAP * dt as f32);
                [p0[0] + step[0], p0[1] + step[1], p0[2] + step[2]]
            }
        }
        _ => p,
    };
    *paced = Some((at, out, h.discontinuity));
    out
}

/// What step 2 sent for the hands at one tick.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HandsSent {
    /// Hand inputs agreement took, and entries it refused (hand inputs, grabs and releases).
    pub took: u32,
    pub refused: u32,
    /// Poses not sent while the stamp stood still.
    pub thinned: u32,
    /// Poses not sent because the hand was past its body's reach ([`MAX_HAND_OFFSET`] on an axis; [`body_pose`] gave
    /// none): a tracked hand that makes no entry, and whose grasp's edges wait until it is back (friend-test K4).
    pub out_of_reach: u32,
    /// Per hand, left then right: `engaged` edges sent, false to true (a close) and true to false (an open).
    pub closes: [u32; 2],
    pub opens: [u32; 2],
    /// Per hand: the `Release`s agreement took.
    pub releases: [u32; 2],
    /// Per hand: the objects it handed over at its open to the other hand, still closed on them, by a `Grab` from that
    /// hand instead of a release (two-hand holds, @coordinator-opus). Each such grab is in `grabs` too.
    pub handovers: [u32; 2],
    /// The `Grab`s agreement took, each with its hand (0 left, 1 right), so the views' records can tell their
    /// outcomes.
    pub grabs: Vec<(usize, EntryRef)>,
    /// The `Release`s and `Throw`s agreement took, each with the object it names, so the views' records can tell
    /// which applied (`ViewFlags::RELEASED_LOCAL`, render.md 8's hand-off).
    pub released: Vec<(EntryRef, ObjectId)>,
    /// Per hand: of those, the `Throw`s (world-model.md 8.1), each a release carrying the velocity the hand gave the
    /// object at the real opening.
    pub throws: [u32; 2],
    /// Each throw sent, for the log: its hand, object and velocities, and the fastest the object moved with the hand
    /// over [`THROW_PEAK_WINDOW`] before the opening, m/s, so a window can be tuned later with no format change.
    pub thrown: Vec<ThrowSent>,
}

/// One `Throw` step 2 sent (app.md 3, step 2; world-model.md 8.1), for the log.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThrowSent {
    /// 0 left, 1 right.
    pub hand: usize,
    pub object: ObjectId,
    /// What the throw carries, in the world frame: the object's centre's velocity, m/s, and the hand's spin, rad/s.
    pub linear: [f32; 3],
    pub angular: [f32; 3],
    /// The fastest the object's centre moved with the hand over [`THROW_PEAK_WINDOW`] up to the opening, m/s.
    pub peak: f32,
}

/// How far back the log's peak looks (the weak-throw fix, @fable-reviewer via @coordinator-opus).
pub const THROW_PEAK_WINDOW: std::time::Duration = std::time::Duration::from_millis(50);

/// This member's chain (S1): every entry it authors, inputs and edits alike, in order. The first entry carries the
/// nonce its chain id derives from; each later one names the one before.
pub struct Chain {
    line: LineId,
    me: MemberKey,
    nonce: [u8; 32],
    id: ChainId,
    next: u64,
    prev: Option<EntryRef>,
    /// The stamp of the last entry agreement took: an entry stamped ahead never steps below it (stamp-ahead). Before a
    /// following chain's first entry, the lowest stamp agreement takes there ([`Chain::following`]).
    last: Option<Frame>,
    /// (Regions, D2) Where its entries act, who named the cells last, and the world as it is now, where that matters.
    acting: Acting,
    stands: Option<Centres>,
    world: Option<Arc<pe_world::WorldSnapshot>>,
}

impl Chain {
    pub fn new(line: LineId, me: MemberKey, nonce: [u8; 32]) -> Chain {
        Chain {
            line,
            me,
            nonce,
            id: ChainId::new(line, me, nonce),
            next: 1,
            prev: None,
            last: None,
            acting: Acting::default(),
            stands: None,
            world: None,
        }
    }

    /// (M3 A8, 1c-2) The chain this member goes on on once agreement closed this one (`Agreement::start_chain`): its nonce
    /// follows from this one's, so it is as unique, and its first entry goes above this one's last: agreement refuses one at
    /// that very frame, where the lead may still hold the stamp.
    pub fn following(&self) -> Chain {
        let nonce = pe_seams::Hash::of("pe.app.next-chain.v1", &self.nonce).0;
        let last = self.last.map(|f| Frame(f.0.saturating_add(1)));
        Chain { last, ..Chain::new(self.line, self.me, nonce) }
    }

    pub fn me(&self) -> MemberKey {
        self.me
    }

    /// Where its author stands, as its last entry about that says.
    #[cfg(test)]
    pub(crate) fn stands(&self) -> Option<&Centres> {
        self.stands.as_ref()
    }

    /// The world as this member sees it from now on, if it is one of which everybody has a part: then its entries name where
    /// they act (agreement.md 4.0). `None` where everybody gets everything anyway.
    pub fn sees(&mut self, world: Option<Arc<pe_world::WorldSnapshot>>) {
        self.world = world;
    }

    /// Where an entry with this payload acts, and this chain's last one there. None if everybody is to get it.
    fn places(&self, class: Class, payload: &[u8]) -> Vec<Before> {
        let draft = pe_world::Draft { author: self.me, line: self.line, chain: self.id, seq: self.next };
        let cells = self.world.as_ref().and_then(|w| match class {
            Class::Edit => w.edit_acts_in(&draft, payload),
            _ => w.acts_in(class, payload),
        });
        let named = self.stands.as_ref().zip(cells).and_then(|(at, cells)| self.acting.before(at, cells));
        named.unwrap_or_default()
    }

    /// The chain's id, and the seq of the last entry agreement took (0 before the first).
    pub fn head(&self) -> (ChainId, u64) {
        (self.id, self.next - 1)
    }

    /// The chain's next entry, unsigned: `Agreement::submit` signs it.
    pub fn entry(&self, domain: DomainId, stamp: Frame, class: Class, payload: Vec<u8>) -> Entry {
        let places = self.places(class, &payload);
        Entry {
            line: self.line,
            author: self.me,
            chain: self.id,
            seq: self.next,
            prev: self.prev,
            nonce: (self.next == 1).then_some(self.nonce),
            domain,
            stamp,
            class,
            payload: payload.into(),
            places,
        }
    }

    /// Agreement signs `entry`, this chain's next ([`Chain::entry`]), and sends it. One that names where it acts goes at once to whoever has
    /// one of those places, as this player sees it; who else needs it the replica says once it has stepped its frame
    /// ([`pe_seams::told::Tells::to_send`]). As long as everybody gets everything, that changes nothing.
    pub fn submit(&mut self, agree: &mut dyn Agreement, entry: Entry) -> Result<SignedEntry, SubmitError> {
        let who = self.who_has(&entry);
        let signed = agree.submit(entry)?;
        if let Some(carries) = agree.carries().filter(|_| !who.is_empty()) {
            let e = &signed.entry;
            carries.send_act(&ActAt { author: e.author, chain: e.chain, seq: e.seq }, &who);
        }
        self.took(&signed);
        Ok(signed)
    }

    /// The others who have one of the places that `e` names.
    fn who_has(&self, e: &Entry) -> Vec<MemberKey> {
        if e.places.is_empty() {
            return Vec::new();
        }
        let Some((at, all)) = self.stands.as_ref().zip(self.world.as_ref().and_then(|w| w.ranges())) else {
            return Vec::new();
        };
        let cells = e.places.iter().filter_map(|b| at.numbered(b.place));
        let who: BTreeSet<MemberKey> = cells.flat_map(|c| all.holding(&c).map(|h| h.who).collect::<Vec<_>>()).collect();
        who.into_iter().filter(|m| *m != self.me).collect()
    }

    /// Agreement took `e`, this chain's next entry.
    pub fn took(&mut self, e: &SignedEntry) {
        self.next += 1;
        self.prev = Some(e.id());
        self.last = Some(e.entry.stamp);
        if let Some(at) = &self.stands {
            // They were named by the same places a moment ago.
            let _ = self.acting.take(at, (e.entry.seq, e.entry.stamp), &e.entry.places);
        }
        if let Some(at) = pe_world::presence::stands_in(&e.entry) {
            self.stands = Some(at);
        }
    }

    /// The lowest stamp this chain's next entry may have: that of the last entry agreement took, or the frame after the
    /// chain's before it. `None` before a member's first.
    pub fn last_stamp(&self) -> Option<Frame> {
        self.last
    }
}

/// A nonce for a new chain. It only has to differ between this member's chains, since `ChainId::new` hashes it with
/// the line and the key: the start time to the nanosecond, the process id, and a count of the calls in this process,
/// so no two calls in one process give one nonce whatever the clock's tick (100 ns on Windows), and a key's new chain
/// after a `Leave` never reuses a chain id (M2 design note 2.2).
pub fn chain_nonce() -> [u8; 32] {
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let mut n = [0u8; 32];
    let t = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    n[..16].copy_from_slice(&t.to_le_bytes());
    n[16..20].copy_from_slice(&std::process::id().to_le_bytes());
    n[20..28].copy_from_slice(&CALLS.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    n
}

/// The hand feed in use: VR's ring while an XR session runs, the desktop hand otherwise (app.md 1; xr.md 3.3).
/// pe-app flips it when the session starts and ends. VR's ring keeps answering from its last samples after a session,
/// so a feed that took whichever answered first would hold the hands where VR left them.
pub struct SwitchedHands {
    vr: Arc<dyn HandFeed>,
    desktop: Arc<dyn HandFeed>,
    vr_on: AtomicBool,
}

impl SwitchedHands {
    pub fn new(vr: Arc<dyn HandFeed>, desktop: Arc<dyn HandFeed>) -> SwitchedHands {
        SwitchedHands { vr, desktop, vr_on: AtomicBool::new(false) }
    }

    pub fn use_vr(&self, on: bool) {
        self.vr_on.store(on, Ordering::Release);
    }
}

impl HandFeed for SwitchedHands {
    fn hand_at(&self, hand: Hand, at: HostTime) -> Option<HandInput> {
        if self.vr_on.load(Ordering::Acquire) { self.vr.hand_at(hand, at) } else { self.desktop.hand_at(hand, at) }
    }
}

/// The move feed in use (locomotion L4b), switched with [`SwitchedHands`]: VR's while an XR session runs, the
/// desktop's otherwise. pe-app flips both together.
pub struct SwitchedMove {
    vr: Arc<dyn MoveFeed>,
    desktop: Arc<dyn MoveFeed>,
    vr_on: AtomicBool,
}

impl SwitchedMove {
    pub fn new(vr: Arc<dyn MoveFeed>, desktop: Arc<dyn MoveFeed>) -> SwitchedMove {
        SwitchedMove { vr, desktop, vr_on: AtomicBool::new(false) }
    }

    pub fn use_vr(&self, on: bool) {
        self.vr_on.store(on, Ordering::Release);
    }
}

impl MoveFeed for SwitchedMove {
    fn move_at(&self, at: HostTime) -> Option<MoveInput> {
        if self.vr_on.load(Ordering::Acquire) { self.vr.move_at(at) } else { self.desktop.move_at(at) }
    }
}

/// The frame a body's hand poses are sent in (world-model.md 8.2, `BodyHand`; locomotion L3): the player's body and
/// the heading and head of the Move sent for the same frame, or of the last one sent. A body never turns, so its frame
/// is the world's axes at its feet; a hand's place in it is its rig-frame pose less the head's offset over the floor,
/// turned by the heading.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BodyFrame {
    pub body: ObjectId,
    pub heading: u32,
    pub head: [f32; 3],
}

/// The most a hand may be from its body's feet on an axis, m (pe-world `player::MAX_HAND_OFFSET`): past it, tracking
/// went wrong and no pose goes.
const MAX_HAND_OFFSET: f64 = 4.0;
/// The most the head may be from the rig's origin on an axis, m (pe-world `player::MAX_HEAD_OFFSET`).
const MAX_HEAD_OFFSET: f32 = 50.0;

/// A locomotion sample as a `Move` carries it (world-model.md 8.2): the stick quantised by pe-world's own rule, the
/// stick's yaw turned from radians into the wrapping angle (2^32 one turn), the head clamped into the range pe-world
/// takes and its rotation normalized (the identity if it is no rotation). The heading and the press count go as they
/// are: both are cumulative, so a lost or thinned sample heals at the next.
pub fn move_sample(m: &MoveInput) -> MoveSample {
    let yaw = if m.stick_yaw.is_finite() {
        let turns = f64::from(m.stick_yaw) / std::f64::consts::TAU;
        ((turns - turns.floor()) * 4_294_967_296.0).round() as u64 as u32
    } else {
        0
    };
    MoveSample {
        stick: MoveSample::quantise_stick(m.stick),
        stick_yaw: yaw,
        heading: m.heading,
        jumps: m.jumps,
        head_pos: m.head.position.map(|c| if c.is_finite() { c.clamp(-MAX_HEAD_OFFSET, MAX_HEAD_OFFSET) } else { 0.0 }),
        head_rot: normalized(m.head.orientation).unwrap_or([0.0, 0.0, 0.0, 1.0]),
        tracked: m.tracked,
    }
}

/// How far a physics-based player's sent head may trail the tracked one, m ([`steadied`]).
pub const HEAD_SLACK: f32 = 0.005;

/// `sample` with its head trailing the real one by at most [`HEAD_SLACK`]: it stays where the `last` sample sent had it,
/// and once the real head is farther, follows it by the excess alone. A sway of up to twice that across sends one place;
/// a lean, however slow, moves it as smoothly as the head. A tracked head never quite rests, and each move of it steps a
/// physics-based player's body, which wakes the pile it stands on, so without this no pile would sleep under a player.
/// Nothing the player sees moves by it: the rig stands where the sample's head is over the feet, so the view is that
/// place plus where the real head is now, and the hands' poses are sent relative to the same sample's head. Others see
/// the head up to that far from where it is.
pub fn steadied(mut sample: MoveSample, last: Option<&MoveSample>) -> MoveSample {
    let Some(last) = last else { return sample };
    let off = [0usize, 1, 2].map(|i| sample.head_pos[i] - last.head_pos[i]);
    let far = off.iter().map(|c| c * c).sum::<f32>().sqrt();
    let follow = if far > HEAD_SLACK { 1.0 - HEAD_SLACK / far } else { 0.0 };
    sample.head_pos = [0usize, 1, 2].map(|i| last.head_pos[i] + off[i] * follow);
    sample
}

/// A hand's pose in its body's frame (`BodyHand`): its rig-frame position less the head's offset over the floor,
/// turned by the heading, and its rotation turned by the heading, with the grip clamped and the grasp as decided.
/// The turn is pe-replica's ([`pe_replica::players::turned`]), the one the view's rig uses, so the hand pe-world places
/// and the hand pe-render draws from tracking agree. `None` past [`MAX_HAND_OFFSET`] or for no rotation.
pub fn body_pose(frame: &BodyFrame, h: &HandInput) -> Option<BodyHandPose> {
    let [x, y, z] = h.pose.position.map(f64::from);
    let [hx, _, hz] = frame.head.map(f64::from);
    let offset = pe_replica::players::turned(frame.heading, [x - hx, y, z - hz]);
    if !offset.iter().all(|c| c.is_finite() && c.abs() <= MAX_HAND_OFFSET) {
        return None;
    }
    let rot = normalized(mul(pe_replica::players::heading_rotation(frame.heading), h.pose.orientation))?;
    Some(BodyHandPose { offset: Offset(offset), rot, grip: h.grip.clamp(0.0, 1.0), engaged: h.closed, fingers: None })
}

/// Sends this frame's `Move` for `frame.body` (locomotion L3): `sample`, held `hold` frames more so a thinned or late
/// frame doesn't stop the body. Its entry's id if agreement took it.
pub fn submit_move(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    body: ObjectId,
    sample: MoveSample,
    hold: u8,
) -> Option<EntryRef> {
    send_input(chain, agree, domain, p, &Input::Move { body, samples: vec![sample], hold })
}

/// A hand's world pose for pe-world's input: its rig-frame pose through the rig (xr.md 3.2), the grip clamped to
/// 0..1, and engaged when the author's machine decided the grasp closed. `None` if the pose falls outside the world,
/// or its rotation is no rotation.
pub fn world_pose(rig: &RigTransform, h: &HandInput) -> Option<HandPose> {
    let [x, y, z] = h.pose.position;
    let p = rotate(rig.rotation, [x * rig.scale, y * rig.scale, z * rig.scale]);
    let pos = rig.pos.checked_add(Offset(p.map(f64::from))).ok()?;
    let rot = normalized(mul(rig.rotation, h.pose.orientation))?;
    Some(HandPose { pos, rot, grip: h.grip.clamp(0.0, 1.0), engaged: h.closed, fingers: None })
}

/// Step 2's hands: one input entry for each hand the feed tracks at `at`, frame `p`'s host time, each moving the local
/// member's own hand object of that side, as the newest view shows it, to its world pose. Returns the entries
/// agreement took and those it refused.
///
/// An untracked hand sends nothing, so the world coasts it and then holds it (xr.md 5.5, D52), except when its grasp
/// differs from the `engaged` last sent for that side (`sent`, left then right): that is pe-xr's deliberate release
/// of a lost hand that held something, after the grace period or on focus loss, and it goes out at the last valid
/// pose, so nothing stays held by a frozen hand (@xr-eng's Medium on cc8d0a96).
///
/// `thin`: the frame's stamp stands still (stamp-ahead is shedding its lead, app.md 3.2), so a pose would only replace
/// the previous frame's at the same stamp. Such poses aren't sent; a grasp that changed (a grab or a release) still
/// goes out, at the stamp (@coordinator-opus).
///
/// A hand input that changes the `engaged` last sent is a grasp's edge (app.md 3.1 step 2; @coordinator-opus's ruling
/// on the pick, after @fable-reviewer). A close also sends a `Grab`, in the same frame, for the object `world` picks
/// within reach of the target just sent; it is never tried again while the hand stays closed, refused or not. An
/// open sends a `Release` for each object that hand holds, and for its last close's grab, except what the other hand
/// last grabbed: a ball passed between hands stays in the hand that took it. **A two-hand hold** is held by one hand
/// at a time (one claim an object, world-model.md 7.2): if the other hand is closed when the holding hand opens, and
/// `world` picks the object for it within its reach, the open sends a `Grab` from the other hand instead, so the object
/// stays in the hand still holding it and leaves only when both have let go (@coordinator-opus).
#[allow(clippy::too_many_arguments)]
pub fn submit_hands(
    chain: &mut Chain,
    grasp: &mut Grasp,
    feed: &dyn HandFeed,
    world: &dyn Grasps,
    view: &FrameView,
    at: HostTime,
    now: HostTime,
    p: Frame,
    domain: DomainId,
    agree: &mut dyn Agreement,
    thin: bool,
    body: Option<&BodyFrame>,
    before: Option<(HostTime, RigTransform)>,
) -> HandsSent {
    let mut out = HandsSent::default();
    for (i, side) in [Hand::Left, Hand::Right].into_iter().enumerate() {
        let Some(h) = feed.hand_at(side, at).filter(|h| h.tracked || h.closed != grasp.sent[i]) else { continue };
        if thin && h.closed == grasp.sent[i] {
            out.thinned += 1;
            continue;
        }
        let Some(hand) = view
            .objects
            .having(pe_seams::ViewHas::HAND)
            .into_iter()
            .find(|o| o.hand_of == Some((chain.me(), side)))
            .map(|o| o.id)
        else {
            continue;
        };
        // A desktop hand moves at its top speed at most (pace_desktop); VR hands as tracked.
        let mut h = h;
        if h.source == HandSource::Desktop {
            h.pose.position = pace_desktop(&mut grasp.paced[i], at, &h);
        }
        // The world pose through the newest view's rig: what a grab's pick measures its reach from.
        let Some(mut pose) = world_pose(&view.local_rig, &h) else { continue };
        let (fingers, signed_fingers) = finger_set(&h, grasp.fingers_sent[i]);
        pose.fingers = fingers;
        // With a body, the hand goes in the body's frame, from the heading and head of this frame's Move, so it never
        // trails the body (world-model.md 8.2; locomotion L3).
        let payload = match body {
            Some(f) => match body_pose(f, &h) {
                Some(bp) => Input::BodyHand { hand, poses: vec![BodyHandPose { fingers, ..bp }], hold: 0 }.encode(),
                None => {
                    out.out_of_reach += 1;
                    continue;
                }
            },
            None => Input::Hand { hand, poses: vec![pose], hold: 0 }.encode(),
        };
        let entry = chain.entry(domain, p, Class::Input, payload);
        match chain.submit(agree, entry) {
            Ok(_) => {
                out.took += 1;
                grasp.fingers_sent[i] = signed_fingers;
            }
            Err(_) => {
                out.refused += 1;
                continue;
            }
        }
        let was = std::mem::replace(&mut grasp.sent[i], pose.engaged);
        match (was, pose.engaged) {
            (false, true) => {
                out.closes[i] += 1;
                if let Some(object) = world.pick(chain.me(), hand, pose.pos, p) {
                    match send_input(chain, agree, domain, p, &Input::Grab { object, hand: Some(hand) }) {
                        Some(id) => {
                            grasp.grabbed[i] = Some(object);
                            // Taken from the other hand: that hand's open no longer releases it.
                            if grasp.grabbed[1 - i] == Some(object) {
                                grasp.grabbed[1 - i] = None;
                            }
                            out.grabs.push((i, id));
                        }
                        None => out.refused += 1,
                    }
                }
            }
            (true, false) => {
                out.opens[i] += 1;
                // The other hand, if it is closed now and stays so this tick (its sample closed and its last edge a
                // close), at its world pose: the hand a two-hand hold passes to.
                let other_side = if i == 0 { Hand::Right } else { Hand::Left };
                let other = view
                    .objects
                    .having(pe_seams::ViewHas::HAND)
                    .into_iter()
                    .find(|o| o.hand_of == Some((chain.me(), other_side)))
                    .map(|o| o.id)
                    .zip(
                        grasp.sent[1 - i]
                            .then(|| feed.hand_at(other_side, at))
                            .flatten()
                            .filter(|o| o.closed)
                            .and_then(|o| world_pose(&view.local_rig, &o)),
                    );
                let mut held = world.held(hand, p);
                held.extend(grasp.grabbed[i].take());
                // What the other hand last grabbed stays with it: pe-world's `Release` ends the member's claim whichever
                // hand holds it, and the present world may not show the pass between hands yet (@design-reviewer's
                // Medium on 82644261).
                held.retain(|o| grasp.grabbed[1 - i] != Some(*o));
                held.sort();
                held.dedup();
                for object in held {
                    if let Some((other, at_other)) = &other
                        && world.pick(chain.me(), *other, at_other.pos, p) == Some(object)
                    {
                        match send_input(chain, agree, domain, p, &Input::Grab { object, hand: Some(*other) }) {
                            Some(id) => {
                                grasp.grabbed[1 - i] = Some(object);
                                out.grabs.push((1 - i, id));
                                out.handovers[i] += 1;
                                continue;
                            }
                            // Refused here (agreement didn't take the entry): it leaves as a release would, below.
                            // A grab agreement takes but the world later refuses (out of reach at the agreed frame)
                            // sends nothing more: the claim stays on the open hand until its lease lapses, and the
                            // object then drops with no throw's velocity (@design-reviewer's L2 on adac6a4d; a throw
                            // on that refusal is for after the 11-27 kit).
                            None => out.refused += 1,
                        }
                    }
                    // A throw where the hand's velocity at the real opening is known and finite (world-model.md 8.1):
                    // the grasp goes in at the stamp, after the opening, on a hand that may already be slowing, so
                    // the object takes the velocity it had with the hand when the player opened it. Else a release.
                    let throw = throw_at(feed, side, view, hand, object, now, before);
                    let input = match throw {
                        Some((linear, angular, _)) => Input::Throw { object, linear, angular },
                        None => Input::Release { object },
                    };
                    match send_input(chain, agree, domain, p, &input) {
                        Some(id) => {
                            out.releases[i] += 1;
                            out.released.push((id, object));
                            if let Some((linear, angular, peak)) = throw {
                                out.throws[i] += 1;
                                out.thrown.push(ThrowSent { hand: i, object, linear, angular, peak });
                            }
                        }
                        None => out.refused += 1,
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// What [`submit_hand_mode`] sent: `HandMode` entries agreement took, and those it refused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModesSent {
    pub took: u32,
    pub refused: u32,
}

/// Sends `HandMode { hand, mode }` at stamp `p` for each of this member's hands in `view` (the pull-ahead plan's 1.10,
/// [`crate::handfeel`]); pe-world takes it from the hand's owner only. A hand not in the view yet gets nothing.
pub fn submit_hand_mode(
    chain: &mut Chain,
    view: &FrameView,
    mode: u8,
    p: Frame,
    domain: DomainId,
    agree: &mut dyn Agreement,
) -> ModesSent {
    let mut out = ModesSent::default();
    for side in [Hand::Left, Hand::Right] {
        let Some(hand) = view
            .objects
            .having(pe_seams::ViewHas::HAND)
            .into_iter()
            .find(|o| o.hand_of == Some((chain.me(), side)))
            .map(|o| o.id)
        else {
            continue;
        };
        match send_input(chain, agree, domain, p, &Input::HandMode { hand, mode }) {
            Some(_) => out.took += 1,
            None => out.refused += 1,
        }
    }
    out
}

/// (Domain browser M2, B3) Sends `Release { object }` at stamp `p`: what this member holds, let go as it travels to
/// another domain. `None` if agreement didn't take it.
pub fn release(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    object: ObjectId,
) -> Option<EntryRef> {
    send_input(chain, agree, domain, p, &Input::Release { object })
}

/// (Domain browser M2, B3) Sends `Away { body }` at stamp `p`: this member is present in another domain now, so its
/// body here shows idle and lets go of what its hands hold (world-model.md 8.2), until its next `Move`, `Hand` or
/// `BodyHand`. `None` if agreement didn't take it.
pub fn away(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    body: ObjectId,
) -> Option<EntryRef> {
    send_input(chain, agree, domain, p, &Input::Away { body })
}

/// Sends this player's arrival at stamp `p` (world-model.md 8.2a). Its entry's id if agreement took it.
pub fn arrive(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    arrive: pe_world::arrive::Arrive,
) -> Option<EntryRef> {
    send_input(chain, agree, domain, p, &Input::Arrive(arrive))
}

/// (The Private item) Sends `Invite { key }` (`on`) or `Uninvite { key }` at stamp `p`: the world applies it only from
/// an admin. `None` if agreement didn't take it.
pub fn invite(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    key: MemberKey,
    on: bool,
) -> Option<EntryRef> {
    let input = if on { Input::Invite { key } } else { Input::Uninvite { key } };
    send_input(chain, agree, domain, p, &input)
}

/// (Regions) Signs that everything `maker` made goes, in the whole domain (world-model.md 7.8b): the world applies it only from an
/// admin. Its entry's id if agreement took it.
pub fn clear(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    maker: MemberKey,
) -> Option<EntryRef> {
    send_input(chain, agree, domain, p, &Input::Clear { maker })
}

/// (Regions, step 3d) Sends what this member knows of the end of `who` that `began` then. Its entry's id if agreement took it.
pub fn gone(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    (who, began): (MemberKey, Frame),
    parted: &pe_seams::Parted,
) -> Option<EntryRef> {
    send_input(chain, agree, domain, p, &Input::Gone(pe_world::presence::Gone::of(who, began, parted)))
}

/// (Regions, step 4) Signs an admin's answer about two histories ([`crate::joining`]). Its entry's id if agreement took it.
pub fn agrees(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    a: pe_world::agreed::Agrees,
) -> Option<EntryRef> {
    send_input(chain, agree, domain, p, &Input::Agrees(a))
}

/// (Regions, step 4) Signs an edit that this machine worked out itself. Its entry's id if agreement took it.
pub fn edits(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    tx: &pe_world::edit::Transaction,
) -> Option<EntryRef> {
    let entry = chain.entry(domain, p, Class::Edit, tx.encode());
    chain.submit(agree, entry).ok().map(|signed| signed.id())
}

/// (Regions, step 4) Signs a portion of a place that is put back: the edit that brings it, and right behind it the call that takes
/// it out everywhere else (world-model.md 7.8c). The edit; or, if agreement didn't take the call behind it, that call. Without the edit
/// there is none.
pub fn brings(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    portion: pe_world::back::Portion,
) -> Result<EntryRef, Option<pe_world::called::Calls>> {
    let by = edits(chain, agree, domain, p, &portion.edit).ok_or(None)?;
    let c = pe_world::called::Calls { by, cells: portion.cells, ids: portion.ids };
    calls(chain, agree, domain, p, &c).map(|_| by).ok_or(Some(c))
}

/// (Regions, step 4) Signs a call whose edit is signed already.
pub fn calls(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    c: &pe_world::called::Calls,
) -> Option<EntryRef> {
    send_input(chain, agree, domain, p, &Input::Calls(c.clone()))
}

/// (Regions, step R) Signs that what `reader` refers to is nowhere, or that it is here after all (world-model.md 3.5c).
pub fn looked(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    looked: pe_world::sought::Looked,
) -> Option<EntryRef> {
    send_input(chain, agree, domain, p, &Input::Looked(looked))
}

/// Sends the player's own value of a per-player field (logic.md 7.4). Its entry's id if agreement took it.
pub fn publish(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    at: pe_replica::local_values::Field,
    value: Vec<u8>,
) -> Option<EntryRef> {
    let input = Input::Publish { object: at.object, component: at.component, field: at.field, value };
    send_input(chain, agree, domain, p, &input)
}

/// Says that this player is in `centres` from stamp `p` on, by a jump if `jumps` (world-model.md 3.5b). Its entry's id if
/// agreement took it.
pub fn present(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    centres: pe_seams::presence::Centres,
    jumps: bool,
) -> Option<EntryRef> {
    send_input(chain, agree, domain, p, &Input::Present { centres, jumps, angle: None })
}

/// Says that this player's part ends with their statement `until` (world-model.md 3.5b); `gives_up`: since the others wait for them alone. Its entry's id if agreement took it.
pub fn part_ends(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    (until, gives_up): (u64, bool),
) -> Option<EntryRef> {
    send_input(chain, agree, domain, p, &Input::Parts { until, gives_up })
}

/// Says that this player goes on from stamp `p` with the others' part (world-model.md 3.5b). Its entry's id if agreement took it.
pub fn goes_on(chain: &mut Chain, agree: &mut dyn Agreement, domain: DomainId, p: Frame) -> Option<EntryRef> {
    send_input(chain, agree, domain, p, &Input::GoesOn)
}

/// Says whether anything settles for this player (world-model.md 3.5f). Its entry's id if agreement took it.
pub fn stands(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    what: pe_world::stands::Stands,
) -> Option<EntryRef> {
    send_input(chain, agree, domain, p, &Input::Stands(what))
}

/// Signs `edit`, which puts things where this player has them (`regions/101`, [`pe_seams::Walks::to_put_right`]). Its entry's id if agreement took it.
pub fn puts_right(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    edit: &pe_world::edit::Transaction,
) -> Option<EntryRef> {
    let entry = chain.entry(domain, p, Class::Edit, edit.encode());
    chain.submit(agree, entry).ok().map(|signed| signed.id())
}

/// Says which cells this player is linked to from stamp `p` on, in order (world-model.md 3.5b). Its entry's id if agreement took it.
pub fn link(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    cells: Vec<pe_seams::CellKey>,
) -> Option<EntryRef> {
    send_input(chain, agree, domain, p, &Input::Linked { cells })
}

/// Says that these places began without their real state from stamp `p` on (world-model.md 3.5b). Its entry's id if agreement
/// took it.
pub fn started(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    starts: Vec<pe_world::presence::Start>,
) -> Option<EntryRef> {
    send_input(chain, agree, domain, p, &Input::Started(pe_world::presence::Started::From(starts)))
}

/// Says that this player has the real state of a cell that was used without it ([`pe_world::presence::Started::Here`]; world-model.md 3.5b). Its entry's id if agreement took it.
pub fn has_real(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    what: pe_world::presence::Started,
) -> Option<EntryRef> {
    send_input(chain, agree, domain, p, &Input::Started(what))
}

/// (A1) Sends `SetName { body, name }` at stamp `p`: this player's body goes by `name` (world-model.md 8.2). `None` if
/// agreement didn't take it.
pub fn set_name(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    body: ObjectId,
    name: &str,
) -> Option<EntryRef> {
    send_input(chain, agree, domain, p, &Input::SetName { body, name: name.as_bytes().to_vec() })
}

/// Submits `input` at stamp `p` on this member's chain: its entry's id if agreement took it.
fn send_input(
    chain: &mut Chain,
    agree: &mut dyn Agreement,
    domain: DomainId,
    p: Frame,
    input: &Input,
) -> Option<EntryRef> {
    let entry = chain.entry(domain, p, Class::Input, input.encode());
    chain.submit(agree, entry).ok().map(|signed| signed.id())
}

/// What a `Throw` of `object` from `hand` carries, measured at the real present `now` (world-model.md 8.1): the
/// object's velocity with the hand, the hand's linear velocity plus its spin × the offset from the hand to the object,
/// and the hand's spin, in the world frame; and the fastest the object moved over
/// [`THROW_PEAK_WINDOW`] up to `now`, for the log. `None` without the hand's velocities, without both poses in the
/// view, or with a value not finite: then a plain `Release` goes (a refused throw would leave the claim to lapse).
fn throw_at(
    feed: &dyn HandFeed,
    side: Hand,
    view: &FrameView,
    hand: ObjectId,
    object: ObjectId,
    now: HostTime,
    before: Option<(HostTime, RigTransform)>,
) -> Option<([f32; 3], [f32; 3], f32)> {
    // To the object's origin, as the view gives it: its centre of mass for M1's balls. A compound whose centre of mass
    // is off its origin is measured there until pe-app reads the centre (app.md 3, step 2).
    let r = offset_vec(view.object(object)?.pos - view.object(hand)?.pos);
    let rig = &view.local_rig;
    let at = |t: HostTime| -> Option<([f32; 3], [f32; 3])> {
        let h = feed.hand_at(side, t)?;
        // The rig carries the hand (locomotion L3): its own motion at the hand, walking and a smooth turn's swing, is
        // part of the throw. Not the body's velocity: in room scale the body follows the head while the rig stands
        // still, and the tracked hand's velocity already holds that step (@design-reviewer's M1).
        let carried = rig_velocity_at(before, view, h.pose.position);
        let (v, w) = (h.linear_velocity?, h.angular_velocity.unwrap_or([0.0; 3]));
        let v = rotate(rig.rotation, v.map(|c| c * rig.scale));
        let w = rotate(rig.rotation, w);
        let [rx, ry, rz] = r;
        let spin = [w[1] * rz - w[2] * ry, w[2] * rx - w[0] * rz, w[0] * ry - w[1] * rx];
        Some(([v[0] + spin[0] + carried[0], v[1] + spin[1] + carried[1], v[2] + spin[2] + carried[2]], w))
    };
    let (linear, angular) = at(now)?;
    if !linear.iter().chain(&angular).all(|c| c.is_finite()) {
        return None;
    }
    let speed = |v: [f32; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    // A desktop hand's throw has a top speed (the user's ruling, 2026-11-28): a mouse flick moves the hand hundreds of
    // m/s. VR hands stay uncapped (the 11-26 ruling). The cap goes into the `Throw` itself, so every member applies
    // the same velocity. A desktop hand has no spin (pe-render's desktop hand gives none), so only the speed is capped.
    let linear = match feed.hand_at(side, now).map(|h| h.source) {
        Some(HandSource::Desktop) => cap_speed(linear, DESKTOP_THROW_CAP),
        _ => linear,
    };
    let window = i64::try_from(THROW_PEAK_WINDOW.as_nanos()).unwrap_or(i64::MAX);
    let peak = (0..=5)
        .filter_map(|k| at(HostTime(now.0 - window * k / 5)))
        .map(|(v, _)| speed(v))
        .filter(|s| s.is_finite())
        .fold(0.0, f32::max);
    Some((linear, angular, peak))
}

/// The top speed of a desktop hand's throw, m/s (@coordinator-opus's value, about a strong human throw; the user's
/// ruling 2026-11-28: desktop hands only, VR uncapped).
pub const DESKTOP_THROW_CAP: f32 = 30.0;

/// `v` with its length clamped to `cap`, in the same direction.
fn cap_speed(v: [f32; 3], cap: f32) -> [f32; 3] {
    let s = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if s > cap { v.map(|c| c * (cap / s)) } else { v }
}

/// Views further apart than this, s, give no rig velocity for a throw: a gap, not a frame's motion.
const RIG_GAP_S: f64 = 0.1;
/// A rig faster than this at the hand, m/s [I], is a correction between the two views, not a motion a throw carries:
/// a walk (5 m/s) with a jump or fall and a turn's swing stay below it.
const RIG_THROW_CAP: f64 = 15.0;

/// The velocity the rig gives a point `p` of the rig frame (a tracked hand) between the view before (`before`, its
/// time and rig) and `view`, in the world (locomotion L3's throws): zero without the view before, across a gap, or
/// faster than [`RIG_THROW_CAP`].
fn rig_velocity_at(before: Option<(HostTime, RigTransform)>, view: &FrameView, p: [f32; 3]) -> [f32; 3] {
    let Some((t0, r0)) = before else { return [0.0; 3] };
    let dt = view.sim_time.secs_since(t0);
    if !(dt > 0.0 && dt <= RIG_GAP_S) {
        return [0.0; 3];
    }
    let (Some(p1), Some(p0)) = (rig_point(&view.local_rig, p), rig_point(&r0, p)) else { return [0.0; 3] };
    let d = (p1 - p0).0.map(|c| c / dt);
    if d.iter().map(|c| c * c).sum::<f64>().sqrt() > RIG_THROW_CAP {
        return [0.0; 3];
    }
    d.map(|c| c as f32)
}

/// Where `rig` puts the rig-frame point `p` in the world.
fn rig_point(rig: &RigTransform, p: [f32; 3]) -> Option<Pos> {
    let q = rotate(rig.rotation, p.map(|c| c * rig.scale));
    rig.pos.checked_add(Offset(q.map(f64::from))).ok()
}

/// `d` as single-precision metres (offsets inside a held object's reach are small).
fn offset_vec(d: pe_seams::Offset) -> [f32; 3] {
    d.0.map(|c| c as f32)
}

/// The Hamilton product `a b` of two quaternions in OpenXR's order, (x, y, z, w).
fn mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let [ax, ay, az, aw] = a;
    let [bx, by, bz, bw] = b;
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

/// `v` rotated by the unit quaternion `q`.
pub(crate) fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let r = mul(mul(q, [v[0], v[1], v[2], 0.0]), [-q[0], -q[1], -q[2], q[3]]);
    [r[0], r[1], r[2]]
}

fn normalized(q: [f32; 4]) -> Option<[f32; 4]> {
    let n = q.iter().map(|v| v * v).sum::<f32>().sqrt();
    (n.is_finite() && n > 1e-6).then(|| q.map(|v| v / n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::{HandSource, Pos, RigPose};

    /// The sent head trails the real one by 5 mm at most: a sway of 8 mm across sends one place from wherever in it the
    /// head was caught, and a lean of 6 cm/s, or one ten times slower, moves it by no more than the head moves a sample,
    /// with no jerk at the start, and arrives. A jump of the head arrives too. Nothing else of the sample is held.
    #[test]
    fn a_swaying_head_is_held_and_a_lean_moves_it_smoothly() {
        let head = |x: f32, jumps: u32| MoveSample {
            stick: [0, 0],
            stick_yaw: 0,
            heading: 7,
            jumps,
            head_pos: [x, 1.6, 0.0],
            head_rot: [0.0, 0.0, 0.0, 1.0],
            tracked: true,
        };
        assert_eq!(steadied(head(0.3, 0), None), head(0.3, 0), "the first goes as it is");
        for caught in [-0.004f32, 0.0, 0.004] {
            let mut last = head(caught, 0);
            let mut places = Vec::new();
            for k in 0..600u32 {
                // Every swing the same samples: with others, a peak a hair farther out moves the place by nanometres.
                let sway = 0.004 * ((k % 126) as f32 * 0.05).sin();
                last = steadied(head(sway, k), Some(&last));
                assert_eq!(last.jumps, k, "the presses as they came");
                places.push(last.head_pos[0]);
            }
            let settled = &places[200..];
            assert!(settled.iter().all(|x| *x == settled[0]), "caught at {caught}: one place after a swing");
        }
        for speed in [0.06f32, 0.006] {
            let by = speed / 60.0;
            let mut last = head(0.0, 0);
            for k in 1..=600 {
                let real = by * k as f32;
                let now = steadied(head(real, 0), Some(&last));
                let step = now.head_pos[0] - last.head_pos[0];
                assert!((-1.0e-6..=by + 1.0e-6).contains(&step), "{speed} m/s, sample {k}: a step of {step} m");
                assert!((real - now.head_pos[0]).abs() <= HEAD_SLACK + 1.0e-6, "{speed} m/s, sample {k}");
                last = now;
            }
        }
        let far = steadied(head(1.0, 0), Some(&head(0.0, 0)));
        assert!((far.head_pos[0] - 0.995).abs() < 1.0e-6, "{far:?}");
    }

    fn sample(position: [f32; 3], orientation: [f32; 4]) -> HandInput {
        HandInput {
            hand: Hand::Right,
            source: HandSource::Tracked,
            sampled_at: HostTime(0),
            tracked: true,
            pose: RigPose { position, orientation },
            linear_velocity: None,
            angular_velocity: None,
            grip: 1.5,
            closed: true,
            discontinuity: 0,
            fingers: None,
        }
    }

    /// The sending rule for fingers (world-model.md 8.1, "Fingers"): a set when the quantised bends differ from the
    /// last one signed (the first always), nothing while unchanged, while a tracked hand's joints are missing or while
    /// it has lost tracking (its set holds, as its pose does), the empty set when the hand becomes a controller or the
    /// desktop hand, and nothing after that.
    #[test]
    fn a_finger_set_is_signed_when_it_changes_and_ends_when_tracking_does() {
        use pe_world::fingers::{FINGERS_END, quantise};
        let with = |b: Option<[f32; 15]>| HandInput { fingers: b, ..sample([0.0; 3], [0.0, 0.0, 0.0, 1.0]) };
        let open = [0.1f32; 15];
        let q = open.map(quantise);
        // The first set always goes; the same quantised set again doesn't; a sub-step change doesn't either.
        assert_eq!(finger_set(&with(Some(open)), None), (Some(q), Some(q)));
        assert_eq!(finger_set(&with(Some(open)), Some(q)), (None, Some(q)));
        assert_eq!(finger_set(&with(Some(open.map(|v| v + 0.001))), Some(q)), (None, Some(q)));
        // A step's change goes.
        let mut bent = open;
        bent[4] = 1.2;
        assert_eq!(finger_set(&with(Some(bent)), Some(q)), (Some(bent.map(quantise)), Some(bent.map(quantise))));
        // Joints missing for a frame: nothing, the set holds.
        assert_eq!(finger_set(&with(None), Some(q)), (None, Some(q)));
        // Tracking lost: nothing, the set holds (even with stale bends in the sample).
        let lost = HandInput { tracked: false, ..with(Some(bent)) };
        assert_eq!(finger_set(&lost, Some(q)), (None, Some(q)));
        // A controller or the desktop hand: the empty set once, then nothing.
        let pad = HandInput { source: HandSource::Controller, ..with(None) };
        assert_eq!(finger_set(&pad, Some(q)), (Some(FINGERS_END), None));
        assert_eq!(finger_set(&pad, None), (None, None));
        let desk = HandInput { source: HandSource::Desktop, ..with(None) };
        assert_eq!(finger_set(&desk, Some(q)), (Some(FINGERS_END), None));
        // After the empty set, the next tracked set goes whatever it is.
        assert_eq!(finger_set(&with(Some(open)), None), (Some(q), Some(q)));
    }

    /// One right-hand sample, whatever is asked.
    struct OneHand(HandInput);
    impl HandFeed for OneHand {
        fn hand_at(&self, hand: Hand, _: HostTime) -> Option<HandInput> {
            (hand == Hand::Right).then_some(self.0)
        }
    }

    struct NoGrasps;
    impl Grasps for NoGrasps {
        fn pick(&self, _: MemberKey, _: ObjectId, _: Pos, _: Frame) -> Option<ObjectId> {
            None
        }
        fn held(&self, _: ObjectId, _: Frame) -> Vec<ObjectId> {
            Vec::new()
        }
    }

    /// Recorded fingers through `submit_hands` (world-model.md 8.1, "Fingers"; @coordinator-opus's ruling on
    /// @fable-reviewer's F1): a tracked hand that loses tracking sends nothing, so its fingers hold as its pose does,
    /// and comes back without a new set while its bends are unchanged; a controller picked up sends the empty set
    /// once, then plain entries.
    #[test]
    fn through_submit_hands_lost_tracking_holds_the_fingers_and_a_controller_ends_them() {
        use pe_seams::EntrySource;
        use pe_world::fingers::{FINGERS_END, quantise};
        let me = MemberKey([3; 32]);
        let mut view = throw_view(0, 0.0);
        view.objects.edit(ObjectId::from_u128(1), |o| o.hand_of = Some((me, Hand::Right)));
        let mut chain = Chain::new(LineId::origin(), me, [9; 32]);
        let mut grasp = Grasp::default();
        let mut agree = crate::standin::SoloAgreement::new(LineId::origin());
        let bends = [0.4f32; 15];
        let tracked = HandInput { fingers: Some(bends), ..sample([0.0, 1.0, -0.4], [0.0, 0.0, 0.0, 1.0]) };
        let lost = HandInput { tracked: false, fingers: None, ..tracked };
        let pad = HandInput { source: HandSource::Controller, fingers: None, ..tracked };
        let mut send = |f: u64, h: HandInput| {
            let t = HostTime::from_millis(f as i64 * 16);
            let p = Frame(f);
            submit_hands(
                &mut chain,
                &mut grasp,
                &OneHand(h),
                &NoGrasps,
                &view,
                t,
                t,
                p,
                DomainId(0),
                &mut agree,
                false,
                None,
                None,
            );
            agree
                .entries_at(p)
                .unwrap()
                .iter()
                .filter_map(|e| match Input::decode(&e.entry.payload)? {
                    Input::Hand { poses, .. } => Some(poses[0].fingers),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let q = bends.map(quantise);
        assert_eq!(send(1, tracked), [Some(q)], "the first tracked pose carries a set");
        assert_eq!(send(2, tracked), [None], "unchanged: a plain pose");
        assert_eq!(send(3, lost), [], "tracking lost: nothing is sent, so the fingers hold with the pose");
        assert_eq!(send(4, lost), []);
        assert_eq!(send(5, tracked), [None], "back, unchanged: still the set signed at 1");
        assert_eq!(send(6, pad), [Some(FINGERS_END)], "a controller picked up: the empty set once");
        assert_eq!(send(7, pad), [None], "then plain entries");
        assert_eq!(send(8, tracked), [Some(q)], "tracked again after the empty set: a set");
    }

    /// A view at `ms` with the rig at `x` along +X, holding a hand and an object at the same place (so no spin term).
    fn throw_view(ms: i64, x: f64) -> FrameView {
        let at = Pos::ORIGIN.checked_add(Offset([x, 1.0, -0.4])).unwrap();
        let obj = |n: u128| pe_seams::ViewObject {
            id: ObjectId::from_u128(n),
            class: pe_seams::ObjectClass::World,
            pos: at,
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
            linear_velocity: [0.0; 3],
            angular_velocity: [0.0; 3],
            shape: None,
            light: None,
            sound: None,
            drawn: None,
            face: None,
            file: None,
            radius: 0.1,
            hand_of: None,
            body_of: None,
            held_by: None,
            grip: None,
            fingers: None,
            flags: pe_seams::ViewFlags::default(),
            version: None,
        };
        FrameView {
            frame: Frame(ms as u64),
            domain: DomainId(0),
            sim_time: HostTime::from_millis(ms),
            final_frame: None,
            health: pe_seams::Health::Agreed,
            local_rig: RigTransform {
                pos: Pos::ORIGIN.checked_add(Offset([x, 0.0, 0.0])).unwrap(),
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: 1.0,
            },
            objects: vec![obj(1), obj(2)].into(),
            effects: vec![],
            retracted: vec![],
            counters: pe_seams::ViewCounters::default(),
            changes: vec![],
            activations: vec![],
            activations_retracted: vec![],
            hits: vec![],
            hits_from: None,
            unlisted_corrections: None,
            heads: vec![],
            places: None,
        }
    }

    /// A hand of `source` moving at `v` in the rig frame.
    struct MovingFrom(HandSource, [f32; 3]);
    impl HandFeed for MovingFrom {
        fn hand_at(&self, hand: Hand, at: HostTime) -> Option<HandInput> {
            let mut h = Moving(self.1).hand_at(hand, at)?;
            h.source = self.0;
            Some(h)
        }
    }

    /// The user's ruling (2026-11-28): a desktop hand's throw leaves at [`DESKTOP_THROW_CAP`] at most, in the direction
    /// it was flung; a VR hand's throw is never capped (the 11-26 ruling), tracked or on a controller; a slow desktop
    /// throw is untouched.
    #[test]
    fn a_desktop_throw_is_capped_at_its_top_speed_and_a_vr_throw_is_not() {
        let (hand, object) = (ObjectId::from_u128(1), ObjectId::from_u128(2));
        let now = HostTime::from_millis(40);
        let speed = |v: [f32; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        let flick = [120.0, 90.0, 0.0];
        let feed = MovingFrom(HandSource::Desktop, flick);
        let (linear, _, peak) = throw_at(&feed, Hand::Right, &throw_view(33, 0.0), hand, object, now, None).unwrap();
        assert!((speed(linear) - DESKTOP_THROW_CAP).abs() < 1e-4, "capped: {linear:?}");
        assert!((linear[0] / linear[1] - 120.0 / 90.0).abs() < 1e-5 && linear[2] == 0.0, "same direction: {linear:?}");
        assert!((peak - 150.0).abs() < 1e-3, "the log's peak is the hand's own: {peak}");
        for source in [HandSource::Tracked, HandSource::Controller] {
            let feed = MovingFrom(source, [0.0, 0.0, -60.0]);
            let (linear, _, _) = throw_at(&feed, Hand::Right, &throw_view(33, 0.0), hand, object, now, None).unwrap();
            assert_eq!(linear, [0.0, 0.0, -60.0], "{source:?} uncapped");
        }
        let feed = MovingFrom(HandSource::Desktop, [0.0, 3.0, -4.0]);
        let (linear, _, _) = throw_at(&feed, Hand::Right, &throw_view(33, 0.0), hand, object, now, None).unwrap();
        assert_eq!(linear, [0.0, 3.0, -4.0], "under the cap: untouched");
    }

    /// A desktop hand's pose moves at [`DESKTOP_THROW_CAP`] at most towards its sample, and starts over at the sample
    /// after a gap or a new discontinuity (a jump that isn't motion).
    #[test]
    fn a_desktop_hand_is_paced_at_its_top_speed_and_starts_over_after_a_gap_or_a_jump() {
        let ms = HostTime::from_millis;
        let at = |p: [f32; 3], discontinuity: u32| {
            let mut h = sample(p, [0.0, 0.0, 0.0, 1.0]);
            (h.source, h.discontinuity) = (HandSource::Desktop, discontinuity);
            h
        };
        let mut paced = None;
        assert_eq!(pace_desktop(&mut paced, ms(0), &at([0.0; 3], 0)), [0.0; 3], "the first sample as it is");
        // 100 ms later the cursor is 15 m on (150 m/s): the hand goes 3 m (30 m/s).
        let p = pace_desktop(&mut paced, ms(100), &at([15.0, 0.0, 0.0], 0));
        assert!((p[0] - 3.0).abs() < 1e-4 && p[1] == 0.0 && p[2] == 0.0, "{p:?}");
        // It catches the cursor up at the cap, and then follows it exactly.
        let p = pace_desktop(&mut paced, ms(300), &at([15.0, 0.0, 0.0], 0));
        assert!((p[0] - 9.0).abs() < 1e-4, "6 m more in 200 ms: {p:?}");
        let p = pace_desktop(&mut paced, ms(500), &at([15.0, 0.0, 0.0], 0));
        assert!((p[0] - 15.0).abs() < 1e-4, "caught up: {p:?}");
        let p = pace_desktop(&mut paced, ms(516), &at([15.2, 0.0, 0.0], 0));
        assert!((p[0] - 15.2).abs() < 1e-4, "slower than the cap: followed: {p:?}");
        // A jump flagged as one (a new discontinuity), or after a gap: taken at once.
        let p = pace_desktop(&mut paced, ms(532), &at([-40.0, 0.0, 0.0], 1));
        assert_eq!(p, [-40.0, 0.0, 0.0], "a discontinuity");
        let p = pace_desktop(&mut paced, ms(1_000), &at([40.0, 0.0, 0.0], 1));
        assert_eq!(p, [40.0, 0.0, 0.0], "a gap of 468 ms");
    }

    /// A right hand moving at `v` in the rig frame.
    struct Moving([f32; 3]);
    impl HandFeed for Moving {
        fn hand_at(&self, hand: Hand, at: HostTime) -> Option<HandInput> {
            let mut h = sample([0.0, 1.0, -0.4], [0.0, 0.0, 0.0, 1.0]);
            h.hand = hand;
            h.sampled_at = at;
            h.linear_velocity = Some(self.0);
            h.angular_velocity = Some([0.0; 3]);
            Some(h)
        }
    }

    /// @design-reviewer's M1 on L3: in room scale the rig stands still while the body follows the head, so a throw made
    /// stepping forward at 1 m/s carries the step once (from the tracked hand), never the body's velocity on top. A rig
    /// walking at 3 m/s with the hand still in it gives the object the walk, and two views far apart give nothing.
    #[test]
    fn a_throw_carries_the_rig_s_motion_once() {
        let (hand, object) = (ObjectId::from_u128(1), ObjectId::from_u128(2));
        let now = HostTime::from_millis(40);
        let step = Moving([0.0, 0.0, -1.0]);
        let still_rig = Some((HostTime::from_millis(16), throw_view(16, 0.0).local_rig));
        let (linear, _, _) = throw_at(&step, Hand::Right, &throw_view(33, 0.0), hand, object, now, still_rig).unwrap();
        assert!((linear[2] + 1.0).abs() < 1e-5 && linear[0].abs() < 1e-5, "the step once: {linear:?}");
        let walked = Some((HostTime::from_millis(16), throw_view(16, 0.0).local_rig));
        let still = Moving([0.0; 3]);
        let (linear, _, _) = throw_at(&still, Hand::Right, &throw_view(33, 0.051), hand, object, now, walked).unwrap();
        assert!((linear[0] - 3.0).abs() < 0.01 && linear[2].abs() < 1e-5, "the walk: {linear:?}");
        let gap = Some((HostTime::from_millis(-500), throw_view(0, -1.0).local_rig));
        let (linear, _, _) = throw_at(&still, Hand::Right, &throw_view(33, 0.0), hand, object, now, gap).unwrap();
        assert_eq!(linear, [0.0; 3], "a gap carries nothing");
    }

    /// A rig turned 90 degrees about +Y, scaled 2 and placed at (10, 0, 0): a hand 1 m ahead (-Z) of the player is 2 m
    /// along -X in the world, and its rotation turns with the rig.
    #[test]
    fn a_pose_goes_through_the_rig() {
        let half = std::f32::consts::FRAC_1_SQRT_2;
        let rig = RigTransform {
            pos: Pos::ORIGIN.checked_add(Offset([10.0, 0.0, 0.0])).expect("in range"),
            rotation: [0.0, half, 0.0, half],
            scale: 2.0,
        };
        let pose = world_pose(&rig, &sample([0.0, 1.0, -1.0], [0.0, 0.0, 0.0, 1.0])).expect("a pose");
        let d = pose.pos - rig.pos;
        assert!((d.0[0] + 2.0).abs() < 1e-5 && (d.0[1] - 2.0).abs() < 1e-5 && d.0[2].abs() < 1e-5, "{d:?}");
        assert!(pose.rot.iter().zip(rig.rotation).all(|(a, b)| (a - b).abs() < 1e-6), "{:?}", pose.rot);
        assert_eq!((pose.grip, pose.engaged), (1.0, true), "the grip clamps, and the grasp engages");
        assert!(world_pose(&rig, &sample([0.0; 3], [0.0; 4])).is_none(), "no rotation, no pose");
    }

    /// The chain: seq from 1, the nonce only on the first entry, and each later entry naming the one before.
    #[test]
    fn a_chain_numbers_its_entries_and_links_them() {
        let me = MemberKey([3; 32]);
        let mut c = Chain::new(LineId::origin(), me, [9; 32]);
        let first = c.entry(DomainId(0), Frame(4), Class::Input, vec![1]);
        assert_eq!((first.seq, first.prev, first.nonce), (1, None, Some([9; 32])));
        assert_eq!(first.chain, ChainId::new(LineId::origin(), me, [9; 32]));
        let signed = SignedEntry { entry: first, sig: pe_seams::Signature([0; 64]) };
        c.took(&signed);
        let second = c.entry(DomainId(0), Frame(5), Class::Input, vec![2]);
        assert_eq!((second.seq, second.prev, second.nonce), (2, Some(signed.id()), None));
    }

    /// (M3 A8, 1c-2) The chain a member goes on on counts from 1 with a nonce of its own, and its entries are stamped above
    /// the closed one's last, even while the lead would hold the stamp there: agreement refuses one at that frame. Red
    /// with the closed chain's last stamp as the floor.
    #[test]
    fn a_following_chain_starts_above_the_closed_one_s_last_stamp() {
        let me = MemberKey([3; 32]);
        let mut c = Chain::new(LineId::origin(), me, [9; 32]);
        assert_eq!(c.following().last_stamp(), None, "nothing stamped yet");
        let first = c.entry(DomainId(0), Frame(40), Class::Input, vec![1]);
        c.took(&SignedEntry { entry: first, sig: pe_seams::Signature([0; 64]) });
        let next = c.following();
        assert_eq!((next.head().1, next.last_stamp()), (0, Some(Frame(41))));
        let e = next.entry(DomainId(0), Frame(41), Class::Input, vec![2]);
        assert_eq!((e.seq, e.prev), (1, None));
        assert_eq!(e.chain, ChainId::new(LineId::origin(), me, e.nonce.expect("a first entry's nonce")));
        assert!(e.chain != c.head().0 && next.following().head().0 != e.chain, "each chain has its own id");
    }

    /// A key's new chain never reuses a chain id (M2 design note 2.2, F4 P5): after a `Leave` and a rejoin, or any
    /// restart in one process, `chain_nonce` gives a nonce no earlier call in the process gave, however close together
    /// the calls (Windows' clock ticks every 100 ns).
    #[test]
    fn every_chain_nonce_in_a_process_is_new() {
        let n: std::collections::BTreeSet<[u8; 32]> = (0..10_000).map(|_| chain_nonce()).collect();
        assert_eq!(n.len(), 10_000, "a chain nonce came twice");
    }
}
