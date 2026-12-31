//! (Regions, step 4a) What somebody nobody hears from may have changed is open, wherever it has gone since; all the rest isn't.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::noted::{Noted, Span};
use pe_seams::presence::{Centres, ORDINARY};
use pe_seams::returning::Returns;
use pe_seams::statement::{OpenParts, Silent};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::told::Said;
use pe_seams::{
    Admit, CellKey, Class, DomainId, EntryRef, EntrySource, Frame, Hash, HostTime, MemberKey, ObjectId, Offset,
    Outcome, Pos, Replica, SignedEntry, SimRate,
};
use pe_sim::{Component, Transform};
use pe_world::components::{Access, Collider, Light, RigidBody, shape_kind};
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::{BlobStore, GENESIS, Input, InputSettings, World, perm};

/// Slides out of the silent player's places and hits [`HIT`].
const SLIDES: u128 = 20;
/// Flies, and is outside after the first frame of which nobody knows what that player did.
const FLIES: u128 = 21;
const HIT: u128 = 22;
/// Rests in that player's places.
const INSIDE: u128 = 23;
const FAR: u128 = 24;
/// Has no body.
const LAMP: u128 = 25;
/// The first frame of which that player's actions aren't known.
const FROM: u64 = 6;
/// As light as this, the pushes are no more than a player may do in a second.
const MASS: f32 = 10.0;

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn pos(x: f64, y: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, y, 16.0])).expect("in range")
}

/// With the other player a member from the start, and so everywhere until they sign a place, or `new` to a world that has places
/// already, and so nowhere.
fn genesis(keys: &TestKeys, new: bool) -> World {
    let mut w = World::new(1, BlobStore::default());
    let k = keys.key(0);
    let rights = perm::EDITOR | perm::ADMIN;
    w.set_member(k, rights);
    if !new {
        w.set_member(keys.key(1), rights);
    }
    w.create(oid(8), None, k, GENESIS).expect("made");
    w.set_access(oid(8), Access::default()).expect("the settings");
    w.set_sim_range(1).expect("a range");
    let settings = InputSettings { push_budget: 1_000_000, ..w.input_settings() };
    w.set_input_settings(settings).expect("within what is allowed");
    let mut make = |id: u128, at: Pos, body: RigidBody, half: [f32; 3]| {
        let id = oid(id);
        w.create(id, None, k, GENESIS).expect("made");
        w.insert(id, Transform::at(at)).expect("placed");
        w.insert(id, body).expect("a body");
        w.insert(id, Collider { kind: shape_kind::BOX, size: half, ..Collider::default() }).expect("a shape");
    };
    make(1, pos(144.0, -0.5), RigidBody::STATIC_DEFAULT, [200.0, 0.5, 20.0]);
    // It is pushed at frame 3, so it moves from the start of frame 4 on.
    let step = 60.0 / f64::from(SimRate::DEFAULT.hz());
    let flies = pos(96.0 - (FROM as f64 - 3.0 + 0.5) * step, 10.0);
    for (id, at) in [
        (SLIDES, pos(90.0, 0.25)),
        (FLIES, flies),
        (HIT, pos(100.0, 0.25)),
        (INSIDE, pos(50.0, 0.25)),
        (FAR, pos(180.0, 0.25)),
    ] {
        make(id, at, RigidBody { density: MASS / 0.125, ..RigidBody::default() }, [0.25; 3]);
    }
    w.create(oid(LAMP), None, k, GENESIS).expect("made");
    w.insert(oid(LAMP), Transform::at(pos(150.0, 3.0))).expect("placed");
    w.insert(oid(LAMP), Light::default()).expect("a light");
    if new {
        w.end_frame(Frame(0));
        w.set_member(keys.key(1), rights);
    }
    w
}

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
    /// Up to where every action is here.
    known: u64,
}

impl Source {
    fn add(&mut self, e: SignedEntry) {
        let f = e.entry.stamp;
        self.entries.entry(f).or_default().push(e);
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
        // As in the game: states are kept for long.
        Some(Frame(self.known))
    }
}

const CLOCK: MockClock = MockClock { rate: SimRate::DEFAULT, start: HostTime(1_234_567_891) };

struct Game {
    r: ReplicaImpl<PeWorld>,
    source: Source,
    by: EntryBuilder,
    other: EntryBuilder,
    /// Stands at 48 m, so everything from 0 to 96 m is in range.
    away: MemberKey,
    /// Stands at 144 m.
    me: MemberKey,
}

impl Game {
    fn new() -> Game {
        Game::with(48.0, false)
    }

    /// The other player signs in frame 2 that they are at `x` metres, `new` or there from the start ([`genesis`]), and pushes what is
    /// to move: only somebody near it may.
    fn with(x: f64, new: bool) -> Game {
        Game::made(x, new, u64::MAX)
    }

    /// `cap`: how far back the live line itself goes. What comes from before that is stepped again beside it, as in the game.
    fn made(x: f64, new: bool, cap: u64) -> Game {
        let keys = TestKeys::new(41, 2);
        Game::of(&keys, genesis(&keys, new), x, cap)
    }

    /// The same in the world `w`.
    fn of(keys: &TestKeys, w: World, x: f64, cap: u64) -> Game {
        let mut config = ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        (config.on_loop_cap, config.cut_every) = (cap, if cap == u64::MAX { config.cut_every } else { STATED });
        if cap != u64::MAX {
            // One a second, or the oldest that can be stepped again would be from ten seconds before.
            config.kept.every = 60;
        }
        let r = ReplicaImpl::new(PeWorld::new(w, DomainId(0)), config).expect("a replica");
        let r = if cap == u64::MAX { r } else { r.with_reruns().with_swaps(15) };
        let [by, other] = [0, 1].map(|n| EntryBuilder::new(keys, n));
        let mut g = Game { r, source: Source::default(), by, other, away: keys.key(1), me: keys.key(0) };
        let stands = |x| Input::Present {
            centres: Centres::of(pos(x, 1.0), ORDINARY).expect("a place"),
            jumps: false,
            angle: None,
        };
        // From 96 to 192 m, so somebody is everywhere.
        g.add(2, stands(144.0));
        g.source.add(g.other.next(Class::Input, Frame(2), Bytes::from(stands(x).encode())));
        for (id, v) in [(SLIDES, 20.0), (FLIES, 60.0)] {
            let push = Input::Push { object: oid(id), impulse: [v * MASS, 0.0, 0.0], at: None };
            g.source.add(g.other.next(Class::Input, Frame(3), Bytes::from(push.encode())));
        }
        g
    }

    fn add(&mut self, f: u64, input: Input) {
        self.source.add(self.by.next(Class::Input, Frame(f), Bytes::from(input.encode())));
    }

    fn to(&mut self, f: u64) {
        self.r.advance(Frame(f), &mut self.source);
        assert_eq!((self.r.frame(), self.r.faults()), (Frame(f), 0));
    }

    fn silent(&self, acts: u64, fits: u64) -> Silent {
        Silent { who: self.away, acts: Frame(acts), fits: Frame(fits) }
    }

