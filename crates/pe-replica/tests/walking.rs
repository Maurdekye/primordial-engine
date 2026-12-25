//! (Regions, step 3c; replica.md 6.5) A player walks along a row of towers with only what is near them, and gets each place they come
//! to from somebody who has it: in all of it, checked, and exactly as it is there. A failing version for each rule is named at its
//! test.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_core::coords::CellKey;
use pe_replica::mock::MockClock;
use pe_replica::{KeptPolicy, PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::cubes::EVERYTHING;
use pe_seams::presence::walking::{Came, CellAsk, Gave, Left, NotTaken, Says, Sees, Walks, Wanted};
use pe_seams::presence::{Centres, ORDINARY, Zone};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, DomainId, EntrySource, Frame, HostTime, MemberKey, ObjectId, Offset, Pos, Replica, SignedEntry};
use pe_sim::Transform;
use pe_world::components::{Access, Collider, RigidBody, body_kind, shape_kind};
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::{BlobStore, GENESIS, Input, InputSettings, World, perm};

const SITES: u128 = 12;
const HIGH: u128 = 4;
/// A frame is stated every so many.
const EVERY: u64 = 12;
/// No action comes later than this many frames.
const BEHIND: u64 = 10;
/// The walker, and somebody who has all of the world.
const WALKER: usize = 0;
const GIVER: usize = 1;

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn brick(site: u128, k: u128) -> ObjectId {
    oid(100 * (site + 1) + k)
}

fn pos(x: f64, y: f64, z: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range")
}

fn middle(site: u128) -> f64 {
    32.0 * site as f64 + 16.0
}

/// A row of towers, one in each cell of 32 m, and a pebble beside each, in a smaller cell.
fn genesis(keys: &TestKeys) -> World {
    let mut w = World::new(1, BlobStore::default());
    let k = keys.key(0);
    for m in 0..2 {
        w.set_member(keys.key(m), perm::EDITOR | perm::ADMIN);
    }
    w.create(oid(8), None, k, GENESIS).expect("made");
    w.set_access(oid(8), Access::default()).expect("the settings");
    let settings = InputSettings { push_budget: 1_000_000, ..w.input_settings() };
    w.set_input_settings(settings).expect("within what is allowed");
    w.set_sim_range(1).expect("a range");
    let mut make = |id: ObjectId, at: Pos, kind: u32, half: [f32; 3]| {
        w.create(id, None, k, GENESIS).expect("made");
        w.insert(id, Transform::at(at)).expect("placed");
        let body = RigidBody {
            kind,
            friction: 0.6,
            gravity_scale: 1.0,
            may_sleep: 1,
            grabbable: 1,
            density: 500.0,
            ..RigidBody::DYNAMIC_DEFAULT
        };
        w.insert(id, body).expect("a body");
        let shape = Collider { kind: shape_kind::BOX, size: half, ..Collider::default() };
        w.insert(id, shape).expect("a shape");
    };
    make(oid(1), pos(16.0 * SITES as f64, -0.5, 16.0), body_kind::STATIC, [16.0 * SITES as f32 + 20.0, 0.5, 20.0]);
    for site in 0..SITES {
        for n in 0..HIGH {
            let off = 0.05 * ((n * 7 + site * 3) % 5) as f64;
            let at = pos(middle(site) + off, 0.25 + 0.5 * n as f64, 16.0 - off);
            make(brick(site, n), at, body_kind::DYNAMIC, [0.25; 3]);
        }
        make(brick(site, HIGH), pos(middle(site) + 3.0, 0.03, 18.0), body_kind::DYNAMIC, [0.03; 3]);
    }
    w
}

/// What somebody at a site signs: they take part in things as small as the pebbles.
fn stand(site: u128) -> Centres {
    Centres::of(pos(middle(site), 1.0, 16.0), ORDINARY - 5).expect("a place")
}

fn zone(site: u128, cells: u8) -> Zone {
    Zone { centres: stand(site), cells }
}

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
    horizon: Option<Frame>,
}

impl Source {
    fn add(&mut self, e: SignedEntry) {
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
        self.horizon
    }
}

const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_234_567_891) };

struct Machine {
    r: ReplicaImpl<PeWorld>,
    source: Source,
    /// No action comes later here than this many frames.
    behind: u64,
}

impl Machine {
    fn new(w: World, me: MemberKey) -> Machine {
        Machine::keeping(w, me, KeptPolicy::at(pe_seams::SimRate::DEFAULT))
    }

    fn keeping(w: World, me: MemberKey, kept: KeptPolicy) -> Machine {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.kept = kept;
        // A frame can be asked for once nothing changes it any more.
        config.on_loop_cap = BEHIND;
        config.cut_every = 4;
        config.sig_every = EVERY;
        config.state_every = EVERY;
        config.skip_unsigned_roots = true;
        let mut r = ReplicaImpl::new(PeWorld::new(w, DomainId(0)), config)
            .expect("a replica")
            .with_reruns()
            .with_swaps(15)
            .with_places()
            .with_sig_thread_inline();
        r.tell_others(me, EVERY);
        r.ask_who_tells(Arc::new(|_, _, _| true));
        Machine { r, source: Source::default(), behind: BEHIND }
    }

    fn to(&mut self, f: u64) {
        self.source.horizon = f.checked_sub(self.behind).map(Frame);
        self.r.advance(Frame(f), &mut self.source);
        // What came in from further back is stepped beside the live line: the present waits for it. So it does for places that wake.
        for turn in 0.. {
            let s = self.r.rerun_status();
            // One that has come in counts as under way until nothing goes back to before it any more.
            let done = s.job.is_none() && (!s.under_way || s.replaced.is_some());
            // It leaves the present where it had come to.
            if done && self.r.frame() == Frame(f) && !self.wake() {
                break;
            }
            assert!(turn < 1_000, "frame {f}: {s:?}");
            self.r.advance(Frame(f), &mut self.source);
        }
        let _ = self.r.sig_points_due(self.source.horizon, 8, &self.source);
        if let Some(b) = self.r.beside() {
            let _ = b.sig_points_due(self.source.horizon, 8, &self.source);
        }
        assert_eq!((self.r.frame(), self.r.faults()), (Frame(f), 0));
    }

    fn world(&self) -> &World {
        self.r.world().world()
    }

    /// Each place here that is to wake gets its minute, and what comes of it goes in. Whether there was any.
    fn wake(&mut self) -> bool {
        let places = self.r.places().expect("with places");
        let jobs = places.wake_here(64);
        let any = !jobs.is_empty();
        for job in jobs {
            places.put_in(job().expect("stepped")).expect("it goes in");
        }
        any
    }

    fn walks(&mut self) -> &mut dyn Walks {
        self.r.walks().expect("a world of which everybody has a part")
    }
}

