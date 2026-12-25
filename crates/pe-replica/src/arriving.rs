//! What came into the world with its place, or left with it, goes into the view and out of it a portion a step, so that a
//! full place holds up neither a step nor a picture (docs/spec/render.md 6, "What comes and goes with its place").
//!
//! - **Only such things wait.** What is made, thrown in or deleted is never named here, and is in the next view as always.
//! - **One portion for all of it,** over every place: what comes goes first, and of either the nearest. It counts parts,
//!   which are what is drawn, and a thing's parts go together: at least one whole thing goes, whatever its size. One that
//!   goes counts for more ([`Portion`]).
//! - **Nothing near waits:** it would be solid but unseen. Neither does what reaches farther than that itself, nor what
//!   moves, is touched or deleted ([`Arriving::now`]).
//! - **The world is read when its turn has come,** not when the thing came. One that leaves again before it was in the
//!   view is never in it.
//!
//! It decides nothing but the view's contents, so no two machines have to agree on it.

use std::ops::Range;
use std::sync::Arc;

use pe_core::coords::{CellKey, MAX_LEVEL, MIN_LEVEL, cell_size};
use pe_seams::{ObjectId, Pos};

/// Within this of an ordinary player nothing waits, m, and nothing that reaches farther does. A player of another size has cells of
/// another ([`level_for`]).
pub const NEAR: f64 = 16.0;
/// Of 16 m: what waits is looked for by these.
const LEVEL: i32 = -6;

/// The level of the cells by which what waits is looked for around a player of this size, 1 for an ordinary one.
pub fn level_for(scale: f64) -> i32 {
    let up = if scale.is_finite() && scale > 0.0 { scale.log2().round() as i32 } else { 0 };
    LEVEL.saturating_add(up).clamp(MIN_LEVEL, MAX_LEVEL)
}

/// How many parts a step lets into the view if nothing goes, and how many out of it if nothing comes; of both, so much
/// that the shares add up to one. What goes costs a picture more: it is written again as it begins to fade, and as it ends.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Portion {
    pub comes: usize,
    pub goes: usize,
}

/// So that a picture on a small laptop takes about 3 ms for it, both eyes (@engine-architect; measured 2026-12-24).
pub const PORTION: Portion = Portion { comes: 500, goes: 200 };

/// One that came or left with its place.
#[derive(Clone, Debug)]
pub struct Thing {
    /// Its topmost object, which stands for it.
    pub id: ObjectId,
    /// Every object of it, itself among them.
    pub parts: Vec<ObjectId>,
    pub pos: Pos,
    /// How far from `pos` its farthest part gets, m.
    pub reach: f64,
}

/// Things that come or go together, put in order. That is the larger part of the work for a full place, and can be done
/// on any thread before it comes; what is left goes by how many places wait.
#[derive(Debug, Default)]
pub struct Place {
    /// By cell, and in it by id: the thing's id and where its parts are in `parts`.
    things: Vec<(ObjectId, Range<usize>)>,
    parts: Vec<ObjectId>,
    /// The thing each part is of, by number, in part order.
    of: Vec<(ObjectId, usize)>,
    /// A bit for each part, among 32 to 64 times as many ([`Place::bit`]): most objects that aren't in this place are
    /// told so by one look, since a place that comes asks every other that waits.
    bits: Vec<u64>,
    /// The cells, each with its things by number.
    cells: Vec<(CellKey, Range<usize>)>,
    /// From this thing on they are too large to wait.
    large: usize,
}

impl Place {
    /// For an ordinary player.
    pub fn of(things: impl IntoIterator<Item = Thing>) -> Place {
        Place::at(LEVEL, things)
    }

