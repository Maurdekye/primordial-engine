//! What a view has of a world that is here whole, in a domain with a range (replica.md 7): what is near its player, by size. Every
//! view here is compared with one built whole as well (`check_kept_view`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_replica::arriving::Portion;
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, DomainId, EntrySource, Frame, HostTime, ObjectId, Offset, Pos, Replica, SignedEntry};
use pe_sim::{Component, Transform};
use pe_world::components::{Access, Collider, Light, Player, RigidBody, SimRange, SimSize, shape_kind};
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::{BlobStore, GENESIS, World, perm};

/// Boxes of half a metre lie in cells of this width, m.
const CELL: f64 = 32.0;
/// How many cells next to one's own are in range.
const AROUND: u32 = 2;
/// Of the cells with a tower in the middle, along x.
const SITES: u128 = 16;
const HIGH: u128 = 5;
const SETTINGS: u128 = 9;

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

/// Box `k` of the tower in cell `site`.
fn brick(site: u128, k: u128) -> ObjectId {
    oid(100 + 10 * site + k)
}

fn pos(x: f64, y: f64, z: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range")
}

/// Somebody `x` m along the row of towers.
fn eye(x: f64) -> Pos {
    pos(x, 1.0, 16.0)
}

fn middle(site: u128) -> f64 {
    (site as f64 + 0.5) * CELL
}

fn ball(radius: f32) -> Collider {
    Collider { kind: shape_kind::SPHERE, size: [radius, 0.0, 0.0], ..Collider::default() }
}

fn add(w: &mut World, keys: &TestKeys, id: ObjectId, at: Pos, shape: Collider) {
    w.create(id, None, keys.key(0), GENESIS).expect("made");
    w.insert(id, Transform::at(at)).expect("placed");
    w.insert(id, RigidBody::STATIC_DEFAULT).expect("a body");
    w.insert(id, shape).expect("a shape");
}

/// Towers that stand still, in a domain with a range.
fn genesis(keys: &TestKeys) -> World {
    let mut w = World::new(1, BlobStore::default());
    w.set_member(keys.key(0), perm::EDITOR | perm::ADMIN);
    w.set_member(keys.key(1), perm::EDITOR | perm::ADMIN);
    w.create(oid(SETTINGS), None, keys.key(0), GENESIS).expect("made");
    w.set_access(oid(SETTINGS), Access::default()).expect("the settings");
    w.set_sim_range(AROUND).expect("a settings object");
    for site in 0..SITES {
        for k in 0..HIGH {
            add(&mut w, keys, brick(site, k), pos(middle(site), 0.25 + 0.5 * k as f64, 16.0), ball(0.25));
        }
    }
    w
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
    fn horizon(&self) -> Option<Frame> {
        None
    }
}

const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_234_567_891) };

struct Machine {
    r: ReplicaImpl<PeWorld>,
    source: Source,
    by: EntryBuilder,
}

impl Machine {
    fn new(world: World, keys: &TestKeys, portion: Option<Portion>, keep_view: bool, at: f64) -> Machine {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.on_loop_cap = u64::MAX;
        config.cut_every = 8;
        config.view_portion = portion;
        config.keep_view = keep_view;
        config.check_kept_view = true;
        let r = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
        let mut m = Machine { r, source: Source::default(), by: EntryBuilder::new(keys, 0) };
        m.r.look_from(eye(at));
        m
    }

    /// One step on, for somebody at `x`.
    fn step(&mut self, x: f64) {
        self.r.look_from(eye(x));
        let f = Frame(self.r.frame().0 + 1);
        self.r.advance(f, &mut self.source);
        assert_eq!((self.r.frame(), self.r.faults(), self.r.view().counters.missed), (f, 0, 0));
    }

