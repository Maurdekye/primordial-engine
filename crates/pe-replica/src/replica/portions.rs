//! (Regions, step 2; replica.md 6.4) A world that comes in portions ([`Replica::take_portion`]): the live line starts at the
//! signed frame with the first, and each later one is stepped up from there beside it, with all that came before, and takes its
//! place. The last is the whole world, imported from all of the records as any joiner's, its root the signed one.
//!
//! **Until then nothing here is vouched for** (`part_from`): no frame from the signed one on is signed, settled or given to
//! anybody. So whatever is wrong while something is missing, a box that fell through a floor that isn't here yet or a script
//! that found nothing, is gone with the last portion, and nobody else has heard of it.
//!
//! **Each portion is put together anew from every record that came** (`make`), beside the driver's thread. That goes over what
//! is here, never over the live world, and as each is at least as much as all before it (pe-diverge's rule) it adds up to
//! twice the whole. Its physics are kept from one to the next.

use std::sync::Mutex;

use pe_physics::{GroupedImage, PartError, RegistrySnapshot};
use pe_seams::{Portion, PortionState, Record, Trie};

use super::by_group::groups_of;
use super::*;

/// How often a portion that was right is tried again where its job ended without its swap.
const TRIES: u32 = 3;

/// What has come of a world so far.
#[derive(Default)]
pub(super) struct Come {
    records: Vec<Record>,
    blobs: BTreeMap<Hash, Bytes>,
    /// The physics of its bodies, and what came of them and isn't in there yet: it leans on more.
    image: Option<GroupedImage>,
    parts: Vec<Bytes>,
    /// Bodies asked for that no record names: one may have none after all.
    asked: BTreeSet<ObjectId>,
    /// Nothing is missing any more.
    whole: bool,
}

/// A portion put together: the world at its frame, stepped from as a history fetch's image is.
#[derive(Clone)]
pub(super) struct Base<S> {
    pub(super) world: S,
    pub(super) key: Arc<Keyframe>,
    /// Of this world as it is: the signed one only of the whole.
    pub(super) root: Hash,
    /// What others told goes on coming in from there on, others are told, and it is written down if it was
    /// ([`super::joined`]). With what waits in it where only somebody else has the place ([`super::telling::LeftAt`]).
    pub(super) goes_on: Option<Arc<BTreeSet<ObjectId>>>,
}

/// What came of putting one together.
pub(super) enum Made<S> {
    /// It rests on more.
    Needs {
        come: Come,
        objects: Vec<ObjectId>,
        bodies: Vec<ObjectId>,
    },
    /// `handed`: the physics world to start with, for the first.
    Ready {
        come: Come,
        base: Base<S>,
        handed: Option<Box<Handed>>,
    },
    Refused(ImportError),
}

pub(super) type MadeCell<S> = Mutex<Option<Made<S>>>;

/// One to be stepped up to the present, or that is.
struct Stepping<S> {
    base: Base<S>,
    whole: bool,
    tries: u32,
}

/// The world that is coming.
pub(super) struct Portions<S> {
    cut: Cut,
    target: Hash,
    /// `None` while a thread has it.
    come: Option<Come>,
    making: Option<Arc<MadeCell<S>>>,
    needs: Option<(Vec<ObjectId>, Vec<ObjectId>)>,
    stepping: Option<Stepping<S>>,
    refused: Option<ImportError>,
    /// The live world stands on it.
    started: bool,
}

/// What is put together: all that came of the world at `cut`, whose root is `target`. `first`: the live world is to start with
/// it.
pub(super) struct Work {
    cut: Cut,
    target: Hash,
    come: Come,
    first: bool,
}

/// Puts a portion together with all that came before, beside the driver's thread.
pub(super) fn start_make<W: WorldModel + Clone + 'static>(r: &ReplicaImpl<W>, work: Work, cell: Arc<MadeCell<W::Saved>>)
where
    W::Saved: 'static,
{
    let (world, config, rate, logs) = (r.world.clone(), r.config.clone(), r.rate, r.logs_on());
    let registry = r.physics.registry_snapshot();
    aside(r, "portion", move || {
        let made = make(world, (config, rate, &registry, logs), work).unwrap_or_else(Made::Refused);
        *cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(made);
    });
}

