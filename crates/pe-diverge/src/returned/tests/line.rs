//! Random worlds on a line: three machines step the same small world, two that are apart, each with its own players' entries,
//! and one that has all. What the sorting says of a cell has to be so on the one that has all.

use pe_seams::Hasher;

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Wall,
    /// Rolls until something is in its way, and back.
    Ball,
    /// One half of a heap; the other lies three metres on. A push on either changes both.
    Half(u64),
    /// A script that reads this object.
    Reads(u64),
    /// A script that looks for what lies between two places.
    Searches(i64, i64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Thing {
    x: i64,
    v: i64,
    kind: Kind,
    maker: u8,
    /// All that ever counted for it.
    mem: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Place(u64, Thing),
    Push(u64, i64),
    Delete(u64),
}

/// What waits beside a cell in which time stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waits {
    Comes(u64, Thing),
    Act(Act),
    /// Everything of this member's is gone: a common entry, which everybody has in the end.
    Gone(u8),
}

/// The frame, the member, and which of theirs.
type Order = (u64, u8, u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shared {
    Kick(u8),
    Gravity(u64),
    Version(u64),
    Gone(u8),
}

/// What the players of one side, or of both, do.
#[derive(Clone, Debug, Default)]
struct Doings {
    present: Vec<(i64, u64, u64)>,
    acts: Vec<(Order, Act)>,
    shared: Vec<(u64, Shared)>,
}

impl Doings {
    fn with(&self, other: &Doings) -> Doings {
        let mut all = Doings {
            present: [&self.present[..], &other.present].concat(),
            acts: [&self.acts[..], &other.acts].concat(),
            shared: [&self.shared[..], &other.shared].concat(),
        };
        all.acts.sort_by_key(|a| a.0);
        all.shared.sort_by_key(|s| s.0);
        all
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct State {
    things: BTreeMap<u64, Thing>,
    waits: BTreeMap<i64, Vec<(Order, Waits)>>,
}

const CELLS: i64 = 9;
const END: u64 = 40;
/// How many frames a cell in which time stood is caught up by at most.
const CATCH_UP: u64 = 3;
/// The one who may have only so many things.
const GUEST: u8 = 1;
const LIMIT: usize = 2;
const SCRIPT: [u8; 32] = [7; 32];

struct Run {
    /// The state at the start of each frame.
    states: Vec<State>,
    noted: Noted,
}

struct World {
    s: State,
    /// Up to when time ran in a cell.
    ran: BTreeMap<i64, u64>,
    gravity: u64,
    version: u64,
    kicked: BTreeSet<u8>,
    noted: Noted,
    /// What changed in this frame, and between which places.
    touched: BTreeMap<u64, (i64, i64)>,
    /// The cell in which something new came to lie in this frame.
    placed: BTreeMap<u64, i64>,
}

fn cell_of(x: i64) -> i64 {
    x.div_euclid(WIDE)
}

fn mix(a: u64, b: u64) -> u64 {
    (a.rotate_left(23) ^ b).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(17)
}

fn hash_of(what: &impl std::fmt::Debug) -> Hash {
    let mut h = Hasher::new("sorted cells test");
    h.write(format!("{what:?}").as_bytes());
    h.finish()
}

impl World {
    fn happened(&mut self, c: i64, f: u64, what: &impl std::fmt::Debug) {
        self.noted.happened.push((cell(c), Frame(f), hash_of(what)));
    }

    fn wait(&mut self, c: i64, f: u64, order: Order, what: Waits) {
        if !matches!(what, Waits::Gone(_)) {
            self.happened(c, f, &(order, what));
        }
        self.s.waits.entry(c).or_default().push((order, what));
    }

    fn put(&mut self, id: u64, t: Option<Thing>) {
        let was = self.s.things.remove(&id);
        if let (None, Some(t)) = (was, t) {
            self.placed.entry(id).or_insert(cell_of(t.x));
        }
        for x in [was, t].into_iter().flatten().map(|t| t.x) {
            let at = self.touched.entry(id).or_insert((x, x));
            *at = (at.0.min(x), at.1.max(x));
        }
        if let Some(t) = t {
            self.s.things.insert(id, t);
        }
    }

    fn remove_made_by(&mut self, m: u8, cells: &BTreeSet<i64>) {
        let gone: Vec<u64> =
            self.s.things.iter().filter(|(_, t)| t.maker == m && cells.contains(&cell_of(t.x))).map(|t| *t.0).collect();
        gone.into_iter().for_each(|id| self.put(id, None));
    }

    fn count(&self, m: u8) -> usize {
        let waiting = self.s.waits.values().flatten().filter(|w| match w.1 {
            Waits::Comes(_, t) | Waits::Act(Act::Place(_, t)) => t.maker == m,
            _ => false,
        });
        self.s.things.values().filter(|t| t.maker == m).count() + waiting.count()
    }

    /// Each heap, by the cells its halves lie in.
    fn heaps(&self) -> Vec<[i64; 2]> {
        let t = &self.s.things;
        let of = |h: &Thing| match h.kind {
            Kind::Half(o) => Some([cell_of(h.x), cell_of(t.get(&o)?.x)]),
            _ => None,
        };
        t.values().filter_map(of).collect()
    }

    /// `cells` with the whole of each heap that has a half there.
    fn with_heaps(&self, mut cells: BTreeSet<i64>) -> BTreeSet<i64> {
        let heaps = self.heaps();
        loop {
            let before = cells.len();
            for h in &heaps {
                if h.iter().any(|c| cells.contains(c)) {
                    cells.extend(*h);
                }
            }
            if cells.len() == before {
                return cells;
            }
        }
    }

    fn act(&mut self, act: Act) {
        match act {
            Act::Place(id, thing) => self.put(id, Some(thing)),
            Act::Push(id, by) => {
                let Some(&t) = self.s.things.get(&id) else { return };
                match t.kind {
                    Kind::Ball => self.put(id, Some(Thing { v: by, ..t })),
                    Kind::Half(other) => {
                        let mem = mix(t.mem, by as u64);
                        self.put(id, Some(Thing { mem, ..t }));
                        if let Some(&o) = self.s.things.get(&other) {
                            self.put(other, Some(Thing { mem, ..o }));
                        }
                    }
                    _ => {}
                }
            }
            Act::Delete(id) => {
                let was = self.s.things.get(&id).copied();
                self.put(id, None);
                if let Some(Thing { kind: Kind::Half(other), .. }) = was {
                    self.put(other, None);
                }
            }
        }
    }

    /// One step of what lies in `cells`, from the places everything has at its start.
    fn step(&mut self, f: u64, cells: &BTreeSet<i64>, running: &BTreeSet<i64>) {
        let was = self.s.things.clone();
        let one = span(f, f + 1);
        for (&id, t) in was.iter().filter(|(_, t)| cells.contains(&cell_of(t.x))) {
            let mut now = *t;
            let c = cell(cell_of(t.x));
            match t.kind {
                Kind::Ball if t.v != 0 => {
                    self.noted.moving.push((c, one));
                    now.mem = mix(t.mem, self.gravity);
                    let to = t.x + t.v;
                    if was.iter().any(|(o, other)| *o != id && (other.x - to).abs() < 2) {
                        now.v = -t.v;
                    } else {
                        now.x = to;
                    }
                }
                Kind::Wall | Kind::Ball => {}
                Kind::Half(_) => now.mem = mix(t.mem, 1),
                Kind::Reads(of) => {
                    let of_it = was.get(&of).map_or(5, |o| mix(o.x as u64, o.mem));
                    now.mem = mix(mix(t.mem, of_it), self.version);
                    self.noted.reads.push((c, oid(of), one));
                    self.noted.scripts.push((c, SCRIPT, one));
                }
                Kind::Searches(lo, hi) => {
                    let found = was.iter().filter(|(o, other)| **o != id && (lo..=hi).contains(&other.x));
                    now.mem = found.fold(mix(t.mem, self.version), |m, (o, other)| mix(mix(m, *o), other.x as u64));
                    self.noted.searched.push((c, pos(lo), pos(hi), one));
                    self.noted.scripts.push((c, SCRIPT, one));
                }
            }
            if now == *t {
                continue;
            }
            let (from, to) = (cell_of(t.x), cell_of(now.x));
            if from != to && !running.contains(&to) {
                // Time stands there: it waits at the border.
                self.put(id, None);
                self.wait(to, f, (f, 255, id), Waits::Comes(id, now));
            } else {
                if from != to {
                    self.happened(to, f, &(id, now));
                }
                self.put(id, Some(now));
            }
        }
    }

    /// Where time starts again: what waited, in its order, and then what is caught up.
    fn wake(&mut self, f: u64, running: &BTreeSet<i64>) {
        let mut woken: BTreeSet<i64> =
            running.iter().copied().filter(|c| self.ran.get(c).is_none_or(|r| *r < f)).collect();
        while let Some(c) = woken.first().copied() {
            let group = self.with_heaps([c].into());
            let mut waited: Vec<(Order, Waits)> =
                group.iter().flat_map(|c| self.s.waits.remove(c).unwrap_or_default()).collect();
            waited.sort_by_key(|(order, _)| *order);
            for (_, what) in waited {
                match what {
                    Waits::Comes(id, t) => self.put(id, Some(t)),
                    Waits::Act(a) => self.act(a),
                    Waits::Gone(m) => self.remove_made_by(m, &group),
                }
            }
            let stood = f - self.ran.get(&c).copied().unwrap_or(0);
            for _ in 0..stood.min(CATCH_UP) {
                self.step(f, &group, running);
            }
            woken.retain(|c| !group.contains(c));
        }
    }

    fn share(&mut self, f: u64, what: Shared, running: &BTreeSet<i64>) {
        let common = match what {
            Shared::Kick(m) => {
                self.kicked.insert(m);
                Common::Of(key(m))
            }
            Shared::Gravity(g) => {
                self.gravity = g;
                Common::Moving
            }
            Shared::Version(v) => {
                self.version = v;
                Common::Script(SCRIPT)
            }
            Shared::Gone(m) => {
                self.noted.counts.push((key(m), Frame(f)));
                self.remove_made_by(m, running);
                for c in (0..CELLS).filter(|c| !running.contains(c)) {
                    self.wait(c, f, (f, 0, 0), Waits::Gone(m));
                }
                Common::MadeBy(key(m))
            }
        };
        self.noted.common.push((common, Frame(f)));
    }

    /// Judges an act now, wherever it goes, and does it, if time runs there.
    fn judge(&mut self, order: Order, act: Act, running: &BTreeSet<i64>) {
        let (f, m, _) = order;
        if let Act::Push(id, _) | Act::Delete(id) = act {
            self.noted.aimed.push((oid(id), Frame(f), hash_of(&(order, act))));
        }
        let (maker, x) = match act {
            Act::Place(_, t) => (t.maker, t.x),
            Act::Push(id, _) | Act::Delete(id) => match self.s.things.get(&id) {
                Some(t) => (t.maker, t.x),
                None => return,
            },
        };
        let c = cell_of(x);
        self.noted.acted.push((cell(c), key(m), span(f, f + 1)));
        let mut good = !self.kicked.contains(&m);
        if matches!(act, Act::Place(..)) && maker == GUEST {
            self.noted.counted.push((cell(c), key(GUEST), Frame(f)));
            good &= self.count(GUEST) < LIMIT;
        }
        if !good {
            return;
        }
        if !matches!(act, Act::Push(..)) {
            self.noted.counts.push((key(maker), Frame(f)));
        }
        if running.contains(&c) {
            self.happened(c, f, &(order, act));
            self.act(act);
        } else {
            self.wait(c, f, order, Waits::Act(act));
        }
    }

    /// Who made what, and where it lies or waits: for this frame and the start of the next.
    fn note_made(&mut self, f: u64) {
        let waits = self.s.waits.iter().flat_map(|(c, l)| l.iter().map(move |(_, what)| (*c, *what)));
        let waits = waits.filter_map(|(c, what)| match what {
            Waits::Comes(_, t) | Waits::Act(Act::Place(_, t)) => Some((c, t.maker)),
            _ => None,
        });
        let made: BTreeSet<(i64, u8)> = self.s.things.values().map(|t| (cell_of(t.x), t.maker)).chain(waits).collect();
        self.noted.made.extend(made.into_iter().map(|(c, m)| (cell(c), key(m), span(f, f + 2))));
    }
}

fn run(start: &State, ran: &BTreeMap<i64, u64>, d: &Doings) -> Run {
    let mut w = World {
        s: start.clone(),
        ran: ran.clone(),
        gravity: 1,
        version: 1,
        kicked: BTreeSet::new(),
        noted: Noted::default(),
        touched: BTreeMap::new(),
        placed: BTreeMap::new(),
    };
    let mut states = vec![w.s.clone()];
    for f in 0..END {
        let here: BTreeSet<i64> = d.present.iter().filter(|p| p.1 <= f && f < p.2).map(|p| p.0).collect();
        w.noted.present.extend(here.iter().map(|&c| (cell(c), span(f, f + 1))));
        let heaps: BTreeSet<[i64; 2]> = w.heaps().into_iter().filter(|h| h[0] < h[1]).collect();
        w.noted.groups.extend(heaps.into_iter().map(|h| (h.map(cell).to_vec(), span(f, f + 1))));
        let running = w.with_heaps(here);
        d.shared.iter().filter(|s| s.0 == f).for_each(|s| w.share(f, s.1, &running));
        w.wake(f, &running);
        d.acts.iter().filter(|a| a.0.0 == f).for_each(|&(order, act)| w.judge(order, act, &running));
        w.step(f, &running, &running);
        running.iter().for_each(|c| _ = w.ran.insert(*c, f + 1));
        let touched = std::mem::take(&mut w.touched);
        let touched_ids: Vec<u64> = touched.keys().copied().collect();
        let changed =
            touched.into_iter().map(|(id, (lo, hi))| Change { id: oid(id), from: Frame(f), lo: pos(lo), hi: pos(hi) });
        w.noted.changed.extend(changed);
        for id in touched_ids {
            if let Some(t) = states.last().and_then(|s: &State| s.things.get(&id)) {
                w.noted.lay_first.entry(oid(id)).or_insert((Frame(f), cell(cell_of(t.x))));
            }
            let now = w.s.things.get(&id).map(|t| cell(cell_of(t.x)));
            // Also one placed and pushed on in the same frame: every cell it lay in.
            let lay = w.noted.lay.entry(oid(id)).or_default();
            lay.extend(w.placed.get(&id).map(|c| (Frame(f), Some(cell(*c)))));
            lay.push((Frame(f), now));
        }
        w.placed.clear();
        w.note_made(f);
        states.push(w.s.clone());
    }
    for c in 0..CELLS {
        let happened: Vec<_> = w.noted.happened.iter().filter(|h| h.0 == cell(c)).collect();
        let is = in_cell(&w.s, c);
        let empty = is.0.is_empty() && is.1.is_empty() && happened.is_empty();
        let hash = if empty { Noted::nothing() } else { hash_of(&(is, happened)) };
        w.noted.now.insert(cell(c), hash);
    }
    Run { states, noted: w.noted }
}

type InCell = (Vec<(u64, Thing)>, Vec<(Order, Waits)>);

/// What a cell holds, and what waits beside it, but for what every machine has in the end.
fn in_cell(s: &State, c: i64) -> InCell {
    let things = s.things.iter().filter(|(_, t)| cell_of(t.x) == c).map(|(id, t)| (*id, *t)).collect();
    let mut waits: Vec<_> =
        s.waits.get(&c).into_iter().flatten().filter(|(_, w)| !matches!(w, Waits::Gone(_))).copied().collect();
    waits.sort_by_key(|w| w.0);
    (things, waits)
}

struct Random(u64);

impl Random {
    fn new(seed: u64) -> Random {
        Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }

    fn of<T: Copy>(&mut self, these: &[T]) -> T {
        these[self.below(these.len() as u64) as usize]
    }

    fn place(&mut self) -> i64 {
        self.below((CELLS * WIDE) as u64) as i64
    }

    /// Mostly within a few metres of a border.
    fn near_a_border(&mut self) -> i64 {
        let at = WIDE * (1 + self.below(CELLS as u64 - 1) as i64) + self.below(7) as i64 - 3;
        if self.below(3) == 0 { self.place() } else { at }
    }

    /// An id there is, or one that a player's own thing will have.
    fn id(&mut self) -> u64 {
        if self.below(3) == 0 { 100 * (1 + self.below(2)) + self.below(5) } else { self.below(14) }
    }

    fn thing(&mut self, x: i64, maker: u8) -> Thing {
        let kind = match self.below(8) {
            0 | 1 => Kind::Wall,
            2..=4 => Kind::Ball,
            5 | 6 => Kind::Reads(self.id()),
            _ => {
                let at = self.place();
                Kind::Searches(at, at + 6)
            }
        };
        let v = if kind == Kind::Ball { self.of(&[-2, -1, 0, 1, 2]) } else { 0 };
        Thing { x, v, kind, maker, mem: 0 }
    }
}

/// A world with things close to borders.
fn start(r: &mut Random) -> State {
    let mut s = State::default();
    for id in 0..14 {
        let x = r.near_a_border();
        if s.things.values().all(|t: &Thing| (t.x - x).abs() >= 2) {
            let maker = r.of(&[200, 201]);
            let t = r.thing(x, maker);
            s.things.insert(id, t);
        }
    }
    // A heap over a border, where there's room.
    let x = WIDE * (1 + r.below(CELLS as u64 - 1) as i64) - 2;
    if s.things.values().all(|t| !(x - 1..=x + 4).contains(&t.x)) {
        for (id, x, other) in [(50, x, 51), (51, x + 3, 50)] {
            s.things.insert(id, Thing { x, v: 0, kind: Kind::Half(other), maker: 200, mem: 3 });
        }
    }
    s
}

/// What the only player of side `n` does, and what is common to all that only this side has.
fn doings(r: &mut Random, n: u8) -> Doings {
    let me = 2 + n;
    let mut d = Doings::default();
    for _ in 0..1 + r.below(3) {
        let at = r.below(CELLS as u64) as i64;
        let from = if r.below(2) == 0 { 0 } else { r.below(END) };
        let to = if r.below(2) == 0 { END } else { (from + 1 + r.below(END)).min(END) };
        d.present.extend((at..(at + 1 + r.below(2) as i64).min(CELLS)).map(|c| (c, from, to)));
    }
    let mut placed = 100 * (1 + u64::from(n));
    for seq in 0..r.below(7) {
        let f = r.below(END);
        // Mostly where they are.
        let here: Vec<i64> = d.present.iter().filter(|p| p.1 <= f && f < p.2).map(|p| p.0).collect();
        let act = match r.below(6) {
            0..=2 => {
                let c = if here.is_empty() || r.below(5) == 0 { r.below(CELLS as u64) as i64 } else { r.of(&here) };
                let at =
                    if r.below(2) == 0 { r.of(&[0, 1, 2, WIDE - 1, WIDE - 2]) } else { r.below(WIDE as u64) as i64 };
                let maker = r.of(&[GUEST, me]);
                placed += 1;
                Act::Place(placed - 1, r.thing(c * WIDE + at, maker))
            }
            3 | 4 => {
                let id = r.id();
                Act::Push(r.of(&[id, id, 50, 51]), r.of(&[-2, -1, 1, 2]))
            }
            _ => Act::Delete(r.id()),
        };
        d.acts.push(((f, me, seq), act));
    }
    d.acts.sort_by_key(|a| a.0);
    if r.below(3) == 0 {
        let what = match r.below(4) {
            0 => Shared::Kick(r.of(&[2, 3])),
            1 => Shared::Gravity(9 + u64::from(n)),
            2 => Shared::Version(9 + u64::from(n)),
            _ => Shared::Gone(r.of(&[GUEST, 200, 201, 2, 3])),
        };
        d.shared.push((r.below(END), what));
    }
    d
}

#[derive(Debug, Default)]
struct Tally {
    same: u32,
    one: u32,
    /// Cells in which time stood on both sides and something came in on each, worked out again.
    threw: u32,
    again: u32,
    /// Worked out again, though one side had it right.
    needless: u32,
    /// Cells that came out otherwise because of one that is worked out again.
    grown: u32,
    /// Of those, by something that was only passing through, and by a cell from the other side alone.
    through: u32,
    across: u32,
    /// Empty cells that only a box names.
    unnamed: usize,
    wrong: Vec<String>,
}

/// How a cell comes along with one that is worked out again, where the two don't show it next to each other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    /// Something came out of it that had only lain there for a moment.
    Through,
    /// The one is from the one side, the other from the other.
    Across,
}

/// What is left out: of the sorting, or of what this test allows for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Left {
    Rule(Rule),
    Way(Way),
}

/// Everything that is in a state, there or on its way, with the cell it is in.
fn all_in(s: &State) -> Vec<(u64, i64, Thing)> {
    let waits = s.waits.iter().flat_map(|(c, l)| l.iter().map(move |(_, what)| (*c, *what)));
    let waits = waits.filter_map(|(c, what)| match what {
        Waits::Comes(id, t) | Waits::Act(Act::Place(id, t)) => Some((id, c, t)),
        _ => None,
    });
    s.things.iter().map(|(id, t)| (*id, cell_of(t.x), *t)).chain(waits).collect()
}

/// The same with where they were in boxes, and no empty cell in one of them named.
fn in_boxes(n: &Noted) -> Noted {
    let mut out = Noted { boxes: n.present.iter().copied().collect(), present: Vec::new(), ..n.clone() };
    let nothing = Noted::nothing();
    out.now.retain(|c, h| *h != nothing || !out.boxes.holds(c));
    out
}

/// What comes of the notes of these two is the same with each cell named, and with where they were in boxes: also if one of them was everywhere up to some frame, or from one on, and had a range before or after. But
/// for the empty cells that nobody names then. How many those are.
fn the_same_in_boxes(seed: u64, noted: [&Noted; 2]) -> usize {
    let mut r = Random::new(seed ^ 0xb0b0);
    let mid = Frame(1 + r.below(END - 1));
    // A side is everywhere for a part of the time, and what it was in besides counts for the rest.
    let every = |n: &Noted, span: Span| {
        let rest = Span::new(if span.from == mid { Frame(0) } else { mid }, (span.from == mid).then_some(mid));
        let present = n.present.iter().filter_map(|(c, s)| Some((*c, s.within(&rest)?))).collect();
        Noted { everywhere: vec![span], present, ..n.clone() }
    };
    let [a, b] = noted;
    let first = every(a, Span::new(Frame(0), Some(mid)));
    let then = every(b, Span::new(mid, None));
    let mut unnamed = 0;
    for (a, b) in [(a, b), (&first, b), (a, &then), (&first, &then)] {
        let boxed = [in_boxes(a), in_boxes(b)];
        let of = |a: &Noted, b: &Noted| -> BTreeMap<CellKey, Verdict> {
            sort(Frame(0), STRIP, [a, b]).into_iter().filter(|(_, v)| *v != Verdict::Same).collect()
        };
        assert_eq!(of(&boxed[0], &boxed[1]), of(a, b), "seed {seed}, {mid:?}");
        assert_eq!(of(&boxed[0], b), of(a, b), "seed {seed}, {mid:?}: only the one in boxes");
        assert_eq!(of(a, &boxed[1]), of(a, b), "seed {seed}, {mid:?}: only the other one");
        unnamed += boxed.iter().zip([a, b]).map(|(less, all)| all.now.len() - less.now.len()).sum::<usize>();
    }
    unnamed
}

/// One random world: what the sorting says of each cell against the machine that has everything. A cell may still come to
/// something else because of one that is worked out again: whoever steps that one sees it.
fn check(seed: u64, without: Option<Left>, tally: &mut Tally) {
    let mut r = Random::new(seed);
    let begin = start(&mut r);
    let sides = [doings(&mut r, 0), doings(&mut r, 1)];
    let all = sides[0].with(&sides[1]);
    // Time ran up to the parting where somebody was at it.
    let probe = World {
        s: begin.clone(),
        ran: BTreeMap::new(),
        gravity: 1,
        version: 1,
        kicked: BTreeSet::new(),
        noted: Noted::default(),
        touched: BTreeMap::new(),
        placed: BTreeMap::new(),
    };
    let ran = probe.with_heaps(all.present.iter().filter(|p| p.1 == 0).map(|p| p.0).collect());
    let ran: BTreeMap<i64, u64> = ran.into_iter().map(|c| (c, 0)).collect();
    let truth = run(&begin, &ran, &all);
    let runs = sides.map(|d| run(&begin, &ran, &d));
    let rule = match without {
        Some(Left::Rule(r)) => Some(r),
        _ => None,
    };
    let sorted = sort_without(rule, Frame(0), STRIP, [&runs[0].noted, &runs[1].noted]);
    // Each fourth world: it is sorted twelve times for this.
    if without.is_none() && seed.is_multiple_of(4) {
        tally.unnamed += the_same_in_boxes(seed, [&runs[0].noted, &runs[1].noted]);
    }
    let verdict = |c: i64| sorted.get(&cell(c)).copied();
    let last = END as usize;
    for c in 0..CELLS {
        match verdict(c) {
            None | Some(Verdict::Same) => tally.same += 1,
            Some(Verdict::From(_)) => tally.one += 1,
            Some(Verdict::Again { .. }) => {
                tally.again += 1;
                let threw = |r: &Run| {
                    let ran = (r.noted.present.iter().any(|p| p.0 == cell(c)))
                        || r.noted.groups.iter().any(|g| g.0.contains(&cell(c)));
                    !ran && r.noted.happened.iter().any(|h| h.0 == cell(c))
                };
                tally.threw += u32::from(runs.iter().all(threw));
                let right = |r: &Run| (0..=last).all(|f| in_cell(&r.states[f], c) == in_cell(&truth.states[f], c));
                tally.needless += u32::from(runs.iter().any(right));
            }
        }
    }
    // Up to the start of which frame a side has to have the cell right.
    let until = |x: usize, c: i64| match verdict(c) {
        None | Some(Verdict::Same) => Some(last),
        Some(Verdict::From(who)) => (who as usize == x).then_some(last),
        Some(Verdict::Again { from, .. }) => Some(from.0 as usize),
    };
    let differs = |x: usize, f: usize, c: i64| in_cell(&runs[x].states[f], c) != in_cell(&truth.states[f], c);
    // Whoever takes a cell over goes by the side it's from.
    let of = |x: usize, c: i64| if let Some(Verdict::From(who)) = verdict(c) { who as usize } else { x };
    // What came along, the same for both sides: a cell from the one can lead to a cell from the other.
    let across = without != Some(Left::Way(Way::Across));
    let mut grown: [BTreeSet<i64>; 2] = Default::default();
    for f in 1..=last {
        let again = |d: i64| matches!(verdict(d), Some(Verdict::Again { from, .. }) if from.0 < f as u64);
        let mut known = [0, 1].map(|x| -> BTreeSet<i64> {
            (0..CELLS)
                .filter(|&d| (grown[x].contains(&d) || again(d)) && (f - 1..=f).any(|f| differs(of(x, d), f, d)))
                .collect()
        });
        // One leads to the next within a frame too: an act that goes elsewhere.
        let mut open: Vec<(usize, i64)> = (0..2)
            .flat_map(|x| (0..CELLS).map(move |c| (x, c)))
            .filter(|&(x, c)| !grown[x].contains(&c) && differs(x, f, c) && until(x, c).is_some_and(|until| f <= until))
            .collect();
        // What came out of a cell that is worked out again comes otherwise, though nothing may show there, neither before nor
        // after: it only lay there, or waited, or was placed there, and went on within the frame.
        let came = |x: usize, c: i64| {
            let ends = [&runs[x].states[f], &truth.states[f]];
            let starts = [&runs[x].states[f - 1], &truth.states[f - 1]];
            let ids: BTreeSet<u64> = ends.iter().flat_map(|s| all_in(s)).filter(|t| t.1 == c).map(|t| t.0).collect();
            let of = |s: &State, id: u64| all_in(s).into_iter().find(|t| t.0 == id && t.1 == c);
            let placed = all.acts.iter().filter(|a| a.0.0 + 1 == f as u64).filter_map(|(_, act)| match act {
                Act::Place(id, t) => Some((*id, cell_of(t.x))),
                _ => None,
            });
            let lay: Vec<(u64, i64)> =
                starts.iter().flat_map(|s| all_in(s)).map(|t| (t.0, t.1)).chain(placed).collect();
            ids.into_iter()
                .filter(|id| of(ends[0], *id) != of(ends[1], *id))
                .any(|id| lay.iter().any(|&(o, d)| o == id && d != c && (again(d) || grown[x].contains(&d))))
        };
        let through: BTreeSet<(usize, i64)> = match without {
            Some(Left::Way(Way::Through)) => BTreeSet::new(),
            _ => open.iter().copied().filter(|&(x, c)| came(x, c)).collect(),
        };
        let by = |x: usize, c: i64| {
            let side = &runs[x];
            went_by([&side.states[f - 1], &truth.states[f - 1], &side.states[f], &truth.states[f]], &all, f, c)
        };
        while let Some(n) =
            open.iter().position(|&(x, c)| !by(x, c).is_disjoint(&known[x]) || through.contains(&(x, c)))
        {
            let (x, c) = open.remove(n);
            let from: BTreeSet<i64> = by(x, c).intersection(&known[x]).copied().collect();
            tally.through += u32::from(from.is_empty());
            tally.across += u32::from(!from.is_empty() && from.iter().all(|d| of(x, *d) != x));
            for y in (0..2).filter(|&y| y == x || across) {
                grown[y].insert(c);
                known[y].insert(c);
                open.retain(|o| *o != (y, c));
            }
        }
        if let Some(&(x, c)) = open.first() {
            let around = |c: i64| {
                let had = |r: &Run| (f - 1..=f).map(|f| in_cell(&r.states[f], c)).collect::<Vec<_>>();
                format!(
                    "\n  cell {c}, {:?}: A {:?}\n    B {:?}\n    right {:?}",
                    verdict(c),
                    had(&runs[0]),
                    had(&runs[1]),
                    had(&truth)
                )
            };
            tally.wrong.push(format!(
                "seed {seed}, side {x}, frame {f}, cell {c}, came along so far {grown:?}:{}",
                (c - 1..=c + 1).map(around).collect::<String>()
            ));
            return;
        }
    }
    tally.grown += (&grown[0] | &grown[1]).len() as u32;
}

/// The cells that what happened in `c` in the frame before the start of `f` may hang on, by two histories' states around it.
fn went_by(states: [&State; 4], all: &Doings, f: usize, c: i64) -> BTreeSet<i64> {
    let mut out: BTreeSet<i64> = [c - 1, c + 1].into();
    let at = |id: u64| states.into_iter().filter_map(move |s| s.things.get(&id)).map(|t| cell_of(t.x));
    for t in states.iter().flat_map(|s| s.things.values()).filter(|t| cell_of(t.x) == c) {
        match t.kind {
            Kind::Reads(id) => out.extend(at(id)),
            Kind::Searches(lo, hi) => out.extend(cell_of(lo)..=cell_of(hi)),
            _ => {}
        }
    }
    // An act went somewhere else, or was judged otherwise: by where its thing was, and how many there were.
    for (_, act) in all.acts.iter().filter(|a| a.0.0 + 1 == f as u64) {
        match act {
            // Unless its thing lay in the same place in both: then this cell had to be marked itself.
            Act::Push(id, _) | Act::Delete(id) => {
                let lay = [states[0], states[1]].map(|s| s.things.get(id).map(|t| cell_of(t.x)));
                if lay[0] != lay[1] {
                    out.extend(at(*id));
                }
            }
            Act::Place(_, t) if t.maker == GUEST => {
                let of = |s: &State| -> BTreeSet<(u64, i64)> {
                    s.things.iter().filter(|(_, t)| t.maker == GUEST).map(|(id, t)| (*id, cell_of(t.x))).collect()
                };
                for (a, b) in [(states[0], states[1]), (states[2], states[3])] {
                    out.extend(of(a).symmetric_difference(&of(b)).map(|x| x.1));
                }
            }
            Act::Place(..) => {}
        }
    }
    out.remove(&c);
    out
}

const WORLDS: u64 = 3_000;

#[test]
fn in_random_worlds_what_is_taken_over_is_right() {
    let mut tally = Tally::default();
    for seed in 1..=WORLDS {
        check(seed, None, &mut tally);
    }
    let Tally { same, one, threw, again, needless, grown, through, across, unnamed, wrong } = &tally;
    println!(
        "{same} the same, {one} from one side, {again} again, {needless} of those needlessly, {threw} where time stood on both \
         sides; {grown} came along, {through} by what only passed through and {across} from the other side alone; {unnamed} empty          cells only in boxes; {} worlds wrong",
        wrong.len()
    );
    wrong.iter().filter_map(|w| w.lines().next()).for_each(|w| println!("{w}"));
    assert!(wrong.is_empty(), "{} of {WORLDS} worlds, the first: {}", wrong.len(), wrong[0]);
    assert!(*same > 1_000 && *one > 1_000 && *threw > 20 && *again > 1_000 && *unnamed > 1_000);
}

/// Each rule left out: some cell is then taken over wrongly, or started again too late.
#[test]
fn without_any_one_rule_a_cell_comes_out_wrong() {
    let rules = [
        Rule::Groups,
        Rule::Aimed,
        Rule::Strip,
        Rule::Reads,
        Rule::Searches,
        Rule::Counts,
        Rule::Common,
        Rule::Presence,
        Rule::Waiting,
        Rule::Left,
    ];
    for rule in rules {
        let mut tally = Tally::default();
        let first = (1..=WORLDS).find(|&seed| {
            check(seed, Some(Left::Rule(rule)), &mut tally);
            !tally.wrong.is_empty()
        });
        println!("without {rule:?}: {:?}", tally.wrong.first());
        assert!(first.is_some(), "without {rule:?} nothing went wrong");
    }
}

/// The same worlds with one of the test's own allowances left out: it then calls a cell wrong that only came along.
#[test]
fn without_either_way_of_coming_along_a_right_cell_is_called_wrong() {
    for way in [Way::Through, Way::Across] {
        let mut tally = Tally::default();
        (1..=WORLDS).for_each(|seed| check(seed, Some(Left::Way(way)), &mut tally));
        println!("without {way:?}: {} worlds, {:?}", tally.wrong.len(), tally.wrong.first());
        assert!(!tally.wrong.is_empty(), "without {way:?} nothing was called wrong");
    }
}
