//! "Out of sync with player 1a2b" (M2 F2; @fable-reviewer's design note "frame signatures replace the vote", 4.1:
//! "shown to the two players concerned, and to admins for every pair"; @coordinator-opus's rulings C1-C4).
//!
//! - **The rule.** Every machine signs its state at each signature frame and compares the signatures it holds, pair
//!   by pair (pe-agree's `Sigs`, M2 F1). Every tick the simulation thread drains the signature events; once a second
//!   it reads the pair states here. Each machine shows only what it compared itself: no machine decides for the
//!   session, and two machines may see a pair differently for a while.
//! - **Who sees a pair:** its two members, and every admin (C1, C2: the admin role of this machine's own member in
//!   the agreed world). Others' pairs stay off a non-admin's line, notices, console and readout; pe-api gives them
//!   to admins only.
//! - **What players see** (C4): "out of sync", never roots or frame numbers. The status line's part, after the
//!   others-not-responding part, says which pairs are out of sync and for how long, live. The console and the
//!   in-world notices say when a pair goes out of sync and when it is back in step. Catching up (no digest matched for
//!   a few signature periods: one side lacks actions) is not a fault and stays quiet (note 4.1).
//! - **Somebody who dropped** has that line, and isn't also out of sync: nobody can act on it, and after a crash the pair
//!   would stand so for the rest of the session. The pair is told of again if they come back and it still differs.
//! - **Held:** "back in sync" waits until the pair has stayed in step for [`HOLD_FRAMES`], and a pair that goes out
//!   again inside the hold is not told again, so a member alternating a wrong and a corrected root can't flap notices.
//! - **Grouped:** pairs that share one member are one line ("Player 1a2b is out of sync with 6 players"); otherwise
//!   this machine's own pairs are one line, and others' pairs are named up to [`NAMED_MAX`], then counted.
//! - **What developers see** (C3, C4): the console says "desynced" with the frames and the first bytes of both
//!   roots, and the lag readout ([`crate::lag`]) gets one row per pair that isn't in step, plus a count of those
//!   that are.
//! - **Misbehaviour** (a member signed two roots for one frame and digest, note 2.3) goes to the console, folded per
//!   signer and reading, and to admins as a notice once per signer.
//! - **Nothing is refused or repaired here**: what follows a desync is F7's (note 4.3).

use std::collections::{BTreeMap, BTreeSet};

use pe_render::menu::Tone;
use pe_seams::{Frame, Hash, MemberKey, PairState, PairView, SigEvent};

use crate::leave::{capitalized, player};

/// The most pairs the readout lists one by one; past it, a count.
pub const ROWS_MAX: usize = 6;

/// The most players or pairs a status part or notice names one by one; past it, a count.
pub const NAMED_MAX: usize = 2;

/// "Back in sync" waits until the pair has stayed in step this many frames: two signature periods at the default
/// interval of 120 frames. A higher revision replaces a root, and an equal root puts the pair back in step, so a
/// member alternating a wrong and a corrected root would otherwise flip its pairs at each reading.
pub const HOLD_FRAMES: u64 = 240;

/// The readout lists a pair as catching up once it has read so for this long, and as in step again once that has lasted
/// [`STEP_ROW_S`]: after a fault the two alternate for a few seconds, and the row would come and go.
const CATCHING_ROW_S: f64 = 2.0;
/// See [`CATCHING_ROW_S`].
const STEP_ROW_S: f64 = 1.0;

/// What [`Desync::observe`] reads.
pub struct Reading<'a> {
    /// pe-agree's pair states (`Agreement::pair_states`), the lower key first.
    pub pairs: &'a [PairView],
    /// Events dropped since the start past pe-agree's bound (`Agreement::sig_events_dropped`).
    pub events_dropped: u64,
    /// This machine's member, if it has one yet.
    pub me: Option<MemberKey>,
    /// Whether this machine's member is an admin of the agreed world (C2).
    pub admin: bool,
    /// Who is said to have dropped or closed here (crate::leave).
    pub gone: &'a dyn Fn(MemberKey) -> bool,
    /// This machine's present frame: how long a pair has been out of sync.
    pub present: Frame,
    /// The world's rate: frames to seconds.
    pub rate_hz: u32,
}

/// What [`Desync::observe`] says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Said {
    /// The status line's part about pairs out of sync, or `None`.
    pub status: Option<String>,
    /// Lines for the console and the in-world notices.
    pub notices: Vec<String>,
    /// Lines for the console only: frames and roots ("desynced").
    pub console: Vec<String>,
    /// The lag readout's rows.
    pub rows: Vec<(String, Tone)>,
}

/// A pair shown as out of sync: since when (pe-agree's `since`, kept through a hold), and the frame this machine
/// first read it in step again, while the hold runs.
#[derive(Clone, Copy, Debug)]
struct Shown {
    from: Frame,
    back: Option<Frame>,
}

/// How the readout lists a pair that is in step or catching up: as catching up or not, and since when it has read otherwise.
#[derive(Clone, Copy, Debug)]
struct Listed {
    catching: bool,
    otherwise: Option<Frame>,
}

