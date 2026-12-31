//! (Every player holds the whole domain, world-model.md 3.5c) A script that goes by something which is here only as it was, since somebody else was there: it reads
//! an object there, or it looks around itself and a place there is in reach. Player 1 was there and has left, and nobody has said yet how. By pe-logic's own scripts.
//!
//! - What it did is a guess, and leans on that place. The place's newest state is wanted.
//! - Nobody looks for what is here all the same, and nobody signs that there is none, however long it takes.
//! - Once player 1's word is in, the script goes by what is there, and the guess ends.
#![cfg(feature = "logic")]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_core::coords::CellKey;
use pe_logic::run::RunSettings;
use pe_logic::runtime::Settings;
use pe_replica::logic::{Described, LogicRunner};
use pe_replica::mock::MockClock;
use pe_replica::replica::cells::Arrival;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::far::Answer;
use pe_seams::presence::{Centres, ORDINARY};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    Class, DomainId, EntrySource, Frame, Hash, HostTime, MemberKey, ObjectId, Offset, Outcome, Pos, Replica,
    SignedEntry,
};
use pe_sim::{ComponentId, Transform};
use pe_world::components::{Access, Collider, RigidBody, body_kind, shape_kind};
use pe_world::edit::{Actor, AssetTarget, Op, Row, Target, Transaction};
use pe_world::script::{pack_source, tag_desc};
use pe_world::{BlobRef, BlobStore, GENESIS, Input, World, perm};

/// Cells of 32 m, one for each site.
const SITE: i32 = ORDINARY;
const SETTINGS: u128 = 8;
/// The object with the script, which only player 0 is near.
const MINE: u128 = 6_000;
/// An object where only player 1 was, and one beside [`MINE`] that it may hang on.
const FAR: u128 = 6_001;
const HOUSE: u128 = 5_999;
/// When both have signed where they are, when player 1 goes, from when on the script asks, and when player 1's word comes in: more than 10 s after that.
const SIGNED: u64 = 2;
const LEFT: u64 = 60;
const ASKS: u64 = 100;
const SAID: u64 = 760;

const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_234_567_891) };

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn pos(x: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, 3.0, 16.0])).expect("in range")
}

fn middle(site: u32) -> f64 {
    32.0 * f64::from(site) + 16.0
}

/// What somebody at a site signs: they take part in it and in the ones beside it.
fn stands(b: &mut EntryBuilder, f: u64, site: u32) -> SignedEntry {
    let centres = Centres::of(pos(middle(site)), SITE).expect("a place");
    let here = Input::Present { centres, jumps: f > SIGNED, angle: None };
    b.next(Class::Input, Frame(f), Bytes::from(here.encode()))
}

fn big_stack(f: impl FnOnce() + Send + 'static) {
    let stack = Settings::default().thread_stack();
    std::thread::Builder::new().stack_size(stack).spawn(f).unwrap().join().unwrap();
}

fn edit(ops: Vec<Op>) -> Bytes {
    let (actor, label) = (Actor::Person, None);
    Transaction { inline: vec![], actor, label, preconditions: vec![], ops, blobs: vec![] }.encode().into()
}

fn set(id: ObjectId, component: ComponentId, bytes: Vec<u8>) -> Op {
    Op::SetRow { id: Target::Existing(id), row: Row { component, instance: 0, bytes } }
}

fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|x| x.to_le_bytes()).collect()
}

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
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
}

/// Player 0's machine, which has the whole domain, and a script of pe-logic's tests on [`MINE`].
struct One {
    r: ReplicaImpl<PeWorld>,
    source: Source,
    other: MemberKey,
    script: Described,
    /// What is to be a guess.
    guesses: Vec<ObjectId>,
    /// Whether places wake here as somebody comes to them, as in a game. Else a script that looks around itself waits for good for its own place, where nobody was before both had signed.
    wakes: bool,
}

/// The rows of the script's component `of` on [`MINE`]: `first`, and each of `then` from its frame on.
struct Rows {
    of: &'static str,
    first: Vec<u8>,
    then: Vec<(u64, Vec<u8>)>,
}