    /// `ops`, stamped with the newest frame or `back` frames before it.
    fn edit(&mut self, back: u64, ops: Vec<Op>) {
        let t = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        let f = Frame(self.r.frame().0 - back);
        self.source.entries.entry(f).or_default().push(self.by.next(Class::Edit, f, Bytes::from(t.encode())));
        self.source.changed = Some(self.source.changed.map_or(f, |c| c.min(f)));
    }

    fn ids(&self) -> BTreeSet<ObjectId> {
        self.r.view().objects.iter().map(|o| o.id).collect()
    }

    fn has(&self, x: ObjectId) -> bool {
        self.r.view().object(x).is_some()
    }

    fn of_site(&self, site: u128) -> usize {
        (0..HIGH).filter(|k| self.has(brick(site, *k))).count()
    }

    fn with_place(&self) -> BTreeSet<ObjectId> {
        (*self.r.view().places.as_ref().expect("a range").with_place).clone()
    }
}

fn row<C: Component + bytemuck::Pod>(c: C) -> Row {
    Row { component: C::ID, instance: 0, bytes: bytemuck::bytes_of(&c).to_vec() }
}

fn put(x: ObjectId, at: Pos) -> Op {
    Op::SetRow { id: Target::Existing(x), row: row(Transform::at(at)) }
}

/// Somebody walks 200 m away and back. All that is in range is in every view, nothing from farther than the one row of cells past it
/// is, and in the end everything is there again. Whatever comes or goes is named, and nothing else.
#[test]
fn somebody_walks_200_m_away_and_back_and_sees_everything_again() {
    for keep_view in [true, false] {
        let keys = TestKeys::new(5, 2);
        let from = middle(2);
        let mut m = Machine::new(genesis(&keys), &keys, None, keep_view, from);
        m.step(from);
        let first = m.ids();
        assert_eq!((0..SITES).map(|s| m.of_site(s)).collect::<Vec<_>>()[..6], [5, 5, 5, 5, 5, 0]);
        let mut shown = first.clone();
        let mut lately: Vec<(u64, BTreeSet<ObjectId>)> = Vec::new();
        let there = (1..=100).map(|n| from + 2.0 * f64::from(n));
        for (f, x) in (2..).zip(there.clone().chain(there.rev()).chain((0..20).map(|_| from))) {
            m.step(x);
            for site in 0..SITES {
                let far = (site as i64 - (x / CELL).floor() as i64).abs();
                let n = m.of_site(site);
                assert!(n == 0 || n == HIGH as usize, "a tower comes and goes as one here: {n}");
                // The cell they are in may lag by an eighth of one.
                assert!(far >= i64::from(AROUND) || n > 0, "site {site} for somebody at {x}");
                assert!(far <= i64::from(AROUND) + 2 || n == 0, "site {site} for somebody at {x}");
            }
            let now = m.ids();
            lately.push((f, now.symmetric_difference(&shown).copied().collect()));
            lately.retain(|(at, _)| at + 15 >= f);
            assert_eq!(m.with_place(), lately.iter().flat_map(|(_, ids)| ids).copied().collect(), "frame {f}");
            shown = now;
        }
        // One row more may still be in: it goes later than it came.
        assert!(first.is_subset(&m.ids()));
        assert_eq!(m.of_site(6), 0);
    }
}

/// Small things beside somebody who runs are in every view: that nothing is worked out in their places doesn't matter.
#[test]
fn a_small_ball_stays_in_view_beside_somebody_who_runs() {
    let keys = TestKeys::new(5, 2);
    let mut w = genesis(&keys);
    let small = oid(800);
    add(&mut w, &keys, small, pos(middle(2) + 0.5, 1.0, 16.5), ball(0.01));
    w.insert(small, SimSize { metres: 0.02 }).expect("a size");
    let mut m = Machine::new(w, &keys, None, true, middle(2));
    m.step(middle(2));
    assert!(m.has(small));
    for n in 1..=240 {
        let x = middle(2) + 5.0 / 60.0 * f64::from(n);
        m.edit(0, vec![put(small, pos(x + 0.5, 1.0, 16.5))]);
        m.step(x);
        // The edit counts from the next frame on.
        assert!(m.has(small), "{x}");
    }
    // Left behind, it goes.
    m.step(middle(2) + 60.0);
    assert!(!m.has(small));
    assert_eq!(m.of_site(3), HIGH as usize);
}

