//! (Regions, step 4) What a machine writes down of its own history while somebody can't be heard, so that both can be brought
//! together when they are back: which cells have to be worked out again, and what of the rest that touches ([`super::again`]).
//!
//! **Of each frame:** where everything looked that moved, and where it lay if it was made, removed, moved by an action or
//! changed at rest; what went from one cell into another; of each action what its verdict read, what it wrote, and in which
//! cells; where something was awake, and which cells one group had in common; and who was where.
//!
//! **It begins where somebody falls silent** ([`super::silent`]): the frames from the last one that all had are stepped again
//! then anyway. From there on the states are kept as well, further and further apart. It ends once both are together again
//! ([`ReplicaImpl::together`]). What the sorting takes of all that is in [`super::noted`].
//!
//! **It may name more than there was, never less.** So older frames are put together ([`Notes::fold`]): a thing has one box
//! for several of them, as long as that isn't much larger than the box of one. What comes of the notes doesn't hang on
//! that, only how much is worked out for nothing.
//!
//! It costs what moves and what is done, and nothing while it is off. It is no state.

use pe_core::coords::CellKey;
use pe_seams::noted::Made;
use pe_seams::presence::Presences;
use pe_seams::{Class, Hasher};
use pe_world::World;
use pe_world::components::RigidBody;
use pe_world::components::ids::BODY_STATE;
use pe_world::guests::{Change, Counted, Place};
use pe_world::here::about;
use pe_world::script::{AssetId, ScriptTouch};

use super::boxes::Boxes;
use super::*;
use crate::world::Effects;

/// A box in metres from the world's origin, as the physics has it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub lo: [f64; 3],
    pub hi: [f64; 3],
}

impl Area {
    pub fn of(b: &pe_physics::Bounds) -> Area {
        Area { lo: b.lower.map(f64::from), hi: b.upper.map(f64::from) }
    }

    /// Where `body` lies with all its shapes. A little more than that: it goes by a ball around each. `None` without one.
    pub fn of_body(w: &World, origin: Pos, body: ObjectId) -> Option<Area> {
        let balls = w.bounds(body).into_iter().map(|(at, r)| {
            let at = (at - origin).0;
            Area { lo: at.map(|v| v - r), hi: at.map(|v| v + r) }
        });
        balls.reduce(Area::with)
    }

    /// Whether all of `o` is in it.
    pub fn has(&self, o: &Area) -> bool {
        (0..3).all(|i| self.lo[i] <= o.lo[i] && o.hi[i] <= self.hi[i])
    }

    /// Whether the two meet; touching counts.
    pub fn meets(&self, o: &Area) -> bool {
        (0..3).all(|i| self.lo[i] <= o.hi[i] && o.lo[i] <= self.hi[i])
    }

    /// The smallest box with both in it.
    pub fn with(self, o: Area) -> Area {
        let of = |f: fn(f64, f64) -> f64, a: [f64; 3], b: [f64; 3]| std::array::from_fn(|i| f(a[i], b[i]));
        Area { lo: of(f64::min, self.lo, o.lo), hi: of(f64::max, self.hi, o.hi) }
    }

    pub fn grown(self, by: f64) -> Area {
        Area { lo: self.lo.map(|v| v - by), hi: self.hi.map(|v| v + by) }
    }

    /// Its corners. `None` past the end of the space.
    pub fn corners(&self, origin: Pos) -> Option<(Pos, Pos)> {
        let at = |c: [f64; 3]| origin.checked_add(Offset(c)).ok();
        Some((at(self.lo)?, at(self.hi)?))
    }

    fn widest(&self) -> f64 {
        (0..3).map(|i| self.hi[i] - self.lo[i]).fold(0.0, f64::max)
    }
}

/// Where a body looked or lay, from one frame up to another one, that itself with it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Trail {
    pub id: ObjectId,
    pub from: Frame,
    pub to: Frame,
    pub area: Area,
    /// It was made, removed or changed, or moved otherwise than by the physics.
    pub changed: bool,
}

/// A thing whose cell is another one after a frame than before it, or that came or went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Went {
    pub id: ObjectId,
    pub was: Option<CellKey>,
    pub is: Option<CellKey>,
    /// What it was after the frame, to the bit.
    pub what: Hash,
}

/// What went on in a frame without anybody doing anything. Mostly it is as in the frame before.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Awake {
    /// Where something was awake.
    pub cells: BTreeSet<CellKey>,
    /// The cells that one group lay in, each time there were several.
    pub groups: BTreeSet<Vec<CellKey>>,
    /// Where which script ran.
    pub ran: BTreeSet<(CellKey, AssetId)>,
    /// What a script there read of an object elsewhere.
    pub read: BTreeSet<(CellKey, ObjectId)>,
    /// Where a script ran that may read or search anything.
    pub looked: BTreeSet<CellKey>,
}

/// Something came to be, or is no more, so whoever made it has more or less in the world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Count {
    pub who: MemberKey,
    /// The cell it was made in. `None` for something that is gone, or lies nowhere.
    pub made_in: Option<CellKey>,
}

/// An action as a step applied it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Act {
    pub entry: EntryRef,
    pub author: MemberKey,
    /// It may count anywhere: it isn't about things that lie somewhere.
    pub common: bool,
    /// What it was meant for, there or not.
    pub names: Vec<ObjectId>,
    /// The objects whose rows its verdict went by.
    pub reads: Vec<ObjectId>,
    /// Those it made, removed, wrote or pushed.
    pub did: Vec<ObjectId>,
    /// The cells that these and what it was meant for lay in before the frame or after it.
    pub cells: Vec<CellKey>,
    /// What of it wasn't here, on a machine with a part of the world.
    pub needs: Vec<pe_seams::Needs>,
}

/// What happened in one frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrameNotes {
    /// By object, each once; and once more where it lay before a minute of its place, and after that.
    pub trails: Vec<Trail>,
    pub went: Vec<Went>,
    pub acts: Vec<Act>,
    /// Every object with a row that was written otherwise than by the physics, and all below it, with a body or without.
    pub written: Vec<ObjectId>,
    /// Of these, what no action and no hand wrote but a script: where it lies, and what it is now.
    pub scripted: Vec<(CellKey, Hash)>,
    /// What something hung on in another cell up to this frame and doesn't any more, with the cell it lay in itself.
    pub hung: Vec<(CellKey, ObjectId)>,
    pub counts: Vec<Count>,
    pub awake: Arc<Awake>,
    /// Who was where, by the end of it.
    pub presences: Presences,
    /// The same as it began, if that was otherwise.
    pub were: Option<Presences>,
}

impl FrameNotes {
    /// Whether an action did something to `x`, or it went from one cell to another.
    pub fn names(&self, x: ObjectId) -> bool {
        self.acts.iter().any(|a| a.did.contains(&x)) || self.went.iter().any(|w| w.id == x)
    }
}

/// How much wider than the widest box in it a box over several frames may be, m (@engine-architect).
pub(super) const SLACK: f64 = 2.0;

/// How many frames are put together at most.
const PIECE: u64 = 64;

