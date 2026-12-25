//! (Regions, step 4; replica.md 6.8) A place that is loaded, and in which time stood still ([`super::still`]), wakes when somebody is
//! present there again. Whoever has it does that by themselves, and the same way as for one that is fetched: its state at the start of
//! the frame at which they came gets its minute alone ([`super::stood`]), and comes in as of that frame.
//!
//! - **Until that is in, the place counts as on its way** ([`CellState::Coming`]), though it is here to be seen: nothing runs in it,
//!   whoever is asked for it says "not yet", and what looks into it is a guess. Every step of that frame says so, so a roll-back, or a
//!   copy beside the live line, comes to the same.
//! - **What comes in is right for one state only.** An action from before that frame may come late and change what lay there. So the
//!   arrival has with it what it was made of, and a step of its frame puts it in only if the place is still that ([`same_place`]); if
//!   not, the place is woken anew. If the one who came turns out not to have, it goes out again.
//! - **Each cell by itself,** since one machine may have fewer of them than another. A group that lies in several gets its minute with
//!   the lowest of those that wake at that frame.
//! - **It is as old as it was.** Whoever had an older copy than somebody else has woken that one: it stays known as right since when it
//!   was, so it is still asked for, given to nobody as the newest, and left out of the file.
//! - **If the state of that frame is gone,** since a re-run beside the game stepped it, the place wakes at the next frame instead: it may
//!   be the last copy there is. Should others have it otherwise, the statements show that, and it is fetched (divergence.md 4.5h).
//! - **If everybody has left again** before its minute could be begun, it stands on as it is, known as right since when it was
//!   ([`ReplicaImpl::stand_on`]). Whoever has woken it has a newer one. On its way it would be so for good, and whoever asks for it
//!   would be told "not yet" for good.
//!
//! With the whole world there for everybody none of it runs.

use pe_core::coords::CellKey;
use pe_seams::WakePlace;
use pe_seams::presence::walking::MOST_ZONE;
use pe_seams::presence::{Presences, Reach};
use pe_world::World;
use pe_world::here::{CellState, Here, Known};
use pe_world::walk::ALL_FROM;

use super::cells::Arrival;
use super::stood::{CAUGHT_UP, FixedAround, Steps, StoodStill};
use super::*;

/// Before every other cell.
const FIRST: CellKey = CellKey { level: i32::MIN, c: [i128::MIN; 3] };

/// Places here that wake, or did, by the frame at which somebody came and the cell.
#[derive(Clone, Debug, Default)]
pub(super) struct Wakes {
    by: BTreeMap<(Frame, CellKey), Wake>,
    /// What is around those that are due, which are begun over several ticks.
    fixed: FixedAround,
}

impl Wakes {
    /// Whether `c` wakes here at `f`, or did, as far as that can still be stepped again.
    pub(super) fn has(&self, f: Frame, c: &CellKey) -> bool {
        self.by.contains_key(&(f, *c))
    }
}

/// One number for each minute that was ever begun here: what comes of one must not go into another world of this machine's.
static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(Clone, Debug)]
struct Wake {
    /// Who was present from that frame on.
    now: Arc<Presences>,
    /// What was known of the place until then.
    known: Option<Known>,
    /// What it was made of, once a minute of it was begun: that one's number, the place, and whether it came in.
    made: Option<(u64, Arc<Arrival>, bool)>,
    /// How far that minute is.
    steps: Arc<Steps>,
    /// To be looked at: is it to be made, or made anew?
    due: bool,
    /// At a frame of this machine's own choosing, since the state of the right one is gone: how often that happened.
    late: u32,
}

impl Wake {
    /// Whether its minute was begun and hasn't come in, or is still to be begun.
    fn is_under_way(&self) -> bool {
        self.due || self.made.as_ref().is_some_and(|(.., is_in)| !is_in)
    }
}

/// The map of a machine that has all of `w` at `at`: as far as anybody who is there now keeps cells, and what is empty beyond.
pub(super) fn map_of_whole(w: &World, at: Frame) -> Here {
    map_around(w.top_cubes(), w, at)
}

/// The same if things lie in these cubes ([`World::top_cubes`]).
pub(super) fn map_around(mut tops: BTreeSet<CellKey>, w: &World, at: Frame) -> Here {
    // Where things are, and where players are.
    tops.extend(w.presences().ranges().filter_map(|(_, r)| r.centres()?.at(ALL_FROM - 1)));
    let range = match w.sim_range() {
        Reach::Cells(n) => n,
        Reach::Everything => 0,
    };
    Here::of_whole(tops, MOST_ZONE - Reach::MOST + range, at)
}

