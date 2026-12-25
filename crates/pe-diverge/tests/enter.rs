//! (Regions, step 2; divergence.md 4.5f, replica.md 6.4) Somebody comes in with what lies around their body, and the rest
//! follows while they are there: real replicas on both sides, pushes all along, some of them late. What is around the body is
//! the donor's to the bit from the start, nothing is vouched for until the world is whole, and from then on it is the donor's
//! world. How a pull orders what it fetches is tests/near.rs's.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_diverge::msg::Msg;
use pe_diverge::{Config, Diverge, ImageEvent, LostWhy};
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    ChainHead, ChainId, Class, DomainId, EntrySource, Frame, FrameClock, Hash, HoldAt, HostTime, LineId, MemberKey,
    ObjectId, Offset, Pos, Replica, SignedEntry,
};
use pe_sim::Transform;
use pe_world::components::{Collider, RigidBody, body_kind, shape_kind};
use pe_world::{BlobStore, GENESIS, Input, InputSettings, World, perm};

const LINE: LineId = LineId(Hash([7; 32]));
const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_000_000_000) };
/// The donor's present when it is asked.
const PRESENT: u64 = 160;
/// How far back an action may be stamped.
const LATE: u64 = 20;
/// Boxes on each side of the field, one each 4 m; every fourth moves.
const SIDE: u64 = 40;
const FLOOR: u64 = 1_000_000;
/// A shelf in the cell next to those around the body, and a loose box on its end, which lies in one of them.
const SHELF: u64 = 1_000_001;
const ON_IT: u64 = 1_000_002;
const SHELF_AT: [f64; 3] = [32.4, 5.0, 3.0];
const ON_IT_AT: [f64; 3] = [31.9, 5.35, 3.0];

/// Ids all over their space, as a game's random ones are.
fn oid(n: u64) -> ObjectId {
    ObjectId::from_u128(u128::from(n + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835))
}

fn at(p: [f64; 3]) -> Pos {
    Pos::ORIGIN.checked_add(Offset(p)).expect("in range")
}

/// Where box `k` of the field stands.
fn place(k: u64) -> [f64; 3] {
    let along = |n: u64| (n as f64 - SIDE as f64 / 2.0) * 4.0 + 1.0;
    [along(k % SIDE), 0.25, along(k / SIDE)]
}

fn moves(k: u64) -> bool {
    k.is_multiple_of(4)
}

/// A field of boxes on a floor of 200 m, and at each moving one's side a wall it can be pushed against.
fn world(keys: &TestKeys) -> World {
    let mut w = World::new(1, BlobStore::default());
    w.register_folders();
    w.go_by_cell(true);
    // As much as a push may be: the boxes are to move.
    let settings = InputSettings { push_budget: 1_000_000, ..w.input_settings() };
    w.set_input_settings(settings).expect("within what is allowed");
    for m in 0..2 {
        w.set_member(keys.key(m), perm::EDITOR | perm::ADMIN);
    }
    let maker = keys.key(0);
    let mut put = |id: ObjectId, p: [f64; 3], half: [f32; 3], moving: bool| {
        w.create(id, None, maker, GENESIS).expect("made");
        w.insert(id, Transform::at(at(p))).expect("placed");
        let kind = if moving { body_kind::DYNAMIC } else { body_kind::STATIC };
        w.insert(
            id,
            RigidBody {
                kind,
                friction: 0.6,
                gravity_scale: 1.0,
                may_sleep: 1,
                density: 200.0,
                ..RigidBody::STATIC_DEFAULT
            },
        )
        .expect("a body");
        w.insert(id, Collider { kind: shape_kind::BOX, size: half, ..Collider::default() }).expect("a shape");
    };
    put(oid(FLOOR), [0.0, -0.5, 0.0], [100.0, 0.5, 100.0], false);
    put(oid(SHELF), SHELF_AT, [0.8, 0.1, 0.3], false);
    put(oid(ON_IT), ON_IT_AT, [0.25; 3], true);
    for k in 0..SIDE * SIDE {
        put(oid(k), place(k), [0.25; 3], moves(k));
    }
    w
}

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
    now: u64,
}

