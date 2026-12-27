//! (Regions, step R) What scripts did, told to whoever needs a part of it and can't work it out (logic.md 3.6b, world-model.md
//! 3.5b): a button here and its gate 1 km away. It takes the way of the things that come near ([`super::telling`]), with their
//! hashes, corrections and answers to what got lost.
//!
//! - **A run in the step of `f` is told as of `f + 1`,** like a thing that this step brought near: a statement for a frame counts
//!   what was told up to it.
//! - **Told are those who need its object, or something it did something to, however far that went on,** unless they have the object and all that the run
//!   asked for, and have had it long enough to have loaded it: then they run it themselves. It follows from the signed
//!   presences. Where something that isn't here lies nobody here knows, so of what a script does to that by `ctx.tell`
//!   everybody else is told. Whoever has nothing of it keeps it and steps nothing again.
//! - **Nothing told isn't nothing done.** Whoever has an object and can't run a script there is first told that somebody speaks
//!   for it ([`SPEAKS`]): from then on what isn't told did nothing. Each one's word counts for as long as they have its place.
//! - **Everybody tells it who has the object's place** and ran it with nothing that is a guess.
//! - **It's put in where the run would have been,** in every step of that frame, and only where that can't be done here
//!   ([`crate::logic::Elsewhere`]). So nobody can say anything of a run that others can work out.
//! - **It goes on from there.** What came of a call by `ctx.tell` is told apart from the run ([`Word`]), by whoever has the object
//!   it was on: whoever made it may not have that. Everybody who has it says the same by one name, so it counts once. It is told
//!   as of the same frame as the run, so a statement for that frame waits for it like for the run itself.
//! - **It costs what ran** and what it asked for, and all that scripts ask for here when somebody signs another place. At rest
//!   nothing.
//!
//! - **What it cost is told with it** (logic.md 4.5), also where nothing of it happened since its cell ran out: so that cell runs out
//!   in the same step for everybody. Silence says that it did nothing for no more than a fixed price.
//!
//! **Not here yet:** a method that runs
//! on something here and asks for something that isn't leaves it a guess. Whoever is linked to a place ([`super::linking`])
//! counts like somebody who is there, but for a search around it.

use pe_core::IdMap;
use pe_core::coords::CellKey;
use pe_seams::presence::{Presences, read_cell, write_cell};
use pe_seams::told::{MAX_STATE, RUN, SPEAKS, state_hash};
use pe_seams::who_needs::{Players, Present, Roll, Signed, speaker};
use pe_world::World;
use pe_world::here::Found;
use pe_world::places::Places;
use pe_world::ran::{Asked, Called, Outcome as Did, RunOf, Way, told_in, ways};

use super::cells::ArriveError;
use super::telling::{HearError, Near, Tell};
use super::*;
use crate::logic::Elsewhere;

/// More calls within each other than a script can make (pe-logic's `MAX_CHAIN` is 8).
const DEEPEST: u8 = 16;

/// What each run on an object asked for the last time, by script and system.
type Asks = BTreeMap<(Hash, u32), Asked>;

/// What this machine knows at the start of a frame of the scripts here that ask for something beyond their objects.
#[derive(Clone, Default)]
pub(super) struct Known {
    asks: IdMap<Arc<Asks>>,
    /// The objects whose scripts ask for each thing, by the thing's own id and by what it is a part of.
    askers: IdMap<Arc<BTreeMap<ObjectId, ()>>>,
    /// Who is told every run on an object that they can't do.
    spoken_to: IdMap<Arc<BTreeMap<MemberKey, ()>>>,
}

impl Known {
    fn is_empty(&self) -> bool {
        self.asks.is_empty() && self.spoken_to.is_empty()
    }

    /// `run` asked for this. What it doesn't ask for any more stays among the askers until the object goes: then it is looked at
    /// once too often.
    fn asked(&mut self, run: &RunOf, asked: &Asked, places: &Places) {
        let key = (run.script, run.system);
        let of = self.asks.get(&run.object);
        if of.and_then(|a| a.get(&key)) == Some(asked) {
            return;
        }
        let mut of = of.map(|a| (**a).clone()).unwrap_or_default();
        of.insert(key, asked.clone());
        self.asks.insert(run.object, Arc::new(of));
        for &x in &asked.things {
            let thing = places.home(x).and_then(|h| h.thing).filter(|t| *t != x);
            for x in [Some(x), thing].into_iter().flatten() {
                let by = self.askers.get(&x);
                if by.is_none_or(|by| !by.contains_key(&run.object)) {
                    let mut by = by.map(|b| (**b).clone()).unwrap_or_default();
                    by.insert(run.object, ());
                    self.askers.insert(x, Arc::new(by));
                }
            }
        }
    }