/// The frames that were written down.
#[derive(Clone, Debug, Default)]
pub struct Notes {
    /// By frame; of an older one no trails, which are in `pieces`.
    frames: BTreeMap<Frame, FrameNotes>,
    /// The trails of [`PIECE`] frames each, by the first of these.
    pieces: BTreeMap<Frame, Vec<Trail>>,
    /// Up to which frame the trails are put together.
    folded: Frame,
    /// Before this frame they may name less than there was.
    whole_from: Frame,
    now: Option<Now>,
    /// What came of the minutes of the places that wake at the next frame to be stepped.
    woke: Option<Woke>,
    /// What came and went of what guests made, in the whole domain, of the frames in which any did: exact, and never put together.
    made: BTreeMap<Frame, Vec<Made>>,
    /// Of that, by thing, what came and went here.
    counted: BTreeMap<Frame, Vec<Counted>>,
}

fn add_new<T: PartialEq>(to: &mut Vec<T>, more: Vec<T>) {
    for x in more {
        if !to.contains(&x) {
            to.push(x);
        }
    }
}

/// What a minute did to what lay in a place, which nobody noted while it ran: it comes in all at once, before the frame begins.
#[derive(Clone, Debug, Default)]
struct Woke {
    at: Frame,
    /// Where each body it moved lay before, and where after.
    areas: Vec<(ObjectId, Area)>,
    /// What it changed, and in which cell that lay before.
    was: BTreeMap<ObjectId, Option<CellKey>>,
    counts: Vec<Count>,
}

/// The frame that is being stepped.
#[derive(Clone, Debug)]
struct Now {
    before: World,
    acts: Vec<Act>,
    looks: Vec<(ObjectId, Area)>,
    scripts: Vec<ScriptTouch>,
    woke: Woke,
}

/// How long after somebody fell silent the states are kept close to each other ([`Close`]).
const CLOSE_S: u64 = 10;

/// Two who don't hear each other any more never say so of the same frame: one of them had the other's last statement, or heard them for a moment longer. What
/// both did is worked out from a state that both have, from after both partings. Usually each keeps the last one from before its own, and then one in ten
/// seconds: whatever both did before that couldn't be worked out at all, and that is where it happens most, as neither has noticed yet (@light-bounce). So in
/// the first ten seconds there is one each half second, at the same frames on every machine.
#[derive(Clone, Debug, Default)]
pub(crate) struct Close {
    every: u64,
    /// One of each so many frames every machine keeps anyway, long after somebody fell silent.
    slot: u64,
    long: u64,
    from: BTreeSet<Frame>,
}

impl Close {
    /// What a re-run keeps of what it passes.
    pub(crate) fn stays(&self, k: Frame) -> bool {
        self.keeps(k) || self.from.first().is_some_and(|a| *a <= k) && k.0.is_multiple_of(self.slot)
    }

    pub(super) fn keeps(&self, k: Frame) -> bool {
        let soon = self.from.range(..=k).next_back().is_some_and(|a| k.0 - a.0 <= self.long);
        soon && k.0.is_multiple_of(self.every)
    }
}

impl Notes {
    /// What happened in frame `f`, but for the trails ([`Self::trails`]).
    pub fn at(&self, f: Frame) -> Option<&FrameNotes> {
        self.frames.get(&f)
    }

