//! A saved home opens with its piles as they were ([`ReplicaImpl::opened`], [`Replica::state_to_save`]): through its file, as
//! the game saves and opens it, each time in a session of its own.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use pe_physics::{Keyframe, PileRows};
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{DomainId, EntrySource, Frame, Hash, HostTime, LineId, ObjectId, Pos, Replica, SignedEntry};
use pe_sim::{Component, Transform};
use pe_world::components::{Collider, RigidBody, shape_kind};
use pe_world::content::{Builder, Content};
use pe_world::edit::Row;
use pe_world::piles::{Rows, Since};
use pe_world::preset::home::{content_ids, content_piles, scenery_ids};
use pe_world::preset::{Preset, Session, m1_session_with};
use pe_world::savelog::{self, At, State, Tracker};
use pe_world::{BlobStore, World, WorldSnapshot, perm};

const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_000_000_000) };
const SEED: u64 = 5;

/// Nobody does anything.
struct Quiet;

impl EntrySource for Quiet {
    fn entries_at(&self, _: Frame) -> Option<&[SignedEntry]> {
        Some(&[])
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        None
    }
}

/// A home that runs, and its file.
struct Home {
    r: ReplicaImpl<PeWorld>,
    tracker: Tracker,
    /// The physics whose piles the file has.
    physics: Option<Arc<Keyframe>>,
    file: Vec<u8>,
    at: At,
}

/// What a save wrote.
struct Wrote {
    objects: usize,
    piles: usize,
    bytes: usize,
}

/// The file of a home that was never open, with `content` in it.
fn new_file(content: &Content) -> (Vec<u8>, At) {
    let made = State::default().change_to(content);
    let mut at = At::first([7; 8]);
    let mut file = savelog::header();
    file.extend(savelog::encode(&mut at, &made.change, made.next, 0, true));
    (file, at)
}

impl Home {
    /// The `session`-th opening: every one has a line of its own.
    fn open(file: (Vec<u8>, At), session: u8) -> Home {
        Home::open_for(file, session, 1)
    }

    /// The same for `players`.
    fn open_for(file: (Vec<u8>, At), session: u8, players: usize) -> Home {
        Home::open_as(file, session, players, false)
    }

    /// The same, and with `game` as pe-app runs a session (`world::threaded`): it takes only the roots that are signed, on
    /// a thread of their own.
    fn open_as((file, at): (Vec<u8>, At), session: u8, players: usize, game: bool) -> Home {
        let read = savelog::read(&file).expect("the file");
        assert!(!read.damaged);
        let (content, numbers) = read.state.content();
        let line = LineId(Hash([session; 32]));
        let keys = TestKeys::new(3, 2);
        let s = Session {
            seed: SEED,
            origin: Pos::ORIGIN,
            preset: Preset::Home,
            line,
            rate: pe_seams::SimRate::DEFAULT,
            gravity: pe_world::GRAVITY,
            agree: b"pe-agree's settings".to_vec(),
            members: (0..players).map(|k| (keys.key(k), perm::ADMIN | perm::EDIT)).collect(),
        };
        let w = m1_session_with(&s, BlobStore::default(), Some(&content)).expect("the home");
        let config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        let mut config = ReplicaConfig { on_loop_cap: u64::MAX, cut_every: 8, local: Some(keys.key(0)), ..config };
        if game {
            (config.skip_unsigned_roots, config.skip_replay_roots, config.on_loop_cap) = (true, true, 60);
        }
        let row = |p: Rows| PileRows { members: p.members, statics: p.on, bytes: p.bytes };
        let piles: Vec<PileRows> = content_piles(line, SEED, &content).into_iter().map(row).collect();
        let r = ReplicaImpl::opened(PeWorld::new(w, DomainId(0)), config, &piles).expect("a replica");
        let r = if game { r.with_threaded_reruns(None).with_swaps(15).with_sig_thread(None) } else { r };
        assert_eq!(r.refused_piles(), (0, None), "of {} piles, opening {session}", piles.len());
        let ids = content_ids(line, SEED, &content);
        let tracker = Tracker::open(&read.state, &ids, &numbers, scenery_ids().to_vec());
        Home { r, tracker, physics: None, file, at }
    }

    fn run(&mut self, frames: u64) {
        for f in self.r.frame().0 + 1..=self.r.frame().0 + frames {
            self.r.advance(Frame(f), &mut Quiet);
        }
    }