/// What swings over the edge of the range comes once and stays; what only gets as far as the row past it doesn't come.
#[test]
fn nothing_at_the_edge_comes_and_goes() {
    let keys = TestKeys::new(5, 2);
    let mut m = Machine::new(genesis(&keys), &keys, None, true, middle(2));
    let (swings, outside) = (brick(5, 0), brick(5, 1));
    // The edge lies between the cells 4 and 5, for somebody in the third.
    let edge = 5.0 * CELL;
    m.step(middle(2));
    assert!(!m.has(swings) && !m.has(outside));
    let mut was = false;
    for n in 0..20 {
        let off = if n % 2 == 0 { -0.1 } else { 0.1 };
        m.edit(0, vec![put(swings, pos(edge + off, 0.25, 16.0)), put(outside, pos(edge + 0.3 + off, 0.75, 16.0))]);
        m.step(middle(2));
        m.step(middle(2));
        assert!(!was || m.has(swings), "swing {n}");
        was = m.has(swings);
        assert!(!m.has(outside), "swing {n}");
    }
    assert!(was);
    // Two cells past the edge it goes.
    m.edit(0, vec![put(swings, pos(middle(6), 0.25, 16.0))]);
    m.step(middle(2));
    m.step(middle(2));
    assert!(!m.has(swings));
}

/// What somebody holds is in the view however small it is, with what hangs below it, until they let go of it and leave.
#[test]
fn what_one_holds_is_always_in_the_view() {
    let keys = TestKeys::new(5, 2);
    let mut w = genesis(&keys);
    let (pin, head) = (oid(801), oid(802));
    add(&mut w, &keys, pin, pos(middle(2) + 1.0, 1.0, 16.0), ball(0.002));
    w.insert(pin, SimSize { metres: 0.004 }).expect("a size");
    w.create(head, Some(pin), keys.key(0), GENESIS).expect("made");
    w.insert(head, Transform::at(pos(0.004, 0.0, 0.0))).expect("placed");
    // One that moves freely is a thing of its own.
    w.insert(head, RigidBody::default()).expect("a body");
    w.insert(head, ball(0.001)).expect("a shape");
    w.insert(head, SimSize { metres: 0.004 }).expect("a size");
    let mut m = Machine::new(w, &keys, None, true, middle(2));
    m.step(middle(2));
    assert!(!m.has(pin) && !m.has(head), "too small to be seen at arm's length");
    m.r.look_with(vec![pin]);
    m.step(middle(2));
    assert!(m.has(pin) && m.has(head));
    m.r.look_with(vec![]);
    m.step(middle(2));
    assert!(!m.has(pin) && !m.has(head));
}

/// What somebody makes or deletes isn't told of as having come or left with a place, also as others do.
#[test]
fn what_is_made_or_deleted_did_not_come_with_its_place() {
    let keys = TestKeys::new(5, 2);
    let mut m = Machine::new(genesis(&keys), &keys, None, true, middle(2));
    m.step(middle(2));
    let before = m.ids();
    let rows = vec![row(Transform::at(pos(middle(3), 4.0, 16.0))), row(RigidBody::STATIC_DEFAULT), row(ball(0.25))];
    m.edit(
        0,
        vec![
            Op::Create { new: 0, parent: Target::Root, index: None, rows },
            Op::Delete { id: Target::Existing(brick(3, 4)) },
        ],
    );
    // Two cells on: two towers come, and one goes.
    m.step(middle(4));
    let turned: BTreeSet<ObjectId> = [0, 5, 6].into_iter().flat_map(|s| (0..HIGH).map(move |k| brick(s, k))).collect();
    let new = m.ids().difference(&before).filter(|x| !turned.contains(x)).count();
    assert_eq!((new, m.has(brick(3, 4))), (1, false), "the edit is in");
    assert_eq!(m.with_place(), turned);
    (0..16).for_each(|_| m.step(middle(4)));
    assert!(m.with_place().is_empty(), "it is told of for a moment only");
}