/// What the walker wants: one cell more than their range, and `doubts` once more.
struct Wants {
    zone: Zone,
    doubts: Vec<CellKey>,
    apart: Vec<CellKey>,
}

impl Wants {
    fn at(site: u128) -> Wants {
        Wants { zone: zone(site, 2), doubts: Vec::new(), apart: Vec::new() }
    }
}

fn lies_in(inner: &CellKey, outer: &CellKey) -> bool {
    let up = outer.level - inner.level;
    up >= 0 && (0..3).all(|a| inner.c[a] >> up == outer.c[a])
}

impl Sees for Wants {
    fn wants(&self, cell: &CellKey) -> bool {
        self.zone.holds(cell)
    }
    fn zone(&self) -> &Zone {
        &self.zone
    }
    fn doubts(&self, cell: &CellKey, _: Frame) -> bool {
        self.doubts.contains(cell)
    }
    fn doubts_in(&self, cube: &CellKey, _: Frame) -> bool {
        self.doubts.iter().any(|c| lies_in(c, cube))
    }
    fn apart(&self, cube: &CellKey) -> bool {
        self.apart.contains(cube)
    }
    fn on(&self, level: i32) -> Vec<CellKey> {
        self.zone.on(level)
    }
}

/// A request and its answer, on their way.
struct Asked {
    at: Frame,
    zone: Zone,
    asks: Vec<CellAsk>,
    gave: Gave,
}

impl Asked {
    /// The walker asks for what they lack at `site`, and the giver answers at once. `None` if nothing is lacking.
    fn ask(walker: &mut Machine, giver: &mut Machine, wants: &Wants, me: MemberKey) -> Option<Asked> {
        Asked::ask_for(walker.walks(), giver, wants, me)
    }

    fn ask_for(walks: &dyn Walks, giver: &mut Machine, wants: &Wants, me: MemberKey) -> Option<Asked> {
        let at = walks.asks_as_of()?;
        let asks = walks.with_own(at, &wants.zone, walks.lacks(wants, 512));
        if asks.is_empty() {
            return None;
        }
        let guessed = walks.guesses(at, &wants.zone, &asks);
        let wanted = Wanted {
            asker: me,
            at,
            cells: &asks,
            zone: &wants.zone,
            guessed: &guessed,
            only_hashes: false,
            alone: false,
        };
        let gave = giver.walks().give(&wanted, &|_, _| true);
        Some(Asked { at, zone: wants.zone.clone(), asks, gave })
    }

    fn take(&self, walker: &mut Machine) -> Result<usize, NotTaken> {
        self.take_in(walker.walks())
    }

    fn take_in(&self, walks: &mut dyn Walks) -> Result<usize, NotTaken> {
        let cells: Vec<(CellAsk, Says)> = self.asks.iter().copied().zip(self.gave.says.iter().copied()).collect();
        let (rest, bytes) = (self.gave.rest, &self.gave.bytes[..]);
        walks.take(&Came { at: self.at, cells: &cells, zone: &self.zone, rest, bytes })
    }
}

type Seen = (Option<pe_physics::Pose>, Option<([f32; 3], [f32; 3])>, Option<Transform>);

fn seen(m: &Machine, x: ObjectId) -> Seen {
    let ph = m.r.physics();
    (ph.pose(x).ok(), ph.velocity(x).ok(), m.world().store().get::<Transform>(x).copied())
}

fn push(b: &mut EntryBuilder, f: u64, object: ObjectId, impulse: [f32; 3]) -> SignedEntry {
    b.next(Class::Input, Frame(f), Bytes::from(Input::Push { object, impulse, at: None }.encode()))
}

struct Two {
    keys: TestKeys,
    b: Vec<EntryBuilder>,
    walker: Machine,
    giver: Machine,
}

impl Two {
    /// Both have all of the world, and the walker stands at site 1.
    fn new() -> Two {
        Two::keeping(KeptPolicy::at(pe_seams::SimRate::DEFAULT))
    }

    fn keeping(kept: KeptPolicy) -> Two {
        let keys = TestKeys::new(5, 2);
        let w = genesis(&keys);
        Two::of(keys, w, kept)
    }

    fn of(keys: TestKeys, w: World, kept: KeptPolicy) -> Two {
        let b = vec![EntryBuilder::new(&keys, WALKER), EntryBuilder::new(&keys, GIVER)];
        let machine = |m: usize| Machine::keeping(w.clone(), keys.key(m), kept);
        let (walker, giver) = (machine(WALKER), machine(GIVER));
        let mut two = Two { keys, b, walker, giver };
        two.goes(2, 1);
        let stands = Input::Present { centres: stand(SITES - 1), jumps: false };
        let e = two.b[GIVER].next(Class::Input, Frame(2), Bytes::from(stands.encode()));
        two.add(e);
        two
    }

    fn add(&mut self, e: SignedEntry) {
        self.walker.source.add(e.clone());
        self.giver.source.add(e);
    }

    /// The walker signs to be at a site.
    fn goes(&mut self, f: u64, site: u128) {
        let present = Input::Present { centres: stand(site), jumps: true };
        let e = self.b[WALKER].next(Class::Input, Frame(f), Bytes::from(present.encode()));
        self.add(e);
    }

    fn to(&mut self, f: u64) {
        self.giver.to(f);
        self.walker.to(f);
    }

    /// The walker lets everything go that is more than three cells away from `site`.
    fn drops(&mut self, site: u128) {
        let keep = zone(site, 3);
        if self.walker.walks().is_whole() {
            self.walker.walks().become_part();
        }
        self.walker.walks().drop_unkept(&|c| keep.holds(c), &|c| keep.meets(c), 64);
    }

    /// Everything in the cells next to `site` is the same for both.
    fn same(&self, what: &str, site: u128) {
        for s in site.saturating_sub(1)..=(site + 1).min(SITES - 1) {
            for n in 0..=HIGH {
                let (a, b) = (seen(&self.walker, brick(s, n)), seen(&self.giver, brick(s, n)));
                assert!(b.0.is_some() && a == b, "{what}: brick {n} of site {s}: {a:?}, not {b:?}");
            }
        }
    }
}

