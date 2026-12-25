//! (Regions, step 3d; agreement.md 3b) The members' statements about their parts of the world ([`pe_seams::Stated`]), and
//! up to which frame they settle it.
//!
//! **A frame is settled** once, for everybody who counts there ([`Statements::settle`]):
//! 1. all actions stamped below it are here, and each has stated it;
//! 2. every two statements fit: the same actions, the same of what both have, and what one told is what the other got;
//! 3. nobody misses anything that nobody else has whole, or holds something only as a guess that nobody has for real;
//! 4. this member's own statement is still what it holds; and
//! 5. no frame before it is known not to fit, and one has fitted with whoever is gone since ([`Statements::passes`]).
//!
//! Otherwise it waits, however long. It is said of stated frames alone: what differed between two of them and is equal again
//! shows only if it left something in a cell's running hash.
//!
//! **Kept** per member and frame: the statement with the highest number. A member numbers its statements one after another,
//! whatever frames they are for, so two that differ under one number prove that it says different things to different people
//! ([`Taken::Twice`]). The numbers go on after a restart, as [`crate::sigs`]' revisions do.
//!
//! **Everybody is compared with everybody** (step 3). Leaving out those who can't have touched a place is step 4.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::{Excluded, Included, Unbounded};
use std::sync::Arc;

use pe_seams::statement::{
    Ends, Heard, Lack, NewestCopy, Parted, Ranges, Stated, ToldUnlike, Unlike, With, still_apart,
};
use pe_seams::{Frame, MemberKey, ObjectId, Signature};

/// All statements are kept for this many stated frames behind this member's present (a minute and a half at three a second);
/// beyond it only every [`THIN`]th, while they aren't settled.
pub const WINDOW: u64 = 300;
/// Of the older ones, frames that are multiples of this many steps stay, so a member back from a long absence and the others
/// state some of the same.
pub const THIN: u64 = 10;
/// None is kept further behind than this many stated frames (two hours at three a second).
pub const OLDEST: u64 = 20_000;
/// Stated frames taken ahead of this member's present: another may be a few seconds ahead.
pub const AHEAD: u64 = 40;
/// How many stated frames that are settled stay, while somebody's statements are waited for who doesn't count yet: five seconds.
const LOOKED_AT: u64 = 16;
/// How many stated frames back it counts what others guessed ([`Heard::still`]): a round of about five seconds, also with 120 steps a second.
const STILL: u64 = 5;
/// An earlier frame at which two differed holds nothing up any more once everything has fitted at so many kept frames in a row ([`Statements::passes`]): about 10 seconds.
pub(crate) const FITS_AGAIN: usize = 5;
/// So many names of things take about as much room as one of a place ([`MAX_LACKS_KEPT`]).
const THINGS_FOR_A_PLACE: usize = 4;
/// How many stated frames back it is looked for somebody who lacks what they were told ([`Statements::untold`]).
const UNTOLD: usize = 8;
/// The most places that one member's statements kept here name in all: enough for one that comes somewhere new and misses all
/// of it for some seconds, and no more than about 1 MB. For more, the oldest of them go ([`Statements::take`]).
pub const MAX_LACKS_KEPT: usize = 16_384;

/// For so many rounds the newest version of something that nobody has for real counts ([`Statements::newest_copies`]). After that it is drawn among all who guess it.
const BY_VERSION: u64 = 3;

/// Up to when what `s` says it has of `x` is right, as a guess or an old copy.
fn version(s: &Stated, x: &ObjectId) -> Option<Frame> {
    s.copies.binary_search_by_key(x, |(y, _)| *y).ok().map(|i| s.copies[i].1)
}

/// What is held of the three rounds before one ([`Statements::before`]).
struct Before<'a> {
    /// Whether there were three, and nothing in them has settled.
    long_enough: bool,
    /// Whether this member was there from the first of them on.
    there_since: bool,
    /// Of each stated frame what those said who count there, and whether that is all of them.
    frames: Vec<(Vec<&'a Stated>, bool)>,
}

impl Before<'_> {
    /// Whether `x` was guessed, and nobody had it for real, at every one of these frames. `None` if what is held here doesn't say: a statement of somebody who counts is missing, or this member
    /// came only later. Whoever can tell comes to the same.
    fn is_long(&self, x: &ObjectId) -> Option<bool> {
        if !self.long_enough {
            return Some(false);
        }
        let has = |v: &[ObjectId]| v.binary_search(x).is_ok();
        let mut knows = self.there_since;
        for (stated, is_all) in &self.frames {
            let is_guessed = stated.iter().any(|s| has(&s.open));
            // Whoever guesses more than they name may guess this one, too.
            let is_none = *is_all && !is_guessed && !stated.iter().any(|s| s.more);
            if is_none || stated.iter().any(|s| has(&s.vouched)) {
                return Some(false);
            }
            knows &= *is_all && is_guessed;
        }
        knows.then_some(true)
    }
}

/// What `s` counts for of [`MAX_LACKS_KEPT`]. The few things that most name take no room worth counting.
fn room(s: &Stated) -> usize {
    s.lacks.len() + (s.open.len() + s.vouched.len() + s.copies.len()) / THINGS_FOR_A_PLACE
}

/// A statement as it goes to the others.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    pub signer: MemberKey,
    /// One more with each statement of the signer's, whatever frame it is for.
    pub number: u64,
    pub stated: Stated,
    pub sig: Signature,
}

/// How two statements go together ([`Statements::unlike`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fit {
    Fits,
    /// Something between them is on its way by its own path.
    Waits,
    Unlike {
        acts: bool,
    },
}

/// Why a frame isn't settled yet. Of two members, the lower key comes first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Wait {
    /// Not all actions stamped below it are here.
    Actions,
    /// This member hasn't stated it.
    Unstated(MemberKey),
    /// The two computed it with different actions, or have something else in common that differs because of it.
    OtherActions(MemberKey, MemberKey),
    /// One of the two doesn't reckon with the other there.
    NotNamed(MemberKey, MemberKey),
    /// The two were apart, and one of them doesn't know yet from where on what they tell each other counts.
    BeginsAnew(MemberKey, MemberKey),
    /// This member still reckons with somebody whose time had ended there.
    Reckons(MemberKey),
    /// What the first told isn't what the second got: it is on its way, or was corrected.
    Told { by: MemberKey, to: MemberKey },
    /// This member misses something that nobody else has whole.
    Lacks(MemberKey),
    /// This member guesses something that nobody has for real.
    Guesses(MemberKey),
    /// What both have differs. If this is all there is ([`Statements::apart`]), one of them computes wrongly.
    Differ(MemberKey, MemberKey),
}

impl Wait {
    /// Whom it is about, and a word for it. [`Self::Actions`] is about nobody here: the node knows whose are missing.
    pub fn about(&self) -> (Vec<MemberKey>, &'static str) {
        match *self {
            Wait::Actions => (vec![], "actions"),
            Wait::Unstated(m) => (vec![m], "unstated"),
            Wait::OtherActions(a, b) => (vec![a, b], "other-actions"),
            Wait::NotNamed(a, b) => (vec![a, b], "not-named"),
            Wait::BeginsAnew(a, b) => (vec![a, b], "begins-anew"),
            Wait::Reckons(m) => (vec![m], "reckons"),
            Wait::Told { by, to } => (vec![by, to], "told"),
            Wait::Lacks(m) => (vec![m], "lacks"),
            Wait::Guesses(m) => (vec![m], "guesses"),
            Wait::Differ(a, b) => (vec![a, b], "differ"),
        }
    }
}

/// What [`Statements::take`] did with one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Taken {
    Kept,
    /// Held already, or one with a higher number for the same frame is.
    Old,
    /// Off the grid, or for a frame that isn't kept here.
    OutOfWindow,
    /// More places than are kept of one member ([`MAX_LACKS_KEPT`]), and all the others that name any are for later frames.
    TooMuch,
    /// It differs from one with the same number: both, as proof against their signer. The first stays.
    Twice(Box<[Statement; 2]>),
}

#[derive(Clone, Debug)]
struct Held {
    number: u64,
    stated: Arc<Stated>,
    sig: Signature,
}

