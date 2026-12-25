//! The glue between S2 and S3 that pe-app's simulation tick runs (pe-seams ruling 3; docs/spec/app.md 3,
//! @engine-architect), meant to be the loop the harness's properties check too. pe-harness's `SeamNode` still runs its
//! own copy of it (seamnode.rs), which places no vote holds, until it moves to this driver (@harness-eng).
//!
//! It is written against the seam traits only ([`Replica`] and [`Agreement`]), so it does not depend on how either
//! is built. Messages, local input, S3's `tick` and pe-diverge stay outside it, in pe-app and in the harness. One
//! [`Driver::drive`] call, once per tick:
//! 1. **advances** the replica to `present` (every frame below it is simulated, with the entries held so far);
//! 2. **signs** (M2 F1): the replica's next frame signature due ([`Replica::sig_points_due`]) goes to S3's
//!    `sign_frame`, at most [`SIGNS_PER_SECOND`] a second at the rate in force ([`Driver::set_rate`]), so a member
//!    catching up never outruns the receivers' signature budget (@fable-reviewer's F1b Low and F1c M1);
//! 3. or **states** (regions, step 3d; agreement.md 3b), in a world of which everybody has a part: what the replica holds at
//!    each such frame goes to S3 as a statement, made anew when the world there or what the others say has changed, and
//!    withdrawn meanwhile ([`Says`]). No frame signature is sent then, since nobody else could compare its root. In such a
//!    world it also takes what others tell to the replica before it advances, and what the replica has to tell them away
//!    afterwards ([`Tidings`]).
//!
//! (M2 F6, step 5) The vote's two steps are gone with the vote: the holds (`Replica::vote_holds` against S3's
//! `hold_votes_from` and `release_votes_from`) and the votes (`wants_roots`, `root_at_cut`, `vote`). (F6's cut
//! retirement, slice 1) The finalize step went too: no source gives a final cut (`final_cut()` is `None` in every
//! live one), so it never passed one.

use std::collections::{BTreeMap, BTreeSet};

use pe_seams::statement::{MAX_THINGS, NothingPassed, ToldUnlike, Words, state};
use pe_seams::told::{Carries, Heard, State, Tells, Told};
use pe_seams::{
    Advance, Agreement, Frame, Hash, Lack, MemberKey, ObjectId, Parted, Ranges, Replica, SigPoint, Stating,
    common_interval,
};

/// (M2 F1) The most frame signatures this driver passes on a second: below pe-agree's refill for a sender's signature
/// budget, 4 a second (`pe_agree::sigs::SIG_REFILL_NS`), with a margin for arrival jitter, which can bunch two inside
/// one refill period. A member signing a re-run's or a settle's backlog spends its burst once, then keeps under the
/// refill.
pub const SIGNS_PER_SECOND: u64 = 3;

/// (M2 F1) The fewest frames between two frame signatures at `rate_hz`: a third of a second, rounded up (20 at 60 Hz,
/// 40 at 120 Hz, 10 at 30 Hz).
pub fn sign_gap(rate_hz: u32) -> u64 {
    u64::from(rate_hz.max(1)).div_ceil(SIGNS_PER_SECOND)
}

/// What one [`Driver::drive`] call did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DriveReport {
    pub advance: Advance,
    /// (M2 F1) The frame signature passed to `sign_frame`, if one was due.
    pub signed: Option<SigPoint>,
    /// (Regions, step 3d) The newest frame at which all parts of the world are known to fit, if that is a later one now.
    pub settled: Option<Frame>,
    /// What had settled and has to anew: the last settled frame before that and after it. For the log.
    pub settles_anew: Option<[Frame; 2]>,
    /// (Regions, step 3d) What this member has to say of those who are gone, each in an entry of its own: of whom, the frame at
    /// which that end began, and what.
    pub gone: Vec<(MemberKey, Frame, Parted)>,
    /// (Regions) Things that this machine only guessed and that turned out to be somewhere else, each with the frame that was asked about:
    /// they are let go of here. For the log.
    pub not_here: Vec<(Frame, ObjectId)>,
    /// What was a guess here and is none any more, since nobody can say anything better ([`Tells::ends_guesses`]).
    pub no_guess: Vec<ObjectId>,
    /// Those of them that had gone by no old copy, each with since when it was a guess and the frame at which it ended. For the log.
    pub ended_alone: Vec<(ObjectId, Frame, Frame)>,
    /// Of what nobody has for real this machine's version counts from here on. For the log.
    pub counted_here: Vec<pe_seams::told::Counted>,
    /// ([`Tells::split_piles`]) For the log.
    pub split_piles: Vec<[(ObjectId, MemberKey, Frame); 2]>,
    /// What was put somewhere else as a place woke ([`Tells::jumped`]), at which frame and how far. For the log.
    pub jumped: Vec<(Frame, ObjectId, f64)>,
    /// Where somebody is though an answer said that time stands there ([`Tells::stood_there`]). For the log.
    pub stood_there: Vec<pe_seams::told::StoodThere>,
    /// How many guesses that may end weren't named in this member's newest statement since it names no more, with its frame. For the log.
    pub unnamed: Option<(Frame, usize)>,
    /// (Regions, step R) What this member has to sign of things that were looked for.
    pub looked: Vec<pe_seams::told::Looked>,
    /// (Regions, step 3) What was to be told and never went out, every few seconds at most. For the log.
    pub untold: Option<Untold>,
    /// (Regions, step 3) With whom this member began to count anew what the two tell each other. For the log.
    pub begun_anew: Vec<BegunAnew>,
}

