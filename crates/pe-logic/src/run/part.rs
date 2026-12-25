//! Scripts in a part of a world (docs/spec/logic.md 3.6a): what a script needs for an object and this machine doesn't have.
//!
//! - **A script never learns that something isn't here.** The run on that object ends where it asks ([`Fault::NotHere`]) and
//!   leaves nothing. It is no failure: nothing is marked in the world, the script goes on elsewhere, and it runs there again in
//!   every step until what it needs has come. Then the frames since are stepped again.
//! - **What it would have done is a guess.** So the object is open ([`pe_world::open`]), and whatever its rows name, since the
//!   script may have changed that. So is all that was made of something open.
//! - **What nobody has was signed as not found** ([`pe_world::sought`]). Then it is as if it were gone, on every machine: also
//!   on one that has it. The search for it begins with [`StageReport::wants`].
//! - **In a world that is here whole none of this is asked.**
//!
//! It also notes what each run asked for beside its own rows, if the stage is to say that ([`StageCtx::note_runs`]).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use pe_world::leans::Since;
use pe_world::stage_part::{Others, SoughtThen, StagePart, Sure};

use super::afar::Asked;
use super::work::CellOf;
use super::*;
use crate::runtime::Missing;

/// What isn't here in a stage, and whose results rest on a guess so far.
pub(super) struct Partly {
    /// None: the world is here whole.
    part: Option<StagePart>,
    others: Option<Arc<dyn Others>>,
    /// Each with what it is one for, or `None` if that is anything else than something old, or another guess.
    guessed: Mutex<BTreeMap<ObjectId, Option<Since>>>,
    /// Which object asked for what that isn't here, where its run is a guess for that.
    wants: Mutex<BTreeSet<(ObjectId, ObjectId)>>,
    lacks: Mutex<BTreeSet<(ObjectId, ObjectId)>>,
    /// What the methods had changed for an object by the time its run ended early, before that was taken back.
    undone: Mutex<BTreeMap<ObjectId, BTreeSet<ObjectId>>>,
    /// What was asked for each object since [`Partly::take_asked`]; None if nobody wants to know. Where the limits go by cell it is
    /// always asked, since what a run costs its cell goes by it.
    asked: Option<Mutex<BTreeMap<ObjectId, Asked>>>,
    /// Whether what the runs did is to be told.
    notes: bool,
    /// If the limits go by cell: where everything lay as the step began, and what there was.
    cells: Option<(CellOf, SimStore)>,
}

impl Partly {
    /// For a stage of a world of which `part` isn't here, or whose runs are to be noted if `note`.
    pub(super) fn new(
        part: Option<&StagePart>,
        others: Option<&Arc<dyn Others>>,
        note: bool,
        cells: Option<(CellOf, SimStore)>,
    ) -> Option<Arc<Partly>> {
        let asked = (note || cells.is_some()).then(Mutex::default);
        (part.is_some() || asked.is_some()).then(|| {
            Arc::new(Partly {
                part: part.cloned(),
                others: others.cloned(),
                guessed: Mutex::default(),
                wants: Mutex::default(),
                lacks: Mutex::default(),
                undone: Mutex::default(),
                asked,
                notes: note,
                cells,
            })
        })
    }

    fn note(&self, reader: ObjectId, what: impl FnOnce(&mut Asked)) {
        if let Some(asked) = &self.asked {
            what(asked.lock().expect("script stage runs on one thread").entry(reader).or_default());
        }
    }

    pub(super) fn notes(&self) -> bool {
        self.notes
    }

    /// Whether it is kept what each run asked for.
    pub(super) fn follows(&self) -> bool {
        self.asked.is_some()
    }

    /// What each object's runs asked for since the last time, without themselves.
    pub(super) fn take_asked(&self) -> BTreeMap<ObjectId, Asked> {
        self.asked
            .as_ref()
            .map(|a| std::mem::take(&mut *a.lock().expect("script stage runs on one thread")))
            .unwrap_or_default()
    }

    /// Whether what the run on `object` asked for so far reaches out of the object's cell, so that a machine with all of the cell may
    /// not be able to do it. It follows from the run alone: somebody who has the other cell too says the same. A search looks on
    /// every level, so it always does.
    pub(super) fn asked_outside(&self, object: ObjectId) -> bool {
        let (Some(asked), Some((cell, start))) = (&self.asked, &self.cells) else { return false };
        let asked = asked.lock().expect("script stage runs on one thread");
        let Some(of) = asked.get(&object) else { return false };
        let own = cell(object);
        // What was there and lies nowhere is on every machine.
        let outside = |x: &ObjectId| cell(*x).map_or(!start.exists(*x), |c| Some(c) != own);
        of.around > 0.0 || of.things.iter().any(outside)
    }

