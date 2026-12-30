//! (Regions, step S; `42-opening-a-part.md` 4) A place of a domain that nobody has loaded comes from the domain's file, by the
//! same way as from another player: as an [`Arrival`]. The file has what pe-world's
//! [`SavedPlace`](pe_world::savelog::SavedPlace) makes a world of; here it gets its physics, the piles as they were saved
//! and everything else at rest, as a home is opened.

use pe_physics::PileRows;
use pe_seams::presence::walking::{Came, CellAsk, Gave, Left, NotTaken, Says, Wanted, Zone};
use pe_seams::presence::{Centres, ORDINARY};
use pe_seams::{Answer, BuildPlace, CellCopy, CellKey, LeftBehind, NotPutIn, Places, Sealed, WakePlace};
use pe_world::World;
use pe_world::here::{CellState, Known, covers};
use pe_world::savelog::SavedPlace;

use super::by_group::groups_of;
use super::cells::{Arrival, ArriveError};
use super::stood::{CAUGHT_UP, FixedAround, StoodStill, lies_elsewhere};
use super::*;

/// Builds places from the domain's file with one replica's settings, on whatever thread ([`Self::build`]).
pub struct FromFile<W: WorldModel> {
    world: W,
    config: ReplicaConfig,
}

impl<W: WorldModel<Saved = World> + Clone + 'static> ReplicaImpl<W> {
    /// With places from the domain's file ([`Replica::places`]).
    pub fn with_places(mut self) -> Self {
        fn of<W: WorldModel<Saved = World> + Clone + 'static>(r: &mut ReplicaImpl<W>) -> &mut dyn Places {
            r
        }
        self.places = Some(of::<W>);
        self
    }
}

