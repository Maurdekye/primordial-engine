//! What is out of play (docs/spec/logic.md 3.2a; world-model.md 3.2c, 7.1): a script runs on no object that is switched off or
//! inert, under a folder, and a search leaves out what is off.
//!
//! - **One list** of the objects that are off or inert ([`Out`]), in most worlds a few dozen templates. Whatever isn't on
//!   it is in play. It says nothing of single components: those that are off are asked for each time ([`listed_off`]).
//! - **How it follows the world:** by comparing the rows it was made from with those of the store that asks
//!   ([`pe_sim::KeptRows`]), and going over what is under the objects that differ. So it is right for any state: after a
//!   rollback, a restore or a background swap. It costs nothing while nothing is switched, moved or made, and then what
//!   that touched: two lists share what they have in common.
//! - **It decides nothing.** The rows say what is out of play ([`pe_world::switch`]), and no script pays more or less for
//!   what this remembers.
//! - **A few objects are compared once in each step,** going round, in released games too: some of the world's, on the list
//!   or not, and some of the list's. At the first difference it is given up for good, and made anew from the world each
//!   time. Debug builds compare all of them.

use pe_core::IdMap;
use pe_core::idmap::Row;
use pe_sim::KeptRows;
use pe_world::switch::{IN_PLAY, alone_off, marks_off, off_in, play_changed};
use pe_world::templates::{inert_in, is_folder_in, is_template_folder_in};

use super::*;

/// The objects compared in a step.
const COMPARED: usize = 4;

/// Why an object is out of play.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct State {
    pub(super) off: bool,
    pub(super) inert: bool,
}

impl State {
    /// `id`'s, by a walk up the hierarchy.
    pub(super) fn of(store: &SimStore, id: ObjectId) -> State {
        State { off: off_in(store, id), inert: inert_in(store, id) }
    }

    fn away(self) -> bool {
        self.off || self.inert
    }
}

impl Row for State {
    type Sum = ();
    fn sum(&self) {}
    fn same(&self, other: &Self) -> bool {
        self == other
    }
}

/// The objects that are out of play, and why.
pub(super) type Out = IdMap<State>;

/// The objects `a` and `b` have differently. It costs those, if one was made from the other.
pub(super) fn between(a: &Out, b: &Out) -> Vec<ObjectId> {
    let mut out = Vec::new();
    a.diff(b, |id, _, _| out.push(id));
    out
}

#[derive(Default)]
pub(super) struct Away {
    /// The rows it stands for.
    kept: Option<KeptRows>,
    out: Arc<Out>,
    /// Steps begun, and the one in which objects were last compared, with the last ones: of the world's, and of these.
    clock: u64,
    compared: (u64, ObjectId, ObjectId),
    /// The objects compared, and the differences found, since [`Away::counts`].
    counts: (u64, u32),
    /// A difference was found once.
    given_up: bool,
    /// For a test ([`Logic::spoil_away`]): what it remembers was made wrong.
    spoiled: bool,
}

impl Away {
    /// A step begins.
    pub(super) fn frame(&mut self) {
        self.clock += 1;
    }

    /// The list for `store`'s state.
    pub(super) fn follow(&mut self, store: &SimStore) -> Arc<Out> {
        match self.kept.take().filter(|_| !self.given_up) {
            Some(kept) => {
                let tops = play_changed(store, &kept);
                if !tops.is_empty() {
                    self.place(store, tops);
                }
            }
            None => self.anew(store),
        }
        self.kept = Some(store.keep_columns(&IN_PLAY));
        if self.compared.0 != self.clock && !self.given_up {
            self.compare(store);
        }
        Arc::clone(&self.out)
    }

    fn anew(&mut self, store: &SimStore) {
        let now = Arc::new(all(store));
        if !between(&now, &self.out).is_empty() {
            self.out = now;
        }
    }

    /// Looks again at `tops` and all that is under them. The list stays the same one if nothing on it changes.
    fn place(&mut self, store: &SimStore, tops: BTreeSet<ObjectId>) {
        let mut seen = BTreeSet::new();
        for top in tops {
            if !store.exists(top) {
                self.put(top, State::default());
                continue;
            }
            if seen.contains(&top) {
                continue;
            }
            under(store, top, |id, s| {
                let new = seen.insert(id);
                if new {
                    self.put(id, s);
                }
                new
            });
        }
    }

    fn put(&mut self, id: ObjectId, s: State) {
        if self.out.get(&id).copied().unwrap_or_default() == s {
            return;
        }
        let out = Arc::make_mut(&mut self.out);
        if s.away() {
            out.insert(id, s)
        } else {
            out.remove(&id)
        };
    }

