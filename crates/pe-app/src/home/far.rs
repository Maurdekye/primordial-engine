//! (`103-saved-to-merge-later.md`, 2) What was done far away from an admin, for the log that their PC keeps for a merge later ([`super::kept`]). An action goes only to those who need it
//! (agreement.md 4.0), so what somebody does elsewhere never gets there by itself, and a replay would lack it.
//!
//! - **What is missing shows in the numbers of the chains:** where somebody is goes to everybody, and between two of those a number is left out ([`Asks`]). Of whoever stays in one place nothing comes for
//!   minutes, but everybody says several times a second how far their chains go ([`End`]).
//! - **It is asked for beside the game:** whoever did it first, and if they have no link or don't have it any more, everybody else in turn. One stretch of about ten seconds at a time from each, so it
//!   never takes more than the line has to spare.
//! - **It comes packed,** with one signature for a second ([`super::packed`]), and is looked at on the thread that writes the log.
//! - **It goes into that log alone.** The running world doesn't change by it: there each action has its own signature, and nothing that this player doesn't need.
//! - **Whoever leaves sends off the last of theirs** ([`Gives::the_last`]) to those who asked for it lately. If a game crashes and nobody was near, what its player did in the last twenty seconds or so is gone.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use pe_seams::holding::Holds;
use pe_seams::{ChainId, Entry, Frame, LineId, MemberKey, SignedEntry, Verifier};

use super::packed::{self, Run};

/// How long a stretch is that is asked for at once, in seconds.
const STRETCH_S: u64 = 10;
/// Without an answer for so long somebody else is asked.
const ANSWERS_S: u64 = 10;
/// How soon it is looked at again if there was nothing to ask for.
const REST_S: u64 = 5;
/// Whoever didn't have something is asked for it again after that: somebody may have got it since.
const AGAIN_S: u64 = 60;
/// How many frames are gone through in a tick for somebody else, so that ten seconds take one. Most of them are read from the disk, which takes about a tenth of a millisecond for each.
const FRAMES: u64 = 10;
/// An answer ends with so much in it, before it is packed.
const MOST: usize = 256 << 10;
/// No answer has more in it than that: it ends with the frame in which it got to [`MOST`], and a script may do several things of a megabyte in one frame (@chunks-reviewer).
const FROM_OTHERS: usize = 16 << 20;
/// So many pieces count at most as the last of somebody who leaves. In half a minute nobody does as much by hand, and what a script does isn't sent.
const LAST_PIECES: u32 = 64;
/// Whoever asked in the last so many seconds gets the last of a player who leaves, and at most of so many seconds.
const LATELY_S: u64 = 30;

/// These numbers of a chain, as far as they are stamped from `first` to `last`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ask {
    /// 0 is for what nobody asked for.
    pub nr: u64,
    pub author: MemberKey,
    pub chain: ChainId,
    pub from: u64,
    pub to: u64,
    pub first: Frame,
    pub last: Frame,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub nr: u64,
    /// It has what is stamped before that.
    pub upto: Frame,
    /// Whether whoever gives it has every frame of that still.
    pub whole: bool,
    /// Packed ([`packed::pack`]). Empty if there is nothing.
    pub piece: Vec<u8>,
}

/// Numbers of a chain that are here, up to `to`, and the stamps of the first and the last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stretch {
    to: u64,
    first: Frame,
    last: Frame,
}

/// Whose chain, and which.
pub type Key = (MemberKey, ChainId);

/// How far a chain goes, as its author said last: whose, which, its last number, and before which frame that is ([`pe_seams::holding::HoldsBack::said_ends`]).
pub type End = (MemberKey, ChainId, u64, Frame);

/// What a log can't tell by the numbers of its actions alone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Said {
    /// How far each chain goes, as its author said last. What is missing at its end shows only by that.
    pub ends: Vec<End>,
    /// From which number to which of a chain nothing more is needed: whoever did it gave all of that, and what isn't among it is of no use to anybody.
    pub all_of: Vec<(Key, u64, u64)>,
}

/// Which numbers of whose chain aren't there and may be needed, each from the first to the last, for a log that starts from what `began` says and has these `runs`. Of `me` all is there. What is from before the start is
/// said by itself ([`Asks::lacks_before`]).
pub fn not_there(me: MemberKey, began: &Holds, runs: &[Run], said: &Said) -> Vec<(Key, u64, u64)> {
    let to = |to: u64| Stretch { to, first: Frame(0), last: Frame(0) };
    let mut here: BTreeMap<Key, BTreeMap<u64, Stretch>> = BTreeMap::new();
    for h in &began.heads {
        put_in(here.entry((h.author, h.chain)).or_default(), 0, to(h.seq));
    }
    for (a, b) in runs.iter().filter_map(|r| r.entries.first().zip(r.entries.last())) {
        put_in(here.entry((a.author, a.chain)).or_default(), a.seq, to(b.seq));
    }
    for (key, from, last) in &said.all_of {
        put_in(here.entry(*key).or_default(), *from, to(*last));
    }
    let ends: BTreeMap<Key, u64> = said.ends.iter().map(|(who, chain, last, _)| ((*who, *chain), *last)).collect();
    ends.keys().for_each(|k| _ = here.entry(*k).or_default());
    let mut out = Vec::new();
    for (key, all) in here.iter().filter(|(k, _)| k.0 != me) {
        // A chain begins with 1.
        let mut next = 1;
        for (from, s) in all {
            if *from > next {
                out.push((*key, next, from - 1));
            }
            next = next.max(s.to.saturating_add(1));
        }
        if let Some(last) = ends.get(key).filter(|last| **last >= next) {
            out.push((*key, next, *last));
        }
    }
    out
}

