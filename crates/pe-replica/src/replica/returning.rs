//! (Regions, step 4) A replica's side of [`pe_seams::returning`]: its notes and history as they go to others ([`super::noted`],
//! [`super::past`]), the small world on a thread of its own ([`super::again`]), and the result in the running world ([`super::joined`]).

use pe_core::coords::{CellKey, cell_size};
use pe_seams::noted::{Change, Made, Noted, Span};
use pe_seams::presence::{Presences, Trail};
use pe_seams::returning::{
    Begins, Cube, Failed, Left, Newest, OnlyEdited, Own, Ran, Reached, Returns, ToWorkOut, Together, Version, WorksOut,
};
use pe_world::World;
use pe_world::here::{CellState, Known};

use super::again::{About, Again, Begun, Failed as Why, Past, Seed};
use super::cells::{Arrival, things_of};
use super::joined::{Joined, Joins};
use super::past::{PastPart, right_from};
use super::*;

fn why(e: Why) -> Failed {
    match e {
        Why::NoState => Failed::NoState,
        Why::Scripts => Failed::Scripts,
        Why::Open => Failed::Open,
        Why::Refused | Why::Stuck | Why::Lacks | Why::Meets => Failed::Refused,
    }
}

/// `r` as what puts two sides together.
pub(super) fn of<W: WorldModel<Saved = World> + Clone + 'static>(r: &mut ReplicaImpl<W>) -> &mut dyn Returns {
    r
}

/// A small world, or what it takes to make one.
struct Small<W: WorldModel> {
    seed: Seed<W>,
    own: Past,
    /// What came of the other side's, and what is to be worked out, until it begins.
    theirs: Past,
    what: Option<ToWorkOut>,
    until: Frame,
    me: MemberKey,
    /// As the two parted.
    shared: Option<World>,
    /// What the other side noted, and what guests made on both, for the time before.
    noted: Noted,
    made: BTreeMap<Frame, Vec<Made>>,
    /// Both sides' history is one: what it is without some edits is worked out ([`ToWorkOut::without`]).
    one_history: bool,
    apart: Frame,
    again: Option<Again<W>>,
    /// Others of this side were asked for what neither history has where it would begin ([`Self::lacks_at_first`]).
    asked: BTreeSet<Cube>,
}

/// What lies in `cells` in this state, and what of `was` is gone.
fn version(f: Frame, (world, key): (&World, &Keyframe), cells: &[CellKey], was: Option<&World>) -> Option<Version> {
    let of: Vec<Cube> = cells.iter().map(|c| (*c, false)).collect();
    let there = things_of(f, Some(world), key, world.things_in(&of))?;
    let gone = was.map(|w| w.things_in(&of)).unwrap_or_default().into_iter().filter(|x| !world.store().exists(*x));
    let image: Arc<dyn std::any::Any + Send + Sync> = Arc::new(Keyframe::Grouped(there.image));
    let state = StateToSave { world: there.world.snapshot(f), physics: Some(image) };
    Some(Version { state, removed: gone.collect() })
}

impl<W: WorldModel<Saved = World> + Clone> Small<W> {
    fn new(seed: Seed<W>, own: Past, what: ToWorkOut) -> Small<W> {
        let shared = own.states.range(..=what.apart).next_back().map(|(_, (w, _))| w.clone());
        let (until, me) = (what.until, what.me);
        let own = Past { newest: what.newest.clone(), ..own };
        let (theirs, noted, made) = Default::default();
        let (one_history, apart) = (!what.without.is_empty(), what.apart);
        let (what, again, asked) = (Some(what), None, BTreeSet::new());
        Small { seed, own, theirs, what, until, me, shared, noted, made, one_history, apart, again, asked }
    }

