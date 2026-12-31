//! (Regions, step 4; world-model.md 3.5e) What two sides of a session worked out together goes into the running world. The small world
//! ([`super::again`]) has come to a frame R; this machine's own world of that frame gets its cells and all that belongs to no place,
//! and is stepped on from there with everybody's actions beside the game, as the world of a history fetch is. Then it takes the
//! running one's place, which begins at R from then on.
//!
//! - **From this machine's own state of R** ([`ReplicaImpl::to_join`]), stepped with its own side's actions alone: they have to be read
//!   before the others' go in.
//! - **What was worked out replaces what lies in its cells** ([`Joins::run`]), and what of it lies elsewhere here. Of what joined, only
//!   what lies in places that are here comes in: whoever has the others worked them out too. What was here and came out in a place that isn't
//!   waits there, a guess like everything in such a place, since nobody may have it. Into one that nobody has, and in which something lies
//!   here already, comes all that went there.
//! - **A place that this machine works out for everybody** ([`Joins::for_all`]) goes in also if it isn't here yet: nobody else has what came of it. If it began with a real state, it is as old as
//!   that. If it began with nothing, only what went there is known of it: it is an older copy than anybody's, and what lies there here stays.
//! - **Members, rights, settings, pushes and what guests have made** are the small world's: it went through all of the time apart with
//!   both sides' actions ([`World::with_common_of`]).
//! - **Places that only the other side was in are "on their way"** from R on, until they are fetched. A player's body in one stays there
//!   meanwhile, as a guess: nobody loses theirs by a joining. So does all that doesn't move by itself, like a floor: whoever stands on it would fall
//!   until its place has come, wherever they are themselves.
//! - **The hash over the actions that two members were both to have** goes on from the parting with what the small world took
//!   ([`super::telling`]), so an action that is missing from the time apart shows.
//!
//! What came in from others at R or after it, and what is told from there on, is as it would be if the world had been stepped from
//! there all along.
//!
//! **Once more** ([`ReplicaImpl::to_join_anew`]). A late word may show that something should have come out otherwise. Then it is put into this
//! machine's own state of R as it was before the first time ([`Was`]), and all is as if it had come out so at once: also where a place turns out
//! to be right as it was here, and where one was fetched that is worked out now. Of places that were here all the time since, nothing counts
//! that came from others meanwhile ([`super::cells::Arrivals::leave_out`]).
//!
//! **While somebody else is still away** ([`Joins::keeping`]), the time before R becomes both sides' too: they may come back and need it from their
//! parting on. So what was worked out goes into the states kept on the way as well, and the notes of both are one ([`Before`]). The
//! running world is never stepped from there: only another small world begins at them.
//!
//! **Not there yet:** a script that came or was changed meanwhile (the two registries differ, [`Failed::Scripts`]).

use pe_core::coords::CellKey;
use pe_seams::LineId;
use pe_seams::noted::{Made, Noted};
use pe_seams::presence::Presences;
use pe_seams::returning::{LATE_S, LeavesOut, Reached};
use pe_world::World;
use pe_world::components::{RigidBody, body_kind};
use pe_world::here::{CellState, Here, Known};

use super::acted::Shared;
use super::again::{Again, Failed, Past, Worked};
use super::by_group::groups_of;
use super::cells::{Arrival, ByReturn, lies_the_same, things_of};
use super::notes::Notes;
use super::portions::Base;
use super::*;

/// This machine's own world up to R, still to be stepped there: on any thread ([`Self::run`]).
pub struct Joins<W: WorldModel> {
    copy: CopyFrom<W>,
    entries: Vec<Vec<SignedEntry>>,
    at: Frame,
    /// This machine's own states from the parting on, if they are to become both sides'.
    own: Option<BTreeMap<Frame, (World, Arc<Keyframe>)>>,
    for_all: BTreeSet<CellKey>,
}

/// The two sides' world at R ([`ReplicaImpl::go_on_joined`]).
#[derive(Clone)]
pub struct Joined<S> {
    base: Base<S>,
    at: Frame,
    acted: BTreeMap<Frame, Shared>,
    pub(super) before: Option<Before>,
    /// This machine's own side up to there, as it was before, and at it.
    pub(super) was: Option<Arc<Past>>,
    own: (World, Arc<Keyframe>),
    /// What that has in the places that are on their way from there on ([`own_in`]), and the first frame that the other side doesn't share.
    own_before: Option<(Frame, Arrival)>,
}

/// This machine's own side as it was before a joining: its history, and its world at the frame as of which that went in.
#[derive(Clone)]
pub(super) struct Was {
    pub(super) past: Arc<Past>,
    at: (World, Arc<Keyframe>),
}

/// The time before R as both sides' history ([module docs](self)).
#[derive(Clone, Default)]
pub(super) struct Before {
    /// At the frames that both sides kept. What only the other side had right isn't in them.
    pub(super) states: BTreeMap<Frame, (World, Arc<Keyframe>)>,
    /// What the small world wrote down, frame by frame, and what was here in it.
    notes: Notes,
    here: Here,
    /// What the other side noted, and where things moved in the small world.
    pub(super) noted: Vec<Arc<Noted>>,
    /// What came and went of what guests made on both sides, from this frame on.
    pub(super) made: BTreeMap<Frame, Vec<Made>>,
    pub(super) since: Frame,
}

impl<S> Joined<S> {
    pub fn at(&self) -> Frame {
        self.at
    }

    pub fn root(&self) -> Hash {
        self.base.root
    }
}

impl Joined<World> {
    /// The world as it goes in.
    pub(super) fn state(&self) -> (World, Arc<Keyframe>) {
        (self.base.world.clone(), Arc::clone(&self.base.key))
    }
}

impl<W: WorldModel<Saved = World> + Clone> ReplicaImpl<W> {
    /// This machine's world of frame `at`, for [`Joins::run`]. `source` still has to serve its own side's actions alone. `None` without a
    /// state from there or before, or while some of it is to be stepped again. What is stepped again only from a later frame on is no part of it, and it is there all the while: else whoever steps again
    /// without a pause never got their return in, though it was worked out (case 4, l4-757d).
    pub fn to_join(&self, at: Frame, source: &dyn EntrySource) -> Option<Joins<W>> {
        let steps = self.late_low().is_some() || self.steps_again();
        if steps && self.changes_from().is_none_or(|f| at >= f) || at > self.frame {
            return None;
        }
        let ring = self.ring.frames().filter_map(|f| Some((f, self.ring.get(f)?)));
        let kept = self.derived.iter().chain(self.first.iter().map(|(f, k)| (f, k))).map(|(f, k)| (*f, k)).chain(ring);
        let own = kept.filter(|(f, key)| *f <= at && self.key_current(*f, key) && groups_of(&key.image).is_some());
        let (k, key) = own.max_by_key(|(f, _)| *f)?;
        let of = |f| source.entries_at(f).map(<[_]>::to_vec).or_else(|| source.entries_spilled(f));
        let entries = (k.0..at.0).map(|f| of(Frame(f))).collect::<Option<_>>()?;
        let copy = self.stands_at(k, (key.world.clone(), key.image.clone()))?;
        let copy = CopyFrom { stale: key.stale, vector: key.vector.clone(), ..copy };
        Some(Joins { copy, entries, at, own: None, for_all: BTreeSet::new() })
    }

    /// The same for one that went in as of `at` already: this machine's world of that frame as it was before. `None` once that is forgotten
    /// ([`Self::forget_before`]), and while something is to be stepped again from there or before, as in [`Self::to_join`].
    pub fn to_join_anew(&self, at: Frame) -> Option<Joins<W>> {
        let steps = self.late_low().is_some() || self.steps_again();
        if steps && self.changes_from().is_none_or(|f| at >= f) {
            return None;
        }
        let (_, was) = self.was_apart.as_ref().filter(|(f, _)| *f == at)?;
        Some(Joins {
            copy: self.stands_at(at, was.at.clone())?,
            entries: Vec::new(),
            at,
            own: None,
            for_all: BTreeSet::new(),
        })
    }

    fn stands_at(&self, k: Frame, (saved, key): (World, Arc<Keyframe>)) -> Option<CopyFrom<W>> {
        Some(CopyFrom {
            // What came in since is in it too, by its frames.
            arrivals: self.cells.arrivals.held_from(k),
            laid: self.cells.laid,
            telling: Default::default(),
            // Its own: it steps beside whatever else does.
            spare: Default::default(),
            logs: (false, false),
            notes: false,
            world: self.world.clone(),
            config: self.config.clone(),
            saved,
            physics: SeedPhysics::Key(key, Arc::new(self.physics.registry_snapshot())),
            frame: k,
            stale: None,
            vector: Vector::default(),
            runner: self.copy_runner()?,
            #[cfg(test)]
            fault: None,
        })
    }

    /// What came in from others since `j`'s frame doesn't count for the places in `out`. If it is `j` once more, those are here and right from there on, and what came of any other place that is here
    /// at that frame, because this player had left it, takes the place of what this makes of it. The first time that would be from before `j` too.
    ///
    /// The first time that goes for what was said of them from afar too, and for everybody's word since then: not all of theirs is in any more, and they are to be asked again. And for all that was told of single
    /// things that lie there or went, by others or by this player, who had decided of a guess that their version counts: a box that somebody had deleted while they were apart was back for everybody by
    /// what another one had told of it before their own return was in (`l46-1107a`, @provenance-eng, @engine-architect, @domain-eng).
    pub(super) fn leave_out(&self, j: &Joined<World>, out: LeavesOut<'_>) {
        let state = j.state();
        let same = |a: &Arrival, x| lies_the_same(&state, a, x);
        let known = ByReturn::of(&state.0, out.cells);
        let right = |a: &Arrival| super::cells::certain_in(&state.0, a);
        self.cells.arrivals.leave_out(j.at, out, |c| j.base.world.here().has(c), &same, &known, &right);
        if !out.once_more {
            self.cells.arrivals.far().leave_out(j.at, out.cells, &|x| known.has(x));
            self.cells.arrivals.ended().leave_out(j.at, &known);
        }
    }

    /// Starts the job that steps `j` up to the present and puts it in the running world's place. `source` has to serve everybody's
    /// actions now, and `heads` are those of all that are stamped before its frame ([`pe_seams::holding::HoldsBack::holds_below`]).
    /// Until it is in, the running world lacks what the source has: nothing may be given out by what the source says it holds.
    /// Gives its root there; it is in once [`Self::has_joined`] says so.
    pub fn go_on_joined(
        &mut self,
        j: Joined<World>,
        reached: &[Reached],
        heads: Vec<ChainHead>,
        source: &dyn EntrySource,
    ) -> Result<Hash, ImportError> {
        let Joined { base, at, acted, before, was, own, own_before } = j;
        let folds = self.telling.me.map(|me| folds(&me, &base.world.presences(), reached)).unwrap_or_default();
        self.keep_own(own_before, &base.world.here().coming());
        let with = base.world.presences();
        let cut = CutRef { line: LineId::origin(), height: u64::MAX, frame: at };
        let root = self.run_history(at, base.root, (cut, heads), HistoryBase::Portion(base), source)?;
        // What is stated of the actions goes by what the running world was stepped with, and that is still the old one.
        self.telling.joins = Some((root, at, acted, folds));
        self.joins_with = Some((root, with));
        self.joins_was = was.map(|past| (root, at, Was { past, at: own }));
        self.joins_before = before.map(|b| (root, b));
        Ok(root)
    }
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// Places are on their way from here on, once two worlds are joined. What this machine's own one had in them, `own`, is kept until they are here: nobody may ever give them, since whoever was there is
    /// gone, and the domain's file may not either (case 43).
    pub(super) fn keep_own(&mut self, own: Option<(Frame, Arrival)>, coming: &[CellKey]) {
        let of_now = self.world.part_world().map(|w| w.here().coming()).unwrap_or_default();
        let is_waited_for = |c: &CellKey| of_now.binary_search(c).is_ok() || coming.binary_search(c).is_ok();
        self.own_before.retain(|(_, a)| a.cells.iter().any(|(c, _)| is_waited_for(c)));
        self.own_before.extend(own);
    }

    /// For tests: nothing is kept of what lay in places that are on their way.
    #[cfg(feature = "test-util")]
    pub fn with_nothing_kept(mut self) -> Self {
        self.own_before.clear();
        self
    }

    /// For tests: as right after a return in which nobody gave `cells`. They are on their way here, with nothing in them, and what lay there before is kept, right up to `right`.
    #[cfg(feature = "test-util")]
    pub fn with_places_on_their_way(mut self, cells: &BTreeSet<CellKey>, right: Frame) -> Self
    where
        W: WorldModel<Saved = World> + Clone,
    {
        // As in a game: what comes out of a joining is a world of somebody who holds the whole domain. In any other no place that is a guess ever ends as one.
        self.become_a_part();
        if cells.is_empty() {
            self.rekeyframe();
            return self;
        }
        let (at, own) = (self.frame, self.save_state().expect("a state"));
        let nothing = things_of(at, Some(&own.0), &own.1, []).expect("nothing of it");
        let known = Known { state: CellState::Whole { since: right }, within: false };
        let mut kept = own_in((right.next(), at), &own, cells).expect("they are here");
        kept.1.cells.iter_mut().for_each(|c| c.1 = known);
        let (absent, nobodys, since) = Default::default();
        let worked = Worked { arrival: nothing, absent, nobodys, since };
        put_worked(&mut self, &worked, &own.0, (cells, &BTreeSet::new()), &BTreeSet::new()).expect("it goes in");
        let coming: Vec<CellKey> = cells.iter().copied().collect();
        self.keep_own(Some(kept), &coming);
        self.rekeyframe();
        self
    }

    /// Of `cells`, what [`Self::keep_own`] kept last, with the first frame of the time apart that ended then.
    pub(super) fn kept_own(&self, cells: &[CellKey]) -> Option<&(Frame, Arrival)> {
        let now = self.world.part_world()?.here();
        let has =
            |(_, a): &&(Frame, Arrival)| cells.iter().all(|c| a.cells.binary_search_by(|(x, _)| x.cmp(c)).is_ok());
        // Once a place is here, what it was before is no matter.
        let waits = |c: &CellKey| now.known(c).is_some_and(|k| k.state == CellState::Coming);
        self.own_before.iter().rev().find(has).filter(|_| cells.iter().all(waits))
    }

    /// The world with this root at its base takes the running one's place. If it is one of a return: who was where at its base.
    pub(super) fn joined_swapped_in(&mut self, root: Hash) -> Option<Presences> {
        // Whatever comes from here on goes into the running world alone.
        let out = self.joins_out.take().filter(|(of, ..)| *of == root);
        // If it goes in once more it is still that of the first time.
        self.returned =
            out.map(|(_, cells, places, (world, _))| (cells, (world, places), None)).or(self.returned.take());
        let with = self.joins_with.take().filter(|(of, _)| *of == root).map(|(_, with)| with);
        if let Some((_, at, acted, folds)) = self.telling.joins.take().filter(|(of, ..)| *of == root) {
            // From there on it is another world than the one in which that settled.
            self.had_settled = self.had_settled.map(|f| f.min(at));
            let until = Frame(at.0 + LATE_S * u64::from(self.world.settings().rate.hz()));
            self.telling.acts_were((at, until), &acted, folds, &self.cells.arrivals.ends());
            self.was_apart = self.joins_was.take().filter(|(of, ..)| *of == root).map(|(_, at, was)| (at, was));
            let was = self.before.take();
            self.before = self.joins_before.take().filter(|(of, _)| *of == root).map(|(_, b)| b);
            if let (Some(now), Some(was)) = (&mut self.before, was) {
                // What those noted who were joined before that, while the same one was away.
                now.noted.extend(was.noted);
            }
            if let (Some(b), Some(notes)) = (&self.before, self.diary.as_deref_mut()) {
                // From when on each cell is in it: before that the small world counted nothing there.
                let since = |c: &CellKey| b.here.known(c).map(|k| k.state);
                let here = |c: &CellKey, f: Frame| match since(c) {
                    Some(CellState::Whole { since } | CellState::Started { since }) => since <= f,
                    Some(CellState::Coming) => false,
                    None => b.here.has(c),
                };
                notes.join_below((b.since, at), &b.notes, &b.made, here);
            }
        } else {
            // Another history altogether.
            self.before = None;
            self.own_before.clear();
            self.forget_before();
        }
        with
    }

    /// [`pe_seams::returning::Returns::forget_before`].
    pub fn forget_before(&mut self) {
        self.was_apart = None;
        if self.apart.is_none() {
            self.telling.parted = None;
        }
    }

    /// The places of a return that goes in for the first time, while its world is still stepped beside the running one: whoever tells of them now may not have it in yet, and it would go into that
    /// world too.
    pub(super) fn leaves_out_now(&self) -> Option<Arc<BTreeSet<CellKey>>> {
        let (root, cells, ..) = self.joins_out.as_ref()?;
        (self.has_joined(*root) == Some(false)).then(|| cells.clone())
    }

    /// Whether the running world goes on from the joined one with this root ([`Self::go_on_joined`]); `None` once its job has ended
    /// otherwise.
    pub fn has_joined(&self, root: Hash) -> Option<bool> {
        let under_way = self.history.as_ref().is_some_and(|h| h.root == root);
        (under_way || self.import_root == Some(root)).then_some(!under_way)
    }
}

impl<W: WorldModel<Saved = World> + Clone> Joins<W> {
    /// Somebody else is still away: `own`, this machine's states from before R, become both sides' too.
    pub fn keeping(mut self, own: Past) -> Joins<W> {
        let mut states = own.states;
        let _ = states.split_off(&self.at);
        self.own = Some(states);
        self
    }