impl One {
    /// [`MINE`] is at `x` metres. Player 0 is at site 1, and player 1 goes from `goes[0]` to `goes[1]`. With `house`, [`FAR`] is a loose box on [`HOUSE`], and the
    /// script may delete both.
    fn new(name: &str, rows: Rows, x: f64, goes: [u32; 2], house: bool) -> One {
        let keys = TestKeys::new(5, 2);
        let [mut b, mut other] = [0, 1].map(|m| EntryBuilder::new(&keys, m));
        // One of the others has to have built the script too. On a chain of its own, so that theirs starts afresh.
        let mut voter = EntryBuilder::restarted(&keys, 1, 1);
        let mut w = World::new(1, BlobStore::default());
        (0..2).for_each(|m| w.set_member(keys.key(m), perm::EDITOR | perm::ADMIN));
        w.create(oid(SETTINGS), None, keys.key(0), GENESIS).expect("made");
        w.set_access(oid(SETTINGS), Access::default()).expect("the settings");
        w.set_sim_range(1).expect("a range");
        let off = Transform::local([middle(7) - middle(1) - 2.0, 0.0, 0.0]);
        let far = if house { (Some(oid(HOUSE)), off) } else { (None, Transform::at(pos(middle(7)))) };
        let near = |x: f64| (None, Transform::at(pos(x)));
        let beside = if house { middle(1) + 2.0 } else { x - 2.0 };
        for (id, (parent, t)) in [(MINE, near(x)), (HOUSE, near(beside)), (FAR, far)] {
            w.create(oid(id), parent, keys.key(0), GENESIS).expect("made");
            w.insert(oid(id), t).expect("placed");
        }
        if house {
            let solid = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
            w.insert(oid(FAR), solid).expect("a shape");
            w.insert(oid(FAR), RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() }).expect("a body");
            w.settle_apart_anew();
        }

        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../pe-logic/tests/scripts").join(name);
        let tmp = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts");
        let tools = pe_logic::build::Toolchain::current().unwrap_or_else(|e| panic!("{e}"));
        let wasm = pe_logic::build::build(&tools, &dir, &pe_logic::build::engine_sdk(), &tmp);
        let wasm = wasm.unwrap_or_else(|e| panic!("{e}"));
        let mut runner = LogicRunner::new(Settings::default(), RunSettings::default()).expect("a runner");
        let source: Bytes = pack_source(&[("src/lib.rs", format!("// {name}").as_bytes())]).expect("an archive").into();
        let version = Hash(BlobRef::of(&source).hash);
        let script = runner.inbox().describe(&wasm, &version).expect("it describes");
        runner.insert(&wasm).expect("it loads");
        let mut components = vec![tag_desc(&version)];
        components.extend(script.components.iter().cloned());
        let commit =
            Op::commit_script(AssetTarget::New(0), None, source, Hash([1; 32]), Hash([2; 32]), script.module, 0);
        let applied = |w: &mut World, e: &SignedEntry| {
            let r = w.apply_edit(Frame(0), e).0;
            assert!(matches!(r, Outcome::Applied { .. }), "{r:?}");
        };
        let e = b.next(Class::Edit, Frame(0), edit(vec![Op::Register { components, modes: vec![] }, commit]));
        applied(&mut w, &e);
        let c = &e.entry;
        let asset = pe_world::script::asset_created(c.line, c.author, c.chain, c.seq, 0);
        let built = vec![Op::AttestBuild { script: asset, version, module: script.module }];
        applied(&mut w, &voter.next(Class::Edit, Frame(0), edit(built)));
        assert_eq!(w.end_frame(Frame(0)).activated.len(), 1);
        let Rows { of, first, then } = rows;
        let component = component(&script, of);
        let tagged = [MINE].into_iter().chain([HOUSE, FAR].into_iter().filter(|_| house));
        let mut rows: Vec<Op> = tagged.map(|x| set(oid(x), tag_desc(&version).id(), vec![])).collect();
        rows.push(set(oid(MINE), component, first));
        applied(&mut w, &b.next(Class::Edit, Frame(0), edit(rows)));

        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.on_loop_cap = u64::MAX;
        config.cut_every = 8;
        config.skip_replay_roots = false;
        let r = ReplicaImpl::new(PeWorld::new(w, DomainId(0)), config).expect("a replica");
        let mut r = r.with_runner(Box::new(runner));
        r.tell_others(keys.key(0), 5);
        r.places_load_within(0);
        r.hold_everything();
        let mut source = Source::default();
        source.add(stands(&mut b, SIGNED, 1));
        source.add(stands(&mut other, SIGNED, goes[0]));
        source.add(stands(&mut other, LEFT, goes[1]));
        for (f, row) in then {
            source.add(b.next(Class::Edit, Frame(f), edit(vec![set(oid(MINE), component, row)])));
        }
        let guesses = [HOUSE].into_iter().filter(|_| house).chain([MINE]).map(oid).collect();
        One { r, source, other: keys.key(1), script, guesses, wakes: false }
    }

    /// The same with places that wake.
    fn with_places(self) -> One {
        One { r: self.r.with_places(), wakes: true, ..self }
    }

    /// Each place that is to wake gets its minute, and what comes of it goes in. Whether there was any.
    fn wake(&mut self) -> bool {
        let places = self.r.places().expect("with places");
        let jobs = places.wake_here(64);
        let any = !jobs.is_empty();
        for job in jobs {
            places.put_in(job().expect("stepped")).expect("it goes in");
        }
        any
    }

    /// Steps to `f`. Now and then it goes on looking for whatever it looks for. Never is there anything to sign.
    fn to(&mut self, f: u64) {
        if let Some(tells) = self.r.tells() {
            tells.all_here_to(Frame(f));
        }
        self.r.advance(Frame(f), &mut self.source);
        for turn in 0.. {
            if !self.wakes || !self.wake() {
                break;
            }
            assert!(turn < 100, "frame {f}: a place wakes again and again");
            self.r.advance(Frame(f), &mut self.source);
        }
        assert_eq!((self.r.frame(), self.r.faults()), (Frame(f), 0));
        if f.is_multiple_of(15) {
            let (now_ms, reached) = (f * 1_000 / 60, BTreeSet::from([self.other]));
            let tells = self.r.tells().expect("it tells");
            let asks = tells.to_ask(&reached, now_ms);
            let signs = tells.to_sign(now_ms);
            assert!(asks.is_empty() && signs.is_empty(), "frame {f}: {asks:?}, {signs:?}");
        }
    }

    fn world(&self) -> &World {
        self.r.world().world()
    }

    /// The word at `at` of the script's component `of` on [`MINE`].
    fn word(&self, of: &str, at: usize) -> u32 {
        let row = self.world().store().get_raw(component(&self.script, of), oid(MINE)).expect("a row");
        u32::from_le_bytes(row[at..at + 4].try_into().expect("four bytes"))
    }

    /// All of them are this player's to say, since nobody else has them. Gives those that end.
    fn end_guesses(&mut self, f: u64) -> Vec<ObjectId> {
        let ours: Vec<_> = self.guesses.iter().map(|x| (Frame(f), *x, Frame(u64::MAX))).collect();
        self.r.end_guesses(&ours)
    }

    /// What is said above of a script that goes by the copy in `cell` from [`ASKS`] on. `seen` is called in every step after player 1's word, with how many those are.
    fn leans_and_ends(&mut self, cell: CellKey, mut seen: impl FnMut(&One, u64)) {
        (1..ASKS).for_each(|f| self.to(f));
        let w = self.world();
        assert!(w.is_old(&cell), "it tests nothing");
        assert!(w.open().is_empty() && !w.wants_newest().contains_key(&cell), "nothing went by it yet: {:?}", w.open());
        for f in ASKS..=SAID {
            self.to(f);
            let w = self.world();
            // The step of a frame is made on the way to the next one.
            if f > ASKS {
                assert!(w.open().things.keys().eq(&self.guesses), "frame {f}: {:?}", w.open());
                assert!(w.leaning().eq(self.guesses.iter().copied()), "frame {f}: a guess for another reason too");
                assert!(w.open().wants.is_empty(), "frame {f}: it is here: {:?}", w.open().wants);
                assert!(w.wants_newest().contains_key(&cell), "frame {f}: {:?}", w.wants_newest());
            }
        }
        assert_eq!(self.r.script_notes().not_run, BTreeMap::new());
        assert!(self.end_guesses(SAID).is_empty(), "player 1 may know better");
        // Nothing there is another than player 0 has it.
        let (from, at) = (self.other, Frame(SAID));
        let word = Answer { from, at, since: Some(Frame(0)), places: vec![], also: vec![], bytes: vec![] };
        self.r.walks().expect("it walks").take_answer(&word).expect("taken");
        for n in 1..=20 {
            self.to(SAID + n);
            seen(self, n);
        }
        assert!(!self.world().is_old(&cell));
        assert!(self.world().open().things.keys().eq(&self.guesses), "nothing ends by itself");
        assert_eq!(self.end_guesses(SAID + 20), self.guesses);
        for n in 21..=120 {
            self.to(SAID + n);
            seen(self, n);
            assert!(self.world().open().is_empty(), "{n} steps after: {:?}", self.world().open());
        }
    }
}