    fn open(&self) -> Option<OpenParts> {
        self.r.open_parts()
    }

    /// From when on the place where it lies is open. Nothing is while nobody who was somewhere is silent.
    fn since(&self, id: u128) -> Option<u64> {
        let cell = self.r.world().world().places().cell(oid(id)).expect("it is somewhere");
        self.open()?.since(&cell).map(|f| f.0)
    }

    fn poses(&self) -> Vec<Option<Transform>> {
        let store = self.r.world().world().store();
        [SLIDES, FLIES, HIT, INSIDE, FAR].map(|x| store.get::<Transform>(oid(x)).copied()).to_vec()
    }
}

/// Red with only what lies in the places of the silent one open, with the marks made at the end of a step only (what flies is
/// gone by then), and with them made only from the last known action on.
#[test]
fn what_a_silent_one_may_have_changed_is_open_wherever_it_went() {
    let (mut g, mut same) = (Game::new(), Game::new());
    [&mut g, &mut same].into_iter().for_each(|g| g.to(60));
    let hit = g.r.world().world().store().world_transform(oid(HIT)).expect("placed").pos;
    assert!((hit - pos(100.0, 0.25)).0[0] > 0.5, "it was hit");
    assert!(g.open().is_none());
    // Their actions are known for longer than their statements fit: what was computed there in between, nobody compared.
    let silent = g.silent(40, FROM - 1);
    g.r.go_on_without(&[silent]);
    g.to(61);
    same.to(61);
    assert_eq!([SLIDES, FLIES, HIT, INSIDE].map(|x| g.since(x)), [Some(FROM); 4]);
    assert_eq!(g.since(FAR), None);
    assert_eq!(g.poses(), same.poses(), "marks change nothing");
    // A late entry far away steps it all again, with the marks.
    for g in [&mut g, &mut same] {
        g.add(50, Input::Push { object: oid(FAR), impulse: [0.0, 40.0, 0.0], at: None });
        g.to(70);
    }
    assert_eq!([SLIDES, FLIES, HIT, INSIDE].map(|x| g.since(x)), [Some(FROM); 4]);
    assert_eq!(g.since(FAR), None);
    assert_eq!(g.poses(), same.poses());
    // They are back.
    g.r.go_on_without(&[]);
    g.to(80);
    assert!(g.open().is_none());
    assert_eq!(g.r.physics().waiting().count(), 0);
}

/// Somebody falls silent again while another one has been gone all along, and then turns out to be known for less than was thought.
/// Each time what left their place is open as it was the first time. Red with one number for each person.
#[test]
fn who_falls_silent_again_is_waited_for_again() {
    let mut g = Game::new();
    g.to(60);
    let gone = Silent { who: TestKeys::new(42, 1).key(0), acts: Frame(20), fits: Frame(20) };
    let away = g.silent(40, FROM - 1);
    let left = [SLIDES, FLIES, HIT];
    for (f, silent, open) in [
        (61, vec![gone, away], true),
        (62, vec![gone], false),
        (63, vec![gone, away], true),
        (64, vec![gone], false),
        (65, vec![gone, g.silent(58, 58)], false),
        (66, vec![gone, away], true),
    ] {
        g.r.go_on_without(&silent);
        g.to(f);
        assert_eq!(left.map(|x| g.since(x)), [open.then_some(FROM); 3], "frame {f}");
    }
}

/// How often a frame is stated in [`Game::on`]: the states of the newest twelve of these stay in any case.
const STATED: u64 = 6;
/// The last settled frame in [`Game::on`], and the frame that game has come to when somebody falls silent.
const SETTLED: u64 = 360;
const FALLS_SILENT: u64 = 400;

impl Game {
    /// A game in which what is late is stepped again beside it and only what may still change is kept, at [`FALLS_SILENT`].
    fn on() -> Game {
        let mut g = Game::made(48.0, false, 12);
        (1..=FALLS_SILENT).for_each(|f| g.settles(f, (f / 60 * 60).min(SETTLED)));
        assert!(g.r.rerun_status().lost.is_none());
        g
    }

    /// To `f`, with all in that is stepped again beside it. `settled`: up to where all has settled.
    fn settles(&mut self, f: u64, settled: u64) {
        pe_seams::Replica::states_as(&mut self.r, self.me, STATED, Some(Frame(settled)));
        self.source.known = f.saturating_sub(20);
        for _ in 0..1_000 {
            self.r.advance(Frame(f), &mut self.source);
            let s = self.r.rerun_status();
            let is_in = s.job.is_none() && (!s.under_way || s.replaced.is_some() || s.lost.is_some());
            if self.r.frame() == Frame(f) && is_in {
                return;
            }
        }
        panic!("frame {f}: {:?}", self.r.rerun_status());
    }

    /// Whether nothing is stepped again beside it any more.
    fn is_in(&self) -> bool {
        let s = self.r.rerun_status();
        s.job.is_none() && s.lacking_from.is_none()
    }

    /// To `f` while nothing settles, so every state is kept that something may be stepped again from: with all in that is stepped again beside it, or in no more than so many turns.
    fn stands(&mut self, f: u64, turns: usize) {
        self.source.known = 0;
        for _ in 0..turns {
            pe_seams::Replica::states_as(&mut self.r, self.me, STATED, Some(Frame(0)));
            self.r.advance(Frame(f), &mut self.source);
            if self.r.frame() == Frame(f) && self.is_in() {
                return;
            }
        }
    }

    fn lost_nothing(&self, what: &str) {
        let status = self.r.rerun_status();
        let why = status.lost_why.map(|w| w.to_string());
        assert_eq!((status.lost, self.r.lacks_from_before()), (None, false), "{what}: {why:?}");
    }
}

/// (@engine-architect, @light-bounce, @chunks-reviewer) Somebody falls silent who is known only up to a frame that nobody can step again any more: they have just come in or come
/// back and nothing of theirs could be compared yet, or what had settled has gone back because something came late, or not all that they did is here. What is theirs is open from
/// the oldest frame that is still kept, and nobody loses their world for it. Once they are back, what they did meanwhile comes in, and nothing is lost for that either. Red with it stepped again from where they were
/// known last: that was lost, and with it all that this machine had to say. The second one also with it open from the last settled frame.
#[test]
fn who_was_last_heard_before_all_that_is_kept_loses_nobody_their_world() {
    for (what, acts, fits, settled) in [
        ("nothing compared yet", 380, 60, SETTLED),
        ("what had settled went back", 380, 300, 300),
        ("not all they did is here", 44, 300, SETTLED),
    ] {
        let mut g = Game::on();
        let silent = [g.silent(acts, fits)];
        for f in FALLS_SILENT + 1..=430 {
            g.r.go_on_without(&silent);
            g.settles(f, settled);
        }
        g.lost_nothing(what);
        let apart = Returns::apart(&g.r).expect("somebody is silent");
        assert!((SETTLED - 60..=SETTLED).contains(&apart.0), "{what}: {apart:?}");
        assert!(g.open().is_some_and(|o| o.silent.len() == 1), "{what}");

        // They are back, with what they did while nobody heard them. It's far from this machine's player, who doesn't work it out: their copy of the box is as it was, and known to
        // be old, until somebody says how it is.
        let x = |g: &Game| {
            (g.r.world().world().store().world_transform(oid(INSIDE)).expect("placed").pos - Pos::ORIGIN).0[0]
        };
        let was = x(&g);
        g.r.go_on_without(&[]);
        let push = Input::Push { object: oid(INSIDE), impulse: [5.0 * MASS, 0.0, 0.0], at: None };
        g.source.add(g.other.next(Class::Input, Frame(410), Bytes::from(push.encode())));
        (431..=500).for_each(|f| g.settles(f, settled));
        g.lost_nothing(what);
        assert!(x(&g) == was && g.r.world().world().is_copy(oid(INSIDE)), "{what}: {was} and {}", x(&g));
        assert!(g.open().is_none(), "{what}");
    }
}

