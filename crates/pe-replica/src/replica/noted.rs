//! (Regions, step 4) What this machine wrote down of the time apart ([`super::notes`]), as the two sides sort their cells by it
//! ([`Noted`]). It names more rather than less.
//!
//! **A script that may read anything counts as having searched everywhere,** as long as it says no more of what it read. So whatever
//! the other side changed counts in its cell.
//!
//! Not from here: how new what this side has is of the cells that the other one began without their real state ([`Noted::real`]). That
//! follows from who had them last.

use pe_core::coords::{CellKey, MAX_LEVEL, cell_size};
use pe_seams::noted::{Boxes, Boxing, Change, Common, HowNew, Noted, Span};
use pe_seams::presence::Presences;
use pe_seams::{Class, Hasher};
use pe_world::World;
use pe_world::open::CellHash;

use super::again::is_on_purpose;
use super::notes::{Act, FrameNotes, Notes};
use super::*;

/// Whether nothing lies in a cell in which nothing happened. `noted`: what is said of it already, by whoever this machine put its world together with ([`super::joined`]).
///
/// They were there and had it, and nothing came into it since. So if they noted that it was empty it is, also where this machine has only a guess of it or doesn't have it at all. Else whoever
/// walked far while they were away and tried their return a second time, after the others had put it in, fetched thousands of empty places (case 40).
fn is_empty(is: &CellHash, noted: Option<&Hash>) -> bool {
    match is {
        CellHash::Empty => true,
        CellHash::Is(_) => false,
        CellHash::Open(_) | CellHash::NotHere => noted == Some(&Noted::nothing()),
    }
}

/// What holds at the moment, each with since when.
struct Holds<K>(BTreeMap<K, Frame>);

impl<K: Ord + Clone> Holds<K> {
    fn new() -> Holds<K> {
        Holds(BTreeMap::new())
    }

    /// In frame `f` this holds and nothing else, each since its frame. What held up to the frame before goes to `ended`.
    fn now(&mut self, f: Frame, all: BTreeMap<K, Frame>, mut ended: impl FnMut(K, Span)) {
        self.0.retain(|k, from| {
            let stays = all.contains_key(k);
            if !stays {
                ended(k.clone(), Span::new(*from, Some(f)));
            }
            stays
        });
        for (k, from) in all {
            self.0.entry(k).or_insert(from);
        }
    }

    fn rest(self) -> impl Iterator<Item = (K, Span)> {
        self.0.into_iter().map(|(k, from)| (k, Span::new(from, None)))
    }
}

/// The lowest and the highest coordinates of what somebody has in range on one level.
type Corners = ([i128; 3], [i128; 3]);

/// Every cell each of a side is present in at the moment, with since when, but not before some frame.
///
/// Somebody who walks changes theirs in nearly every frame, but only on the smallest levels. So a level is looked at only if it is another than before: all ten thousand places of each player for each
/// such frame took seconds in a domain of which everybody has every place, and the game stood still for it (case 33).
#[derive(Default)]
struct Present {
    /// The cells of each on each level, from corner to corner.
    levels: BTreeMap<(MemberKey, i32), Corners>,
    holds: BTreeMap<(MemberKey, CellKey), Frame>,
}

