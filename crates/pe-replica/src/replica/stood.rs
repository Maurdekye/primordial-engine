//! (Regions) The minute of a place where nobody was (world-model.md 3.5a). Time stood still there from the frame its last player
//! left, and runs again from the frame `wakes` at which somebody's signed presence takes it in. A part of what was missed is
//! caught up, before that frame, by the cell alone ([`CAUGHT_UP`]; nothing, for the cells of a player who jumps ahead).
//! Whoever does it gets the same, whatever else they have:
//!
//! - **Its neighbours aren't looked at,** and nothing is a guess because of them. The members, settings and scripts are those
//!   at `wakes`, and nobody's actions are in it: one at a place that stands still waits until that goes on.
//! - **A group gets its minute once,** in the first of its cells that wakes. In another cell's it stands there immovable
//!   (`elsewhere`), so that what falls on it doesn't fall through, and doesn't come out of it.
//! - **What stopped later than the rest** (something that ran had touched it) begins its minute there: until its own step it
//!   stands, as in the running world, and goes on earlier if something touches it ([`super::still`]).
//! - **A group that has left the cell** stands where it did, immovable too, and goes on at `wakes` with the speed it had.
//!
//! `wakes` is a frame the world names, so everybody has it: the presence it follows from is asked about before it is stepped
//! ([`ReplicaImpl::keep_state`]), and a late one steps that frame again.
//!
//! What comes out is an [`Arrival`] as of `wakes`, and [`ReplicaImpl::arrive`] steps it on with everybody's actions.

use pe_core::coords::{CellKey, MAX_LEVEL};
use pe_physics::GroupedImage;
use pe_world::World;
use pe_world::here::{CellState, Here, Known};
use pe_world::stood::Waits;

use super::by_group::groups_of;
use super::cells::Arrival;
use super::*;
use crate::world::BodyKind;

/// How much is caught up at most, of a place where nobody was.
pub const CAUGHT_UP: Duration = Duration::from_secs(60);

/// A place's lone minute, to be stepped on whatever thread ([`Self::run`]).
pub struct StoodStill<W: WorldModel> {
    copy: CopyFrom<W>,
    cells: Vec<(CellKey, Known)>,
    wakes: Frame,
    ids: BTreeSet<ObjectId>,
    went: BTreeSet<ObjectId>,
    waits: Vec<Waits>,
    elsewhere: BTreeSet<ObjectId>,
    open: World,
}

/// A group that has left the cell, as it was when it had, with all that hangs on it.
struct Outside {
    ids: BTreeSet<ObjectId>,
    bodies: Vec<ObjectId>,
    world: World,
    image: GroupedImage,
}

impl<W: WorldModel<Saved = World> + Clone> ReplicaImpl<W> {
    /// Keeps the state of `f` as long as anything from so far back is kept, however old it gets and however seldom this replica
    /// keeps one otherwise. To be called when a presence comes in that wakes a place at `f`, before the next
    /// [`Replica::advance`] steps it.
    pub fn keep_state(&mut self, f: Frame) {
        self.ring.ask(f);
    }

    /// `a`, whose cells stood still since its frame, caught up to `wakes`, by at most this much. `None` if this replica has no
    /// state of `wakes` ([`Self::keep_state`]): then only somebody who was present since can tell what is there. `elsewhere`: the
    /// members of the groups that get their minute with another cell. `None` too where its components are none of the present
    /// scripts'.
    pub fn stood_still(
        &self,
        a: &Arrival,
        wakes: Frame,
        most: Duration,
        elsewhere: &BTreeSet<ObjectId>,
    ) -> Option<StoodStill<W>> {
        let now = self.ring.get(wakes)?;
        self.stood_from(a, (&now.world, &now.image), wakes, most, elsewhere)
    }

