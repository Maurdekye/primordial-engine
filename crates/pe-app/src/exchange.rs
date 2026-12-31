//! (Every player holds the whole domain; `regions/95`, piece 3) What others do in places this player isn't in comes into their world too, and what
//! this player does into theirs: who asks whom, when, and what of an answer is fetched. How a question is asked and answered is
//! [`pe_diverge::exchange`]'s, and what becomes of an [`Answer`] pe-replica's.
//!
//! - **Everybody asks everybody who is somewhere else** as long as things change there, as soon as there can be a new common state
//!   ([`BUSY`]), and now and then otherwise ([`IDLE`]); at once whoever is about to leave.
//! - **A place whose hash is the same here is right,** and isn't fetched. The others are, from whoever named them.
//! - **"Since n" is said only once all that was named up to n is in.** So a place that couldn't be had holds n back, and is named again.
//! - **What somebody needs now** goes before all that ([`Exchanging::want`]): from whoever is there, or, if nobody is, from anybody who has it
//!   right. They say so themselves.
//!
//! No I/O and no clock: it says what is to be done ([`Do`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use pe_diverge::Diverge;
use pe_diverge::cells::{CellEvent, Says};
use pe_diverge::exchange::{Exchange, ExchangeEvent, Lately};
use pe_diverge::storing::SaysChanged;
use pe_seams::far::{Answer, PlaceIs};
use pe_seams::presence::walking::NotTaken;
use pe_seams::presence::{Presences, Range, Reach};
use pe_seams::{CellIs, CellKey, Frame, GoesOn, Hash, HostTime, LineId, MemberKey, ObjectId, Replica};

/// How soon somebody is asked again in whose places something has changed: about as often as there is a new common state.
pub const BUSY: Duration = Duration::from_secs(5);
/// And how soon in whose places nothing has.
pub const IDLE: Duration = Duration::from_secs(30);
/// How soon after no answer, or once they move on.
const SOON: Duration = Duration::from_secs(1);
/// How long an answer with places is waited for.
const COMES: Duration = Duration::from_secs(20);
/// How soon a place is asked for again that they couldn't give.
const AGAIN: Duration = Duration::from_secs(2);
/// And how rarely one that is wanted at once, if nothing changes in it.
const RARELY: Duration = Duration::from_secs(8);
/// How long a place that nobody is in is asked for in vain before it goes on without anybody's word ([`Exchanging::nobody_gives`]).
pub const IN_VAIN: Duration = Duration::from_secs(60);
/// Of so many that nothing decides the log tells at most.
const TIES: usize = 200;
/// For how long everybody is asked as often as if something had changed, once all began anew.
const ANEW: Duration = Duration::from_secs(30);
/// So many places are asked for at once, and a quarter of that for each time that they didn't come: one that never comes is soon asked for alone.
const AT_ONCE: usize = 64;
/// How long somebody who leaves the game waits until somebody else has all that only they had.
pub const LEAVES: Duration = Duration::from_secs(15);
/// How long they wait to be asked at all.
const NOBODY: Duration = Duration::from_secs(5);

/// What is to be done next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Do {
    /// [`Exchange::ask`].
    Ask { of: MemberKey, since: Option<Frame>, on: Option<(Frame, CellKey)> },
    /// [`pe_diverge::Cells::ask_far`].
    Fetch { of: MemberKey, cells: Vec<CellKey> },
}

/// The moment.
pub struct Now<'a> {
    pub me: MemberKey,
    pub now: HostTime,
    /// Whom this machine has a link to, and whose world is the same as this one.
    pub linked: &'a [MemberKey],
    /// Who is where.
    pub all: &'a Presences,
    /// The cells of a range that hold anything here.
    pub held: &'a dyn Fn(&Range) -> Vec<CellKey>,
    /// Those that are still on their way: that nothing of them is here says nothing of what comes.
    pub coming: &'a dyn Fn(&Range) -> Vec<CellKey>,
    /// Whether what lies there is only an old copy here.
    pub old: &'a dyn Fn(&CellKey) -> bool,
    /// The places that this player is in, of which only somebody silent could say how they are, and who of these is there as well: with the frame since when both are.
    #[allow(clippy::type_complexity, reason = "it is only written here")]
    pub unheard: &'a dyn Fn(&[MemberKey]) -> Vec<(CellKey, MemberKey, Frame)>,
    /// Who may still have the world of before a return that is in here ([`crate::returning::Returning::behind`]): they give nothing for certain.
    pub behind: &'a BTreeSet<MemberKey>,
}

/// What somebody gives who has none of it for certain, whatever they say: where nothing is here it goes in as that, and is asked for until somebody has it.
fn as_guess(mut a: Answer) -> Answer {
    for (_, is) in &mut a.places {
        if let PlaceIs::Here(h) = is {
            *is = PlaceIs::Guess(*h);
        }
    }
    a
}

impl Now<'_> {
    /// This player's own world says what is there.
    fn is_mine(&self, cell: &CellKey) -> bool {
        self.all.present(&self.me, cell).is_some()
    }

    /// The same, but not where everybody is everywhere and this one's own copy is still old: nobody is any nearer to it then, and it doesn't come by itself.
    fn has_it(&self, cell: &CellKey) -> bool {
        self.is_mine(cell) && (self.all.reach() != Reach::All || !(self.old)(cell))
    }

    /// The same against what somebody says as of `at`. If this player came there only after that, or came before and hasn't got yet what was done there until then, the other one knows
    /// better: what they changed there is named once, and with it left out all of theirs would count as in here.
    fn is_mine_as_of(&self, cell: &CellKey, at: Frame) -> bool {
        self.all.present(&self.me, cell).is_some_and(|since| since <= at) && !(self.old)(cell)
    }
}

/// What the others are told by.
pub struct Telling<'a> {
    pub line: LineId,
    /// The world's frames a second.
    pub hz: u32,
    /// Everybody's actions from before this frame are here.
    pub horizon: Frame,
    /// The frames that somebody was given this world as of: they ask what has changed since, so that state is one to compare with.
    pub gave: &'a [Frame],
    /// This player is about to leave since that frame: any state from after it is told, so that nobody has to wait for the next common one.
    pub leaves: Option<Frame>,
}

/// A place that is to be fetched from somebody.
#[derive(Clone, Copy, Debug)]
struct Todo {
    not_before: HostTime,
    /// They gave it as of that frame, which was too old: only once they have a newer state is there anything to ask for ([`States`]).
    after: Option<Frame>,
    /// It was asked for and hasn't come: until when it is waited for. Each by itself, since several questions may be under way to the same player.
    under_way: Option<HostTime>,
}

/// How far this player is with somebody.
#[derive(Clone, Debug)]
struct Of {
    /// All of theirs up to there is in here.
    since: Option<Frame>,
    /// They are telling a list as of that frame, up to that cell.
    on: Option<(Frame, CellKey)>,
    /// The last list, and which cells of it aren't in yet.
    list: Option<(Frame, BTreeSet<CellKey>)>,
    /// They are telling all there is, and named these so far. What became empty at theirs isn't among it.
    all: Option<BTreeSet<CellKey>>,
    todo: BTreeMap<CellKey, Todo>,
    /// How often each of these was asked for and didn't come, since all of theirs was in here the last time. Whatever else was in the same question didn't come either, so which of them it is shows
    /// only as they are asked for in smaller questions.
    failed: BTreeMap<CellKey, u32>,
    asked: HostTime,
    next: HostTime,
    /// They are about to leave, or this player is: nothing puts the next question off.
    hurry: bool,
    range: Range,
    /// The latest frame of anything of theirs that is in here. What goes in goes in order.
    last: Frame,
}

/// The states that places are given as of: one every so many frames, and nobody has one before all have everybody's actions up to it.
#[derive(Clone, Copy, Debug)]
struct States {
    every: u64,
    /// This player has them up to there, and so have the others, more or less.
    horizon: Frame,
}

impl States {
    /// Whether anybody can have a newer one than that of `at` by now.
    fn is_newer_than(&self, at: Frame) -> bool {
        self.horizon.0 >= at.0.saturating_add(self.every)
    }
}

/// A place that is needed now.
#[derive(Clone, Debug, Default)]
struct Wanted {
    /// It is to be right up to there.
    up_to: Frame,
    /// Who said that they haven't got it right, or said nothing, since the last answer that wasn't enough.
    not: BTreeSet<MemberKey>,
    of: Option<MemberKey>,
    not_before: Option<HostTime>,
    /// As of when each has given it. They have nothing else before their next state (@chunks-reviewer).
    had: BTreeMap<MemberKey, Frame>,
    /// It has come: so long after that it is asked for again, if it is still wanted.
    came: Option<Duration>,
    /// The same if nothing had made it longer.
    pause: Duration,
    /// As what it came last, and how often it has come as just that since.
    last: Option<(Hash, u32)>,
    /// Up to where it is to be right, since when.
    stood: Option<(Frame, HostTime)>,
    /// Since when it is wanted without anybody having given it, whether or not there was anybody to ask.
    first: Option<HostTime>,
}

/// A place of somebody silent in which another player stands beside this one: both work it out, each from the copy that they had. They ask each other once, and the copy counts for
/// both that rests on the later word ([`pe_seams::Walks::take_answer`]).
#[derive(Clone, Copy, Debug)]
struct Shared {
    /// Since when both are there: only as of a frame after that can one take it from the other.
    since: Frame,
    not_before: HostTime,
    done: bool,
}

/// What this player states of some places.
type Stated<'a> = &'a mut dyn FnMut(&BTreeSet<CellKey>) -> BTreeMap<CellKey, Hash>;

/// What came of it so far, for the log and the harness.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExchangeCounts {
    /// Questions, places that others named, and those of them that were the same here.
    pub asked: u64,
    pub named: u64,
    pub same: u64,
    /// Places that were fetched, bytes, and those that couldn't be had.
    pub fetched: u64,
    pub bytes: u64,
    pub not_had: u64,
    /// Those of the bytes that came only since something was wanted at once.
    pub wanted_bytes: u64,
    /// Answers that nobody signed, or that weren't what they said.
    pub wrong: u64,
    /// Answers that the replica turned down, by why ([`NotTaken`]): not what they said, too old, not stepped here yet, or with a whole world here.
    pub refused: [u64; 4],
    /// How often one was left out whole for what is this player's own ([`pe_seams::Walks::left_out`]).
    pub left_out: u64,
}

/// This player's side of it.
#[derive(Clone, Debug, Default)]
pub struct Exchanging {
    of: BTreeMap<MemberKey, Of>,
    /// For whoever comes with a world that somebody gave them ([`Exchanging::starts`]).
    since: BTreeMap<MemberKey, Frame>,
    /// The places that had changed lately at the giver's: this player tells of them too, from the first common frame on.
    news: Arc<BTreeSet<CellKey>>,
    wanted: BTreeMap<CellKey, Wanted>,
    shared: BTreeMap<(CellKey, MemberKey), Shared>,
    /// `None` before the first tick.
    states: Option<States>,
    /// When it is looked for those next.
    looks: Option<HostTime>,
    /// Answers that wait until everybody's actions up to their frame are here, in the order they came.
    waits: Vec<Answer>,
    /// The same for lists. What is the same is compared only once all is here: until then a re-run beside the game may put another world in this one's place (point 30).
    later: Vec<ExchangeEvent>,
    /// [`Exchanging::take_given`].
    given: Vec<(MemberKey, Vec<CellKey>)>,
    /// [`Exchanging::take_stayed`].
    stayed: Vec<(MemberKey, BTreeSet<CellKey>)>,
    /// Of how many who are gone it is known what counts of theirs.
    gone: usize,
    /// The last frame from which all began anew (`regions/101`): everything is compared again since then, and nothing from before it.
    anew: Option<Frame>,
    /// Until then everybody is asked again soon: only once all have said more is it known what nobody has.
    soon: HostTime,
    counts: ExchangeCounts,
    /// Why answers were turned down, each said once in the log.
    said: BTreeSet<&'static str>,
    /// The same for what nothing decides ([`pe_seams::far::Tie`]).
    ties: BTreeSet<(ObjectId, Frame)>,
    /// Whoever asks this player before that frame gets no answer.
    #[cfg(test)]
    pub says_nothing_before: Frame,
    /// Every place that was named, by whom and as of when, and whether it was the same here.
    #[cfg(test)]
    pub named: Vec<(MemberKey, Frame, CellKey, bool)>,
}

