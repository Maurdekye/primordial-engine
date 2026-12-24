//! Membership news on the console (M2 F6 piece D): what the fold did to who is in the session, as lines for the
//! player. Agreement's membership events (`Joined`, `Left`, `Kicked`, each perhaps `undone`) and the notes on applied
//! protocol entries (`Note::ForgedAdmin`, `Note::SpawnFailed`) have no other display.
//!
//! - A forged admin claim (option A) applies as its author's leave, and its author signs no `Leave`, so no leave flow
//!   tells it: the author's machine says why it was removed, an admin's machine says who forged, and every other
//!   member's says it was removed.
//! - An admission without hands is told to the joiner and to the admins.
//! - A kick is told to every other member. A kick that loses its effect says the member is back.
//! - Another member's `Left` is told like a kick: "Player C left the session." It is told only for a member this machine
//!   knew as a member ([`News::know`]), so a joiner or a re-based member gets no burst of lines for people who left
//!   before. It is told once, and at once if the link goes down while it waits ([`News::tell_left_now`]). A forged admin
//!   claim, which applies as its author's leave, keeps its own line instead. A link that goes down never says by itself why
//!   somebody is out: that may be a kick or an undone admission as well, whose lines come by themselves.
//! - `Joined` is told only when `undone`: the join flow already tells it when it happens.
//! - **This machine's own membership** is the join alignment's (A7, `Sim::check_own_removal`): it tells the player
//!   of their own kick, void admission or closed place at once, and that end latches, so a later undoing changes
//!   nothing here. News says nothing about this machine's own membership events, and the own forged-claim line (the
//!   why behind A7's "closed") is never retracted.
//!
//! **When** (@engine-architect on F6 D, after pe-render's R10): a line waits until its frame is settled (below the
//! horizon `h`) or [`TELL_AFTER`] has passed since it was first seen, whichever is first, so a silent member holding
//! `h` can't keep a real removal untold (@fable-reviewer's point). One reversed before then (a fork's losing branch)
//! is never told; one reversed after is told, then retracted ("… didn't take effect"). Each entry's note is told
//! once, however often its frame is stepped again.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, Instant};

use pe_seams::{AgreeEvent, EntryRef, Frame, MemberKey, Note, Outcome, StepRecord};

/// How long a line waits for its frame to settle before it is told anyway.
pub const TELL_AFTER: Duration = Duration::from_secs(2);

/// The entries whose notes were told, at most this many remembered.
const TOLD_KEPT: usize = 1024;

/// Whether any of `changes` applied with a note [`News::records`] tells, so a caller reads the admin grant only then.
pub fn has_news(changes: &[StepRecord]) -> bool {
    changes.iter().any(|r| noted(r).is_some())
}

/// The note [`News::records`] tells on `r`, if it applied with one.
fn noted(r: &StepRecord) -> Option<Note> {
    let Outcome::Applied { notes, .. } = &r.outcome else { return None };
    notes.iter().find(|n| matches!(n, Note::ForgedAdmin { .. } | Note::SpawnFailed { .. })).cloned()
}

/// What a waiting line tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum What {
    Forged(MemberKey),
    NoHands(MemberKey),
    Kicked(MemberKey),
    Left(MemberKey),
    Returned(MemberKey),
    Undone,
}

/// A line waiting to be told ([`News::take_due`]).
struct Waiting {
    what: What,
    /// The entry whose note it tells.
    entry: Option<EntryRef>,
    frame: Frame,
    since: Instant,
    line: String,
    /// For a note: the line that retracts it once told.
    retract: Option<String>,
}

/// The console's membership news: [`News::records`] and [`News::events`] take what happened, [`News::take_due`]
/// gives the lines due.
#[derive(Default)]
pub struct News {
    waiting: Vec<Waiting>,
    /// Each told note's entry: what it told and the line that retracts it, if any (this machine's own forgery has
    /// none). Kept for every told note, so a frame stepped again never tells it twice.
    told: BTreeMap<EntryRef, (What, Option<String>)>,
    order: VecDeque<EntryRef>,
    /// Members whose kick was told, so its undoing says they're back.
    kicks_told: BTreeSet<MemberKey>,
    /// Members whose leave was told, here or by the link flow ([`News::left_told`]), so it is told once.
    lefts_told: BTreeSet<MemberKey>,
    /// Members this machine knew as members ([`News::know`]): only their leaves are told.
    known: BTreeSet<MemberKey>,
    /// (The split-on-proof item) How many members this machine's present set holds now ([`News::present`]): a split
    /// that leaves it alone is told as the 2-player split.
    present: usize,
}

