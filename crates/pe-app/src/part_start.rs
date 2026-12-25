//! (Regions; divergence.md 4.5i) A player joins a domain of which nobody has everything: what every part has is asked of one of
//! those who are there, somebody else has to have the same, and then all of the domain is asked of the first one, as of the same frame. The player's world starts with
//! that, and nothing is missing in it. What is old there comes after that as for anybody who walks ([`crate::walking`]). `Sim` drives it; this module holds no I/O.
//!
//! - **Whoever asks has stated nothing yet,** so the giver names the frame: its newest stated one.
//! - **Nobody acts on one player's word alone,** unless that one is the only one there ([`Confirm`]).
//! - **Another word for other actions says nothing:** one is only on its way. Both are asked again.
//! - **Whoever says that they can't tell objects to nothing:** something of it is a guess at theirs. If all the others say so, what came counts
//!   after [`APART`], as with nobody else there. Not so whoever is silent or only not that far yet.
//! - **What came grows old:** states are kept for a few seconds only, so whoever couldn't say then what they had at that frame never can. After [`OLD`] without
//!   a second word a newer one is asked for (found in a trace by @provenance-eng: a joiner asked for the same frame until the end).
//! - **Nobody is kept out for ever:** [`LEFT`] after the first start came, the inviter's counts, or else what is here, as long as nobody contradicts it, whether the others are
//!   silent, never that far, or have other actions each time. It has to be a fresh one. If it is wrong, that shows once this player states what they have.
//! - **Two who differ for the same actions:** a third decides. Without one, after [`LEFT`], the one whose invitation it is counts, or
//!   else whoever was asked first: a changed game mustn't be able to keep everybody else out.
//! - **The whole domain comes last,** though it is what takes time: states are kept for seconds only, so a second word on it afterwards would come too late on a slow line.
//!   As long as parts of it come nobody is asked for another one ([`Starting::loads`]). Each time that something new came, the join is that much nearer, so only the times that brought
//!   nothing count against it, however often the line breaks.
//! - **If its giver leaves or stands still,** all of this begins anew with somebody else, and with a newer frame: nobody keeps the old one for so long. But nothing goes over the
//!   line again that is here already ([`pe_diverge::loads`]).
//! - **What took long is asked for once more** ([`SLOW`]): only what changed meanwhile comes then, and that is less than all actions since, which this machine would have to work out.
//! - **The tables that may differ** from part to part are taken from the giver. Where a second one has the scripts otherwise, a third
//!   is asked as well, and after [`APART`] the giver's count. It is written down.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use bytes::Bytes;
use pe_diverge::CellsProof;
use pe_seams::presence::Zone;
use pe_seams::presence::walking::{Came, CellAsk, Says};
use pe_seams::{CellKey, Frame, Hash, HostTime, MemberKey, Offset, Pos};

use crate::entering::{Confirm, Next};

/// How long an answer is waited for.
pub const ANSWER: Duration = Duration::from_secs(4);
/// How long what came is good for if nobody says anything of it.
pub const OLD: Duration = Duration::from_secs(10);
/// How long two who differ keep a player out while no third one says anything, and how long anybody does who has no word at all.
pub const LEFT: Duration = Duration::from_secs(30);
/// How long a second word is waited for where only the scripts differ, or where nobody else can tell.
pub const APART: Duration = Duration::from_secs(5);
/// If the whole domain took longer than this to come, it is asked for once more, as long as that takes less than half the time each time.
pub const SLOW: Duration = Duration::from_secs(20);
/// How often one player is asked before the join fails.
const TRIES: u32 = 8;
/// After how many starts for which somebody had other actions the next one is only asked for after a second each.
const QUICK: u32 = 4;
/// Of the five tables that may differ, those that shouldn't: components, versions of scripts, where cycles are cut.
const SHOULD_FIT: [usize; 3] = [0, 2, 3];
const WHAT: [&str; 5] =
    ["components", "an offline player's branch", "scripts", "where scripts' cycles are cut", "what guests made"];

/// What everybody is asked for.
pub const ASK: CellAsk = CellAsk::COMMON;

/// The five hashes in front of an answer's bytes, and the rest.
pub fn apart_of(bytes: &[u8]) -> Option<([Hash; 5], &[u8])> {
    let (head, rest) = bytes.split_at_checked(5 * 32)?;
    let mut of = [Hash::ZERO; 5];
    for (h, b) in of.iter_mut().zip(head.as_chunks::<32>().0) {
        *h = Hash(*b);
    }
    Some((of, rest))
}

/// What somebody says instead of what was asked for, for the log.
fn in_words(says: Option<&Says>) -> &'static str {
    match says {
        Some(Says::NotWhole) => "can't tell",
        Some(Says::NotYet) => "isn't that far yet",
        Some(Says::NotKept) => "doesn't have it any more",
        Some(_) => "has no word for it",
        None => "doesn't answer",
    }
}

/// The middle of a cell of a chunk or smaller.
pub fn middle(c: &CellKey) -> Option<Pos> {
    let (edge, up) = (c.size().filter(|_| c.level <= 0)?, c.level.unsigned_abs());
    let chunk = c.c.map(|v| v >> up);
    let into = std::array::from_fn(|a| (c.c[a] - (chunk[a] << up)) as f64 * edge + edge / 2.0);
    let chunk = [chunk[0].try_into().ok()?, chunk[1].try_into().ok()?, chunk[2].try_into().ok()?];
    Pos::at_chunk(chunk).ok()?.checked_add(Offset(into)).ok()
}

