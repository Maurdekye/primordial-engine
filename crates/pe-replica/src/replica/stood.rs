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
//! - **What an older copy has of things that lie elsewhere is no news of them** (`as_now`, [`lies_elsewhere`]): the floor of a hall, the group
//!   that something hangs in, a crate that somebody carried off since. They are there in the minute as they are at `wakes`, the same for
//!   everybody who begins the place from this copy, and don't come out of it. What leaned on them falls, or is pushed, if they went.
//! - **Nor is it news of a player who is about, wherever they are** ([`World::on_those_about`]), and never of this machine's own: where their body is their own movements say, whether anybody counts as
//!   present in that cell or not. An older copy has it as it was then: such a one put a walking player back by eleven metres (case 28, batch 455).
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
use crate::world::{BodyKind, Change};

/// How much is caught up at most, of a place where nobody was.
pub const CAUGHT_UP: Duration = Duration::from_secs(60);

/// How far a minute is, for whoever waits for it: the steps made and how many there are, both 0 until it is begun.
#[derive(Debug, Default)]
pub(super) struct Steps([AtomicU64; 2]);

impl Steps {
    pub(super) fn made(&self) -> Option<(u64, u64)> {
        let [made, of] = [0, 1].map(|n| self.0[n].load(Ordering::Relaxed));
        (of > 0).then_some((made, of))
    }
}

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
    /// What lies somewhere and is only there along with the place: the fixed things around it with what they hang below, and what marks where members arrive.
    brought: BTreeSet<ObjectId>,
    /// What the copy has as it was, and lies elsewhere ([`lies_elsewhere`]); what hangs below it and is elsewhere for that; and what
    /// touched something of it that moves.
    as_now: BTreeSet<ObjectId>,
    carried: Vec<(ObjectId, Change)>,
    leaned: BTreeSet<ObjectId>,
    open: World,
    steps: Arc<Steps>,
}

/// What of `a`, an older state of its cells, lies elsewhere at `now`, and is there as it is now and not as `a` has it. Nothing that is a guess: that is
/// waited for ([`Places::waits_for`]). What moves counts as there if somebody is present there, or if `a` takes the place of nothing; else
/// the whole group comes with `a`.
///
/// `me`: this machine's player.
pub(super) fn lies_elsewhere(
    a: &Arrival,
    (now, image): (&World, &GroupedImage),
    me: Option<MemberKey>,
) -> BTreeSet<ObjectId> {
    let its: BTreeMap<CellKey, bool> = a.cells.iter().map(|(c, known)| (*c, known.within)).collect();
    let (places, all) = (now.places(), now.presences());
    let is = |x: &ObjectId| now.store().exists(*x) && !now.open().things.contains_key(x);
    let elsewhere = |x: &ObjectId| places.cell(*x).filter(|c| !covers(&its, c));
    let (mut out, mut tops) = (BTreeSet::new(), BTreeSet::new());
    let about = those_about(now, me);
    out.extend(about.iter().copied().filter(|x| a.ids.contains(x) && now.store().exists(*x)));
    for &x in a.ids.iter().filter(|x| is(x) && !about.contains(x)) {
        let Some(c) = elsewhere(&x) else { continue };
        let bodies = (a.image.holds(x), image.holds(x));
        if bodies == (false, false) || a.image.has_static(x) && image.has_static(x) {
            // Fixed, or without a body: most often it is as it was, and then it is no trouble.
            if !now.same_object(&a.world, x) || bodies.0 && !a.image.same_static(image, x) {
                tops.insert(now.unit_of(x));
            }
        } else if !a.replaces || all.in_cell(&c).next().is_some() {
            out.insert(x);
        }
    }
    // All of a thing is as it is now, or its body would be put together of both.
    out.extend(a.ids.iter().copied().filter(|x| is(x) && tops.contains(&now.unit_of(*x))));
    out
}

/// What an older copy says nothing of: what is on whoever is present anywhere, and on this machine's own player.
pub(super) fn those_about(now: &World, me: Option<MemberKey>) -> BTreeSet<ObjectId> {
    let mut about = now.on_those_about();
    about.extend(me.into_iter().flat_map(|me| now.on_player(me)));
    about
}

