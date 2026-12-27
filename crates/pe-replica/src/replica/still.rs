//! (Regions, step 4) Where nobody is, time stands still (world-model.md 3.5a), in a place that is loaded too: its last player may
//! have gone a hundred metres on and still have it. It runs in a cell while somebody is present there and it is awake
//! ([`World::time_runs`]).
//!
//! - **It is asked once in each step,** after the frame's entries, and holds for all of the step: the physics, the scripts, the
//!   players and their hands ([`ReplicaImpl::runs`]). The answer follows from the presences and the state of that frame, so a step
//!   made again, or in a copy beside the live line, has the same.
//! - **What touches or is joined goes together.** It runs if it does for any of it, and is asked for only where it moves: what
//!   rests costs nothing, wherever it is.
//! - **What stops says so in the state,** at the end of the last frame that was made for it ([`ReplicaImpl::stops_here`]): what flew
//!   into a place where time stands, say. Whoever gets that state can't tell it from what stood there all along otherwise.
//! - **What something that runs touches goes on** in that very step, from where it was, and the times in its rows move by as long
//!   as it stood. Its scripts run from the next step on.
//! - **A cell in which somebody is present again stands** until its state of that frame comes in ([`super::stood`]), whether this
//!   machine had it or not: both have to give the same.
//!
//! **In the lone world of a place that wakes** ([`super::stood`]) nobody is asked for: everything there runs, but for what stopped
//! later than its first frame, which waits for its own step.
//!
//! **What others work out stands here** ([`World::is_copy`]), though time runs for it: this machine has it only as it was, and it moves here as its newer states
//! come in. The state says nothing of that, since for everybody who is there it goes on: no row, no mark, and its times stay. If something that runs here
//! touches it, both are a guess from that step on ([`ReplicaImpl::touched_copies`]), and its newest state is wanted.
//!
//! With the whole world there for everybody none of it runs, and a step looks at one flag.

use std::cell::RefCell;

use pe_core::coords::CellKey;
use pe_seams::presence::Presences;
use pe_world::World;
use pe_world::still::Standing;
use pe_world::stood::Waits;

use super::*;

/// Where time runs in this step.
#[derive(Default)]
pub(super) struct Running {
    /// `None` where it runs everywhere.
    now: Option<Now>,
    /// In a lone world: what stands until its step comes.
    lone: Option<Vec<Waits>>,
    /// When what stands here was last looked through for what is to run by now.
    looked: Option<Looked>,
    /// The same for the scripts, for all of this step ([`Standing`]). `None` where they run everywhere.
    stands: Option<Arc<Standing>>,
}

/// All that decides whether a copy that stands runs from now on. As long as it is the same nobody goes over what stands.
struct Looked {
    at: Frame,
    silent: Arc<super::silent::Silence>,
    words: Arc<BTreeMap<MemberKey, Frame>>,
    /// With the end of somebody who is gone they owe nothing more, though no word came in (@chunks-reviewer).
    gone: Arc<pe_world::far::Gones>,
    here: pe_world::here::Here,
    range: Option<pe_seams::presence::Range>,
}

impl Looked {
    /// Whether that is still so in the step of `now`, which comes right after.
    fn holds(&self, now: &Looked) -> bool {
        self.at.next() == now.at
            && Arc::ptr_eq(&self.silent, &now.silent)
            && Arc::ptr_eq(&self.words, &now.words)
            && Arc::ptr_eq(&self.gone, &now.gone)
            && self.here.is_same(&now.here)
            && self.range == now.range
    }
}

impl Running {
    fn waits(&self, x: ObjectId) -> bool {
        self.lone.iter().flatten().any(|w| w.all.contains(&x))
    }
}

struct Now {
    present: Presences,
    /// What was asked for already.
    cells: RefCell<BTreeMap<CellKey, bool>>,
}

impl Now {
    fn cell(&self, w: &World, c: CellKey) -> bool {
        *self.cells.borrow_mut().entry(c).or_insert_with(|| w.time_runs(&self.present, &c))
    }
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// Who is present before the entries of a frame are in; `None` where time runs for everybody everywhere.
    pub(super) fn present_before(&self) -> Option<Presences> {
        self.world.pe_world().filter(|w| w.has_ranges()).map(|w| w.presences())
    }

