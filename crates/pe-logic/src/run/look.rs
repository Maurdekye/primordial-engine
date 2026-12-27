//! Where a system that runs only where something changed has to look (docs/spec/logic.md 3.7): a pure link, or a system that
//! waits for a change (3.5b). At the objects whose rows changed since its last look, and at those that weren't at rest
//! then. So it costs nothing for the objects at rest, however many there are.
//!
//! - **It decides nothing.** Whether a system is due on an object is the mark's to say, which is in the world's state. This
//!   may name an object too many, never one too few; debug builds look at all of them and compare ([`Look::check`]).
//! - **How it follows the world:** by comparing the rows it was made from with those of the store that asks
//!   ([`pe_sim::KeptRows`]). So it is right for any state: after a rollback, a restore, or a background swap, whichever
//!   of the two runners goes on. A machine with nothing to compare with looks at every object, once.
//! - **Where time stands still it looks at nothing** ([`Look::leave_what_stands`]): what may be due there waits, and costs nothing until somebody comes.
//! - **A few objects are compared in every look,** going round ([`Look::compare`]), in released games too: a self-check
//!   that steps the world again looks through the same memory, so it could leave out the same object. At the first one
//!   left out, the memory is given up for good.

use pe_sim::{KeptRows, Node};
use pe_world::still::Standing;

use super::*;

/// The objects compared in one look.
const COMPARED: usize = 4;

/// The state a look was brought to: the rows, and what players published.
struct Seen {
    rows: KeptRows,
    out: Arc<Out>,
    published: Option<Arc<dyn PerPlayer>>,
}

/// One system's.
#[derive(Default)]
pub(super) struct Look {
    seen: Option<Seen>,
    /// The bound objects, in id order.
    objects: Vec<ObjectId>,
    /// The objects a bound one's references name, there or not; and the other way round, who reads each of those.
    names: BTreeMap<ObjectId, Vec<ObjectId>>,
    readers: BTreeMap<ObjectId, BTreeSet<ObjectId>>,
    /// The bound objects it may be due on. On the others it is at rest.
    pub(super) unsure: BTreeSet<ObjectId>,
    /// Those it may be due on, but for which time stood still when they were last asked about, and by what that was said ([`Look::leave_what_stands`]). It isn't looked whether it is.
    stood: BTreeSet<ObjectId>,
    stood_by: Option<Arc<Standing>>,
    /// Those of them for which that has to be looked at still, for a system that waits for a change: one that it never saw gets its first mark all the same, or what changes
    /// there until somebody comes would be lost. They stay until that mark is there: a system isn't always run after its look, since the budget may be used up.
    pub(super) new: BTreeSet<ObjectId>,
    /// What was signed as not found at the last look.
    sought: pe_world::stage_part::SoughtThen,
    /// The last object compared, of the world's and of its own.
    compared: Option<ObjectId>,
    recalled: Option<ObjectId>,
    /// An object was left out once: it looks at every object from now on.
    given_up: bool,
    /// For a test ([`Logic::spoil_looks`]): the next look forgets where it is due.
    pub(super) spoil: bool,
    spoiled: bool,
}