    /// These places are worked out here for everybody ([`pe_seams::returning::ToWorkOut::for_all`]).
    pub fn for_all(mut self, places: BTreeSet<CellKey>) -> Joins<W> {
        self.for_all = places;
        self
    }

    /// Puts what `again` worked out into this machine's world. `fetch`: the places here that only the other side was in, or that
    /// somebody else works out. `gone`: things here that are somewhere else, or nowhere, by the version that stays of a place they lay in: each
    /// is to be in one place only. Nothing comes of it if either isn't at the frame, or something worked out is a guess.
    pub fn run(
        self,
        again: &mut Again<W>,
        fetch: &BTreeSet<CellKey>,
        gone: &BTreeSet<ObjectId>,
    ) -> Result<Joined<World>, Failed> {
        let at = self.at;
        if again.frame() != at {
            return Err(Failed::Refused);
        }
        let SeedPhysics::Key(_, registry) = &self.copy.physics else { return Err(Failed::Refused) };
        let (model, config, registry) = (self.copy.world.clone(), self.copy.config.clone(), registry.clone());
        let laid = self.copy.laid;
        let stands_at = |f: Frame, (saved, key): (World, Arc<Keyframe>)| CopyFrom {
            arrivals: Default::default(),
            laid,
            telling: Default::default(),
            spare: Default::default(),
            logs: (false, false),
            notes: false,
            world: model.clone(),
            config: config.clone(),
            saved,
            physics: SeedPhysics::Key(key, registry.clone()),
            frame: f,
            stale: None,
            vector: Vector::default(),
            runner: None,
            #[cfg(test)]
            fault: None,
        };
        let before = match self.own {
            Some(mut own) => {
                let mut before = Before::default();
                for (worked, small) in again.on_the_way()? {
                    let f = worked.arrival.at;
                    let Some(state) = own.remove(&f) else { continue };
                    let mut r = stands_at(f, state).build(None).ok_or(Failed::Refused)?;
                    match put_worked(&mut r, &worked, &small, (fetch, &self.for_all), gone) {
                        Ok(()) => {}
                        // Like one with a guess in what was worked out: there is just no state of that frame.
                        Err(NotIn::Guesses(_)) => continue,
                        Err(e) => return Err(e.of(again)),
                    }
                    before.states.insert(f, r.save_state().ok_or(Failed::Refused)?);
                }
                let small = again.replica();
                before.notes = small.notes().cloned().unwrap_or_default();
                before.here = small.world.part_world().map(|w| w.here().clone()).unwrap_or_default();
                let start = before.states.keys().next().copied().unwrap_or(at);
                let all = small.world.part_world().map(|w| w.presences()).unwrap_or_default();
                let all: BTreeSet<MemberKey> = all.ranges().map(|(m, _)| *m).collect();
                // Of what came of it only where things moved: the rest is in the notes.
                let noted =
                    small.noted(start, &all).map(|n| Noted { moving: n.moving, groups: n.groups, ..Noted::default() });
                before.noted.extend(noted.map(Arc::new));
                Some(before)
            }
            None => None,
        };

        let mut r = self.copy.build(None).ok_or(Failed::Refused)?;
        let faults = r.faults;
        for entries in &self.entries {
            let f = r.frame;
            r.step(&entries.iter().collect::<Vec<_>>(), false);
            if r.frame != f.next() || r.faults > faults {
                return Err(Failed::Refused);
            }
        }
        if r.frame != at {
            return Err(Failed::Refused);
        }
        let own = r.save_state().ok_or(Failed::Refused)?;

        let worked = again.worked_beside(fetch)?;
        let small = again.replica().world.part_world().ok_or(Failed::Refused)?.clone();
        put_worked(&mut r, &worked, &small, (fetch, &self.for_all), gone).map_err(|e| e.of(again))?;
        let root = r.take_root_at(at).ok_or(Failed::Refused)?;
        let (world, key) = r.save_state().ok_or(Failed::Refused)?;
        Ok(Joined {
            base: Base { world, key, root, goes_on: true },
            at,
            acted: again.acted().clone(),
            before,
            was: None,
            own_before: own_in((again.parted(), at), &own, fetch),
            own,
        })
    }
}

/// What goes into the hash over the actions that `me` and each of the others were both to have, at the frame at which a joining goes in: the disputed
/// places from which anything reached one that both had then. Whoever hasn't worked them all out has another hash, and then the two
/// compare nothing as long as one of them may still learn of more to work out ([`LATE_S`]). It isn't for longer than that: whatever made
/// their hashes differ, they compare their places after it, and those that differ are put right (divergence.md 4.5h).
fn folds(me: &MemberKey, all: &Presences, reached: &[Reached]) -> BTreeMap<MemberKey, Hash> {
    let others = all.ranges().map(|(m, _)| *m).filter(|m| m != me);
    let of = |m: MemberKey| {
        let both = |g: &&Reached| g.disputed.iter().chain(&g.reached).any(|c| all.has(me, c) && all.has(&m, c));
        // Where nothing went anywhere else nobody learns of more to work out. As a rule nobody is told of it either, but for what somebody took over whose notes came too late.
        let went = reached.iter().filter(|g| !g.reached.is_empty());
        let cells: BTreeSet<CellKey> = went.filter(both).flat_map(|g| &g.disputed).copied().collect();
        let mut h = pe_core::commit::Hasher::new("pe.joined.reached.v1");
        for c in &cells {
            h.write(&c.level.to_le_bytes());
            c.c.iter().for_each(|v| {
                h.write(&v.to_le_bytes());
            });
        }
        (!cells.is_empty()).then(|| (m, h.finish()))
    };
    others.filter_map(of).collect()
}

/// What `own`, this machine's own world of `at`, has in `cells`, each place with the frame up to which that is right there, as far as it knows. `None` if there is nothing to keep: one that was on
/// its way already isn't in this world either, and what was kept of it at an earlier joining stays. It costs what lies in them.
///
/// Never later than the last frame before `parted`: from then on the other side's doings are missing in it, however long this player was there (case 44, @engine-architect).
pub(super) fn own_in(
    (parted, at): (Frame, Frame),
    own: &(World, Arc<Keyframe>),
    cells: &BTreeSet<CellKey>,
) -> Option<(Frame, Arrival)> {
    let (world, key) = own;
    let known = |c: &CellKey| {
        let since = world.as_of(c).unwrap_or_default().min(Frame(parted.0.saturating_sub(1)));
        (*c, Known { state: CellState::Whole { since }, within: false })
    };
    let cells: Vec<(CellKey, Known)> = cells.iter().filter(|c| world.here().has(c)).map(known).collect();
    if cells.is_empty() {
        return None;
    }
    let of: Vec<(CellKey, bool)> = cells.iter().map(|(c, _)| (*c, false)).collect();
    let named = world.things_in(&of).into_iter().chain(world.gone_in(&of));
    things_of(at, Some(world), key, named).map(|a| (parted, Arrival { cells, replaces: true, ..a }))
}

/// Why what was worked out doesn't go in.
#[derive(Debug, PartialEq, Eq)]
enum NotIn {
    Failed(Failed),
    /// These are still a guess in it, and lie in this machine's own world in a place that was worked out.
    Guesses(BTreeMap<ObjectId, CellKey>),
}

impl From<Failed> for NotIn {
    fn from(e: Failed) -> NotIn {
        NotIn::Failed(e)
    }
}

impl NotIn {
    /// `again` can tell of the guesses then.
    fn of<W: WorldModel<Saved = World> + Clone>(self, again: &mut Again<W>) -> Failed {
        match self {
            NotIn::Failed(e) => e,
            NotIn::Guesses(by) => {
                again.is_held_up(by);
                Failed::Open
            }
        }
    }
}

/// What was worked out as of the frame at which `r` stands goes into it, with what belongs to no place from `small`, the small world of that
/// frame. `fetch` and `gone`: as in [`Joins::run`]; `for_all`: as in [`Joins::for_all`].
fn put_worked<W: WorldModel<Saved = World> + Clone>(
    r: &mut ReplicaImpl<W>,
    worked: &Worked,
    small: &World,
    (fetch, for_all): (&BTreeSet<CellKey>, &BTreeSet<CellKey>),
    gone: &BTreeSet<ObjectId>,
) -> Result<(), NotIn> {
    let at = worked.arrival.at;
    // Whoever had all of the world has a map from here on: only so can a place be on its way.
    r.become_a_part();
    let w = r.world.part_world_mut().ok_or(Failed::Refused)?;
    // Who says what is only an old copy here. The next line takes the small world's word on that, and that one knows of nobody: every place would count as old.
    let before = w.clone();
    // Another registry: a script came or changed on one of the two sides.
    *w = w.with_common_of(small).map_err(|_| Failed::Scripts)?;

    // The largest cells are here in any world, so no map can say that one of them is on its way. Where the others have it right it stays as it is,
    // a guess, until they have said how it is there: so it is asked for, and nothing of it is stated until then.
    let from = w.here().all_from();
    let (large, fetch): (BTreeSet<CellKey>, BTreeSet<CellKey>) =
        fetch.iter().partition(|c| from.is_some_and(|from| c.level >= from));
    let fetch = &fetch;

    // What is a guess before anything goes in, and what moves and leans on something in a place that is on its way from here on.
    let was = w.clone();
    let leans: BTreeSet<ObjectId> = {
        let there = w.units(w.things_in(&fetch.iter().map(|c| (*c, false)).collect::<Vec<_>>()));
        let bodies: Vec<ObjectId> = there.into_iter().filter(|&x| r.physics.has_body(x)).collect();
        r.physics.group_of(&bodies, false).map_err(|_| Failed::Refused)?.0.into_iter().collect()
    };

    let old = &worked.arrival;
    let places = old.world.places();
    // Nobody else has what came of these, so they go in though they aren't here.
    let begins: BTreeSet<CellKey> =
        for_all.iter().filter(|c| !w.here().has(c) && !fetch.contains(c)).copied().collect();
    let away = |c: &CellKey| !w.here().has(c) && !fetch.contains(c);
    let waits = |c: &CellKey| worked.nobodys.contains(c) && !w.things_in(&[(*c, false)]).is_empty();
    let lies = |c: &CellKey| w.here().has(c) && !fetch.contains(c) || waits(c) || begins.contains(c);
    let comes = |x: &ObjectId| places.cell(*x).is_some_and(|c| lies(&c));
    // What came out in a place that isn't here waits there, as in the running game: somebody else may lack that place too (@shader-reviewer).
    let goes_on = |x: &ObjectId| w.store().exists(*x) && places.cell(*x).is_some_and(|c| away(&c));
    let went = |x: &ObjectId| old.world.went_from(*x).is_some_and(|c| lies(&c));
    // Nobody loses their body by it, nor what comes along with that: where it is their own signed movements say. If its place has yet to come,
    // it waits there, a guess: as it came out, or as it is here if that wasn't worked out. Else whoever stands in such a place
    // has no body until it has come.
    let bodies: BTreeSet<ObjectId> = w.players().iter().map(|p| p.body).collect();
    let players: BTreeSet<ObjectId> = bodies.iter().map(|x| w.unit_of(*x)).collect();
    let fetched = |c: Option<CellKey>| c.is_some_and(|c| fetch.contains(&c));
    let waits_there = |x: &ObjectId| bodies.contains(x) && fetched(places.cell(*x));
    let own_places = w.places();
    let key = Keyframe::Grouped(old.image.clone());
    // What is still a guess there lies in a place that is fetched, or in one that wasn't worked out ([`super::again`]), and says nothing about where it lies: it may be somewhere else here, for certain. So it
    // stays as it is here, and so does a body that would bring it along (@chunks-reviewer). If it isn't here at all, it goes in as the guess that it is.
    let unsure = |x: &ObjectId| old.world.open().things.contains_key(x);
    let is_sure = |x: &ObjectId| old.ids.contains(x) && !unsure(x);
    let brings_one: BTreeSet<ObjectId> = if old.world.open().things.is_empty() {
        BTreeSet::new()
    } else {
        let brings =
            |x: &ObjectId| things_of(at, Some(&old.world), &key, [*x]).is_none_or(|a| a.ids.iter().any(unsure));
        bodies.iter().copied().filter(|x| old.ids.contains(x) && waits_there(x) && brings(x)).collect()
    };
    // One that lies here in a place that was worked out can't stay: what was worked out clears that place, and whoever gives the other one doesn't name it. Then nothing goes in, as with any guess
    // elsewhere (@chunks-reviewer).
    let cleared: BTreeSet<CellKey> = old.cells.iter().map(|(c, _)| *c).collect();
    let is_cleared = |x: &ObjectId| Some((*x, own_places.cell(*x).filter(|c| cleared.contains(c))?));
    let held: BTreeMap<ObjectId, CellKey> =
        old.world.open().things.keys().chain(&brings_one).filter_map(is_cleared).collect();
    if !held.is_empty() {
        return Err(NotIn::Guesses(held));
    }
    let stays: BTreeSet<ObjectId> = {
        let taken = |x: &ObjectId| old.ids.contains(x) || worked.absent.contains(x);
        let kept = |x: &ObjectId| {
            let c = own_places.cell(*x);
            let lost = !old.world.store().exists(*x) && (fetched(c) || taken(x) && c.is_some_and(|c| away(&c)));
            lost || brings_one.contains(x)
        };
        bodies.iter().copied().filter(kept).collect()
    };
    let there = |x: &ObjectId| comes(x) || goes_on(x) || went(x) || waits_there(x);
    let stays_here = |x: &ObjectId| unsure(x) && w.store().exists(*x) && !fetched(places.cell(*x));
    let named = old.ids.iter().copied().filter(|x| there(x) && !stays.contains(x) && !stays_here(x));
    let named: Vec<ObjectId> = named.collect();
    let goes_in: BTreeSet<ObjectId> = named.iter().copied().collect();
    let a = things_of(at, Some(&old.world), &key, named).ok_or(Failed::Refused)?;
    // What came out elsewhere, or nowhere, is no longer where it is here.
    let mut ids = a.ids.clone();
    let gone = gone.iter().copied().filter(|x| w.store().exists(*x) && !players.contains(&w.unit_of(*x)));
    let gone: BTreeSet<ObjectId> = gone.collect();
    // What others stand on: how it is here is the best that is known of it until its place has come. A floor lies in a much larger place than whoever is on it. It isn't touched, with all that is
    // one with it and the groups it hangs in: taken out and put back, whatever stands on it would be a guess that nothing ends.
    let fixed: BTreeSet<ObjectId> = {
        let is_led = |x: &ObjectId| w.store().get::<RigidBody>(*x).is_some_and(|b| b.kind == body_kind::KINEMATIC);
        let there = w.units(w.things_in(&fetch.iter().map(|c| (*c, false)).collect::<Vec<_>>()));
        // Not merely what the small world has as well: it has a floor as soon as something stands on it. If that doesn't go in from there, whoever has its place right says how it is.
        let known = |x: &ObjectId| goes_in.contains(x) || worked.absent.contains(x) || gone.contains(x);
        let tops: BTreeSet<ObjectId> =
            there.iter().filter(|x| r.physics.is_static(**x) || is_led(x)).map(|x| w.unit_of(*x)).collect();
        let part: BTreeSet<ObjectId> = there.iter().filter(|x| known(x)).map(|x| w.unit_of(*x)).collect();
        let tops: BTreeSet<ObjectId> = tops.difference(&part).copied().collect();
        let above = tops.iter().flat_map(|x| std::iter::successors(w.store().parent(*x), |a| w.store().parent(*a)));
        let above: BTreeSet<ObjectId> = above.filter(|x| !r.physics.has_body(*x) && !known(x)).collect();
        there.into_iter().filter(|x| tops.contains(&w.unit_of(*x))).chain(above).collect()
    };
    let stay = w.with_all_below(stays.iter().map(|x| w.unit_of(*x)));
    // Where the small world knows only what went there, it can't say that something which lies there isn't: it never had it, and an action that names it did nothing (@chunks-reviewer).
    let unknown = |x: &ObjectId| own_places.cell(*x).is_some_and(|c| worked.nobodys.contains(&c));
    let absent = worked.absent.iter().filter(|x| !unknown(x));
    let elsewhere = old.ids.iter().filter(|x| is_sure(x)).chain(absent).copied();
    ids.extend(elsewhere.filter(|x| w.store().exists(*x) && !stay.contains(x) && !fixed.contains(x)));
    // A place that began with a side's own state is right as of here: it was right there, and all that both did in it since is in. Whoever took it for as old as that state looked for a newer one, gave
    // it to nobody, and took what somebody still had from before the return: a box was gone from every world (case 44, `l44-739c`; @provenance-eng, @engine-architect). One that began with an older
    // copy is as old as that: somebody else may have been there after it.
    let as_old = |(c, k): (CellKey, Known)| {
        let since = worked.since.get(&c).copied().unwrap_or(at);
        (c, Known { state: CellState::Whole { since }, ..k })
    };
    // Places in which nothing was disputed, and where the small world put or took something all the same: a script made it from afar, or it rolled there once both sides' actions came together.
    let went_to =
        |c: &CellKey| w.here().has(c) && ![fetch, &begins, &cleared, &worked.nobodys].iter().any(|not| not.contains(c));
    let is_other = |x: &ObjectId| !was.same_but_digest(&old.world, *x) && !stay.contains(x) && !fixed.contains(x);
    let lay = |x: &ObjectId| [places.cell(*x), own_places.cell(*x)].into_iter().flatten().filter(went_to);
    let beside: BTreeSet<CellKey> = ids.iter().filter(|x| is_other(x)).flat_map(lay).collect();
    // Nor is one here that is to be fetched, though the small world worked it out as well: what lay there goes with it, and as here it would count for good with next to nothing in it (`l45-1123c`).
    let is_in = |(c, _): &(CellKey, Known)| (w.here().has(c) || begins.contains(c)) && !fetch.contains(c);
    let cells: Vec<(CellKey, Known)> = old.cells.iter().copied().filter(is_in).map(as_old).collect();
    let on_its_way = |c: &CellKey| (*c, Known { state: CellState::Coming, within: false });
    let coming: Vec<(CellKey, Known)> = fetch.iter().map(on_its_way).collect();
    // Also what a body in a place on its way lies against: that came along with it, and whoever gives the place has it as it is.
    let missing =
        |x: &ObjectId| places.cell(*x).is_some_and(|c| away(&c) && !begins.contains(&c) || fetch.contains(&c));
    let mut guesses: BTreeSet<ObjectId> = a.ids.iter().copied().filter(|x| missing(x) || unsure(x)).collect();

    let nothing = {
        let world = w.part([]).map_err(|_| Failed::Refused)?;
        let image = a.image.only(&[]).map_err(|_| Failed::Refused)?.0;
        Arrival { cells: coming, world, ids: BTreeSet::new(), image, replaces: true, ..a.clone() }
    };
    if !gone.is_empty() {
        let marks = w.clone();
        r.put_arrival(&Arrival { cells: Vec::new(), ids: gone, ..nothing.clone() }).map_err(|_| Failed::Refused)?;
        // It is so from here on, and no guess: neither the place it was in, nor what it lay on or carried. Whoever fetches that place gets it without it.
        let w = r.world.part_world_mut().ok_or(Failed::Refused)?;
        w.guesses_of(&marks);
        w.follow_open();
    }
    // As they are here, before what was worked out: that has its own version of what they lie against.
    guesses.extend(fixed.iter().copied().filter(|x| fetched(own_places.cell(*x))));
    let own = match stays.is_empty() {
        true => None,
        false => {
            let (world, key) = r.save_state().ok_or(Failed::Refused)?;
            let own = things_of(at, Some(&world), &key, stays.iter().copied()).ok_or(Failed::Refused)?;
            let places = world.places();
            // What was worked out goes by where it came out: that is known already.
            let lies_there = |x: &ObjectId| stay.contains(x) || fetched(places.cell(*x));
            guesses.extend(own.ids.iter().copied().filter(|x| !a.ids.contains(x) && lies_there(x)));
            Some(own)
        }
    };
    r.put_arrival_beside(&nothing, &BTreeSet::new(), fixed).map_err(|_| Failed::Refused)?;
    for a in own.into_iter().chain([Arrival { cells, ids, replaces: true, ..a }]) {
        r.put_arrival(&a).map_err(|_| Failed::Refused)?;
    }
    // Those of which nobody has a state. As of the first frame: whoever has any copy of one has a newer one.
    let of_nobody: Vec<CellKey> = begins.iter().filter(|c| worked.nobodys.contains(c)).copied().collect();
    if !of_nobody.is_empty() {
        let w = r.world.part_world_mut().ok_or(Failed::Refused)?;
        let mut here = w.here().clone();
        let oldest = Known { state: CellState::Whole { since: Frame(0) }, within: false };
        of_nobody.into_iter().for_each(|c| here.set(c, oldest));
        w.set_here(here);
    }
    // What lies in a place that is here and stays, and wasn't worked out, is as it was: no guess, if it was none. Clearing a place makes one of
    // all that hangs below a group in it, wherever that is, and what came along with what was worked out may have been one in the
    // small world, which had only a part of its surroundings. In a place that only this player has nobody else could ever say how it is, and
    // nothing would settle any more (@engine-architect). But what leans on something that is on its way may fall.
    let came_out: BTreeSet<CellKey> = old.cells.iter().map(|(c, _)| *c).collect();
    let w = r.world.part_world_mut().ok_or(Failed::Refused)?;
    let stayed = |x: &ObjectId| {
        let here = own_places.cell(*x).is_some_and(|c| was.here().has(&c) && !fetch.contains(&c));
        let worked_out = places.cell(*x).is_some_and(|c| came_out.contains(&c));
        let sure = here && !worked_out && !was.open().things.contains_key(x);
        sure && !leans.contains(x) && !guesses.contains(x) && w.same_object(&was, *x)
    };
    let certain: Vec<ObjectId> = w.open().things.keys().copied().filter(stayed).collect();
    if !certain.is_empty() {
        w.are_certain(certain);
        w.follow_open();
    }
    // By the small world itself: what goes in of it only says of a guess where it lies now, not where it was.
    are_right_beside(w, (&before, &was), small, beside, at);
    w.open_cells(large, at);
    if w.holds_all().is_some() {
        // Also where this player isn't, and nobody would ask for it.
        w.want_what_comes(at);
    }
    if !guesses.is_empty() {
        guesses.retain(|x| w.store().exists(*x));
        w.mark_away(guesses, at);
    }
    Ok(())
}