/// What one of them gave, signed by them.
#[derive(Clone, Debug)]
pub struct Got {
    pub from: MemberKey,
    pub at: Frame,
    pub zone: Zone,
    pub word: Hash,
    pub proof: CellsProof,
    pub bytes: Bytes,
    apart: [Hash; 5],
    /// It is the whole domain.
    all: bool,
}

impl Got {
    pub fn says(&self) -> [(CellAsk, Says); 1] {
        [(if self.all { CellAsk::ALL } else { ASK }, Says::Here(self.word))]
    }

    /// As the replica takes it, with [`Self::says`].
    pub fn as_came<'a>(&'a self, cells: &'a [(CellAsk, Says)]) -> Came<'a> {
        Came { at: self.at, cells, zone: &self.zone, rest: self.proof.rest, bytes: &self.bytes }
    }
}

/// What is to be done now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Wait,
    /// Ask them for what every part has, as of their newest frame.
    Ask(MemberKey),
    /// Ask them for the hashes of it, as of this frame.
    Word(MemberKey, Frame),
    /// What every part has is settled: ask them for all of the domain, as of the same frame.
    All(MemberKey, Frame),
    /// Start with what came ([`Starting::got`]).
    Start,
    Failed,
}

/// A start under way.
#[derive(Debug)]
pub struct Starting {
    inviter: Option<MemberKey>,
    unsure: bool,
    asked: Option<(MemberKey, HostTime)>,
    tries: BTreeMap<MemberKey, u32>,
    /// How often each was asked before they last gave something that nobody else said anything of: the next one's turn comes first, but it is no failure.
    turns: BTreeMap<MemberKey, u32>,
    got: Option<(Got, Confirm)>,
    /// When that came.
    since: HostTime,
    /// When the first one came, who gave any, and whether the inviter was asked once more for the last one ([`LEFT`]).
    first: Option<HostTime>,
    gave: BTreeSet<MemberKey>,
    asked_last: bool,
    /// How often somebody had other actions, and until when nobody is asked because of it.
    other_actions: u32,
    rests: HostTime,
    /// Since when somebody contradicts the one that is here, and who said what.
    against: Option<HostTime>,
    words: BTreeMap<MemberKey, Hash>,
    /// Who had no word for it, and what they said instead.
    no_word: BTreeMap<MemberKey, Says>,
    /// Since when a second one has other scripts.
    scripts: Option<HostTime>,
    /// All of the domain is wanted, and not only what every part has ([`Self::with_all`]).
    wants_all: bool,
    /// It was asked for, and it isn't here yet.
    waits: bool,
    /// How often it was asked for and nothing new came.
    all_failed: u32,
    /// How much of it has come over the line, whoever gave it ([`Self::has_come`]), and by the last time that it didn't come whole, bytes.
    came: usize,
    came_by_then: usize,
    /// When it was asked for last, and how long it took the last time that it did come, seconds.
    all_asked: HostTime,
    took: Option<f64>,
    /// What each last said instead of giving anything ([`Self::refused`]).
    refused: BTreeMap<MemberKey, Says>,
    /// Lines for the log.
    said: Vec<String>,
}

impl Starting {
    pub fn new(inviter: Option<MemberKey>, unsure: bool) -> Starting {
        Starting {
            inviter,
            unsure,
            asked: None,
            tries: BTreeMap::new(),
            turns: BTreeMap::new(),
            got: None,
            since: HostTime(0),
            first: None,
            gave: BTreeSet::new(),
            asked_last: false,
            other_actions: 0,
            rests: HostTime(0),
            against: None,
            words: BTreeMap::new(),
            no_word: BTreeMap::new(),
            scripts: None,
            wants_all: false,
            waits: false,
            all_failed: 0,
            came: 0,
            came_by_then: 0,
            all_asked: HostTime(0),
            took: None,
            refused: BTreeMap::new(),
            said: Vec::new(),
        }
    }

    /// With the whole domain and not only what every part has: whoever goes on in it keeps all of it, and nobody gives them what is far away later on.
    pub fn with_all(self) -> Starting {
        Starting { wants_all: true, ..self }
    }

    pub fn got(&self) -> Option<&Got> {
        self.got.as_ref().map(|(g, _)| g)
    }

    pub fn take_lines(&mut self) -> Vec<String> {
        std::mem::take(&mut self.said)
    }

    /// An answer of `from`'s came, its signature checked: `None` where it isn't theirs or they have nothing.
    pub fn came(&mut self, from: MemberKey, got: Option<(Frame, Zone, Hash, CellsProof, Bytes)>, now: HostTime) {
        if self.asked.is_none_or(|(k, _)| k != from) {
            return;
        }
        self.asked = None;
        let Some((at, zone, word, proof, bytes)) = got else { return };
        let Some((apart, _)) = apart_of(&bytes) else { return };
        let confirm = Confirm::new(from, at, word, proof.set, self.unsure, now);
        self.words = [(from, word)].into();
        self.no_word.clear();
        self.first.get_or_insert(now);
        self.gave.insert(from);
        (self.against, self.scripts, self.since) = (None, None, now);
        self.got = Some((Got { from, at, zone, word, proof, bytes, apart, all: false }, confirm));
    }