impl Look {
    /// Brings it to `store`'s state, in which `out` are out of play, for system `plan` of a script whose marks are in `marks`,
    /// and in `stops` those of where it is stopped (3.6). Returns how many objects it went over.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn follow(
        &mut self,
        plan: &Plan,
        marks: ComponentId,
        stops: Option<ComponentId>,
        store: &SimStore,
        out: &Arc<Out>,
        per_player: Option<&Arc<dyn PerPlayer>>,
        part: Option<&part::Partly>,
    ) -> u64 {
        let mut tables: BTreeSet<ComponentId> = plan.here.join.iter().copied().chain([marks]).chain(stops).collect();
        // What an object has listed as off.
        tables.insert(pe_world::components::ids::ACTIVE);
        // One that waits for a change looks at nothing else.
        match &plan.when {
            Some(w) => tables.extend(w.watched.iter().map(|w| w.0)),
            None => tables.extend(plan.bound.iter().map(|b| b.id)),
        }
        // A pose is composed from the places of the object and all above it.
        let posed = tables.remove(&pose::ID);
        if posed {
            tables.extend([ComponentId::TRANSFORM, ComponentId::NODE]);
        }
        let seen = self.seen.take().filter(|_| !self.given_up);
        let changed = seen.and_then(|s| {
            let mut changed = changed(&s, plan, &tables, posed, store, per_player)?;
            changed.extend(away::between(&s.out, out));
            Some(changed)
        });
        let mut steps = 0;
        match changed {
            Some(changed) => {
                for x in &changed {
                    self.unsure.extend(self.readers.get(x).into_iter().flatten());
                }
                for &x in &changed {
                    self.place(plan, x, store, out, per_player);
                }
                steps += changed.len() as u64;
            }
            None => {
                *self = Look {
                    objects: plan.here.objects(store, out, &mut steps),
                    compared: self.compared,
                    recalled: self.recalled,
                    given_up: self.given_up,
                    spoil: self.spoil,
                    ..Look::default()
                };
                self.unsure.extend(&self.objects);
                for o in self.objects.clone() {
                    self.name(plan, o, store, per_player);
                }
            }
        }
        let sought = part.map(|p| p.sought()).unwrap_or_default();
        let told = sought.since(&self.sought).into_iter().filter(|o| self.objects.binary_search(o).is_ok());
        self.unsure.extend(told);
        self.sought = sought;
        let tables: Vec<ComponentId> = tables.into_iter().collect();
        let rows = store.keep_columns(&tables);
        self.seen = Some(Seen { rows, out: Arc::clone(out), published: per_player.cloned() });
        if std::mem::take(&mut self.spoil) {
            self.unsure.clear();
            self.spoiled = true;
        }
        steps
    }

    /// Takes those for which time stands still, as `stands` says, out of the ones to look at, and those back in for which it runs again. They stay due for as long as that takes. After loading that is
    /// every object that lies where nobody is, and at rest none of them costs anything: only those are asked about again that may run by now ([`Standing::since`]), and all of them only as somebody comes
    /// or goes. Returns how many it asked about.
    pub(super) fn leave_what_stands(&mut self, stands: Option<&Arc<Standing>>, store: &SimStore) -> u64 {
        let was = self.stood_by.take();
        let Some(now) = stands else {
            self.new.clear();
            self.unsure.append(&mut self.stood);
            return 0;
        };
        if !self.stood.is_empty() {
            match was.and_then(|was| now.since(&was)) {
                None => self.unsure.append(&mut self.stood),
                Some(all) => {
                    let mut all: Vec<ObjectId> = all.to_vec();
                    while let Some(x) = all.pop() {
                        self.unsure.extend(self.stood.take(&x));
                        all.extend(store.children(x));
                    }
                }
            }
        }
        let asked = self.unsure.len() as u64;
        for &x in &self.unsure {
            if now.stands(x) {
                self.stood.insert(x);
                self.new.insert(x);
            } else {
                // One of these that somebody changed meanwhile.
                self.stood.remove(&x);
                self.new.remove(&x);
            }
        }
        let stood = &self.stood;
        self.unsure.retain(|x| !stood.contains(x));
        debug_assert!(stood.iter().all(|x| now.stands(*x)), "time runs again for one that is still left out");
        self.stood_by = Some(Arc::clone(now));
        asked - self.unsure.len() as u64
    }

    /// Whether it may be due on `x`, as far as it knows.
    fn is_unsure(&self, x: &ObjectId) -> bool {
        self.unsure.contains(x) || self.stood.contains(x)
    }

    /// Compares the next few objects of the world, going round: that it has those bound, and that `rests` holds for one it
    /// is sure of. And of its own the next one and all it isn't sure of: that they are still bound, since a pass over one
    /// that is gone would panic. If one is wrong it gives up its memory, and the caller brings it to this state again.
    /// Returns how many objects it went over, and whether one was wrong.
    pub(super) fn compare(&mut self, here: &Here, store: &SimStore, rests: impl Fn(ObjectId) -> bool) -> (u64, bool) {
        if self.given_up {
            return (0, false);
        }
        // By the walk up the hierarchy, not by the list of what is out of play: that may be what is wrong.
        let bound = |x: ObjectId| here.has(store, x) && pe_world::switch::in_play(store, x);
        let mut n = 0;
        let from = self.recalled.map_or(0, |c| self.objects.partition_point(|&x| x <= c));
        let own = self.objects.get(from).or(self.objects.first()).copied();
        self.recalled = own;
        for x in own.into_iter().chain(self.unsure.iter().copied()) {
            n += 1;
            if !bound(x) {
                self.given_up = true;
                return (n, true);
            }
        }
        let Some(&fewest) = here.join.iter().min_by_key(|&&c| store.count(c)) else { return (n, false) };
        let mut on = store.rows(fewest);
        if self.compared.is_some_and(|c| on.seek(c).is_some()) {
            on.next();
        }
        for (x, _) in on.chain(store.rows(fewest)).take(COMPARED.min(store.count(fewest))) {
            n += 1;
            self.compared = Some(x);
            let (bound, known) = (bound(x), self.objects.binary_search(&x).is_ok());
            if bound != known || bound && !self.is_unsure(&x) && !rests(x) {
                self.given_up = true;
                return (n, true);
            }
        }
        (n, false)
    }

    /// For a test: `gone`, which no longer exists, among its objects if it has any, and those it isn't sure of if `due`.
    /// Returns whether it has.
    pub(super) fn recall(&mut self, gone: ObjectId, due: bool) -> bool {
        if let (false, Err(at)) = (self.objects.is_empty(), self.objects.binary_search(&gone)) {
            self.objects.insert(at, gone);
            self.unsure.extend(due.then_some(gone));
            self.spoiled = true;
        }
        self.spoiled
    }

    /// Takes `x` in as `store` has it: bound or not, whom it names, and as one to look at.
    fn place(
        &mut self,
        plan: &Plan,
        x: ObjectId,
        store: &SimStore,
        out: &Out,
        per_player: Option<&Arc<dyn PerPlayer>>,
    ) {
        for t in self.names.remove(&x).unwrap_or_default() {
            let by = self.readers.get_mut(&t).expect("whom an object names knows it");
            by.remove(&x);
            if by.is_empty() {
                self.readers.remove(&t);
            }
        }
        self.stood.remove(&x);
        self.new.remove(&x);
        let bound = plan.here.has(store, x) && !out.contains_key(&x);
        match (self.objects.binary_search(&x), bound) {
            (Err(at), true) => self.objects.insert(at, x),
            (Ok(at), false) => {
                self.objects.remove(at);
            }
            _ => {}
        }
        if bound {
            self.unsure.insert(x);
            self.name(plan, x, store, per_player);
        } else {
            self.unsure.remove(&x);
        }
    }

    fn name(&mut self, plan: &Plan, x: ObjectId, store: &SimStore, per_player: Option<&Arc<dyn PerPlayer>>) {
        let through = plan.bound.iter().filter_map(|b| b.through);
        let mut named: Vec<ObjectId> = through.filter_map(|at| link::named(plan, at, x, store, per_player)).collect();
        named.sort_unstable();
        named.dedup();
        for &t in &named {
            self.readers.entry(t).or_default().insert(x);
        }
        if !named.is_empty() {
            self.names.insert(x, named);
        }
    }

    /// What the system reads, into `gather`, whether or not it runs, and before it can fault: which of these happens can
    /// differ between two histories (3.5a).
    pub(super) fn report(&self, plan: &Plan, store: &SimStore, gather: &mut Gather) -> u64 {
        gather.bind(plan, &self.objects, store);
        gather.reads.extend(self.readers.keys());
        if plan.bound.iter().any(|b| b.id == pose::ID && b.through.is_some()) {
            for &t in self.readers.keys() {
                gather.ancestors(store, t);
            }
        }
        (self.objects.len() + self.readers.len()) as u64
    }

    /// That it left out nothing: every bound object is here, and `rests` holds for each one it is sure of.
    pub(super) fn check(&self, here: &Here, store: &SimStore, out: &Out, rests: impl Fn(ObjectId) -> bool) {
        if self.spoiled {
            return;
        }
        assert_eq!(self.objects, here.objects(store, out, &mut 0), "a system's look has other objects than the world");
        for &o in self.objects.iter().filter(|o| !self.is_unsure(o)) {
            assert!(rests(o), "a system's look left out {o:?}, on which it is due");
        }
    }
}