fn make<W: WorldModel>(
    mut world: W,
    (config, rate, registry, logs): (ReplicaConfig, SimRate, &RegistrySnapshot, (bool, bool)),
    Work { cut, target, mut come, first }: Work,
) -> Result<Made<W::Saved>, ImportError> {
    let g = cut.at.frame;
    let mut import = CutImport {
        cut,
        target_root: target,
        records: come.records.clone(),
        blobs: come.blobs.values().cloned().collect(),
        absent: Vec::new(),
        physics: None,
    };
    let part = match world.import_part(&import)? {
        Ok(part) => part,
        Err(objects) => return Ok(Made::Needs { come, objects, bodies: Vec::new() }),
    };
    world.restore(&part);
    let settings = world.settings();
    if settings.rate != rate {
        return Err(ImportError::RateMismatch { world: settings.rate, mine: rate });
    }
    let physics_of = physics_config(config.physics, &settings, rate).map_err(|_| ImportError::PhysicsCheck)?;
    let mut image = match come.image.take() {
        Some(image) => image,
        None => {
            let mut empty = PhysicsWorld::new(physics_of).map_err(|_| ImportError::PhysicsCheck)?;
            empty.save_grouped(None).map_err(|_| ImportError::PhysicsCheck)?.0
        }
    };
    let mut bodies = BTreeSet::new();
    // A part may lean on one that comes after it.
    loop {
        let (before, mut waits) = (come.parts.len(), Vec::new());
        bodies.clear();
        for part in std::mem::take(&mut come.parts) {
            match image.with_part(&part) {
                Ok(with) => image = with,
                Err(PartError::NotClosed(ids)) => {
                    bodies.extend(ids);
                    waits.push(part);
                }
                Err(PartError::Bad(_)) => return Err(ImportError::PhysicsCheck),
            }
        }
        come.parts = waits;
        if come.parts.is_empty() || come.parts.len() == before {
            break;
        }
    }
    let physics = PhysicsPart::from(&image.physics_tree().ok_or(ImportError::PhysicsCheck)?);
    bodies.extend(world.bodies_to_come(&physics)?);
    // One in a group whose hash is in a record that isn't here.
    let has = |id: ObjectId| image.group_of(id).is_some() || Trie::get(physics.statics.as_ref(), id).is_some();
    bodies.extend(world.physical().into_iter().filter(|id| !has(*id)).filter(|id| come.asked.insert(*id)));
    // And the other way round: all of a group is here with what it leans on, or none. A body without its object would go in
    // the first step, and whatever lies on it would fall.
    let mut groups = BTreeSet::new();
    physics.groups.iter().for_each(|t| t.ids(&mut groups));
    let members = groups
        .iter()
        .filter_map(|id| image.group_of(*id))
        .flat_map(|g| g.group().objects.iter().chain(&g.group().statics).copied());
    let objects: BTreeSet<ObjectId> = members.filter(|id| !world.exists(*id)).collect();
    if !objects.is_empty() || !bodies.is_empty() {
        come.image = Some(image);
        let (objects, bodies) = (objects.into_iter().collect(), bodies.into_iter().collect());
        return Ok(Made::Needs { come, objects, bodies });
    }
    if come.whole {
        import.physics =
            Some(PhysicsImage { domain: world.domain(), frame: g, global: physics.global, bytes: Bytes::new() });
        let whole = world.import(&world.empty(), &import)?;
        world.restore(&whole);
    }
    let key = Arc::new(Keyframe::Grouped(image));
    let physics =
        PhysicsWorld::from_keyframe_with(physics_of, &key, registry).map_err(|_| ImportError::PhysicsCheck)?;
    come.image = groups_of(&key).cloned();
    let mut r = ReplicaImpl::over(world, config, physics);
    r.frame = g;
    let root = r.take_root_at(g).ok_or(ImportError::PhysicsCheck)?;
    if come.whole && root != target {
        return Err(ImportError::RootMismatch { got: root });
    }
    let base = Base { world: r.world.save(), key, root, goes_on: None };
    let handed = match first {
        true => {
            r.handed_logs = logs;
            Some(Box::new(r.hand_over(root).ok_or(ImportError::PhysicsCheck)?))
        }
        false => None,
    };
    Ok(Made::Ready { come, base, handed })
}

