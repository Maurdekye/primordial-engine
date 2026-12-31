//! (Regions, world-model.md 3.5a, logic.md 3.6a) Where nobody is, scripts stand still like everything else, and catch up a minute at most once somebody comes. By pe-logic's own scripts: one that
//! counts in every step, one that waits for a change, and a link.
//!
//! In every test one game has a player who goes away and comes back, and another one in which they stayed.
#![cfg(feature = "logic")]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_logic::run::RunSettings;
use pe_logic::runtime::Settings;
use pe_replica::logic::LogicRunner;
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::noted::{Noted, Span};
use pe_seams::presence::{Centres, ORDINARY};
use pe_seams::returning::Returns;
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    Class, DomainId, EntrySource, Frame, Hash, HostTime, ObjectId, Offset, Outcome, Pos, Replica, SignedEntry, SimRate,
};
use pe_sim::{ComponentId, Transform};
use pe_world::components::{Access, Collider, RigidBody, body_kind, shape_kind};
use pe_world::edit::{Actor, AssetTarget, Op, Row, Target, Transaction};
use pe_world::script::{pack_source, tag_desc};
use pe_world::{BlobRef, BlobStore, GENESIS, Input, InputSettings, World, perm};

/// Counts in every step, waits for its bell to be pulled, and shows by a link how often [`BELL`] was. In the place that is left.
const HERE: u128 = 20;
const BELL: u128 = 21;
/// Counts too, and lies in no place.
const NOWHERE: u128 = 22;
/// It gets the script only later, in the place where the player goes, and where nobody is until then. Then it waits for its bell too.
const NEVER: u128 = 24;
/// Counts, and lies all the while in the place that [`FLIES`] comes to.
const RESTS: u128 = 25;
/// Counts, and flies from the next place into that one.
const FLIES: u128 = 23;
/// Cells of 32 m. The player is at the first of these, goes to the second at this frame, and another player is at the third all the while. A range is a cell on every side.
const HOME: u32 = 4;
const AWAY: u32 = 20;
const BESIDE: u32 = 1;
const GOES: u64 = 60;
const MASS: f32 = 62.5;
const MINUTE: u64 = 3_600;

const CLOCK: MockClock = MockClock { rate: SimRate::DEFAULT, start: HostTime(1_234_567_891) };

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn pos(x: f64, y: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, y, 16.0])).expect("in range")
}

fn middle(site: u32) -> f64 {
    32.0 * f64::from(site) + 16.0
}

fn big_stack(f: impl FnOnce() + Send + 'static) {
    let stack = Settings::default().thread_stack();
    std::thread::Builder::new().stack_size(stack).spawn(f).unwrap().join().unwrap();
}

fn edit(ops: Vec<Op>) -> Bytes {
    let (actor, label) = (Actor::Person, None);
    Transaction { inline: vec![], actor, label, preconditions: vec![], ops, blobs: vec![] }.encode().into()
}

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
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
}

struct Game {
    r: ReplicaImpl<PeWorld>,
    source: Source,
    by: [EntryBuilder; 2],
    tag: ComponentId,
    components: BTreeMap<String, ComponentId>,
}