/// The statements this member holds, and what follows from them ([module docs](self)).
#[derive(Debug)]
pub struct Statements {
    me: MemberKey,
    every: u64,
    held: BTreeMap<Frame, BTreeMap<MemberKey, Held>>,
    /// Which frame each number kept was for.
    numbers: BTreeMap<(MemberKey, u64), Frame>,
    /// Each member's newest number seen, kept or not.
    newest: BTreeMap<MemberKey, u64>,
    /// The same for each game of theirs, by its start counter: only the last few ([`GAMES`]).
    of_games: BTreeMap<(MemberKey, u32), u64>,
    /// The newest frame each of them has stated.
    furthest: BTreeMap<MemberKey, Frame>,
    /// By the numbers of each one's statements: before which frame none of their earlier ones will be put right any more
    /// ([`Self::is_final`]). Only those that say more than every later one of the same game, so one for each game as a rule.
    done_to: BTreeMap<MemberKey, BTreeMap<u64, Frame>>,
    /// How many places each member's kept statements name.
    lacks: BTreeMap<MemberKey, usize>,
    /// Which statement of whom isn't kept any more for that, by its frame and with its number, for as long as the frame is kept: neither it
    /// nor an earlier one is taken again.
    let_go: BTreeMap<Frame, BTreeMap<MemberKey, u64>>,
    /// How many of each member's went so.
    went: BTreeMap<MemberKey, u64>,
    /// The first frame that this member stated.
    first_own: Option<Frame>,
    /// What went into this member's own statements.
    heard: BTreeMap<Frame, Heard>,
    /// Frames to look at again.
    changed: BTreeSet<Frame>,
    settled: Option<Frame>,
    /// The first frame stated after this world was last put together with others', which is where it begins.
    begins: Option<Frame>,
    /// What this member had stated of the frame that was settled when that was taken back, until it states it anew. For the log.
    taken_back: Option<Arc<Stated>>,
    /// What it stated otherwise then ([`Self::take_said_anew`]).
    said_anew: Vec<(Frame, String)>,
    /// Where members who are gone, or were, don't count.
    ends: Ends,
    /// (Step 4) Who counts again once a statement of theirs fits. The others settle without them, so theirs come too late for that.
    looked_for: BTreeSet<MemberKey>,
    boot: u32,
    signed: u32,
}

impl Statements {
    /// `me`'s, of every `every`th frame.
    pub fn new(me: MemberKey, every: u64) -> Statements {
        Statements {
            me,
            every: every.max(1),
            held: BTreeMap::new(),
            numbers: BTreeMap::new(),
            newest: BTreeMap::new(),
            of_games: BTreeMap::new(),
            furthest: BTreeMap::new(),
            done_to: BTreeMap::new(),
            lacks: BTreeMap::new(),
            let_go: BTreeMap::new(),
            went: BTreeMap::new(),
            first_own: None,
            heard: BTreeMap::new(),
            changed: BTreeSet::new(),
            settled: None,
            begins: None,
            taken_back: None,
            said_anew: Vec::new(),
            ends: Ends::default(),
            looked_for: BTreeSet::new(),
            boot: 0,
            signed: 0,
        }
    }

    /// The interval in force, which changes with the world's rate. A statement held for a frame off the new grid ages out.
    pub fn set_every(&mut self, every: u64) {
        self.every = every.max(1);
    }

    /// The durable start counter that this member's numbers carry.
    pub fn set_boot(&mut self, boot: u32) {
        self.boot = boot;
    }

    pub fn every(&self) -> u64 {
        self.every
    }