    /// Whether a script on `object` asked for `id` in its last run there; `None` if none asked for anything.
    pub(super) fn asks_for(&self, object: ObjectId, id: ObjectId) -> Option<bool> {
        Some(self.asks.get(&object)?.values().any(|a| a.things.contains(&id)))
    }

    /// `o` is gone.
    fn forget(&mut self, o: ObjectId) {
        self.spoken_to.remove(&o);
        let Some(asks) = self.asks.remove(&o) else { return };
        for x in asks.values().flat_map(|a| &a.things) {
            if let Some(by) = self.askers.get(x).filter(|by| by.contains_key(&o)) {
                let mut by = (**by).clone();
                by.remove(&o);
                match by.is_empty() {
                    true => drop(self.askers.remove(x)),
                    false => drop(self.askers.insert(*x, Arc::new(by))),
                }
            }
        }
    }
}

/// What somebody says of a run, or of a call in it that was told.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Word {
    run: RunOf,
    /// Where the call is in the run; empty for the run itself.
    way: Way,
    /// The run's object, or the one that the call was on. Whoever says it has that.
    on: ObjectId,
    did: Did,
}

impl Word {
    /// Whether somebody says it whose word on what it cost counts.
    pub(super) fn vouched_for(&mut self, yes: bool) {
        self.did.cost.claimed &= !yes;
    }

    /// What it may have done something to. Of a call its own object isn't among it: whoever has that ran the method.
    fn targets(&self) -> impl Iterator<Item = ObjectId> + '_ {
        let own = (!self.way.is_empty()).then_some(self.on);
        self.did.targets().filter(move |x| Some(*x) != own)
    }
}

/// Who says since when that they speak for an object, or no more.
type Spoken = BTreeMap<ObjectId, BTreeMap<MemberKey, BTreeSet<(Frame, bool)>>>;

#[derive(Default)]
struct Heard {
    /// By the step they ran in, and by name.
    runs: BTreeMap<Frame, BTreeMap<ObjectId, Word>>,
    spoken: Spoken,
    /// Who told what of `spoken`, by the frame and the name it was told by, as far as it can be taken back.
    told: BTreeMap<(Frame, ObjectId), (ObjectId, bool, BTreeSet<MemberKey>)>,
}

/// What others said of runs elsewhere, one for the live line and each copy that steps beside it, as the arrivals are
/// ([`super::cells::Arrivals`]).
#[derive(Clone, Default)]
pub(super) struct Said(Arc<std::sync::RwLock<Heard>>);

impl Said {
    fn read(&self) -> std::sync::RwLockReadGuard<'_, Heard> {
        self.0.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Heard> {
        self.0.write().unwrap_or_else(|e| e.into_inner())
    }

    /// Forgets the runs of the steps before `f`, which are never stepped again. Of who speaks, the last word stays.
    pub(super) fn forget_below(&self, f: Frame) {
        let old = {
            let h = self.read();
            let first = [h.runs.keys().next().copied(), h.told.keys().next().map(|k| k.0)];
            first.into_iter().flatten().any(|at| at < f)
        };
        if !old {
            return;
        }
        let mut h = self.write();
        h.runs = h.runs.split_off(&f);
        let kept = h.told.split_off(&(f, ObjectId::from_u128(0)));
        let gone = std::mem::replace(&mut h.told, kept);
        for o in gone.into_values().map(|(o, ..)| o) {
            let Some(by) = h.spoken.get_mut(&o) else { continue };
            for words in by.values_mut() {
                if let Some(last) = words.range(..(f, false)).next_back().copied() {
                    *words = words.split_off(&last);
                    if !last.1 {
                        words.remove(&last);
                    }
                }
            }
            by.retain(|_, words| !words.is_empty());
            if by.is_empty() {
                h.spoken.remove(&o);
            }
        }
    }

    /// Who has given their word for something.
    pub(super) fn speakers(&self) -> BTreeSet<MemberKey> {
        self.read().spoken.values().flat_map(|by| by.keys().copied()).collect()
    }

    /// `who` left, or came back with a new game at `since`: their word of before counts no more.
    pub(super) fn forget(&self, who: &MemberKey, since: Frame) {
        let mut h = self.write();
        h.spoken.retain(|_, by| {
            if let Some(words) = by.get_mut(who) {
                *words = words.split_off(&(since, false));
                if words.is_empty() {
                    by.remove(who);
                }
            }
            !by.is_empty()
        });
        h.told.retain(|(at, _), (_, _, by)| {
            if *at < since {
                by.remove(who);
            }
            !by.is_empty()
        });
    }
}

impl Heard {
    /// Whether one of those that `there` holds for speaks for `o` in the step of `f`.
    fn speaks(&self, o: ObjectId, f: Frame, there: impl Fn(&MemberKey) -> bool) -> bool {
        let speaks = |words: &BTreeSet<(Frame, bool)>| {
            words.range(..=(f, true)).next_back().is_some_and(|w| w.1) || words.contains(&(f.next(), true))
        };
        self.spoken.get(&o).is_some_and(|by| by.iter().any(|(who, words)| speaks(words) && there(who)))
    }
}