impl Exchanging {
    pub fn counts(&self) -> ExchangeCounts {
        self.counts
    }

    /// This player's world is one that somebody gave them, with this to go on from.
    pub fn starts(&mut self, heard: GoesOn) {
        let GoesOn { words: since, news, .. } = heard;
        *self = Exchanging {
            since,
            news: Arc::new(news),
            counts: self.counts,
            said: std::mem::take(&mut self.said),
            ..Exchanging::default()
        };
    }

    /// For telling whoever is given this world what has changed lately in it.
    pub fn lately(&self, x: &Exchange) -> Lately {
        x.lately().unwrap_or_else(|| Lately::only(Arc::clone(&self.news)))
    }

    /// Up to where everything of each of them is in here, for whoever is given this world.
    pub fn have(&self) -> BTreeMap<MemberKey, Frame> {
        let mut out = self.since.clone();
        out.extend(self.of.iter().filter_map(|(m, o)| Some((*m, o.since?))));
        out
    }

    /// A return is in, and what others had said since its frame was thrown out with it ([`pe_seams::returning::LeavesOut`]): everybody is asked again from where their word stands in this world, `words`.
    /// What they were about to tell was asked for by the world from before, so that goes too.
    pub fn goes_back(&mut self, words: &BTreeMap<MemberKey, Frame>) {
        for (m, o) in &mut self.of {
            o.since = o.since.min(words.get(m).copied());
            (o.on, o.list, o.all) = (None, None, None);
            o.todo.clear();
            o.failed.clear();
            o.next = o.next.min(o.asked.plus(SOON));
        }
        self.since.retain(|m, f| words.get(m).map(|w| *f = (*f).min(*w)).is_some());
        self.waits.clear();
        self.later.clear();
        self.wanted.clear();
        self.shared.clear();
    }

    /// (`regions/101`) All begin anew from `f` on: everybody is asked for all there is, and nothing that is said of a frame before that counts.
    fn begins_anew(&mut self, f: Frame) {
        self.anew = Some(f);
        self.goes_back(&BTreeMap::new());
    }

    /// Whether all that these had up to `f` is in here.
    pub fn has_all(&self, of: &[MemberKey], f: Frame) -> bool {
        of.iter().all(|m| self.of.get(m).is_none_or(|o| o.since >= Some(f)))
    }

    /// Everybody is asked anew at once: this player is about to leave, and may be the one who saves.
    pub fn hurry(&mut self, now: HostTime) {
        for o in self.of.values_mut().filter(|o| o.on.is_none()) {
            (o.next, o.hurry) = (o.next.min(o.asked.plus(SOON)).max(now), true);
        }
    }

    /// One tick: tells who asks, takes in what came, each with whether it was signed, and asks for what is next.
    pub fn step(
        &mut self,
        n: &Now<'_>,
        far: Vec<(CellEvent, bool)>,
        t: Telling<'_>,
        d: &mut Diverge,
        r: &mut dyn Replica,
    ) {
        let stated = r.walks().map_or(0, |w| w.stated_every());
        let every = pe_seams::common_interval(stated, t.hz);
        // Places are given as of any state that is stated, lists only as of the common ones among them.
        self.states = Some(States { every: stated, horizon: t.horizon });
        let common = |f: &Frame| pe_seams::is_sig_frame(*f, every) || t.leaves.is_some_and(|l| *f > l);
        let anew = r.ends().anew().filter(|f| *f <= t.horizon && self.anew != Some(*f));
        if let Some(f) = anew {
            self.begins_anew(f);
            self.soon = n.now.plus(ANEW);
            d.exchange().forget_asked();
            d.exchange().begins_anew(f);
            crate::out!("regions: all began anew at frame {}; everything is compared again", f.0);
        }
        let from = self.anew.unwrap_or_default();
        let newest = d.exchange().newest();
        let gave = |f: &Frame| t.gave.contains(f);
        for (f, _) in
            r.parts_held().into_iter().filter(|(f, _)| *f >= from && *f <= t.horizon && (common(f) || gave(f)))
        {
            // An older one that was never kept nobody was told of, but whoever was given it.
            let is_told = newest.is_none_or(|n| f > n) || gave(&f) || d.exchange().has_kept(f);
            let Some((_, state)) = r.part_at(f).filter(|_| is_told) else { continue };
            if d.exchange().newest().is_none() && self.anew.is_none() {
                let near = n.all.ranges().flat_map(|(_, range)| (n.held)(range));
                d.exchange().begins(f, near.chain(self.news.iter().copied()).collect());
            }
            // If this player kept states before they started anew, what is other than in those is told anyway.
            self.news = Arc::default();
            d.exchange().keep(f, state, n.now);
        }
        #[cfg(test)]
        let says = t.horizon >= self.says_nothing_before;
        #[cfg(not(test))]
        let says = true;
        if says {
            d.exchange().answer(t.line, n.now);
        }
        for e in self.due(t.horizon, d.exchange().events()) {
            let a = self.hear(n, e, &mut |of| r.walks().map(|w| w.as_stated(of)).unwrap_or_default());
            self.waits.extend(a);
        }
        for (e, signed) in far {
            let CellEvent::Far { from, at, cells, arrival, .. } = e else { continue };
            // What is wanted at once is asked for without a look at what they have sent lately. It isn't counted among that either, or as long as something is wanted no list would be asked for, and none
            // of their other places (@vdw-physics).
            if self.is_of_a_list(&from, cells.iter().map(|(a, _)| &a.cell)) {
                d.exchange().came(&from, arrival.len(), n.now);
            } else {
                self.counts.wanted_bytes += arrival.len() as u64;
            }
            let cells: Vec<(CellKey, Says)> = cells.into_iter().map(|(a, says)| (a.cell, says)).collect();
            let a = self.came(n, (from, at), &cells, &arrival, signed);
            self.waits.extend(a);
        }
        let ends = r.ends();
        if ends.words() != self.gone {
            // Everybody has named by now what they had of somebody's places who is gone. Whoever has more than this player tells it when asked. What of theirs is still on
            // its way here comes too late for that, and the replica doesn't take it: all have to end with the same.
            self.gone = ends.words();
            self.hurry(n.now);
        }
        self.goes_in(n, t.horizon, r);
        let left_out = r.walks().map_or(0, |w| w.left_out());
        if left_out > self.counts.left_out && self.said.insert("left out") {
            crate::out!(
                "regions: an answer didn't go in, since it has something else held to what is this player's own; the place is asked for again (said once, counted from here on)"
            );
        }
        self.counts.left_out = left_out;
        for t in r.walks().map(|w| w.take_ties()).unwrap_or_default() {
            // Asked again and again, it is the same.
            if self.ties.len() < TIES && self.ties.insert((t.thing, t.at)) {
                let has = |is: bool| if is { "has it otherwise" } else { "has nothing of it" };
                crate::out!(
                    "regions: {:?} in the place of level {} at {:?} is another here than for {}, and both are right up to frame {}, so nothing says which counts: {}",
                    t.thing,
                    t.place.level,
                    t.place.c,
                    crate::leave::player(t.from),
                    t.at.0,
                    if t.differs.is_empty() {
                        format!("this player {}, they {}", has(t.here), has(t.theirs))
                    } else {
                        t.differs.join("; ")
                    }
                );
            }
        }
        for what in self.next(n, &mut |m| d.exchange().may_ask(m, n.now)) {
            match what {
                Do::Ask { of, since, on } => d.exchange().ask(t.line, of, (since, on), n.now),
                Do::Fetch { of, cells } => d.cells().ask_far(t.line, of, &cells, n.now),
            }
        }
    }

    /// `new` and what waited, but for lists as of a frame after `horizon`: those wait on. All of one player in their order.
    fn due(&mut self, horizon: Frame, new: Vec<ExchangeEvent>) -> Vec<ExchangeEvent> {
        let all = std::mem::take(&mut self.later).into_iter().chain(new);
        let waits = |e: &ExchangeEvent| matches!(e, ExchangeEvent::Says { says, .. } if says.at > horizon);
        let (later, due) = all.partition(waits);
        self.later = later;
        due
    }

    /// What came goes into the world, once this player has all actions from before it: nobody else can tell which of them are in it already.
    fn goes_in(&mut self, n: &Now<'_>, horizon: Frame, r: &mut dyn Replica) {
        let mut not_yet = BTreeSet::new();
        for a in std::mem::take(&mut self.waits) {
            // Those of one giver in their order.
            if a.at > horizon || not_yet.contains(&a.from) {
                not_yet.insert(a.from);
                self.waits.push(a);
                continue;
            }
            let a = if n.behind.contains(&a.from) { as_guess(a) } else { a };
            match r.walks().map_or(Err(NotTaken::Whole), |w| w.take_answer(&a)) {
                Ok(went) => {
                    let a = self.but_what_stayed(a, went.stayed, n.now);
                    self.asked_beside(&a);
                    if let Some(all) = self.is_in(&a) {
                        // If it doesn't go in, the next one says the same.
                        let word = r.walks().map_or(Err(NotTaken::Whole), |w| w.take_answer(&all));
                        word.err().into_iter().for_each(|why| self.is_refused(&all, why));
                    }
                }
                Err(why) => {
                    self.is_refused(&a, why);
                    self.is_out(n, &a);
                }
            }
        }
    }

    /// These places are needed, each right up to a frame: a guess here rests on them, or somebody looks at what lies in them. Those that aren't named any
    /// more are needed no longer. While something leans against an old copy the frame rises with every step: that is still the same wish, and who was asked and
    /// when stays, or it would be asked for in every tick.
    pub fn want(&mut self, cells: &BTreeMap<CellKey, Frame>) {
        self.wanted.retain(|c, _| cells.contains_key(c));
        for (c, up_to) in cells {
            self.wanted.entry(*c).or_default().up_to = *up_to;
        }
    }

    /// The places wanted that nobody is in and that nobody has given for [`IN_VAIN`], however often they were asked, if there was anybody: also if somebody only ever says "not yet", since they wait
    /// for it themselves. Whoever is there but silent counts for nobody: with a friend's game broken down in the place it would stay on its way until they are back or sent out, and nothing would settle (@chunks-reviewer).
    pub fn nobody_gives(
        &self,
        all: &Presences,
        (me, linked): (&MemberKey, &[MemberKey]),
        now: HostTime,
    ) -> Vec<CellKey> {
        let in_vain = |w: &Wanted| w.first.is_some_and(|first| now >= first.plus(IN_VAIN));
        let cells = self.wanted.iter().filter(|(_, w)| in_vain(w)).map(|(c, _)| *c);
        cells.filter(|c| !all.in_cell(c).any(|(m, _)| m == *me || linked.contains(&m))).collect()
    }

    /// What became of a question. Places that are the same here are right as of then, which goes to the replica like any answer.
    /// `here`: what this player states of these places, of those that are still like that here ([`pe_seams::Walks::as_stated`]).
    pub fn hear(&mut self, n: &Now<'_>, e: ExchangeEvent, here: Stated<'_>) -> Option<Answer> {
        match e {
            ExchangeEvent::Silent { from } => {
                self.ask_at(&from, n.now.plus(SOON));
                None
            }
            ExchangeEvent::Calls { by } => {
                self.ask_at(&by, n.now);
                self.of.get_mut(&by).into_iter().for_each(|o| o.hurry = true);
                None
            }
            ExchangeEvent::Says { from, says } => self.says(n, from, says, here),
        }
    }

