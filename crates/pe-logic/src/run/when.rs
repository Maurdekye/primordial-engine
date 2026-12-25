//! Systems that wait for a change (docs/spec/logic.md 3.5b): one runs on an object when a field it waits for differs from
//! what it last saw there, one object a run. Everything else is a step system's: its place in the order, what it may do,
//! and how its writes, commands and calls are applied, after the whole pass.

use super::link::{Spans, spans};
use super::mark::{Mark, hash, own_row};
use super::*;

/// What a system waits for.
#[derive(Clone, Debug)]
pub(super) struct When {
    /// The fields' bytes in the bound object's own rows.
    pub(super) watched: Vec<(ComponentId, Spans)>,
    /// What its mark is for: the names and layouts of those fields. So a version that waits for others starts from what is
    /// there.
    of: u32,
    /// Where its mark is in the script's row of marks.
    mark: usize,
}

/// Where a system stands on its objects.
pub(super) struct Due {
    /// The objects it is due on, in the order of their turns.
    pub(super) runs: Vec<ObjectId>,
    /// The mark rows of those it had never seen, which now count as seen.
    pub(super) quiet: Rows,
}

impl When {
    /// System `s`'s, or none if it runs in every step. `find` gives a component's id and declaration by name.
    pub(super) fn new<'a>(
        s: &manifest::System,
        mark: usize,
        find: impl Fn(&str) -> Option<(ComponentId, &'a manifest::Component)>,
    ) -> Result<Option<When>, String> {
        let mut what = Vec::new();
        let mut watched = Vec::new();
        for (name, fields) in &s.when {
            let (id, c) = find(name).ok_or_else(|| format!("system {}: when {name}: not declared", s.name))?;
            what.extend_from_slice(name.as_bytes());
            for i in fields.indices(c.fields.len() as u32) {
                let f = &c.fields[i as usize];
                what.extend_from_slice(format!(".{} {:?} {}", f.name, f.kind, f.count).as_bytes());
            }
            watched.push((id, spans(c, fields)));
        }
        let of = (hash([&what]) as u32).max(1);
        Ok((!watched.is_empty()).then_some(When { watched, of, mark }))
    }

    /// The watched fields on `object`, a per-player one as its plain read (7.4): from `rows`, what a run wrote, where they
    /// have a row of it, else from the store.
    fn seen(&self, object: ObjectId, store: &SimStore, per_player: Option<&Arc<dyn PerPlayer>>, rows: &Rows) -> u64 {
        let mut bytes = Vec::new();
        for (c, spans) in &self.watched {
            let written = rows.iter().rfind(|r| r.0 == *c && r.1 == object).map(|r| r.2.clone());
            let row = match written {
                Some(mut row) => {
                    if let (Some(w), Some(desc)) = (per_player, store.registry().get(*c))
                        && w.any(*c)
                    {
                        feed::substitute(desc, object, &mut row, &**w);
                    }
                    row
                }
                None => own_row(*c, object, store, per_player).expect("a bound object has every bound row"),
            };
            spans.iter().for_each(|s| bytes.extend_from_slice(&row[s.clone()]));
        }
        hash([&bytes])
    }

    /// Where the system stands on `objects`, some of those it is bound to.
    pub(super) fn due(
        &self,
        marks: ComponentId,
        objects: &BTreeSet<ObjectId>,
        store: &SimStore,
        per_player: Option<&Arc<dyn PerPlayer>>,
    ) -> Due {
        let (mut runs, mut quiet) = (Vec::new(), Vec::new());
        for &object in objects {
            let mark = Mark::read(store.get_raw(marks, object), self.mark);
            let seen = self.seen(object, store, per_player, &Vec::new());
            if mark.of != self.of {
                quiet.push(self.marked(marks, object, seen, store));
            } else if mark.seen != seen {
                runs.push((mark.ran, object));
            }
        }
        runs.sort_unstable();
        Due { runs: runs.into_iter().map(|d| d.1).collect(), quiet }
    }

    /// Where its mark is in the script's row of marks.
    pub(super) fn mark_at(&self) -> usize {
        self.mark
    }

    /// Whether the system is at rest on `object`, for `Look::check`.
    pub(super) fn rests(
        &self,
        marks: ComponentId,
        object: ObjectId,
        store: &SimStore,
        per_player: Option<&Arc<dyn PerPlayer>>,
    ) -> bool {
        let mark = Mark::read(store.get_raw(marks, object), self.mark);
        mark.of == self.of && mark.seen == self.seen(object, store, per_player, &Vec::new())
    }

    /// `object`'s row of marks after a run that wrote `rows`: what it saw, with what it wrote there itself, which doesn't
    /// start it again. Nor does a write that was refused: it isn't in `rows`, and what still stands there is what was seen.
    /// Else a system that writes a held object would run, with all else it does, in every step of the hold.
    pub(super) fn after(
        &self,
        marks: ComponentId,
        object: ObjectId,
        store: &SimStore,
        per_player: Option<&Arc<dyn PerPlayer>>,
        rows: &Rows,
    ) -> (ComponentId, ObjectId, Vec<u8>) {
        let seen = self.seen(object, store, per_player, rows);
        self.marked(marks, object, seen, store)
    }

    /// `object`'s row of marks once the system has run there or looked for the first time, in this frame.
    fn marked(
        &self,
        marks: ComponentId,
        object: ObjectId,
        seen: u64,
        store: &SimStore,
    ) -> (ComponentId, ObjectId, Vec<u8>) {
        let size = store.registry().get(marks).expect("bound at bind").size();
        let mark = Mark { of: self.of, ran: store.frame().0 as u32, seen };
        (marks, object, mark.write(store.get_raw(marks, object), size, self.mark))
    }
}
