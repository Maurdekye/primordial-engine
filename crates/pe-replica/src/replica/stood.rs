//! (Regions) The minute of a place where nobody was (world-model.md 3.5a). Time stood still there from the frame its last player
//! left, and runs again from the frame `wakes` at which somebody's signed presence takes it in. A part of what was missed is
//! caught up, before that frame, by the cell alone ([`CAUGHT_UP`]; nothing, for the cells of a player who jumps ahead).
//! Whoever does it gets the same, whatever else they have:
//!
//! - **Its neighbours aren't looked at,** and nothing is a guess because of them. The members, settings and scripts are those
//!   at `wakes`, and nobody's actions are in it: one at a place that stands still waits until that goes on.
//! - **The fixed things around it are there,** as they are at `wakes`: those that lie in a larger cell and reach into it, such as the floor
//!   of a hall ([`FixedAround`]). Whoever is present in the place has them too. Else whatever hung above one would be below it afterwards.
//! - **What had come there while nobody had the place** goes on together with it (`along`), or that would fall through its floor.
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

use std::sync::Weak;

use pe_core::coords::{CellKey, MAX_LEVEL, cell_size};
use pe_physics::GroupedImage;
use pe_world::World;
use pe_world::here::{CellState, Here, Known, covers};
use pe_world::stood::{Stood, Waits};

use super::by_group::groups_of;
use super::cells::Arrival;
use super::notes::Area;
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
    /// The physics of what isn't the place's own: what goes on along with it, and what is around.
    more: Vec<GroupedImage>,
    /// Fixed things that are only there to be met.
    around: BTreeSet<ObjectId>,
    open: World,
}

/// The fixed things in the larger cells of one state, and in those beside, each cell's looked up once however many places wake there. A hall or a
/// city can be one thing with thousands of parts, and all of its cells wake at once when somebody comes.
#[derive(Clone, Debug, Default)]
pub(super) struct FixedAround {
    /// Of which state they are: its frame and its physics.
    of: Option<(Frame, Weak<Keyframe>)>,
    cells: BTreeMap<CellKey, Arc<[(ObjectId, Area)]>>,
}

impl FixedAround {
    /// From here on it is asked about the state at `f` with this physics. What it knows of another one goes.
    pub fn at(&mut self, f: Frame, image: &Arc<Keyframe>) {
        let same = |(at, of): &(Frame, Weak<Keyframe>)| *at == f && of.as_ptr() == Arc::as_ptr(image);
        if !self.of.as_ref().is_some_and(same) {
            *self = FixedAround { of: Some((f, Arc::downgrade(image))), cells: BTreeMap::new() };
        }
    }

    /// The fixed things of `world` that reach into one of `cells` and lie in a larger one, or in one beside it. It costs the large things around
    /// the first time, and then a look at where each of them is.
    pub fn reach_into(
        &mut self,
        world: &World,
        image: &GroupedImage,
        origin: Pos,
        cells: impl IntoIterator<Item = CellKey>,
    ) -> BTreeSet<ObjectId> {
        let mut out = BTreeSet::new();
        for c in cells {
            let corners = c.min_corner().zip(cell_size(c.level));
            let Some((lo, hi)) = corners.and_then(|(lo, edge)| Some((lo, lo.checked_add(Offset([edge; 3])).ok()?)))
            else {
                continue;
            };
            let area = Area { lo: (lo - origin).0, hi: (hi - origin).0 };
            for d in around(c, lo, hi) {
                let fixed = self.cells.entry(d).or_insert_with(|| {
                    let all = world.with_all_below(world.things_in(&[(d, false)]));
                    let fixed = all.into_iter().filter(|x| image.has_static(*x));
                    fixed.filter_map(|x| Some((x, Area::of_body(world, origin, x)?))).collect()
                });
                out.extend(fixed.iter().filter(|(_, a)| a.meets(&area)).map(|(x, _)| *x));
            }
        }
        out
    }
}

/// The cells beside `c`, which reaches from `lo` to `hi`, and the larger ones, from which something may reach into it.
fn around(c: CellKey, lo: Pos, hi: Pos) -> Vec<CellKey> {
    let mut out = Vec::new();
    for level in c.level..=MAX_LEVEL {
        let Some(edge) = cell_size(level) else { break };
        let reach = Offset([edge / CELLS_REACH_OUT; 3]);
        let from = lo.checked_sub(reach).unwrap_or(lo).cell(level);
        let Some((from, to)) = from.zip(hi.checked_add(reach).unwrap_or(hi).cell(level)) else { continue };
        for x in from.c[0]..=to.c[0] {
            for y in from.c[1]..=to.c[1] {
                out.extend((from.c[2]..=to.c[2]).map(|z| CellKey { level, c: [x, y, z] }));
            }
        }
    }
    out.retain(|d| *d != c);
    out
}

/// A thing reaches out of its cell by at most this part of the cell's edge.
const CELLS_REACH_OUT: f64 = 8.0;

