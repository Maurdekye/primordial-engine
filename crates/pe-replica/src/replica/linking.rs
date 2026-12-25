//! (Regions, step R) The places this machine's player is to be linked to (logic.md 3.6b, world-model.md 3.5b): where something
//! lies that a script near them needs an answer from. Then it is here, they are told what happens there, and the script runs here
//! as in a world that is here whole.
//!
//! - **Beforehand,** as soon as an object comes near whose script can ask at all and whose rows name something elsewhere: a run
//!   from before the link can't be made up for, since nobody told this machine what happened there meanwhile. A script that only
//!   tells (`ctx.tell`) needs none, and its module says so.
//! - **What was asked for in vain goes first,** then what they are linked to already, then what is only named: buttons that nobody
//!   presses don't keep out the one that is pressed. Only the first is waited for; the rest loads after what the player sees.
//! - **At most [`MOST_LINKS`] cells and [`MOST_THINGS`] things.** How many lie in one is known once it is here. One that is too much
//!   goes again, and its scripts take what others say they did.
//! - **It costs what changed:** the rows of such scripts, and where what they name lies. Everything is looked at anew when the
//!   player comes into other cells.

use pe_core::coords::CellKey;
use pe_seams::presence::walking::LinkCounts;
use pe_seams::presence::{Centres, MOST_LINKS, Range};
use pe_sim::{ComponentId, KeptRows};
use pe_world::World;
use pe_world::here::Found;
use pe_world::places::Places;
use pe_world::whereabouts::Whereabouts;

use super::*;

/// The most things in all the cells that somebody is linked to.
const MOST_THINGS: usize = 20_000;

/// The most things one object's scripts are remembered to ask for.
const MOST_LACKED: usize = 64;

/// How long the number of things in a cell counts, in milliseconds.
const COUNTED_MS: u64 = 60_000;

/// What the objects here name in the rows of scripts that may ask for something.
#[derive(Clone, Debug, Default)]
struct Named {
    /// The scripts' tags, each with the script's own components.
    scripts: Vec<(ComponentId, Vec<ComponentId>)>,
    kept: Option<(KeptRows, Places)>,
    centres: Option<Centres>,
    /// By object, only of those that name something.
    of: BTreeMap<ObjectId, BTreeSet<ObjectId>>,
    /// Who names each, by its own id and by the thing it is a part of as it was looked at.
    by: BTreeMap<ObjectId, BTreeSet<ObjectId>>,
    /// Of those near this machine's player, what isn't.
    far: BTreeMap<ObjectId, Vec<ObjectId>>,
}

impl Named {
    fn look(&mut self, w: &World, range: &Range, scripts: Vec<(ComponentId, Vec<ComponentId>)>) {
        if scripts != self.scripts {
            *self = Named { scripts, ..Named::default() };
        }
        if self.scripts.is_empty() {
            return;
        }
        let (store, places) = (w.store(), w.places());
        let columns: BTreeSet<ComponentId> =
            self.scripts.iter().flat_map(|(tag, own)| own.iter().chain([tag])).copied().collect();
        let columns: Vec<ComponentId> = columns.into_iter().collect();
        let mut again: BTreeSet<ObjectId> = BTreeSet::new();
        let changed: BTreeSet<ObjectId> = match &self.kept {
            Some((kept, _)) => columns.iter().flat_map(|c| store.changed_rows(kept, *c)).collect(),
            None => self.scripts.iter().flat_map(|(tag, _)| store.ids_after(*tag, ObjectId::NONE)).collect(),
        };
        for o in changed {
            self.names(w, o);
            again.insert(o);
        }
        if let Some((_, before)) = &self.kept {
            let (homes, things) = places.differ(before);
            for x in homes.into_iter().chain(things) {
                again.extend(self.of.get(&x).map(|_| x));
                again.extend(self.by.get(&x).into_iter().flatten());
            }
        }
        let centres = range.centres();
        if self.centres.as_ref() != centres {
            self.centres = centres.cloned();
            again.extend(self.of.keys());
        }
        for o in again {
            self.far.remove(&o);
            let Some(of) = self.of.get(&o).filter(|_| places.cell(o).is_some_and(|c| range.holds(&c))) else {
                continue;
            };
            let is_far = |id: &&ObjectId| match places.cell(**id) {
                Some(c) => !range.holds(&c),
                None => w.find(**id) == Found::NotHere,
            };
            let far: Vec<ObjectId> = of.iter().filter(is_far).copied().collect();
            for &id in of {
                let thing = places.home(id).and_then(|h| h.thing);
                [Some(id), thing].into_iter().flatten().for_each(|x| {
                    self.by.entry(x).or_default().insert(o);
                });
            }
            if !far.is_empty() {
                self.far.insert(o, far);
            }
        }
        self.kept = Some((store.keep_columns(&columns), places));
    }