fn put_in(all: &mut BTreeMap<u64, Stretch>, from: u64, s: Stretch) {
    let (mut from, mut s) = (from, s);
    let before = all.range(..=from).next_back().map(|(f, b)| (*f, *b));
    if let Some((f, b)) = before.filter(|(_, b)| b.to.saturating_add(1) >= from) {
        if b.to >= s.to {
            return;
        }
        (from, s.first) = (f, b.first);
    }
    while let Some((f, b)) = all.range(from.saturating_add(1)..).next().map(|(f, b)| (*f, *b)) {
        if f > s.to.saturating_add(1) {
            break;
        }
        all.remove(&f);
        if b.to > s.to {
            (s.to, s.last) = (b.to, b.last);
        }
    }
    all.insert(from, s);
}

/// Of a run that came: whose it is, its first number, and the rest.
type CameRun = (Key, u64, Stretch);

/// An answer that was looked at.
pub struct Came {
    giver: MemberKey,
    ask: Option<Ask>,
    upto: Frame,
    whole: bool,
    /// The number of its piece in the log, and how many bytes that has. `None` if there is none, or it wasn't right.
    piece: Option<(u64, u64)>,
    runs: Vec<CameRun>,
}

/// Where they lie until the next tick. A copy of [`Asks`] has the same: only one of the two goes on.
pub type Arrived = Arc<Mutex<Vec<Came>>>;

/// One that is still to be looked at, on the thread that writes the log.
pub struct ToLookAt {
    pub giver: MemberKey,
    /// `None`: nobody asked for it, and it is the last of a player who leaves.
    pub ask: Option<Ask>,
    pub answer: Answer,
    pub line: LineId,
    pub by: Arc<dyn Verifier>,
    pub to: Arrived,
}

impl ToLookAt {
    /// The runs, if there are any and all of them are what was asked for and signed by whoever did them.
    pub fn is_right(&self) -> Option<Vec<Run>> {
        let runs = packed::read_from_others(&self.answer.piece, FROM_OTHERS).filter(|r| !r.is_empty())?;
        let is_it = |e: &Entry| match &self.ask {
            Some(a) => (e.author, e.chain) == (a.author, a.chain),
            None => e.author == self.giver,
        };
        let right = |r: &Run| r.entries.iter().all(|e| e.line == self.line && is_it(e)) && r.is_signed(&*self.by);
        let all = runs.iter().all(right);
        if !all {
            crate::err!(
                "regions: what {} sent of what was done far away isn't signed by whoever did it, so it isn't kept",
                crate::leave::player(self.giver)
            );
        }
        all.then_some(runs)
    }

    /// It is written under this number, or there was nothing to write.
    pub fn is_done(self, runs: &[Run], n: Option<u64>) {
        let of = |r: &Run| {
            let (a, b) = (r.entries.first()?, r.entries.last()?);
            Some(((a.author, a.chain), a.seq, Stretch { to: b.seq, first: a.stamp, last: b.stamp }))
        };
        let came = Came {
            giver: self.giver,
            ask: self.ask,
            upto: self.answer.upto,
            // Whoever sends something wrong says nothing that counts.
            whole: self.answer.whole && (n.is_some() || self.answer.piece.is_empty()),
            piece: n.map(|n| (n, self.answer.piece.len() as u64)),
            runs: runs.iter().filter_map(of).collect(),
        };
        self.to.lock().unwrap_or_else(|e| e.into_inner()).push(came);
    }
}

/// What a log lacks, and whom it was asked of.
#[derive(Clone, Default)]
pub struct Asks {
    begun: bool,
    here: BTreeMap<Key, BTreeMap<u64, Stretch>>,
    /// What the replay starts from has places that were right only up to an earlier frame. What was done from there on is needed too: from which frame on it is still to come.
    early: BTreeMap<Key, Frame>,
    /// Those of which some of that may be missing for good: it didn't come from whoever did it, or they don't have it any more.
    lost: BTreeSet<Key>,
    /// The start's frame.
    at: Frame,
    /// What is asked of each now, and since when.
    open: BTreeMap<MemberKey, (Ask, Frame)>,
    /// Who hasn't got what is missing of a chain in these numbers, from the first to the last; 0 for [`Self::early`].
    lacks: BTreeMap<(MemberKey, ChainId), Vec<(u64, u64)>>,
    forgets: Frame,
    next: Frame,
    now: Frame,
    came: Arrived,
    /// Who was asked for what they did themselves: up to when the last of it counts though nobody asks for it, and how many pieces of that came.
    lately: BTreeMap<MemberKey, (Frame, u32)>,
    /// [`Said::ends`], with the highest that was ever said.
    ends: BTreeMap<Key, (u64, Frame)>,
    /// [`Said::all_of`].
    all_of: BTreeMap<Key, BTreeMap<u64, Stretch>>,
}

impl Asks {
    /// This one is here.
    pub fn has(&mut self, e: &Entry) {
        let all = self.here.entry((e.author, e.chain)).or_default();
        put_in(all, e.seq, Stretch { to: e.seq, first: e.stamp, last: e.stamp });
    }

    /// How far everybody's chains go, as they say now.
    pub fn hears(&mut self, ends: Vec<End>) {
        for (who, chain, to, next) in ends {
            let of = self.ends.entry((who, chain)).or_default();
            *of = (*of).max((to, next));
        }
    }

    pub fn said(&self) -> Said {
        let of = |(key, all): (&Key, &BTreeMap<u64, Stretch>)| {
            all.iter().map(|(from, s)| (*key, *from, s.to)).collect::<Vec<_>>()
        };
        Said {
            ends: self.ends.iter().map(|((who, chain), (to, next))| (*who, *chain, *to, *next)).collect(),
            all_of: self.all_of.iter().flat_map(of).collect(),
        }
    }