/// How often a place is tried to be woken at the very next frame. After that the pauses grow, up to [`LONGEST`] seconds: as long as somebody is there it never stays as it is.
const TRIES: u32 = 8;
const LONGEST: u64 = 16;

/// What came of a place's minute ([`Places::wake_here`](pe_seams::Places::wake_here)).
pub(super) struct Woke {
    pub(super) at: (Frame, CellKey),
    number: u64,
    /// `None` if a step couldn't be made.
    arrival: Option<Arrival>,
}

/// Whether two states of a place are the same, its bodies' too: each object with every row that names it, and each group to the bit.
fn same_place(a: &Arrival, b: &Arrival) -> bool {
    same_things(a, b, World::same_but_motion)
}

/// Whether two states of one frame have the same things, all that has any part in later steps or in what is stated: each object with its rows and their versions but for its body's
/// digest, the bodies to the bit, the fixed ones too, and of how large a thing is what is here only in part (@chunks-reviewer).
pub(super) fn is_same(a: &Arrival, b: &Arrival) -> bool {
    let fixed = |x: &ObjectId| match (a.image.has_static(*x), b.image.has_static(*x)) {
        (true, true) => a.image.same_static(&b.image, *x),
        (a, b) => a == b,
    };
    same_things(a, b, World::same_but_digest)
        && a.ids.iter().all(|x| fixed(x) && a.world.alone().get(x) == b.world.alone().get(x))
}

/// Whether both have the same things and groups: these to the bit, each thing by `same`.
fn same_things(a: &Arrival, b: &Arrival, same: fn(&World, &World, ObjectId) -> bool) -> bool {
    let groups = |a: &Arrival| a.image.groups.values().cloned().collect::<Vec<_>>();
    let (of_a, of_b) = (groups(a), groups(b));
    a.ids == b.ids
        && of_a.len() == of_b.len()
        && of_a.iter().zip(&of_b).all(|(x, y)| Arc::ptr_eq(x, y) || x.digests() == y.digests())
        && a.ids.iter().all(|&x| same(&a.world, &b.world, x))
}