impl Present {
    /// In frame `f` they are where `p` says, and nowhere else, each since then or since `apart`. Where they were up to the frame before goes to `ended`.
    fn now(
        &mut self,
        f: Frame,
        (p, side, apart): (&Presences, &BTreeSet<MemberKey>, Frame),
        mut ended: impl FnMut(CellKey, Span),
    ) {
        let mut now: BTreeMap<(MemberKey, i32), Corners> = BTreeMap::new();
        for (who, range) in p.ranges().filter(|(m, _)| side.contains(*m)) {
            now.extend((range.floor()..=MAX_LEVEL).filter_map(|level| Some(((*who, level), range.span(level)?))));
        }
        let mut gone: BTreeMap<(MemberKey, CellKey), Frame> = BTreeMap::new();
        let others = |a: &BTreeMap<(MemberKey, i32), Corners>, b: &BTreeMap<(MemberKey, i32), Corners>| -> Vec<_> {
            a.iter().filter(|(k, v)| b.get(*k) != Some(*v)).map(|(k, _)| *k).collect()
        };
        for (who, level) in others(&self.levels, &now) {
            let [first, last] = [i128::MIN, i128::MAX].map(|v| (who, CellKey { level, c: [v; 3] }));
            let is = now.get(&(who, level));
            let stays = |c: &CellKey| is.is_some_and(|(lo, hi)| (0..3).all(|a| (lo[a]..=hi[a]).contains(&c.c[a])));
            let went = self.holds.range(first..=last).filter(|((_, c), _)| !stays(c)).map(|(k, from)| (*k, *from));
            gone.extend(went);
        }
        for (k, from) in gone {
            self.holds.remove(&k);
            ended(k.1, Span::new(from, Some(f)));
        }
        for (who, level) in others(&now, &self.levels) {
            let Some(range) = p.range(&who) else { continue };
            for c in range.cells(level) {
                self.holds.entry((who, c)).or_insert_with(|| range.since(&c).unwrap_or(apart).max(apart));
            }
        }
        self.levels = now;
    }

    fn rest(self) -> impl Iterator<Item = (CellKey, Span)> {
        self.holds.into_iter().map(|((_, c), from)| (c, Span::new(from, None)))
    }
}

/// What [`ReplicaImpl::noted`] puts together, as of the moment at which it was asked for: on whatever thread, as it takes as long as the time apart was. For twelve minutes that was more than half a second in one
/// tick, and three such in one had the others go on without this player (case 46, `l46-1001b`).
pub struct NotesOf {
    apart: Frame,
    since: Frame,
    reaches: Frame,
    /// The frame this machine had come to.
    frame: Frame,
    side: BTreeSet<MemberKey>,
    notes: Notes,
    world: World,
    origin: Pos,
    before: Vec<Arc<Noted>>,
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// What this side noted since `apart`, the first frame that the two don't share. `side`: the players on it, those who could hear
    /// each other all the time.
    ///
    /// While some of it is still to be stepped again it reaches only up to there ([`Noted::reaches`]). It says all the same what is written down of the time after that, as it is so far: it names more than it has
    /// to, and a place counts as the same as another side's only if all of it is, up to now. `None` if what is asked for is to be stepped again as well. Else whoever stepped again without a pause gave nobody
    /// their notes, and the others' returns waited for them for 100 s (case 44, l44-757c, @engine-architect).
    ///
    /// From before anybody fell silent here ([`Self::apart`]) nothing is noted, and nor is what was done before this machine came to have the world as it
    /// is ([`Self::knows_from`]). Whoever asks may name an earlier frame: most often only because they ask from a while before the first action that they
    /// held back, and until this side parted both have the same. But they may lack what somebody did here before that. So it says from when
    /// on it names all there was ([`Noted::since`]). `None` too for a frame that this machine hasn't reached: it can't say that nothing
    /// happened.
    ///
    /// What is stepped again may begin before anybody fell silent here, and after what is asked for. Then it says that its notes begin later. With nothing said for good, whoever asked took every place this player
    /// was in for one in which something moved, and that is the whole domain (case 45, `l45-1047a`; @diverge-eng, @engine-architect).
    pub fn noted(&self, apart: Frame, side: &BTreeSet<MemberKey>) -> Option<Noted> {
        self.notes_of(apart, side)?.put_together()
    }

    /// [`Noted::now`] of `out`, by this world as it is and by what the rest of `out` names. `None` without a world of places.
    pub fn hash_noted(&self, side: &BTreeSet<MemberKey>, out: &mut Noted) -> Option<()> {
        hash_noted(self.world.pe_world()?, side, &[], out);
        Some(())
    }