fn component(script: &Described, name: &str) -> ComponentId {
    script.components.iter().find(|c| c.name() == name).expect("a component").id()
}

/// An object as a row of a script has it, and these words after it.
fn names(at: u128, then: &[u32]) -> Vec<u8> {
    let mut row: Vec<u8> = [(at >> 64) as u64, at as u64].iter().flat_map(|w| w.to_le_bytes()).collect();
    row.extend(words(then));
    row
}

/// The script reads an object at site 7 in every step. Red with what is old looked for as if it were missing: about 8 s later player 0 signs that there is none. Red
/// too with the guess for any other reason than that it is old, since then it never ends, and with the place not asked for.
#[test]
fn what_a_script_reads_where_somebody_was_is_a_guess_until_they_have_said_how_it_is() {
    big_stack(|| {
        // `Look`: at what, and what it saw of that.
        let look = |at: u128| names(at, &[0; 4]);
        let rows = Rows { of: "Look", first: look(0), then: vec![(ASKS, look(FAR))] };
        let mut one = One::new("switch", rows, middle(1), [7, 4], false);
        let cell = one.world().places().cell(oid(FAR)).expect("a place");
        one.leans_and_ends(cell, |one, n| {
            // It has a pose, and is on.
            assert_eq!(one.word("Look", 16), 2 + 4, "{n} steps after");
        });
    });
}