    /// As pe-app's saver does it.
    fn save(&mut self) -> Wrote {
        let state = self.r.state_to_save().expect("a state");
        let snap = state.world.downcast::<WorldSnapshot>().expect("pe-world's");
        let physics = state.physics.and_then(|p| p.downcast::<Keyframe>().ok()).expect("by group");
        let mut next = self.tracker.next(&snap, false).expect("a save");
        let Keyframe::Grouped(now) = &*physics else { panic!("by group") };
        let before = self.physics.as_deref().map(|k| match k {
            Keyframe::Grouped(g) => g,
            Keyframe::Whole { .. } => panic!("by group"),
        });
        let since = now.piles_since(before, self.tracker.keeps(&next));
        let rows = since.rows.into_iter().map(|r| Rows { members: r.members, on: r.statics, bytes: r.bytes });
        let since = Since { all: before.is_none(), gone: since.gone.into_iter().collect(), rows: rows.collect() };
        self.tracker.add_piles(&mut next, since);
        let piece = savelog::encode(&mut self.at, &next.change, next.next, 0, false);
        let wrote = Wrote { objects: next.change.put.len(), piles: next.change.piles.len(), bytes: piece.len() };
        self.file.extend(piece);
        self.tracker.saved(next);
        self.physics = Some(physics);
        wrote
    }

    fn file(&self) -> (Vec<u8>, At) {
        (self.file.clone(), self.at)
    }

    fn world(&self) -> &World {
        self.r.world().world()
    }

    /// Where each box is, by its density, which says which one it is.
    fn places(&self) -> BTreeMap<u32, [f64; 3]> {
        let w = self.world();
        let ours = w.store().iter::<Collider>().filter(|(_, s)| s.density >= OURS && s.kind == shape_kind::BOX);
        let place = |x| (w.store().world_transform(x).expect("placed").pos - Pos::ORIGIN).0;
        ours.map(|(x, s)| (s.density.to_bits(), place(x))).collect()
    }

    /// How many of them are awake.
    fn awake(&self) -> usize {
        let ours: Vec<ObjectId> =
            self.world().store().iter::<Collider>().filter(|(_, s)| s.density >= OURS).map(|(x, _)| x).collect();
        ours.into_iter().filter(|x| self.r.physics().is_awake(*x).unwrap_or(false)).count()
    }
}

/// The farthest any box is from where it was, in metres.
fn far(a: &BTreeMap<u32, [f64; 3]>, b: &BTreeMap<u32, [f64; 3]>) -> f64 {
    assert!(!a.is_empty() && a.keys().eq(b.keys()), "the same boxes");
    let one = |(a, b): (&[f64; 3], &[f64; 3])| (0..3).map(|k| (a[k] - b[k]).powi(2)).sum::<f64>().sqrt();
    a.values().zip(b.values()).map(one).fold(0.0, f64::max)
}

fn row<T: Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

/// The same numbers on every machine, from 0 to 1.
fn rand(k: u32, n: u32) -> f64 {
    let mut z = ((u64::from(k) << 32) | u64::from(n)).wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (z ^ (z >> 31)) as f64 / u64::MAX as f64
}

/// The least density of the tests' boxes: nothing else in a home is as heavy.
const OURS: f32 = 300.0;

/// Boxes, half their side, and where each is put, in sides, from the pile's own place.
type Pile = (u32, f32, fn(u32) -> [f64; 3]);

/// The piles in two rows, clear of each other and of the player, half of them where places are negative.
fn built(piles: &[Pile]) -> Content {
    built_under(piles, false)
}

/// [`built`], each pile `under` a turned object of its own or not: such things' places are kept from there.
fn built_under(piles: &[Pile], under: bool) -> Content {
    let mut b = Builder::default();
    let mut made = 0;
    for (p, (count, half, at)) in piles.iter().enumerate() {
        let (x, z) = (-13.0 + 6.0 * (p % 5) as f64, if p < 5 { -9.0 } else { 9.0 });
        let (sin, cos) = (0.3_f32 + p as f32).sin_cos();
        let turned = Transform { rot: [0.0, sin, 0.0, cos], ..Transform::local([x, 0.0, z]) };
        let parent = under.then(|| b.top(&[row(turned)], "Tower"));
        let (x, z) = if under { (0.0, 0.0) } else { (x, z) };
        for n in 0..*count {
            let (side, a) = (2.0 * f64::from(*half), at(n));
            let place = Transform::local([x + a[0] * side, f64::from(*half) + a[1] * side, z + a[2] * side]);
            let density = OURS + made as f32 * 0.0078125;
            let shape =
                Collider { kind: shape_kind::BOX, density, own_density: 1, size: [*half; 3], ..Collider::default() };
            let rows = [row(place), row(RigidBody::default()), row(shape)];
            match parent {
                Some(p) => b.child(p, &rows, "Box"),
                None => b.top(&rows, "Box"),
            };
            made += 1;
        }
    }
    b.finish()
}