    /// Compares the next few objects with what the world says of them.
    fn compare(&mut self, store: &SimStore) {
        let (_, theirs, ours) = self.compared;
        let mut on = store.rows(ComponentId::NODE);
        if on.seek(theirs).is_some() {
            on.next();
        }
        let world = store.count(ComponentId::NODE);
        let there: Vec<ObjectId> =
            on.chain(store.rows(ComponentId::NODE)).take(COMPARED.min(world)).map(|r| r.0).collect();
        let on = self.out.iter_after(ours).chain(self.out.iter());
        let here: Vec<ObjectId> = on.take(COMPARED.min(self.out.len())).map(|p| *p.0).collect();
        let last = |ids: &[ObjectId]| ids.last().copied().unwrap_or(ObjectId::NONE);
        self.compared = (self.clock, last(&there), last(&here));
        self.counts.0 += (there.len() + here.len()) as u64;
        let right = |&id: &ObjectId| {
            let is = if store.exists(id) { State::of(store, id) } else { State::default() };
            self.out.get(&id).copied().unwrap_or_default() == is
        };
        if !there.iter().chain(&here).all(right) {
            self.counts.1 += 1;
            self.given_up = true;
            self.anew(store);
        } else if cfg!(debug_assertions) && !self.spoiled {
            assert_eq!(between(&self.out, &all(store)), [], "the list of what is out of play isn't the world's");
        }
    }

    /// The objects compared and the differences found since the last call.
    pub(super) fn counts(&mut self) -> (u64, u32) {
        std::mem::take(&mut self.counts)
    }

    /// For a test: forgets `id`, or if it isn't on the list, puts it there as off.
    pub(super) fn spoil(&mut self, id: ObjectId) {
        let out = Arc::make_mut(&mut self.out);
        if out.remove(&id).is_none() {
            out.insert(id, State { off: true, inert: false });
        }
        self.spoiled = true;
    }
}

/// Every object that is out of play. It goes over the switches, the folders and the names, and what is under those that say
/// so.
fn all(store: &SimStore) -> Out {
    let mut out = Out::new();
    let switched = store.rows(pe_world::components::ids::ACTIVE).map(|r| r.0).filter(|&o| marks_off(store, o));
    let folders = store.rows(pe_world::components::ids::FOLDER).map(|r| r.0).filter(|&o| is_folder_in(store, o));
    let named = store.rows(pe_world::components::ids::NAME).map(|r| r.0).filter(|&o| is_template_folder_in(store, o));
    for top in switched.chain(folders).chain(named) {
        under(store, top, |id, s| {
            if s.away() {
                return out.insert(id, s).is_none();
            }
            id == top
        });
    }
    out
}

/// Gives `f` the state of `top` and of each object under it, parents first, and goes on below those it says yes to.
fn under(store: &SimStore, top: ObjectId, mut f: impl FnMut(ObjectId, State) -> bool) {
    let mut stack = vec![(top, State::of(store, top))];
    while let Some((id, s)) = stack.pop() {
        if !f(id, s) {
            continue;
        }
        let inert = s.inert || is_folder_in(store, id);
        stack.extend(store.children(id).map(|c| (c, State { off: s.off || marks_off(store, c), inert })));
    }
}

/// What the searches of one script leave out.
#[derive(Clone)]
pub(super) struct View {
    pub(super) out: Arc<Out>,
    /// The tag of the script that each script's component belongs to. With its tag listed as off, an object doesn't have
    /// that script, so its data there isn't found either.
    pub(super) tags: Arc<BTreeMap<ComponentId, ComponentId>>,
}

/// Whether component `c` of `id` is off by itself, or the script is whose `tag` it goes with.
pub(super) fn listed_off(store: &SimStore, id: ObjectId, c: ComponentId, tag: Option<ComponentId>) -> bool {
    alone_off(store, id, c) || tag.is_some_and(|t| alone_off(store, id, t))
}

/// What a system needs of an object to run there.
#[derive(Clone, Debug, Default)]
pub(super) struct Here {
    /// The components the object must have ([`Loaded::join`]).
    pub(super) join: Vec<ComponentId>,
    /// Those of them that are its script's own, the tag with them: none may be off by itself.
    pub(super) on: Vec<ComponentId>,
}

impl Here {
    /// Whether the system runs on `id`, if that is in play.
    pub(super) fn has(&self, store: &SimStore, id: ObjectId) -> bool {
        self.join.iter().all(|&c| store.get_raw(c, id).is_some()) && !self.on.iter().any(|&c| alone_off(store, id, c))
    }

    /// The objects it runs on, in id order. `steps` counts what finding them went over.
    pub(super) fn objects(&self, store: &SimStore, out: &Out, steps: &mut u64) -> Vec<ObjectId> {
        let mut objects = bound_objects(store, &self.join, steps);
        // The shorter of the two lists is gone through first.
        let any = if out.len() < objects.len() {
            out.keys().any(|o| objects.binary_search(o).is_ok())
        } else {
            objects.iter().any(|o| out.contains_key(o))
        };
        if any {
            objects.retain(|o| !out.contains_key(o));
        }
        if store.count(pe_world::components::ids::ACTIVE) > 0 {
            objects.retain(|&o| !self.on.iter().any(|&c| alone_off(store, o, c)));
        }
        objects
    }
}

#[cfg(test)]
#[path = "away_tests.rs"]
mod tests;