    /// The places that neither this machine's history nor the other side's has right at the state they would begin with ([`Again`]), each with that
    /// state's frame. Of three players two may be on one side, and one of them had come to a place only after that: then the third one has it.
    /// Without a word to them it came to nothing time and again (@provenance-eng's traces: 4 places of 595).
    fn lacks_at_first(&self) -> BTreeMap<Cube, Frame> {
        let Some(w) = self.what.as_ref().filter(|w| w.copies.is_empty() && !self.one_history) else {
            return BTreeMap::new();
        };
        let (own, theirs) = (&self.own, &self.theirs);
        let first = theirs.states.keys().next().copied();
        // Where nobody has anything of the other side's, its history is this one's up to the parting.
        let both = |f: &Frame| match first {
            Some(first) => *f < first || theirs.states.contains_key(f),
            None => *f <= w.apart,
        };
        let noted = own.notes.whole_from().max(theirs.notes.whole_from());
        let kept: BTreeSet<Frame> = own.states.keys().copied().filter(|f| *f >= noted && both(f)).collect();
        let lacks = |(c, f): (&CellKey, &Frame)| {
            let k = kept.range(..=f).next_back().copied()?;
            let has = own.has_cell(k, c) || !w.own_only && theirs.has_cell(k, c);
            (!has).then_some(((*c, false), k))
        };
        w.cells.iter().filter(|(c, _)| !w.begun.contains_key(c)).filter_map(lacks).collect()
    }

    fn begin(&mut self) -> Result<&mut Again<W>, Failed> {
        if let Some(w) = self.what.take() {
            let mut theirs = std::mem::take(&mut self.theirs);
            if !w.without.is_empty() {
                // Both sides' history is this machine's own.
                theirs = self.own.clone();
            }
            if theirs.states.is_empty() {
                // Nobody has any of it, or no cell is worked out. Up to the parting both had the same. With a place that only gets its real
                // state there is no other side at all.
                let shared = |f: &Frame| *f <= w.apart || !w.copies.is_empty();
                let shared = self.own.states.iter().filter(|(f, _)| shared(f)).map(|(f, s)| (*f, s.clone()));
                theirs.states = shared.collect();
            }
            let copies = w.copies.into_iter().map(|c| c.0.downcast::<Arrival>()).collect::<Result<Vec<_>, _>>();
            let about =
                About::new(w.apart, w.cells, w.right, w.entries).with_copies(copies.map_err(|_| Failed::Refused)?);
            let of = |b: &Begins| match b {
                Begins::Of(side) => Begun::Of(*side),
                Begins::Empty => Begun::Empty,
                Begins::Any => Begun::Any,
            };
            let about = about.with_begun(w.begun.iter().map(|(c, b)| (*c, of(b))).collect()).without(w.without);
            let about = if w.own_only { about.own_only() } else { about };
            let made = self.seed.begin(about, [self.own.clone(), theirs]).map_err(|(why, _)| why);
            (self.noted, self.made) = (w.theirs, w.made.clone());
            self.again.insert(made.map_err(why)?).counts_for(w.me, w.made);
        }
        self.again.as_mut().ok_or(Failed::Refused)
    }
}