impl Game {
    /// `tells`: they tell each other what is elsewhere, as in a game, and this one has all of the world.
    fn new(tells: bool) -> Game {
        let keys = TestKeys::new(5, 2);
        let mut by = [0, 1].map(|m| EntryBuilder::new(&keys, m));
        let mut w = World::new(1, BlobStore::default());
        (0..2).for_each(|m| w.set_member(keys.key(m), perm::EDITOR | perm::ADMIN));
        w.create(oid(8), None, keys.key(0), GENESIS).expect("made");
        w.set_access(oid(8), Access::default()).expect("the settings");
        w.set_sim_range(1).expect("a range");
        let settings = InputSettings { push_budget: 1_000_000, ..w.input_settings() };
        w.set_input_settings(settings).expect("within what is allowed");
        let [home, away] = [HOME, AWAY].map(middle);
        for (id, x) in [
            (HERE, Some(home)),
            (BELL, Some(home + 2.0)),
            (NEVER, Some(away)),
            (RESTS, Some(home - 32.0)),
            (NOWHERE, None),
        ] {
            w.create(oid(id), None, keys.key(0), GENESIS).expect("made");
            x.into_iter().for_each(|x| w.insert(oid(id), Transform::at(pos(x, 3.0))).expect("placed"));
        }
        w.create(oid(FLIES), None, keys.key(0), GENESIS).expect("made");
        w.insert(oid(FLIES), Transform::at(pos(94.0, 28.0))).expect("placed");
        let body =
            RigidBody { kind: body_kind::DYNAMIC, density: 500.0, gravity_scale: 0.0, ..RigidBody::DYNAMIC_DEFAULT };
        w.insert(oid(FLIES), body).expect("a body");
        let shape = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
        w.insert(oid(FLIES), shape).expect("a shape");
        w.settle_apart_anew();

        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../pe-logic/tests/scripts/switch");
        let tmp = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts");
        let tools = pe_logic::build::Toolchain::current().unwrap_or_else(|e| panic!("{e}"));
        let wasm = pe_logic::build::build(&tools, &dir, &pe_logic::build::engine_sdk(), &tmp);
        let wasm = wasm.unwrap_or_else(|e| panic!("{e}"));
        let mut runner = LogicRunner::new(Settings::default(), RunSettings::default()).expect("a runner");
        let source: Bytes = pack_source(&[("src/lib.rs", b"// switch".as_slice())]).expect("an archive").into();
        let version = Hash(BlobRef::of(&source).hash);
        let script = runner.inbox().describe(&wasm, &version).expect("it describes");
        runner.insert(&wasm).expect("it loads");
        let applied = |w: &mut World, e: &SignedEntry| {
            let r = w.apply_edit(Frame(0), e).0;
            assert!(matches!(r, Outcome::Applied { .. }), "{r:?}");
        };
        let mut components = vec![tag_desc(&version)];
        components.extend(script.components.iter().cloned());
        let commit =
            Op::commit_script(AssetTarget::New(0), None, source, Hash([1; 32]), Hash([2; 32]), script.module, 0);
        let e = by[0].next(Class::Edit, Frame(0), edit(vec![Op::Register { components, modes: vec![] }, commit]));
        applied(&mut w, &e);
        let c = &e.entry;
        let asset = pe_world::script::asset_created(c.line, c.author, c.chain, c.seq, 0);
        // The other one has built it too, on a chain of its own.
        let mut voter = EntryBuilder::restarted(&keys, 1, 1);
        let built = vec![Op::AttestBuild { script: asset, version, module: script.module }];
        applied(&mut w, &voter.next(Class::Edit, Frame(0), edit(built)));
        assert_eq!(w.end_frame(Frame(0)).activated.len(), 1);
        let named: BTreeMap<String, ComponentId> =
            script.components.iter().map(|c| (c.name().rsplit('.').next().expect("a name").into(), c.id())).collect();
        let set = |id: u128, component: ComponentId, bytes: Vec<u8>| Op::SetRow {
            id: Target::Existing(oid(id)),
            row: Row { component, instance: 0, bytes },
        };
        let tag = tag_desc(&version).id();
        let mut ops: Vec<Op> = [HERE, BELL, NOWHERE, FLIES, RESTS].map(|x| set(x, tag, vec![])).into();
        ops.extend([HERE, NOWHERE, FLIES, RESTS].map(|x| set(x, named["Count"], vec![0; 4])));
        ops.extend([HERE, BELL].map(|x| set(x, named["Bell"], vec![0; 4])));
        ops.push(set(HERE, named["Rung"], vec![0; 4]));
        // The upper half of an id comes first in a script's row.
        let id = [(BELL >> 64) as u64, BELL as u64].map(u64::to_le_bytes).concat();
        let follows = [id, vec![0; 8]].concat();
        ops.push(set(HERE, named["Follow"], follows));
        applied(&mut w, &by[0].next(Class::Edit, Frame(0), edit(ops)));

        let mut config = ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.on_loop_cap = u64::MAX;
        let r = ReplicaImpl::new(PeWorld::new(w, DomainId(0)), config).expect("a replica").with_places();
        let mut r = r.with_runner(Box::new(runner));
        if tells {
            r.tell_others(keys.key(0), 5);
            r.places_load_within(0);
            r.hold_everything();
        }
        let mut g = Game { r, source: Source::default(), by, tag, components: named };
        for (m, site) in [(0, HOME), (1, BESIDE)] {
            let e = g.stands(m, 2, site);
            g.know(e);
        }
        g
    }

    /// Player `m` is at `site` from this frame on.
    fn stands(&mut self, m: usize, f: u64, site: u32) -> SignedEntry {
        let centres = Centres::of(pos(middle(site), 3.0), ORDINARY).expect("a place");
        let input = Input::Present { centres, jumps: f > 2, angle: None };
        self.by[m].next(Class::Input, Frame(f), Bytes::from(input.encode()))
    }

