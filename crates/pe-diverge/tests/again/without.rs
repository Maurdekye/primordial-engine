//! One edit turns out not to count, long after its frame: what the machine that had it comes to without it is what it is for one that never
//! had it ([`pe_replica::replica::without`]).

use pe_seams::noted::Made;
use pe_seams::presence::{Centres, ORDINARY};
use pe_seams::returning::{Left, Returns};
use pe_seams::{EntryRef, LineId};
use pe_world::components::Access;

use super::*;

/// The machine that had it, the one that never did, and the small world of the first.
struct Both {
    had: Machine,
    truth: Machine,
    left: Left,
    again: Again<PeWorld>,
    worked: Worked,
}

/// `None` if the edit did nothing.
fn work_out(w: &World, all: &Source, edit: &SignedEntry) -> Option<Both> {
    let (f, id) = (edit.entry.stamp, edit.id());
    let mut without = all.clone();
    without.entries.get_mut(&f).expect("its frame").retain(|e| e.id() != id);
    let [mut had, mut truth] = [all.clone(), without].map(|s| Machine::new(w, s));
    had.to(MEET);
    truth.to(MEET);
    let edits: BTreeSet<EntryRef> = [id].into();
    let left = had.r.left_by(&edits, f).expect("all is written down");
    if left.cells.is_empty() {
        return None;
    }
    assert!(left.came_later.is_empty() && left.cells.values().min() == Some(&f));
    let about = About::new(f, left.cells.clone(), BTreeMap::new(), all.entries.clone()).without(edits);
    let past = || had.r.past().expect("notes and states");
    let mut again = had.r.again_about(about, [past(), past()]).expect("from its own history");
    again.counts_for(TestKeys::new(3, 1).key(0), left.made.clone());
    assert_eq!(again.run(Frame(MEET), u64::MAX), Ok(true));
    let worked = again.worked().expect("nothing is a guess");
    Some(Both { had, truth, left, again, worked })
}

impl Both {
    /// What isn't as it is for whoever never had the edit; and how many things it would be wrong of without the small world.
    fn wrong(&self) -> (Vec<String>, usize) {
        let mut ids: BTreeSet<ObjectId> = self.truth.world().store().objects().collect();
        ids.extend(self.had.world().store().objects());
        let (mut wrong, mut otherwise) = (Vec::new(), 0);
        for x in ids {
            let (want, was) = (state(&self.truth.r, x), state(&self.had.r, x));
            otherwise += usize::from(want != was);
            let in_worked = || {
                let c = self.had.world().places().cell(x);
                c.is_some_and(|c| self.worked.arrival.cells.iter().any(|(k, _)| *k == c))
            };
            let (got, how) = if self.worked.arrival.ids.contains(&x) {
                (state(self.again.replica(), x), "worked out")
            } else if self.worked.absent.contains(&x) || in_worked() {
                (None, "gone")
            } else {
                (was, "as it was")
            };
            if got != want {
                let short = |s: String| s.chars().filter(|c| !c.is_whitespace()).take(160).collect::<String>();
                wrong.push(format!(
                    "{x:?}, {how}: {} instead of {}",
                    short(format!("{got:?}")),
                    short(format!("{want:?}"))
                ));
            }
        }
        (wrong, otherwise)
    }
}

fn edit(b: &mut EntryBuilder, f: u64, ops: Vec<Op>) -> SignedEntry {
    let t =
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
    b.next(Class::Edit, Frame(f), Bytes::from(t.encode()))
}

/// The `k`th thing that `e` makes.
fn made_by(e: &SignedEntry, k: u32) -> ObjectId {
    ObjectId::created(LineId::origin(), e.entry.author, e.entry.chain, e.entry.seq, k)
}

fn push(b: &mut EntryBuilder, f: u64, object: ObjectId, x: f32) -> SignedEntry {
    b.next(Class::Input, Frame(f), Bytes::from(Input::Push { object, impulse: [x, 0.0, 0.0], at: None }.encode()))
}

/// A box that slides far.
fn sliding(at: Transform) -> Vec<Row> {
    let far = RigidBody { linear_damping: 0.0, angular_damping: 0.0, rolling_resistance: 0.0, ..RigidBody::default() };
    let shape = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
    vec![row(at), row(RigidBody { density: 200.0, friction: 0.15, ..far }), row(shape)]
}

