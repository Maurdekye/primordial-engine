//! (Regions, step 4; divergence.md 4.5m) A player whose machine can't keep up goes on where the others are, in a domain of which nobody
//! has everything. This says what comes when; `Sim` does it, and there is no I/O here.
//!
//! 1. **They say that their part ends** with their last statement (entry 22), and go on computing and showing it. Nobody waits for
//!    them from then on. If something late changes a frame before that, they say so again with the statement's new number.
//! 2. **The whole domain is asked for,** as a newcomer does ([`crate::part_start`]), and a second world begins with it beside the
//!    running one. What is old in it around the player comes into that ([`crate::walking`]).
//! 3. **Once all near them is here,** the second world takes the place of the first, and they say that they go on (entry 23). That entry
//!    comes last, so nothing has begun if the fetching fails: it is tried again after [`REST`].
//! 4. **What nobody else had since their end** goes in from their own old world, as it was at that end and not a step later: so they
//!    can't have gained any time there. That is an answer of theirs like anybody's, by thing ([`pe_seams::Places::own_behind`]), and it goes in as soon as
//!    they are in the second world, before they are anywhere in it. The others hear of it with the next round ([`crate::exchange`]).
//!
//! **Whoever is left alone meanwhile, or with nobody who is ahead** ([`AHEAD`]), goes on with the world they have. Where others were since
//! their end it isn't the newest: that is asked for first, and only then do they say that they go on. From their end on time stood
//! still in what was theirs alone, in their own running world too.
//!
//! **Nobody waits for somebody for good** ([`ENDS`]): whoever is that far behind and doesn't catch up says that their part ends even while
//! something else keeps them from going over. That comes once it is done.
//!
//! **It doesn't go on for good** ([`Goes`], `102-no-wait-without-a-limit.md`, 2d): after [`OVER`] in all, however many tries that was, their version is saved and they come in anew as a newcomer. Time stands still around
//! them until then. While they only wait for somebody else's return ([`Leap::lacks`]) that doesn't count, for up to [`crate::clocks::WHOLE`]. Once they are in the second world what isn't known yet of their own places is waited for no longer than [`KNOWS`], and until their version is saved.
//!
//! **The same way helps against an action from before a world began** that comes late ([`pe_seams::Replica::lacks_from_before`]): the
//! world can't take it in, so a later one is begun beside it. Whoever hasn't been anywhere yet, since they are only joining, has nothing
//! to end and nothing of their own: for them the new world just takes the old one's place.
//!
//! **And for somebody whose own world is known to be wrong** ([`Leap::lost`]), since something in it couldn't be stepped again in time. They
//! state nothing from there on, and as long as that lasts nothing settles for anybody. So it's tried until it works, with everybody who is there
//! and whether they are ahead or not.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

use pe_seams::holding::HeldBack;
use pe_seams::statement::Ends;
use pe_seams::{Frame, GoesOn, HostTime, MemberKey};

use crate::part_start::Starting;

/// How long the cells near the player may take before it is given up for now, and how long until it is tried again.
pub const FETCH: Duration = Duration::from_secs(60);
pub const REST: Duration = Duration::from_secs(30);
/// How long the second world may lag behind the present once all is there: whoever can't step it up to that either goes on from where it
/// is, which is later than where they are.
pub const LAGS: Duration = Duration::from_secs(5);
/// How long it waits after a second world that turned out wrong, before the next start is asked for: not after the first one, then so long, and twice as long
/// each time, up to the most. Without it somebody whose starts all lack the same action asked for three of them each second for ten minutes, 1.4 GB (the long game
/// on a slow machine, `long31`).
pub const VAIN: Duration = Duration::from_secs(2);
pub const VAIN_MOST: Duration = Duration::from_secs(60);
/// For so long a newcomer whose starts all lack something is waited for, until the others have all that each of them did. Then their part ends, and the others go on without them ([`Leap::has_a_part`]).
pub const LACKS: Duration = Duration::from_secs(5);
/// The log says that no more often than this.
pub const VAIN_SAID: Duration = Duration::from_secs(60);
/// How far behind somebody says that their part ends, whatever keeps them from going over just now, unless they are catching up: over
/// the time they are looked at for, they make up a quarter of it.
pub const ENDS: Duration = Duration::from_secs(15);
pub const LOOKED_AT: Duration = Duration::from_secs(5);
/// How far ahead another world has to be for it to be worth going over.
pub const AHEAD: Duration = Duration::from_secs(5);
/// How long nobody has to be there or ahead before the player goes on by themselves, and how long what others changed may take then.
pub const ALONE: Duration = Duration::from_secs(5);
pub const WHOLE: Duration = Duration::from_secs(60);
/// After how many failures those who were ahead don't count as ahead any more, and for how long: else somebody who is ahead and gives
/// nothing would keep the player from ever going on.
pub const TRIES: u32 = 2;
pub const GAVE_NOTHING: Duration = Duration::from_secs(300);

/// How long going over may take in all, over every try. Not with it, up to [`crate::clocks::WHOLE`]: the time in which nobody can give a whole world yet, since somebody's return isn't in ([`Leap::lacks`]).
pub const OVER: Duration = Duration::from_secs(300);
/// How long somebody waits in the world they have gone over to until it is known what is still their own there.
pub const KNOWS: Duration = Duration::from_secs(30);
/// How long somebody stays whose world is wrong and who can't go to anybody, since all the others are on their way somewhere else themselves.
pub const STUCK: Duration = Duration::from_secs(60);
/// What they read once that is over and their own world is saved.
pub const SAVED: &str = "What you had built by yourself is also saved in your own version under Domains.";
/// How much one tick counts at most.
const TICK: Duration = Duration::from_secs(15);

/// How much of what they have played a player who is too slow may throw away by going over, however little they are behind ([`throws_away`]).
pub const MAY_LOSE: Duration = Duration::from_secs(30);

/// How many frames somebody at `live` would throw away who goes over to the others for being `behind` by so many, if that is too much for it: `None` if it is worth it.
///
/// Their part ends where the others' statements fitted it last, and nobody puts that before what one of the others has settled (`settled`). While those stand, that may be long ago. In case 45 (`l45-892c`)
/// somebody let go for some seconds, and it cost them nearly seven minutes (@chunks-reviewer). It is worth it up to [`MAY_LOSE`], or as much as they are behind: so whoever really is too slow falls further behind
/// until they go over all the same. Not for whoever's world is wrong ([`Leap::lost`]): they have to.
pub fn throws_away(live: Frame, behind: u64, settled: impl IntoIterator<Item = Frame>, hz: u32) -> Option<u64> {
    let lost = live.0.saturating_sub(settled.into_iter().min()?.0);
    (lost > behind.max(MAY_LOSE.as_secs() * u64::from(hz))).then_some(lost)
}

/// For [`throws_away`], up to where each of the others has settled who `counts`: who is there and hasn't let go of their own part. `settled`: by their newest statements, `held`: what is held back of them.
///
/// With somebody who isn't one with this side yet, all since the two parted is thrown away: that is the first of theirs that is held back, or from when on they are heard again. Else whoever is apart from all
/// the others would go over as if there were nothing to lose, and that is just when machines are slowest (@chunks-reviewer). Whoever has only just come and hasn't settled anything since doesn't count, or a
/// newcomer would keep everybody who is slow from going over.
pub fn others_settled(
    settled: &[(MemberKey, Frame)],
    held: &[HeldBack],
    counts: &dyn Fn(&MemberKey) -> bool,
) -> Vec<Frame> {
    let is_apart = |k: &MemberKey| held.iter().any(|h| h.who == *k && h.again.is_some());
    let apart = held.iter().filter(|h| counts(&h.who)).filter_map(|h| {
        let again = h.again?;
        h.first.or(again)
    });
    let one = settled.iter().filter(|(k, f)| *f > Frame(0) && counts(k) && !is_apart(k)).map(|(_, f)| *f);
    one.chain(apart).collect()
}

/// How long a player has been on their way to another world, until something has settled after that.
#[derive(Clone, Copy, Debug, Default)]
pub struct Goes {
    ran: Duration,
    /// How long of that they only waited for somebody's return, which isn't in [`Self::ran`].
    waited: Duration,
    last: Option<HostTime>,
    /// The frame at which they were through.
    through: Option<Frame>,
}

impl Goes {
    /// `under_way`: whether they are now; `waits`: only because somebody's return isn't in yet; `at`: the running world's frame; `settled`: up to where all is settled for them.
    ///
    /// Nobody can do anything about such a wait, and whoever is sent away for it loses what they did (`l45-1243e`: 225 of the 300 s). It ends with the return, or after ten minutes with somebody who goes ([`crate::way_out`]). But
    /// should others be apart again and again, that would begin anew each time, so it is left out for no longer than one of them may take.
    pub fn tick(&mut self, under_way: bool, waits: bool, (at, settled): (Frame, Frame), now: HostTime) {
        let went =
            self.last.replace(now).map_or(Duration::ZERO, |t| Duration::from_secs_f64(now.secs_since(t).max(0.0)));
        if under_way {
            let counts = if waits && self.waited < crate::clocks::WHOLE { &mut self.waited } else { &mut self.ran };
            *counts += went.min(TICK);
            self.through = None;
        } else if self.ran + self.waited > Duration::ZERO && settled > *self.through.get_or_insert(at) {
            (self.ran, self.waited, self.through) = (Duration::ZERO, Duration::ZERO, None);
        }
    }