    /// [`Self::noted`], to be put together later. It costs a copy of what was written down, whose frames are shared.
    pub fn notes_of(&self, apart: Frame, side: &BTreeSet<MemberKey>) -> Option<NotesOf> {
        let reaches = self.changes_from().map_or(self.frame, |f| Frame(f.0.saturating_sub(1)).min(self.frame));
        (apart <= reaches).then_some(())?;
        let apart = self.apart.map_or(apart, |first| first.max(apart));
        let notes = self.notes()?;
        let world = self.world.pe_world()?;
        let since = apart.max(notes.whole_from()).max(self.knows_from());
        Some(NotesOf {
            apart,
            since,
            reaches,
            frame: self.frame,
            side: side.clone(),
            notes: notes.clone(),
            world: world.clone(),
            origin: self.origin,
            before: self.before.iter().flat_map(|b| b.noted.iter().cloned()).collect(),
        })
    }
}

/// The places that this side began between `apart` and `frame` without their real state, each with how.
pub(super) fn started_since(world: &World, apart: Frame, frame: Frame) -> Vec<(CellKey, HowNew)> {
    if world.here().is_all() {
        return Vec::new();
    }
    // Everybody on this side has the same table of these. Those from before that both sides have.
    let all = world.started_in((Frame(apart.0.saturating_sub(1)), frame)).into_iter();
    let how = |c: CellKey| Some((c, world.began(&c)?.copy.map_or(HowNew::Empty, |k| HowNew::of(k.step, k.hash))));
    all.filter_map(|(c, _)| how(c)).collect()
}