impl Source {
    fn arrive(&mut self, e: SignedEntry) {
        let f = e.entry.stamp;
        let at = self.entries.entry(f).or_default();
        at.push(e);
        at.sort_by_key(|e| (e.entry.chain, e.entry.seq));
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
        Some(Frame(self.now.saturating_sub(LATE)))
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

struct Peer {
    key: MemberKey,
    d: Diverge,
    r: ReplicaImpl<PeWorld>,
    s: Source,
    events: Vec<ImageEvent>,
    /// What it signed.
    signed: BTreeMap<Frame, Hash>,
}

/// The donor (0) and whoever comes in (1), with a line between them.
struct Two {
    p: [Peer; 2],
    line: VecDeque<(u64, usize, Vec<u8>)>,
    /// The bytes a tick carries to whoever comes in, and when what is under way is all there.
    wide: usize,
    busy_until: u64,
    /// The donor answers nothing, or what this makes of it.
    dark: bool,
    lie: Option<fn(Msg) -> Msg>,
    tick: u64,
    authors: [EntryBuilder; 2],
    random: u64,
    pushes: u64,
    /// Whom the donor owes an answer, for a state up to when, and whether that is being made.
    waiting: Option<(MemberKey, Frame, bool)>,
    stands: Pos,
    /// The signed frame and its root.
    given: Option<(Frame, Hash)>,
}

impl Two {
    fn new() -> Two {
        let keys = TestKeys::new(9, 2);
        let world = world(&keys);
        let p = [0, 1].map(|i| {
            let mut config =
                ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
            (config.cut_every, config.sig_every) = (8, 24);
            // Whoever comes in has nothing of it.
            let mut bare = World::new(1, BlobStore::default());
            bare.go_by_cell(true);
            let world = if i == 0 { world.clone() } else { bare };
            let r = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
            let r = r.with_threaded_reruns(None).with_hold_thread(None).with_swaps(15);
            let mut d = Diverge::new(keys.key(i), Config::default());
            d.set_members(&[keys.key(0), keys.key(1)]);
            d.set_line(LINE);
            Peer { key: keys.key(i), d, r, s: Source::default(), events: Vec::new(), signed: BTreeMap::new() }
        });
        let authors = [0, 1].map(|i| EntryBuilder::on_line(&keys, i, LINE));
        let mut two = Two {
            p,
            line: VecDeque::new(),
            // 2.4 Mbit/s: the field takes some seconds.
            wide: 5_000,
            busy_until: 0,
            dark: false,
            lie: None,
            tick: 0,
            authors,
            random: 0x2545_F491_4F6C_DD1D,
            pushes: 0,
            waiting: None,
            stands: at([3.0, 0.0, 3.0]),
            given: None,
        };
        while two.tick < PRESENT {
            two.step();
        }
        two
    }

    fn next(&mut self, n: u64) -> u64 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        self.random % n
    }

    /// One of the boxes is pushed, by one of the two; the second one's come up to 12 frames late.
    fn push(&mut self) {
        let who = self.next(2) as usize;
        let k = 4 * self.next(SIDE * SIDE / 4);
        let mut along = || self.next(80) as f32 - 40.0;
        let impulse = [along(), 10.0, along()];
        // Each author's stamps rise: one push in 15 frames, at most 12 late.
        let stamp = if who == 0 { self.tick + 1 } else { self.tick.saturating_sub(self.random % 12).max(1) };
        let input = Input::Push { object: oid(k), impulse, at: None };
        let e = self.authors[who].next(Class::Input, Frame(stamp), Bytes::from(input.encode()));
        self.p.iter_mut().for_each(|p| p.s.arrive(e.clone()));
        self.pushes += 1;
    }

    fn has_entered(&self) -> bool {
        self.p[1].events.iter().any(|e| matches!(e, ImageEvent::Entered { .. } | ImageEvent::Imported { .. }))
    }

    fn is_whole(&self) -> bool {
        self.p[1].events.iter().any(|e| matches!(e, ImageEvent::Imported { .. }))
    }

    fn step(&mut self) {
        self.tick += 1;
        if self.tick.is_multiple_of(15) {
            self.push();
        }
        let (now, f) = (CLOCK.host_time_of(Frame(self.tick)), Frame(self.tick));
        let entered = self.has_entered();
        for (i, p) in self.p.iter_mut().enumerate() {
            p.s.now = self.tick;
            // Whoever comes in runs nothing before they are in.
            if i == 1 && !entered {
                continue;
            }
            p.r.advance(f, &mut p.s);
            assert_eq!(p.r.faults(), 0, "{i} at {f:?}");
            let h = p.s.horizon();
            for due in Replica::sig_points_due(&mut p.r, h, 64, &p.s) {
                p.signed.insert(due.frame, due.root);
            }
        }
        let n = self.line.iter().take_while(|m| m.0 <= self.tick).count();
        for (_, to, bytes) in self.line.drain(..n).collect::<Vec<_>>() {
            let from = self.p[1 - to].key;
            let p = &mut self.p[to];
            p.d.receive(from, &bytes, &mut p.r, &mut p.s, now, &CLOCK).expect("a message");
            self.drive(to, now);
        }
        self.p[1].d.stands_at(self.stands);
        for i in 0..2 {
            let p = &mut self.p[i];
            for o in p.d.tick(now, &CLOCK, &mut p.r, &mut p.s) {
                if i == 0 && self.dark {
                    continue;
                }
                let bytes = match self.lie.filter(|_| i == 0) {
                    Some(lie) => {
                        lie(Msg::decode(&o.bytes).expect("it reads back")).encode().expect("a message").to_vec()
                    }
                    None => o.bytes.to_vec(),
                };
                self.busy_until = self.busy_until.max(self.tick) + (bytes.len() / self.wide) as u64;
                let when = if i == 0 { self.busy_until } else { self.tick };
                self.line.push_back((when + 3, 1 - i, bytes));
            }
            self.drive(i, now);
        }
        self.line.make_contiguous().sort_by_key(|m| m.0);
        self.hold();
        // The jobs have threads: a tick takes them a moment too.
        std::thread::sleep(Duration::from_millis(if self.tick < PRESENT { 0 } else { 2 }));
    }

    fn ask(&mut self) {
        let (donor, now) = (self.p[0].key, CLOCK.host_time_of(Frame(self.tick)));
        // As pe-app does, no frame that an action could still come for: it would lack that for good.
        self.p[1].d.ask_image(donor, LINE, Frame(self.tick - 13), None, now);
    }

    /// The donor's state for whoever asked, once it is held.
    fn hold(&mut self) {
        let Some((asker, below, making)) = self.waiting else { return };
        let p = &mut self.p[0];
        let held = match making {
            true => Replica::hold_done(&mut p.r).unwrap_or(HoldAt::Pending),
            false => Replica::hold_at(&mut p.r, below, None, &p.s),
        };
        match held {
            HoldAt::Pending => self.waiting = Some((asker, below, true)),
            HoldAt::Held(frame, root, heads) => {
                let with = heads.iter().map(|h| (*h, [0; 32])).collect();
                p.d.serve_image_to(asker, frame, root, vec![9; 64], with, Some(self.stands), &mut p.r);
                (self.waiting, self.given) = (None, Some((frame, root)));
            }
            HoldAt::Nothing => panic!("the donor has nothing to give"),
            // A re-run is on its way there: again in the next tick.
            HoldAt::Stale | HoldAt::NotYet { .. } | HoldAt::Lacking { .. } => {
                self.waiting = Some((asker, below, false));
            }
        }
    }

    fn drive(&mut self, i: usize, now: HostTime) {
        for ev in self.p[i].d.image_events() {
            match &ev {
                ImageEvent::Asked { asker, at_or_below, .. } => self.waiting = Some((*asker, *at_or_below, false)),
                ImageEvent::Offered { donor, .. } => {
                    let history = self.has_entered() || self.p[1].r.frame() > Frame(0);
                    let p = &mut self.p[1];
                    match history {
                        true => p.d.accept_history(*donor, &mut p.r, now),
                        false => {
                            p.d.accept_near(*donor, &mut p.r, now);
                            p.d.may_enter();
                        }
                    }
                }
                _ => {}
            }
            self.p[i].events.push(ev);
        }
    }

    /// Steps until `done`, at most `most` ticks.
    fn until(&mut self, what: &str, most: u64, done: impl Fn(&Two) -> bool) {
        let end = self.tick + most;
        while !done(self) {
            assert!(self.tick < end, "never {what}: {:?}, {:?}", self.p[1].events, self.p[1].d.counters());
            self.step();
        }
    }

    /// The boxes within `metres` of the body in the donor's world, by what each side has of them.
    fn differ(&self, metres: f64) -> Vec<ObjectId> {
        let of = |p: &Peer, id: ObjectId| {
            let ph = p.r.physics();
            (ph.pose(id).ok(), ph.velocity(id).ok(), p.r.world().world().store().get::<Transform>(id).copied())
        };
        let near = |k: &u64| {
            let [x, _, z] = place(*k);
            (x - 3.0).hypot(z - 3.0) < metres
        };
        let ids: Vec<ObjectId> = (0..SIDE * SIDE).filter(near).map(oid).chain([oid(FLOOR)]).collect();
        assert!(ids.len() > 10);
        ids.into_iter().filter(|id| of(&self.p[0], *id) != of(&self.p[1], *id)).collect()
    }

    /// What the two worlds don't have alike now, for the message of a failed test.
    fn which_differ(&self) -> String {
        let [a, b] = [0, 1].map(|i| self.p[i].r.world().world());
        let all = |w: &World| w.store().objects().collect::<Vec<_>>();
        let only = |x: &World, y: &World| all(x).iter().filter(|id| !y.store().exists(**id)).count();
        let nth = |id: &ObjectId| (0..=ON_IT).find(|k| oid(*k) == *id);
        let otherwise = self.differ(1e9);
        let at = |p: &Peer, id: ObjectId| {
            (p.r.world().world().store().get::<Transform>(id).copied(), p.r.physics().velocity(id).ok())
        };
        let first: Vec<_> =
            otherwise.iter().take(4).map(|id| (nth(id), at(&self.p[0], *id), at(&self.p[1], *id))).collect();
        format!(
            "only the donor's {}, only here {}, a part {}, global {}, differ {}: {first:?}",
            only(a, b),
            only(b, a),
            b.is_part(),
            a.physics_global() == b.physics_global(),
            otherwise.len()
        )
    }

    /// Both have the same root wherever both have one, from `from` on, and there are some.
    fn roots_agree(&mut self, from: Frame) {
        let mut compared = 0;
        for f in (from.0..=self.tick).filter(|f| f.is_multiple_of(8)) {
            let (a, b) = (self.p[0].r.grid_root(Frame(f)), self.p[1].r.grid_root(Frame(f)));
            if let (Some(a), Some(b)) = (a, b) {
                assert_eq!(a, b, "at {f}, now {}: {}", self.tick, self.which_differ());
                compared += 1;
            }
        }
        assert!(compared >= 3, "{compared} roots compared");
    }

    /// Both step on for three seconds, and are the same at the end, what they signed included.
    fn is_the_donor_s(&mut self) {
        let from = self.tick;
        self.until("three seconds on", 180, |t| t.tick >= from + 180 && t.p[1].r.frame() == Frame(t.tick));
        self.roots_agree(Frame(from + 60));
        let (a, b) = (&self.p[0].signed, &self.p[1].signed);
        let both: Vec<_> = b.iter().filter_map(|(f, r)| a.get(f).map(|x| (f, r, x))).collect();
        let r = &self.p[1].r;
        let why = (Replica::first_unvouched(r), Replica::rerun_status(r), Replica::sig_counts(r));
        let signed = (a.keys().next_back(), b.keys().collect::<Vec<_>>());
        println!("at {}: both signed {}, {signed:?}; {why:?}", self.tick, both.len());
        assert!(both.len() >= 3 && both.iter().all(|(_, r, x)| r == x), "{both:?}");
        assert_eq!(Replica::first_unvouched(&self.p[1].r), None);
    }
}

/// What is around the body is there after a moment and is the donor's to the bit; the rest comes in while both go on. Until all
/// of it is here nothing is signed, given or settled from the signed frame on; then the two have the same roots.
#[test]
fn whoever_comes_in_has_their_surroundings_first_and_vouches_for_nothing_until_the_world_is_whole() {
    let mut two = Two::new();
    two.ask();
    two.until("in", 3_000, |t| t.has_entered());
    assert!(!two.is_whole(), "all of it came at once: the test needs a slower line");
    let (frame, _) = two.given.expect("the donor gave one");
    let entered = two.tick;
    let (mut seen, mut looked) = (0, 0);
    while !two.is_whole() {
        assert!(two.tick < entered + 6_000, "never whole: {:?}", two.p[1].events);
        two.step();
        if two.is_whole() {
            break;
        }
        assert_eq!(Replica::first_unvouched(&two.p[1].r), Some(frame), "at {}", two.tick);
        assert!(two.p[1].signed.is_empty(), "signed at {}: {:?}", two.tick, two.p[1].signed);
        assert!(two.p[1].r.world().world().is_part(), "the world itself knows, for whatever goes over all of it");
        let here = two.p[1].r.world().world().store().objects().count() as u64;
        assert!(here >= seen, "it had more of it before");
        seen = here;
        // Once it has caught up, and no late push waits for its frame to be stepped again on either side.
        if two.p[1].r.frame() == Frame(two.tick) && two.tick > entered + 30 && two.tick % 15 == 14 {
            assert_eq!(two.differ(10.0), [], "around the body, at {}", two.tick);
            looked += 1;
        }
    }
    let p = &mut two.p[1];
    let refused = Replica::hold_at(&mut p.r, Frame(frame.0 + 8), None, &p.s);
    println!(
        "in after {} ticks, whole after {}, {} portions, {seen} objects before the last, {looked} looks, {} pushes",
        entered - PRESENT,
        two.tick - PRESENT,
        two.p[1].d.counters().portions_given,
        two.pushes
    );
    assert!(two.p[1].d.counters().portions_given >= 3 && looked > 3);
    assert!(!matches!(refused, HoldAt::Nothing), "a whole world is given on");
    assert!(!two.p[1].r.world().world().is_part());
    two.is_the_donor_s();
}

/// A world that isn't whole is given to nobody, whatever frame they ask for.
#[test]
fn a_part_of_a_world_is_given_to_nobody() {
    let mut two = Two::new();
    two.ask();
    two.until("in", 3_000, |t| t.has_entered());
    let (frame, _) = two.given.expect("the donor gave one");
    two.until("a while on", 200, |t| t.is_whole() || t.p[1].r.frame() > Frame(frame.0 + 60));
    assert!(!two.is_whole(), "the test needs a slower line");
    for f in [frame.0, frame.0 + 8, two.tick] {
        let p = &mut two.p[1];
        let mut held = Replica::hold_at(&mut p.r, Frame(f), None, &p.s);
        while held == HoldAt::Pending {
            std::thread::sleep(Duration::from_millis(1));
            held = Replica::hold_done(&mut p.r).unwrap_or(HoldAt::Pending);
        }
        assert!(!matches!(held, HoldAt::Held(..)), "{f}: {held:?}");
    }
}

/// Nor does it go on as if what is here were all there is, with nobody left to give the rest. Red with only the last action it
/// lacks asked about.
#[test]
fn a_part_of_a_world_is_never_started_over() {
    let mut two = Two::new();
    two.ask();
    two.until("in", 3_000, |t| t.has_entered());
    assert!(!two.is_whole(), "the test needs a slower line");
    let p = &mut two.p[1];
    let why = Replica::start_over(&mut p.r, &p.s).expect_err("it is a part");
    assert!(why.later && why.why.contains("still on its way"), "{why:?}");
    assert!(Replica::is_part(&p.r));
}

/// The donor's bodies are no good, and it is left before anything of it is in. The next one gives the same frame with the same root,
/// here the same donor turned honest: nothing of the first one's stays in, and nobody is refused for it. Red with the second
/// one's first portion added to what the first one gave.
#[test]
fn what_one_giver_got_wrong_isn_t_held_against_the_next() {
    let mut two = Two::new();
    two.lie = Some(|m| match m {
        Msg::GroupsReply { at, root, part } => Msg::GroupsReply { at, root, part: part.slice(..part.len() / 2) },
        m => m,
    });
    two.ask();
    two.until("left", 3_000, |t| t.p[1].events.iter().any(|e| matches!(e, ImageEvent::Lost { .. })));
    assert!(matches!(two.p[1].events.last(), Some(ImageEvent::Lost { why: LostWhy::BadParts, .. })));
    assert!(!two.has_entered());
    let given = two.given.expect("the donor gave one");
    two.lie = None;
    let quiet = two.tick + 120;
    two.until("quiet", 200, |t| t.tick >= quiet);
    two.p[1].events.clear();
    let (donor, now) = (two.p[0].key, CLOCK.host_time_of(Frame(two.tick)));
    two.p[1].d.ask_image(donor, LINE, given.0, None, now);
    two.until("in", 3_000, |t| t.has_entered());
    assert_eq!(two.given, Some(given), "the very same frame");
    two.until("whole", 6_000, |t| t.is_whole());
    assert!(!two.p[1].events.iter().any(|e| matches!(e, ImageEvent::Lost { .. })), "{:?}", two.p[1].events);
    two.is_the_donor_s();
}

/// A loose box lies on the end of a shelf in the next cell, which isn't near: the shelf comes with the box, its object too, and the
/// box stays up. Red with the shelf's body alone.
#[test]
fn what_a_box_lies_on_comes_with_it_from_the_next_cell() {
    let mut two = Two::new();
    let near = pe_seams::Near { at: two.stands, metres: 16, eighths: 1 };
    let places = pe_world::places::Places::new(two.p[0].r.world().world());
    let has = |id: u64| near.has(&places.cell(oid(id)).expect("a place"));
    assert_eq!((has(ON_IT), has(SHELF)), (true, false), "the test needs the two in other cells");
    let up = |p: &Peer| p.r.world().world().store().get::<Transform>(oid(ON_IT)).map(|t| t.pos[1]);
    assert!(up(&two.p[0]).is_some_and(|y| y > 5.3), "it lies there: {:?}", up(&two.p[0]));
    two.ask();
    two.until("in", 3_000, |t| t.has_entered());
    assert!(!two.is_whole(), "the test needs a slower line");
    for _ in 0..90 {
        two.step();
        assert!(up(&two.p[1]).is_some_and(|y| y > 5.3), "it fell, at {}: {:?}", two.tick, up(&two.p[1]));
    }
}

/// The donor falls silent with half of the world given. What is here goes on, still vouched for by nobody, and a history fetch
/// from it, once it is back, brings the whole world.
#[test]
fn a_donor_lost_on_the_way_leaves_what_is_here_and_the_whole_world_can_still_be_fetched() {
    let mut two = Two::new();
    two.ask();
    two.until("in", 3_000, |t| t.has_entered());
    let (frame, _) = two.given.expect("the donor gave one");
    two.dark = true;
    two.until("given up", 6_000, |t| t.p[1].events.iter().any(|e| matches!(e, ImageEvent::Lost { .. })));
    assert!(!two.is_whole());
    assert_eq!(Replica::first_unvouched(&two.p[1].r), Some(frame));
    assert!(two.p[1].signed.is_empty());
    two.dark = false;
    two.p[1].events.clear();
    // Whatever was still on its way is old by now.
    let quiet = two.tick + 120;
    two.until("quiet", 200, |t| t.tick >= quiet);
    let before = Replica::rerun_status(&two.p[1].r).history_swaps;
    two.ask();
    two.until("swapped in", 6_000, |t| Replica::rerun_status(&t.p[1].r).history_swaps > before);
    // What came late meanwhile is stepped again from there on.
    two.until("caught up", 6_000, |t| {
        let s = Replica::rerun_status(&t.p[1].r);
        s.job.is_none() && !s.under_way
    });
    two.is_the_donor_s();
}