    pub fn is_over(&self) -> bool {
        self.ran >= OVER
    }
}

/// For how long settling waits for somebody who hasn't settled anything since they came in, or since they last went on: then their part ends, and the others go on. Added up, and only while they alone are waited for.
/// Of 227 who came into a game of case 45 or 46 and settled something, 212 had by then, and those who hadn't after a minute mostly never did. Nobody steps anything again for it but them, so it costs little if
/// somebody would have got there a little later (@engine-architect).
pub const FIRST: Duration = Duration::from_secs(30);
/// The same if they had gone over for it once and still haven't settled anything. No less:
/// They are behind by as long as that took and have to make it up first, so with less somebody slow would only go round and round (@chunks-reviewer).
pub const NEXT: Duration = Duration::from_secs(30);
/// For how long somebody counts as a newcomer after they came in ([`is_new`]).
pub const NEW: Duration = Duration::from_secs(300);
/// And for how long the others have to have been there before them: those who come in together at the beginning are no newcomers to each other.
pub const BEFORE: Duration = Duration::from_secs(60);
/// How often that is looked at.
const LOOKS: Duration = Duration::from_millis(500);

/// For how long the others have waited for this player alone, who has settled nothing since they came in.
///
/// [`ENDS`] goes by how far their world is behind the present. Somebody whose world was two seconds behind at most stepped the same frames again and again and never got to state one, so nothing settled for anybody for
/// 140 s (case 40, `h40-1024`).
#[derive(Clone, Copy, Debug, Default)]
pub struct Waited {
    ran: Duration,
    last: Option<HostTime>,
    /// They have gone over for it, and nothing has settled for them since.
    again: bool,
    /// The newest frame of theirs that has settled.
    had: Option<Frame>,
}

/// Whether whoever came in at the first of `since` is a newcomer to those who came in at the others. In case 45 (`l45-1107d`) one had settled a single frame and never another, and nobody settled anything until they left, two
/// minutes later (@world-chunks). Whoever has played for longer isn't sent over for a bad minute (@engine-architect).
pub fn is_new(since: Frame, others: impl IntoIterator<Item = Frame>, live: Frame, hz: u32) -> bool {
    let secs = |a: Frame, b: Frame| b.0.saturating_sub(a.0) / u64::from(hz.max(1));
    secs(since, live) < NEW.as_secs() && others.into_iter().all(|o| secs(o, since) >= BEFORE.as_secs())
}

impl Waited {
    /// Whether something of theirs has settled so that nobody waits for them: anything since `from`, when they came in or went on last. For a newcomer (`new`) only something new: so their minute begins anew with each
    /// frame that settles.
    pub fn has_settled(&mut self, from: Frame, settled: Option<Frame>, new: bool) -> bool {
        let last = settled.filter(|f| *f > from);
        let had = self.had;
        self.had = last.max(had);
        if new { last > had } else { last.is_some() }
    }

    /// Whether it is to be looked at now who is waited for.
    pub fn looks(&self, now: HostTime) -> bool {
        self.last.is_none_or(|at| now >= at.plus(LOOKS))
    }

    /// `settled`: something has, since they came in or went on last; `alone`: they alone are waited for. Whether it has been too long.
    pub fn is(&mut self, settled: bool, alone: bool, now: HostTime) -> bool {
        let went =
            self.last.replace(now).map_or(Duration::ZERO, |t| Duration::from_secs_f64(now.secs_since(t).max(0.0)));
        if settled {
            *self = Waited { had: self.had, last: self.last, ..Waited::default() };
            return false;
        }
        if alone {
            self.ran += went.min(TICK);
        }
        self.ran >= if self.again { NEXT } else { FIRST }
    }

    /// Their part ends for it.
    pub fn goes(&mut self) {
        *self = Waited { again: true, had: self.had, ..Waited::default() };
    }
}

/// To whom `me` goes as a newcomer after that. `others`: those who are there with a world, and whether they are on their way to another one themselves. If all of them are, whoever's world stays in any case doesn't go:
/// once the others have left there is nobody to go to, and they go on with theirs.
pub fn goes_to(table: &pe_seams::GovTable, me: MemberKey, others: &[(MemberKey, bool)]) -> Option<MemberKey> {
    let stay: Vec<MemberKey> = others.iter().filter(|(_, goes)| !goes).map(|(k, _)| *k).collect();
    if !stay.is_empty() {
        return crate::way_out::stays(table, stay.into_iter());
    }
    let all = others.iter().map(|(k, _)| *k);
    crate::way_out::stays(table, all.chain([me])).filter(|k| *k != me)
}

/// What there is to see on each tick.
#[derive(Clone, Copy, Debug, Default)]
pub struct Seen {
    /// The number of this player's newest statement.
    pub number: u64,
    /// The last frame of theirs that counts, as the second world has it, and as the running one has.
    pub last: Option<Frame>,
    pub last_here: Option<Frame>,
    /// Whether anybody is linked, and by how many frames the one who is furthest has stated more than the running world has.
    pub linked: bool,
    pub ahead: u64,
    /// Of the second world: an action is here that it can't take in any more, it has come to the present, and all near the place is here.
    pub lacks: bool,
    pub at_present: bool,
    pub ready: bool,
    /// Of the running world, while the player stays in it: nothing around them is missing or may be old.
    pub whole: bool,
    /// The running world's frame, and whether this player's part still counts as ended there.
    pub frame: Frame,
    pub ended: bool,
    /// Every action up to the frame at which they go on is here, and what is their own there is known
    /// ([`crate::walking::Walking::knows_own`]).
    pub knows_own: bool,
    /// Their own world, as it was before they went over, is saved as a version of their own.
    pub is_saved: bool,
    /// All of those whose world is taken have begun to go to another one first ([`goes_first`]).
    pub theirs_goes: bool,
    /// The newest frame at which all others have stated the same ([`pe_seams::statement::Stating::others_fit`]), looked at while [`Leap::lacks`].
    pub alike: Option<Frame>,
}

/// What is to be done now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Do {
    Wait,
    /// The second world is given up; what every part has is asked for again, after a while if that happened before ([`pause`]).
    Anew,
    /// The second world is given up for now.
    Rest,
    /// It takes the running one's place.
    GoOver,
    /// The same, and that is all.
    GoOverAndOn,
    /// Nobody is there or ahead: the running one stays, and the second one goes.
    Stay,
    /// The same, and that is all: nobody could say where this player's part ended, so it hasn't.
    StayAsBefore,
    /// The player goes on since this frame. What nobody else had goes in, and all of this is over.
    PutOwn(Frame),
    /// The player goes on since this frame in the world that they had all the time, and all of this is over.
    GoOn(Frame),
}

/// What is to be signed now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sign {
    Ends(u64),
    GoesOn,
}

/// What a start lacked: of which frame it was, since when, and from when on the next one may be asked for.
#[derive(Clone, Copy, Debug)]
struct Lacked {
    at: Frame,
    since: HostTime,
    next: HostTime,
}

#[derive(Debug)]
enum Phase {
    /// Something else has to be over first.
    Held,
    Starting(Box<Starting>),
    /// Since when, and since when all is there.
    Fetching {
        since: HostTime,
        ready: Option<HostTime>,
    },
    Resting {
        until: HostTime,
        /// The start before turned out to lack something. The next one is asked for already once the others have all that each of them did ([`Seen::alike`]).
        lacked: Option<Lacked>,
    },
    /// The player stays in the running world, and what others changed there is asked for. Since when.
    Staying(HostTime),
    /// The running world is the one to go on in; when that was said. `stays`: it is the one they always had.
    Over {
        said: Option<Frame>,
        stays: bool,
    },
}

#[derive(Debug)]
pub struct Leap {
    /// The running world's frame at the beginning.
    pub from: Frame,
    /// They aren't anywhere yet.
    joins: bool,
    unsure: bool,
    phase: Phase,
    /// The statement last named as the end, and the frame of that word.
    ends: Option<(u64, Frame)>,
    alone: Option<HostTime>,
    /// How often nothing came of the second world.
    failures: u32,
    /// How many second worlds in a row turned out wrong, and when the log said so last.
    vain: u32,
    vain_said: Option<HostTime>,
    /// Who was linked when that was looked at last.
    with: Option<BTreeSet<MemberKey>>,
    /// The player was told why things stand still around them.
    pub stands_still: bool,
    /// Since when they are in the second world.
    over: Option<HostTime>,
    /// The frame at which the second world begins, and what came along to go on from with the others.
    pub began: Option<(Frame, GoesOn)>,
    /// Their own world is wrong, so there is no staying in it while anybody is there: whose world is taken instead, whoever is ahead. `None`:
    /// they are too slow, and go to whoever is ahead.
    takes: Option<BTreeSet<MemberKey>>,
    /// The others waited for them alone, who had settled nothing since they came: their word says so.
    pub gives_up: bool,
    /// A start lacked something that its giver holds back until somebody's return is in ([`GoesOn::lacks`]).
    pub returns: bool,
    /// Since when that is known of the world that whoever joins is in.
    known: Option<HostTime>,
    /// Since when a start could be asked for ([`Self::waits_to_ask`]).
    asks_since: Option<HostTime>,
}