/// The name that a run is told by, in place of a thing's, or a call in it.
fn name_of(run: &RunOf, way: &[u32]) -> ObjectId {
    let mut b = [&run.script.0[..], &run.system.to_le_bytes(), &run.object.to_u128().to_le_bytes()].concat();
    way.iter().for_each(|n| b.extend(n.to_le_bytes()));
    named("pe.told.run.v1", &b)
}

/// The name of the word that somebody speaks for `o`, or no more.
fn name_of_word(o: ObjectId, speaks: bool) -> ObjectId {
    named("pe.told.speaks.v1", &[&o.to_u128().to_le_bytes()[..], &[u8::from(speaks)]].concat())
}

fn named(context: &str, bytes: &[u8]) -> ObjectId {
    let hash = Hash::of(context, bytes);
    ObjectId::from_u128(u128::from_le_bytes(*hash.0.first_chunk().expect("a hash has 32 bytes")))
}

/// [`RUN`], the script, the system, the object, where in the run it is and on which object, the cell that lies in, and what it did.
fn run_bytes(w: &Word, cell: &CellKey, did: &Did) -> Vec<u8> {
    let mut out = vec![RUN];
    out.extend(w.run.script.0);
    out.extend(w.run.system.to_le_bytes());
    out.extend(w.run.object.to_u128().to_le_bytes());
    out.push(w.way.len() as u8);
    w.way.iter().for_each(|n| out.extend(n.to_le_bytes()));
    if !w.way.is_empty() {
        out.extend(w.on.to_u128().to_le_bytes());
    }
    write_cell(&mut out, cell);
    out.extend(did.to_bytes());
    out
}

/// [`run_bytes`], at most `most`. If all of it is more, only what it did something to, which is a guess then for whoever is told:
/// silence would say that it did nothing. `None` if even that is too much.
fn told_bytes(w: &Word, cell: &CellKey, most: usize) -> Option<Vec<u8>> {
    let all = w.did.may_be_read().then(|| run_bytes(w, cell, &w.did));
    all.filter(|b| b.len() <= most).or_else(|| {
        let much = Did { on: w.targets().collect(), ..w.did.too_much() };
        much.may_be_read().then(|| run_bytes(w, cell, &much)).filter(|b| b.len() <= most)
    })
}

/// [`run_bytes`] without its first.
fn read_run(mut b: &[u8]) -> Option<(Word, CellKey)> {
    fn take<const N: usize>(b: &mut &[u8]) -> Option<[u8; N]> {
        let (one, rest) = b.split_first_chunk::<N>()?;
        *b = rest;
        Some(*one)
    }
    fn id(b: &mut &[u8]) -> Option<ObjectId> {
        Some(ObjectId::from_u128(u128::from_le_bytes(take(b)?)))
    }
    let script = Hash(take(&mut b)?);
    let system = u32::from_le_bytes(take(&mut b)?);
    let object = id(&mut b)?;
    let [deep] = take(&mut b)?;
    if deep > DEEPEST {
        return None;
    }
    let way: Way = (0..deep).map(|_| take(&mut b).map(u32::from_le_bytes)).collect::<Option<_>>()?;
    let on = if way.is_empty() { object } else { id(&mut b)? };
    let cell = read_cell(&mut b)?;
    let mut did = Did::from_bytes(b)?;
    // Until it is known who says so ([`ReplicaImpl::vouch_for_run`]).
    did.cost.claimed = !did.cost.is_none();
    // What is said of a call begins with that one, and says nothing but calls.
    let fits = way.is_empty()
        || did.too_much
        || did.rows.is_empty()
            && did.commands.is_empty()
            && did.cost.is_none()
            && did.calls.first().is_some_and(|c| c.on == on && c.told)
            && did.calls.iter().skip(1).all(|c| c.within.is_some());
    fits.then_some((Word { run: RunOf { script, system, object }, way, on, did }, cell))
}

/// [`SPEAKS`], the object, and whether from now on or no longer.
fn word_bytes(o: ObjectId, speaks: bool) -> Vec<u8> {
    [&[SPEAKS][..], &o.to_u128().to_le_bytes(), &[u8::from(speaks)]].concat()
}

fn read_word(b: &[u8]) -> Option<(ObjectId, bool)> {
    let (o, rest) = b.strip_prefix(&[SPEAKS])?.split_first_chunk::<16>()?;
    let o = ObjectId::from_u128(u128::from_le_bytes(*o));
    matches!(rest, [0 | 1]).then(|| (o, rest[0] == 1))
}