impl News {
    /// A published view's records, through the gate the app uses: [`News::records`] when a record carries a note
    /// (`admin` is read only then), or when a waiting or told note may be reversed by one without it
    /// (@fable-reviewer).
    pub fn view(&mut self, changes: &[StepRecord], me: Option<MemberKey>, admin: impl FnOnce() -> bool, now: Instant) {
        if has_news(changes) {
            self.records(changes, me, admin(), now);
        } else if self.tracking() {
            // No note in these records, so the grant can't matter; one may still reverse a waiting or told note.
            self.records(changes, me, false, now);
        }
    }

    /// Whether a note is waiting or told, so a record without one may reverse it.
    fn tracking(&self) -> bool {
        !self.told.is_empty() || self.waiting.iter().any(|w| w.entry.is_some())
    }

    /// The notes on `changes`' applied entries, as `me` sees them (`admin`: this machine's member holds the admin
    /// grant), first seen at `now`. A record of a waiting or told entry without its note reverses it.
    pub fn records(&mut self, changes: &[StepRecord], me: Option<MemberKey>, admin: bool, now: Instant) {
        for r in changes {
            let lines = noted(r).and_then(|n| match n {
                // A7 latches this machine's end, so its own forgery's line is never retracted.
                Note::ForgedAdmin { author } if Some(author) == me => Some((What::Forged(author), forged_own(), None)),
                Note::ForgedAdmin { author } if admin => {
                    Some((What::Forged(author), forged_seen(author), Some(removal_undone(author))))
                }
                Note::ForgedAdmin { author } => {
                    Some((What::Forged(author), removed_seen(author), Some(removal_undone(author))))
                }
                Note::SpawnFailed { key } if Some(key) == me => {
                    Some((What::NoHands(key), no_hands_own(), Some(no_hands_undone_own())))
                }
                Note::SpawnFailed { key } if admin => {
                    Some((What::NoHands(key), no_hands_seen(key), Some(no_hands_undone(key))))
                }
                _ => None,
            });
            let held = self.waiting.iter().position(|w| w.entry == Some(r.entry));
            match lines {
                Some(_) if held.is_some() || self.told.contains_key(&r.entry) => {}
                Some((what, line, retract)) => {
                    // A forged claim applies as its author's leave and says why: not also that it left.
                    if let What::Forged(author) = what {
                        self.cancel(What::Left(author));
                    }
                    self.wait(what, Some(r.entry), r.frame, now, line, retract)
                }
                // Still noted, only not for this viewer (an admin no longer): nothing is reversed.
                None if noted(r).is_some() => {}
                None => {
                    if let Some(i) = held {
                        self.waiting.remove(i);
                    } else if let Some((_, Some(_))) = self.told.get(&r.entry)
                        && let Some((_, Some(retract))) = self.told.remove(&r.entry)
                    {
                        self.wait(What::Undone, None, r.frame, now, retract, None);
                    }
                }
            }
        }
    }

    /// (The split-on-proof item) This machine's present set holds `n` members now, read before [`News::events`].
    pub fn present(&mut self, n: usize) {
        self.present = n;
    }