/// What a return put into `cells`, or took out there, is certain, and so is all else in them, though none of them was worked out: they are no guess, which nothing would ever end, and right as of `at`, as those are that
/// were. All that both sides did is in them. Marked, such a place was given with the thing in it as no newer than the other side's empty one, and then each kept their own, for good (case 45).
///
/// Not where something is a guess still, or the place was one before. And one that was only an old copy here is as old as it was: somebody else was there after it, and what they did isn't in it
/// (@engine-architect). Nor where a guess only passed through, here or in the small world, `small`: it may have stayed (@chunks-reviewer). The largest places, of things more than about 500 m
/// wide, are here in any world, and nothing says of one by itself up to when it is right: they only are no guess.
fn are_right_beside(
    w: &mut World,
    (before, was): (&World, &World),
    small: &World,
    cells: BTreeSet<CellKey>,
    at: Frame,
) {
    let from = w.here().all_from();
    let passed: BTreeSet<CellKey> =
        [w, small].iter().flat_map(|w| w.open().been.values()).flat_map(|b| b.cells.iter().copied()).collect();
    let certain = |c: &CellKey| {
        let things = w.things_in(&[(*c, false)]);
        !passed.contains(c)
            && !was.open().cells.contains_key(c)
            && !things.iter().any(|x| w.open().things.contains_key(x))
    };
    let certain: BTreeSet<CellKey> = cells.into_iter().filter(certain).collect();
    if certain.is_empty() {
        return;
    }
    w.close_cells(&certain.iter().map(|c| (*c, false)).collect());
    let mut here = w.here().clone();
    for c in certain.iter().filter(|c| from.is_none_or(|from| c.level < from) && !before.is_old(c)) {
        here.set(*c, Known { state: CellState::Whole { since: at }, within: false });
    }
    w.set_here(here);
}

#[cfg(test)]
pub(super) mod tests {
    use pe_seams::presence::{Centres, ORDINARY, Reach};
    use pe_seams::test_util::TestKeys;
    use pe_seams::{HostTime, Offset, Pos};
    use pe_world::components::{BodyState, Collider, Player, RigidBody, body_kind, shape_kind};
    use pe_world::{BlobStore, Claim, GENESIS};

    use super::*;
    use crate::PeWorld;
    use crate::mock::MockClock;

    pub(in super::super) const BODY: ObjectId = ObjectId::from_u128(1 << 100);
    pub(in super::super) const BOX: ObjectId = ObjectId::from_u128((1 << 100) + 1);

    /// A floor with two boxes on it, each at an x and a height, half a second later. The first one is a player's from then on.
    pub(in super::super) fn two_boxes(body: (f64, f64), other: (f64, f64)) -> ReplicaImpl<PeWorld> {
        and_boxes(body, other, &[])
    }

    /// The same with more of them, each on the floor at an x and a z.
    pub(in super::super) fn and_boxes(
        body: (f64, f64),
        other: (f64, f64),
        more: &[(ObjectId, (f64, f64))],
    ) -> ReplicaImpl<PeWorld> {
        boxes_and(body, other, more, &[], |_| ())
    }

    /// The same with people there from the first frame on, by what they sign in it.
    pub(in super::super) fn with_people(
        body: (f64, f64),
        other: (f64, f64),
        more: &[(ObjectId, (f64, f64))],
        people: &[pe_seams::SignedEntry],
    ) -> ReplicaImpl<PeWorld> {
        boxes_and(body, other, more, people, |_| ())
    }

    /// The same with people there from the first frame on, by what they sign in it, and with what `also` puts there from the start, so the physics has it too. Without anybody all of it is stopped after its first
    /// step, and somebody who comes later finds a place where time stands still until its state is brought in: nothing in it would move.
    pub(in super::super) fn boxes_and(
        body: (f64, f64),
        other: (f64, f64),
        more: &[(ObjectId, (f64, f64))],
        people: &[pe_seams::SignedEntry],
        also: impl FnOnce(&mut World),
    ) -> ReplicaImpl<PeWorld> {
        boxes_for(30, body, other, more, people, also)
    }