/// The last frame of `me`'s that counts, if their part has ended and that is known.
pub fn last_of(ends: &Ends, me: &MemberKey) -> Option<Frame> {
    ends.of(me).last().filter(|g| g.again.is_none()).map(|g| g.last)
}

/// The same once they have gone on at `on`.
pub fn last_before(ends: &Ends, me: &MemberKey, on: Frame) -> Option<Frame> {
    ends.of(me).iter().rev().find(|g| g.again == Some(on)).map(|g| g.last)
}

/// Whether all of `theirs`, whose world this player `me` is about to take, have begun to take another one first. Of two both find that alike: how
/// far somebody's part goes may be known later than that it ended, but whoever knows their own end sees each one before it.
pub fn goes_first(ended: &BTreeMap<MemberKey, Frame>, me: &MemberKey, theirs: &BTreeSet<MemberKey>) -> bool {
    let of = |m: &MemberKey| ended.get(m).map(|at| (*at, *m));
    let mine = of(me);
    !theirs.is_empty() && theirs.iter().all(|t| of(t).is_some_and(|t| mine.is_none_or(|m| t < m)))
}

/// How long at most a start isn't asked for since none of the others knows yet that this player's part ends. A frame is stated every 2 s and is there a second later, but whoever gives the world may be some
/// seconds behind the present themselves, and knows it only once they have come to that word.
const KNOWN: Duration = Duration::from_secs(10);

/// How long it waits before the next start is asked for, after `vain` second worlds in a row that turned out wrong.
pub fn pause(vain: u32) -> Duration {
    match vain.checked_sub(2) {
        None => Duration::ZERO,
        Some(n) => VAIN.saturating_mul(1 << n.min(16)).min(VAIN_MOST),
    }
}

impl Leap {
    /// `joins`: this player isn't anywhere yet. `unsure`: whether there may be players this one has no link to yet
    /// ([`crate::entering::Confirm`]).
    pub fn new(from: Frame, joins: bool, unsure: bool) -> Leap {
        let phase = Phase::Starting(Box::new(Starting::new(None, unsure).with_all()));
        Leap {
            from,
            joins,
            unsure,
            phase,
            ends: None,
            alone: None,
            failures: 0,
            vain: 0,
            vain_said: None,
            with: None,
            stands_still: false,
            over: None,
            began: None,
            takes: None,
            gives_up: false,
            returns: false,
            known: None,
            asks_since: None,
        }
    }

    /// Whether it is too early to ask for a start: none of those who could be asked has stated a frame yet from after this player's word that their part ends. `stated`: what each of them has stated last, without whoever states nothing any more. `is_known`: that end is known here already, and so by all.
    /// Whoever doesn't know it yet gives a world in which this player is still there, and it was thrown away as soon as it came to that word itself, 6 s later. One who knows it is enough, and is asked first ([`Starting::asks_first`]): nobody waits for the others (user, 2026-12-30). No longer than
    /// [`KNOWN`] either way.
    ///
    /// This player's own world mostly doesn't say when the others know it: it is behind, and gets to that frame long after they do.
    pub fn waits_to_ask(&mut self, stated: &[(MemberKey, Option<Frame>)], is_known: bool, now: HostTime) -> bool {
        if self.joins || is_known {
            return false;
        }
        let ends = self.ends.map(|(_, at)| at);
        let Phase::Starting(s) = &mut self.phase else { return false };
        let know = stated.iter().filter(|(_, f)| ends.is_some_and(|at| *f > Some(at))).map(|(m, _)| *m);
        let nobody = s.asks_first(know.collect());
        // Once somebody was asked it goes on, or their answer would be lost and nobody asked again (@chunks-reviewer).
        if !s.is_new() || stated.is_empty() {
            return false;
        }
        let since = *self.asks_since.get_or_insert(now);
        nobody && now < since.plus(KNOWN)
    }

    /// Their own world is wrong from some frame on, and they take that of one of these, who are there.
    pub fn lost(from: Frame, unsure: bool, theirs: BTreeSet<MemberKey>) -> Leap {
        Leap { takes: Some(theirs), ..Leap::new(from, false, unsure) }
    }

    pub fn is_lost(&self) -> bool {
        self.takes.is_some()
    }

    /// On their way because they are too slow, their own world turned out to be wrong too: there is no staying in it any more. Not for whoever only
    /// joins, nor once they have gone over.
    pub fn is_lost_too(&mut self, theirs: impl FnOnce() -> BTreeSet<MemberKey>) {
        if self.takes.is_none() && !self.joins && !matches!(self.phase, Phase::Held | Phase::Over { stays: false, .. })
        {
            self.takes = Some(theirs()).filter(|t| !t.is_empty());
        }
    }

    /// Whoever of them has begun to go to another world themselves isn't asked any more, as long as one of them stays: they may have one version
    /// or the other (@engine-architect).
    pub fn leave_out(&mut self, goes: impl Fn(&MemberKey) -> bool) {
        if let Some(t) = self.takes.as_mut().filter(|t| t.iter().any(|m| !goes(m))) {
            t.retain(|m| !goes(m));
        }
    }

    /// Whose world it is, if it isn't that of whoever is ahead.
    pub fn takes(&self) -> Option<&BTreeSet<MemberKey>> {
        self.takes.as_ref()
    }

    /// They only say that their part ends, until [`Self::free`].
    pub fn held(from: Frame, unsure: bool) -> Leap {
        Leap { phase: Phase::Held, ..Leap::new(from, false, unsure) }
    }

    pub fn is_held(&self) -> bool {
        matches!(self.phase, Phase::Held)
    }

    pub fn free(&mut self) {
        self.phase = Phase::Starting(Box::new(Starting::new(None, self.unsure).with_all()));
    }

    /// While what every part has is asked for.
    pub fn starting(&mut self) -> Option<&mut Starting> {
        match &mut self.phase {
            Phase::Starting(s) => Some(s),
            _ => None,
        }
    }

    /// The second world has begun.
    pub fn started(&mut self, now: HostTime) {
        self.asks_since = None;
        self.phase = Phase::Fetching { since: now, ready: None };
    }

    /// Who is linked now. If somebody came or went, what was in vain may not be any more: it is tried again at once.
    pub fn is_with(&mut self, up: BTreeSet<MemberKey>) {
        let same = self.with.as_ref().is_none_or(|was| *was == up);
        self.with = Some(up);
        if !same && std::mem::take(&mut self.vain) > 0 && matches!(self.phase, Phase::Resting { .. }) {
            self.free();
        }
    }

    /// (After [`Do::Anew`]) How long it waits now, if the log is to say so.
    pub fn says_vain(&mut self, now: HostTime) -> Option<Duration> {
        if self.vain_said.is_some_and(|t| now < t.plus(VAIN_SAID)) {
            return None;
        }
        self.vain_said = Some(now);
        Some(pause(self.vain))
    }

    /// Nobody could give what every part has.
    pub fn failed(&mut self, now: HostTime) {
        self.failures += 1;
        // Another kind of failure, with its own rest.
        self.vain = 0;
        self.phase = Phase::Resting { until: now.plus(REST), lacked: None };
    }

    /// Nobody who is ahead has given enough, however often they were asked.
    pub fn got_nothing(&self) -> bool {
        self.failures >= TRIES
    }

    /// Since when it waits for the others to have all that each of them did, as the last start lacked something.
    pub fn lacks(&self) -> Option<HostTime> {
        match self.phase {
            Phase::Resting { lacked, .. } => lacked.map(|l| l.since),
            _ => None,
        }
    }

    /// Whether somebody who joins has waited like that for so long that nobody is to wait for them any more ([`LACKS`]).
    pub fn is_waited_for(&self, now: HostTime) -> bool {
        self.joins && self.known.or(self.lacks()).is_some_and(|since| now >= since.plus(LACKS))
    }

    /// The start that the player is in lacks something already, by its giver's own word. While the return isn't in nobody may be able to confirm another one, so that takes half a minute, and the others don't
    /// wait for that either.
    pub fn began_lacking(&mut self, now: HostTime) {
        (self.returns, self.known) = (true, Some(now));
    }

    /// They are somewhere already, so there is a part of theirs that ends, and that they go on with once they are in the world of one of `theirs`.
    pub fn has_a_part(&mut self, theirs: BTreeSet<MemberKey>) {
        (self.joins, self.takes, self.gives_up) = (false, Some(theirs), true);
    }

    /// Whether cells are fetched for the second world.
    pub fn fetches(&self) -> bool {
        matches!(self.phase, Phase::Fetching { .. })
    }

    /// Whether the running world is the one to go on in, and what was this player's own isn't in it yet.
    pub fn is_over(&self) -> bool {
        matches!(self.phase, Phase::Over { .. })
    }

    /// Whether they have been in the second world for so long that what isn't known of their own is waited for only until their version is saved.
    pub fn waits_long(&self, now: HostTime) -> bool {
        self.over.is_some_and(|at| now >= at.plus(KNOWS))
    }

    /// The frame at which they go on, once that is said, if what was their own is still to go in.
    pub fn goes_on(&self) -> Option<Frame> {
        match self.phase {
            Phase::Over { said, stays: false } => said,
            _ => None,
        }
    }

