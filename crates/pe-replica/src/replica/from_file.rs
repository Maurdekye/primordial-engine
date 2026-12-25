//! (Regions, step S; `42-opening-a-part.md` 4) A place of a domain that nobody has loaded comes from the domain's file, by the
//! same way as from another player: as an [`Arrival`]. The file has what pe-world's
//! [`SavedPlace`](pe_world::savelog::SavedPlace) makes a world of; here it gets its physics, the piles as they were saved
//! and everything else at rest, as a home is opened.

use pe_physics::PileRows;
use pe_seams::presence::walking::{Came, CellAsk, Left, NotTaken, Zone};
use pe_seams::presence::{Centres, ORDINARY};
use pe_seams::{BuildPlace, CellCopy, CellKey, LeftBehind, NotPutIn, Places, Sealed, WakePlace};
use pe_world::World;
use pe_world::here::{CellState, Known, covers};
use pe_world::savelog::SavedPlace;

use super::cells::{Arrival, ArriveError};
use super::stood::CAUGHT_UP;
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
        let (a, elsewhere) = match place.downcast_ref::<Older>() {
            Some(Older(a)) => (a, self.right_elsewhere(a, wakes)?),
            None => {
                let a: &Arrival = place.downcast_ref()?;
                (a, if a.replaces { self.right_elsewhere(a, wakes)? } else { BTreeSet::new() })
            }
        };
        let (woken, replaces) = (self.stood_still(a, wakes, CAUGHT_UP, &elsewhere)?, a.replaces);
        Some(Box::new(move || Some(Box::new(Arrival { replaces, ..woken.run()? }) as Sealed)))
    }

    fn put_in(&mut self, woken: Sealed) -> Result<usize, NotPutIn> {
        let a = match woken.downcast::<super::wakes::Woke>() {
            Ok(woke) => return self.put_woken(*woke),
            Err(woken) => woken.downcast::<Arrival>().map_err(|_| NotPutIn::NoPlace)?,
        };
        let things = a.ids.len();
        self.arrive(*a).map_err(|e| match e {
            ArriveError::Whole => NotPutIn::Whole,
            ArriveError::Ahead | ArriveError::TooOld { .. } => NotPutIn::When,
        })?;
        Ok(things)
    }

    fn wake_here(&mut self, most: usize) -> Vec<WakePlace> {
        self.jobs_to_wake(most)
    }

    fn left_behind(
        &mut self,
        last: Frame,
        now: Frame,
        of: &dyn Fn(&CellKey, bool, Frame) -> Left,
    ) -> Option<LeftBehind> {
        self.had_behind(last, now, of)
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
        let a = self.handed(came, &|_| true)?;
        a.downcast::<Arrival>().map(|a| Box::new(Older(*a)) as Sealed).map_err(|_| NotTaken::Whole)
    }

    fn empty_place(&self, cells: &[CellKey], at: Frame) -> Option<Sealed> {
        // Any state will do: nothing of it comes along but which components there are.
        let key = self.ring.get(self.ring.frames().last()?)?;
        let a = super::cells::things_of(at, W::saved_world(&key.world), &key.image, [])?;
        let known = Known { state: CellState::Started { since: at }, within: false };
        Some(Box::new(Arrival { cells: cells.iter().map(|c| (*c, known)).collect(), ..a }))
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
        let woken = self.stood_still(place.downcast_ref()?, wakes, Duration::ZERO, &BTreeSet::new())?;
        Some(Box::new(move || Some(Box::new(woken.run()?) as Sealed)))
    }
}

impl Arrival {
    /// What a statement says of `cell` alone, by this.
    fn hash_of(&self, cell: &CellKey) -> Option<Hash> {
        let nowhere = Zone { centres: Centres::of(Pos::ORIGIN, ORDINARY)?, cells: 0 };
        let ask = CellAsk { cell: *cell, within: false, have: None };
        Some(super::walking::hashed(self)?.hash_asked(&ask, &nowhere))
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

/// A place as it was some time before it was seen last ([`Places::handed_older`]).
struct Older(Arrival);

impl<W: WorldModel<Saved = World> + Clone> ReplicaImpl<W> {
    /// The things in an older copy that lie outside its cells by now, at `wakes`, where somebody is present: they are right there. `None`
    /// without a state of that frame.
    fn right_elsewhere(&self, a: &Arrival, wakes: Frame) -> Option<BTreeSet<ObjectId>> {
        let now = &self.ring.get(wakes)?.world;
        let (places, all, open) = (now.places(), now.presences(), now.open());
        let its: BTreeMap<CellKey, bool> = a.cells.iter().map(|(c, known)| (*c, known.within)).collect();
        let right = |x: &ObjectId| {
            now.store().exists(*x)
                && !open.things.contains_key(x)
                && places.cell(*x).is_some_and(|c| !covers(&its, &c) && all.in_cell(&c).next().is_some())
        };
        Some(a.ids.iter().copied().filter(right).collect())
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