const TOWERS: [Pile; 6] = [
    (20, 0.1, |n| [0.0, f64::from(n), 0.0]),
    (10, 0.1, |n| [0.3 * rand(3, n), f64::from(n), 0.3 * rand(4, n)]),
    (20, 0.1, |n| [0.1 * rand(5, n), f64::from(n), 0.1 * rand(6, n)]),
    (30, 0.4, |n| [0.1 * rand(9, n), f64::from(n), 0.0]),
    // A wall.
    (64, 0.1, |n| [1.02 * f64::from(n % 8) + 0.5 * f64::from(n / 8 % 2), f64::from(n / 8), 0.0]),
    // A heap, dropped.
    (100, 0.1, |n| {
        let (x, z) = (1.1 * f64::from(n % 4) + 0.4 * rand(11, n), 1.1 * f64::from(n / 4 % 4) + 0.4 * rand(12, n));
        [x, 1.3 * f64::from(n / 16), z]
    }),
];

/// In v0.2.1 and v0.3.0 towers leaned a little more at each opening, and most had fallen by the seventh. Now nothing moves,
/// nothing is awake, and a home nobody touched isn't written to. Red with the piles left out of the opening.
#[test]
fn towers_stand_however_often_their_home_is_opened() {
    let mut h = Home::open(new_file(&built(&TOWERS)), 1);
    h.run(60 * 60);
    assert_eq!(h.awake(), 0, "all rest after a minute");
    let stood = h.places();
    let first = h.save();
    assert!(first.piles >= TOWERS.len() && first.objects >= stood.len());
    for session in 2..=21 {
        h = Home::open(h.file(), session);
        assert!(far(&stood, &h.places()) < 1e-6, "opening {session}: where they stood");
        assert_eq!(h.awake(), 0, "opening {session}: asleep from the start");
        h.run(120);
        assert!(far(&stood, &h.places()) < 1e-6 && h.awake() == 0, "opening {session}: and so they stay");
        let w = h.save();
        assert_eq!((w.objects, w.piles, w.bytes), (0, 0, 0), "opening {session}: nothing to write");
    }
}

/// The same for piles whose boxes hang under a turned object, as the starter objects' stack does: a file keeps their places
/// and rotations from there, so at an opening the last bits come out differently.
#[test]
fn piles_under_a_turned_object_open_as_they_were() {
    let mut h = Home::open(new_file(&built_under(&TOWERS, true)), 1);
    h.run(60 * 60);
    assert_eq!(h.awake(), 0, "all rest after a minute");
    let stood = h.places();
    assert!(h.save().piles >= TOWERS.len());
    for session in 2..=6 {
        h = Home::open(h.file(), session);
        assert_eq!(h.awake(), 0, "opening {session}: asleep from the start");
        h.run(60);
        assert!(far(&stood, &h.places()) < 1e-5 && h.awake() == 0, "opening {session}");
        assert_eq!(h.save().piles, 0, "opening {session}: nothing to write");
    }
}

/// A home saved while a tower falls goes on as if it had never been closed. That the opening takes every pile also says that
/// the save had things and physics of one frame. Red with the world of another frame, and with the piles left out.
#[test]
fn a_tower_saved_as_it_falls_goes_on_falling() {
    // Leaning so far that it can't stand.
    let leaning: [Pile; 2] =
        [(12, 0.2, |n| [0.45 * f64::from(n), f64::from(n), 0.0]), (8, 0.2, |n| [0.0, 3.0 + 1.5 * f64::from(n), 0.0])];
    let mut h = Home::open(new_file(&built(&leaning)), 1);
    h.run(40);
    let then = h.places();
    assert!(h.awake() == 20 && h.save().piles > 0);
    let mut again = Home::open(h.file(), 2);
    assert!(far(&then, &again.places()) < 1e-6);
    for step in 1..=12 {
        h.run(10);
        again.run(10);
        let off = far(&h.places(), &again.places());
        assert!(off < 1e-3, "{off} m apart {step}0 frames after the opening");
    }
    assert!(far(&then, &h.places()) > 0.5, "it fell");
}