/// Two didn't have the same of what they told each other for [`TOLD_UNLIKE_MS`], so it counts anew from a frame on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BegunAnew {
    pub with: MemberKey,
    pub from: Frame,
    /// The first frame of the time that they differed in, and how they did then.
    pub first: ToldUnlike,
    /// What is between the last frame that fitted and that one ([`Tells::words_between`]): the two logs side by side show what went wrong.
    pub words: Vec<String>,
}

/// Words that were to be told to somebody and were thrown away: the first of them, and how many there were since the last report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Untold {
    pub who: MemberKey,
    pub at: Frame,
    pub words: u64,
}

/// The most frames stated in one tick: each takes a hash over what is shared with every other member.
const STATED_AT_ONCE: usize = 2;

/// (Regions, step 3d) What this member has stated of its part, by frame: the root of the state it was said of.
#[derive(Clone, Debug, Default)]
struct Says {
    of: BTreeMap<Frame, Hash>,
    /// The frames above what is settled that it has stated: the others have that, whether this machine still keeps the frame or not.
    said: BTreeSet<Frame>,
    /// Of these, the ones that don't hold as they were stated and weren't stated anew yet.
    owed: BTreeSet<Frame>,
    forgotten: Forgotten,
    /// The frames to state again since the others miss or guess something else there now, and when to ask for more of them.
    again: BTreeSet<Frame>,
    ask_again: Frame,
    /// The last frame it states, while its own part ends ([`Replica::part_ends`]).
    last: Option<Frame>,
    /// It is to end: this machine is about to say so ([`Driver::end_part`]).
    ends: bool,
    /// What was handed out to be said of those who are gone, by whom and which end it is about, and when.
    gone: BTreeMap<(MemberKey, Frame), (Parted, Frame)>,
    /// What others only guess, or have only as an old copy, and this member has said that it knows, by the frame it is about: they are to be told it.
    guessed: Vec<(Frame, MemberKey, Vec<ObjectId>)>,
    /// [`DriveReport::unnamed`].
    unnamed: Option<(Frame, usize)>,
}

/// What a machine that was behind can't state any more, since it no longer keeps where things were then ([`Passed::forgot`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Forgotten {
    /// The newest frame that it had stated, has to state otherwise and can't ([`Stated::from`](pe_seams::Stated::from)).
    pub owed: Option<Frame>,
    /// How many frames it left out without ever having stated them.
    pub left_out: u64,
    /// The newest of those.
    last: Option<Frame>,
}

/// How long what the others miss is gathered before anything is stated again for it, in thousandths of a second: while
/// somebody's surroundings come in, that changes with every place.
const GATHER_MS: u64 = 250;

/// An entry about somebody who is gone that the world hasn't got after this many frames is lost, and goes out again.
const SAID_AGAIN: u64 = 180;

/// Who has what in range at a frame, by this machine's own part there.
pub struct PartRanges<'a>(pub &'a dyn Replica);

impl Ranges for PartRanges<'_> {
    fn has_all(&self, by: &MemberKey, of: &MemberKey, frame: Frame, lack: &Lack) -> bool {
        self.0.part_at(frame).is_some_and(|(_, part)| part.has_all(by, of, lack))
    }
}

/// Those of the frames that are `due` which are stated in this tick. At a frame at which this member doesn't count it has no say: from before it was let in, or between its old part
/// and the one it goes on with. Such a frame stays due as long as it is kept, a minute and a half and more, so it mustn't take the place of one that can be stated.
fn at_once(due: impl Iterator<Item = (Frame, Hash)>, counts: impl Fn(Frame) -> bool) -> Vec<(Frame, Hash)> {
    due.filter(|(f, _)| counts(*f)).take(STATED_AT_ONCE).collect()
}

impl Says {
    /// Something changed at `from`, perhaps below what is settled: whoever was gone on without is back. If so, how far that goes back: from what was settled, and to what.
    fn reopen(&mut self, stating: &mut dyn Stating, from: Option<Frame>) -> Option<[Frame; 2]> {
        let settled = stating.settled()?;
        let from = from.filter(|f| *f < settled)?;
        stating.reopen_from(from.next());
        // Not even what was dropped here already while it was settled: two old statements would settle it again.
        self.take_back(stating, from.next());
        Some([settled, stating.settled().unwrap_or_default()])
    }

    /// What was stated from `from` on doesn't hold as it was.
    fn take_back(&mut self, stating: &mut dyn Stating, from: Frame) {
        stating.withdraw_from(from);
        self.owed.extend(self.of.split_off(&from).into_keys());
        self.owed.extend(self.said.range(from..));
    }