    /// The first player goes away, and comes back at `back`.
    fn goes(&mut self, back: u64) {
        for (f, site) in [(GOES, AWAY), (back, HOME)] {
            let e = self.stands(0, f, site);
            self.know(e);
        }
    }

    /// The bells are pulled as often as `n` says.
    fn pulls(&mut self, f: u64, n: u32) {
        let row = |x| Op::SetRow {
            id: Target::Existing(oid(x)),
            row: Row { component: self.components["Bell"], instance: 0, bytes: n.to_le_bytes().to_vec() },
        };
        let e = edit([HERE, BELL].map(row).into());
        let e = self.by[1].next(Class::Edit, Frame(f), e);
        self.know(e);
    }

    /// The other player sets rows of `x`.
    fn sets(&mut self, f: u64, x: u128, rows: &[(ComponentId, Vec<u8>)]) {
        let set = |(component, bytes): &(ComponentId, Vec<u8>)| Op::SetRow {
            id: Target::Existing(oid(x)),
            row: Row { component: *component, instance: 0, bytes: bytes.clone() },
        };
        let e = self.by[1].next(Class::Edit, Frame(f), edit(rows.iter().map(set).collect()));
        self.know(e);
    }

    fn know(&mut self, e: SignedEntry) {
        let f = e.entry.stamp;
        self.source.entries.entry(f).or_default().push(e);
        self.source.changed = Some(self.source.changed.map_or(f, |c| c.min(f)));
    }

    /// Steps to `f`, and gives each place that wakes its minute, as beside a game.
    fn to(&mut self, f: u64) {
        while self.r.frame().0 < f {
            let next = Frame(self.r.frame().0 + 1);
            if let Some(tells) = self.r.tells() {
                tells.all_here_to(next);
            }
            self.r.advance(next, &mut self.source);
            let places = self.r.places().expect("with places");
            for job in places.wake_here(64) {
                places.put_in(job().expect("stepped")).expect("it goes in");
            }
        }
        assert_eq!((self.r.frame(), self.r.faults()), (Frame(f), 0));
    }

    fn word(&self, x: u128, of: &str, at: usize) -> u32 {
        let row = self.r.world().world().store().get_raw(self.components[of], oid(x)).expect("a row");
        u32::from_le_bytes(row[at..at + 4].try_into().expect("four bytes"))
    }

    fn counts(&self, x: u128) -> u32 {
        self.word(x, "Count", 0)
    }

    /// How often it was seen that a bell was pulled, and what the link shows.
    fn heard(&self) -> [u32; 2] {
        [self.word(HERE, "Rung", 0), self.word(HERE, "Follow", 16)]
    }

    /// All rows of all scripts.
    fn rows(&self) -> BTreeMap<(u128, String), Vec<u8>> {
        let store = self.r.world().world().store();
        let of = |x: u128| self.components.iter().map(move |(name, c)| ((x, name.clone()), *c));
        let all = [HERE, BELL, NOWHERE, FLIES, RESTS].into_iter().flat_map(of);
        all.filter_map(|((x, name), c)| Some(((x, name), store.get_raw(c, oid(x))?.to_vec()))).collect()
    }
}

/// While nobody is there it doesn't count. Once somebody comes it has counted on as if they had stayed, but for what is beyond a minute. Red with scripts that run where nobody is: then it counts the
/// time away, and the minute once more.
#[test]
fn a_script_stands_where_nobody_is_and_catches_up_a_minute_once() {
    big_stack(|| {
        for tells in [false, true] {
            for (back, lost) in [(200, 0), (GOES + MINUTE + 400, 400)] {
                let (mut g, mut stayed) = (Game::new(tells), Game::new(tells));
                g.goes(back);
                g.to(GOES);
                let left = g.counts(HERE);
                assert!(left > 50, "it counts while they are there: {left}");
                g.to(back - 1);
                assert_eq!(g.counts(HERE), left, "tells: {tells}, back at {back}: nobody is there");
                g.to(back + 60);
                stayed.to(back + 60);
                assert_eq!(g.counts(HERE) + lost, stayed.counts(HERE), "tells: {tells}, back at {back}");
            }
        }
    });
}