    /// `by` called a method on `object`: what that asked for, it did.
    pub(super) fn asked_too(&self, by: ObjectId, object: ObjectId) {
        let Some(asked) = &self.asked else { return };
        let mut asked = asked.lock().expect("script stage runs on one thread");
        let theirs = asked.get(&object).cloned().unwrap_or_default();
        let of = asked.entry(by).or_default();
        of.things.extend(theirs.things.into_iter().filter(|x| *x != by));
        // From where the method's object is: farther by how far that is, which whoever checks it adds.
        of.around = of.around.max(theirs.around);
    }

    /// `of`: the object that this is about, if it is one.
    fn sure(
        &self,
        sure: Sure,
        reader: ObjectId,
        of: Option<ObjectId>,
        what: impl FnOnce() -> Missing,
    ) -> Result<(), Fault> {
        match sure {
            Sure::Yes => Ok(()),
            Sure::Guess => {
                match of {
                    Some(of) => self.guess_by(reader, of),
                    None => self.guess(reader),
                }
                Ok(())
            }
            Sure::NotHere => Err(Fault::NotHere(what())),
        }
    }

    /// Whether the answer to `reader` is that `id` isn't found.
    pub(super) fn not_found(&self, reader: ObjectId, id: ObjectId) -> bool {
        self.part.as_ref().is_some_and(|p| p.not_found(reader, id))
    }

    /// All that such answers are given of.
    pub(super) fn sought(&self) -> SoughtThen {
        self.part.as_ref().map(StagePart::sought).unwrap_or_default()
    }

    /// `reader` asks for `id`, of which `store` has something or not. `Ok(false)`: it wasn't found, so there is none, whatever
    /// `store` has. Whoever can run the rest needs nothing of it.
    pub(super) fn asks(&self, reader: ObjectId, id: ObjectId, store: &SimStore) -> Result<bool, Fault> {
        if self.not_found(reader, id) {
            return Ok(false);
        }
        if id != reader && !id.is_none() {
            self.note(reader, |a| {
                a.things.insert(id);
            });
        }
        let Some(part) = &self.part else { return Ok(true) };
        let missing = || Missing { what: format!("object {id:?}"), want: Some((reader, id)), places: Vec::new() };
        // What runs on something that is old asks in vain as well.
        let old =
            |id: ObjectId| !id.is_none() && !self.as_guess(id) && self.others.as_ref().is_some_and(|o| o.thing(id));
        let sure = if old(id) || old(reader) { Sure::NotHere } else { part.thing(id, store.exists(id)) };
        // Of what became a guess in this very stage the world as it began says nothing.
        let sure = if sure == Sure::Yes && self.is_guess(id) { Sure::Guess } else { sure };
        self.sure(sure, reader, Some(id), missing).map(|()| true)
    }

    /// `reader` does something to `id` and all below it.
    pub(super) fn asks_whole(&self, reader: ObjectId, id: ObjectId, store: &SimStore) -> Result<bool, Fault> {
        let there = self.asks(reader, id, store);
        let Some(part) = self.part.as_ref().filter(|_| !matches!(there, Ok(false))) else { return there };
        // The newest state of all that is old is to be asked for at once, or each further place would take a round of its own.
        let old = part.old_below(id);
        self.wants.lock().expect("script stage runs on one thread").extend(old.iter().map(|x| (reader, *x)));
        there?;
        if part.whole(id, store.exists(id)) == Sure::NotHere {
            let what = format!("object {id:?} with all below it");
            return Err(Fault::NotHere(Missing { what, want: None, places: Vec::new() }));
        }
        if !old.is_empty() {
            self.guess_since(reader, |s| s.things.extend(old));
        }
        Ok(true)
    }

