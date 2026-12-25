//! (Regions, step R) Looking for a thing by its id that isn't here (world-model.md 3.5c): asking the others, going where they say,
//! and what comes of it if nobody has it.
//!
//! - **Asked is every member this machine can reach,** for what it last saw or was told ([`Whereabouts`]). That says where to
//!   look and never decides anything: the place itself proves what lies there.
//! - **Where that is a place that isn't here, it is loaded** ([`ReplicaImpl::places_sought`]). If the thing isn't in it, whoever
//!   named it is asked again.
//! - **If nobody knows of it,** somebody who is where it is read signs that ([`Looked`]). It is enough if one does, so they
//!   take turns: who has been there longest at once, the next half a second later. An answer that comes twice changes nothing.
//! - **What is signed counts from the step in which it was asked for first,** in the past. So it goes in as what arrives late does
//!   ([`ReplicaImpl::look_for_answers`]): this machine goes back there and steps on with it, once all actions up to that entry are
//!   here, since a removal of its author from before it would take it away again.
//! - **If something is here that was signed as not found,** it is signed that it is, in the same turns.
//! - **It costs what is looked for,** a few times a second. While nothing is, one look at two empty lists.

use pe_core::coords::CellKey;
use pe_seams::told::Seen;
use pe_world::here::Found;
use pe_world::sought::{ANSWER_KEPT_S, Answer, Looked, MOST_LOOKED, SIGNED_WITHIN_S};
use pe_world::whereabouts::{Look, Next, Said as Tells, Searches, Whereabouts};

use super::*;

/// How much later the next one signs, in milliseconds.
const TURN_MS: u64 = 500;

/// How long something signed may take to be in the world before it is signed again.
const SIGNED_MS: u64 = 3_000;

/// How long after the first step in which something was asked for it is signed as not found at the latest, in milliseconds, though
/// a place that it may be in is still on its way: nobody goes back further ([`SIGNED_WITHIN_S`]), and what is a guess since then
/// would stay one. If it turns up in that place, that is signed.
const AT_LATEST_MS: u64 = 8_000;

/// How long such a place is still loaded after that, in milliseconds.
const GOES_ON_MS: u64 = 60_000;

/// How long answers wait for other searches to end, in milliseconds, so that this machine goes back once for all of them.
const TOGETHER_MS: u64 = 1_000;

/// How long what nobody knows of isn't looked for again just to be linked to it, in milliseconds.
const NOWHERE_MS: u64 = 60_000;

/// Which object looks, for what, and since which step, or `None` if that is here after all.
type Row = (ObjectId, ObjectId, Option<Frame>);

/// Why something is looked for.
#[derive(Clone, Copy, Debug)]
struct Want {
    /// The first step in which it was asked for, and where the reader lay in it, before any script ran.
    first: Frame,
    cell: CellKey,
    /// Asked for by [`ReplicaImpl::seek`], and not by a script, which would be a guess.
    kept: bool,
}

/// The answers of [`pe_world::sought`] by the frames they count from, one list for the live line and each copy that steps beside
/// it, like the arrivals ([`super::cells::Arrivals`]).
#[derive(Clone, Debug, Default)]
pub(super) struct Answers(Arc<std::sync::RwLock<BTreeMap<Frame, BTreeSet<Answer>>>>);

impl Answers {
    fn at(&self, f: Frame) -> Vec<Answer> {
        let all = self.0.read().unwrap_or_else(|e| e.into_inner());
        all.get(&f).into_iter().flatten().cloned().collect()
    }