    /// The same after so many steps.
    fn boxes_for(
        steps: u64,
        body: (f64, f64),
        other: (f64, f64),
        more: &[(ObjectId, (f64, f64))],
        people: &[pe_seams::SignedEntry],
        also: impl FnOnce(&mut World),
    ) -> ReplicaImpl<PeWorld> {
        let k = TestKeys::new(5, 1).key(0);
        // It has a floor, and knows what a player is.
        let mut w = pe_world::preset::plane_on(pe_world::preset::m1_line(), 7, BlobStore::default(), Pos::ORIGIN);
        w.set_sim_range(1).expect("a range");
        people.iter().for_each(|e| w.set_member(e.entry.author, pe_world::perm::EDITOR | pe_world::perm::ADMIN));
        let mut make = |id: ObjectId, at: [f64; 3]| {
            let at = Pos::ORIGIN.checked_add(Offset(at)).expect("in range");
            w.create(id, None, k, GENESIS).expect("made");
            w.insert(id, pe_sim::Transform::at(at)).expect("placed");
            let row = RigidBody {
                kind: body_kind::DYNAMIC,
                friction: 0.6,
                gravity_scale: 1.0,
                density: 500.0,
                ..RigidBody::DYNAMIC_DEFAULT
            };
            w.insert(id, row).expect("a body");
            w.insert(id, Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() }).expect("a shape");
        };
        make(BODY, [body.0, body.1, 16.3]);
        make(BOX, [other.0, other.1, 16.3]);
        more.iter().for_each(|&(x, at)| make(x, [at.0, 0.25, at.1]));
        also(&mut w);
        let clock = Arc::new(MockClock { rate: SimRate::DEFAULT, start: HostTime(1_234_567_891) });
        let config = ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), clock);
        let mut r = ReplicaImpl::new(PeWorld::new(w, DomainId(0)), config).expect("a replica");
        r.step(&people.iter().collect::<Vec<_>>(), false);
        for _ in 1..steps {
            r.step(&[], false);
        }
        r.world.world_mut().insert(BODY, Player { owner: k, ..Player::default() }).expect("a player's");
        r.become_a_part();
        r
    }

    pub(in super::super) fn part(r: &ReplicaImpl<PeWorld>) -> &World {
        r.world.part_world().expect("a part")
    }

    fn cell_of(r: &ReplicaImpl<PeWorld>, x: ObjectId) -> CellKey {
        part(r).places().cell(x).expect("a place")
    }

    pub(in super::super) fn lies(r: &ReplicaImpl<PeWorld>, x: ObjectId) -> Option<[f64; 3]> {
        part(r).store().get::<pe_sim::Transform>(x).map(|t| t.pos)
    }

    /// `named` and all that comes along, as it is in `r`, with what lies in these cells known.
    pub(in super::super) fn given(
        r: &mut ReplicaImpl<PeWorld>,
        named: impl IntoIterator<Item = ObjectId>,
        cells: &BTreeSet<CellKey>,
    ) -> Arrival {
        let (at, (world, key)) = (r.frame, r.save_state().expect("a state"));
        let whole = Known { state: CellState::Whole { since: at }, within: false };
        let a = things_of(at, Some(&world), &key, named).expect("what lies there");
        Arrival { cells: cells.iter().map(|c| (*c, whole)).collect(), ..a }
    }

    /// (@engine-architect) Two states of the same things count as the same ([`super::wakes::is_same`]) only if nothing differs that has any part in later steps: how fast they
    /// are, whether they sleep, who holds them, where they are, and what a script could read of all that. Not for a body's digest, which is only written where a root is taken.
    /// Red with the bytes compared, and with the rows alone, the bodies alone, or the whole row of how a body moves left out.
    #[test]
    fn only_what_has_no_part_in_later_steps_may_differ() {
        type Change = fn(&mut ReplicaImpl<PeWorld>);
        let made = || {
            let mut r = two_boxes((16.3, 0.25), (18.3, 0.25));
            for _ in 0..120 {
                r.step(&[], false);
            }
            r
        };
        let cases: [(&str, bool, Change); 7] = [
            ("nothing", true, |_| {}),
            ("its digest", true, |r| {
                let w = r.world.world_mut();
                let row = w.store().get::<BodyState>(BOX).copied().unwrap_or_default();
                w.insert(BOX, BodyState { digest: [7; 32], ..row }).expect("written");
            }),
            ("what a script reads of how it moves", false, |r| {
                let w = r.world.world_mut();
                let row = w.store().get::<BodyState>(BOX).copied().unwrap_or_default();
                w.insert(BOX, BodyState { sleep_time: row.sleep_time + 1.0, ..row }).expect("written");
            }),
            ("how fast it is", false, |r| r.physics.set_velocity(BOX, [0.01, 0.0, 0.0], [0.0; 3]).expect("set")),
            ("it is awake", false, |r| {
                r.physics.set_velocity(BOX, [0.01, 0.0, 0.0], [0.0; 3]).expect("set");
                r.physics.set_velocity(BOX, [0.0; 3], [0.0; 3]).expect("set");
            }),
            ("it is held", false, |r| {
                let member = TestKeys::new(5, 1).key(0);
                let claim = Claim { hand: BODY, member, since: Frame(1), until: Frame(9_999) };
                r.world.world_mut().set_claim(BOX, claim).expect("held");
            }),
            ("its row says that it is elsewhere", false, |r| {
                let w = r.world.world_mut();
                let mut row = *w.store().get::<pe_sim::Transform>(BOX).expect("placed");
                row.pos[0] += 1e-9;
                w.insert(BOX, row).expect("written");
            }),
        ];
        let mut r = made();
        assert!(r.physics.awake_objects().is_empty(), "it tests nothing: {:?}", r.physics.awake_objects());
        let cells: BTreeSet<CellKey> = [BODY, BOX].map(|x| cell_of(&r, x)).into();
        let was = given(&mut r, [BODY, BOX], &cells);
        for (what, same, change) in cases {
            let mut r = made();
            change(&mut r);
            let now = given(&mut r, [BODY, BOX], &cells);
            assert_eq!(super::super::wakes::is_same(&was, &now), same, "{what}");
            assert_eq!(was.to_bytes() == now.to_bytes(), what == "nothing", "{what}: its bytes");
        }
        // Of a thing that is here only in part it counts how large all of it is.
        let mut now = given(&mut r, [BODY, BOX], &cells);
        now.world.set_alone([(BOX, 3)].into());
        assert!(!super::super::wakes::is_same(&was, &now));
    }

    /// Puts into `r` what came out in `small` of `named`, in these cells.
    fn put(
        r: &mut ReplicaImpl<PeWorld>,
        small: &mut ReplicaImpl<PeWorld>,
        named: ObjectId,
        cells: &BTreeSet<CellKey>,
        fetch: &BTreeSet<CellKey>,
    ) {
        let worked = Worked {
            arrival: Arrival { replaces: true, ..given(small, [named], cells) },
            absent: BTreeSet::new(),
            nobodys: BTreeSet::new(),
            since: BTreeMap::new(),
        };
        put_worked(r, &worked, part(small), (fetch, &BTreeSet::new()), &BTreeSet::new()).expect("it goes in");
    }

    /// (@engine-architect) A player's body stands on a box, in a place that is to be fetched, and nobody worked out where it is. It stays, as a guess. The
    /// box was worked out, and lies elsewhere: it is there, and no guess. Red with the body taken out with all that lay there, and with a guess
    /// made of all that came along with it.
    #[test]
    fn a_body_in_a_place_on_its_way_stays_and_what_was_worked_out_is_no_guess() {
        let mut r = two_boxes((16.3, 0.75), (16.3, 0.25));
        let mut small = two_boxes((16.3, 0.25), (-12.3, 0.25));
        assert!(given(&mut r, [BODY], &BTreeSet::new()).ids.contains(&BOX), "it stands on it");
        let fetch: BTreeSet<CellKey> = [BODY, BOX].map(|x| cell_of(&r, x)).into();
        let (stood, there) = (lies(&r, BODY), cell_of(&small, BOX));
        assert!(part(&r).here().has(&there) && !fetch.contains(&there), "that place is here, and stays");
        put(&mut r, &mut small, BOX, &[there].into(), &fetch);
        let w = part(&r);
        assert_eq!((lies(&r, BODY), lies(&r, BOX)), (stood, lies(&small, BOX)));
        assert!(stood.is_some() && w.open().things.contains_key(&BODY), "a guess");
        assert!(!w.open().things.contains_key(&BOX), "it is known where that lies");
    }

    /// (@diverge-eng) The body was worked out in a place that is to be fetched, and stands on a box. Both wait there as guesses, and once the place has come
    /// both are as whoever gives it has them. Red with only the body a guess: the box stays as it was.
    #[test]
    fn what_a_body_lies_against_in_a_place_on_its_way_waits_for_it_too() {
        let mut r = two_boxes((16.3, 0.75), (16.3, 0.25));
        let mut small = two_boxes((16.35, 0.75), (16.35, 0.25));
        let mut giver = two_boxes((16.4, 0.75), (16.4, 0.25));
        let fetch: BTreeSet<CellKey> = [BODY, BOX].map(|x| cell_of(&r, x)).into();
        put(&mut r, &mut small, BODY, &BTreeSet::new(), &fetch);
        for x in [BODY, BOX] {
            assert!(part(&r).open().things.contains_key(&x), "{x:?} is a guess");
            assert_eq!(lies(&r, x), lies(&small, x), "{x:?} as it came out");
        }
        let came = given(&mut giver, [BODY], &fetch);
        r.put_arrival(&came).expect("it goes in");
        for x in [BODY, BOX] {
            assert!(!part(&r).open().things.contains_key(&x), "{x:?} is known");
            assert_eq!(lies(&r, x), lies(&giver, x), "{x:?} as it was given");
        }
    }

    /// (Case 43) A box lies in a place that is on its way once two worlds are joined, and nobody ever gives it: whoever was there is gone, and the domain's file refuses it. What this machine's own world had
    /// there is kept, also over a second joining, and goes in like any older copy: the box lies where it was. Once the place is here, that is no matter any more. Red with nothing kept, and with
    /// only the last joining's.
    #[test]
    fn what_was_here_before_a_joining_is_kept_until_its_place_has_come() {
        use pe_seams::Places;
        for twice in [false, true] {
            let mut r = two_boxes((-12.3, 0.25), (16.3, 0.25));
            let mut small = two_boxes((-12.3, 0.25), (16.3, 0.25));
            let (cell, lay) = (cell_of(&r, BOX), lies(&r, BOX));
            let there = cell_of(&r, BODY);
            assert_ne!(cell, there);
            let fetch: BTreeSet<CellKey> = [cell].into();
            let coming = [cell];
            for _ in 0..1 + usize::from(twice) {
                let own = r.save_state().expect("a state");
                r.keep_own(own_in((r.frame, r.frame), &own, &fetch), &coming);
                put(&mut r, &mut small, BODY, &[there].into(), &fetch);
                assert_eq!(lies(&r, BOX), None, "it went with its place: else it tests nothing");
            }
            assert!(r.had_before(&cell).is_some(), "twice {twice}");
            assert_eq!(r.had_before(&there), None, "that is here");
            let (copy, at, hashes) = r.own_before(&coming).expect("it is kept");
            assert!(at == r.frame && hashes != [Hash::ZERO], "{at:?}, {hashes:?}");
            let copy = copy.downcast::<Arrival>().expect("a place");
            r.put_arrival(&copy).expect("it goes in");
            assert_eq!(lies(&r, BOX), lay, "twice {twice}: it lies where it was");
            assert_eq!((r.had_before(&cell), r.own_before(&coming).is_some()), (None, false), "it is here");
        }
    }

    /// (Case 45, `l45-1123c`, @provenance-eng) A place is to be fetched, and the small world worked it out as well. It is on its way like any other that is fetched: what lay there goes, comes with whoever gives it, and is
    /// kept until then. Red with it here all the same: eight things that somebody had built there were gone for them, and nobody looked for the place any more.
    #[test]
    fn a_place_that_is_fetched_isn_t_here_though_it_was_worked_out() {
        use pe_seams::Places;
        let mut r = two_boxes((-12.3, 0.25), (16.3, 0.25));
        let mut small = two_boxes((-12.3, 0.25), (16.3, 0.25));
        let (cell, there, lay) = (cell_of(&r, BOX), cell_of(&r, BODY), lies(&r, BOX));
        assert_ne!(cell, there, "it tests nothing");
        let fetch: BTreeSet<CellKey> = [cell].into();
        let own = r.save_state().expect("a state");
        r.keep_own(own_in((r.frame, r.frame), &own, &fetch), &[cell]);
        put(&mut r, &mut small, BODY, &[there, cell].into(), &fetch);
        assert_eq!(lies(&r, BOX), None, "it went with its place: else it tests nothing");
        let state = |c: &CellKey| part(&r).here().known(c).map(|k| k.state);
        assert_eq!(state(&cell), Some(CellState::Coming));
        assert!(matches!(state(&there), Some(CellState::Whole { .. })), "{:?}", state(&there));
        let (copy, ..) = r.own_before(&[cell]).expect("it is kept");
        r.put_arrival(&copy.downcast::<Arrival>().expect("a place")).expect("it goes in");
        assert_eq!(lies(&r, BOX), lay, "it lies where it was");
    }

    /// (Case 44, `l44-750a`; @engine-architect) After a return two players lack the same place, and one of them had something there before that. The other one is given it, as of the frame of that world,
    /// checks it, and the box lies there as it did. A second place that was kept at another return goes by itself. Asked for one that was never here, nothing is given. Red with no answer: then each knew
    /// only their own version, and whoever went on didn't know of a newer one.
    #[test]
    fn what_was_here_before_a_joining_is_given_to_whoever_lacks_it_too() {
        use pe_seams::Places;
        use pe_seams::presence::walking::{Came, CellAsk, Says, Wanted, Zone};
        let zone = Zone { centres: Centres::of(Pos::ORIGIN, ORDINARY).expect("a place"), cells: 0 };
        let ask = |cell: CellKey| CellAsk { cell, within: false, have: None };
        let gives = |r: &ReplicaImpl<PeWorld>, asks: &[CellAsk]| {
            // As of now, which is long after that.
            let (asker, at) = (TestKeys::new(5, 2).key(1), Frame(r.frame.0 + 500));
            r.give_before(&Wanted {
                asker,
                at,
                cells: asks,
                zone: &zone,
                guessed: &[],
                only_hashes: false,
                alone: true,
                most: 0,
            })
        };
        for apart in [false, true] {
            let mut r = two_boxes((-12.3, 0.25), (16.3, 0.25));
            let (cell, there, lay) = (cell_of(&r, BOX), cell_of(&r, BODY), lies(&r, BOX));
            let of = r.frame;
            let own = r.save_state().expect("a state");
            let both: Vec<BTreeSet<CellKey>> =
                if apart { vec![[cell].into(), [there].into()] } else { vec![[cell, there].into()] };
            r.become_a_part();
            let w = r.world.part_world_mut().expect("a part");
            let mut here = w.here().clone();
            for c in [cell, there] {
                here.set(c, Known { state: CellState::Coming, within: false });
            }
            w.set_here(here);
            let mut coming = vec![cell, there];
            coming.sort_unstable();
            both.iter().for_each(|cells| r.keep_own(own_in((of.next(), of), &own, cells), &coming));

            let nowhere = CellKey { c: [900, 0, 0], ..cell };
            assert!(gives(&r, &[ask(nowhere)]).is_none());
            let asks = [ask(nowhere), ask(cell), ask(there)];
            let gave = gives(&r, &asks).expect("it is kept");
            assert_eq!((gave.at, gave.says[0]), (of, Says::NotWhole));
            let here = gave.says.iter().filter(|s| matches!(s, Says::Here(_))).count();
            let no_room = gave.says.iter().filter(|s| **s == Says::NoRoom).count();
            assert_eq!((here, no_room), if apart { (1, 1) } else { (2, 0) }, "{:?}", gave.says);

            // Whoever lacks it takes it like any older copy.
            let gave = gives(&r, &[ask(cell)]).expect("it is kept");
            let mut other = two_boxes((-12.3, 0.25), (16.9, 0.25));
            assert!(lies(&other, BOX) != lay && cell_of(&other, BOX) == cell, "it tests nothing");
            let said = [(ask(cell), gave.says[0])];
            let came = Came { at: gave.at, cells: &said, zone: &zone, rest: gave.rest, bytes: &gave.bytes };
            let copy = other.handed_older(&came).expect("it is what they say it is");
            let copy = copy.downcast::<Arrival>().expect("a place");
            other.put_arrival(&copy).expect("it goes in");
            assert_eq!(lies(&other, BOX), lay, "apart {apart}");
        }
    }

    /// (@chunks-reviewer) Three places are lacking, and one of them was kept at another return, the first by its name. Whoever asks for all is given the two that were kept together, whichever return came last, and
    /// the third one had no room. Of what lies in them it is said how much was deleted since. Red with the first one given alone.
    #[test]
    fn of_what_was_here_before_the_most_that_were_kept_together_are_given() {
        use pe_seams::Places;
        use pe_seams::presence::walking::{CellAsk, Says, Wanted, Zone};
        let zone = Zone { centres: Centres::of(Pos::ORIGIN, ORDINARY).expect("a place"), cells: 0 };
        for alone_last in [false, true] {
            let mut r = two_boxes((-12.3, 0.25), (16.3, 0.25));
            let (alone, there) = (cell_of(&r, BODY), cell_of(&r, BOX));
            let beside = CellKey { c: [there.c[0] + 1, there.c[1], there.c[2]], ..there };
            assert!(alone < there && there < beside, "it tests nothing");
            let of = r.frame;
            let own = r.save_state().expect("a state");
            r.become_a_part();
            let w = r.world.part_world_mut().expect("a part");
            let mut here = w.here().clone();
            let coming = vec![alone, there, beside];
            for c in &coming {
                here.set(*c, Known { state: CellState::Coming, within: false });
            }
            w.set_here(here);
            let two: BTreeSet<CellKey> = [there, beside].into();
            // One of the two returns came a frame after the other.
            let mut kept = [(of.next(), [alone].into()), (Frame(of.0 + 2), two)];
            if !alone_last {
                kept.swap(0, 1);
            }
            for (parted, cells) in kept {
                r.keep_own(own_in((parted, of), &own, &cells), &coming);
            }
            let asks: Vec<CellAsk> = coming.iter().map(|&cell| CellAsk { cell, within: false, have: None }).collect();
            let w = Wanted {
                asker: TestKeys::new(5, 2).key(1),
                at: of,
                cells: &asks,
                zone: &zone,
                guessed: &[],
                only_hashes: false,
                alone: true,
                most: 0,
            };
            let gave = r.give_before(&w).expect("they are kept");
            let is_here: Vec<bool> = gave.says.iter().map(|s| matches!(s, Says::Here(_))).collect();
            assert_eq!((is_here, gave.says[0]), (vec![false, true, true], Says::NoRoom), "{alone_last}");

            let (copy, ..) = r.own_before(&[there]).expect("it is kept");
            // The box, and what comes along with it.
            let (all, none) = r.deleted_since(&copy, of.next());
            assert!(all > 0 && none == 0, "{all}, {none}");
            r.world.part_world_mut().expect("a part").delete_for_test(BOX, of.next());
            assert_eq!([of.next(), Frame(of.0 + 2)].map(|f| r.deleted_since(&copy, f)), [(all, 1), (all, 0)]);
        }
    }

    /// (@chunks-reviewer, @engine-architect) This machine worked a place out for everybody, and it is still on its way here. Nobody else has what came of it, so it goes in: the box is there for certain, and so
    /// is the place. If the place began with a real state it is as old as that. If it began with nothing it is older than any copy that somebody has, so that one of theirs still wins. Worked out for
    /// nobody but itself, all is as ever: the place stays on its way without the box. Red with only what lies in places that are here taken in.
    #[test]
    fn what_was_worked_out_for_everybody_goes_in_though_its_place_is_on_its_way() {
        for (for_all, began) in [(true, true), (true, false), (false, true), (false, false)] {
            let what = format!("for all: {for_all}, it began with a state: {began}");
            let mut r = two_boxes((-12.3, 0.25), (16.3, 0.25));
            let mut small = two_boxes((-12.3, 0.25), (16.9, 0.25));
            let (cell, there) = (cell_of(&r, BOX), cell_of(&r, BODY));
            assert!(cell != there && cell_of(&small, BOX) == cell, "{what}: it tests nothing");
            let (place, none): (BTreeSet<CellKey>, BTreeSet<CellKey>) = ([cell].into(), BTreeSet::new());
            put(&mut r, &mut small, BODY, &[there].into(), &place);
            assert!(!part(&r).here().has(&cell) && lies(&r, BOX).is_none(), "{what}: it isn't on its way");

            let cells = if began { &place } else { &none };
            let worked = Worked {
                arrival: Arrival { replaces: true, ..given(&mut small, [BOX], cells) },
                absent: BTreeSet::new(),
                nobodys: if began { BTreeSet::new() } else { place.clone() },
                since: cells.iter().map(|c| (*c, Frame(7))).collect(),
            };
            let of = if for_all { &place } else { &none };
            // Into one that nobody has, and in which something lies here already, comes what went there, as a guess: that was so before, and stays.
            let lie_there = part(&r).things_in(&[(cell, false)]);
            let waits = !for_all && !began && !lie_there.is_empty();
            let what = format!("{what}, in it lie {lie_there:?}");
            put_worked(&mut r, &worked, part(&small), (&none, of), &BTreeSet::new()).expect("it goes in");
            let w = part(&r);
            assert_eq!(lies(&r, BOX), lies(&small, BOX).filter(|_| for_all || waits), "{what}");
            assert_eq!(w.here().has(&cell), for_all, "{what}");
            assert_eq!(w.open().things.contains_key(&BOX), waits, "{what}: a guess");
            if for_all {
                let since = if began { Frame(7) } else { Frame(0) };
                assert_eq!(w.here().known(&cell).map(|k| k.state), Some(CellState::Whole { since }), "{what}");
            }
        }
    }

    /// (Case 44, @provenance-eng, @engine-architect) How new a place is once two worlds are joined. One that was worked out from a side's own state is right up to the frame at which it goes in, however long ago
    /// that state came to them; one that began with an older copy is as old as the copy. And what this machine's own world had in a place that is fetched is right only up to the parting, though it was
    /// right there by itself ever since. Red with the first one as old as its state: then its owner looked for a newer one, gave theirs to nobody, and took what somebody else had from before the
    /// return. And red with the last one as new as its own world held it: then it beats what somebody had until the parting, or worked out.
    #[test]
    fn what_was_worked_out_is_newer_than_what_anybody_had_before() {
        use pe_seams::Places;
        for copy in [None, Some(Frame(7))] {
            let mut r = two_boxes((-12.3, 0.25), (16.3, 0.25));
            let mut small = two_boxes((-12.3, 0.25), (16.9, 0.25));
            let (cell, there) = (cell_of(&r, BODY), cell_of(&r, BOX));
            assert!(cell != there && r.frame > Frame(10), "it tests nothing");
            let w = r.world.part_world_mut().expect("a part");
            let mut here = w.here().clone();
            here.set(cell, Known { state: CellState::Whole { since: Frame(3) }, within: false });
            here.set(there, Known { state: CellState::Whole { since: r.frame }, within: false });
            w.set_here(here);
            let own = r.save_state().expect("a state");
            let fetch: BTreeSet<CellKey> = [there].into();
            r.keep_own(own_in((Frame(9), r.frame), &own, &fetch), &[there]);
            let worked = Worked {
                arrival: Arrival { replaces: true, ..given(&mut small, [BODY], &[cell].into()) },
                absent: BTreeSet::new(),
                nobodys: BTreeSet::new(),
                since: copy.map(|f| (cell, f)).into_iter().collect(),
            };
            let at = worked.arrival.at;
            put_worked(&mut r, &worked, part(&small), (&fetch, &BTreeSet::new()), &BTreeSet::new())
                .expect("it goes in");
            let since = copy.unwrap_or(at);
            assert_eq!(part(&r).here().known(&cell).map(|k| k.state), Some(CellState::Whole { since }), "{copy:?}");
            assert_eq!(r.had_before(&there), Some((Frame(8), Frame(9))), "{copy:?}");
        }
    }

    /// (@engine-architect, @world-chunks) The minute of a place that wakes, or that somebody handed over who left, takes nobody's body along. Everybody works it out by themselves, so all
    /// players' bodies stay, and not only one's own. The box beside it is as it came. Red without the rule, and with only one's own body kept.
    #[test]
    fn everybody_s_body_stays_where_a_place_wakes() {
        let keys = TestKeys::new(5, 2);
        for owner in [0, 1] {
            let what = format!("player {owner}'s");
            let mut r = two_boxes((16.3, 0.25), (18.3, 0.25));
            let mut giver = two_boxes((17.1, 0.25), (18.9, 0.25));
            for r in [&mut r, &mut giver] {
                let row = Player { owner: keys.key(owner), ..Player::default() };
                r.world.world_mut().insert(BODY, row).expect("a player's");
            }
            r.tell_others(keys.key(0), 60);
            let cells: BTreeSet<CellKey> = [BODY, BOX].map(|x| cell_of(&r, x)).into();
            let same: BTreeSet<CellKey> = [BODY, BOX].map(|x| cell_of(&giver, x)).into();
            assert_eq!(cells, same, "{what}: it tests nothing");
            let stood = lies(&r, BODY);
            assert!(stood != lies(&giver, BODY) && lies(&r, BOX) != lies(&giver, BOX), "{what}: it tests nothing");
            // Also if the body wasn't there yet in the state that the minute was made of.
            for named in [vec![BODY, BOX], vec![BOX]] {
                let came = Arrival { woke: true, replaces: true, ..given(&mut giver, named, &cells) };
                r.put_arrival(&came).expect("it goes in");
                assert_eq!((lies(&r, BODY), lies(&r, BOX)), (stood, lies(&giver, BOX)), "{what}");
                assert!([BODY, BOX].iter().all(|x| r.physics.has_body(*x)), "{what}");
            }
        }
    }

    /// (Case 28, batch 443) What comes in while the game goes on brings a player's body along, with the box beside it. That player's own game takes the box and leaves the body: whether it is a word, or a
    /// place that was fetched, which takes the place of all there is. Only a word of somebody who knows better counts: they were there since before the body was a guess here, had all of these
    /// actions, and have it for certain. Red without the rule, and without any one of these three.
    #[test]
    fn nobody_who_can_t_know_better_moves_a_player_s_own_body() {
        let keys = TestKeys::new(5, 2);
        let (me, other) = (keys.key(0), keys.key(1));
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Comes {
            Word,
            LackedPlace,
            HeldPlace,
        }
        /// Since when the other one is there: before the body was a guess, or after it.
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum There {
            Never,
            Late,
            Before,
        }
        use {Comes::*, There::*};
        for (comes, there, same, certain) in [
            (Word, Never, true, true),
            (Word, Late, true, true),
            (Word, Before, false, true),
            (Word, Before, true, false),
            (Word, Before, true, true),
            (LackedPlace, Before, true, true),
            (HeldPlace, Never, true, true),
            (HeldPlace, Before, true, true),
        ] {
            let what = format!("{comes:?}, there: {there:?}, the same actions: {same}, certain: {certain}");
            let mut r = two_boxes((16.3, 0.25), (18.3, 0.25));
            let mut giver = two_boxes((17.1, 0.25), (18.9, 0.25));
            for (r, stamp) in [(&mut r, 7), (&mut giver, if same { 7 } else { 3 })] {
                let row = Player { owner: me, stamp, span: 1, ..Player::default() };
                r.world.world_mut().insert(BODY, row).expect("a player's");
            }
            r.tell_others(me, 60);
            let here = Pos::ORIGIN.checked_add(Offset([16.3, 0.25, 16.3])).expect("in range");
            let came = match there {
                Never => None,
                Before => Some(Frame(5)),
                Late => Some(Frame(25)),
            };
            let mut stand = |who, at| pe_world::test_util::stand_at(r.world.world_mut(), 1, &[(who, here)], at);
            stand(me, Frame(5));
            came.into_iter().for_each(|at| stand(other, at));
            r.world.part_world_mut().expect("a part").mark_open([BODY, BOX], Frame(20));
            if !certain {
                giver.world.part_world_mut().expect("a part").mark_open([BODY], Frame(20));
            }
            let (stood, none) = (lies(&r, BODY), BTreeSet::new());
            let cells: BTreeSet<CellKey> = [BODY, BOX].map(|x| cell_of(&r, x)).into();
            assert!(stood != lies(&giver, BODY) && lies(&r, BOX) != lies(&giver, BOX), "{what}: it tests nothing");
            let came = given(&mut giver, [BODY, BOX], if comes == Word { &none } else { &cells });
            let came = match comes {
                Word => Arrival { named: Some(BODY), tellers: vec![other], ..came },
                _ => Arrival { replaces: comes == HeldPlace, ..came },
            };
            let counts = comes == Word && there == Before && same && certain;
            r.arrivals_in(vec![Arc::new(came)], &mut BTreeSet::new(), &mut false);
            let body = if counts { lies(&giver, BODY) } else { stood };
            assert_eq!((lies(&r, BODY), lies(&r, BOX)), (body, lies(&giver, BOX)), "{what}");
            assert!([BODY, BOX].iter().all(|x| r.physics.has_body(*x)), "{what}");
            // Nobody else can say how the body is, unless somebody has been there all the while: with its place it is a guess no more.
            let guess = |x: ObjectId| part(&r).open().things.contains_key(&x);
            assert_eq!(guess(BODY), !counts && !(comes == HeldPlace && there == Never), "{what}");
            assert!(!guess(BOX), "{what}");
        }
    }

    /// (Case 45, @chunks-reviewer) Where nothing was disputed a thing is made, is changed, goes or only rolls in as the two sides' actions come together. Then that place is certain, and right as of the return. It stays a
    /// guess if the thing is one, and as old as it was if this machine had only an old copy of it, since somebody else was there after that (@engine-architect): but no guess then either. Red with the place left as it
    /// came in: a guess that nothing ends, no newer than the other side's.
    ///
    /// If the small world only guesses where a thing is that is here, it stays as it is here, and its place is no newer than before: else that old spot would be certain.
    #[test]
    fn a_place_into_which_a_return_put_something_is_certain() {
        const THERE: ObjectId = ObjectId::from_u128((1 << 100) + 2);
        const PASSES: ObjectId = ObjectId::from_u128((1 << 100) + 3);
        /// All of it is an old copy, or nothing is.
        struct AllOld(bool);
        impl pe_world::stage_part::Others for AllOld {
            fn thing(&self, _: ObjectId) -> bool {
                false
            }
            fn runs_elsewhere(&self, _: ObjectId) -> bool {
                false
            }
            fn place(&self, _: &CellKey) -> bool {
                self.0
            }
            fn followed_since(&self, _: ObjectId, _: Frame) -> bool {
                true
            }
            fn around(&self, _: Pos, _: f32) -> bool {
                false
            }
        }
        let (near, far) = ((18.3, 0.25), (80.3, 0.25));
        let with = |other, there: Option<f64>, passes: Option<f64>| {
            let there = there.map(|x| (THERE, (x, 16.3)));
            let more: Vec<_> = there.into_iter().chain(passes.map(|x| (PASSES, (x, 16.3)))).collect();
            let mut r = and_boxes((16.3, 0.25), other, &more);
            // Everything is right up to where it became a part. From there on it goes by each place.
            (0..5).for_each(|_| {
                r.step(&[], false);
            });
            r
        };
        let world = |other, there| with(other, there, None);
        // What is there before, and what the small world came to.
        let cases = [
            ("made", (near, None), (near, Some(80.3))),
            ("changed", (near, Some(80.3)), (near, Some(82.3))),
            ("gone", (near, Some(80.3)), (near, None)),
            ("rolled in", (near, None), (far, None)),
        ];
        for (what, before, after) in cases {
            for (old, guess) in [(false, false), (true, false), (false, true)] {
                let what = format!("{what}, an old copy: {old}, a guess: {guess}");
                let (mut r, mut small) = (world(before.0, before.1), world(after.0, after.1));
                let x = if after.0 == far { BOX } else { THERE };
                let has = |r: &ReplicaImpl<PeWorld>| part(r).store().exists(x);
                let place = cell_of(if has(&small) { &small } else { &r }, x);
                r.world.part_world_mut().expect("a part").set_others(Some(Arc::new(AllOld(old))));
                if guess && has(&small) {
                    small.world.part_world_mut().expect("a part").mark_open([x], Frame(20));
                }
                let (was, lay) = (part(&r).right_up_to(&place), has(&r).then(|| lies(&r, x)));
                assert!(was < r.frame && !part(&r).open().cells.contains_key(&place), "it tests nothing: {what}");
                let disputed: BTreeSet<CellKey> = [cell_of(&r, BODY)].into();
                assert!(!disputed.contains(&place), "it tests nothing: {what}");
                let named: Vec<ObjectId> = [BODY, x].into_iter().filter(|x| part(&small).store().exists(*x)).collect();
                let worked = Worked {
                    arrival: Arrival { replaces: true, ..given(&mut small, named, &disputed) },
                    absent: [x].into_iter().filter(|_| !has(&small)).collect(),
                    nobodys: BTreeSet::new(),
                    since: BTreeMap::new(),
                };
                let none = BTreeSet::new();
                let goes_in = put_worked(&mut r, &worked, part(&small), (&none, &none), &BTreeSet::new());
                if guess && x == BOX {
                    // As a guess it can't leave a place that was worked out: then none of it goes in, and nothing is said of the other place either.
                    assert!(matches!(goes_in, Err(NotIn::Guesses(_))), "{what}");
                    continue;
                }
                goes_in.expect("it goes in");
                if let Some(lay) = lay.filter(|_| guess && has(&small)) {
                    assert!(lay != lies(&small, x), "it tests nothing: {what}");
                    let of = [place, cell_of(&r, x)].map(|c| part(&r).right_up_to(&c));
                    assert_eq!((lies(&r, x), of), (lay, [was; 2]), "{what}: it stays, and that isn't certain");
                    let open = part(&r).open();
                    assert!(
                        !open.things.contains_key(&x) && !open.cells.contains_key(&place),
                        "{what}: it is no new guess"
                    );
                    continue;
                }
                assert_eq!(lies(&r, x), lies(&small, x), "{what}");
                let w = part(&r);
                if guess && has(&small) {
                    let is_open = w.open().things.contains_key(&x) || w.open().cells.contains_key(&place);
                    assert!(is_open && w.right_up_to(&place) == was, "{what}");
                    continue;
                }
                assert!(!w.open().cells.contains_key(&place), "{what}");
                assert_eq!(w.right_up_to(&place), if old { was } else { r.frame }, "{what}");
            }
        }
        // Something changed there for certain. But something else that isn't here passed through as a guess, and lies in another place in the end: it may have stayed (@chunks-reviewer).
        let (mut r, mut small) = (world(near, Some(80.3)), with(near, Some(80.5), Some(90.3)));
        // Without anybody to say what is an old copy every place is one, and then none becomes certain anyway.
        r.world.part_world_mut().expect("a part").set_others(Some(Arc::new(AllOld(false))));
        let (place, was) = (cell_of(&r, THERE), part(&r).right_up_to(&cell_of(&r, THERE)));
        assert!(was < r.frame && !part(&r).is_old(&place), "it tests nothing");
        let at = |x: f64| pe_sim::Transform::at(Pos::ORIGIN.checked_add(Offset([x, 0.25, 16.3])).expect("in range"));
        let w = small.world.part_world_mut().expect("a part");
        w.insert(PASSES, at(80.5)).expect("placed");
        w.mark_open([PASSES], Frame(20));
        w.insert(PASSES, at(100.3)).expect("placed");
        let been = part(&small).open().been.get(&PASSES).is_some_and(|b| b.cells.contains(&place));
        assert!(been && cell_of(&small, PASSES) != place && cell_of(&small, THERE) == place, "it tests nothing");
        assert_ne!(lies(&r, THERE), lies(&small, THERE), "it tests nothing");
        let arrival =
            Arrival { replaces: true, ..given(&mut small, [BODY, THERE, PASSES], &[cell_of(&r, BODY)].into()) };
        let worked = Worked { arrival, absent: BTreeSet::new(), nobodys: BTreeSet::new(), since: BTreeMap::new() };
        let none = BTreeSet::new();
        put_worked(&mut r, &worked, part(&small), (&none, &none), &BTreeSet::new()).expect("it goes in");
        assert_eq!([THERE, PASSES].map(|x| lies(&r, x)), [THERE, PASSES].map(|x| lies(&small, x)));
        assert_eq!(part(&r).right_up_to(&place), was, "a guess was there");
    }

    /// Only this is a copy, if anything is.
    struct Copies(Option<ObjectId>);

    impl pe_world::stage_part::Others for Copies {
        fn thing(&self, id: ObjectId) -> bool {
            self.0 == Some(id)
        }
        fn runs_elsewhere(&self, id: ObjectId) -> bool {
            self.thing(id)
        }
        fn place(&self, _: &CellKey) -> bool {
            false
        }
        fn followed_since(&self, id: ObjectId, _: Frame) -> bool {
            !self.thing(id)
        }
        fn around(&self, _: Pos, _: f32) -> bool {
            false
        }
    }

    /// (@engine-architect, @chunks-reviewer) A player's body, or a box, is a guess here though it went by no copy. Nobody has it for real, and this player's version counts: from the next frame on it is a
    /// guess no more, and the log hears of it. Red with only what leans on a copy ending, and with the body alone.
    /// It stays one if it waits for somebody silent, if it is only a copy here, and if it became one since for a new reason.
    #[test]
    fn what_nobody_has_for_real_ends_though_it_went_by_no_copy() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum How {
            Plain,
            Silent,
            Copy,
            Anew,
        }
        let me = TestKeys::new(5, 1).key(0);
        for x in [BODY, BOX] {
            for how in [How::Plain, How::Silent, How::Copy, How::Anew] {
                let mut r = two_boxes((16.3, 0.25), (18.3, 0.25));
                r.tell_others(me, 60);
                let since = Frame(20);
                let w = r.world.part_world_mut().expect("a part");
                w.mark_open([x], since);
                if how == How::Silent {
                    w.keep_silent([x]);
                }
                w.set_others(Some(Arc::new(Copies((how == How::Copy).then_some(x)))));
                let now = r.frame;
                let ended = r.end_guesses(&[(Frame(28), x, Frame(u64::MAX))]);
                let may = matches!(how, How::Plain | How::Anew);
                assert_eq!(ended, if may { vec![x] } else { vec![] }, "{x:?}, {how:?}");
                let news = if may { vec![(x, since, now)] } else { vec![] };
                assert_eq!(r.cells.arrivals.ended().news(), news, "{x:?}, {how:?}");
                if how == How::Anew {
                    let w = r.world.part_world_mut().expect("a part");
                    w.are_certain([x]);
                    w.mark_open([x], Frame(29));
                }
                r.guesses_end(now);
                assert_eq!(part(&r).open().things.contains_key(&x), how != How::Plain, "{x:?}, {how:?}");
            }
        }
    }

    /// (Case 46, `l46-1107a`; @engine-architect, @world-chunks) This player's version of a guess counts from a frame on. Then a return goes in from before that frame, and the thing lies in one of its places, or was deleted
    /// in it. What was decided by this side's own world doesn't count any more, so it is still a guess there; of anything else it does. Red with the decision left: whatever the others had done to it, it was certain again.
    #[test]
    fn what_was_decided_of_a_guess_before_a_return_doesn_t_count() {
        let me = TestKeys::new(5, 1).key(0);
        for (what, of_return, before) in
            [("in its place", true, false), ("elsewhere", false, false), ("decided before it", true, true)]
        {
            let mut r = two_boxes((16.3, 0.25), (18.3, 0.25));
            r.tell_others(me, 60);
            r.world.part_world_mut().expect("a part").mark_open([BOX], Frame(20));
            let now = r.frame;
            assert_eq!(r.end_guesses(&[(Frame(28), BOX, Frame(u64::MAX))]), [BOX], "{what}");
            let (world, c) = (part(&r).clone(), cell_of(&r, BOX));
            let cells: BTreeSet<CellKey> = if of_return { [c].into() } else { BTreeSet::new() };
            let from = if before { now.next() } else { now };
            r.cells.arrivals.ended().leave_out(from, &ByReturn::of(&world, &cells));
            r.guesses_end(now);
            assert_eq!(part(&r).open().things.contains_key(&BOX), of_return && !before, "{what}");
        }
    }

    /// (@chunks-reviewer, @engine-architect) A thousand crates lie against each other, all of them guesses, and one box with a higher id is a guess for a copy. A statement names them all, that one first,
    /// and all of them end at once. Red with the 128 names there were: then none of the pile ended, however often it was somebody's turn, and nor did the box.
    #[test]
    fn a_pile_of_a_thousand_guesses_ends() {
        use pe_seams::statement::{Heard, NothingPassed};
        const N: u128 = 1_000;
        let me = TestKeys::new(5, 1).key(0);
        let crate_ = |n: u128| ObjectId::from_u128((1 << 90) + n);
        // In a square, each against the next. They come to rest before time stands still where nobody is.
        let lies = |n: u128| ((n % 32) as f64 * 0.499 - 20.0, (n / 32) as f64 * 0.499 - 20.0);
        let mut r = and_boxes((16.3, 0.25), (18.3, 0.25), &(0..N).map(|n| (crate_(n), lies(n))).collect::<Vec<_>>());
        r.tell_others(me, 60);
        let island = r.physics.island_of(crate_(0)).len();
        assert!(island as u128 > N / 2, "they don't lie against each other: {island}");
        let now = r.frame;
        let w = r.world.part_world_mut().expect("a part");
        w.mark_open((0..N).map(crate_), Frame(20));
        let on = w.goes_by([BOX], Frame(20));
        w.mark_leaning([BOX].into(), Frame(20), &on);
        w.set_others(Some(Arc::new(Copies(None))));

        let parts = w.parts().expect("a part");
        let of = (now, Hash::ZERO);
        let stated = pe_seams::statement::state(&parts, &me, of, &[me], &Heard::default(), &NothingPassed);
        let stated = stated.expect("nothing is lacking for it");
        assert_eq!((stated.open.len() as u128, stated.more), (N + 1, false));
        assert_eq!(pe_seams::statement::Part::leaning(&parts).first(), Some(&BOX), "that one first");
        let ours: Vec<_> = stated.open.iter().map(|x| (now, *x, Frame(u64::MAX))).collect();
        let started = std::time::Instant::now();
        let ended = r.end_guesses(&ours);
        println!("{} ended in {:?}, {} bytes of names", ended.len(), started.elapsed(), 16 * stated.open.len());
        r.guesses_end(now);
        assert_eq!(part(&r).open().things.len(), 0);
    }

    /// (@chunks-reviewer, @engine-architect) Nobody has the box for real, and this machine's version was last known to be right latest. If it is a guess here, it is none any more from the next frame on,
    /// and what it touches ends with it. If it is only an old copy, it is taken for the right one, as if somebody had told it: so this player can tell the others. Also one that is a guess besides. Without having the
    /// latest version nothing happens. An old copy counts once in a round, though it is one again with the next step. Red with a copy that is a guess left as it is, with it counted again at the next step, and with it taken for done though it was taken out.
    #[test]
    fn whoever_has_the_latest_version_of_what_nobody_has_goes_on_with_it() {
        let me = TestKeys::new(5, 1).key(0);
        let newest = |what| pe_seams::statement::NewestCopy {
            what,
            at: Frame(28),
            until: Frame(u64::MAX),
            of: Frame(26),
            others: vec![(MemberKey([9; 32]), Frame(22))],
        };
        for (ours, guess) in [(true, false), (true, true), (false, false)] {
            let all = if ours { vec![newest(BOX)] } else { vec![] };
            // On the box stands the body, which is a guess only because it touched it.
            let mut r = two_boxes((16.3, 0.75), (16.3, 0.25));
            r.tell_others(me, 60);
            let w = r.world.part_world_mut().expect("a part");
            w.mark_open([BODY, BOX], Frame(20));
            w.set_others(Some(Arc::new(Copies(None))));
            let now = r.frame;
            assert_eq!(r.these_count(&all), []);
            let ended = r.end_guesses(&[(Frame(28), BODY, Frame(u64::MAX))]);
            assert_eq!(ended, if ours { vec![BODY, BOX] } else { vec![] });
            r.guesses_end(now);
            assert_eq!(part(&r).open().things.len(), if ours { 0 } else { 2 });
            let counted = r.cells.arrivals.ended().counted();
            let one = pe_seams::told::Counted {
                what: BOX,
                guess: Some(Frame(20)),
                of: Frame(26),
                others: vec![(MemberKey([9; 32]), Frame(22), false)],
            };
            assert_eq!(counted, if ours { vec![one] } else { vec![] });

            // What came in is in by then, and nothing is left to be stepped again for it.
            let goes_on = |r: &mut ReplicaImpl<PeWorld>| {
                r.cells.back_to = None;
                r.step(&[], true);
                r.world.part_world_mut().expect("a part").set_others(Some(Arc::new(Copies(Some(BOX)))));
            };
            let mut r = two_boxes((16.3, 0.25), (18.3, 0.25));
            r.tell_others(me, 60);
            let w = r.world.part_world_mut().expect("a part");
            if guess {
                w.mark_open([BOX], Frame(20));
            }
            w.set_others(Some(Arc::new(Copies(Some(BOX)))));
            assert!(part(&r).is_only_copy(BOX), "it tests nothing");
            let stood = lies(&r, BOX);
            assert_eq!(r.these_count(&all), if ours { vec![BOX] } else { vec![] });
            assert_eq!(r.these_count(&all), [], "once");
            r.let_in(now);
            assert_eq!((part(&r).is_only_copy(BOX), lies(&r, BOX)), (!ours, stood));
            assert!(!part(&r).open().things.contains_key(&BOX), "it is a guess no more");

            // Somebody else is there and has what becomes of it, so it is an old copy again. It counts once more only by what is decided for another round.
            goes_on(&mut r);
            assert!(!r.steps_again() && r.frame >= r.reached, "it tests nothing");
            assert!(part(&r).is_only_copy(BOX), "it tests nothing");
            assert_eq!(r.these_count(&all), [], "once in a round");
            let later: Vec<_> =
                all.iter().map(|c| pe_seams::statement::NewestCopy { until: Frame(9_000), ..c.clone() }).collect();
            assert_eq!(r.these_count(&later), if ours { vec![BOX] } else { vec![] });
            // And if it was taken out since.
            let at = r.frame;
            r.let_in(at);
            goes_on(&mut r);
            assert!(!r.steps_again() && r.frame >= r.reached, "it tests nothing");
            assert_eq!(r.these_count(&later), []);
            assert_eq!(r.cells.arrivals.remove(at, BOX), ours);
            assert_eq!(r.these_count(&later), if ours { vec![BOX] } else { vec![] });
        }
    }

    /// What a step costs in which this machine's version of an old copy counts, among many things that nobody touches: by what is decided for one round, and as it was, anew at each step.
    #[test]
    #[ignore = "a measurement: run with --release --ignored --nocapture"]
    fn what_an_old_copy_that_counts_costs() {
        let me = TestKeys::new(5, 1).key(0);
        for n in [100_u128, 1_000, 4_000] {
            let lies = |k: u128| ((k % 64) as f64 * 1.5 - 60.0, (k / 64) as f64 * 1.5 - 120.0);
            let more: Vec<_> = (0..n).map(|k| (ObjectId::from_u128((1 << 90) + k), lies(k))).collect();
            for anew in [false, true] {
                let mut r = and_boxes((16.3, 0.25), (18.3, 0.25), &more);
                r.tell_others(me, 60);
                (0..60).for_each(|_| _ = r.step(&[], true));
                let mut all = std::time::Duration::ZERO;
                let mut counted = 0;
                const STEPS: u32 = 120;
                for k in 0..STEPS {
                    r.world.part_world_mut().expect("a part").set_others(Some(Arc::new(Copies(Some(BOX)))));
                    let until = Frame(100_000 + if anew { u64::from(k) } else { 0 });
                    let one = pe_seams::statement::NewestCopy {
                        what: BOX,
                        at: Frame(28),
                        until,
                        of: Frame(26),
                        others: vec![],
                    };
                    let started = std::time::Instant::now();
                    counted += r.these_count(&[one]).len();
                    let now = r.frame;
                    r.let_in(now);
                    r.cells.back_to = None;
                    r.step(&[], true);
                    all += started.elapsed();
                }
                println!(
                    "{n} things, {}: {:?} a step, counted {counted} times",
                    if anew { "anew at each step" } else { "once" },
                    all / STEPS
                );
            }
        }
    }

    /// (@engine-architect) Two things that touch each other were guesses, and go by the versions of two players: the log says so, once. Not if both are from one player, nor if they don't touch.
    #[test]
    fn a_pile_of_two_versions_is_named_in_the_log() {
        let who = [8, 9].map(|n| MemberKey([n; 32]));
        for (touch, same) in [(true, false), (true, true), (false, false)] {
            let r = two_boxes(if touch { (16.3, 0.75) } else { (12.3, 0.25) }, (16.3, 0.25));
            r.note_whose(&[BOX], who[0], Frame(40));
            r.note_whose(&[BODY], who[usize::from(!same)], Frame(45));
            let is = vec![[(BODY, who[1], Frame(45)), (BOX, who[0], Frame(40))]];
            assert_eq!(r.cells.arrivals.ended().split(), if touch && !same { is } else { vec![] });
            assert!(r.cells.arrivals.ended().split().is_empty(), "once");
        }
    }

    /// The body stands on the box, and both are guesses. They end together, or neither does: the one that stayed a guess would make one of the other again. Red with each looked at by itself.
    #[test]
    fn guesses_that_touch_each_other_end_together() {
        let me = TestKeys::new(5, 1).key(0);
        for all in [false, true] {
            let mut r = two_boxes((16.3, 0.75), (16.3, 0.25));
            r.tell_others(me, 60);
            let w = r.world.part_world_mut().expect("a part");
            w.mark_open([BODY, BOX], Frame(20));
            w.set_others(Some(Arc::new(Copies(None))));
            let ours = [BODY, BOX].map(|x| (Frame(28), x, Frame(u64::MAX)));
            let ended = r.end_guesses(if all { &ours } else { &ours[..1] });
            assert_eq!(ended, if all { vec![BODY, BOX] } else { vec![] });
        }
    }

    /// (The game with the 2 km box; @vdw-physics) The same if the body is a guess for a copy that it went by, and all have had their say on that. While the box beneath it stays a guess, for whatever reason, the
    /// body stays one too: it would be one again with the next step, each time that somebody ends it. Nothing is noted as right then, and nothing stepped again. As soon as the box is decided, the
    /// body ends as well. Red with what leans on something ending by itself.
    #[test]
    fn what_leans_on_a_copy_ends_with_all_that_it_touches() {
        let me = TestKeys::new(5, 1).key(0);
        for (box_leans, all) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut r = two_boxes((16.3, 0.75), (16.3, 0.25));
            r.tell_others(me, 60);
            let w = r.world.part_world_mut().expect("a part");
            let on = w.goes_by([BOX], Frame(20));
            w.mark_leaning([BODY].into(), Frame(20), &on);
            match box_leans {
                true => w.mark_leaning([BOX].into(), Frame(20), &on),
                false => w.mark_open([BOX], Frame(20)),
            }
            w.set_others(Some(Arc::new(Copies(None))));
            assert_eq!((w.leans(BODY).is_some(), w.leans(BOX).is_some()), (true, box_leans), "it tests nothing");
            let ours = [BODY, BOX].map(|x| (Frame(28), x, Frame(u64::MAX)));
            let ended = r.end_guesses(if all { &ours } else { &ours[..1] });
            assert_eq!(
                ended.into_iter().collect::<BTreeSet<_>>(),
                if all { [BODY, BOX].into() } else { BTreeSet::new() }
            );
            if all {
                continue;
            }
            let (now, row) = (r.frame, part(&r).row_as_of(BODY));
            assert!(!r.guesses_end(now) && part(&r).row_as_of(BODY) == row && part(&r).open().things.len() == 2);
            r.world.part_world_mut().expect("a part").are_certain([BOX]);
            assert_eq!(r.end_guesses(&ours[..1]), [BODY], "the box leans: {box_leans}");
            assert!(r.guesses_end(now) && part(&r).open().things.is_empty());
        }
    }

    /// (@engine-architect, @chunks-reviewer) Two have a pile: the body stands on the box. One guesses both, for a copy that the body went by, the other one only the box. In each round it is drawn anew whose
    /// version counts, for each thing among those who guess it, and whoever gets it tells the other one. Whatever ends stays ended, and within six rounds nothing is a guess. Red with
    /// what leans ending by itself: it is one again with the next step.
    #[test]
    fn a_pile_of_which_two_guess_different_parts_ends_within_a_few_rounds() {
        let keys = TestKeys::new(5, 2);
        let who = [0, 1].map(|n| keys.key(n));
        let mut two = [0, 1].map(|i: usize| {
            let mut r = two_boxes((16.3, 0.75), (16.3, 0.25));
            r.tell_others(who[i], 60);
            let w = r.world.part_world_mut().expect("a part");
            let on = w.goes_by([BOX], Frame(20));
            if i == 0 {
                w.mark_leaning([BODY].into(), Frame(20), &on);
            }
            w.mark_leaning([BOX].into(), Frame(20), &on);
            w.set_others(Some(Arc::new(Copies(None))));
            r
        });
        let open = |r: &ReplicaImpl<PeWorld>| part(r).open().things.keys().copied().collect::<BTreeSet<ObjectId>>();
        // The first round is one in which the box is the other one's turn: whoever guesses both has only the body's then.
        let is_turn = |round: &u64| pe_seams::tie::whose(Frame(60 * round), None, who) == Some(who[1]);
        let before = (1..).find(is_turn).expect("there is one") - 1;
        let mut rounds = 0;
        while two.iter().any(|r| !open(r).is_empty()) {
            rounds += 1;
            assert!(rounds <= 6, "{:?}", [open(&two[0]), open(&two[1])]);
            let all = [open(&two[0]), open(&two[1])];
            for i in 0..2 {
                let ours = |x: &&ObjectId| {
                    let guess = (0..2).filter(|q| all[*q].contains(*x)).map(|q| who[q]);
                    pe_seams::tie::whose(Frame(60 * (before + rounds)), None, guess) == Some(who[i])
                };
                let ours: Vec<_> = all[i].iter().filter(ours).map(|x| (Frame(28), *x, Frame(u64::MAX))).collect();
                let ended = two[i].end_guesses(&ours);
                let now = two[i].frame;
                assert_eq!(two[i].guesses_end(now), !ended.is_empty(), "round {rounds}, {i}: {ended:?}");
                // As the next step does: whatever touches a guess that leans, leans with it.
                let left = open(&two[i]);
                let again = ended.iter().any(|x| two[i].physics.island_of(*x).iter().any(|y| left.contains(y)));
                assert!(!again, "round {rounds}: {ended:?} ended at {i}'s, and {left:?} didn't");
                // The other one hears how it is.
                two[1 - i].world.part_world_mut().expect("a part").are_certain(ended);
            }
        }
        assert!(rounds > 1, "it tests nothing: all of it was one player's turn at once");
    }

    /// What hangs below something is marked with it, so it doesn't end before that either, though the two don't touch. The one above ends without it. Red with only what touches looked at.
    #[test]
    fn what_hangs_on_a_guess_ends_with_it() {
        let me = TestKeys::new(5, 1).key(0);
        for (whose, ends) in [(&[BODY][..], &[][..]), (&[BOX], &[BOX]), (&[BODY, BOX], &[BODY, BOX])] {
            let mut r = two_boxes((16.3, 0.25), (18.3, 0.25));
            r.tell_others(me, 60);
            assert_eq!(r.physics.island_of(BODY), [BODY], "it tests nothing");
            let w = r.world.part_world_mut().expect("a part");
            assert!(w.reparent_for_test(BODY, Some(BOX)));
            let on = w.goes_by([BOX], Frame(20));
            w.mark_leaning([BODY, BOX].into(), Frame(20), &on);
            w.set_others(Some(Arc::new(Copies(None))));
            let ours: Vec<_> = whose.iter().map(|x| (Frame(28), *x, Frame(u64::MAX))).collect();
            let ended: BTreeSet<ObjectId> = r.end_guesses(&ours).into_iter().collect();
            assert_eq!(ended, ends.iter().copied().collect(), "{whose:?}");
        }
    }

    /// (Case 28, batch 455) Nobody counts as present where a player's body lies. They were in that place a moment ago, and it wakes from a copy of that time. It gets
    /// its minute, and their body isn't in what comes of it, wherever they are present by now: it goes on as it is. The box in the copy is. Of somebody who isn't about any more the body
    /// is none of those that go on as they are: whoever has left has none, so the minute goes on without it. Red with the body taken for a thing that lies there where nobody is.
    #[test]
    fn an_older_copy_of_a_place_has_nobody_s_body_who_is_about() {
        let me = TestKeys::new(5, 1).key(0);
        // Of this machine's own player also if they count as present nowhere.
        for (about, own) in [(true, false), (false, true), (false, false)] {
            let mut r = two_boxes((16.3, 0.25), (18.3, 0.25));
            let mut then = two_boxes((17.1, 0.25), (18.9, 0.25));
            for r in [&mut r, &mut then] {
                r.world.world_mut().insert(BODY, Player { owner: me, ..Player::default() }).expect("a player's");
            }
            if about {
                let far = Pos::ORIGIN.checked_add(Offset([2_000.0, 0.25, 16.3])).expect("in range");
                pe_world::test_util::stand_at(r.world.world_mut(), 1, &[(me, far)], Frame(5));
            }
            let cells: BTreeSet<CellKey> = [BODY, BOX].map(|x| cell_of(&then, x)).into();
            let copy = Arrival { replaces: true, ..given(&mut then, [BODY, BOX], &cells) };
            let (f, (now, image)) = (r.frame, r.save_state().expect("a state"));
            assert_eq!(now.presences().ranges().count(), usize::from(about), "it tests nothing");
            assert!(cells.iter().all(|c| now.presences().in_cell(c).next().is_none()), "it tests nothing");
            let as_now = super::super::stood::lies_elsewhere(
                &copy,
                (&now, groups_of(&image).expect("by group")),
                own.then_some(me),
            );
            assert_eq!(as_now.contains(&BODY), about || own);
            assert!(!as_now.contains(&BOX));
            let (none, fixed) = (BTreeSet::new(), &mut Default::default());
            let most = Duration::from_secs(1);
            let minute = r.stood_from((&copy, None), (&now, &image), f, most, (&none, as_now), fixed);
            let woken = minute.expect("it can be made").run().expect("it can be stepped");
            assert_eq!((woken.ids.contains(&BODY), woken.ids.contains(&BOX)), (false, true));
        }
    }

    /// (@chunks-reviewer) The same where the older copy only stands, since nobody comes. In the copy the body stood on the box, which still lies there: only its minute can say what became of the box, so it waits
    /// for that, also if the body is in the next cell by now, and if it is no body of anybody who is about but something that was carried off. If the two were apart, the box stands on without the body. Red with
    /// all that touched the body taken for gone with it, and with only a body looked for that is still there: nothing would ever bring the box back.
    #[test]
    fn what_somebody_who_is_about_leaned_on_isn_t_lost_with_an_older_copy() {
        let me = TestKeys::new(5, 1).key(0);
        for (now, touches, about) in
            [(16.3, true, true), (-12.3, true, true), (-12.3, true, false), (16.3, false, true), (-12.3, false, true)]
        {
            let what = format!("at {now}, it touched the box: {touches}, about: {about}");
            let mut r = two_boxes((now, 0.25), (18.3, 0.25));
            let on = if touches { (18.9, 0.75) } else { (16.9, 0.25) };
            let mut then = two_boxes(on, (18.9, 0.25));
            for r in [&mut r, &mut then] {
                r.world.world_mut().insert(BODY, Player { owner: me, ..Player::default() }).expect("a player's");
            }
            if about {
                let far = Pos::ORIGIN.checked_add(Offset([2_000.0, 0.25, 16.3])).expect("in range");
                pe_world::test_util::stand_at(r.world.world_mut(), 1, &[(me, far)], Frame(5));
            }
            let cells: BTreeSet<CellKey> = [BODY, BOX].map(|x| cell_of(&then, x)).into();
            assert_eq!(cells.contains(&cell_of(&r, BODY)), now > 0.0, "{what}: it tests nothing");
            let copy = Arrival { replaces: true, ..given(&mut then, [BODY, BOX], &cells) };
            let f = r.frame;
            r.keyframe(f);
            assert!(r.count_as_stated(f), "it is kept");
            let stands = r.standing(&copy, f, &|_| false);
            let has = stands.map(|a| (a.ids.contains(&BODY), a.ids.contains(&BOX)));
            assert_eq!(has, if touches { None } else { Some((false, true)) }, "{what}");
        }
    }

    /// (`_3`, `1341p2`; @chunks-reviewer, @world-chunks, @engine-architect) Somebody walks home, and is present in no small place while they do. So an older copy stands in where their body is. It leaves that out, whether it had it
    /// or not, and so the body stays where it is, also if it lay there already when an older copy began to be used. Whoever isn't about any more has none, and it goes. The box is as the copy has it each time. Red without the rule: the
    /// body was gone at everybody else's, and nothing settled any more.
    #[test]
    fn an_older_copy_that_stands_in_takes_nobody_s_body_away() {
        use pe_seams::Places;
        let them = TestKeys::new(5, 1).key(0);
        for (about, had, listed) in [
            (true, false, false),
            (true, false, true),
            (true, true, false),
            (true, true, true),
            (false, false, false),
            (false, false, true),
        ] {
            let what = format!("about: {about}, the copy had it: {had}, it lay in an older one: {listed}");
            let mut r = two_boxes((16.3, 0.25), (18.3, 0.25));
            let mut then = two_boxes((if had { 16.9 } else { -12.3 }, 0.25), (18.9, 0.25));
            for r in [&mut r, &mut then] {
                r.world.world_mut().insert(BODY, Player { owner: them, ..Player::default() }).expect("a player's");
                r.world.part_world_mut().expect("a part").hold_all(Frame(0));
            }
            assert_ne!(r.cells.arrivals.me(), Some(them), "it tests nothing: their own machine keeps it anyway");
            if about {
                let far = Pos::ORIGIN.checked_add(Offset([2_000.0, 0.25, 16.3])).expect("in range");
                pe_world::test_util::stand_at(r.world.world_mut(), 1, &[(them, far)], Frame(5));
            }
            let cell = cell_of(&then, BOX);
            assert_eq!((cell_of(&r, BODY), cell_of(&r, BOX)), (cell, cell), "{what}: it tests nothing");
            assert!(part(&r).presences().in_cell(&cell).next().is_none(), "{what}: it tests nothing");
            let named = if had { vec![BODY, BOX] } else { vec![BOX] };
            let copy = Arrival { replaces: true, ..given(&mut then, named, &[cell].into()) };
            assert_eq!(copy.ids.contains(&BODY), had, "{what}: it tests nothing");
            if listed {
                r.cells.older.insert(cell, [BODY, BOX].into());
            }
            let f = r.frame;
            r.keyframe(f);
            assert!(r.count_as_stated(f), "it is kept");
            let stands = r.stands(&(Box::new(copy) as pe_seams::Sealed), f, &|_| false).expect("it can stand in");
            r.put_in(stands).expect("it goes in");
            r.step(&[], false);
            assert_eq!(r.faults, 0, "{what}");
            let x = |x: ObjectId| lies(&r, x).map(|at| (at[0] * 10.0).round() / 10.0);
            assert_eq!((x(BODY), x(BOX)), (about.then_some(16.3), Some(18.9)), "{what}");
            assert_eq!(r.physics.has_body(BODY), about, "{what}");
        }
    }

    /// What lies there besides, and where: along, and above the ground.
    type More<'a> = &'a [(ObjectId, (f64, f64))];

    /// What an older copy that stands in goes into: two players, of whom the other one is far off, so nobody is present where the boxes lie. Each entry is stepped at its frame, up to `until`.
    fn nobody_near(
        (keys, about): (&TestKeys, bool),
        (other, more): (f64, More<'_>),
        acts: &[pe_seams::SignedEntry],
        until: u64,
    ) -> ReplicaImpl<PeWorld> {
        nobody_near_and((keys, about), (other, more), acts, until, |_| ())
    }

    /// The same with what `also` puts there from the start.
    fn nobody_near_and(
        who: (&TestKeys, bool),
        (other, more): (f64, More<'_>),
        acts: &[pe_seams::SignedEntry],
        until: u64,
        also: impl FnOnce(&mut World),
    ) -> ReplicaImpl<PeWorld> {
        left_alone(who, boxes_and((-12.3, 0.25), (other, 0.25), more, &[], also), acts, until)
    }

    /// `r` from its beginning on, as [`nobody_near`] says.
    fn left_alone(
        (keys, about): (&TestKeys, bool),
        mut r: ReplicaImpl<PeWorld>,
        acts: &[pe_seams::SignedEntry],
        until: u64,
    ) -> ReplicaImpl<PeWorld> {
        let w = r.world.part_world_mut().expect("a part");
        (0..2).for_each(|i| w.set_member(keys.key(i), pe_world::perm::EDITOR | pe_world::perm::ADMIN));
        w.hold_all(Frame(0));
        if about {
            let far = Pos::ORIGIN.checked_add(Offset([2_000.0, 0.25, 16.3])).expect("in range");
            pe_world::test_util::stand_at(w, 1, &[(keys.key(1), far)], Frame(5));
        }
        r.tell_others(keys.key(0), 60);
        for f in r.frame.0..until {
            r.step(&acts.iter().filter(|e| e.entry.stamp == Frame(f)).collect::<Vec<_>>(), true);
        }
        r
    }

    /// `copy` stands in, as of the present frame of `r`.
    fn stands_in(r: &mut ReplicaImpl<PeWorld>, copy: Arrival, what: &str) {
        use pe_seams::Places;
        let (f, faults) = (r.frame, r.faults);
        r.keyframe(f);
        assert!(r.count_as_stated(f), "{what}: it is kept");
        let stands = r.stands(&(Box::new(copy) as pe_seams::Sealed), f, &|_| false);
        r.put_in(stands.unwrap_or_else(|| panic!("{what}: it can't stand in"))).expect("it goes in");
        r.step(&[], false);
        assert_eq!(r.faults, faults, "{what}");
    }

    fn edit(keys: &TestKeys, f: u64, ops: Vec<pe_world::edit::Op>) -> pe_seams::SignedEntry {
        use pe_world::edit::{Actor, Transaction};
        let (inline, preconditions, blobs) = (vec![], vec![], vec![]);
        let t = Transaction { inline, actor: Actor::Person, label: None, preconditions, ops, blobs };
        let class = pe_seams::Class::Edit;
        pe_seams::test_util::EntryBuilder::new(keys, 0).next(class, Frame(f), t.encode().into())
    }

    /// (@engine-architect, @chunks-reviewer) An older copy stands in where nobody is present, as of a later frame than the one it was made of. In between somebody walked through, deleted a crate, moved another one and built something. All of
    /// that stays so, also where the place was still on its way, and everything else is as the copy has it. If the edit was let go meanwhile, as at once for whoever is alone, the copy goes in all the same, and
    /// what was deleted stays gone. Red with the copy taken as it is: the crate was back, and what was built was gone for good.
    #[test]
    fn what_was_done_since_an_older_copy_stays_done_as_it_stands_in() {
        use pe_world::edit::{Op, Row, Target};
        let keys = TestKeys::new(5, 2);
        let [gone, moved] = [2, 3].map(|n| ObjectId::from_u128((1 << 100) + n));
        let spot =
            |x: f64, z: f64| pe_sim::Transform::at(Pos::ORIGIN.checked_add(Offset([x, 0.25, z])).expect("in range"));
        let more = [(gone, (18.3, 14.3)), (moved, (20.3, 14.3))];
        let ops = vec![
            Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![Row::of(&spot(22.3, 14.3))] },
            Op::Delete { id: Target::Existing(gone) },
            Op::SetRow { id: Target::Existing(moved), row: Row::of(&spot(24.3, 14.3)) },
        ];
        let e = edit(&keys, 33, ops);
        for (about, coming, listed) in
            [(true, false, false), (true, false, true), (true, true, false), (false, false, false)]
        {
            let what = format!("somebody else is about: {about}, on its way: {coming}, in a list: {listed}");
            let mut then = nobody_near((&keys, about), (18.32, &more), &[], 31);
            let cell = cell_of(&then, BOX);
            let copy = Arrival { replaces: true, ..given(&mut then, [BOX, gone, moved], &[cell].into()) };
            let mut r = nobody_near((&keys, about), (18.3, &more), std::slice::from_ref(&e), 40);
            let made: Vec<ObjectId> = part(&r).store().objects().filter(|x| !part(&then).store().exists(*x)).collect();
            let [made] = made[..] else { panic!("{what}: it made {made:?}") };
            assert_eq!([made, moved, BOX].map(|x| cell_of(&r, x)), [cell; 3], "{what}: it tests nothing");
            assert!(!part(&r).store().exists(gone) && copy.ids.contains(&gone), "{what}: it tests nothing");
            assert_eq!(part(&r).has_let_go_since(copy.at), !about, "{what}: it tests nothing");
            assert!(part(&r).presences().in_cell(&cell).next().is_none(), "{what}: it tests nothing");
            if coming {
                let mut here = part(&r).here().clone();
                here.set(cell, Known { state: CellState::Coming, within: false });
                r.world.part_world_mut().expect("a part").set_here(here);
                assert!(!part(&r).here().has(&cell), "{what}: it tests nothing");
            }
            if listed {
                r.cells.older.insert(cell, [BOX, made, moved].into());
            }
            let round = |x: f64| (x * 100.0).round() / 100.0;
            let of = |r: &ReplicaImpl<PeWorld>, x: ObjectId| lies(r, x).map(|at| round(at[0]));
            let (had, theirs) = (of(&r, BOX), of(&then, BOX));
            assert_ne!(had, theirs, "{what}: it tests nothing");
            stands_in(&mut r, copy, &what);
            let x = |x: ObjectId| of(&r, x);
            assert_eq!([BOX, made, gone].map(x), [theirs, Some(22.3), None], "{what}: the box was at {had:?}");
            assert!(part(&r).deleted_since(gone, Frame(33)), "{what}: its mark is gone");
            assert!(!r.physics.has_body(gone), "{what}");
            // Of what was only changed nothing says so once the edit is let go: that is still open.
            if about {
                assert_eq!(x(moved), Some(24.3), "{what}");
            }
            let open = &part(&r).open().things;
            assert!(![BOX, made, moved].iter().any(|x| open.contains_key(x)), "{what}: {open:?}");
        }
    }

    /// (@chunks-reviewer) Two crates hang in one group, each in a place of its own, and one of these is missing here, with the crate in it. An older copy of it stands in. In between somebody made a third one in the group somewhere else, or
    /// their edit moved the missing one, which nobody could do here. Afterwards it is there as the copy has it, and the other one is where it was. So it is if nothing is missing and the crate lies otherwise here. Red with all that hangs below what an edit names taken out of the copy, and with
    /// what isn't here taken out: the place began without the crate, and nobody had it any more.
    #[test]
    fn what_an_edit_only_names_comes_with_an_older_copy_all_the_same() {
        use pe_world::edit::{Op, Row, Target};
        let keys = TestKeys::new(5, 2);
        let [group, missing, here] = [2, 3, 4].map(|n| ObjectId::from_u128((1 << 100) + n));
        let spot =
            |x: f64, z: f64| pe_sim::Transform::at(Pos::ORIGIN.checked_add(Offset([x, 0.25, z])).expect("in range"));
        // A mere group, as the domain's own is, and in it a crate at each of these.
        let puts = |w: &mut World, crates: &[(ObjectId, f64)]| {
            let k = keys.key(0);
            w.create(group, None, k, GENESIS).expect("made");
            w.insert(group, spot(0.0, 0.0)).expect("placed");
            for &(x, at) in crates {
                w.create(x, Some(group), k, GENESIS).expect("made");
                w.insert(x, pe_sim::Transform::at(Pos::ORIGIN.checked_add(Offset([at, 0.0, 14.3])).expect("in range")))
                    .expect("placed");
                w.insert(x, RigidBody { kind: body_kind::DYNAMIC, density: 500.0, ..RigidBody::DYNAMIC_DEFAULT })
                    .expect("a body");
                w.insert(x, Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() })
                    .expect("a shape");
            }
        };
        let makes = Op::Create {
            new: 0,
            parent: Target::Existing(group),
            index: None,
            rows: vec![Row::of(&spot(-18.3, 14.3))],
        };
        let moves = Op::SetRow { id: Target::Existing(missing), row: Row::of(&spot(52.3, 14.3)) };
        // The group is moved by two metres, and what hangs in it goes along.
        let carries = Op::SetRow { id: Target::Existing(group), row: Row::of(&spot(2.0, 0.0)) };
        for (what, op, is_missing) in [
            ("a third one is made", makes.clone(), true),
            ("the missing one is named", moves, true),
            ("a third one is made, and nothing is missing", makes, false),
            ("the group is moved", carries, true),
        ] {
            let e = edit(&keys, 33, vec![op]);
            let mut then =
                nobody_near_and((&keys, true), (22.3, &[]), &[], 31, |w| puts(w, &[(missing, 50.3), (here, 18.3)]));
            let cell = cell_of(&then, missing);
            assert_ne!(cell, cell_of(&then, here), "{what}: it tests nothing");
            let copy = Arrival { replaces: true, ..given(&mut then, [missing], &[cell].into()) };
            assert!(copy.ids.contains(&missing) && !copy.ids.contains(&here), "{what}: it tests nothing");
            // If it is here, it lies otherwise than in the copy.
            let its = if is_missing { vec![(here, 18.3)] } else { vec![(missing, 50.4), (here, 18.3)] };
            let mut r = nobody_near_and((&keys, true), (22.3, &[]), &[], 31, |w| puts(w, &its));
            if is_missing {
                let w = r.world.part_world_mut().expect("a part");
                let mut map = w.here().clone();
                map.forget(cell, false);
                w.set_here(map);
            }
            for f in 31..40 {
                let acts: Vec<_> = [&e].into_iter().filter(|e| e.entry.stamp == Frame(f)).collect();
                r.step(&acts, true);
            }
            assert_eq!([part(&r).here().has(&cell), part(&r).store().exists(missing)], [!is_missing; 2], "{what}");
            let named: BTreeSet<_> = part(&r).edits_from(copy.at).flat_map(|e| e.wrote()).copied().collect();
            assert!(named.contains(&group) || named.contains(&missing), "{what}: it tests nothing: {named:?}");
            let had = [missing, here].map(|x| lies(&r, x));
            assert_ne!(had[0], lies(&then, missing), "{what}: it tests nothing");
            stands_in(&mut r, copy, what);
            assert_eq!(lies(&r, missing), lies(&then, missing), "{what}: as the copy has it");
            let is_at = |r: &ReplicaImpl<PeWorld>, x| part(r).store().world_transform(x).expect("it is there").pos;
            let by = (is_at(&r, group) - is_at(&then, group)).0[0];
            assert_eq!(by.abs() > 1.0, what == "the group is moved", "{what}: it tests nothing: {by}");
            let its = is_at(&r, missing);
            assert!(((its - is_at(&then, missing)).0[0] - by).abs() < 1e-9, "{what}: it is at {its:?}");
            let body = r.physics.pose(missing).expect("a body").position;
            let off = (its - r.origin).0;
            assert!((0..3).all(|i| (body[i] - off[i]).abs() < 1e-3), "{what}: its body is at {body:?}, not at {off:?}");
            assert!(part(&r).here().has(&cell_of(&r, missing)), "{what}: in a place that is here");
            assert_eq!(part(&r).store().parent(missing), Some(group), "{what}");
            assert_eq!((lies(&r, here), part(&r).store().exists(group)), (had[1], true), "{what}: the other one");
            assert!(!part(&r).open().things.contains_key(&missing), "{what}: no guess");
        }
    }

    /// (@engine-architect, @chunks-reviewer) Somebody who walks through throws a crate into a place where nobody is present, and an older copy that doesn't have it stands in there, at everybody's. The crate stays, whether it lay there already as the
    /// older one began to be used or not, and is no guess: nobody could ever end that, and nothing would settle any more. So it is if it touches something that the copy has. If the copy knows it as
    /// deleted, it goes. Red with only what isn't in the list kept: then it was gone for everybody. And red with a guess made of the two that touch.
    #[test]
    fn what_was_thrown_in_stays_as_an_older_copy_stands_in() {
        use pe_world::edit::{Op, Target};
        let keys = TestKeys::new(5, 2);
        let thrown = ObjectId::from_u128((1 << 100) + 2);
        // After so many steps both have long come to rest.
        const REST: u64 = 150;
        for (listed, touches, deleted) in [
            (false, false, false),
            (true, false, false),
            (true, true, false),
            (false, false, true),
            (true, false, true),
        ] {
            let what =
                format!("in a list: {listed}, it touches the box: {touches}, the copy knows it as deleted: {deleted}");
            // A little beside where the box lies else: something of the course ends there, and pushes it aside in time.
            let at = if touches { (19.05, 16.3) } else { (22.3, 14.3) };
            // Where it came from, or in the place itself if it was deleted there.
            let from = if deleted { at } else { (-14.3, 14.3) };
            let e = edit(&keys, 33, vec![Op::Delete { id: Target::Existing(thrown) }]);
            let acts = if deleted { std::slice::from_ref(&e) } else { &[] };
            // In the copy the box lies where a part of the other one is here.
            let its = if touches { 18.7 } else { 18.3 };
            // If the two touch, somebody was there until both had come to rest. What still moved as time stopped finds by itself what it meets, and then nothing would be tested.
            let boxes = |other: f64, more: &[(ObjectId, (f64, f64))], acts: &[pe_seams::SignedEntry], until: u64| {
                if !touches {
                    return nobody_near((&keys, true), (other, more), acts, until);
                }
                let mut by = pe_seams::test_util::EntryBuilder::new(&keys, 1);
                let mut present = |x: f64, f: u64, jumps: bool| {
                    let at = Pos::ORIGIN.checked_add(Offset([x, 0.25, 16.3])).expect("in range");
                    let centres = pe_seams::presence::Centres::of(at, pe_seams::presence::ORDINARY).expect("a place");
                    let stands = pe_world::Input::Present { centres, jumps, angle: None };
                    by.next(pe_seams::Class::Input, Frame(f), stands.encode().into())
                };
                let (comes, leaves) = (present(18.3, 0, false), present(2_000.0, REST, true));
                let r = boxes_for(REST, (-12.3, 0.25), (other, 0.25), more, &[comes], |_| ());
                left_alone((&keys, false), r, &[leaves], REST - 30 + until)
            };
            let mut then = boxes(its, &[(thrown, from)], acts, 36);
            let cell = cell_of(&then, BOX);
            let named: Vec<ObjectId> = if deleted { vec![BOX, thrown] } else { vec![BOX] };
            let copy = Arrival { replaces: true, ..given(&mut then, named, &[cell].into()) };
            assert_eq!(copy.ids.contains(&thrown), deleted, "{what}: it tests nothing");
            assert!(!copy.world.store().exists(thrown), "{what}: it tests nothing");
            let mut r = boxes(if touches { 18.55 } else { 18.3 }, &[(thrown, at)], &[], 40);
            assert_eq!([thrown, BOX].map(|x| cell_of(&r, x)), [cell; 2], "{what}: it tests nothing");
            if touches {
                assert_eq!(r.physics.island_of(thrown).len(), 2, "{what}: it tests nothing");
                assert!(!part(&r).same_object(&copy.world, BOX), "{what}: it tests nothing");
                let nobody = |r: &ReplicaImpl<PeWorld>| part(r).presences().in_cell(&cell).next().is_none();
                assert!(nobody(&r) && nobody(&then), "{what}: they have left");
                let (is, theirs) = (lies(&r, thrown).expect("it is there"), lies(&then, BOX).expect("it is there"));
                let within = (is[0] - theirs[0]).abs() < 0.45 && (is[2] - theirs[2]).abs() < 0.45;
                let moves = |r: &ReplicaImpl<PeWorld>, x| r.physics.has_body(x) && r.physics.stands(x);
                assert!(![thrown, BOX].iter().any(|x| moves(&r, *x) || moves(&then, *x)), "{what}: they still moved");
                assert!(within, "{what}: {is:?} and {theirs:?} don't lie in each other: it tests nothing");
            }
            if listed {
                r.cells.older.insert(cell, [BOX, thrown].into());
            }
            let had = lies(&r, thrown).expect("it is there");
            stands_in(&mut r, copy, &what);
            assert_eq!(part(&r).store().exists(thrown), !deleted, "{what}");
            assert_eq!(r.physics.has_body(thrown), !deleted, "{what}");
            if let Some(is) = lies(&r, thrown) {
                // The two are pushed apart if they lie in each other.
                let by = if touches { 0.3 } else { 0.01 };
                assert!((0..3).all(|i| (is[i] - had[i]).abs() < by), "{what}: it was at {had:?} and is at {is:?}");
            }
            let open = &part(&r).open().things;
            assert!(![BOX, thrown].iter().any(|x| open.contains_key(x)), "{what}: {open:?}");
        }
    }

    /// (Case 44, @provenance-eng) The floor lies in a place that is to be fetched, which is much larger than the one that a player's body stands in. They stand on it as before until it
    /// has come, for a second here, and so does what else lies there. Where everybody holds the whole domain nothing need be a guess once it has. Red with the floor taken out with all in its
    /// place: a player who came back was 100 m below it when the return had gone in. Red too with it taken out and put back, then or as it comes, alone or
    /// with a place that is here already: the two that stand on it stay guesses. Red with it taken out because the small world has it as well, though nothing on it goes in from there (case 44: 143 fixed things went so, and both players fell).
    #[test]
    fn nobody_falls_while_the_floor_is_on_its_way() {
        let all = [(true, false), (true, true), (false, false), (false, true)];
        for (holds, replaces, alone) in all.into_iter().flat_map(|(h, r)| [(h, r, false), (h, r, true)]) {
            let what =
                format!("holds {holds}, takes the place of something {replaces}, and alone in the small world {alone}");
            let apart = || {
                let mut r = two_boxes((16.3, 0.25), (-12.3, 0.25));
                if holds {
                    r.world.part_world_mut().expect("a part").hold_all(Frame(0));
                }
                r
            };
            let (mut r, mut small, mut giver) = (apart(), apart(), apart());
            let floor = pe_world::preset::find(part(&r), pe_world::preset::plane_names::FLOOR).expect("the floor");
            let fetch: BTreeSet<CellKey> = [cell_of(&r, floor)].into();
            let all = part(&r).here().all_from().expect("a part");
            assert!(fetch.iter().all(|c| c.level < all), "it tests nothing: {fetch:?} is here in any world");
            let there: BTreeSet<CellKey> = [cell_of(&r, BOX)].into();
            assert!(!there.contains(&cell_of(&r, BODY)) && there.is_disjoint(&fetch));
            let stood = [BODY, BOX].map(|x| lies(&r, x).expect("it is there")[1]);
            // What stands on it brings it along, and so it comes back with that. In the game it was also there with nothing on it that went in, since all of that had yet to come too.
            let (named, there) = if alone { (floor, BTreeSet::new()) } else { (BOX, there) };
            let ids = given(&mut small, [named], &there).ids;
            assert_eq!([floor, BOX, BODY].map(|x| ids.contains(&x)), [true, !alone, false], "{what}");
            put(&mut r, &mut small, named, &there, &fetch);
            assert!(r.physics.has_body(floor), "{what}: the floor went with its place");
            assert!(part(&r).open().things.contains_key(&floor), "how the floor is, is a guess");
            for _ in 0..60 {
                r.step(&[], false);
                giver.step(&[], false);
            }
            for (x, was) in [BODY, BOX].into_iter().zip(stood) {
                let now = lies(&r, x).expect("it is there")[1];
                assert!((now - was).abs() < 0.01, "{what}: {x:?} was at {was} and is at {now}");
            }
            let named = part(&giver).things_in(&fetch.iter().map(|c| (*c, false)).collect::<Vec<_>>());
            let came = Arrival { replaces, ..given(&mut giver, named, &fetch) };
            let before = part(&r).open().things.clone();
            r.put_arrival(&came).expect("it goes in");
            r.world.part_world_mut().expect("a part").follow_open();
            let open = &part(&r).open().things;
            assert!(!open.contains_key(&floor), "{what}: it has come: {open:?}, before: {before:?}");
            for _ in 0..10 {
                r.step(&[], false);
            }
            // What touched it while it was one still is. In the game the players' statements end that, and not before nothing that it touches is a guess any more ([`ReplicaImpl::end_guesses`]).
            let (now, me) = (r.frame, TestKeys::new(5, 1).key(0));
            r.tell_others(me, 60);
            let left: Vec<_> = part(&r).open().things.keys().map(|x| (now, *x, Frame(u64::MAX))).collect();
            r.end_guesses(&left);
            r.guesses_end(now);
            let open = &part(&r).open().things;
            assert!(!open.contains_key(&floor) && (!holds || open.is_empty()), "{what}: {open:?}, before: {before:?}");
            assert!([BODY, BOX].iter().all(|x| lies(&r, *x).is_some()));
        }
    }

    /// (@chunks-reviewer, case 44) In the small world the box is still a guess, in a place that is to be fetched. Here it lies somewhere else for certain: it stays there, for whoever gives that place doesn't
    /// name it, and nobody would ever name the other one. The same if somebody's body stands on it there: that one stays as it is here too, a guess where its own place is fetched. And a floor that is
    /// one there holds up whoever stands on it. Red with it taken from where it lies, with the body bringing it along, with the floor gone until its place has come, and with it
    /// cleared from a place that was worked out.
    #[test]
    fn what_is_still_a_guess_in_a_fetched_place_stays_as_it_is_here() {
        for carries in [false, true] {
            let mut r = two_boxes((16.3, 0.25), (-12.3, 0.25));
            let mut small = two_boxes((16.3, 0.75), (16.3, 0.25));
            if carries {
                let player = |r: &mut ReplicaImpl<PeWorld>| {
                    let me = TestKeys::new(5, 1).key(0);
                    r.world.world_mut().insert(BODY, Player { owner: me, ..Player::default() }).expect("a player's");
                };
                [&mut r, &mut small].into_iter().for_each(player);
            }
            let fetch: BTreeSet<CellKey> = [BODY, BOX].map(|x| cell_of(&small, x)).into();
            assert!(!fetch.contains(&cell_of(&r, BOX)), "it tests nothing");
            let lay = [BODY, BOX].map(|x| lies(&r, x));
            small.world.part_world_mut().expect("a part").mark_open([BOX], Frame(20));
            put(&mut r, &mut small, if carries { BODY } else { BOX }, &BTreeSet::new(), &fetch);
            assert_eq!(lies(&r, BOX), lay[1], "carries {carries}");
            assert!(!part(&r).open().things.contains_key(&BOX), "carries {carries}: {:?}", part(&r).open().things);
            assert!(!carries || lies(&r, BODY) == lay[0], "{:?}", lies(&r, BODY));
        }

        // Where the box lies here was worked out, and that says it isn't there: it could neither stay nor come, so the return is held up.
        let mut r = two_boxes((16.3, 0.25), (-12.3, 0.25));
        let mut small = two_boxes((16.3, 0.75), (16.3, 0.25));
        let fetch: BTreeSet<CellKey> = [cell_of(&small, BOX)].into();
        small.world.part_world_mut().expect("a part").mark_open([BOX], Frame(20));
        let arrival = Arrival { replaces: true, ..given(&mut small, [BOX], &[cell_of(&r, BOX)].into()) };
        let (absent, nobodys, since) = Default::default();
        let worked = Worked { arrival, absent, nobodys, since };
        let got = put_worked(&mut r, &worked, part(&small), (&fetch, &BTreeSet::new()), &BTreeSet::new());
        assert_eq!(got, Err(NotIn::Guesses([(BOX, cell_of(&r, BOX))].into())));

        let apart = || two_boxes((16.3, 0.25), (-12.3, 0.25));
        let (mut r, mut small) = (apart(), apart());
        let floor = pe_world::preset::find(part(&r), pe_world::preset::plane_names::FLOOR).expect("the floor");
        let (fetch, there) = ([cell_of(&r, floor)].into(), [cell_of(&r, BOX)].into());
        small.world.part_world_mut().expect("a part").mark_open([floor], Frame(20));
        let stood = [BODY, BOX].map(|x| lies(&r, x).expect("it is there")[1]);
        put(&mut r, &mut small, BOX, &there, &fetch);
        for _ in 0..60 {
            r.step(&[], false);
        }
        for (x, was) in [BODY, BOX].into_iter().zip(stood) {
            let now = lies(&r, x).expect("it is there")[1];
            assert!((now - was).abs() < 0.01, "{x:?} was at {was} and is at {now}");
        }
    }

    /// (@engine-architect) The group that the floor and much else hangs in lies in a place that is to be fetched. What hangs in it lies elsewhere, in
    /// places that are here and that nobody worked out: it is no guess afterwards, nor once the group has come. Red with it left one, for
    /// nobody else has these places, and so nothing ever settles.
    #[test]
    fn what_hangs_in_a_group_on_its_way_stays_certain() {
        // Where the group isn't: their cells are up to 32 m wide.
        let apart = || two_boxes((-12.3, 0.75), (-12.3, 0.25));
        let (mut r, mut small, mut giver) = (apart(), apart(), apart());
        let group = pe_world::preset::find(part(&r), pe_world::preset::plane_names::ROOT).expect("the group");
        let fetch: BTreeSet<CellKey> = [cell_of(&r, group)].into();
        let places = part(&r).places();
        let hang: Vec<ObjectId> = part(&r).with_all_below([group]).into_iter().filter(|x| *x != group).collect();
        let elsewhere: Vec<ObjectId> =
            hang.iter().copied().filter(|x| places.cell(*x).is_some_and(|c| !fetch.contains(&c))).collect();
        assert!(elsewhere.len() > 1, "{hang:?}");
        let there: BTreeSet<CellKey> = [BODY, BOX].map(|x| cell_of(&r, x)).into();
        assert!(there.is_disjoint(&fetch));
        put(&mut r, &mut small, BODY, &there, &fetch);
        assert!([BODY, BOX].iter().all(|x| lies(&r, *x).is_some()));
        let open = |r: &ReplicaImpl<PeWorld>| part(r).open().things.keys().copied().collect::<BTreeSet<_>>();
        let guesses = open(&r);
        assert!(elsewhere.iter().chain([&BODY, &BOX]).all(|x| !guesses.contains(x)), "{guesses:?}");
        assert!(part(&r).open().cells.keys().all(|c| fetch.contains(c)), "{:?}", part(&r).open().cells);
        let lies = part(&giver).things_in(&fetch.iter().map(|c| (*c, false)).collect::<Vec<_>>());
        let came = given(&mut giver, lies, &fetch);
        r.put_arrival(&came).expect("it goes in");
        r.world.part_world_mut().expect("a part").follow_open();
        assert_eq!(open(&r), BTreeSet::new());
        assert!(part(&r).open().cells.is_empty(), "{:?}", part(&r).open().cells);
    }

    /// Somebody comes back, and the others have a place right that is so large that every world has it. It stays as it is here, a guess, until they have
    /// said how it is; what was worked out is in, and is no guess. Red with a return refused that such a place is among: it was tried again for as long
    /// as the game went on, and whoever came back stated nothing any more.
    #[test]
    fn one_of_the_largest_places_is_a_guess_until_the_others_have_said_how_it_is() {
        let apart = || two_boxes((16.3, 0.75), (-12.3, 0.25));
        let (mut r, mut small, mut giver) = (apart(), two_boxes((16.3, 0.75), (-12.8, 0.25)), apart());
        let from = part(&r).here().all_from().expect("a part");
        let large = part(&r).store().get::<pe_sim::Transform>(BODY).expect("a place").pos;
        let large = Pos::ORIGIN.checked_add(Offset(large)).expect("in range").cell(from).expect("a cell");
        let there = cell_of(&small, BOX);
        put(&mut r, &mut small, BOX, &[there].into(), &[large].into());
        let w = part(&r);
        assert_eq!(w.open().cells.keys().copied().collect::<Vec<_>>(), [large]);
        assert!(w.open().things.is_empty(), "{:?}", w.open().things);
        assert_eq!(lies(&r, BOX), lies(&small, BOX), "what was worked out is in");
        let came = given(&mut giver, [], &[large].into());
        r.put_arrival(&came).expect("it goes in");
        r.world.part_world_mut().expect("a part").follow_open();
        assert!(part(&r).open().cells.is_empty(), "{:?}", part(&r).open().cells);
        assert!(lies(&r, BODY).is_some() && lies(&r, BOX) == lies(&small, BOX));
    }

    /// (@engine-architect) The same without a return: the place with the group in it is replaced while everybody plays, as after an action that came
    /// late. If the group comes back where it was, nothing that hangs in it is a guess. If it was moved, that is elsewhere now, and is one.
    /// Red with all of it left a guess.
    #[test]
    fn what_hangs_in_a_group_that_comes_back_as_it_was_is_no_guess() {
        for moved in [0.0, 0.25] {
            // Where the group isn't: their cells are up to 32 m wide.
            let apart = || two_boxes((-12.3, 0.75), (-12.3, 0.25));
            let (mut r, mut giver) = (apart(), apart());
            let group = pe_world::preset::find(part(&r), pe_world::preset::plane_names::ROOT).expect("the group");
            let cells: BTreeSet<CellKey> = [cell_of(&r, group)].into();
            let places = part(&r).places();
            let elsewhere = |x: &ObjectId| places.cell(*x).is_some_and(|c| !cells.contains(&c));
            let hang: Vec<ObjectId> = part(&r).with_all_below([group]).into_iter().filter(elsewhere).collect();
            if moved > 0.0 {
                let w = giver.world.world_mut();
                let mut at = *w.store().get::<pe_sim::Transform>(group).expect("its place");
                at.pos[0] += moved;
                w.insert(group, at).expect("moved");
            }
            let lies = part(&giver).things_in(&cells.iter().map(|c| (*c, false)).collect::<Vec<_>>());
            let came = Arrival { replaces: true, ..given(&mut giver, lies, &cells) };
            r.put_arrival(&came).expect("it goes in");
            let guesses: Vec<ObjectId> =
                hang.iter().copied().filter(|x| part(&r).open().things.contains_key(x)).collect();
            assert!(hang.len() > 1);
            assert_eq!(guesses, if moved > 0.0 { hang } else { Vec::new() }, "moved by {moved}");
        }
    }

    /// Two who both had a place that something came to from a disputed one have another hash until both have worked that out. Somebody who had none of
    /// these places has none, and so isn't held up. Red with the hash made for everybody, and with only the disputed places looked at.
    #[test]
    fn only_those_who_had_a_place_that_was_reached_count_it() {
        let who = [1, 2, 3].map(|n| MemberKey([n; 32]));
        let mut all = Presences::default();
        all.set_reach(Reach::Cells(1), [], Frame(0));
        let at = |x: f64| Pos::ORIGIN.checked_add(pe_seams::Offset([x, 1.0, 1.0])).expect("in range");
        for (m, x) in who.iter().zip([10.0, 80.0, 5_000.0]) {
            all.sign(*m, Centres::of(at(x), ORDINARY).expect("a place"), false, Frame(1), 60).expect("the first");
        }
        let cell = |x: i128| CellKey { level: ORDINARY, c: [x, 0, 0] };
        // The first has -1 to 1, the second 1 to 3.
        let group = |disputed: i128, reached: i128| Reached {
            disputed: [cell(disputed)].into(),
            reached: [cell(reached)].into(),
        };
        let of = |me: usize, all_of: &[Reached]| {
            let f = folds(&who[me], &all, all_of);
            [0, 1, 2].map(|m| f.get(&who[m]).copied())
        };
        let (own, over) = (group(-1, 0), group(0, 1));
        assert_eq!(of(0, std::slice::from_ref(&own)), [None; 3], "in places of one of them alone");
        let both = [over.clone(), own.clone()];
        assert!(of(0, &both)[1].is_some() && of(0, &both)[2].is_none());
        assert_eq!(of(0, &both)[1], of(1, std::slice::from_ref(&over))[0]);
        // What stayed where it was is named to nobody, so it doesn't count.
        let stayed = Reached { disputed: [cell(1)].into(), reached: BTreeSet::new() };
        assert_eq!(of(0, &both)[1], of(1, &[over.clone(), stayed])[0]);
        assert_ne!(of(0, &both)[1], of(1, &[over, group(2, 1)])[0], "one more reached it there");
    }
}