/// From which frame on somebody has been present in `cell` without a break.
pub(super) fn since(now: &Presences, cell: &CellKey) -> Option<Frame> {
    now.ranges().filter_map(|(_, r)| r.since(cell)).min()
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// Whether `cell` is on its way here by itself, so that nobody need be asked for it.
    pub(super) fn wakes_itself(&self, cell: &CellKey) -> bool {
        self.cells.wakes.by.keys().any(|(_, c)| c == cell)
            && self.world.part_world().is_some_and(|w| w.cell_stands(cell).is_some())
    }

    /// [`pe_seams::Places::waking`].
    pub(super) fn is_waking(&self, cell: &CellKey) -> Option<pe_seams::replica::Wakes> {
        let w = self.world.part_world()?;
        let ((from, _), wake) = self.cells.wakes.by.iter().rfind(|((_, c), _)| c == cell)?;
        let made = wake.steps.made();
        w.is_waking(&w.presences(), cell).then_some(pe_seams::replica::Wakes { from: *from, made, late: wake.late })
    }

    /// Before the live step of a frame with these entries: if one of them may wake a place, the state as it stands now is kept, for the
    /// place's minute begins from it.
    pub(super) fn keep_for_wakes(&mut self, entries: &[&SignedEntry]) {
        if !self.world.in_parts() || !entries.iter().any(|e| pe_world::presence::event_of(&e.entry).is_some()) {
            return;
        }
        // Or a place that isn't here: one that somebody whose part has ended had to themselves, who gives it as of then.
        let over = || self.world.part_world().is_some() && self.world.ends().iter().any(|(_, g)| g.again.is_none());
        if self.world.pe_world().is_none_or(|w| w.first_stop().is_none()) && !over() {
            return;
        }
        let part = self.become_a_part();
        self.ring.ask(self.frame);
        if part || self.ring.get(self.frame).is_none() {
            self.keyframe(self.frame);
        }
    }

    /// A machine that has all of a world of parts has a map from here on: only so can a place in it be on its way, or old. All of it stays here
    /// ([`World::hold_all`]). Whether it had none.
    pub(super) fn become_a_part(&mut self) -> bool {
        let Some(w) = self.world.pe_world().filter(|w| w.here().is_all()) else { return false };
        let here = map_of_whole(w, self.frame);
        self.world.set_here(here);
        let f = self.frame;
        if let Some(w) = self.world.pe_world_mut() {
            w.hold_all(f);
        }
        true
    }

    /// The entries of `f` are in, and time stands still where nobody is. Where somebody is from this frame on and it had stood still, the
    /// place is on its way. `moved`: whether anybody is elsewhere than before.
    pub(super) fn note_wakes(&mut self, f: Frame, moved: bool, live: bool) {
        let noted = live && self.cells.wakes.by.range((f, FIRST)..).next().is_some_and(|((at, _), _)| *at == f);
        if !moved && !noted {
            return;
        }
        let Some(w) = self.world.pe_world().filter(|w| w.has_ranges()) else { return };
        let now = Arc::new(w.presences());
        let new: Vec<CellKey> = w.cells_to_wake(&now, f);
        if live {
            self.compare_wakes(f, &new, &now);
        }
        let Some(w) = self.world.pe_world().filter(|_| !new.is_empty()) else { return };
        let mut here = w.here().clone();
        let Some(from) = here.all_from() else { return };
        for c in new.iter().filter(|c| c.level < from) {
            here.set(*c, Known { state: CellState::Coming, within: false });
        }
        self.world.set_here(here);
    }

    /// `new` wake at `f`, as the live step of it says now.
    fn compare_wakes(&mut self, f: Frame, new: &[CellKey], now: &Arc<Presences>) {
        let at = |c: &CellKey| (f, *c);
        let before: Vec<CellKey> = self.cells.wakes.by.keys().filter(|(g, _)| *g == f).map(|(_, c)| *c).collect();
        for c in before.iter().filter(|c| !new.contains(c)) {
            // In already; or nobody came after all, and then it goes out again if it had come in.
            if since(now, c) == Some(f) || self.cells.wakes.by[&at(c)].late > 0 {
                continue;
            }
            self.cells.wakes.by.remove(&at(c));
            if self.cells.arrivals.remove_own(f, c) {
                // The state kept for `f` has it.
                self.go_back_to(Frame(f.0.saturating_sub(1)), "a place turned out not to wake there");
            }
        }
        let here = self.world.pe_world().map(|w| w.here().clone()).unwrap_or_default();
        for c in new {
            // Where it is on its way already, it was known before that.
            let known = here.known(c).filter(|k| k.state.is_here());
            let new = Wake { now: now.clone(), known, made: None, steps: Arc::default(), due: true, late: 0 };
            let w = self.cells.wakes.by.entry(at(c)).or_insert(new);
            (w.now, w.known, w.due) = (now.clone(), known.or(w.known), true);
        }
    }

    /// Whether `a`, a place of this machine's own that woke, is still made of what lies there. The state stands at its frame.
    pub(super) fn still_is(&mut self, a: &Arrival, of: &Arrival) -> bool {
        let Some(w) = self.world.part_world() else { return false };
        // One that doesn't stand still is awake already, by this very arrival or since nobody had left.
        if !a.cells.iter().all(|(c, _)| w.cell_stands(c).is_some()) {
            return false;
        }
        let kept = self.ring.get(a.at).filter(|k| k.vector.same_history(&self.vector));
        let place = match kept {
            Some(k) => Self::place_of(a.at, W::saved_world(&k.world), &k.image, &a.cells),
            None => match self.save_state() {
                Some((world, image)) => Self::place_of(a.at, W::saved_world(&world), &image, &a.cells),
                None => None,
            },
        };
        place.is_some_and(|p| same_place(&p, of))
    }

    fn place_of(f: Frame, world: Option<&World>, image: &Keyframe, cells: &[(CellKey, Known)]) -> Option<Arrival> {
        let w = world?;
        let of: Vec<_> = cells.iter().map(|&(c, known)| (c, known.within)).collect();
        let named = w.things_in(&of).into_iter().chain(w.gone_in(&of));
        Some(Arrival { cells: cells.to_vec(), ..super::cells::things_of(f, Some(w), image, named)? })
    }

    /// Forgets those of frames that are never stepped again.
    pub(super) fn trim_wakes(&mut self, oldest: Frame) {
        if self.cells.wakes.by.first_key_value().is_some_and(|((f, _), _)| *f < oldest) {
            self.cells.wakes.by.retain(|(f, _), _| *f >= oldest);
        }
    }
}