    fn ask_at(&mut self, who: &MemberKey, at: HostTime) {
        if let Some(o) = self.of.get_mut(who) {
            o.next = o.next.min(at);
        }
    }

    fn says(&mut self, n: &Now<'_>, from: MemberKey, says: SaysChanged, here: Stated<'_>) -> Option<Answer> {
        if self.anew.is_some_and(|f| says.at < f) {
            // They haven't come to that frame yet.
            self.ask_at(&from, n.now.plus(SOON));
            return None;
        }
        let o = self.of.get_mut(&from)?;
        self.counts.named += says.cells.len() as u64;
        if o.on.is_none_or(|(f, _)| f != says.at) {
            // A new list. What an older one named and isn't in yet is in this one too, since it was asked for since the same frame.
            o.list = Some((says.at, BTreeSet::new()));
            o.todo.retain(|_, t| t.under_way.is_some());
            o.all = says.all.then(BTreeSet::new);
        }
        if let Some(all) = &mut o.all {
            all.extend(says.cells.iter().map(|c| c.cell));
        }
        let list = o.list.get_or_insert_with(|| (says.at, BTreeSet::new()));
        let theirs: Vec<&CellIs> = says.cells.iter().filter(|c| !n.is_mine_as_of(&c.cell, says.at)).collect();
        let here = here(&theirs.iter().map(|c| c.cell).collect());
        let mut same = Vec::new();
        for is in theirs {
            #[cfg(test)]
            self.named.push((from, says.at, is.cell, here.get(&is.cell) == Some(&is.hash)));
            if here.get(&is.cell) == Some(&is.hash) {
                self.counts.same += 1;
                o.todo.remove(&is.cell);
                // A guess that is the same is none the surer for it: once it is certain there, it is named again. And something newer of theirs
                // may be here already.
                if is.sure && says.at >= o.last {
                    same.push((is.cell, PlaceIs::Same));
                    // Until that is in: if it can't go in, the place is asked for like the others.
                    list.1.insert(is.cell);
                } else {
                    list.1.remove(&is.cell);
                }
                continue;
            }
            list.1.insert(is.cell);
            o.todo.entry(is.cell).or_insert(Todo { not_before: n.now, after: None, under_way: None });
        }
        if let Some(all) = o.all.take_if(|_| !says.more) {
            // Of what they are in and didn't name, nothing is left at theirs.
            let left = |c: &CellKey| !all.contains(c) && !n.is_mine_as_of(c, says.at);
            for c in (n.held)(&o.range).into_iter().chain((n.coming)(&o.range)).filter(left) {
                list.1.insert(c);
                o.todo.entry(c).or_insert(Todo { not_before: n.now, after: None, under_way: None });
            }
        }
        let any = !says.cells.is_empty();
        o.on = says.cells.last().filter(|_| says.more).map(|c| (says.at, c.cell));
        // A list from before this player was anywhere says nothing of what the others have done beside them since: until one does, all that looks around itself there is a guess.
        let too_early = n.all.range(&n.me).is_some_and(|r| says.at < r.told_since());
        o.next = match (o.on, any || too_early) {
            (Some(_), _) => n.now,
            (None, true) => o.asked.plus(BUSY),
            _ if n.now < self.soon => o.asked.plus(BUSY),
            (None, false) => o.asked.plus(IDLE),
        };
        // Also if nothing is the same: once it goes in, what was named before may have come.
        Some(Answer { from, at: says.at, since: None, places: same, also: Vec::new(), bytes: Vec::new() })
    }

    /// Places came from `from`: what of it goes to the replica. `signed`: whether it was who sent it that said so.
    pub fn came(
        &mut self,
        n: &Now<'_>,
        (from, at): (MemberKey, Frame),
        cells: &[(CellKey, Says)],
        bytes: &[u8],
        signed: bool,
    ) -> Option<Answer> {
        self.counts.bytes += bytes.len() as u64;
        let mut places: Vec<(CellKey, PlaceIs)> = Vec::new();
        for (c, says) in cells {
            let is = match says {
                Says::Here(h) => Some(PlaceIs::Here(*h)),
                Says::Guess(h) => Some(PlaceIs::Guess(*h)),
                Says::Same => Some(PlaceIs::Same),
                _ => None,
            };
            match is.filter(|_| signed) {
                Some(is) => places.push((*c, is)),
                None => self.not_had(&from, c, n.now, matches!(says, Says::NotYet)),
            }
        }
        self.counts.wrong += u64::from(!signed);
        places.sort_by_key(|p| p.0);
        places.dedup_by_key(|p| p.0);
        let answer = Answer { from, at, since: None, places, also: Vec::new(), bytes: bytes.to_vec() };
        if answer.places.is_empty() {
            return None;
        }
        if !answer.is_well_formed() {
            self.counts.wrong += 1;
            self.is_out(n, &answer);
            return None;
        }
        Some(answer)
    }