    /// Reads anew what `o` names.
    fn names(&mut self, w: &World, o: ObjectId) {
        let store = w.store();
        for id in self.of.remove(&o).into_iter().flatten() {
            if let Some(by) = self.by.get_mut(&id) {
                by.remove(&o);
                if by.is_empty() {
                    self.by.remove(&id);
                }
            }
        }
        let runs = self.scripts.iter().filter(|(tag, _)| store.get_raw(*tag, o).is_some());
        let rows =
            runs.flat_map(|(_, own)| own).filter_map(|c| Some((store.registry().get(*c)?, store.get_raw(*c, o)?)));
        let named: BTreeSet<ObjectId> =
            rows.flat_map(|(d, row)| pe_world::links::links(d, row)).filter(|id| *id != o).collect();
        if !named.is_empty() {
            self.of.insert(o, named);
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Linking {
    named: Named,
    /// On which objects scripts asked for something in vain, and for what.
    lacked: BTreeMap<ObjectId, BTreeSet<ObjectId>>,
    /// How many things lay in a cell, and until when that counts.
    sizes: BTreeMap<CellKey, (usize, u64)>,
    /// What came of the last look, and those cells that a script waits for.
    links: Vec<CellKey>,
    waited: BTreeSet<CellKey>,
    pub(super) counts: LinkCounts,
}

impl Linking {
    /// Runs on these objects asked for these things, and they weren't here.
    pub(super) fn lacks(&mut self, all: BTreeSet<(ObjectId, ObjectId)>) {
        for (object, id) in all {
            let of = self.lacked.entry(object).or_default();
            if of.len() < MOST_LACKED {
                of.insert(id);
            }
        }
    }

    pub(super) fn links(&self) -> &[CellKey] {
        &self.links
    }

    pub(super) fn waited(&self) -> &BTreeSet<CellKey> {
        &self.waited
    }

    /// What isn't here of what they would be linked to for: nobody knows yet where it is.
    pub(super) fn missing(&self, w: &World) -> BTreeSet<ObjectId> {
        let all = self.lacked.values().flatten().chain(self.named.far.values().flatten());
        all.copied().filter(|id| w.find(*id) == Found::NotHere).collect()
    }

    /// A few times a second. `asks_now`: whether a script's last run on an object asked for this, `None` if it asked for nothing.
    pub(super) fn look(
        &mut self,
        w: &World,
        me: &MemberKey,
        scripts: Vec<(ComponentId, Vec<ComponentId>)>,
        hints: &Whereabouts,
        asks_now: impl Fn(ObjectId, ObjectId) -> Option<bool>,
        now_ms: u64,
    ) {
        let present = w.presences();
        let (Some(range), Some(from)) = (present.range(me).filter(|r| !r.is_everywhere()), w.here().all_from()) else {
            *self = Linking::default();
            return;
        };
        self.named.look(w, range, scripts);
        if self.lacked.is_empty() && self.named.far.is_empty() {
            self.links.clear();
            self.waited.clear();
            self.counts = LinkCounts::default();
            return;
        }
        let places = w.places();
        self.lacked.retain(|object, of| {
            // Whoever is no longer near, or asks for something else by now, doesn't count.
            of.retain(|id| match w.find(*id) {
                Found::Gone { .. } | Found::Never => false,
                Found::NotHere => true,
                Found::Here => asks_now(*object, *id) != Some(false),
            });
            !of.is_empty() && places.cell(*object).is_some_and(|c| range.holds(&c))
        });
        let cell = |id: &ObjectId| {
            let cell = places.cell(*id).or_else(|| hints.of(*id).map(|s| s.cell));
            cell.filter(|c| c.level < from && !range.holds(c))
        };
        self.waited = self.lacked.values().flatten().filter_map(cell).collect();
        let named = self.named.far.values().flatten().filter_map(cell);
        let all: BTreeSet<CellKey> = self.waited.iter().copied().chain(named).collect();
        self.sizes.retain(|_, (_, until)| now_ms < *until);
        let sizes = &mut self.sizes;
        let size = |c: &CellKey| match sizes.get(c) {
            Some((n, _)) => *n,
            None if w.here().has(c) => {
                let n = w.things_in(&[(*c, false)]).len();
                sizes.insert(*c, (n, now_ms + COUNTED_MS));
                n
            }
            None => 0,
        };
        let all = all.into_iter().map(|c| (c, self.waited.contains(&c), present.linked(me, &c).is_some()));
        (self.links, self.counts) = choose(all, size);
    }
}

/// Of `all`, each with whether a script asked for something in it and whether they are linked to it already, those that they are to be
/// linked to, in order. `size`: how many things lie in one, 0 while nobody here knows.
fn choose(
    all: impl IntoIterator<Item = (CellKey, bool, bool)>,
    mut size: impl FnMut(&CellKey) -> usize,
) -> (Vec<CellKey>, LinkCounts) {
    let all: BTreeSet<(bool, bool, CellKey)> = all.into_iter().map(|(c, waits, linked)| (!waits, !linked, c)).collect();
    let (mut links, mut counts) = (Vec::new(), LinkCounts::default());
    for (.., c) in all {
        let n = size(&c);
        if links.len() == MOST_LINKS || counts.things + n > MOST_THINGS {
            counts.left_out += 1;
            continue;
        }
        counts.things += n;
        links.push(c);
    }
    counts.cells = links.len();
    links.sort_unstable();
    (links, counts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(x: i128) -> CellKey {
        CellKey { level: -5, c: [x, 0, 0] }
    }

    /// 32 buttons that nobody presses name something elsewhere, and all of that is linked. A 33rd is pressed: its place comes in, and
    /// one that nobody asked for goes. Red if whoever is linked already goes first.
    #[test]
    fn what_was_asked_for_goes_before_what_is_only_named() {
        let named = || (0..32).map(|x| (cell(x), false, true));
        let (links, counts) = choose(named(), |_| 10);
        assert_eq!((links.len(), counts.things, counts.left_out), (32, 320, 0));
        let (links, counts) = choose(named().chain([(cell(99), true, false)]), |_| 10);
        assert!(links.contains(&cell(99)) && links.len() == 32 && counts.left_out == 1, "{links:?}");
        let (links, _) = choose(named().chain([(cell(-9), false, false)]), |_| 10);
        assert!(!links.contains(&cell(-9)), "it doesn't take the place of one that is there already");
    }

    /// Two places with 12,000 things each are too much, so only the one that a script asked for is linked; a small one still fits. Red if
    /// only the cells are counted.
    #[test]
    fn links_hold_so_many_things_and_no_more() {
        let all = [(cell(1), false, true), (cell(2), true, false), (cell(3), false, false)];
        let (links, counts) = choose(all, |c| if c.c[0] == 3 { 100 } else { 12_000 });
        assert_eq!((links, counts.things, counts.left_out), (vec![cell(2), cell(3)], 12_100, 1));
    }
}