/// A save holds the pile that moved and none of the many that rest, and one that didn't reach the disk is made up for by the
/// next.
#[test]
fn a_save_holds_only_the_pile_that_moved() {
    let many: [Pile; 2] = [
        (200, 0.1, |n| [3.0 * f64::from(n / 2 % 10), f64::from(n % 2), 3.0 * f64::from(n / 20)]),
        // In the air for seconds.
        (1, 0.1, |_| [-20.0, 300.0, 0.0]),
    ];
    let mut h = Home::open(new_file(&built(&many)), 1);
    h.run(90);
    assert_eq!(h.awake(), 1, "the others rest");
    let first = h.save();
    assert_eq!(first.piles, 101);
    h.run(30);
    let (older_file, one) = (h.file(), h.save());
    assert_eq!((one.objects, one.piles), (1, 1));
    assert!(one.bytes < first.bytes / 20, "{} of {}", one.bytes, first.bytes);
    // As if that save had never reached the disk: what opens from the older file is whole, and the next save is too.
    let mut older = Home::open(older_file, 2);
    older.run(30);
    let w = older.save();
    assert_eq!((w.objects, w.piles), (1, 1));
    drop(Home::open(older.file(), 3));
}

/// Entries by frame, some of them late.
#[derive(Default)]
struct Late {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
}

impl EntrySource for Late {
    fn entries_at(&self, f: Frame) -> Option<&[SignedEntry]> {
        Some(self.entries.get(&f).map_or(&[], Vec::as_slice))
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        self.changed.take()
    }
}

/// (@vdw-physics) Taking the state for a save changes nothing in the simulation: a home whose state is taken at every odd
/// frame and one whose state never is keep the same roots, while another player's pushes into its piles come late and
/// both go back for them.
#[test]
fn a_save_changes_nothing_when_inputs_come_late() {
    let mut h = Home::open(new_file(&built(&TOWERS)), 1);
    h.run(600);
    h.save();
    let (mut saves, mut never) = (Home::open_for(h.file(), 2, 2), Home::open_for(h.file(), 2, 2));
    // The small boxes, the highest first: nothing lies on those, so a push moves them.
    let mut boxes: Vec<(f64, ObjectId)> = {
        let w = saves.world().store();
        let small = w.iter::<Collider>().filter(|(_, s)| s.density >= OURS && s.size[0] < 0.2);
        small.map(|(x, _)| ((w.world_transform(x).expect("placed").pos - Pos::ORIGIN).0[1], x)).collect()
    };
    boxes.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut other = EntryBuilder::on_line(&TestKeys::new(3, 2), 1, LineId(Hash([2; 32])));
    let (mut a, mut b) = (Late::default(), Late::default());
    let (mut roots, mut most, mut pushed, mut waiting) = (0, 0, None, None);
    for f in 1..=700u64 {
        // Pushed at frame 10 of every 100, and here 7 frames later: one push in a second, within what a player may.
        if f % 100 == 10 {
            let object = boxes[f as usize / 100].1;
            let push = pe_world::Input::Push { object, impulse: [1.5, 0.9, 0.6], at: None };
            waiting = Some(other.next(pe_seams::Class::Input, Frame(f), push.encode().into()));
        }
        if f % 100 == 17 {
            let e: SignedEntry = waiting.take().expect("a push");
            pushed = Some(e.id());
            for s in [&mut a, &mut b] {
                s.changed = Some(e.entry.stamp);
                s.entries.insert(e.entry.stamp, vec![e.clone()]);
            }
        }
        saves.r.advance(Frame(f), &mut a);
        never.r.advance(Frame(f), &mut b);
        if f % 2 == 1 {
            assert!(saves.r.state_to_save().is_some());
        }
        if f % 100 == 20 {
            let outcome = saves.r.outcome(&pushed.expect("a push"));
            assert!(
                matches!(outcome, Some((_, pe_seams::Outcome::Applied { .. }))),
                "the push before {f}: {outcome:?}"
            );
        }
        most = most.max(saves.awake());
        let g = Frame(f.saturating_sub(16));
        if g.0 > 0 && g.0.is_multiple_of(8) {
            let root = saves.r.grid_root(g);
            assert!(root.is_some(), "a root at {g:?}");
            assert_eq!(root, never.r.grid_root(g), "at {g:?}");
            roots += 1;
        }
    }
    assert!(roots >= 40 && most >= 10, "{roots} roots, at most {most} boxes awake");
    let moved = far(&h.places(), &saves.places());
    assert!(moved > 0.02, "the pushes moved something, {moved} m");
    assert_eq!(saves.places(), never.places());
}

