//! A place where nobody was goes on (world-model.md 3.5a). Time stood still there from the frame its last player left, and
//! runs again from the one that somebody's signed presence takes it in at. So whatever its rows say of a frame moves along:
//! how long a mark lasts, when an object may be grabbed again, where a song has got to. What an admin took away in the
//! meantime (7.8b) goes before anything else happens there.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::coords::CellKey;
use pe_core::{Frame, ObjectId};
use pe_seams::ImportError;

use crate::components::Playback;
use crate::here::Here;
use crate::stones::Trace;
use crate::world::World;

/// The part of a world with what stood still, at the frame its time goes on from.
#[derive(Clone, Debug)]
pub struct Woken {
    pub world: World,
    /// What of it lay there, objects and marks, but for what went now.
    pub ids: BTreeSet<ObjectId>,
    /// What an admin took away or somebody deleted while it stood still, and the bodies of players who came in elsewhere since, or left.
    pub went: BTreeSet<ObjectId>,
    /// What stopped later than that frame: it stands until its own step comes, in the order of those.
    pub waits: Vec<Waits>,
}

/// What of a state in which time stood still goes on ([`World::woken_together`]): these of its things, and the groups in which its bodies stop.
#[derive(Clone, Copy)]
pub struct Stood<'a> {
    pub world: &'a World,
    pub ids: &'a BTreeSet<ObjectId>,
    pub islands: &'a [Vec<ObjectId>],
}

/// Things that go on together at a step of the domain.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Waits {
    /// The first step that wasn't made for them ([`crate::still`]). What their rows say of a frame is as of then.
    pub step: u64,
    /// Their groups, each by its members.
    pub groups: Vec<Vec<ObjectId>>,
    /// They with all that hangs on them, and what has no body.
    pub all: BTreeSet<ObjectId>,
}

impl Woken {
    /// It doesn't go on yet: nobody is there. It stands as of `at`, with the marks that say since when, so whoever comes later wakes it as
    /// any place that is here. What went in the meantime is gone already.
    pub fn stands_on(mut self, at: Frame) -> (World, BTreeSet<ObjectId>) {
        let w = &mut self.world;
        let (places, since) = (w.places(), w.steps());
        let there = self.ids.iter().filter(|x| w.store.exists(**x)).filter_map(|x| places.cell(*x));
        let full: BTreeSet<CellKey> = there.filter(|c| w.here.has(c)).collect();
        let full: Vec<CellKey> = full.into_iter().collect();
        w.stands_from(&full, since);
        for at in &self.waits {
            for least in at.groups.iter().filter_map(|g| g.iter().min()) {
                w.stops.insert(*least, crate::still::Since(at.step));
            }
        }
        w.set_frame(at);
        self.ids.extend(full.iter().map(crate::still::mark_of));
        (self.world, self.ids)
    }
}

impl World {
    /// The first step that wasn't made for something here, if a mark or a row says so.
    pub fn first_stop(&self) -> Option<u64> {
        // In a part: of what is here, which is what is asked.
        let marks = self.tombstones.traces().filter(|(x, t)| t.cell.is_some_and(|c| crate::still::mark_of(&c) == *x));
        marks.map(|(_, t)| t.frame.0).chain(self.stops.iter().map(|(_, s)| s.0)).min()
    }

    /// `ids` as `stood` has them, a state in which time stood still, in a world that is otherwise a part of
    /// this one with nothing in its cells: the members, the settings and the scripts as this state has them. Its frame is
    /// `goes_on`, from which on it is stepped. `islands` are the groups in which its bodies stop and go on. Each thing goes on from
    /// the step at which it stopped ([`World::stands_since`]; for one that nothing says it of, `stood`'s own): if that lies before
    /// `goes_on`, now, with its times moved, else once it comes ([`Woken::waits`]). `here` is its map, the cells that go on and no
    /// others, also where this machine has more. So it follows from what everybody has who does the same, and what it can't say
    /// is no guess: a group whose rest lies elsewhere stays, for all of them. Refused, as [`World::put_in`] is, for another registry: scripts' components have to
    /// be brought to the present first.
    pub fn woken(
        &self,
        stood: &World,
        ids: &BTreeSet<ObjectId>,
        here: Here,
        goes_on: Frame,
        islands: &[Vec<ObjectId>],
    ) -> Result<Woken, ImportError> {
        self.woken_together(&[Stood { world: stood, ids, islands }], here, goes_on)
    }