/// (@chunks-reviewer) Somebody is silent, and then turns out to be known only up to a frame from before all that is kept. Then all that can still be stepped again is open, not
/// only what was open before. Red with that kept as it was.
#[test]
fn of_whom_less_is_known_than_was_thought_all_that_is_kept_is_open() {
    let mut g = Game::on();
    for (f, fits, open) in [(401, 380, 380..=380), (402, 60, SETTLED - 60..=SETTLED), (403, 50, SETTLED - 60..=SETTLED)]
    {
        let silent = g.silent(380, fits);
        g.r.go_on_without(&[silent]);
        g.settles(f, SETTLED);
        g.lost_nothing("known for less");
        let apart = Returns::apart(&g.r).expect("somebody is silent");
        assert!(open.contains(&apart.0), "frame {f}: {apart:?}");
    }
}

/// (Case 33, @provenance-eng) Somebody has been silent for long, and what they said or did in the meantime comes at last: they are known further than before, but only up to a frame that nobody
/// can step again any more. More than need be stays open then, and nothing is lost. Once they are known up to one that can be, only what is from there on is open. Red with it stepped
/// again from there all the same: that was lost, and this player went over to the others' world.
#[test]
fn who_is_known_further_after_a_long_silence_loses_nobody_their_world() {
    let mut g = Game::on();
    for f in FALLS_SILENT + 1..=900 {
        let silent = g.silent(380, 380);
        g.r.go_on_without(&[silent]);
        g.settles(f, (f / 60 * 60 - 60).max(SETTLED));
    }
    g.lost_nothing("silent for long");
    let since = Returns::apart(&g.r).expect("somebody is silent");
    for (f, known) in [(901, 450), (902, 460), (903, 895)] {
        let silent = g.silent(known, known);
        g.r.go_on_without(&[silent]);
        g.settles(f, 840);
        g.lost_nothing(&format!("known up to {known}"));
        assert_eq!(Returns::apart(&g.r), Some(since), "{known}: both sides' time apart begins where it did");
        assert!(g.open().is_some_and(|o| o.silent.len() == 1), "{known}");
    }
}

/// (The first game about returns with three players, @provenance-eng) Somebody who had been away is heard again. What they do from then on goes in at once, but the two aren't one yet, so all goes on settling
/// without them. Six seconds later one of their actions from that time comes. It goes in, and nothing is lost for it. Red with nothing kept for it: it was from before the oldest state by then, and this
/// player went over to the others' world, with nothing wrong in theirs. The same 41 seconds later: whoever has much to work out finds out that late whom an action concerns. Red with what is needed
/// for it kept for ten seconds only.
#[test]
fn what_somebody_heard_again_did_since_then_loses_nobody_their_world() {
    comes_late(900, 840);
    comes_late(3_000, 2_940);
}

fn comes_late(now: u64, settled: u64) {
    const AGAIN: u64 = 501;
    let mut g = Game::on();
    for f in FALLS_SILENT + 1..=now {
        let silent = g.silent(380, 380);
        g.r.go_on_without(&[silent]);
        if f >= AGAIN {
            let who = g.away;
            Returns::is_heard_again(&mut g.r, who, Frame(AGAIN));
        }
        g.settles(f, (f / 60 * 60 - 60).max(SETTLED));
    }
    g.lost_nothing("before it comes");
    let push = Input::Push { object: oid(INSIDE), impulse: [5.0 * MASS, 0.0, 0.0], at: None };
    let late = g.other.next(Class::Input, Frame(540), Bytes::from(push.encode()));
    let id = late.id();
    g.source.add(late);
    let silent = g.silent(380, 380);
    g.r.go_on_without(&[silent]);
    g.settles(now + 1, settled);
    g.lost_nothing(&format!("it came {} seconds late", (now - 540) / 60));
    let came = g.r.outcome(&id);
    assert!(matches!(came, Some((Frame(540), Outcome::Applied { .. }))), "it counts, at its own frame: {came:?}");
}

/// Somebody was let in and loads. They have never said where they are, and say nothing for a while, again and again. Nothing is stepped once more for that, nor written down:
/// in a large world whoever has it would come to nothing else, and never give them any of it. Red with everybody silent taken alike.
#[test]
fn whoever_is_still_on_their_way_in_changes_nothing() {
    let mut g = Game::new();
    g.to(60);
    let coming = Silent { who: TestKeys::new(42, 1).key(0), acts: Frame(20), fits: Frame(20) };
    for f in 61..70 {
        g.r.go_on_without(if f % 2 == 1 { std::slice::from_ref(&coming) } else { &[] });
        assert!(!Returns::steps_again(&g.r) && Returns::apart(&g.r).is_none(), "frame {f}");
        g.to(f);
    }
    // Somebody who was somewhere is another matter, also beside them.
    let away = g.silent(40, FROM - 1);
    g.r.go_on_without(&[coming, away]);
    assert!(Returns::steps_again(&g.r) && Returns::apart(&g.r) == Some(Frame(FROM)));
}

/// (Case 45, `l45-1047a`, @chunks-reviewer) This game stood still, and somebody went on without it. It notes from a second before they are heard again, or before the first of theirs that is held back here if that is
/// from earlier, also if it turns up only later. Said again it does nothing more. Red with nothing noted, and with only the frame looked at from which they are heard again.
#[test]
fn whoever_was_missed_notes_from_before_all_that_the_two_dont_share() {
    let mut g = Game::new();
    g.to(400);
    let mut f = 400;
    let mut missed = |g: &mut Game, first: Option<u64>| {
        Returns::was_missed(&mut g.r, g.away, Frame(390), first.map(Frame));
        let again = Returns::steps_again(&g.r);
        f += 1;
        g.to(f);
        (Returns::apart(&g.r).map(|f| f.0), again)
    };
    assert_eq!(missed(&mut g, None), (Some(330), true));
    assert_eq!(missed(&mut g, None), (Some(330), false), "it goes back again and again");
    assert_eq!(missed(&mut g, Some(395)), (Some(330), false));
    assert_eq!(missed(&mut g, Some(200)), (Some(140), true), "one of theirs from before that turned up");
    assert_eq!(missed(&mut g, Some(200)), (Some(140), false));
    let noted = g.r.noted(Frame(100), &[g.me].into()).expect("it can say");
    assert!(noted.since <= Frame(200) && noted.since != Noted::NEVER, "{:?}", noted.since);
    Returns::together(&mut g.r);
    assert_eq!(Returns::apart(&g.r), None);
}