    /// The entries of `f` are in, and `before` is who was present until then. From this step on whatever nobody is with any more
    /// stands still.
    pub(super) fn stand_still(&mut self, before: Option<Presences>) {
        if self.running.lone.is_some() {
            return self.stand_alone();
        }
        self.running.now = None;
        let Some(w) = self.world.pe_world_mut().filter(|w| w.has_ranges()) else { return self.run_everywhere() };
        if !self.physics.notes_wakes() {
            self.physics.set_notes_wakes(true);
        }
        // What an entry woke since the last step.
        let until = before.as_ref().map_or_else(|| w.presences(), Presences::clone);
        goes_on(w, &until, self.physics.went_on());
        if let Some(before) = before {
            w.leave_cells(&before);
        }
        let now = Now { present: w.presences(), cells: RefCell::default() };
        let places = w.places();
        // What has no place is everywhere.
        let runs = |x: ObjectId| places.cell(x).is_none_or(|c| now.cell(w, c) && !w.is_copy(x));
        // What stood here as a copy until nobody was left who could say how it is: a crate that hung in the air falls. It costs what stands, but only in the step in which somebody
        // falls silent, a word or a place comes in, the end of somebody who is gone is known, or this machine's player goes elsewhere (@engine-architect): a headset may be asleep for hours.
        let silent = self.cells.arrivals.4.now();
        if silent.is_nobody() || w.holds_all().is_none() {
            self.running.looked = None;
        } else {
            let range = self.cells.arrivals.me().and_then(|me| now.present.range(&me).cloned());
            let is = Looked {
                at: self.frame,
                silent,
                words: w.all_words(),
                gone: w.all_gone(),
                here: w.here().clone(),
                range,
            };
            if !self.running.looked.as_ref().is_some_and(|was| was.holds(&is)) {
                let waits = self.physics.standing().into_iter().flatten();
                let woken: Vec<ObjectId> = waits.filter(|x| w.runs_as_guess(*x) && runs(*x)).collect();
                self.faults += u64::from(!woken.is_empty() && self.physics.go_on(&woken).is_err());
            }
            self.running.looked = Some(is);
        }
        let stopped = match self.physics.stand_where(runs) {
            Ok(s) => s,
            Err(_) => {
                self.faults += 1;
                Vec::new()
            }
        };
        let steps = w.steps();
        for g in stopped {
            if g.iter().any(|&x| w.is_copy(x)) {
                continue;
            }
            // The mark of a cell that was left just now says the same.
            if w.stands_since(&g) != Some(steps) {
                w.stops(&g, steps);
            }
        }
        self.running.now = Some(now);
    }

    /// Of which objects no script runs in this step, now that it is known what stands still in it.
    pub(super) fn scripts_stand(&mut self) {
        let scripted = self.world.scripted();
        self.running.stands = match (&self.running.lone, &self.running.now) {
            _ if !scripted => None,
            (Some(waits), _) => {
                let all: BTreeSet<ObjectId> = waits.iter().flat_map(|w| &w.all).copied().collect();
                (!all.is_empty()).then(|| Arc::new(Standing::lone(all)))
            }
            // What stands sleeps by now, so whatever is awake moves in this step.
            (None, Some(_)) => self.world.pe_world().map(|w| Arc::new(w.standing(self.physics.awake_objects()))),
            (None, None) => None,
        };
    }

    /// What [`Self::scripts_stand`] found.
    pub(super) fn what_stands(&self) -> Option<Arc<Standing>> {
        self.running.stands.clone()
    }

    /// `came` are in now, as a state from elsewhere has them: awake, also what stands still there (pe-physics' `still.rs`). That stands
    /// here too, from now on, and its marks say since when. The next step would take it for stopped just then, and say so.
    pub(super) fn stand_as_came(&mut self, came: &BTreeSet<ObjectId>) -> Result<(), PhysicsError> {
        if self.running.lone.is_some() {
            return Ok(());
        }
        let Some(w) = self.world.pe_world_mut().filter(|w| w.has_ranges()) else { return Ok(()) };
        let (now, places) = (w.presences(), w.places());
        let runs = |x: ObjectId| !came.contains(&x) || places.cell(x).is_none_or(|c| w.time_runs(&now, &c));
        let steps = w.steps();
        for g in self.physics.stand_where(runs)? {
            if w.stands_since(&g).is_none() {
                w.stops(&g, steps);
            }
        }
        // One that came without its cell brings the mark that it left there.
        let mut rows: Vec<(u64, ObjectId)> = came.iter().filter_map(|&x| Some((w.stop_of(x)?.0, x))).collect();
        rows.sort_unstable();
        for (since, x) in rows {
            w.mark_bare_cells_of(&self.physics.island_of(x), since);
        }
        Ok(())
    }

    /// Asks once more for whom time runs, as the next step will: for a table of what that costs.
    #[doc(hidden)]
    pub fn ask_again(&mut self) {
        self.stand_still(None);
    }

