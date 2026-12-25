//! (Regions, step 4) What this machine wrote down of the time apart ([`super::notes`]), as the two sides sort their cells by it
//! ([`Noted`]). It names more rather than less.
//!
//! **A script that may read anything counts as having searched everywhere,** as long as it says no more of what it read. So whatever
//! the other side changed counts in its cell.
//!
//! Not from here: how new what this side has is of the cells that the other one began without their real state ([`Noted::real`]). That
//! follows from who had them last.

use pe_core::coords::{CellKey, MAX_LEVEL};
use pe_seams::Hasher;
use pe_seams::noted::{Change, Common, Edited, HowNew, Noted, Span};
use pe_seams::presence::{ALL_FROM, Presences};
use pe_world::open::CellHash;

use super::notes::FrameNotes;
use super::*;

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

/// Every cell each of `side` was present in, with since when, but not before `apart`.
fn places_of(p: &Presences, side: &BTreeSet<MemberKey>, apart: Frame) -> BTreeMap<(MemberKey, CellKey), Frame> {
    let mut out = BTreeMap::new();
    for (who, range) in p.ranges().filter(|(m, _)| side.contains(*m)) {
        for c in (range.floor()..=MAX_LEVEL).flat_map(|level| range.cells(level)) {
            out.insert((*who, c), range.since(&c).unwrap_or(apart).max(apart));
        }
    }
    out
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// What this side noted since `apart`, the first frame that the two don't share. `side`: the players on it, those who could hear
    /// each other all the time. `None` while some of it is still to be stepped again.
    ///
    /// From before anybody fell silent here ([`Self::apart`]) nothing is noted, and nor is what was done before this machine came to have the world as it
    /// is ([`Self::knows_from`]). Whoever asks may name an earlier frame: most often only because they ask from a while before the first action that they
    /// held back, and until this side parted both have the same. But they may lack what somebody did here before that. So it says from when
    /// on it names all there was ([`Noted::since`]). `None` too for a frame that this machine hasn't reached: it can't say that nothing
    /// happened.
    pub fn noted(&self, apart: Frame, side: &BTreeSet<MemberKey>) -> Option<Noted> {
        let apart = self.apart.map_or(apart, |first| first.max(apart));
        (apart <= self.frame).then_some(())?;
        let notes = self.sure_notes()?;
        let world = self.world.pe_world()?;
        let since = apart.max(notes.whole_from()).max(self.knows_from());
        let mut out = Noted { since, reaches: self.frame, ..Noted::default() };
        let (mut present, mut moving, mut groups) = (Holds::new(), Holds::new(), Holds::new());
        let (mut ran, mut read, mut looked) = (Holds::new(), Holds::new(), Holds::new());
        let mut wrote = Holds::new();
        let mut written: Vec<(ObjectId, Span)> = Vec::new();
        let everywhere = [i64::MIN + 1, i64::MAX].map(|c| Pos::at_chunk([c; 3]).expect("in range"));
        let mut last: Option<&FrameNotes> = None;
        for (f, n) in notes.frames(apart, self.frame) {
            // Whoever left somewhere in the first frame of all was there as the two parted. The other side never heard that, and time ran on
            // there for it: so it isn't the same on both, though nobody did anything there.
            if let Some(were) = n.were.as_ref().filter(|_| last.is_none()) {
                present
                    .now(f, places_of(were, side, apart), |(_, c): (MemberKey, CellKey), s| out.present.push((c, s)));
            }
            if last.is_none_or(|l| l.presences != n.presences) {
                // Whoever left a cell in this frame may have been there for it.
                let end = f.next();
                let places = places_of(&n.presences, side, apart);
                present.now(end, places, |(_, c): (MemberKey, CellKey), s| out.present.push((c, s)));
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
            self.noted_in(f, n, &mut out);
            // As in [`Self::hangs`], for what was taken off or went.
            out.reads.extend(n.hung.iter().map(|&(c, x)| (c, x, Span::new(apart, Some(f.next())))));
        }
        written.extend(wrote.rest());
        out.present.extend(present.rest().map(|((_, c), s)| (c, s)));
        out.moving.extend(moving.rest());
        out.groups.extend(groups.rest());
        out.scripts.extend(ran.rest().map(|((c, id), s)| (c, id, s)));
        out.reads.extend(read.rest().map(|((c, x), s)| (c, x, s)));
        out.searched.extend(looked.rest().map(|(c, s)| (c, everywhere[0], everywhere[1], s)));

        self.hangs(apart, &mut out);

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
        if !world.here().is_all() {
            // Everybody on this side has the same table of these. Those from before that both sides have.
            for (c, _) in world.started_in((Frame(apart.0.saturating_sub(1)), self.frame)) {
                if let Some(b) = world.began(&c) {
                    out.started.insert(c, b.copy.map_or(HowNew::Empty, |k| HowNew::of(k.step, k.hash)));
                }
            }
        }
        if world.holds_all().is_some() {
            // What went somewhere has that noted by itself. Where only somebody else of this side is, they have the real one, and name it.
            let is_right = |c: &CellKey| c.level < ALL_FROM && !world.is_old(c);
            let there: BTreeSet<CellKey> = out.present.iter().map(|(c, _)| *c).filter(is_right).collect();
            let things = world.things_in(&there.into_iter().map(|c| (c, false)).collect::<Vec<_>>());
            let places = world.places();
            let stood =
                things.into_iter().filter(|x| !out.lay.contains_key(x)).filter_map(|x| Some((x, places.cell(x)?)));
            out.stood = stood.collect();
        }
        out.guests.extend(notes.made_from(apart));
        // Before the last joining this side was two, and what the other one noted counts as this one's.
        self.before.iter().flat_map(|b| &b.noted).for_each(|n| out.with(n.clone()));
        // A place that came in since has all there is, with what came into it before.
        let missing = out.happened.iter().map(|h| h.0).filter(|c| !world.here().is_all() && !world.here().has(c));
        out.lacks = missing.collect();
        self.hash_noted(side, &mut out)?;
        Some(out)
    }

    /// What hangs below something in another cell is noted as reading it: whoever changes or deletes that somewhere else does it to what hangs
    /// there too, and may not even know of it. Of the cells in which time ran for this side: elsewhere it goes by the tables of what
    /// went, once time runs there. It costs what lies in those.
    fn hangs(&self, apart: Frame, out: &mut Noted) {
        let Some(world) = self.world.pe_world().filter(|w| w.in_parts()) else { return };
        let ran = out.present.iter().map(|(c, _)| *c).chain(out.groups.iter().flat_map(|(g, _)| g.iter().copied()));
        let ran: BTreeSet<CellKey> = ran.collect();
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

    /// Fills in [`Noted::now`]: of each cell that the rest names, its hash with that of what happened in it. One that isn't here, or
    /// is partly a guess, is like nobody else's. `None` without a world of places.
    pub fn hash_noted(&self, side: &BTreeSet<MemberKey>, out: &mut Noted) -> Option<()> {
        let world = self.world.pe_world()?;
        let mut happened: BTreeMap<CellKey, Vec<(Frame, Hash)>> = BTreeMap::new();
        for (c, f, what) in &out.happened {
            happened.entry(*c).or_default().push((*f, *what));
        }
        let present = out.present.iter().map(|(c, _)| *c);
        // Time ran, too, wherever a group reached that somebody was at.
        let groups = out.groups.iter().flat_map(|(cells, _)| cells.iter().copied());
        let all: BTreeSet<CellKey> =
            present.chain(groups).chain(happened.keys().copied()).chain(out.started.keys().copied()).collect();
        let now = world.cells_now();
        for c in all {
            let mut h = Hasher::new("pe-replica a cell and what happened in it");
            match now.hash(&c) {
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
        Some(())
    }

    /// What `n` says of frame `f` alone.
    fn noted_in(&self, f: Frame, n: &FrameNotes, out: &mut Noted) {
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
            if let Some(e) = &a.only_edited {
                out.aimed.extend(e.things.iter().map(|&x| (x, f, a.entry.0)));
                if !a.common && !a.cells.is_empty() {
                    out.edits.push(Edited { at: f, what: a.entry.0, read: e.read.clone() });
                }
            }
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
            // What came to be there, or no longer is, an action made or removed. And what only edits brought there is in their own lines for both places.
            if let (Some(_), Some(is), false) = (w.was, w.is, n.edited.contains(&w.id)) {
                out.happened.push((is, f, w.what));
            }
        }
    }
}