    /// From `from` on what was told or heard has changed: what was stated of it is to be stated again.
    fn passed_anew(&mut self, stating: &mut dyn Stating, from: Option<Frame>) {
        let has = |f: &Frame| self.of.range(*f..).next().is_some() || self.said.range(*f..).next().is_some();
        if let Some(from) = from.filter(has) {
            self.take_back(stating, from);
        }
    }

    /// One tick. It costs the frames that are kept, but for those that are stated.
    fn say(&mut self, replica: &dyn Replica, stating: &mut dyn Stating, present: Frame, hz: u32) -> Option<Frame> {
        let passed = replica.passed().unwrap_or(&NothingPassed);
        let held = replica.parts_held();
        // What is settled is stated for whoever is back and is to find something that fits: anew if something was told of it since, and
        // only as far back as that can be said.
        let (settled, from) = (stating.settled(), passed.from());
        let is_settled = |f: &Frame| settled.is_some_and(|s| *f <= s);
        let states = |f: &Frame| stating.states_at(*f) && (!is_settled(f) || *f >= from);
        let now: BTreeMap<Frame, Hash> = held.into_iter().filter(|(f, _)| states(f)).collect();
        // What is no longer kept stays as it was said, and so does what isn't stated any more: one alone on their side settles a frame in
        // the very tick in which they state it.
        let oldest = now.keys().next().copied().unwrap_or(Frame(0));
        self.of = self.of.split_off(&oldest);
        self.of.retain(|f, _| stating.states_at(*f));
        let other = |f: &Frame, root: &Hash| now.get(f).map_or(!is_settled(f), |r| r != root);
        if let Some(from) = self.of.iter().find(|(f, root)| other(f, root)).map(|(f, _)| *f) {
            self.take_back(stating, from);
        }
        if present >= self.ask_again {
            self.again = stating.to_state_again().into_iter().collect();
            if !self.again.is_empty() {
                self.ask_again = Frame(present.0 + ms_to_frames(GATHER_MS, hz));
            }
        }
        if let Some(settled) = settled {
            self.said = self.said.split_off(&settled.next());
            self.owed = self.owed.split_off(&settled.next());
        }
        // What others see otherwise now and can't be said anew, or it would count as known to differ. That one alone: what was stated of
        // later frames still holds.
        let named = self.forgotten.owed;
        let cant = self.again.iter().filter(|f| Some(**f) > named && self.said.contains(f) && passed.forgot(**f));
        self.owed.extend(cant);
        // The others still have what was said of such frames, and are told that it can't be said otherwise any more. Only of such: every
        // machine forgets where things were after a moment, and two who really differ aren't to pass over it for that. Nor of one that is
        // being stepped again: that comes back.
        let comes = |f: &Frame| !now.contains_key(f) && now.keys().next().is_none_or(|oldest| oldest <= f);
        if let Some(f) = self.owed.iter().rev().find(|f| passed.forgot(**f) && !comes(f)).copied() {
            self.owed = self.owed.split_off(&f.next());
            self.forgotten.owed = self.forgotten.owed.max(Some(f));
        }
        let says_from = self.forgotten.owed.map_or(Frame(0), Frame::next);
        // Whoever goes on with the others' part soon states no later frame of its own any more: the others would settle what is
        // dropped then. What a late entry changes before that is stated again.
        self.last = (self.ends || replica.part_ends(&stating.me())).then(|| {
            let newest = self.of.keys().next_back().copied();
            self.last.or(newest).unwrap_or(Frame(0))
        });
        let last = self.last;
        let due = now.iter().filter(|(f, _)| !self.of.contains_key(f) || self.again.contains(f));
        // A frame this machine was too far behind to state in time is left out: the later ones say as much.
        // Nor is anything before the frame named above stated any more: it might have to be put right once more, and nobody could tell.
        let named = self.forgotten.owed;
        let due = due.filter(|(f, _)| last.is_none_or(|l| **f <= l) && (is_settled(f) || Some(**f) > named));
        let (left_out, due): (Vec<_>, Vec<_>) = due.partition(|(f, _)| passed.forgot(**f));
        for f in left_out.into_iter().map(|(f, _)| *f).filter(|f| !is_settled(f) && !self.said.contains(f)) {
            if self.forgotten.last < Some(f) {
                (self.forgotten.last, self.forgotten.left_out) = (Some(f), self.forgotten.left_out + 1);
            }
        }
        if present.0.is_multiple_of(300) {
            let me = stating.me();
            println!(
                "DBG {:02x}{:02x} at {}: ends {} part ends {}, last {last:?}, held {:?}..{:?} ({}), stated {:?}..{:?} ({}), due {:?}, owed {}, settled {settled:?}, named {named:?}, parts held {:?}",
                me.0[0],
                me.0[1],
                present.0,
                self.ends,
                replica.part_ends(&me),
                now.keys().next(),
                now.keys().next_back(),
                now.len(),
                self.of.keys().next(),
                self.of.keys().next_back(),
                self.of.len(),
                due.iter().map(|(f, _)| f.0).take(4).collect::<Vec<_>>(),
                self.owed.len(),
                replica.parts_held().len()
            );
        }
        // The new ones first, and of the settled ones the newest: one that fits is enough.
        let (old, new): (Vec<_>, Vec<_>) = due.into_iter().partition(|(f, _)| is_settled(f));
        let me = stating.me();
        let due = new.into_iter().chain(old.into_iter().rev()).map(|(f, root)| (*f, *root));
        for (frame, root) in at_once(due, |f| stating.counts_at(f).contains(&me)) {
            let Some((actions, part)) = replica.part_at(frame) else { continue };
            // Where each gets only what concerns them, no two have all the same actions.
            let actions = if stating.sends_parts() { Hash::ZERO } else { actions };
            let heard = stating.heard_at(frame);
            let counts = stating.counts_at(frame);
            // If nobody can say yet what was told, none of the later frames can be stated either.
            let Some(mut stated) = state(&*part, &stating.me(), (frame, actions), &counts, &heard, passed) else {
                match is_settled(&frame) {
                    true => continue,
                    false => {
                        if present.0.is_multiple_of(60) {
                            println!(
                                "DBG can't state {} at {}: nobody can say what was told; newest held {:?}",
                                frame.0,
                                present.0,
                                now.keys().next_back()
                            );
                        }
                        break;
                    }
                }
            };
            stated.from = says_from.min(frame);
            let knows = |things: &[ObjectId]| -> Vec<ObjectId> {
                things.iter().filter(|x| stated.vouched.binary_search(x).is_ok()).copied().collect()
            };
            if stated.open.len() == MAX_THINGS {
                let left = part.leaning().iter().filter(|x| stated.open.binary_search(x).is_err()).count();
                self.unnamed = Some((frame, left)).filter(|(_, n)| *n > 0);
            }
            let guessed = heard.open.iter().chain(&heard.copies).map(|(m, things)| (frame, *m, knows(things)));
            let guessed: Vec<_> = guessed.filter(|(.., things)| !things.is_empty()).collect();
            let _dbg = (stated.lacks.len(), stated.open.len(), stated.more);
            if present.0.is_multiple_of(60) {
                println!(
                    "DBG {:02x}{:02x} states {} at {}: lacks {}, open {}, more {}, newest held {:?}, owed {:?}",
                    me.0[0],
                    me.0[1],
                    frame.0,
                    present.0,
                    _dbg.0,
                    _dbg.1,
                    _dbg.2,
                    now.keys().next_back(),
                    self.owed.len()
                );
            }
            if stating.state(stated, heard) {
                self.guessed.extend(guessed);
                self.again.remove(&frame);
                self.of.insert(frame, root);
                self.said.insert(frame);
                self.owed.remove(&frame);
            }
        }
        stating.settle_parts(&PartRanges(replica))
    }