    /// So much of a whole domain has come over the line up to now.
    pub fn has_come(&mut self, bytes: usize) {
        self.came = bytes;
    }

    /// The whole domain came from `from`, its signature checked, or it doesn't come from them: `None`. It has to be of the frame and the actions that the others have
    /// confirmed, with the same that every part has. Otherwise all of it begins anew, with a newer frame.
    pub fn came_all(&mut self, from: MemberKey, came: Option<(Frame, Hash, CellsProof, Bytes)>, now: HostTime) {
        let Some((got, _)) = self.got.as_mut().filter(|(g, _)| self.waits && g.from == from) else { return };
        self.waits = false;
        let fits = |c: &(Frame, Hash, CellsProof, Bytes)| (c.0, c.1, c.2.set) == (got.at, got.word, got.proof.set);
        if let Some((_, _, proof, bytes)) = came.filter(fits) {
            let took = now.secs_since(self.all_asked);
            if took <= SLOW.as_secs_f64() || self.took.is_some_and(|before| took > before / 2.0) {
                (got.proof, got.bytes, got.all) = (proof, bytes, true);
                return;
            }
            self.said.push(format!(
                "join: all of the domain as of frame {} is here after {took:.0} s; asking for what changed since",
                got.at.0
            ));
            self.took = Some(took);
            // They did well: they are asked again.
            self.tries.remove(&from);
            return self.anew();
        }
        self.said.push(format!(
            "join: {} couldn't give all of the domain as of frame {}; beginning anew",
            crate::leave::player(from),
            got.at.0
        ));
        // They did give something, but somebody else's turn comes first.
        *self.turns.entry(from).or_default() += 1;
        if self.came > self.came_by_then {
            self.came_by_then = self.came;
            self.all_failed = 0;
            // Whoever gave a wrong start stays out ([`Self::wrong`]).
            self.tries.retain(|k, n| *k != from && *n >= TRIES);
        } else {
            self.all_failed += 1;
        }
        self.anew();
    }

    /// A newer start is asked for, and has the same time to be confirmed as the first one had: loading may have taken longer than that.
    fn anew(&mut self) {
        (self.got, self.first, self.asked_last) = (None, None, false);
        self.gave.clear();
    }

    /// `from` was asked and says this instead. For the log, once for each thing said: without it a join that fails tells nobody why.
    pub fn refused(&mut self, from: MemberKey, at: Frame, says: Says) {
        if self.refused.insert(from, says) != Some(says) {
            let of = if at == Frame(0) { "their newest frame".into() } else { format!("frame {}", at.0) };
            self.said.push(format!(
                "join: {} was asked for the domain as of {of} and {}",
                crate::leave::player(from),
                in_words(Some(&says))
            ));
        }
    }

    /// All of the domain is on its way.
    pub fn loads(&self) -> bool {
        self.waits
    }

    /// What one of the others has at the frame, its signature checked: the hash, what it says of its actions, and the five hashes of
    /// what may differ.
    pub fn word(&mut self, from: MemberKey, said: Option<(Hash, &CellsProof, [Hash; 5])>, now: HostTime) {
        let Some((got, confirm)) = &mut self.got else { return };
        let Some((word, proof, apart)) = said else { return };
        if !got.proof.is_like(&got.from, proof, &from) {
            // One of the two lacks an action yet: both are asked again. That is no failure of either.
            *self.turns.entry(got.from).or_default() += self.tries.remove(&got.from).unwrap_or(0);
            self.other_actions += 1;
            if self.other_actions > QUICK {
                self.rests = now.plus(Duration::from_secs(1));
            }
            self.said.push(format!("join: {} has other actions at frame {}", crate::leave::player(from), got.at.0));
            self.got = None;
            return;
        }
        self.words.insert(from, word);
        if word != got.word {
            self.against.get_or_insert(now);
            let same = |w: &Hash| self.words.values().filter(|x| *x == w).count();
            if same(&word) > same(&got.word) {
                // Two against one: from one of the two.
                self.said
                    .push(format!("join: {} stands alone with what every part has", crate::leave::player(got.from)));
                *self.tries.entry(got.from).or_default() = TRIES;
                self.got = None;
            }
            return;
        }
        let differ: Vec<&str> = SHOULD_FIT.iter().filter(|&&i| apart[i] != got.apart[i]).map(|&i| WHAT[i]).collect();
        if !differ.is_empty() && self.scripts.is_none() {
            self.said.push(format!(
                "join: {} and {} differ in {}",
                crate::leave::player(got.from),
                crate::leave::player(from),
                differ.join(", ")
            ));
            self.scripts = Some(now);
            return;
        }
        confirm.heard(Some((word, got.proof.set)));
    }

    /// One of the others has no word on what is here, and says this instead.
    pub fn no_word(&mut self, from: MemberKey, says: Says) {
        if self.got.as_ref().is_some_and(|(g, _)| g.from != from) {
            self.no_word.insert(from, says);
        }
    }