/// Whoever jumps far sees the new place in portions, and the old one go so. What moves meanwhile is there at once, and a late entry
/// changes nothing of it.
#[test]
fn a_place_comes_into_the_view_and_leaves_it_in_portions() {
    for keep_view in [true, false] {
        let keys = TestKeys::new(5, 2);
        let mut m = Machine::new(genesis(&keys), &keys, Some(Portion { comes: 2, goes: 1 }), keep_view, middle(1));
        m.step(middle(1));
        assert_eq!((0..5).map(|s| m.of_site(s)).collect::<Vec<_>>(), [5, 5, 5, 5, 0]);
        // From the second cell to the third: the fifth comes. The first is in range still.
        let mut counts = Vec::new();
        for f in 0..4 {
            if f == 1 {
                m.edit(1, vec![put(brick(2, 4), pos(middle(2) + 1.0, 2.25, 16.0))]);
            }
            m.step(middle(2));
            counts.push(m.of_site(4));
        }
        assert_eq!(counts, [2, 4, 5, 5]);
        // Far away, nothing of the old places is in range. What of them moves goes at once, the rest one by one.
        let far = middle(12);
        m.step(far);
        let first = (10..15).map(|s| m.of_site(s)).sum::<usize>();
        assert!(first >= 5, "what is near waits for nothing: {first}");
        assert_eq!((0..5).map(|s| m.of_site(s)).sum::<usize>(), 25, "what comes goes first");
        let mut moves = vec![put(brick(2, 0), pos(middle(2), 0.3, 16.0))];
        if !keep_view {
            // A view that is made anew each time only knows of what is awake that it moves, and a fixed thing never is. The game keeps its view.
            moves.push(Op::SetRow { id: Target::Existing(brick(2, 0)), row: row(RigidBody::DYNAMIC_DEFAULT) });
        }
        m.edit(0, moves);
        m.step(far);
        m.step(far);
        assert!(!m.has(brick(2, 0)), "it moved, keep_view {keep_view}");
        (0..60).for_each(|_| m.step(far));
        assert_eq!(
            (0..SITES).map(|s| m.of_site(s)).collect::<Vec<_>>()[..],
            [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5, 5, 5, 5, 5, 0]
        );
        assert!(m.r.most_waited() >= 25);
        // Back again before all is gone: what was still seen never leaves.
        m.step(middle(5));
        m.step(middle(5));
        let left: BTreeSet<ObjectId> =
            m.ids().into_iter().filter(|x| (10..15).any(|s| *x >= brick(s, 0) && *x < brick(s, 9))).collect();
        assert!(!left.is_empty());
        for _ in 0..30 {
            m.step(far);
            assert!(left.is_subset(&m.ids()));
        }
    }
}

/// What is deleted while it waits to go is gone from the next view, and isn't told of as having left with its place.
#[test]
fn what_is_deleted_while_it_waits_to_go_is_gone_at_once() {
    let keys = TestKeys::new(5, 2);
    let mut m = Machine::new(genesis(&keys), &keys, Some(Portion { comes: 1, goes: 1 }), true, middle(1));
    m.step(middle(1));
    let (far, deleted) = (middle(12), brick(1, 2));
    m.step(far);
    assert!(m.has(deleted), "it waits");
    m.edit(0, vec![Op::Delete { id: Target::Existing(deleted) }]);
    m.step(far);
    assert!(!m.has(deleted) && m.has(brick(1, 3)));
    assert!(!m.with_place().contains(&deleted));
}