    /// The replay starts at `at` from what `began` says, and its places are right from `old_from` on at the latest.
    pub fn begin(&mut self, (at, old_from): (Frame, Frame), began: &Holds) {
        if std::mem::replace(&mut self.begun, true) {
            return;
        }
        self.at = at;
        for h in &began.heads {
            let key = (h.author, h.chain);
            // What came before that is in what it starts from.
            put_in(self.here.entry(key).or_default(), 0, Stretch { to: h.seq, first: at, last: at });
            if old_from < at {
                self.early.insert(key, old_from);
            }
        }
    }

    /// The answers that were looked at since the last call: the numbers of their pieces in the log, each with how many bytes it has.
    pub fn came(&mut self) -> Vec<(u64, u64)> {
        let all = std::mem::take(&mut *self.came.lock().unwrap_or_else(|e| e.into_inner()));
        let mut out = Vec::new();
        for c in all {
            out.extend(c.piece);
            for (key, from, s) in &c.runs {
                put_in(self.here.entry(*key).or_default(), *from, *s);
            }
            let Some(ask) = c.ask else { continue };
            // The next stretch at once.
            self.next = Frame(0);
            let key = (ask.author, ask.chain);
            let is_early = ask.from == 0;
            let last = c.runs.iter().map(|r| r.2.to).max();
            // Of an answer that isn't through all of it, only what came.
            let through = Some(ask.to).filter(|_| c.upto > ask.last).or(last);
            // If whoever did it doesn't have it any more, nobody does, and what came after it is asked for all the same.
            let is_through = c.whole || !c.runs.is_empty() || c.giver == ask.author;
            if is_early && is_through && c.upto > ask.first {
                // Somebody else may not have been sent all of it.
                if !c.whole || c.giver != ask.author {
                    self.lost.insert(key);
                }
                match c.upto >= self.at {
                    true => drop(self.early.remove(&key)),
                    false => drop(self.early.insert(key, c.upto)),
                }
                continue;
            }
            // Whoever did it has all of it. What isn't among it is of no use to anybody, or is from before what is asked for.
            if !is_early
                && c.whole
                && c.giver == ask.author
                && let Some(to) = through
            {
                let s = Stretch { to, first: ask.first, last: c.upto.min(ask.last) };
                put_in(self.here.entry(key).or_default(), ask.from, s);
                put_in(self.all_of.entry(key).or_default(), ask.from, s);
            }
            // What is still missing there they don't have.
            self.hasnt(c.giver, Ask { to: through.unwrap_or(ask.to), ..ask });
        }
        out
    }

    /// The chains of which something may be missing that was done before the start, and that is needed for a place that only stood still in it. `began`: as of the start.
    pub fn lacks_before(&self, (at, old_from): (Frame, Frame), began: &Holds) -> Vec<Key> {
        if old_from >= at {
            return Vec::new();
        }
        if !self.begun {
            return began.heads.iter().map(|h| (h.author, h.chain)).collect();
        }
        self.early.keys().chain(&self.lost).copied().collect::<BTreeSet<_>>().into_iter().collect()
    }

    fn hasnt(&mut self, who: MemberKey, a: Ask) {
        let of = self.lacks.entry((who, a.chain)).or_default();
        let to = if a.from == 0 { 0 } else { a.to };
        // As a rule one stretch comes after the other.
        match of.last_mut().filter(|l| l.0 > 0 && l.1.saturating_add(1) == a.from) {
            Some(l) => l.1 = to,
            None => of.push((a.from, to)),
        }
    }

    /// The first stretch of a chain that is missing and that `can` be asked for by its first number. `end`: how far it goes, and before which frame.
    fn missing(
        &self,
        (key, all): (&Key, &BTreeMap<u64, Stretch>),
        end: Option<(u64, Frame)>,
        hz: u64,
        can: impl Fn(u64) -> bool,
    ) -> Option<Ask> {
        let ask = |from, to, first, last| Ask { nr: 0, author: key.0, chain: key.1, from, to, first, last };
        if let Some(first) = self.early.get(key).filter(|_| can(0)) {
            let last = Frame(self.at.0.saturating_sub(1)).min(Frame(first.0.saturating_add(STRETCH_S * hz)));
            return Some(ask(0, u64::MAX, *first, last));
        }
        // Somebody who came later: from their first on.
        let begins = Some((0, Stretch { to: 0, first: self.at, last: self.at }));
        let begins = begins.filter(|_| all.first_key_value().is_some_and(|(f, _)| *f > 1));
        // What comes after the last that is here is asked for by the stretch: as a rule more of it is on its way.
        let after = all.last_key_value().zip(end).and_then(|((_, l), (to, next))| {
            let is = to > l.to && next.0 >= l.last.0.saturating_add(STRETCH_S * hz);
            let last = Frame(next.0.saturating_sub(1));
            is.then_some((to.saturating_add(1), Stretch { to: to.saturating_add(1), first: last, last }))
        });
        let mut out: Option<Ask> = None;
        let mut before: Option<Stretch> = None;
        for (from, s) in begins.into_iter().chain(all.iter().map(|(f, s)| (*f, *s))).chain(after) {
            let Some(b) = before.replace(s) else { continue };
            match &mut out {
                // Those close behind it too: a run between two that are here has a signature of its own.
                Some(a) if s.first.0 <= a.first.0.saturating_add(STRETCH_S * hz) => {
                    (a.to, a.last) = (from - 1, s.first)
                }
                Some(_) => break,
                None if can(b.to + 1) => out = Some(ask(b.to + 1, from - 1, b.last, s.first)),
                None => {}
            }
        }
        out
    }