/// Random worlds in which both players do things everywhere. The edit makes a box or a wall, or puts one that is there somewhere else; later
/// somebody pushes that, and hangs something below it. Red with the edit stepped all the same; with nothing taken in that the edit's box
/// pushed in the next place; with the small world begun one kept state later; and with only the cells the edit did something in to begin
/// at.
#[test]
fn whoever_had_an_edit_that_doesn_t_count_comes_to_what_it_is_without_it() {
    let keys = TestKeys::new(3, 2);
    let (mut some, mut otherwise, mut joined) = (0, 0, 0);
    for seed in 1..61 {
        let mut r = Random::new(seed);
        let w = genesis(&keys, &mut r, 1);
        let mut by = [EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1)];
        let mut all = Source::default();
        doings(&mut r, &mut by[0], &w, (0, CELLS), vec![]).into_iter().for_each(|e| all.add(e));
        let f = APART + r.below(80);
        let at = Transform::at(pos(r.along(), 0.3, 7.0 + 2.0 * r.part()));
        let moves = |id: u128| vec![Op::SetRow { id: Target::Existing(oid(id)), row: row(at) }];
        let new = |rows| vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }];
        let (ops, thing) = match r.below(4) {
            0 => {
                let id = LOOSE.start + u128::from(r.below((LOOSE.end - LOOSE.start) as u64));
                (moves(id), Some(oid(id)))
            }
            1 => {
                let id = WALLS.start + u128::from(r.below((HANGING - WALLS.start) as u64));
                (moves(id), Some(oid(id)))
            }
            _ => (new(sliding(at)), None),
        };
        let e = edit(&mut by[1], f, ops);
        let thing = thing.unwrap_or(made_by(&e, 0));
        all.add(e.clone());
        for _ in 0..1 + r.below(3) {
            let speed = (40.0 + 160.0 * r.part()) as f32 * if r.below(2) == 0 { 1.0 } else { -1.0 };
            all.add(push(&mut by[1], f + 1 + r.below(60), thing, speed));
        }
        if r.below(3) == 0 {
            let below =
                Op::Create { new: 0, parent: Target::Existing(thing), index: None, rows: sliding(beside(&mut r)) };
            all.add(edit(&mut by[1], f + 70, vec![below]));
        }
        let Some(both) = work_out(&w, &all, &e) else { continue };
        let (wrong, n) = both.wrong();
        assert!(wrong.is_empty(), "seed {seed}, frame {f}:\n{}", wrong.join("\n"));
        some += 1;
        otherwise += n;
        joined += both.again.joined().len();
    }
    println!("{some} worlds; {otherwise} things were otherwise with the edit, {joined} joined");
    assert!(some > 50 && otherwise > 100 && joined > 100, "{some}, {otherwise}, {joined}");
}

/// Of what guests made in the whole domain, that is taken out which came of the edit: its own thing, what a later one hung below that, and
/// that somebody deleted it. What else they made stays in, also in the same frame. Red with only the edit's own things taken out.
#[test]
fn what_guests_made_is_counted_without_it() {
    let keys = TestKeys::new(3, 3);
    let mut w = genesis(&keys, &mut Random::new(7), 1);
    w.set_member(keys.key(2), perm::EDIT);
    // Whoever has only a part of the world is told of the rest.
    w.create(oid(8), None, keys.key(0), GENESIS).expect("made");
    w.set_access(oid(8), Access::default()).expect("the settings");
    w.set_sim_range(1).expect("a range");
    let [mut guest, mut editor] = [2, 0].map(|n| EntryBuilder::new(&keys, n));
    let mut all = Source::default();
    let centres = Centres::of(pos(24.0, 1.0, 8.0), ORDINARY).expect("a place");
    for b in [&mut guest, &mut editor] {
        let there = Input::Present { centres: centres.clone(), jumps: false, angle: None };
        all.add(b.next(Class::Input, Frame(2), Bytes::from(there.encode())));
    }
    let make = |x: f64, parent: Target| Op::Create {
        new: 0,
        parent,
        index: None,
        rows: sliding(Transform::at(pos(x, 0.3, 4.0))),
    };
    let e = edit(&mut guest, 100, vec![make(20.0, Target::Root)]);
    let same_frame = edit(&mut guest, 100, vec![make(24.0, Target::Root)]);
    let below = edit(&mut guest, 120, vec![make(21.0, Target::Existing(made_by(&e, 0)))]);
    let beside = edit(&mut guest, 130, vec![make(28.0, Target::Root)]);
    let gone = edit(&mut editor, 200, vec![Op::Delete { id: Target::Existing(made_by(&below, 0)) }]);
    for e in [&e, &same_frame, &below, &beside, &gone] {
        all.add(e.clone());
    }
    let both = work_out(&w, &all, &e).expect("it did something");
    let of = |m: &Machine| -> Vec<Made> { m.r.noted(Frame(100), &BTreeSet::new()).expect("notes").guests };
    let left: Vec<Made> = both.left.made.values().flatten().copied().collect();
    assert_ne!(of(&both.had), of(&both.truth), "the edit is in what it noted");
    assert_eq!(left.len(), 2, "{left:?}");
    assert_eq!(left, of(&both.truth));
    let sum = |w: &World| w.guests().clone();
    assert!(sum(both.had.world()) != sum(both.truth.world()));
    assert!(sum(both.again.replica().world().world()) == sum(both.truth.world()), "the small world has the right sum");
}