    /// [`Self::stood_still`], with the state at the start of `wakes` given.
    pub(super) fn stood_from(
        &self,
        a: &Arrival,
        (now, image): (&World, &Keyframe),
        wakes: Frame,
        most: Duration,
        elsewhere: &BTreeSet<ObjectId>,
    ) -> Option<StoodStill<W>> {
        // By the domain's steps, which count on from one session to the next: a place can come from the domain's file, stopped in
        // an earlier one. Nothing comes before a session's first frame.
        let first = a.world.first_stop().map_or(a.world.steps(), |s| s.min(a.world.steps()));
        // Somebody may have played on alone with it for longer than was played here: then it missed nothing.
        let missed = now.steps().saturating_sub(first);
        let caught_up = missed.min(now.rate().frames(most)).min(wakes.0);
        let goes_on = Frame(wakes.0 - caught_up);
        // Its map has its cells and no others, whatever is here.
        let mut here = Here::only_from(MAX_LEVEL + 1);
        for &(c, known) in &a.cells {
            here.set(c, Known { state: CellState::Whole { since: goes_on }, within: known.within });
        }
        let woken = now.woken(&a.world, &a.ids, here, goes_on, &a.image.islands()).ok()?;
        let image = a.image.stood(groups_of(image)?, caught_up).ok()?;
        let copy = CopyFrom {
            arrivals: Default::default(),
            telling: Default::default(),
            // Its own: this one's bodies aren't the live line's.
            spare: Default::default(),
            logs: (false, false),
            notes: false,
            world: self.world.clone(),
            config: self.config.clone(),
            saved: woken.world,
            physics: SeedPhysics::Key(Arc::new(Keyframe::Grouped(image)), Arc::new(self.physics.registry_snapshot())),
            frame: goes_on,
            stale: None,
            vector: Vector::default(),
            runner: self.copy_runner()?,
            #[cfg(test)]
            fault: None,
        };
        Some(StoodStill {
            copy,
            cells: a.cells.clone(),
            wakes,
            ids: woken.ids,
            went: woken.went,
            waits: woken.waits,
            elsewhere: elsewhere.clone(),
            open: a.world.clone(),
        })
    }
}

impl<W: WorldModel<Saved = World> + Clone> StoodStill<W> {
    /// Steps it. `None` if a step couldn't be made: a script whose module isn't here, or a refusal of the physics.
    pub fn run(self) -> Option<Arrival> {
        let mut r = self.copy.build(None)?;
        for &x in &self.went {
            if r.physics.has_body(x) {
                r.physics.remove_body(x).ok()?;
            }
        }
        r.goes_on_alone(self.waits)?;
        let elsewhere: Vec<ObjectId> = self.elsewhere.iter().copied().filter(|x| r.physics.has_body(*x)).collect();
        r.physics.take_out(&elsewhere).ok()?;
        stand(&mut r, &elsewhere)?;
        let mut outside: Vec<Outside> = Vec::new();
        while r.frame < self.wakes {
            let left = leaving(&r, &elsewhere, &outside);
            for bodies in left {
                outside.push(set_down(&mut r, bodies)?);
            }
            let f = r.frame;
            r.step(&[], false);
            (r.frame > f).then_some(())?;
        }
        // What stood outside goes on from here.
        for o in &outside {
            o.bodies.iter().try_for_each(|&x| r.physics.remove_body(x)).ok()?;
        }
        elsewhere.iter().try_for_each(|&x| r.physics.remove_body(x)).ok()?;
        for o in &outside {
            let (_, now) = r.save_state()?;
            let image = o.image.stood(groups_of(&now)?, 0).ok()?;
            r.physics.put_in(&image).ok()?;
            r.world.part_world_mut()?.put_in(&o.world, &o.ids).ok()?;
        }
        let w = r.world.part_world_mut()?;
        // Nobody else has other neighbours in mind: what this world alone couldn't say is no guess.
        w.guesses_of(&self.open);
        let of: Vec<_> = self.cells.iter().map(|&(c, known)| (c, known.within)).collect();
        // What a script made is there too, and the marks of what it removed.
        let places = w.places();
        let mut ids: BTreeSet<ObjectId> = w.store().objects().filter(|&x| places.cell(x).is_some()).collect();
        ids.extend(self.ids.iter().copied().filter(|&x| w.store().exists(x) || w.went_from(x).is_some()));
        ids.extend(w.gone_in(&of));
        let apart = w.with_all_below(self.elsewhere.iter().copied());
        ids.retain(|x| !apart.contains(x));
        let (world, now) = r.save_state()?;
        let bodies: Vec<ObjectId> = ids.iter().copied().filter(|&x| r.physics.has_body(x)).collect();
        let (image, along) = groups_of(&now)?.only(&bodies).ok()?;
        ids.extend(along);
        let world = world.part_of(&ids).ok()?;
        let since = CellState::Whole { since: self.wakes };
        let cells = self.cells.iter().map(|&(c, known)| (c, Known { state: since, ..known })).collect();
        Some(Arrival { at: self.wakes, cells, world, ids, named: None, image, replaces: false, woke: true, own: None })
    }
}