    /// Whether any of these is under way from `from` since a list named it.
    fn is_of_a_list<'a>(&self, from: &MemberKey, mut cells: impl Iterator<Item = &'a CellKey>) -> bool {
        let Some(o) = self.of.get(from) else { return false };
        cells.any(|c| o.todo.get(c).is_some_and(|t| t.under_way.is_some()))
    }

    /// `answer` is in the replica's world. If all that its giver had up to some frame is in with it, that is said by an answer that brings nothing.
    pub fn is_in(&mut self, answer: &Answer) -> Option<Answer> {
        let certain = |is: &PlaceIs| !matches!(is, PlaceIs::Guess(_));
        self.counts.fetched += answer.places.iter().filter(|p| p.1 != PlaceIs::Same).count() as u64;
        let given: Vec<CellKey> = answer.places.iter().filter(|(_, is)| certain(is)).map(|(c, _)| *c).collect();
        if !given.is_empty() {
            self.given.push((answer.from, given));
        }
        for (c, is) in &answer.places {
            let Some(w) = self.wanted.get_mut(c) else { continue };
            // Whoever wants it says when it is enough, and not before the next step. An older state, or a guess, may be better in a moment.
            let is_enough = certain(is) && answer.at >= w.up_to;
            let after = if is_enough { SOON } else { SOON / 2 };
            w.pause = after;
            w.came = Some((after * w.comes_as(is)).min(RARELY));
            w.had.insert(answer.from, answer.at);
            w.first = None;
            if !is_enough {
                // Whoever couldn't say before may know by now, and may be the only one. Whoever could only guess comes after all the others.
                w.not.clear();
                if !certain(is) {
                    w.not.insert(answer.from);
                }
            }
        }
        let o = self.of.get_mut(&answer.from)?;
        o.last = o.last.max(answer.at);
        for (c, _) in &answer.places {
            o.failed.remove(c);
            match &mut o.list {
                // One of a frame before that list says nothing of what the list named: that is still to come.
                Some((f, left)) if *f > answer.at && left.contains(c) => {
                    if let Some(t) = o.todo.get_mut(c) {
                        (t.under_way, t.after) = (None, Some(answer.at));
                    }
                    continue;
                }
                Some((_, left)) => _ = left.remove(c),
                None => {}
            }
            o.todo.remove(c);
        }
        o.moves_on(answer.from)
    }

    /// Counts it, and says each reason once: an answer that is always turned down looks like a place that nobody has.
    fn is_refused(&mut self, a: &Answer, why: NotTaken) {
        let (i, what) = match why {
            NotTaken::Wrong(what) => (0, what),
            NotTaken::TooOld => (1, "it is too old"),
            NotTaken::Ahead => (2, "that frame isn't stepped here yet"),
            NotTaken::Whole => (3, "this world isn't one that takes answers"),
        };
        self.counts.refused[i] += 1;
        if self.said.insert(what) {
            let (who, place) = (crate::leave::player(a.from), a.places.first().map(|p| p.0));
            let n = a.places.len();
            crate::out!(
                "regions: what {who} said as of frame {} didn't go in: {what} ({n} places, the first {place:?})",
                a.at.0
            );
        }
    }

    /// `answer` didn't go in: its places are asked for again.
    pub fn is_out(&mut self, n: &Now<'_>, answer: &Answer) {
        if let Some(o) = self.of.get_mut(&answer.from) {
            // Also those that were the same, which nobody has asked for yet.
            let left = o.list.iter().flat_map(|(_, left)| left).filter(|c| answer.places.iter().any(|p| p.0 == **c));
            for c in left {
                o.todo.entry(*c).or_insert(Todo { not_before: n.now, after: None, under_way: None });
            }
        }
        for (c, _) in &answer.places {
            self.not_had(&answer.from, c, n.now, false);
        }
    }

    fn not_had(&mut self, from: &MemberKey, c: &CellKey, now: HostTime, soon: bool) {
        self.counts.not_had += 1;
        if let Some(o) = self.of.get_mut(from)
            && let Some(t) = o.todo.get_mut(c)
        {
            // "Not yet" is no failure: they will have it with their next common state.
            if t.under_way.is_some() && !soon {
                *o.failed.entry(*c).or_default() += 1;
            }
            *t = Todo { not_before: now.plus(AGAIN), after: None, under_way: None };
        }
        if let Some(w) = self.wanted.get_mut(c).filter(|w| w.of == Some(*from)) {
            (w.of, w.not_before) = (None, Some(now.plus(if soon { SOON / 4 } else { Duration::ZERO })));
            if !soon {
                w.not.insert(*from);
            }
        }
    }

    /// Asks whoever stands beside this player in the places of somebody silent how they have them. While nobody is silent it costs nothing, and else a look once a second.
    fn share(&mut self, n: &Now<'_>, out: &mut Vec<Do>) {
        if n.all.ranges().all(|(m, _)| *m == n.me || n.linked.contains(m)) {
            self.shared.clear();
            return;
        }
        if self.looks.is_some_and(|t| n.now < t) {
            return;
        }
        self.looks = Some(n.now.plus(SOON));
        let had = std::mem::take(&mut self.shared);
        for (c, m, since) in (n.unheard)(n.linked) {
            let new = Shared { since, not_before: n.now, done: false };
            let was = had.get(&(c, m)).filter(|s| s.since == since).copied();
            self.shared.insert((c, m), was.unwrap_or(new));
        }
        let mut of: BTreeMap<MemberKey, Vec<CellKey>> = BTreeMap::new();
        for ((c, m), s) in self.shared.iter_mut().filter(|(_, s)| !s.done && n.now >= s.not_before) {
            let cells = of.entry(*m).or_default();
            if cells.len() < AT_ONCE {
                cells.push(*c);
                s.not_before = n.now.plus(COMES / 4);
            }
        }
        out.extend(of.into_iter().map(|(of, cells)| Do::Fetch { of, cells }));
    }

    /// What went in for certain since the last call, each place alone, by who gave it.
    pub fn take_given(&mut self) -> Vec<(MemberKey, Vec<CellKey>)> {
        std::mem::take(&mut self.given)
    }

    /// `a` without the places of it that stayed as they are here, whatever its giver says ([`Now::behind`]). They aren't in: they stay on the list and are asked for again soon, and nobody says that all of theirs is in as long as one of
    /// them is left. What the giver changed there would never be named again else (@chunks-reviewer).
    fn but_what_stayed(&mut self, mut a: Answer, stayed: BTreeSet<CellKey>, now: HostTime) -> Answer {
        if stayed.is_empty() {
            return a;
        }
        a.places.retain(|(c, _)| !stayed.contains(c));
        for c in &stayed {
            if let Some(o) = self.of.get_mut(&a.from)
                && o.list.as_ref().is_some_and(|(_, left)| left.contains(c))
            {
                o.todo.entry(*c).or_insert(Todo { not_before: now, after: None, under_way: None });
            }
            self.not_had(&a.from, c, now, true);
        }
        self.stayed.push((a.from, stayed));
        a
    }

    /// What stayed as it is here since the last call, whatever they said who gave it ([`Now::behind`]).
    pub fn take_stayed(&mut self) -> Vec<(MemberKey, BTreeSet<CellKey>)> {
        std::mem::take(&mut self.stayed)
    }

    /// `a` went in, or this player's own counts: either way its giver needn't be asked again for what both are in.
    fn asked_beside(&mut self, a: &Answer) {
        for (c, _) in &a.places {
            if let Some(s) = self.shared.get_mut(&(*c, a.from)).filter(|s| a.at >= s.since) {
                s.done = true;
            }
        }
    }

    /// What is to be asked for now. `may_ask`: whether nothing is under way to somebody, and they haven't sent too much lately.
    pub fn next(&mut self, n: &Now<'_>, may_ask: &mut dyn FnMut(&MemberKey) -> bool) -> Vec<Do> {
        let mut out = Vec::new();
        self.look_who(n);
        self.late(n);
        self.needed(n, &mut out);
        self.share(n, &mut out);
        for (m, o) in &mut self.of {
            for failed in [false, true] {
                let cells =
                    if !o.todo.is_empty() && may_ask(m) { o.to_fetch(n.now, failed, self.states) } else { Vec::new() };
                if cells.is_empty() {
                    continue;
                }
                for c in &cells {
                    let again = Todo { not_before: n.now.plus(SOON), after: None, under_way: Some(n.now.plus(COMES)) };
                    o.todo.insert(*c, again);
                }
                out.push(Do::Fetch { of: *m, cells });
            }
            // What comes now is as of the last list or soon after, and says nothing of a newer one. One that failed before holds up nothing.
            let comes = o.on.is_none() && !o.hurry && o.is_under_way(false);
            if n.now >= o.next && !(comes && n.now < o.asked.plus(COMES)) && may_ask(m) {
                if comes {
                    let left = o.list.as_ref().map_or(0, |(_, left)| left.len());
                    crate::out!(
                        "regions: {left} places of {} haven't come in {} s; they are asked for a new list all the same",
                        crate::leave::player(*m),
                        COMES.as_secs()
                    );
                }
                out.push(Do::Ask { of: *m, since: o.since, on: o.on });
                (o.asked, o.next, o.hurry) = (n.now, n.now.plus(IDLE), false);
                self.counts.asked += 1;
            }
        }
        out
    }

    /// Whoever has a place somewhere is asked, but not whoever stands where this player does: they have nothing else. If both are everywhere that holds as soon as
    /// all of theirs from before this player came is in. Once all began anew they may, where nobody is, so they are asked for that once.
    fn look_who(&mut self, n: &Now<'_>) {
        let own = n.all.range(&n.me).and_then(Range::centres);
        let all_since = n.all.range(&n.me).filter(|r| r.is_everywhere()).map(Range::signed_at);
        self.of.retain(|m, o| {
            let stays = n.linked.contains(m);
            if !stays && let Some(f) = o.since {
                // Somebody whose link is only gone for a while goes on from there.
                self.since.insert(*m, f);
            }
            stays
        });
        for (m, range) in n.all.ranges().filter(|(m, _)| **m != n.me && n.linked.contains(m)) {
            let since = &mut self.since;
            let o = self.of.entry(*m).or_insert_with(|| Of {
                since: since.remove(m),
                on: None,
                list: None,
                all: None,
                todo: BTreeMap::new(),
                failed: BTreeMap::new(),
                asked: n.now,
                // Not all at once.
                next: n.now.plus(Duration::from_millis(4 * u64::from(m.0[0]))),
                hurry: false,
                range: range.clone(),
                last: Frame(0),
            });
            if o.range != *range {
                // They may have been the last one where they were, and somebody may come there.
                o.range = range.clone();
                o.next = o.next.min(o.asked.plus(BUSY));
            }
            let is_asked = self.anew.is_some() && o.since.is_none();
            let has_all = range.is_everywhere() && all_since.is_some_and(|since| o.since >= Some(since));
            if (has_all || range.centres().is_some() && range.centres() == own) && !o.hurry && !is_asked {
                o.next = o.next.max(n.now.plus(SOON));
            }
        }
    }

    /// What was waited for too long is asked for again.
    fn late(&mut self, n: &Now<'_>) {
        let is_late = |t: &Todo| t.under_way.is_some_and(|until| n.now >= until);
        let late = |(m, o): (&MemberKey, &Of)| {
            let cells = o.todo.iter().filter(|(_, t)| is_late(t));
            cells.map(|(c, _)| (*m, *c)).collect::<Vec<_>>()
        };
        for (m, c) in self.of.iter().flat_map(late).collect::<Vec<_>>() {
            self.not_had(&m, &c, n.now, false);
        }
        for w in self.wanted.values_mut() {
            if w.of.is_some() && w.not_before.is_some_and(|t| n.now >= t) {
                w.not.extend(w.of.take());
            }
        }
    }

    /// What is needed now, from whoever is there, the one who is there longest first; and if nobody is, from anybody. Once all of them have said that
    /// they haven't got it, they are asked anew after a moment.
    fn needed(&mut self, n: &Now<'_>, out: &mut Vec<Do>) {
        let mut of: BTreeMap<MemberKey, Vec<CellKey>> = BTreeMap::new();
        for w in self.wanted.values_mut() {
            if let Some(after) = w.came.take() {
                (w.of, w.not_before) = (None, Some(n.now.plus(after)));
            }
            w.stands(n.now);
        }
        // Also of those for which nobody can be asked, or nobody has room: else they would stay on their way for good (@chunks-reviewer).
        for (_, w) in self.wanted.iter_mut().filter(|(c, _)| !n.is_mine(c)) {
            w.first.get_or_insert(n.now);
        }
        for (c, w) in self.wanted.iter_mut().filter(|(c, w)| w.of.is_none() && !n.has_it(c)) {
            if w.not_before.is_some_and(|t| n.now < t) {
                continue;
            }
            let has_newer =
                |m: &MemberKey| w.had.get(m).is_none_or(|at| self.states.is_none_or(|s| s.is_newer_than(*at)));
            let may_have = |m: &MemberKey| n.linked.contains(m) && !w.not.contains(m) && has_newer(m);
            let there = n.all.in_cell(c).filter(|(m, _)| may_have(m));
            let first = there.min_by_key(|(m, since)| (*since, *m)).map(|(m, _)| m);
            let Some(m) = first.or_else(|| n.linked.iter().find(|m| **m != n.me && may_have(m)).copied()) else {
                // Whoever has given it is asked as soon as they have a newer state, and those who couldn't say after that.
                let waits = n.linked.iter().any(|m| *m != n.me && !w.not.contains(m));
                if !waits {
                    w.not.clear();
                }
                w.not_before = Some(n.now.plus(if waits { SOON / 4 } else { SOON }));
                continue;
            };
            let cells = of.entry(m).or_default();
            if cells.len() < AT_ONCE {
                cells.push(*c);
                (w.of, w.not_before) = (Some(m), Some(n.now.plus(COMES / 4)));
            }
        }
        out.extend(of.into_iter().map(|(of, cells)| Do::Fetch { of, cells }));
    }
}

impl Wanted {
    /// It came as this. How many times as long it is waited until it is asked for again: the longer, the more often it was the same. Where nothing changes there is nothing to hurry for, and
    /// as long as something does, it comes as soon as ever.
    fn comes_as(&mut self, is: &PlaceIs) -> u32 {
        let (PlaceIs::Here(h) | PlaceIs::Guess(h)) = is else { return 1 };
        let same = self.last.filter(|(was, _)| was == h).map_or(0, |(_, n)| n + 1);
        self.last = Some((*h, same));
        1 << same.saturating_sub(1).min(4)
    }

    /// One that is wanted as of a certain frame is only waited for: it is over once the giver has that state, so there are no longer pauses. Nor once a wish has stopped rising, as when whatever
    /// leant there has come to rest. Only one that rises with every step may go on for ever.
    fn stands(&mut self, now: HostTime) {
        let since = self.stood.filter(|(f, _)| *f == self.up_to).unwrap_or((self.up_to, now));
        self.stood = Some(since);
        if now >= since.1.plus(SOON / 2)
            && self.of.is_none()
            && let Some((_, n @ 2..)) = &mut self.last
        {
            *n = 0;
            self.not_before = self.not_before.map(|t| t.min(now.plus(self.pause)));
        }
    }
}

impl Of {
    /// Whether any of those that have `failed` before, or of the others, was asked for and hasn't come.
    fn is_under_way(&self, failed: bool) -> bool {
        self.todo.iter().any(|(c, t)| t.under_way.is_some() && self.failed.contains_key(c) == failed)
    }

    /// The next question for those that have `failed` before, or for the others: nothing while one is under way. First those that failed least, and of these whichever waits longest.
    fn to_fetch(&self, now: HostTime, failed: bool, states: Option<States>) -> Vec<CellKey> {
        if failed && self.failed.is_empty() || self.is_under_way(failed) {
            return Vec::new();
        }
        let of = |c: &CellKey| self.failed.get(c).copied().unwrap_or(0);
        let has_newer = |t: &Todo| t.after.is_none_or(|at| states.is_none_or(|s| s.is_newer_than(at)));
        let due = self.todo.iter().filter(|(c, t)| (of(c) > 0) == failed && now >= t.not_before && has_newer(t));
        let mut due: Vec<(u32, HostTime, CellKey)> = due.map(|(c, t)| (of(c), t.not_before, *c)).collect();
        due.sort_unstable();
        let least = due.first().map_or(0, |d| d.0);
        let most = (AT_ONCE >> (2 * least).min(31)).max(1);
        due.into_iter().take_while(|d| d.0 == least).take(most).map(|d| d.2).collect()
    }

    /// Once a list is complete and all in it is in here, so is all of theirs up to its frame: `from`'s. Nothing if that was said before: they had no newer common state yet.
    fn moves_on(&mut self, from: MemberKey) -> Option<Answer> {
        if self.on.is_some() {
            return None;
        }
        let (at, _) = self.list.take_if(|(_, left)| left.is_empty())?;
        self.failed.clear();
        let since = self.since.unwrap_or(Frame(0));
        self.since = self.since.max(Some(at));
        let word = Answer { from, at, since: Some(since), places: Vec::new(), also: Vec::new(), bytes: Vec::new() };
        (since < at).then_some(word)
    }
}

/// This player is about to leave the game, and waits until somebody else has all that only they had.
#[derive(Clone, Copy, Debug)]
pub struct Leaving {
    /// Since when, and at which frame: only a state from after it has what was done just before.
    since: HostTime,
    pub from: Frame,
    said: Option<HostTime>,
}

impl Leaving {
    pub fn new(now: HostTime, frame: Frame) -> Leaving {
        Leaving { since: now, from: frame, said: None }
    }

    /// Whether it takes too long.
    pub fn is_over(&self, now: HostTime) -> bool {
        now >= self.since.plus(LEAVES)
    }

