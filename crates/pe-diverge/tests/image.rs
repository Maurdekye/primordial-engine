//! M2 F5 C/D: a joiner's image at a signed frame (divergence.md 4.5c). A donor steps a pushed 24-ball pit; a joiner
//! asks it for its image at or below a frame, the donor's driver (played here as pe-app does: `Replica::hold_at`, a
//! signature, the heads' nonces) answers with `serve_image`, and the joiner, having checked the offer (pe-app's part,
//! assumed here), accepts it: the parts are pulled under the signed key and imported with `Replica::import_signed`.
//! The joiner then steps on from the signed frame and ends alike. Refusals, a root other than the signed one, and a
//! donor that stops serving partway end the fetch as pe-app's joiner expects. Real replicas (pe-replica over
//! pe-world), no agreement: F6 has no final cut.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_diverge::msg::Msg;
use pe_diverge::{Config, Diverge, ImageEvent, ImageRefusal, LostWhy};
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    ChainHead, ChainId, Class, DomainId, EntrySource, Frame, FrameClock, Hash, HoldAt, HostTime, ImportError, LineId,
    LinkStats, MemberKey, ObjectId, Offset, Outgoing, Pos, Replica, SignedEntry,
};
use pe_sim::Transform;
use pe_world::components::{Collider, RigidBody, body_kind, shape_kind};
use pe_world::preset::{Preset, Session, m1_session};
use pe_world::{BlobStore, GENESIS, Input, World, perm};

const LINE: LineId = LineId(Hash([7; 32]));
const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_000_000_000) };
/// The donor's present when the joiner asks, and the frame it asks at or below.
const PRESENT: u64 = 200;
const ASK: u64 = 190;
const END: u64 = 280;

fn keys() -> TestKeys {
    TestKeys::new(9, 2)
}

#[derive(Default, Clone)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
}

impl Source {
    fn add(&mut self, e: SignedEntry) {
        let at = self.entries.entry(e.entry.stamp).or_default();
        at.push(e);
        at.sort_by_key(|e| (e.entry.chain, e.entry.seq));
    }

    /// An entry arriving late: a change at its stamp, reported at the replica's next advance.
    fn arrive(&mut self, e: SignedEntry) {
        let f = e.entry.stamp;
        self.add(e);
        self.changed = Some(self.changed.map_or(f, |c| c.min(f)));
    }
}

impl EntrySource for Source {
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        Some(self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        self.changed.take()
    }
    fn horizon(&self) -> Option<Frame> {
        Some(Frame(0))
    }
    fn entries_past(&self, heads: &[ChainHead], below: Frame) -> Option<Vec<(ChainId, u64, Frame)>> {
        let mut past: Vec<(ChainId, u64, Frame)> = (self.entries.range(..below))
            .flat_map(|(f, es)| es.iter().map(move |e| (e.entry.chain, e.entry.seq, *f)))
            .filter(|(c, seq, _)| heads.iter().find(|h| h.chain == *c).is_none_or(|h| *seq > h.seq))
            .collect();
        past.sort();
        Some(past)
    }
}

fn world() -> World {
    let keys = keys();
    let session = Session {
        seed: 11,
        origin: Pos::ORIGIN,
        preset: Preset::BallPit { balls: 24 },
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: (0..2).map(|i| (keys.key(i), perm::ADMIN | perm::EDITOR)).collect(),
    };
    m1_session(&session, BlobStore::default()).expect("the pit")
}

/// A push by a third author stamped at `stamp`, which nobody has until it arrives.
fn late_push(world: &World, stamp: u64) -> SignedEntry {
    let ball = (world.store().iter::<RigidBody>())
        .find(|(_, b)| b.kind == body_kind::DYNAMIC)
        .map(|(id, _)| id)
        .expect("a ball");
    let input = Input::Push { object: ball, impulse: [0.0, 1.5, 0.0], at: None };
    let keys = TestKeys::new(9, 3);
    EntryBuilder::on_line(&keys, 2, LINE).next(Class::Input, Frame(stamp), Bytes::from(input.encode()))
}

/// Every 6 frames one of the two members, in turn, pushes a ball.
fn source(world: &World) -> Source {
    let balls: Vec<ObjectId> =
        world.store().iter::<RigidBody>().filter(|(_, b)| b.kind == body_kind::DYNAMIC).map(|(id, _)| id).collect();
    let keys = keys();
    let mut builders: Vec<EntryBuilder> = (0..2).map(|i| EntryBuilder::on_line(&keys, i, LINE)).collect();
    let mut s = Source::default();
    let mut x: u64 = 0x2545_F491_4F6C_DD1D;
    for (n, f) in (6..END + 16).step_by(6).enumerate() {
        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        let ball = balls[(x >> 33) as usize % balls.len()];
        let side = if (x >> 13) & 1 == 0 { 1.0 } else { -1.0 };
        let input = Input::Push { object: ball, impulse: [0.3 * side, 0.4, 0.2], at: None };
        s.add(builders[n % 2].next(Class::Input, Frame(f), Bytes::from(input.encode())));
    }
    s
}

struct Peer {
    key: MemberKey,
    d: Diverge,
    r: ReplicaImpl<PeWorld>,
    s: Source,
    events: Vec<ImageEvent>,
    /// Answers nothing (its link is down) from when this is set.
    silent: bool,
    /// Its parts of physics aren't the signed state's ([`lie`]).
    lies: bool,
}

/// `o`, or where it is a part of physics, one with another step rate: well formed, and not the signed state's.
fn lie(o: Outgoing) -> Outgoing {
    let Ok(Msg::GroupsReply { at, root, part }) = Msg::decode(&o.bytes) else { return o };
    let mut part = part.to_vec();
    // A magic, a version and the length of the world's record, which ends with two rates, an index and a count.
    let end = 12 + u32::from_le_bytes(part[8..12].try_into().expect("four bytes")) as usize;
    part[end - 16] ^= 1;
    let bytes = Msg::GroupsReply { at, root, part: Bytes::from(part) }.encode().expect("as long as it was");
    Outgoing { bytes, ..o }
}

/// The donor (0), stepped to `PRESENT`, and the joiner (1), which steps nothing until its image is in.
fn pair() -> (Peer, Peer) {
    let world = world();
    let s = source(&world);
    let keys = keys();
    let mut peers = (0..2).map(|i| {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.cut_every = 8;
        let r = ReplicaImpl::new(PeWorld::new(world.clone(), DomainId(0)), config).expect("a replica");
        let mut d = Diverge::new(keys.key(i), Config::default());
        d.set_members(&[keys.key(0), keys.key(1)]);
        Peer { key: keys.key(i), d, r, s: s.clone(), events: Vec::new(), silent: false, lies: false }
    });
    let (mut donor, joiner) = (peers.next().expect("donor"), peers.next().expect("joiner"));
    for f in 1..=PRESENT {
        donor.r.advance(Frame(f), &mut donor.s);
    }
    (donor, joiner)
}

/// Each peer's tick, and its repair-lane messages delivered until none is left; image events gathered.
fn deliver(a: &mut Peer, b: &mut Peer, now: HostTime) {
    for _ in 0..256 {
        let mut batch = Vec::new();
        for p in [&mut *a, &mut *b] {
            if p.silent {
                continue;
            }
            for o in p.d.tick(now, &CLOCK, &mut p.r, &mut p.s) {
                batch.push((p.key, if p.lies { lie(o) } else { o }));
            }
            p.events.extend(p.d.image_events());
        }
        if batch.is_empty() {
            return;
        }
        for (from, o) in batch {
            let to = if a.key == o.to { &mut *a } else { &mut *b };
            if to.silent {
                continue;
            }
            let _ = to.d.receive(from, &o.bytes, &mut to.r, &mut to.s, now, &CLOCK);
            to.events.extend(to.d.image_events());
        }
    }
    panic!("the repair lane never went quiet");
}

/// The donor's driver for the ask it surfaced, as pe-app's: `hold_at` and a stand-in signature, each head with a
/// stand-in nonce. Returns what it served.
fn serve(donor: &mut Peer) -> Option<(Frame, Hash, Vec<ChainHead>)> {
    let asked = donor.events.drain(..).find_map(|e| match e {
        ImageEvent::Asked { asker, at_or_below, .. } => Some((asker, at_or_below)),
        _ => None,
    });
    let (asker, at_or_below) = asked.expect("an ask surfaced");
    let held = match Replica::hold_at(&mut donor.r, at_or_below, None, &donor.s) {
        HoldAt::Pending => loop {
            if let Some(done) = Replica::hold_done(&mut donor.r) {
                break done;
            }
            std::thread::sleep(Duration::from_millis(1));
        },
        held => held,
    };
    match held {
        HoldAt::Held(frame, root, heads) => {
            let with = heads.iter().map(|h| (*h, [0; 32])).collect();
            donor.d.serve_image(asker, frame, root, vec![9; 64], with, &mut donor.r);
            Some((frame, root, heads))
        }
        _ => {
            donor.d.refuse_image(asker, ImageRefusal::NotHeld);
            None
        }
    }
}