/// A group that has left the cell, as it was when it had, with all that hangs on it.
struct Outside {
    ids: BTreeSet<ObjectId>,
    bodies: Vec<ObjectId>,
    world: World,
    image: GroupedImage,
}

/// How many frames of what a place missed until `at` are caught up, by at most `most`. `all`: the states of which it is put together.
fn missed<'a>(all: impl IntoIterator<Item = &'a Arrival>, now: &World, at: Frame, most: Duration) -> u64 {
    // By the domain's steps, which count on from one session to the next: a place can come from the domain's file, stopped in
    // an earlier one. Nothing comes before a session's first frame.
    let stopped = |a: &Arrival| a.world.first_stop().map_or(a.world.steps(), |s| s.min(a.world.steps()));
    let first = all.into_iter().map(stopped).min().unwrap_or(now.steps());
    // Somebody may have played on alone with it for longer than was played here: then it missed nothing.
    now.steps().saturating_sub(first).min(now.rate().frames(most)).min(at.0)
}

impl<W: WorldModel<Saved = World> + Clone> ReplicaImpl<W> {
    /// `a`, whose cells stood still since its frame, for a world in which nobody is there at `at` either: it stands on, as far back as it
    /// would be caught up ([`CAUGHT_UP`]), and gets its minute here once somebody comes ([`super::wakes`]). It is no real state
    /// ([`CellState::Started`]) but in the `real` ones, in which nobody was since. What of it lies elsewhere by now stays there, with its whole group. `None` if this replica can't give the
    /// state of `at`, or something of a group went meanwhile: then it waits until somebody comes.
    pub(super) fn standing(&self, a: &Arrival, at: Frame, real: &dyn Fn(&CellKey) -> bool) -> Option<Arrival> {
        let (now, image) = self.state_of(at)?;
        let goes_on = Frame(at.0 - missed([a], now, at, CAUGHT_UP));
        let mut here = Here::only_from(MAX_LEVEL + 1);
        for &(c, known) in &a.cells {
            here.set(c, Known { state: CellState::Whole { since: goes_on }, within: known.within });
        }
        let (places, its) = (now.places(), a.cells.iter().map(|(c, known)| (*c, known.within)).collect());
        let elsewhere = |x: &ObjectId| now.store().exists(*x) && places.cell(*x).is_some_and(|c| !covers(&its, &c));
        let of = a.image.groups.values().filter(|g| g.members.iter().any(elsewhere));
        let away: BTreeSet<ObjectId> = of.flat_map(|g| g.members.iter().copied()).collect();
        let away = a.world.with_all_below(a.ids.iter().copied().filter(elsewhere).chain(away));
        let ids: BTreeSet<ObjectId> = a.ids.difference(&away).copied().collect();
        let woken = now.woken(&a.world, &ids, here, goes_on, &a.image.islands()).ok()?;
        let broken = |members: &[ObjectId]| {
            members.iter().any(|x| woken.went.contains(x)) && members.iter().any(|x| woken.ids.contains(x))
        };
        if a.image.groups.values().any(|g| broken(&g.members)) {
            return None;
        }
        let image = a.image.stood(groups_of(image)?, 0).ok()?;
        let (world, ids) = woken.stands_on(at);
        let state = |c: &CellKey| match real(c) {
            true => CellState::Whole { since: at },
            false => CellState::Started { since: at },
        };
        let cells = a.cells.iter().map(|&(c, known)| (c, Known { state: state(&c), ..known })).collect();
        Some(Arrival {
            at,
            cells,
            world,
            ids,
            named: None,
            tellers: Vec::new(),
            image,
            replaces: a.replaces,
            woke: false,
            own: None,
            older: None,
        })
    }

    /// Keeps the state of `f` as long as anything from so far back is kept, however old it gets and however seldom this replica
    /// keeps one otherwise. To be called when a presence comes in that wakes a place at `f`, before the next
    /// [`Replica::advance`] steps it.
    pub fn keep_state(&mut self, f: Frame) {
        self.ring.ask(f);
    }

    /// The state kept of `f` counts as one that is stated. `false` if there's none. For tests that state nothing.
    #[doc(hidden)]
    pub fn count_as_stated(&mut self, f: Frame) -> bool {
        let key = self.ring.get(f).cloned();
        let came = self.cells.arrivals.came_before(f.next());
        key.is_some_and(|key| self.given.insert(f, (key, came)).is_none())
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
        self.stood_from((a, None), (&now.world, &now.image), wakes, most, elsewhere, &mut FixedAround::default())
    }

    /// The fixed things that reach into each of `cells` at `f`, a kept state: looked up with what was looked up for the ones before, as when
    /// they wake, or not. For tests.
    #[doc(hidden)]
    pub fn fixed_around_each(&self, f: Frame, cells: &[CellKey], together: bool) -> Option<Vec<BTreeSet<ObjectId>>> {
        let (now, mut fixed) = (self.ring.get(f)?, FixedAround::default());
        let image = groups_of(&now.image)?;
        let of = cells.iter().map(|c| {
            if !together {
                fixed = FixedAround::default();
            }
            fixed.reach_into(&now.world, image, self.origin, [*c])
        });
        Some(of.collect())
    }