    /// What is to be said of those who are gone, each once.
    fn of_the_gone(
        &mut self,
        replica: &dyn Replica,
        stating: &mut dyn Stating,
        present: Frame,
    ) -> Vec<(MemberKey, Frame, Parted)> {
        stating.set_ends(replica.ends());
        let all = replica.asked_of(&stating.me());
        self.gone.retain(|k, _| all.iter().any(|a| (a.who, a.begun) == *k));
        let (late, asked): (Vec<_>, Vec<_>) = all.into_iter().partition(|a| a.late);
        stating.send_what_lacks(&asked);
        let mut due = stating.gone_to_say(&asked, &PartRanges(replica));
        due.retain_mut(|(who, begun, p)| {
            // How far it fits may grow with every tick, and that alone is no reason to say it again.
            let what = |p: &Parted| (p.last, p.act, p.silent.clone());
            let on_its_way = self
                .gone
                .get(&(*who, *begun))
                .is_some_and(|(said, at)| what(said) == what(p) && present.0 < at.0.saturating_add(SAID_AGAIN));
            if on_its_way {
                return false;
            }
            // Whoever only let go of their part is still here, and says themselves what they have.
            if asked.iter().any(|a| (a.who, a.begun) == (*who, *begun) && a.until.is_none()) {
                let Some(word) = replica.has_of(who, *begun) else { return false };
                p.word = word;
            }
            self.gone.insert((*who, *begun), (p.clone(), present));
            true
        });
        for a in late {
            let said = self.gone.get(&(a.who, a.begun));
            if said.is_some_and(|(_, at)| present.0 < at.0.saturating_add(SAID_AGAIN)) {
                continue;
            }
            let Some(word) = replica.has_of(&a.who, a.begun).filter(|w| *w != Words::default()) else { continue };
            let (fits, settled, act) = (Frame(0), Frame(0), Default::default());
            let (reckons_with, silent) = (Default::default(), Default::default());
            let p = Parted { fits, settled, last: 0, act, reckons_with, silent, word };
            self.gone.insert((a.who, a.begun), (p.clone(), present));
            due.push((a.who, a.begun, p));
        }
        due
    }
}

/// How long a state that was only named may take on its way before it is asked for, and until the next is asked, in
/// thousandths of a second.
const STATE_WAIT_MS: u64 = 150;
const STATE_AGAIN_MS: u64 = 500;
/// How long what was told may take before it counts as lost, if the other states that they lack some of it.
const LOST_MS: u64 = 1_000;
/// How long two may have something else of what they told each other until it counts anew ([`Tells::begin_anew`]). What was lost on the way is told again long before.
const TOLD_UNLIKE_MS: u64 = 15_000;
/// How far back it is looked for where they have the same, and for somebody who is behind with stating. What is on its way for longer is as good as lost.
const TOLD_BACK_MS: u64 = 30_000;
/// How often at most the log says that something was thrown away instead of told.
const UNTOLD_MS: u64 = 5_000;
/// How often what is looked for is gone over.
const LOOK_MS: u64 = 250;