    /// Whether the player stays in the running world and isn't through with it.
    pub fn stays(&self) -> bool {
        matches!(self.phase, Phase::Staying(_))
    }

    /// What is to be signed. Once their last frame is known, the others reckon with it, and another word would count for nothing.
    pub fn to_sign(&self, s: &Seen) -> Option<Sign> {
        match self.phase {
            _ if self.joins => None,
            Phase::Over { said: None, .. } => Some(Sign::GoesOn),
            Phase::Over { .. } => None,
            _ => (s.last.is_none() && s.last_here.is_none() && self.ends.is_none_or(|(n, _)| n != s.number))
                .then_some(Sign::Ends(s.number)),
        }
    }

    /// Agreement took it, at this stamp.
    pub fn signed(&mut self, what: Sign, at: Frame) {
        match (what, &mut self.phase) {
            (Sign::Ends(n), _) => self.ends = Some((n, at)),
            (Sign::GoesOn, Phase::Over { said, .. }) => *said = Some(at),
            _ => {}
        }
    }

    /// One tick, at `hz` frames a second.
    pub fn next(&mut self, s: &Seen, hz: u32, now: HostTime) -> Do {
        let long = self.waits_long(now);
        if let Phase::Over { said, stays } = &mut self.phase {
            return match *said {
                Some(at) if s.frame > at && !s.ended && *stays => Do::GoOn(at),
                // Whoever has begun one of their places before that has said so by then, but for somebody nobody hears.
                Some(at) if s.frame > at && !s.ended && (s.knows_own || long && s.is_saved) => Do::PutOwn(at),
                // It didn't count: their last frame wasn't known there, or is known otherwise by now.
                Some(at) if s.ended && s.frame.0 > at.0 + u64::from(hz) / 2 => {
                    *said = None;
                    Do::Wait
                }
                _ => Do::Wait,
            };
        }
        // Their word that their part ends didn't count, as so soon after they came or went on: it is said again until it does. Else nobody ever learned
        // how far their part goes, and all would wait for it (case 27).
        if self.ends.is_some_and(|(_, at)| !s.ended && s.last.is_none() && s.frame.0 > at.0 + u64::from(hz) / 2) {
            self.ends = None;
        }
        if let Phase::Staying(since) = self.phase {
            if s.whole || !s.linked || now >= since.plus(WHOLE) {
                self.phase = Phase::Over { said: None, stays: true };
            }
            return Do::Wait;
        }
        // A world that is here already is gone over to in any case.
        let there = matches!(self.phase, Phase::Fetching { ready: Some(_), .. });
        // Nobody takes a world that is about to go itself.
        let drops = self.is_lost() && s.theirs_goes;
        let worth = there || self.joins || self.is_lost() || s.ahead >= AHEAD.as_secs() * u64::from(hz);
        if s.linked && worth && !drops {
            self.alone = None;
        } else if self.joins {
            // Somebody who joins and finds nobody is another matter.
        } else if drops || now >= self.alone.get_or_insert(now).plus(ALONE) {
            // Whether they have come to their own word in the running world.
            let there = self.ends.is_none_or(|(_, at)| s.frame > at);
            if there && !s.ended {
                return Do::StayAsBefore;
            }
            if s.last_here.is_some() {
                self.phase = if s.linked { Phase::Staying(now) } else { Phase::Over { said: None, stays: true } };
                return Do::Stay;
            }
            if drops {
                // Until their word that their part ends has come to pass, so that they can take it back.
                return Do::Wait;
            }
        }
        if let Phase::Fetching { ready, .. } = &mut self.phase {
            *ready = if s.ready && s.last.is_some() { ready.or(Some(now)) } else { None };
        }
        match self.phase {
            Phase::Fetching { .. } if s.lacks => {
                self.vain = self.vain.saturating_add(1);
                let wait = pause(self.vain);
                // While somebody's return isn't in yet, what one of the others gives lacks what another one did, whoever gives it. So the next one is asked for once they are alike at a later frame, and not in vain
                // over and over (`l45-1195d`). If that never comes, as with a return that never gets in, it is tried all the same. Only then: where something merely came late its giver has it by now, and a slow
                // player may state a later frame only half a minute from now (@chunks-reviewer).
                if let Some((at, _)) = self.began.take().filter(|(_, heard)| heard.lacks) {
                    self.returns = true;
                    let lacked = Some(Lacked { at, since: now, next: now.plus(wait) });
                    self.phase = Phase::Resting { until: now.plus(VAIN_MOST), lacked };
                } else if wait.is_zero() {
                    self.free();
                } else {
                    self.phase = Phase::Resting { until: now.plus(wait), lacked: None };
                }
                Do::Anew
            }
            Phase::Fetching { .. } if self.joins && s.at_present => Do::GoOverAndOn,
            Phase::Fetching { ready: Some(ready), .. } if s.at_present || now >= ready.plus(LAGS) => {
                self.phase = Phase::Over { said: None, stays: false };
                self.over = Some(now);
                Do::GoOver
            }
            Phase::Fetching { since, .. } if now >= since.plus(FETCH) => {
                self.failed(now);
                Do::Rest
            }
            Phase::Resting { until, lacked }
                if now >= until || lacked.is_some_and(|l| now >= l.next && s.alike > Some(l.at)) =>
            {
                self.phase = Phase::Starting(Box::new(Starting::new(None, self.unsure).with_all()));
                Do::Wait
            }
            _ => Do::Wait,
        }
    }
}

/// How far behind the player was lately: whether they are catching up.
#[derive(Clone, Debug, Default)]
pub struct Lags(VecDeque<(HostTime, u64)>);

impl Lags {
    /// They are `lag` frames behind now.
    pub fn is(&mut self, lag: u64, now: HostTime) {
        // The game stood still: what was before that says nothing of how they go on.
        if self.0.back().is_some_and(|(t, _)| now >= t.plus(LOOKED_AT)) {
            self.0.clear();
        }
        if self.0.back().is_none_or(|(t, _)| now >= t.plus(LOOKED_AT / 10)) {
            self.0.push_back((now, lag));
        }
        while self.0.get(1).is_some_and(|(t, _)| now >= t.plus(LOOKED_AT)) {
            self.0.pop_front();
        }
    }