    /// What is to be asked for now, and of whom. `linked`: those whom this player has a link to. `ends`: how far everybody's chains go.
    pub fn next(
        &mut self,
        me: MemberKey,
        linked: &[MemberKey],
        ends: &mut dyn FnMut() -> Vec<End>,
        present: Frame,
        hz: u64,
    ) -> Vec<(MemberKey, Ask)> {
        self.now = present;
        if present < self.next {
            return Vec::new();
        }
        self.next = Frame(present.0 + hz);
        if present >= self.forgets {
            self.lacks.clear();
            self.forgets = Frame(present.0 + AGAIN_S * hz);
        }
        for (k, (a, since)) in std::mem::take(&mut self.open) {
            if !linked.contains(&k) || present.0 > since.0 + ANSWERS_S * hz {
                self.hasnt(k, a);
            } else {
                self.open.insert(k, (a, since));
            }
        }
        let mut out = Vec::new();
        let ends: BTreeMap<Key, (u64, Frame)> =
            ends().into_iter().map(|(k, c, to, next)| ((k, c), (to, next))).collect();
        for (key, all) in &self.here {
            // One at a time for each chain. This player's own is all here, but for what they did before the start: that comes from the same place as what others ask them for.
            let own = key.0 == me;
            if own && !self.early.contains_key(key) || self.open.values().any(|(a, _)| a.chain == key.1) {
                continue;
            }
            // Whoever did it, or else whoever may have been near.
            let who = |from: u64| {
                let lacks = |k: &MemberKey| self.lacks.get(&(*k, key.1)).into_iter().flatten();
                let has = |k: &&MemberKey| !lacks(k).any(|(a, b)| (*a..=*b).contains(&from));
                if own {
                    return Some(me).filter(|k| has(&k) && !self.open.contains_key(k));
                }
                match linked.iter().find(|k| **k == key.0).filter(has) {
                    Some(k) => Some(*k).filter(|k| !self.open.contains_key(k)),
                    None => {
                        let others = linked.iter().filter(|k| ![key.0, me].contains(k) && !self.open.contains_key(k));
                        others.filter(has).min().copied()
                    }
                }
            };
            let Some(mut ask) = self.missing((key, all), ends.get(key).copied(), hz, |from| who(from).is_some()) else {
                continue;
            };
            let Some(of) = who(ask.from).filter(|_| !own || ask.from == 0) else { continue };
            // No two of a game are alike, also with a log that ended and the next one.
            ask.nr = present.0.max(1);
            self.open.insert(of, (ask, present));
            if of == key.0 && !own {
                self.lately.insert(of, (Frame(present.0 + (LATELY_S + ANSWERS_S) * hz), 0));
            }
            out.push((of, ask));
        }
        if out.is_empty() {
            // Nobody has it now, or nothing is missing: all numbers are looked at each time.
            self.next = Frame(present.0 + REST_S * hz);
        }
        out
    }

    /// An answer. `None` if nobody asked for it, or no longer, or if it says that it is the last of somebody who wasn't asked for theirs lately. Nothing of it was unpacked then.
    pub fn takes(
        &mut self,
        giver: MemberKey,
        answer: Answer,
        (line, by): (LineId, Arc<dyn Verifier>),
    ) -> Option<ToLookAt> {
        let ask = match answer.nr {
            0 => {
                let now = self.now;
                let (_, n) = self.lately.get_mut(&giver).filter(|(until, n)| now <= *until && *n < LAST_PIECES)?;
                *n += 1;
                None
            }
            nr => {
                let ask = self.open.get(&giver).filter(|(a, _)| a.nr == nr)?.0;
                self.open.remove(&giver);
                Some(ask)
            }
        };
        Some(ToLookAt { giver, ask, answer, line, by, to: Arc::clone(&self.came) })
    }

    /// How many numbers are missing between those that are here.
    pub fn lacking(&self) -> u64 {
        let of = |all: &BTreeMap<u64, Stretch>| {
            all.iter().zip(all.keys().skip(1)).map(|((_, s), next)| next - s.to - 1).sum::<u64>()
        };
        self.here.values().map(of).sum()
    }
}

/// Puts what has an effect in a frame, or says that it isn't kept any more.
pub type At<'a> = &'a mut dyn FnMut(Frame, &mut dyn FnMut(&SignedEntry)) -> bool;

struct Open {
    ask: Ask,
    at: Frame,
    whole: bool,
    raw: Vec<u8>,
}

/// What others asked this player for. Some of it is gone through in each tick, for one after the other.
#[derive(Default)]
pub struct Gives {
    open: BTreeMap<MemberKey, Open>,
    last: Option<MemberKey>,
    /// Who asked for what this player did themselves: up to which frame they got it, and when that was.
    lately: BTreeMap<MemberKey, (Frame, Frame)>,
    made: Arc<Mutex<Vec<(MemberKey, Answer)>>>,
    /// The longest that a tick's part of it took.
    slowest: std::time::Duration,
}

impl Gives {
    /// One at a time for each: a new one takes the place of the last.
    pub fn asked(&mut self, by: MemberKey, ask: Ask) {
        self.open.insert(by, Open { at: ask.first, ask, whole: true, raw: Vec::new() });
    }