/// (@chunks-reviewer) A newcomer falls silent for a moment now and then while they load. They are nowhere yet, so nobody notes anything for that, and nor once they are somewhere: what counts is where they were as they
/// were heard again. Red with all of them counted, and with only that skipped as long as they are nowhere.
#[test]
fn whoever_was_missed_by_a_newcomer_notes_nothing() {
    let mut g = Game::with(48.0, true);
    let who = TestKeys::new(42, 1).key(0);
    g.to(400);
    for f in 401..410 {
        Returns::was_missed(&mut g.r, who, Frame(390), Some(Frame(380)));
        assert!(!Returns::steps_again(&g.r) && Returns::apart(&g.r).is_none(), "frame {f}");
        g.to(f);
    }
    // The other one comes to be somewhere in frame 2. Heard again from before that, it is as if they weren't yet.
    let mut g = Game::with(48.0, true);
    g.to(1);
    Returns::was_missed(&mut g.r, g.away, Frame(1), None);
    g.to(400);
    Returns::was_missed(&mut g.r, g.away, Frame(1), None);
    assert!(!Returns::steps_again(&g.r) && Returns::apart(&g.r).is_none(), "that was as they were nowhere");
    Returns::was_missed(&mut g.r, g.away, Frame(390), None);
    assert!(Returns::steps_again(&g.r) && Returns::apart(&g.r) == Some(Frame(330)), "that wasn't");
}

/// (Case 45) This game stood still, and all that the others did meanwhile came all the same, so it has missed nobody. But they went on without it, ask what happened here, and it can't say yet: from then on it notes, from
/// before the first frame that they don't share. Said again it does nothing more, nor for somebody who is nowhere yet, nor if it has notes from before that. Red with nothing noted.
#[test]
fn whoever_is_asked_and_cant_say_notes_from_before_what_the_two_dont_share() {
    let mut g = Game::new();
    g.to(400);
    let nobody = TestKeys::new(43, 1).key(0);
    Returns::is_asked_since(&mut g.r, &nobody, Frame(390));
    assert!(!Returns::steps_again(&g.r) && Returns::apart(&g.r).is_none(), "they are nowhere");
    let mut f = 400;
    let mut asked = |g: &mut Game, first: u64| {
        Returns::is_asked_since(&mut g.r, &{ g.away }, Frame(first));
        let again = Returns::steps_again(&g.r);
        f += 1;
        g.to(f);
        (Returns::apart(&g.r).map(|f| f.0), again)
    };
    assert_eq!(asked(&mut g, 390), (Some(330), true));
    assert_eq!(asked(&mut g, 390), (Some(330), false), "it goes back again and again");
    assert_eq!(asked(&mut g, 350), (Some(330), false), "it notes since before that");
    assert_eq!(asked(&mut g, 200), (Some(140), true));
    let noted = g.r.noted(Frame(100), &[g.me].into()).expect("it can say");
    assert!(noted.since <= Frame(200) && noted.since != Noted::NEVER, "{:?}", noted.since);
}

/// (Case 45, `l45-1116b`) Somebody leaves and is let in again, and both come late. Until that is stepped, the live world has them as in their visit before. Once this one is in it and they are still silent,
/// it goes back to where this one began, and no further.
#[test]
fn the_visit_of_somebody_who_is_let_in_again_is_in_the_world_once_what_came_late_is() {
    const AGAIN: u64 = 384;
    let mut g = Game::on();
    let since = |g: &Game| Replica::member_since(&g.r, &g.away).expect("it has a world").0;
    let leaves = g.other.next(Class::Protocol, Frame(364), Bytes::from_static(pe_seams::LEAVE));
    let last = (Frame(364), leaves.entry.seq, leaves.id());
    g.source.add(leaves);
    let admit = pe_seams::Admit::new(g.away, perm::EDITOR).encode();
    g.source.add(g.by.next(Class::Protocol, Frame(AGAIN), admit));
    // They can only be somewhere again once it is known how their visit before ended.
    let said = pe_world::presence::Gone {
        who: g.away,
        began: Frame(364),
        fits: Frame(SETTLED),
        statement: 1,
        settled: Frame(SETTLED),
        last,
        reckons_with: Vec::new(),
        silent: Vec::new(),
        word: Default::default(),
        late: None,
    };
    g.add(AGAIN + 1, Input::Gone(said));
    let stands =
        Input::Present { centres: Centres::of(pos(48.0, 1.0), ORDINARY).expect("a place"), jumps: false, angle: None };
    g.source.add(g.other.next(Class::Input, Frame(AGAIN + 2), Bytes::from(stands.encode())));
    g.r.advance(Frame(FALLS_SILENT + 1), &mut g.source);
    assert!(g.r.rerun_status().job.is_some() && since(&g) == 0, "it is stepped beside: else it tests nothing");
    g.settles(FALLS_SILENT + 2, SETTLED);
    assert_eq!(since(&g), AGAIN);
    assert!(g.r.world().world().presences().known(&g.away), "they said where they are: else it tests nothing");
    let silent = g.silent(AGAIN + 3, AGAIN - 1);
    g.r.go_on_without(&[silent]);
    assert_eq!(Returns::apart(&g.r), Some(Frame(AGAIN)));
    assert!(Returns::steps_again_from(&g.r).is_some_and(|f| f.0 + 6 >= AGAIN), "{:?}", Returns::steps_again_from(&g.r));
}

/// All that happened before is known, so nothing that left by then is open.
#[test]
fn what_left_before_isnt_open() {
    let mut g = Game::new();
    g.to(60);
    let silent = g.silent(55, 54);
    g.r.go_on_without(&[silent]);
    g.to(61);
    assert_eq!([SLIDES, FLIES, HIT, FAR].map(|x| g.since(x)), [None; 4]);
    assert_eq!(g.since(INSIDE), Some(55));
}