/// (Regions, step 3) What members tell each other of things that come near, between S2 and S3: what is still asked for, and who
/// has to be told anew. Its times are frames of the present: nothing agreed follows from them.
#[derive(Clone, Debug, Default)]
struct Tidings {
    /// The states asked for: when next, and how often so far.
    asked: BTreeMap<Hash, (Frame, usize)>,
    /// Who was told all of it again: not before that frame once more, and how many times in a row.
    again: BTreeMap<MemberKey, (Frame, u32)>,
    /// What didn't go in, since the start.
    refused: u64,
    /// When what is looked for is gone over next.
    look_next: Frame,
    /// How many bytes may still go to each member before too much waits on their line ([`Driver::set_room`]). `None`: whatever there is.
    room: Option<BTreeMap<MemberKey, u64>>,
    /// What waits for that, by who it is for.
    waits: BTreeMap<MemberKey, Waits>,
    /// What of that was thrown away and isn't in the log yet, and when the next line may go there.
    untold: Option<Untold>,
    untold_next: Frame,
    /// With whom this member doesn't agree on what the two told each other: since when, and how it was then, with the furthest frame so far at which they do.
    unlike: BTreeMap<MemberKey, (Frame, ToldUnlike)>,
}

/// What somebody is to be told and hasn't been sent yet. Of each group at each frame only the newest word: what was said before it
/// they never need to hear. But what is told apart ([`Told::apart`]) comes beside the word that counts, and after it.
#[derive(Clone, Debug, Default)]
struct Waits {
    told: BTreeMap<(Frame, ObjectId, bool), Told>,
    /// The states they asked for. Asked for again before it went, one goes once.
    states: BTreeMap<(Frame, ObjectId), State>,
}

/// What one thing named costs on the line beside its state, about.
const NAMED: u64 = 128;

/// Takes what is first, by frame, until `room` is used up.
fn take_first<K: Ord, T>(from: &mut BTreeMap<K, T>, room: &mut u64, size: impl Fn(&T) -> u64) -> Vec<T> {
    let mut out = Vec::new();
    while *room > 0
        && let Some((_, x)) = from.pop_first()
    {
        *room = room.saturating_sub(size(&x));
        out.push(x);
    }
    out
}

impl Tidings {
    /// Sends of what waits as much as there is room for. **Each word that was made is in the hash over what the two told each other, so it goes out, however long its frame has
    /// settled:** an answer to a guess is only made once that frame has. One that never went kept the two apart for good, and nothing settled any more (@chunks-reviewer,
    /// @engine-architect). Only what counts for nothing is left out: what is from before one of the two came back ([`Tells::told_worth_since`]). Whoever something still waits for isn't told everything once more before `lost`. A state that somebody asked for goes first: they can't go on without it.
    fn send(&mut self, replica: &dyn Tells, carries: &mut dyn Carries, lost: Frame) {
        if self.waits.is_empty() {
            return;
        }
        let reached = carries.reached();
        for (who, w) in &mut self.waits {
            let counts = w.told.split_off(&(replica.told_worth_since(who), ObjectId::from_u128(0), false));
            let old = std::mem::replace(&mut w.told, counts);
            if let Some((at, ..)) = old.keys().next() {
                self.untold.get_or_insert(Untold { who: *who, at: *at, words: 0 }).words += old.len() as u64;
            }
            let mut all = u64::MAX;
            let room = match &mut self.room {
                None => &mut all,
                Some(of) if reached.contains(who) => of.entry(*who).or_default(),
                // It goes over everybody's line, and whoever reaches them passes it on.
                Some(of) => {
                    all = reached.iter().map(|m| of.get(m).copied().unwrap_or_default()).min().unwrap_or_default();
                    &mut all
                }
            };
            let states = take_first(&mut w.states, room, |s| NAMED + s.bytes.len() as u64);
            if !states.is_empty() {
                carries.send_states(*who, states);
            }
            let told = take_first(&mut w.told, room, |t| NAMED + t.state.as_ref().map_or(0, |b| b.len() as u64));
            if !told.is_empty() {
                carries.tell(*who, None, told);
            }
            // What they lack may just be this. Once it has gone, it gets the time that anything else has.
            if !w.told.is_empty() {
                self.again.insert(*who, (lost, 0));
            }
        }
        self.waits.retain(|_, w| !(w.told.is_empty() && w.states.is_empty()));
    }