/// A lamp that waits to go keeps its cell until then, so it doesn't light up again before.
#[test]
fn a_lamp_that_waits_to_go_keeps_its_cell() {
    let keys = TestKeys::new(5, 2);
    let mut w = genesis(&keys);
    w.insert(brick(0, 4), Light { intensity: 1.0, range: 2.0, ..Light::default() }).expect("a lamp");
    let mut m = Machine::new(w, &keys, Some(Portion { comes: 1, goes: 1 }), true, middle(0));
    m.step(middle(0));
    let cell_of = |m: &Machine| m.r.view().places.as_ref().expect("a range").cells.get(&brick(0, 4)).copied();
    let cell = cell_of(&m).expect("a lamp");
    let far = middle(9);
    let mut waited = 0;
    for _ in 0..80 {
        m.step(far);
        assert_eq!(cell_of(&m), m.has(brick(0, 4)).then_some(cell));
        waited += u32::from(m.has(brick(0, 4)));
    }
    assert!(waited > 1 && !m.has(brick(0, 4)), "{waited}");
}

/// Without a range, or for nobody, a view has everything and says so. As a range is set, the far things go at once.
#[test]
fn without_a_range_everything_is_in_the_view() {
    let keys = TestKeys::new(5, 2);
    let mut w = genesis(&keys);
    w.set_sim_range(0).expect("a settings object");
    let mut m = Machine::new(w, &keys, None, true, middle(2));
    m.step(middle(2));
    assert!((0..SITES).all(|s| m.of_site(s) == HIGH as usize) && m.r.view().places.is_none());
    m.edit(
        0,
        vec![Op::SetRow { id: Target::Existing(oid(SETTINGS)), row: row(SimRange { cells: AROUND, largest: 0 }) }],
    );
    m.step(middle(2));
    m.step(middle(2));
    assert_eq!((0..SITES).filter(|s| m.of_site(*s) > 0).collect::<Vec<_>>(), [0, 1, 2, 3, 4]);
    assert!(m.with_place().is_empty(), "nothing fades for it");
}

/// The views share the list of their lamps' cells as long as no lamp comes, goes or gets to another cell.
#[test]
fn the_view_has_the_cells_of_its_lamps() {
    let keys = TestKeys::new(5, 2);
    let mut w = genesis(&keys);
    for site in [0, 1, 9] {
        w.insert(brick(site, 4), Light::default()).expect("a lamp");
    }
    let mut m = Machine::new(w, &keys, None, true, middle(1));
    m.step(middle(1));
    let cells = |m: &Machine| m.r.view().places.as_ref().expect("a range").cells.clone();
    let first = cells(&m);
    assert_eq!(first.keys().copied().collect::<Vec<_>>(), [brick(0, 4), brick(1, 4)], "not the far one");
    // One moves within its cell, and another thing gets to the next one.
    m.edit(0, vec![put(brick(0, 4), pos(middle(0) + 1.0, 2.25, 16.0)), put(brick(1, 0), pos(middle(2), 5.0, 16.0))]);
    (0..20).for_each(|_| m.step(middle(1)));
    assert!(Arc::ptr_eq(&first, &cells(&m)), "nothing of it changed");
    m.edit(0, vec![put(brick(0, 4), pos(middle(1), 5.0, 16.0))]);
    m.step(middle(1));
    m.step(middle(1));
    let now = cells(&m);
    assert_eq!(now.len(), 2);
    assert_ne!(now[&brick(0, 4)], first[&brick(0, 4)]);
}