    /// `reader` looks for whatever lies within `radius` of `centre`.
    pub(super) fn looks(&self, reader: ObjectId, centre: pe_core::Pos, radius: f32) -> Result<(), Fault> {
        self.note(reader, |a| a.around = a.around.max(radius));
        let Some(part) = &self.part else { return Ok(()) };
        let missing = || Missing {
            what: format!("all within {radius} m of {reader:?}"),
            want: None,
            places: self.others.as_ref().map(|o| o.old_around(centre, radius)).unwrap_or_default(),
        };
        let as_guess = self.as_guess(reader);
        // Of the smallest things around another player who stands nearby this one is told only now and then. A door that looks around itself would never open for the
        // two of them, so it goes by what was told last (@engine-architect).
        let mut late = Vec::new();
        let old = self.others.as_ref().is_some_and(|o| {
            !as_guess && o.thing(reader)
                || o.around(centre, radius) && {
                    late = o.late_around(reader, centre, radius);
                    late.is_empty()
                }
        });
        let sure = if old { Sure::NotHere } else { part.around(centre, radius) };
        if sure == Sure::NotHere {
            return self.sure(sure, reader, None, missing);
        }
        // Those who could say how it is there can't be heard, or say it later.
        let mut places = self.others.as_ref().map(|o| o.guess_around(centre, radius)).unwrap_or_default();
        places.extend(late);
        let guesses = match sure {
            Sure::Guess => match part.guesses_around(centre, radius) {
                Some(all) => all,
                None => {
                    self.guess(reader);
                    return Ok(());
                }
            },
            _ => BTreeSet::new(),
        };
        if !guesses.is_empty() || as_guess || !places.is_empty() {
            self.guess_since(reader, |s| {
                s.things.extend(guesses.into_iter().chain(as_guess.then_some(reader)));
                s.places.extend(places);
            });
        }
        Ok(())
    }

    /// Whether `id` runs here though it is old ([`Others::runs_as_guess`]).
    fn as_guess(&self, id: ObjectId) -> bool {
        !id.is_none() && self.others.as_ref().is_some_and(|o| o.runs_as_guess(id))
    }

    /// `object` is a guess, and nothing that is known by itself will end that.
    pub(super) fn guess(&self, object: ObjectId) {
        self.guessed.lock().expect("script stage runs on one thread").insert(object, None);
    }

    /// `object` is one for this alone, unless it is for something else too.
    fn guess_since(&self, object: ObjectId, what: impl FnOnce(&mut Since)) {
        let mut all = self.guessed.lock().expect("script stage runs on one thread");
        if let Some(since) = all.entry(object).or_insert_with(|| Some(Since::default())) {
            what(since);
        }
    }

    /// `object` is a guess since `by` is one. That is no new reason where both are parts of one thing that is a guess only for a place that
    /// isn't here: whatever a script does to its own thing is as right as the thing is, and once the place is here, it is certain
    /// (world-model.md 3.5a). Two things needn't ever have been near each other, so between them it is one.
    pub(super) fn guess_by(&self, object: ObjectId, by: ObjectId) {
        let only_away = |p: &&StagePart| {
            p.is_away(by)
                && p.is_away(object)
                && !self.guessed.lock().expect("script stage runs on one thread").contains_key(&by)
                && p.same_thing(object, by)
        };
        if self.part.as_ref().filter(only_away).is_none() {
            self.guess_since(object, |s| _ = s.things.insert(by));
        }
    }

    /// Whether what a script does for `object` is a guess.
    pub(super) fn is_guess(&self, object: ObjectId) -> bool {
        self.part.as_ref().is_some_and(|p| p.is_open(object))
            || self.guessed.lock().expect("script stage runs on one thread").contains_key(&object)
            || self.as_guess(object)
    }

    /// `object`'s run is a guess for want of `missing`, which is to be looked for: nobody has said what it did. If a method it
    /// called asked, so is what that would have done for its own object.
    pub(super) fn guess_for(&self, object: ObjectId, missing: &Missing) {
        // Something that is here only as it was: others know, and once they have said so it is no guess any more.
        let old = missing.want.filter(|(_, id)| self.others.as_ref().is_some_and(|o| o.thing(*id)));
        match old {
            Some((_, id)) => self.guess_since(object, |s| _ = s.things.insert(id)),
            None if !missing.places.is_empty() => self.guess_since(object, |s| s.places.extend(&missing.places)),
            None => self.guess(object),
        }
        if let Some((reader, id)) = missing.want {
            match old {
                Some(_) => self.guess_since(reader, |s| _ = s.things.insert(id)),
                None => self.guess(reader),
            }
            self.wants.lock().expect("script stage runs on one thread").insert((reader, id));
        }
    }

    /// The run on `object` asked for this and couldn't go on, whether somebody else says what it did or not.
    pub(super) fn lacks(&self, object: ObjectId, missing: &Missing) {
        if let Some((_, id)) = missing.want {
            self.lacks.lock().expect("script stage runs on one thread").insert((object, id));
        }
    }