    fn hear(&mut self, replica: &mut dyn Tells, carries: &mut dyn Carries) {
        for h in carries.take_heard() {
            self.refused += match h {
                Heard::Told { teller, anew, told } => replica.hear(teller, anew, told) as u64,
                Heard::States(all) => replica.hear_states(all) as u64,
                Heard::Asked { by, hashes } => {
                    let states = replica.states_told(&hashes);
                    if self.room.is_none() {
                        carries.send_states(by, states);
                    } else if !states.is_empty() {
                        let of = states.into_iter().map(|s| ((s.at, s.what), s));
                        self.waits.entry(by).or_default().states.extend(of);
                    }
                    0
                }
                Heard::Sought { by, ids } => {
                    carries.say_where(by, replica.where_are(&ids));
                    0
                }
                Heard::Seen { from, all } => {
                    replica.seen(from, all);
                    0
                }
            };
        }
    }

    /// Asks for what is looked for, four times a second, and gives what is to be signed of it.
    fn look(
        &mut self,
        replica: &mut dyn Tells,
        carries: &mut dyn Carries,
        present: Frame,
        hz: u32,
    ) -> Vec<pe_seams::told::Looked> {
        if present < self.look_next {
            return Vec::new();
        }
        self.look_next = Frame(present.0 + ms_to_frames(LOOK_MS, hz));
        let now_ms = present.0.saturating_mul(1_000) / u64::from(hz.max(1));
        for (of, ids) in replica.to_ask(&carries.reached(), now_ms) {
            carries.ask_where(of, &ids);
        }
        replica.to_sign(now_ms)
    }

    /// (@engine-architect, @chunks-reviewer) Once two have parted in what they told each other they'd stay so for good, since the hashes run over all of it: nothing would settle any more, and a
    /// real difference between their worlds would be taken for something still on its way. So after a while it counts anew from now on. If something really is lacking, comparing the
    /// places finds it. Not while neither of the two states anything new. While somebody can't be heard, or something waits here to be told to them, it is only put off: on a full line something waits again
    /// and again. The time begins once more when they agree, also if only at a later frame than ever before: then what they differ in is on its way, and on a slow line something always is.
    /// While frames are being stepped again here it waits too. What is stated of frames before the one from which it counts anew says nothing: if one of the two is minutes behind, it takes them
    /// as long to get there, and beginning once more would only put it off.
    fn begin_anew(
        &mut self,
        replica: &mut dyn Tells,
        (unlike, quiet): (Vec<ToldUnlike>, Vec<MemberKey>),
        present: Frame,
        hz: u32,
    ) -> Vec<BegunAnew> {
        let counts = |u: &&ToldUnlike| u.at >= replica.told_since(&u.who);
        let now: BTreeMap<MemberKey, ToldUnlike> = unlike.iter().filter(counts).map(|u| (u.who, *u)).collect();
        self.unlike.retain(|who, _| now.contains_key(who));
        let long = ms_to_frames(TOLD_UNLIKE_MS, hz);
        let mut out = Vec::new();
        for (who, u) in now {
            let (since, first) = self.unlike.entry(who).or_insert((present, u));
            // A re-run takes statements back, so the newest one that fits may be an older one for a while.
            if u.fits > first.fits {
                (*since, *first) = (present, u);
            }
            let (since, first) = (*since, *first);
            let later = quiet.contains(&who) || self.waits.contains_key(&who);
            if later || present.0 < since.0 + long || u.at.0 < first.at.0 + long / 2 {
                continue;
            }
            let after = first.fits.unwrap_or(Frame(first.at.0.saturating_sub(long)));
            if let Some(from) = replica.begin_anew(who) {
                self.unlike.remove(&who);
                let words = replica.words_between(&who, after, first.at);
                out.push(BegunAnew { with: who, from, first, words });
            }
        }
        out
    }

    /// What is to be said in the log of what was thrown away.
    fn untold(&mut self, present: Frame, hz: u32) -> Option<Untold> {
        let out = self.untold.take_if(|_| present >= self.untold_next)?;
        self.untold_next = Frame(present.0 + ms_to_frames(UNTOLD_MS, hz));
        Some(out)
    }

    /// After the replica advanced to `present`, at `hz` frames a second.
    fn tell(&mut self, replica: &mut dyn Tells, carries: &mut dyn Carries, present: Frame, hz: u32) {
        let after = |ms: u64| Frame(present.0 + ms_to_frames(ms, hz));
        self.refused += replica.hear_waiting() as u64;
        for (to, told) in replica.to_tell() {
            if self.room.is_none() {
                carries.tell(to, None, told);
            } else if !told.is_empty() {
                let waits = &mut self.waits.entry(to).or_default().told;
                for t in told {
                    if !t.apart {
                        waits.remove(&(t.at, t.what, true));
                    }
                    waits.insert((t.at, t.what, t.apart), t);
                }
            }
        }
        self.send(replica, carries, after(LOST_MS));
        // Each time somebody else who has it.
        let wanted = replica.wanted();
        self.asked.retain(|h, _| wanted.binary_search_by_key(h, |w| w.0).is_ok());
        let mut asks: BTreeMap<MemberKey, Vec<Hash>> = BTreeMap::new();
        for (hash, who) in wanted {
            let (next, times) = self.asked.entry(hash).or_insert((after(STATE_WAIT_MS), 0));
            if *next <= present && !who.is_empty() {
                asks.entry(who[*times % who.len()]).or_default().push(hash);
                (*next, *times) = (after(STATE_AGAIN_MS), *times + 1);
            }
        }
        for (of, hashes) in asks {
            carries.ask_states(of, &hashes);
        }
        // Whoever lacks some of what they were told is told all of it once more, ever more rarely while that doesn't help.
        let lost = ms_to_frames(LOST_MS, hz).min(present.0);
        let untold = carries.untold(Frame(present.0 - lost));
        self.again.retain(|m, (next, _)| untold.contains(m) || *next > present);
        for who in untold {
            let (next, times) = self.again.entry(who).or_insert((present, 0));
            if *next <= present {
                // From where they had all, also if those frames have settled since: something may have been told of one after that. Not what was told before the last time one of
                // the two came back, for only what counts is told anew. Nor what is no longer here word by word: they'd take it for taken back.
                let from = carries.told_right_to(&who).map_or(Frame(0), |f| f.next());
                let from = from.max(replica.told_since(&who)).max(replica.told_kept_from());
                let mut told = replica.tell_again(&who, from);
                // Most of the states they have. They ask for those they lack.
                told.iter_mut().for_each(|t| t.state = None);
                carries.tell(who, Some(from), told);
                *next = after((2 * LOST_MS) << (*times).min(4));
                *times += 1;
            }
        }
    }
}