/// The head of a player who is out of range isn't in the view, and is once they are near.
#[test]
fn a_far_player_s_head_is_left_out() {
    let keys = TestKeys::new(5, 2);
    let mut w = genesis(&keys);
    pe_world::test_util::register_player(&mut w);
    let body = oid(803);
    w.create(body, None, keys.key(1), GENESIS).expect("made");
    w.insert(body, Transform::at(pos(middle(15), 0.0, 16.0))).expect("placed");
    let head_pos = [0.0, 1.6, 0.0];
    let head_rot = [0.0, 0.0, 0.0, 1.0];
    w.insert(body, Player { owner: keys.key(1), head_pos, head_rot, ..Player::default() }).expect("a player");
    let mut m = Machine::new(w, &keys, None, true, middle(0));
    let heads = |m: &Machine| m.r.view().heads.iter().map(|h| h.member).collect::<Vec<_>>();
    m.step(middle(0));
    assert_eq!(heads(&m), []);
    m.step(middle(14));
    assert_eq!(heads(&m), [keys.key(1)]);
    m.step(middle(0));
    assert_eq!(heads(&m), []);
}

/// What a view builds while much moves near its player doesn't grow with what there is far away. Red with every object built once
/// more of them move than half of what is near.
#[test]
fn much_that_moves_costs_no_more_in_a_large_domain() {
    let built = |far: u128| {
        let keys = TestKeys::new(5, 2);
        let mut w = genesis(&keys);
        for n in 0..far {
            let at = pos(middle(9) + 0.6 * (n % 100) as f64, 0.25 + 0.6 * (n / 100) as f64, 16.0);
            add(&mut w, &keys, oid(1_000_000 + n), at, ball(0.25));
        }
        for n in 0..80 {
            let x = oid(2_000 + n);
            add(
                &mut w,
                &keys,
                x,
                pos(middle(2) + 0.6 * (n % 10) as f64, 50.0 + 0.6 * (n / 10) as f64, 14.0),
                ball(0.25),
            );
            // They fall all the while.
            w.insert(x, RigidBody::default()).expect("a body");
        }
        let mut m = Machine::new(w, &keys, None, true, middle(2));
        let first = m.r.whole_views();
        let built: Vec<usize> = (0..30)
            .map(|_| {
                m.step(middle(2));
                m.r.built()
            })
            .collect();
        assert!(m.has(oid(2_000)));
        assert!(m.r.whole_views() >= first + 29, "too many of them move to go by what changed");
        built
    };
    let few = built(100);
    assert!(few.iter().all(|n| (80..200).contains(n)), "{few:?}");
    assert_eq!(few, built(3_000));
}

/// What a step costs whoever stands still, walks and jumps, among many things. Prints: by hand, in release.
#[test]
#[ignore = "a measurement"]
fn what_it_costs_among_many_things() {
    let keys = TestKeys::new(5, 2);
    for many in [100u128, 1_000, 10_000] {
        let mut w = genesis(&keys);
        for n in 0..many {
            let at = pos(1.6 * (n % 320) as f64, 3.0 + (n / 3_200) as f64, 1.6 * (n / 320 % 10) as f64);
            add(&mut w, &keys, oid(1_000_000 + n), at, ball(0.2));
        }
        let mut m = Machine::new(w, &keys, Some(pe_replica::arriving::PORTION), true, middle(2));
        m.r.look_from(eye(middle(2)));
        (0..40).for_each(|_| m.step(middle(2)));
        let mut time = |of: &dyn Fn(u32) -> f64| {
            let mut all: Vec<f64> = (0..120)
                .map(|n| {
                    let t = std::time::Instant::now();
                    m.step(of(n));
                    t.elapsed().as_secs_f64() * 1e3
                })
                .collect();
            all.sort_by(f64::total_cmp);
            format!("{:.3} / {:.3} ms", all[60], all[119])
        };
        let still = time(&|_| middle(2));
        let walks = time(&|n| middle(2) + 1.4 / 60.0 * f64::from(n));
        let runs = time(&|n| middle(2) + 100.0 / 60.0 * f64::from(n));
        println!("{many} things, middle and longest step: still {still}, walking {walks}, at 100 m/s {runs}");
    }
}