    /// Who states that it got something else from this member than this one states it told, at the newest frame before
    /// `before` that both have stated.
    pub fn untold(&self, before: Frame) -> Vec<MemberKey> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        // Whoever states nothing any more isn't looked for all the way back.
        for (f, of) in self.held.range(..before).rev().take(UNTOLD) {
            let Some(mine) = of.get(&self.me) else { continue };
            // What was told while one of the two didn't count is nothing.
            for w in mine.stated.with.iter().filter(|w| [&self.me, &w.member].iter().all(|m| self.ends.counts(m, *f))) {
                let theirs = of.get(&w.member).and_then(|h| h.stated.with.iter().find(|t| t.member == self.me));
                if let Some(t) = theirs.filter(|_| seen.insert(w.member))
                    && t.since == w.since
                    && t.got != w.told
                {
                    out.push(w.member);
                }
            }
        }
        out
    }

    /// The newest frame at which `who` states to have got just what this member states to have told them. The hashes run over all before
    /// it, so that holds for every frame up to there.
    pub fn told_right_to(&self, who: &MemberKey) -> Option<Frame> {
        self.held.iter().rev().find_map(|(f, of)| {
            let with = |m: &MemberKey, other: &MemberKey| of.get(m)?.stated.with.iter().find(|w| w.member == *other);
            let (mine, theirs) = (with(&self.me, who)?, with(who, &self.me)?);
            (mine.since == theirs.since && theirs.got == mine.told).then_some(*f)
        })
    }

    /// Whose statement and this member's don't fit at the newest frame before `before` that both have stated, in what they had to
    /// get or in what they hold; or at the first one that isn't settled, if they fit again since: a push counts for a second, and
    /// nothing settles past that all the same. What one of them says it lacks isn't compared: that is on its way by its own path.
    pub fn unlike(&self, before: Frame) -> Vec<Unlike> {
        let mut out: BTreeMap<MemberKey, Unlike> = BTreeMap::new();
        let (mut done, mut fits) = (BTreeSet::new(), BTreeMap::new());
        for (f, of) in self.held.range(..before).rev().take(UNTOLD) {
            for m in of.keys().filter(|m| **m != self.me) {
                let Some(fit) = (!done.contains(m)).then(|| self.fit(*f, of, m)).flatten() else { continue };
                match (out.get_mut(m), fit) {
                    // Further back: up to the last one that fits.
                    (Some(u), Fit::Fits) => (u.fitted, _) = (Some(*f), done.insert(*m)),
                    (Some(_), _) => {}
                    (None, Fit::Unlike { acts }) => {
                        out.insert(*m, Unlike { with: *m, fitted: self.settled, now: *f, acts });
                    }
                    (None, fit) => {
                        done.insert(*m);
                        if fit == Fit::Fits {
                            fits.insert(*m, self.settled);
                        }
                    }
                }
            }
        }
        // Those who fit now: what isn't settled yet, from its beginning.
        for (f, of) in self.held.range(..before).take(UNTOLD) {
            fits.retain(|m, fitted| {
                match self.fit(*f, of, m) {
                    Some(Fit::Fits) => *fitted = Some(*f),
                    Some(Fit::Unlike { acts }) => {
                        out.insert(*m, Unlike { with: *m, fitted: *fitted, now: *f, acts });
                        return false;
                    }
                    Some(Fit::Waits) => return false,
                    None => {}
                }
                true
            });
        }
        out.into_values().collect()
    }

    /// From which frame on each of the others has what it and this member tell each other count, by its newest statement.
    pub fn named_since(&self) -> Vec<(MemberKey, Frame)> {
        let mut out: BTreeMap<MemberKey, Frame> = BTreeMap::new();
        for (m, h) in self.held.values().rev().take(UNTOLD).flatten().filter(|(m, _)| **m != self.me) {
            if let Some(w) = h.stated.with(&self.me) {
                out.entry(*m).or_insert(w.since);
            }
        }
        out.into_iter().collect()
    }

    /// Who has something else of what the two told each other than this member, at the newest frame that both have stated and at which both count. Not while the two still count it from
    /// different frames. It looks at what is stated of the last `back` frames before this member's newest one.
    pub fn told_unlike(&self, back: u64) -> Vec<ToldUnlike> {
        // Others may have stated far ahead of it.
        let newest = self.held.iter().rev().find(|(_, of)| of.contains_key(&self.me)).map_or(0, |(f, _)| f.0);
        let (mut out, mut done) = (BTreeMap::<MemberKey, ToldUnlike>::new(), BTreeSet::new());
        let mut all: Option<usize> = None;
        for (f, of) in self.held.range(Frame(newest.saturating_sub(back))..).rev() {
            let Some(mine) = of.get(&self.me) else { continue };
            // Mostly that is so at the first frame or two.
            if done.len() >= *all.get_or_insert(mine.stated.with.len()) {
                break;
            }
            for w in mine.stated.with.iter().filter(|w| [&self.me, &w.member].iter().all(|m| self.ends.counts(m, *f))) {
                let theirs = of.get(&w.member).filter(|_| !done.contains(&w.member));
                let Some(t) = theirs.and_then(|h| h.stated.with(&self.me)) else { continue };
                // As long as one of them is still working out what the other did, what they compare says nothing, and counting it anew would only put off their being one again. Nor does an older frame: the
                // last ones before a short time apart may name something told that never came (@chunks-reviewer).
                if w.acts == With::not_in_yet(&self.me) || t.acts == With::not_in_yet(&w.member) {
                    done.insert(w.member);
                    continue;
                }
                let (told, got, since) = (w.told != t.got, t.told != w.got, w.since == t.since);
                let acts = w.acts != t.acts;
                let fits = since && !told && !got && !acts;
                match out.get_mut(&w.member) {
                    Some(u) if fits => u.fits = Some(*f),
                    Some(_) => continue,
                    None if since && !fits => {
                        out.insert(w.member, ToldUnlike { who: w.member, at: *f, told, got, acts, fits: None });
                        continue;
                    }
                    None => {}
                }
                done.insert(w.member);
            }
        }
        out.into_values().collect()
    }

    /// Up to where each of the others had settled when it signed its newest statement.
    pub fn settled_by(&self) -> Vec<(MemberKey, Frame)> {
        let mut out: BTreeMap<MemberKey, Frame> = BTreeMap::new();
        for (m, h) in self.held.values().rev().take(UNTOLD).flatten().filter(|(m, _)| **m != self.me) {
            out.entry(*m).or_insert(h.stated.settled);
        }
        out.into_iter().collect()
    }

    /// Who doesn't count now and will again once their statement fits.
    pub fn look_for(&mut self, who: BTreeSet<MemberKey>) {
        self.looked_for = who;
    }

    /// Whether a statement of `signer`'s for `frame`, which is settled, is taken all the same.
    pub fn looks_at(&self, signer: &MemberKey, frame: Frame) -> bool {
        self.looked_for.contains(signer) && self.on_grid(frame) && self.still_looked_at(frame)
    }

    fn still_looked_at(&self, frame: Frame) -> bool {
        let settled = self.settled.filter(|s| !self.looked_for.is_empty() && frame <= *s);
        settled.is_some_and(|s| (s.0 - frame.0) / self.every <= LOOKED_AT)
    }

    /// Whether `who`'s statement and this member's fit at a frame from `from` on. With the same actions behind them, since those are
    /// compared too.
    pub fn fits_from(&self, who: &MemberKey, from: Frame) -> bool {
        self.held.range(from..).any(|(_, of)| {
            let (Some(mine), Some(theirs)) = (of.get(&self.me), of.get(who)) else { return false };
            let mut waits = Vec::new();
            pair((self.me, &*mine.stated), (*who, &*theirs.stated), &mut waits);
            waits.is_empty()
        })
    }

    /// How `m`'s statement and this member's go together at `f`, of which `of` is what was stated. `None` if one of them has none, or
    /// doesn't count there.
    fn fit(&self, f: Frame, of: &BTreeMap<MemberKey, Held>, m: &MemberKey) -> Option<Fit> {
        let (mine, theirs) = (&*of.get(&self.me)?.stated, &*of.get(m)?.stated);
        if ![m, &self.me].iter().all(|m| self.ends.counts(m, f)) {
            return None;
        }
        let mut waits = Vec::new();
        pair((self.me, mine), (*m, theirs), &mut waits);
        // Of whoever's world isn't put together with the other's yet nothing has to be asked: it has it here, and is working it out.
        let apart = still_apart((&self.me, mine), (m, theirs));
        let acts = !apart && waits.iter().any(|w| matches!(w, Wait::OtherActions(..)));
        let holds = mine.is_whole() && theirs.is_whole() && matches!(waits[..], [Wait::Differ(..)]);
        Some(match waits.is_empty() {
            true => Fit::Fits,
            false if acts || holds => Fit::Unlike { acts },
            false => Fit::Waits,
        })
    }

    /// The newest frame settled.
    pub fn settled(&self) -> Option<Frame> {
        self.settled
    }

    #[cfg(test)]
    pub(crate) fn has_settled(&mut self, upto: Frame) {
        self.settled = Some(upto);
    }

    /// Whether `frame` is one that is stated.
    pub fn on_grid(&self, frame: Frame) -> bool {
        frame.0.is_multiple_of(self.every)
    }

    /// Whether a statement for `frame` is kept, with this member's present at `present`.
    pub fn keeps(&self, frame: Frame, present: Frame) -> bool {
        let behind = present.0.saturating_sub(frame.0) / self.every;
        self.on_grid(frame)
            && self.settled.is_none_or(|s| frame > s)
            && frame.0 <= present.0.saturating_add(AHEAD * self.every)
            && (behind <= WINDOW || behind <= OLDEST && frame.0.is_multiple_of(THIN * self.every))
    }

    /// Whether this member still states `frame`: one that is kept, or one settled a moment ago while somebody's statements are looked for.
    /// Those who settled it with this member don't take it any more ([`Self::take`]), so nothing settled changes by it.
    pub fn states(&self, frame: Frame, present: Frame) -> bool {
        self.keeps(frame, present) || self.on_grid(frame) && self.still_looked_at(frame)
    }

    /// What the others state at `frame` that goes into this member's own.
    pub fn heard(&self, frame: Frame) -> Heard {
        let round = self.held.range(Frame(frame.0.saturating_sub(STILL * self.every))..frame);
        let others = round.flat_map(|(_, of)| of.iter().filter(|(m, _)| **m != self.me));
        let still = others.flat_map(|(_, h)| h.stated.open.iter().copied()).collect();
        Heard { still, ..self.heard_there(frame) }
    }

    /// The same without what they guessed before that frame. All frames that are kept are asked for it over and over while nothing settles.
    fn heard_there(&self, frame: Frame) -> Heard {
        let mut heard = Heard::default();
        for (m, h) in self.held.get(&frame).into_iter().flatten().filter(|(m, _)| **m != self.me) {
            if !h.stated.lacks.is_empty() {
                heard.lacks.insert(*m, h.stated.lacks.clone());
            }
            if !h.stated.open.is_empty() {
                heard.open.insert(*m, h.stated.open.clone());
            }
            if !h.stated.copies.is_empty() {
                heard.copies.insert(*m, h.stated.copies.iter().map(|(x, _)| *x).collect());
            }
        }
        heard
    }

    /// The frames that this member has stated with something else in mind than what the others state now: to be stated again.
    pub fn outdated(&self) -> Vec<Frame> {
        self.heard.iter().filter(|(f, h)| self.heard_there(**f) != **h).map(|(f, _)| *f).collect()
    }

    /// This member states `stated`, made with `heard` ([`Self::heard`]) in mind: the number to sign it under, or `None` if it
    /// has said just that already, or the frame isn't kept. The signature goes in with [`Self::signed`].
    pub fn own(&mut self, stated: Stated, heard: Heard, present: Frame) -> Option<Statement> {
        let frame = stated.frame;
        let said = self.held.get(&frame).and_then(|of| of.get(&self.me));
        // That more is settled since, or forgotten, is no reason to say it again.
        let same = said
            .is_some_and(|h| *h.stated == Stated { settled: h.stated.settled, from: h.stated.from, ..stated.clone() });
        let stated = Stated { settled: self.settled.unwrap_or(Frame(0)).min(frame), ..stated };
        if !self.states(frame, present) || !stated.is_well_formed(&self.me) {
            return None;
        }
        if let Some(was) = self.taken_back.take_if(|was| was.frame <= frame).filter(|was| was.frame == frame) {
            self.said_anew.push((frame, otherwise(&was, &stated)));
        }
        self.first_own = Some(self.first_own.map_or(frame, |f| f.min(frame)));
        self.heard.insert(frame, Heard { still: BTreeSet::new(), ..heard });
        if same {
            self.changed.insert(frame);
            return None;
        }
        self.signed = self.signed.wrapping_add(1);
        let number = (u64::from(self.boot) << 32) | u64::from(self.signed);
        let s = Statement { signer: self.me, number, stated, sig: Signature([0; 64]) };
        self.insert(&s);
        self.note(self.me, number);
        Some(s)
    }

    /// The signature under this member's own statement, for those it passes them on to.
    pub fn signed(&mut self, s: &Statement) {
        let held = self.held.get_mut(&s.stated.frame).and_then(|of| of.get_mut(&s.signer));
        if let Some(h) = held.filter(|h| h.number == s.number) {
            h.sig = s.sig;
        }
    }

    /// `member`'s newest statement that got here, by its number: of two members with the same, neither lacks a later one. 0 for
    /// none.
    pub fn newest(&self, member: &MemberKey) -> u64 {
        self.newest.get(member).copied().unwrap_or(0)
    }

    /// The newest frame that `member` has stated, settled or not.
    pub fn newest_frame(&self, member: &MemberKey) -> Option<Frame> {
        self.furthest.get(member).copied()
    }

    /// `member` signed a statement under `number` that isn't kept, since its frame is settled or too long ago.
    pub fn note(&mut self, member: MemberKey, number: u64) {
        let newest = self.newest.entry(member).or_default();
        *newest = number.max(*newest);
        let of = self.of_games.entry((member, game_of(number))).or_default();
        *of = number.max(*of);
        let all = || (member, 0)..=(member, u32::MAX);
        while self.of_games.range(all()).count() > GAMES {
            let first = self.of_games.range(all()).next().map(|(k, _)| *k);
            first.iter().for_each(|k| _ = self.of_games.remove(k));
        }
    }

    /// The highest number that a statement of the game can have in which `member` was gone at `begun`. `then`: their newest that was here as this member learned of it, 0 for
    /// none. Whoever is back states in a new game, and none of those is their last one from before.
    pub fn last_before(&self, member: &MemberKey, begun: Frame, then: Option<u64>) -> u64 {
        if let Some(then) = then.filter(|n| *n > 0) {
            return last_of_game(then);
        }
        // None of theirs was here, and one may be on its way from the others; or this member heard of the leave and of the return at once. By what is of a frame from before that.
        let of = self.held.range(..=begun).filter_map(|(_, of)| of.get(member)).map(|h| h.number).max();
        of.map_or(0, last_of_game)
    }

    /// `member`'s newest statement up to that number, 0 for none.
    pub fn newest_up_to(&self, member: &MemberKey, number: u64) -> u64 {
        let mut games = self.of_games.range((*member, 0)..=(*member, game_of(number)));
        games.next_back().map_or(0, |(_, n)| number.min(*n))
    }

    /// Another member's statement, checked as signed by it, whoever sent it.
    pub fn take(&mut self, s: &Statement, present: Frame) -> Taken {
        let frame = s.stated.frame;
        if s.signer == self.me {
            return Taken::Old;
        }
        self.note(s.signer, s.number);
        if let Some(first) = self.numbers.get(&(s.signer, s.number)).and_then(|f| self.held.get(f)?.get(&s.signer)) {
            return if *first.stated == s.stated {
                Taken::Old
            } else {
                Taken::Twice(Box::new([first.statement(s.signer), s.clone()]))
            };
        }
        if !self.keeps(frame, present) && !self.looks_at(&s.signer, frame) {
            return Taken::OutOfWindow;
        }
        let before = self.held.get(&frame).and_then(|of| of.get(&s.signer));
        let went = self.let_go.get(&frame).and_then(|of| of.get(&s.signer));
        if before.is_some_and(|h| h.number > s.number) || went.is_some_and(|n| *n >= s.number) {
            return Taken::Old;
        }
        if !self.make_room(s) {
            return Taken::TooMuch;
        }
        self.insert(s);
        Taken::Kept
    }

    /// Makes room for the places that `s` names among those that its signer's statements may name in all: the oldest that name any go.
    /// `false` if those before its frame aren't enough; then it doesn't go in itself, and what they said of that frame before doesn't hold.
    ///
    /// The newest is the one that can still help, since the newest frame that fits settles all before it. As long as nothing settled, somebody
    /// who lacked many places for a minute wasn't heard any more unless they lacked nothing at all, though others had what they lacked, and so
    /// nothing settled. The old ones are no loss for the others: a frame at which somebody lacks something never shows that two differ
    /// ([`differ`]).
    fn make_room(&mut self, s: &Statement) -> bool {
        let (who, frame) = (s.signer, s.stated.frame);
        let names = |of: &BTreeMap<MemberKey, Held>| of.get(&who).map_or(0, |h| room(&h.stated));
        let before = self.held.get(&frame).map_or(0, names);
        let all = self.lacks.get(&who).copied().unwrap_or(0) - before + room(&s.stated);
        let (mut over, mut go) = (all.saturating_sub(MAX_LACKS_KEPT), Vec::new());
        // Those before it are only looked through if one has to go: there may be thousands.
        let older = self.held.range(..frame).take(if over > 0 { usize::MAX } else { 0 });
        for (f, n) in older.map(|(f, of)| (*f, names(of))).filter(|(_, n)| *n > 0) {
            if over == 0 {
                break;
            }
            over = over.saturating_sub(n);
            go.push(f);
        }
        if over > 0 {
            self.let_go(who, frame, s.number);
            return false;
        }
        for f in go {
            let number = self.held[&f][&who].number;
            self.let_go(who, f, number);
        }
        true
    }

    /// `who`'s statement of `f`, up to the one with this `number`, isn't kept any more, though its frame is.
    fn let_go(&mut self, who: MemberKey, f: Frame, number: u64) {
        if let Some(was) = self.held.entry(f).or_default().remove(&who) {
            self.forget(who, &was);
        }
        self.let_go.entry(f).or_default().insert(who, number);
        *self.went.entry(who).or_default() += 1;
        // This member's own statement stays as it is. It was made with what they lacked in mind, and they still have theirs: made anew without
        // that, the two wouldn't fit for them.
        if let Some(heard) = self.heard.get_mut(&f) {
            heard.lacks.remove(&who);
            heard.open.remove(&who);
            heard.copies.remove(&who);
        }
        self.changed.insert(f);
    }

    /// How many statements of each member weren't kept, since together they named too many places ([`MAX_LACKS_KEPT`]).
    pub fn went(&self) -> &BTreeMap<MemberKey, u64> {
        &self.went
    }

    fn insert(&mut self, s: &Statement) {
        let frame = s.stated.frame;
        let held = Held { number: s.number, stated: Arc::new(s.stated.clone()), sig: s.sig };
        *self.lacks.entry(s.signer).or_default() += room(&s.stated);
        self.numbers.insert((s.signer, s.number), frame);
        let furthest = self.furthest.entry(s.signer).or_insert(frame);
        *furthest = frame.max(*furthest);
        let (to, of) = (s.stated.from.max(s.stated.settled.next()), self.done_to.entry(s.signer).or_default());
        if of.range(s.number..=last_of_game(s.number)).next().is_none_or(|(_, later)| *later < to) {
            let same = |n: u64| n <= s.number && last_of_game(n) == last_of_game(s.number);
            of.retain(|n, earlier| !same(*n) || *earlier > to);
            of.insert(s.number, to);
        }
        if let Some(was) = self.held.entry(frame).or_default().insert(s.signer, held) {
            self.forget(s.signer, &was);
        }
        self.changed.insert(frame);
    }

    /// What was kept beside `was`, which is held no more.
    fn forget(&mut self, signer: MemberKey, was: &Held) {
        self.numbers.remove(&(signer, was.number));
        *self.lacks.entry(signer).or_default() -= room(&was.stated);
    }

    /// This member's world is another from `from` on, so what it stated there isn't what it holds any more. What is settled stays as it
    /// was said, until it is said anew ([`Self::own`]): maybe it can't be, and somebody who is back is to find it.
    pub fn withdraw(&mut self, from: Frame) {
        let from = self.settled.map_or(from, |s| from.max(s.next()));
        let (me, mut gone) = (self.me, Vec::new());
        for (f, of) in self.held.range_mut(from..) {
            if let Some(h) = of.remove(&me) {
                self.changed.insert(*f);
                gone.push(h);
            }
        }
        for h in gone {
            self.forget(me, &h);
        }
        self.heard.retain(|f, _| *f < from);
    }

    /// Somebody came back who changes what was settled: nothing at or above `from` is settled any more.
    pub fn reopen(&mut self, from: Frame) {
        if let Some(s) = self.settled.filter(|s| *s >= from) {
            let said = self.held.get(&s).and_then(|of| of.get(&self.me)).map(|h| Arc::clone(&h.stated));
            self.taken_back = self.taken_back.take().or(said);
            self.settled = from.0.checked_sub(1).map(|f| Frame(f - f % self.every));
        }
        self.look_again();
    }

    /// Since the last call: frames that had settled, had to settle again, and are stated anew, each with what is otherwise.
    pub fn take_said_anew(&mut self) -> Vec<(Frame, String)> {
        std::mem::take(&mut self.said_anew)
    }

    /// Where those who are gone, or were, don't count.
    pub fn ends(&self) -> &Ends {
        &self.ends
    }

    pub fn set_ends(&mut self, ends: Ends) {
        if self.ends != ends {
            self.ends = ends;
            self.look_again();
        }
    }

    /// The first frame that is stated after `at`.
    pub fn first_after(&self, at: Frame) -> Frame {
        Frame((at.0 / self.every + 1) * self.every)
    }

    /// This world was put together with others' as of `at`: it begins there.
    pub fn begins_at(&mut self, at: Frame) {
        self.begins = Some(self.first_after(at));
        self.look_again();
    }

    /// Who counts, or where they are, is another than before: every frame is looked at again.
    pub fn look_again(&mut self) {
        self.changed.extend(self.held.keys().copied());
    }

    /// Looks at the frames where something changed, and says up to where all is settled now, if that is further than before.
    ///
    /// `complete`: all actions stamped below it are here, as a state at that frame holds them. `counts`: everybody who counts
    /// at a frame, this member among them, silent or not, until their end is known; also whoever is no member there any more
    /// and has no end yet (@chunks-reviewer).
    ///
    /// One frame at which everything fits settles all before it, whether each of those was stated or not: what a statement
    /// names runs since the beginning. But not past an earlier one that is known not to fit ([`Self::passes`]).
    ///
    /// `silent` (step 4): they count, and are named by the others as ever, but nobody waits for their statements or compares
    /// them, however far they go. What they may have changed since is open, which the world says.
    pub fn settle(
        &mut self,
        complete: Frame,
        counts: impl Fn(Frame) -> Vec<MemberKey>,
        silent: &BTreeSet<MemberKey>,
        ranges: &dyn Ranges,
    ) -> Option<Frame> {
        let mut newest = None;
        // From the newest down: the first that fits is all there is to find. The rest above it has to change first, unless
        // that one alone was in their way.
        loop {
            let after = self.settled;
            let next =
                self.changed.range(..=complete).rev().take_while(|f| after.is_none_or(|s| **f > s)).copied().find(
                    |&f| {
                        self.waits(f, complete, &counts(f), silent, ranges).is_empty()
                            && self.passes(after, f, &counts, silent, ranges)
                    },
                );
            let Some(next) = next else { break };
            (newest, self.settled) = (Some(next), Some(next));
        }
        // What isn't complete yet is looked at once it is, and what fits but for something before it, once that has changed.
        let later = complete.0.checked_add(1).map(Frame);
        let mut left = later.map(|l| self.changed.split_off(&l)).unwrap_or_default();
        let blocked = |f: &Frame| self.waits(*f, complete, &counts(*f), silent, ranges).is_empty();
        left.extend(self.changed.iter().filter(|f| self.settled.is_none_or(|s| **f > s)).filter(|f| blocked(f)));
        self.changed = left;
        if newest.is_some() {
            self.prune_settled();
        }
        newest
    }

    /// Whether what `who` stated of `f` in `h` stays as it is, right or not, by a later statement of theirs. Then it says nothing if it
    /// differs from what somebody has stated since: that one may only have got what they lacked before, and `who` has left it out.
    /// - They can't state that frame any more ([`Stated::from`]).
    /// - It is settled for them, by what everybody had stated until then, and so they don't state it anew.
    /// - Their part ended by the first frame stated since this world was put together with others' ([`Self::begins_at`]): they are gone, and nobody has a state from before that could put it right
    ///   (@chunks-reviewer).
    ///
    /// If something is really wrong, a later frame that doesn't fit shows it. By statements of the same game alone: what somebody who came
    /// back with a new one has settled says nothing of their old one's words.
    fn is_final(&self, who: &MemberKey, f: Frame, h: &Held) -> bool {
        let later = |of: &BTreeMap<u64, Frame>| {
            of.range((Excluded(h.number), Included(last_of_game(h.number)))).any(|(_, to)| f < *to)
        };
        let is_over = |first: Frame| self.ends.of(who).iter().any(|g| f <= g.last && g.last <= first);
        self.begins.is_some_and(is_over) || self.done_to.get(who).is_some_and(later)
    }

    /// Whether two of `all` stated of `f` what isn't the same, though nothing is on its way between them, and either may still state it
    /// otherwise.
    fn some_differ(&self, f: Frame, all: &[(MemberKey, &Held)]) -> bool {
        let open: Vec<_> = all.iter().filter(|(m, h)| !self.is_final(m, f, h)).map(|(m, h)| (*m, &*h.stated)).collect();
        open.iter().enumerate().any(|(i, a)| open[i + 1..].iter().any(|b| differ(*a, *b)))
    }

    /// Whether `f`, which fits, settles all that comes after `settled`. Not
    /// - past a frame at which two who miss nothing differ: whatever it was may have gone since, and the mark it left too. One
    ///   of the two has to state that frame otherwise first, or be gone from before it (@chunks-reviewer, @design-reviewer), or say that
    ///   it won't state it any more ([`Self::is_final`]). But where one of them took the other's version, or what differed ended by itself, nobody ever
    ///   states the old frame anew, and nothing would settle again though all have the same (cases 26 and `one_against_one`). So it counts only
    ///   until everything has fitted at [`FITS_AGAIN`] frames in a row: what is left of it then is nothing that any two of them have in common.
    /// - past the end of somebody who is gone, before a frame with them in it has fitted: the last one that all have stated.
    ///   Else what they told only some of the others is never compared. The same if they count again at `f`: what was told
    ///   before and since then runs in a hash of its own.
    fn passes(
        &self,
        settled: Option<Frame>,
        f: Frame,
        counts: &impl Fn(Frame) -> Vec<MemberKey>,
        silent: &BTreeSet<MemberKey>,
        ranges: &dyn Ranges,
    ) -> bool {
        let now: BTreeSet<MemberKey> = counts(f).into_iter().collect();
        let (mut gone, mut compared) = (BTreeSet::new(), BTreeSet::new());
        // Looked at only where something differs.
        let fits_again = std::cell::LazyCell::new(|| {
            let fits = |e: &&Frame| self.waits(**e, f, &counts(**e), silent, ranges).is_empty();
            let after = self.held.range(..=f).rev().map(|(e, _)| e).take_while(|e| settled.is_none_or(|s| **e > s));
            after.take(FITS_AGAIN).take_while(fits).count() == FITS_AGAIN
        });
        for (e, of) in self.held.range(..f).rev().take_while(|(e, _)| settled.is_none_or(|s| **e > s)) {
            let then: Vec<MemberKey> = counts(*e).into_iter().filter(|m| !silent.contains(m)).collect();
            let between =
                |m: &MemberKey| self.ends.of(m).iter().any(|g| g.last >= *e && g.again.is_some_and(|a| a <= f));
            gone.extend(then.iter().filter(|m| !now.contains(*m) || between(m)).copied());
            let all: Vec<_> = then.iter().filter_map(|m| Some((*m, of.get(m)?))).collect();
            // Of whom it isn't kept any more ([`Self::let_go`]), that holds nobody up, and doesn't hide what the others had there either.
            let went = |m: &MemberKey| self.let_go.get(e).is_some_and(|of| of.contains_key(m));
            let last_with: BTreeSet<MemberKey> = match then.iter().all(|m| of.contains_key(m) || went(m)) {
                true => {
                    gone.difference(&compared).filter(|m| then.contains(m) && of.contains_key(m)).copied().collect()
                }
                false => BTreeSet::new(),
            };
            let fits = last_with.is_empty() || self.fits_with(&last_with, *e, &all, &counts(*e));
            if !fits || self.some_differ(*e, &all) && !*fits_again {
                return false;
            }
            compared.extend(last_with);
        }
        true
    }

    /// Whether what `gone`, who have left or were away since, stated of `f` fits with what everybody else of `all` stated there, but for what [stays as it is](Self::is_final).
    ///
    /// Only that would never be compared again. What there is between two who are still there has to fit at the later frame that is to settle, and so has what one of them lacked: nobody states `f` anew for
    /// something that came only later, so nothing would ever settle again (case 44: somebody new came and left while another one waited for a place). Nor does it count that one of `gone` holds
    /// other things than somebody else, if either lacked or guessed something ([`differ`]).
    fn fits_with(
        &self,
        gone: &BTreeSet<MemberKey>,
        f: Frame,
        all: &[(MemberKey, &Held)],
        counts: &[MemberKey],
    ) -> bool {
        let open: Vec<_> = all.iter().filter(|(m, h)| !self.is_final(m, f, h)).map(|(m, h)| (*m, &*h.stated)).collect();
        let fit = |a: (MemberKey, &Stated), b: (MemberKey, &Stated)| {
            let mut waits = Vec::new();
            // Nor what one of them hadn't put into its world yet: it doesn't state `f` anew once it has.
            if (gone.contains(&a.0) || gone.contains(&b.0)) && !still_apart((&a.0, a.1), (&b.0, b.1)) {
                pair(a, b, &mut waits);
            }
            let all_there = a.1.is_whole() && b.1.is_whole();
            waits.iter().all(|w| matches!(w, Wait::Differ(..)) && !all_there)
        };
        open.iter().enumerate().all(|(i, a)| open[i + 1..].iter().all(|b| fit(*a, *b)))
            && open.iter().all(|a| a.1.with.iter().all(|w| counts.contains(&w.member)))
    }

    /// All that `frame` waits for, in order; nothing if it fits.
    pub fn waits(
        &self,
        frame: Frame,
        complete: Frame,
        counts: &[MemberKey],
        silent: &BTreeSet<MemberKey>,
        ranges: &dyn Ranges,
    ) -> Vec<Wait> {
        let mut out = Vec::new();
        if frame > complete {
            out.push(Wait::Actions);
        }
        let of = self.held.get(&frame);
        let mut all: Vec<(MemberKey, &Stated)> = Vec::with_capacity(counts.len());
        for m in counts.iter().filter(|m| !silent.contains(m)) {
            match of.and_then(|of| of.get(m)) {
                Some(h) => all.push((*m, &*h.stated)),
                None => out.push(Wait::Unstated(*m)),
            }
        }
        all.sort_unstable_by_key(|(m, _)| *m);
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                pair(*a, *b, &mut out);
            }
            if a.1.with.iter().any(|w| !counts.contains(&w.member)) {
                out.push(Wait::Reckons(a.0));
            }
            missing(frame, *a, &all, ranges, &mut out);
        }
        out.sort_unstable();
        out
    }

    /// What this member only guesses at a frame up to `complete`, and nobody has for real, though all have answered with that in mind: each such
    /// thing, with those who miss nothing and guess nothing. If one of them should have the places where it was, it isn't there.
    pub fn not_known(
        &self,
        complete: Frame,
        counts: impl Fn(Frame) -> Vec<MemberKey>,
        silent: &BTreeSet<MemberKey>,
    ) -> Vec<(Frame, ObjectId, Vec<MemberKey>)> {
        let mut out = Vec::new();
        for (f, of) in self.held.range(..=complete) {
            let Some(mine) = of.get(&self.me).map(|h| &*h.stated).filter(|s| !s.open.is_empty()) else { continue };
            let others = counts(*f).into_iter().filter(|m| *m != self.me && !silent.contains(m));
            let Some(others) = others.map(|m| Some((m, &*of.get(&m)?.stated))).collect::<Option<Vec<_>>>() else {
                continue;
            };
            // What the two are compared by names the guesses of both, so if that fits, they know of this one's.
            let mut waits = Vec::new();
            others.iter().for_each(|b| pair((self.me, mine), *b, &mut waits));
            if !waits.is_empty() {
                continue;
            }
            let whole: Vec<MemberKey> = others.iter().filter(|b| b.1.is_whole()).map(|b| b.0).collect();
            if whole.is_empty() {
                continue;
            }
            let known = |x: &&ObjectId| others.iter().any(|b| b.1.vouched.binary_search(x).is_ok());
            out.extend(mine.open.iter().filter(|x| !known(x)).map(|x| (*f, *x, whole.clone())));
        }
        out
    }

    /// (Regions, piece 2b) What nobody has for real and nobody will: this member and maybe others only guess it, and all have answered with that in mind. Then
    /// the version of one of those counts. Those things of which it is this member's, each with the newest frame at which all of that was so, and the first
    /// one from which on it doesn't hold any more: by then the others look anew.
    ///
    /// **Everybody comes to the same.** It goes by the first frame of each `round` of steps at which all of that is so, and among those who guess it there,
    /// by the round ([`pe_seams::tie::whose`]). So it is another one's now and then, also if the first can't say that it ends. It doesn't go by the thing:
    /// what touches each other is told together, and with a different one for each two could wait for each other.
    pub fn is_ours_to_say(
        &self,
        round: u64,
        complete: Frame,
        counts: impl Fn(Frame) -> Vec<MemberKey>,
        silent: &BTreeSet<MemberKey>,
    ) -> Vec<(Frame, ObjectId, Frame)> {
        let whose = |x: ObjectId, all: &[(MemberKey, &Stated)], from: Frame| {
            // Of two versions the newest counts ([`Self::newest_copies`]).
            if all.iter().filter(|(_, s)| version(s, &x).is_some()).count() > 1 {
                return None;
            }
            let who = all.iter().filter(|a| a.1.open.binary_search(&x).is_ok()).map(|a| a.0);
            pe_seams::tie::whose(from, None, who)
        };
        self.is_ours(round, complete, counts, silent, &whose)
    }

    /// (@chunks-reviewer, @engine-architect) What somebody guesses, and others have a version of too, as a guess or an old copy: whoever has it for real is gone. Then the one that was last known to be right
    /// latest counts, for somebody may have moved the thing after another one last had it. However it became a guess: whoever has been there all the while names the frame of the statement, and nobody can have
    /// it any newer. Of two from the same frame the one that is guessed. Those that are this member's, by the same rounds as [`Self::is_ours_to_say`]. Where nobody else has any version
    /// it is for [`Self::not_known`] to say whether the thing is somewhere else.
    ///
    /// **Not for longer than three rounds** (@vdw-physics, @engine-architect, @chunks-reviewer). Of things that touch each other either all end or none, and if one member has the newer version of the one and
    /// somebody else that of the other, neither ends, ever. So what has been a guess for longer ([`Before::is_long`]) is drawn by the round among all who guess it, like what has no versions: whoever comes
    /// first in a round gets all that they guess. What somebody did to it last may be lost, once nobody could decide for so long.
    pub fn newest_copies(
        &self,
        round: u64,
        complete: Frame,
        counts: impl Fn(Frame) -> Vec<MemberKey>,
        silent: &BTreeSet<MemberKey>,
    ) -> Vec<NewestCopy> {
        // The same for all things, so put together once, when the first one needs it.
        let before = OnceCell::new();
        let whose = |x: ObjectId, all: &[(MemberKey, &Stated)], from: Frame| {
            let guesses = |s: &Stated| s.open.binary_search(&x).is_ok();
            let have: Vec<((Frame, bool), MemberKey)> =
                all.iter().filter_map(|(m, s)| Some(((version(s, &x)?, guesses(s)), *m))).collect();
            if have.len() < 2 {
                return None;
            }
            let before = before.get_or_init(|| self.before(round.max(1), from, &counts, silent));
            // Whoever can't tell leaves it to the others, or two would go by different rules, and each would end it with their own.
            if before.is_long(&x)? {
                return pe_seams::tie::whose(from, None, all.iter().filter(|a| guesses(a.1)).map(|a| a.0));
            }
            let latest = have.iter().map(|(of, _)| *of).max()?;
            pe_seams::tie::whose(from, None, have.iter().filter(|(of, _)| *of == latest).map(|(_, m)| *m))
        };
        let ours = self.is_ours(round, complete, &counts, silent, &whose);
        let of = |f: &Frame, x: &ObjectId| -> Vec<(MemberKey, Frame)> {
            let of = self.held.get(f).into_iter().flatten();
            of.filter_map(|(m, h)| Some((*m, version(&h.stated, x)?))).collect()
        };
        let news = ours.into_iter().map(|(at, what, until)| {
            let (mine, others): (Vec<_>, Vec<_>) = of(&at, &what).into_iter().partition(|(m, _)| *m == self.me);
            NewestCopy { what, at, until, of: mine.first().map_or(at, |(_, f)| *f), others }
        });
        news.collect()
    }

    /// What is held here of the three rounds before the one that begins at `from`.
    fn before(
        &self,
        round: u64,
        from: Frame,
        counts: &impl Fn(Frame) -> Vec<MemberKey>,
        silent: &BTreeSet<MemberKey>,
    ) -> Before<'_> {
        // Nothing settles while somebody guesses something in it.
        let first = from.0.checked_sub(BY_VERSION * round).filter(|f| self.settled.is_none_or(|s| s.0 < *f));
        let Some(first) = first else { return Before { long_enough: false, there_since: false, frames: Vec::new() } };
        let step = usize::try_from(self.every).unwrap_or(usize::MAX);
        let frames = (first.next_multiple_of(self.every)..from.0).step_by(step).filter(|f| *f > 0).map(Frame);
        let of = |f: Frame| {
            let there: Vec<MemberKey> = counts(f).into_iter().filter(|m| !silent.contains(m)).collect();
            let of = self.held.get(&f);
            let stated: Vec<&Stated> = there.iter().filter_map(|m| Some(&*of?.get(m)?.stated)).collect();
            let is_all = !there.is_empty() && stated.len() == there.len();
            (stated, is_all)
        };
        let there_since = self.first_own.is_some_and(|f| f.0 <= first.max(self.every));
        Before { long_enough: true, there_since, frames: frames.map(of).collect() }
    }

    /// Those things that are guessed and that nobody has for real, of which `whose` says at the first frame of a round that they are this member's.
    fn is_ours(
        &self,
        round: u64,
        complete: Frame,
        counts: impl Fn(Frame) -> Vec<MemberKey>,
        silent: &BTreeSet<MemberKey>,
        whose: &dyn Fn(ObjectId, &[(MemberKey, &Stated)], Frame) -> Option<MemberKey>,
    ) -> Vec<(Frame, ObjectId, Frame)> {
        // Only the round of the last guess here still matters.
        let guesses = |of: &BTreeMap<MemberKey, Held>| {
            of.get(&self.me).is_some_and(|h| !(h.stated.open.is_empty() && h.stated.copies.is_empty()))
        };
        let Some(newest) = self.held.range(..=complete).rev().find(|(_, of)| guesses(of)).map(|(f, _)| f.0) else {
            return Vec::new();
        };
        let round = round.max(1);
        let from = Frame(newest / round * round);
        // Whoever came in in the middle of it doesn't have its first frames, and would take a later one for the first. Nor does whoever has let go of some, since
        // they settled there: others may still have them (@chunks-reviewer). What is a guess keeps the next round from that.
        if self.first_own.is_none_or(|f| f > from) || self.settled.is_some_and(|s| s > from) {
            return Vec::new();
        }
        // By thing: whether it was decided for this member, and the last frame at which all was so. And the last one that says anything: if somebody has it for real by then, it isn't for
        // this member to say any more, whatever was decided at the first one. Else two would end it, each with their own version.
        let (mut said, mut last): (BTreeMap<ObjectId, (bool, Frame)>, Frame) = (BTreeMap::new(), from);
        for (&f, of) in self.held.range(from..=complete) {
            let there: Vec<MemberKey> = counts(f).into_iter().filter(|m| !silent.contains(m)).collect();
            // With something of a frame still on its way another one may turn out to be the first, also if nobody guesses anything in the rest of it.
            let Some(all) = there.iter().map(|m| Some((*m, &*of.get(m)?.stated))).collect::<Option<Vec<_>>>() else {
                break;
            };
            if all.iter().all(|a| a.1.open.is_empty()) {
                last = f;
                continue;
            }
            let mut waits = Vec::new();
            for (i, a) in all.iter().enumerate() {
                all[i + 1..].iter().for_each(|b| pair(*a, *b, &mut waits));
            }
            if !waits.is_empty() {
                break;
            }
            last = f;
            let guessed: BTreeSet<ObjectId> = all.iter().flat_map(|a| a.1.open.iter().copied()).collect();
            for x in guessed {
                let has = |v: &[ObjectId]| v.binary_search(&x).is_ok();
                // Whoever guesses more than they name may guess this one, too.
                if all.iter().any(|a| has(&a.1.vouched) || a.1.more && !has(&a.1.open)) {
                    continue;
                }
                if let Some(of) = whose(x, &all, from) {
                    said.entry(x).or_insert_with(|| (of == self.me, f)).1 = f;
                }
            }
        }
        let until = Frame(from.0.saturating_add(round));
        said.into_iter().filter(|(_, (ours, f))| *ours && *f == last).map(|(x, (_, f))| (f, x, until)).collect()
    }

    /// What holds up settling: the newest frame below `before` that doesn't fit yet, and what that waits for. `None` if they
    /// all fit.
    pub fn held_up(
        &self,
        before: Frame,
        complete: Frame,
        counts: impl Fn(Frame) -> Vec<MemberKey>,
        silent: &BTreeSet<MemberKey>,
        ranges: &dyn Ranges,
    ) -> Option<(Frame, Vec<Wait>)> {
        let open = self.held.keys().rev().skip_while(|f| **f >= before);
        let mut open = open.take_while(|f| self.settled.is_none_or(|s| **f > s));
        open.find_map(|&f| Some((f, self.waits(f, complete, &counts(f), silent, ranges))).filter(|w| !w.1.is_empty()))
    }

    /// The pairs `among` these who hold other things though nothing else is left between them: their actions are the same, everything they told each
    /// other has come, and neither misses or guesses anything. One of the two computes wrongly, or was told wrongly by somebody who does.
    ///
    /// Each pair by the newest frame up to `upto` that both have stated. A statement comes a while after its frame, so of the newest one
    /// there is mostly only this member's own; and what a third one has yet to say, wherever they are, has nothing to do with the two.
    pub fn apart(&self, upto: Frame, among: &[MemberKey]) -> Vec<(MemberKey, MemberKey)> {
        let mut out = Vec::new();
        for (i, a) in among.iter().enumerate() {
            let with = among[i + 1..].iter().filter(|b| self.differ_at_last(a, b, upto));
            out.extend(with.map(|b| (*a.min(b), *a.max(b))));
        }
        out.sort_unstable();
        out
    }

    /// Whether these two hold other things at the newest frame up to `upto` that both have stated.
    pub fn differ_at_last(&self, a: &MemberKey, b: &MemberKey, upto: Frame) -> bool {
        let both =
            |of: &BTreeMap<MemberKey, Held>| Some((Arc::clone(&of.get(a)?.stated), Arc::clone(&of.get(b)?.stated)));
        let last = self.held.range(..=upto).rev().take(UNTOLD).find_map(|(_, of)| both(of));
        last.is_some_and(|(of_a, of_b)| differ((*a, &*of_a), (*b, &*of_b)))
    }

    /// Whether these two count the same actions at the newest frame up to `upto` that both have stated, and nothing that they told each other is on its way, whatever they lack, guess, or have of the
    /// places. Only by a frame from `from` on: before that they were apart, and that their actions were the same then says nothing (@chunks-reviewer).
    pub fn count_the_same(&self, a: &MemberKey, b: &MemberKey, from: Frame, upto: Frame) -> bool {
        let both =
            |of: &BTreeMap<MemberKey, Held>| Some((Arc::clone(&of.get(a)?.stated), Arc::clone(&of.get(b)?.stated)));
        let mut of_now = self.held.range(..=upto).rev().take(UNTOLD).take_while(|(f, _)| **f >= from);
        of_now.find_map(|(_, of)| both(of)).is_some_and(|(of_a, of_b)| {
            let mut waits = Vec::new();
            pair((*a, &*of_a), (*b, &*of_b), &mut waits);
            waits.iter().all(|w| matches!(w, Wait::Differ(..)))
        })
    }

    /// What this member answers about `gone`, once it holds all statements and actions of theirs that anybody has: up to where
    /// its own fits with theirs, and theirs with those of `others`, who are gone too and count there. `ends`: whose time has
    /// ended in this member's world. `until`: the highest number of a statement that counts, if they are still here and only
    /// their old part ends, or are back in a new game. `silent`: who isn't heard of, and is compared with as far as they have stated. `None` while it hasn't stated as far as they have: its world is being worked out again.
    ///
    /// A statement of theirs doesn't fit where it reckons with somebody whose time had ended before, or where they missed or
    /// guessed something that nobody else has: what comes of it would never be corrected (@chunks-reviewer).
    pub fn parted(
        &self,
        gone: &MemberKey,
        until: Option<u64>,
        others: &[MemberKey],
        silent: &BTreeSet<MemberKey>,
        ends: &Ends,
        ranges: &dyn Ranges,
    ) -> Option<Parted> {
        let of_theirs = |h: &&Held| until.is_none_or(|n| h.number <= n);
        // What somebody silent has settled by their own word counts as well: nobody is taken to end below it.
        let named = silent.iter().filter(|m| *m != gone);
        let named = named.filter_map(|m| self.held.values().rev().find_map(|of| of.get(m)).map(|h| h.stated.settled));
        let settled = named.chain(self.settled).max().unwrap_or(Frame(0));
        let newest = self.held.iter().rev().find(|(_, of)| of.get(gone).filter(of_theirs).is_some()).map(|(f, _)| *f);
        if newest > self.held.iter().rev().find(|(_, of)| of.contains_key(&self.me)).map(|(f, _)| *f) {
            return None;
        }
        let mut fits = settled;
        for (f, of) in self.held.range((Excluded(settled), Unbounded)) {
            let Some(theirs) = of.get(gone).filter(of_theirs) else { continue };
            // Nothing is known by a word that wasn't put right any more. It doesn't fit, but a later one may.
            let is_open = |m: &MemberKey, h: &Held| !self.is_final(m, *f, h);
            let both_open = |m: &MemberKey| is_open(gone, theirs) && of.get(m).is_some_and(|h| is_open(m, h));
            let theirs = (*gone, &*theirs.stated);
            let beside = others.iter().filter(|m| *m != gone && ends.counts(m, *f)).chain([&self.me]);
            let beside: Vec<_> = beside.map(|m| Some((*m, &*of.get(m)?.stated))).collect();
            if beside.iter().flatten().any(|b| both_open(&b.0) && differ(*b, theirs)) {
                break;
            }
            let Some(mut beside) = beside.into_iter().collect::<Option<Vec<_>>>() else { continue };
            // They may have something else, and will say so only once they are back.
            let quiet = silent.iter().filter(|m| *m != gone && !others.contains(m) && ends.counts(m, *f));
            beside.extend(quiet.filter_map(|m| Some((*m, &*of.get(m)?.stated))));
            if beside.iter().any(|b| both_open(&b.0) && differ(*b, theirs)) {
                break;
            }
            let mut waits = Vec::new();
            beside.iter().for_each(|b| pair(*b, theirs, &mut waits));
            let all: Vec<_> = of.iter().filter(|(m, _)| ends.counts(m, *f)).map(|(m, h)| (*m, &*h.stated)).collect();
            missing(*f, theirs, &all, ranges, &mut waits);
            if waits.is_empty() && theirs.1.with.iter().all(|w| ends.counts(&w.member, *f)) {
                fits = *f;
            }
        }
        let last = until.map_or(self.newest(gone), |n| self.newest_up_to(gone, n));
        let reckons_with = ends.newest();
        Some(Parted {
            fits,
            settled,
            last,
            act: Default::default(),
            reckons_with,
            silent: BTreeSet::new(),
            word: Default::default(),
        })
    }

    /// `member`'s statements that are held, for others who may lack them.
    pub fn of<'a>(&'a self, member: &'a MemberKey) -> impl Iterator<Item = Statement> + 'a {
        self.held.values().filter_map(|of| Some(of.get(member)?.statement(*member)))
    }

    /// Lets go of what isn't kept any more, with this member's present at `present`.
    pub fn prune(&mut self, present: Frame) {
        let old: Vec<Frame> = self.held.keys().copied().filter(|f| !self.keeps(*f, present)).collect();
        // The settled one stays, or there'd be nothing to say of one who is gone.
        for f in old {
            if Some(f) != self.settled && !self.still_looked_at(f) {
                self.drop_frame(f);
            }
        }
    }

    fn prune_settled(&mut self) {
        let Some(s) = self.settled else { return };
        while let Some(f) = self.held.keys().next().copied().filter(|f| *f < s && !self.still_looked_at(*f)) {
            self.drop_frame(f);
        }
    }

    fn drop_frame(&mut self, f: Frame) {
        for (m, h) in self.held.remove(&f).into_iter().flatten() {
            self.forget(m, &h);
        }
        self.heard.remove(&f);
        self.let_go.remove(&f);
        self.changed.remove(&f);
    }

    /// How many statements are held.
    pub fn len(&self) -> usize {
        self.numbers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.numbers.is_empty()
    }
}