/// The script counts in every step what is within 10 m, 6 m from the border to where player 1 was. Red with a guess that doesn't say which places it looked at, since then
/// it never ends, and with those not asked for.
#[test]
fn what_a_script_sees_around_it_where_somebody_was_is_a_guess_until_they_have_said_how_it_is() {
    big_stack(|| {
        // `Seek`: what for, how often in a step, how far, and how many it got.
        let seek = |n: u32| words(&[0, n, 10.0f32.to_bits(), 0]);
        let rows = Rows { of: "Seek", first: seek(0), then: vec![(ASKS, seek(1))] };
        let mut one = One::new("busy", rows, 90.0, [4, 7], false).with_places();
        let mut had = None;
        one.leans_and_ends(CellKey { level: SITE, c: [3, 0, 0] }, |one, n| {
            // [`HOUSE`] is all there is: a search leaves out the one that searches.
            let got = one.word("Seek", 12);
            assert_eq!(got, *had.get_or_insert(got - 1) + n as u32, "{n} steps after");
        });
    });
}

/// In one step the script deletes a house beside it, on which a box hangs that lies at site 7. Both are gone, as a guess for the place where the box was. Red with that place
/// looked up after the box is gone: nobody asks for it then, and the guess never ends.
#[test]
fn what_a_script_deletes_with_something_old_on_it_is_a_guess_until_they_have_said_how_it_is() {
    big_stack(|| {
        // `Order`: on what, and 1 to destroy it.
        let order = |kind: u32| names(HOUSE, &[kind, 0]);
        let rows = Rows { of: "Order", first: order(0), then: vec![(ASKS, order(1)), (ASKS + 1, order(0))] };
        let mut one = One::new("switch", rows, middle(1), [7, 4], true);
        let cell = one.world().places().cell(oid(FAR)).expect("a place");
        assert_eq!(cell.c[0] >> (SITE - cell.level).max(0), 7, "it lies there by itself: {cell:?}");
        one.leans_and_ends(cell, |one, n| {
            let there = [HOUSE, FAR].map(|x| one.world().store().exists(oid(x)));
            assert_eq!(there, [false; 2], "{n} steps after");
        });
    });
}