    /// The physics step is over: what was touched goes on.
    pub(super) fn after_standing(&mut self) {
        if self.running.lone.is_some() {
            return self.touched_alone();
        }
        let went_on = match &self.running.now {
            Some(_) => self.physics.went_on(),
            None => return,
        };
        let Some(w) = self.world.pe_world() else { return };
        let (copies, mut own): (Vec<_>, Vec<_>) = went_on.into_iter().partition(|g| g.iter().any(|&x| w.is_copy(x)));
        // What of such a group isn't a copy goes on all the same.
        let of_own = |g: &Vec<ObjectId>| g.iter().copied().filter(|&x| !w.is_copy(x)).collect::<Vec<_>>();
        own.extend(copies.iter().map(of_own).filter(|g| !g.is_empty()));
        self.touched_copies(copies);
        let Some(now) = &self.running.now else { return };
        let Some(w) = self.world.pe_world_mut() else { return };
        goes_on(w, &now.present, own);
    }

    /// What runs here though it is old, since nobody who can be reached knows better ([`World::runs_as_guess`]), is a guess: whatever moved of it, or if `scripted`, what
    /// scripts did something to. It ends as any guess does that went by a copy ([`pe_world::leans`]): once the one who is silent has said how it was, or their end is known.
    /// What rests there needs no mark: whoever reads it knows that it is old. It costs what is awake, while somebody is silent,
    /// and asks once for each place.
    pub(super) fn mark_unheard(&mut self, f: Frame, scripted: bool) {
        if self.running.now.is_none() || self.cells.arrivals.4.now().is_nobody() {
            return;
        }
        let all: Vec<ObjectId> = match scripted {
            true => self.telling.scripted().collect(),
            false => self.physics.awake_objects(),
        };
        let Some(w) = self.world.part_world_mut().filter(|w| w.holds_all().is_some()) else { return };
        let places = w.places();
        let mut by_cell: BTreeMap<CellKey, Vec<ObjectId>> = BTreeMap::new();
        for x in all {
            if let Some(c) = places.cell(x) {
                by_cell.entry(c).or_default().push(x);
            }
        }
        for (_, mut all) in by_cell.into_iter().filter(|(c, _)| w.is_unheard(c)).collect::<Vec<_>>() {
            all.retain(|x| w.runs_as_guess(*x));
            if all.is_empty() {
                continue;
            }
            let on = w.goes_by(all.iter().copied(), f);
            w.want_newest_of(all.iter().copied(), f);
            w.mark_leaning(w.with_all_below(all), f, &on);
        }
    }

    /// Something that runs here touched these groups, which are here only as they were. Whether they really are there nobody has said yet: so
    /// whatever touched them is a guess from this step on, and where they lie is wanted anew. The copies need no mark: whoever reads one knows that it is one.
    fn touched_copies(&mut self, groups: Vec<Vec<ObjectId>>) {
        if groups.is_empty() {
            return;
        }
        let f = self.frame;
        let all: BTreeSet<Vec<ObjectId>> =
            groups.iter().filter_map(|g| g.first()).map(|&x| self.physics.island_of(x)).collect();
        let Some(w) = self.world.pe_world_mut() else { return };
        w.want_newest_of(groups.into_iter().flatten(), f);
        for island in all {
            let (copies, own): (Vec<ObjectId>, Vec<ObjectId>) = island.into_iter().partition(|&x| w.is_copy(x));
            w.want_newest_of(copies.iter().copied(), f);
            let on = w.goes_by(copies, f);
            w.mark_leaning(w.with_all_below(own), f, &on);
        }
    }

    /// The frame is over, and everything is where it is now. What moves where time stands, or came to rest there in this frame, has
    /// stood since the next step, unless somebody comes there with the entries of that. It costs what is awake.
    pub(super) fn stops_here(&mut self) {
        self.telling.stopped.clear();
        if self.running.lone.is_some() || self.running.now.is_none() {
            return;
        }
        let Some(w) = self.world.pe_world_mut() else { return };
        let (now, places) = (Now { present: w.presences(), cells: RefCell::default() }, w.places());
        // A copy that was touched stands again with the next step, and says nothing of it.
        let runs = |x: ObjectId| places.cell(x).is_none_or(|c| now.cell(w, c));
        let mut stopped = self.physics.awake_where(runs);
        let rests = self.physics.came_to_rest();
        // What rests with something of it where somebody is has no mark, but whoever isn't near is told of it all the same.
        self.telling.stopped.extend(stopped.iter().chain(&rests).flatten().copied());
        stopped.extend(rests.into_iter().filter(|g| !g.iter().any(|&x| runs(x))));
        // The frame is counted already.
        let next = w.steps();
        for g in stopped {
            w.stops(&g, next);
        }
    }