fn now_at(f: u64) -> HostTime {
    CLOCK.host_time_of(Frame(f))
}

/// The whole path: ask, offer, accept, pull, import at the signed frame; the joiner then steps on and ends alike.
#[test]
fn a_joiner_imports_the_donor_s_image_at_a_signed_frame_and_steps_on_alike() {
    let (mut donor, mut joiner) = pair();
    let now = now_at(PRESENT);
    joiner.d.ask_image(donor.key, LINE, Frame(ASK), None, now);
    deliver(&mut donor, &mut joiner, now);
    let (frame, root, heads) = serve(&mut donor).expect("the donor holds a state at or below the frame asked");
    assert!(frame <= Frame(ASK), "{frame:?}");
    assert_eq!(donor.r.root_of_set(frame, &heads, &donor.s), Ok(root), "the served root is the set's");
    deliver(&mut donor, &mut joiner, now);
    let offered = joiner.events.drain(..).find_map(|e| match e {
        ImageEvent::Offered { donor: d, at } => Some((d, at)),
        _ => None,
    });
    let (from, at) = offered.expect("the offer");
    assert_eq!((from, at.line, at.frame, at.root), (donor.key, LINE, frame, root));
    assert_eq!(at.heads.iter().map(|(h, _)| *h).collect::<Vec<_>>(), heads);
    joiner.d.accept_offer(donor.key, &mut joiner.r, now);
    deliver(&mut donor, &mut joiner, now);
    assert_eq!(joiner.events, vec![ImageEvent::Imported { donor: donor.key, frame, root }]);
    // Both step on to END from there: the joiner from the signed frame, with the same entries.
    for f in PRESENT + 1..=END {
        donor.r.advance(Frame(f), &mut donor.s);
    }
    for f in frame.0 + 1..=END {
        joiner.r.advance(Frame(f), &mut joiner.s);
    }
    assert_eq!(joiner.r.world().world().root(), donor.r.world().world().root(), "the two end alike");
    let (d, j) = (donor.d.counters(), joiner.d.counters());
    assert_eq!((d.images_offered, d.image_refused, j.images_imported, j.image_failures), (1, 0, 1, 0));
    // Planned: no divergence, rung, bundle or failure on either side.
    for p in [&mut donor, &mut joiner] {
        let c = p.d.counters();
        assert_eq!((c.desyncs, c.takes, c.rung_failures, c.bundles_written), (0, 0, 0, 0), "{c:?}");
        assert!(p.d.events().is_empty());
    }
}

/// (M2 A4) A history fetch: the member (1) steps its own line to the present lacking the push at 120, which the donor
/// holds. It pulls the donor's image as a history fetch (`accept_history`): the pull ends `Imported` with a re-run job
/// based there and nothing imported (the member's frame stays its own), its root is checked on the job, and the job
/// swaps in near the present. With the push given to its source (agreement's re-base), both end alike.
#[test]
fn a_history_fetch_s_pull_bases_a_re_run_job_and_never_imports() {
    let (mut donor, mut member) = pair();
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = 8;
    let r = ReplicaImpl::new(PeWorld::new(world(), DomainId(0)), config).expect("a replica");
    member.r = r.with_reruns().with_swaps(15);
    let at = member.s.entries.get_mut(&Frame(120)).expect("a push at 120");
    let push = at.remove(0);
    if at.is_empty() {
        member.s.entries.remove(&Frame(120));
    }
    for f in 1..=PRESENT {
        member.r.advance(Frame(f), &mut member.s);
    }
    let now = now_at(PRESENT);
    member.d.ask_image(donor.key, LINE, Frame(ASK), None, now);
    deliver(&mut donor, &mut member, now);
    let (frame, root, _) = serve(&mut donor).expect("held");
    assert!(frame > Frame(120), "the image holds the push: {frame:?}");
    deliver(&mut donor, &mut member, now);
    member.events.clear();
    member.d.accept_history(donor.key, &mut member.r, now);
    deliver(&mut donor, &mut member, now);
    assert_eq!(member.events, vec![ImageEvent::Imported { donor: donor.key, frame, root }]);
    assert_eq!(member.r.frame(), Frame(PRESENT), "nothing imported: the live line is the member's");
    let history = pe_seams::Replica::rerun_status(&member.r).history;
    assert!(history.is_some_and(|h| h.base == frame), "the job is based at the signed frame: {history:?}");
    // Agreement's re-base gives the member's source the push; the job reads it from the signed frame.
    member.s.add(push);
    for f in PRESENT + 1..=END {
        donor.r.advance(Frame(f), &mut donor.s);
        member.r.advance(Frame(f), &mut member.s);
    }
    let status = pe_seams::Replica::rerun_status(&member.r);
    assert_eq!((status.history_swaps, status.history_mismatches, status.history_failed), (1, 0, 0), "{status:?}");
    assert_eq!(member.r.world().world().root(), donor.r.world().world().root(), "the two end alike");
    let c = member.d.counters();
    assert_eq!((c.desyncs, c.takes, c.rung_failures), (0, 0, 0), "{c:?}");
}

/// (@chunks-reviewer) A member that has been there from the start gives somebody its state of a frame, and meanwhile another history with
/// its base at that very frame comes in, with the same actions and another state. Whoever asks for that frame next gets the new one,
/// though the old one is still held for the other. Red with what is held of the line before given to anybody.
#[test]
fn a_state_of_the_line_before_is_given_to_nobody_else() {
    let (world, ..) = one_box_differs(40);
    let mut other = world.clone();
    let away = Pos::ORIGIN.checked_add(Offset([30.0, 0.1, 30.0])).expect("in range");
    other.insert(ObjectId::from_u128(7), Transform::at(away)).expect("a box lies elsewhere");
    let (mut donor, mut member) = donor_and_lacking(world, other, Source::default(), false);
    let hold = |p: &mut Peer, at: Frame, least: Option<Frame>| match Replica::hold_at(&mut p.r, at, least, &p.s) {
        HoldAt::Held(frame, root, _) => (frame, root),
        held => panic!("{held:?}"),
    };
    let (at, old) = hold(&mut member, Frame(ASK), None);
    Replica::set_served(&mut member.r, &[old]);
    let (frame, root) = fetch_history(&mut donor, &mut member);
    assert_eq!(frame, at, "the base is at that very frame");
    assert_ne!(root, old);
    let (mut now, mut since) = (PRESENT, 0);
    // A little longer than until the swap: which actions a state has is worked out anew then, from tick to tick.
    while since < 16 {
        now += 1;
        assert!(now < END + 600, "{:?}", pe_seams::Replica::rerun_status(&member.r));
        member.r.advance(Frame(now), &mut member.s);
        since += pe_seams::Replica::rerun_status(&member.r).history_swaps.min(1);
    }
    assert!(Replica::tree(&member.r, &old).is_some(), "still held for whoever is being served");
    assert_eq!(hold(&mut member, frame, Some(frame)), (frame, root));
}

/// A small box, set down on the floor at `x`, `z`.
fn set_down(w: &mut World, id: ObjectId, x: f64, z: f64) {
    w.create(id, None, keys().key(0), GENESIS).expect("a box");
    w.insert(id, Transform::at(Pos::ORIGIN.checked_add(Offset([x, 0.1, z])).expect("in range"))).expect("its place");
    let body = RigidBody {
        kind: body_kind::DYNAMIC,
        friction: 0.6,
        gravity_scale: 1.0,
        may_sleep: 1,
        ..RigidBody::STATIC_DEFAULT
    };
    w.insert(id, body).expect("its body");
    let shape =
        Collider { kind: shape_kind::BOX, density: 500.0, own_density: 1, size: [0.1; 3], ..Collider::default() };
    w.insert(id, shape).expect("its shape");
}