    /// One tick's part of it, and what is ready to go.
    pub fn tick(&mut self, me: MemberKey, present: Frame, each: At<'_>) -> Vec<(MemberKey, Answer)> {
        use std::ops::Bound::{Excluded, Unbounded};
        let after = self.last.and_then(|k| self.open.range((Excluded(k), Unbounded)).next());
        let who = after.or_else(|| self.open.first_key_value()).map(|(k, _)| *k);
        self.last = who;
        if let Some((who, o)) = who.and_then(|k| Some((k, self.open.get_mut(&k)?))) {
            let ask = o.ask;
            let end = ask.last.min(present).next();
            let to = Frame(o.at.0.saturating_add(FRAMES)).min(end);
            let (began, from) = (std::time::Instant::now(), o.at);
            while o.at < to && o.raw.len() < MOST {
                o.whole &= each(o.at, &mut |e| {
                    let is_it = (e.entry.author, e.entry.chain) == (ask.author, ask.chain);
                    if is_it && (ask.from..=ask.to).contains(&e.entry.seq) {
                        packed::put(&mut o.raw, e);
                    }
                });
                o.at = o.at.next();
            }
            let took = began.elapsed();
            if took > self.slowest {
                self.slowest = took;
                if took.as_millis() > 1 {
                    crate::out!(
                        "regions: going through {} frames for what somebody asked for of what was done here took {:.1} ms in a tick, the longest so far",
                        o.at.0 - from.0,
                        took.as_secs_f64() * 1e3
                    );
                }
            }
            if (o.at >= end || o.raw.len() >= MOST)
                && let Some(o) = self.open.remove(&who)
            {
                if ask.author == me && who != me {
                    self.lately.insert(who, (o.at, present));
                }
                self.packs(who, o);
            }
        }
        std::mem::take(&mut *self.made.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Packing takes some milliseconds, so not in the tick.
    fn packs(&self, who: MemberKey, o: Open) {
        let to = Arc::clone(&self.made);
        let run = move || {
            let piece = if o.raw.is_empty() { Vec::new() } else { packed::pack(&o.raw) };
            let answer = Answer { nr: o.ask.nr, upto: o.at, whole: o.whole, piece };
            to.lock().unwrap_or_else(|e| e.into_inner()).push((who, answer));
        };
        if cfg!(test) {
            // On scripted time nobody waits for a thread.
            return run();
        }
        // Without an answer they ask somebody else.
        if let Err(e) = std::thread::Builder::new().name("acts-for-others".into()).spawn(run) {
            crate::err!("regions: what somebody asked for of what was done here can't be packed: {e}");
        }
    }

    /// This player leaves: the last of what they did, for those who asked for it lately and won't be able to any more. In pieces as large as other answers: no lane takes one of more than two megabytes.
    pub fn the_last(&mut self, me: MemberKey, present: Frame, hz: u64, each: At<'_>) -> Vec<(MemberKey, Answer)> {
        let mut out = Vec::new();
        for (who, (from, asked)) in std::mem::take(&mut self.lately) {
            if present.0 > asked.0 + LATELY_S * hz {
                continue;
            }
            let (mut raw, mut whole) = (Vec::new(), true);
            let mut done = |raw: &mut Vec<u8>, f: Frame, whole: bool| {
                if !raw.is_empty() {
                    let piece = packed::pack(&std::mem::take(raw));
                    out.push((who, Answer { nr: 0, upto: f.next(), whole, piece }));
                }
            };
            for f in from.0.max(present.0.saturating_sub(LATELY_S * hz))..=present.0 {
                whole &= each(Frame(f), &mut |e| {
                    if e.entry.author == me {
                        packed::put(&mut raw, e);
                    }
                });
                if raw.len() >= MOST {
                    done(&mut raw, Frame(f), whole);
                }
            }
            done(&mut raw, present, whole);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use pe_seams::Class;
    use pe_seams::agree::ChainHead;
    use pe_seams::test_util::{EntryBuilder, TestKeys};

    use super::super::kept::{OnDisk, folder};
    use super::*;

    const HZ: u64 = 60;

    /// An admin (0) whose log begins at frame 1,000, somebody far away from them (1), and one who was near those (2).
    struct Far {
        keys: TestKeys,
        /// All that 1 did, one action in each frame from 900 on.
        acts: Vec<SignedEntry>,
        asks: Asks,
        gives: Gives,
        disk: OnDisk,
        data: std::path::PathBuf,
        /// The numbers of the pieces.
        pieces: Vec<u64>,
        asked: Vec<(MemberKey, Ask)>,
        /// The largest answer.
        most: usize,
        /// Whether 1 says how far their chain goes.
        says: bool,
    }

    /// `to`: they are heard of up to there.
    fn far(name: &str, old_from: u64, to: u64) -> Far {
        let data = std::env::temp_dir().join(format!("pe-far-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let keys = TestKeys::new(5, 3);
        let mut b = EntryBuilder::new(&keys, 1);
        let acts: Vec<SignedEntry> =
            (0..4_000u64).map(|n| b.next(Class::Input, Frame(900 + n), Bytes::from(vec![n as u8; 9]))).collect();
        let head = &acts[99];
        assert_eq!(head.entry.stamp, Frame(999));
        let (chain, seq) = (head.entry.chain, head.entry.seq);
        let heads = vec![ChainHead { chain, author: keys.key(1), seq, entry: head.id() }];
        let mut asks = Asks::default();
        // Where they are goes to everybody.
        let heard = acts.iter().skip(100).step_by(4).filter(|e| e.entry.stamp.0 < to);
        heard.for_each(|e| asks.has(&e.entry));
        asks.begin((Frame(1_000), Frame(old_from)), &Holds { heads, ..Holds::default() });
        let disk = OnDisk::new(folder(&data).expect("a folder")).expect("a log");
        Far {
            keys,
            acts,
            asks,
            gives: Gives::default(),
            disk,
            data,
            pieces: Vec::new(),
            asked: Vec::new(),
            most: 0,
            says: false,
        }
    }

    impl Far {
        /// So many ticks from frame `at` on. `giver` has a link to the admin, and those of `acts` that are stamped in `has`.
        fn run(&mut self, giver: usize, at: u64, ticks: u64, has: std::ops::Range<u64>) {
            let (me, who) = (self.keys.key(0), self.keys.key(giver));
            for present in (at..at + ticks).map(Frame) {
                self.pieces.extend(self.asks.came().into_iter().map(|c| c.0));
                let last = self.acts.iter().rfind(|e| self.says && e.entry.stamp < present);
                let end = |e: &SignedEntry| (e.entry.author, e.entry.chain, e.entry.seq, present);
                let ends: Vec<End> = last.map(end).into_iter().collect();
                for (to, ask) in self.asks.next(me, &[me, who], &mut || ends.clone(), present, HZ) {
                    assert_eq!(to, who);
                    self.asked.push((to, ask));
                    self.gives.asked(me, ask);
                }
                let acts = &self.acts;
                let mut each = |f: Frame, put: &mut dyn FnMut(&SignedEntry)| {
                    let is = has.contains(&f.0);
                    acts.iter().filter(|e| is && e.entry.stamp == f).for_each(put);
                    is
                };
                for (to, answer) in self.gives.tick(who, present, &mut each) {
                    assert_eq!(to, me);
                    self.comes(giver, answer);
                }
            }
            self.pieces.extend(self.asks.came().into_iter().map(|c| c.0));
        }

        fn comes(&mut self, giver: usize, answer: Answer) {
            self.most = self.most.max(answer.piece.len());
            let by: Arc<dyn Verifier> = Arc::new(self.keys.clone());
            if let Some(what) = self.asks.takes(self.keys.key(giver), answer, (LineId::origin(), by)) {
                self.disk.far(what, None);
                // Until it has looked at that.
                let _ = self.disk.get(u64::MAX);
            }
        }

        /// The stamps of what is in the log.
        fn there(&self) -> BTreeSet<u64> {
            let read = |n: &u64| packed::read(&self.disk.get(*n).expect("a piece")).expect("it reads");
            self.pieces.iter().flat_map(read).flat_map(|r| r.entries).map(|e| e.stamp.0).collect()
        }

        fn lacks(&self, from: u64, to: u64) -> Vec<u64> {
            let there = self.there();
            (from..to).filter(|f| (f < &1_000 || (f - 1_000) % 4 != 0) && !there.contains(f)).collect()
        }
    }

    impl Drop for Far {
        fn drop(&mut self) {
            self.disk.is_over();
            let _ = std::fs::remove_dir_all(&self.data);
        }
    }

    /// All that somebody did far away comes into the log: from the frame on up to which an old place of the start was right, up to the newest that shows as missing, in answers of a size that a line takes.
    /// Then nothing is asked for any more. Red with what is from before the start not asked for, and with only the first of the numbers that are missing.
    #[test]
    fn what_was_done_far_away_comes_into_the_log() {
        let mut f = far("all", 940, u64::MAX);
        f.run(1, 4_900, 600, 0..u64::MAX);
        assert_eq!(f.lacks(940, 4_896), Vec::<u64>::new());
        assert_eq!(f.asks.lacking(), 0);
        assert!(f.there().iter().all(|s| *s >= 940), "nothing older");
        assert!(f.most < 64 << 10, "{} bytes at once", f.most);
        // Ten seconds at a time.
        assert!(f.asked.len() < 12, "{} times", f.asked.len());
        let asked = f.asked.len();
        f.run(1, 5_500, 600, 0..u64::MAX);
        assert_eq!(f.asked.len(), asked, "it has all of it");
    }

    /// Somebody stays far away in one place, so nothing of theirs comes here any more after a while. What they do there comes into the log all the same, about ten seconds later, and by the ten seconds: they
    /// say how far their chain goes. Red with only the numbers between two that are here looked at, and with each new action asked for as soon as it is there.
    #[test]
    fn whoever_stays_far_away_is_asked_for_what_they_do_there() {
        let mut f = far("stays", 1_000, 1_100);
        f.says = true;
        f.run(1, 2_000, 1_800, 0..u64::MAX);
        assert_eq!(f.lacks(1_000, 3_800 - 17 * HZ), Vec::<u64>::new());
        assert!((3..=8).contains(&f.asked.len()), "{} times", f.asked.len());
        // They do nothing more, and the last of it is there soon.
        f.acts.retain(|e| e.entry.stamp.0 < 3_800);
        f.run(1, 3_800, 20 * HZ, 0..u64::MAX);
        assert_eq!(f.lacks(1_000, 3_800), Vec::<u64>::new());
        let asked = f.asked.len();
        f.run(1, 5_000, 20 * HZ, 0..u64::MAX);
        assert_eq!(f.asked.len(), asked, "there is nothing more");
    }

    /// A place of the start may be from long ago, and by now even whoever did it has only what is newer. That comes all the same. Red with the same stretch asked for again and again.
    #[test]
    fn what_nobody_has_any_more_does_not_keep_the_rest_away() {
        let mut f = far("gone", 300, u64::MAX);
        f.run(1, 4_900, 600, 950..u64::MAX);
        assert_eq!(f.lacks(950, 4_896), Vec::<u64>::new());
        assert!(f.asked.len() < 14, "{} times", f.asked.len());
        // And the log says so.
        let (chain, author) = (f.acts[0].entry.chain, f.keys.key(1));
        let lacks = |f: &Far| f.asks.lacks_before((Frame(1_000), Frame(300)), &Holds::default());
        assert_eq!(lacks(&f), vec![(author, chain)]);
        let mut whole = far("not-gone", 940, u64::MAX);
        assert_eq!(whole.asks.lacks_before((Frame(1_000), Frame(940)), &Holds::default()), vec![(author, chain)]);
        whole.run(1, 4_900, 600, 0..u64::MAX);
        assert_eq!(whole.asks.lacks_before((Frame(1_000), Frame(940)), &Holds::default()), vec![]);
        // Whoever was near hasn't been sent all of it, though they have each frame.
        let mut near = far("not-theirs", 940, u64::MAX);
        near.run(2, 4_900, 600, 0..u64::MAX);
        assert_eq!(near.asks.lacks_before((Frame(1_000), Frame(940)), &Holds::default()), vec![(author, chain)]);
    }

    /// What this player did themselves before the start is asked of nobody else, and what they did since isn't asked for. Red with their own left out: a copy that stood still may have an edit of theirs in it.
    #[test]
    fn what_this_player_did_before_the_start_comes_from_here() {
        let mut f = far("own", 940, u64::MAX);
        // As if it were their log.
        let me = f.keys.key(1);
        for present in (4_900..5_500).map(Frame) {
            f.pieces.extend(f.asks.came().into_iter().map(|c| c.0));
            for (to, ask) in f.asks.next(me, &[f.keys.key(2)], &mut Vec::new, present, HZ) {
                assert_eq!((to, ask.from), (me, 0));
                f.gives.asked(me, ask);
            }
            let acts = &f.acts;
            let mut each = |at: Frame, put: &mut dyn FnMut(&SignedEntry)| {
                acts.iter().filter(|e| e.entry.stamp == at).for_each(put);
                true
            };
            for (_, answer) in f.gives.tick(me, present, &mut each) {
                f.comes(1, answer);
            }
        }
        assert_eq!(f.there(), (940..1_000).collect());
        assert_eq!(f.asks.lacks_before((Frame(1_000), Frame(940)), &Holds::default()), vec![]);
    }

    /// Whoever did it is gone: somebody who was near for a while is asked for it, and gives what they have. The rest is asked for again now and then, for somebody may have got it since, and not without end.
    /// Red with only whoever did it asked, and with whatever isn't given taken for something that there never was.
    #[test]
    fn if_they_are_gone_whoever_was_near_is_asked() {
        let mut f = far("near", 1_000, u64::MAX);
        f.run(2, 4_900, 1_200, 2_000..3_000);
        assert_eq!(f.lacks(2_001, 2_997), Vec::<u64>::new());
        assert_eq!(f.lacks(1_000, 2_000).len(), 750);
        assert!(f.asks.lacking() > 750, "{}", f.asks.lacking());
        let asked = f.asked.len();
        f.run(2, 6_100, 1_200, 2_000..3_000);
        assert!(f.asked.len() <= 2 * asked, "{asked}, then {}", f.asked.len());
        f.run(2, 9_800, 1_200, 0..u64::MAX);
        assert_eq!(f.lacks(1_000, 4_896), Vec::<u64>::new());
    }

    /// Of what isn't signed by whoever did it, or is of somebody else, nothing gets into the log, and it is asked for again. Red with the signature not looked at, and with only that.
    #[test]
    fn nothing_that_is_made_up_gets_in() {
        let mut f = far("made-up", 1_000, u64::MAX);
        let me = f.keys.key(0);
        let raw = |all: &[SignedEntry]| {
            let mut out = Vec::new();
            all.iter().for_each(|e| packed::put(&mut out, e));
            packed::pack(&out)
        };
        let mut changed = f.acts[100..160].to_vec();
        changed[30].entry.payload = Bytes::from_static(b"other");
        let mut b = EntryBuilder::new(&f.keys, 2);
        let theirs: Vec<SignedEntry> =
            (0..60).map(|n| b.next(Class::Input, Frame(1_000 + n), Bytes::from_static(b"theirs"))).collect();
        for (n, piece) in [raw(&changed), raw(&theirs), vec![1, 2, 3]].into_iter().enumerate() {
            let at = Frame(4_900 + 4_000 * n as u64);
            let [(to, ask)] = f.asks.next(me, &[me, f.keys.key(2)], &mut Vec::new, at, HZ)[..] else {
                panic!("nothing is asked")
            };
            assert_eq!((to, ask.author), (f.keys.key(2), f.keys.key(1)));
            f.comes(2, Answer { nr: ask.nr, upto: ask.last.next(), whole: true, piece });
            assert_eq!(f.asks.came(), vec![], "{n}");
        }
        // Nobody asked for this one.
        let piece = raw(&f.acts[100..160]);
        f.comes(2, Answer { nr: 77, upto: Frame(1_060), whole: true, piece: piece.clone() });
        f.comes(2, Answer { nr: 0, upto: Frame(1_060), whole: true, piece });
        assert_eq!(f.asks.came(), vec![]);
        assert_eq!(f.lacks(1_000, 4_896).len(), 2_922);
    }

    /// (@chunks-reviewer) The last of somebody who leaves counts only if they were asked for what they did lately, and only so many pieces of it. Of any other nothing is even unpacked. Red with it taken from anybody.
    #[test]
    fn the_last_of_somebody_counts_only_if_they_were_asked_lately() {
        let mut f = far("unasked", 1_000, u64::MAX);
        let last = |f: &mut Far, giver: usize| {
            let by: Arc<dyn Verifier> = Arc::new(f.keys.clone());
            let answer = Answer { nr: 0, upto: Frame(4_900), whole: true, piece: Vec::new() };
            f.asks.takes(f.keys.key(giver), answer, (LineId::origin(), by)).is_some()
        };
        assert!(!last(&mut f, 1), "nobody was asked yet");
        f.run(1, 4_900, 60, 0..u64::MAX);
        assert!(!last(&mut f, 2), "they weren't asked");
        assert_eq!((0..100).filter(|_| last(&mut f, 1)).count(), LAST_PIECES as usize);
        f.run(1, 4_960, 600, 0..u64::MAX);
        let asked = f.asked.len();
        f.run(1, 8_900, 1, 0..u64::MAX);
        assert_eq!(f.asked.len(), asked, "it tests nothing");
        assert!(!last(&mut f, 1), "long ago");
    }

    /// (@chunks-reviewer) What a log lacks is told from what is in it: a gap that nobody could fill, and the end of a chain whose author's game is gone. A number that whoever did it left out, though they had all of
    /// it, isn't missing. Red with the numbers alone, by which the last of a chain never shows, and with every gap taken for a loss.
    #[test]
    fn a_log_says_what_it_lacks() {
        let keys = TestKeys::new(5, 2);
        let mut b = EntryBuilder::new(&keys, 1);
        let all: Vec<SignedEntry> =
            (0..40u64).map(|n| b.next(Class::Input, Frame(900 + n), Bytes::from_static(b"x"))).collect();
        let (key, first) = ((keys.key(1), all[0].entry.chain), all[0].entry.seq);
        assert_eq!(first, 1);
        // Up to number 10 it is in the start.
        let head = ChainHead { chain: key.1, author: key.0, seq: 10, entry: all[9].id() };
        let began = Holds { heads: vec![head], ..Holds::default() };
        let there = |n: std::ops::RangeInclusive<usize>| all[*n.start() - 1..*n.end()].to_vec();
        let runs = packed::runs([there(12..=15), there(20..=30)].concat());
        let me = keys.key(0);
        let mut said = Said::default();
        assert_eq!(not_there(me, &began, &runs, &said), vec![(key, 11, 11), (key, 16, 19)]);
        said.all_of = vec![(key, 11, 14)];
        said.ends = vec![(key.0, key.1, 33, Frame(940))];
        assert_eq!(not_there(me, &began, &runs, &said), vec![(key, 16, 19), (key, 31, 33)]);
        assert_eq!(not_there(key.0, &began, &runs, &said), vec![], "their own is all there");
        // Of somebody of whom nothing came at all.
        let other = (keys.key(1), ChainId(pe_seams::Hash([7; 32])));
        said.ends = vec![(other.0, other.1, 2, Frame(940))];
        assert!(not_there(me, &began, &runs, &said).contains(&(other, 1, 2)));
        // And the one that asks says what it was told, also once it is long ago.
        let mut f = far("says", 1_000, u64::MAX);
        f.run(1, 4_900, 600, 0..u64::MAX);
        let (chain, author) = (f.acts[0].entry.chain, f.keys.key(1));
        f.asks.hears(vec![(author, chain, 4_010, Frame(5_500))]);
        f.asks.hears(vec![(author, chain, 7, Frame(5_600))]);
        let said = f.asks.said();
        assert_eq!(said.ends, vec![(author, chain, 4_010, Frame(5_500))]);
        assert!(!said.all_of.is_empty() && said.all_of.iter().all(|(k, a, b)| *k == (author, chain) && a <= b));
    }

    /// Whoever pasted much just before they leave sends it in several pieces, none larger than a lane takes, and all of it comes. Red with one piece for all.
    #[test]
    fn the_last_of_somebody_goes_in_pieces_that_a_lane_takes() {
        let mut f = far("much", 1_000, 4_500);
        f.run(1, 4_500, 300, 0..u64::MAX);
        let who = f.keys.key(1);
        let mut b = EntryBuilder::new(&f.keys, 1);
        let mut n = 1u32;
        let mut noise = || {
            n = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (n >> 24) as u8
        };
        let much: Vec<SignedEntry> = (0..6)
            .map(|k| b.next(Class::Edit, Frame(4_850 + k), Bytes::from_iter((0..700_000).map(|_| noise()))))
            .collect();
        let mut each = |f: Frame, put: &mut dyn FnMut(&SignedEntry)| {
            much.iter().filter(|e| e.entry.stamp == f).for_each(put);
            true
        };
        let last = f.gives.the_last(who, Frame(4_899), HZ, &mut each);
        assert_eq!(last.len(), 6);
        assert!(last.iter().all(|(_, a)| a.piece.len() < 2 << 20), "a lane refuses it");
        last.into_iter().for_each(|(_, a)| f.comes(1, a));
        let new: Vec<u64> = f.asks.came().into_iter().map(|c| c.0).collect();
        assert_eq!(new.len(), 6);
    }

    /// Whoever leaves sends the last of what they did to those who asked for it lately, and to nobody else. Red without it.
    #[test]
    fn whoever_leaves_sends_the_last_of_it() {
        let mut f = far("leaves", 1_000, 4_500);
        // Up to frame 4,500 it is asked for, and then they go on for five seconds.
        f.run(1, 4_500, 300, 0..u64::MAX);
        let (who, all) = (f.keys.key(1), f.acts.clone());
        let mut each = |f: Frame, put: &mut dyn FnMut(&SignedEntry)| {
            all.iter().filter(|e| e.entry.stamp == f).for_each(put);
            true
        };
        let last = f.gives.the_last(who, Frame(4_899), HZ, &mut each);
        // In as many pieces as it takes.
        assert!(!last.is_empty() && last.iter().all(|l| l.0 == f.keys.key(0)), "to whoever asked, and nobody else");
        assert!(f.gives.the_last(who, Frame(4_899), HZ, &mut each).is_empty(), "once");
        last.into_iter().for_each(|(_, a)| f.comes(1, a));
        f.pieces.extend(f.asks.came().into_iter().map(|c| c.0));
        assert_eq!(f.lacks(4_500, 4_900), Vec::<u64>::new());
    }
}