impl<W: WorldModel<Saved = World> + Clone> ReplicaImpl<W> {
    /// The minute of `place`, which is `c` as of the frame at which it wakes, where `state` is the whole at that frame's start.
    fn minute_of(
        &self,
        place: &Arrival,
        c: CellKey,
        state: (&World, &Keyframe),
        now: &Presences,
        fixed: &mut FixedAround,
    ) -> Option<StoodStill<W>> {
        // What also lies in a lower cell that wakes at that very frame has its minute there, with all it may touch: that whole group
        // came with it there too, and only as a whole can it be left out here.
        let (f, places) = (place.at, place.world.places());
        let first = |x: &ObjectId| places.cell(*x).is_some_and(|d| d < c && since(now, &d) == Some(f));
        let groups = place.image.groups.values().filter(|g| g.members.iter().any(first));
        let elsewhere = groups.flat_map(|g| g.members.iter().copied()).collect();
        self.stood_from((place, None), state, f, CAUGHT_UP, (&elsewhere, BTreeSet::new()), fixed)
    }

    /// The minutes of `cells`, those of `state` that wake at the start of `f` ([`World::cells_to_wake`]), run on the spot: what is to be
    /// put in as of `f`, one for each. The same as what each of them alone comes to in the running world. For a world beside the
    /// game that wakes places by itself (`super::again`). `None` if one can't be made.
    pub(super) fn wake_at(
        &self,
        f: Frame,
        cells: &[CellKey],
        (world, image): (&World, &Keyframe),
        now: &Presences,
        fixed: &mut FixedAround,
    ) -> Option<Vec<Arrival>> {
        let known = Known { state: CellState::Whole { since: f }, within: false };
        let cells: BTreeSet<CellKey> = cells.iter().copied().collect();
        let minute = |c: CellKey| {
            let place = Self::place_of(f, Some(world), image, &[(c, known)])?;
            self.minute_of(&place, c, (world, image), now, fixed)?.run()
        };
        cells.into_iter().map(minute).collect()
    }
}