/// Somebody comes in frame 2 and is gone before that has settled for anybody. By the time they are taken out it's known that they
/// were never there: the world is as if they had come to a place far from everything. Red with their time ended only at the start of
/// the step at which it ends, since their entry comes after that. Somebody who was everywhere before wouldn't show it: their time
/// ends there all the same.
#[test]
fn whoever_is_gone_before_their_coming_settled_was_never_there() {
    let (mut g, mut never) = (Game::with(48.0, true), Game::with(5_000.0, true));
    for g in [&mut g, &mut never] {
        g.source.add(g.other.next(Class::Protocol, Frame(40), Bytes::from_static(pe_seams::LEAVE)));
        g.to(44);
    }
    let x = |g: &Game| g.r.world().world().store().world_transform(oid(SLIDES)).expect("it is there").pos;
    assert!((x(&g) - x(&never)).0[0].abs() > 0.1, "time ran because of them");
    let said = pe_world::presence::Gone {
        who: g.away,
        began: Frame(40),
        fits: Frame(1),
        statement: 1,
        settled: Frame(1),
        last: (Frame(3), 1, EntryRef(Hash([1; 32]))),
        reckons_with: Vec::new(),
        silent: Vec::new(),
        word: Default::default(),
        late: None,
    };
    g.add(45, Input::Gone(said));
    for g in [&mut g, &mut never] {
        g.to(47);
        g.to(50);
    }
    assert_eq!(g.r.world().world().ends().end(&g.away, Frame(40)), Some(Frame(1)));
    assert_eq!(g.poses(), never.poses());
}

/// Somebody's time ended at frame 33, and an edit of that frame that moves something comes in with that word. The state kept for the
/// start of the frame is the last that they have part in, and is so with the edit as without, also if the edit comes only once that is
/// known. Red with it kept once their time is over.
#[test]
fn a_state_kept_for_an_edit_is_from_before_an_end() {
    let kept = |moves: bool, late: bool| {
        let mut g = Game::new();
        g.r.tell_others(g.me, 5);
        g.source.add(g.other.next(Class::Protocol, Frame(40), Bytes::from_static(pe_seams::LEAVE)));
        g.to(44);
        assert!(g.r.ring_world(Frame(33)).is_none(), "none is kept there by itself");
        let edit = |g: &mut Game| {
            let row = Row::of(&Transform::at(pos(181.0, 0.25)));
            let ops = vec![Op::SetRow { id: Target::Existing(oid(FAR)), row }];
            let (inline, preconditions, blobs) = (vec![], vec![], vec![]);
            let tx = Transaction { inline, actor: Actor::Person, label: None, preconditions, ops, blobs };
            g.source.add(g.by.next(Class::Edit, Frame(33), Bytes::from(tx.encode())));
        };
        if moves && !late {
            edit(&mut g);
        }
        let said = pe_world::presence::Gone {
            who: g.away,
            began: Frame(40),
            fits: Frame(33),
            statement: 1,
            settled: Frame(33),
            last: (Frame(3), 1, EntryRef(Hash([1; 32]))),
            reckons_with: Vec::new(),
            silent: Vec::new(),
            word: Default::default(),
            late: None,
        };
        g.add(45, Input::Gone(said));
        g.to(47);
        if moves && late {
            assert!(g.r.ring_world(Frame(33)).is_none(), "nor is it by that word");
            edit(&mut g);
        }
        // Such a state stays for 16 frames.
        g.to(49);
        let w = g.r.world().world();
        assert_eq!(w.ends().end(&g.away, Frame(40)), Some(Frame(33)));
        (g.r.ring_world(Frame(33)), g.away)
    };
    for late in [false, true] {
        let (Some(state), away) = kept(true, late) else { panic!("it is kept for the edit: {late}") };
        let theirs = pos(48.0, 1.0).cell(ORDINARY).expect("a cell");
        assert!(state.presences().present(&away, &theirs).is_some(), "they have part in it: {late}");
        if let (Some(without), _) = kept(false, late) {
            assert_eq!(state.common_hash(), without.common_hash());
        }
    }
}

/// (Case 4, @provenance-eng) Somebody left long ago, and the world lets go of their end only as a third one leaves, more than ten minutes later. That leaving is stepped again from a moment before, and on the way the
/// world names the old end once more. Nothing from back then can be stepped again, and nothing has to be: it is the same end. Red with it taken for one that has become known just now: this player's world
/// counted as wrong from the old end on, and they had to go over to the others.
#[test]
fn an_old_end_that_is_named_once_more_loses_nobody_their_world() {
    // On a frame at which a state is kept.
    const LEAVES: u64 = 40 + 601 * 60;
    let keys = TestKeys::new(41, 3);
    let mut w = genesis(&keys, false);
    w.set_member(keys.key(2), perm::EDITOR);
    let (mut g, mut third) = (Game::of(&keys, w, 48.0, 12), EntryBuilder::new(&keys, 2));
    let leave = |b: &mut EntryBuilder, f: u64| b.next(Class::Protocol, Frame(f), Bytes::from_static(pe_seams::LEAVE));
    g.source.add(leave(&mut g.other, 40));
    let said = pe_world::presence::Gone {
        who: g.away,
        began: Frame(40),
        fits: Frame(33),
        statement: 1,
        settled: Frame(33),
        last: (Frame(3), 1, EntryRef(Hash([1; 32]))),
        reckons_with: Vec::new(),
        silent: Vec::new(),
        word: Default::default(),
        late: None,
    };
    g.add(45, Input::Gone(said.clone()));
    g.source.add(third.next(Class::Input, Frame(45), Bytes::from(Input::Gone(said).encode())));
    let end = |g: &Game| g.r.world().world().ends().end(&g.away, Frame(40));
    let settled = |f: u64| (f / 60 * 60).saturating_sub(60);
    (20..LEAVES).step_by(20).for_each(|f| g.settles(f, settled(f)));
    assert_eq!(end(&g), Some(Frame(33)), "it is still named after {} minutes", LEAVES / 3_600);
    g.source.add(leave(&mut third, LEAVES));
    g.settles(LEAVES + 4, settled(LEAVES));
    assert_eq!(end(&g), None, "and no more once somebody else has left");
    g.lost_nothing("before");

    // Something from just before that comes late, and this advance only gets as far as to it.
    let push = Input::Push { object: oid(FAR), impulse: [MASS, 0.0, 0.0], at: None };
    g.add(LEAVES - 2, push);
    g.r.set_budget(Duration::ZERO);
    g.r.advance(Frame(LEAVES + 4), &mut g.source);
    assert!(g.r.frame() <= Frame(LEAVES) && end(&g) == Some(Frame(33)), "it tests nothing: at {:?}", g.r.frame());
    g.r.set_budget(Duration::from_secs(60));
    (LEAVES + 5..LEAVES + 60).for_each(|f| g.settles(f, settled(LEAVES)));
    g.lost_nothing("the old end was named once more");
    assert_eq!((g.r.faults(), end(&g)), (0, None));
}

/// What the player who is there says of the one who left at `began`: nothing after `fits` counts, or if `last` is that very leaving, nothing after that.
fn gone(who: MemberKey, began: u64, fits: u64, last: Option<EntryRef>) -> Input {
    Input::Gone(pe_world::presence::Gone {
        who,
        began: Frame(began),
        fits: Frame(fits),
        statement: 1,
        settled: Frame(fits),
        last: last.map_or((Frame(3), 1, EntryRef(Hash([1; 32]))), |of| (Frame(began), 1, of)),
        reckons_with: Vec::new(),
        silent: Vec::new(),
        word: Default::default(),
        late: None,
    })
}