/// The pairs this machine shows as out of sync, and the misbehaviour it holds for the next reading.
#[derive(Clone, Debug, Default)]
pub struct Desync {
    shown: BTreeMap<Key, Shown>,
    dropped_seen: u64,
    /// Misbehaviour since the last reading, per signer: how many events, and the first.
    misbehaved: BTreeMap<MemberKey, (u64, SigEvent)>,
    /// The signers admins have been told of (once each).
    told: BTreeSet<MemberKey>,
    /// (F5 owed row 3, @engine-architect's ruling) Why this machine's own pairs go out of sync, when it knows: its
    /// history fetch failed with no member able to serve it (no keeper is any desync). Said with the notice that its
    /// pairs went out of sync, and dropped once they are back in step.
    reason: Option<String>,
    /// (S1, @fable-reviewer's condition 1) Late mismatches since the start (`SigEvent::Late { in_step: false }`): two
    /// members signed a frame differently below a newer frame they agree on. Nothing acts on one; each is said once on
    /// the console and counted ([`Desync::late_mismatches`]).
    late_mismatches: u64,
    /// Late mismatches not said yet: (a, b, frame).
    late_unsaid: Vec<(MemberKey, MemberKey, Frame)>,
    listed: BTreeMap<Key, Listed>,
}

/// Two members, the lower key first.
type Key = (MemberKey, MemberKey);

/// Who a status part or notice is about.
#[derive(Clone, Debug, PartialEq)]
enum Who {
    /// This machine's member with these.
    Me(Vec<MemberKey>),
    /// One member with these (this machine's member may be among them).
    Hub(MemberKey, Vec<MemberKey>),
    /// Two others.
    Pair(MemberKey, MemberKey),
    /// This many more pairs of others.
    More(usize),
}

impl Desync {
    /// Every tick: the signature events since the last tick (`Agreement::sig_events`), drained so that pe-agree's
    /// bound is never reached between readings. Pair changes are read again from the pair states; only misbehaviour
    /// is kept, folded per signer, so this holds at most one entry per member, and late mismatches, counted and kept
    /// until the next reading says them.
    pub fn note_events(&mut self, events: &[SigEvent]) {
        for e in events {
            if let SigEvent::Misbehaviour { signer, .. } = *e {
                self.misbehaved.entry(signer).or_insert((0, *e)).0 += 1;
            }
            if let SigEvent::Late { a, b, frame, in_step: false } = *e {
                self.late_mismatches += 1;
                self.late_unsaid.push((a, b, frame));
            }
        }
    }

    /// (S1) Late mismatches since the start ([`SigEvent::Late`] with `in_step: false`): a desync that converged, a
    /// wrong root recorded for a re-run frame, or nondeterminism. Should be 0.
    pub fn late_mismatches(&self) -> u64 {
        self.late_mismatches
    }