    /// What was started with isn't right: somebody else is asked.
    pub fn wrong(&mut self, why: &str) {
        let Some((got, _)) = self.got.take() else { return };
        self.said.push(format!("join: {} gave a wrong start: {why}", crate::leave::player(got.from)));
        *self.tries.entry(got.from).or_default() = TRIES;
    }

    /// What to do now, with these players linked to this one.
    pub fn next(&mut self, linked: &[MemberKey], now: HostTime) -> Act {
        if !self.wants_all {
            return self.settle(linked, now);
        }
        if let Some((got, _)) = &self.got {
            if got.all {
                return Act::Start;
            }
            let from = got.from;
            if self.waits && !linked.contains(&from) {
                self.came_all(from, None, now);
            } else if self.waits {
                return Act::Wait;
            }
        }
        if self.all_failed >= TRIES {
            return Act::Failed;
        }
        match (self.settle(linked, now), &self.got) {
            (Act::Start, Some((got, _))) => {
                (self.waits, self.all_asked) = (true, now);
                Act::All(got.from, got.at)
            }
            (act, _) => act,
        }
    }

    /// What every part has: whom to ask for it, or for their word on it, and whether what is here counts ([`Act::Start`]).
    fn settle(&mut self, linked: &[MemberKey], now: HostTime) -> Act {
        let undisputed = self.against.is_none() && self.scripts.is_none();
        if let Some((got, _)) = self.got.as_ref().filter(|_| undisputed && now >= self.since.plus(APART)) {
            let mut others = linked.iter().filter(|k| **k != got.from).peekable();
            if others.peek().is_some() && others.all(|k| self.no_word.get(k) == Some(&Says::NotWhole)) {
                self.said.push(format!(
                    "join: nobody else can tell what every part had at frame {}: begins with {}'s word alone",
                    got.at.0,
                    crate::leave::player(got.from)
                ));
                return Act::Start;
            }
        }
        if undisputed && self.first.is_some_and(|t| now >= t.plus(LEFT)) {
            let may = |k: &MemberKey| self.gave.contains(k) && linked.contains(k) && self.tries.get(k) != Some(&TRIES);
            let inviter = self.inviter.filter(|k| !self.asked_last && may(k));
            let fresh = now < self.since.plus(OLD);
            if let Some((got, _)) = self.got.as_ref().filter(|(g, _)| fresh && inviter.is_none_or(|k| k == g.from)) {
                self.said.push(format!(
                    "join: nobody has confirmed a start for {} s: begins with {}'s word alone, as of frame {} [{}]",
                    LEFT.as_secs(),
                    crate::leave::player(got.from),
                    got.at.0,
                    self.answers(linked, &got.from)
                ));
                return Act::Start;
            }
            if let Some(k) = inviter.filter(|k| self.asked.is_none_or(|(who, _)| who != *k)) {
                // The turn may just be with somebody who lags behind.
                (self.asked_last, self.got) = (true, None);
                return self.ask(k, now);
            }
        }
        if undisputed && now >= self.since.plus(OLD) {
            // Whoever gave it does give something, and is no reason to end the join. But another one may have what others vouch for (@chunks-reviewer).
            if let Some((got, _)) = self.got.take_if(|_| !linked.is_empty()) {
                *self.turns.entry(got.from).or_default() += self.tries.remove(&got.from).unwrap_or(0);
                self.said.push(format!(
                    "join: nobody else says what they had at frame {}: a newer one is asked for [{}]",
                    got.at.0,
                    self.answers(linked, &got.from)
                ));
            }
        }
        if let Some((got, confirm)) = &mut self.got {
            if self.against.is_some_and(|t| now >= t.plus(LEFT)) {
                // Nobody decides it: the word of whoever let them in, if that one gave it, or of the first.
                return match self.inviter.filter(|k| *k != got.from && self.words.contains_key(k)) {
                    Some(k) => {
                        *self.tries.entry(got.from).or_default() = TRIES;
                        (self.got, self.against) = (None, None);
                        self.ask(k, now)
                    }
                    None => Act::Start,
                };
            }
            if self.scripts.is_some_and(|t| now >= t.plus(APART)) {
                return Act::Start;
            }
            return match confirm.next(linked.iter().copied(), now) {
                Next::Wait => Act::Wait,
                Next::Ask(k) => Act::Word(k, got.at),
                Next::Enter => Act::Start,
            };
        }
        if self.asked.is_some_and(|(_, t)| now < t.plus(ANSWER)) || now < self.rests {
            return Act::Wait;
        }
        // Whoever let them in first, then whoever was asked least.
        let tries = |k: &MemberKey| self.tries.get(k).copied().unwrap_or(0);
        let of = |k: &MemberKey| (tries(k) + self.turns.get(k).copied().unwrap_or(0), Some(*k) != self.inviter, *k);
        match linked.iter().copied().filter(|k| tries(k) < TRIES).min_by_key(of) {
            Some(k) => self.ask(k, now),
            None if linked.is_empty() => Act::Wait,
            None => Act::Failed,
        }
    }

    /// What each of those linked but `giver` said instead of a word, for the log.
    fn answers(&self, linked: &[MemberKey], giver: &MemberKey) -> String {
        let one = |k: &MemberKey| format!("{} {}", crate::leave::player(*k), in_words(self.no_word.get(k)));
        linked.iter().filter(|k| *k != giver).map(one).collect::<Vec<_>>().join(", ")
    }