/// (Case 45, `l45-1116b`, @engine-architect, @chunks-reviewer) Somebody leaves, comes in again without a place, leaves and comes back for good. This machine hears of the first leaving late, and it is stepped again beside its
/// world, in which they had been there until the second one. That one ended nothing, and once the other world is in this machine reckons with the same ends as whoever had all in time, and takes what they tell. Whether the
/// second end became known before the late leaving came or only while that was being stepped again. Red with what the world before had named left as it is: nothing that they told after that ever counted.
/// And red with the second end taken for one that has become another: all since then was stepped once more, for nothing.
#[test]
fn an_end_that_only_the_world_before_a_late_leaving_had_is_gone_with_it() {
    // So far on that stepping it all again takes a few advances.
    const SECOND: u64 = 1_500;
    let leaves = Bytes::from_static(pe_seams::LEAVE);
    for before in [true, false] {
        let play = |late: Option<u64>| {
            let mut g = Game::made(48.0, false, 12);
            g.r.tell_others(g.me, 5);
            let away = g.away;
            let first = g.other.next(Class::Protocol, Frame(40), leaves.clone());
            let admit = |g: &mut Game, f: u64| {
                let admit = Admit::new(g.away, perm::EDITOR).encode();
                g.source.add(g.by.next(Class::Protocol, Frame(f), admit));
            };
            g.add(45, gone(away, 40, 33, Some(first.id())));
            admit(&mut g, 60);
            g.source.add(g.other.next(Class::Protocol, Frame(SECOND), leaves.clone()));
            g.add(SECOND + 5, gone(away, SECOND, SECOND - 5, None));
            admit(&mut g, SECOND + 30);
            let stands = Input::Present {
                centres: Centres::of(pos(48.0, 1.0), ORDINARY).expect("a place"),
                jumps: false,
                angle: None,
            };
            g.source.add(g.other.next(Class::Input, Frame(SECOND + 32), Bytes::from(stands.encode())));
            let mut started = 0;
            match late {
                None => g.source.add(first),
                Some(f) => {
                    (1..f - 1).step_by(3).for_each(|f| g.stands(f, 1_000));
                    g.stands(f - 1, 1_000);
                    let known = g.r.ends_known().end(&away, Frame(SECOND));
                    assert_eq!(known, (f > SECOND + 5).then_some(Frame(SECOND - 5)), "it tests nothing");
                    started = g.r.reruns().started;
                    g.source.add(first);
                    // The end of the second visit becomes known while the late leaving is still on its way in.
                    (f..f + 6).for_each(|f| g.stands(f, 1));
                    assert_eq!(g.r.ends_known().end(&away, Frame(SECOND)), Some(Frame(SECOND - 5)), "it tests nothing");
                    assert!(g.r.rerun_status().job.is_some(), "it tests nothing");
                }
            }
            (late.map_or(1, |f| f + 6)..SECOND + 100).step_by(3).for_each(|f| g.stands(f, 1_000));
            g.stands(SECOND + 100, 1_000);
            assert!(g.is_in(), "it came in");
            // Once for the late leaving, and none of it once more.
            assert_eq!(g.r.reruns().started - started, u64::from(late.is_some()), "stepped again: {late:?}");
            let said = Said { hash: Hash([9; 32]), open: false, large: true };
            let nothing = g.r.got_sum(&away, Frame(SECOND + 95));
            let _ = g.r.hear(away, Frame(SECOND + 90), oid(INSIDE), Some(said));
            assert_eq!(g.r.world().world().ends().of(&away).len(), 1, "the world has only the first one");
            (g.r.ends_known().of(&away).to_vec(), nothing, g.r.got_sum(&away, Frame(SECOND + 95)))
        };
        let (in_time, late) = (play(None), play(Some(if before { SECOND + 10 } else { SECOND + 2 })));
        assert_eq!(in_time.0.len(), 1);
        assert_ne!(in_time.1, in_time.2, "what they tell counts");
        assert_eq!(late, in_time, "known before the leaving came: {before}");
    }
}

/// An end that really was stays when something from before it is stepped again beside this world, and isn't gone in between either: whatever they told since doesn't count. Also one of so long ago that the world has let go of it
/// since, while nothing settled. Red with every end dropped that the other world doesn't name as it comes in.
#[test]
fn an_end_that_was_there_stays_when_something_before_it_is_stepped_again() {
    // The world lets go of an end after ten minutes, as somebody else leaves.
    for long in [false, true] {
        let leaves = if long { 40 + 601 * 60 } else { 100 };
        let keys = TestKeys::new(41, 3);
        let mut w = genesis(&keys, false);
        w.set_member(keys.key(2), perm::EDITOR);
        let (mut g, mut third) = (Game::of(&keys, w, 48.0, 12), EntryBuilder::new(&keys, 2));
        let away = g.away;
        let leave =
            |b: &mut EntryBuilder, f: u64| b.next(Class::Protocol, Frame(f), Bytes::from_static(pe_seams::LEAVE));
        g.source.add(leave(&mut g.other, 40));
        let push = Input::Push { object: oid(FAR), impulse: [MASS, 0.0, 0.0], at: None };
        let late = g.by.next(Class::Input, Frame(30), Bytes::from(push.encode()));
        g.add(45, gone(away, 40, 33, None));
        g.source.add(third.next(Class::Input, Frame(45), Bytes::from(gone(away, 40, 33, None).encode())));
        g.source.add(leave(&mut third, leaves));
        let of_world = |g: &Game| g.r.world().world().ends().end(&away, Frame(40));
        let known = |g: &Game| g.r.ends_known().end(&away, Frame(40));
        // So far past the leaving that a world which takes this one's place has let go of the end as well.
        let now = leaves + 100;
        (1..now).step_by(3).for_each(|f| g.stands(f, 1));
        g.stands(now, 1);
        assert_eq!((of_world(&g), known(&g)), ((!long).then_some(Frame(33)), Some(Frame(33))), "long ago: {long}");
        g.source.add(late);
        for turn in 0..20_000 {
            // The present goes on now and then.
            g.stands(now + 1 + turn / 20, 1);
            assert_eq!(known(&g), Some(Frame(33)), "long ago: {long}, turn {turn}");
            assert!(turn > 0 || !g.is_in(), "it tests nothing");
            if g.is_in() {
                break;
            }
        }
        assert!(g.is_in(), "{:?}", g.r.rerun_status());
        assert_eq!(of_world(&g), (!long).then_some(Frame(33)), "the world here now: {long}");
        // And it goes on like that.
        for f in 0..10 {
            g.stands(now + 1_100 + f, 1_000);
            assert_eq!(known(&g), Some(Frame(33)), "long ago: {long}, {f} after it came in");
        }
        assert_eq!(g.r.rerun_status().lost, None);
        assert_eq!(g.r.faults(), 0);
    }
}