    /// Why this machine's own pairs are, or are about to be, out of sync, as [`Self::set_reason`] set it (tests).
    #[cfg(test)]
    pub(crate) fn reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }

    /// Why this machine's own pairs are, or are about to be, out of sync ([`Desync::reason`]): said with the next
    /// notice of its own pairs going out of sync.
    pub fn set_reason(&mut self, why: Option<String>) {
        self.reason = why;
    }

    /// The pairs out of sync now, and what changed since the last reading.
    pub fn observe(&mut self, r: &Reading) -> Said {
        let mut said = Said::default();
        let sees = |a: MemberKey, b: MemberKey| r.admin || r.me.is_some_and(|m| m == a || m == b);
        let rate = f64::from(r.rate_hz.max(1));
        let secs = |from: Frame, to: Frame| to.0.saturating_sub(from.0) as f64 / rate;
        for (a, b, frame) in std::mem::take(&mut self.late_unsaid) {
            said.console.push(format!(
                "desync: {} and {} signed frame {} differently, below a later frame they agree on (counted; nothing \
                 to repair)",
                player(a),
                player(b),
                frame.0
            ));
        }
        for (signer, (n, e)) in std::mem::take(&mut self.misbehaved) {
            if let SigEvent::Misbehaviour { frame, digest, revision, roots, .. } = e {
                let again = if n > 1 { format!(" ({n} times since the last reading)") } else { String::new() };
                said.console.push(format!(
                    "desync: {} signed two roots for frame {} (digest {}, revision {revision}): {} and {}{again}",
                    player(signer),
                    frame.0,
                    short(digest),
                    short(roots[0]),
                    short(roots[1]),
                ));
            }
            if r.admin && self.told.insert(signer) {
                said.notices.push(misbehaved(signer));
            }
        }
        if r.events_dropped > self.dropped_seen {
            said.console.push(format!(
                "desync: {} signature events dropped past pe-agree's bound; pair states read again",
                r.events_dropped - self.dropped_seen
            ));
            self.dropped_seen = r.events_dropped;
        }
        let visible: Vec<&PairView> =
            r.pairs.iter().filter(|p| sees(p.a, p.b) && !(r.gone)(p.a) && !(r.gone)(p.b)).collect();
        // A pair that went away (a member left or dropped) or that this machine no longer sees comes down without a line.
        self.shown.retain(|k, _| visible.iter().any(|p| (p.a, p.b) == *k));
        let mut went_out: Vec<(Key, f64)> = Vec::new();
        let mut came_back: Vec<(Key, f64)> = Vec::new();
        for p in &visible {
            let (a, b) = (p.a, p.b);
            match (p.state, self.shown.get_mut(&(a, b))) {
                (PairState::Desynced { since, roots, last_in_step }, None) => {
                    self.shown.insert((a, b), Shown { from: since, back: None });
                    went_out.push(((a, b), secs(since, r.present)));
                    said.console.push(desynced_line(a, b, since, roots, last_in_step));
                }
                (PairState::Desynced { since, roots, last_in_step }, Some(s)) => match s.back {
                    // Out again after a hold that never finished (the pair went to catching up instead of staying
                    // in step): a new episode, told, and timed from its own `since`.
                    Some(back) if r.present.0.saturating_sub(back.0) >= HOLD_FRAMES => {
                        *s = Shown { from: since, back: None };
                        went_out.push(((a, b), secs(since, r.present)));
                        said.console.push(desynced_line(a, b, since, roots, last_in_step));
                    }
                    // Out again inside the hold: the same episode, not told again.
                    Some(_) => {
                        s.back = None;
                        said.console.push(format!(
                            "desync: {} and {} desynced again at frame {} (roots {} and {}), inside the hold",
                            player(a),
                            player(b),
                            since.0,
                            short(roots[0]),
                            short(roots[1]),
                        ));
                    }
                    None => {}
                },
                (PairState::InStep { at }, Some(s)) => match s.back {
                    None => {
                        s.back = Some(r.present);
                        said.console.push(format!(
                            "desync: {} and {} in step again at frame {}",
                            player(a),
                            player(b),
                            at.0
                        ));
                    }
                    Some(back) if r.present.0.saturating_sub(back.0) >= HOLD_FRAMES => {
                        came_back.push(((a, b), secs(s.from, back)));
                    }
                    Some(_) => {}
                },
                _ => {}
            }
        }
        for (k, _) in &came_back {
            self.shown.remove(k);
        }
        for (who, _) in subjects(r.me, &went_out) {
            let line = out_line(r.me, &who);
            said.notices.push(match (&who, &self.reason) {
                (Who::Me(_), Some(why)) => format!("{} {}", line, capitalized(why.clone()) + "."),
                _ => line,
            });
        }
        // Back in step with everyone it compares against: the reason no longer holds.
        if r.me.is_some_and(|me| !self.shown.keys().any(|(a, b)| *a == me || *b == me)) && !came_back.is_empty() {
            self.reason = None;
        }
        for (who, s) in subjects(r.me, &came_back) {
            said.notices.push(back_line(r.me, &who, s));
        }
        let live: Vec<(Key, f64)> =
            (self.shown.iter()).filter(|(_, s)| s.back.is_none()).map(|(k, s)| (*k, secs(s.from, r.present))).collect();
        said.status = status(r.me, &live);
        said.rows = rows(&self.list(&visible, r.present, rate));
        said
    }

    /// The pairs as the readout lists them: one that goes back and forth between in step and catching up stays as it was
    /// listed until the other has lasted ([`CATCHING_ROW_S`]).
    fn list(&mut self, visible: &[&PairView], present: Frame, rate: f64) -> Vec<(PairView, bool)> {
        let mut listed = BTreeMap::new();
        let pairs = visible.iter().map(|p| {
            let reads = match p.state {
                PairState::InStep { .. } => false,
                PairState::CatchingUp { .. } => true,
                // Listed as they are, and what follows is, too.
                _ => return (**p, false),
            };
            let mut l = self.listed.get(&(p.a, p.b)).copied().unwrap_or(Listed { catching: reads, otherwise: None });
            if reads == l.catching {
                l.otherwise = None;
            } else {
                let since = *l.otherwise.get_or_insert(present);
                let lasts = if reads { CATCHING_ROW_S } else { STEP_ROW_S };
                if present.0.saturating_sub(since.0) as f64 >= lasts * rate {
                    l = Listed { catching: reads, otherwise: None };
                }
            }
            listed.insert((p.a, p.b), l);
            (**p, l.catching)
        });
        let pairs = pairs.collect();
        self.listed = listed;
        pairs
    }
}