/// A floor, `boxes` small boxes set down on it 1 m apart, asleep long before frame 120, and the last of them pushed
/// there. The donor holds the push and the member doesn't, so at the frame of the donor's image one box differs, however
/// many lie beside it.
fn one_box_differs(boxes: usize) -> (World, Source, SignedEntry) {
    let keys = keys();
    let mut w = World::new(1, BlobStore::default());
    w.set_member(keys.key(0), perm::EDITOR | perm::ADMIN);
    w.set_member(keys.key(1), perm::EDITOR | perm::ADMIN);
    let id = |n: usize| ObjectId::from_u128(n as u128 + 1);
    let at = |x: f64, y: f64, z: f64| Transform::at(Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range"));
    let cuboid = |half: [f32; 3]| Collider {
        kind: shape_kind::BOX,
        density: 500.0,
        own_density: 1,
        size: half,
        ..Collider::default()
    };
    w.create(id(0), None, keys.key(0), GENESIS).expect("the floor");
    w.insert(id(0), at(0.0, -0.5, 0.0)).expect("its place");
    w.insert(id(0), RigidBody { friction: 0.6, ..RigidBody::STATIC_DEFAULT }).expect("its body");
    w.insert(id(0), cuboid([50.0, 0.5, 50.0])).expect("its shape");
    for n in 1..=boxes {
        set_down(&mut w, id(n), (n % 32) as f64 - 16.0, (n / 32) as f64 - 16.0);
    }
    let input = Input::Push { object: id(boxes), impulse: [0.0, 1.5, 0.0], at: None };
    let push = EntryBuilder::on_line(&keys, 0, LINE).next(Class::Input, Frame(120), Bytes::from(input.encode()));
    let mut s = Source::default();
    s.add(push.clone());
    (w, s, push)
}

/// A donor that holds everything and a member that lacks the push at 120, each stepped to the present in its own world.
/// `threaded`: their jobs have threads, and the donor's image is made on one, which keeps its physics by group.
fn donor_and_lacking(donor: World, member: World, s: Source, threaded: bool) -> (Peer, Peer) {
    let keys = keys();
    let peer = |i: usize, world: World, s: Source| {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.cut_every = 8;
        let r = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
        let r = if threaded { r.with_threaded_reruns(None).with_hold_thread(None) } else { r.with_reruns() };
        let r = r.with_swaps(15);
        let mut d = Diverge::new(keys.key(i), Config::default());
        d.set_members(&[keys.key(0), keys.key(1)]);
        let mut p = Peer { key: keys.key(i), d, r, s, events: Vec::new(), silent: false, lies: false };
        for f in 1..=PRESENT {
            p.r.advance(Frame(f), &mut p.s);
        }
        p
    };
    (peer(0, donor, s), peer(1, member, Source::default()))
}

/// The member fetches the donor's image as history, up to the end of the pull.
fn fetch_history(donor: &mut Peer, member: &mut Peer) -> (Frame, Hash) {
    fetch_history_at(donor, member, now_at(PRESENT), |_, _, _| {})
}

/// [`fetch_history`] at `now`; `accepted` runs once the member has taken the offer, with the image's root.
fn fetch_history_at(
    donor: &mut Peer,
    member: &mut Peer,
    now: HostTime,
    accepted: impl FnOnce(&mut Peer, &mut Peer, Hash),
) -> (Frame, Hash) {
    member.d.ask_image(donor.key, LINE, Frame(ASK), None, now);
    deliver(donor, member, now);
    let (frame, root, _) = serve(donor).expect("held");
    deliver(donor, member, now);
    member.events.clear();
    member.d.accept_history(donor.key, &mut member.r, now);
    accepted(donor, member, root);
    // With threads, my state's tree takes a moment, and nothing is asked before it is there.
    let give_up = std::time::Instant::now() + Duration::from_secs(20);
    while member.events.is_empty() {
        assert!(std::time::Instant::now() < give_up, "the pull never ended");
        deliver(donor, member, now);
        std::thread::sleep(Duration::from_millis(1));
    }
    (frame, root)
}

fn step_on(donor: &mut Peer, member: &mut Peer, push: SignedEntry) {
    member.s.add(push);
    for f in PRESENT + 1..=END {
        donor.r.advance(Frame(f), &mut donor.s);
        member.r.advance(Frame(f), &mut member.s);
    }
    // A job on a thread may still run: its swap comes within a few advances of its end.
    // The swap leaves the live line at its own frame, up to 15 below END, and the next advance steps on from there.
    let give_up = std::time::Instant::now() + Duration::from_secs(20);
    while Replica::rerun_status(&member.r).history.is_some() || member.r.frame() < Frame(END) {
        assert!(std::time::Instant::now() < give_up, "the history never swapped in");
        std::thread::sleep(Duration::from_millis(1));
        member.r.advance(Frame(END), &mut member.s);
    }
    let (mine, theirs) = (member.r.world().world(), donor.r.world().world());
    let ids: std::collections::BTreeSet<ObjectId> = mine.store().objects().chain(theirs.store().objects()).collect();
    let differ: Vec<ObjectId> = ids.into_iter().filter(|id| mine.object_hash(*id) != theirs.object_hash(*id)).collect();
    let status = Replica::rerun_status(&member.r);
    // Not `World::root`: the world still holds what the last root taken wrote there, and which frame that was depends on
    // when the swap came.
    let (mine, theirs) = (member.r.grid_root(Frame(END)), donor.r.grid_root(Frame(END)));
    assert!(mine.is_some(), "a root at {END}");
    assert_eq!(mine, theirs, "the two end alike; {differ:?} differ; {status:?}");
}

/// (Isolation Invariance, step 18) A repair asks only for the records that differ: with one box in another state, as many
/// beside 200 boxes at rest as beside 40, and the two worlds end alike. The same where jobs have threads of their own; there
/// the donor has its physics by group, and only that box's come. From a donor that hasn't, the whole image does.
#[test]
fn a_repair_asks_for_what_differs_however_many_objects_rest_beside_it() {
    let asked = |boxes: usize, threaded: bool| {
        let (world, s, push) = one_box_differs(boxes);
        let (mut donor, mut member) = donor_and_lacking(world.clone(), world, s, threaded);
        let (frame, root) = fetch_history(&mut donor, &mut member);
        assert_eq!(member.events, vec![ImageEvent::Imported { donor: donor.key, frame, root }]);
        let c = member.d.counters();
        assert_eq!(c.pulls_onto_own, 1, "{c:?}");
        let asked = (c.records_asked, c.groups_asked);
        assert_eq!(c.groups_to_whole, u64::from(!threaded), "{c:?}");
        assert_eq!(donor.d.counters().records_served, c.records_asked, "a record the member has was sent");
        step_on(&mut donor, &mut member, push);
        let s = pe_seams::Replica::rerun_status(&member.r);
        assert_eq!((s.history_swaps, s.history_mismatches, s.history_failed), (1, 0, 0), "{s:?}");
        asked
    };
    let (few, groups) = asked(40, true);
    assert!((1..=6).contains(&few), "the box, and what is written beside it: {few} records");
    assert!((1..=3).contains(&groups), "the box: {groups} bodies");
    assert_eq!(asked(200, true), (few, groups), "beside 200 boxes");
    assert_eq!(asked(200, false), (few, 0), "with the physics whole");
}

/// One of the donor's boxes is alone under its branch of the tree, and the member has another there besides, which the donor
/// lacks. So the branches differ, though that box doesn't: only its hash is asked for, and its record isn't sent. Red with
/// the record sent along, as for a branch where the member has nothing.
#[test]
fn a_box_alone_in_the_donor_s_branch_is_not_sent_again_where_the_member_has_two() {
    let asked = |extra: bool| {
        let (mut world, s, push) = one_box_differs(40);
        set_down(&mut world, ObjectId::from_u128(0x1000), 20.0, 20.0);
        let mut mine = world.clone();
        if extra {
            set_down(&mut mine, ObjectId::from_u128(0x1001), 24.0, 20.0);
        }
        let (mut donor, mut member) = donor_and_lacking(world, mine, s, false);
        let (frame, root) = fetch_history(&mut donor, &mut member);
        assert_eq!(member.events, vec![ImageEvent::Imported { donor: donor.key, frame, root }]);
        let c = member.d.counters();
        assert_eq!((c.pulls_onto_own, donor.d.counters().records_served), (1, c.records_asked), "{c:?}");
        let asked = c.records_asked;
        step_on(&mut donor, &mut member, push);
        asked
    };
    assert_eq!(asked(true), asked(false), "the box the two share was sent again");
}

/// (Isolation Invariance, step 18) A row of the state the member compares with changed with nobody noting it, so its kept
/// hash still reads as the donor's, and that object isn't fetched. The job finds it before anything goes in, and the next
/// fetch takes everything, from the same donor.
#[test]
fn a_state_whose_kept_hashes_are_wrong_is_never_patched_and_the_next_fetch_is_whole() {
    let (world, s, push) = one_box_differs(40);
    let (mut donor, mut member) = donor_and_lacking(world.clone(), world, s, false);
    fetch_history_at(&mut donor, &mut member, now_at(PRESENT), |_, member, _| {
        let moved = member.r.damage_own_base(pe_world::test_util::move_unnoticed);
        assert!(moved.is_some_and(|id| id != ObjectId::from_u128(41)), "an object that doesn't differ: {moved:?}");
    });
    let status = pe_seams::Replica::rerun_status(&member.r);
    assert_eq!((status.history_mismatches, status.history_onto_own_refused), (1, 1), "{status:?}");
    assert!(status.history.is_none(), "no job: {status:?}");
    let before = member.d.counters().records_asked;
    // The donor answers the same member again once its spacing is over.
    let again = HostTime(now_at(PRESENT).0 + 5_000_000_000);
    let (frame, root) = fetch_history_at(&mut donor, &mut member, again, |_, _, _| {});
    assert_eq!(member.events, vec![ImageEvent::Imported { donor: donor.key, frame, root }]);
    let c = member.d.counters();
    assert_eq!(c.pulls_onto_own, 1, "the second compares with nothing: {c:?}");
    assert!(c.records_asked - before > 40, "everything is asked for: {c:?}");
    step_on(&mut donor, &mut member, push);
}

/// (Isolation Invariance, step 18) A part of the physics that isn't the signed state's never comes near a world: the hash of
/// what it makes tells, and the whole image is fetched in the same pull.
#[test]
fn a_part_that_isn_t_the_signed_state_s_is_refused_and_the_whole_image_comes() {
    let (world, s, push) = one_box_differs(40);
    let (mut donor, mut member) = donor_and_lacking(world.clone(), world, s, true);
    donor.lies = true;
    let (frame, root) = fetch_history(&mut donor, &mut member);
    assert_eq!(member.events, vec![ImageEvent::Imported { donor: donor.key, frame, root }]);
    let c = member.d.counters();
    assert_eq!((c.group_requests, c.groups_to_whole), (1, 1), "{c:?}");
    step_on(&mut donor, &mut member, push);
    let s = pe_seams::Replica::rerun_status(&member.r);
    assert_eq!((s.history_swaps, s.history_mismatches, s.history_failed), (1, 0, 0), "{s:?}");
}

/// (Isolation Invariance, step 18) A box that only the member has lies on one they both have. The donor's part says nothing
/// about it, so it is asked for by name, and goes: the whole image isn't needed.
#[test]
fn a_box_only_one_side_has_goes_with_the_group_it_is_in() {
    let (world, s, push) = one_box_differs(40);
    let extra = ObjectId::from_u128(1_000);
    let mut more = world.clone();
    let mut place = *more.store().get::<Transform>(ObjectId::from_u128(2)).expect("a box");
    place.pos[1] += 0.2;
    more.create(extra, None, keys().key(0), GENESIS).expect("a box");
    more.insert(extra, place).expect("its place");
    let body = RigidBody {
        kind: body_kind::DYNAMIC,
        friction: 0.6,
        gravity_scale: 1.0,
        may_sleep: 1,
        ..RigidBody::STATIC_DEFAULT
    };
    more.insert(extra, body).expect("its body");
    let shape =
        Collider { kind: shape_kind::BOX, density: 500.0, own_density: 1, size: [0.1; 3], ..Collider::default() };
    more.insert(extra, shape).expect("its shape");
    let (mut donor, mut member) = donor_and_lacking(world, more, s, true);
    let (frame, root) = fetch_history(&mut donor, &mut member);
    assert_eq!(member.events, vec![ImageEvent::Imported { donor: donor.key, frame, root }]);
    let c = member.d.counters();
    assert_eq!((c.group_requests, c.groups_to_whole), (2, 0), "{c:?}");
    // Its id lies far from the others', so the two tries have another shape at the top. What lies below is the same.
    assert!((1..=8).contains(&c.records_asked), "the pushed box, the one below, and what is written beside: {c:?}");
    // Where the donor has one object and the member several, that one may be among them: its hash is asked for first.
    assert_eq!(donor.d.counters().records_served, c.records_asked, "a record the member has was sent");
    step_on(&mut donor, &mut member, push);
    assert!(member.r.world().world().store().get::<Transform>(extra).is_none(), "it is gone");
}

/// (Isolation Invariance, step 18) The group that differs keeps the donor's hash in the member's state, as a damaged one
/// would: nothing is asked for, and the whole hashes as signed. The job finds it before that state goes live, and the next
/// fetch takes everything.
#[test]
fn a_group_whose_kept_hash_is_wrong_never_goes_live_and_the_next_fetch_is_whole() {
    let (world, s, push) = one_box_differs(40);
    let (mut donor, mut member) = donor_and_lacking(world.clone(), world, s, true);
    let pushed = ObjectId::from_u128(41);
    let give_up = std::time::Instant::now() + Duration::from_secs(20);
    fetch_history_at(&mut donor, &mut member, now_at(PRESENT), |donor, member, root| {
        while !member.r.mislabel_own_group(pushed, &donor.r, &root) {
            assert!(std::time::Instant::now() < give_up, "my state is never made");
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    let c = member.d.counters();
    assert_eq!((c.groups_asked, c.groups_to_whole), (0, 0), "it reads as the same: {c:?}");
    while pe_seams::Replica::rerun_status(&member.r).history.is_some() {
        assert!(std::time::Instant::now() < give_up, "the job never ends");
        std::thread::sleep(Duration::from_millis(1));
        member.r.advance(Frame(PRESENT), &mut member.s);
    }
    let status = pe_seams::Replica::rerun_status(&member.r);
    let told = (status.history_swaps, status.history_mismatches, status.history_onto_own_refused);
    assert_eq!(told, (0, 1, 1), "{status:?}");
    let again = HostTime(now_at(PRESENT).0 + 5_000_000_000);
    fetch_history_at(&mut donor, &mut member, again, |_, _, _| {});
    let c = member.d.counters();
    assert_eq!(c.pulls_onto_own, 1, "the second compares with nothing: {c:?}");
    step_on(&mut donor, &mut member, push);
}

/// (@design-reviewer's M2) A damaged state of the member's reads as right, but no world can be built from it. The job ends
/// without a root to compare, and the next fetch takes everything all the same: else it would fail on that state for ever.
#[test]
fn after_a_run_on_my_own_state_that_couldn_t_be_built_the_next_fetch_is_whole() {
    let (world, s, push) = one_box_differs(40);
    let (mut donor, mut member) = donor_and_lacking(world.clone(), world, s, true);
    let resting = ObjectId::from_u128(6);
    let give_up = std::time::Instant::now() + Duration::from_secs(20);
    fetch_history_at(&mut donor, &mut member, now_at(PRESENT), |_, member, _| {
        while !member.r.break_own_group(resting) {
            assert!(std::time::Instant::now() < give_up, "my state is never made");
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    assert_eq!(member.d.counters().pulls_onto_own, 1, "{:?}", member.d.counters());
    while pe_seams::Replica::rerun_status(&member.r).history.is_some() {
        assert!(std::time::Instant::now() < give_up, "the job never ends");
        std::thread::sleep(Duration::from_millis(1));
        member.r.advance(Frame(PRESENT), &mut member.s);
    }
    let status = pe_seams::Replica::rerun_status(&member.r);
    let told = (status.history_swaps, status.history_mismatches, status.history_failed);
    assert_eq!(told, (0, 0, 1), "{status:?}");
    let again = HostTime(now_at(PRESENT).0 + 5_000_000_000);
    fetch_history_at(&mut donor, &mut member, again, |_, _, _| {});
    let c = member.d.counters();
    assert_eq!(c.pulls_onto_own, 1, "the second compares with nothing: {c:?}");
    step_on(&mut donor, &mut member, push);
}

/// One round of the repair lane: each peer's tick, and its messages delivered once; image events gathered.
fn deliver_once(a: &mut Peer, b: &mut Peer, now: HostTime) -> bool {
    let mut batch = Vec::new();
    for p in [&mut *a, &mut *b] {
        for o in p.d.tick(now, &CLOCK, &mut p.r, &mut p.s) {
            batch.push((p.key, o));
        }
        p.events.extend(p.d.image_events());
    }
    let any = !batch.is_empty();
    for (from, o) in batch {
        let to = if a.key == o.to { &mut *a } else { &mut *b };
        let _ = to.d.receive(from, &o.bytes, &mut to.r, &mut to.s, now, &CLOCK);
        to.events.extend(to.d.image_events());
    }
    any
}

/// (M2 A4) The history fetch's pull while the member's live line keeps stepping, a frame per round of the repair lane
/// (as pe-app drives it, with no import freeze): it still ends `Imported`, and the job swaps in.
#[test]
fn a_history_fetch_s_pull_ends_while_the_live_line_steps_on() {
    let (mut donor, mut member) = pair();
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = 8;
    let r = ReplicaImpl::new(PeWorld::new(world(), DomainId(0)), config).expect("a replica");
    member.r = r.with_reruns().with_swaps(15);
    for f in 1..=PRESENT {
        member.r.advance(Frame(f), &mut member.s);
    }
    let now = now_at(PRESENT);
    member.d.ask_image(donor.key, LINE, Frame(ASK), None, now);
    deliver(&mut donor, &mut member, now);
    let (frame, root, _) = serve(&mut donor).expect("held");
    deliver(&mut donor, &mut member, now);
    member.events.clear();
    member.d.accept_history(donor.key, &mut member.r, now);
    let mut f = PRESENT;
    let mut imported = None;
    for _ in 0..400 {
        f += 1;
        let now = now_at(f);
        donor.r.advance(Frame(f), &mut donor.s);
        member.r.advance(Frame(f), &mut member.s);
        deliver_once(&mut donor, &mut member, now);
        if let Some(e) = member.events.iter().find(|e| !matches!(e, ImageEvent::Asked { .. })) {
            imported = Some((f, e.clone()));
            break;
        }
    }
    let (at, event) = imported.expect("the pull ended");
    assert_eq!(event, ImageEvent::Imported { donor: donor.key, frame, root }, "at {at}");
}

/// An asker outside the donor's present set is refused there, before pe-app sees it.
#[test]
fn an_ask_from_outside_the_present_set_is_refused_not_present() {
    let (mut donor, mut joiner) = pair();
    donor.d.set_members(&[donor.key]);
    let now = now_at(PRESENT);
    joiner.d.ask_image(donor.key, LINE, Frame(ASK), None, now);
    deliver(&mut donor, &mut joiner, now);
    assert!(donor.events.is_empty(), "no ask surfaced: {:?}", donor.events);
    assert_eq!(joiner.events, vec![ImageEvent::Refused { donor: donor.key, why: ImageRefusal::NotPresent }]);
    assert_eq!(donor.d.counters().image_refused, 1);
}

/// A player who leaves with an ask unanswered and joins again: the new ask surfaces, and is answered. Red with the old one
/// kept: pe-app stopped working on it when its player left, and the new one read as a newer one of the same, so nobody
/// ever answered.
#[test]
fn an_ask_after_joining_again_surfaces_though_one_was_open_at_the_leave() {
    let (mut donor, mut joiner) = pair();
    let now = now_at(PRESENT);
    joiner.d.ask_image(donor.key, LINE, Frame(ASK), None, now);
    deliver(&mut donor, &mut joiner, now);
    let asked = ImageEvent::Asked { asker: joiner.key, line: LINE, at_or_below: Frame(ASK), at_least: None };
    assert_eq!(donor.events, vec![asked]);
    donor.events.clear();
    let both = [donor.key, joiner.key];
    donor.d.set_members(&[donor.key]);
    assert_eq!(donor.d.image_ask(joiner.key), None, "nothing to work on for a player who left");
    donor.d.set_members(&both);
    assert_eq!(donor.d.image_ask(joiner.key), None, "nor once it is back, until it asks");
    import_image(&mut donor, &mut joiner, now);
}

/// The whole path, as the first row takes it: the donor's image at or below `ASK` imported by the joiner.
fn import_image(donor: &mut Peer, joiner: &mut Peer, now: HostTime) -> (Frame, Hash) {
    joiner.d.ask_image(donor.key, LINE, Frame(ASK), None, now);
    deliver(donor, joiner, now);
    let (frame, root, _) = serve(donor).expect("held");
    deliver(donor, joiner, now);
    joiner.events.clear();
    joiner.d.accept_offer(donor.key, &mut joiner.r, now);
    deliver(donor, joiner, now);
    assert_eq!(joiner.events, vec![ImageEvent::Imported { donor: donor.key, frame, root }]);
    joiner.events.clear();
    (frame, root)
}

/// Nothing held at or below the frame asked: the joiner, just imported at a frame, keeps nothing below it, so asked
/// below it, its `hold_at` answers `None` and its driver refuses `NotHeld`, which reaches the asker. A second answer to
/// the same ask is nothing (@neon-reviewer's 3).
#[test]
fn a_donor_holding_nothing_at_or_below_the_frame_refuses_not_held() {
    let (mut donor, mut joiner) = pair();
    let now = now_at(PRESENT);
    let (frame, _) = import_image(&mut donor, &mut joiner, now);
    let later = now.plus(Config::default().t_peer + Duration::from_millis(1));
    donor.d.ask_image(joiner.key, LINE, Frame(frame.0 - 1), None, later);
    deliver(&mut joiner, &mut donor, later);
    assert_eq!(serve(&mut joiner), None, "nothing kept below the import");
    deliver(&mut joiner, &mut donor, later);
    assert_eq!(donor.events, vec![ImageEvent::Refused { donor: joiner.key, why: ImageRefusal::NotHeld }]);
    joiner.d.refuse_image(donor.key, ImageRefusal::NotHeld);
    assert!(joiner.d.tick(later, &CLOCK, &mut joiner.r, &mut joiner.s).is_empty(), "answered once");
}

/// The donor names a frame below the state it holds (so the image isn't the signed frame's): the import's root isn't
/// the signed one, the donor's fault, reported as `ImportFailed { RootMismatch }`, and nothing of it is kept.
#[test]
fn an_image_whose_root_isn_t_the_signed_one_fails_as_the_donor_s_fault() {
    let (mut donor, mut joiner) = pair();
    let now = now_at(PRESENT);
    joiner.d.ask_image(donor.key, LINE, Frame(ASK), None, now);
    deliver(&mut donor, &mut joiner, now);
    let (asker, bound) = match donor.events.drain(..).next() {
        Some(ImageEvent::Asked { asker, at_or_below, .. }) => (asker, at_or_below),
        other => panic!("{other:?}"),
    };
    let (frame, root, heads) = donor.r.hold_at(bound, &donor.s).expect("held");
    let with = heads.iter().map(|h| (*h, [0; 32])).collect();
    // The state's root, offered as the frame before's.
    donor.d.serve_image(asker, Frame(frame.0 - 1), root, vec![9; 64], with, &mut donor.r);
    deliver(&mut donor, &mut joiner, now);
    assert!(matches!(joiner.events.as_slice(), [ImageEvent::Offered { .. }]), "{:?}", joiner.events);
    joiner.events.clear();
    joiner.d.accept_offer(donor.key, &mut joiner.r, now);
    deliver(&mut donor, &mut joiner, now);
    match joiner.events.as_slice() {
        [ImageEvent::ImportFailed { donor: d, error: ImportError::RootMismatch { got } }] => {
            assert_eq!(*d, donor.key);
            assert_ne!(*got, root);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(joiner.d.counters().image_failures, 1);
}

/// The donor's link drops after the joiner accepted its offer: the pull waits `t_join_peer` for it, then ends as
/// `Lost`, saying it went silent (pe-app asks the next donor, and it again later). A refused offer goes without a word.
#[test]
fn a_donor_that_stops_serving_partway_is_lost_after_t_join_peer() {
    let (mut donor, mut joiner) = pair();
    let now = now_at(PRESENT);
    joiner.d.ask_image(donor.key, LINE, Frame(ASK), None, now);
    deliver(&mut donor, &mut joiner, now);
    serve(&mut donor).expect("held");
    deliver(&mut donor, &mut joiner, now);
    joiner.events.clear();
    joiner.d.accept_offer(donor.key, &mut joiner.r, now);
    donor.silent = true;
    deliver(&mut donor, &mut joiner, now);
    assert!(joiner.events.is_empty(), "waiting on the donor: {:?}", joiner.events);
    let t = Config::default().t_join_peer;
    let later = now.plus(t + Duration::from_millis(1));
    deliver(&mut donor, &mut joiner, later);
    match joiner.events.as_slice() {
        [ImageEvent::Lost { donor: d, why }] => assert_eq!((*d, *why), (donor.key, LostWhy::Silent)),
        other => panic!("{other:?}"),
    }
    assert_eq!(joiner.d.counters().image_failures, 1);
    assert_eq!(joiner.d.counters().rung_failures, 0, "planned: no rung failure");
}

/// A joiner whose accepted pull waits on a donor that answers nothing.
fn waiting_on_the_donor() -> (Peer, Peer, HostTime) {
    let (mut donor, mut joiner) = pair();
    let now = now_at(PRESENT);
    joiner.d.ask_image(donor.key, LINE, Frame(ASK), None, now);
    deliver(&mut donor, &mut joiner, now);
    serve(&mut donor).expect("held");
    deliver(&mut donor, &mut joiner, now);
    joiner.events.clear();
    joiner.d.accept_offer(donor.key, &mut joiner.r, now);
    donor.silent = true;
    deliver(&mut donor, &mut joiner, now);
    assert_eq!(joiner.d.link_peers(), vec![donor.key], "the pull's source");
    (donor, joiner, now)
}

const SECOND: Duration = Duration::from_secs(1);

/// (The 12-21 test's point 7) A donor whose other messages keep arriving is alive, so its reply is on its way: the pull
/// waits past `t_join_peer`, and gives it up only once nothing of the reply came for `t_join`, saying what it waited
/// for.
#[test]
fn a_pull_waits_t_join_for_a_donor_that_is_alive() {
    let (mut donor, mut joiner, now) = waiting_on_the_donor();
    let whole = Config::default().t_join;
    let mut t = now;
    while t.plus(SECOND) <= now.plus(whole) {
        t = t.plus(SECOND);
        joiner.d.heard(donor.key, t);
        deliver(&mut donor, &mut joiner, t);
        assert!(joiner.events.is_empty(), "waiting at {t:?}: {:?}", joiner.events);
    }
    let _ = joiner.d.notes();
    let t = now.plus(whole + Duration::from_millis(1));
    joiner.d.heard(donor.key, t);
    deliver(&mut donor, &mut joiner, t);
    assert!(matches!(joiner.events.as_slice(), [ImageEvent::Lost { .. }]), "{:?}", joiner.events);
    let notes = joiner.d.notes();
    assert!(notes.iter().any(|n| n.contains("while the tree was awaited")), "{notes:?}");
}

/// (Point 7) A reply arrives only whole, and more of it arriving is progress: the pull waits as long as that goes on,
/// past `t_join` too, then `t_join_peer` from the last of it. Another member's traffic is no sign of the donor.
#[test]
fn a_pull_waits_while_more_of_the_reply_arrives() {
    let (mut donor, mut joiner, now) = waiting_on_the_donor();
    let mut t = now;
    for i in 0..60u64 {
        t = t.plus(SECOND);
        joiner.d.link_progress(donor.key, &arrived(1_000 * i), t);
        deliver(&mut donor, &mut joiner, t);
        assert!(joiner.events.is_empty(), "waiting at {t:?}: {:?}", joiner.events);
    }
    let other = MemberKey([77; 32]);
    let last = t.plus(Config::default().t_join_peer);
    joiner.d.link_progress(donor.key, &arrived(59_000), last);
    joiner.d.heard(other, last);
    joiner.d.link_progress(other, &arrived(9_999), last);
    deliver(&mut donor, &mut joiner, last);
    assert!(joiner.events.is_empty(), "{:?}", joiner.events);
    deliver(&mut donor, &mut joiner, last.plus(Duration::from_millis(1)));
    assert!(matches!(joiner.events.as_slice(), [ImageEvent::Lost { .. }]), "{:?}", joiner.events);
}

/// (Point 7, @diverge-eng's Medium) The bytes a link counts are all the source sends on the lane, its own requests
/// among them, so a source that never answers can keep them coming. The pull leaves it `t_serve` + `t_join` after it
/// first asked it: an honest donor has closed the serve by then, and its last reply has had time to land.
#[test]
fn a_pull_ends_at_its_outer_limit_however_many_bytes_arrive() {
    let cfg = Config::default();
    // (Regions, step 2) Later at 32 KB a second, and never without an end.
    for (a_second, serve) in [(1_000, cfg.t_serve), (40_000, cfg.t_serve * 12)] {
        let (mut donor, mut joiner, now) = waiting_on_the_donor();
        let most = now.plus(serve + cfg.t_join);
        let (mut t, mut bytes) = (now, 0);
        while t < most {
            t = t.plus(SECOND);
            bytes += a_second;
            joiner.d.link_progress(donor.key, &arrived(bytes), t);
            deliver(&mut donor, &mut joiner, t);
            assert!(joiner.events.is_empty(), "waiting at {t:?}: {:?}", joiner.events);
        }
        let t = t.plus(SECOND);
        joiner.d.link_progress(donor.key, &arrived(bytes + a_second), t);
        deliver(&mut donor, &mut joiner, t);
        assert!(matches!(joiner.events.as_slice(), [ImageEvent::Lost { .. }]), "{:?}", joiner.events);
    }
}

/// (Point 7, the donor's half; @engine-architect and @diverge-eng) A pull over a slow link, each reply 22 s on its way
/// and moving all along, takes over 40 s and completes: the donor keeps the serve open while what it owes moves. Red
/// before twice over: `t_join_peer` (5 s) after the joiner's last ask, and `t_join` (25 s) after its first. A donor that
/// owes nothing for longer than `t_join` lets the serve go, and the pull ends on its `NotHeld`.
#[test]
fn a_slow_pull_that_keeps_moving_completes() {
    for moving in [true, false] {
        let (mut donor, mut joiner) = pair();
        let now = now_at(PRESENT);
        joiner.d.ask_image(donor.key, LINE, Frame(ASK), None, now);
        deliver(&mut donor, &mut joiner, now);
        let (frame, root, _) = serve(&mut donor).expect("held");
        deliver(&mut donor, &mut joiner, now);
        joiner.events.clear();
        joiner.d.accept_offer(donor.key, &mut joiner.r, now);
        let (mut t, mut bytes, mut rounds) = (now, 0u64, 0);
        while joiner.events.is_empty() && rounds < 100 {
            rounds += 1;
            for o in joiner.d.tick(t, &CLOCK, &mut joiner.r, &mut joiner.s) {
                let _ = donor.d.receive(joiner.key, &o.bytes, &mut donor.r, &mut donor.s, t, &CLOCK);
            }
            let replies = donor.d.tick(t, &CLOCK, &mut donor.r, &mut donor.s);
            for _ in 0..if moving { 22 } else { 26 } {
                t = t.plus(SECOND);
                bytes += 1_000;
                let owed = if moving { 50_000 } else { 0 };
                let out = if moving { bytes } else { 0 };
                let link = LinkStats { repair_out: out, repair_owed: owed, ..LinkStats::default() };
                donor.d.link_progress(joiner.key, &link, t);
                let _ = donor.d.tick(t, &CLOCK, &mut donor.r, &mut donor.s);
                joiner.d.link_progress(donor.key, &arrived(bytes), t);
                assert!(joiner.d.tick(t, &CLOCK, &mut joiner.r, &mut joiner.s).is_empty(), "nothing to ask yet");
            }
            donor.d.link_progress(joiner.key, &LinkStats { repair_out: bytes, ..LinkStats::default() }, t);
            for o in replies {
                let _ = joiner.d.receive(donor.key, &o.bytes, &mut joiner.r, &mut joiner.s, t, &CLOCK);
            }
            joiner.events.extend(joiner.d.image_events());
        }
        let took = t.secs_since(now);
        println!("slow pull, moving {moving}: {rounds} rounds, {took} s, {:?}", joiner.events);
        if moving {
            assert_eq!(joiner.events, vec![ImageEvent::Imported { donor: donor.key, frame, root }]);
            assert!(took >= 40.0, "the row needs a pull past `t_join`: {took} s");
        } else {
            assert_eq!(joiner.events, vec![ImageEvent::Lost { donor: donor.key, why: LostWhy::NotHeld }]);
        }
    }
}

/// A donor that takes long to put its image together, for a joiner that takes long before it asks for the first part (it
/// makes its own world's tree meanwhile), as on two slow machines: the image is still there. Red with the serve counted
/// from the ask, and red with it kept only `t_join_peer`: the joiner's first request is told `NotHeld`.
#[test]
fn an_image_offered_late_is_kept_for_a_joiner_that_asks_late() {
    for (offered_s, asks_s) in [(20, 0), (0, 20), (20, 20)] {
        let (mut donor, mut joiner) = pair();
        let now = now_at(PRESENT);
        joiner.d.ask_image(donor.key, LINE, Frame(ASK), None, now);
        deliver(&mut donor, &mut joiner, now);
        let offered = now.plus(Duration::from_secs(offered_s));
        let (frame, root, _) = serve(&mut donor).expect("held");
        deliver(&mut donor, &mut joiner, offered);
        joiner.events.clear();
        for s in 1..=asks_s {
            let _ = donor.d.tick(offered.plus(Duration::from_secs(s)), &CLOCK, &mut donor.r, &mut donor.s);
        }
        let asks = offered.plus(Duration::from_secs(asks_s));
        joiner.d.accept_offer(donor.key, &mut joiner.r, asks);
        deliver(&mut donor, &mut joiner, asks);
        let imported = ImageEvent::Imported { donor: donor.key, frame, root };
        assert_eq!(joiner.events, vec![imported], "offered after {offered_s} s, asked for {asks_s} s later");
    }
}

/// (Point 7, a serve's bounds) A reply owed that stands still ends the serve `t_join` after it last moved; and a serve
/// that never stops moving, a peer that asks for ever, ends `t_serve` after its first request. (Regions, step 2) Where the line
/// brings 32 KB or more a second it goes on, as for a large world on a slow line, but for an hour at most; on one that brings
/// less it doesn't.
#[test]
fn a_serve_ends_when_its_reply_stands_still_and_at_t_serve_in_all() {
    let cfg = Config::default();
    let long = cfg.t_serve * 12;
    for (moves, bound) in [(0, cfg.t_join), (1, cfg.t_serve), (32_000, cfg.t_serve), (33_000, long)] {
        let (mut donor, mut joiner) = pair();
        let now = now_at(PRESENT);
        joiner.d.ask_image(donor.key, LINE, Frame(ASK), None, now);
        deliver(&mut donor, &mut joiner, now);
        serve(&mut donor).expect("held");
        deliver(&mut donor, &mut joiner, now);
        joiner.d.accept_offer(donor.key, &mut joiner.r, now);
        deliver_once(&mut donor, &mut joiner, now);
        let (mut t, mut n, mut last) = (now, 0u64, now);
        while !donor.d.link_peers().is_empty() && n < 5_000 {
            last = t;
            let out = moves * n;
            let link = LinkStats { repair_out: out, repair_owed: 9_000, ..LinkStats::default() };
            donor.d.link_progress(joiner.key, &link, t);
            t = t.plus(SECOND);
            n += 1;
            let _ = donor.d.tick(t, &CLOCK, &mut donor.r, &mut donor.s);
        }
        assert_eq!(last, now.plus(bound), "{moves} bytes a second: open to the bound and no longer");
    }
}

/// (Regions, step 2) The asker works on what it has for a while, and asks for nothing but a sign of life now and then: that says
/// nothing of the line, so a serve that would go on past `t_serve` does, for a minute of it in a row. Red with every second
/// counted: the serve ends in the first pause past `t_serve`.
#[test]
fn a_pause_of_the_asker_s_says_nothing_of_the_line() {
    let cfg = Config::default();
    for (pause, goes_on) in [(50, true), (90, false)] {
        let (mut donor, mut joiner) = pair();
        let now = now_at(PRESENT);
        joiner.d.ask_image(donor.key, LINE, Frame(ASK), None, now);
        deliver(&mut donor, &mut joiner, now);
        serve(&mut donor).expect("held");
        deliver(&mut donor, &mut joiner, now);
        joiner.d.accept_offer(donor.key, &mut joiner.r, now);
        deliver_once(&mut donor, &mut joiner, now);
        let (mut t, mut out, mut open_for) = (now, 0u64, 0u64);
        for s in 0..1_200u64 {
            let busy = s % (12 + pause) < 12;
            out += if busy { 40_000 } else { 100 * u64::from(s % 8 == 0) };
            let link = LinkStats { repair_out: out, repair_owed: if busy { 9_000 } else { 0 }, ..LinkStats::default() };
            donor.d.link_progress(joiner.key, &link, t);
            t = t.plus(SECOND);
            let _ = donor.d.tick(t, &CLOCK, &mut donor.r, &mut donor.s);
            if donor.d.link_peers().is_empty() {
                break;
            }
            open_for = s;
        }
        let long = cfg.t_serve.as_secs();
        assert!(open_for >= long - 1 && (open_for == 1_199) == goes_on, "pauses of {pause} s: open for {open_for} s");
    }
}

/// A link that has brought `bytes` of a reply so far.
fn arrived(bytes: u64) -> LinkStats {
    LinkStats { repair_in: bytes, ..LinkStats::default() }
}

/// @fable-reviewer's 1: a present member's flood of asks surfaces once (each answer costs the donor a re-step on its
/// live thread), and once answered its next ask waits `t_peer` (`Busy`, with the rest of the wait).
#[test]
fn a_flood_of_asks_surfaces_once_and_an_answered_asker_waits_t_peer() {
    let (mut donor, mut joiner) = pair();
    let now = now_at(PRESENT);
    for _ in 0..100 {
        joiner.d.ask_image(donor.key, LINE, Frame(ASK), None, now);
    }
    deliver(&mut donor, &mut joiner, now);
    let asked = donor.events.iter().filter(|e| matches!(e, ImageEvent::Asked { .. })).count();
    assert_eq!(asked, 1, "{:?}", donor.events);
    serve(&mut donor).expect("held");
    deliver(&mut donor, &mut joiner, now);
    joiner.events.clear();
    joiner.d.ask_image(donor.key, LINE, Frame(ASK), None, now);
    deliver(&mut donor, &mut joiner, now);
    assert!(donor.events.is_empty(), "{:?}", donor.events);
    let t = u64::try_from(Config::default().t_peer.as_micros()).expect("us");
    match joiner.events.as_slice() {
        [ImageEvent::Refused { why: ImageRefusal::Busy { retry_after_us }, .. }] => {
            assert!(*retry_after_us > 0 && *retry_after_us <= t, "{retry_after_us}");
        }
        other => panic!("{other:?}"),
    }
    let later = now.plus(Config::default().t_peer + Duration::from_millis(1));
    joiner.d.ask_image(donor.key, LINE, Frame(ASK), None, later);
    deliver(&mut donor, &mut joiner, later);
    assert!(matches!(donor.events.as_slice(), [ImageEvent::Asked { .. }]), "{:?}", donor.events);
}

/// @fable-reviewer's smaller one: a donor silent before its offer. pe-diverge keeps no wait for an unanswered ask, so
/// the joiner's fetch stays as it is however long: pe-app's joiner times it and asks the next donor (4.5c).
#[test]
fn a_donor_silent_before_its_offer_is_left_to_pe_app_s_wait() {
    let (mut donor, mut joiner) = pair();
    donor.silent = true;
    let now = now_at(PRESENT);
    joiner.d.ask_image(donor.key, LINE, Frame(ASK), None, now);
    for s in [0, 1, 10, 60] {
        deliver(&mut donor, &mut joiner, now.plus(Duration::from_secs(s)));
    }
    assert!(joiner.events.is_empty(), "{:?}", joiner.events);
    assert_eq!(joiner.d.counters().image_failures, 0);
}

/// @fable-reviewer's 2: an entry stamped below the frame asked that the donor holds but hasn't stepped yet (it arrived
/// since its last advance). No state whose set lacks it is served: a joiner taking one would hold an entry below its
/// base at once. Once the donor stepped it in, the newest state is served again.
#[test]
fn a_donor_serves_no_state_lacking_an_entry_it_holds_below_its_frame() {
    const STAMP: u64 = 150;
    let (mut donor, _) = pair();
    let lacks = |p: &Peer, frame: Frame, heads: &[ChainHead]| {
        p.s.entries_past(heads, frame).is_some_and(|past| !past.is_empty())
    };
    let (before, _, _) = donor.r.hold_at(Frame(ASK), &donor.s).expect("held");
    assert!(before.0 > STAMP, "{before:?}");
    donor.s.arrive(late_push(&world(), STAMP));
    let (frame, _, heads) = donor.r.hold_at(Frame(ASK), &donor.s).expect("a state below the late entry");
    assert!(frame.0 <= STAMP && !lacks(&donor, frame, &heads), "{frame:?}");
    donor.r.advance(Frame(PRESENT + 1), &mut donor.s);
    let (frame, _, heads) = donor.r.hold_at(Frame(ASK), &donor.s).expect("held");
    assert!(frame.0 > STAMP && !lacks(&donor, frame, &heads), "{frame:?}");
}

/// @neon-reviewer's 2: once the serve that named an image ends (`t_join` from its first ask), the donor holds its
/// state no more and serves its root no more: no final cut is there to release either.
#[test]
fn an_image_s_state_goes_with_its_serve() {
    let (mut donor, mut joiner) = pair();
    let now = now_at(PRESENT);
    let (_, root) = import_image(&mut donor, &mut joiner, now);
    assert!(donor.r.tree(&root).is_some(), "held while served");
    let past = now.plus(Config::default().t_join + Duration::from_secs(1));
    deliver(&mut donor, &mut joiner, past);
    assert!(donor.r.tree(&root).is_none(), "released with its serve");
}

/// (M2 F5, @engine-architect's fix (a)) A join's ask carries its `Admit` stamp as `at_least`: the ask surfaces with it,
/// [`Diverge::image_ask`] reads both bounds, and a state the donor's driver names below it is refused `NotHeld`, never
/// offered (an image below the `Admit` would lack the joiner's membership and hands).
#[test]
fn serve_image_refuses_a_frame_below_the_ask_s_at_least() {
    let (mut donor, mut joiner) = pair();
    let now = now_at(PRESENT);
    joiner.d.ask_image(donor.key, LINE, Frame(ASK), Some(Frame(ASK)), now);
    deliver(&mut donor, &mut joiner, now);
    let asked = donor.events.drain(..).find_map(|e| match e {
        ImageEvent::Asked { asker, at_or_below, at_least, .. } => Some((asker, at_or_below, at_least)),
        _ => None,
    });
    assert_eq!(asked, Some((joiner.key, Frame(ASK), Some(Frame(ASK)))));
    assert_eq!(donor.d.image_ask(joiner.key), Some((Frame(ASK), Some(Frame(ASK)))));
    // The driver ignores `at_least` and names the newest grid state at or below the bound, under it.
    let (frame, root, heads) = donor.r.hold_at(Frame(ASK), &donor.s).expect("held");
    assert!(frame < Frame(ASK), "a frame below the stamp: {frame:?}");
    let with = heads.iter().map(|h| (*h, [0; 32])).collect();
    donor.d.serve_image(joiner.key, frame, root, vec![9; 64], with, &mut donor.r);
    deliver(&mut donor, &mut joiner, now);
    assert_eq!(joiner.events, vec![ImageEvent::Refused { donor: donor.key, why: ImageRefusal::NotHeld }]);
    let c = donor.d.counters();
    assert_eq!((c.images_offered, c.image_refused), (0, 1));
    assert_eq!(donor.d.image_ask(joiner.key), None, "answered");
}

/// (M2 F5, fix (a)) `NotYet` (nothing at or above `at_least` within the donor's bound yet) reaches the joiner as is,
/// and costs the donor no re-step: the joiner's next ask surfaces at once, with no `t_peer` wait (`Busy`) as after an
/// answer.
#[test]
fn a_not_yet_refusal_reaches_the_joiner_and_leaves_no_t_peer_wait() {
    let (mut donor, mut joiner) = pair();
    let now = now_at(PRESENT);
    let least = Some(Frame(PRESENT + 30));
    joiner.d.ask_image(donor.key, LINE, Frame(PRESENT + 40), least, now);
    deliver(&mut donor, &mut joiner, now);
    let (asker, _) = donor
        .events
        .drain(..)
        .find_map(|e| match e {
            ImageEvent::Asked { asker, at_or_below, .. } => Some((asker, at_or_below)),
            _ => None,
        })
        .expect("an ask surfaced");
    let why = ImageRefusal::NotYet { retry_after_us: 500_000 };
    donor.d.refuse_image(asker, why);
    deliver(&mut donor, &mut joiner, now);
    assert_eq!(joiner.events, vec![ImageEvent::Refused { donor: donor.key, why }]);
    joiner.events.clear();
    let soon = now.plus(Duration::from_millis(500));
    joiner.d.ask_image(donor.key, LINE, Frame(PRESENT + 40), least, soon);
    deliver(&mut donor, &mut joiner, soon);
    assert!(matches!(donor.events.as_slice(), [ImageEvent::Asked { .. }]), "{:?}", donor.events);
    assert!(joiner.events.is_empty(), "no Busy: {:?}", joiner.events);
}

/// (M2 F5, fix (a)) An ask whose `at_least` is above its `at_or_below` asks for nothing: refused `NotHeld` there,
/// never surfaced.
#[test]
fn an_ask_with_at_least_above_its_bound_is_refused_not_held() {
    let (mut donor, mut joiner) = pair();
    let now = now_at(PRESENT);
    joiner.d.ask_image(donor.key, LINE, Frame(ASK), Some(Frame(ASK + 1)), now);
    deliver(&mut donor, &mut joiner, now);
    assert!(donor.events.is_empty(), "{:?}", donor.events);
    assert_eq!(joiner.events, vec![ImageEvent::Refused { donor: donor.key, why: ImageRefusal::NotHeld }]);
}

/// The joiner's ask to `other`, a donor that never answers: its message is dropped here (it has no peer in a pair).
fn ask_elsewhere(joiner: &mut Peer, other: MemberKey, now: HostTime) {
    joiner.d.ask_image(other, LINE, Frame(ASK), None, now);
    for o in joiner.d.tick(now, &CLOCK, &mut joiner.r, &mut joiner.s) {
        assert_eq!(o.to, other, "only the ask to the other donor goes out");
    }
}

/// (The deferred-donor item) The joiner asks the donor, then moves on and asks another donor (pe-app defers one that is
/// silent or far behind). The first donor's ask still stands, so its offer, when its hold ends, is taken, and the
/// import goes on from it. Red with an ask that drops the asks before it: the offer is stale.
#[test]
fn a_deferred_donor_s_offer_is_taken_after_another_donor_was_asked() {
    let (mut donor, mut joiner) = pair();
    let now = now_at(PRESENT);
    joiner.d.ask_image(donor.key, LINE, Frame(ASK), None, now);
    deliver(&mut donor, &mut joiner, now);
    assert!(donor.events.iter().any(|e| matches!(e, ImageEvent::Asked { .. })), "the ask surfaced: {:?}", donor.events);
    ask_elsewhere(&mut joiner, MemberKey([0xcc; 32]), now);
    let (frame, root, _) = serve(&mut donor).expect("held");
    deliver(&mut donor, &mut joiner, now);
    let offered = joiner.events.iter().any(|e| matches!(e, ImageEvent::Offered { donor: d, .. } if *d == donor.key));
    assert!(offered, "the deferred donor's offer is taken: {:?}", joiner.events);
    assert_eq!(joiner.d.counters().stale_replies, 0);
    joiner.events.clear();
    joiner.d.accept_offer(donor.key, &mut joiner.r, now);
    deliver(&mut donor, &mut joiner, now);
    assert_eq!(joiner.events, vec![ImageEvent::Imported { donor: donor.key, frame, root }]);
}

/// (The deferred-donor item, @engine-architect's gap) A donor pe-app declined (`refuse_offer`: given up, its link lost,
/// or its offer failed a check) has no ask left: its offer is stale, and is never put in hand where it would block the
/// other donor's. Its refusal is stale too.
#[test]
fn a_declined_donor_s_offer_is_stale_and_blocks_no_other() {
    let (mut donor, mut joiner) = pair();
    let now = now_at(PRESENT);
    joiner.d.ask_image(donor.key, LINE, Frame(ASK), None, now);
    deliver(&mut donor, &mut joiner, now);
    ask_elsewhere(&mut joiner, MemberKey([0xcc; 32]), now);
    joiner.d.refuse_offer(donor.key);
    serve(&mut donor).expect("held");
    deliver(&mut donor, &mut joiner, now);
    assert!(joiner.events.is_empty(), "nothing from the declined donor: {:?}", joiner.events);
    assert_eq!(joiner.d.counters().stale_replies, 1, "its offer is stale");
    // Asked again, the same donor is answered as any donor asked: its new ask stands.
    let later = now.plus(Config::default().t_peer + Duration::from_millis(1));
    joiner.d.ask_image(donor.key, LINE, Frame(ASK), None, later);
    deliver(&mut donor, &mut joiner, later);
    serve(&mut donor).expect("held");
    deliver(&mut donor, &mut joiner, later);
    let offered = joiner.events.iter().any(|e| matches!(e, ImageEvent::Offered { donor: d, .. } if *d == donor.key));
    assert!(offered, "asked again, its offer is taken: {:?}", joiner.events);
}