/// (Case 44, l44-757c, @engine-architect) Somebody was away and is heard again, and then something is to be stepped again from a later frame on. What was noted up to there can be said all the same, and
/// says that it ends there; the history up to there can be given, and none that goes further. It is what is said once all is stepped. Red with nothing said until then.
#[test]
fn what_is_noted_from_before_a_later_frame_is_said_while_that_is_stepped_again() {
    let mut g = Game::new();
    g.add(20, Input::Push { object: oid(FAR), impulse: [MASS, 0.0, 0.0], at: None });
    g.to(60);
    g.r.go_on_without(&[g.silent(40, FROM - 1)]);
    g.to(61);
    g.r.go_on_without(&[]);
    g.to(80);
    let me: BTreeSet<MemberKey> = [g.me].into();
    assert_eq!(g.r.noted(Frame(FROM), &me).expect("it can say").reaches, Frame(80));
    g.r.go_on_without(&[g.silent(70, 69)]);
    let from = Returns::steps_again_from(&g.r).expect("it is to be stepped again");
    assert!((Frame(21)..=Frame(70)).contains(&from), "it tests nothing: {from:?}");
    let noted = g.r.noted(Frame(FROM), &me).expect("it can say what was before");
    assert_eq!((noted.since, noted.reaches), (Frame(FROM), Frame(from.0 - 1)));
    assert!(g.r.noted(from, &me).is_none() && g.r.past().is_none(), "from there on it isn't known yet");
    let cubes = [(pos(144.0, 1.0).cell(0).expect("a place"), true)];
    let gives = |to: Frame| Returns::gives_past(&g.r, &g.me, &cubes, (Frame(FROM), to), &Default::default()).is_some();
    assert!(gives(noted.reaches) && !gives(from) && !gives(Frame(80)));
    // Nor does a return as of an earlier frame wait for that: this player's own world up to there is there to be put together. Red with it waiting.
    let joins = |g: &Game, at: Frame| Returns::own_until(&g.r, at, &g.source, true, false).is_some();
    assert!(joins(&g, noted.reaches) && !joins(&g, from) && !joins(&g, Frame(80)));
    // It has nothing of what is stepped again. Red with all states there are.
    let past = g.r.past_up_to(noted.reaches).expect("up to there it is sure");
    assert!(past.states.keys().next_back().is_some_and(|k| (Frame(FROM)..=from).contains(k)), "{from:?}");
    assert!(past.notes.frames(Frame(FROM), Frame(80)).all(|(f, _)| f < from));
    let has = |to: Frame| Returns::has_past_up_to(&g.r, to);
    assert!(has(noted.reaches) && !has(from) && !Returns::has_past(&g.r), "nor does its beginning");
    assert!(Returns::kept_before(&g.r, noted.reaches).is_some_and(|f| f <= noted.reaches));
    g.to(81);
    let after = g.r.noted(Frame(FROM), &me).expect("it can say");
    assert_eq!(after.reaches, Frame(81));
    let until = |n: &Noted| n.happened.iter().filter(|h| h.1 < from).copied().collect::<Vec<_>>();
    assert!(!until(&noted).is_empty(), "it tests nothing");
    assert_eq!(until(&noted), until(&after));
}

/// (Case 45, `l45-1047a`) Something is stepped again here from before anybody was missed, and somebody else asks for what was noted since a frame from before that, as they missed this player earlier. It is said
/// from when on there are notes, as it is said once all is stepped. Red with no answer: that was for good, and whoever asked worked out nearly the whole domain.
#[test]
fn whoever_missed_nobody_until_later_says_so_while_something_is_stepped_again() {
    let mut g = Game::new();
    g.to(80);
    g.r.go_on_without(&[g.silent(70, 69)]);
    g.to(81);
    g.r.go_on_without(&[]);
    g.to(90);
    let (me, apart): (BTreeSet<MemberKey>, _) = ([g.me].into(), g.r.apart().expect("somebody was missed"));
    let push = Input::Push { object: oid(FAR), impulse: [MASS, 0.0, 0.0], at: None };
    g.add(50, push);
    g.r.set_budget(Duration::ZERO);
    g.r.advance(Frame(91), &mut g.source);
    // It has gone back to before that, or is about to.
    let reaches = Returns::steps_again_from(&g.r).map_or(g.r.frame(), |f| Frame(f.0 - 1));
    assert!((Frame(30)..apart).contains(&reaches), "it tests nothing: {reaches:?}, {apart:?}");
    let gives = |g: &Game, f: u64| Returns::gives_noted(&g.r, Frame(f), &me).and_then(|n| n());
    let noted = gives(&g, 30).expect("it can say");
    assert_eq!((noted.since, noted.reaches), (apart, reaches));
    assert!(gives(&g, reaches.0 + 1).is_none(), "from there on it isn't known yet");
    let early = |n: &Noted| n.boxes.cells().any(|c| n.boxes.times(&c).any(|s| s.from < apart));
    let before =
        |n: &Noted| n.present.iter().chain(&n.moving).filter(|(_, s)| s.from < apart).count() + usize::from(early(n));
    assert_eq!((before(&noted), noted.happened.iter().filter(|h| h.1 < apart).count()), (0, 0));
    g.r.set_budget(Duration::from_secs(60));
    g.to(92);
    let after = gives(&g, 30).expect("it can say");
    assert_eq!((after.since, after.reaches), (apart, g.r.frame()));
}

/// (Case 45, `l45-1221d`) Nobody ever fell silent here, so nothing is written down. Whoever asks is told just that, also if the notes are put together beside the game. Red with none to give there: the game
/// makes "not yet" of that, and a return that was planned after somebody had joined waited for their notes for 300 s, and they for the return.
#[test]
fn whoever_never_missed_anybody_says_that_nothing_was_noted() {
    let mut g = Game::new();
    g.to(60);
    let me: BTreeSet<MemberKey> = [g.me].into();
    assert!(g.r.past().is_none() && g.r.apart().is_none(), "nobody is silent, and nothing is written down");
    let beside = Returns::gives_noted(&g.r, Frame(30), &me).and_then(|n| n()).expect("it can say");
    assert_eq!((beside.since, beside.reaches), (Noted::NEVER, g.r.frame()));
    assert_eq!(beside.to_bytes(), Returns::noted(&g.r, Frame(30), &me).expect("it can say").to_bytes());
}