    /// For one with cells of this level ([`level_for`]).
    pub fn at(level: i32, things: impl IntoIterator<Item = Thing>) -> Place {
        let near = cell_size(level).unwrap_or(NEAR);
        let mut all: Vec<(Option<CellKey>, Thing)> =
            things.into_iter().map(|t| (t.pos.cell(level).filter(|_| t.reach <= near), t)).collect();
        all.sort_unstable_by_key(|(cell, t)| (cell.is_none(), *cell, t.id));
        let mut out = Place { large: all.iter().filter(|(cell, _)| cell.is_some()).count(), ..Place::default() };
        for (n, (cell, mut thing)) in all.into_iter().enumerate() {
            let from = out.parts.len();
            thing.parts.sort_unstable();
            out.of.extend(thing.parts.iter().map(|&p| (p, n)));
            out.parts.extend(thing.parts);
            out.things.push((thing.id, from..out.parts.len()));
            match (cell, out.cells.last_mut()) {
                (Some(cell), Some((last, of))) if *last == cell => of.end = n + 1,
                (Some(cell), _) => out.cells.push((cell, n..n + 1)),
                (None, _) => {}
            }
        }
        out.of.sort_unstable();
        out.bits = vec![0; out.of.len().next_power_of_two().div_ceil(2)];
        for (part, _) in &out.of {
            let (word, bit) = Place::bit(*part, out.bits.len());
            out.bits[word] |= bit;
        }
        out
    }