    /// [`Self::woken`] for several states of the same place, with nothing in common: what somebody kept of it, say, and what came there since,
    /// while it was here on no machine. They go on together, each thing from the step at which it stopped.
    pub fn woken_together(&self, all: &[Stood<'_>], here: Here, goes_on: Frame) -> Result<Woken, ImportError> {
        let mut w = self.part([])?;
        w.set_frame(goes_on);
        w.set_here(here);
        let mut from: BTreeMap<u64, Waits> = BTreeMap::new();
        for Stood { world, ids, islands } in all {
            // Its frames may be another session's, which began at another step of the domain.
            let mut then = World::clone(world);
            then.move_times(world.steps_before() as i64 - self.steps_before() as i64);
            then.set_frame(goes_on);
            w.put_in(&then, ids)?;

            let last = world.steps();
            let mut left = BTreeSet::clone(ids);
            for g in islands.iter().filter(|g| g.iter().any(|x| ids.contains(x))) {
                // Of that state, with who was present in it: what ran on there stopped with it.
                let step = then.stands_since(g).unwrap_or(last);
                let at = from.entry(step).or_default();
                at.all.extend(w.with_all_below(g.iter().copied()).into_iter().filter(|x| left.remove(x)));
                at.groups.push(g.clone());
            }
            let places = w.places();
            for x in left {
                let cell = places.cell(x).or_else(|| w.tombstones.cell_of(&x));
                let step = cell.and_then(|c| w.cell_stands(&c)).unwrap_or(last);
                from.entry(step).or_default().all.insert(x);
            }
        }
        let ids: &BTreeSet<ObjectId> = &all.iter().flat_map(|s| s.ids).copied().collect();
        let last = all.first().map_or_else(|| self.steps(), |s| s.world.steps());
        // They are awake from here on, and those that wait are named.
        let marked: Vec<CellKey> = ids.iter().filter_map(|x| w.tombstones.cell_of(x)).collect();
        w.wake_cells(&marked);
        w.forget_stops(ids);

        let open = Arc::clone(&w.open);
        // Whoever came in anew elsewhere, or left, has no body here any more.
        let here: Vec<ObjectId> = ids.iter().copied().filter(|&x| w.store.exists(x)).collect();
        let mut went: BTreeSet<ObjectId> = w.take_out_old_bodies(&here).removed.into_iter().collect();
        // What comes along with something goes by the latest step of any of it, as from a file ([`World::took_part`]). Of what is here
        // for its place alone, nothing says when it stopped but that state.
        let mut of: BTreeMap<ObjectId, (ObjectId, u64)> = BTreeMap::new();
        for (step, at) in &from {
            of.extend(at.all.iter().filter(|x| w.store.exists(**x)).map(|x| (*x, (w.unit_of(*x), *step))));
        }
        let mut latest: BTreeMap<ObjectId, u64> = BTreeMap::new();
        for (unit, step) in of.values() {
            let l = latest.entry(*unit).or_default();
            *l = (*l).max(*step);
        }
        let stood = |x: ObjectId| of.get(&x).map_or(last, |(unit, _)| latest[unit]);
        let mut waits = Vec::new();
        for (step, mut at) in from {
            at.step = step;
            at.all.retain(|x| !went.contains(x));
            match w.steps().checked_sub(step) {
                Some(by) => w.move_times_of(by as i64, |x| at.all.contains(&x)),
                None => waits.push(at),
            }
        }
        let mut called: BTreeMap<u64, Vec<ObjectId>> = BTreeMap::new();
        of.keys().filter(|x| !went.contains(*x)).for_each(|x| called.entry(stood(*x)).or_default().push(*x));
        for (step, there) in called {
            let here: Vec<ObjectId> = there.into_iter().filter(|x| w.store.exists(*x)).collect();
            went.extend(w.call_late(&here, step).removed);
        }
        let there = |w: &World| -> Vec<ObjectId> { of.keys().copied().filter(|x| w.store.exists(*x)).collect() };
        went.extend(w.free_late(&there(&w), stood).removed);
        // Where everybody holds the whole domain it took all of it at once, and what the same player made since then stays.
        if crate::here::SOME_LACK_PARTS {
            went.extend(w.clear_late(&there(&w), stood, goes_on).removed);
        }
        for at in &mut waits {
            at.groups.iter_mut().for_each(|g| g.retain(|x| !went.contains(x)));
            at.groups.retain(|g| !g.is_empty());
            at.all.retain(|x| !went.contains(x));
        }
        w.open = open;
        // Each leaves its mark, unless there was no room for it.
        let is = |x: &ObjectId| w.store.exists(*x) || w.tombstones.has(x);
        let ids = ids.iter().copied().filter(is).collect();
        Ok(Woken { world: w, ids, went, waits })
    }

    /// Whatever a row of an object says of a frame says it of the one `by` later.
    fn move_times(&mut self, by: i64) {
        self.move_times_of(by, |_| true);
    }

    /// Whatever a row of an object that `of` holds for says of a frame says it of the one `by` later.
    pub fn move_times_of(&mut self, by: i64, of: impl Fn(ObjectId) -> bool) {
        if by == 0 {
            return;
        }
        let later = |f: &mut Frame| f.0 = f.0.saturating_add_signed(by);
        // In a part: of the place that stood still.
        if self.claims.keys().any(|x| of(*x)) {
            Arc::make_mut(&mut self.claims).iter_mut().filter(|(x, _)| of(**x)).for_each(|(_, c)| {
                later(&mut c.since);
                later(&mut c.until);
            });
        }
        // In a part: of the place that stood still.
        let marks: Vec<ObjectId> = self.tombstones.keys().copied().filter(|x| of(*x)).collect();
        let traces: Vec<(ObjectId, Trace)> =
            self.tombstones.traces().filter(|(x, _)| of(*x)).map(|(x, t)| (x, *t)).collect();
        if !marks.is_empty() || !traces.is_empty() {
            let t = Arc::make_mut(&mut self.tombstones);
            for (x, mut trace) in traces {
                later(&mut trace.frame);
                later(&mut trace.ends);
                t.leave(x, trace);
            }
            for x in marks {
                t.change(&x, |t| {
                    later(&mut t.frame);
                    later(&mut t.expires);
                });
            }
        }
        let i = Arc::make_mut(&mut self.inputs);
        i.cooldowns.iter_mut().filter(|((_, x), _)| of(*x)).for_each(|(_, f)| later(f));
        i.packs.iter_mut().filter(|(x, _)| of(**x)).for_each(|(_, p)| later(&mut p.stamp));
        i.body_packs.iter_mut().filter(|(x, _)| of(**x)).for_each(|(_, p)| later(&mut p.stamp));
        i.moves.iter_mut().filter(|(x, _)| of(**x)).for_each(|(_, p)| later(&mut p.stamp));
        i.grounds.iter_mut().filter(|(x, _)| of(**x)).for_each(|(_, (_, until))| later(until));
        let values: Vec<_> =
            self.per_player.feed.iter().filter(|(k, _)| of(k.object)).map(|(k, v)| (k, v.clone())).collect();
        if !values.is_empty() {
            let feed = &mut Arc::make_mut(&mut self.per_player).feed;
            for (k, mut v) in values {
                later(&mut v.frame);
                feed.insert(k, v);
            }
        }
        // In a part: what is here goes on here.
        let songs: Vec<(ObjectId, Playback)> =
            self.store.iter::<Playback>().filter(|(x, _)| of(*x)).map(|(x, p)| (x, *p)).collect();
        for (x, p) in songs {
            if let Some(row) = self.store.get_mut::<Playback>(x) {
                *row = Playback { anchor: p.anchor.saturating_add_signed(by), ..p };
            }
        }
    }
}
