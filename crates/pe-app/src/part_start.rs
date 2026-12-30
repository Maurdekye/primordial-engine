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
//!   a second word a newer one is asked for (found in a trace by @provenance-eng: a joiner asked for the same frame until the end). After [`GONE`] already if
//!   all the others have said that they can't, and one of them that it is gone there.
//! - **Nobody is kept out for ever:** [`LEFT`] after the first start came, the inviter's counts, or else what is here, as long as nobody contradicts it, whether the others are
//!   silent, never that far, or have other actions each time. It has to be a fresh one. If it is wrong, that shows once this player states what they have.
//! - **Whoever joins waits while nobody can tell** ([`Starting::patient`]): as long as something that every part has is a guess at everybody's, the join doesn't fail but goes on asking.
//!   Mostly it is certain again soon, and at a standstill once all have begun anew (`l46-960a`: turned away after 97 s). After [`PATIENCE`] it ends all the same: whoever asks may be
//!   among players of whom none has a world yet.
//! - **Two who differ for the same actions:** a third decides. Without one, after [`LEFT`], the one whose invitation it is counts, or
//!   else whoever was asked first: a changed game mustn't be able to keep everybody else out.
//! - **The whole domain comes last,** though it is what takes time: states are kept for seconds only, so a second word on it afterwards would come too late on a slow line.
//!   Its giver makes it once and keeps nothing for it. As long as pieces of it come nobody is asked for another one ([`Starting::loads`]).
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
/// The same once nobody else can say anything of it any more: long enough that nobody is asked again and again without a pause.
pub const GONE: Duration = Duration::from_secs(1);
/// How long two who differ keep a player out while no third one says anything, and how long anybody does who has no word at all.
pub const LEFT: Duration = Duration::from_secs(30);
/// How long a second word is waited for where only the scripts differ, or where nobody else can tell.
pub const APART: Duration = Duration::from_secs(5);
/// How long whoever joins waits for somebody who can tell what every part has, if they all say that they can't.
pub const PATIENCE: Duration = Duration::from_secs(15 * 60);
/// How far behind the present what the others did may be here for a newcomer to have all of it: how far everybody's work goes is known some moments later at best.
const WHOLE: Duration = Duration::from_secs(5);
/// So long after the last link went, what is here still counts as told by the others. Whoever isn't heard for 3 s counts as away (`AWAY_NS` in pe-agree), and then what is
/// missing of theirs holds nothing up any more. A link that only falls silent counts as gone after one of these (pe-net's `t_degraded`), so this has to stay below the other two (@chunks-reviewer).
const TOLD: Duration = Duration::from_secs(1);
/// How long a join goes on with nobody left who could give anything, once all have left. After a dropout, theirs or this player's own, a lost link is dialled again for longer ([`crate::entering::CUT_OFF`]).
pub const ALL_LEFT: Duration = Duration::from_secs(10);
/// For how long whoever asked for the start of the domain counts as somebody who loads it: they ask again and again.
const ASKED_LATELY: Duration = Duration::from_secs(30);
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
    /// Until when "can't tell" is no failure, once somebody has said so, and whether it is one at all ([`Self::patient`]).
    until: Option<HostTime>,
    patient: bool,
    /// All of the domain is wanted, and not only what every part has ([`Self::with_all`]).
    wants_all: bool,
    /// It was asked for, and it isn't here yet.
    waits: bool,
    /// How often it was asked for and didn't come.
    all_failed: u32,
    /// Since when nobody is linked who could give it ([`Self::nobody_gives`]).
    alone: Option<HostTime>,
    /// Whose link was closed on purpose ([`Self::left_for_good`]).
    gone: BTreeSet<MemberKey>,
    /// Who asked this player for the start of the domain, and when last: they have none either ([`Self::who_gives`]).
    load_too: BTreeMap<MemberKey, HostTime>,
    /// Who is asked before others that were asked as often ([`Self::asks_first`]).
    first_asked: BTreeSet<MemberKey>,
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
            until: None,
            patient: false,
            wants_all: false,
            waits: false,
            all_failed: 0,
            alone: None,
            gone: BTreeSet::new(),
            load_too: BTreeMap::new(),
            first_asked: BTreeSet::new(),
            refused: BTreeMap::new(),
            said: Vec::new(),
        }
    }

    /// With the whole domain and not only what every part has: whoever goes on in it keeps all of it, and nobody gives them what is far away later on.
    pub fn with_all(self) -> Starting {
        Starting { wants_all: true, ..self }
    }

    /// For somebody who joins: they have no other world to be in, so whoever says that they can't tell is asked again, for [`PATIENCE`].
    pub fn patient(self) -> Starting {
        Starting { patient: true, ..self }
    }

    /// Whether nobody has been asked yet.
    pub fn is_new(&self) -> bool {
        self.asked.is_none() && self.first.is_none() && self.tries.is_empty() && self.turns.is_empty()
    }

    /// These are asked before others that were asked as often: they know something already that the others will only hear ([`crate::leap::Leap::waits_to_ask`]). Whether there are none.
    pub fn asks_first(&mut self, who: BTreeSet<MemberKey>) -> bool {
        self.first_asked = who;
        self.first_asked.is_empty()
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
        // Whatever was on its way belonged to another one.
        self.waits = false;
        self.got = Some((Got { from, at, zone, word, proof, bytes, apart, all: false }, confirm));
    }

    /// The whole domain came from `from`, its signature checked, or it doesn't come from them: `None`. It has to be of the frame and the actions that the others have
    /// confirmed, with the same that every part has. Otherwise all of it begins anew, with a newer frame.
    pub fn came_all(&mut self, from: MemberKey, came: Option<(Frame, Hash, CellsProof, Bytes)>) {
        let Some((got, _)) = self.got.as_mut().filter(|(g, _)| self.waits && g.from == from) else { return };
        self.waits = false;
        let why = match came {
            None => "nothing whole came, or they didn't sign it",
            Some((at, ..)) if at != got.at => "it is as of another frame",
            Some((_, word, ..)) if word != got.word => "what every part has is another there",
            Some((_, _, proof, _)) if proof.set != got.proof.set => "with other actions",
            Some((_, _, proof, bytes)) => {
                (got.proof, got.bytes, got.all) = (proof, bytes, true);
                return;
            }
        };
        self.said.push(format!(
            "join: {} couldn't give all of the domain as of frame {} ({why}); beginning anew",
            crate::leave::player(from),
            got.at.0
        ));
        // They did give something, but somebody else's turn comes first.
        *self.turns.entry(from).or_default() += 1;
        self.all_failed += 1;
        self.got = None;
    }

    /// `from` was asked and says this instead. That is no failure if they only can't tell yet ([`Self::patient`]). It is written down once for each thing said: without it a join that
    /// fails tells nobody why.
    pub fn refused(&mut self, from: MemberKey, at: Frame, says: Says, now: HostTime) {
        // Also if it comes so late that somebody else has been asked since.
        if self.patient && says == Says::NotWhole {
            let until = *self.until.get_or_insert(now.plus(PATIENCE));
            if now < until {
                *self.turns.entry(from).or_default() += self.tries.remove(&from).unwrap_or(0);
            }
        }
        if self.refused.insert(from, says) != Some(says) {
            let of = if at == Frame(0) { "their newest frame".into() } else { format!("frame {}", at.0) };
            self.said.push(format!(
                "join: {} was asked for the domain as of {of} and {}",
                crate::leave::player(from),
                in_words(Some(&says))
            ));
        }
    }

    /// An answer of `from`'s was thrown away since a piece of it doesn't belong to the rest. For the log.
    pub fn misfit(&mut self, from: MemberKey, at: Frame, why: &str) {
        let who = crate::leave::player(from);
        self.said.push(format!("join: the answer of {who} as of frame {} doesn't fit together: {why}", at.0));
    }

    /// The link to `who` was closed on purpose, as by whoever quits, and isn't dialled again.
    pub fn left_for_good(&mut self, who: MemberKey) {
        self.gone.insert(who);
    }

    /// `who` asked this player for the start of the domain, so they load it as well.
    pub fn loads_too(&mut self, who: MemberKey, now: HostTime) {
        self.load_too.insert(who, now);
    }

    /// Those of `linked` who may have the domain: not whoever loads it themselves, by their own word (`loads`) or since they asked for it lately. Two who load as everybody else leaves would each wait for the other (@engine-architect).
    pub fn who_gives(&self, linked: &[MemberKey], loads: &dyn Fn(&MemberKey) -> bool, now: HostTime) -> Vec<MemberKey> {
        // Whoever has given something since has it now, however lately they asked (@chunks-reviewer).
        let asked =
            |k: &MemberKey| !self.gave.contains(k) && self.load_too.get(k).is_some_and(|t| now < t.plus(ASKED_LATELY));
        linked.iter().copied().filter(|k| !loads(k) && !asked(k)).collect()
    }

    /// At each tick of a join: who is `linked` and may have it ([`Self::who_gives`]), and whose link is `down`. Why the join ends, once nobody could give it for too long: with nobody to ask it waited for good, and the player saw it loading (batch 1105: everybody else quit
    /// while somebody still loaded). A link that only fell silent is dialled again, theirs or this player's own, so whoever isn't known to be [`Self::left_for_good`] may be back (@chunks-reviewer). Once the domain is here in full, [`Follows`] looks at that.
    pub fn nobody_gives(
        &mut self,
        linked: &[MemberKey],
        down: &BTreeSet<MemberKey>,
        now: HostTime,
    ) -> Option<&'static str> {
        self.gone.retain(|k| !linked.contains(k));
        if !linked.is_empty() || self.got.as_ref().is_some_and(|(g, _)| g.all) {
            self.alone = None;
            return None;
        }
        let since = *self.alone.get_or_insert(now);
        let have_left = !down.is_empty() && down.is_subset(&self.gone);
        let (most, why) = nobody_left(have_left);
        (now >= since.plus(most)).then_some(why)
    }

    /// All of the domain is on its way.
    pub fn loads(&self) -> bool {
        self.waits
    }

    /// What one of the others has at the frame, its signature checked: the hash, what it says of its actions, and the five hashes of
    /// what may differ.
    ///
    /// Once all of the domain is asked for it is decided, and a word that comes later changes nothing. It took away what the domain belongs to, that was thrown away when it came, and the next one that was given
    /// waited for a domain that nobody had been asked for: the player never got in, and nothing settled for the others meanwhile (case 46, `l46-922`).
    pub fn word(&mut self, from: MemberKey, said: Option<(Hash, &CellsProof, [Hash; 5])>, now: HostTime) {
        let Some((got, confirm)) = self.got.as_mut().filter(|_| !self.waits) else { return };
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
        self.no_word.remove(&from);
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
                self.came_all(from, None);
            } else if self.waits {
                return Act::Wait;
            }
        }
        if self.all_failed >= TRIES {
            return Act::Failed;
        }
        match (self.settle(linked, now), &self.got) {
            (Act::Start, Some((got, _))) => {
                self.waits = true;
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
        let good_for = if self.is_gone(linked) { GONE } else { OLD };
        if undisputed && now >= self.since.plus(good_for) {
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
        // Whoever was asked least, and of those whoever let them in, then one of [`Self::asks_first`].
        let tries = |k: &MemberKey| self.tries.get(k).copied().unwrap_or(0);
        let of = |k: &MemberKey| {
            (
                tries(k) + self.turns.get(k).copied().unwrap_or(0),
                Some(*k) != self.inviter,
                !self.first_asked.contains(k),
                *k,
            )
        };
        match linked.iter().copied().filter(|k| tries(k) < TRIES).min_by_key(of) {
            Some(k) => self.ask(k, now),
            None if linked.is_empty() => Act::Wait,
            None => Act::Failed,
        }
    }

    /// Whether waiting for a second word on what is here is of no use: each of the others has said that they can't tell, and at least one that they don't have it any more.
    fn is_gone(&self, linked: &[MemberKey]) -> bool {
        let Some((got, _)) = &self.got else { return false };
        let says = |k: &MemberKey| self.no_word.get(k);
        let mut others = linked.iter().filter(|k| **k != got.from);
        others.clone().any(|k| says(k) == Some(&Says::NotKept))
            && others.all(|k| matches!(says(k), Some(Says::NotKept | Says::NotWhole)))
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

/// A newcomer who has started with the whole domain, until what the others did since is here too, up to the present. The domain is from before they were let in, so without that they aren't even a member in their own
/// world: they had no body, and nothing ever settled for them (batch 1137, all others left just as the domain was there). If nobody is left who could give the rest, the join ends as if the domain hadn't come. It decides
/// nothing else: they come in and play as soon as they can.
#[derive(Debug, Default)]
pub struct Follows {
    /// Whose link was closed on purpose ([`Starting::left_for_good`]).
    gone: BTreeSet<MemberKey>,
    alone: Option<HostTime>,
    /// How many actions of others had come, and since when.
    had: Option<(u64, HostTime)>,
}

/// What there is to see for it on a tick.
pub struct Followed<'a> {
    pub linked: &'a [MemberKey],
    /// Those of them who still load the domain themselves: they have no more than this player.
    pub load: &'a [MemberKey],
    /// The members here, this player among them or not.
    pub members: &'a [MemberKey],
    pub me: MemberKey,
    /// Up to where everything that those who are heard did is here, and the present.
    pub complete: Frame,
    /// How many actions of others have come so far ([`pe_seams::agree::AgreeCounts::heard`]).
    pub heard: u64,
    pub at: Frame,
    pub hz: u32,
}

/// What comes of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Follow {
    Waits,
    /// All is here: from now on they are like anybody else.
    Whole,
    /// Nobody is left who could give the rest, for this reason.
    Ends(&'static str),
}

impl Follows {
    pub fn new(start: &Starting) -> Follows {
        Follows { gone: start.gone.clone(), alone: None, had: None }
    }

    pub fn left_for_good(&mut self, who: MemberKey) {
        self.gone.insert(who);
    }

    pub fn next(&mut self, seen: &Followed<'_>, now: HostTime) -> Follow {
        self.gone.retain(|k| !seen.linked.contains(k));
        // Whoever is linked and no member here was let in after what this player started with. They may have all of it, or be no further than this player: it is waited for that, but not for good.
        let gives = |k: &&MemberKey| !seen.load.contains(k);
        let since = if seen.linked.iter().filter(gives).any(|k| seen.members.contains(k)) {
            self.alone = None;
            None
        } else {
            Some(*self.alone.get_or_insert(now))
        };
        let near = seen.complete.0.saturating_add(WHOLE.as_secs() * u64::from(seen.hz)) >= seen.at.0;
        if near && seen.members.contains(&seen.me) && since.is_none_or(|t| now < t.plus(TOLD)) {
            return Follow::Whole;
        }
        let Some(since) = since else { return Follow::Waits };
        let over = |k: &MemberKey| *k == seen.me || self.gone.contains(k) || seen.load.contains(k);
        let have_left = seen.members.iter().all(over) && seen.linked.iter().filter(gives).count() == 0;
        // Over a slow line it takes a while until what they give makes them a member here, so it counts from the last action of somebody else's that came (@chunks-reviewer). `complete` can't tell: with everybody else silent it goes on by itself.
        let news = self.had.is_none_or(|(n, _)| seen.heard > n);
        if news {
            self.had = Some((seen.heard, now));
        }
        let since = self.had.filter(|_| !have_left).map_or(since, |(_, t)| t.max(since));
        let (most, why) = nobody_left(have_left);
        if now >= since.plus(most) { Follow::Ends(why) } else { Follow::Waits }
    }
}

/// How long a join goes on with nobody to ask, and why it ends then: whether all who had the domain `have_left`, or only their links are gone.
fn nobody_left(have_left: bool) -> (Duration, &'static str) {
    match have_left {
        true => (ALL_LEFT, "everybody who had the domain left before all of it was here"),
        false => (crate::entering::CUT_OFF, "the connection was lost to everybody who has the domain"),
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

    /// (Batch 1137, @chunks-reviewer) C has started with the domain, and the others go. If what they did since is here, C stays. If not the join ends, after ten seconds or, if only the links are gone, two minutes. Red with
    /// C taken for one who has all as soon as the domain is there, and with what seems whole once nobody waits for the others any more.
    #[test]
    fn whoever_lacks_what_was_done_since_can_t_stay_alone() {
        let all = [A, B, C];
        let see = |linked: &'static [MemberKey], members: &'static [MemberKey], complete: u64, at: u64| Followed {
            linked,
            load: &[],
            members,
            me: C,
            complete: Frame(complete),
            heard: 7,
            at: Frame(at),
            hz: 60,
        };
        let of = |s: &mut Follows, seen: Followed<'_>, t: f64| s.next(&seen, at(t));
        let new = || Follows::new(&Starting::new(Some(A), false).with_all());
        // With somebody there it takes as long as it takes, also until their own admission is here.
        let mut s = new();
        assert_eq!(of(&mut s, see(&[A], &[A, B], 1_440, 5_400), 0.0), Follow::Waits);
        assert_eq!(of(&mut s, see(&[A], &[A, B], 70_000, 70_000), 900.0), Follow::Waits, "they are no member here yet");
        assert_eq!(of(&mut s, see(&[A], &[A, B, C], 70_000, 70_100), 901.0), Follow::Whole);
        // All is here as they go.
        let mut s = new();
        all[..2].iter().for_each(|k| s.left_for_good(*k));
        assert_eq!(of(&mut s, see(&[], &[C], 5_400, 5_500), 0.0), Follow::Whole);
        for (gone, most) in [(vec![A, B], 10.0), (vec![A], 120.0)] {
            let mut s = new();
            gone.iter().for_each(|k| s.left_for_good(*k));
            assert_eq!(of(&mut s, see(&[], &[A, B], 1_440, 5_400), 0.0), Follow::Waits);
            // A moment later whoever isn't heard holds nothing up any more, and it looks as if all were here. If they just disappeared, their links are gone only a second after they were heard last.
            assert_eq!(of(&mut s, see(&[], &[A, B, C], 5_700, 5_700), 1.5), Follow::Waits);
            assert_eq!(of(&mut s, see(&[], &[A, B, C], 5_700, 5_700), 5.0), Follow::Waits);
            assert_eq!(of(&mut s, see(&[], &[A, B, C], 5_700, 5_700), most - 0.1), Follow::Waits);
            assert!(matches!(of(&mut s, see(&[], &[A, B, C], 5_700, 5_700), most), Follow::Ends(_)), "{gone:?}");
        }
        // One of them is back.
        let mut s = new();
        all[..2].iter().for_each(|k| s.left_for_good(*k));
        assert_eq!(of(&mut s, see(&[], &[A, B], 1_440, 5_400), 0.0), Follow::Waits);
        assert_eq!(of(&mut s, see(&[B], &[A, B], 1_440, 5_900), 9.0), Follow::Waits);
        assert_eq!(of(&mut s, see(&[], &[A, B], 1_440, 6_000), 11.0), Follow::Waits, "it counts anew");
        // (@engine-architect) A is gone, and B loads as well: they can't give the rest either. If B isn't known here at all they might, but they aren't waited for for good.
        let gone = || {
            let mut s = new();
            s.left_for_good(A);
            s
        };
        let mut s = gone();
        let with_b = |at| Followed { load: &[B], ..see(&[B], &[A, B], 1_440, at) };
        assert_eq!(of(&mut s, with_b(5_400), 0.0), Follow::Waits);
        assert_eq!(of(&mut s, with_b(5_900), 9.9), Follow::Waits);
        assert!(matches!(of(&mut s, with_b(6_000), 10.0), Follow::Ends(_)));
        let mut s = gone();
        assert_eq!(of(&mut s, see(&[B], &[A], 1_440, 5_400), 0.0), Follow::Waits);
        assert_eq!(of(&mut s, see(&[B], &[A], 1_440, 12_500), 119.9), Follow::Waits);
        assert!(matches!(of(&mut s, see(&[B], &[A], 1_440, 12_600), 120.0), Follow::Ends(_)));
        // Something of theirs comes over a slow line, so it counts from then on, whether this player is a member yet or not. Not with all gone who might have it.
        let more = |linked: &'static [MemberKey], members: &'static [MemberKey], heard: u64, at: u64| Followed {
            heard,
            ..see(linked, members, 1_440, at)
        };
        let both: [&'static [MemberKey]; 2] = [&[A], &[A, C]];
        for members in both {
            let mut s = gone();
            assert_eq!(of(&mut s, more(&[B], members, 7, 5_400), 0.0), Follow::Waits);
            assert_eq!(of(&mut s, more(&[B], members, 8, 11_400), 100.0), Follow::Waits);
            assert_eq!(of(&mut s, more(&[B], members, 8, 18_500), 219.9), Follow::Waits, "{members:?}");
            assert!(matches!(of(&mut s, more(&[B], members, 8, 18_600), 220.0), Follow::Ends(_)));
            let mut s = gone();
            assert_eq!(of(&mut s, more(&[B], members, 7, 5_400), 0.0), Follow::Waits);
            assert!(matches!(of(&mut s, more(&[B], members, 7, 12_600), 120.0), Follow::Ends(_)), "nothing came");
        }
        let mut s = gone();
        assert_eq!(of(&mut s, more(&[], &[A], 7, 5_400), 0.0), Follow::Waits);
        assert!(matches!(of(&mut s, more(&[], &[A], 8, 6_000), 10.0), Follow::Ends(_)));
        // What B gives makes them a member here.
        let mut s = gone();
        assert_eq!(of(&mut s, see(&[B], &[A], 1_440, 5_400), 0.0), Follow::Waits);
        assert_eq!(of(&mut s, see(&[B], &[A, B, C], 5_700, 5_800), 6.0), Follow::Whole);
    }

    /// (@engine-architect) Two load the domain as everybody else leaves. Neither counts for the other as somebody who has it: by their own word, or since they ask for it themselves. Whoever hasn't asked for a while may have it by now.
    #[test]
    fn whoever_loads_too_is_nobody_to_wait_for() {
        let mut s = Starting::new(Some(A), false).with_all().patient();
        assert_eq!(s.who_gives(&[A, B], &|_| false, at(0.0)), [A, B]);
        assert_eq!(s.who_gives(&[A, B], &|k| *k == B, at(0.0)), [A]);
        s.loads_too(B, at(1.0));
        assert_eq!(s.who_gives(&[A, B], &|_| false, at(30.9)), [A]);
        assert_eq!(s.who_gives(&[A, B], &|_| false, at(31.0)), [A, B]);
    }

    /// (@chunks-reviewer) B asked a moment ago and has the domain now, and A leaves. This player loads it from B, so the join goes on. Red with whoever asked lately taken for somebody who has none, also once they gave it.
    #[test]
    fn whoever_has_just_got_it_gives_it() {
        let mut s = Starting::new(Some(B), false).with_all().patient();
        let ends = |s: &mut Starting, t: f64| {
            let linked = s.who_gives(&[B], &|_| false, at(t));
            s.nobody_gives(&linked, &[A].into(), at(t)).is_some()
        };
        s.loads_too(B, at(1.0));
        assert_eq!(s.next(&[B], at(4.0)), Act::Ask(B));
        gives(&mut s, B, 1, 1, 5.0);
        s.left_for_good(A);
        assert!(!ends(&mut s, 6.0) && !ends(&mut s, 20.0));
        // By their own word they have none after all.
        assert!(s.who_gives(&[B], &|_| true, at(20.0)).is_empty());
    }

    /// What somebody says instead of giving anything is said once each time it is something else.
    #[test]
    fn a_refusal_is_in_the_log() {
        let mut s = Starting::new(Some(A), false).with_all();
        for (at, says) in [(0, Says::NotYet), (0, Says::NotYet), (600, Says::NotWhole)] {
            s.refused(A, Frame(at), says, HostTime(0));
        }
        let lines = s.take_lines();
        assert!(lines.len() == 2 && lines[0].ends_with("isn't that far yet"), "{lines:?}");
        assert!(lines[1].contains("frame 600") && lines[1].ends_with("can't tell"), "{lines:?}");
    }

    /// (Case 46, `l46-922`) Nobody has confirmed a start for half a minute, so it begins with one player's word alone, and all of the domain is asked of them. A moment later the others' words on it come: that they
    /// have other actions, or both something else. The domain comes all the same, and the player starts. The same if that word had come first and another start is given since. Red with such a word taken for one
    /// that still decides: the player waits for good.
    #[test]
    fn a_word_that_comes_once_the_domain_is_asked_for_changes_nothing() {
        let all = [A, B, C];
        for (words, sets) in [([7, 7], [2, 2]), ([9, 9], [1, 1])] {
            let mut s = Starting::new(None, false).with_all();
            let asked = |act: Act| match act {
                Act::Ask(k) => k,
                other => panic!("{other:?}"),
            };
            let first = asked(s.next(&all, at(0.0)));
            gives(&mut s, first, 7, 1, 0.0);
            let other = all.into_iter().find(|k| *k != first).expect("one");
            says(&mut s, other, 7, 2, 0, 0.1);
            let from = asked(s.next(&all, at(30.0)));
            gives(&mut s, from, 7, 1, 30.1);
            assert_eq!(s.next(&all, at(30.2)), Act::All(from, Frame(600)), "nobody has confirmed it for so long");
            let others = all.into_iter().filter(|k| *k != from);
            for (k, (word, set)) in others.zip(words.into_iter().zip(sets)) {
                says(&mut s, k, word, set, 0, 30.3);
            }
            assert_eq!(s.next(&all, at(30.4)), Act::Wait);
            assert!(s.loads() && s.got().is_some_and(|g| g.from == from));
            let proof = CellsProof::new(h(1), h(0), Vec::new());
            s.came_all(from, Some((Frame(600), h(7), proof, Bytes::from(vec![0; 5 * 32]))));
            assert_eq!(s.next(&all, at(31.0)), Act::Start);
        }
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
        s.came_all(B, all(7, 1, 600));
        assert!(s.loads(), "nobody asked B");
        s.came_all(A, all(7, 1, 600));
        assert_eq!(s.next(&[A, B], at(201.0)), Act::Start);
        let got = s.got().expect("it is here");
        assert!(got.bytes.len() == 500 && got.proof.rest == h(9));
        assert!(matches!(got.says(), [(CellAsk::ALL, Says::Here(w))] if w == h(7)));

        for no in [None, all(8, 1, 600), all(7, 2, 600), all(7, 1, 720)] {
            let mut s = begin();
            s.came_all(A, no);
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
            s.came_all(A, None);
        }
        assert_eq!(s.next(&[A], at(100.0)), Act::Failed);
    }

    /// (Batch 1105) Everybody leaves while the domain comes. Nobody can be asked any more, and ten seconds later the join ends, saying why. If the link to one of them only fell silent it is two minutes, for they may be back. Somebody who is there again
    /// in between begins it anew, and once all of it is here nobody is needed. Red with a wait that never ends, and with everybody taken for gone whose link is down.
    #[test]
    fn with_nobody_left_who_could_give_it_the_join_ends() {
        let begin = || {
            let mut s = Starting::new(Some(A), false).with_all().patient();
            s.next(&[A], at(0.0));
            gives(&mut s, A, 7, 1, 0.5);
            assert_eq!(s.next(&[A], at(0.5)), Act::All(A, Frame(600)));
            assert_eq!(s.nobody_gives(&[A], &BTreeSet::new(), at(1.0)), None);
            s
        };
        let both = BTreeSet::from([A, B]);
        for (gone, most, says) in [(&[A, B][..], 10.0, "left"), (&[A], 120.0, "connection was lost")] {
            let mut s = begin();
            gone.iter().for_each(|k| s.left_for_good(*k));
            assert_eq!(s.next(&[], at(2.0)), Act::Wait);
            assert_eq!(s.nobody_gives(&[], &both, at(2.0)), None);
            assert_eq!(s.nobody_gives(&[], &both, at(1.9 + most)), None);
            assert!(s.nobody_gives(&[], &both, at(2.0 + most)).is_some_and(|why| why.contains(says)), "{gone:?}");
        }
        let mut s = begin();
        [A, B].into_iter().for_each(|k| s.left_for_good(k));
        assert_eq!(s.nobody_gives(&[], &both, at(2.0)), None);
        assert_eq!(s.nobody_gives(&[A], &BTreeSet::from([B]), at(11.0)), None);
        assert_eq!(s.nobody_gives(&[], &both, at(13.0)), None, "it counts from anew");
        assert_eq!(s.nobody_gives(&[], &both, at(60.0)), None, "A came back, and only dropped this time");
        let got = s.got().expect("what every part has").clone();
        s.came_all(A, Some((got.at, got.word, got.proof, got.bytes)));
        assert_eq!(s.nobody_gives(&[], &both, at(500.0)), None);
        assert_eq!(s.next(&[], at(500.0)), Act::Start);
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
        for word in [None, Some(Says::NotYet)] {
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

    /// (Form 14, cases 27 and 31, found by @harness-eng) What is gone at all the others is asked for anew after a second and not after ten, and no more often than that; what
    /// came of the other one then counts as soon as somebody has the same. Not as long as one of them is silent or only not that far yet. Red with ten seconds for
    /// everything: whoever joined waited 12 to 15 s for their start.
    #[test]
    fn what_is_gone_at_everybody_else_is_asked_for_anew_at_once() {
        for of_c in [Says::NotKept, Says::NotWhole] {
            let mut s = Starting::new(Some(A), false);
            assert_eq!(s.next(&[A, B, C], at(0.0)), Act::Ask(A));
            gives(&mut s, A, 7, 1, 0.5);
            assert_eq!(s.next(&[A, B, C], at(0.5)), Act::Word(B, Frame(600)));
            s.no_word(B, Says::NotKept);
            assert_eq!(s.next(&[A, B, C], at(1.5)), Act::Word(C, Frame(600)), "C may have it still");
            s.no_word(C, of_c);
            assert_eq!(s.next(&[A, B, C], at(1.6)), Act::Ask(B), "{of_c:?}");
            assert!(s.take_lines().iter().any(|l| l.contains("a newer one is asked for")));
            // The same again: not before its second is over.
            gives(&mut s, B, 7, 1, 1.7);
            [A, C].into_iter().for_each(|k| s.no_word(k, Says::NotKept));
            for t in [1.8, 2.2, 2.6] {
                assert!(!matches!(s.next(&[A, B, C], at(t)), Act::Ask(_) | Act::Start), "{t} s");
            }
            assert_eq!(s.next(&[A, B, C], at(2.7)), Act::Ask(C));
            gives(&mut s, C, 7, 1, 2.8);
            says(&mut s, A, 7, 1, 0, 2.9);
            assert_eq!(s.next(&[A, B, C], at(2.9)), Act::Start);
        }
        // Whoever couldn't tell and then could counts, though it is gone at the last of the others (@chunks-reviewer).
        let mut s = Starting::new(Some(A), false);
        s.next(&[A, B, C], at(0.0));
        gives(&mut s, A, 7, 1, 0.5);
        s.no_word(B, Says::NotWhole);
        says(&mut s, B, 7, 1, 0, 1.4);
        s.no_word(C, Says::NotKept);
        assert_eq!(s.next(&[A, B, C], at(1.6)), Act::Start);
        for word in [None, Some(Says::NotYet)] {
            let mut s = Starting::new(Some(A), false);
            s.next(&[A, B, C], at(0.0));
            gives(&mut s, A, 7, 1, 0.5);
            s.no_word(B, Says::NotKept);
            word.into_iter().for_each(|w| s.no_word(C, w));
            for t in [1.6, 4.0, 10.4] {
                assert!(!matches!(s.next(&[A, B, C], at(t)), Act::Ask(_) | Act::Start), "{word:?}, {t} s");
            }
            assert!(matches!(s.next(&[A, B, C], at(10.5)), Act::Ask(_)), "{word:?}");
        }
    }

    /// (@engine-architect) Whatever keeps the others from having a word, whoever comes in begins with the inviter's after half a minute, and the join doesn't fail: one is silent for
    /// good, never that far, or has other actions each time, or there are so many who can't tell that nobody gets round to them all. Red with the time counted from the
    /// newest start, and for other actions with each counted as a failure.
    #[test]
    fn nobody_is_kept_out_for_ever() {
        type Answer = fn(&mut Starting, MemberKey, f64);
        let ways: [(&str, usize, Answer); 5] = [
            ("silent", 1, |_, _, _| ()),
            ("not that far", 1, |s, k, _| s.no_word(k, Says::NotYet)),
            ("gone", 1, |s, k, _| s.no_word(k, Says::NotKept)),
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

    /// (`l46-960a`, @engine-architect) What every part has is a guess at everybody's, for minutes. Whoever joins goes on asking them, by turns and not faster than before, and starts with the first who can tell. The second one's answers come only once the next one has been asked (@chunks-reviewer). One of them who never
    /// answers isn't asked for ever. If it takes too long the join fails after all, and whoever only goes over to the others' world stops as soon as ever. Red with each "can't tell" counted as a failure.
    #[test]
    fn whoever_joins_waits_while_nobody_can_tell() {
        let play = |mut s: Starting, tells: f64| {
            let (mut asked, mut t) = (BTreeMap::<MemberKey, u32>::new(), 0.0);
            let mut answers: Vec<(f64, MemberKey)> = Vec::new();
            loop {
                for (_, k) in answers.extract_if(.., |(due, _)| *due <= t) {
                    s.refused(k, Frame(0), Says::NotWhole, at(t));
                }
                match s.next(&[A, B, C], at(t)) {
                    Act::Ask(k) => {
                        *asked.entry(k).or_default() += 1;
                        if t >= tells && k != C {
                            return (t, asked, true);
                        }
                        if k != C {
                            answers.push((t + if k == B { 5.0 } else { 0.5 }, k));
                        }
                    }
                    Act::Failed => return (t, asked, false),
                    Act::Wait => {}
                    a => panic!("{a:?}"),
                }
                t += 0.5;
            }
        };
        let (t, asked, is_in) = play(Starting::new(Some(A), false).with_all().patient(), 300.0);
        assert!(is_in && t < 310.0, "{t}, {asked:?}");
        assert!(asked[&A] > 20 && asked[&A].abs_diff(asked[&B]) <= 1 && asked[&C] == TRIES, "{asked:?}");
        let (t, _, is_in) = play(Starting::new(Some(A), false).with_all().patient(), f64::MAX);
        let least = PATIENCE.as_secs_f64();
        assert!(!is_in && (least..least + 120.0).contains(&t), "{t}");
        let (t, _, is_in) = play(Starting::new(None, false).with_all(), f64::MAX);
        assert!(!is_in && t < 100.0, "{t}");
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