    /// [`Self::stood_still`], with the state at the start of `wakes` given. `along`: what came to these cells since, while they weren't here,
    /// and is in no copy of them. `fixed` knows of that same state, or of nothing yet.
    pub(super) fn stood_from(
        &self,
        (a, along): (&Arrival, Option<&Arrival>),
        (now, image): (&World, &Keyframe),
        wakes: Frame,
        most: Duration,
        elsewhere: &BTreeSet<ObjectId>,
        fixed: &mut FixedAround,
    ) -> Option<StoodStill<W>> {
        let caught_up = missed([Some(a), along].into_iter().flatten(), now, wakes, most);
        let goes_on = Frame(wakes.0 - caught_up);
        // Its map has its cells and no others, whatever is here.
        let mut here = Here::only_from(MAX_LEVEL + 1);
        for &(c, known) in &a.cells {
            here.set(c, Known { state: CellState::Whole { since: goes_on }, within: known.within });
        }
        let all: Vec<(&Arrival, Vec<Vec<ObjectId>>)> =
            [Some(a), along].into_iter().flatten().map(|a| (a, a.image.islands())).collect();
        let stood: Vec<Stood<'_>> =
            all.iter().map(|(a, islands)| Stood { world: &a.world, ids: &a.ids, islands }).collect();
        let mut woken = now.woken_together(&stood, here, goes_on).ok()?;
        let of_now = groups_of(image)?;
        let image = a.image.stood(of_now, caught_up).ok()?;
        let mut more: Vec<GroupedImage> = Vec::new();
        if let Some(b) = along {
            // What the two lean on in common is as the place has it.
            let part = b.image.without_fixed(a.image.objects().filter(|x| a.image.has_static(*x)));
            more.push(part.stood(of_now, caught_up).ok()?);
        }
        let of_cells = a.cells.iter().map(|(c, _)| *c);
        let around: BTreeSet<ObjectId> = fixed
            .reach_into(now, of_now, self.origin, of_cells)
            .into_iter()
            .filter(|x| !woken.ids.contains(x) && ![&image].into_iter().chain(&more).any(|i| i.holds(*x)))
            .collect();
        if !around.is_empty() {
            let fixed = of_now.only(&around.iter().copied().collect::<Vec<_>>()).ok()?.0;
            more.push(fixed.stood(of_now, caught_up).ok()?);
            // With what they hang below, or they would be elsewhere.
            let above = |x: &ObjectId| std::iter::successors(Some(*x), |&x| now.store().parent(x));
            let rows: BTreeSet<ObjectId> = around.iter().flat_map(above).filter(|x| !woken.ids.contains(x)).collect();
            woken.world.put_in(now, &rows).ok()?;
        }
        let mut open = a.world.clone();
        if let Some(b) = along.filter(|b| !b.world.alone().is_empty()) {
            let mut alone = b.world.alone().clone();
            alone.extend(a.world.alone());
            open.set_alone(alone);
        }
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
            more,
            around,
            open,
        })
    }
}

impl<W: WorldModel<Saved = World> + Clone> StoodStill<W> {
    /// Steps it. `None` if a step couldn't be made: a script whose module isn't here, or a refusal of the physics.
    pub fn run(self) -> Option<Arrival> {
        let mut r = self.copy.build(None)?;
        let mut missed: BTreeSet<ObjectId> = BTreeSet::new();
        for part in &self.more {
            missed.extend(r.physics.put_in(part).ok()?.missed.into_iter().flat_map(|(x, y)| [x, y]));
        }
        r.physics.look_anew(missed).ok()?;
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
        // Something may have come to rest on one of them since it stood there: it touches the real one from here on (@pushout-eng). Where all of this
        // goes in, only what lies beside it is looked at.
        let mut missed: BTreeSet<ObjectId> = BTreeSet::new();
        for o in &outside {
            let (_, now) = r.save_state()?;
            let image = o.image.stood(groups_of(&now)?, 0).ok()?;
            missed.extend(r.physics.put_in(&image).ok()?.missed.into_iter().flat_map(|(x, y)| [x, y]));
            r.world.part_world_mut()?.put_in(&o.world, &o.ids).ok()?;
        }
        r.physics.look_anew(missed).ok()?;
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
        ids.retain(|x| !apart.contains(x) && !self.around.contains(x));
        let (world, now) = r.save_state()?;
        let bodies: Vec<ObjectId> = ids.iter().copied().filter(|&x| r.physics.has_body(x)).collect();
        let (image, along) = groups_of(&now)?.only(&bodies).ok()?;
        ids.extend(along);
        let world = world.part_of(&ids).ok()?;
        let since = CellState::Whole { since: self.wakes };
        let cells = self.cells.iter().map(|&(c, known)| (c, Known { state: since, ..known })).collect();
        Some(Arrival {
            at: self.wakes,
            cells,
            world,
            ids,
            named: None,
            tellers: Vec::new(),
            image,
            replaces: false,
            woke: true,
            own: None,
            older: None,
        })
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