impl<W: WorldModel<Saved = World> + Clone + 'static> Places for ReplicaImpl<W> {
    fn builds(&self) -> BuildPlace {
        let from_file = self.from_file();
        Box::new(move |place: Sealed| {
            let place = place.downcast::<SavedPlace>().map_err(|_| "it is no place".to_string())?;
            let (a, refused) = from_file.build(*place).map_err(|e| format!("the physics refuses it: {e:?}"))?;
            Ok((Box::new(a) as Sealed, refused))
        })
    }

    fn keep_state(&mut self, f: Frame) {
        ReplicaImpl::keep_state(self, f);
    }

    fn wake(&self, place: &Sealed, wakes: Frame) -> Option<WakePlace> {
        let a: &Arrival = place.downcast_ref()?;
        let (woken, replaces) = (self.begins(a, wakes, CAUGHT_UP)?, a.replaces);
        let mut older = self.lay_of(&a.cells, false);
        // What an edit made there from the copy's frame on isn't in it, however long nobody has been there: the place may count as unchanged up to a later frame than that. It came to the older copy, though it
        // lay there already as that began to be used. Not what an edit only changed: that may be gone in the copy (@chunks-reviewer). A copy from the domain's file is as of no frame, and one from before this
        // world began may lack an edit that this world never stepped.
        if let Some(w) = self.world.part_world().filter(|_| a.at > Frame(0) && !older.is_empty()) {
            let since = w.edits_from(a.at).take_while(|e| e.at < wakes).flat_map(|e| e.made_new());
            let made: BTreeSet<ObjectId> = since.filter(|x| !a.ids.contains(x)).copied().collect();
            older.values_mut().for_each(|lay| lay.retain(|x| !made.contains(x)));
        }
        let older = Some(older).filter(|lay| !lay.is_empty()).map(Arc::new);
        Some(Box::new(move || Some(Box::new(Arrival { replaces, older, ..woken.run()? }) as Sealed)))
    }

    fn uses_older(&mut self, cells: &BTreeMap<CellKey, Frame>) {
        self.cells.older.retain(|c, _| cells.contains_key(c));
        self.cells.put_there.retain(|c, _| cells.contains_key(c));
        let Some(now) = self.world.part_world() else { return };
        // Each state is looked up once, however many places lie in it: every look compares it with the one before.
        let mut looked_up: BTreeMap<Option<Frame>, pe_world::walk::CellsNow<'_>> = BTreeMap::new();
        for (c, from) in cells {
            if self.cells.older.contains_key(c) || !now.here().has(c) {
                continue;
            }
            // Before anything can have come there because of them. If that is too long ago, the first state after it that is still kept.
            let kept = self.ring.frames().find(|f| f >= from);
            let then = looked_up.entry(kept).or_insert_with(|| {
                let state = kept.and_then(|f| self.ring.get(f)).and_then(|k| W::saved_world(&k.world));
                state.unwrap_or(now).cells_now()
            });
            self.cells.older.insert(*c, then.things_in(&[(*c, false)]));
        }
    }

    fn came_into(&self, cells: &BTreeSet<CellKey>) -> BTreeSet<CellKey> {
        let Some(now) = self.world.part_world() else { return BTreeSet::new() };
        let is_new = |x: &ObjectId, lay: &BTreeSet<ObjectId>| !lay.contains(x) && !now.open().things.contains_key(x);
        // Once for all of them: to look up where everything is costs a millisecond or more, whatever is asked.
        let there = std::cell::OnceCell::new();
        let lies = |c: &CellKey| there.get_or_init(|| now.cells_now()).things_in(&[(*c, false)]);
        let came = |c: &&CellKey| self.cells.older.get(c).is_some_and(|lay| lies(c).iter().any(|x| is_new(x, lay)));
        cells.iter().filter(came).copied().collect()
    }

    fn put_in(&mut self, woken: Sealed) -> Result<usize, NotPutIn> {
        let a = match woken.downcast::<super::wakes::Woke>() {
            Ok(woke) => return self.put_woken(*woke),
            Err(woken) => woken.downcast::<Arrival>().map_err(|_| NotPutIn::NoPlace)?,
        };
        let things = a.ids.len();
        // Of what stands in it is remembered from here on.
        let stands = !a.woke && a.older.is_some();
        let lay: Vec<_> = if stands {
            let its = a.world.cells_now();
            let lies = |c: &CellKey| its.things_in(&[(*c, false)]).intersection(&a.ids).copied().collect();
            a.cells.iter().map(|(c, _)| (*c, lies(c))).collect()
        } else {
            Vec::new()
        };
        let not = |e| match e {
            ArriveError::Whole => NotPutIn::Whole,
            ArriveError::Ahead | ArriveError::TooOld { .. } => NotPutIn::When,
        };
        // One that stands with nothing in it, where nothing lies, changes nothing: it is only known from then on. It goes in as of the last frame that has settled, so all since would be stepped again for it, and
        // the longer nothing settles the more: that kept a slow machine from ever getting there (`l46-1100g`). If a guess has to do with it, it is stepped all the same ([`Self::let_come`]).
        if stands && self.changes_nothing(&a) {
            self.may_begin_at(a.at).map_err(not)?;
            self.let_come(*a, false).map_err(|e| match e {
                NotTaken::Whole => NotPutIn::Whole,
                _ => NotPutIn::When,
            })?;
        } else {
            self.arrive(*a).map_err(not)?;
        }
        self.cells.put_there.extend(lay.iter().cloned());
        self.cells.older.extend(lay);
        Ok(things)
    }

    fn wake_here(&mut self, most: usize) -> Vec<WakePlace> {
        self.jobs_to_wake(most)
    }

    fn waking(&self, cell: &CellKey) -> Option<pe_seams::replica::Wakes> {
        self.is_waking(cell)
    }

    fn kept_behind(&self, last: Frame) -> Option<Frame> {
        self.behind.as_ref()?.newest_given(last)
    }

    fn left_behind(
        &mut self,
        last: Frame,
        now: Frame,
        of: &dyn Fn(&CellKey, bool, Frame) -> Left,
    ) -> Option<LeftBehind> {
        self.had_behind(last, now, of)
    }

    fn own_behind(&mut self, me: MemberKey, last: Frame, of: &dyn Fn(&CellKey, Frame) -> Left) -> Option<Answer> {
        self.answer_behind(me, last, of)
    }

    fn handed(&self, came: &Came<'_>, others_came: &dyn Fn(&CellKey) -> bool) -> Result<Sealed, NotTaken> {
        let mut a = self.read_arrival(came.bytes).map_err(|_| NotTaken::Wrong("bytes that can't be read"))?;
        super::walking::check(&a, came).map_err(NotTaken::Wrong)?;
        for (c, known) in &mut a.cells {
            *known = super::walking::as_of(*known, came.at);
            known.within &= !others_came(c);
        }
        // An older copy of this machine's own may lie there.
        a.replaces = true;
        Ok(Box::new(a))
    }

    fn handed_older(&self, came: &Came<'_>) -> Result<Sealed, NotTaken> {
        self.handed(came, &|_| true)
    }

    fn had_before(&self, cell: &CellKey) -> Option<(Frame, Frame)> {
        let (parted, kept) = self.kept_own(std::slice::from_ref(cell))?;
        let i = kept.cells.binary_search_by(|(c, _)| c.cmp(cell)).ok()?;
        match kept.cells[i].1.state {
            CellState::Whole { since } | CellState::Started { since } => Some((since, *parted)),
            CellState::Coming => None,
        }
    }

    fn own_before(&self, cells: &[CellKey]) -> Option<(Sealed, Frame, Vec<Hash>)> {
        let (_, kept) = self.kept_own(cells)?;
        let known = |c: &CellKey| (*c, Known { state: CellState::Whole { since: kept.at }, within: false });
        let of: Vec<(CellKey, bool)> = cells.iter().map(|c| (*c, false)).collect();
        let ids = kept.world.things_in(&of).into_iter().chain(kept.world.gone_in(&of));
        let a = super::cells::things_of(kept.at, Some(&kept.world), &Keyframe::Grouped(kept.image.clone()), ids)?;
        let a = Arrival { cells: cells.iter().map(known).collect(), replaces: true, ..a };
        // As [`Arrival::hash_of`], for all of them at once: there can be hundreds.
        let nowhere = Zone { centres: Centres::of(Pos::ORIGIN, ORDINARY)?, cells: 0 };
        let hashed = super::walking::hashed(&a)?;
        let now = hashed.cells_now();
        let hash = |c: &CellKey| now.hash_asked(&CellAsk { cell: *c, within: false, have: None }, &nowhere);
        let hashes = cells.iter().map(hash).collect();
        drop(now);
        Some((Box::new(a), kept.at, hashes))
    }

    fn give_before(&self, w: &Wanted<'_>) -> Option<Gave> {
        let had = |a: &&CellAsk| !a.within && self.had_before(&a.cell).is_some();
        let had: BTreeSet<CellKey> = w.cells.iter().filter(had).map(|a| a.cell).collect();
        // What was kept at another return is of another frame and goes by itself: the most of them first, and of as many what was kept last.
        let last = |c: &CellKey| self.own_before.iter().rposition(|(_, a)| a.cells.iter().any(|(x, _)| x == c));
        let mut kept: BTreeMap<usize, Vec<CellKey>> = BTreeMap::new();
        had.iter().filter_map(|c| Some((last(c)?, *c))).for_each(|(n, c)| kept.entry(n).or_default().push(c));
        let (_, cells) = kept.iter().max_by_key(|(n, cells)| (cells.len(), **n))?;
        let (copy, at, hashes) = self.own_before(cells)?;
        let bytes = copy.downcast::<Arrival>().ok()?.to_bytes()?;
        let gives: BTreeMap<CellKey, Hash> = cells.iter().copied().zip(hashes).collect();
        let word = |a: &CellAsk| match gives.get(&a.cell).filter(|_| !a.within) {
            Some(hash) => Says::Here(*hash),
            None if had.contains(&a.cell) => Says::NoRoom,
            None => Says::NotWhole,
        };
        Some(Gave { at, says: w.cells.iter().map(word).collect(), set: Hash::ZERO, rest: Hash::ZERO, bytes })
    }

    fn deleted_since(&self, place: &Sealed, since: Frame) -> (usize, usize) {
        let (Some(a), Some(now)) = (place.downcast_ref::<Arrival>(), self.world.part_world()) else { return (0, 0) };
        let things = || a.ids.iter().filter(|x| a.world.store().exists(**x));
        (things().count(), things().filter(|x| now.deleted_since(**x, since)).count())
    }

    fn is_nothing(&self, place: &Sealed) -> bool {
        let (Some(a), Some(now)) = (place.downcast_ref::<Arrival>(), self.world.part_world()) else { return false };
        let of = || a.cells.iter().map(|(c, known)| (*c, known.within)).collect::<Vec<_>>();
        a.ids.is_empty() && now.things_in(&of()).is_empty()
    }

    fn empty_place(&self, cells: &[CellKey], at: Frame) -> Option<Sealed> {
        // Any state will do: nothing of it comes along but which components there are.
        let last = self.ring.frames().last()?;
        let key = self.ring.get(last)?;
        let a = super::cells::things_of(at, W::saved_world(&key.world), &key.image, [])?;
        let known = |since: Frame| Known { state: CellState::Started { since }, within: false };
        let of = |since: Frame| cells.iter().map(|c| (*c, known(since))).collect::<Vec<_>>();
        let waits = |w: &World| {
            let missing: Vec<_> = cells.iter().filter(|c| !w.here().has(c)).map(|c| (*c, false)).collect();
            !missing.is_empty() && !w.things_in(&missing).is_empty()
        };
        if !self.world.part_world().is_some_and(waits) {
            return Some(Box::new(Arrival { cells: of(at), ..a }));
        }
        // What waits there is as it is in a kept state: of that frame, or the last one before the present.
        let at = at.min(last);
        let begins = self.begins(&Arrival { cells: of(at), at, ..a }, at, Duration::ZERO)?.run()?;
        Some(Box::new(Arrival { cells: of(at), ..begins }))
    }

    fn waits_for(&self, place: &Sealed, wakes: Frame) -> bool {
        let now = self.ring.get(wakes).and_then(|k| W::saved_world(&k.world));
        let (Some(a), Some(now)) = (place.downcast_ref::<Arrival>(), now) else { return false };
        let its: BTreeMap<CellKey, bool> = a.cells.iter().map(|(c, known)| (*c, known.within)).collect();
        let (then, open) = (a.world.places(), now.open());
        let (fixed, moves) = (|x| a.image.has_static(x), |x| a.image.holds(x) && !a.image.has_static(x));
        a.ids.iter().copied().filter(|&x| !moves(x)).any(|x| {
            let elsewhere = then.cell(x).filter(|c| !covers(&its, c));
            // A group may lie far away, where nobody looks: this machine never gets it then.
            elsewhere.is_some_and(|c| open.things.contains_key(&x) || fixed(x) && !now.here().has(&c))
        })
    }

    fn stands(&self, place: &Sealed, at: Frame, real: &dyn Fn(&CellKey) -> bool) -> Option<Sealed> {
        let a: &Arrival = place.downcast_ref()?;
        let (mut stands, now) = (self.standing(a, at, real)?, self.state_of(at)?.0);
        let mut lay = self.lay_of(&stands.cells, true);
        // Whatever lies there and isn't in the copy stays, also if it lay there before that was made: somebody may have thrown it in who is present in no small place, so nobody could ever bring it back
        // (@engine-architect, @chunks-reviewer). But what is on a player goes by whether they are about ([`Arrival::stands`]), and what only an older copy put there goes with that one. One from the domain's file is as of
        // no frame, and may lack what is long gone.
        let own = now.on_players();
        for (c, _) in &stands.cells {
            if a.at > Frame(0) {
                let put = self.cells.put_there.get(c).into_iter().flatten();
                lay.insert(*c, own.iter().chain(put).copied().collect());
            } else if !now.here().has(c) {
                lay.insert(*c, now.things_in(&[(*c, false)]));
            }
        }
        stands.older = Some(Arc::new(lay));
        Some(Box::new(stands))
    }

    fn copy_in(&self, kept: &Sealed, cell: &CellKey) -> Option<CellCopy> {
        kept.downcast_ref::<Arrival>()?.copy_of(cell)
    }

    fn copy_before(&self, cell: &CellKey, (at, to): (Frame, Frame)) -> Option<CellCopy> {
        let (&f, _) = self.given.range(at..=to.max(at)).next_back()?;
        let (world, _) = self.state_of(f)?;
        let known = world.here().known(cell)?;
        let right = matches!(known.state, CellState::Whole { .. })
            && !world.open().cells.contains_key(cell)
            && world.used_since(cell).is_none();
        if !right {
            return None;
        }
        let named = [(*cell, false)];
        let a = self.things_then(f, world.things_in(&named).into_iter().chain(world.gone_in(&named)))?;
        let known = Known { state: CellState::Whole { since: at }, within: false };
        Arrival { cells: vec![(*cell, known)], ..a }.copy_of(cell)
    }

    fn copy_hash(&self, cell: &CellKey, bytes: &[u8]) -> Option<Hash> {
        let a = self.read_arrival(bytes).ok()?;
        let alone = matches!(a.cells[..], [(c, known)] if c == *cell && !known.within);
        if alone { a.hash_of(cell) } else { None }
    }

    fn wake_at_once(&self, place: &Sealed, wakes: Frame) -> Option<WakePlace> {
        let woken = self.begins(place.downcast_ref()?, wakes, Duration::ZERO)?;
        Some(Box::new(move || Some(Box::new(woken.run()?) as Sealed)))
    }
}