/// (`1343p2`, @world-chunks) A crate with a script lies where nobody is and nobody was since the last word, so this machine has it right. What the script reads lies where player 1 is by now, and is old. The crate is no guess, for
/// however long: its script stands still. Red with scripts that run where nobody is: it is one again with every step, whatever was decided about it.
#[test]
fn a_script_where_nobody_is_goes_by_nothing_old() {
    big_stack(|| {
        let first = names(FAR, &[0; 4]);
        let mut one = One::new("switch", Rows { of: "Look", first, then: vec![] }, middle(11), [4, 7], false);
        for f in 1..=LEFT + 300 {
            // Before they say where they are, everybody may be anywhere.
            if f == LEFT - 20 {
                let (from, at, since) = (one.other, Frame(LEFT - 30), Some(Frame(0)));
                let word = Answer { from, at, since, places: vec![], also: vec![], bytes: vec![] };
                one.r.walks().expect("it walks").take_answer(&word).expect("taken");
            }
            one.to(f);
            assert!(one.world().open().is_empty(), "frame {f}: {:?}", one.world().open());
        }
        assert!(one.world().is_old_thing(oid(FAR)), "it tests nothing: what the script reads is right");
        assert!(!one.world().is_old_thing(oid(MINE)), "it tests nothing: it's only a copy itself");
    });
}

/// (Case 46, `l46-1107b`) A script's thing is told, and what the script reads is here only as it was. In the step it was told for it counts as no copy, so the script ran on it, could
/// not go on, and made it a guess from that very step on: whoever had it for certain said so again, and so on without end, with all since stepped again each time.
/// - **Far**, where player 1 is: they run it, and it is no guess. Red with the script's run in that step taken for one that nobody speaks for.
/// - **Near** player 0: nobody else says what it did, so it is a guess from that step on. Red with every told thing passed over.
/// - **Where nobody is:** time stands still, so its script doesn't run, and it is no guess. Red with scripts that run there.
#[test]
fn what_was_told_of_something_far_is_no_guess_for_its_script() {
    const TOLD: u64 = 120;
    big_stack(|| {
        for (what, x, goes, asks, guess) in [
            ("far", middle(7), [7, 8], 0, None),
            ("near", middle(1), [7, 4], TOLD, Some(Frame(TOLD))),
            ("where nobody is", middle(7), [7, 4], 0, None),
        ] {
            let look = |at: u128| names(at, &[0; 4]);
            let first = if asks == 0 { FAR } else { 0 };
            let then = if asks == 0 { vec![] } else { vec![(asks, look(FAR))] };
            let mut one = One::new("switch", Rows { of: "Look", first: look(first), then }, x, goes, false);
            let to = |one: &mut One, f: u64| {
                one.r.tells().expect("it tells").all_here_to(Frame(f));
                one.r.advance(Frame(f), &mut one.source);
                assert_eq!((one.r.frame(), one.r.faults()), (Frame(f), 0), "{what}");
            };
            one.r.keep_state(Frame(TOLD));
            (1..=TOLD).for_each(|f| to(&mut one, f));
            assert!(one.world().open().is_empty(), "{what}: no guess before: {:?}", one.world().open());
            assert!(one.world().is_old_thing(oid(FAR)), "{what}: it tests nothing, what the script reads is right");
            assert_eq!(one.world().is_old_thing(oid(MINE)), asks == 0, "{what}: whether it's a copy itself");
            to(&mut one, TOLD + 1);
            // Just as it is here: it counts as told all the same.
            let told = one.r.things_at(Frame(TOLD), [oid(MINE)]).expect("a kept state");
            assert_eq!(told.ids, [oid(MINE)].into(), "{what}");
            one.r.arrive(Arrival { named: Some(oid(MINE)), tellers: vec![one.other], ..told }).expect("it goes in");
            for f in [TOLD + 2, TOLD + 30] {
                to(&mut one, f);
                let is = one.world().open().things.get(&oid(MINE)).copied();
                assert_eq!(is, guess, "{what}, frame {f}: since when it is a guess");
                assert!(!one.world().open().things.contains_key(&oid(FAR)), "{what}, frame {f}");
            }
            assert_eq!(one.r.script_notes().not_run, BTreeMap::new(), "{what}");
        }
    });
}