impl<W: WorldModel<Saved = World> + Clone + 'static> ReplicaImpl<W> {
    /// [`pe_seams::Places::wake_here`].
    pub(super) fn jobs_to_wake(&mut self, most: usize) -> Vec<WakePlace> {
        self.look_for_wakes();
        let due: Vec<(Frame, CellKey)> = self
            .cells
            .wakes
            .by
            .iter()
            .filter(|((f, _), w)| w.due && *f < self.frame)
            .map(|(k, _)| *k)
            .take(most)
            .collect();
        if due.is_empty() {
            self.cells.wakes.fixed = FixedAround::default();
        }
        let mut jobs: Vec<WakePlace> = Vec::new();
        for at in due {
            match self.job_to_wake(at) {
                Ok(job) => jobs.extend(job),
                Err(()) => self.wake_later(at),
            }
        }
        jobs
    }

    /// A place whose state of the right frame is gone wakes at the next one, or after a while if that didn't help [`TRIES`] times.
    fn wake_later(&mut self, at: (Frame, CellKey)) {
        self.cell_counts.woke_late += 1;
        let Some(w) = self.cells.wakes.by.remove(&at) else { return };
        let next = match w.late.checked_sub(TRIES) {
            None => self.frame.next(),
            // Awake by now, or they are gone: then it stands on, and whoever comes next wakes it.
            Some(_) if !self.world.part_world().is_some_and(|w| w.is_waking(&w.presences(), &at.1)) => {
                self.cells.wakes_swapped = true;
                return;
            }
            Some(n) => Frame(self.frame.0 + u64::from(self.rate.hz()) * (1u64 << n.min(63)).min(LONGEST)),
        };
        self.ring.ask(next);
        let late = w.late.saturating_add(1);
        self.cells.wakes.by.insert((next, at.1), Wake { made: None, steps: Arc::default(), due: true, late, ..w });
    }

    /// Places on their way that no live step of their frame has noted, since a re-run beside this one stepped it.
    fn look_for_wakes(&mut self) {
        if !std::mem::take(&mut self.cells.wakes_swapped) {
            return;
        }
        // What came of a place may still have to be stepped.
        let steps = self.steps_again() || !self.rerun_idle() || self.pending_late_low().is_some();
        let Some(w) = self.world.part_world() else { return };
        let now = Arc::new(w.presences());
        // One that is empty until it is fetched has no mark.
        let waits = |(c, k): &(CellKey, Known)| !k.state.is_here() && w.cell_stands(c).is_some();
        let coming = w.here().entries().filter(waits).map(|(c, _)| c);
        let mut left: Vec<CellKey> = Vec::new();
        for c in coming.collect::<Vec<_>>() {
            let Some(f) = since(&now, &c) else {
                // Its minute may still be under way, or have gone in at a frame that is yet to be stepped again.
                if !self.cells.wakes.by.iter().any(|((_, d), w)| *d == c && w.is_under_way()) {
                    left.push(c);
                }
                continue;
            };
            // One that woke before that, and stood again since, says nothing of this time.
            let noted = self.cells.wakes.by.range_mut((f, FIRST)..).filter(|((_, d), _)| *d == c);
            let mut noted: Vec<&mut Wake> = noted.map(|(_, w)| w).collect();
            if noted.is_empty() {
                let new = Wake { now: now.clone(), known: None, made: None, steps: Arc::default(), due: true, late: 0 };
                self.cells.wakes.by.insert((f, c), new);
                continue;
            }
            // The re-run found another place there than the one that what came in is made of, and left it out ([`Self::still_is`]).
            let is_in = |w: &Wake| w.made.as_ref().is_some_and(|(.., is_in)| *is_in);
            for w in noted.iter_mut().filter(|w| is_in(w)) {
                match steps {
                    true => self.cells.wakes_swapped = true,
                    false => w.due = true,
                }
            }
        }
        match steps {
            // The world is another one after that.
            true => self.cells.wakes_swapped |= !left.is_empty(),
            false if !left.is_empty() => self.stand_on(&left),
            false => {}
        }
    }

    /// These places are on their way since somebody came, and everybody has left again before their minute was begun: a re-run beside the game passed both. Nobody knows here what came of
    /// them meanwhile. So they stand on as they are, and are known as they were before that: whoever has woken them has newer ones. It goes in as an arrival, so a roll-back comes to the same.
    fn stand_on(&mut self, cells: &[CellKey]) {
        let f = self.frame;
        let known = |c: &CellKey| {
            let of = |k: Known| k.state.is_here().then_some(k.state);
            let kept = self.ring.frames().collect::<Vec<_>>().into_iter().rev();
            let then = |k: Frame| of(W::saved_world(&self.ring.get(k)?.world)?.here().known(c)?);
            // If nobody knows that any more, any copy that somebody has is a newer one.
            let state = kept.filter_map(then).next().unwrap_or(CellState::Whole { since: Frame(0) });
            (*c, Known { state, within: false })
        };
        let cells: Vec<(CellKey, Known)> = cells.iter().map(known).collect();
        let Some((world, image)) = self.save_state() else { return };
        let Some(place) = Self::place_of(f, W::saved_world(&world), &image, &cells) else { return };
        for (c, _) in &cells {
            self.cells.wakes.by.retain(|(_, d), _| d != c);
        }
        let of = Arc::new(place.clone());
        if self.arrive(Arrival { own: Some(of), ..place }).is_err() {
            self.cells.wakes_swapped = true;
        }
    }

    /// The minute of a place, if it isn't under way as it is. An error: its state is gone.
    fn job_to_wake(&mut self, at: (Frame, CellKey)) -> Result<Option<WakePlace>, ()> {
        let (f, c) = at;
        let key = self.ring.get(f).ok_or(())?;
        let wake = self.cells.wakes.by.get(&at).ok_or(())?;
        let then = || W::saved_world(&key.world)?.here().known(&c).filter(|k| k.state.is_here());
        let known = wake.known.or_else(then).map_or(CellState::Whole { since: f }, |k| k.state);
        let known = Known { state: known, within: false };
        let place = Self::place_of(f, Some(&key.world), &key.image, &[(c, known)]).ok_or(())?;
        let is_on_its_way =
            self.world.part_world().is_some_and(|w| w.here().known(&c).is_some_and(|k| !k.state.is_here()));
        let steps = self.steps_again() || !self.rerun_idle() || self.pending_late_low().is_some();
        let wake = self.cells.wakes.by.get_mut(&at).ok_or(())?;
        wake.due = false;
        if let Some((.., is_in)) = wake.made.as_ref().filter(|(_, of, _)| same_place(of, &place)) {
            // It went in, and a re-run left it out all the same: so what is kept of that frame isn't what the re-run found there, and the same would come of it for good.
            return if *is_in && is_on_its_way && !steps { Err(()) } else { Ok(None) };
        }
        let now = wake.now.clone();
        let key = self.ring.get(f).ok_or(())?;
        let mut fixed = std::mem::take(&mut self.cells.wakes.fixed);
        fixed.at(f, &key.image);
        let stood = self.minute_of(&place, c, (&key.world, &key.image), &now, &mut fixed);
        self.cells.wakes.fixed = fixed;
        let stood = stood.ok_or(())?;
        let number = LAST.fetch_add(1, Ordering::Relaxed);
        let wake = self.cells.wakes.by.get_mut(&at).ok_or(())?;
        wake.made = Some((number, Arc::new(place), false));
        wake.steps = stood.steps();
        Ok(Some(Box::new(move || Some(Box::new(Woke { at, number, arrival: stood.run() }) as pe_seams::Sealed))))
    }

    /// What came of a place's minute goes in, unless it is to be woken anew by now.
    pub(super) fn put_woken(&mut self, woke: Woke) -> Result<usize, pe_seams::NotPutIn> {
        let (f, c) = woke.at;
        let made = self.cells.wakes.by.get_mut(&woke.at).and_then(|w| w.made.as_mut());
        let Some((_, of, is_in)) = made.filter(|(number, ..)| *number == woke.number) else { return Ok(0) };
        let (of, was_in) = (of.clone(), std::mem::replace(is_in, true));
        debug_assert!(!was_in, "once each");
        // A step that can't be made isn't made any better by a later frame, but the place may be the last copy there is.
        let Some(arrival) = woke.arrival else {
            self.wake_later(woke.at);
            return Ok(0);
        };
        self.cells.arrivals.remove_own(f, &c);
        let things = arrival.ids.len();
        if self.arrive(Arrival { cells: of.cells.clone(), own: Some(of), ..arrival }).is_err() {
            self.wake_later(woke.at);
            return Ok(0);
        }
        self.cell_counts.woke += 1;
        Ok(things)
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::presence::{Centres, ORDINARY, Zone};
    use pe_seams::{MemberKey, ObjectId, Pos};
    use pe_world::components::Access;

    use super::super::joined::tests::{BOX, part, two_boxes};
    use super::*;

    /// (@engine-architect) Whatever keeps a place from waking, it is tried as long as somebody is there: at every frame at first, and then after longer and longer pauses. Not once they
    /// have left. Red with it given up after the eighth time: whoever is there could never move again.
    #[test]
    fn a_place_is_tried_to_be_woken_as_long_as_somebody_is_there() {
        use pe_seams::Class;
        use pe_seams::test_util::{EntryBuilder, TestKeys};
        let keys = TestKeys::new(5, 1);
        let mut by = EntryBuilder::new(&keys, 0);
        let mut r = two_boxes((200.0, 0.25), (16.3, 0.25));
        let c = part(&r).places().cell(BOX).expect("a place");
        let w = r.world.part_world_mut().expect("a part");
        w.set_member(keys.key(0), pe_world::perm::EDIT);
        w.stands_from(&[c], 20);
        let mut comes = |r: &mut ReplicaImpl<crate::PeWorld>, x: f64| {
            let at = Pos::ORIGIN.checked_add(pe_seams::Offset([x, 1.0, 16.0])).expect("in range");
            let centres = Centres::of(at, ORDINARY).expect("a place");
            let input = pe_world::Input::Present { centres, jumps: r.frame > Frame(30) };
            let e = by.next(Class::Input, r.frame, input.encode().into());
            r.step(&[&e], true);
        };
        comes(&mut r, 16.0);
        assert!(part(&r).is_waking(&part(&r).presences(), &c), "it tests nothing");
        let noted = |r: &ReplicaImpl<crate::PeWorld>| r.cells.wakes.by.keys().find(|(_, d)| *d == c).map(|(f, _)| *f);
        let mut pauses = Vec::new();
        for n in 0..16 {
            let at = noted(&r).unwrap_or_else(|| panic!("given up after {n} times"));
            r.wake_later((at, c));
            pauses.extend(noted(&r).map(|f| f.0 - r.frame.0));
        }
        let second = u64::from(r.rate.hz());
        let longer = [1, 2, 4, 8, 16, 16, 16, 16].map(|n| n * second);
        assert_eq!(pauses, [vec![1; 8], longer.to_vec()].concat());
        for _ in 0..70 {
            r.step(&[], true);
        }
        comes(&mut r, 5_000.0);
        let at = noted(&r).expect("noted still");
        r.wake_later((at, c));
        assert_eq!(noted(&r), None, "nobody is there");
        assert!(!part(&r).here().has(&c), "it tests nothing");
        r.jobs_to_wake(8);
        r.step(&[], true);
        assert!(part(&r).here().has(&c) && part(&r).cell_stands(&c) == Some(20), "it stands on");
    }

    /// (@world-chunks, case 4) A re-run beside the game finds that somebody came to a place that stood and left again. It put the place on its way, and nobody is there any more to wake it for. So it
    /// stands on as it is, right since when it was, and whoever asks for it is given it. Red with nothing done about it: on its way for good, and a tower was gone for whoever had left it to this machine.
    /// While somebody is there it is woken as ever, and nothing is done while something is still to be stepped again.
    #[test]
    fn a_place_that_everybody_has_left_before_its_minute_stands_on() {
        for there in [false, true] {
            let mut r = two_boxes((200.0, 0.25), (16.3, 0.25));
            let c = part(&r).places().cell(BOX).expect("a place");
            let lay = part(&r).store().world_transform(BOX).map(|t| t.pos);
            let was = part(&r).here().known(&c).expect("it is here");
            assert!(was.state.is_here() && r.cells.wakes.by.is_empty(), "there {there}");
            r.keyframe(r.frame);
            if there {
                use pe_seams::Class;
                use pe_seams::test_util::{EntryBuilder, TestKeys};
                let keys = TestKeys::new(5, 1);
                r.world.part_world_mut().expect("a part").set_member(keys.key(0), pe_world::perm::EDIT);
                let at = Pos::ORIGIN.checked_add(pe_seams::Offset([16.0, 1.0, 16.0])).expect("in range");
                let centres = Centres::of(at, ORDINARY).expect("a place");
                let input = pe_world::Input::Present { centres, jumps: false };
                let e = EntryBuilder::new(&keys, 0).next(Class::Input, r.frame, input.encode().into());
                r.step(&[&e], true);
            }
            r.step(&[], true);
            // As after a re-run beside the game: it is on its way, and nothing here knows of it.
            r.cells.wakes.by.clear();
            let w = r.world.part_world_mut().expect("a part");
            w.stands_from(&[c], 20);
            let mut here = w.here().clone();
            here.set(c, Known { state: CellState::Coming, within: false });
            w.set_here(here);
            r.cells.wakes_swapped = true;

            r.look_for_wakes();
            assert_eq!(r.cells.wakes.by.keys().any(|(_, d)| *d == c), there, "there {there}: it is woken");
            r.step(&[], true);
            let w = part(&r);
            assert_eq!(w.here().has(&c), !there, "there {there}");
            if !there {
                assert_eq!(w.here().known(&c).map(|k| k.state), Some(was.state), "as old as it was");
                assert_eq!(w.cell_stands(&c), Some(20), "it stands on");
                assert_eq!(w.store().world_transform(BOX).map(|t| t.pos), lay, "as it lay");
                assert!(!w.open().things.contains_key(&BOX), "and is no guess");
                assert_eq!(r.faults, 0);
            }
        }
    }

    /// (@chunks-reviewer) A place is on its way since somebody else is to give it, something waits in it, and the last player who was there leaves. That makes it none that waits to be woken here: it
    /// stays on its way, and what this machine had there before is still to be had. Red with a mark left in it: it stood on with only what waited there, and nobody was asked any more.
    #[test]
    fn a_place_that_is_fetched_stays_on_its_way_when_somebody_leaves_it() {
        use pe_seams::Class;
        use pe_seams::Places;
        use pe_seams::test_util::{EntryBuilder, TestKeys};
        let keys = TestKeys::new(5, 1);
        let mut by = EntryBuilder::new(&keys, 0);
        let mut r = two_boxes((200.0, 0.25), (16.3, 0.25));
        let c = part(&r).places().cell(BOX).expect("a place");
        let w = r.world.part_world_mut().expect("a part");
        w.set_member(keys.key(0), pe_world::perm::EDIT);
        // Nobody was ever there, so it has a mark. Awake it has none.
        w.wake_cells([&c]);
        let mut comes = |r: &mut ReplicaImpl<crate::PeWorld>, x: f64| {
            let at = Pos::ORIGIN.checked_add(pe_seams::Offset([x, 1.0, 16.0])).expect("in range");
            let centres = Centres::of(at, ORDINARY).expect("a place");
            let input = pe_world::Input::Present { centres, jumps: r.frame > Frame(30) };
            let e = by.next(Class::Input, r.frame, input.encode().into());
            r.step(&[&e], true);
        };
        comes(&mut r, 16.0);
        assert!(part(&r).here().has(&c) && part(&r).cell_stands(&c).is_none(), "time runs there");
        let own = r.save_state().expect("a state");
        let had = super::super::joined::own_in((r.frame, r.frame), &own, &[c].into());
        r.keep_own(had, &[c]);
        let w = r.world.part_world_mut().expect("a part");
        let mut here = w.here().clone();
        here.set(c, Known { state: CellState::Coming, within: false });
        w.set_here(here);
        for _ in 0..70 {
            r.step(&[], true);
        }
        assert!(part(&r).cell_stands(&c).is_none() && r.cells.wakes.by.is_empty(), "nothing wakes it here");
        comes(&mut r, 5_000.0);
        let w = part(&r);
        assert!(!w.presences().runs([c]) && w.store().exists(BOX), "it tests nothing");
        assert_eq!(w.cell_stands(&c), None, "whoever gives it says since when it stands");
        r.cells.wakes_swapped = true;
        assert!(r.jobs_to_wake(8).is_empty());
        r.step(&[], true);
        assert!(!part(&r).here().has(&c), "it still has to come");
        assert!(r.own_before(&[c]).is_some(), "what was here before is there if nobody gives it");
    }

    /// (@chunks-reviewer) A place stands on since everybody has left it, and then a late action changes what lay there before that frame. What came of it is left out, for it was made of another
    /// place, and it stands on anew, with the change. Red if nobody looks again after a roll-back: on its way for good.
    #[test]
    fn a_place_that_stands_on_does_so_anew_when_it_was_another_one() {
        struct Nobody;
        impl EntrySource for Nobody {
            fn entries_at(&self, _: Frame) -> Option<&[SignedEntry]> {
                Some(&[])
            }
            fn kept_from(&self) -> Frame {
                Frame(0)
            }
            fn take_changed_from(&mut self) -> Option<Frame> {
                None
            }
        }
        let rough = |r: &ReplicaImpl<crate::PeWorld>| {
            part(r).store().get::<pe_world::components::RigidBody>(BOX).map(|b| b.friction)
        };
        let mut r = two_boxes((200.0, 0.25), (16.3, 0.25));
        let c = part(&r).places().cell(BOX).expect("a place");
        r.keyframe(r.frame);
        r.step(&[], true);
        let w = r.world.part_world_mut().expect("a part");
        w.stands_from(&[c], 20);
        let mut here = w.here().clone();
        here.set(c, Known { state: CellState::Coming, within: false });
        w.set_here(here);
        let f = r.frame;
        r.cells.wakes_swapped = true;
        assert!(r.jobs_to_wake(8).is_empty(), "nobody is there");

        // The late action, as the state of that frame has it.
        let w = r.world.part_world_mut().expect("a part");
        let row = *w.store().get::<pe_world::components::RigidBody>(BOX).expect("a body");
        w.insert(BOX, pe_world::components::RigidBody { friction: 0.9, ..row }).expect("written");
        r.keyframe(f);
        r.advance(Frame(f.0 + 3), &mut Nobody);
        assert!(r.frame > f && !r.steps_again(), "{:?}", r.frame);
        assert!(!part(&r).here().has(&c), "it was made of another place");

        r.jobs_to_wake(8);
        r.advance(Frame(f.0 + 6), &mut Nobody);
        let w = part(&r);
        assert!(w.here().has(&c) && w.cell_stands(&c) == Some(20), "it stands on");
        assert_eq!(rough(&r), Some(0.9), "with the change");
    }

    /// Whoever had everything knows of every cube that anybody can come to ask for that nothing lies there, whatever the range is just
    /// now. Red with only as many as that range takes: with a longer one set later and nobody left who had everything, each would wait
    /// for good for somebody who knows.
    #[test]
    fn what_is_empty_is_known_as_far_as_any_range_goes() {
        let mut w = World::new(1, pe_world::BlobStore::default());
        // The settings themselves lie nowhere.
        for id in [1, 2].map(ObjectId::from_u128) {
            w.create(id, None, MemberKey([1; 32]), pe_world::GENESIS).expect("made");
            w.insert(id, pe_sim::Transform::at(Pos::ORIGIN)).expect("placed");
        }
        w.set_access(ObjectId::from_u128(1), Access::default()).expect("the settings");
        for range in [1, 2, 4] {
            w.set_sim_range(range).expect("a settings object");
            let here = map_of_whole(&w, Frame(7));
            let zone = Zone { centres: Centres::of(Pos::ORIGIN, ORDINARY).expect("a place"), cells: MOST_ZONE };
            let all = zone.on(ALL_FROM - 1);
            assert_eq!(all.len(), (2 * usize::from(MOST_ZONE) + 1).pow(3));
            assert!(all.iter().all(|c| here.known(c).is_some_and(|k| k.within)), "with {range}");
            assert_eq!(
                here.entries().count(),
                (2 * (2 + range as usize) + 1).pow(3),
                "an entry only for the near ones"
            );
        }
    }
}