/// Whoever left comes back while the others don't hear them, and gives no notes: their script ran there, though it didn't as the two parted. Where they were besides, something without one lies, and nothing is said of
/// that. Red without the places in which something with a script lies.
#[test]
fn where_a_script_is_counts_for_whoever_came_there_and_gives_no_notes() {
    big_stack(|| {
        let mut g = Game::new(true);
        g.goes(400);
        g.to(GOES + 60);
        let from = Frame(GOES + 40);
        let who = TestKeys::new(5, 2).key(0);
        // Not sooner: a second has to pass between two jumps.
        let comes = g.stands(0, GOES + 70, HOME);
        let acts = [&comes];
        let were = Returns::where_they_were(&g.r, &who, from, &acts, None);
        let did = Returns::did_far_away(&g.r, &who, from, &acts, were);
        let world = g.r.world().world();
        let named = [HERE, NEVER].map(|x| did.went_on().contains(&world.places().cell(oid(x)).expect("a place")));
        assert_eq!(named, [true, false], "{:?}", did.guessed);
        // The other one was everywhere, and this machine's player is far away.
        let were = Noted { everywhere: vec![Span::new(from, None)], ..Noted::default() };
        let did = Returns::did_far_away(&g.r, &TestKeys::new(5, 2).key(1), from, &[], were);
        let named = [HERE, NEVER].map(|x| did.went_on().contains(&world.places().cell(oid(x)).expect("a place")));
        assert_eq!(named, [true, false], "everywhere: {:?}", did.guessed);
    });
}

/// The same of a crate that was made in the air where nobody has ever been, so it has never moved: it falls as soon as somebody comes. Red with only what had a speed.
#[test]
fn what_was_made_in_the_air_counts_for_whoever_came_there_and_gives_no_notes() {
    big_stack(|| {
        let mut g = Game::new(true);
        let body = RigidBody { kind: body_kind::DYNAMIC, density: 500.0, ..RigidBody::DYNAMIC_DEFAULT };
        let shape = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
        let at = pos(middle(AWAY - 1), 28.0);
        let rows = vec![Row::of(&Transform::at(at)), Row::of(&body), Row::of(&shape)];
        let make = edit(vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }]);
        let make = g.by[1].next(Class::Edit, Frame(10), make);
        let e = &make.entry;
        let made = ObjectId::created(e.line, e.author, e.chain, e.seq, 0);
        g.know(make);
        g.to(50);
        let from = Frame(40);
        let who = TestKeys::new(5, 2).key(0);
        let comes = g.stands(0, 45, AWAY);
        let acts = [&comes];
        let were = Returns::where_they_were(&g.r, &who, from, &acts, None);
        let did = Returns::did_far_away(&g.r, &who, from, &acts, were);
        let world = g.r.world().world();
        assert_eq!(world.store().world_transform(made).expect("it is there").pos, at, "it hangs, and never moved");
        let named = [made, oid(NEVER)].map(|x| did.went_on().contains(&world.places().cell(x).expect("a place")));
        assert_eq!(named, [true, false], "{:?}", did.guessed);
    });
}

/// What changes while nobody is there starts what waits for it, and a link, once somebody comes: each once. Red with what is due forgotten where time stands, and with it started at once.
#[test]
fn what_changed_while_nobody_was_there_starts_a_script_once_somebody_comes() {
    big_stack(|| {
        for tells in [false, true] {
            let mut g = Game::new(tells);
            g.goes(200);
            g.pulls(30, 1);
            g.pulls(120, 7);
            g.to(GOES);
            assert_eq!(g.heard(), [1, 1], "tells: {tells}: they were there for the first time");
            g.to(199);
            assert_eq!(g.heard(), [1, 1], "tells: {tells}: nobody is there");
            g.to(260);
            assert_eq!(g.heard(), [2, 7], "tells: {tells}");
        }
    });
}

/// The same where the script first sees something while nobody is there. Red with what a script never saw left out for good where time stands: it sees the changed value as its first one, and that starts nothing.
#[test]
fn what_changed_where_nobody_ever_was_starts_a_script_once_somebody_comes() {
    big_stack(|| {
        for tells in [false, true] {
            let mut g = Game::new(tells);
            g.goes(400);
            // Not from the beginning: until they sign where they are, everybody is everywhere.
            let [bell, rung] = ["Bell", "Rung"].map(|name| g.components[name]);
            g.sets(10, NEVER, &[(g.tag, vec![]), (bell, vec![0; 4]), (rung, vec![0; 4])]);
            g.sets(30, NEVER, &[(bell, 1u32.to_le_bytes().to_vec())]);
            g.to(GOES);
            assert_eq!(g.word(NEVER, "Rung", 0), 0, "tells: {tells}: nobody is there");
            g.to(GOES + 40);
            assert_eq!(g.word(NEVER, "Rung", 0), 1, "tells: {tells}");
        }
    });
}