impl Held {
    fn statement(&self, signer: MemberKey) -> Statement {
        Statement { signer, number: self.number, stated: (*self.stated).clone(), sig: self.sig }
    }
}

/// What of `is` is otherwise than it was, for the log. What this member lacked or guessed and has now is what others knew better, and harms nobody; the same goes for what it shares with somebody
/// then, since the places it lacked were left out of that. All else is what two had compared.
fn otherwise(was: &Stated, is: &Stated) -> String {
    let mut out = Vec::new();
    // All of them are in order, and there can be thousands.
    let lacks = |a: &Stated, b: &Stated| -> Vec<pe_seams::CellKey> {
        a.lacks.iter().filter(|l| b.lacks.binary_search(l).is_err()).map(|l| l.cell).collect()
    };
    let guesses = |a: &Stated, b: &Stated| -> Vec<ObjectId> {
        a.open.iter().filter(|x| b.open.binary_search(x).is_err()).copied().collect()
    };
    for (what, cells) in [("no longer lacks", lacks(was, is)), ("lacks now", lacks(is, was))] {
        if let Some(first) = cells.first() {
            out.push(format!("{what} {} places, the first {first:?}", cells.len()));
        }
    }
    for (what, things) in [("no longer guesses", guesses(was, is)), ("guesses now", guesses(is, was))] {
        if let Some(first) = things.first() {
            out.push(format!("{what} {} things, the first {first:?}", things.len()));
        }
    }
    let whole = [("the actions", was.actions != is.actions), ("what is common to all", was.common != is.common)];
    out.extend(whole.iter().filter(|(_, other)| *other).map(|(what, _)| format!("{what} differ")));
    for w in &is.with {
        let who: String = w.member.0[..4].iter().map(|b| format!("{b:02x}")).collect();
        let Some(had) = was.with(&w.member) else {
            out.push(format!("player {who} counts now"));
            continue;
        };
        let all = [
            ("what both have", had.both != w.both),
            ("what they were told", had.told != w.told),
            ("what they told", had.got != w.got),
            ("the actions of both", had.acts != w.acts),
            ("from when on it counts", had.since != w.since),
        ];
        let all: Vec<&str> = all.iter().filter(|(_, other)| *other).map(|(what, _)| *what).collect();
        if !all.is_empty() {
            out.push(format!("with player {who} {}", all.join(", ")));
        }
    }
    let gone = was.with.iter().filter(|w| is.with(&w.member).is_none()).count();
    if gone > 0 {
        out.push(format!("{gone} players no longer count"));
    }
    let beside = [
        ("other old copies", was.copies != is.copies),
        ("vouches for other things", was.vouched != is.vouched),
        ("lacks or guesses more than it names, or no longer", was.more != is.more),
    ];
    out.extend(beside.iter().filter(|(_, other)| *other).map(|(what, _)| (*what).to_string()));
    // Up to where it is settled, and from where on it can be put right, is no part of what was computed.
    if out.is_empty() { "the same as before".to_string() } else { out.join("; ") }
}