    fn ask(&mut self, k: MemberKey, now: HostTime) -> Act {
        *self.tries.entry(k).or_default() += 1;
        self.asked = Some((k, now));
        Act::Ask(k)
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::presence::{Centres, ORDINARY};

    use super::*;

    const A: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);
    const C: MemberKey = MemberKey([3; 32]);

    fn at(s: f64) -> HostTime {
        HostTime((s * 1e9) as i64)
    }

    fn h(n: u8) -> Hash {
        Hash([n; 32])
    }

    fn gives(s: &mut Starting, from: MemberKey, word: u8, set: u8, now: f64) {
        let zone = Zone { centres: Centres::of(Pos::ORIGIN, ORDINARY).expect("a place"), cells: 1 };
        let proof = CellsProof::new(h(set), h(0), Vec::new());
        let bytes = Bytes::from(vec![0; 5 * 32]);
        s.came(from, Some((Frame(600), zone, h(word), proof, bytes)), at(now));
    }

    fn says(s: &mut Starting, from: MemberKey, word: u8, set: u8, scripts: u8, now: f64) {
        let mut apart = [Hash::ZERO; 5];
        apart[2] = h(scripts);
        s.word(from, Some((h(word), &CellsProof::new(h(set), h(0), Vec::new()), apart)), at(now));
    }

    /// Also far out, and on the other side of the middle of the world.
    #[test]
    fn the_middle_of_a_cell_lies_in_it() {
        for x in [0.5, -0.5, 40.0, -1.0e6, 3.0e9] {
            let at = Pos::ORIGIN.checked_add(Offset([x, -x, 7.0])).expect("in range");
            for level in [ORDINARY, ORDINARY - 5] {
                let c = at.cell(level).expect("a cell");
                assert_eq!(middle(&c).and_then(|m| m.cell(level)), Some(c), "{x}, {level}");
            }
        }
    }

    /// What somebody says instead of giving anything is said once each time it is something else.
    #[test]
    fn a_refusal_is_in_the_log() {
        let mut s = Starting::new(Some(A), false).with_all();
        for (at, says) in [(0, Says::NotYet), (0, Says::NotYet), (600, Says::NotWhole)] {
            s.refused(A, Frame(at), says);
        }
        let lines = s.take_lines();
        assert!(lines.len() == 2 && lines[0].ends_with("isn't that far yet"), "{lines:?}");
        assert!(lines[1].contains("frame 600") && lines[1].ends_with("can't tell"), "{lines:?}");
    }

    /// With one player there, theirs counts. With more, a second one has to have the same first. Red without the second word.
    #[test]
    fn nobody_starts_on_one_word_if_there_are_two() {
        let mut s = Starting::new(Some(A), false);
        assert_eq!(s.next(&[A], at(0.0)), Act::Ask(A));
        assert_eq!(s.next(&[A], at(1.0)), Act::Wait);
        gives(&mut s, A, 7, 1, 1.0);
        assert_eq!(s.next(&[A], at(1.0)), Act::Start);

        let mut s = Starting::new(Some(A), false);
        assert_eq!(s.next(&[C, A, B], at(0.0)), Act::Ask(A));
        gives(&mut s, A, 7, 1, 1.0);
        assert_eq!(s.next(&[C, A, B], at(1.0)), Act::Word(B, Frame(600)));
        assert_eq!(s.next(&[C, A, B], at(1.5)), Act::Wait);
        says(&mut s, B, 7, 1, 0, 1.6);
        assert_eq!(s.next(&[C, A, B], at(1.6)), Act::Start);
    }

    /// What every part has is confirmed first, and then all of the domain is asked for, of the one who gave it and as of the same frame. However long that takes nobody
    /// else is asked for anything. If it doesn't come, or is of another state, all begins anew, and somebody else's turn comes first; after so many times the join fails.
    /// Red with a start on what every part has alone, and with a newer one asked for after ten seconds.
    #[test]
    fn all_of_the_domain_comes_once_a_second_one_has_confirmed_the_start() {
        let begin = || {
            let mut s = Starting::new(Some(A), false).with_all();
            assert_eq!(s.next(&[A, B], at(0.0)), Act::Ask(A));
            gives(&mut s, A, 7, 1, 0.5);
            assert_eq!(s.next(&[A, B], at(0.5)), Act::Word(B, Frame(600)));
            says(&mut s, B, 7, 1, 0, 1.0);
            assert_eq!(s.next(&[A, B], at(1.0)), Act::All(A, Frame(600)));
            assert!(s.loads());
            s
        };
        let all = |word: u8, set: u8, at: u64| {
            Some((Frame(at), h(word), CellsProof::new(h(set), h(9), Vec::new()), Bytes::from(vec![1; 500])))
        };
        let mut s = begin();
        for t in 1..200 {
            assert_eq!(s.next(&[A, B], at(1.0 + f64::from(t))), Act::Wait, "{t} s");
        }
        s.came_all(B, all(7, 1, 600), at(15.0));
        assert!(s.loads(), "nobody asked B");
        s.came_all(A, all(7, 1, 600), at(15.0));
        assert_eq!(s.next(&[A, B], at(15.0)), Act::Start);
        let got = s.got().expect("it is here");
        assert!(got.bytes.len() == 500 && got.proof.rest == h(9));
        assert!(matches!(got.says(), [(CellAsk::ALL, Says::Here(w))] if w == h(7)));

        for no in [None, all(8, 1, 600), all(7, 2, 600), all(7, 1, 720)] {
            let mut s = begin();
            s.came_all(A, no, at(2.0));
            assert!(s.got().is_none() && !s.loads());
            assert_eq!(s.next(&[A, B], at(2.0)), Act::Ask(B));
        }
        // Whoever gives it leaves.
        let mut s = begin();
        assert_eq!(s.next(&[B], at(2.0)), Act::Ask(B));

        let mut s = Starting::new(Some(A), false).with_all();
        for n in 0..TRIES {
            let t = f64::from(n);
            assert_eq!(s.next(&[A], at(t)), Act::Ask(A), "{n}");
            gives(&mut s, A, 7, 1, t);
            assert_eq!(s.next(&[A], at(t)), Act::All(A, Frame(600)));
            s.came_all(A, None, at(t));
        }
        assert_eq!(s.next(&[A], at(100.0)), Act::Failed);
    }