fn ms_to_frames(ms: u64, hz: u32) -> u64 {
    (ms * u64::from(hz)).div_ceil(1_000)
}

/// The loop's memory between ticks.
#[derive(Clone, Debug, Default)]
pub struct Driver {
    /// (M2 F1) The first present at which the next frame signature may be passed on.
    next_sign: Option<Frame>,
    /// (M2 F1) The rate in force ([`Self::set_rate`]); 60 Hz until set.
    rate_hz: Option<u32>,
    says: Says,
    tidings: Tidings,
    /// (Regions, D2) Whether the places that entries name follow on from each other.
    follows: crate::follows::Follows,
    /// (Regions, step 5) What is missing though nobody took it to concern this member.
    lacks: crate::lacks::Lacks,
}

impl Driver {
    pub fn new() -> Driver {
        Driver::default()
    }

    /// (M2 F1) The world's rate in force, which paces the frame signatures ([`sign_gap`]): the caller sets it before
    /// each call, or once if the rate never changes.
    pub fn set_rate(&mut self, rate_hz: u32) {
        self.rate_hz = Some(rate_hz);
    }

    /// How many bytes of what is told may still go to each member now, so that actions never wait behind it for long. Whoever drives sets
    /// it before each call, by how much waits on each line. Never set, all goes at once.
    pub fn set_room(&mut self, room: BTreeMap<MemberKey, u64>) {
        self.tidings.room = Some(room);
    }

    /// (Regions, D2) [`crate::follows`].
    pub fn followed(&self) -> crate::follows::FollowCounts {
        self.follows.counts()
    }

    /// (Regions, step 3d) What this machine can't state any more.
    pub fn forgotten(&self) -> Forgotten {
        self.says.forgotten
    }

    /// (Regions, step 5) [`crate::lacks`].
    pub fn lacked(&self) -> crate::lacks::LackCounts {
        self.lacks.counts()
    }

    /// (Regions, step 5) With whom a difference may still come from an action that is missing here ([`crate::lacks::Lacks::still_asks`]).
    pub fn still_asks(&self) -> std::collections::BTreeSet<MemberKey> {
        self.lacks.still_asks()
    }

    /// (Regions, step 5) `cells` came in as of `from`, and this member's presence there counts from `to` on: what was done there
    /// in between is asked of `giver`, until all of it is here ([`crate::lacks`]).
    pub fn cells_came_in(
        &mut self,
        giver: MemberKey,
        cells: impl IntoIterator<Item = pe_seams::statement::Lack>,
        from: Frame,
        to: Frame,
    ) {
        self.lacks.came_in(giver, cells, from, to);
    }

    /// (Regions, step 4) From now on this member states no later frame than its last one, though its world hasn't come to its word that
    /// its part ends: it is behind, and what it states after that word is nobody's any more. Until it goes on.
    pub fn end_part(&mut self, ends: bool) {
        self.says.ends = ends;
    }

    /// The replica's world is another one now, begun later ([`Replica::go_over_beside`]): what was stated of the old one stands, and until
    /// this member goes on nothing is stated of the new one.
    pub fn went_over(&mut self) {
        self.says.of.clear();
        // What was stated in the old world stands.
        self.says.said.clear();
        self.says.owed.clear();
        self.says.last = Some(Frame(0));
    }

    /// (Regions, step 3) How much of what others told this machine didn't go in, for the log.
    pub fn told_refused(&self) -> u64 {
        self.tidings.refused
    }