/// They walk from one end to the other, with bricks pushed about on the way, before a place comes, while it does and after. Each
/// place is there before they reach it, is what the other one has, and goes again behind them. Red with the cells taken as they
/// come but not stepped on from their own frame, with smaller cells left out of an answer, and with the world's first
/// state always counted among those that something may be stepped from.
#[test]
fn whoever_walks_has_every_place_they_come_to() {
    // States are kept for four seconds here, not for ten minutes: what went is remembered as long as one is kept that has it.
    let kept = KeptPolicy { every: 60, window: 240, ..KeptPolicy::at(pe_seams::SimRate::DEFAULT) };
    let mut two = Two::keeping(kept);
    let me = two.keys.key(WALKER);
    let mut site = 1;
    let mut on_way: Option<(u64, Asked)> = None;
    let (mut came, mut bytes, mut most_here) = (0, 0, 0);
    for f in 1..=1_400u64 {
        if f % 120 == 0 && site + 2 < SITES {
            site += 1;
            two.goes(f, site);
        }
        if f % 35 == 0 {
            // Some of these are past, some near, some ahead of the walker. Only who is in range of a brick can push it.
            let of = u128::from(f / 35 * 5) % SITES;
            let who = if of.abs_diff(site) <= 1 { WALKER } else { GIVER };
            let e = push(&mut two.b[who], f - f % 4, brick(of, u128::from(f) % HIGH), [30.0, 60.0, -20.0]);
            two.add(e);
        }
        two.to(f);
        if f < 30 {
            continue;
        }
        if f % 15 == 0 {
            two.drops(site);
        }
        match &on_way {
            Some((at, asked)) if *at <= f => {
                // What they let go a moment ago is still in their older state.
                let here = |s: &Says| matches!(s, Says::Here(_) | Says::Same);
                assert!(asked.gave.says.iter().all(here), "{f}: {:?}", asked.gave.says);
                came += asked.take(&mut two.walker).unwrap_or_else(|e| panic!("frame {f}: {e:?}"));
                bytes += asked.gave.bytes.len();
                on_way = None;
            }
            Some(_) => {}
            None => {
                let asked = Asked::ask(&mut two.walker, &mut two.giver, &Wants::at(site), me);
                on_way = asked.map(|a| (f + 9, a));
            }
        }
        if f > 200 && f % 120 > 60 {
            two.same(&format!("frame {f}"), site);
            let here = (0..SITES).filter(|&s| two.walker.world().store().exists(brick(s, 0))).count();
            most_here = most_here.max(here);
        }
    }
    let open = two.walker.world().open();
    assert!(open.things.is_empty(), "{open:?}");
    println!("{came} things came, in {bytes} bytes; {most_here} of {SITES} sites here at most");
    let since = two.walker.r.unwanted_since().unwrap_or(Frame(1_400));
    assert!(since > Frame(1_000), "what went long ago is forgotten: {since:?}");
    assert!(came > 5 * 6 && most_here <= 8, "{came}, {most_here}");
}

/// The walker stands somewhere with a part of the world and `f` frames on the clock, and lacks the place beyond.
fn lacking() -> (Two, u64, Wants) {
    let mut two = Two::new();
    for f in 1..=100 {
        two.to(f);
        if f > 30 {
            two.drops(1);
        }
    }
    assert!(!two.walker.world().store().exists(brick(9, 0)), "it has gone");
    two.goes(101, 6);
    (101..=140).for_each(|f| two.to(f));
    (two, 140, Wants::at(6))
}

/// A giver who leaves something out, sends something else than they say, or says that nothing smaller lies in a cell though there
/// does, is found out, and nothing of it goes in. Red with any of the checks left out.
#[test]
fn what_isn_t_as_its_giver_says_doesn_t_come_in() {
    let (mut two, _, wants) = lacking();
    let me = two.keys.key(WALKER);
    let good = Asked::ask(&mut two.walker, &mut two.giver, &wants, me).expect("something is lacking");
    let before = two.walker.world().clone();
    let mut refused = |what: &str, a: &Asked| {
        let r = a.take(&mut two.walker);
        assert!(matches!(r, Err(NotTaken::Wrong(_))), "{what}: {r:?}");
        println!("{what}: {r:?}");
    };
    let full = |a: &Asked| a.gave.says.iter().position(|s| matches!(s, Says::Here(_))).expect("one that is here");
    let with = |change: &dyn Fn(&mut Asked)| {
        let Asked { at, zone, asks, gave } = &good;
        let mut a = Asked { at: *at, zone: zone.clone(), asks: asks.clone(), gave: gave.clone() };
        change(&mut a);
        a
    };
    refused(
        "another hash",
        &with(&|a| {
            let i = full(a);
            a.gave.says[i] = Says::Here(pe_seams::Hash([7; 32]));
        }),
    );
    refused("another frame", &with(&|a| a.at = Frame(a.at.0 - EVERY)));
    refused("something that came along", &with(&|a| a.gave.rest = pe_seams::Hash([7; 32])));
    refused("nothing sent", &with(&|a| a.gave.bytes.clear()));
    refused(
        "bytes missing",
        &with(&|a| {
            a.gave.bytes.pop();
        }),
    );
    refused("the same as nothing", &with(&|a| a.gave.says.iter_mut().for_each(|s| *s = Says::Same)));
    refused(
        "more than was asked for",
        &with(&|a| {
            let i = full(a);
            a.asks.remove(i);
            a.gave.says.remove(i);
        }),
    );
    // A brick or a pebble that the giver hasn't got, and says nothing of.
    for n in [1, HIGH] {
        let mut w = genesis(&two.keys);
        w.insert(brick(6, n), Transform::at(pos(middle(6), 0.25, 3_000.0))).expect("far away");
        let mut liar = Machine::new(w, two.keys.key(GIVER));
        liar.source.entries = two.giver.source.entries.clone();
        (1..=140).for_each(|f| liar.to(f));
        let mut a = Asked::ask(&mut two.walker, &mut liar, &wants, me).expect("something is lacking");
        a.gave.says = good.gave.says.clone();
        let r = a.take(&mut two.walker);
        assert!(matches!(r, Err(NotTaken::Wrong(_))), "brick {n}: {r:?}");
    }
    assert!(two.walker.world().here().is_same(before.here()), "nothing went in");
    good.take(&mut two.walker).expect("as it is");
    (141..=160).for_each(|f| two.to(f));
    two.same("after it all", 6);
}