/// It changed while nobody was there, and then somebody brings it to where they are: there it starts in that very step, once. No minute is caught up for that. Red with what is due forgotten where time
/// stands.
#[test]
fn what_changed_there_starts_a_script_once_it_is_brought_to_somebody() {
    big_stack(|| {
        for tells in [false, true] {
            let mut g = Game::new(tells);
            g.goes(400);
            g.pulls(120, 7);
            let to = Row::of(&Transform::at(pos(middle(BESIDE), 3.0)));
            let brings = edit(vec![Op::SetRow { id: Target::Existing(oid(HERE)), row: to }]);
            let brings = g.by[1].next(Class::Edit, Frame(150), brings);
            g.know(brings);
            g.to(149);
            let left = g.counts(HERE);
            assert_eq!(g.heard()[0], 0, "tells: {tells}: nobody is there");
            g.to(170);
            assert_eq!(g.heard()[0], 1, "tells: {tells}");
            let on = g.counts(HERE) - left;
            assert!((18..=20).contains(&on), "tells: {tells}: it counts on from there: {on}");
        }
    });
}

/// A thing that lies in no place counts in every step, wherever anybody is. Red with what has no cell taken for something where nobody is.
#[test]
fn what_lies_in_no_place_runs_on() {
    big_stack(|| {
        for tells in [false, true] {
            let mut g = Game::new(tells);
            g.goes(200);
            g.to(100);
            let before = g.counts(NOWHERE);
            g.to(180);
            assert_eq!(g.counts(NOWHERE), before + 80, "tells: {tells}");
        }
    });
}

/// Somebody hears late that the player went, and that they came back: they come to the same. Red with what stands decided by when it is heard.
#[test]
fn whoever_hears_of_it_late_comes_to_the_same() {
    big_stack(|| {
        for tells in [false, true] {
            let (mut at_once, mut late) = (Game::new(tells), Game::new(tells));
            for g in [&mut at_once, &mut late] {
                g.pulls(120, 7);
            }
            at_once.goes(200);
            let [went, came] = [(GOES, AWAY), (200, HOME)].map(|(f, site)| late.stands(0, f, site));
            late.to(GOES + 9);
            late.know(went);
            late.to(207);
            late.know(came);
            for g in [&mut at_once, &mut late] {
                g.to(260);
            }
            assert_eq!(at_once.rows(), late.rows(), "tells: {tells}");
            assert_eq!(late.heard(), [1, 7]);
        }
    });
}

/// Something flies from where somebody is into the place that was left, and stops there later than the rest. In the minute its script begins with its own step too: it has counted as if the player had
/// stayed, and so has what was there all along: that has the minute begin before it. Red with only the bodies of what waits left alone in the minute: then it counts what it had counted already.
#[test]
fn what_stopped_later_begins_later_in_the_minute() {
    big_stack(|| {
        // Not as in a game, with `tells`: there the box is where only the other player is, so here it's a copy that waits for their word, and flies nowhere.
        let (mut g, mut stayed) = (Game::new(false), Game::new(false));
        g.goes(200);
        let mut pushed = Vec::new();
        for g in [&mut g, &mut stayed] {
            let push = Input::Push { object: oid(FLIES), impulse: [5.0 * MASS, 0.0, 0.0], at: None };
            let push = g.by[1].next(Class::Input, Frame(GOES + 2), Bytes::from(push.encode()));
            pushed.push(push.id());
            g.know(push);
        }
        g.to(GOES + 1);
        let left = [RESTS, FLIES].map(|x| g.counts(x));
        g.to(199);
        let stood = [RESTS, FLIES].map(|x| g.counts(x));
        assert_eq!(stood[0], left[0]);
        let push = g.r.outcome(&pushed[0]);
        assert!(matches!(push, Some((_, Outcome::Applied { .. }))), "{push:?}");
        assert!(
            (left[1] + 10..left[1] + 60).contains(&stood[1]),
            "it flew on for a while: {left:?} {stood:?}, to {:?}",
            g.r.physics().pose(oid(FLIES))
        );
        g.to(260);
        stayed.to(260);
        for x in [HERE, RESTS, FLIES] {
            assert_eq!(g.counts(x), stayed.counts(x), "{x}, {stood:?} before");
        }
    });
}