    /// (@chunks-reviewer) On a line that breaks again and again each time brings a little more, so the join goes on for as long as it takes. Once nothing new comes any more it fails after as many times
    /// as ever. Red with each time counted.
    #[test]
    fn a_line_that_breaks_often_ends_no_join() {
        let mut s = Starting::new(Some(A), false).with_all();
        let mut t = 0.0;
        for n in 0..5 * TRIES {
            assert_eq!(s.next(&[A], at(t)), Act::Ask(A), "{n}");
            gives(&mut s, A, 7, 1, t);
            assert_eq!(s.next(&[A], at(t)), Act::All(A, Frame(600)));
            s.has_come(100_000 * (n as usize + 1).min(4 * TRIES as usize));
            t += 10.0;
            // It doesn't come any more, or they aren't linked for a moment.
            if n % 2 == 0 {
                s.came_all(A, None, at(t));
            } else {
                let is = s.next(&[], at(t));
                assert!(is == Act::Wait || n + 1 == 5 * TRIES, "{n}: {is:?}");
            }
        }
        assert_eq!(s.next(&[A], at(t)), Act::Failed);
    }

    /// Over a slow line all of the domain takes minutes, and is as old as that once it is here. So it is asked for once more, of the same one, and then comes soon, since only what
    /// changed goes over the line. Not again and again: once it takes no less than half the time, it counts. Each time a second one confirms the start first. Red with a start on what is minutes
    /// old, and with one that nobody confirms, since the first one is that old.
    #[test]
    fn what_took_long_is_asked_for_once_more() {
        let mut s = Starting::new(Some(A), false).with_all();
        let (mut t, mut asked) = (0.0, 0);
        for takes in [480.0, 60.0, 40.0] {
            assert_eq!(s.next(&[A, B], at(t)), Act::Ask(A));
            gives(&mut s, A, 7, 1, t);
            assert_eq!(s.next(&[A, B], at(t)), Act::Word(B, Frame(600)));
            says(&mut s, B, 7, 1, 0, t);
            assert_eq!(s.next(&[A, B], at(t)), Act::All(A, Frame(600)));
            t += takes;
            asked += 1;
            let bytes = Bytes::from(vec![1; 500]);
            s.came_all(A, Some((Frame(600), h(7), CellsProof::new(h(1), h(9), Vec::new()), bytes)), at(t));
        }
        assert_eq!((asked, s.next(&[A, B], at(t))), (3, Act::Start));
    }

    /// Whoever stands alone against two isn't started with, and is asked no more.
    #[test]
    fn two_against_one_count() {
        let mut s = Starting::new(Some(A), false);
        s.next(&[A, B, C], at(0.0));
        gives(&mut s, A, 9, 1, 0.5);
        assert_eq!(s.next(&[A, B, C], at(0.5)), Act::Word(B, Frame(600)));
        says(&mut s, B, 7, 1, 0, 1.0);
        assert_eq!(s.next(&[A, B, C], at(2.0)), Act::Word(C, Frame(600)));
        says(&mut s, C, 7, 1, 0, 2.5);
        assert_eq!(s.next(&[A, B, C], at(2.5)), Act::Ask(B));
        gives(&mut s, B, 7, 1, 3.0);
        assert_eq!(s.next(&[A, B, C], at(3.0)), Act::Word(A, Frame(600)));
        says(&mut s, A, 9, 1, 0, 3.5);
        assert_eq!(s.next(&[A, B, C], at(4.5)), Act::Word(C, Frame(600)));
        says(&mut s, C, 7, 1, 0, 5.0);
        assert_eq!(s.next(&[A, B, C], at(5.0)), Act::Start);
    }

