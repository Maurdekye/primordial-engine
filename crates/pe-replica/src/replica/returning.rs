//! (Regions, step 4) A replica's side of [`pe_seams::returning`]: its notes and history as they go to others ([`super::noted`],
//! [`super::past`]), the small world on a thread of its own ([`super::again`]), and the result in the running world ([`super::joined`]).

use pe_core::coords::{CellKey, cell_size};
use pe_seams::noted::{Change, Made, Noted, Span};
use pe_seams::presence::Trail;
use pe_seams::returning::{
    Begins, Cube, Failed, GivesPast, LeavesOut, Left, Newest, Own, Ran, Reached, Returns, ToWorkOut, Together, Version,
    WorksOut,
};
use pe_world::World;
use pe_world::here::{CellState, Known};

use super::again::{About, Again, Begun, Failed as Why, Past, Seed};
use super::cells::{Arrival, things_of};
use super::joined::{Joined, Joins};
use super::past::PastPart;
use super::*;

fn why(e: Why) -> Failed {
    match e {
        Why::NoState => Failed::NoState,
        Why::Scripts => Failed::Scripts,
        Why::Open => Failed::Open,
        w @ (Why::Refused | Why::Stuck | Why::Lacks | Why::Meets) => {
            println!("REFUSED: {w:?}");
            Failed::Refused
        }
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
    /// The places that a side was asked for, since nobody had them as they were to begin.
    asked: BTreeSet<CellKey>,
    /// [`ToWorkOut::for_all`]
    for_all: BTreeSet<CellKey>,
    /// Those of them that nobody there had either ([`WorksOut::nobody_had`]).
    nobody_had: BTreeSet<CellKey>,
    /// [`Ran::CantBegin`].
    cant_begin: BTreeSet<CellKey>,
    again: Option<Again<W>>,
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
        let for_all = what.for_all.clone();
        let (what, asked, nobody_had, again) = (Some(what), BTreeSet::new(), BTreeSet::new(), None);
        let cant_begin = BTreeSet::new();
        Small {
            seed,
            own,
            theirs,
            what,
            until,
            me,
            shared,
            noted,
            made,
            one_history,
            apart,
            asked,
            for_all,
            nobody_had,
            cant_begin,
            again,
        }
    }

    /// Makes it, if it isn't there yet. If not all that it begins with is here: the places that are to be asked for, by side. In a world with every place, what this player
    /// has of one may be a copy, and somebody else of their side was in it last (536 part 7). And of the other side's history nothing may be here yet that has a place as they had it (701, case 4): it was given up
    /// for that each time, with the same outcome. Whoever isn't there any more can't say. Then what went to such a place waits in it, as in one that
    /// nobody has.
    fn begin(&mut self) -> Result<[BTreeMap<CellKey, Frame>; 2], Failed> {
        if let Some(w) = self.what.clone() {
            let mut theirs = self.theirs.clone();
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
            // Whatever else is worked out has no plan that could leave a place to somebody.
            let is_return = w.copies.is_empty() && w.without.is_empty() && !w.anew;
            let copies = w.copies.into_iter().map(|c| c.0.downcast::<Arrival>()).collect::<Result<Vec<_>, _>>();
            let about = About::new(w.apart, w.cells, w.right, w.entries)
                .with_copies(copies.map_err(|_| why(super::again::refused(file!(), line!())))?);
            let of = |b: &Begins| match b {
                Begins::Of(side) => Begun::Of(*side),
                Begins::Empty => Begun::Empty,
                Begins::Any => Begun::Any,
            };
            // Of a place that is only put right, or goes on without an edit, there is no other side, and what a side has alone nobody else can give.
            let asks = about.copies.is_empty() && w.without.is_empty() && !w.own_only;
            let about = about.without(w.without);
            let about = if w.own_only { about.own_only() } else { about };
            let mut begun: BTreeMap<CellKey, Begun> = w.begun.iter().map(|(c, b)| (*c, of(b))).collect();
            let made = loop {
                let past = [self.own.clone(), theirs.clone()];
                match self.seed.begin_or_lack(about.clone().with_begun(begun.clone()), past) {
                    Ok(again) => break again,
                    Err((Why::Lacks, places)) if asks => {
                        let mut new = places.clone();
                        new.iter_mut().for_each(|of| of.retain(|c, _| !self.asked.contains(c)));
                        if new.iter().any(|of| !of.is_empty()) {
                            self.asked.extend(new.iter().flat_map(BTreeMap::keys));
                            return Ok(new);
                        }
                        let places: BTreeSet<CellKey> = places.into_iter().flat_map(BTreeMap::into_keys).collect();
                        self.nobody_had.extend(&places);
                        begun.extend(places.into_iter().map(|c| (c, Begun::Any)));
                    }
                    Err((Why::Lacks, places)) => {
                        println!(
                            "NOSTATE 20: {} places that nobody has: {:?}",
                            places.len(),
                            places.iter().take(8).collect::<Vec<_>>()
                        );
                        if w.own_only {
                            self.cant_begin = places.into_iter().flat_map(BTreeMap::into_keys).collect();
                        }
                        return Err(Failed::NoState);
                    }
                    Err((e, _)) => return Err(why(e)),
                }
            };
            if is_return && !made.guesses().is_empty() {
                self.cant_begin = made.guesses().clone();
                return Err(Failed::Open);
            }
            (self.what, self.theirs) = (None, Past::default());
            (self.noted, self.made) = (w.theirs, w.made.clone());
            self.again.insert(made).counts_for(w.me, w.made);
        }
        Ok(Default::default())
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
        let lacks = match self.begin() {
            Err(_) if !self.cant_begin.is_empty() => {
                return Ok(Ran::CantBegin(std::mem::take(&mut self.cant_begin)));
            }
            lacks => lacks?,
        };
        if lacks.iter().any(|of| !of.is_empty()) {
            let places = lacks.map(|of| of.into_iter().map(|(c, f)| ((c, false), f)).collect());
            return Ok(Ran::Lacks { places, things: BTreeSet::new() });
        }
        let again = self.again.as_mut().ok_or_else(|| why(super::again::refused(file!(), line!())))?;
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
    ) -> Result<Together, Failed> {
        let own = own.0.downcast::<Joins<W>>().map_err(|_| why(super::again::refused(file!(), line!())))?;
        let again = self.again.as_mut().ok_or_else(|| why(super::again::refused(file!(), line!())))?;
        let mut joined = own.for_all(self.for_all.clone()).run(again, fetch, gone).map_err(why)?;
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

    fn guesses_from_before(&self, fetch: &BTreeSet<CellKey>) -> BTreeSet<CellKey> {
        self.again.as_ref().map(|a| a.guesses_from_before(fetch)).unwrap_or_default()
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

    fn nobody_had(&self) -> BTreeSet<CellKey> {
        self.nobody_had.clone()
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
        let known = known.into_iter().flat_map(Trail::events).filter(|(f, _, e)| *f >= from && e.is_place_of(who));
        let mut events: Vec<_> = known.map(|(f, seq, e)| (f, seq, e.clone())).collect();
        let acts = acts.iter().map(|e| &e.entry).filter(|e| e.stamp >= from);
        events.extend(acts.filter_map(|e| Some((e.stamp, e.seq, pe_world::presence::event_of(e)?))));
        let frames: BTreeSet<Frame> = events.iter().map(|(f, ..)| f.next()).chain([from]).collect();
        trail.add_all(events);
        let mut cells: BTreeMap<CellKey, Frame> = BTreeMap::new();
        // From the first time on: they may have left something that goes on. So a level counts only where they hadn't been on it yet.
        let mut seen: BTreeSet<_> = BTreeSet::new();
        trail.along(frames, |f, p| {
            if let Some(range) = p.range(who) {
                for level in (range.floor()..=pe_core::coords::MAX_LEVEL).filter(|l| seen.insert((*l, range.span(*l))))
                {
                    range.cells(level).for_each(|c| _ = cells.entry(c).or_insert(f));
                }
            }
            p.links(who).for_each(|(c, _)| _ = cells.entry(c).or_insert(f));
        });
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

    fn gives_past(
        &self,
        me: &MemberKey,
        cubes: &[Cube],
        (from, to): (Frame, Frame),
        newest: &Newest,
    ) -> Option<GivesPast> {
        // Whoever is slower still needs this side's own history.
        let was = self.was_apart.as_ref().filter(|(at, _)| to <= *at).map(|(_, w)| Past::clone(&w.past));
        let past = was.or_else(|| self.past())?;
        let (me, cubes, newest, origin) = (*me, cubes.to_vec(), newest.clone(), self.origin);
        Some(Box::new(move || {
            let was_there = |f: Frame, c: &CellKey, known: &Known| {
                // The state at the start of a frame is what the frame before it left.
                let then = past.notes.at(Frame(f.0.saturating_sub(1))).map(|n| &n.presences);
                let then = then.or_else(|| past.notes.at(f).map(|n| n.were.as_ref().unwrap_or(&n.presences)));
                // From before the notes both sides have the same.
                then.is_none_or(|p| p.has(&me, c))
                    || matches!(known.state, CellState::Whole { since } | CellState::Started { since }
                        if newest.is(&(*c, known.within), since, f))
            };
            past.part(&cubes, from, to, origin, &was_there)?.to_bytes()
        }))
    }

    fn has(&self, cell: &CellKey) -> bool {
        self.world.part_world().is_some_and(|w| w.here().has(cell))
    }

    fn empty_as_of(&self, cells: &BTreeSet<CellKey>, at: Frame) -> BTreeSet<CellKey> {
        // The kept states around that frame, as [`ReplicaImpl::past`] takes them, but without a copy of all of it.
        let kept = self.ring.frames().filter_map(|f| Some((f, self.ring.get(f)?)));
        let kept = kept.chain(self.first.iter().map(|(f, k)| (*f, k))).filter(|(f, k)| self.key_current(*f, k));
        let derived = self.derived.iter().map(|(f, k)| (*f, k)).filter(|(f, k)| self.derived_current(*f, k));
        let (mut then, mut next): (Option<(Frame, &World)>, Option<(Frame, &World)>) = (None, None);
        for (f, k) in kept.chain(derived) {
            if f <= at && then.is_none_or(|(g, _)| f > g) {
                then = Some((f, &k.world));
            } else if f > at && next.is_none_or(|(g, _)| f < g) {
                next = Some((f, &k.world));
            }
        }
        let (Some((_, then)), Some(now)) = (then, self.world.pe_world()) else { return BTreeSet::new() };
        let mut out: BTreeSet<CellKey> = cells.iter().filter(|c| then.here().has(c)).copied().collect();
        for w in [then].into_iter().chain(next.map(|(_, w)| w)) {
            let lies = w.cells_now();
            out.retain(|c| lies.is_empty(c));
        }
        // By now it is no guess either: that would never end if it weren't fetched (@chunks-reviewer).
        let lies = now.cells_now();
        out.retain(|c| lies.hash(c) == pe_world::open::CellHash::Empty);
        out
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

    fn has_past(&self) -> bool {
        self.sure_notes().is_some()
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
        // Nor from one that only this machine keeps, as that at which it began after the parting: a small world takes only what both sides have a state of. A place that had come by then was planned here for
        // good, and never had a beginning (case 44, 718).
        let (apart, every) = (ReplicaImpl::apart(self), self.sig_interval().max(1));
        let is_common = |k: Frame| apart.is_none_or(|apart| k <= apart) || k.0.is_multiple_of(every);
        let has = |c: &CellKey, f: Frame| {
            let mut before = own.states.range(first..=f.max(first)).rev().map(|(k, _)| *k);
            before.find(|k| is_common(*k)).is_some_and(|k| k <= f && own.has_cell(k, c))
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
        out: Option<LeavesOut<'_>>,
        heads: Vec<ChainHead>,
        source: &dyn EntrySource,
    ) -> Option<Hash> {
        let joined = with.0.downcast_ref::<Joined<World>>()?.clone();
        if let Some(out) = out {
            self.leave_out(&joined, out);
        }
        let first = out.filter(|o| !o.once_more).map(|o| (Arc::new(o.cells.clone()), joined.key()));
        let root = self.go_on_joined(joined, reached, heads, source).ok()?;
        self.joins_out = first.map(|(cells, key)| (root, cells, key));
        Some(root)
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

    fn partings(&self) -> usize {
        self.parted_at.len()
    }

    fn shares_up_to(&mut self, at: Frame, partings: usize) {
        ReplicaImpl::shares_up_to(self, at, partings);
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