    /// Agreement's membership events among `events`, as `me` sees them, first seen at `now`.
    pub fn events(&mut self, events: &[AgreeEvent], me: Option<MemberKey>, now: Instant) {
        let own = |m: MemberKey| Some(m) == me;
        for e in events {
            match *e {
                // This machine's own membership is A7's (`Sim::check_own_removal`), whose end latches.
                AgreeEvent::Kicked { member, .. } | AgreeEvent::Left { member, .. } if own(member) => {}
                AgreeEvent::Joined { member, undone: true, .. } if own(member) => {
                    self.cancel(What::NoHands(member));
                    self.told.retain(|_, (w, _)| *w != What::NoHands(member));
                }
                // (The split-on-proof item) A split is told as one, never as an admin's act: alone after it, the
                // 2-player text, the same on both sides; else the stayers' (crate::split).
                AgreeEvent::Kicked { member, at, undone: false, reason: pe_seams::RemoveReason::Split } => {
                    let line = if self.present <= 1 {
                        crate::split::split_two(member)
                    } else {
                        crate::split::split_stayers(member)
                    };
                    self.wait(What::Kicked(member), None, at, now, line, None);
                }
                AgreeEvent::Kicked { member, at, undone: false, .. } => {
                    self.wait(What::Kicked(member), None, at, now, kicked_seen(member), None);
                }
                // (The split-on-proof item) A split that lost its effect is told as one.
                AgreeEvent::Kicked { member, at, undone: true, reason: pe_seams::RemoveReason::Split } => {
                    if !self.cancel(What::Kicked(member)) && self.kicks_told.remove(&member) {
                        self.wait(What::Undone, None, at, now, crate::split::split_undone(member), None);
                    }
                }
                AgreeEvent::Kicked { member, at, undone: true, .. } => {
                    if !self.cancel(What::Kicked(member)) && self.kicks_told.remove(&member) {
                        self.wait(What::Undone, None, at, now, kick_undone(member), None);
                    }
                }
                AgreeEvent::Joined { member, undone: false, .. } => {
                    // Back in: a later leave is news again.
                    self.lefts_told.remove(&member);
                }
                // (M3 A8, 1i) A member's new game took its old one's place. This machine's own is the simulation's.
                AgreeEvent::Returned { member, .. } if own(member) => {}
                AgreeEvent::Returned { member, at, undone: false, .. } => {
                    self.cancel(What::Returned(member));
                    self.wait(What::Returned(member), None, at, now, returned(member), None);
                }
                AgreeEvent::Returned { member, at, undone: true, .. } => {
                    if !self.cancel(What::Returned(member)) {
                        self.wait(What::Undone, None, at, now, return_undone(member), None);
                    }
                }
                AgreeEvent::Left { member, at, undone: false } => {
                    let forged = self.waiting.iter().any(|w| w.what == What::Forged(member))
                        || self.told.values().any(|(w, _)| *w == What::Forged(member));
                    let pending = self.waiting.iter().any(|w| w.what == What::Left(member));
                    if self.known.contains(&member) && !forged && !pending && !self.lefts_told.contains(&member) {
                        self.wait(What::Left(member), None, at, now, crate::leave::left(member), None);
                    }
                }
                AgreeEvent::Joined { member, at, undone: true, .. } => {
                    // The admission's undoing says it all: a no-hands note waiting or told on it goes with it.
                    self.cancel(What::NoHands(member));
                    self.told.retain(|_, (w, _)| *w != What::NoHands(member));
                    self.wait(What::Undone, None, at, now, join_undone(member), None);
                }
                AgreeEvent::Left { member, at, undone: true } => {
                    // Undone before it was told: never told.
                    if self.cancel(What::Left(member)) {
                        continue;
                    }
                    self.lefts_told.remove(&member);
                    // A forged claim applies as its author's leave: its undoing reverses the forgery's line.
                    if self.cancel(What::Forged(member)) {
                        continue;
                    }
                    let forged = self.told.iter().find(|(_, (w, _))| *w == What::Forged(member)).map(|(e, _)| *e);
                    let line = match forged.and_then(|e| self.told.remove(&e)) {
                        Some((_, Some(retract))) => retract,
                        Some((_, None)) => continue,
                        None => leave_undone(member),
                    };
                    self.wait(What::Undone, None, at, now, line, None);
                }
                _ => {}
            }
        }
    }

    /// The lines due at `now`: each whose frame is below `horizon` (settled), or first seen [`TELL_AFTER`] ago.
    pub fn take_due(&mut self, horizon: Option<Frame>, now: Instant) -> Vec<String> {
        let due = |w: &Waiting| horizon.is_some_and(|h| w.frame < h) || now.duration_since(w.since) >= TELL_AFTER;
        let (ready, rest): (Vec<Waiting>, Vec<Waiting>) = std::mem::take(&mut self.waiting).into_iter().partition(due);
        self.waiting = rest;
        let mut out = Vec::with_capacity(ready.len());
        for w in ready {
            match (w.what, w.entry, w.retract) {
                (What::Kicked(m), ..) => {
                    self.kicks_told.insert(m);
                }
                (What::Left(m), ..) => {
                    self.lefts_told.insert(m);
                }
                (what, Some(e), retract) => {
                    self.told.insert(e, (what, retract));
                    self.order.push_back(e);
                    if self.order.len() > TOLD_KEPT
                        && let Some(old) = self.order.pop_front()
                    {
                        self.told.remove(&old);
                    }
                }
                _ => {}
            }
            out.push(w.line);
        }
        out
    }