impl NotesOf {
    /// [`ReplicaImpl::noted`]
    pub fn put_together(self) -> Option<Noted> {
        let (apart, side) = (self.apart, &self.side);
        let (notes, world) = (&self.notes, &self.world);
        let mut out = Noted { since: self.since, reaches: self.reaches, ..Noted::default() };
        let (mut present, mut moving, mut groups) = (Present::default(), Holds::new(), Holds::new());
        let (mut ran, mut read, mut looked) = (Holds::new(), Holds::new(), Holds::new());
        let mut wrote = Holds::new();
        let mut written: Vec<(ObjectId, Span)> = Vec::new();
        let everywhere = [i64::MIN + 1, i64::MAX].map(|c| Pos::at_chunk([c; 3]).expect("in range"));
        let mut last: Option<&FrameNotes> = None;
        // Who was everywhere, and since when.
        let mut every: Holds<MemberKey> = Holds::new();
        // Of whoever has a range, in boxes as they come: for ten minutes on foot it is a million places.
        let (mut boxes, mut left) = (Boxing::default(), Vec::new());
        let everywhere_at = |p: &Presences| -> BTreeMap<MemberKey, Frame> {
            let all = p.ranges().filter(|(m, r)| side.contains(*m) && r.is_everywhere());
            all.map(|(m, r)| (*m, r.signed_at().max(apart))).collect()
        };
        for (f, n) in notes.frames(apart, self.frame) {
            // Whoever left somewhere in the first frame of all was there as the two parted. The other side never heard that, and time ran on
            // there for it: so it isn't the same on both, though nobody did anything there.
            if let Some(were) = n.were.as_ref().filter(|_| last.is_none()) {
                present.now(f, (were, side, apart), |c, s| left.push((c, s)));
                boxes.add(&mut left);
                every.now(f, everywhere_at(were), |_, s| out.everywhere.push(s));
            }
            if last.is_none_or(|l| l.presences != n.presences) {
                // Whoever left a cell in this frame may have been there for it.
                let end = f.next();
                present.now(end, (&n.presences, side, apart), |c, s| left.push((c, s)));
                boxes.add(&mut left);
                every.now(end, everywhere_at(&n.presences), |_, s| out.everywhere.push(s));
            }
            if last.is_none_or(|l| !Arc::ptr_eq(&l.awake, &n.awake)) {
                let since = |k: &CellKey| (*k, f);
                moving.now(f, n.awake.cells.iter().map(since).collect(), |c, s| out.moving.push((c, s)));
                let all = n.awake.groups.iter().map(|g| (g.clone(), f)).collect();
                groups.now(f, all, |g, s| out.groups.push((g, s)));
                ran.now(f, n.awake.ran.iter().map(|r| (*r, f)).collect(), |(c, id), s| out.scripts.push((c, id, s)));
                read.now(f, n.awake.read.iter().map(|r| (*r, f)).collect(), |(c, x), s| out.reads.push((c, x, s)));
                looked.now(f, n.awake.looked.iter().map(since).collect(), |c, s| {
                    out.searched.push((c, everywhere[0], everywhere[1], s));
                });
            }
            last = Some(n);
            wrote.now(f, n.written.iter().map(|x| (*x, f)).collect(), |x, s| written.push((x, s)));
            noted_in(f, n, &mut out);
            // As in [`Self::hangs`], for what was taken off or went.
            out.reads.extend(n.hung.iter().map(|&(c, x)| (c, x, Span::new(apart, Some(f.next())))));
        }
        written.extend(wrote.rest());
        boxes.add(&mut present.rest().collect());
        out.boxes = boxes.done();
        out.everywhere.extend(every.rest().map(|(_, s)| s));
        out.everywhere.sort_unstable();
        out.everywhere.dedup();
        out.moving.extend(moving.rest());
        out.groups.extend(groups.rest());
        out.scripts.extend(ran.rest().map(|((c, id), s)| (c, id, s)));
        out.reads.extend(read.rest().map(|((c, x), s)| (c, x, s)));
        out.searched.extend(looked.rest().map(|(c, s)| (c, everywhere[0], everywhere[1], s)));

        for t in notes.trails(apart, self.frame) {
            // Beyond the end of the space there is nothing.
            if let Some((lo, hi)) = t.area.corners(self.origin) {
                out.changed.push(Change { id: t.id, from: t.from.max(apart), lo, hi });
            }
        }
        // What was written leaves no trail if the physics hasn't got it, or if nothing of it moved, and may be read elsewhere all the
        // same. It counts from the first frame of several in a row, where it lies now or lay last.
        for (x, s) in written {
            let lies = world.store().world_transform(x).or_else(|| world.tombstone(x)?.world).map(|t| t.pos);
            let [lo, hi] = lies.map_or(everywhere, |p| [p; 2]);
            out.changed.push(Change { id: x, from: s.from.max(apart), lo, hi });
        }
        out.started.extend(started_since(world, apart, self.frame));
        out.guests.extend(notes.made_from(apart));
        // Before the last joining this side was two, and what the other one noted counts as this one's.
        self.before.iter().for_each(|n| out.with(Noted::clone(n)));
        // A place that came in since has all there is, with what came into it before.
        let missing = out.happened.iter().map(|h| h.0).filter(|c| !world.here().is_all() && !world.here().has(c));
        out.lacks = missing.collect();
        out.beside = beside(world, &out.changed);
        if !out.everywhere.is_empty() {
            // Of any other cell it says that nothing lies there or went on ([`Noted::everywhere`]). So one that this machine lacks, or has only a guess of, has to be named.
            let mut named = out.went_on();
            named.extend(world.open().cells.keys().chain(world.here().coming().iter()));
            named.extend(&out.beside);
            for s in &out.everywhere {
                out.present.extend(named.iter().map(|c| (*c, *s)));
            }
        }
        self.hangs(apart, &mut out);
        hash_noted(world, side, &self.before, &mut out);
        Some(out)
    }

    /// What hangs below something in another cell is noted as reading it: whoever changes or deletes that somewhere else does it to what hangs
    /// there too, and may not even know of it. Of the cells in which time ran for this side: elsewhere it goes by the tables of what
    /// went, once time runs there. It costs what lies in those.
    fn hangs(&self, apart: Frame, out: &mut Noted) {
        let world = &self.world;
        if !world.in_parts() {
            return;
        }
        let ran = out.present.iter().map(|(c, _)| *c).chain(out.groups.iter().flat_map(|(g, _)| g.iter().copied()));
        let mut ran: BTreeSet<CellKey> = ran.collect();
        ran.extend(held_in(world, &out.boxes));
        let places = world.places();
        let all = world.things_in(&ran.into_iter().map(|c| (c, false)).collect::<Vec<_>>());
        let mut hangs: BTreeSet<(CellKey, ObjectId)> = BTreeSet::new();
        for x in all {
            let (Some(cell), Some(above)) = (places.cell(x), world.store().parent(x)) else { continue };
            for a in std::iter::successors(Some(above), |&a| world.store().parent(a)) {
                // One that lies nowhere groups others wherever they are.
                if places.cell(a) != Some(cell) && !hangs.insert((cell, a)) {
                    break;
                }
            }
        }
        out.reads.extend(hangs.into_iter().map(|(c, x)| (c, x, Span::new(apart, None))));
    }
}