    /// Whether they may go: one of `linked` has all of it, or nobody asks, or it takes too long. Meanwhile they are to be asked.
    pub fn may_go(&mut self, x: &mut Exchange, line: LineId, linked: &[MemberKey], now: HostTime) -> bool {
        let has_all = |m: &MemberKey| x.has(m) >= Some(self.from);
        if linked.is_empty() || self.is_over(now) || linked.iter().any(has_all) {
            return true;
        }
        if now >= self.since.plus(NOBODY) && linked.iter().all(|m| x.has(m).is_none()) {
            return true;
        }
        if self.said.is_none_or(|said| now >= said.plus(SOON)) {
            self.said = Some(now);
            linked.iter().for_each(|m| x.call(line, *m));
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::Pos;
    use pe_seams::presence::{Centres, ORDINARY, Reach};

    use super::*;

    const ME: MemberKey = MemberKey([1; 32]);
    const ANA: MemberKey = MemberKey([2; 32]);
    const BEN: MemberKey = MemberKey([3; 32]);

    fn s(secs: f64) -> HostTime {
        HostTime((secs * 1e9) as i64)
    }

    /// Who stands where along x.
    fn present_at(of: &[(MemberKey, f64)]) -> Presences {
        let mut p = Presences::default();
        p.set_reach(Reach::Cells(2), [], Frame(0));
        for (who, x) in of {
            let at = Pos::ORIGIN.checked_add(pe_seams::Offset([x + 1.0, 1.0, 1.0])).expect("in range");
            p.sign(*who, Centres::of(at, ORDINARY).expect("a place"), true, Frame(1), 60).expect("there");
        }
        p
    }

    /// The cell of 32 m that lies so many of them along x.
    fn cell(n: i128) -> CellKey {
        CellKey { level: ORDINARY, c: [n, 0, 0] }
    }

    fn is(n: i128, hash: u8) -> CellIs {
        CellIs { cell: cell(n), hash: Hash([hash; 32]), sure: true }
    }

    struct Game {
        x: Exchanging,
        all: Presences,
        world: BTreeMap<CellKey, Hash>,
        linked: Vec<MemberKey>,
        unheard: Vec<(CellKey, MemberKey, Frame)>,
        old: BTreeSet<CellKey>,
        coming: BTreeSet<CellKey>,
        /// What is another here since it was stated.
        changed: BTreeSet<CellKey>,
        behind: BTreeSet<MemberKey>,
    }

    impl Game {
        /// This player at the origin, Ana 100 cells away, Ben 200.
        fn new() -> Game {
            let all = present_at(&[(ME, 0.0), (ANA, 3200.0), (BEN, 6400.0)]);
            let world = (90..110).chain(190..210).map(|n| (cell(n), Hash([1; 32]))).collect();
            Game {
                x: Exchanging::default(),
                all,
                world,
                linked: vec![ANA, BEN],
                unheard: Vec::new(),
                old: BTreeSet::new(),
                coming: BTreeSet::new(),
                changed: BTreeSet::new(),
                behind: BTreeSet::new(),
            }
        }

        fn with<T>(&mut self, now: f64, f: impl FnOnce(&mut Exchanging, &Now<'_>) -> T) -> T {
            let world = &self.world;
            let n = Now {
                me: ME,
                now: s(now),
                linked: &self.linked,
                all: &self.all,
                held: &|r| world.keys().filter(|c| r.holds(c)).copied().collect(),
                unheard: &|_| self.unheard.clone(),
                old: &|c| self.old.contains(c),
                coming: &|r| self.coming.iter().copied().filter(|c| r.holds(c)).collect(),
                behind: &self.behind,
            };
            f(&mut self.x, &n)
        }

        fn hear(&mut self, now: f64, e: ExchangeEvent) -> Option<Answer> {
            let (world, changed) = (self.world.clone(), self.changed.clone());
            let is = |c: &CellKey| (*c, world.get(c).copied().unwrap_or_default());
            self.with(now, |x, n| x.hear(n, e, &mut |of| of.iter().filter(|c| !changed.contains(c)).map(is).collect()))
        }

        /// What is in here of `a`, and up to where that is all of its giver's.
        fn goes_in(&mut self, a: &Answer) -> Option<(Option<Frame>, Frame)> {
            self.x.is_in(a).map(|a| (a.since, a.at))
        }

        fn next(&mut self, now: f64) -> Vec<Do> {
            self.with(now, |x, n| x.next(n, &mut |_| true))
        }

        fn says(&mut self, now: f64, from: MemberKey, at: u64, all: bool, cells: &[CellIs]) -> Option<Answer> {
            let says = SaysChanged { at: Frame(at), all, more: false, cells: cells.to_vec() };
            self.hear(now, ExchangeEvent::Says { from, says })
        }

        fn came(&mut self, now: f64, from: MemberKey, at: u64, cells: &[(CellKey, Says)]) -> Option<Answer> {
            let any = cells.iter().any(|(_, s)| matches!(s, Says::Here(_) | Says::Guess(_)));
            let bytes: &[u8] = if any { &[1] } else { &[] };
            self.with(now, |x, n| x.came(n, (from, Frame(at)), cells, bytes, true))
        }

        fn nobody_gives(&self, now: f64) -> Vec<CellKey> {
            self.x.nobody_gives(&self.all, (&ME, &self.linked), s(now))
        }

        fn since(&self, of: &MemberKey) -> Option<Frame> {
            self.x.have().get(of).copied()
        }
    }

    fn asks(todo: &[Do], who: MemberKey) -> Option<Option<Frame>> {
        todo.iter().find_map(|d| match d {
            Do::Ask { of, since, .. } if *of == who => Some(*since),
            _ => None,
        })
    }

    fn fetches(todo: &[Do], who: MemberKey) -> Vec<CellKey> {
        let of = |d: &Do| match d {
            Do::Fetch { of, cells } if *of == who => cells.clone(),
            _ => Vec::new(),
        };
        todo.iter().flat_map(of).collect()
    }

    /// Whoever has only just come is told soon what the others did since then, also if nothing had changed anywhere before: until then a door beside them that looks around itself is a guess. Red with
    /// the next question half a minute later.
    #[test]
    fn whoever_has_just_come_asks_again_soon() {
        for (at, next) in [(100, BUSY), (300, IDLE)] {
            let mut g = Game::new();
            g.all = present_at(&[(ANA, 3200.0), (BEN, 6400.0)]);
            let here = Pos::ORIGIN.checked_add(pe_seams::Offset([1.0; 3])).expect("in range");
            g.all.sign(ME, Centres::of(here, ORDINARY).expect("a place"), true, Frame(200), 60).expect("there");
            let asked = (1..=8).map(|n| 0.25 * f64::from(n)).find(|t| asks(&g.next(*t), ANA).is_some());
            let asked = asked.expect("she is asked");
            let _ = g.says(asked, ANA, at, false, &[]);
            let again = (1..=70).map(|n| asked + 0.5 * f64::from(n)).find(|t| asks(&g.next(*t), ANA).is_some());
            let after = again.expect("she is asked again") - asked;
            assert!((after - next.as_secs_f64()).abs() <= 1.0, "as of {at}: {after} s");
        }
    }

    /// (Point 30) A list as of a frame up to which not everybody's actions are here waits whole, and is compared only once they are. Red if only the answer to it waits: what was the same by then
    /// goes in though it isn't any more.
    #[test]
    fn a_list_is_compared_only_once_everything_up_to_it_is_here() {
        let mut g = Game::new();
        g.next(1.0);
        g.next(2.0);
        let says = SaysChanged { at: Frame(600), all: false, more: false, cells: vec![is(100, 1)] };
        let list = ExchangeEvent::Says { from: ANA, says };
        assert_eq!(g.x.due(Frame(599), vec![list.clone(), ExchangeEvent::Calls { by: BEN }]).len(), 1, "it waits");
        assert!(g.x.due(Frame(599), Vec::new()).is_empty(), "and waits");
        assert_eq!(g.x.due(Frame(600), Vec::new()).first(), Some(&list), "and is heard");
        assert!(g.x.due(Frame(700), Vec::new()).is_empty(), "once");
        assert!(g.x.due(Frame(599), vec![list]).is_empty());
        g.x.goes_back(&BTreeMap::new());
        assert!(g.x.due(Frame(700), Vec::new()).is_empty(), "it is of the world from before");
    }

    /// (`regions/101`) Ana's places were all in here up to frame 600, and then all begin anew from 700 on, each with another version. So she is asked for all there is; a list from before that is thrown away and
    /// asked for again; and of the next one what is another here is fetched. Red if it goes on from 600, or with the older list taken.
    #[test]
    fn once_all_begin_anew_everything_is_compared_again() {
        let mut g = Game::new();
        assert!((1..=8).any(|n| asks(&g.next(0.25 * f64::from(n)), ANA).is_some()));
        let a = g.says(2.0, ANA, 600, false, &[]).expect("a word");
        assert!(g.goes_in(&a).is_some() && g.since(&ANA) == Some(Frame(600)));
        g.x.begins_anew(Frame(700));
        let again = |g: &mut Game, from: f64| {
            (1..=8).map(|n| from + 0.25 * f64::from(n)).find_map(|t| asks(&g.next(t), ANA).map(|since| (t, since)))
        };
        let (t, since) = again(&mut g, 3.0).expect("she is asked");
        assert_eq!(since, None, "for all there is");
        assert!(g.says(t, ANA, 600, true, &[is(100, 9)]).is_none() && fetches(&g.next(t), ANA).is_empty());
        assert_eq!(g.since(&ANA), None);
        let (t, since) = again(&mut g, t).expect("and again");
        assert_eq!(since, None);
        g.says(t, ANA, 720, false, &[is(99, 1), is(100, 9)]);
        assert_eq!(fetches(&g.next(t), ANA), [cell(100)]);
    }

    /// (@chunks-reviewer, @shader-reviewer) Ana changed something in a place and left, and this player is in it by the time her list comes, which names it: they came after the frame of the list,
    /// or before and still have the old copy. It is fetched, and her word isn't in before that; so too if nothing is left there and she tells all there is. Of a place whose state they have
    /// followed she has nothing to say. Red with every place left out that this player is in, and with only one of the two looked at.
    #[test]
    fn a_place_that_this_player_came_to_since_is_fetched() {
        for all in [false, true] {
            for (came, old, fetched) in [(700, true, true), (700, false, true), (500, true, true), (500, false, false)]
            {
                let mut g = Game::new();
                g.all = present_at(&[(ANA, 3200.0), (BEN, 6400.0)]);
                let at = Pos::ORIGIN.checked_add(pe_seams::Offset([3201.0, 1.0, 1.0])).expect("in range");
                g.all.sign(ME, Centres::of(at, ORDINARY).expect("a place"), true, Frame(came), 60).expect("there");
                assert!(g.with(1.0, |_, n| n.is_mine(&cell(100))));
                if old {
                    g.old.insert(cell(100));
                }
                g.next(1.0);
                g.next(2.0);
                let list: Vec<CellIs> = match all {
                    true => (90..110).filter(|n| *n != 100).map(|n| is(n, 1)).collect(),
                    false => vec![is(100, 2)],
                };
                let what = format!("all {all}, since {came}, old {old}");
                let a = g.says(2.1, ANA, 600, all, &list).expect("an answer");
                let word = g.goes_in(&a);
                let asked = fetches(&g.next(2.2), ANA);
                if !fetched {
                    assert_eq!((word, asked), (Some((Some(Frame(0)), Frame(600))), vec![]), "{what}");
                    continue;
                }
                assert_eq!((word, asked), (None, vec![cell(100)]), "{what}");
                let hash = if all { Hash::ZERO } else { Hash([2; 32]) };
                let one = g.came(2.3, ANA, 600, &[(cell(100), Says::Here(hash))]).expect("it came");
                assert_eq!(g.goes_in(&one), Some((Some(Frame(0)), Frame(600))), "{what}");
            }
        }
    }

    /// (@engine-architect) This player's last statement has a place as Ana has it, but it is another here since: hers is fetched. Red with the statement taken for what is here: "the same" would
    /// speak of what is gone.
    #[test]
    fn a_place_that_changed_here_since_it_was_stated_is_fetched() {
        for changed in [false, true] {
            let mut g = Game::new();
            g.next(1.0);
            g.next(2.0);
            if changed {
                g.changed.insert(cell(100));
            }
            let a = g.says(2.1, ANA, 600, false, &[is(100, 1)]).expect("an answer");
            let same = if changed { vec![] } else { vec![(cell(100), PlaceIs::Same)] };
            assert_eq!(a.places, same);
            assert_eq!(fetches(&g.next(2.2), ANA), if changed { vec![cell(100)] } else { vec![] });
        }
    }

    /// Ana names all there is, and a place that is still on its way here isn't in it: it is empty at hers. It is asked for as well, though nothing of it is here: an older answer could still bring
    /// what she has taken away since, and with her word in it would count as right. Red with only those places looked at that hold something here.
    #[test]
    fn a_place_on_its_way_that_somebody_doesnt_name_is_asked_for() {
        let mut g = Game::new();
        g.world.remove(&cell(100));
        g.coming.insert(cell(100));
        g.next(1.0);
        g.next(2.0);
        let list: Vec<CellIs> = (90..110).filter(|n| *n != 100).map(|n| is(n, 1)).collect();
        let a = g.says(2.1, ANA, 600, true, &list).expect("an answer");
        assert_eq!((g.goes_in(&a), fetches(&g.next(2.2), ANA)), (None, vec![cell(100)]));
        let one = g.came(2.3, ANA, 600, &[(cell(100), Says::Here(Hash::ZERO))]).expect("it came");
        assert_eq!(g.goes_in(&one), Some((Some(Frame(0)), Frame(600))));
    }

    /// What differs is fetched, what is the same is right as of then, and "since" goes on only once all that was named is in. Red with it going on
    /// at once: whatever couldn't be had would never be named again.
    #[test]
    fn since_goes_on_once_everything_is_in() {
        let mut g = Game::new();
        g.next(1.0);
        assert_eq!(asks(&g.next(2.0), ANA), Some(None));
        let same = g.says(2.1, ANA, 360, false, &[is(100, 1), is(101, 2), is(102, 2)]).expect("one is right");
        assert_eq!((same.from, same.at, &same.places[..]), (ANA, Frame(360), &[(cell(100), PlaceIs::Same)][..]));
        assert!(same.is_well_formed() && g.goes_in(&same).is_none() && g.since(&ANA).is_none());
        assert_eq!(fetches(&g.next(2.2), ANA), [cell(101), cell(102)]);
        assert!(fetches(&g.next(2.3), ANA).is_empty(), "they are on their way");
        let here = Says::Here(Hash([2; 32]));
        let one = g.came(2.4, ANA, 480, &[(cell(101), here), (cell(102), Says::NotWhole)]).expect("one came");
        assert_eq!(one.places, [(cell(101), PlaceIs::Here(Hash([2; 32])))]);
        assert_eq!((g.goes_in(&one), g.since(&ANA)), (None, None));
        assert!(fetches(&g.next(3.0), ANA).is_empty(), "not at once");
        assert_eq!(fetches(&g.next(4.5), ANA), [cell(102)]);
        let other = g.came(4.6, ANA, 600, &[(cell(102), here)]).expect("the other one");
        assert_eq!(g.goes_in(&other), Some((Some(Frame(0)), Frame(360))));
        assert_eq!(g.since(&ANA), Some(Frame(360)));
        assert_eq!(asks(&g.next(7.1), ANA), Some(Some(Frame(360))), "something is going on there");
        let nothing = g.says(7.2, ANA, 720, false, &[]).expect("an answer");
        assert_eq!(g.since(&ANA), Some(Frame(360)), "once it goes in");
        assert_eq!(g.goes_in(&nothing), Some((Some(Frame(360)), Frame(720))));
        assert_eq!((asks(&g.next(20.0), ANA), asks(&g.next(37.2), ANA)), (None, Some(Some(Frame(720)))), "an idle one");
    }

    /// Ben is silent, and this player stands where he was, beside Ana. She is asked once how she has it, again if nothing comes, and again if what came is from before both were
    /// there; and not any more once he is heard. Red with nobody asked, or with somebody asked over and over.
    #[test]
    fn whoever_stands_beside_one_at_a_silent_player_s_place_is_asked_once() {
        let mut g = Game::new();
        g.unheard = vec![(cell(0), ANA, Frame(400))];
        assert!(fetches(&g.next(1.0), ANA).is_empty(), "everybody is heard");
        g.linked = vec![ANA];
        assert_eq!(fetches(&g.next(2.0), ANA), [cell(0)]);
        assert!(fetches(&g.next(4.0), ANA).is_empty(), "it is on its way");
        assert_eq!(fetches(&g.next(8.0), ANA), [cell(0)], "nothing came");
        let guess = [(cell(0), Says::Guess(Hash([3; 32])))];
        for (at, asked) in [(360, true), (480, false)] {
            let a = g.came(8.5, ANA, at, &guess).expect("her guess");
            g.with(8.5, |x, _| x.asked_beside(&a));
            assert_eq!(!fetches(&g.next(at as f64 / 20.0), ANA).is_empty(), asked, "{at}");
        }
        g.unheard = vec![(cell(0), ANA, Frame(900))];
        assert_eq!(fetches(&g.next(40.0), ANA), [cell(0)], "she went and came again");
        g.linked = vec![ANA, BEN];
        g.next(41.0);
        assert!(g.x.shared.is_empty());
    }

    /// Two questions are under way to the same player, and only one is answered: what the other one was about is asked for again. Red with one time for both.
    #[test]
    fn a_question_that_is_lost_beside_another_is_asked_again() {
        let mut g = Game::new();
        g.next(2.0);
        g.says(2.1, ANA, 360, false, &[is(100, 2)]);
        assert_eq!(fetches(&g.next(2.2), ANA), [cell(100)]);
        g.x.want(&[(cell(105), Frame(300))].into());
        assert_eq!(fetches(&g.next(2.3), ANA), [cell(105)]);
        let now = g.came(2.4, ANA, 360, &[(cell(105), Says::Here(Hash([1; 32])))]).expect("the one that was needed");
        g.goes_in(&now);
        g.x.want(&BTreeMap::new());
        assert!(fetches(&g.next(21.0), ANA).is_empty() && g.since(&ANA).is_none());
        // A new list in between changes nothing.
        g.says(21.5, ANA, 1080, false, &[is(100, 2)]);
        assert!(fetches(&g.next(22.3), ANA).is_empty(), "too late by now, and asked for again in a moment");
        assert_eq!(fetches(&g.next(24.4), ANA), [cell(100)]);
        let came = g.came(24.5, ANA, 1440, &[(cell(100), Says::Here(Hash([2; 32])))]).expect("it came");
        assert_eq!(g.goes_in(&came), Some((Some(Frame(0)), Frame(1080))));
    }

    /// Ana names 90 places, and one of them she can never give: whatever is asked for together with it doesn't come either. All others are in here within a few seconds, and from then on that one is
    /// asked for alone, also after a new list. While it is under way, what is new comes all the same. Red with those that failed asked for together again, with what failed forgotten with a new
    /// list, and with one question at a time for both.
    #[test]
    fn a_place_that_never_comes_only_stops_itself() {
        let bad = cell(103);
        let mut g = Game::new();
        g.next(2.0);
        let list: Vec<CellIs> = (100..190).map(|n| is(n, 2)).collect();
        g.says(2.1, ANA, 360, false, &list);
        let mut came: BTreeSet<CellKey> = BTreeSet::new();
        let mut done = None;
        for tick in 0..200u64 {
            let now = 2.2 + 0.1 * tick as f64;
            // Ten seconds on she tells anew: all of it, since her word isn't in.
            if tick == 100 {
                g.says(now, ANA, 960, false, &list);
                came.clear();
            }
            for one in g.next(now) {
                let cells = fetches(&[one], ANA);
                assert!(!cells.contains(&bad) || tick < 80 || cells == [bad], "at {now}: {}", cells.len());
                let word = if cells.contains(&bad) { Says::NotWhole } else { Says::Here(Hash([2; 32])) };
                let says: Vec<(CellKey, Says)> = cells.iter().map(|c| (*c, word)).collect();
                if let Some(a) = g.came(now + 0.05, ANA, 360 + 6 * tick, &says) {
                    came.extend(&cells);
                    assert_eq!(g.goes_in(&a), None, "the word waits");
                }
            }
            if came.len() == 89 && done.is_none() {
                done = Some(now);
            }
        }
        assert!(done.is_some_and(|t| t < 11.0) && came.len() == 89, "{done:?}, {}", came.len());
        // She says nothing at all to the question for it, and names a new one.
        assert_eq!(fetches(&g.next(30.0), ANA), [bad]);
        g.says(30.1, ANA, 1800, false, &[is(103, 2), is(195, 2)]);
        assert_eq!(fetches(&g.next(30.2), ANA), [cell(195)]);
        let last = g.came(30.3, ANA, 1800, &[(cell(195), Says::Here(Hash([2; 32])))]).expect("it came");
        assert_eq!(g.goes_in(&last), None);
        let at_last = g.came(30.4, ANA, 1800, &[(bad, Says::Here(Hash([2; 32])))]).expect("it came");
        assert_eq!(g.goes_in(&at_last), Some((Some(Frame(0)), Frame(1800))));
    }

    /// Ana is asked for a new list only once what the last one named has come, or 20 seconds after it was asked for: what comes is as of the old one, and with a new list every five seconds a place
    /// that changes all the time and takes six to come would never be in. Whoever leaves is asked at once. And what came as of before a new list is asked for again. Red with the new list asked for
    /// after five seconds, with no end to the waiting, and with such a place forgotten until the next list.
    #[test]
    fn a_new_list_waits_for_what_is_under_way() {
        let mut g = Game::new();
        g.next(1.0);
        assert!(asks(&g.next(2.0), ANA).is_some());
        g.says(2.1, ANA, 360, false, &[is(100, 2)]);
        assert_eq!(fetches(&g.next(2.2), ANA), [cell(100)]);
        for now in [7.1, 8.0] {
            assert_eq!(asks(&g.next(now), ANA), None, "{now}");
        }
        let one = g.came(8.1, ANA, 370, &[(cell(100), Says::Here(Hash([2; 32])))]).expect("it came");
        assert_eq!(g.goes_in(&one), Some((Some(Frame(0)), Frame(360))));
        assert_eq!(asks(&g.next(8.2), ANA), Some(Some(Frame(360))), "now it is time");
        // Another one takes too long.
        g.says(8.3, ANA, 720, false, &[is(100, 3), is(101, 3)]);
        assert_eq!(fetches(&g.next(8.4), ANA), [cell(100), cell(101)]);
        assert_eq!(asks(&g.next(28.1), ANA), None);
        assert_eq!(asks(&g.next(28.3), ANA), Some(Some(Frame(360))));
        g.says(28.35, ANA, 1800, false, &[is(100, 4), is(101, 4)]);
        let both = [cell(100), cell(101)].map(|c| (c, Says::Here(Hash([3; 32]))));
        let old = g.came(28.36, ANA, 730, &both).expect("as of the list before");
        assert_eq!(g.goes_in(&old), None);
        assert_eq!(fetches(&g.next(28.37), ANA), [cell(100), cell(101)]);
        // She is about to leave.
        g.hear(28.5, ExchangeEvent::Calls { by: ANA });
        assert_eq!(asks(&g.next(28.6), ANA), Some(Some(Frame(360))));
    }

    /// (@chunks-reviewer) A return goes in, and what Ana had said since its frame doesn't count any more. She is asked again from where her word stands in this world, and what was to be fetched from her
    /// by the world from before is asked for only once she names it again. Red with "since" left where it was: what was thrown out never came again.
    #[test]
    fn after_a_return_it_is_asked_again_from_before_it() {
        for word in [None, Some(Frame(240))] {
            let mut g = Game::new();
            g.next(1.0);
            g.next(2.0);
            let same = g.says(2.1, ANA, 360, false, &[is(100, 1)]).expect("it is right");
            assert_eq!(g.goes_in(&same), Some((Some(Frame(0)), Frame(360))));
            assert_eq!(g.since(&ANA), Some(Frame(360)));
            g.next(7.1);
            // Another one there than here, and it is to be fetched.
            g.says(7.2, ANA, 720, false, &[is(101, 2)]);
            g.x.goes_back(&word.map(|f| (ANA, f)).into_iter().collect());
            assert_eq!(g.since(&ANA), word);
            let next = g.next(13.0);
            assert_eq!((asks(&next, ANA), fetches(&next, ANA)), (Some(word), vec![]));
            // She names both again, and only then does it go on.
            let same = g.says(13.1, ANA, 840, false, &[is(100, 1), is(101, 2)]).expect("one is right");
            assert_eq!((g.goes_in(&same), g.since(&ANA)), (None, word));
            assert_eq!(fetches(&g.next(13.2), ANA), [cell(101)]);
        }
    }

    /// What is the same here is on the list until that is in, too. Red with it struck off at once: if it couldn't go in, "since" would go past it.
    #[test]
    fn what_is_the_same_counts_only_once_it_is_in() {
        let mut g = Game::new();
        g.next(2.0);
        let same = g.says(2.1, ANA, 360, false, &[is(100, 1), is(101, 2)]).expect("one is the same");
        assert_eq!(fetches(&g.next(2.2), ANA), [cell(101)]);
        g.with(2.3, |x, n| x.is_out(n, &same));
        let one = g.came(2.4, ANA, 360, &[(cell(101), Says::Here(Hash([2; 32])))]).expect("one came");
        assert_eq!((g.goes_in(&one), g.since(&ANA)), (None, None));
        assert_eq!(fetches(&g.next(4.5), ANA), [cell(100)]);
        let other = g.came(4.6, ANA, 360, &[(cell(100), Says::Here(Hash([1; 32])))]).expect("the other one");
        assert_eq!(g.goes_in(&other), Some((Some(Frame(0)), Frame(360))));
    }

    /// (The lost marks' game, @chunks-reviewer) A place is on its way for this player, and empty at Ana's. If hers is on its way too, she isn't sure of it: that lifts nothing here, and nobody waits for it either, so her
    /// word up to there is in all the same. If she is sure, there is nothing in it. Red with this player's own place left out as not the same: as long as nobody had it, each would hold back the other's word.
    #[test]
    fn a_place_that_both_lack_is_no_word_and_holds_none_back() {
        for sure in [false, true] {
            let mut g = Game::new();
            g.world.remove(&cell(100));
            g.coming.insert(cell(100));
            g.next(1.0);
            g.next(2.0);
            let hers = CellIs { sure, ..is(100, 0) };
            let a = g.says(2.1, ANA, 600, false, &[hers]).expect("an answer");
            assert_eq!(a.places, if sure { vec![(cell(100), PlaceIs::Same)] } else { vec![] });
            assert_eq!(fetches(&g.next(2.2), ANA), []);
            assert_eq!(g.goes_in(&a), Some((Some(Frame(0)), Frame(600))), "sure: {sure}");
        }
    }

    /// Who stands just where this player does has nothing else to tell, but whoever leaves goes only once they were asked. Red with that put off as well:
    /// they would wait until it takes too long.
    #[test]
    fn whoever_leaves_beside_this_player_is_asked_at_once() {
        let mut g = Game::new();
        g.all = present_at(&[(ME, 0.0), (ANA, 0.0), (BEN, 6400.0)]);
        g.next(1.0);
        assert_eq!((asks(&g.next(3.0), ANA), asks(&g.next(3.1), ANA)), (None, None));
        g.hear(3.2, ExchangeEvent::Calls { by: ANA });
        assert_eq!(asks(&g.next(3.3), ANA), Some(None));
        assert_eq!(asks(&g.next(9.0), ANA), None);
    }

    /// If somebody doesn't know any more what they told last, they tell everything, and what is empty at theirs isn't among it. Red with that left out:
    /// what they deleted would stay here.
    #[test]
    fn what_became_empty_is_fetched_too() {
        let mut g = Game::new();
        g.next(2.0);
        let there: Vec<CellIs> = (90..110).filter(|n| *n != 100).map(|n| is(n, 1)).collect();
        let same = g.says(2.1, ANA, 360, true, &there).expect("the others are the same");
        assert_eq!(g.goes_in(&same), None);
        assert_eq!(fetches(&g.next(2.2), ANA), [cell(100)]);
        let empty = g.came(2.3, ANA, 360, &[(cell(100), Says::Here(Hash::ZERO))]).expect("nothing lies there");
        assert_eq!(g.goes_in(&empty), Some((Some(Frame(0)), Frame(360))));
        assert_eq!(g.since(&ANA), Some(Frame(360)));
        // As of the same frame once more: it is no word that anybody needs, and none that a replica would take.
        let again = g.says(9.0, ANA, 360, false, &[]).expect("an answer");
        assert_eq!((g.goes_in(&again), g.since(&ANA)), (None, Some(Frame(360))));
    }

    /// Whatever is needed now is asked for at once, of whoever is there; if they can't say, of the others in turn. Red with it waiting for the next round, and with a wish that stands asked
    /// for again half a second after an answer that was enough.
    #[test]
    fn what_is_needed_comes_at_once() {
        let mut g = Game::new();
        g.next(2.0);
        g.x.want(&[(cell(200), Frame(300))].into());
        assert_eq!(fetches(&g.next(2.1), BEN), [cell(200)]);
        assert!(fetches(&g.next(2.2), ANA).is_empty(), "one at a time");
        assert!(g.came(2.3, BEN, 0, &[(cell(200), Says::NotWhole)]).is_none());
        assert_eq!(fetches(&g.next(2.4), ANA), [cell(200)]);
        // A guess goes in, but it isn't enough; nor is an older state.
        let guess = g.came(2.5, ANA, 360, &[(cell(200), Says::Guess(Hash([3; 32])))]).expect("better than nothing");
        g.goes_in(&guess);
        assert!(g.next(2.6).iter().all(|d| !matches!(d, Do::Fetch { .. })));
        assert_eq!(fetches(&g.next(3.2), BEN), [cell(200)], "the others come first, after a guess");
        let late = g.came(3.3, BEN, 240, &[(cell(200), Says::Here(Hash([3; 32])))]).expect("older");
        g.goes_in(&late);
        g.next(3.4);
        assert_eq!(fetches(&g.next(4.0), BEN), [cell(200)]);
        // Enough: it isn't asked for again while whoever wants it hasn't looked yet.
        let enough = g.came(4.1, BEN, 360, &[(cell(200), Says::Here(Hash([3; 32])))]).expect("the newest");
        g.goes_in(&enough);
        assert!(fetches(&g.next(4.2), BEN).is_empty() && fetches(&g.next(5.1), BEN).is_empty());
        g.x.want(&BTreeMap::new());
        assert!(fetches(&g.next(9.0), ANA).is_empty(), "nobody needs it any more");
        // The same place as of later is another wish.
        g.x.want(&[(cell(200), Frame(900))].into());
        assert_eq!(fetches(&g.next(9.1), BEN), [cell(200)]);
    }

    /// (@chunks-reviewer) What came for certain from afar is told on, or whoever waits for it would take it for missing once its giver has gone. No guess, and nothing that is only on its way.
    #[test]
    fn what_came_for_certain_is_told_on() {
        let mut g = Game::new();
        g.next(2.0);
        g.x.want(&[(cell(200), Frame(300)), (cell(201), Frame(300))].into());
        assert_eq!(fetches(&g.next(3.0), BEN), [cell(200), cell(201)]);
        let hash = Hash([3; 32]);
        let came = [(cell(200), Says::Here(hash)), (cell(201), Says::Guess(hash))];
        let came = g.came(3.1, BEN, 360, &came).expect("both");
        assert!(g.x.take_given().is_empty(), "it isn't in yet");
        g.goes_in(&came);
        assert_eq!((g.x.take_given(), g.x.take_given()), (vec![(BEN, vec![cell(200)])], vec![]));
        // Whoever has the world of before gives none for certain, whatever they say.
        g.goes_in(&as_guess(came));
        assert_eq!(g.x.take_given(), vec![]);
    }

    /// (@chunks-reviewer) A place of an answer that stayed as it is here isn't in: it is asked for again, and nobody says that all of theirs is in before it is. Red with every answer that was taken counted as in.
    #[test]
    fn a_place_that_stayed_is_still_to_come() {
        let mut g = Game::new();
        let t = (1..40).map(|n| 0.25 * f64::from(n)).find(|t| asks(&g.next(*t), BEN).is_some()).expect("he is asked");
        let same = g.says(t, BEN, 360, false, &[is(200, 9), is(201, 9)]);
        assert!(same.is_none_or(|a| a.places.is_empty()), "nothing is the same");
        assert_eq!(fetches(&g.next(t + 0.1), BEN), [cell(200), cell(201)]);
        let both = [200, 201].map(|x| (cell(x), Says::Here(Hash([9; 32]))));
        let came = g.came(t + 0.2, BEN, 360, &both).expect("both");
        let rest = g.x.but_what_stayed(came, [cell(201)].into(), s(t + 0.2));
        assert_eq!(rest.places.iter().map(|p| p.0).collect::<Vec<_>>(), [cell(200)]);
        assert_eq!(g.goes_in(&rest), None, "one of them isn't in");
        assert_eq!(g.x.take_stayed(), [(BEN, [cell(201)].into())]);
        let again = (1..40).map(|n| t + 0.25 * f64::from(n)).find(|t| fetches(&g.next(*t), BEN) == [cell(201)]);
        let again = again.expect("it is asked for again");
        let came = g.came(again + 0.1, BEN, 360, &both[1..]).expect("the other one");
        assert_eq!(g.goes_in(&came).map(|w| w.1), Some(Frame(360)), "all of his is in");
    }

    /// (Case 43, @engine-architect) A place that nobody is in is asked for, and nobody ever gives it: one hasn't got it, the other one waits for it too and says "not yet" each time. After a minute it is
    /// known that nobody will. Not one that somebody is in: they have it. And if it comes once, the minute begins anew. Red with "not yet" taken for a promise.
    #[test]
    fn a_place_that_nobody_gives_is_known_after_a_minute() {
        let mut g = Game::new();
        g.next(2.0);
        g.x.want(&[(cell(150), Frame(300)), (cell(200), Frame(300))].into());
        let ask = |g: &mut Game, from: u32, to: u32| {
            (4 * from..4 * to).map(|n| 0.25 * f64::from(n)).find(|t| {
                for (m, says) in [(ANA, Says::NotWhole), (BEN, Says::NotYet)] {
                    let cells: Vec<_> = fetches(&g.next(*t), m).into_iter().map(|c| (c, says)).collect();
                    if !cells.is_empty() {
                        assert!(g.came(*t, m, 0, &cells).is_none());
                    }
                }
                !g.nobody_gives(*t).is_empty()
            })
        };
        let known = ask(&mut g, 3, 90).expect("some time");
        assert!((62.0..=64.0).contains(&known), "{known}");
        assert_eq!(g.nobody_gives(known), [cell(150)], "Ben is in the other one");
        // Once he can't be heard any more it's nobody's either, though he stands there.
        g.linked = vec![ANA];
        assert_eq!(g.nobody_gives(known), [cell(150), cell(200)]);
        g.linked = vec![ANA, BEN];
        let old = g.came(known, ANA, 240, &[(cell(150), Says::Here(Hash([3; 32])))]).expect("an older state");
        g.goes_in(&old);
        assert!(g.nobody_gives(known + 1.0).is_empty());
    }

    /// (@chunks-reviewer) The same with nobody there to ask, and with far more places than are asked for at once, whose only giver goes after the first question. Red with the minute counted from when
    /// each was asked for: the rest stay on their way for good.
    #[test]
    fn places_that_nobody_can_even_be_asked_for_are_known_after_a_minute() {
        let all: BTreeMap<CellKey, Frame> = (1_000..1_300).map(|x| (cell(x), Frame(300))).collect();
        for asked in [false, true] {
            let mut g = Game::new();
            if !asked {
                g.linked.clear();
            }
            g.x.want(&all);
            let first = g.next(3.0);
            let of_them: usize = [ANA, BEN].iter().map(|m| fetches(&first, *m).len()).sum();
            assert_eq!(of_them, if asked { AT_ONCE } else { 0 });
            g.linked.clear();
            for t in 4..62 {
                assert!(g.next(f64::from(t)).iter().all(|d| !matches!(d, Do::Fetch { .. })));
            }
            assert!(g.nobody_gives(62.0).is_empty(), "asked: {asked}");
            assert!(g.nobody_gives(63.5).iter().eq(all.keys()), "asked: {asked}");
        }
    }

    /// (@chunks-reviewer) Something leans against an old copy, so that its place is wanted as of a later frame with every step. It is asked for once, and again
    /// only a while after an answer, or none. Red with each new frame taken for a new wish: sixty questions a second.
    #[test]
    fn a_wish_that_rises_with_every_step_is_one_wish() {
        let mut g = Game::new();
        g.next(2.0);
        let mut asked = Vec::new();
        let mut comes: Option<f64> = None;
        for tick in 0..300u64 {
            let now = 2.1 + tick as f64 / 60.0;
            if comes.is_some_and(|t| now >= t) {
                comes = None;
                // Always a little older than what is wanted by then.
                let a = g.came(now, BEN, 300 + tick, &[(cell(200), Says::Here(Hash([3; 32])))]).expect("an answer");
                g.goes_in(&a);
            }
            g.x.want(&[(cell(200), Frame(400 + tick))].into());
            if fetches(&g.next(now), BEN) == [cell(200)] {
                asked.push(now);
                comes = Some(now + 0.1);
            }
        }
        assert!((2..=12).contains(&asked.len()), "{asked:?}");
        assert!(asked[0] < 2.2, "at once, the first time");
        // Whoever says nothing isn't asked in every tick either, but another one is.
        let mut g = Game::new();
        g.next(2.0);
        let mut of = [0, 0];
        for tick in 0..600u64 {
            g.x.want(&[(cell(200), Frame(400 + tick))].into());
            let todo = g.next(2.1 + tick as f64 / 60.0);
            of[0] += usize::from(!fetches(&todo, BEN).is_empty());
            of[1] += usize::from(!fetches(&todo, ANA).is_empty());
        }
        assert_eq!(of, [1, 1], "ten seconds, five for each");
    }

    /// (@vdw-physics) A place is wanted at once for a minute, and the wish rises with every step, so no answer is ever enough. While it comes otherwise each time it is asked for twice a second. While
    /// nothing changes in it, rarer and rarer, and as soon as something does it is as before. None of it counts among what a list asked for. Red with the same pace all the time, with the pace
    /// kept once it changes again, and with whatever comes counted among the lists' places.
    #[test]
    fn what_is_wanted_for_long_comes_rarely_while_it_stays_the_same() {
        let asked = |changes: &dyn Fn(f64) -> bool| {
            let mut g = Game::new();
            g.next(2.0);
            let (mut asked, mut comes, mut hash) = (Vec::new(), None::<f64>, 1u8);
            for tick in 0..3_600u64 {
                let now = 2.1 + tick as f64 / 60.0;
                if comes.is_some_and(|t| now >= t) {
                    comes = None;
                    hash = hash.wrapping_add(u8::from(changes(now)));
                    assert!(!g.x.is_of_a_list(&BEN, [cell(200)].iter()));
                    let is = [(cell(200), Says::Here(Hash([hash; 32])))];
                    let a = g.came(now, BEN, 300 + tick, &is).expect("an answer");
                    g.goes_in(&a);
                }
                g.x.want(&[(cell(200), Frame(400 + tick))].into());
                if fetches(&g.next(now), BEN) == [cell(200)] {
                    asked.push(now);
                    comes = Some(now + 0.1);
                }
            }
            asked
        };
        assert!(asked(&|_| true).len() > 80, "while it changes");
        let quiet = asked(&|_| false);
        assert!((8..=14).contains(&quiet.len()), "{quiet:?}");
        // It lies still for half a minute and moves from then on.
        let moves = asked(&|now| now > 32.0);
        assert!(moves.iter().filter(|t| **t > 41.0).count() > 25, "{moves:?}");
        // One that a list named is counted there.
        let mut g = Game::new();
        g.next(2.0);
        g.says(2.1, ANA, 360, false, &[is(100, 2)]);
        assert_eq!(fetches(&g.next(2.2), ANA), [cell(100)]);
        assert!(g.x.is_of_a_list(&ANA, [cell(100)].iter()) && !g.x.is_of_a_list(&ANA, [cell(101)].iter()));
    }

    /// (@chunks-reviewer) The pauses keep nobody waiting: a place that is wanted as of a certain frame comes from before that for ten seconds, the same each time, and it is asked for as often as ever. Where
    /// the wish rises with every step it is asked for less and less; and once that has stopped rising, as when a pile has come to rest, it is as with the first one from then on. Red with the
    /// same pauses however long the wish has stood.
    #[test]
    fn a_pause_keeps_nobody_waiting() {
        let looks = |rises: f64, until: f64| {
            let mut g = Game::new();
            g.next(2.0);
            let (mut asked, mut comes) = (Vec::new(), None::<f64>);
            for tick in 0.. {
                let now = 2.1 + tick as f64 / 60.0;
                if now > until {
                    break;
                }
                if comes.is_some_and(|t| now >= t) {
                    comes = None;
                    let a = g.came(now, BEN, 300, &[(cell(200), Says::Here(Hash([3; 32])))]).expect("an answer");
                    g.goes_in(&a);
                }
                g.x.want(&[(cell(200), Frame(400 + tick.min((60.0 * rises) as u64)))].into());
                if fetches(&g.next(now), BEN) == [cell(200)] {
                    asked.push(now);
                    comes = Some(now + 0.1);
                }
            }
            asked
        };
        let waits = looks(0.0, 12.0);
        assert!(waits.len() > 13, "{waits:?}");
        let rare = looks(60.0, 22.0);
        assert!(rare.len() < 9 && rare.last().is_some_and(|t| 22.0 - t < 7.0), "{rare:?}");
        let stops = looks(17.5, 32.0);
        let then: Vec<f64> = stops.into_iter().filter(|t| *t > 19.6).collect();
        assert!(then.len() > 17 && then[0] < 20.7, "{then:?}");
    }

    /// (@chunks-reviewer) Ben gives a place as of 360, too old for the wish. He is asked again only once he can have the next state, two seconds of actions later, however long that takes, and Ana
    /// is asked meanwhile. The same with one that a list named as of 480 and that came as of 360. Red with nothing but the time counted, for each of the two.
    #[test]
    fn nobody_is_asked_again_before_they_can_have_a_newer_state() {
        let here = |n: i128, hash: u8| [(cell(n), Says::Here(Hash([hash; 32])))];
        let up_to = |g: &mut Game, f: u64| g.x.states = Some(States { every: 120, horizon: Frame(f) });
        let mut g = Game::new();
        up_to(&mut g, 400);
        g.next(2.0);
        g.x.want(&[(cell(200), Frame(450))].into());
        assert_eq!(fetches(&g.next(2.1), BEN), [cell(200)]);
        let a = g.came(2.2, BEN, 360, &here(200, 3)).expect("older");
        g.goes_in(&a);
        g.next(2.3);
        let todo = g.next(3.0);
        assert!(fetches(&todo, BEN).is_empty() && fetches(&todo, ANA) == [cell(200)], "{todo:?}");
        let a = g.came(3.1, ANA, 360, &here(200, 4)).expect("older too");
        g.goes_in(&a);
        for tick in 0..100 {
            let todo = g.next(3.2 + 0.05 * f64::from(tick));
            assert!(todo.iter().all(|d| !matches!(d, Do::Fetch { .. })), "{todo:?}");
        }
        up_to(&mut g, 480);
        assert_eq!(fetches(&g.next(9.0), BEN), [cell(200)]);

        let mut g = Game::new();
        up_to(&mut g, 470);
        g.next(2.0);
        g.says(2.1, ANA, 480, false, &[is(100, 2)]);
        assert_eq!(fetches(&g.next(2.2), ANA), [cell(100)]);
        let old = g.came(2.3, ANA, 360, &here(100, 2)).expect("as of before the list");
        assert_eq!(g.goes_in(&old), None);
        for now in [3.3, 4.5, 6.5] {
            assert!(fetches(&g.next(now), ANA).is_empty(), "{now}");
        }
        up_to(&mut g, 485);
        assert_eq!(fetches(&g.next(6.6), ANA), [cell(100)]);
        let new = g.came(6.7, ANA, 480, &here(100, 2)).expect("it came");
        assert_eq!(g.goes_in(&new), Some((Some(Frame(0)), Frame(480))));
    }

    /// (@design-reviewer) One player has only a guess, and the other one, who knows, once didn't answer or hasn't been asked yet. They get their turn after the
    /// guess, while the wish rises all the time. Red with whoever once said nothing left out for as long as guesses come, and the second half also with
    /// whoever guesses asked again before the others.
    #[test]
    fn whoever_only_guesses_does_not_keep_the_others_from_being_asked() {
        // Ana is there. When she is asked, with `guesses` answering each time with a guess and the other one saying nothing.
        let asked = |guesses: MemberKey, other: MemberKey| {
            let mut g = Game::new();
            g.next(2.0);
            let mut asked = Vec::new();
            let mut comes: Option<f64> = None;
            for tick in 0..600u64 {
                let now = 2.1 + tick as f64 / 60.0;
                if comes.is_some_and(|t| now >= t) {
                    comes = None;
                    let a =
                        g.came(now, guesses, 400 + tick, &[(cell(100), Says::Guess(Hash([3; 32])))]).expect("a guess");
                    g.goes_in(&a);
                }
                g.x.want(&[(cell(100), Frame(400 + tick))].into());
                let todo = g.next(now);
                if !fetches(&todo, guesses).is_empty() {
                    comes = Some(now + 0.1);
                }
                if !fetches(&todo, other).is_empty() {
                    asked.push(now);
                }
            }
            asked
        };
        let ana = asked(BEN, ANA);
        assert!(ana.len() >= 2 && ana[0] < 2.2 && ana[1] < 9.0, "{ana:?}");
        let ben = asked(ANA, BEN);
        assert!(ben.first().is_some_and(|t| *t < 4.0), "{ben:?}");
    }

    /// Somebody who is given a world goes on where its giver was with everybody. Red with that left out: each of the others would name all they have.
    #[test]
    fn a_newcomer_goes_on_where_the_giver_was() {
        let mut g = Game::new();
        let words = [(ANA, Frame(360)), (BEN, Frame(720))].into();
        g.x.starts(GoesOn { words, news: [cell(7)].into(), lacks: false });
        g.next(1.0);
        let todo = g.next(2.0);
        assert_eq!((asks(&todo, ANA), asks(&todo, BEN)), (Some(Some(Frame(360))), Some(Some(Frame(720)))));
        // A link that is gone for a while loses nothing.
        g.linked = vec![ANA];
        g.next(3.0);
        assert_eq!(g.since(&BEN), Some(Frame(720)));
        g.linked = vec![ANA, BEN];
        g.next(4.0);
        assert_eq!(asks(&g.next(5.0), BEN), Some(Some(Frame(720))));
    }

    /// Whoever leaves goes once one other has everything up to then, or if nobody has ever asked. Red with any "since" taken for enough.
    #[test]
    fn whoever_leaves_waits_for_one() {
        let line = LineId(Hash([7; 32]));
        let mut x = Exchange::default();
        let mut l = Leaving::new(s(0.0), Frame(1000));
        assert!(l.may_go(&mut x, line, &[], s(0.0)), "alone");
        assert!(!l.may_go(&mut x, line, &[ANA, BEN], s(0.1)));
        assert!(l.may_go(&mut x, line, &[ANA, BEN], s(5.1)), "nobody asks");
        assert!(l.may_go(&mut x, line, &[ANA], s(15.0)), "it takes too long");
    }
}