impl Arrival {
    /// What a statement says of `cell` alone, by this.
    fn hash_of(&self, cell: &CellKey) -> Option<Hash> {
        let nowhere = Zone { centres: Centres::of(Pos::ORIGIN, ORDINARY)?, cells: 0 };
        let ask = CellAsk { cell: *cell, within: false, have: None };
        Some(super::walking::hashed(self)?.cells_now().hash_asked(&ask, &nowhere))
    }

    /// The state of `cell` alone, with what has to come along ([`Places::copy_in`]).
    fn copy_of(&self, cell: &CellKey) -> Option<CellCopy> {
        // What is said of a cell by itself goes before what is said of a cube around it: the smallest counts.
        let holds = |(c, k): &&(CellKey, Known)| c == cell || k.within && covers(&[(*c, true)].into(), cell);
        let (_, known) = self.cells.iter().filter(holds).min_by_key(|(c, _)| c.level)?;
        let CellState::Whole { since: at } = known.state else { return None };
        let named = [(*cell, false)];
        let ids = self.world.things_in(&named).into_iter().chain(self.world.gone_in(&named));
        let a = super::cells::things_of(self.at, Some(&self.world), &Keyframe::Grouped(self.image.clone()), ids)?;
        let a = Arrival { cells: vec![(*cell, Known { within: false, ..*known })], ..a };
        Some(CellCopy { hash: a.hash_of(cell)?, at, bytes: a.to_bytes()? })
    }
}