/// A place somebody was in meanwhile is asked for again: where nothing changed the answer is one word, and nothing is stepped again; else
/// the new state takes the place of the old. Red if what is here is never replaced, and with the ground asked for along with it.
#[test]
fn a_place_that_may_have_changed_is_asked_for_by_its_hash() {
    let (mut two, mut f, mut wants) = lacking();
    let me = two.keys.key(WALKER);
    Asked::ask(&mut two.walker, &mut two.giver, &wants, me).expect("lacking").take(&mut two.walker).expect("right");
    let run = |two: &mut Two, f: &mut u64, n: u64| {
        for _ in 0..n {
            *f += 1;
            two.to(*f);
        }
    };
    run(&mut two, &mut f, 40);
    assert_eq!(two.walker.walks().lacks(&wants, 512), []);
    let place = |s: u128| CellKey { level: ORDINARY, c: [s as i128, 0, 0] };
    wants.doubts = vec![place(5), place(6)];
    let again = Asked::ask(&mut two.walker, &mut two.giver, &wants, me).expect("in doubt");
    assert_eq!(again.asks.iter().map(|a| a.cell).collect::<Vec<_>>(), [place(5), place(6)]);
    assert!(again.asks.iter().all(|a| a.have.is_some()));
    assert_eq!(again.gave.says, [Says::Same; 2]);
    let put_in = two.walker.r.cell_counts().put_in;
    assert_eq!(again.take(&mut two.walker), Ok(0));
    run(&mut two, &mut f, 20);
    assert_eq!(two.walker.r.cell_counts().put_in, put_in, "nothing is stepped again");
    let since = |two: &Two, c| two.walker.world().here().known(c).and_then(|k| pe_world::walk::since(&k));
    assert_eq!(since(&two, &place(6)), Some(again.at));

    // The giver knows of a push that never reached the walker's machine. It is by the walker, since only they are in range.
    let e = push(&mut two.b[WALKER], f + 1, brick(6, HIGH - 1), [60.0, 0.0, 10.0]);
    two.giver.source.add(e);
    run(&mut two, &mut f, 150);
    assert_ne!(seen(&two.walker, brick(6, HIGH - 1)), seen(&two.giver, brick(6, HIGH - 1)));
    let again = Asked::ask(&mut two.walker, &mut two.giver, &wants, me).expect("in doubt");
    assert!(matches!(again.gave.says[..], [Says::Same, Says::Here(_)]), "{:?}", again.gave.says);
    assert!(again.take(&mut two.walker).expect("right") > 0);
    run(&mut two, &mut f, 20);
    two.same("replaced", 6);
}

/// The air above the place comes back alone, with nothing in it: it stays. Red with what costs no step left on the list of what is to
/// go.
#[test]
fn an_empty_place_that_comes_back_stays() {
    let (mut two, mut f, wants) = lacking();
    let me = two.keys.key(WALKER);
    let at = two.walker.walks().asks_as_of().expect("it has stated some");
    let holds = |a: &CellAsk| !two.giver.world().things_in(&[(a.cell, true)]).is_empty();
    let lacks = two.walker.walks().lacks(&wants, 512);
    let asks: Vec<CellAsk> = lacks.into_iter().filter(|a| a.within && !holds(a)).collect();
    let air: Vec<CellKey> = asks.iter().map(|a| a.cell).collect();
    assert!(!air.is_empty(), "the air above site 6 went");
    let wanted =
        Wanted { asker: me, at, cells: &asks, zone: &wants.zone, guessed: &[], only_hashes: false, alone: false };
    let gave = two.giver.walks().give(&wanted, &|_, _| true);
    let put_in = two.walker.r.cell_counts().put_in;
    assert!(gave.says.iter().all(|s| matches!(s, Says::Here(_))), "{:?} of {asks:?}", gave.says);
    let asked = Asked { at, zone: wants.zone.clone(), asks, gave };
    asked.take(&mut two.walker).expect("right");
    for _ in 0..30 {
        f += 1;
        two.to(f);
        let here = two.walker.world().here();
        assert!(air.iter().all(|c| here.has(c)), "frame {f}");
    }
    assert_eq!(two.walker.r.cell_counts().put_in, put_in, "it cost no step");
}

/// The walker has a box far away from the house it hangs on, and of the house what is above the box. Its gate is moved closer, which they
/// don't hear of: they haven't got it. Then the cell comes in alone that the house lay in, with nothing in it. So the house
/// doesn't count in it here either, and they state of that place what everybody does. Red with such a cell written into the map
/// alone.
#[test]
fn a_place_comes_in_without_the_house_that_lay_in_it() {
    let keys = TestKeys::new(5, 2);
    let mut w = genesis(&keys);
    let (house, gate, box_) = (oid(50), oid(51), oid(52));
    let fixed = RigidBody { kind: body_kind::STATIC, ..RigidBody::DYNAMIC_DEFAULT };
    let shape = |half| Collider { kind: shape_kind::BOX, size: [half; 3], ..Collider::default() };
    let out = |z| Transform::local([0.0, 0.0, z]);
    for (id, parent, at) in [
        (house, None, Transform::at(pos(middle(10), 0.25, 26.0))),
        (gate, Some(house), out(1.5)),
        (box_, Some(house), Transform::local([middle(1) - middle(10), -0.15, 0.0])),
    ] {
        w.create(id, parent, keys.key(0), GENESIS).expect("made");
        w.insert(id, at).expect("placed");
        w.insert(id, shape(if id == box_ { 0.1 } else { 0.25 })).expect("a shape");
    }
    w.insert(house, fixed).expect("a body");
    w.insert(box_, RigidBody::DYNAMIC_DEFAULT).expect("a body");
    w.settle_apart_anew();
    let mut two = Two::of(keys, w, KeptPolicy::at(pe_seams::SimRate::DEFAULT));
    for f in 1..=100 {
        two.to(f);
        if f > 30 {
            two.drops(1);
        }
    }
    let lies = |m: &Machine| m.world().places().cell(house).expect("a cell");
    let (lay, here) = (lies(&two.giver), two.walker.world());
    assert!(here.store().exists(box_) && !here.store().exists(gate) && here.is_alone(house));
    assert!(lies(&two.walker) == lay && !here.here().has(&lay));

    let row = Row {
        component: <Transform as pe_sim::Component>::ID,
        instance: 0,
        bytes: bytemuck::bytes_of(&out(0.3)).to_vec(),
    };
    let ops = vec![Op::SetRow { id: Target::Existing(gate), row }];
    let (actor, label, preconditions) = (Actor::Person, None, vec![]);
    let tx = Transaction { actor, label, preconditions, ops, blobs: vec![], inline: vec![] };
    let e = two.b[GIVER].next(Class::Edit, Frame(101), Bytes::from(tx.encode()));
    two.add(e);
    (101..=150).for_each(|f| two.to(f));
    assert!(lies(&two.giver) != lay && lies(&two.walker) == lay, "they don't know");

    let at = two.walker.walks().asks_as_of().expect("it has stated some");
    let (asks, zone) = (vec![CellAsk { cell: lay, within: false, have: None }], zone(1, 3));
    let me = two.keys.key(WALKER);
    let wanted = Wanted { asker: me, at, cells: &asks, zone: &zone, guessed: &[], only_hashes: false, alone: false };
    let gave = two.giver.walks().give(&wanted, &|_, _| true);
    let asked = Asked { at, zone: zone.clone(), asks, gave };
    assert_eq!(asked.take(&mut two.walker), Ok(0), "there is nothing in it");
    (151..=180).for_each(|f| two.to(f));
    let (mine, theirs) = (two.walker.world(), two.giver.world());
    assert!(mine.here().has(&lay) && mine.is_alone(house));
    assert_eq!(mine.cell_hash(&lay), theirs.cell_hash(&lay), "{:?}", mine.open());
}