    /// Two who differ for good keep nobody out for longer than half a minute: then the one whose invitation it is counts.
    #[test]
    fn two_who_differ_keep_nobody_out() {
        for (inviter, first) in [(Some(A), A), (Some(B), B), (None, A)] {
            let mut s = Starting::new(inviter, false);
            assert_eq!(s.next(&[A, B], at(0.0)), Act::Ask(first));
            gives(&mut s, first, 9, 1, 0.5);
            let other = if first == A { B } else { A };
            assert_eq!(s.next(&[A, B], at(0.5)), Act::Word(other, Frame(600)));
            says(&mut s, other, 7, 1, 0, 1.0);
            for t in 1..30 {
                assert!(!matches!(s.next(&[A, B], at(f64::from(t))), Act::Start | Act::Ask(_)), "{t} s");
            }
            assert_eq!(s.next(&[A, B], at(31.1)), Act::Start);
        }
    }

    /// Another word for other actions is no contradiction: both are asked again, whoever was asked less first.
    #[test]
    fn other_actions_are_only_on_their_way() {
        let mut s = Starting::new(Some(A), false);
        s.next(&[A, B], at(0.0));
        gives(&mut s, A, 7, 1, 0.5);
        s.next(&[A, B], at(0.5));
        says(&mut s, B, 9, 2, 0, 1.0);
        assert_eq!(s.next(&[A, B], at(1.0)), Act::Ask(B));
    }

    /// Whoever can't say what they had at that frame won't be able to later either, since nobody keeps it for long. So after ten seconds a newer one is asked for, of each in turn, as often
    /// as it takes, and that counts as no failure. After half a minute the newest one counts. Not where somebody has another start for the same actions. Red with the same frame
    /// asked for on and on.
    #[test]
    fn what_nobody_else_can_say_anything_of_is_asked_for_anew() {
        let mut s = Starting::new(Some(A), false);
        assert_eq!(s.next(&[A, B], at(0.0)), Act::Ask(A));
        for round in 0..2 {
            let (t, [giver, other]) = (f64::from(round) * 10.5, if round % 2 == 0 { [A, B] } else { [B, A] });
            gives(&mut s, giver, 7, 1, t + 0.5);
            assert_eq!(s.next(&[A, B], at(t + 0.5)), Act::Word(other, Frame(600)), "round {round}");
            s.word(other, None, at(t + 1.0));
            assert_eq!(s.next(&[A, B], at(t + 4.5)), Act::Word(other, Frame(600)));
            assert_eq!(s.next(&[A, B], at(t + 10.5)), Act::Ask(other));
        }
        gives(&mut s, A, 7, 1, 21.5);
        assert_eq!(s.next(&[A, B], at(21.5)), Act::Word(B, Frame(600)));
        assert!(!matches!(s.next(&[A, B], at(30.4)), Act::Start | Act::Ask(_)));
        assert_eq!(s.next(&[A, B], at(30.5)), Act::Start);
        let mut s = Starting::new(Some(A), false);
        s.next(&[A, B], at(0.0));
        gives(&mut s, A, 7, 1, 0.5);
        s.next(&[A, B], at(0.5));
        says(&mut s, B, 8, 1, 0, 1.0);
        assert!(!matches!(s.next(&[A, B], at(11.0)), Act::Ask(_)));
    }

    /// Nobody else can tell what every part has, since something of it is a guess at theirs: then the one word there is counts, after five
    /// seconds. Not while one of them is silent, or only isn't that far yet, and not against another word. Red with a no taken for silence: this player
    /// never gets in.
    #[test]
    fn whoever_can_t_tell_keeps_nobody_out() {
        let begun = || {
            let mut s = Starting::new(Some(A), false);
            assert_eq!(s.next(&[A, B, C], at(0.0)), Act::Ask(A));
            gives(&mut s, A, 7, 1, 0.5);
            assert_eq!(s.next(&[A, B, C], at(0.5)), Act::Word(B, Frame(600)));
            s.no_word(B, Says::NotWhole);
            assert_eq!(s.next(&[A, B, C], at(1.5)), Act::Word(C, Frame(600)));
            s
        };
        let mut s = begun();
        s.no_word(C, Says::NotWhole);
        for t in [2.0, 3.0, 4.0] {
            assert_eq!(s.next(&[A, B, C], at(t)), Act::Wait, "{t} s");
        }
        assert_eq!(s.next(&[A, B, C], at(5.5)), Act::Start);
        assert!(s.take_lines().iter().any(|l| l.contains("word alone")));
        for word in [None, Some(Says::NotYet), Some(Says::NotKept)] {
            let mut s = begun();
            word.into_iter().for_each(|w| s.no_word(C, w));
            for t in [5.6, 7.0, 9.0, 10.4] {
                assert_ne!(s.next(&[A, B, C], at(t)), Act::Start, "{word:?}, {t} s");
            }
            assert!(matches!(s.next(&[A, B, C], at(10.5)), Act::Ask(_)), "{word:?}");
        }
        let mut s = begun();
        says(&mut s, C, 9, 1, 0, 2.0);
        for t in [2.5, 5.6, 20.0] {
            assert_ne!(s.next(&[A, B, C], at(t)), Act::Start, "{t} s");
        }
    }