    pub(super) fn lacked(&self) -> BTreeSet<(ObjectId, ObjectId)> {
        std::mem::take(&mut *self.lacks.lock().expect("script stage runs on one thread"))
    }

    /// What was asked for and isn't here, by whom.
    pub(super) fn wanted(&self) -> BTreeSet<(ObjectId, ObjectId)> {
        std::mem::take(&mut *self.wants.lock().expect("script stage runs on one thread"))
    }

    /// All that is a guess since the stage began, each with what for ([`Since`]).
    pub(super) fn guesses(&self) -> BTreeMap<ObjectId, Option<Since>> {
        std::mem::take(&mut *self.guessed.lock().expect("script stage runs on one thread"))
    }

    /// The run on `object` ended early, and what its methods had changed was taken back.
    pub(super) fn undone(&self, object: ObjectId, changed: BTreeSet<ObjectId>) {
        self.undone.lock().expect("script stage runs on one thread").insert(object, changed);
    }

    /// `plan` couldn't run on `object` for want of `missing`: that, what its methods had changed by then, and what it names, which it may
    /// have changed.
    pub(super) fn not_run(&self, plan: &Plan, object: ObjectId, missing: &Missing, store: &SimStore) {
        self.guess_for(object, missing);
        let undone = self.undone.lock().expect("script stage runs on one thread").remove(&object);
        // For no other reason than `object` itself.
        let named = named(plan, object, store);
        undone.into_iter().flatten().chain(named).filter(|o| *o != object).for_each(|o| {
            self.guess_since(o, |s| _ = s.things.insert(object));
        });
    }

    /// What `object`'s rows name that `plan` binds, if it can do anything to others.
    pub(super) fn guess_named(&self, plan: &Plan, object: ObjectId, store: &SimStore) {
        named(plan, object, store).into_iter().for_each(|o| self.guess(o));
    }

    /// What a call did for objects of which something was a guess is one too, wherever it went.
    pub(super) fn follow(&self, plan: &Plan, done: &Done, made_by: &[(ObjectId, ObjectId)]) {
        if !plan.calls.is_empty() {
            done.theirs.iter().filter(|(_, by)| self.is_guess(*by)).for_each(|(o, by)| self.guess_by(*o, *by));
        }
        let gave = done.gave.iter().map(|g| (g.by, &g.cmds)).chain(done.given.iter().map(|g| (g.object, &g.cmds)));
        for (by, cmds) in gave.filter(|(by, _)| self.is_guess(*by)) {
            for (c, o) in cmds.iter().filter_map(|c| Some((c, target(c)?))) {
                match c {
                    // It is gone now, or isn't: that leaves its cell open.
                    Cmd::Destroy { .. } => self.guess_since(o, |s| _ = s.things.insert(by)),
                    _ => self.guess_by(o, by),
                }
            }
        }
        for (made, by) in made_by {
            if self.is_guess(*by) {
                self.guess_since(*made, |s| _ = s.things.insert(*by));
            }
        }
    }
}

/// The objects here that `object`'s rows name that `plan` binds; none if `plan` can't do anything to others.
pub(super) fn named(plan: &Plan, object: ObjectId, store: &SimStore) -> BTreeSet<ObjectId> {
    let mut out = BTreeSet::new();
    if plan.calls.is_empty() && !plan.creates && !plan.physics && plan.sets.is_empty() {
        return out;
    }
    for b in plan.bound.iter().filter(|b| b.id != pose::ID) {
        let (Some(desc), Some(row)) = (store.registry().get(b.id), store.get_raw(b.id, object)) else { continue };
        for f in desc.fields().iter().filter(|f| f.kind == pe_sim::FieldKind::ObjectRef) {
            let at = f.offset as usize;
            let ids = row[at..at + 16 * f.count as usize].as_chunks::<16>().0;
            out.extend(ids.iter().map(|b| object_of(*b)).filter(|id| store.exists(*id)));
        }
    }
    out
}

/// The object a command changes, if there is one already.
pub(super) fn target(c: &Cmd) -> Option<ObjectId> {
    match *c {
        Cmd::Destroy { id: object, .. } | Cmd::Velocity { object, .. } | Cmd::Place { body: object, .. } => {
            Some(object)
        }
        Cmd::Set(ref s) => Some(s.object()),
        Cmd::Create { .. } | Cmd::Copy { .. } | Cmd::Emit { .. } | Cmd::Draw { .. } => None,
    }
}