    fn wait(
        &mut self,
        what: What,
        entry: Option<EntryRef>,
        frame: Frame,
        since: Instant,
        line: String,
        retract: Option<String>,
    ) {
        self.waiting.push(Waiting { what, entry, frame, since, line, retract });
    }

    /// `members` are members as this machine knows them (the app passes every key it has had in its present set):
    /// only a known member's leave is told, never one replayed from before this machine knew it.
    pub fn know(&mut self, members: impl IntoIterator<Item = MemberKey>) {
        self.known.extend(members);
    }

    /// `m`, no member any more, has its link go down (`Sim::link_down`): whether a line about its leaving waits. The link flow
    /// tells it now then, and it isn't told again. None waits if it was told, or if `m` is out for another reason, or if
    /// agreement's event comes only later in this tick: the line for what happened comes by itself then.
    pub fn tell_left_now(&mut self, m: MemberKey) -> bool {
        let waits = self.cancel(What::Left(m));
        if waits {
            self.lefts_told.insert(m);
        }
        waits
    }

    /// The link flow told the leave of `m`, whose `Leave` is in hand and not in effect yet (`Sim::link_down`): a later `Left`
    /// is not told again.
    pub fn left_told(&mut self, m: MemberKey) {
        self.cancel(What::Left(m));
        self.lefts_told.insert(m);
    }

    /// Drop a waiting line about `what`: whether there was one.
    fn cancel(&mut self, what: What) -> bool {
        let before = self.waiting.len();
        self.waiting.retain(|w| w.what != what);
        self.waiting.len() < before
    }
}

fn named(m: MemberKey) -> String {
    crate::leave::capitalized(crate::leave::player(m))
}

/// The forger's own machine: its admin claim without the role applied as its leave (option A).
pub fn forged_own() -> String {
    "You were removed from this session: you made an admin action without the admin role.".to_string()
}

/// An admin's machine, when `m`'s admin claim without the role applied as `m`'s leave.
pub fn forged_seen(m: MemberKey) -> String {
    format!("{} made an admin action without the admin role, and was removed from this session.", named(m))
}

/// Any other member's machine, when `m`'s admin claim without the role applied as `m`'s leave.
pub fn removed_seen(m: MemberKey) -> String {
    format!("{} was removed from this session.", named(m))
}

/// Another machine, when `m`'s removal for a forgery lost its effect.
pub fn removal_undone(m: MemberKey) -> String {
    format!("{}'s removal didn't take effect: they're still in this session.", named(m))
}

/// The joiner's machine, when its admission recorded it but couldn't make its body and hands.
pub fn no_hands_own() -> String {
    "You were admitted without hands: your body couldn't be made.".to_string()
}

/// An admin's machine, when `m`'s admission couldn't make its body and hands.
pub fn no_hands_seen(m: MemberKey) -> String {
    format!("{} was admitted without hands: its body couldn't be made.", named(m))
}

/// The joiner's machine, when its admission without hands lost its effect.
pub fn no_hands_undone_own() -> String {
    "Your admission without hands didn't take effect.".to_string()
}

/// An admin's machine, when `m`'s admission without hands lost its effect.
pub fn no_hands_undone(m: MemberKey) -> String {
    format!("{}'s admission without hands didn't take effect.", named(m))
}

/// Another member was kicked.
pub fn kicked_seen(m: MemberKey) -> String {
    format!("{} was removed from this session by an admin.", named(m))
}

/// A kick of `m` lost its effect (a fork's losing branch, or a late kick of the admin who made it).
pub fn kick_undone(m: MemberKey) -> String {
    format!("{} is back: the admin's removal didn't take effect.", named(m))
}

/// `m`'s game had closed without leaving, and its new one is in, let in by an admin's game (M3 A8, 1i).
pub fn returned(m: MemberKey) -> String {
    format!("{} is back in the session.", named(m))
}