/// A place that was wrong here is replaced as of a frame from before some that are stated already. Those are stated anew, but the
/// states kept for others are the old ones: nothing is given from them. Red with only the actions compared.
#[test]
fn nothing_is_given_from_before_a_place_was_put_right() {
    let (mut two, mut f, mut wants) = lacking();
    let me = two.keys.key(WALKER);
    Asked::ask(&mut two.walker, &mut two.giver, &wants, me).expect("lacking").take(&mut two.walker).expect("right");
    let run = |two: &mut Two, f: &mut u64, n: u64| {
        for _ in 0..n {
            *f += 1;
            two.to(*f);
        }
    };
    run(&mut two, &mut f, 40);
    // The giver's machine alone knows of a push. It is by the walker, since only they are in range.
    let e = push(&mut two.b[WALKER], f + 1, brick(6, HIGH - 1), [60.0, 0.0, 10.0]);
    two.giver.source.add(e);
    run(&mut two, &mut f, 60);
    let cell = CellKey { level: ORDINARY, c: [6, 0, 0] };
    wants.doubts = vec![cell];
    let again = Asked::ask(&mut two.walker, &mut two.giver, &wants, me).expect("in doubt");
    run(&mut two, &mut f, 3 * EVERY);
    let old = two.walker.walks().asks_as_of().expect("stated");
    assert!(old > again.at);
    assert!(again.take(&mut two.walker).expect("right") > 0);
    two.giver.walks().become_part();
    let (mut given, mut said) = (0, Vec::new());
    for _ in 0..4 * EVERY {
        run(&mut two, &mut f, 1);
        // The other way round.
        let who = two.keys.key(GIVER);
        let Some(asked) = Asked::ask(&mut two.giver, &mut two.walker, &wants, who) else { continue };
        // The giver lacks other cells too, now that it has only a part, and the walker hasn't all of them.
        let of = |(a, says): (&CellAsk, &Says)| a.cell == cell && matches!(says, Says::Here(_) | Says::Same);
        given += u32::from(asked.asks.iter().zip(&asked.gave.says).any(of));
        said.push((f, asked.at, asked.asks.len(), asked.gave.says.first().copied()));
        let r = asked.take(&mut two.giver);
        assert!(!matches!(r, Err(NotTaken::Wrong(_))), "frame {f}, as of {:?}: {r:?}", asked.at);
        // Of one who has nothing to compare it with, all of it comes.
        let asks = [CellAsk { cell, within: false, have: None }];
        let wanted = Wanted {
            asker: who,
            at: asked.at,
            cells: &asks,
            zone: &asked.zone,
            guessed: &[],
            only_hashes: false,
            alone: false,
        };
        let gave = two.walker.walks().give(&wanted, &|_, _| true);
        let r = Asked { asks: asks.to_vec(), gave, ..asked }.take(&mut two.giver);
        assert!(!matches!(r, Err(NotTaken::Wrong(_))), "frame {f}, all of it: {r:?}");
    }
    assert!(given > 0, "it gives again once it has stated a new frame: {said:?}");
}

/// Whoever isn't sure of a cell, lacks it, or never stated the frame says so.
#[test]
fn nobody_gives_what_they_aren_t_sure_of() {
    let (mut two, _, wants) = lacking();
    let me = two.keys.key(WALKER);
    let good = Asked::ask(&mut two.walker, &mut two.giver, &wants, me).expect("something is lacking");
    let ask = |m: &mut Machine, at: Frame, sure: &dyn Fn(&CellKey, Frame) -> bool| {
        let w = Wanted {
            asker: me,
            at,
            cells: &good.asks,
            zone: &good.zone,
            guessed: &[],
            only_hashes: false,
            alone: false,
        };
        m.walks().give(&w, sure)
    };
    let all = ask(&mut two.giver, good.at, &|_, _| true);
    assert!(all.says.iter().all(|s| matches!(s, Says::Here(_))), "{:?}", all.says);
    let none = ask(&mut two.giver, good.at, &|_, _| false);
    assert!(none.says.iter().all(|s| *s == Says::NotWhole) && none.bytes.is_empty(), "{:?}", none.says);
    assert!(ask(&mut two.giver, Frame(good.at.0 - 1), &|_, _| true).says.iter().all(|s| *s == Says::NotKept));
    assert!(ask(&mut two.giver, Frame(10_000), &|_, _| true).says.iter().all(|s| *s == Says::NotYet));
    let own = ask(&mut two.walker, good.at, &|_, _| true);
    assert!(own.says.iter().all(|s| *s == Says::NotWhole), "{:?}", own.says);
}

/// Whoever stores a place that they aren't in gets its cells as of the newest state there is, whichever that is, and exactly what the state
/// says of them; what the giver isn't sure of, they don't. Red with the frame that they name asked for: they can't know one.
#[test]
fn whoever_stores_a_place_gets_the_newest_there_is() {
    let (mut two, _, wants) = lacking();
    let me = two.keys.key(WALKER);
    let at = two.giver.walks().asks_as_of().expect("stated");
    let cells = [6, 5].map(|x| CellAsk { cell: CellKey { level: ORDINARY, c: [x, 0, 0] }, within: false, have: None });
    let gave = two.giver.walks().give_to_store(me, &cells, &wants.zone, &|_, _| true);
    let (_, part) = two.giver.r.part_at(at).expect("a part");
    let says: Vec<Says> = cells.iter().map(|a| Says::Here(part.asked(a, &wants.zone))).collect();
    assert_eq!((gave.at, &gave.says, gave.rest), (at, &says, pe_seams::Hash::ZERO), "and nothing beside them");
    assert!(!gave.bytes.is_empty());
    // Each cell that holds anything is named once, with the hash of what lies in it, as whoever stores it will work it out.
    let all = part.changed(None);
    assert!(cells.iter().all(|a| all.iter().any(|c| c.cell == a.cell && c.sure)), "{all:?}");
    // Whoever stores them has the same hashes for them, once it is checked that they are what they were said to be.
    let named: Vec<_> = cells.iter().copied().zip(gave.says.iter().copied()).collect();
    let came = Came { at: gave.at, cells: &named, zone: &wants.zone, rest: gave.rest, bytes: &gave.bytes };
    let far = two.walker.walks().for_the_disk(&came).expect("a part")().expect("as it was said");
    let far = far.downcast::<pe_world::savelog::FromFar>().expect("for the file");
    let hashes = far.world.hash_of_each(&cells.iter().map(|a| a.cell).collect());
    let of = |c: &CellAsk| all.iter().find(|x| x.cell == c.cell).map(|x| x.hash);
    assert!(cells.iter().all(|c| of(c) == hashes.get(&c.cell).copied()), "{hashes:?}");
    let lie = [(named[0].0, Says::Here(pe_seams::Hash([7; 32]))), named[1]];
    assert!(two.walker.walks().for_the_disk(&Came { cells: &lie, ..came }).expect("a part")().is_err());
    let none = two.giver.walks().give_to_store(me, &cells, &wants.zone, &|c, _| c.c[0] != 6);
    assert_eq!((none.says[0], none.says[1]), (Says::NotWhole, says[1]));
}