    /// The trails that hold in some frame from `from` to `to`, that itself with it. One thing may have several. None if `to` lies before `from`.
    pub fn trails(&self, from: Frame, to: Frame) -> impl Iterator<Item = &Trail> + '_ {
        // A map panics at a range that ends before it begins.
        let (piece, end) = (Frame(from.0 / PIECE * PIECE), to.max(from));
        let old = self.pieces.range(piece..=end).flat_map(|(_, t)| t);
        let new = self.frames.range(from..=end).flat_map(|(_, n)| &n.trails);
        old.chain(new).filter(move |t| from <= to && t.from <= to && t.to >= from)
    }

    /// Those of `trails(k, f)` that aren't in `trails(k, f - 1)`. It costs what moved in the frames around `f`, however far back `k` lies.
    fn trails_from(&self, k: Frame, f: Frame) -> impl Iterator<Item = &Trail> + '_ {
        let begins = Frame(f.0 / PIECE * PIECE);
        // Of a piece that begins here nothing was asked for before.
        let old = self.pieces.get(&begins).into_iter().flatten().filter(move |t| begins == f || t.from == f);
        let new = self.frames.get(&f).into_iter().flat_map(|n| &n.trails);
        old.chain(new).filter(move |t| t.from <= f && t.to >= k)
    }

    /// What happened in each frame from `from` to `to`, that itself with it, but for the trails. Nothing if `to` lies before `from`.
    pub fn frames(&self, from: Frame, to: Frame) -> impl Iterator<Item = (Frame, &FrameNotes)> + '_ {
        self.frames.range(from..=to.max(from)).map(|(f, n)| (*f, n)).filter(move |(f, _)| *f <= to)
    }

    /// Puts the trails of all frames before `f` together, those that are never stepped again. A thing's box goes on as long as
    /// that makes it no more than `slack` metres wider than the widest it is made of. It costs what moved in those frames, and in the
    /// others of the same piece.
    pub fn fold(&mut self, f: Frame, slack: f64) {
        if f <= self.folded {
            return;
        }
        // Where the last trail of each thing is in a piece.
        let mut last: Option<(Frame, BTreeMap<ObjectId, usize>)> = None;
        for (&at, n) in self.frames.range_mut(self.folded..f) {
            let begins = Frame(at.0 / PIECE * PIECE);
            let piece = self.pieces.entry(begins).or_default();
            if n.trails.is_empty() {
                continue;
            }
            let last = match &mut last {
                Some((of, all)) if *of == begins => all,
                other => &mut other.insert((begins, piece.iter().enumerate().map(|(i, t)| (t.id, i)).collect())).1,
            };
            for t in std::mem::take(&mut n.trails) {
                let goes_on = last.get(&t.id).map(|&i| &mut piece[i]).filter(|p| {
                    let wide = p.area.with(t.area);
                    wide.widest() <= p.area.widest().max(t.area.widest()) + slack
                });
                match goes_on {
                    // From the frame before on it lay where it was last. What was taken in may be of later frames than `t`.
                    Some(p) => {
                        (p.from, p.to) = (p.from.min(t.from), p.to.max(t.to));
                        (p.area, p.changed) = (p.area.with(t.area), p.changed | t.changed);
                    }
                    None => {
                        last.insert(t.id, piece.len());
                        piece.push(t);
                    }
                }
            }
        }
        self.folded = f;
    }

    /// The step of `at` changed this in the counts of what guests made. A step made again is noted anew.
    pub(super) fn note_made(&mut self, at: Frame, all: &[Change]) {
        let mut sum: BTreeMap<(MemberKey, [i64; 3]), (i32, i32)> = BTreeMap::new();
        for c in all {
            let n = sum.entry((c.maker, c.cube)).or_default();
            *n = (n.0.saturating_add(c.things), n.1.saturating_add(c.parts));
        }
        let some = sum.into_iter().filter(|(_, n)| *n != (0, 0));
        let of: Vec<Made> =
            some.map(|((maker, cube), (things, parts))| Made { at, maker, cube, things, parts }).collect();
        match of.is_empty() {
            true => drop(self.made.remove(&at)),
            false => drop(self.made.insert(at, of)),
        }
    }

    /// The step of `at` made or removed these things here that guests made.
    pub(super) fn note_counted(&mut self, at: Frame, here: &[Counted]) {
        match here.is_empty() {
            true => drop(self.counted.remove(&at)),
            false => drop(self.counted.insert(at, here.to_vec())),
        }
    }

    pub(super) fn counted_at(&self, at: Frame) -> &[Counted] {
        self.counted.get(&at).map_or(&[], Vec::as_slice)
    }

    /// What came and went of what guests made in the frames from `from` on.
    pub fn made_from(&self, from: Frame) -> impl Iterator<Item = Made> + '_ {
        self.made.range(from..).flat_map(|(_, all)| all).copied()
    }

    /// Forgets everything before `f`.
    pub fn forget_below(&mut self, f: Frame) {
        self.frames = self.frames.split_off(&f);
        self.made = self.made.split_off(&f);
        self.counted = self.counted.split_off(&f);
        self.pieces.retain(|at, _| at.0 + PIECE > f.0);
        self.whole_from = self.whole_from.max(f);
    }

    /// The frames from `from` to `to`, that not with it, as a copy stepped them beside the live line.
    pub(super) fn replace(&mut self, from: Frame, to: Frame, by: &Notes) {
        let after = self.frames.split_off(&to);
        let _ = self.frames.split_off(&from);
        self.frames.extend(by.frames.range(from..to).map(|(f, n)| (*f, n.clone())));
        self.frames.extend(after);
        let after = self.made.split_off(&to);
        let _ = self.made.split_off(&from);
        self.made.extend(by.made.range(from..to).map(|(f, all)| (*f, all.clone())));
        self.made.extend(after);
        let after = self.counted.split_off(&to);
        let _ = self.counted.split_off(&from);
        self.counted.extend(by.counted.range(from..to).map(|(f, all)| (*f, all.clone())));
        self.counted.extend(after);
        // What was put together already stays: it names more than there was.
        self.folded = self.folded.min(from);
        if by.whole_from <= from && self.whole_from <= to {
            self.whole_from = self.whole_from.min(from);
        }
    }

    /// Of the frames from `from` to `to`, that itself with it, what is about `things`, or about something in the cells that `lies` holds
    /// for: for another machine ([`super::past`]).
    pub(super) fn part(
        &self,
        from: Frame,
        to: Frame,
        things: &BTreeSet<ObjectId>,
        lies: impl Fn(&CellKey) -> bool,
    ) -> Notes {
        let of = |x: &ObjectId| things.contains(x);
        let mut frames: BTreeMap<Frame, FrameNotes> = BTreeMap::new();
        for (f, n) in self.frames(from, to) {
            let went = |w: &&Went| of(&w.id) || w.was.iter().chain(&w.is).any(&lies);
            let act = |a: &&Act| {
                let about = a.did.iter().chain(&a.names).chain(&a.reads).any(of);
                about || a.common || !a.needs.is_empty() || a.cells.iter().any(&lies)
            };
            let one = FrameNotes {
                went: n.went.iter().filter(went).copied().collect(),
                acts: n.acts.iter().filter(act).cloned().collect(),
                written: n.written.iter().filter(|x| of(x)).copied().collect(),
                ..FrameNotes::default()
            };
            if one != FrameNotes::default() {
                frames.insert(f, one);
            }
        }
        let trails = self.trails(from, to).filter(|t| of(&t.id)).copied().collect();
        Notes::of(from, to, trails, frames.into_iter().collect())
    }

    /// What [`Self::part`] made, from its `trails` and the rest of its `frames`.
    pub(super) fn of(from: Frame, to: Frame, trails: Vec<Trail>, frames: Vec<(Frame, FrameNotes)>) -> Notes {
        let mut pieces: BTreeMap<Frame, Vec<Trail>> = BTreeMap::new();
        for t in trails {
            pieces.entry(Frame(t.from.0 / PIECE * PIECE)).or_default().push(t);
        }
        let frames = frames.into_iter().collect();
        // `to` may be whatever somebody else wrote.
        Notes { frames, pieces, folded: Frame(to.0.saturating_add(1)), whole_from: from, ..Notes::default() }
    }

    /// What happened before frame `f`.
    pub(super) fn below(&self, f: Frame) -> Notes {
        let Some(last) = f.0.checked_sub(1).map(Frame) else { return Notes::default() };
        let frames = self.frames.range(..f).map(|(g, n)| (*g, FrameNotes { trails: Vec::new(), ..n.clone() }));
        Notes::of(self.whole_from, last, self.trails(Frame(0), last).copied().collect(), frames.collect())
    }

    /// The time from `since` to `r`, that not with it, was worked out anew, with what another side did in it or without some edits: `small` is
    /// what happened there, in the cells that `here` holds for at each frame, and `made` what came and went of what guests made on both. What this side wrote
    /// down of it stays: it names more than there was. But what was counted has to be exact, or it would be taken out once more
    /// (@chunks-reviewer): of what lies in the small world, or came of an action stepped there, that counts which it counted.
    pub(super) fn join_below(
        &mut self,
        (since, r): (Frame, Frame),
        small: &Notes,
        made: &BTreeMap<Frame, Vec<Made>>,
        here: impl Fn(&CellKey, Frame) -> bool,
    ) {
        let mut counted: BTreeMap<Frame, Vec<Counted>> = BTreeMap::new();
        for (f, all) in self.counted.range(since..r) {
            let acts = |n: &Notes| n.at(*f).map(|n| n.acts.clone()).unwrap_or_default();
            let (own, stepped) = (acts(&*self), acts(small));
            let again = |c: &Counted| {
                let by = own.iter().filter(|a| a.did.contains(&c.what));
                matches!(c.at, Place::In(cell) if here(&cell, *f))
                    || by.into_iter().any(|a| stepped.iter().any(|s| s.entry == a.entry))
            };
            counted.insert(*f, all.iter().filter(|c| !again(c)).copied().collect());
        }
        for (f, all) in small.counted.range(since..r) {
            let own = counted.entry(*f).or_default();
            own.extend(all.iter().filter(|c| !own.contains(c)).copied().collect::<Vec<_>>());
        }
        let from = self.whole_from;
        self.take_in(small.below(r), false);
        self.whole_from = from;
        for (f, all) in counted {
            self.note_counted(f, &all);
        }
        let after = self.made.split_off(&r);
        let _ = self.made.split_off(&since);
        self.made.extend(made.range(since..r).map(|(f, all)| (*f, all.clone())));
        self.made.extend(after);
    }

    /// Takes in what another machine of the same side noted, or this one of other places. `first`: there is nothing of that side here
    /// yet. How far back it goes for each place is said by the states that come with it ([`super::past`]).
    pub(super) fn take_in(&mut self, more: Notes, first: bool) {
        for (f, n) in more.frames {
            let own = self.frames.entry(f).or_default();
            for w in n.went {
                // Whoever has both cells names both.
                match own.went.iter_mut().find(|o| o.id == w.id) {
                    Some(o) => (o.was, o.is) = (o.was.or(w.was), o.is.or(w.is)),
                    None => own.went.push(w),
                }
            }
            for a in n.acts {
                let Some(o) = own.acts.iter_mut().find(|o| o.entry == a.entry) else {
                    own.acts.push(a);
                    continue;
                };
                o.common |= a.common;
                add_new(&mut o.names, a.names);
                add_new(&mut o.reads, a.reads);
                add_new(&mut o.did, a.did);
                add_new(&mut o.cells, a.cells);
            }
            add_new(&mut own.written, n.written);
            own.trails.extend(n.trails);
        }
        for (f, trails) in more.pieces {
            let own = self.pieces.entry(f).or_default();
            trails.into_iter().for_each(|t| {
                if !own.contains(&t) {
                    own.push(t);
                }
            });
        }
        // `folded` stays: this side's own frames from there on still have to be put together, or [`Self::forget_below`] would lose
        // their trails.
        self.whole_from = if first { more.whole_from } else { self.whole_from.min(more.whole_from) };
    }

    /// From this frame on they name all there was.
    pub fn whole_from(&self) -> Frame {
        self.whole_from
    }

    /// The frames before `f` were stepped again without notes.
    pub(super) fn lack_below(&mut self, f: Frame) {
        self.whole_from = self.whole_from.max(f);
    }

    /// How many lines it holds: a diagnostic.
    pub fn len(&self) -> usize {
        let of = |n: &FrameNotes| n.trails.len() + n.went.len() + n.acts.len() + n.written.len();
        self.frames.values().map(of).sum::<usize>() + self.pieces.values().map(Vec::len).sum::<usize>()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Whether all that `e` changes is who is where, or who hears whom: what comes of that in a cell is noted there.
fn says_who_is_where(e: &SignedEntry) -> bool {
    match e.entry.class {
        Class::Protocol => true,
        Class::Input => {
            use pe_world::Input::{Gone, Present, Started};
            matches!(pe_world::Input::decode(&e.entry.payload), Some(Present { .. } | Gone(_) | Started(_)))
        }
        Class::Edit | Class::Governance => false,
    }
}

/// The body that `x` belongs to: itself, or the nearest above it.
pub(super) fn body_of(w: &World, x: ObjectId) -> Option<ObjectId> {
    let s = w.store();
    std::iter::successors(Some(x), |&a| s.parent(a)).find(|&a| s.get::<RigidBody>(a).is_some())
}

/// Where `x` is and how it moves, to the bit: what differs on two machines isn't the same thing coming in.
/// Whether it stands still there is none of it: a state from elsewhere comes in awake.
fn what_is(physics: &pe_physics::PhysicsWorld, w: &World, x: ObjectId) -> Hash {
    let mut h = Hasher::new("pe-replica what a thing was as it went");
    h.write(&x.to_u128().to_le_bytes());
    let body = body_of(w, x).filter(|b| physics.has_body(*b));
    let awake = |b| Some(physics.is_awake(b).ok()? || physics.stands(b));
    if let Some(((p, (v, a)), awake)) =
        body.and_then(|b| Some(((physics.pose(b).ok()?, physics.velocity(b).ok()?), awake(b)?)))
    {
        p.position.iter().for_each(|n| _ = h.write(&n.to_bits().to_le_bytes()));
        p.rotation.iter().chain(&v).chain(&a).for_each(|n| _ = h.write(&n.to_bits().to_le_bytes()));
        h.write_u8(u8::from(awake));
    }
    h.finish()
}

/// Every row of `x`, but for what the physics writes into it.
fn rows_of(w: &World, x: ObjectId) -> Hash {
    let mut h = Hasher::new("pe-replica what a script left");
    h.write(&x.to_u128().to_le_bytes());
    for (c, row, _) in w.store().object_rows(x).into_iter().filter(|(c, ..)| *c != BODY_STATE) {
        h.write(&c.0.to_le_bytes()).write(&(row.len() as u64).to_le_bytes()).write(row);
    }
    h.finish()
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// Writes down what happens from the next step on ([module docs](self)), or stops that and forgets it.
    pub fn take_notes(&mut self, on: bool) {
        self.diary = on.then(|| Box::new(Notes { whole_from: self.frame, ..Notes::default() }));
        self.physics.set_looking(on);
    }

    pub fn notes(&self) -> Option<&Notes> {
        self.diary.as_deref()
    }

    pub fn notes_mut(&mut self) -> Option<&mut Notes> {
        self.diary.as_deref_mut()
    }

    /// Writes down all that happens from `back` on, which is stepped again from there, and keeps the states from there on. In fact from the last frame
    /// before that at which every machine keeps one ([`Close`]), which it returns: both players mostly go on acting without a pause, so the first action that the two
    /// don't share comes right at the parting, and what comes of it is worked out from a state that both have from before (found by @provenance-eng in a trace).
    pub(super) fn note_from(&mut self, back: Frame) -> Frame {
        if self.apart.is_none() {
            self.forget_before();
            self.partings.clear();
            self.parted_at.clear();
        }
        let from = self.close_every().map_or(back, |every| Frame(back.0 / every * every));
        // From further back than it can step it stays as it is.
        let from = if from >= self.tail() && self.import_at.is_none_or(|at| from >= at) { from } else { back };
        self.partings.insert(from);
        self.parted_at.push(back);
        self.apart = Some(self.apart.map_or(back, |a| a.min(back)));
        self.telling.parted_at(back, &self.cells.arrivals.ends());
        self.write_down_from(from);
        from
    }

    /// [`pe_seams::returning::Returns::shares_up_to`]. This machine's states from before `at` went as that joining came in. As long as it went by the first parting all the same, what came of a second one was
    /// to begin from a state that nobody kept any more, and never could.
    pub(super) fn shares_up_to(&mut self, at: Frame, partings: usize) {
        let others = self.parted_at.iter().skip(partings).any(|f| *f <= at);
        // Nor may anybody be silent since before that. Who is silent is known here and in agreement each by itself, so that one may have known of them a moment later (@chunks-reviewer).
        let silent = self.cells.arrivals.4.now().is_any_since(at);
        if others || silent || self.before.is_some() || self.apart.is_none_or(|a| a >= at) {
            return;
        }
        if !self.telling.goes_on_from(at) {
            return;
        }
        self.partings = self.partings.split_off(&at.next());
        self.partings.insert(at);
        self.apart = Some(at);
    }

    /// How many frames lie between two that are kept close to each other: at such as this machine keeps with all its rows anyway, and the same ones on every
    /// machine. `None` where the policy names none.
    fn close_every(&self) -> Option<u64> {
        let (spacing, cut, hz) = (self.config.policy.spacing.max(1), self.config.cut_every.max(1), self.rate.hz());
        let least = (1..=cut).map(|n| n * spacing).find(|f| f.is_multiple_of(cut))?;
        Some((u64::from(hz) / 2 / least).max(1) * least)
    }

    /// Which states are kept close to each other, in the first seconds after somebody fell silent.
    pub(super) fn close_states(&self) -> Close {
        if self.partings.is_empty() {
            return Close::default();
        }
        let (Some(every), slot) = (self.close_every(), self.config.kept.every.max(1)) else { return Close::default() };
        Close { every, slot, long: CLOSE_S * u64::from(self.rate.hz()), from: self.partings.clone() }
    }

    /// The notes begin there, or go on from further back: whoever says so has that stepped again.
    pub(super) fn write_down_from(&mut self, back: Frame) {
        if self.diary.is_none() {
            self.take_notes(true);
        }
        let notes = self.diary.as_deref_mut().expect("taken");
        notes.whole_from = notes.whole_from.min(back);
    }

    /// [`Self::noted_since`], but from the state on that is kept for it: of a parting the last one that every machine keeps from before it.
    pub(super) fn states_since(&self) -> Option<Frame> {
        let since = self.noted_since()?;
        Some(self.partings.first().map_or(since, |f| since.min(*f)))
    }

    /// The first frame that somebody who fell silent and this side don't share, until [`Self::together`].
    pub fn apart(&self) -> Option<Frame> {
        self.apart
    }

    /// From which frame on this machine knows all that was done on its side, but for what is noted: that begins where it came to have somebody else's
    /// world, or where what it had noted of a time apart went. What was done before that it can't tell anybody who was away then.
    pub(super) fn knows_from(&self) -> Frame {
        // While somebody else is still away, the notes of both sides are kept over a joining.
        let world = if self.before.is_some() { self.began_at } else { self.import_at };
        world.max(self.together_at).unwrap_or_default()
    }

    /// All that happened apart is worked out and in: nothing of it is needed any more.
    pub fn together(&mut self) {
        self.partings.clear();
        self.parted_at.clear();
        if self.apart.take().is_some() {
            self.together_at = Some(self.frame);
        }
        if self.was_apart.is_none() {
            self.telling.parted = None;
        }
        match self.noted_since() {
            None => {
                self.before = None;
                self.take_notes(false);
            }
            Some(_) => self.forget_notes_before(),
        }
    }

    /// It is written down from [`Self::states_since`] on: what is from before the state that is kept for that ([`Self::trim_derived`]) goes, or the notes would
    /// grow for as long as there is always something new to write down for (@chunks-reviewer). Up to that state and not to the frame itself:
    /// a small world begins there, and needs notes from there on.
    fn forget_notes_before(&mut self) {
        let Some(since) = self.states_since() else { return };
        let own = self.derived.range(..=since).next_back().map(|(k, _)| *k);
        let before = self.before.as_ref().and_then(|b| b.states.range(..=since).next_back()).map(|(k, _)| *k);
        if let (Some(hold), Some(notes)) = (own.max(before), self.diary.as_deref_mut()) {
            notes.forget_below(hold);
        }
    }

    /// Since when all is written down here and states are kept: since somebody fell silent, since places are used without their real
    /// state ([`Self::used_since`]), or since an edit that may still be left out ([`Self::may_leave_out_from`]), whichever was first.
    pub(super) fn noted_since(&self) -> Option<Frame> {
        self.apart.into_iter().chain([self.used, self.may_leave].into_iter().flatten().map(|(_, from)| from)).min()
    }

    /// [`pe_seams::returning::Returns::used_since`].
    pub fn used_since(&mut self, from: Option<Frame>) {
        if self.used.map(|(f, _)| f) == from {
            return;
        }
        let was = self.noted_since();
        self.used = from.map(|f| (f, self.writes_from(f)));
        self.writes_since(was);
    }

    /// [`pe_seams::returning::Returns::may_leave_out_from`].
    pub fn may_leave_out_from(&mut self, from: Option<Frame>) {
        if self.may_leave.map(|(f, _)| f) == from {
            return;
        }
        let was = self.noted_since();
        // Written down already from there on, or further back: nothing of it has to be stepped again.
        let goes_on = |f: Frame| was.is_some_and(|w| w <= f);
        self.may_leave = from.map(|f| (f, if goes_on(f) { f } else { self.writes_from(f) }));
        self.writes_since(was);
    }

    /// From where on it can be written down what happens since `f`: from before what this machine can step again, or has at all, there is
    /// nothing to write down.
    fn writes_from(&self, f: Frame) -> Frame {
        let can = f >= self.tail() && self.import_at.is_none_or(|at| f >= at);
        if can { f } else { self.frame }
    }

    /// It is written down since another frame than `was`, or no longer.
    fn writes_since(&mut self, was: Option<Frame>) {
        match self.noted_since() {
            None => {
                self.before = None;
                self.take_notes(false);
            }
            Some(now) if was.is_none_or(|w| now < w) => {
                self.write_down_from(now);
                if now < self.frame {
                    self.go_back_to(now, "it is to be written down from there on");
                }
            }
            Some(_) => self.forget_notes_before(),
        }
    }

    /// The notes, if they are of the history that this machine goes on with. Not while something is to be stepped again: then
    /// that is still wrong.
    pub(super) fn sure_notes(&self) -> Option<&Notes> {
        let known = self.late_low().is_none() && !self.steps_again();
        self.notes().filter(|_| known)
    }

    /// Trace: what is fixed under each player's feet, by the physics itself. Said when it changes, with what was done between, and when there is nothing.
    pub(super) fn dbg_feet(&self, why: &dyn Fn() -> String) {
        type Was = BTreeMap<(usize, ObjectId), (Vec<ObjectId>, String)>;
        static SAID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        thread_local!(static WAS: std::cell::RefCell<Was> = const { std::cell::RefCell::new(BTreeMap::new()) });
        let Some(w) = self.world.part_world().filter(|_| SAID.load(std::sync::atomic::Ordering::Relaxed) < 3_000)
        else {
            return;
        };
        let (why, me, here) = (why(), self.cells.arrivals.me(), std::ptr::from_ref(self) as usize);
        for p in w.players() {
            let x = p.body;
            let Some(mut b) = self.physics.body_box(x) else { continue };
            (b.upper[1], b.lower[1]) = (b.lower[1] + 0.2, b.lower[1] - 1.0);
            let now = self.physics.fixed_reaching(&b);
            let was = WAS.with_borrow_mut(|all| all.insert((here, x), (now.clone(), why.clone())));
            let first = was.is_none();
            let (was, before) = was.unwrap_or_default();
            let same = if first { !now.is_empty() } else { was == now };
            if same {
                continue;
            }
            SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let places = w.places();
            let of = |x: &ObjectId| {
                let c = places.cell(*x);
                format!(
                    "{x:?} (said to be here {}, a body {}, in {:?} which is {:?}, a guess {})",
                    w.store().exists(*x),
                    self.physics.has_body(*x),
                    c.map(|c| (c.level, c.c)),
                    c.and_then(|c| w.here().known(&c)).map(|k| k.state),
                    w.open().things.contains_key(x)
                )
            };
            let all = |ids: Vec<&ObjectId>| ids.into_iter().take(3).map(of).collect::<Vec<_>>().join(", ");
            println!(
                "FEET of {} at {}{}: {why}; before that {before}. Gone: [{}], new: [{}], {} left; at y {:?}, awake {:?}, a guess {}, me known {}",
                p.owner.0[..2].iter().map(|b| format!("{b:02x}")).collect::<String>(),
                self.frame.0,
                if first { ", the first look" } else { "" },
                all(was.iter().filter(|x| !now.contains(x)).collect()),
                all(now.iter().filter(|x| !was.contains(x)).collect()),
                now.len(),
                w.store().world_transform(x).map(|t| t.pos),
                self.physics.is_awake(x).ok(),
                w.open().things.contains_key(&x),
                me.is_some()
            );
        }
    }

    /// The start of a step, once what arrives is in.
    pub(super) fn note_begin(&mut self) {
        let f = self.frame;
        self.dbg_feet(&|| format!("what came in before the step of {}", f.0));
        let Some(notes) = self.diary.as_deref_mut() else { return };
        // Steps go on from here to the present, all of them with notes.
        notes.whole_from = notes.whole_from.min(f);
        if !self.physics.looking() {
            self.physics.set_looking(true);
        } else if self.world.part_world().is_none() {
            // What a step before a roll-back noted.
            let _ = self.physics.take_looked();
        }
        let Some(before) = self.world.pe_world().cloned() else { return };
        let woke = notes.woke.take().filter(|w| w.at == f).unwrap_or_default();
        notes.now = Some(Now { before, acts: Vec::new(), looks: Vec::new(), scripts: Vec::new(), woke });
    }

    /// `a`, a place that was here and stood, came in as it woke; `before` is the world without that.
    pub(super) fn note_woken(&mut self, a: &super::cells::Arrival, before: &World) {
        let origin = self.origin;
        let (Some(notes), Some(after)) = (self.diary.as_deref_mut(), self.world.pe_world()) else { return };
        let woke = notes.woke.get_or_insert_with(Woke::default);
        if woke.at != a.at {
            *woke = Woke { at: a.at, ..Woke::default() };
        }
        let of: Vec<_> = a.cells.iter().map(|(c, known)| (*c, known.within)).collect();
        let mut ids = before.with_all_below(before.things_in(&of));
        ids.extend(a.ids.iter().copied());
        let (places, is) = (before.places(), after.places());
        let is_thing = |x: &ObjectId| before.store().exists(*x) || after.store().exists(*x);
        for x in ids.into_iter().filter(|x| is_thing(x) && !before.same_object(after, *x)) {
            let lay = [before, after].into_iter().filter(|w| w.store().get::<RigidBody>(x).is_some());
            woke.areas.extend(lay.filter_map(|w| Some((x, Area::of_body(w, origin, x)?))));
            woke.was.insert(x, places.cell(x));
            let (w, made_in) = match (before.store().exists(x), after.store().exists(x)) {
                (false, true) => (after, is.cell(x)),
                (true, false) => (before, None),
                _ => continue,
            };
            woke.counts.push(Count { who: w.store().node(x).creator, made_in });
        }
    }

    /// An action was applied, before the physics has its effects.
    pub(super) fn note_act(&mut self, e: &SignedEntry, reads: Vec<ObjectId>, outcome: &Outcome, fx: &Effects) {
        let Some(now) = self.diary.as_deref_mut().and_then(|n| n.now.as_mut()) else { return };
        let mut did: BTreeSet<ObjectId> = fx.written.iter().chain(&fx.grabs).copied().collect();
        did.extend(fx.changed.iter().map(|c| c.0));
        did.extend(fx.pushes.iter().map(|p| p.object).chain(fx.throws.iter().map(|t| t.object)));
        let needs = match outcome {
            Outcome::Applied { created, .. } => {
                did.extend(created);
                Vec::new()
            }
            Outcome::NotHere { needs } => needs.clone(),
            _ => Vec::new(),
        };
        let about = about(e.entry.class, &e.entry.payload);
        now.acts.push(Act {
            entry: e.id(),
            author: e.entry.author,
            common: about.is_none() && !says_who_is_where(e),
            names: about.map(|a| a.named.into_iter().collect()).unwrap_or_default(),
            reads,
            did: did.into_iter().collect(),
            cells: Vec::new(),
            needs,
        });
    }

    /// A stage of the scripts is over: what each touched and read.
    pub(super) fn note_scripts(&mut self, of: &[ScriptTouch]) {
        if let Some(now) = self.diary.as_deref_mut().and_then(|n| n.now.as_mut()) {
            now.scripts.extend_from_slice(of);
        }
    }

    /// The physics step is over: where it looked.
    pub(super) fn note_looks(&mut self, looked: &pe_physics::Looked) {
        if let Some(now) = self.diary.as_deref_mut().and_then(|n| n.now.as_mut()) {
            now.looks.extend(looked.looks.iter().map(|l| (l.object, Area::of(&l.bounds))));
        }
    }

    /// The end of the step of `f`.
    pub(super) fn note_end(&mut self, f: Frame) {
        self.dbg_feet(&|| format!("the step of {}", f.0));
        let origin = self.origin;
        let Some(notes) = self.diary.as_deref_mut() else { return };
        let (Some(now), Some(after)) = (notes.now.take(), self.world.pe_world()) else { return };
        let before = &now.before;
        let mut out = FrameNotes { acts: now.acts, ..FrameNotes::default() };
        let mut areas: BTreeMap<ObjectId, (Area, bool)> = BTreeMap::new();
        for (x, a) in now.looks {
            areas.entry(x).and_modify(|b| b.0 = b.0.with(a)).or_insert((a, false));
        }
        // Whatever the physics wrote is among the looks, or lies within a box from before.
        let own = [pe_sim::ComponentId::TRANSFORM, BODY_STATE];
        let mut written: BTreeSet<ObjectId> =
            after.store().changed_since(&before.store().keep_rows(&own), &own).into_iter().collect();
        written.extend(out.acts.iter().flat_map(|a| &a.did));
        written.extend(now.woke.was.keys());
        // A script moves things too, and those without a body it moves by their place alone.
        let place = |w: &World, x: ObjectId| w.store().get::<pe_sim::Transform>(x).copied();
        let touched = now.scripts.iter().flat_map(|s| &s.touched);
        written.extend(touched.copied().filter(|&x| place(before, x) != place(after, x)));
        // What hangs below moves along, and no row of its own says so.
        let below = [before, after].map(|w| w.with_all_below(written.iter().copied()));
        written.extend(below.into_iter().flatten());
        let bodies: BTreeSet<ObjectId> =
            written.iter().flat_map(|&x| [body_of(before, x), body_of(after, x)]).flatten().collect();
        for x in bodies {
            let lay = [before, after].into_iter().filter_map(|w| Area::of_body(w, origin, x));
            if let Some(a) = lay.reduce(Area::with) {
                let all = areas.entry(x).or_insert((a, true));
                *all = (all.0.with(a), true);
            }
        }
        out.written = written.into_iter().collect();
        out.trails =
            areas.into_iter().map(|(id, (area, changed))| Trail { id, from: f, to: f, area, changed }).collect();
        out.trails.extend(now.woke.areas.iter().map(|&(id, area)| Trail { id, from: f, to: f, area, changed: true }));
        out.counts = now.woke.counts;

        let (was, is) = (before.places(), after.places());
        // Of what goes from one cell to another only the thing itself is another there, and what belongs to it goes along.
        let (homes, things) = is.differ(&was);
        let things: BTreeSet<ObjectId> = homes.into_iter().chain(things).chain(now.woke.was.keys().copied()).collect();
        let lay = |id| now.woke.was.get(&id).copied().unwrap_or_else(|| was.cell(id));
        out.went = (things.into_iter())
            .map(|id| (id, lay(id), is.cell(id)))
            .filter(|(_, was, is)| was != is)
            .map(|(id, was, is)| Went { id, was, is, what: what_is(&self.physics, after, id) })
            .collect();
        for a in &mut out.acts {
            let of = a.did.iter().chain(&a.names);
            let cells = of.flat_map(|&x| [was.cell(x), is.cell(x), after.went_from(x)]);
            a.cells = cells.flatten().collect::<BTreeSet<_>>().into_iter().collect();
            // What lies nowhere may count anywhere: the world's settings, or a table that no place has.
            a.common |= a.cells.is_empty() && !a.did.is_empty();
        }
        let has = |w: &World, x: &ObjectId| w.store().exists(*x);
        let up = |w: &World, x: ObjectId| -> Vec<ObjectId> {
            std::iter::successors(w.store().parent(x), |&a| w.store().parent(a)).collect()
        };
        let mut hung: BTreeSet<(CellKey, ObjectId)> = BTreeSet::new();
        for &x in out.written.iter().filter(|x| has(before, x)) {
            let (Some(cell), on) = (was.cell(x), up(before, x)) else { continue };
            if !has(after, &x) || up(after, x) != on {
                hung.extend(on.into_iter().filter(|&a| was.cell(a) != Some(cell)).map(|a| (cell, a)));
            }
        }
        out.hung = hung.into_iter().collect();
        for x in &out.written {
            let (w, made_in) = match (has(before, x), has(after, x)) {
                (false, true) => (after, is.cell(*x)),
                (true, false) => (before, None),
                _ => continue,
            };
            out.counts.push(Count { who: w.store().node(*x).creator, made_in });
        }
        let mut awake = Awake::default();
        if !now.scripts.is_empty() {
            let did: BTreeSet<ObjectId> = out.acts.iter().flat_map(|a| a.did.iter().copied()).collect();
            for &x in out.written.iter().filter(|x| !did.contains(x)) {
                let what = rows_of(after, x);
                let cells = [was.cell(x), is.cell(x)].into_iter().flatten().collect::<BTreeSet<_>>();
                out.scripted.extend(cells.into_iter().map(|c| (c, what)));
            }
            for s in &now.scripts {
                let cells: BTreeSet<CellKey> = s.touched.iter().filter_map(|&x| is.cell(x).or(was.cell(x))).collect();
                awake.ran.extend(cells.iter().map(|c| (*c, s.script)));
                awake.read.extend(cells.iter().flat_map(|c| s.reads.iter().map(|x| (*c, *x))));
                if s.reads_other {
                    awake.looked.extend(cells);
                }
            }
        }
        for group in self.physics.awake_groups() {
            let cells: BTreeSet<CellKey> = group.iter().filter_map(|&x| is.cell(x)).collect();
            if cells.len() > 1 {
                awake.groups.insert(cells.iter().copied().collect());
            }
            awake.cells.extend(cells);
        }
        // Mostly it is as in the frame before.
        let last = notes.frames.range(..f).next_back().map(|(_, n)| &n.awake).filter(|a| ***a == awake);
        out.awake = last.cloned().unwrap_or_else(|| Arc::new(awake));
        out.presences = after.presences();
        out.were = Some(before.presences()).filter(|were| *were != out.presences);
        notes.frames.insert(f, out);
    }
}

/// What moved in a history from a kept state on, up to a frame, that itself with it. A small world looks at it after each step: gathered anew each time that cost more the further back the
/// state lies, and after some minutes apart that's far ([`Self::go_on`]).
#[derive(Clone)]
pub(super) struct Since {
    pub(super) from: Frame,
    /// `None` as long as nothing is gathered.
    pub(super) to: Option<Frame>,
    pub(super) trails: Vec<Trail>,
    /// Where they lie, each by its number.
    pub(super) looked: Boxes,
    /// The cells each thing went between in that time.
    pub(super) went: BTreeMap<ObjectId, BTreeSet<CellKey>>,
}

impl Since {
    pub(super) fn new(from: Frame) -> Since {
        Since { from, to: None, trails: Vec::new(), looked: Boxes::default(), went: BTreeMap::new() }
    }

    /// Takes in what `notes` name up to `f`, which doesn't lie before what is in already: always the same notes. Gives how many trails and moves were taken in.
    pub(super) fn go_on(&mut self, notes: &Notes, f: Frame) -> usize {
        let mut many = 0;
        let mut add = |t: &Trail| {
            many += 1;
            self.looked.push(t.area);
            self.trails.push(*t);
        };
        let next = match self.to {
            None => {
                notes.trails(self.from, f).for_each(&mut add);
                self.from
            }
            Some(to) => {
                (to.0 + 1..=f.0).for_each(|f| notes.trails_from(self.from, Frame(f)).for_each(&mut add));
                to.next()
            }
        };
        for w in notes.frames(next, f).flat_map(|(_, n)| &n.went) {
            many += 1;
            self.went.entry(w.id).or_default().extend([w.was, w.is].into_iter().flatten());
        }
        self.to = Some(f);
        many
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (Case 4, @provenance-eng, @engine-architect) What moved since a state is the same whether it was gathered up to a frame at once or went on frame by frame, with notes that are put together only up to some
    /// frame, and from a state in the middle of a piece. All in all each trail and each move is taken in once. Red with everything gathered anew for each frame, as it was: a step cost
    /// more the longer ago the last kept state was.
    #[test]
    fn what_moved_since_a_state_goes_on_from_frame_to_frame() {
        const LAST: u64 = 5 * PIECE;
        let mut notes = Notes::default();
        let mut n: u64 = 11;
        let mut next = |below: u64| {
            n = n.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (n >> 33) % below
        };
        let cell = |x: u64| CellKey { level: -5, c: [i128::from(x), 0, 0] };
        for f in 0..=LAST {
            let mut trails = Vec::new();
            for id in 1..=5 {
                let x = next(400) as f64 / 10.0;
                let area = Area { lo: [x, 0.0, 0.0], hi: [x + 1.0, 1.0, 1.0] };
                let t = Trail { id: ObjectId::from_u128(id), from: Frame(f), to: Frame(f), area, changed: false };
                trails.extend((next(4) > 0).then_some(t));
            }
            let id = ObjectId::from_u128(1 + u128::from(next(5)));
            let went = Went { id, was: Some(cell(next(6))), is: Some(cell(next(6))), what: Hash([0; 32]) };
            let went = if next(3) == 0 { vec![went] } else { Vec::new() };
            notes.frames.insert(Frame(f), FrameNotes { trails, went, ..FrameNotes::default() });
        }
        notes.fold(Frame(3 * PIECE + 20), 5.0);
        let sorted = |s: &Since| {
            let mut all: Vec<String> = s.trails.iter().map(|t| format!("{t:?}")).collect();
            all.sort_unstable();
            all
        };
        for k in [0, 10, PIECE, 2 * PIECE + 33, 3 * PIECE + 40] {
            let mut on = Since::new(Frame(k));
            let mut many = 0;
            for f in k..=LAST {
                many += on.go_on(&notes, Frame(f));
                let mut once = Since::new(Frame(k));
                let all = once.go_on(&notes, Frame(f));
                assert_eq!((sorted(&on), &on.went), (sorted(&once), &once.went), "from {k} to {f}");
                assert_eq!(many, all, "from {k} to {f}: each once");
                let area = Area { lo: [f as f64 % 40.0, 0.0, 0.0], hi: [f as f64 % 40.0 + 2.0, 1.0, 1.0] };
                let ids =
                    |s: &Since| s.looked.meeting(&area).into_iter().map(|i| s.trails[i].id).collect::<BTreeSet<_>>();
                assert_eq!(ids(&on), ids(&once), "from {k} to {f}");
            }
            // And several frames at once.
            let mut some = Since::new(Frame(k));
            (k..=LAST).step_by(7).chain([LAST]).for_each(|f| _ = some.go_on(&notes, Frame(f)));
            assert_eq!((sorted(&some), some.went), (sorted(&on), on.went), "from {k}, seven at a time");
        }
    }

    /// Put together a few frames at a time, each trail goes on from the last one of the same thing in its piece, as if that were looked for from
    /// the end. Red with the first one of the thing taken instead.
    #[test]
    fn a_trail_goes_on_from_the_last_one_of_the_same_thing() {
        const SLACK: f64 = 0.5;
        let (mut notes, mut right) = (Notes::default(), BTreeMap::<Frame, Vec<Trail>>::new());
        let mut n: u64 = 7;
        let mut next = |below: u64| {
            n = n.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (n >> 33) % below
        };
        for f in 0..3 * PIECE {
            let mut trails = Vec::new();
            for id in 1..=5 {
                let x = next(40) as f64 / 10.0;
                let area = Area { lo: [x, 0.0, 0.0], hi: [x + 1.0, 1.0, 1.0] };
                let t =
                    Trail { id: ObjectId::from_u128(id), from: Frame(f), to: Frame(f), area, changed: next(9) == 0 };
                if next(4) > 0 {
                    trails.push(t);
                }
            }
            for t in &trails {
                let piece = right.entry(Frame(f / PIECE * PIECE)).or_default();
                let fits =
                    |p: &&mut Trail| p.area.with(t.area).widest() <= p.area.widest().max(t.area.widest()) + SLACK;
                match piece.iter_mut().rev().find(|p| p.id == t.id).filter(fits) {
                    Some(p) => (p.to, p.area, p.changed) = (t.to, p.area.with(t.area), p.changed | t.changed),
                    None => piece.push(*t),
                }
            }
            notes.frames.insert(Frame(f), FrameNotes { trails, ..FrameNotes::default() });
            if next(3) == 0 {
                notes.fold(Frame(f), SLACK);
            }
        }
        notes.fold(Frame(3 * PIECE), SLACK);
        assert_eq!(notes.pieces, right);
        let all: usize = right.values().map(Vec::len).sum();
        assert!(all > 30 && all < 600, "{all}: some go on and some don't");
    }

    /// Two sides are together again as of a frame that is later than the last one put together: this side's own frames up to there are
    /// put together all the same, each with what the small world noted in the same piece. Three failing versions: with `folded` taken over
    /// from the small world it panics; with only a guard against that, what moved at 80 is lost; with a box that goes on until the
    /// frame it was given last, what the small world noted up to 120 is lost.
    #[test]
    fn what_moved_before_two_sides_were_together_again_stays_noted() {
        const SLACK: f64 = 0.5;
        let area = Area { lo: [0.0; 3], hi: [1.0; 3] };
        let trail = |id: u128, from, to| Trail {
            id: ObjectId::from_u128(id),
            from: Frame(from),
            to: Frame(to),
            area,
            changed: false,
        };
        let mut notes = Notes::default();
        for f in 0..=200 {
            let trails = if f == 80 { vec![trail(1, f, f), trail(2, f, f)] } else { Vec::new() };
            notes.frames.insert(Frame(f), FrameNotes { trails, ..FrameNotes::default() });
        }
        notes.fold(Frame(50), SLACK);
        let small = Notes::of(Frame(20), Frame(149), vec![trail(1, 100, 120), trail(3, 70, 75)], Vec::new());
        notes.join_below((Frame(20), Frame(150)), &small, &BTreeMap::new(), |_, _| true);
        notes.fold(Frame(100), SLACK);
        notes.fold(Frame(200), SLACK);
        notes.forget_below(Frame(121));
        let at = |f| -> Vec<u128> {
            let mut all: Vec<u128> = notes.trails(Frame(f), Frame(f)).map(|t| t.id.to_u128()).collect();
            all.sort_unstable();
            all
        };
        assert_eq!((at(72), at(80), at(120)), (vec![3], vec![1, 2], vec![1]));
    }

    /// Asked about a time that ends before it begins, the notes have nothing: also not a trail that holds in both frames. And they can be read
    /// up to the last frame there is. Red without the look at which comes first: the map panics, and the game ends.
    #[test]
    fn a_time_that_ends_before_it_begins_holds_nothing() {
        let trail = |f: u64| Trail {
            id: ObjectId::from_u128(1),
            from: Frame(f),
            to: Frame(f + 60),
            area: Area { lo: [0.0; 3], hi: [1.0; 3] },
            changed: false,
        };
        let one = |f: u64| (Frame(f), FrameNotes { trails: vec![trail(f)], ..FrameNotes::default() });
        for last in [2 * PIECE, u64::MAX] {
            let frames = [10, PIECE + 10].map(one).to_vec();
            let notes = Notes::of(Frame(0), Frame(last), vec![trail(20), trail(PIECE + 20)], frames);
            assert_eq!(
                (notes.frames(Frame(0), Frame(last)).count(), notes.trails(Frame(0), Frame(last)).count()),
                (2, 4)
            );
            for (from, to) in [(40, 39), (PIECE + 40, 40), (PIECE + 40, PIECE + 39), (u64::MAX, 40)] {
                let (from, to) = (Frame(from), Frame(to));
                assert_eq!((notes.frames(from, to).count(), notes.trails(from, to).count()), (0, 0), "{from:?} {to:?}");
            }
        }
    }
}