/// The seed of a portion's job: a copy at its frame, which steps up to the present as a history fetch's does.
pub(super) fn seed_of<W: WorldModel + Clone + 'static>(
    r: &ReplicaImpl<W>,
    g: Frame,
    base: Base<W::Saved>,
    cell: Arc<HistoryCell<W::Saved>>,
) -> Option<crate::rerun::Seed>
where
    W::Saved: 'static,
{
    let runner = r.copy_runner()?;
    let (mut world, config, rate, from) = (r.world.clone(), r.config.clone(), r.rate, r.notes_from);
    let registry = r.physics.registry_snapshot();
    let every = u64::from(rate.hz()).max(1);
    let goes_on = base.goes_on.clone();
    let goes_on =
        goes_on.map(|left| (r.cells.arrivals.clone(), r.telling.for_another_base((g, left)), r.diary.is_some()));
    Some(Box::new(move |cancel| {
        world.restore(&base.world);
        let settings = physics_config(config.physics, &world.settings(), rate).ok()?;
        let physics = PhysicsWorld::from_keyframe_with(settings, &base.key, &registry).ok()?;
        let mut copy = ReplicaImpl::over(world, config, physics);
        copy.frame = g;
        // As it was made: what steps from here has the very state that was checked.
        if copy.take_root_at(g)? != base.root {
            return None;
        }
        let goes_on = goes_on.map(|(arrivals, telling, notes)| {
            let came = arrivals.came_before(g);
            (copy.cells.arrivals, copy.telling) = (arrivals, telling);
            copy.looks_first();
            (came, notes)
        });
        let mut copy = history_ready(copy, g, base.root, &cell, runner, cancel)?;
        if let Some((came, notes)) = goes_on {
            copy.vector = std::mem::take(&mut copy.vector).with_came(came);
            if notes {
                copy.take_notes(true);
            }
        }
        let copy = crate::offloop::OffLoop::of_replica(copy).with_records_from(from);
        Some(Box::new(crate::rerun::RerunJob::new(copy, every, RERUN_STATES)) as Box<dyn Job>)
    }))
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// [`Replica::take_portion`].
    pub(super) fn portion_in(&mut self, p: Portion) {
        let same = |q: &Portions<W::Saved>| q.target == p.target_root && q.cut.at == p.cut.at;
        // Two givers may well give the same frame: what the first one gave, or was refused for, says nothing of the second.
        if p.starts || !self.portions.as_ref().is_some_and(same) {
            self.portions = Some(Portions {
                cut: p.cut,
                target: p.target_root,
                come: Some(Come::default()),
                making: None,
                needs: None,
                stepping: None,
                refused: None,
                started: false,
            });
        }
        let Some(q) = self.portions.as_mut() else { return };
        // It has no room: the driver gives none then ([`PortionState`]).
        let Some(mut come) = (if q.stepping.is_none() { q.come.take() } else { None }) else {
            self.faults += 1;
            return;
        };
        come.records.extend(p.records);
        come.blobs.extend(p.blobs.into_iter().map(|b| (Hash::plain(&b), b)));
        come.parts.extend(p.bodies);
        come.whole = p.missing.is_empty();
        (q.needs, q.refused) = (None, None);
        let cell = Arc::new(MadeCell::default());
        q.making = Some(cell.clone());
        let (cut, target, first) = (q.cut.clone(), q.target, !q.started);
        let Some(aside) = self.aside else { return };
        (aside.portion)(self, Work { cut, target, come, first }, cell);
    }

    /// [`Replica::portion`].
    pub(super) fn portion_now(&mut self, source: &dyn EntrySource) -> PortionState {
        let Some(q) = self.portions.as_mut() else { return PortionState::Idle };
        if let Some(cell) = &q.making {
            let making = still_making(cell);
            let made = cell.lock().unwrap_or_else(|e| e.into_inner()).take();
            if made.is_none() && making {
                return PortionState::Making;
            }
            q.making = None;
            // Neither an answer nor a thread: it couldn't start, or it panicked.
            match made.unwrap_or(Made::Refused(ImportError::PhysicsCheck)) {
                Made::Needs { come, objects, bodies } => (q.come, q.needs) = (Some(come), Some((objects, bodies))),
                Made::Refused(e) => q.refused = Some(e),
                Made::Ready { come, base, handed } => {
                    let whole = come.whole;
                    q.come = Some(come);
                    match handed {
                        Some(handed) => self.start_with(base, *handed, whole, source),
                        None => {
                            q.stepping = Some(Stepping { base, whole, tries: 0 });
                            self.step_portion(source);
                        }
                    }
                }
            }
        }
        let Some(q) = self.portions.as_ref() else { return PortionState::Idle };
        if let Some(e) = &q.refused {
            return PortionState::Refused(e.clone());
        }
        if let Some((objects, bodies)) = &q.needs {
            return PortionState::Needs { objects: objects.clone(), bodies: bodies.clone() };
        }
        let Some(s) = &q.stepping else { return PortionState::Idle };
        let (root, whole) = (s.base.root, s.whole);
        if self.history.as_ref().is_some_and(|h| h.root == root) {
            return PortionState::Stepping;
        }
        if self.import_root != Some(root) {
            // Its job ended without its swap.
            self.step_portion(source);
            return self
                .portions
                .as_ref()
                .and_then(|q| q.refused.clone())
                .map_or(PortionState::Stepping, PortionState::Refused);
        }
        match whole {
            true => self.portions = None,
            false => self.portions.iter_mut().for_each(|q| q.stepping = None),
        }
        PortionState::Idle
    }

    /// The first portion becomes the live world, at its frame.
    fn start_with(&mut self, base: Base<W::Saved>, handed: Handed, whole: bool, source: &dyn EntrySource) {
        let Some(mut q) = self.portions.take() else { return };
        let cut = q.cut.clone();
        q.started = true;
        if self.go_on_from(&cut, base.root, &base.world, handed, source).is_err() {
            q.refused = Some(ImportError::PhysicsCheck);
            self.portions = Some(q);
        } else if !whole {
            (self.part_from, self.portions) = (Some(cut.at.frame), Some(q));
        }
    }

    /// Starts the job that steps the portion up to the present.
    fn step_portion(&mut self, source: &dyn EntrySource) {
        let Some(q) = self.portions.as_mut() else { return };
        let Some(s) = q.stepping.as_mut() else { return };
        s.tries += 1;
        let (base, at, heads) = (s.base.clone(), q.cut.at, q.cut.heads.clone());
        if s.tries > TRIES {
            (q.stepping, q.refused) = (None, Some(ImportError::NotKept));
            return;
        }
        // One that can't start is tried again on the next tick.
        let _ = self.run_history(at.frame, base.root, (at, heads), HistoryBase::Portion(base), source);
    }

    /// A history job's swap put another world in at `root`: whether that is still a part of one.
    pub(super) fn part_swapped_in(&mut self, root: Hash) {
        let part = self.portions.as_ref().and_then(|q| q.stepping.as_ref()).filter(|s| s.base.root == root);
        match part {
            Some(s) if !s.whole => {}
            Some(_) => self.part_from = None,
            // Another world took the place of all this.
            None => (self.part_from, self.portions) = (None, None),
        }
    }
}