    /// This is the lone world of a place that wakes. All of it runs but for `waits`.
    pub(super) fn goes_on_alone(&mut self, waits: Vec<Waits>) -> Option<()> {
        self.physics.set_notes_wakes(true);
        let standing = self.physics.standing().concat();
        self.running.lone = Some(waits);
        let runs: Vec<ObjectId> = standing.into_iter().filter(|&x| !self.running.waits(x)).collect();
        self.physics.go_on(&runs).ok().map(|_| ())
    }

    /// In a lone world: what has its step now goes on, and the rest of what waits stands.
    fn stand_alone(&mut self) {
        self.touched_alone();
        let steps = self.world.pe_world().map_or(0, |w| w.steps());
        let lone = self.running.lone.as_mut().expect("asked before");
        let (due, waits): (Vec<_>, Vec<_>) = std::mem::take(lone).into_iter().partition(|w| w.step <= steps);
        *lone = waits;
        // What its rows say of a frame is as of this very step.
        let due: Vec<ObjectId> = due.into_iter().flat_map(|w| w.groups).flatten().collect();
        self.faults += u64::from(self.physics.go_on(&due).is_err());
        let running = &self.running;
        self.faults += u64::from(self.physics.stand_where(|x| !running.waits(x)).is_err());
    }

    /// In a lone world: what waited and was touched goes on before its step has come, with its times moved back to now.
    fn touched_alone(&mut self) {
        let Some(w) = self.world.pe_world_mut() else { return };
        let lone = self.running.lone.as_mut().expect("asked before");
        for g in self.physics.went_on() {
            for at in lone.iter_mut().filter(|at| at.all.contains(&g[0])) {
                let all: BTreeSet<ObjectId> = w.with_all_below(g.iter().copied());
                w.move_times_of(w.steps() as i64 - at.step as i64, |x| all.contains(&x) && at.all.contains(&x));
                at.all.retain(|x| !all.contains(x));
                at.groups.retain(|h| h[0] != g[0]);
            }
        }
    }

    /// Everybody has the whole world again, so everything goes on.
    fn run_everywhere(&mut self) {
        if !self.physics.notes_wakes() {
            return;
        }
        let standing: Vec<ObjectId> = self.physics.standing().concat();
        self.faults += u64::from(self.physics.go_on(&standing).is_err());
        self.physics.set_notes_wakes(false);
    }

    /// Whether time runs everywhere in this step: then nobody need ask for one thing.
    pub fn runs_everywhere(&self) -> bool {
        self.running.now.is_none() && self.running.lone.iter().flatten().next().is_none()
    }

    /// Whether time runs for `x` in this step: somebody is with it, or with what it touches or is joined to. For what has no body
    /// it goes by its cell; what has no place is everywhere.
    pub fn runs(&self, x: ObjectId) -> bool {
        if self.running.lone.is_some() {
            return !self.running.waits(x) || self.physics.island_of(x).into_iter().any(|x| !self.running.waits(x));
        }
        let (Some(now), Some(w)) = (&self.running.now, self.world.pe_world()) else { return true };
        let places = w.places();
        let by_cell = |x: ObjectId| places.cell(x).is_none_or(|c| now.cell(w, c) && !w.is_copy(x));
        by_cell(x) || (self.physics.has_body(x) && self.physics.island_of(x).into_iter().any(by_cell))
    }

    /// Of `rows`, those whose players time runs for.
    pub(super) fn who_run(&self, rows: Vec<PlayerRow>) -> Vec<PlayerRow> {
        if self.runs_everywhere() { rows } else { rows.into_iter().filter(|r| self.runs(r.body)).collect() }
    }

    /// The hands for which time stands still, and what they hold, in id order: they stay as they are.
    pub(super) fn still_hands(&self, hands: &[HandRow]) -> BTreeSet<ObjectId> {
        if self.runs_everywhere() {
            return BTreeSet::new();
        }
        let mut out: BTreeSet<ObjectId> = hands.iter().map(|h| h.hand).filter(|&h| !self.runs(h)).collect();
        let held: Vec<ObjectId> =
            self.world.claims().iter().filter(|c| out.contains(&c.hand)).map(|c| c.object).collect();
        out.extend(held);
        out
    }
}

/// Each of `groups` was touched, or something wrote to it: it goes on, with all that hangs on it, if it stood for those who were
/// present as `now` says.
fn goes_on(w: &mut World, now: &Presences, groups: Vec<Vec<ObjectId>>) {
    groups.iter().for_each(|g| w.goes_on(now, g));
}