/// That somebody has fallen silent shows only later. What happened since they were last heard is written down all the same, and
/// goes on being so until both sides are together again. Red with notes from the moment on in which it shows, and with everybody's
/// places instead of this side's.
#[test]
fn what_happens_meanwhile_is_written_down_from_where_they_were_last_heard() {
    let mut g = Game::new();
    g.to(60);
    assert!(g.r.past().is_none() && g.r.apart().is_none(), "nobody is silent, and nothing is written down");
    let silent = g.silent(40, FROM - 1);
    g.r.go_on_without(&[silent]);
    let me = [g.me].into();
    assert!(g.r.past().is_none() && g.r.noted(Frame(FROM), &me).is_none(), "it isn't stepped again yet");
    g.to(61);
    assert_eq!(g.r.apart(), Some(Frame(FROM)));
    let past = g.r.past().expect("written down");
    let states: Vec<u64> = past.states.keys().map(|f| f.0).collect();
    assert!(past.notes.whole_from() <= Frame(FROM), "{:?}", past.notes.whole_from());
    assert!(states[0] <= FROM, "{states:?}");
    let noted = g.r.noted(Frame(FROM), &me).expect("written down");
    assert_eq!(noted.reaches, g.r.frame(), "it can't say what comes after that");
    // Whoever asks from before that gets the same: until then nobody was apart. Red with nothing said to them.
    let earlier = g.r.noted(Frame(0), &me).expect("until then all sides have the same");
    assert_eq!(earlier.to_bytes(), noted.to_bytes());
    assert!([SLIDES, FLIES, HIT].iter().all(|x| noted.changed.iter().any(|c| c.id == oid(*x))));
    assert!(noted.changed.iter().all(|c| ![INSIDE, FAR].map(oid).contains(&c.id)), "those rest");
    let level = noted.boxes.cells().map(|c| c.level).min().expect("I'm somewhere");
    let present = |x: f64| pos(x, 1.0).cell(level).is_some_and(|c| noted.boxes.holds(&c));
    assert!(present(144.0) && !present(48.0), "where I am, and not where they are");
    // They are heard again, but what both did isn't worked out yet.
    g.r.go_on_without(&[]);
    g.to(80);
    assert!(g.r.past().is_some());
    // From when they fell silent on all of it is named.
    let mine = |g: &Game| Returns::noted(&g.r, Frame(0), &[g.me].into()).expect("it can say");
    assert_eq!(mine(&g).since, Frame(FROM), "what was done before isn't, and somebody may lack it");
    g.r.together();
    g.to(81);
    assert!(g.r.past().is_none() && g.r.apart().is_none());
    // (@chunks-reviewer) What was noted of that time has gone. Somebody else who was away then as well has to hear that, and not that nothing was
    // done: now, and once somebody falls silent again. Red with nothing said of it, and with only the notes since the second time.
    assert_eq!((mine(&g).since, mine(&g).present, mine(&g).boxes.len()), (Noted::NEVER, vec![], 0));
    assert_eq!(mine(&g).reaches, g.r.frame());
    // The same if it is put together beside the game: whoever has a return in already answers somebody whose return is still to come (`l45-1221d`, @physics-2).
    let beside = Returns::gives_noted(&g.r, Frame(0), &[g.me].into()).and_then(|n| n()).expect("it can say");
    assert_eq!(beside.to_bytes(), mine(&g).to_bytes());
    let again = Silent { acts: Frame(90), fits: Frame(69), ..silent };
    g.to(100);
    g.r.go_on_without(&[again]);
    g.to(101);
    let noted = mine(&g);
    assert!(noted.since == Frame(80) && !noted.boxes.is_empty(), "{noted:?}");
}

/// Whoever noted it was somewhere with a range of 2, 4 or 8 cells, stood there or walked, and pushed something: of each place that they were in, the notes say what the list of all of them would, and nothing of any other.
/// They name the few in which something lies or happened. Red with a place left out in which something lies, or something happened that left nothing, and with one named that is empty.
#[test]
fn notes_in_boxes_say_of_each_place_what_the_list_says() {
    for cells in [1, 2, 4, 8] {
        let keys = TestKeys::new(41, 2);
        let mut w = genesis(&keys, false);
        w.set_sim_range(cells).expect("a range");
        let mut g = Game::of(&keys, w, 48.0, u64::MAX);
        g.to(60);
        g.r.go_on_without(&[g.silent(40, FROM - 1)]);
        g.to(61);
        for (f, x) in [(80, 146.0), (100, 149.0), (120, 153.0), (140, 158.0)] {
            let centres = Centres::of(pos(x, 1.0), ORDINARY).expect("a place");
            g.add(f, Input::Present { centres, jumps: false, angle: None });
        }
        g.add(90, Input::Push { object: oid(FAR), impulse: [0.0, 40.0, 0.0], at: None });
        g.to(150);
        let me: BTreeSet<MemberKey> = [g.me].into();
        let noted = g.r.noted(Frame(FROM), &me).expect("written down");
        let there: BTreeSet<CellKey> = noted.boxes.cells().collect();
        let mut present: Vec<(CellKey, Span)> =
            there.iter().flat_map(|c| noted.boxes.times(c).map(move |s| (*c, s))).collect();
        present.extend(&noted.present);
        let (boxes, now) = (noted.boxes.clone(), BTreeMap::new());
        let mut list = Noted { present, boxes: Default::default(), unsaid: BTreeSet::new(), now, ..noted.clone() };
        g.r.hash_noted(&me, &mut list).expect("a world");
        assert!(there.len() > 60 && there.iter().all(|c| list.now.contains_key(c)), "{cells} cells: {}", there.len());
        for (c, h) in &list.now {
            assert_eq!(noted.says(c), Some(*h), "{cells} cells: {c:?}");
        }
        assert!(noted.now.keys().all(|c| list.now.contains_key(c)), "{cells} cells: no others");
        let some = list.now.values().filter(|h| **h != Noted::nothing()).count();
        assert_eq!((noted.now.len(), noted.unsaid.len()), (some, 0), "{cells} cells: only what isn't empty is named");
        println!("{cells} cells: {} places in {} boxes, {some} named", there.len(), boxes.len());
        // And the same once it is sent.
        let sent = Noted::from_bytes(&noted.to_bytes().expect("in range")).expect("it can be read");
        assert_eq!((&sent.boxes, &sent.now), (&noted.boxes, &noted.now));
    }
}

/// (@chunks-reviewer) A thing without a body leaves no trail. What is done to it is written down all the same, once for several frames in
/// a row, since something in another place may read it. Red with the trails alone.
#[test]
fn what_is_done_to_a_thing_without_a_body_is_written_down_too() {
    let mut g = Game::new();
    for (n, f) in [30, 31, 32, 40].into_iter().enumerate() {
        let light = Light { intensity: 2.0 + n as f32, ..Light::default() };
        let row = Row { component: Light::ID, instance: 0, bytes: bytemuck::bytes_of(&light).to_vec() };
        let ops = vec![Op::SetRow { id: Target::Existing(oid(LAMP)), row }];
        let t = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        g.source.add(g.by.next(Class::Edit, Frame(f), Bytes::from(t.encode())));
    }
    g.to(60);
    let silent = g.silent(40, FROM - 1);
    g.r.go_on_without(&[silent]);
    g.to(61);
    let light = g.r.world().world().store().get::<Light>(oid(LAMP)).expect("it shines");
    assert_eq!(light.intensity, 5.0, "all four count");
    let noted = g.r.noted(Frame(FROM), &[g.me].into()).expect("written down");
    let of: Vec<_> = noted.changed.iter().filter(|c| c.id == oid(LAMP)).map(|c| (c.from.0, c.lo, c.hi)).collect();
    let at = pos(150.0, 3.0);
    assert_eq!(of, [(30, at, at), (40, at, at)]);
}