/// A frame's start, for who can run what: only what somebody has had since `long` counts as theirs.
struct Then<'a> {
    world: &'a World,
    near: &'a Near,
    roll: &'a Roll,
    long: Frame,
}

impl Then<'_> {
    fn by(&self, since: Option<Frame>) -> Signed<'_> {
        Signed { now: &self.near.present, roll: self.roll, since }
    }

    /// Who needs `x`, whether they have it yet or not.
    fn needs(&self, x: ObjectId) -> Players {
        self.near.needs(x, self.roll, None).unwrap_or(Players::NONE)
    }

    /// Who may need `x`, to which something was done: everybody if it lies nowhere, and also if it isn't here, as after a
    /// `ctx.tell`, since nobody here knows where it is. One that is only a guess here counts likewise: its method may have
    /// ended for want of something that others have, and then nobody here knows what it goes on to.
    fn may_need(&self, x: ObjectId) -> Players {
        let nowhere = self.near.places.home(x).is_some_and(|h| h.thing.is_none());
        if nowhere || self.world.find(x) == Found::NotHere || self.world.open().things.contains_key(&x) {
            return self.near.present.ranges().filter_map(|(who, _)| self.roll.place(who)).collect();
        }
        self.needs(x)
    }

    /// Who has `x`, or knows that it is gone.
    fn has(&self, x: ObjectId) -> Players {
        if let Some(who) = self.near.needs(x, self.roll, Some(self.long)) {
            return who;
        }
        match self.world.find(x) {
            // It lies nowhere, so everybody has it. Or it's new since: whoever could run what made it has it.
            Found::Here => Players::ALL,
            Found::Gone { .. } => {
                self.world.went_from(x).map_or(Players::ALL, |c| self.by(Some(self.long)).in_cell(&c))
            }
            Found::Never | Found::NotHere => Players::NONE,
        }
    }

    fn at(&self, x: ObjectId) -> Option<Pos> {
        let places = &self.near.places;
        Some(places.thing(places.home(x)?.thing?)?.at?.pos)
    }

    /// Who can run something on `o` that asks for this.
    fn can(&self, o: ObjectId, asked: &Asked) -> Players {
        let all = asked.things.iter().fold(self.has(o), |all, &x| if all.is_empty() { all } else { all & self.has(x) });
        if asked.around <= 0.0 || all.is_empty() {
            return all;
        }
        let Some(at) = self.at(o) else { return Players::NONE };
        // A method looks around its own object.
        let on = asked.things.iter().filter_map(|&x| self.at(x)).map(|p| p.dist2(&at).sqrt()).fold(0.0, f64::max);
        let far = f64::from(asked.around) + on;
        let to = |d: f64| at.checked_add(Offset([d; 3])).unwrap_or(at);
        let (lo, hi) = (to(-far), to(far));
        let has = |p: &usize| {
            let range = self.roll.key(*p).and_then(|m| self.near.present.range(&m));
            range.is_some_and(|r| r.covers(lo, hi, self.long))
        };
        all.places().filter(has).collect()
    }

    fn cell(&self, o: ObjectId) -> Option<CellKey> {
        self.near.places.cell(o)
    }
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// What the logic stages of `f` are to know of runs elsewhere, and of what stands still; `None` in a world without ranges.
    pub(super) fn said_of(&self, f: Frame) -> Option<Arc<Elsewhere>> {
        let stands = self.what_stands();
        let Some(world) = self.world.pe_world().filter(|w| self.telling.on() && w.has_ranges()) else {
            let nobody = |stands| Elsewhere {
                runs: Default::default(),
                spoken_for: Box::new(|_| false),
                others: None,
                stands: Some(stands),
                tells: false,
            };
            return stands.map(|s| Arc::new(nobody(s)));
        };
        let said = self.cells.arrivals.7.clone();
        let runs = {
            let said = said.read();
            let all = || said.runs.get(&f).into_iter().flat_map(|of| of.values());
            let mut calls: BTreeMap<RunOf, BTreeMap<Way, (ObjectId, Did)>> = BTreeMap::new();
            for w in all().filter(|w| !w.way.is_empty()) {
                calls.entry(w.run).or_default().insert(w.way.clone(), (w.on, w.did.clone()));
            }
            let of = |w: &Word| calls.get(&w.run).map_or_else(|| w.did.clone(), |calls| w.did.with_told(calls));
            all().filter(|w| w.way.is_empty()).map(|w| (w.run, Some(of(w)))).collect()
        };
        let (present, places): (Presences, Places) = (world.presences(), world.places());
        let spoken_for = Box::new(move |o: ObjectId| {
            let Some(cell) = places.cell(o) else { return false };
            said.read().speaks(o, f, |who| present.has(who, &cell))
        });
        Some(Arc::new(Elsewhere { runs, spoken_for, others: self.as_it_was(f), stands, tells: true }))
    }

    /// After the step that led to `next`: what its scripts did, for whoever can't run them, and for whom this machine speaks.
    pub(super) fn note_runs(&mut self, next: Frame) -> Vec<Tell> {
        let ran = std::mem::take(&mut self.ran);
        self.telling.has_room(next, ran.room);
        let Some(me) = self.telling.me else { return Vec::new() };
        let Some(world) = self.world.pe_world().filter(|w| w.has_ranges()) else { return Vec::new() };
        let Some(now) = self.telling.near.get(&next) else { return Vec::new() };
        if ran.runs.is_empty() && ran.onward.is_empty() && now.runs.is_empty() {
            return Vec::new();
        }
        let (mut now, roll) = (now.clone(), self.telling.roll.clone());
        let was = next.0.checked_sub(1).and_then(|f| self.telling.near.get(&Frame(f))).cloned();
        let Some(mine) = roll.place(&me) else { return Vec::new() };
        let long = |f: Frame| Frame(f.0.saturating_sub(self.telling.loads_for));
        let names = |p: Players| -> Vec<MemberKey> { p.places().filter_map(|p| roll.key(p)).collect() };
        let mut out: Vec<Tell> = Vec::new();
        let mut lost = 0;
        let tell = |what, who, speaks, state: Vec<u8>| Tell {
            at: next,
            what,
            who,
            asked: Vec::new(),
            open: false,
            speaks,
            hash: state_hash(&state),
            state: state.into(),
            leap: None,
        };
        if let Some(was) = &was {
            let then = Then { world, near: was, roll: &roll, long: long(next) };
            let open = &world.open().things;
            // Each with all that anything was done to by it or by what came of it, however far that went: whoever is told of a call
            // can do nothing with it without the run that it was made in.
            let mut words: Vec<(Word, BTreeSet<ObjectId>)> = Vec::new();
            // Of a method that ran on a guess nobody can say what it did.
            let mut told = |run: RunOf, calls: &[Called], first: &[u32]| {
                let ways = ways(calls, first);
                let mut from = 0;
                let all = told_in(calls, first).into_iter().map(|(way, did)| {
                    // They are in the order of `calls`, and what came of one comes right after it.
                    from += ways[from..].iter().take_while(|w| **w != way).count();
                    let of = calls[from..].iter().zip(&ways[from..]).take_while(|(_, w)| w.starts_with(&way));
                    let of = of.map(|(c, _)| c);
                    let on = did.calls[0].on;
                    // Whoever has that ran the method.
                    let reach = of.flat_map(|c| c.hits.iter().copied().chain([c.on])).filter(|x| *x != on).collect();
                    (Word { run, way, on, did }, reach)
                });
                words.extend(all.filter(|(w, _)| !open.contains_key(&w.on)));
            };
            ran.runs.iter().for_each(|(run, did)| told(*run, &did.calls, &[0]));
            ran.onward.iter().for_each(|((run, way), calls)| told(*run, calls, way));
            let itself = ran.runs.iter().filter(|(_, did)| !did.is_nothing());
            words.extend(itself.map(|(&run, did)| {
                let (reach, did) = (did.targets().collect(), did.without_told());
                (Word { run, way: Way::new(), on: run.object, did }, reach)
            }));
            for (w, reach) in &words {
                let Some(cell) = then.cell(w.on) else { continue };
                let there = then.by(None).in_cell(&cell);
                if !there.has(mine) {
                    continue;
                }
                let own = if w.way.is_empty() { then.needs(w.on) } else { Players::NONE };
                let needs = reach.iter().fold(own, |all, x| all | then.may_need(*x));
                let others = needs & !Players::one(mine);
                if others.is_empty() {
                    continue;
                }
                let can = then.can(w.on, &w.did.asked);
                let who = others & !can;
                if who.is_empty() {
                    continue;
                }
                let Some(state) = told_bytes(w, &cell, MAX_STATE) else {
                    lost += 1;
                    continue;
                };
                let first = speaker(&then.by(None), there & can, &cell);
                let what = name_of(&w.run, &w.way);
                out.push(tell(what, names(who), first.is_none_or(|p| p == mine), state));
            }
        }

        // For whom it speaks: asked again for what ran, for what asks for something that is elsewhere now, and for all once
        // somebody has another place or has had one for long enough.
        let mut again: BTreeSet<ObjectId> = ran.runs.keys().map(|r| r.object).collect();
        ran.runs.iter().for_each(|(run, did)| now.runs.asked(run, &did.asked, &now.places));
        let loaded =
            |came: &Frame| (came.0..=came.0 + 2).contains(&(next.0.saturating_sub(self.telling.loads_for) + 1));
        let all = was.as_ref().is_none_or(|was| was.present != now.present || now.came.values().any(loaded));
        if all {
            again.extend(now.runs.asks.keys());
        } else if let Some(was) = &was {
            let (homes, things) = now.places.differ(&was.places);
            for x in homes.into_iter().chain(things) {
                again.extend(now.runs.asks.get(&x).map(|_| x));
                again.extend(now.runs.askers.get(&x).into_iter().flat_map(|by| by.keys()));
            }
        }
        // What is a guess here nobody can rely on.
        let open = &world.open().things;
        again.extend(now.runs.spoken_to.keys().filter(|o| !open.is_empty() && open.contains_key(o)));
        let mut runs = std::mem::take(&mut now.runs);
        let then = Then { world, near: &now, roll: &roll, long: long(next) };
        for o in again {
            let Some(cell) = then.cell(o) else {
                runs.forget(o);
                continue;
            };
            let there = then.by(None).in_cell(&cell);
            let mut who = Players::NONE;
            if there.has(mine) && !open.contains_key(&o) {
                let others = then.needs(o) & !Players::one(mine);
                let asks = runs.asks.get(&o).filter(|_| !others.is_empty());
                let can = asks.into_iter().flat_map(|a| a.values()).fold(Players::ALL, |all, a| all & then.can(o, a));
                who = others & !can;
            }
            let who: BTreeMap<MemberKey, ()> = names(who).into_iter().map(|m| (m, ())).collect();
            let before = runs.spoken_to.get(&o).map(|w| (**w).clone()).unwrap_or_default();
            if who == before {
                continue;
            }
            let first = speaker(&then.by(None), there, &cell).is_none_or(|p| p == mine);
            for (speaks, now, not) in [(true, &who, &before), (false, &before, &who)] {
                let to: Vec<MemberKey> = now.keys().filter(|m| !not.contains_key(*m)).copied().collect();
                // Nobody is left to hear it.
                let to: Vec<MemberKey> = to.into_iter().filter(|m| then.near.present.range(m).is_some()).collect();
                if !to.is_empty() {
                    out.push(tell(name_of_word(o, speaks), to, first, word_bytes(o, speaks)));
                }
            }
            match who.is_empty() {
                true => drop(runs.spoken_to.remove(&o)),
                false => drop(runs.spoken_to.insert(o, Arc::new(who))),
            }
        }
        now.runs = runs;
        self.telling.near.insert(next, now);
        let c = &mut self.telling.counts;
        (c.made, c.lost) = (c.made + out.len() as u64, c.lost + lost);
        c.bytes += out.iter().map(|t| t.state.len() as u64).sum::<u64>();
        out
    }

    /// A run that `teller` told, from its bytes without the first; `Ok(None)` if they aren't where it ran.
    pub(super) fn read_run(
        &self,
        teller: &MemberKey,
        at: Frame,
        what: ObjectId,
        bytes: &[u8],
    ) -> Result<Option<Word>, HearError> {
        let (word, cell) = read_run(bytes).ok_or(HearError::Another)?;
        if name_of(&word.run, &word.way) != what || at == Frame(0) {
            return Err(HearError::Another);
        }
        let then = self.ring.at_or_before(Frame(at.0 - 1)).and_then(|(_, k)| W::saved_world(&k.world));
        let there = |w: &World| {
            // Of an object that is here its place isn't taken from what they say.
            let cell = w.places().cell(word.on).unwrap_or(cell);
            w.presences().has(teller, &cell)
        };
        let there = then.is_some_and(there) || self.world.pe_world().is_some_and(there);
        Ok(there.then_some(word))
    }

    /// Whether somebody whose word counts alone ([`Self::vouches`]) said this of a run. What it cost a guest could have made up, to use
    /// up a cell's budget.
    pub(super) fn run_is_vouched_for(&self, at: Frame, what: ObjectId, hash: Hash) -> bool {
        let said = self.telling.heard_at(at, what);
        said.into_iter().any(|(who, h)| h == hash && self.vouches(&who, at))
    }

    /// The run went in already. If only now somebody tells it whose word on its cost counts, that counts from now on, and its step is
    /// done again if anything can come out otherwise: not as long as every cell had that much left.
    pub(super) fn vouch_for_run(&mut self, at: Frame, what: ObjectId, hash: Hash) {
        let Some(step) = at.0.checked_sub(1).map(Frame) else { return };
        let cost = |h: &Heard| h.runs.get(&step).and_then(|of| of.get(&what)).map(|w| w.did.cost);
        let Some(cost) = cost(&self.cells.arrivals.7.read()).filter(|c| c.claimed) else { return };
        if !self.run_is_vouched_for(at, what, hash) {
            return;
        }
        let same = !cost.failed && self.telling.takes_room(at, cost.ran + cost.acts);
        // Too late to be stepped again it changes nothing.
        if !same && self.may_begin_at(step).is_err() {
            return;
        }
        if let Some(w) = self.cells.arrivals.7.write().runs.get_mut(&step).and_then(|of| of.get_mut(&what)) {
            w.did.cost.claimed = false;
        }
        if !same {
            self.telling.counts.vouched_again += 1;
            self.begin_again_at(step);
        }
    }

    /// Whether what is said of a run can do anything here in `step`: its object is here or something it did something to, now or then,
    /// with all else that is said of it. Whoever told it may not know where those are, and tells everybody.
    fn concerns(&self, step: Frame, word: &Word) -> bool {
        let then = self.ring.at_or_before(step).and_then(|(_, k)| W::saved_world(&k.world));
        let mut worlds = then.into_iter().chain(self.world.pe_world());
        let said = self.cells.arrivals.7.read();
        let of = said.runs.get(&step).into_iter().flat_map(|of| of.values()).filter(|w| w.run == word.run);
        let all: BTreeSet<ObjectId> = of.chain([word]).flat_map(|w| w.targets().chain([w.run.object])).collect();
        worlds.any(|w| all.iter().any(|x| w.find(*x) == Found::Here))
    }

    /// The step before `at` is stepped again with this run in it, if it can do anything here. If not, it is only kept, for when
    /// something it concerns is loaded from before that.
    pub(super) fn put_in_run(&mut self, at: Frame, what: ObjectId, run: Word) -> Result<(), ArriveError> {
        let step = Frame(at.0 - 1);
        let concerns = self.concerns(step, &run);
        match self.may_begin_at(step) {
            Err(_) if !concerns => return Ok(()),
            may => may?,
        }
        self.cells.arrivals.7.write().runs.entry(step).or_default().insert(what, run);
        if concerns {
            self.begin_again_at(step);
        }
        Ok(())
    }

    /// Takes a run back that was put in. `false` if there's none of that name.
    pub(super) fn take_back_run(&mut self, at: Frame, what: ObjectId) -> bool {
        let Some(step) = at.0.checked_sub(1).map(Frame) else { return false };
        let gone = {
            let mut h = self.cells.arrivals.7.write();
            let gone = h.runs.get_mut(&step).and_then(|of| of.remove(&what));
            h.runs.retain(|_, of| !of.is_empty());
            gone
        };
        if gone.as_ref().is_some_and(|run| self.concerns(step, run)) {
            self.begin_again_at(step);
        }
        gone.is_some()
    }

    /// Whether [`Self::hear_who_speaks`] takes the word in `state`, which was told by the name `what`.
    pub(super) fn takes_word(&self, what: ObjectId, state: &[u8]) -> bool {
        read_word(state).is_some_and(|(o, speaks)| name_of_word(o, speaks) == what)
    }

    /// What was heard by the name `what` at `at` may be who speaks for something, or was: that is kept for each of them.
    pub(super) fn hear_who_speaks(&mut self, at: Frame, what: ObjectId) {
        let words = self.telling.words(at, what);
        let words = words.filter(|(_, (o, speaks))| name_of_word(*o, *speaks) == what);
        let mut now: Option<(ObjectId, bool, BTreeSet<MemberKey>)> = None;
        for (who, (o, speaks)) in words {
            now.get_or_insert_with(|| (o, speaks, BTreeSet::new())).2.insert(who);
        }
        let key = (at, what);
        let changed = {
            let mut h = self.cells.arrivals.7.write();
            let before = h.told.remove(&key);
            if before.is_none() && now.is_none() {
                return;
            }
            let (o, speaks) = before.as_ref().or(now.as_ref()).map(|w| (w.0, w.1)).expect("one of them");
            let of = |w: &Option<(ObjectId, bool, BTreeSet<MemberKey>)>| {
                w.as_ref().map_or_else(BTreeSet::new, |w| w.2.clone())
            };
            let (old, new) = (of(&before), of(&now));
            for who in old.difference(&new) {
                if let Some(words) = h.spoken.get_mut(&o).and_then(|by| by.get_mut(who)) {
                    words.remove(&(at, speaks));
                }
            }
            for who in new.difference(&old) {
                h.spoken.entry(o).or_default().entry(*who).or_default().insert((at, speaks));
            }
            if let Some(now) = now {
                h.told.insert(key, now);
            }
            // Only what is a guess can become sure by it, and only what they spoke for a guess again.
            let guess = self.world.pe_world().is_some_and(|w| w.open().things.contains_key(&o));
            old != new && (guess || !speaks || !old.is_subset(&new))
        };
        let step = Frame(at.0.saturating_sub(1));
        // Older than anything that is stepped again: it counts from the next step on.
        if changed && self.may_begin_at(step).is_ok() {
            self.begin_again_at(step);
        }
    }
}