/// `m`'s return lost its effect (a late kick of the admin whose game let it in): its new game ends, and asks again.
pub fn return_undone(m: MemberKey) -> String {
    format!("{}'s return didn't take effect: their game has to join again.", named(m))
}

/// `m`'s admission lost its effect (a late kick of the admin who admitted it, a fork's losing branch).
pub fn join_undone(m: MemberKey) -> String {
    format!("{}'s admission didn't take effect: they aren't in this session.", named(m))
}

/// `m`'s leave lost its effect.
pub fn leave_undone(m: MemberKey) -> String {
    format!("{}'s leave didn't take effect: they're still in this session.", named(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::{Class, Hash};

    const ME: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);
    const C: MemberKey = MemberKey([3; 32]);
    const NONE: Vec<String> = Vec::new();

    fn entry(n: u8) -> EntryRef {
        EntryRef(Hash([n; 32]))
    }

    fn applied(n: u8, author: MemberKey, notes: Vec<Note>) -> StepRecord {
        let outcome = Outcome::Applied { created: vec![], overwrote: vec![], notes, inverse: None };
        StepRecord { entry: entry(n), author, class: Class::Protocol, frame: Frame(10), outcome, corrected: false }
    }

    fn forged() -> Vec<StepRecord> {
        vec![applied(1, B, vec![Note::ForgedAdmin { author: B }])]
    }

    fn secs(t: Instant, s: u64) -> Instant {
        t + Duration::from_secs(s)
    }

    /// `news`'s lines due once everything has waited out [`TELL_AFTER`] from `t`, with no horizon.
    fn later(news: &mut News, t: Instant) -> Vec<String> {
        news.take_due(None, secs(t, 2))
    }

    #[test]
    fn a_forged_admin_claim_is_told_to_its_author_the_admins_and_the_others_once() {
        let t = Instant::now();
        // B's own machine says why; an admin's says who forged; any other member's says B was removed (B signs no
        // `Leave`, so no leave flow would).
        for (me, admin, want) in [(B, false, forged_own()), (ME, true, forged_seen(B)), (C, false, removed_seen(B))] {
            let mut news = News::default();
            news.records(&forged(), Some(me), admin, t);
            news.records(&forged(), Some(me), admin, t);
            assert_eq!(later(&mut news, t), vec![want], "once, however often the frame is stepped again");
            news.records(&forged(), Some(me), admin, secs(t, 3));
            assert_eq!(news.take_due(None, secs(t, 9)), NONE);
        }
    }

    #[test]
    fn a_line_waits_for_its_frame_to_settle_or_two_seconds_whichever_is_first() {
        let t = Instant::now();
        let mut news = News::default();
        news.records(&forged(), Some(ME), true, t);
        assert_eq!(news.take_due(Some(Frame(10)), t), NONE, "frame 10 not settled yet, nor two seconds passed");
        assert_eq!(news.take_due(Some(Frame(11)), t), vec![forged_seen(B)], "settled: told at once");
        let mut news = News::default();
        news.records(&forged(), Some(ME), true, t);
        assert_eq!(news.take_due(None, t + Duration::from_millis(1_999)), NONE);
        assert_eq!(news.take_due(Some(Frame(3)), secs(t, 2)), vec![forged_seen(B)], "h held by one member: 2 s");
    }

    #[test]
    fn a_forged_claim_reversed_before_it_settles_is_never_told() {
        let t = Instant::now();
        // The fork's losing branch: the entry is re-stepped without its note, or its leave is undone.
        let mut news = News::default();
        news.records(&forged(), Some(ME), true, t);
        news.records(&[applied(1, B, vec![])], Some(ME), true, secs(t, 1));
        assert_eq!(news.take_due(None, secs(t, 9)), NONE);
        let mut news = News::default();
        news.records(&forged(), Some(ME), true, t);
        news.events(&[AgreeEvent::Left { member: B, at: Frame(10), undone: true }], Some(ME), secs(t, 1));
        assert_eq!(news.take_due(None, secs(t, 9)), NONE);
    }

    #[test]
    fn a_forged_claim_reversed_after_it_was_told_is_retracted() {
        let t = Instant::now();
        let mut news = News::default();
        news.records(&forged(), Some(ME), true, t);
        assert_eq!(later(&mut news, t), vec![forged_seen(B)]);
        news.records(&[applied(1, B, vec![])], Some(ME), true, secs(t, 3));
        assert_eq!(news.take_due(None, secs(t, 5)), vec![removal_undone(B)]);
        // Through the app's gate: a batch holding only the reversing record, no note in it (@fable-reviewer).
        let mut news = News::default();
        news.view(&forged(), Some(ME), || true, t);
        assert_eq!(later(&mut news, t), vec![forged_seen(B)]);
        news.view(&[applied(1, B, vec![])], Some(ME), || panic!("no note: the grant isn't read"), secs(t, 3));
        assert_eq!(news.take_due(None, secs(t, 5)), vec![removal_undone(B)]);
        let mut news = News::default();
        news.view(&forged(), Some(ME), || true, t);
        news.view(&[applied(1, B, vec![])], Some(ME), || true, secs(t, 1));
        assert_eq!(news.take_due(None, secs(t, 9)), NONE, "reversed while waiting, through the gate");
        // On the forger's own machine, its leave's undoing retracts nothing: A7 latched its end.
        let mut news = News::default();
        news.records(&forged(), Some(B), false, t);
        assert_eq!(later(&mut news, t), vec![forged_own()]);
        news.events(&[AgreeEvent::Left { member: B, at: Frame(10), undone: true }], Some(B), secs(t, 3));
        assert_eq!(news.take_due(None, secs(t, 5)), NONE);
    }

    #[test]
    fn a_viewer_who_stops_being_an_admin_retracts_nothing_that_still_stands() {
        // @fable-reviewer: the reversal is decided on the note alone, not on whether this viewer gets a line.
        let t = Instant::now();
        let failed = || vec![applied(2, ME, vec![Note::SpawnFailed { key: C }])];
        let mut news = News::default();
        news.view(&failed(), Some(ME), || true, t);
        assert_eq!(later(&mut news, t), vec![no_hands_seen(C)]);
        news.view(&failed(), Some(ME), || false, secs(t, 3));
        assert_eq!(news.take_due(None, secs(t, 9)), NONE);
    }

    #[test]
    fn an_admission_without_hands_is_told_to_the_joiner_and_to_the_admins() {
        let t = Instant::now();
        let failed = || vec![applied(2, ME, vec![Note::SpawnFailed { key: C }])];
        for (me, admin, want) in
            [(C, false, vec![no_hands_own()]), (ME, true, vec![no_hands_seen(C)]), (B, false, NONE)]
        {
            let mut news = News::default();
            news.records(&failed(), Some(me), admin, t);
            assert_eq!(later(&mut news, t), want);
        }
    }

    /// (The split-on-proof item, @fable-reviewer) A split is told as one, never as an admin's act: with others still
    /// present the stayers' line, alone afterwards the 2-player line, and a split that loses its effect says the member
    /// is back from a split.
    #[test]
    fn a_split_is_told_as_a_split_by_who_is_left_and_its_undoing_as_one() {
        let t = Instant::now();
        let split =
            |undone| AgreeEvent::Kicked { member: C, at: Frame(7), undone, reason: pe_seams::RemoveReason::Split };
        for (present, want) in [(2, crate::split::split_stayers(C)), (1, crate::split::split_two(C))] {
            let mut news = News::default();
            news.present(present);
            news.events(&[split(false)], Some(ME), t);
            assert_eq!(later(&mut news, t), vec![want], "{present} present");
        }
        let mut news = News::default();
        news.present(2);
        news.events(&[split(false)], Some(ME), t);
        let _ = later(&mut news, t);
        news.events(&[split(true)], Some(ME), secs(t, 3));
        assert_eq!(news.take_due(None, secs(t, 5)), vec![crate::split::split_undone(C)]);
    }

    #[test]
    fn a_kick_is_told_and_a_kick_that_loses_its_effect_says_the_member_is_back() {
        let t = Instant::now();
        let kicked =
            |undone| AgreeEvent::Kicked { member: C, at: Frame(7), undone, reason: pe_seams::RemoveReason::Admin };
        let mut news = News::default();
        news.events(&[kicked(false)], Some(ME), t);
        assert_eq!(later(&mut news, t), vec![kicked_seen(C)]);
        news.events(&[kicked(true)], Some(ME), secs(t, 3));
        assert_eq!(news.take_due(None, secs(t, 5)), vec![kick_undone(C)]);
        // A kick undone before it was told: neither is.
        let mut news = News::default();
        news.events(&[kicked(false)], Some(ME), t);
        news.events(&[kicked(true)], Some(ME), secs(t, 1));
        assert_eq!(news.take_due(None, secs(t, 9)), NONE);
    }

    /// Since join alignment A7 (`Sim::check_own_removal`) tells this machine's own kick, void admission or closed
    /// place at once and latches it, news tells none of this machine's own membership events, and never retracts its
    /// own forgery's line: the player isn't told twice, nor told they're back after A7 ended their session.
    #[test]
    fn this_machine_s_own_membership_is_left_to_a7() {
        let t = Instant::now();
        let own = |undone| {
            [
                AgreeEvent::Kicked { member: ME, at: Frame(7), undone, reason: pe_seams::RemoveReason::Admin },
                AgreeEvent::Joined { member: ME, at: Frame(7), undone, by: C, full: false },
                AgreeEvent::Left { member: ME, at: Frame(7), undone },
                AgreeEvent::Returned { member: ME, at: Frame(7), by: C, undone },
            ]
        };
        let mut news = News::default();
        news.events(&own(false), Some(ME), t);
        news.events(&own(true), Some(ME), secs(t, 3));
        assert_eq!(news.take_due(None, secs(t, 9)), NONE);
        // Its own forgery is told (the why behind A7's "closed"), and a reversal retracts nothing.
        let mut news = News::default();
        news.records(&forged(), Some(B), false, t);
        assert_eq!(later(&mut news, t), vec![forged_own()]);
        news.view(&[applied(1, B, vec![])], Some(B), || false, secs(t, 3));
        assert_eq!(news.take_due(None, secs(t, 9)), NONE);
        // The forgery applied again (a frame stepped again after the reversal): it stays told, so it isn't told twice.
        news.records(&forged(), Some(B), false, secs(t, 10));
        assert_eq!(later(&mut news, secs(t, 10)), NONE);
    }

    /// A join is told here only when it lost its effect; so is a leave of a member this machine never knew (a joiner's
    /// replayed past, @engine-architect's condition 1).
    #[test]
    fn a_join_or_leave_is_told_here_only_when_it_lost_its_effect() {
        let t = Instant::now();
        let joined = |undone| AgreeEvent::Joined { member: C, at: Frame(7), undone, by: ME, full: false };
        let left = |undone| AgreeEvent::Left { member: C, at: Frame(7), undone };
        let mut news = News::default();
        news.events(&[joined(false), left(false)], Some(ME), t);
        assert_eq!(later(&mut news, t), NONE);
        news.events(&[joined(true)], Some(ME), t);
        assert_eq!(later(&mut news, t), vec![join_undone(C)]);
        news.events(&[left(true)], Some(ME), t);
        assert_eq!(later(&mut news, t), vec![leave_undone(C)]);
        // On the member's own machine, nothing: its own membership is A7's.
        let mut news = News::default();
        news.events(&[joined(true), left(true)], Some(C), t);
        assert_eq!(later(&mut news, t), NONE);
    }

    /// (M3 A8, 1i) A member back from a new game is told once, and its return undone too, unless that comes before it was
    /// told.
    #[test]
    fn a_member_s_return_is_told_once_and_so_is_its_undoing() {
        let t = Instant::now();
        let back = |undone| AgreeEvent::Returned { member: C, at: Frame(7), by: B, undone };
        let mut news = News::default();
        news.events(&[back(false)], Some(ME), t);
        assert_eq!(later(&mut news, t), vec![returned(C)]);
        news.events(&[back(true)], Some(ME), secs(t, 5));
        assert_eq!(later(&mut news, secs(t, 5)), vec![return_undone(C)]);
        let mut news = News::default();
        news.events(&[back(false), back(true)], Some(ME), t);
        assert_eq!(later(&mut news, t), NONE);
        assert_eq!(returned(C), format!("{} is back in the session.", named(C)));
    }

    /// (M2 F6; S1's S-leave) Another member's leave is told from the fold's `Left`, once, after it settles or two
    /// seconds: only for a member this machine knew, never to the leaver itself, not again when the link goes down
    /// later, and again only after the member is back in.
    #[test]
    fn a_known_member_s_leave_is_told_once_when_it_settles() {
        let t = Instant::now();
        let left = |undone| AgreeEvent::Left { member: C, at: Frame(7), undone };
        let mut news = News::default();
        news.know([ME, B, C]);
        news.events(&[left(false)], Some(ME), t);
        assert_eq!(news.take_due(Some(Frame(7)), t), NONE, "frame 7 not settled yet");
        assert_eq!(news.take_due(Some(Frame(8)), t), vec![crate::leave::left(C)], "settled: told");
        news.events(&[left(false)], Some(ME), secs(t, 1));
        assert_eq!(later(&mut news, secs(t, 1)), NONE, "told once");
        assert!(!news.tell_left_now(C), "told: the link flow says nothing more");
        // Back in, then gone again: news again.
        news.events(
            &[AgreeEvent::Joined { member: C, at: Frame(20), undone: false, by: ME, full: false }],
            Some(ME),
            t,
        );
        news.events(&[AgreeEvent::Left { member: C, at: Frame(30), undone: false }], Some(ME), t);
        assert_eq!(later(&mut news, t), vec![crate::leave::left(C)], "a second leave after a rejoin");
        // The leaver's own machine: its own leave is A7's and the quit's.
        let mut news = News::default();
        news.know([ME, B, C]);
        news.events(&[left(false)], Some(C), t);
        assert_eq!(later(&mut news, t), NONE);
    }

    /// Either order, one line (@engine-architect's condition 2): the link flow told it first, so the fold's `Left`
    /// says nothing; or the fold's line is waiting when the link goes, and the link flow asks first.
    #[test]
    fn a_leave_the_link_flow_told_first_is_not_told_again() {
        let t = Instant::now();
        let mut news = News::default();
        news.know([ME, C]);
        news.left_told(C);
        news.events(&[AgreeEvent::Left { member: C, at: Frame(7), undone: false }], Some(ME), t);
        assert_eq!(later(&mut news, t), NONE);
        // A line waiting when the link flow tells it instead goes.
        let mut news = News::default();
        news.know([ME, C]);
        assert!(!news.tell_left_now(C), "nothing has happened to C");
        news.events(&[AgreeEvent::Left { member: C, at: Frame(7), undone: false }], Some(ME), t);
        assert!(news.tell_left_now(C) && !news.tell_left_now(C), "told at once, once");
        assert_eq!(later(&mut news, t), NONE);
        // Told so, and then undone: that is said.
        news.events(&[AgreeEvent::Left { member: C, at: Frame(7), undone: true }], Some(ME), t);
        assert_eq!(later(&mut news, t), vec![leave_undone(C)]);
    }

    /// A leave undone before it was told is never told; one undone after says the member is still here. A forged
    /// admin claim applies as its author's leave and keeps its own line, whichever comes first.
    #[test]
    fn an_undone_leave_and_a_forged_claim_s_leave_tell_their_own_lines() {
        let t = Instant::now();
        let left = |undone| AgreeEvent::Left { member: B, at: Frame(10), undone };
        let mut news = News::default();
        news.know([ME, B]);
        news.events(&[left(false)], Some(ME), t);
        news.events(&[left(true)], Some(ME), secs(t, 1));
        assert_eq!(news.take_due(None, secs(t, 9)), NONE, "undone while waiting");
        news.events(&[left(false)], Some(ME), t);
        assert_eq!(later(&mut news, t), vec![crate::leave::left(B)]);
        news.events(&[left(true)], Some(ME), secs(t, 3));
        assert_eq!(news.take_due(None, secs(t, 5)), vec![leave_undone(B)], "undone after: still here");
        for event_first in [true, false] {
            let mut news = News::default();
            news.know([ME, B, C]);
            if event_first {
                news.events(&[left(false)], Some(C), t);
                news.records(&forged(), Some(C), false, t);
            } else {
                news.records(&forged(), Some(C), false, t);
                news.events(&[left(false)], Some(C), t);
            }
            assert_eq!(
                later(&mut news, t),
                vec![removed_seen(B)],
                "the forgery's line only (event first {event_first})"
            );
        }
    }
}