/// The cells of `boxes` in which something lies. It costs the cubes around them that hold anything.
pub(super) fn held_in(world: &World, boxes: &Boxes) -> Vec<CellKey> {
    if boxes.is_empty() { Vec::new() } else { world.cells_held(&|c| boxes.meets(c), &|c| boxes.holds(c)) }
}

/// [`Noted::beside`]: the cells in which something lies and out of which it may reach to one of `changed`, or touch what is there. It costs these and what lies there.
fn beside(world: &World, changed: &[Change]) -> BTreeSet<CellKey> {
    // Many of them are one thing's way, and near each other.
    let near = |p: Pos| p.cell(FINEST).map(|c| c.c);
    // What lies nowhere has the whole space for its way, and touches nothing.
    let lies = |c: &&Change| c.lo.chunk_index() != [i64::MIN + 1; 3];
    let mut all: Vec<&Change> = changed.iter().filter(lies).collect();
    all.sort_by_key(|c| (near(c.lo), near(c.hi)));
    all.dedup_by_key(|c| (near(c.lo), near(c.hi)));
    let mut out = BTreeSet::new();
    for c in all {
        let reaches = |of: &CellKey| {
            let Some((lo, edge)) = of.min_corner().zip(cell_size(of.level)) else { return true };
            let (from, to) = ((c.lo - lo).0, (c.hi - lo).0);
            let out = super::telling::STRIP + edge / 8.0;
            (0..3).all(|a| to[a] >= -out && from[a] <= edge + out)
        };
        out.extend(world.cells_held(&reaches, &reaches));
    }
    out
}

/// Two changes that lie in the same cells of this level are looked at as one: they are a metre wide.
const FINEST: i32 = -10;

/// Fills in [`Noted::now`]: of each cell that the rest names, its hash with that of what happened in it. One that isn't here, or
/// is partly a guess, is like nobody else's, but for one that was empty ([`is_empty`]). In [`Noted::boxes`] only those that aren't certainly empty are looked at and named.
///
/// `before`: what this machine put its world together with, which is in `out` already.
fn hash_noted(world: &World, side: &BTreeSet<MemberKey>, before: &[Arc<Noted>], out: &mut Noted) {
    let mut happened: BTreeMap<CellKey, Vec<(Frame, Hash)>> = BTreeMap::new();
    for (c, f, what) in &out.happened {
        happened.entry(*c).or_default().push((*f, *what));
    }
    let present = out.present.iter().map(|(c, _)| *c);
    // Time ran, too, wherever a group reached that somebody was at.
    let groups = out.groups.iter().flat_map(|(cells, _)| cells.iter().copied());
    let mut all: BTreeSet<CellKey> =
        present.chain(groups).chain(happened.keys().copied()).chain(out.started.keys().copied()).collect();
    let (boxes, here) = (std::mem::take(&mut out.boxes), world.here());
    all.extend(held_in(world, &boxes));
    let named = out.now.keys().chain(&out.unsaid).chain(world.open().cells.keys());
    all.extend(named.filter(|c| boxes.holds(c)));
    if !here.is_all() {
        all.extend(boxes.cells().filter(|c| !here.has(c)));
    }
    let (now, nothing) = (world.cells_now(), Noted::nothing());
    for c in all {
        let is = now.hash(&c);
        // Also what others told of comes in without anything happening here (@chunks-reviewer).
        let was = out.now.get(&c).copied().or_else(|| before.iter().find_map(|n| n.says(&c)));
        out.unsaid.remove(&c);
        if !happened.contains_key(&c) && is_empty(&is, was.as_ref()) && now.is_empty(&c) {
            // In a box that goes without saying.
            if boxes.holds(&c) {
                out.now.remove(&c);
            } else {
                out.now.insert(c, nothing);
            }
            continue;
        }
        let mut h = Hasher::new("pe-replica a cell and what happened in it");
        match is {
            CellHash::Is(hash) => _ = h.write(&hash.0),
            CellHash::Empty => _ = h.write_u8(1),
            CellHash::Open(_) | CellHash::NotHere => side.iter().for_each(|m| _ = h.write(&m.0)),
        }
        let mut of = happened.remove(&c).unwrap_or_default();
        of.sort_unstable();
        of.dedup();
        of.iter().for_each(|(f, what)| _ = h.write(&f.0.to_le_bytes()).write(&what.0));
        out.now.insert(c, h.finish());
    }
    out.boxes = boxes;
}