/// What of `a`, an older copy, was deleted since its frame, or changed by an edit from then on, by `now`, the state of `at`; and the marks of all that was deleted since then in its cells. An
/// edit is only kept until everybody has said what they did up to then, but a mark for half an hour ([`World::deleted_since`]). Nothing for one from the domain's file, which is as of no frame.
///
/// - **Of what an edit had to do with, only what is another now, with all that is one thing with it.** An edit names what it hung something on, too: with all below that taken for changed, one new box in the domain's own
///   group took every other one out of the copy (@chunks-reviewer).
/// - **What hangs below it as well if it is in another place,** though its own row is as it was, as where an answer goes in ([`ReplicaImpl::answer_goes_in`]).
/// - **Never what isn't here and wasn't deleted:** an edit is kept also if it was refused since it named something that isn't here. As the copy has it is better than not at all.
fn done_since(a: &Arrival, (now, at): (&World, Frame)) -> (BTreeSet<ObjectId>, BTreeSet<ObjectId>) {
    if a.at == Frame(0) {
        return Default::default();
    }
    let edits = now.edits_from(a.at).take_while(|e| e.at < at);
    let edited: BTreeSet<ObjectId> = edits.flat_map(|e| e.wrote()).copied().collect();
    let changed: Vec<ObjectId> = edited.into_iter().filter(|x| !now.same_but_digest(&a.world, *x)).collect();
    let both = [&a.world, now];
    let tops = both.map(|w| -> BTreeSet<ObjectId> {
        changed.iter().filter(|x| w.store().exists(**x)).map(|x| w.unit_of(*x)).collect()
    });
    let is_one =
        |x: &ObjectId| both.iter().zip(&tops).any(|(w, tops)| w.store().exists(*x) && tops.contains(&w.unit_of(*x)));
    // Without any edit there is nothing to go through.
    let its = a.ids.iter().copied().filter(|_| !changed.is_empty());
    let mut done: BTreeSet<ObjectId> = its.filter(is_one).collect();
    let is_at = |w: &World, x: ObjectId| w.store().world_transform(x);
    let moved: Vec<ObjectId> = changed.into_iter().filter(|x| is_at(&a.world, *x) != is_at(now, *x)).collect();
    both.iter().for_each(|w| done.extend(w.with_all_below(moved.iter().copied())));
    let went = |x: &ObjectId| now.deleted_since(*x, a.at);
    done.extend(a.ids.iter().copied().filter(|x| a.world.store().exists(*x) && went(x)));
    done.retain(|x| a.ids.contains(x) && (now.store().exists(*x) || went(x)));
    let of: Vec<(CellKey, bool)> = a.cells.iter().map(|(c, known)| (*c, known.within)).collect();
    let marks = now.gone_in(&of).into_iter().filter(|x| !now.is_mark(*x) && now.deleted_since(*x, a.at)).collect();
    (done, marks)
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
    /// the first time, and then a look at where each of them is. Whatever the number of cells, `world` is asked for its cells once: there are
    /// hundreds around a single one, up to the largest level, and a question to the world itself first brings its tries up to date and checks some of
    /// them. Games stood still for seconds because of that when places woke.
    pub fn reach_into(
        &mut self,
        world: &World,
        image: &GroupedImage,
        origin: Pos,
        cells: impl IntoIterator<Item = CellKey>,
    ) -> BTreeSet<ObjectId> {
        let (mut out, now) = (BTreeSet::new(), std::cell::OnceCell::new());
        for c in cells {
            let corners = c.min_corner().zip(cell_size(c.level));
            let Some((lo, hi)) = corners.and_then(|(lo, edge)| Some((lo, lo.checked_add(Offset([edge; 3])).ok()?)))
            else {
                continue;
            };
            let area = Area { lo: (lo - origin).0, hi: (hi - origin).0 };
            for d in around(c, lo, hi) {
                let fixed = self.cells.entry(d).or_insert_with(|| {
                    let now = now.get_or_init(|| world.cells_now());
                    let all = world.with_all_below(now.things_in(&[(d, false)]));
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
    /// state of `at`, or something of a group went meanwhile or lies elsewhere while the rest is still here: then it waits until somebody comes.
    ///
    /// **What was done there since `a`'s frame counts** (@engine-architect, @chunks-reviewer): what somebody deleted since then isn't in it, only its mark, and what an edit that is still kept had to do with stays as it is here,
    /// with all that hangs on it. Nobody else could ever say that it is missing, since whoever walks through is present in no small place. Not for a copy from the domain's file, which is as of no frame ([`done_since`]).
    pub(super) fn standing(&self, a: &Arrival, at: Frame, real: &dyn Fn(&CellKey) -> bool) -> Option<Arrival> {
        let (now, image) = self.state_of(at)?;
        let (done, marks) = done_since(a, (now, at));
        let without;
        let a = match done.is_empty() {
            true => a,
            false => {
                without = self.without_these(a, &done).ok()?;
                &without
            }
        };
        let goes_on = Frame(at.0 - missed([a], now, at, CAUGHT_UP));
        let mut here = Here::only_from(MAX_LEVEL + 1);
        for &(c, known) in &a.cells {
            here.set(c, Known { state: CellState::Whole { since: goes_on }, within: known.within });
        }
        let (places, its) = (now.places(), a.cells.iter().map(|(c, known)| (*c, known.within)).collect());
        // Nor does the body of anybody who is about stand on with it.
        let about = those_about(now, self.cells.arrivals.me());
        let lies_out = |x: &ObjectId| places.cell(*x).is_some_and(|c| !covers(&its, &c));
        let elsewhere = |x: &ObjectId| now.store().exists(*x) && (about.contains(x) || lies_out(x));
        // If they touched something else in the copy that still lies here, or if it is a crate that somebody carried off, only the minute can say what became of the rest: taken for gone with it, nothing
        // would ever bring that back (@chunks-reviewer).
        let stays = |x: &ObjectId| now.store().exists(*x) && !elsewhere(x);
        if a.image.groups.values().any(|g| g.members.iter().any(elsewhere) && g.members.iter().any(stays)) {
            return None;
        }
        let of = a.image.groups.values().filter(|g| g.members.iter().any(elsewhere));
        let away: BTreeSet<ObjectId> = of.flat_map(|g| g.members.iter().copied()).collect();
        // What hangs below something that moves went with it. What hangs in a hall or in a group lies here all the same.
        let moves = |x: &ObjectId| a.image.holds(*x) && !a.image.has_static(*x);
        let went = a.world.with_all_below(a.ids.iter().copied().filter(|x| elsewhere(x) && moves(x)).chain(away));
        let away: BTreeSet<ObjectId> = a.ids.iter().copied().filter(elsewhere).chain(went).collect();
        let ids: BTreeSet<ObjectId> = a.ids.difference(&away).copied().collect();
        let woken = now.woken(&a.world, &ids, here, goes_on, &a.image.islands()).ok()?;
        let broken = |members: &[ObjectId]| {
            members.iter().any(|x| woken.went.contains(x)) && members.iter().any(|x| woken.ids.contains(x))
        };
        if a.image.groups.values().any(|g| broken(&g.members)) {
            return None;
        }
        let of_now = groups_of(image)?;
        let image = a.image.stood(of_now, 0).ok()?;
        // What it leans on elsewhere is as it is there. If that is another by now, only a minute can say what became of what leaned on it.
        let is_fixed = |x: &ObjectId| !a.image.holds(*x) || a.image.has_static(*x);
        if lies_elsewhere(a, (now, of_now), self.cells.arrivals.me()).iter().any(|x| is_fixed(x) && !about.contains(x))
        {
            return None;
        }
        let (mut world, mut ids) = woken.stands_on(at);
        world.put_in(now, &marks).ok()?;
        ids.extend(marks);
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
            stands: true,
            own: None,
            older: None,
            guess: false,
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
        key.is_some_and(|key| self.given.insert(f, super::walking::ForOthers::new(key, came)).is_none())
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
        let (none, fixed) = (BTreeSet::new(), &mut FixedAround::default());
        self.stood_from((a, None), (&now.world, &now.image), wakes, most, (elsewhere, none), fixed)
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
    /// and is in no copy of them. `elsewhere`: the groups that get their minute with another cell, and what of `a` is as it is now
    /// ([`lies_elsewhere`]). `fixed` knows of that same state, or of nothing yet.
    pub(super) fn stood_from(
        &self,
        (a, along): (&Arrival, Option<&Arrival>),
        (now, image): (&World, &Keyframe),
        wakes: Frame,
        most: Duration,
        (elsewhere, as_now): (&BTreeSet<ObjectId>, BTreeSet<ObjectId>),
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
        let (carried, leaned) = Self::have_as_now(&mut woken.world, now, a, &as_now)?;
        let also: Vec<ObjectId> = around.iter().chain(&as_now).copied().filter(|x| of_now.has_static(*x)).collect();
        if !also.is_empty() {
            // First: what comes along may lean on them.
            let fixed = of_now.only(&also).ok()?.0;
            more.insert(0, fixed.stood(of_now, caught_up).ok()?);
        }
        if !around.is_empty() {
            // With what they hang below, or they would be elsewhere.
            let above = |x: &ObjectId| std::iter::successors(Some(*x), |&x| now.store().parent(x));
            let rows: BTreeSet<ObjectId> = around.iter().flat_map(above).filter(|x| !woken.ids.contains(x)).collect();
            woken.world.put_in(now, &rows).ok()?;
        }
        let places = woken.world.places();
        let lies = |x: &ObjectId| !woken.ids.contains(x) && places.cell(*x).is_some();
        let brought = woken.world.store().objects().filter(lies).collect();
        let mut open = a.world.clone();
        if let Some(b) = along.filter(|b| !b.world.alone().is_empty()) {
            let mut alone = b.world.alone().clone();
            alone.extend(a.world.alone());
            open.set_alone(alone);
        }
        let copy = CopyFrom {
            arrivals: Default::default(),
            laid: None,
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
            brought,
            as_now,
            carried,
            leaned,
            open,
            steps: Arc::default(),
        })
    }

    /// Gives `w`, which goes on with what `a` has, the things `as_now` as `now` has them. Also what hangs below them and is elsewhere for that, and
    /// what touched one of them that moves.
    #[allow(clippy::type_complexity, reason = "it is only written here")]
    fn have_as_now(
        w: &mut World,
        now: &World,
        a: &Arrival,
        as_now: &BTreeSet<ObjectId>,
    ) -> Option<(Vec<(ObjectId, Change)>, BTreeSet<ObjectId>)> {
        if as_now.is_empty() {
            return Some(Default::default());
        }
        let below = w.with_all_below(as_now.iter().copied());
        let own: Vec<ObjectId> = below.into_iter().filter(|x| !as_now.contains(x) && a.image.holds(*x)).collect();
        let at = |w: &World| own.iter().map(|x| w.store().world_transform(*x)).collect::<Vec<_>>();
        let before = at(w);
        // All of each thing, without what it has lost since, and what they hang below.
        let lost = a.ids.iter().copied().filter(|x| !now.store().exists(*x) && as_now.contains(&w.unit_of(*x)));
        let above = |x: &ObjectId| std::iter::successors(now.store().parent(*x), |&x| now.store().parent(x));
        let above = as_now.iter().flat_map(above).filter(|x| !w.store().exists(*x));
        let parts = now.units(as_now.iter().copied()).into_iter().filter(|x| as_now.contains(&now.unit_of(*x)));
        let rows: BTreeSet<ObjectId> = lost.chain(above).chain(parts).chain(as_now.iter().copied()).collect();
        w.put_in(now, &rows).ok()?;
        let after = at(w);
        let went = own.iter().zip(before.iter().zip(&after)).filter(|(_, (was, is))| was != is);
        let how = |x: &ObjectId| if a.image.has_static(*x) { Change::Rebuilt } else { Change::Teleported };
        let carried = went.map(|(x, _)| (*x, how(x))).collect();
        let of = a.image.groups.values().filter(|g| g.members.iter().any(|x| as_now.contains(x)));
        let leaned = of.flat_map(|g| g.members.iter().copied()).filter(|x| !as_now.contains(x)).collect();
        Some((carried, leaned))
    }
}

impl<W: WorldModel<Saved = World> + Clone> StoodStill<W> {
    pub(super) fn steps(&self) -> Arc<Steps> {
        Arc::clone(&self.steps)
    }

    /// Steps it. `None` if a step couldn't be made: a script whose module isn't here, or a refusal of the physics.
    pub fn run(self) -> Option<Arrival> {
        let mut r = self.copy.build(None)?;
        // As it was then, what leaned on it has a contact with it: gone with it, and looked for anew.
        for &x in &self.as_now {
            if r.physics.has_body(x) {
                r.physics.remove_body(x).ok()?;
            }
        }
        let mut missed = self.leaned;
        for part in &self.more {
            missed.extend(r.physics.put_in(part).ok()?.missed.into_iter().flat_map(|(x, y)| [x, y]));
        }
        // What moves elsewhere is met where it is now, and stands there.
        let others: Vec<ObjectId> = self.as_now.iter().copied().filter(|x| !r.physics.has_body(*x)).collect();
        stand(&mut r, &others)?;
        let went = bodies::reconcile(&r.world, &mut r.physics, r.origin, &self.carried);
        (went.faults == 0 && went.absent.is_empty()).then_some(())?;
        missed.retain(|x| r.physics.has_body(*x));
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
        let [made, of] = &self.steps.0;
        of.store(self.wakes.0.saturating_sub(r.frame.0), Ordering::Relaxed);
        while r.frame < self.wakes {
            let left = leaving(&r, &elsewhere, &outside);
            for bodies in left {
                outside.push(set_down(&mut r, bodies)?);
            }
            let f = r.frame;
            r.step(&[], false);
            (r.frame > f).then_some(())?;
            made.fetch_add(1, Ordering::Relaxed);
        }
        // What stood outside goes on from here.
        for o in &outside {
            o.bodies.iter().try_for_each(|&x| r.physics.remove_body(x)).ok()?;
        }
        elsewhere.iter().try_for_each(|&x| r.physics.remove_body(x)).ok()?;
        for &x in &others {
            if r.physics.has_body(x) {
                r.physics.remove_body(x).ok()?;
            }
        }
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
        let mut ids = its_own(w, &of, &self.ids, &self.brought);
        let apart = w.with_all_below(self.elsewhere.iter().copied());
        ids.retain(|x| !apart.contains(x) && !self.as_now.contains(x));
        let (world, now) = r.save_state()?;
        let bodies: Vec<ObjectId> = ids.iter().copied().filter(|&x| r.physics.has_body(x)).collect();
        let (image, along) = groups_of(&now)?.only(&bodies).ok()?;
        // What they stand on comes with them, and so does what that hangs below: the rows have it where the physics has it.
        let rows = world.store();
        let above = |x: &ObjectId| std::iter::successors(rows.parent(*x), |&x| rows.parent(x));
        ids.extend(along.iter().flat_map(above).filter(|x| self.brought.contains(x)));
        ids.extend(along);
        // What the others hang below is there to read, and isn't theirs to say.
        let mut there = ids.clone();
        there.extend(ids.iter().flat_map(above));
        let world = world.part_of(&there).ok()?;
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
            stands: false,
            own: None,
            older: None,
            guess: false,
        })
    }
}

/// What of `w`, in which the minute of `cells` was stepped, is theirs to say: `ids`, which lay there, also what of them has moved out; what a script made; and the marks of what
/// went. Not what was only `brought` along: that is as it was when the place woke, and an edit from before may have come only later. Went in with the place, it undid that edit for whoever had it wake
/// after that, and nobody else (case 4, `l4-777b`: where members arrive; the newcomer came in where nobody else saw them).
fn its_own(
    w: &World,
    cells: &[(CellKey, bool)],
    ids: &BTreeSet<ObjectId>,
    brought: &BTreeSet<ObjectId>,
) -> BTreeSet<ObjectId> {
    let places = w.places();
    let mut out: BTreeSet<ObjectId> = w.store().objects().filter(|&x| places.cell(x).is_some()).collect();
    out.extend(ids.iter().copied().filter(|&x| w.store().exists(x) || w.went_from(x).is_some()));
    out.extend(w.gone_in(cells));
    out.retain(|x| !brought.contains(x));
    out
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

#[cfg(test)]
mod tests {
    use pe_seams::Pos;
    use pe_sim::Transform;
    use pe_world::{BlobStore, GENESIS};

    use super::*;

    /// (@engine-architect) What comes out of a place's minute: what lay there, also if it has moved far away since, and what a script made in it. Not what was only there along with it. Red with
    /// all that lies in the small world.
    #[test]
    fn a_place_says_what_was_its_own_or_made_there_and_nothing_else() {
        let mut w = World::new(1, BlobStore::default());
        let at = |x: f64| Transform::at(Pos::ORIGIN.checked_add(Offset([x, 0.0, 0.0])).expect("in range"));
        let [lay, went_out, along, made] = [1u128, 2, 3, 4].map(ObjectId::from_u128);
        let mut make = |x: ObjectId, to: f64| {
            w.create(x, None, MemberKey([1; 32]), GENESIS).expect("made");
            w.insert(x, at(to)).expect("placed");
        };
        make(lay, 1.0);
        make(went_out, 500.0);
        make(along, 300.0);
        make(made, 2.0);
        let cell = w.places().cell(lay).expect("a place");
        let own = its_own(&w, &[(cell, false)], &[lay, went_out].into(), &[along].into());
        assert_eq!(own, [lay, went_out, made].into());
    }
}