impl super::telling::Telling {
    /// What each teller said by this name of who speaks for what.
    fn words(&self, at: Frame, what: ObjectId) -> impl Iterator<Item = (MemberKey, (ObjectId, bool))> + '_ {
        self.said_at(at, what).filter_map(|(who, state)| Some((who, read_word(state)?)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    /// What is told comes back from its bytes, and cut short it is nothing.
    #[test]
    fn what_is_told_of_a_run_comes_back() {
        let run = RunOf { script: Hash([7; 32]), system: 3, object: oid(9 << 80) };
        let cell = CellKey { level: -5, c: [3, -4, 70_000] };
        let word = |way: Way, on: u128, did: Did| Word { run, way, on: oid(on), did };
        let call = |within: Option<u32>, on: u128| {
            let (args, hits, asked) = (vec![1], BTreeSet::new(), Asked::default());
            Called { within, slot: 0, on: oid(on), args, told: true, hits, asked }
        };
        let rows = Did { rows: vec![("Door".into(), vec![1, 2])], turn: 4, ..Did::default() };
        let calls = Did { calls: vec![call(None, 5), call(Some(0), 6)], ..Did::default() };
        for w in [word(vec![], 9 << 80, rows.clone()), word(vec![1, 0], 5, calls.clone())] {
            let b = run_bytes(&w, &cell, &w.did);
            assert!((1..b.len()).all(|n| read_run(&b[1..n]).is_none()));
            assert_eq!((b[0], read_run(&b[1..])), (RUN, Some((w, cell))));
        }
        // On another object than it says, and a call that has rows.
        for w in [word(vec![1, 0], 6, calls), word(vec![1], 5, rows)] {
            assert_eq!(read_run(&run_bytes(&w, &cell, &w.did)[1..]), None);
        }
        assert_ne!(name_of(&run, &[]), name_of(&run, &[0]));
        let on = BTreeSet::from([oid(4)]);
        let did = Did { rows: vec![("Door".into(), vec![0; 5_000])], on: on.clone(), ..Did::default() };
        let w = word(vec![], 9 << 80, did);
        let read = |most: usize| told_bytes(&w, &cell, most).map(|b| read_run(&b[1..]).expect("a run").0.did);
        assert_eq!(read(6_000).map(|d| (d.too_much, d.rows.len())), Some((false, 1)));
        assert_eq!(read(4_000).map(|d| (d.too_much, d.on)), Some((true, on)));
        assert_eq!(read(20), None);
        for speaks in [false, true] {
            let b = word_bytes(oid(5), speaks);
            assert_eq!(read_word(&b), Some((oid(5), speaks)));
            assert!((0..b.len()).all(|n| read_word(&b[..n]).is_none()));
        }
        assert_ne!(name_of_word(oid(5), true), name_of_word(oid(5), false));
    }

    /// "From frame 10 on" counts for the step of 9, which the runs told as of 10 are of, and "no longer from 20 on" not yet for
    /// that of 19. It goes on counting when what was said is no longer kept, for each one by themselves, and only while they
    /// are there. Red with the word taken as of its own frame, and with the last one forgotten with the rest.
    #[test]
    fn a_word_counts_until_it_is_taken_back() {
        let [a, b] = [1, 2].map(|n| MemberKey([n; 32]));
        let said = Said::default();
        {
            let mut h = said.write();
            for (who, at, speaks) in [(a, 10, true), (a, 20, false), (b, 15, true), (b, 30, false), (a, 31, true)] {
                h.spoken.entry(oid(1)).or_default().entry(who).or_default().insert((Frame(at), speaks));
                let of = (oid(1), speaks, BTreeSet::from([who]));
                h.told.insert((Frame(at), name_of_word(oid(1), speaks)), of);
            }
        }
        let steps = |who: Option<MemberKey>, from: u64| -> Vec<u64> {
            let there = |m: &MemberKey| who.is_none_or(|w| w == *m);
            (from..40).filter(|f| said.read().speaks(oid(1), Frame(*f), there)).collect()
        };
        assert_eq!(steps(Some(a), 0), (9..20).chain(30..40).collect::<Vec<_>>());
        assert_eq!(steps(Some(b), 0), (14..30).collect::<Vec<_>>());
        assert_eq!(steps(None, 0), (9..40).collect::<Vec<_>>());
        assert!(!said.read().speaks(oid(2), Frame(15), |_| true));
        said.forget_below(Frame(18));
        assert_eq!(steps(Some(a), 18), (18..20).chain(30..40).collect::<Vec<_>>());
        said.forget_below(Frame(35));
        assert_eq!((steps(Some(a), 35), steps(Some(b), 35)), ((35..40).collect(), vec![]));
        // Who came back at 31 says so anew: only what is from before that is void.
        said.forget(&a, Frame(31));
        assert_eq!(steps(None, 35), (35..40).collect::<Vec<_>>());
        said.forget(&a, Frame(32));
        assert!(steps(None, 35).is_empty());
    }
}