/// Of how many games of one member the newest number is kept: only the last one before a leave is ever asked for.
const GAMES: usize = 8;

/// Which game of its signer the statement with this number is of, by the start counter.
fn game_of(n: u64) -> u32 {
    (n >> 32) as u32
}

/// The highest number that a statement of the same game as number `n` can have: the start counter lies above the lower 32 bits.
fn last_of_game(n: u64) -> u64 {
    n | u64::from(u32::MAX)
}

/// What `a` misses at `frame` that nobody else of `all` has whole, and what it guesses, or has only as an old copy, that nobody has for real.
fn missing(
    frame: Frame,
    a: (MemberKey, &Stated),
    all: &[(MemberKey, &Stated)],
    ranges: &dyn Ranges,
    out: &mut Vec<Wait>,
) {
    let others = || all.iter().filter(|b| b.0 != a.0);
    // Whoever else should have the place has it whole.
    let had = |l: &Lack| {
        others().any(|b| !b.1.more && !b.1.lacks.iter().any(|x| x.meets(l)) && ranges.has_all(&b.0, &a.0, frame, l))
    };
    if a.1.more || !a.1.lacks.iter().all(had) {
        out.push(Wait::Lacks(a.0));
    }
    let known = |x: &ObjectId| others().any(|b| b.1.vouched.binary_search(x).is_ok());
    if !a.1.open.iter().chain(a.1.copies.iter().map(|(x, _)| x)).all(known) {
        out.push(Wait::Guesses(a.0));
    }
}