impl<W: WorldModel<Saved = World> + Clone + 'static> WorksOut for Small<W> {
    fn give(&mut self, side: usize, bytes: Option<&[u8]>) -> Result<(), Failed> {
        let refused = |_| Failed::Refused;
        let part = bytes.map(|b| PastPart::from_bytes(b, &self.own)).transpose().map_err(refused)?;
        match (&mut self.again, part) {
            (Some(again), part) if self.one_history => {
                let same = bytes.map(|b| PastPart::from_bytes(b, &self.own)).transpose().map_err(refused)?;
                again.give(0, part).and_then(|()| again.give(1, same)).map_err(refused)
            }
            (Some(again), part) => again.give(side, part).map_err(refused),
            (None, Some(part)) if side == 1 => self.theirs.add(part, &self.own).map_err(refused),
            (None, Some(part)) => {
                let like = self.own.clone();
                self.own.add(part, &like).map_err(refused)
            }
            (None, None) => Ok(()),
        }
    }

    fn run(&mut self, frames: u64) -> Result<Ran, Failed> {
        let (until, one_history) = (self.until, self.one_history);
        if self.again.is_none() {
            // Once each. What came may have taken something out of another place, and then that one is lacking too.
            let mut lacks = self.lacks_at_first();
            lacks.retain(|c, _| self.asked.insert(*c));
            if !lacks.is_empty() {
                return Ok(Ran::Lacks { places: [lacks, BTreeMap::new()], things: BTreeSet::new() });
            }
        }
        let again = self.begin()?;
        match again.run(until, frames) {
            Ok(true) => Ok(Ran::There),
            Ok(false) => Ok(Ran::To(again.frame())),
            Err(Why::Lacks) => {
                let l = again.lacks().clone();
                let mut places = l.places;
                if one_history {
                    // The same is lacking on both, and is asked for once.
                    for (c, f) in std::mem::take(&mut places[1]) {
                        let from = places[0].entry(c).or_insert(f);
                        *from = f.min(*from);
                    }
                }
                Ok(Ran::Lacks { places, things: l.things })
            }
            Err(e) => Err(why(e)),
        }
    }

    fn put_together(
        &mut self,
        own: Own,
        fetch: &BTreeSet<CellKey>,
        gone: &BTreeSet<ObjectId>,
        nowhere: &BTreeSet<CellKey>,
        edited: &OnlyEdited,
    ) -> Result<Together, Failed> {
        let own = own.0.downcast::<Joins<W>>().map_err(|_| Failed::Refused)?;
        let again = self.again.as_mut().ok_or(Failed::Refused)?;
        let mut joined = own.run(again, fetch, gone, (nowhere, edited)).map_err(why)?;
        if let Some(b) = &mut joined.before {
            // What guests made is one sum for both, and where anything is by now the running world says.
            let theirs =
                Noted { guests: vec![], started: Default::default(), real: Default::default(), ..self.noted.clone() };
            b.noted.push(theirs);
            (b.since, b.made) = (self.apart, self.made.clone());
        }
        joined.was = Some(Arc::new(self.own.clone()));
        Ok(Together(Box::new(joined)))
    }

    fn worked(&self) -> BTreeMap<CellKey, Hash> {
        self.again.as_ref().map(Again::cells_worked).unwrap_or_default()
    }

    fn went(&self) -> Vec<BTreeSet<CellKey>> {
        self.again.as_ref().map(Again::went).unwrap_or_default()
    }

    fn lost(&self) -> usize {
        self.again.as_ref().map_or(0, |a| a.lost(&self.own, self.me))
    }

    fn dropped(&self) -> Vec<(MemberKey, ObjectId)> {
        self.again.as_ref().map(Again::dropped).unwrap_or_default()
    }

    fn joined(&self) -> BTreeSet<CellKey> {
        let Some((again, w)) = self.again.as_ref().and_then(|a| Some((a, a.replica().world.part_world()?))) else {
            return BTreeSet::new();
        };
        let places = w.places();
        again.joined().into_iter().filter_map(|x| places.cell(x)).collect()
    }

    fn version(&mut self, cells: &[CellKey]) -> Option<Version> {
        let again = self.again.as_mut()?;
        let (world, key) = again.state()?;
        version(again.frame(), (&world, &key), cells, self.shared.as_ref())
    }
}

/// Every cell of `who`'s range at `p`, on all levels, and those they are linked to.
fn places(p: &Presences, who: &MemberKey) -> BTreeSet<CellKey> {
    let range = p.range(who).into_iter();
    let cells = range.flat_map(|r| (r.floor()..=pe_core::coords::MAX_LEVEL).flat_map(move |level| r.cells(level)));
    cells.chain(p.links(who).map(|(c, _)| c)).collect()
}

/// The space of a cell with what may reach out of it, from corner to corner.
fn space(c: &CellKey) -> Option<(Pos, Pos)> {
    // Below the size of a chunk, that of the chunk: it may name more than there was.
    let up = (-c.level).max(0);
    let whole = CellKey { level: c.level + up, c: c.c.map(|v| v >> up.min(127)) };
    let (lo, edge) = (whole.min_corner()?, cell_size(whole.level)?);
    let out = edge / 8.0;
    Some((lo.checked_sub(Offset([out; 3])).ok()?, lo.checked_add(Offset([edge + out; 3])).ok()?))
}