/// Somebody comes who has nothing, and nobody is asked for the whole world: they start with what every part has, of which two others
/// say the same, and then get the place around them. After that they have it exactly as those who were there all along. Whatever
/// isn't what its giver said starts nothing. Red with a push from before the start left out of the giver's state, and with any of
/// the checks left out.
#[test]
fn somebody_starts_with_what_every_part_has() {
    let mut two = Two::new();
    two.goes(30, 6);
    (1..=60).for_each(|f| two.to(f));
    let e = push(&mut two.b[WALKER], 61, brick(6, HIGH - 1), [40.0, 0.0, 0.0]);
    two.add(e);
    (61..=100).for_each(|f| two.to(f));
    let (me, near) = (two.keys.key(WALKER), zone(6, 2));
    let ask = [CellAsk { cell: EVERYTHING, within: false, have: None }];
    let give = |m: &mut Machine, at: Frame, only_hashes: bool| {
        m.walks().give(
            &Wanted { asker: me, at, cells: &ask, zone: &near, guessed: &[], only_hashes, alone: false },
            &|_, _| true,
        )
    };
    let gave = give(&mut two.giver, Frame(0), false);
    let word = give(&mut two.walker, gave.at, true);
    assert_eq!((gave.at.0 % EVERY, &gave.says, gave.set, gave.rest), (0, &word.says, word.set, word.rest));
    assert!(matches!(gave.says[..], [Says::Here(_)]) && gave.bytes.starts_with(&word.bytes) && word.bytes.len() == 160);
    println!("{} bytes as of frame {}", gave.bytes.len(), gave.at.0);
    assert_eq!(give(&mut two.giver, Frame(1), false).says, [Says::NotKept]);
    assert_eq!(give(&mut two.giver, Frame(1_000), false).says, [Says::NotYet]);

    let mut empty = World::new(0, BlobStore::default());
    empty.go_by_cell(two.giver.world().goes_by_cell());
    let line = two.giver.world().line();
    let mut new = Machine::new(empty, me);
    let start = |new: &mut Machine, g: &Gave, set: pe_seams::Hash| {
        let cells = [(ask[0], g.says[0])];
        let came = Came { at: g.at, cells: &cells, zone: &near, rest: g.rest, bytes: &g.bytes };
        new.r.start_in_part(&came, (line, set), &mut new.source)
    };
    let mut wrong = |what: &str, change: &dyn Fn(&mut Gave), set: pe_seams::Hash| {
        let mut g = gave.clone();
        change(&mut g);
        let r = start(&mut new, &g, set);
        assert!(matches!(r, Err(NotTaken::Wrong(_))), "{what}: {r:?}");
        println!("{what}: {r:?}");
    };
    let other = pe_seams::Hash([7; 32]);
    wrong("other actions", &|_| {}, other);
    wrong("another hash", &|g| g.says[0] = Says::Here(other), gave.set);
    wrong("other scripts", &|g| g.rest = other, gave.set);
    wrong("another table than its hash says", &|g| g.bytes[70] ^= 1, gave.set);
    wrong("another frame", &|g| g.at = Frame(g.at.0 + EVERY), gave.set);
    wrong("cut short", &|g| g.bytes.truncate(400), gave.set);
    wrong("something behind it", &|g| g.bytes.push(0), gave.set);

    let started = start(&mut new, &gave, gave.set).expect("as it is");
    assert_eq!((started.at, new.r.frame()), (gave.at, gave.at));
    new.source.entries = two.giver.source.entries.clone();
    for f in gave.at.0 + 1..=140 {
        if f > 100 {
            two.to(f);
        }
        new.to(f);
    }
    assert!(!new.world().here().is_all() && new.world().in_parts());
    let has = |m: &Machine, x| m.world().store().exists(x);
    assert!((0..SITES).all(|s| !has(&new, brick(s, 0))), "no place is here");
    assert!(has(&new, oid(8)), "the settings are");
    assert_eq!(new.world().common_hash(), two.giver.world().common_hash());

    let wants = Wants::at(6);
    let asked = Asked::ask(&mut new, &mut two.giver, &wants, me).expect("everything there is lacking");
    assert!(asked.take(&mut new).expect("as it is") > 0);
    for f in 141..=200 {
        two.to(f);
        new.to(f);
    }
    assert_eq!(new.walks().lacks(&wants, 512), []);
    for s in 5..=7 {
        for n in 0..=HIGH {
            let (a, b) = (seen(&new, brick(s, n)), seen(&two.giver, brick(s, n)));
            assert!(b.0.is_some() && a == b, "brick {n} of site {s}: {a:?}, not {b:?}");
        }
    }
    assert_eq!(seen(&new, oid(1)), seen(&two.giver, oid(1)), "the ground");
}