    fn all(&self) -> BTreeSet<Answer> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).values().flatten().cloned().collect()
    }

    fn set(&self, all: BTreeSet<Answer>) {
        let mut by: BTreeMap<Frame, BTreeSet<Answer>> = BTreeMap::new();
        for a in all {
            if let Some(f) = a.of.since {
                by.entry(f).or_default().insert(a);
            }
        }
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = by;
    }

    pub(super) fn forget_below(&self, f: Frame) {
        let mut by = self.0.write().unwrap_or_else(|e| e.into_inner());
        if by.first_key_value().is_some_and(|(at, _)| *at < f) {
            *by = by.split_off(&f);
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Finding {
    pub(super) hints: Whereabouts,
    searches: Searches,
    /// Who else than a script looks for each thing ([`ReplicaImpl::seek`]).
    kept: BTreeMap<ObjectId, BTreeMap<ObjectId, Want>>,
    /// Who looks for each thing now: those, and whoever's script asked and is a guess for that ([`pe_world::open::Open::wants`]).
    readers: BTreeMap<ObjectId, BTreeMap<ObjectId, Want>>,
    /// Those of `places` that somebody waits for, and that aren't only looked in to be linked to.
    waits: BTreeSet<CellKey>,
    /// What nobody knew of, and until when it isn't looked for again just to be linked to it.
    nowhere: BTreeMap<ObjectId, u64>,
    /// All actions up to here are here.
    pub(super) here_to: Frame,
    /// The places to look in.
    places: BTreeSet<CellKey>,
    /// Those that something was signed as not found before they had come, and until when they are looked in.
    late: BTreeMap<CellKey, u64>,
    /// What nobody has.
    due: BTreeSet<Row>,
    /// What there is to sign, since when, and what was signed, when.
    began: BTreeMap<Row, u64>,
    signed: BTreeMap<Row, u64>,
    pub(super) counts: GoneCounts,
}

/// What this machine's player signed as not found, for the log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GoneCounts {
    /// Nobody knew anything of it.
    pub nowhere: u64,
    /// Somebody knew where it is, and that place didn't come in time.
    pub late: u64,
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// The cells that are to be here though nobody at this machine is near them, each with whether a script waits for it.
    pub(super) fn cells_alone(&self) -> Vec<(CellKey, bool)> {
        let Some((w, me)) = self.world.pe_world().zip(self.telling.me) else { return Vec::new() };
        let waited = self.linking.waited();
        let mut out: BTreeMap<CellKey, bool> =
            w.presences().links(&me).map(|(c, _)| (c, waited.contains(&c))).collect();
        let sought = self.finding.places.iter().filter(|c| self.finding.waits.contains(*c) || waited.contains(*c));
        out.extend(sought.map(|c| (*c, true)));
        out.into_iter().collect()
    }

    /// What this machine's player is to be linked to, looked at anew.
    fn look_for_links(&mut self, now_ms: u64) {
        let (Some(w), Some(me)) = (self.world.pe_world().filter(|_| self.world.in_parts()), self.telling.me) else {
            return;
        };
        let scripts = self.runner.as_ref().map(|r| r.asking()).unwrap_or_default();
        let near = self.telling.near(self.frame);
        let asks = |object, id| near.and_then(|n| n.runs.asks_for(object, id));
        self.linking.look(w, &me, scripts, &self.finding.hints, asks, now_ms);
    }

    /// `reader`, an object that is here, refers to `id`, and nobody here knows what became of that. It is looked for until it is
    /// found, or it is agreed that nobody has it.
    pub fn seek(&mut self, reader: ObjectId, id: ObjectId, now_ms: u64) {
        let Some(cell) = self.world.pe_world().and_then(|w| w.places().cell(reader)) else { return };
        let want = Want { first: self.frame, cell, kept: true };
        self.finding.kept.entry(id).or_default().insert(reader, want);
        self.finding.searches.begin(id, now_ms);
    }

    /// Before the first script of the step of `f`: what is known by now not to have been found from then on.
    pub(super) fn put_answers(&mut self, f: Frame) {
        if self.world.in_parts() {
            let all = self.cells.arrivals.8.at(f);
            all.iter().for_each(|a| self.world.put_answer(a));
        }
    }

    /// The end of an advance: what the world says was signed as not found goes in at the step it counts from, by the next advance,
    /// and what it says no longer goes out again.
    pub(super) fn look_for_answers(&mut self) {
        let Some(world) = self.world.pe_world().filter(|_| self.world.in_parts()) else { return };
        let had = self.cells.arrivals.8.all();
        let named = world.signed_answers();
        if had.is_empty() && named.is_empty() {
            return;
        }
        let hz = u64::from(self.world.settings().rate.hz());
        let kept = Frame(self.frame.0.saturating_sub(ANSWER_KEPT_S * hz / 2));
        // An entry that is late, or gone, is stepped with first.
        let settled = self.pending_late_low().is_none();
        let gone = |a: &Answer| settled && a.signed >= kept && a.signed < self.frame && !named.contains(a);
        let tail = self.tail();
        // From before all that is kept here: whoever still has a state from there gives theirs.
        let new = named.iter().filter(|a| a.signed <= self.finding.here_to && a.of.since.is_some_and(|f| f >= tail));
        let mut new: Vec<&Answer> = new.filter(|a| !had.contains(*a)).collect();
        let waits = !self.finding.searches.is_empty()
            && new.iter().all(|a| self.frame.0 < a.signed.0 + TOGETHER_MS * hz / 1_000);
        if waits {
            new.clear();
        }
        let from = had.iter().filter(|a| gone(a)).chain(new.iter().copied()).filter_map(|a| a.of.since).min();
        let Some(from) = from else { return };
        let now = had.iter().filter(|a| !gone(a)).chain(new).cloned().collect();
        self.cells.arrivals.8.set(now);
        // They go in during the step from there, so the state kept for it is without them.
        self.go_back_to(from, "a search came to something else");
    }

    /// The places that something looked for may be in, to be loaded.
    pub fn places_sought(&self) -> &BTreeSet<CellKey> {
        &self.finding.places
    }

    /// What this machine can say of `ids`, for somebody who looks for them.
    pub(super) fn where_these_are(&self, ids: &[ObjectId]) -> Vec<(ObjectId, Option<Seen>)> {
        let Some(w) = self.world.pe_world() else { return Vec::new() };
        let known: BTreeMap<ObjectId, Seen> =
            self.finding.hints.for_others(w, ids.iter().copied()).into_iter().collect();
        ids.iter().map(|id| (*id, known.get(id).copied())).collect()
    }

    pub(super) fn they_saw(&mut self, from: MemberKey, all: Vec<(ObjectId, Option<Seen>)>) {
        let f = &mut self.finding;
        for (id, seen) in all {
            f.searches.said(id, from, seen.map_or(Tells::Unknown, Tells::Seen), &mut f.hints);
        }
    }

    /// Whom to ask for what, of `reached`.
    pub(super) fn whom_to_ask(
        &mut self,
        reached: &BTreeSet<MemberKey>,
        now_ms: u64,
    ) -> BTreeMap<MemberKey, Vec<ObjectId>> {
        self.look_for_links(now_ms);
        let hz = u64::from(self.world.settings().rate.hz());
        let oldest = Self::oldest_signed(self.frame, hz).max(self.tail());
        let f = &mut self.finding;
        let mut asks: BTreeMap<MemberKey, Vec<ObjectId>> = BTreeMap::new();
        let Some(w) = self.world.pe_world() else { return asks };
        f.late.retain(|c, until| now_ms < *until && !w.here().has(c));
        f.places = f.late.keys().copied().collect();
        f.due.clear();
        // What a script asked for stands in the state, so going back takes it away again, and it lasts as long as the guess:
        // a button that is pressed once asks once.
        f.readers.clone_from(&f.kept);
        for (&(reader, id), &(first, cell)) in &w.open().wants {
            let want = Want { first, cell, kept: false };
            let of = f.readers.entry(id).or_default();
            of.entry(reader).and_modify(|w| (w.first, w.kept) = (first.min(w.first), false)).or_insert(want);
        }
        // What scripts ask for is looked for also where somebody says what they did, to be linked to: nobody signs that it isn't found.
        f.nowhere.retain(|_, until| now_ms < *until);
        f.waits = f.places.clone();
        let mut lacked = self.linking.missing(w);
        lacked.retain(|id| !f.nowhere.contains_key(id));
        f.readers.keys().chain(&lacked).for_each(|id| f.searches.begin(*id, now_ms));
        let at_latest = self.frame.0.saturating_sub(AT_LATEST_MS * hz / 1_000);
        for id in f.searches.ids().collect::<Vec<_>>() {
            // Whoever has the answer doesn't look: as early as it could still be had. Of a script's object that went on or was deleted
            // meanwhile the cell it asked in is a guess still, and only what was signed says whether that has its answer.
            let readers = f.readers.entry(id).or_default();
            readers.retain(|r, want| {
                let first = want.first.max(oldest);
                if w.find(*r) == Found::Here {
                    return w.not_found(*r, id).is_none_or(|since| since > first);
                }
                let says = |a: &Answer| {
                    a.of.reader == *r && a.of.since.is_some_and(|since| since <= first) && a.of.ids.contains(&id)
                };
                !want.kept && !w.signed_answers().iter().any(says)
            });
            if let Some(kept) = f.kept.get_mut(&id) {
                kept.retain(|r, _| readers.contains_key(r));
            }
            let look = if readers.is_empty() && !lacked.contains(&id) { Look::Never } else { w.look_for(id, &f.hints) };
            match look {
                Look::Here | Look::Gone { .. } | Look::Never => {
                    f.searches.end(id);
                    f.kept.remove(&id);
                    // It came, but not for the step that asked first, or that would be no guess any more. So nobody comes with it.
                    let mut readers = f.readers.remove(&id).unwrap_or_default();
                    readers.retain(|_, want| !want.kept && want.first.0 <= at_latest);
                    if !readers.is_empty() {
                        f.due.extend(readers.iter().map(|(r, want)| (*r, id, Some(want.first))));
                        f.readers.insert(id, readers);
                    }
                }
                Look::In(cell) => {
                    f.places.insert(cell);
                    if !readers.is_empty() {
                        f.waits.insert(cell);
                    }
                    let late = readers.iter().filter(|(_, want)| !want.kept && want.first.0 <= at_latest);
                    let late: Vec<Row> = late.map(|(r, want)| (*r, id, Some(want.first))).collect();
                    if !late.is_empty() {
                        f.late.insert(cell, now_ms + GOES_ON_MS);
                        f.due.extend(late);
                    }
                }
                Look::Ask => {
                    // Its place is here, without it.
                    if let Some(seen) = f.hints.of(id) {
                        f.hints.not_there(id, &seen.cell, self.frame.max(seen.at));
                        f.searches.led_nowhere(id);
                    }
                    match f.searches.next(id, reached, now_ms) {
                        Some(Next::Ask(who)) => who.into_iter().for_each(|m| asks.entry(m).or_default().push(id)),
                        Some(Next::NotFound) if f.readers[&id].is_empty() => {
                            f.nowhere.insert(id, now_ms + NOWHERE_MS);
                            f.searches.end(id);
                        }
                        Some(Next::NotFound) => {
                            f.due.extend(f.readers[&id].iter().map(|(r, want)| (*r, id, Some(want.first))));
                        }
                        Some(Next::Wait) | None => {}
                    }
                }
            }
        }
        asks
    }

    /// The first step from which on something is still signed as not found at `now`. A second of the time is left for the way to
    /// the others.
    fn oldest_signed(now: Frame, hz: u64) -> Frame {
        Frame(now.0.saturating_sub((SIGNED_WITHIN_S - 1) * hz))
    }

    /// What this member is to sign now.
    pub(super) fn looked_for(&mut self, now_ms: u64) -> Vec<Looked> {
        let hz = u64::from(self.world.settings().rate.hz());
        // Only what this machine can still go back to, so that whoever can't has somebody to get it from.
        let oldest = Self::oldest_signed(self.frame, hz).max(self.tail());
        let f = &mut self.finding;
        let (Some(w), Some(me)) = (self.world.pe_world(), self.telling.me) else { return Vec::new() };
        // What was signed as not found and is here.
        let here: BTreeSet<Row> = w.sought_but_here().map(|(reader, id)| (reader, id, None)).collect();
        // Somebody has signed it already, and it isn't in the world yet.
        let answered = |(reader, id, since): &Row| {
            w.signed_answers().iter().any(|a| {
                let of = &a.of;
                of.reader == *reader
                    && of.since <= since.map(|first| first.max(oldest))
                    && of.ids.binary_search(id).is_ok()
                    && !w.sought_by(*reader).any(|(x, _)| x == *id)
                    && now_ms < a.signed.0 * 1_000 / hz + SIGNED_MS
            })
        };
        f.signed.retain(|_, at| now_ms < at.saturating_add(SIGNED_MS));
        let began = std::mem::take(&mut f.began);
        let mut out: BTreeMap<(ObjectId, CellKey, Option<Frame>), Vec<ObjectId>> = BTreeMap::new();
        for row in here.into_iter().chain(f.due.clone()) {
            let (reader, id, since) = row;
            let cell = match since {
                Some(_) => f.readers.get(&id).and_then(|r| r.get(&reader)).map(|want| want.cell),
                None => w.places().cell(reader),
            };
            let Some(cell) = cell.filter(|_| since.is_none() || !answered(&row)) else { continue };
            let at = began.get(&row).copied().unwrap_or(now_ms);
            f.began.insert(row, at);
            if f.signed.contains_key(&row) || turn(w, &me, &cell).is_none_or(|n| now_ms < at + n * TURN_MS) {
                continue;
            }
            // If that is too late for the first step, at least its scripts have the answer from here on.
            let since = since.map(|first| first.max(oldest));
            out.entry((reader, cell, since)).or_default().push(id);
            f.signed.insert(row, now_ms);
            if row.2.is_some() {
                match f.hints.of(id) {
                    Some(_) => f.counts.late += 1,
                    None => f.counts.nowhere += 1,
                }
            }
        }
        let mut all = Vec::new();
        for ((reader, cell, since), mut ids) in out {
            ids.sort_unstable();
            let some = |ids: &[ObjectId]| Looked { reader, cell, since, ids: ids.to_vec() };
            all.extend(ids.chunks(MOST_LOOKED).map(some));
        }
        all
    }
}

/// How many are to sign before `me` what concerns `cell`: who has been there longest is the first, of two the lower key.
/// `None` for somebody who isn't there.
fn turn(w: &pe_world::World, me: &MemberKey, cell: &CellKey) -> Option<u64> {
    let mut there: Vec<(Frame, MemberKey)> = w.presences().in_cell(cell).map(|(m, since)| (since, m)).collect();
    there.sort_unstable();
    there.iter().position(|(_, m)| m == me).map(|n| n as u64)
}