/// Box `n` of columns `HIGH` boxes high, over the home's floor (32 m a side) and clear of where the player stands.
fn columns<const HIGH: u32>(n: u32) -> [f64; 3] {
    let (x, z) = (n / HIGH % 50, n / HIGH / 50);
    [3.0 * f64::from(x) - 10.0, f64::from(n % HIGH), 3.0 * f64::from(z) - if z < 25 { 32.0 } else { 11.0 }]
}

/// What a save costs the simulation's thread ([`Replica::state_to_save`]), in the worst case, everything moving, and with
/// everything at rest, beside a frame's step. At rest in two sizes: it may not grow with what lies there. Prints; run with `--release`.
#[test]
#[ignore = "a measurement"]
fn measure_the_state_to_save() {
    // Pairs falling from high up, and columns that stand.
    let falling: Pile = (4_000, 0.1, |n| {
        let [x, y, z] = columns::<2>(n);
        [x, y + 400.0, z]
    });
    let (few, many): (Pile, Pile) = ((1_000, 0.1, columns::<5>), (10_000, 0.1, columns::<5>));
    for (what, pile, awake) in [("moving", falling, 4_000), ("at rest", few, 0), ("at rest", many, 0)] {
        let n = pile.0;
        let mut h = Home::open(new_file(&built(&[pile])), 1);
        h.run(if awake == 0 { 300 } else { 150 });
        assert_eq!(h.awake(), awake, "{n} {what}");
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        let (mut steps, mut states) = (Vec::new(), Vec::new());
        for _ in 0..15 {
            let t = std::time::Instant::now();
            h.run(1);
            steps.push(ms(t.elapsed()));
            let t = std::time::Instant::now();
            drop(h.r.state_to_save().expect("a state"));
            states.push(ms(t.elapsed()));
        }
        for v in [&mut steps, &mut states] {
            v.sort_by(f64::total_cmp);
        }
        println!(
            "COST {n} {what}: a step {:.2} ms (most {:.2}), the state to save {:.2} ms (most {:.2})",
            steps[7], steps[14], states[7], states[14]
        );
    }
}

/// How long the opening of a large home at rest takes, and its first frames, with its piles in the file and without them, as
/// a home of v0.3.0 opens. Prints; run with `--release`.
#[test]
#[ignore = "a measurement"]
fn measure_the_first_frames() {
    let (two, five): (Pile, Pile) = ((4_000, 0.1, columns::<2>), (10_000, 0.1, columns::<5>));
    for pile in [two, five] {
        let mut h = Home::open(new_file(&built(&[pile])), 1);
        h.run(300);
        assert_eq!(h.awake(), 0, "{} at rest", pile.0);
        h.save();
        let kept = savelog::read(&h.file).expect("the file").state.content().0;
        assert!(!kept.piles.is_empty());
        let without = Content { piles: Vec::new(), ..kept.clone() };
        for (what, content, awake) in [("with its piles", kept, 0), ("without them", without, pile.0 as usize)] {
            let file = new_file(&content);
            let t = std::time::Instant::now();
            let mut h = Home::open_as(file, 2, 1, true);
            let open = t.elapsed();
            assert_eq!(h.awake(), awake, "{what}");
            let mut frames: Vec<f64> = (0..240)
                .map(|_| {
                    let t = std::time::Instant::now();
                    h.run(1);
                    let took = t.elapsed();
                    // At the game's own pace, so the thread has the time it has there.
                    std::thread::sleep(Duration::from_micros(16_667).saturating_sub(took));
                    took.as_secs_f64() * 1000.0
                })
                .collect();
            let first = frames[0];
            // Which ones are slow, and whether they come again.
            let mut slow: Vec<(usize, f64)> = frames.iter().copied().enumerate().map(|(k, t)| (k + 1, t)).collect();
            slow.sort_by(|a, b| b.1.total_cmp(&a.1));
            println!("SLOWEST {} {what}: {:.2?}", pile.0, &slow[..8]);
            frames.sort_by(f64::total_cmp);
            println!(
                "FIRST {} {what}: opened in {:.0} ms; frame 1 {first:.2} ms, of the first 240 the median {:.2}, the most {:.2} ms",
                pile.0,
                open.as_secs_f64() * 1000.0,
                frames[120],
                frames[239]
            );
        }
    }
}