/// The objects whose rows in `tables`, published values or, if `posed`, poses may differ between `was` and `store`'s
/// state; `None` if any object's may.
fn changed(
    was: &Seen,
    plan: &Plan,
    tables: &BTreeSet<ComponentId>,
    posed: bool,
    store: &SimStore,
    per_player: Option<&Arc<dyn PerPlayer>>,
) -> Option<BTreeSet<ObjectId>> {
    let mut out = BTreeSet::new();
    let published =
        |w: Option<&Arc<dyn PerPlayer>>| w.is_some_and(|w| plan.bound.iter().any(|b| b.id != pose::ID && w.any(b.id)));
    if published(was.published.as_ref()) || published(per_player) {
        let (was, now) = (was.published.as_ref()?, per_player?);
        if !Arc::ptr_eq(was, now) {
            out.extend(now.changed(&**was)?);
        }
    }
    let placing = [ComponentId::TRANSFORM, ComponentId::NODE];
    for &c in tables.iter().filter(|c| !(posed && placing.contains(c))) {
        out.extend(store.changed_rows(&was.rows, c));
    }
    if posed {
        // Of a `Node` row only the parent counts: a new sibling writes it too.
        let up = |n: Option<&Node>| n.map(|n| n.parent);
        let mut tops = store.changed_rows(&was.rows, ComponentId::NODE);
        tops.retain(|&x| up(was.rows.get::<Node>(x)) != up(store.get::<Node>(x)));
        tops.extend(store.changed_rows(&was.rows, ComponentId::TRANSFORM));
        // What hangs below it moves with it.
        let mut moved = BTreeSet::new();
        while let Some(x) = tops.pop() {
            if moved.insert(x) {
                tops.extend(store.children(x));
            }
        }
        out.append(&mut moved);
    }
    Some(out)
}