impl<W: WorldModel<Saved = World> + Clone + 'static> Returns for ReplicaImpl<W> {
    fn apart(&self) -> Option<Frame> {
        ReplicaImpl::apart(self)
    }

    fn reached(&self) -> Frame {
        self.frame
    }

    fn steps_again(&self) -> bool {
        self.late_low().is_some() || ReplicaImpl::steps_again(self) || self.rerun.is_some()
    }

    fn noted(&self, from: Frame, side: &BTreeSet<MemberKey>) -> Option<Noted> {
        if ReplicaImpl::apart(self).is_none() {
            // Somebody else may have missed this player all the same.
            return Some(Noted { since: Noted::NEVER, reaches: self.frame, ..Noted::default() });
        }
        ReplicaImpl::noted(self, from, side)?.as_sent()
    }

    fn where_they_were(&self, who: &MemberKey, from: Frame, acts: &[&SignedEntry], known: Option<&Trail>) -> Noted {
        let mut out = Noted::default();
        // Nobody else gives the same hash for it.
        let hash = Hash::of("pe-replica what somebody did that nobody noted", &who.0);
        let hz = self.rate.hz();
        let start = self.notes().and_then(|n| n.at(from)).map(|n| n.presences.clone());
        let start = start.or_else(|| known.map(|t| t.at(from)));
        let mut start = start.or_else(|| Some(self.world.pe_world()?.presences())).unwrap_or_default();
        // Here time may have ended because of them by then. For them it went on, where they were, whether they signed anything more or not.
        if start.known(who) && start.range(who).is_none() {
            start.go_on(*who, from);
        }
        let mut trail = Trail::new(hz, from, start);
        let mut frames = BTreeSet::from([from]);
        for (f, seq, e) in
            known.into_iter().flat_map(Trail::events).filter(|(f, _, e)| *f >= from && e.is_place_of(who))
        {
            trail.add(f, seq, e.clone());
            frames.insert(f.next());
        }
        for e in acts.iter().map(|e| &e.entry).filter(|e| e.stamp >= from) {
            if let Some(event) = pe_world::presence::event_of(e) {
                trail.add(e.stamp, e.seq, event);
                frames.insert(e.stamp.next());
            }
        }
        let mut cells: BTreeMap<CellKey, Frame> = BTreeMap::new();
        for f in frames {
            for c in places(&trail.at(f), who) {
                // From the first time on: they may have left something that goes on.
                cells.entry(c).or_insert(f);
            }
        }
        for (c, f) in cells {
            let always = Span::new(f, None);
            out.present.push((c, always));
            out.moving.push((c, always));
            out.happened.push((c, f, hash));
            out.now.insert(c, hash);
            if let Some((lo, hi)) = space(&c) {
                out.changed.push(Change { id: ObjectId::NONE, from: f, lo, hi });
            }
        }
        out.as_sent().unwrap_or(out)
    }

    fn give_past(
        &self,
        me: &MemberKey,
        cubes: &[Cube],
        (from, to): (Frame, Frame),
        newest: &Newest,
    ) -> Option<Vec<u8>> {
        // Whoever is slower still needs this side's own history.
        let was = self.was_apart.as_ref().filter(|(at, _)| to <= *at).map(|(_, w)| Past::clone(&w.past));
        let past = was.or_else(|| self.past())?;
        let was_there = |f: Frame, c: &CellKey, known: &Known| {
            // The state at the start of a frame is what the frame before it left.
            let then = past.notes.at(Frame(f.0.saturating_sub(1))).map(|n| &n.presences);
            let then = then.or_else(|| past.notes.at(f).map(|n| n.were.as_ref().unwrap_or(&n.presences)));
            if let Some((w, _)) = past.states.get(&f).filter(|(w, _)| w.holds_all().is_some()) {
                // Whoever comes to a place has an old copy of it at first.
                return right_from(w, c, known).is_some_and(|since| newest.is(&(*c, known.within), since, f));
            }
            // From before the notes both sides have the same.
            then.is_none_or(|p| p.has(me, c))
                || matches!(known.state, CellState::Whole { since } | CellState::Started { since }
                    if newest.is(&(*c, known.within), since, f))
        };
        past.part(cubes, from, to, self.origin, &was_there)?.to_bytes()
    }

    fn has(&self, me: &MemberKey, cell: &CellKey) -> bool {
        let is_there = |w: &World| w.presences().has(me, cell);
        self.world.part_world().is_some_and(|w| match w.holds_all() {
            Some(_) => is_there(w) || w.here().has(cell) && !w.is_old(cell),
            None => w.here().has(cell),
        })
    }

    fn holds_all(&self) -> bool {
        self.world.part_world().is_some_and(|w| w.holds_all().is_some())
    }

    fn work_out(&self, what: ToWorkOut) -> Result<Box<dyn WorksOut>, Failed> {
        let was = self.was_apart.as_ref().filter(|(at, _)| what.anew && *at == what.until);
        let own = if what.anew { was.map(|(_, w)| Past::clone(&w.past)) } else { self.past() };
        Ok(Box::new(Small::new(self.seed(), own.ok_or(Failed::NoState)?, what)))
    }

    fn alone(&self, what: ToWorkOut) -> Result<Box<dyn WorksOut>, Failed> {
        let own = self.past().ok_or(Failed::NoState)?.below(what.apart);
        Ok(Box::new(Small::new(self.seed(), own, what)))
    }

    fn version(&mut self, cells: &[CellKey], apart: Frame) -> Option<Version> {
        let last = self.ring.at_or_before(self.frame).map(|(_, k)| Arc::clone(&k.image));
        let key = self.save_by_group(last.as_deref())?;
        let past = self.past();
        let was = past.as_ref().and_then(|p| p.states.range(..=apart).next_back()).map(|(_, (w, _))| w);
        version(self.frame, (self.world.pe_world()?, &key), cells, was)
    }

    fn kept_before(&self, f: Frame) -> Option<Frame> {
        let of = |p: &Past| p.states.range(..=f).next_back().map(|(k, _)| *k);
        // A state from before the last joining is as good, if that is all there is.
        self.past().and_then(|p| of(&p)).or_else(|| of(&self.was_apart.as_ref()?.1.past))
    }

    fn begins(&self, cells: &BTreeMap<CellKey, Frame>, anew: bool, newest: &Newest) -> Option<BTreeSet<CellKey>> {
        let was = || Some(Past::clone(&self.was_apart.as_ref()?.1.past));
        let own = if anew { was() } else { self.past() };
        let own = Past { newest: newest.clone(), ..own? };
        // As a small world takes them: not from before its notes begin.
        let first = own.notes.whole_from();
        let has = |c: &CellKey, f: Frame| {
            own.states.range(first..=f.max(first)).next_back().is_some_and(|(k, _)| *k <= f && own.has_cell(*k, c))
        };
        Some(cells.iter().filter(|(c, f)| has(c, **f)).map(|(c, _)| *c).collect())
    }

    fn own_until(&self, at: Frame, source: &dyn EntrySource, keep: bool, anew: bool) -> Option<Own> {
        let j = if anew { self.to_join_anew(at)? } else { self.to_join(at, source)? };
        let past = || if anew { Some(Past::clone(&self.was_apart.as_ref()?.1.past)) } else { self.past() };
        Some(Own(Box::new(if keep { j.keeping(past()?) } else { j })))
    }

    fn go_on(
        &mut self,
        with: &Together,
        reached: &[Reached],
        stays: Option<&BTreeSet<CellKey>>,
        heads: Vec<ChainHead>,
        source: &dyn EntrySource,
    ) -> Option<Hash> {
        let joined = with.0.downcast_ref::<Joined<World>>()?.clone();
        if let Some(stays) = stays {
            self.leave_out(&joined, stays);
        }
        self.go_on_joined(joined, reached, heads, source).ok()
    }

    fn is_in(&self, root: Hash) -> Option<bool> {
        self.has_joined(root)
    }

    fn is_heard_again(&mut self, who: MemberKey, from: Frame) {
        ReplicaImpl::is_heard_again(self, who, from);
    }

    fn is_together(&mut self, who: &MemberKey) {
        ReplicaImpl::is_together(self, who);
    }

    fn together(&mut self) {
        ReplicaImpl::together(self);
    }

    fn forget_before(&mut self) {
        ReplicaImpl::forget_before(self);
    }

    fn used_since(&mut self, from: Option<Frame>) {
        ReplicaImpl::used_since(self, from);
    }

    fn may_leave_out_from(&mut self, from: Option<Frame>) {
        ReplicaImpl::may_leave_out_from(self, from);
    }

    fn left_by(&self, edits: &BTreeSet<EntryRef>, from: Frame) -> Option<Left> {
        let mut left = super::without::left_by(self.sure_notes()?, edits, from)?;
        // A cell that came here only later has nothing from before the edit to begin with.
        let (past, now) = (self.past()?, self.world.pe_world()?);
        let had =
            |c: &CellKey, f: Frame| past.states.range(..=f).next_back().is_some_and(|(_, (w, _))| w.here().has(c));
        for (c, f) in std::mem::take(&mut left.cells) {
            if !now.here().has(&c) {
                // Whoever has it works it out.
            } else if had(&c, f) {
                left.cells.insert(c, f);
            } else {
                left.came_later.insert(c);
            }
        }
        Some(left)
    }
}