/// No game ever comes to this frame: at 60 a second it takes billions of years. Whoever stamps an action for a later one, up to the last there is, has a changed game. It never happens, and nothing may be counted on
/// from there. Not the present: to somebody who is behind, the others' actions of just now are ahead of it (@chunks-reviewer).
pub(super) const NO_GAME: Frame = Frame(u64::MAX / 2);

/// Whether this may do something where its author isn't. Hands reach only what is near; a push is refused there, and leaves its mark all the same.
fn counts_far_away(e: &SignedEntry) -> bool {
    let is_push = || matches!(pe_world::Input::decode(&e.entry.payload), Some(pe_world::Input::Push { .. }));
    is_on_purpose(e) || e.entry.class == Class::Input && is_push()
}

/// What a place is said to have by now in which somebody was, or did something, whose notes nobody gives. Nobody else gives the same hash for it.
pub(super) fn hash_of_nobodys_notes(who: &MemberKey) -> Hash {
    Hash::of("pe-replica what somebody did that nobody noted", &who.0)
}

impl<W: WorldModel<Saved = World> + Clone> ReplicaImpl<W> {
    /// `were`, where `who` was whose own notes nobody gives, and with it what they did that counts from any distance, and the places of that. Without it, an edit of something far from everybody was in no plan: it
    /// was never done here, and nobody asked for its place either (`far_e6`, @world-model).
    ///
    /// `acts` are done here one after the other, to what both sides had as they parted, and those of `who` noted as in a step ([`super::notes::Notes`]): where what each is about lay before and after it, with all that
    /// went along, and where it puts or makes something. Those of others belong to it, since one may be about what somebody else made (@chunks-reviewer). What this side did meanwhile isn't in it, nor what moved by
    /// itself: so one that is refused for want of that counts where it would have put something as well (@engine-architect). It costs these actions and what they move, whatever else there is, and nothing without any.
    pub(super) fn with_acts_far_away(&self, who: &MemberKey, from: Frame, acts: &[&SignedEntry], were: Noted) -> Noted {
        let counts = |e: &&SignedEntry| (from..NO_GAME).contains(&e.entry.stamp) && counts_far_away(e);
        let mut acts: Vec<&SignedEntry> = acts.iter().copied().filter(counts).collect();
        if !acts.iter().any(|e| e.entry.author == *who) {
            return were;
        }
        acts.sort_by_key(|e| (e.entry.stamp, e.entry.chain, e.entry.seq));
        let parted = self.states_of_past().range(..=from).next_back().map(|(_, (w, _))| w.clone());
        let Some(mut w) = parted.or_else(|| self.world.pe_world().cloned()) else { return were };
        let (mut out, hash) = (were, hash_of_nobodys_notes(who));
        let mut places = w.places_aside();
        for e in acts {
            let (f, payload) = (e.entry.stamp, &e.entry.payload);
            let about = pe_world::here::about(e.entry.class, payload);
            let common = about.is_none();
            let about = about.unwrap_or_default();
            let pos = |w: &World, x: &ObjectId| w.store().world_transform(*x).map(|t| t.pos);
            let mut lay: Vec<(ObjectId, Pos)> = about.named.iter().filter_map(|x| Some((*x, pos(&w, x)?))).collect();
            let was = places.clone();
            let (_, fp) = if e.entry.class == Class::Edit { w.apply_edit(f, e) } else { w.apply_input(f, e) };
            places.follow(&w);
            if e.entry.author != *who {
                continue;
            }
            // What went along is what lies elsewhere now, and not all that hangs below.
            let (homes, things) = places.differ(&was);
            let mut did: BTreeSet<ObjectId> = homes.into_iter().chain(things).collect();
            did.extend(fp.created.iter().chain(&fp.removed));
            did.extend(fp.rows.iter().map(|r| r.0).chain(fp.reparented.iter().map(|r| r.0)));
            lay.extend(did.iter().chain(&about.named).filter_map(|x| Some((*x, pos(&w, x)?))));
            let of = did.iter().chain(&about.named);
            let mut cells: BTreeSet<CellKey> =
                of.flat_map(|x| [was.cell(*x), places.cell(*x), w.went_from(*x)]).flatten().collect();
            for x in &about.named {
                let to = pe_world::here::does(payload, *x).puts;
                if let Some((to, c)) = to.zip(was.cell(*x)) {
                    lay.push((*x, to));
                    cells.extend(to.cell(c.level));
                }
            }
            for c in &cells {
                out.now.insert(*c, hash);
            }
            out.changed.extend(lay.into_iter().map(|(id, p)| Change { id, from: f, lo: p, hi: p }));
            let act = Act {
                entry: e.id(),
                author: e.entry.author,
                common: common || cells.is_empty() && !did.is_empty(),
                names: about.named.into_iter().collect(),
                reads: about.takes.into_iter().collect(),
                did: did.into_iter().collect(),
                cells: cells.into_iter().collect(),
                needs: Vec::new(),
            };
            noted_in(f, &FrameNotes { acts: vec![act], ..FrameNotes::default() }, &mut out);
        }
        out.as_sent().unwrap_or(out)
    }
}