/// Somebody can't keep up. The others' part begins beside their own world, which goes on as if nothing were; the place they go to comes
/// into it, and it takes the first one's place with all it has. What only they had goes in as it was at their last frame, though much
/// has happened there since in their old world, and goes on from there. Red with the entries' changes kept from the second world, with
/// the old world's newest state taken for the last one, and with the place put in where the others have one.
#[test]
fn whoever_can_t_keep_up_goes_on_beside_their_own_world() {
    const LAST: u64 = 120;
    let mut two = Two::new();
    let (me, line) = (two.keys.key(WALKER), two.giver.world().line());
    let do_push = |two: &mut Two, f: u64, site: u128, by: f32| {
        // The walker is at site 1, and the giver at the last one.
        let who = if site == 1 { WALKER } else { GIVER };
        let e = push(&mut two.b[who], f, brick(site, HIGH - 1), [by, 0.0, 0.0]);
        two.add(e);
    };
    do_push(&mut two, LAST - 6, 1, 40.0);
    two.walker.r.keep_stated_from(Some(Frame(LAST)));
    (1..=LAST).for_each(|f| two.to(f));
    let at_last = seen(&two.walker, brick(1, HIGH - 1));
    assert!(at_last.1.expect("a body").0[0].abs() > 0.01, "it is on its way: {at_last:?}");
    for f in LAST + 1..=300 {
        if f == 200 {
            do_push(&mut two, f, 1, -60.0);
        }
        two.to(f);
    }

    let ask = [CellAsk { cell: EVERYTHING, within: false, have: None }];
    let near = zone(10, 2);
    let wanted =
        Wanted { asker: me, at: Frame(0), cells: &ask, zone: &near, guessed: &[], only_hashes: false, alone: false };
    let gave = two.giver.walks().give(&wanted, &|_, _| true);
    let cells = [(ask[0], gave.says[0])];
    let came = Came { at: gave.at, cells: &cells, zone: &near, rest: gave.rest, bytes: &gave.bytes };
    let w = &mut two.walker;
    let started = w.r.start_beside(&came, (line, gave.set), &mut w.source).expect("as it is");
    assert!(
        started.at < Frame(300) && w.r.frame() == Frame(300) && w.r.beside().is_some_and(|b| !b.lacks_from_before())
    );
    w.r.beside().and_then(|b| b.tells()).expect("a part").tell_as(me, EVERY);
    // Another action comes late, to the place that comes in.
    let mut asked = None;
    for f in 301..=340 {
        if f == 312 {
            do_push(&mut two, 306, 10, 40.0);
        }
        two.to(f);
        two.same("beside", 1);
        let b = two.walker.r.beside().expect("still there");
        assert_eq!(b.frame(), Frame(f), "it keeps up");
        if asked.is_none() {
            let walks = b.walks().expect("a part");
            asked = Asked::ask_for(walks, &mut two.giver, &Wants::at(10), me);
            let b = two.walker.r.beside().expect("still there");
            if let Some(a) = &asked {
                assert!(a.take_in(b.walks().expect("a part")).expect("as it is") > 0);
            }
        }
    }
    assert!(asked.is_some(), "a stated frame came by");
    assert!(two.walker.r.go_over_beside() && two.walker.r.beside().is_none());
    assert!(!two.walker.world().here().is_all());
    let has = |two: &Two, s: u128| two.walker.world().store().exists(brick(s, 0));
    assert!(has(&two, 10) && !has(&two, 1) && !has(&two, 5));

    let on = 350;
    two.walker.r.places().expect("with places").keep_state(Frame(on));
    (341..=on + 5).for_each(|f| two.to(f));
    for s in 9..=11 {
        for n in 0..=HIGH {
            let (a, b) = (seen(&two.walker, brick(s, n)), seen(&two.giver, brick(s, n)));
            assert!(b.0.is_some() && a == b, "brick {n} of site {s}: {a:?}, not {b:?}");
        }
    }
    let own = zone(1, 1);
    let there = two.giver.world().places().cell(brick(1, 0));
    let of = |c: &CellKey, within: bool, _: Frame| match (own.holds(c), within && own.meets(c)) {
        (_, true) => Left::Parts,
        (true, _) => Left::Runs,
        _ => Left::Theirs,
    };
    let places = two.walker.r.places().expect("with places");
    let left = places.left_behind(Frame(LAST), Frame(on), &of).expect("kept");
    assert!(left.stands.is_none());
    // Of each of their cells there is a copy for others, whose hash anybody can work out.
    let kept = left.kept.as_ref().expect("the same, as it was");
    let c = there.expect("a cell");
    let copy = places.copy_in(kept, &c).expect("the tower's");
    assert_eq!((copy.at, places.copy_hash(&c, &copy.bytes)), (Frame(LAST), Some(copy.hash)));
    let next = CellKey { c: [c.c[0] + 1, c.c[1], c.c[2]], ..c };
    assert_eq!(places.copy_hash(&next, &copy.bytes), None, "of another cell");
    assert!(places.copy_in(kept, &CellKey { c: [c.c[0] + 1_000, c.c[1], c.c[2]], ..c }).is_none(), "not theirs");
    // The whole of it is what somebody else would have to give: a brick that stands elsewhere is another state.
    assert!(places.copy_hash(&c, &copy.bytes[..copy.bytes.len() - 1]).is_none(), "cut off");
    let woken = places.wake_at_once(&left.runs.expect("their own"), Frame(on)).expect("a state of that frame");
    assert!(places.put_in(woken().expect("steps nothing")).expect("goes in") > 0);
    assert!(places.left_behind(Frame(LAST), Frame(on), &of).is_none(), "once");
    // One step on from where it was.
    two.to(on + 6);
    let mut alone = Two::new();
    let e = push(&mut alone.b[WALKER], LAST - 6, brick(1, HIGH - 1), [40.0, 0.0, 0.0]);
    alone.add(e);
    (1..=LAST + 6).for_each(|f| alone.to(f));
    for n in 0..=HIGH {
        let (a, b) = (seen(&two.walker, brick(1, n)), seen(&alone.giver, brick(1, n)));
        assert_eq!(a, b, "brick {n} is where it is six steps after their last frame");
    }
}