impl<W: WorldModel<Saved = World> + Clone> ReplicaImpl<W> {
    /// Whether nothing lies in the places of `a`, in it or here, nor went from there: as of its frame, and now. What was there in between stays there, since nobody is there
    /// for whom time would run, or it was a guess and still is one ([`World::guesses_about`]).
    fn changes_nothing(&self, a: &Arrival) -> bool {
        let its: Vec<_> = a.cells.iter().map(|(c, known)| (*c, known.within)).collect();
        let empty = |w: &World| w.things_in(&its).is_empty() && w.gone_in(&its).is_empty();
        a.ids.is_empty()
            && self.world.part_world().is_some_and(empty)
            && self.state_of(a.at).is_some_and(|(then, _)| empty(then))
    }

    /// `a` begins here, since nobody has it as it is now: [`Self::stood_still`], together with what had come there and waited. Nobody else could
    /// know of that, and it is in no copy.
    fn begins(&self, a: &Arrival, wakes: Frame, most: Duration) -> Option<StoodStill<W>> {
        let key = self.ring.get(wakes)?;
        let state = (W::saved_world(&key.world)?, &*key.image);
        let along = super::cells::came_before(wakes, a, state);
        let elsewhere = (&BTreeSet::new(), lies_elsewhere(a, (state.0, groups_of(state.1)?), self.cells.arrivals.me()));
        self.stood_from((a, along.as_ref()), state, wakes, most, elsewhere, &mut FixedAround::default())
    }

    /// For a place from the file. It costs references.
    pub fn from_file(&self) -> FromFile<W> {
        FromFile { world: self.world.clone(), config: self.config.clone() }
    }
}

impl<W: WorldModel<Saved = World> + Clone> FromFile<W> {
    /// `place` as an arrival, for [`ReplicaImpl::stood_still`]: it says when time stopped there by its world's steps, and its frame
    /// means nothing. Also how many piles didn't fit and start awake. It costs the place. An error if the physics can't build
    /// it.
    pub fn build(self, place: SavedPlace) -> Result<(Arrival, usize), PhysicsError> {
        let FromFile { mut world, config } = self;
        world.restore(&place.world);
        let replaces = place.replaces;
        let row = |p: pe_world::piles::Rows| PileRows { members: p.members, statics: p.on, bytes: p.bytes };
        let piles: Vec<PileRows> = place.piles.into_iter().map(row).collect();
        let r = ReplicaImpl::opened(world, config, &piles)?;
        let a =
            r.cells_at(Frame(0), &place.cells).ok_or(PhysicsError::InvalidValue("a place without a state by group"))?;
        Ok((Arrival { replaces, ..a }, r.refused_piles().0))
    }
}