/// The status line's part about the pairs out of sync (each with seconds since), or `None` when there are none:
/// grouped as [`subjects`] says, joined by " · ".
pub fn status(me: Option<MemberKey>, out: &[(Key, f64)]) -> Option<String> {
    let parts: Vec<String> = (subjects(me, out).iter())
        .map(|(who, s)| {
            let s = whole(*s);
            match who {
                Who::Me(with) => format!("Out of sync with {} ({s} s)", partners(me, with)),
                Who::Hub(m, with) => {
                    format!("{} is out of sync with {} ({s} s)", capitalized(player(*m)), partners(me, with))
                }
                Who::Pair(a, b) => format!("{} and {} are out of sync ({s} s)", capitalized(player(*a)), player(*b)),
                Who::More(n) => format!("{n} more {} out of sync ({s} s)", if *n == 1 { "pair" } else { "pairs" }),
            }
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// Who `pairs` are about, as `me` sees them, each with the largest value of its pairs. Two or more pairs that share
/// one member are one [`Who::Hub`] (or [`Who::Me`], when it is `me`). Otherwise `me`'s pairs are one [`Who::Me`], and
/// others' pairs are named up to [`NAMED_MAX`], then counted.
fn subjects(me: Option<MemberKey>, pairs: &[(Key, f64)]) -> Vec<(Who, f64)> {
    let longest = |ps: &[(Key, f64)]| ps.iter().map(|(_, s)| *s).fold(0.0, f64::max);
    let other = |(a, b): Key, m: MemberKey| if a == m { b } else { a };
    let Some(&((a, b), _)) = pairs.first() else {
        return Vec::new();
    };
    if pairs.len() >= 2
        && let Some(m) = [a, b].into_iter().find(|m| pairs.iter().all(|((x, y), _)| x == m || y == m))
    {
        let with: Vec<MemberKey> = pairs.iter().map(|(k, _)| other(*k, m)).collect();
        let who = if me == Some(m) { Who::Me(with) } else { Who::Hub(m, with) };
        return vec![(who, longest(pairs))];
    }
    let (mine, others): (Vec<_>, Vec<_>) =
        pairs.iter().copied().partition(|((x, y), _)| me == Some(*x) || me == Some(*y));
    let mut v = Vec::new();
    if let Some(m) = me
        && !mine.is_empty()
    {
        v.push((Who::Me(mine.iter().map(|(k, _)| other(*k, m)).collect()), longest(&mine)));
    }
    for &((x, y), s) in others.iter().take(NAMED_MAX) {
        v.push((Who::Pair(x, y), s));
    }
    if others.len() > NAMED_MAX {
        v.push((Who::More(others.len() - NAMED_MAX), longest(&others[NAMED_MAX..])));
    }
    v
}

/// "player 1a2b", "player 1a2b and player 3c4d", "6 players"; "you" first when `me` is among them ("you, player 1a2b
/// and player 3c4d", "you and 5 other players").
fn partners(me: Option<MemberKey>, with: &[MemberKey]) -> String {
    let you = me.is_some_and(|m| with.contains(&m));
    let rest: Vec<MemberKey> = with.iter().copied().filter(|k| Some(*k) != me).collect();
    let mut items: Vec<String> = Vec::new();
    if you {
        items.push("you".to_string());
    }
    if rest.len() > NAMED_MAX {
        items.push(format!("{} {}players", rest.len(), if you { "other " } else { "" }));
    } else {
        items.extend(rest.iter().map(|&k| player(k)));
    }
    list(&items)
}

/// The notice when `who` goes out of sync.
fn out_line(me: Option<MemberKey>, who: &Who) -> String {
    match who {
        Who::Me(with) => format!("Out of sync with {}: your worlds differ.", partners(me, with)),
        Who::Hub(m, with) => format!("{} is out of sync with {}.", capitalized(player(*m)), partners(me, with)),
        Who::Pair(a, b) => {
            format!("{} and {} are out of sync: their worlds differ.", capitalized(player(*a)), player(*b))
        }
        Who::More(n) => format!("{n} more {} out of sync.", if *n == 1 { "pair is" } else { "pairs are" }),
    }
}

/// The notice when `who` is back in step after `secs` out of sync.
fn back_line(me: Option<MemberKey>, who: &Who, secs: f64) -> String {
    let s = whole(secs);
    match who {
        Who::Me(with) => format!("Back in sync with {}, after {s} s.", partners(me, with)),
        Who::Hub(m, with) => {
            format!("{} is back in sync with {}, after {s} s.", capitalized(player(*m)), partners(me, with))
        }
        Who::Pair(a, b) => format!("{} and {} are back in sync, after {s} s.", capitalized(player(*a)), player(*b)),
        Who::More(n) => format!("{n} more {} back in sync.", if *n == 1 { "pair is" } else { "pairs are" }),
    }
}

/// The console's line when the pair `a`, `b` goes out of sync.
fn desynced_line(a: MemberKey, b: MemberKey, since: Frame, roots: [Hash; 2], last: Option<Frame>) -> String {
    format!(
        "desync: {} and {} desynced at frame {} (roots {} and {}), last in step {}",
        player(a),
        player(b),
        since.0,
        short(roots[0]),
        short(roots[1]),
        last.map_or("never".to_string(), |f| format!("at frame {}", f.0))
    )
}

/// The admins' notice when `signer` signed two roots for one frame.
pub fn misbehaved(signer: MemberKey) -> String {
    format!("{} signed two different worlds for one moment.", capitalized(player(signer)))
}

/// The lag readout's rows for the pairs this machine sees, in pair order: one per pair that isn't in step (catching
/// up in the colour of a delay, desynced in red), then how many are in step. At most [`ROWS_MAX`] pairs one by one. With each
/// pair that is in step or catching up, whether it is listed as catching up.
pub fn rows(visible: &[(PairView, bool)]) -> Vec<(String, Tone)> {
    let pair = |p: &PairView| format!("{}/{}", hex4(p.a), hex4(p.b));
    let mut rows = Vec::new();
    let mut in_step = 0;
    let mut listed = 0;
    let mut more = 0;
    let catching = |p: &PairView, last: Option<Frame>| {
        (format!("{} catching up, last in step {}", pair(p), last.map_or("never".into(), at)), Tone::Fair)
    };
    for (p, listed_catching) in visible {
        let row = match p.state {
            PairState::Unknown => continue,
            PairState::InStep { .. } | PairState::CatchingUp { .. } if !listed_catching => {
                in_step += 1;
                continue;
            }
            PairState::InStep { at } => catching(p, Some(at)),
            PairState::CatchingUp { last_in_step } => catching(p, last_in_step),
            PairState::Desynced { since, roots, .. } => {
                (format!("{} desynced at {} ({}/{}) !", pair(p), since.0, short(roots[0]), short(roots[1])), Tone::Bad)
            }
        };
        if listed < ROWS_MAX {
            rows.push(row);
            listed += 1;
        } else {
            more += 1;
        }
    }
    if more > 0 {
        rows.push((format!("{more} more not in step"), Tone::Fair));
    }
    if in_step > 0 {
        rows.push((format!("{in_step} {} in step", if in_step == 1 { "pair" } else { "pairs" }), Tone::Good));
    }
    rows
}

fn at(f: Frame) -> String {
    f.0.to_string()
}

/// "a", "a and b", "a, b and c".
fn list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// Whole seconds, floored, as the responding lines say them.
fn whole(secs: f64) -> u64 {
    secs.max(0.0).floor() as u64
}

/// The first two bytes of a hash, as four hex digits.
fn short(h: Hash) -> String {
    h.0[..2].iter().map(|b| format!("{b:02x}")).collect()
}

/// The first two bytes of a member's key, as four hex digits (the readout's narrow rows).
fn hex4(k: MemberKey) -> String {
    k.0[..2].iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: MemberKey = MemberKey([0x1a; 32]);
    const B: MemberKey = MemberKey([0x3c; 32]);
    const C: MemberKey = MemberKey([0x5e; 32]);

    fn h(n: u8) -> Hash {
        Hash([n; 32])
    }

    fn desynced(a: MemberKey, b: MemberKey, since: u64) -> PairView {
        PairView {
            a,
            b,
            state: PairState::Desynced {
                since: Frame(since),
                roots: [h(0x9f), h(0x07)],
                last_in_step: Some(Frame(2400)),
            },
        }
    }

    fn in_step(a: MemberKey, b: MemberKey, at: u64) -> PairView {
        PairView { a, b, state: PairState::InStep { at: Frame(at) } }
    }

    fn read(d: &mut Desync, pairs: &[PairView], me: MemberKey, admin: bool, present: u64) -> Said {
        read_without(d, pairs, me, admin, present, &[])
    }

    fn read_without(
        d: &mut Desync,
        pairs: &[PairView],
        me: MemberKey,
        admin: bool,
        present: u64,
        gone: &[MemberKey],
    ) -> Said {
        let gone = |k: MemberKey| gone.contains(&k);
        let present = Frame(present);
        d.observe(&Reading { pairs, events_dropped: 0, me: Some(me), admin, gone: &gone, present, rate_hz: 60 })
    }

    /// (@harness-eng, seed 711) B's game crashed while its last signed state differed from the others'. While B is said to
    /// have dropped, nobody reads that B is out of sync, admins neither, and it goes without a line. If B comes back and
    /// still differs, it is told.
    /// Red: "Out of sync with B" stood for the rest of the session, though everybody who played had the same world.
    #[test]
    fn somebody_who_dropped_is_not_out_of_sync() {
        let out = PairState::Desynced { since: Frame(600), roots: [h(1), h(2)], last_in_step: None };
        let pairs = [PairView { a: A, b: B, state: out }];
        for (me, admin) in [(A, false), (A, true), (C, true)] {
            let mut d = Desync::default();
            assert!(read(&mut d, &pairs, me, admin, 700).status.is_some());
            let said = read_without(&mut d, &pairs, me, admin, 760, &[B]);
            assert_eq!((said.status, said.notices.len()), (None, 0));
            assert!(read(&mut d, &pairs, me, admin, 820).status.is_some(), "back, and still different");
        }
    }

    fn misbehaviour(signer: MemberKey) -> SigEvent {
        SigEvent::Misbehaviour { signer, frame: Frame(2520), digest: h(1), revision: 0, roots: [h(2), h(3)] }
    }

    /// S1 (@fable-reviewer's condition 1, ruled by @coordinator-opus): two members signing a frame differently below a
    /// newer frame they agree on (`SigEvent::Late { in_step: false }`) is a desync that converged, or nondeterminism.
    /// Nothing acts on it, but it leaves a trace: one console line (and a count), no notice and no status. One in step
    /// says nothing.
    #[test]
    fn a_late_mismatch_leaves_one_console_line_and_no_notice() {
        let mut d = Desync::default();
        d.note_events(&[
            SigEvent::Late { a: A, b: B, frame: Frame(2400), in_step: false },
            SigEvent::Late { a: A, b: B, frame: Frame(2280), in_step: true },
        ]);
        let s = read(&mut d, &[in_step(A, B, 2520)], A, false, 2520);
        let lines: Vec<&String> = s.console.iter().filter(|l| l.contains("signed frame 2400 differently")).collect();
        assert_eq!(lines.len(), 1, "one line for the late mismatch: {:?}", s.console);
        assert!(lines[0].ends_with("(counted; nothing to repair)"), "the line reads whole: {:?}", lines[0]);
        assert!(!s.console.iter().any(|l| l.contains("frame 2280")), "a late match says nothing: {:?}", s.console);
        assert!(s.notices.is_empty() && s.status.is_none(), "no notice, no status: {s:?}");
        assert_eq!(d.late_mismatches(), 1, "only the mismatch is counted");
        let again = read(&mut d, &[in_step(A, B, 2640)], A, false, 2640);
        assert!(!again.console.iter().any(|l| l.contains("differently")), "said once: {:?}", again.console);
    }

    #[test]
    fn a_pair_of_mine_out_of_sync_is_told_once_shown_while_it_lasts_and_ends_after_the_hold() {
        let mut d = Desync::default();
        let s = read(&mut d, &[desynced(A, B, 2520)], A, false, 2520);
        assert_eq!(s.notices, vec!["Out of sync with player 3c3c3c3c: your worlds differ.".to_string()]);
        assert_eq!(s.status.as_deref(), Some("Out of sync with player 3c3c3c3c (0 s)"));
        assert!(s.console[0].contains("desynced at frame 2520 (roots 9f9f and 0707), last in step at frame 2400"));
        // Still out: no new notice, the time grows.
        let s = read(&mut d, &[desynced(A, B, 2520)], A, false, 2520 + 40 * 60);
        assert!(s.notices.is_empty(), "{s:?}");
        assert_eq!(s.status.as_deref(), Some("Out of sync with player 3c3c3c3c (40 s)"));
        // A later frame matches with equal roots: the line comes down at once, the notice waits for the hold.
        let back = 2520 + 41 * 60;
        let s = read(&mut d, &[in_step(A, B, 2640)], A, false, back);
        assert!(s.notices.is_empty(), "{s:?}");
        assert!(s.console[0].contains("in step again at frame 2640"), "{s:?}");
        assert_eq!(s.status, None);
        let s = read(&mut d, &[in_step(A, B, 2760)], A, false, back + HOLD_FRAMES - 1);
        assert!(s.notices.is_empty(), "{s:?}");
        let s = read(&mut d, &[in_step(A, B, 2880)], A, false, back + HOLD_FRAMES);
        assert_eq!(s.notices, vec!["Back in sync with player 3c3c3c3c, after 41 s.".to_string()]);
        // Told once.
        let s = read(&mut d, &[in_step(A, B, 3000)], A, false, back + 2 * HOLD_FRAMES);
        assert!(s.notices.is_empty(), "{s:?}");
    }

    /// (F5 owed row 3) A reason this machine knows for its own pairs going out of sync (its history fetch found no
    /// keeper) is said with that notice, and dropped once they are back in sync.
    #[test]
    fn a_known_reason_is_said_with_my_out_of_sync_notice_until_i_am_back() {
        let mut d = Desync::default();
        d.set_reason(Some(crate::join::NO_HISTORY_KEEPER.to_string()));
        let s = read(&mut d, &[desynced(A, B, 2520)], A, false, 2520);
        let want = format!(
            "Out of sync with player 3c3c3c3c: your worlds differ. {}.",
            crate::leave::capitalized(crate::join::NO_HISTORY_KEEPER.to_string())
        );
        assert_eq!(s.notices, vec![want]);
        let back = 2520 + 60;
        let _ = read(&mut d, &[in_step(A, B, 2640)], A, false, back);
        let s = read(&mut d, &[in_step(A, B, 2880)], A, false, back + HOLD_FRAMES);
        assert_eq!(s.notices, vec!["Back in sync with player 3c3c3c3c, after 1 s.".to_string()]);
        let s = read(&mut d, &[desynced(A, B, 4000)], A, false, 4000);
        assert_eq!(
            s.notices,
            vec!["Out of sync with player 3c3c3c3c: your worlds differ.".to_string()],
            "no reason now"
        );
    }

    #[test]
    fn a_pair_flipping_each_reading_is_told_out_once_and_never_back() {
        // fable-reviewer's M3: a member alternating a wrong and a corrected root flips the pair at each reading.
        let mut d = Desync::default();
        let mut told = Vec::new();
        for i in 0..20u64 {
            let p = if i % 2 == 0 { desynced(A, B, 2520) } else { in_step(A, B, 2520 + 120 * i) };
            let s = read(&mut d, &[p], A, true, 2520 + 60 * i);
            told.extend(s.notices);
            // The status line stays live: it shows the pair while it is desynced, not while it is in step.
            assert_eq!(s.status.is_some(), i % 2 == 0, "reading {i}: {:?}", s.status);
        }
        assert_eq!(told, vec!["Out of sync with player 3c3c3c3c: your worlds differ.".to_string()]);
    }

    #[test]
    fn a_hold_that_never_finishes_does_not_swallow_the_next_desync() {
        // fable-reviewer's r2: out, in step (the hold starts), catching up past the hold, out again much later.
        let mut d = Desync::default();
        let catching = PairView { a: A, b: B, state: PairState::CatchingUp { last_in_step: Some(Frame(2640)) } };
        let s = read(&mut d, &[desynced(A, B, 2520)], A, false, 2520);
        assert_eq!(s.notices.len(), 1, "{s:?}");
        let back = 2700;
        assert!(read(&mut d, &[in_step(A, B, 2640)], A, false, back).notices.is_empty());
        let s = read(&mut d, &[catching], A, false, back + HOLD_FRAMES + 60);
        assert!(s.notices.is_empty() && s.status.is_none(), "{s:?}");
        let later = back + 60 * 60 * 60;
        let s = read(&mut d, &[desynced(A, B, later - 120)], A, false, later);
        assert_eq!(s.notices, vec!["Out of sync with player 3c3c3c3c: your worlds differ.".to_string()]);
        assert_eq!(s.status.as_deref(), Some("Out of sync with player 3c3c3c3c (2 s)"), "timed from the new since");
        // Inside a hold, a pair out again is still the same episode.
        let s = read(&mut d, &[in_step(A, B, later + 120)], A, false, later + 120);
        assert!(s.notices.is_empty(), "{s:?}");
        let s = read(&mut d, &[desynced(A, B, later + 240)], A, false, later + 240);
        assert!(s.notices.is_empty(), "{s:?}");
        assert_eq!(s.status.as_deref(), Some("Out of sync with player 3c3c3c3c (6 s)"), "the first since still counts");
    }

    #[test]
    fn player_lines_never_carry_roots_or_frames() {
        // C4: "out of sync" for players, no roots or frame numbers; "desynced" with both for the console.
        let mut d = Desync::default();
        let s = read(&mut d, &[desynced(A, B, 2520)], A, true, 2600);
        for line in s.notices.iter().chain(s.status.iter()) {
            assert!(!line.contains("2520") && !line.contains("9f9f") && !line.contains("desynced"), "{line}");
            assert!(line.to_lowercase().contains("out of sync"), "{line}");
        }
        assert!(s.console.iter().all(|l| l.contains("desynced")), "{:?}", s.console);
    }

    #[test]
    fn others_pairs_are_shown_to_admins_only() {
        // C1, C2: B and C out of sync, seen from A.
        let pairs = [in_step(A, B, 2400), desynced(B, C, 2520)];
        let mut guest = Desync::default();
        let s = read(&mut guest, &pairs, A, false, 2600);
        assert!(s.notices.is_empty() && s.console.is_empty() && s.status.is_none(), "{s:?}");
        assert_eq!(s.rows, vec![("1 pair in step".to_string(), Tone::Good)], "a guest's readout has only its pairs");
        let mut admin = Desync::default();
        let s = read(&mut admin, &pairs, A, true, 2600);
        assert_eq!(
            s.notices,
            vec!["Player 3c3c3c3c and player 5e5e5e5e are out of sync: their worlds differ.".to_string()]
        );
        assert_eq!(s.status.as_deref(), Some("Player 3c3c3c3c and player 5e5e5e5e are out of sync (1 s)"));
        assert_eq!(s.rows[0], ("3c3c/5e5e desynced at 2520 (9f9f/0707) !".to_string(), Tone::Bad));
    }

    #[test]
    fn mine_come_first_then_others_when_no_member_is_in_every_pair() {
        let d = MemberKey([0x7f; 32]);
        let out = [((A, B), 3.0), ((A, C), 10.0), ((B, d), 5.0)];
        assert_eq!(
            status(Some(A), &out).as_deref(),
            Some(
                [
                    "Out of sync with player 3c3c3c3c and player 5e5e5e5e (10 s)",
                    "Player 3c3c3c3c and player 7f7f7f7f are out of sync (5 s)",
                ]
                .join(" · ")
                .as_str()
            )
        );
    }

    #[test]
    fn one_diverged_player_among_eight_is_one_line_and_one_notice() {
        // fable-reviewer's M4: X is out of sync with all seven others; A, an admin, sees all seven pairs.
        let x = MemberKey([0x99; 32]);
        let others: Vec<MemberKey> = (1..=7u8).map(|n| MemberKey([n * 0x10; 32])).collect();
        let a = others[0];
        let pairs: Vec<PairView> = (others.iter()).map(|&o| desynced(o.min(x), o.max(x), 2520)).collect();
        let mut d = Desync::default();
        let s = read(&mut d, &pairs, a, true, 2520 + 12 * 60);
        assert_eq!(s.notices, vec!["Player 99999999 is out of sync with you and 6 other players.".to_string()]);
        assert_eq!(s.status.as_deref(), Some("Player 99999999 is out of sync with you and 6 other players (12 s)"));
        // X's own machine: one line about itself.
        let mut d = Desync::default();
        let s = read(&mut d, &pairs, x, false, 2520 + 12 * 60);
        assert_eq!(s.status.as_deref(), Some("Out of sync with 7 players (12 s)"));
        assert_eq!(s.notices, vec!["Out of sync with 7 players: your worlds differ.".to_string()]);
    }

    #[test]
    fn others_pairs_with_no_shared_member_are_named_up_to_two_then_counted() {
        let k = |n: u8| MemberKey([n; 32]);
        let out = [((k(1), k(2)), 3.0), ((k(3), k(4)), 4.0), ((k(5), k(6)), 9.0), ((k(7), k(8)), 2.0)];
        assert_eq!(
            status(Some(A), &out).as_deref(),
            Some(
                [
                    "Player 01010101 and player 02020202 are out of sync (3 s)",
                    "Player 03030303 and player 04040404 are out of sync (4 s)",
                    "2 more pairs out of sync (9 s)",
                ]
                .join(" · ")
                .as_str()
            )
        );
    }

    #[test]
    fn a_hub_with_me_and_two_others_lists_them_in_one_series() {
        // neon-reviewer's L2: "you, player 3c3c3c3c and player 5e5e5e5e", not "you and player … and player …".
        let x = MemberKey([0x99; 32]);
        let out = [((A, x), 3.0), ((B, x), 4.0), ((C, x), 5.0)];
        assert_eq!(
            status(Some(A), &out).as_deref(),
            Some("Player 99999999 is out of sync with you, player 3c3c3c3c and player 5e5e5e5e (5 s)")
        );
        assert_eq!(partners(Some(A), &[A]), "you");
        assert_eq!(partners(Some(A), &[A, B]), "you and player 3c3c3c3c");
        assert_eq!(partners(None, &[B, C]), "player 3c3c3c3c and player 5e5e5e5e");
    }

    #[test]
    fn catching_up_stays_off_the_line_and_the_notices() {
        // Note 4.1: one side lacks actions, not a fault; only the readout shows it.
        let mut d = Desync::default();
        let p = PairView { a: A, b: B, state: PairState::CatchingUp { last_in_step: Some(Frame(2400)) } };
        let s = read(&mut d, &[p], A, true, 2800);
        assert!(s.notices.is_empty() && s.status.is_none() && s.console.is_empty(), "{s:?}");
        assert_eq!(s.rows, vec![("1a1a/3c3c catching up, last in step 2400".to_string(), Tone::Fair)]);
    }

    /// After a one-way fault a pair went back and forth between the two six times in a second. The readout lists it as
    /// catching up once that has lasted 2 s, and as in step again once that has lasted 1 s. Red with the row of each
    /// reading's own state.
    #[test]
    fn a_pair_that_goes_back_and_forth_keeps_its_row() {
        let mut d = Desync::default();
        let catching = PairView { a: A, b: B, state: PairState::CatchingUp { last_in_step: Some(Frame(2400)) } };
        // In seconds: how the pair reads, and whether the readout lists it as catching up.
        let readings: [(u64, bool, bool); 14] = [
            (0, false, false),
            (1, true, false),
            (2, false, false),
            (3, true, false),
            (4, true, false),
            (5, true, true),
            (6, false, true),
            (7, true, true),
            (8, false, true),
            (9, false, false),
            (10, true, false),
            (11, false, false),
            (12, true, false),
            (13, false, false),
        ];
        for (s, reads, lists) in readings {
            let p = if reads { catching } else { in_step(A, B, 2400) };
            let rows = read(&mut d, &[p], A, true, 2400 + 60 * s).rows;
            let row = if lists {
                ("1a1a/3c3c catching up, last in step 2400".to_string(), Tone::Fair)
            } else {
                ("1 pair in step".to_string(), Tone::Good)
            };
            assert_eq!(rows, vec![row], "after {s} s");
        }
        // Out of sync shows at once, and so does what follows.
        assert_eq!(read(&mut d, &[desynced(A, B, 3300)], A, true, 3300).rows[0].1, Tone::Bad);
        assert_eq!(read(&mut d, &[catching], A, true, 3360).rows[0].1, Tone::Fair);
    }

    #[test]
    fn a_pair_that_goes_away_comes_down_without_a_back_in_sync() {
        // A member left: its pairs are dropped (Sigs::retain_by, once its last signature leaves the window), and nothing
        // claims they matched.
        let mut d = Desync::default();
        read(&mut d, &[desynced(A, B, 2520)], A, false, 2600);
        let s = read(&mut d, &[], A, false, 2700);
        assert!(s.notices.is_empty() && s.status.is_none(), "{s:?}");
        // Back later, desynced again: a new episode, told.
        let s = read(&mut d, &[desynced(A, B, 2760)], A, false, 2800);
        assert_eq!(s.notices.len(), 1, "{s:?}");
    }

    #[test]
    fn misbehaviour_is_folded_per_signer_and_told_to_admins_once() {
        // fable-reviewer's M2: a member may sign 4 times a second for good.
        for admin in [false, true] {
            let mut d = Desync::default();
            let mut notices = Vec::new();
            for reading in 0..3u64 {
                for _ in 0..4 {
                    d.note_events(&[misbehaviour(B)]);
                }
                let s = read(&mut d, &[], A, admin, 2600 + 60 * reading);
                assert_eq!(s.console.len(), 1, "{s:?}");
                assert!(s.console[0].contains("player 3c3c3c3c signed two roots for frame 2520"), "{s:?}");
                assert!(s.console[0].ends_with("(4 times since the last reading)"), "{s:?}");
                notices.extend(s.notices);
            }
            let told = vec!["Player 3c3c3c3c signed two different worlds for one moment.".to_string()];
            assert_eq!(notices, if admin { told } else { Vec::new() });
        }
    }

    #[test]
    fn events_drained_each_tick_keep_one_entry_per_signer() {
        // fable-reviewer's M5: the per-tick drain holds at most one entry per member, whatever the burst.
        let mut d = Desync::default();
        for _ in 0..5000 {
            d.note_events(&[misbehaviour(B), misbehaviour(C), in_step_event()]);
        }
        assert_eq!(d.misbehaved.len(), 2);
        assert_eq!(d.misbehaved[&B].0, 5000);
    }

    fn in_step_event() -> SigEvent {
        SigEvent::Pair(in_step(A, B, 2520))
    }

    #[test]
    fn dropped_events_are_said_once_per_rise() {
        let mut d = Desync::default();
        let r = |n| Reading {
            pairs: &[],
            events_dropped: n,
            me: Some(A),
            admin: false,
            gone: &|_| false,
            present: Frame(0),
            rate_hz: 60,
        };
        assert_eq!(d.observe(&r(3)).console.len(), 1);
        assert!(d.observe(&r(3)).console.is_empty());
        assert!(d.observe(&r(5)).console[0].starts_with("desync: 2 signature events dropped"));
    }

    #[test]
    fn the_readout_lists_at_most_rows_max_pairs_then_a_count() {
        let keys: Vec<MemberKey> = (1..=5u8).map(|n| MemberKey([n; 32])).collect();
        let mut pairs = Vec::new();
        for (i, a) in keys.iter().enumerate() {
            for b in &keys[i + 1..] {
                pairs.push(desynced(*a, *b, 2520));
            }
        }
        let visible: Vec<(PairView, bool)> = pairs.iter().map(|p| (*p, false)).collect();
        let r = rows(&visible);
        assert_eq!(r.len(), ROWS_MAX + 1, "{r:?}");
        assert_eq!(r[ROWS_MAX], ("4 more not in step".to_string(), Tone::Fair));
    }
}