    /// Whether they are too far behind to wait for, and it doesn't get better, at `hz` frames a second.
    pub fn are_too_long(&self, hz: u32) -> bool {
        let (Some(&(t0, was)), Some(&(t1, lag))) = (self.0.front(), self.0.back()) else { return false };
        // For less than that nobody can say yet.
        let time = t1.secs_since(t0);
        time >= 0.9 * LOOKED_AT.as_secs_f64()
            && lag >= ENDS.as_secs() * u64::from(hz)
            && was.saturating_sub(lag) as f64 * 4.0 < time * f64::from(hz)
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::statement::Gap;

    use super::*;

    fn at(s: f64) -> HostTime {
        HostTime((s * 1e9) as i64)
    }

    /// Whoever goes over asks for a world as soon as one of the others has stated a frame from after the word that this player's part ends, and asks that one, or after ten seconds anybody. Whoever joins, or whose end is known already, asks at once. Red with it
    /// asked at once in any case (what came first was thrown away), with all of them waited for, and with whoever has the lowest key asked first.
    #[test]
    fn a_world_is_asked_for_once_one_of_the_others_knows_of_the_end() {
        use crate::part_start::Act;
        let (a, b, c) = (MemberKey([2; 32]), MemberKey([3; 32]), MemberKey([4; 32]));
        let new = |joins| Leap::new(Frame(2_600), joins, false);
        let waits = |l: &mut Leap, of: [Option<u64>; 3], known, t| {
            let of = [(a, of[0]), (b, of[1]), (c, of[2])].map(|(m, f)| (m, f.map(Frame)));
            l.waits_to_ask(&of, known, at(t))
        };
        let (before, after) = (Some(3_480), Some(3_600));
        let asks = |l: &mut Leap, t| l.starting().expect("it starts").next(&[a, b, c], at(t));
        let mut l = new(false);
        assert!(waits(&mut l, [before; 3], false, 1.0), "the word isn't said yet");
        l.signed(Sign::Ends(20), Frame(3_567));
        assert!(waits(&mut l, [before; 3], false, 1.1) && waits(&mut l, [None; 3], false, 1.2));
        assert!(waits(&mut l, [Some(3_567); 3], false, 1.9), "that frame is the one before the word counts");
        assert!(!waits(&mut l, [before; 3], true, 2.0), "it is known here");
        assert!(!l.waits_to_ask(&[], false, at(2.0)), "nobody is there who will ever state it");
        // One of them knows it: that one is asked, whatever the other two say.
        assert!(!waits(&mut l, [before, after, None], false, 2.5));
        assert_eq!(asks(&mut l, 2.6), Act::Ask(b));
        // Neither the end said again for a later frame, nor somebody who hasn't stated anything, holds it up any more. If that one doesn't answer, it is somebody else's turn, and again first of one who knows it.
        l.signed(Sign::Ends(21), Frame(3_700));
        assert!(!waits(&mut l, [after; 3], false, 2.7) && !waits(&mut l, [None, None, Some(3_720)], false, 2.8));
        assert_eq!(asks(&mut l, 7.0), Act::Ask(c));
        // The next one is waited for anew, by the end as it was said last, and no longer than ten seconds.
        l.started(at(12.0));
        l.free();
        assert!(waits(&mut l, [after; 3], false, 20.0));
        assert!(waits(&mut l, [after, None, None], false, 29.9) && !waits(&mut l, [after, None, None], false, 30.0));
        assert_eq!(asks(&mut l, 30.0), Act::Ask(a), "nobody knows it: whoever comes first");
        assert!(!waits(&mut new(true), [None; 3], false, 1.0), "somebody who joins has no part yet");
    }

    /// Half a minute in which they alone are waited for, however it is made up; what the others wait for besides doesn't count. The next time it is as long, and once something has settled it begins anew.
    /// A game that stood still for a minute says nothing.
    #[test]
    fn a_newcomer_is_waited_for_half_a_minute() {
        let mut w = Waited::default();
        // For so many seconds, or until it is over: after how many.
        let mut t = 0.0;
        let mut runs = |w: &mut Waited, settled: bool, alone: bool, secs: f64| {
            let from = t;
            while t < from + secs {
                t += 0.5;
                if w.is(settled, alone, at(t)) {
                    return Some(t - from);
                }
            }
            None
        };
        assert_eq!(runs(&mut w, false, true, 20.0), None);
        assert_eq!(runs(&mut w, false, false, 300.0), None, "somebody else is waited for as well");
        let after = runs(&mut w, false, true, 60.0).expect("over");
        assert!((9.0..=11.5).contains(&after), "{after}");
        w.goes();
        assert_eq!(runs(&mut w, false, false, 60.0), None, "while they are on their way");
        let after = runs(&mut w, false, true, 60.0).expect("over");
        assert!((29.0..=31.0).contains(&after), "{after}");
        w.goes();
        assert_eq!(runs(&mut w, true, false, 1.0), None);
        let after = runs(&mut w, false, true, 100.0).expect("over");
        assert!((29.0..=31.0).contains(&after), "{after}");
        let mut w = Waited::default();
        assert!(!w.is(false, true, at(0.0)) && !w.is(false, true, at(100.0)));
    }

    /// (`who_stands_at…`, @engine-architect, @chunks-reviewer) Three play, and one of them hasn't settled anything yet. They and another one differed for three frames, a frame of two seconds each. That is put right, and then nobody waits
    /// for them, since it only has to fit for a while yet. But if they state nothing more after some frames, or it goes on fitting and still nothing settles, their part ends all the same: after half a minute in which they
    /// alone are waited for. Red with no end to that while: whoever steps the same frames again and again stays for good, and nothing settles for anybody.
    #[test]
    fn whoever_fits_again_and_still_settles_nothing_goes_in_the_end() {
        use pe_agree::statements::{Statement, Statements};
        use pe_seams::statement::{Heard, Lack, Ranges, Stated, With};
        use pe_seams::{Hash, Signature};
        struct Everywhere;
        impl Ranges for Everywhere {
            fn has_all(&self, _: &MemberKey, _: &MemberKey, _: Frame, _: &Lack) -> bool {
                true
            }
        }
        const EVERY: u64 = 120;
        let all = [1u8, 2, 3].map(|n| MemberKey([n; 32]));
        let stated = |m: MemberKey, f: u64, odd: bool| {
            let short = |what: &str, odd: bool, a: &MemberKey, b: &MemberKey| {
                Hash::of("t", &[what.as_bytes(), &[u8::from(odd)], &a.0, &b.0, &f.to_le_bytes()].concat()).into()
            };
            let with = |o: &MemberKey| {
                let (lo, hi) = (m.min(*o), m.max(*o));
                With {
                    member: *o,
                    both: short("both", odd && *o == all[0], &lo, &hi),
                    left: short("left", false, &lo, &hi),
                    told: short("told", false, &m, o),
                    got: short("told", false, o, &m),
                    acts: short("acts", false, &lo, &hi),
                    since: Frame(0),
                }
            };
            Stated {
                frame: Frame(f),
                settled: Frame(0),
                from: Frame(0),
                actions: Hash::of("actions", &f.to_le_bytes()),
                common: short("common", false, &all[0], &all[0]),
                with: all.iter().filter(|o| **o != m).map(with).collect(),
                lacks: vec![],
                open: vec![],
                more: false,
                vouched: vec![],
                copies: vec![],
            }
        };
        // After how many seconds their part ends, if they state nothing from that frame on; and for how many of them they were waited for alone before.
        let goes = |last: u64| {
            let mut s = Statements::new(all[0], EVERY);
            let (mut w, mut waited) = (Waited::default(), 0.0);
            for half in 1..=1_200u64 {
                let secs = half as f64 / 2.0;
                if half.is_multiple_of(4) {
                    let n = half / 4;
                    let f = n * EVERY;
                    if n < last {
                        assert!(s.own(stated(all[0], f, false), Heard::default(), Frame(f)).is_some());
                    }
                    for m in [all[1], all[2]] {
                        let stated = stated(m, f, m == all[2] && (2..=4).contains(&n));
                        s.take(&Statement { signer: m, number: n, stated, sig: Signature([0; 64]) }, Frame(f));
                    }
                }
                // Something else holds everything up, so nothing is settled here.
                let (none, me) = (Default::default(), [all[0]].into());
                let counts = |_: Frame| all.to_vec();
                let alone = !s.fits_for_a_while(counts, &none, &Everywhere)
                    && s.fits_but_for(&me, counts, &Everywhere).is_some();
                waited += if alone { 0.5 } else { 0.0 };
                if w.is(false, alone, at(secs)) {
                    return Some((secs, waited));
                }
            }
            None
        };
        // They state three that fit and nothing more; and they state all of them.
        for last in [8, u64::MAX] {
            let (after, waited) = goes(last).expect("they stay for good");
            println!("{last}: after {after} s, waited for for {waited}");
            assert!((29.0..=31.0).contains(&waited) && (40.0..=55.0).contains(&after), "{last}: {after} {waited}");
        }
    }

    /// Of a newcomer only what settles anew counts, so one frame doesn't keep them there for good. Whoever has been there for five minutes stays once they have settled something, however long nothing settles then, and
    /// so do those who came in within a minute of each other. Red if one frame is enough for a newcomer, as it was; if whoever is none has to settle something new too; and if those who came in together are newcomers.
    #[test]
    fn one_frame_is_enough_only_for_whoever_isn_t_new() {
        let s = |s: u64| Frame(s * 60);
        let new = |since: u64, others: &[u64], live: u64| is_new(s(since), others.iter().map(|o| s(*o)), s(live), 60);
        assert!(new(700, &[0, 20, 40], 701) && new(700, &[0, 20, 40], 999), "a visitor");
        assert!(!new(700, &[0, 20, 40], 1_000), "they aren't any more");
        assert!(!new(40, &[0, 20], 90) && !new(0, &[20, 40], 90), "all came in together");
        assert!(!new(700, &[0, 690], 720), "nor beside somebody who has only just come too");
        let mut w = Waited::default();
        let mut has = |from: u64, settled: Option<u64>, new: bool| w.has_settled(s(from), settled.map(s), new);
        assert!(!has(100, None, true) && !has(100, Some(90), true), "nothing since they came");
        assert!(has(100, Some(104), true), "one frame");
        assert!(!has(100, Some(104), true), "and no other");
        assert!(has(100, Some(104), false), "that is enough for somebody else");
        assert!(has(100, Some(396), true));
        assert!(!has(1_000, Some(900), false) && has(1_000, Some(1_010), true) && !has(1_000, Some(1_010), true));
        // Neither the end of a minute nor of their part makes the same frame new again.
        let mut w = Waited::default();
        assert!(w.has_settled(s(0), Some(s(5)), true));
        w.is(true, false, at(6.0));
        assert!(!w.has_settled(s(0), Some(s(5)), true));
        w.goes();
        assert!(!w.has_settled(s(0), Some(s(5)), true));
    }

    /// 15 s behind, and it doesn't get better. Whoever stood still for 20 s and goes twice as fast then keeps their part, however
    /// far behind. Red with the way they are going left out, and with the first moment after the freeze compared with the last before it.
    #[test]
    fn whoever_is_catching_up_isn_t_too_slow() {
        // Whether they are at the end, going so fast from `lag` seconds behind on, for so many seconds.
        let is = |lag: f64, speed: f64, secs: f64| {
            let mut l = Lags::default();
            for n in 0..=(secs * 60.0) as u64 {
                let t = n as f64 / 60.0;
                l.is(((lag + t * (1.0 - speed)) * 60.0).max(0.0) as u64, at(t));
            }
            l.are_too_long(60)
        };
        assert!(is(14.5, 0.8, 6.0) && !is(13.0, 0.8, 6.0));
        assert!(is(16.0, 1.0, 5.0) && is(20.0, 1.2, 10.0));
        assert!(!is(20.0, 1.3, 10.0) && !is(60.0, 2.0, 10.0));
        assert!(!is(30.0, 0.5, 3.0), "nobody can say yet");
        // On time, then a freeze of 20 s, and from there on as fast as that.
        let after_a_freeze = |speed: f64| {
            let mut l = Lags::default();
            (0..60).for_each(|n| l.is(0, at(f64::from(n) / 10.0)));
            (0..100).map(|n| f64::from(n) / 10.0).any(|t| {
                l.is(((20.0 + t * (1.0 - speed)) * 60.0) as u64, at(26.0 + t));
                l.are_too_long(60)
            })
        };
        assert!(!after_a_freeze(2.0) && after_a_freeze(1.0));
    }

    /// While something else has to be over first they say that their part ends, and nothing is asked for.
    #[test]
    fn their_part_ends_before_they_can_go_over() {
        let mut l = Leap::held(Frame(900), false);
        let s = Seen {
            number: 7,
            linked: true,
            ahead: 900,
            frame: Frame(900),
            at_present: true,
            ready: true,
            ..Seen::default()
        };
        assert_eq!((l.next(&s, 60, at(0.0)), l.to_sign(&s)), (Do::Wait, Some(Sign::Ends(7))));
        l.signed(Sign::Ends(7), Frame(1_500));
        assert!(l.starting().is_none() && !l.fetches());
        assert_eq!((l.next(&s, 60, at(90.0)), l.to_sign(&s)), (Do::Wait, None));
        l.free();
        assert!(l.starting().is_some() && !l.is_held());
    }

    /// Their word that their part ends doesn't count, since they have only just come. They say it again until it does, and then no more. Red with it
    /// said once for each statement: they make none any more.
    #[test]
    fn that_their_part_ends_is_said_until_it_counts() {
        let mut l = Leap::lost(Frame(900), false, BTreeSet::from([MemberKey([1; 32])]));
        let mut s = Seen { number: 7, linked: true, frame: Frame(900), ..Seen::default() };
        let mut said = Vec::new();
        for f in 900..1_200 {
            s.frame = Frame(f);
            // It counts from the third one on.
            s.ended = said.len() > 2 && s.frame > said[2];
            assert_eq!(l.next(&s, 60, at((f - 900) as f64 / 60.0)), Do::Wait, "frame {f}");
            if let Some(what) = l.to_sign(&s) {
                assert_eq!(what, Sign::Ends(7));
                // An action is stamped a little ahead.
                l.signed(what, Frame(f + 6));
                said.push(Frame(f + 6));
            }
        }
        assert_eq!(said, [906, 943, 980].map(Frame));
    }

    /// Fetching, with their end said as statement 7 and known as frame 600.
    fn fetching() -> (Leap, Seen) {
        let mut l = Leap::new(Frame(900), false, false);
        let s = Seen { number: 7, linked: true, ahead: 600, frame: Frame(900), ended: true, ..Seen::default() };
        assert_eq!(l.to_sign(&s), Some(Sign::Ends(7)));
        l.signed(Sign::Ends(7), Frame(1_500));
        l.started(at(0.0));
        (l, Seen { last: Some(Frame(600)), at_present: true, ..s })
    }

    /// All in its order: the end, the second world, the word that they go on, and what was their own.
    #[test]
    fn a_slow_player_goes_on_where_the_others_are() {
        let (mut l, mut s) = fetching();
        assert_eq!((l.next(&s, 60, at(1.0)), l.to_sign(&s)), (Do::Wait, None));
        s.ready = true;
        assert_eq!(l.next(&s, 60, at(2.0)), Do::GoOver);
        s.frame = Frame(1_600);
        assert_eq!((l.next(&s, 60, at(2.1)), l.to_sign(&s)), (Do::Wait, Some(Sign::GoesOn)));
        l.signed(Sign::GoesOn, Frame(1_605));
        s.frame = Frame(1_605);
        assert_eq!((l.next(&s, 60, at(2.2)), l.to_sign(&s)), (Do::Wait, None));
        (s.frame, s.ended) = (Frame(1_700), false);
        assert_eq!((l.goes_on(), l.next(&s, 60, at(3.7))), (Some(Frame(1_605)), Do::Wait));
        assert_eq!(l.to_sign(&s), None, "it counts, but somebody may have begun one of their places before that");
        s.knows_own = true;
        assert_eq!(l.next(&s, 60, at(3.8)), Do::PutOwn(Frame(1_605)));
    }

    /// Nothing goes over before their last frame is known, or with something missing; and not before the second world is at the present,
    /// unless it doesn't get there.
    #[test]
    fn it_doesn_t_go_over_too_early() {
        #[allow(clippy::type_complexity)]
        let cases: [(&str, fn(&mut Seen)); 3] = [
            ("the end isn't known", |s| s.last = None),
            ("still behind", |s| s.at_present = false),
            ("not all is here", |s| s.ready = false),
        ];
        for (what, change) in cases {
            let (mut l, mut s) = fetching();
            s.ready = true;
            change(&mut s);
            assert_eq!(l.next(&s, 60, at(2.0)), Do::Wait, "{what}");
            let then = l.next(&s, 60, at(7.0));
            assert_eq!(then, if s.at_present { Do::Wait } else { Do::GoOver }, "{what}");
        }
    }

    /// The end is said again if the statement gets another number, until everybody has named the frame.
    #[test]
    fn the_end_is_said_again_until_it_is_known() {
        let (l, mut s) = fetching();
        s.number = 9;
        assert_eq!(l.to_sign(&s), None);
        s.last = None;
        assert_eq!(l.to_sign(&s), Some(Sign::Ends(9)));
        s.number = 7;
        assert_eq!(l.to_sign(&s), None);
    }

    /// An action from before the second world began: that world is made anew. What takes too long rests, and is tried again.
    #[test]
    fn what_can_t_go_on_begins_anew() {
        let (mut l, mut s) = fetching();
        (s.ready, s.lacks) = (true, true);
        assert_eq!(l.next(&s, 60, at(2.0)), Do::Anew);
        assert!(l.starting().is_some() && !l.fetches());
        let (mut l, s) = fetching();
        assert_eq!(l.next(&s, 60, at(59.0)), Do::Wait);
        assert_eq!(l.next(&s, 60, at(60.0)), Do::Rest);
        assert_eq!(l.next(&s, 60, at(89.0)), Do::Wait);
        assert!(l.starting().is_none());
        assert_eq!((l.next(&s, 60, at(90.0)), l.got_nothing()), (Do::Wait, false));
        assert!(l.starting().is_some());
        l.failed(at(95.0));
        assert!(l.got_nothing(), "twice");
    }

    /// (The long game on a slow machine, `long31`) Each start lacks the same action, so each second world turns out wrong at once. The first time the next one is asked for at once as ever, then it waits twice
    /// as long each time, up to a minute, and the log says so once a minute at most. It begins anew if somebody comes or goes, or if it failed for another reason. Red without the wait, with a wait that
    /// stays as long as it is whoever comes, and with every line said.
    #[test]
    fn whoever_goes_over_in_vain_waits_longer_each_time() {
        let tenths = |n: i64| HostTime(n * 100_000_000);
        let up = |n: u8| (1..=n).map(|k| MemberKey([k; 32])).collect::<BTreeSet<_>>();
        let (mut l, s) = fetching();
        // When one turned out wrong, and when that was said, in tenths of a second.
        let wrong = |l: &mut Leap, from: i64, to: i64| {
            let (mut at, mut said) = (Vec::new(), Vec::new());
            for n in from..to {
                let now = tenths(n);
                if l.starting().is_some() {
                    l.started(now);
                }
                if l.next(&Seen { lacks: l.fetches(), ..s }, 60, now) == Do::Anew {
                    at.push(n);
                    said.extend(l.says_vain(now).map(|wait| (n, wait.as_secs())));
                }
            }
            (at, said)
        };
        l.is_with(up(1));
        let (at, said) = wrong(&mut l, 0, 1_900);
        assert_eq!(at, [0, 1, 22, 63, 144, 305, 626, 1_227, 1_828]);
        assert_eq!(said, [(0, 0), (626, 60), (1_227, 60), (1_828, 60)]);
        l.is_with(up(1));
        assert!(l.starting().is_none(), "nobody came or went");
        l.is_with(up(2));
        assert_eq!(wrong(&mut l, 1_900, 1_930).0, [1_900, 1_901, 1_922], "somebody came");
        l.failed(tenths(1_930));
        l.is_with(up(1));
        assert!(l.starting().is_none(), "that rest is another one, and stays as it was");
        assert_eq!(wrong(&mut l, 1_931, 2_260).0, [2_231, 2_232, 2_253], "it counts anew after another failure");
    }

    /// (`l45-1195d`) As long as the others aren't alike at a frame after a start whose giver held something back, no other start is asked for, but for one each minute. Somebody who joins has a part that ends after five seconds of that.
    /// Red if it goes by the time alone: seven starts in the first minute, each with the whole domain. After a start that merely lacked something the next one is asked for at once, though the others are never alike
    /// (@chunks-reviewer): red if it waits for that too.
    #[test]
    fn whoever_lacks_something_waits_until_the_others_are_alike() {
        let mut l = Leap::new(Frame(900), true, false);
        let s = Seen { linked: true, frame: Frame(900), ..Seen::default() };
        let mut asked = Vec::new();
        for n in 0..1_300 {
            let now = HostTime(n * 100_000_000);
            if l.starting().is_some() {
                asked.push(n);
                l.started(now);
                l.began = Some((Frame(880), GoesOn { lacks: true, ..GoesOn::default() }));
            }
            assert_eq!(l.is_waited_for(now), n <= 700 && n - asked.last().expect("one") >= 50, "at {n}");
            let alike = Some(Frame(if n < 700 { 880 } else { 881 }));
            let is = l.next(&Seen { lacks: l.fetches() && n < 700, alike, ..s }, 60, now);
            assert_eq!(is == Do::Anew, asked.last() == Some(&n) && n < 700, "at {n}: {is:?}");
        }
        assert_eq!(asked, [0, 601, 701], "the first one, one after a minute, and one once they are alike");
        let mut l = Leap::new(Frame(900), true, false);
        l.started(at(0.0));
        l.began = Some((Frame(880), GoesOn::default()));
        assert_eq!(l.next(&Seen { lacks: true, ..s }, 60, at(1.0)), Do::Anew);
        assert!(l.starting().is_some() && !l.is_waited_for(at(100.0)) && !l.returns);
        l.began_lacking(at(100.0));
        assert!(l.starting().is_some() && !l.is_waited_for(at(104.9)) && l.is_waited_for(at(105.0)) && l.returns);
        let mut l = Leap::new(Frame(900), true, false);
        l.has_a_part([MemberKey([1; 32])].into());
        assert!(l.is_lost() && l.gives_up && l.to_sign(&Seen { number: 7, ..s }) == Some(Sign::Ends(7)));
    }

    /// (Case 45, `l45-892c`) The others stand at 9960 while somebody is at 34000 and 15 s behind: they stay. If the others have settled up to ten seconds ago, they go over, and also with nobody who counts. While
    /// the others stand still, somebody who falls further and further behind goes over in the end. The lowest of them counts. Red with everybody going over for being slow.
    #[test]
    fn nobody_goes_over_for_being_slow_who_would_throw_away_more() {
        let lost = |live: u64, behind: u64, settled: &[u64]| {
            throws_away(Frame(live), behind * 60, settled.iter().map(|f| Frame(*f)), 60)
        };
        assert_eq!(lost(34_000, 15, &[9_960, 9_960]), Some(24_040));
        assert_eq!(lost(34_000, 15, &[33_900, 9_960]), Some(24_040), "the lowest");
        assert_eq!(lost(34_000, 15, &[33_400, 33_900]), None);
        assert_eq!(lost(34_000, 15, &[]), None);
        assert_eq!((lost(34_000, 15, &[32_200]), lost(34_000, 15, &[32_199])), (None, Some(1_801)));
        // The others stand at 6000, and of each second they step a third.
        let goes = (0..600).find(|t| lost(6_000 + 20 * t, t * 2 / 3, &[6_000]).is_none());
        assert_eq!(goes, Some(0), "at first there is nothing to lose");
        let goes = (0..600).find(|t| lost(12_000 + 20 * t, t * 2 / 3, &[6_000]).is_none());
        assert_eq!(goes, Some(300));
    }

    /// Who counts for that, and with which frame: whoever is one with this side with what they have settled, and whoever isn't yet with the parting, or from when on they are heard again if nothing of theirs is held
    /// back. Neither a newcomer who hasn't settled anything, nor who has let go or isn't there. Red with those left out who are apart: then somebody apart from everybody would have nothing to lose.
    #[test]
    fn whoever_is_apart_counts_with_the_parting() {
        let k = |n: u8| MemberKey([n; 32]);
        let held = |n: u8, again: Option<Option<u64>>, first: Option<u64>| HeldBack {
            who: k(n),
            again: again.map(|f| f.map(Frame)),
            anew: None,
            old: None,
            out: false,
            left: false,
            count: 0,
            first: first.map(Frame),
        };
        let there = |k: &MemberKey| k.0[0] < 8;
        let of = |settled: &[(u8, u64)], held: &[HeldBack]| {
            let settled: Vec<(MemberKey, Frame)> = settled.iter().map(|(n, f)| (k(*n), Frame(*f))).collect();
            others_settled(&settled, held, &there).iter().map(|f| f.0).collect::<Vec<_>>()
        };
        assert_eq!(of(&[(1, 900), (2, 0), (9, 100)], &[]), [900], "a newcomer, and who has let go");
        assert_eq!(of(&[(1, 900), (2, 800)], &[held(2, Some(Some(700)), Some(500))]), [900, 500]);
        assert_eq!(of(&[(1, 900)], &[held(2, Some(Some(700)), None)]), [900, 700]);
        assert_eq!(of(&[], &[held(2, Some(None), None), held(9, Some(Some(700)), Some(500))]), [0; 0]);
        // What is left of an old game doesn't make them apart.
        assert_eq!(of(&[(1, 900)], &[held(1, None, Some(300))]), [900]);
        let apart = [held(1, Some(Some(4_000)), Some(1_500)), held(2, Some(Some(4_100)), Some(1_600))];
        assert_eq!(throws_away(Frame(9_000), 900, others_settled(&[], &apart, &there), 60), Some(7_500));
    }

    /// Whoever only joins has nothing to say and nothing of their own.
    #[test]
    fn whoever_joins_begins_anew_without_a_word() {
        let mut l = Leap::new(Frame(900), true, false);
        let mut s = Seen { number: 7, linked: true, frame: Frame(900), ..Seen::default() };
        l.started(at(0.0));
        assert_eq!((l.next(&s, 60, at(0.1)), l.to_sign(&s)), (Do::Wait, None));
        s.at_present = true;
        assert_eq!(l.next(&s, 60, at(0.2)), Do::GoOverAndOn);
    }

    /// Alone, the player goes on in the world they have, once their last frame is known there; a moment without anybody isn't that.
    #[test]
    fn alone_the_running_world_stays() {
        let (mut l, mut s) = fetching();
        s.linked = false;
        assert_eq!(l.next(&s, 60, at(1.0)), Do::Wait);
        s.linked = true;
        assert_eq!(l.next(&s, 60, at(5.0)), Do::Wait);
        s.linked = false;
        assert_eq!(l.next(&s, 60, at(6.0)), Do::Wait);
        assert_eq!(l.next(&s, 60, at(11.0)), Do::Wait, "their last frame isn't known here");
        s.last_here = Some(Frame(600));
        assert_eq!(l.next(&s, 60, at(11.0)), Do::Stay);
        assert_eq!(l.to_sign(&s), Some(Sign::GoesOn));
        // All have left before one of them could say it: then nothing has ended. That shows once this player has come to their word.
        let (mut l, mut s) = fetching();
        (s.linked, s.ended) = (false, false);
        l.next(&s, 60, at(1.0));
        assert_eq!(l.next(&s, 60, at(7.0)), Do::Wait);
        s.frame = Frame(1_501);
        assert_eq!(l.next(&s, 60, at(7.1)), Do::StayAsBefore);
    }

    /// The only one who was ahead has left, and a slow one is there yet: the player stays in the world they have, once what others changed
    /// in it is here, or after a minute without. Somebody who is 5 s ahead is enough to go over, however far behind they are
    /// themselves, and a second world that is ready is taken. Red with the present counted instead of the others, and with the
    /// word that they go on said at once.
    #[test]
    fn with_nobody_ahead_the_running_world_stays_once_it_is_as_the_others_have_it() {
        let (mut l, mut s) = fetching();
        (s.ahead, s.last_here, s.at_present) = (299, Some(Frame(600)), false);
        assert_eq!(l.next(&s, 60, at(1.0)), Do::Wait);
        assert_eq!((l.next(&s, 60, at(6.0)), l.to_sign(&s), l.stays()), (Do::Stay, None, true));
        assert_eq!((l.next(&s, 60, at(65.9)), l.to_sign(&s)), (Do::Wait, None));
        for (whole, t) in [(true, 7.0), (false, 66.0)] {
            let mut l = Leap { phase: Phase::Staying(at(6.0)), ..Leap::new(Frame(900), false, false) };
            let mut s = Seen { whole, ..s };
            assert_eq!((l.next(&s, 60, at(t)), l.to_sign(&s)), (Do::Wait, Some(Sign::GoesOn)));
            l.signed(Sign::GoesOn, Frame(1_605));
            (s.frame, s.ended) = (Frame(1_606), false);
            assert_eq!(l.next(&s, 60, at(t + 0.1)), Do::GoOn(Frame(1_605)));
        }
        let (mut l, mut s) = fetching();
        (s.ahead, s.last_here) = (300, Some(Frame(600)));
        assert_eq!([1.0, 20.0].map(|t| l.next(&s, 60, at(t))), [Do::Wait; 2]);
        (s.ahead, s.ready, s.at_present) = (0, true, false);
        assert_eq!([21.0, 26.0].map(|t| l.next(&s, 60, at(t))), [Do::Wait, Do::GoOver]);
    }

    /// Whoever's own world is wrong tries again, however often it fails, and stays only if nobody is there any more. Red with it given up
    /// like another version that can't be had.
    #[test]
    fn whoever_lost_something_goes_on_trying() {
        let a = MemberKey([2; 32]);
        let mut l = Leap::lost(Frame(900), false, [a].into());
        let s = Seen { number: 7, linked: true, frame: Frame(900), ..Seen::default() };
        assert_eq!((l.next(&s, 60, at(0.0)), l.to_sign(&s)), (Do::Wait, Some(Sign::Ends(7))));
        l.signed(Sign::Ends(7), Frame(905));
        let ended = Seen { ended: true, last_here: Some(Frame(600)), last: Some(Frame(600)), frame: Frame(950), ..s };
        for n in 0..3 {
            let t = 40.0 * f64::from(n);
            l.failed(at(t));
            assert_eq!([1.0, 20.0, 31.0].map(|d| l.next(&ended, 60, at(t + d))), [Do::Wait; 3], "{n}");
            assert!(l.starting().is_some(), "{n}: they ask once more");
        }
        l.started(at(130.0));
        assert_eq!(l.next(&Seen { ready: true, at_present: true, ..ended }, 60, at(131.0)), Do::GoOver);
        let mut l = Leap::lost(Frame(900), false, [a].into());
        let alone = Seen { linked: false, ended: false, last: None, last_here: None, ..ended };
        assert_eq!([0.0, 4.9, 5.0].map(|t| l.next(&alone, 60, at(t))), [Do::Wait, Do::Wait, Do::StayAsBefore]);
    }

    /// Somebody slow is on their way, and their own world turns out to be wrong. From then on they don't stay in it, though nobody is ahead. Of several
    /// who are there, whoever goes to another world themselves isn't asked any more, but the last one stays. If that one went first, this player's
    /// own world counts. Red with only whoever is ahead gone over to.
    #[test]
    fn whoever_is_slow_and_lost_something_does_not_stay() {
        let [me, a, b] = [1, 2, 3].map(|n| MemberKey([n; 32]));
        let (mut l, s) = fetching();
        let s = Seen { ahead: 0, ready: false, last_here: Some(Frame(600)), ..s };
        l.is_lost_too(|| [a, b].into());
        assert_eq!([1.0, 20.0].map(|t| l.next(&s, 60, at(t))), [Do::Wait; 2]);
        l.leave_out(|m| *m == a);
        assert_eq!(l.takes(), Some(&[b].into()));
        l.leave_out(|_| true);
        assert_eq!(l.takes(), Some(&[b].into()));
        let ended = |of: &[(MemberKey, u64)]| of.iter().map(|(m, f)| (*m, Frame(*f))).collect();
        assert!(goes_first(&ended(&[(b, 900), (me, 901)]), &me, &[b].into()));
        assert!(!goes_first(&ended(&[(b, 900), (me, 900)]), &me, &[b].into()), "by the name in the same frame");
        assert!(goes_first(&ended(&[(b, 900), (me, 900)]), &b, &[me].into()), "so exactly one of the two stays");
        let too_soon = Seen { theirs_goes: true, ready: true, last_here: None, ..s };
        assert_eq!(l.next(&too_soon, 60, at(21.0)), Do::Wait, "all is there, and it isn't gone over to");
        assert_eq!(l.next(&Seen { theirs_goes: true, ..s }, 60, at(22.0)), Do::Stay);
        // Whoever only joins never stays anyway.
        let mut l = Leap::new(Frame(900), true, false);
        l.is_lost_too(|| [a].into());
        assert!(!l.is_lost());
    }

    /// The word that they go on is said again if it didn't count.
    #[test]
    fn a_word_that_didn_t_count_is_said_again() {
        let (mut l, mut s) = fetching();
        s.ready = true;
        assert_eq!(l.next(&s, 60, at(2.0)), Do::GoOver);
        l.signed(Sign::GoesOn, Frame(1_605));
        s.frame = Frame(1_635);
        assert_eq!((l.next(&s, 60, at(2.5)), l.to_sign(&s)), (Do::Wait, None));
        s.frame = Frame(1_636);
        assert_eq!((l.next(&s, 60, at(2.6)), l.to_sign(&s)), (Do::Wait, Some(Sign::GoesOn)));
    }

    #[test]
    fn which_end_it_is_about() {
        let me = MemberKey([1; 32]);
        let gap = |begun, last, again: Option<u64>| {
            (me, Gap { begun: Frame(begun), last: Frame(last), again: again.map(Frame) })
        };
        let ends: Ends = [gap(300, 200, Some(400)), gap(1_500, 600, None)].into_iter().collect();
        assert_eq!(last_of(&ends, &me), Some(Frame(600)));
        assert_eq!(
            (last_before(&ends, &me, Frame(400)), last_before(&ends, &me, Frame(401))),
            (Some(Frame(200)), None)
        );
        let ends: Ends = [gap(300, 200, Some(400))].into_iter().collect();
        assert_eq!(last_of(&ends, &me), None);
    }

    /// Every try fails, or it ends and begins again a moment later. After five minutes in all it is over. What settles after one that worked begins it anew, and what settled before doesn't. Red if each try begins it anew.
    #[test]
    fn going_over_doesn_t_go_on_for_good() {
        let over = |under_way: &dyn Fn(u64) -> bool, settled: &dyn Fn(u64) -> u64| {
            let mut g = Goes::default();
            (0..2_000u64).find(|s| {
                g.tick(under_way(*s), false, (Frame(*s), Frame(settled(*s))), HostTime(1_000_000_000 * *s as i64));
                g.is_over()
            })
        };
        assert_eq!(over(&|_| true, &|_| 0), Some(300));
        // Ten seconds between two of them, and nothing settles.
        let tries = over(&|s| s % 40 >= 10, &|_| 5);
        assert!(tries.is_some_and(|s| (395..=405).contains(&s)), "{tries:?}");
        assert_eq!(over(&|s| s % 200 >= 100, &|s| if s % 200 < 100 { s } else { 0 }), None);
        // The game did something else for a long time.
        let mut g = Goes::default();
        for s in [0, 1, 1_000] {
            g.tick(true, false, (Frame(s), Frame(0)), HostTime(1_000_000_000 * s as i64));
        }
        assert!(!g.is_over());
    }

    /// (`l45-1243e`) A start lacks what somebody did whose return isn't in yet, and so does each one that is tried after it, once a minute for ten seconds. What they wait between those doesn't count, but for no longer than ten minutes in all: then it
    /// goes on for as long as anything else. Red if it counts, and if it never does.
    #[test]
    fn waiting_for_somebody_else_s_return_sends_nobody_away() {
        let over = |waits: &dyn Fn(u64) -> bool| {
            let mut g = Goes::default();
            (0..5_000u64).find(|s| {
                g.tick(true, waits(*s), (Frame(*s), Frame(0)), HostTime(1_000_000_000 * *s as i64));
                g.is_over()
            })
        };
        // The return is in after six and a half minutes, and the next start is right.
        let mut g = Goes::default();
        for s in 0..400u64 {
            g.tick(true, s % 60 >= 10, (Frame(s), Frame(0)), HostTime(1_000_000_000 * s as i64));
        }
        assert!(!g.is_over(), "sent away while the others were still at it: {g:?}");
        // It never comes in: 600 s of waiting and 120 s of tries in the first twelve minutes, then all counts.
        let never = over(&|s| s % 60 >= 10);
        assert!(never.is_some_and(|s| (895..=905).contains(&s)), "{never:?}");
        // What is left of it after the last time something settled counts for nothing.
        for s in 400..1_090u64 {
            g.tick(
                s >= 500,
                s >= 500,
                (Frame(s), Frame(if s < 500 { s } else { 0 })),
                HostTime(1_000_000_000 * s as i64),
            );
        }
        assert!(!g.is_over(), "{g:?}");
    }

    /// Of all who are on their way somewhere one stays. Red if everybody goes.
    #[test]
    fn not_everybody_comes_in_anew() {
        let [a, b, c] = [1, 2, 3].map(|n| MemberKey([n; 32]));
        let mut t = pe_seams::GovTable::default();
        [(a, 60), (b, 0), (c, 120)].into_iter().for_each(|(k, f)| t.set_rights(k, 1, Frame(f)));
        // B opened the session.
        assert_eq!(goes_to(&t, a, &[(b, false), (c, false)]), Some(b));
        assert_eq!(goes_to(&t, a, &[(b, true), (c, false)]), Some(c));
        assert_eq!(goes_to(&t, b, &[(a, false), (c, true)]), Some(a));
        assert_eq!(
            [(a, [b, c]), (b, [a, c]), (c, [a, b])].map(|(me, o)| goes_to(&t, me, &o.map(|k| (k, true)))),
            [Some(b), None, Some(b)]
        );
        assert_eq!(goes_to(&t, a, &[]), None);
    }

    /// Somebody is in the second world, and what is their own there never becomes known. After half a minute they go on, but not before their version is saved. Red without either.
    #[test]
    fn what_isn_t_known_of_their_own_holds_nobody_up_for_good() {
        let at = |s: u64| HostTime(1_000_000_000 * s as i64);
        let goes = |saved: u64| {
            let mut l = Leap::new(Frame(0), false, false);
            l.started(at(0));
            let near = Seen {
                linked: true,
                ahead: 6_000,
                last: Some(Frame(5)),
                ready: true,
                at_present: true,
                ended: true,
                ..Seen::default()
            };
            assert_eq!(l.next(&near, 60, at(1)), Do::GoOver);
            l.signed(Sign::GoesOn, Frame(10));
            (3..200).find(|s| {
                let s_ = Seen { frame: Frame(10 + s), ended: false, is_saved: *s >= saved, ..near };
                l.next(&s_, 60, at(*s)) == Do::PutOwn(Frame(10))
            })
        };
        assert_eq!([goes(0), goes(50), goes(1_000)], [Some(31), Some(50), None]);
    }
}