/// What `n` says of frame `f` alone.
fn noted_in(f: Frame, n: &FrameNotes, out: &mut Noted) {
    let once = Span::new(f, Some(f.next()));
    for a in &n.acts {
        if a.common {
            out.common.push((Common::Anywhere, f));
        }
        for &c in &a.cells {
            out.happened.push((c, f, a.entry.0));
            out.acted.push((c, a.author, once));
            out.reads.extend(a.reads.iter().map(|&x| (c, x, once)));
            // Its verdict may have gone by how much its author has.
            out.counted.push((c, a.author, f));
        }
        out.aimed.extend(a.did.iter().chain(&a.names).map(|&x| (x, f, a.entry.0)));
    }
    for c in &n.counts {
        out.counted.extend(c.made_in.map(|at| (at, c.who, f)));
        if !out.counts.iter().any(|(who, _)| *who == c.who) {
            out.counts.push((c.who, f));
        }
    }
    out.happened.extend(n.scripted.iter().map(|(c, what)| (*c, f, *what)));
    for w in &n.went {
        let lay = out.lay.entry(w.id).or_default();
        if let Some(was) = w.was.filter(|_| lay.is_empty()) {
            out.lay_first.insert(w.id, (f, was));
        }
        lay.push((f, w.is));
        // What came to be there, or no longer is, an action made or removed.
        if let (Some(_), Some(is)) = (w.was, w.is) {
            out.happened.push((is, f, w.what));
        }
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::Offset;
    use pe_seams::presence::{Centres, ORDINARY, Reach};

    use super::*;

    /// A cell that whoever was joined noted as empty stays so where this machine has only a guess of it or doesn't have it, and nowhere else. Red if what they noted isn't asked.
    #[test]
    fn a_place_that_the_other_side_noted_as_empty_stays_so() {
        let (nothing, other) = (Noted::nothing(), Hash([7; 32]));
        for unsure in [CellHash::NotHere, CellHash::Open(Frame(5))] {
            assert!(is_empty(&unsure, Some(&nothing)), "{unsure:?}");
            assert!(!is_empty(&unsure, Some(&other)) && !is_empty(&unsure, None), "{unsure:?}: nobody knows");
        }
        assert!(is_empty(&CellHash::Empty, None) && is_empty(&CellHash::Empty, Some(&other)));
        assert!(!is_empty(&CellHash::Is(other), Some(&nothing)), "something lies there now");
    }

    /// Every cell each of `side` is present in, one by one.
    fn places_of(p: &Presences, side: &BTreeSet<MemberKey>, apart: Frame) -> BTreeMap<(MemberKey, CellKey), Frame> {
        let mut out = BTreeMap::new();
        for (who, range) in p.ranges().filter(|(m, _)| side.contains(*m)) {
            for c in (range.floor()..=MAX_LEVEL).flat_map(|level| range.cells(level)) {
                out.insert((*who, c), range.since(&c).unwrap_or(apart).max(apart));
            }
        }
        out
    }

    fn at(x: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, 1.0, 1.0])).expect("in range")
    }

    /// Two walk to and fro, jump far away now and then, end and go on, and a third one isn't on this side: where they were and since when is the same as with all their places looked at in each frame. Red
    /// with a level looked at only once it is new.
    #[test]
    fn where_a_side_was_is_the_same_as_place_by_place() {
        let who = [1, 2, 3].map(|n| MemberKey([n; 32]));
        let side: BTreeSet<MemberKey> = who[..2].iter().copied().collect();
        for seed in 1..=20u64 {
            let mut n = seed;
            let mut next = |of: u64| {
                n = n.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                (n >> 33) % of
            };
            let mut p = Presences::default();
            p.set_reach(Reach::Cells(1), [], Frame(0));
            let mut x = [10.0f64, 14.0, 80.0];
            let (mut quick, mut slow) = (Present::default(), Holds::new());
            let (mut a, mut b) = (Vec::new(), Vec::new());
            for f in 1..400 {
                let m = next(3) as usize;
                let (was, what) = (x[m], next(40));
                match what {
                    0 => x[m] = next(10_000) as f64,
                    1 => p.end(who[m]),
                    2 => p.go_on(who[m], Frame(f)),
                    _ => x[m] += next(5) as f64 * 0.3 - 0.6,
                }
                let centres = Centres::of(at(x[m]), ORDINARY - 4).expect("a place");
                if p.sign(who[m], centres, what == 0, Frame(f), 60).is_err() {
                    x[m] = was;
                }
                quick.now(Frame(f), (&p, &side, Frame(30)), |c, s| a.push((c, s)));
                let all = places_of(&p, &side, Frame(30));
                slow.now(Frame(f), all, |(_, c): (MemberKey, CellKey), s| b.push((c, s)));
            }
            a.extend(quick.rest());
            b.extend(slow.rest().map(|((_, c), s)| (c, s)));
            assert!(b.len() > 1_000, "it tests nothing");
            assert_eq!(a, b, "seed {seed}");
        }
    }

    /// Two walk for a minute, and in each frame one of them says where they are: where they were is looked through in a moment. The game stands still for it. Red with all their places in each frame.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "release only: it measures (run with --release)")]
    fn where_a_side_was_for_a_minute_takes_a_moment() {
        let who = [1, 2].map(|n| MemberKey([n; 32]));
        let side: BTreeSet<MemberKey> = who.into();
        let mut p = Presences::default();
        p.set_reach(Reach::Cells(2), [], Frame(0));
        let mut all = Vec::new();
        for f in 1..=3_600u64 {
            let x = f as f64 / 40.0;
            let centres = Centres::of(at(x), ORDINARY - 8).expect("a place");
            let _ = p.sign(who[(f % 2) as usize], centres, false, Frame(f), 60);
            all.push(p.clone());
        }
        let begun = std::time::Instant::now();
        let (mut present, mut ended) = (Present::default(), 0);
        for (f, p) in (1..).zip(&all) {
            present.now(Frame(f), (p, &side, Frame(1)), |_, _| ended += 1);
        }
        let took = begun.elapsed();
        println!("{ended} places left and {} held in {took:?}", present.holds.len());
        assert!(ended > 1_000 && present.holds.len() > 5_000, "it tests nothing");
        assert!(took < std::time::Duration::from_millis(500), "{took:?}");
    }
}