/// `bodies` stand where they are and are moved by nothing, though everything else meets them.
fn stand<W: WorldModel>(r: &mut ReplicaImpl<W>, bodies: &[ObjectId]) -> Option<()> {
    for &x in bodies {
        // One that has no row of a body, a hand's say, holds nothing up.
        if let Some(mut row) = r.world.body(x).ok()? {
            row.kind = BodyKind::Static;
            r.physics.add_body(x, &bodies::desc(&row, r.origin)).ok()?;
        }
    }
    Some(())
}

/// The groups with nothing left in the cells that were not set down yet: their bodies, with those of all that hangs on them.
fn leaving<W: WorldModel>(r: &ReplicaImpl<W>, elsewhere: &[ObjectId], outside: &[Outside]) -> Vec<Vec<ObjectId>> {
    let Some(w) = r.world.part_world() else { return Vec::new() };
    let places = w.places();
    let out = |x: &ObjectId| places.cell(*x).is_some_and(|c| !w.here().has(&c));
    let stands = |x: &ObjectId| elsewhere.contains(x) || outside.iter().any(|o| o.ids.contains(x));
    let (mut seen, mut all) = (BTreeSet::new(), Vec::new());
    for x in r.physics.objects() {
        if !out(&x) || stands(&x) || seen.contains(&x) || r.physics.is_static(x) {
            continue;
        }
        // Its group, all that hangs on that, and their groups.
        let mut bodies = vec![x];
        while let Ok((group, _)) = r.physics.group_of(&bodies, false) {
            let below = w.with_all_below(group.iter().copied());
            let more = below.into_iter().filter(|b| r.physics.has_body(*b) && !r.physics.is_static(*b));
            let next: Vec<ObjectId> = group.iter().copied().chain(more).collect::<BTreeSet<_>>().into_iter().collect();
            if next.len() == bodies.len() {
                break;
            }
            bodies = next;
        }
        seen.extend(bodies.iter().copied());
        if bodies.iter().all(out) {
            all.push(bodies);
        }
    }
    all
}

/// Takes `bodies`, whole groups, out of the running world as they are, and lets them stand there.
fn set_down<W: WorldModel<Saved = World>>(r: &mut ReplicaImpl<W>, bodies: Vec<ObjectId>) -> Option<Outside> {
    let (world, key) = r.save_state()?;
    let (image, _) = groups_of(&key)?.only(&bodies).ok()?;
    r.physics.take_out(&bodies).ok()?;
    stand(r, &bodies)?;
    let ids = world.with_all_below(bodies.iter().copied());
    let bodies = bodies.into_iter().filter(|&x| r.physics.has_body(x)).collect();
    Some(Outside { ids, bodies, world, image })
}