    /// Which bit of `words`, a power of two, stands for `part`.
    fn bit(part: ObjectId, words: usize) -> (usize, u64) {
        let n = part.to_u128();
        let mixed = ((n ^ (n >> 64)) as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32;
        ((mixed >> 6) as usize & (words - 1), 1 << (mixed & 63))
    }

    /// The thing `part` is of.
    fn thing(&self, part: ObjectId) -> Option<usize> {
        let (word, bit) = Place::bit(part, self.bits.len());
        if self.bits[word] & bit == 0 {
            return None;
        }
        self.of.binary_search_by_key(&part, |(p, _)| *p).ok().map(|i| self.of[i].1)
    }

    fn parts(&self, thing: usize) -> &[ObjectId] {
        &self.parts[self.things[thing].1.clone()]
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Turn {
    /// The view doesn't have it.
    Unseen,
    /// The view has it, as it was.
    Seen,
    /// It has had its turn.
    Over,
}

/// A place some of whose things wait.
struct Waiting {
    place: Arc<Place>,
    goes: bool,
    /// Of each thing that isn't too large to wait.
    turns: Vec<Turn>,
    /// How many wait, and how many in each cell.
    left: usize,
    left_in: Vec<usize>,
}

impl Waiting {
    /// `thing`'s turn is over; how it was, if it waited.
    fn over(&mut self, thing: usize) -> Option<Turn> {
        let was = std::mem::replace(self.turns.get_mut(thing)?, Turn::Over);
        if was == Turn::Over {
            return None;
        }
        let cell = self.place.cells.partition_point(|(_, of)| of.end <= thing);
        self.left -= 1;
        self.left_in[cell] -= 1;
        Some(was)
    }

    fn waiting(&self, part: ObjectId) -> Option<usize> {
        self.place.thing(part).filter(|&n| self.turns.get(n).is_some_and(|t| *t != Turn::Over))
    }
}

/// The things whose turn hasn't come.
#[derive(Default)]
pub struct Arriving {
    /// Of a step; `None`: nothing ever waits.
    limit: Option<Portion>,
    /// Of the cells they are looked for by; `None`: an ordinary player's.
    level: Option<i32>,
    places: Vec<Waiting>,
    /// Not to wait any longer.
    due: Vec<ObjectId>,
}

/// How far apart two cells of the same level are at the least, in cells, squared.
fn apart(a: &CellKey, b: &CellKey) -> u128 {
    let axis = |k: usize| a.c[k].abs_diff(b.c[k]).saturating_sub(1).min(1 << 60);
    (0..3).map(|k| axis(k) * axis(k)).sum()
}

impl Arriving {
    pub fn new(limit: Option<Portion>) -> Arriving {
        Arriving { limit, ..Arriving::default() }
    }

    /// From here on for a player with cells of `level`. Whatever waits by others waits no longer.
    pub fn go_by(&mut self, level: i32) {
        if self.level.replace(level).unwrap_or(LEVEL) != level && !self.is_empty() {
            self.due = self.all();
        }
    }

    /// `place`'s things are in the world since it came, and weren't before.
    pub fn comes(&mut self, place: Arc<Place>) {
        self.wait(place, false);
    }

    /// `place`'s things left the world with it, and were in it before.
    pub fn goes(&mut self, place: Arc<Place>) {
        self.wait(place, true);
    }

    fn wait(&mut self, place: Arc<Place>, goes: bool) {
        if self.limit.is_none() {
            self.due.extend_from_slice(&place.parts);
            return;
        }
        let turn = if goes { Turn::Seen } else { Turn::Unseen };
        let left_in = place.cells.iter().map(|(_, of)| of.len()).collect();
        let mut new = Waiting { goes, turns: vec![turn; place.large], left: place.large, left_in, place };
        // What comes can only have left before, and what goes have come.
        for old in self.places.iter_mut().filter(|old| old.goes != goes) {
            let (fewer, more) = if old.place.of.len() < new.place.of.len() {
                (&old.place, &new.place)
            } else {
                (&new.place, &old.place)
            };
            let shared: Vec<ObjectId> =
                fewer.of.iter().map(|(part, _)| *part).filter(|part| more.thing(*part).is_some()).collect();
            for part in shared {
                let (Some(m), Some(n)) = (old.waiting(part), new.place.thing(part)) else { continue };
                let was = old.over(m).expect("it waited");
                if n >= new.place.large || old.place.parts(m) != new.place.parts(n) {
                    // Back otherwise than it was, or as part of another: all of it at once.
                    self.due.extend_from_slice(old.place.parts(m));
                    self.due.extend_from_slice(new.place.parts(n));
                    new.over(n);
                } else if was == Turn::Unseen && goes {
                    // It was never in the view, and never is.
                    new.over(n);
                } else {
                    new.turns[n] = was;
                }
            }
        }
        for n in new.place.large..new.place.things.len() {
            self.due.extend_from_slice(new.place.parts(n));
        }
        self.places.push(new);
        self.places.retain(|p| p.left > 0);
    }

    /// Whether the view has to leave this object as it is, there or not, until [`Arriving::take`] names it.
    pub fn waits(&self, part: ObjectId) -> bool {
        self.places.iter().any(|p| p.waiting(part).is_some())
    }

    /// Of an object that waits: whether the view has it, and whether it goes. One that is back before its turn to go came is seen
    /// and comes.
    pub fn how_it_waits(&self, part: ObjectId) -> Option<(bool, bool)> {
        self.places.iter().find_map(|p| Some((p.turns[p.waiting(part)?] == Turn::Seen, p.goes)))
    }

    /// All that waits, for whom nothing has to: in id order, as [`Arriving::take`] gives a portion.
    pub fn all(&mut self) -> Vec<ObjectId> {
        let mut out = std::mem::take(&mut self.due);
        for p in self.places.drain(..) {
            let left = (0..p.place.large).filter(|&n| p.turns[n] != Turn::Over);
            left.for_each(|n| out.extend_from_slice(p.place.parts(n)));
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// `part` moves, was touched, is held or was deleted: its whole thing waits no longer.
    pub fn now(&mut self, part: ObjectId) {
        for p in &mut self.places {
            if let Some(n) = p.waiting(part) {
                p.over(n);
                self.due.extend_from_slice(p.place.parts(n));
            }
        }
        self.places.retain(|p| p.left > 0);
    }

    /// How many things wait.
    pub fn len(&self) -> usize {
        self.places.iter().map(|p| p.left).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.places.is_empty()
    }

    /// This step's portion for a player at `eye`: the objects the view is to have as the world has them now, there or
    /// not, in id order.
    ///
    /// It costs what it names, and the cells of 16 m in which something waits.
    pub fn take(&mut self, eye: Pos) -> Vec<ObjectId> {
        let mut out = std::mem::take(&mut self.due);
        if let (Some(limit), Some(at)) = (self.limit, eye.cell(self.level.unwrap_or(LEVEL))) {
            let mut cells = Vec::new();
            for (p, waiting) in self.places.iter().enumerate() {
                let left = waiting.left_in.iter().enumerate().filter(|(_, left)| **left > 0);
                cells.extend(left.map(|(c, _)| {
                    let cell = waiting.place.cells[c].0;
                    (waiting.goes, apart(&cell, &at), cell, p, c)
                }));
            }
            cells.sort_unstable();
            // One goes in any case, or what is larger than a portion would hold up all behind it.
            let mut first = true;
            let mut full = [false; 2];
            // Parts that come are counted by how many go in a step, and the other way round, so a step has the product.
            // What didn't wait takes its room as well.
            let mut used = out.len() * limit.goes;
            for (goes, far, _, p, c) in cells {
                // What reaches NEAR at most comes within it only from less than twice that away.
                let near = far < 4;
                if full[usize::from(goes)] && !near {
                    continue;
                }
                let waiting = &mut self.places[p];
                let place = waiting.place.clone();
                let each = if goes { limit.comes } else { limit.goes };
                for n in place.cells[c].1.clone() {
                    if waiting.turns[n] == Turn::Over {
                        continue;
                    }
                    let parts = place.parts(n);
                    if !near && !first && used + parts.len() * each > limit.comes * limit.goes {
                        full[usize::from(goes)] = true;
                        break;
                    }
                    first &= near;
                    waiting.over(n);
                    used += parts.len() * each;
                    out.extend_from_slice(parts);
                }
            }
            self.places.retain(|p| p.left > 0);
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use pe_seams::Offset;

    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    fn at(x: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, 0.0, 0.0])).expect("in range")
    }

    /// One of `parts` parts with ids from `n` on, `x` m away.
    fn thing(n: u128, parts: u128, x: f64) -> Thing {
        Thing { id: oid(n), parts: (n..n + parts).map(oid).collect(), pos: at(x), reach: 0.5 }
    }

    fn ids(n: impl IntoIterator<Item = u128>) -> Vec<ObjectId> {
        n.into_iter().map(oid).collect()
    }

    fn one(t: Thing) -> Arc<Place> {
        Place::of([t]).into()
    }

    /// As many of either kind.
    fn each(n: usize) -> Option<Portion> {
        Some(Portion { comes: n, goes: n })
    }

    fn take(a: &mut Arriving) -> Vec<ObjectId> {
        a.take(Pos::ORIGIN)
    }

    #[test]
    fn what_comes_goes_first_and_the_nearest_of_it() {
        let mut a = Arriving::new(each(2));
        a.goes(one(thing(1, 1, 100.0)));
        for (n, x) in [(2, -300.0), (3, 100.0), (4, 200.0), (5, -100.0)] {
            a.comes(one(thing(n, 1, x)));
        }
        assert_eq!(take(&mut a), ids([3, 5]));
        assert!(a.waits(oid(4)) && !a.waits(oid(3)));
        assert_eq!(take(&mut a), ids([2, 4]));
        assert_eq!(take(&mut a), ids([1]));
        assert!(a.is_empty() && take(&mut a).is_empty());
    }

    /// What goes takes its share of the same portion, by its own number.
    #[test]
    fn what_goes_counts_for_more() {
        let mut a = Arriving::new(Some(Portion { comes: 5, goes: 2 }));
        (1..=7).for_each(|n| a.comes(one(thing(n, 1, 100.0 * n as f64))));
        (11..=15).for_each(|n| a.goes(one(thing(n, 1, 100.0 * n as f64))));
        assert_eq!(take(&mut a), ids(1..=5));
        assert_eq!(take(&mut a), ids([6, 7, 11]), "two fifths and a half");
        assert_eq!(take(&mut a), ids([12, 13]));
        assert_eq!(take(&mut a), ids([14, 15]));
    }

    /// What is deleted while it waits is gone in the next view, though it is the last of 10,000 that only went out of range,
    /// and what never waited isn't held up by them at all.
    #[test]
    fn what_is_deleted_goes_before_what_went_out_of_range() {
        let mut a = Arriving::new(Some(PORTION));
        let far: Vec<Thing> = (1..=10_000).map(|n| thing(n, 1, 70.0 + n as f64 * 0.01)).collect();
        a.goes(Place::of(far).into());
        a.comes(one(thing(20_000, 1, 400.0)));
        assert!(!a.waits(oid(30_000)), "a box in front of the player, which came with no place");
        for deleted in [10_000, 20_000] {
            assert!(a.waits(oid(deleted)));
            a.now(oid(deleted));
        }
        let next = take(&mut a);
        assert!(next.contains(&oid(10_000)) && next.contains(&oid(20_000)));
        assert_eq!(next.len(), 2 + 199, "and they took their share of the step");
        assert_eq!(a.len(), 9_999 - 199);
    }

    /// In a fast flight things may come faster than others go. How many wait to go at most, and how long after it.
    #[test]
    fn after_a_fast_flight_nothing_is_left_waiting() {
        // Cells of 32 m, two in range on every side, all on the ground. 100 m/s, 60 steps a second.
        let (cell, steps_a_cell, rows) = (32.0, 19, 40);
        // `n` things in a cell; `full`: the cells of one row in the middle have 2,000 each, 10,000 together.
        let fly = |n: u128, full: bool| {
            let many = |x: i64| if full && x == 20 { 2_000 } else { n };
            let row = |x: i64| -> Vec<Arc<Place>> {
                let place = |z: i64| {
                    let things = (0..many(x)).map(|k| {
                        let at = Offset([(x as f64 + 0.5) * cell, 0.0, (z as f64 + 0.5) * cell]);
                        let id = oid(((x as u128) << 40) | (((z + 2) as u128) << 32) | k);
                        Thing { id, parts: vec![id], pos: Pos::ORIGIN.checked_add(at).expect("in range"), reach: 0.5 }
                    });
                    Arc::new(Place::of(things))
                };
                (-2..=2).map(place).collect()
            };
            let going = |a: &Arriving| a.places.iter().filter(|p| p.goes).map(|p| p.left).sum::<usize>();
            let mut a = Arriving::new(Some(PORTION));
            let (mut most, mut eye, mut there) = (0, Pos::ORIGIN, std::collections::VecDeque::new());
            for x in 3..rows {
                let new = row(x);
                new.iter().for_each(|p| a.comes(p.clone()));
                there.push_back(new);
                if there.len() > 5 {
                    there.pop_front().expect("a row").into_iter().for_each(|p| a.goes(p));
                }
                for step in 0..steps_a_cell {
                    eye = at(((x - 2) as f64 + step as f64 / steps_a_cell as f64) * cell);
                    a.take(eye);
                    most = most.max(going(&a));
                }
            }
            let (left, mut after) = (going(&a), 0);
            while !a.is_empty() {
                a.take(eye);
                after += 1;
                assert!(after < 10_000, "{} never go", a.len());
            }
            println!(
                "{n} a cell{}: at most {most} wait to go, {left} at the end, none {after} steps later",
                if full { ", one row full" } else { "" }
            );
            (most, left)
        };
        // A row of 5 cells has 19 steps: 500 come in 1 step and go in 3, 2,000 in 4 and 10.
        assert_eq!(fly(100, false), (500, 0));
        assert_eq!(fly(400, false), (2_000, 0));
        // 5,000 would need 10 and 25: they pile up while the flight lasts, and only then.
        let (most, left) = fly(1_000, false);
        assert!(left > 2_000 && most < 5_000 * rows as usize);
        // One full place among others is through before the flight is over.
        let (most, left) = fly(100, true);
        assert!((10_000..12_000).contains(&most) && left == 0, "{most} {left}");
    }

    /// Parts count, they stay together, and one that is too large for a portion goes by itself.
    #[test]
    fn a_things_parts_go_together() {
        let mut a = Arriving::new(each(5));
        a.comes(one(thing(10, 9, 100.0)));
        a.comes(one(thing(20, 3, 200.0)));
        a.comes(one(thing(30, 2, 300.0)));
        a.comes(one(thing(40, 1, 400.0)));
        assert_eq!(take(&mut a), ids(10..19));
        assert_eq!(take(&mut a), ids([20, 21, 22, 30, 31]));
        assert_eq!(take(&mut a), ids([40]));
    }

    #[test]
    fn nothing_near_waits_nor_what_is_large() {
        let mut a = Arriving::new(each(1));
        (1..=20).for_each(|n| a.comes(one(thing(n, 1, 15.0))));
        a.comes(one(Thing { reach: 17.0, ..thing(30, 1, 100.0) }));
        (40..=45).for_each(|n| a.comes(one(thing(n, 1, 100.0))));
        // And of the others one, which is a portion.
        assert_eq!(take(&mut a), ids((1..=20).chain([30, 40])));
        // Each at the first step in which the player is there.
        assert_eq!(a.take(at(90.0)), ids(41..=45));
    }

    #[test]
    fn what_moves_or_is_deleted_waits_no_longer() {
        let mut a = Arriving::new(each(1));
        a.comes(one(thing(1, 7, 200.0)));
        a.comes(one(thing(10, 3, 500.0)));
        a.goes(one(thing(20, 2, 500.0)));
        a.now(oid(11));
        a.now(oid(20));
        a.now(oid(99));
        assert_eq!([10, 12, 20, 1].map(|n| a.waits(oid(n))), [false, false, false, true]);
        // They don't take the turn of the first that waits, though it is larger than a portion.
        assert_eq!(take(&mut a), ids((1..=7).chain([10, 11, 12, 20, 21])));
        assert!(a.is_empty());
    }

    /// A place with small things and a large one, which is asked for too.
    #[test]
    fn a_large_thing_among_small_ones() {
        let mut a = Arriving::new(each(1));
        let place = || {
            let large = Thing { reach: 40.0, ..thing(50, 3, 200.0) };
            Arc::new(Place::of((1..=4).map(|n| thing(n, 1, 200.0)).chain([large])))
        };
        a.comes(place());
        assert_eq!([4, 50, 52, 60].map(|n| a.waits(oid(n))), [true, false, false, false]);
        a.now(oid(51));
        assert_eq!(take(&mut a), ids([1, 50, 51, 52]));
        a.goes(place());
        assert_eq!(a.len(), 1, "2 to 4 were never seen");
        assert_eq!(take(&mut a), ids([1, 50, 51, 52]));
    }

    /// One that waits to go comes back as part of another: the other is never in the view without the rest of it.
    #[test]
    fn back_as_part_of_another() {
        let mut a = Arriving::new(each(1));
        a.goes(one(thing(11, 2, 200.0)));
        a.comes(one(thing(10, 4, 200.0)));
        assert!(a.is_empty());
        assert_eq!(take(&mut a), ids(10..14));
    }

    /// One that leaves before the view had it is never in it; one that comes back before the view let it go stays, and is
    /// brought up to date in its turn.
    #[test]
    fn there_and_back_while_it_waits() {
        let mut a = Arriving::new(each(1));
        a.comes(one(thing(1, 2, 100.0)));
        a.goes(one(thing(1, 2, 100.0)));
        assert!(a.is_empty() && !a.waits(oid(2)) && take(&mut a).is_empty());
        a.goes(one(thing(5, 3, 100.0)));
        a.comes(one(thing(5, 3, 100.0)));
        assert!(a.waits(oid(7)));
        // The view still has it, so it has to go.
        a.goes(one(thing(5, 3, 100.0)));
        assert_eq!(take(&mut a), ids([5, 6, 7]));
    }

    /// Many places, or all of it as one: the same portions.
    #[test]
    fn a_place_is_as_its_things_one_by_one() {
        let things: Vec<Thing> = (0..300u128).map(|n| thing(n * 10, 1 + n % 4, 60.0 + (n * 37 % 500) as f64)).collect();
        let (mut whole, mut one_by_one) = (Arriving::new(each(20)), Arriving::new(each(20)));
        whole.comes(Arc::new(Place::of(things.clone())));
        things.iter().for_each(|t| one_by_one.comes(one(t.clone())));
        while !whole.is_empty() {
            assert_eq!(whole.len(), one_by_one.len());
            let portion = take(&mut whole);
            assert!((17..=20).contains(&portion.len()) || whole.is_empty(), "{}", portion.len());
            assert_eq!(portion, take(&mut one_by_one));
        }
        assert!(one_by_one.is_empty());
    }

    /// The parts differ from those that wait to go: nothing of it waits, or the view would have it in part.
    #[test]
    fn back_with_other_parts_it_waits_no_longer() {
        let mut a = Arriving::new(each(1));
        a.goes(one(thing(5, 2, 200.0)));
        a.comes(one(thing(5, 3, 200.0)));
        assert!(a.is_empty());
        assert_eq!(take(&mut a), ids([5, 6, 7]));
    }

    #[test]
    fn without_a_limit_nothing_waits() {
        let mut a = Arriving::new(None);
        (1..=2_000).for_each(|n| a.comes(one(thing(n, 1, 100.0 + n as f64))));
        assert!(a.is_empty());
        assert_eq!(take(&mut a), ids(1..=2_000));
    }

    /// Any order of coming, leaving, changing and moving about: the view never has part of a thing, has whatever doesn't
    /// wait as the world has it, and is the world once nothing waits.
    #[test]
    fn the_view_ends_as_the_world_is() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut roll = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let things: Vec<Thing> = (0..60)
            .map(|n| {
                let t = thing(n * 10, 1 + roll(9) as u128, roll(3_000) as f64 - 1_500.0);
                Thing { reach: if roll(6) == 0 { 30.0 } else { 0.5 }, ..t }
            })
            .collect();
        let mut a = Arriving::new(each(12));
        let (mut world, mut view) = (BTreeMap::new(), BTreeMap::new());
        let mut waited = 0;
        for step in 0..3_000u32 {
            // For a while nothing happens any more.
            let busy = step % 300 < 260;
            for _ in 0..if busy { roll(6) } else { 0 } {
                // A few things that are all there, or all aren't: a place.
                let first = roll(60) as usize;
                let there = world.contains_key(&things[first].id);
                let place = things.iter().skip(first).take(1 + roll(6) as usize);
                let place: Vec<Thing> = place.filter(|t| world.contains_key(&t.id) == there).cloned().collect();
                let parts = place.iter().flat_map(|t| t.parts.iter().map(|p| (*p, step)));
                if there && roll(4) == 0 {
                    world.extend(parts.clone());
                    place.iter().for_each(|t| a.now(t.id));
                    // One that didn't wait is in the next view as always.
                    view.extend(parts);
                } else if there {
                    world.retain(|p, _| !place.iter().any(|t| t.parts.contains(p)));
                    a.goes(Arc::new(Place::of(place)));
                } else {
                    world.extend(parts);
                    a.comes(Arc::new(Place::of(place)));
                }
            }
            let eye = at(roll(3_000) as f64 - 1_500.0);
            for id in a.take(eye) {
                view.remove(&id);
                view.extend(world.get(&id).map(|now| (id, *now)));
            }
            waited = waited.max(a.len());
            for t in &things {
                let shown = t.parts.iter().filter(|p| view.contains_key(p)).count();
                assert!(shown == 0 || shown == t.parts.len(), "step {step}: {shown} parts of {:?}", t.id);
                if !a.waits(t.id) {
                    assert_eq!(view.get(&t.id), world.get(&t.id), "step {step}: {:?}", t.id);
                }
            }
            if step % 300 == 299 {
                assert!(a.is_empty() && view == world, "step {step}: {} wait", a.len());
            }
        }
        assert!(waited > 10, "only {waited} ever waited");
    }
}