    /// One tick's S2/S3 glue, in the order of this module's doc.
    pub fn drive(&mut self, replica: &mut dyn Replica, agree: &mut dyn Agreement, present: Frame) -> DriveReport {
        let hz = self.rate_hz.unwrap_or(60);
        if let Some((me, every, settled)) = agree.stating().map(|s| (s.me(), s.every(), s.settled())) {
            replica.states_as(me, every, settled);
            if let Some(b) = replica.beside() {
                b.states_as(me, every, settled);
            }
        }
        if replica.in_parts()
            && let Some((me, every, others)) = agree.stating().map(|s| (s.me(), s.every(), s.settled_by()))
            && let (Some(tells), Some(carries)) = (replica.tells(), agree.carries())
        {
            tells.tell_as(me, every);
            tells.settled_by(others);
            self.tidings.hear(tells, carries);
            // Nobody tells the world beside anything yet, but it has to know whose it is before cells are asked for in it.
            if let Some(tells) = replica.beside().and_then(|b| b.tells()) {
                tells.tell_as(me, every);
            }
        }
        let mut report = DriveReport { advance: replica.advance(present, agree), ..DriveReport::default() };

        if replica.in_parts() && agree.stating().is_some() {
            // What it gives out it counts as signed: those are the frames it can state.
            let complete = agree.stating().and_then(|s| s.complete());
            replica.sig_points_due(complete, STATED_AT_ONCE, agree);
            if let Some(b) = replica.beside() {
                b.sig_points_due(complete, STATED_AT_ONCE, agree);
            }
            let named = agree.stating().map(|s| s.named_since()).unwrap_or_default();
            let unlike =
                agree.stating().map(|s| (s.told_unlike(ms_to_frames(TOLD_BACK_MS, hz)), s.quiet())).unwrap_or_default();
            if let (Some(tells), Some(upto)) = (replica.tells(), complete) {
                tells.all_here_to(upto);
            }
            let stepped = replica.frame();
            if let (Some(tells), Some(carries)) = (replica.tells(), agree.carries()) {
                named.into_iter().for_each(|(who, from)| tells.named_since(who, from));
                self.tidings.tell(tells, carries, present, hz);
                report.looked = self.tidings.look(tells, carries, present, hz);
                report.untold = self.tidings.untold(present, hz);
                report.begun_anew = self.tidings.begin_anew(tells, unlike, present, hz);
                for (act, who) in tells.to_send() {
                    carries.send_act(&act, &who);
                }
                carries.said_whom_below(stepped);
            }
            if let Some(upto) = complete {
                let settled = agree.stating().and_then(|s| s.settled()).unwrap_or_default();
                if let Some(from) = report.advance.changed_from {
                    self.follows.go_back(from);
                }
                self.follows.read(agree, upto, settled);
            }
            if let Some(tells) = replica.tells() {
                self.lacks.tick(&mut self.follows, tells, agree, (present, hz));
            }
            let anew = replica.tells().and_then(|t| t.passed_anew());
            if let Some(stating) = agree.stating() {
                let a = &report.advance;
                self.says.passed_anew(stating, anew);
                let from = a.changed_from.into_iter().chain(a.corrected_from).min();
                report.settles_anew = self.says.reopen(stating, from);
                stating.go_on_without(true);
                let silent = stating.silent(&PartRanges(replica));
                replica.go_on_without(&silent);
                report.gone = self.says.of_the_gone(replica, stating, present);
                report.settled = self.says.say(replica, stating, present, hz);
            }
            // Whoever guesses a thing that is known here gets it as it is. It goes out with the next tick.
            if let Some(tells) = replica.tells() {
                for (at, who, things) in self.says.guessed.drain(..) {
                    tells.tell_guessed(who, at, &things);
                }
                let not_known = agree.stating().map(|s| s.not_known()).unwrap_or_default();
                let not_here = not_known.into_iter().filter(|(at, x, whole)| tells.not_here(*at, *x, whole));
                report.not_here = not_here.map(|(at, x, _)| (at, x)).collect();
                if let Some(stating) = agree.stating() {
                    let round = common_interval(stating.every(), hz);
                    let (ours, newest) = (stating.is_ours_to_say(round), stating.newest_copies(round));
                    let _ = tells.these_count(&newest);
                    // What others have a version of too and touches something else ends together with that.
                    let none = ours.is_empty() && newest.is_empty();
                    report.no_guess = if none { Vec::new() } else { tells.ends_guesses(&ours) };
                    report.counted_here = tells.counted_here();
                    report.split_piles = tells.split_piles();
                    report.ended_alone = tells.ended_alone();
                    report.unnamed = self.says.unnamed.take();
                    report.jumped = tells.jumped();
                    report.stood_there = tells.stood_there();
                }
            }
            return report;
        }
        if self.next_sign.is_none_or(|n| present >= n)
            && let Some(point) = replica.sig_points_due(agree.horizon(), 1, agree).into_iter().next()
        {
            agree.sign_frame(point);
            report.signed = Some(point);
            self.next_sign = Some(Frame(present.0 + sign_gap(hz)));
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (Case 27) Somebody starts from a frame before they were let in, and two such frames are kept. The ones after that are stated all the same. Red if those two are taken first
    /// each tick: nothing is stated until they are no longer kept.
    #[test]
    fn frames_from_before_somebody_was_let_in_hold_no_later_one_up() {
        let due = || (1..=6).map(|f| (Frame(f * 120), Hash([f as u8; 32])));
        let stated = |from: u64| at_once(due(), |f| f.0 >= from).iter().map(|(f, _)| f.0).collect::<Vec<_>>();
        assert_eq!(stated(0), [120, 240]);
        assert_eq!(stated(300), [360, 480]);
        assert!(stated(900).is_empty());
    }
}