/// Whether the two hold other things at one frame though nothing is on its way between them, and neither misses or guesses
/// anything. While one of them does, they may only have left out other places so far.
fn differ(a: (MemberKey, &Stated), b: (MemberKey, &Stated)) -> bool {
    let mut waits = Vec::new();
    pair(a, b, &mut waits);
    a.1.is_whole() && b.1.is_whole() && matches!(waits[..], [Wait::Differ(..)])
}

/// What the statements of two members at one frame wait for between them.
fn pair(a: (MemberKey, &Stated), b: (MemberKey, &Stated), out: &mut Vec<Wait>) {
    let (a, b) = if a.0 < b.0 { (a, b) } else { (b, a) };
    let with = (a.1.with(&b.0), b.1.with(&a.0));
    if with.0.zip(with.1).is_some_and(|(ab, ba)| ab.since != ba.since) {
        // What else differs may differ because of it.
        return out.push(Wait::BeginsAnew(a.0, b.0));
    }
    let acts = with.0.zip(with.1).is_none_or(|(ab, ba)| ab.acts == ba.acts);
    if a.1.actions != b.1.actions || a.1.common != b.1.common || !acts {
        out.push(Wait::OtherActions(a.0, b.0));
    }
    let (Some(ab), Some(ba)) = with else {
        return out.push(Wait::NotNamed(a.0, b.0));
    };
    let told = |x: &With, y: &With| x.told == y.got;
    if !told(ab, ba) {
        out.push(Wait::Told { by: a.0, to: b.0 });
    }
    if !told(ba, ab) {
        out.push(Wait::Told { by: b.0, to: a.0 });
    }
    if ab.both != ba.both {
        out.push(Wait::Differ(a.0, b.0));
    }
}