/// A player who has everything flies far away from all there is and builds a box there. Then they go on with the others' part, and
/// the box is among what they had to themselves; and in another try they fly back, and it is let go like any other place. Red
/// with only the entries of the map gone through: nothing out there has one.
#[test]
fn what_was_built_far_away_comes_along_and_can_go() {
    // They jump at 2, at 70 and after this: only one jump in a second counts.
    const LAST: u64 = 180;
    const FAR: f64 = 100_000.0;
    let there = |cells| Zone { centres: Centres::of(pos(FAR, 1.0, 16.0), ORDINARY - 5).expect("a place"), cells };
    let built = || {
        let mut two = Two::new();
        two.walker.r.keep_stated_from(Some(Frame(LAST)));
        (1..=30).for_each(|f| two.to(f));
        two.walker.walks().become_part();
        let flies = Input::Present { centres: there(0).centres, jumps: true };
        let e = two.b[WALKER].next(Class::Input, Frame(70), Bytes::from(flies.encode()));
        two.add(e);
        let row = |component, bytes: &[u8]| Row { component, instance: 0, bytes: bytes.to_vec() };
        let body = RigidBody { kind: body_kind::STATIC, ..RigidBody::DYNAMIC_DEFAULT };
        let shape = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
        let rows = vec![
            row(<Transform as pe_sim::Component>::ID, bytemuck::bytes_of(&Transform::at(pos(FAR, 1.0, 16.0)))),
            row(<RigidBody as pe_sim::Component>::ID, bytemuck::bytes_of(&body)),
            row(<Collider as pe_sim::Component>::ID, bytemuck::bytes_of(&shape)),
        ];
        let ops = vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }];
        let (actor, label, preconditions) = (Actor::Person, None, vec![]);
        let tx = Transaction { actor, label, preconditions, ops, blobs: vec![], inline: vec![] };
        let e = two.b[WALKER].next(Class::Edit, Frame(90), Bytes::from(tx.encode()));
        let id = e.id();
        two.add(e);
        (31..=LAST).for_each(|f| two.to(f));
        let made = match two.walker.r.outcome(&id) {
            Some((_, pe_seams::Outcome::Applied { created, .. })) => created[0],
            other => panic!("it isn't there: {other:?}"),
        };
        let cell = two.walker.world().places().cell(made).expect("a cell");
        let level = pe_world::walk::ALL_FROM - 1;
        let top = CellKey { level, c: cell.c.map(|c| c >> (level - cell.level)) };
        assert!(two.walker.world().here().is_beyond(&top), "it has no entry");
        (two, made)
    };
    let has = |two: &Two, x: ObjectId| two.walker.world().store().exists(x);

    let (mut two, made) = built();
    two.goes(LAST + 1, 1);
    for f in LAST + 1..=LAST + 60 {
        two.to(f);
        if f % 10 == 0 {
            two.drops(1);
        }
    }
    assert!(!has(&two, made) && has(&two, brick(1, 0)), "nobody is there any more");
    assert!(two.giver.world().store().exists(made), "whoever has all of it has that, too");

    let (mut two, made) = built();
    let (me, line) = (two.keys.key(WALKER), two.giver.world().line());
    (LAST + 1..=300).for_each(|f| two.to(f));
    let ask = [CellAsk { cell: EVERYTHING, within: false, have: None }];
    let near = zone(10, 2);
    let wanted =
        Wanted { asker: me, at: Frame(0), cells: &ask, zone: &near, guessed: &[], only_hashes: false, alone: false };
    let gave = two.giver.walks().give(&wanted, &|_, _| true);
    let cells = [(ask[0], gave.says[0])];
    let came = Came { at: gave.at, cells: &cells, zone: &near, rest: gave.rest, bytes: &gave.bytes };
    let w = &mut two.walker;
    w.r.start_beside(&came, (line, gave.set), &mut w.source).expect("as it is");
    (301..=340).for_each(|f| two.to(f));
    assert!(two.walker.r.go_over_beside() && !has(&two, made), "the others' part hasn't got it");
    let on = 350;
    two.walker.r.places().expect("with places").keep_state(Frame(on));
    (341..=on + 5).for_each(|f| two.to(f));
    let own = there(1);
    let of = |c: &CellKey, within: bool, _: Frame| match (own.holds(c), within && own.meets(c)) {
        (_, true) => Left::Parts,
        (true, _) => Left::Runs,
        _ => Left::Theirs,
    };
    let places = two.walker.r.places().expect("with places");
    let left = places.left_behind(Frame(LAST), Frame(on), &of).expect("kept");
    let woken = places.wake_at_once(&left.runs.expect("their own"), Frame(on)).expect("a state of that frame");
    assert!(places.put_in(woken().expect("steps nothing")).expect("goes in") > 0);
    two.to(on + 6);
    assert!(has(&two, made), "what they built is there again");
}

/// Somebody was away and pushed a tower that the others never saw move. They look at the others' world, begun beside their own: there it
/// stands, theirs goes on, and an action of their own from before it began changes nothing in it, though it comes late. It never
/// takes their world's place. Red with that action told of to the world beside, with the running world as the one looked at, and
/// with the one looked at put in place of the running one.
#[test]
fn whoever_comes_back_looks_at_the_others_world_beside_their_own() {
    const APART: u64 = 120;
    let mut two = Two::new();
    let (me, line) = (two.keys.key(WALKER), two.giver.world().line());
    let alone = |two: &mut Two, f: u64, site: u128| {
        let e = push(&mut two.b[WALKER], f, brick(site, HIGH - 1), [60.0, 0.0, 0.0]);
        two.walker.source.add(e);
    };
    two.walker.behind = 30;
    for f in 1..=300 {
        // They go there first, which the others don't hear of either: time stands still where nobody is.
        if f == APART - 20 {
            let there = Input::Present { centres: stand(3), jumps: true };
            let e = two.b[WALKER].next(Class::Input, Frame(f), Bytes::from(there.encode()));
            two.walker.source.add(e);
        }
        if f == APART {
            alone(&mut two, f, 3);
        }
        two.to(f);
    }
    let top = brick(3, HIGH - 1);
    assert_ne!(seen(&two.walker, top).0, seen(&two.giver, top).0, "they pushed it alone");

    let ask = [CellAsk { cell: EVERYTHING, within: false, have: None }];
    let near = zone(3, 2);
    let wanted =
        Wanted { asker: me, at: Frame(0), cells: &ask, zone: &near, guessed: &[], only_hashes: false, alone: false };
    let gave = two.giver.walks().give(&wanted, &|_, _| true);
    let cells = [(ask[0], gave.says[0])];
    let came = Came { at: gave.at, cells: &cells, zone: &near, rest: gave.rest, bytes: &gave.bytes };
    let w = &mut two.walker;
    let started = w.r.start_to_look(&came, (line, gave.set), &mut w.source).expect("as it is");
    assert!(started.at < Frame(300) && w.r.looked_at().is_none(), "nothing is seen of it yet");
    w.r.beside().and_then(|b| b.tells()).expect("a part").tell_as(me, EVERY);
    let mut asked = None;
    for f in 301..=340 {
        if f == 306 {
            alone(&mut two, started.at.0 - 5, 4);
        }
        two.to(f);
        let b = two.walker.r.beside().expect("still there");
        assert!(b.frame() == Frame(f) && !b.lacks_from_before(), "at frame {f}");
        if asked.is_none() {
            asked = Asked::ask_for(b.walks().expect("a part"), &mut two.giver, &Wants::at(3), me);
            let b = two.walker.r.beside().expect("still there");
            if let Some(a) = &asked {
                assert!(a.take_in(b.walks().expect("a part")).expect("as it is") > 0);
            }
        }
    }
    assert!(asked.is_some(), "a stated frame came by");

    let at = |r: &dyn Replica, x| r.view().objects.get(x).map(|o| o.pos);
    let own = at(&two.walker.r, top);
    two.walker.r.look_beside(true);
    let there = two.walker.r.looked_at().expect("they are in it");
    assert!(at(there, top).is_some() && at(there, top) == at(&two.giver.r, top), "it stands as with the others");
    assert_eq!(at(there, brick(4, HIGH - 1)), at(&two.giver.r, brick(4, HIGH - 1)), "what came late isn't in it");
    assert!(at(&two.walker.r, top) == own && own != at(&two.giver.r, top), "their own world goes on as it was");

    assert!(!two.walker.r.go_over_beside(), "it lacks what they did");
    assert!(two.walker.r.looked_at().is_some());
    two.walker.r.leave_beside();
    assert!(two.walker.r.looked_at().is_none() && two.walker.r.beside().is_none());
}