    /// (@engine-architect) Whatever keeps the others from having a word, whoever comes in begins with the inviter's after half a minute, and the join doesn't fail: one is silent for
    /// good, never that far, or has other actions each time, or there are so many who can't tell that nobody gets round to them all. Red with the time counted from the
    /// newest start, and for other actions with each counted as a failure.
    #[test]
    fn nobody_is_kept_out_for_ever() {
        type Answer = fn(&mut Starting, MemberKey, f64);
        let ways: [(&str, usize, Answer); 4] = [
            ("silent", 1, |_, _, _| ()),
            ("not that far", 1, |s, k, _| s.no_word(k, Says::NotYet)),
            ("other actions", 1, |s, k, t| says(s, k, 9, 2, 0, t)),
            ("many", 12, |s, k, _| s.no_word(k, Says::NotWhole)),
        ];
        for (what, others, word) in ways {
            let linked: Vec<MemberKey> =
                std::iter::once(A).chain((0..others).map(|n| MemberKey([n as u8 + 2; 32]))).collect();
            let mut s = Starting::new(Some(A), false);
            let mut started = None;
            for t in (0..160).map(|n| f64::from(n) * 0.25) {
                match s.next(&linked, at(t)) {
                    Act::Ask(k) if k == A || what == "other actions" => gives(&mut s, k, 7, 1, t),
                    Act::Word(k, _) => word(&mut s, k, t),
                    Act::Start => {
                        started = Some((t, s.got().expect("a start").from));
                        break;
                    }
                    Act::Failed => panic!("{what}: failed after {t} s"),
                    Act::All(..) => panic!("{what}: nobody wanted the whole domain"),
                    Act::Ask(_) | Act::Wait => {}
                }
            }
            let (t, from) = started.unwrap_or_else(|| panic!("{what}: never"));
            assert!((30.0..=35.0).contains(&t) && from == A, "{what}: after {t} s, from {from:?}");
            assert!(s.take_lines().last().is_some_and(|l| l.contains("nobody has confirmed")), "{what}");
        }
    }

    /// Whoever was asked for their word and then left is no reason to wait for ever: what whoever is left gives counts then. Red with a newer one asked for only
    /// while there are two.
    #[test]
    fn whoever_leaves_before_they_say_anything_keeps_nobody_out() {
        for left in [A, B] {
            let mut s = Starting::new(Some(A), false);
            s.next(&[A, B], at(0.0));
            gives(&mut s, A, 7, 1, 0.5);
            assert_eq!(s.next(&[A, B], at(0.5)), Act::Word(B, Frame(600)));
            assert_eq!(s.next(&[left], at(10.5)), Act::Ask(left));
            gives(&mut s, left, 7, 1, 11.0);
            assert_eq!(s.next(&[left], at(11.0)), Act::Start);
        }
    }

    /// (@chunks-reviewer) Whoever let the player in lags, and nobody else knows of what they give. The other two agree, so the player is in with what one of them gives and the other one
    /// says. Red with the first one asked again each time.
    #[test]
    fn whoever_gives_what_nobody_knows_isn_t_the_only_one_asked() {
        let mut s = Starting::new(Some(A), false);
        assert_eq!(s.next(&[A, B, C], at(0.0)), Act::Ask(A));
        gives(&mut s, A, 7, 1, 0.5);
        for (t, who) in [(0.5, B), (1.5, C)] {
            assert_eq!(s.next(&[A, B, C], at(t)), Act::Word(who, Frame(600)));
            s.word(who, None, at(t + 0.5));
        }
        assert_eq!(s.next(&[A, B, C], at(10.5)), Act::Ask(B));
        gives(&mut s, B, 7, 1, 11.0);
        assert_eq!(s.next(&[A, B, C], at(11.0)), Act::Word(A, Frame(600)));
        s.word(A, None, at(11.5));
        assert_eq!(s.next(&[A, B, C], at(12.0)), Act::Word(C, Frame(600)));
        says(&mut s, C, 7, 1, 0, 12.5);
        assert_eq!(s.next(&[A, B, C], at(12.5)), Act::Start);
    }

    /// Where only the scripts differ a third one is asked, and after five seconds the giver's count.
    #[test]
    fn scripts_that_differ_are_written_down_and_taken() {
        let mut s = Starting::new(Some(A), false);
        s.next(&[A, B], at(0.0));
        gives(&mut s, A, 7, 1, 0.5);
        s.next(&[A, B], at(0.5));
        says(&mut s, B, 7, 1, 5, 1.0);
        assert!(s.take_lines().iter().any(|l| l.contains("scripts")));
        assert!(!matches!(s.next(&[A, B], at(1.0)), Act::Start));
        assert_eq!(s.next(&[A, B], at(6.1)), Act::Start);
    }

    /// Whoever doesn't answer, or gives a wrong start, isn't asked for ever, and with nobody left the join fails.
    #[test]
    fn a_start_that_nobody_gives_fails() {
        let mut s = Starting::new(Some(A), false);
        assert_eq!(s.next(&[A, B], at(0.0)), Act::Ask(A));
        assert_eq!(s.next(&[A, B], at(4.1)), Act::Ask(B));
        gives(&mut s, B, 7, 1, 5.0);
        s.wrong("another hash");
        let mut asked = Vec::new();
        let mut t = 5.0;
        loop {
            t += 4.1;
            match s.next(&[A, B], at(t)) {
                Act::Ask(k) => asked.push(k),
                Act::Failed => break,
                a => panic!("{a:?}"),
            }
        }
        assert_eq!(asked, vec![A; 7]);
    }
}
