//! What a running home knows for its file's table of contents ([`super::by_place`]): where each saved object belongs.

use std::collections::{BTreeMap, BTreeSet};

use pe_core::ObjectId;

use super::by_place::{Since, Stand, update};
use super::table::{Bytes, TableError};
use super::{At, Far, Next, Tail, Tracker};
use crate::WorldSnapshot;
use crate::places::Places;

/// A running home's side of the table. Each save costs what moved since the one before, and a session's first table what
/// there is.
#[derive(Default)]
pub struct Contents {
    side: Side,
    /// As the save that is being written leaves it. It counts once that is on the disk ([`Contents::written`]).
    prepared: Option<Side>,
    /// What the file has since its last table.
    since: Since,
    /// Where those were that went from memory while the file keeps them: one that comes back there hasn't moved. One that
    /// isn't among them any more, after a save that failed, counts as moved, which costs a table and no more.
    left: BTreeMap<ObjectId, Stand>,
    /// No table was written in this session yet: where anything belonged before isn't known here.
    first: bool,
}

#[derive(Clone, Default)]
struct Side {
    /// As of the last save.
    places: Option<Places>,
    /// Objects that belong elsewhere since the last table though nothing of them was saved.
    elsewhere: BTreeSet<ObjectId>,
    /// Where the objects belong that were saved or moved since the last table, by their numbers. Noted with each save: by the
    /// next table they may not be here any more, if only a part of the domain is.
    stands: BTreeMap<u64, Stand>,
}

impl Side {
    /// Notes where what `next` holds belongs, and what moved without being in it.
    fn note(&mut self, tracker: &Tracker, next: &Next) {
        let new: BTreeMap<ObjectId, u64> = next.objects().map(|(n, x)| (x, n)).collect();
        let number = |x: ObjectId| new.get(&x).copied().or_else(|| tracker.number(x));
        let Some(places) = &self.places else { return };
        let moved = self.elsewhere.iter().filter_map(|x| Some((number(*x)?, *x)));
        let all: Vec<_> =
            next.objects().chain(moved).filter_map(|(n, x)| Some((n, stand_in(places, number, x)?))).collect();
        self.stands.extend(all);
    }
}

impl Contents {
    /// For a home that was just opened: `since` is what its file has behind the last table ([`Since::of`]).
    pub fn new(since: Since) -> Contents {
        Contents { side: Side::default(), prepared: None, since, left: BTreeMap::new(), first: true }
    }

    /// Follows the world to the state `next` saves, and marks `next` if it moves objects it doesn't hold. If `next` never gets
    /// to the disk, nothing of this happened.
    pub fn prepare(&mut self, snap: &WorldSnapshot, tracker: &Tracker, next: &mut Next) {
        let mut side = self.side.clone();
        let Some(before) = side.places.take() else {
            side.places = Some(Places::new(&snap.world));
            next.change.elsewhere = true;
            side.note(tracker, next);
            self.prepared = Some(side);
            return;
        };
        let mut now = before.clone();
        now.follow(&snap.world);
        let (homes, things) = now.differ(&before);
        let changed: BTreeSet<ObjectId> = homes.into_iter().chain(things).collect();
        let number = |x| tracker.number(x);
        for x in changed {
            let Some(n) = tracker.number(x).filter(|n| next.change.gone.binary_search(n).is_err()) else { continue };
            let (was, is) = (stand_in(&before, number, x), stand_in(&now, number, x));
            let was = match (was, is) {
                // It isn't here any more, and is where it was.
                (Some(was), None) => {
                    self.left.insert(x, was);
                    continue;
                }
                (was, Some(_)) => was.or_else(|| self.left.remove(&x)),
                (None, None) => continue,
            };
            if was != is && !next.change.put.contains_key(&n) {
                side.elsewhere.insert(x);
            }
        }
        next.change.elsewhere = !side.elsewhere.is_empty();
        side.places = Some(now);
        side.note(tracker, next);
        self.prepared = Some(side);
    }

    /// `far` is on the disk beside what the running world has.
    pub fn far_saved(&mut self, far: &Far) {
        self.side.stands.extend(&far.stands);
        for x in &far.changed {
            self.left.remove(x);
        }
    }

    /// The save that was prepared last is on the disk, or had nothing in it.
    pub fn written(&mut self) {
        if let Some(side) = self.prepared.take() {
            self.side = side;
        }
    }

    /// The order for the new base that was prepared: what is near each other in the world together.
    pub fn order(&self, next: &Next) -> Vec<u64> {
        let Some(places) = self.prepared.as_ref().and_then(|s| s.places.as_ref()) else { return Vec::new() };
        let mut all: Vec<_> = (next.objects())
            .map(|(n, x)| {
                let thing = places.home(x).and_then(|h| h.thing);
                (thing.and_then(|t| Some(super::by_place::path(&places.thing(t)?.cell))), thing, n)
            })
            .collect();
        all.sort();
        all.into_iter().map(|a| a.2).collect()
    }

    /// `bytes` were added to the file at `at`: a save, whose [`Next`] the tracker has by now.
    pub fn saved(&mut self, bytes: &[u8], at: u64) -> Result<(), TableError> {
        self.since.take(bytes, at)
    }

    /// The file is a new one, which holds `since` and no table yet: the base that was prepared is on the disk.
    pub fn new_file(&mut self, since: Since) {
        self.written();
        (self.since, self.first) = (since, true);
        self.side.elsewhere.clear();
    }

    /// Whether a save was prepared yet. Before that nobody knows here where anything belongs, and no table can be made.
    pub fn follows(&self) -> bool {
        self.side.places.is_some()
    }

    /// Whether the table should be written now, behind a save: enough was saved since the last one, or the table alone can
    /// say where something is.
    pub fn due(&self) -> bool {
        self.follows() && (self.since.due() || !self.side.elsewhere.is_empty() || self.since.elsewhere())
    }

    /// The table for the file `src`, `len` bytes long, as [`update`] gives it.
    pub fn table(
        &self,
        src: &dyn Bytes,
        len: u64,
        at: &mut At,
        tracker: &Tracker,
        time: i64,
    ) -> Result<(Vec<u8>, Tail), TableError> {
        let mut stand = self.side.stands.clone();
        if self.first {
            let places = self.side.places.as_ref().ok_or(TableError::Bad)?;
            let here = |n| Some((n, stand_in(places, |x| tracker.number(x), tracker.object(n)?)?));
            stand.extend(tracker.all().filter_map(here));
        }
        update(src, len, at, &self.since, &stand, time)
    }

    /// The table is in the file.
    pub fn tabled(&mut self) {
        (self.since, self.first) = (Since::default(), false);
        self.side.elsewhere.clear();
        self.side.stands.clear();
    }
}

/// Where `x` belongs in `places`; `None` if it isn't there. `number` is what the file has each object under.
pub(super) fn stand_in(places: &Places, number: impl Fn(ObjectId) -> Option<u64>, x: ObjectId) -> Option<Stand> {
    let thing = places.home(x)?.thing;
    Some(match thing.and_then(|t| Some((t, number(t)?))) {
        Some((t, _)) if t == x => {
            let below = || Some((number(places.hangs_below(x)?)?, number(places.hangs_on(x)?)?));
            match (places.cell(x), below()) {
                (Some(c), None) => Stand::In(c),
                (Some(cell), Some((thing, on))) => Stand::On { cell, thing, on },
                (None, _) => Stand::Loose,
            }
        }
        Some((_, n)) => Stand::PartOf(n),
        // A part of something no save holds: nobody would find it there.
        None => Stand::Loose,
    })
}
