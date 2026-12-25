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
use pe_diverge::quiet::{Compared, QUIET_SECS, Versions};
use pe_diverge::storing::SaysChanged;
use pe_replica::replica::telling::STRIP;
use pe_seams::far::{Answer, PlaceIs};
use pe_seams::presence::{Presences, Range};
use pe_seams::{CellIs, CellKey, Frame, GoesOn, Hash, HostTime, Lack, LineId, MemberKey, Replica};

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
/// So many places are asked for at once.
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
    /// What lies in these cells here, hashed; zeros for nothing.
    pub hashes: &'a dyn Fn(&BTreeSet<CellKey>) -> BTreeMap<CellKey, Hash>,
    /// The cells of a range that hold anything here.
    pub held: &'a dyn Fn(&Range) -> Vec<CellKey>,
    /// The last frame of somebody whose part has ended since they are too slow, and who hasn't gone on yet.
    pub ended: &'a dyn Fn(&MemberKey) -> Option<Frame>,
    /// Whether what lies there is only an old copy here.
    pub old: &'a dyn Fn(&CellKey) -> bool,
    /// The places that this player is in, of which only somebody silent could say how they are, and who of these is there as well: with the frame since when both are.
    pub unheard: &'a dyn Fn(&[MemberKey]) -> Vec<(CellKey, MemberKey, Frame)>,
}

impl Now<'_> {
    /// This player's own world says what is there.
    fn is_mine(&self, cell: &CellKey) -> bool {
        self.all.present(&self.me, cell).is_some()
    }

    /// The same against what `of` says: if this player came there only after their part had ended, or came before and never got it from them, they know better how it was until then.
    fn is_mine_too(&self, of: &MemberKey, cell: &CellKey) -> bool {
        let since = self.all.present(&self.me, cell);
        since.is_some_and(|since| (self.ended)(of).is_none_or(|last| since <= last && !(self.old)(cell)))
    }

    /// Nobody is there now, nor so near that things there go on moving: then it is theirs to say.
    fn is_quiet(&self, cell: &CellKey) -> bool {
        self.all.ranges().all(|(_, r)| !r.extent().is_near(cell, STRIP))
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
    /// This player's part has ended with this frame, and all from before it is in: that state is told as well, though it is no common one. Nobody else can say what they did since the last
    /// one that was.
    pub ended: Option<Frame>,
    /// This player is about to leave since that frame: any state from after it is told, so that nobody has to wait for the next common one.
    pub leaves: Option<Frame>,
}

/// A place that is to be fetched from somebody.
#[derive(Clone, Copy, Debug)]
struct Todo {
    not_before: HostTime,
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
    asked: HostTime,
    next: HostTime,
    /// They are about to leave, or this player is: nothing puts the next question off.
    hurry: bool,
    range: Range,
    /// The latest frame of anything of theirs that is in here. What goes in goes in order.
    last: Frame,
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
    /// It has come: so long after that it is asked for again, if it is still wanted.
    came: Option<Duration>,
}

/// A place of somebody silent in which another player stands beside this one: both work it out, each from the copy that they had. They ask each other once, and the copy counts for
/// both that rests on the later word ([`pe_seams::Walks::take_answer`]).
#[derive(Clone, Copy, Debug)]
struct Shared {
    /// Since when both are there: only as of a frame after that can one take it from the other.
    since: Frame,
    /// This player has had another copy of it from this frame on: what the other one said of an earlier one was compared with what isn't here any more.
    after: Frame,
    not_before: HostTime,
    done: bool,
}

/// The version of a place that counts instead of this machine's is on its way: which one, what is here instead, and until when it is waited for.
#[derive(Clone, Copy, Debug)]
struct Mend {
    is: Hash,
    had: Hash,
    until: HostTime,
}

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
    /// Answers that nobody signed, or that weren't what they said.
    pub wrong: u64,
    /// How often it was compared with somebody what lies where nobody is, the places that weren't the same, and those that were put right here.
    pub compared: u64,
    pub other: u64,
    pub mended: u64,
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
    /// When it is looked for those next.
    looks: Option<HostTime>,
    /// Answers that wait until everybody's actions up to their frame are here, in the order they came.
    waits: Vec<Answer>,
    /// Places where nobody is and that aren't the same for all, those that are on their way since this machine has them wrong, and what is to be said of it in the log.
    versions: Versions,
    mends: BTreeMap<(MemberKey, CellKey), Mend>,
    notes: Vec<String>,
    /// Of how many who are gone it is known what counts of theirs.
    gone: usize,
    /// What went in since the last [`Exchanging::take_gave`], by who gave it.
    gave: Vec<(MemberKey, Vec<Lack>)>,
    counts: ExchangeCounts,
}

impl Exchanging {
    pub fn counts(&self) -> ExchangeCounts {
        self.counts
    }

    /// What the log is to say since it was last asked: only mistakes, so mostly nothing.
    pub fn notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    /// The places that went in since the last call, by who gave them: they are asked first for the files there ([`crate::blobs`]).
    pub fn take_gave(&mut self) -> Vec<(MemberKey, Vec<Lack>)> {
        std::mem::take(&mut self.gave)
    }

    /// This player's world is one that somebody gave them, with this to go on from.
    pub fn starts(&mut self, heard: GoesOn) {
        let GoesOn { words: since, news } = heard;
        *self = Exchanging { since, news: Arc::new(news), counts: self.counts, ..Exchanging::default() };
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

    /// Tells whoever asks what has changed here, and nothing else: also for a player whose part has ended and who is fetching another world. Gives how many frames there are from one common one to
    /// the next.
    pub fn tell(&mut self, n: &Now<'_>, t: &Telling<'_>, d: &mut Diverge, r: &mut dyn Replica) -> u64 {
        let stated = r.walks().map_or(0, |w| w.stated_every());
        let every = pe_seams::common_interval(stated, t.hz);
        let common = |f: &Frame| pe_seams::is_sig_frame(*f, every) || t.leaves.is_some_and(|l| *f > l);
        let newest = d.exchange().newest();
        let gave = |f: &Frame| t.gave.contains(f);
        let is_due = |f: &Frame| common(f) || gave(f) || t.ended == Some(*f);
        for (f, _) in r.parts_held().into_iter().filter(|(f, _)| *f <= t.horizon && is_due(f)) {
            // An older one that was never kept nobody was told of, but whoever was given it.
            let is_told = newest.is_none_or(|n| f > n) || gave(&f) || d.exchange().has_kept(f);
            let Some((_, state)) = r.part_at(f).filter(|_| is_told) else { continue };
            if d.exchange().newest().is_none() {
                let near = n.all.ranges().flat_map(|(_, range)| (n.held)(range));
                d.exchange().begins(f, near.chain(self.news.iter().copied()).collect());
            }
            // If this player kept states before they started anew, what is other than in those is told anyway.
            self.news = Arc::default();
            d.exchange().keep(f, state, n.now);
        }
        d.exchange().answer(t.line, n.now);
        every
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
        let every = self.tell(n, &t, d, r);
        let everybody = |f: &Frame| pe_seams::is_sig_frame(*f, every);
        d.exchange().compare(t.line, n.linked, &everybody, QUIET_SECS * u64::from(t.hz), n.now);
        for e in d.exchange().events() {
            let a = self.hear(n, e);
            self.waits.extend(a);
        }
        for (e, signed) in far {
            let CellEvent::Far { from, at, cells, arrival, .. } = e else { continue };
            d.exchange().came(&from, arrival.len(), n.now);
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
        for (of, cells) in self.mend(n) {
            d.cells().ask_far(t.line, of, &cells, n.now);
        }
        for what in self.next(n, &mut |m| d.exchange().may_ask(m, n.now)) {
            match what {
                Do::Ask { of, since, on } => d.exchange().ask(t.line, of, (since, on), n.now),
                Do::Fetch { of, cells } => d.cells().ask_far(t.line, of, &cells, n.now),
            }
        }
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
            let mends = self.mends_of(n, &a);
            let took = r.walks().map(|w| if mends.is_empty() { w.take_answer(&a) } else { w.take_right(&a, &mends) });
            match took {
                Some(Ok(went)) => {
                    if !mends.is_empty() {
                        self.counts.mended += mends.len() as u64;
                        self.notes.push(format!(
                            "mistake: {} of {} now as {:?} has it as of {}, {} things: {mends:?}",
                            mends.len(),
                            a.places.len(),
                            a.from,
                            a.at.0,
                            went.things
                        ));
                    }
                    self.asked_beside(&a, &went.shared);
                    if let Some(all) = self.is_in(&a) {
                        // That it doesn't go in changes nothing: the next one says the same.
                        let _ = r.walks().map(|w| w.take_answer(&all));
                    }
                }
                _ => self.is_out(n, &a),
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

    /// What became of a question. Places that are the same here are right as of then, which goes to the replica like any answer.
    pub fn hear(&mut self, n: &Now<'_>, e: ExchangeEvent) -> Option<Answer> {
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
            ExchangeEvent::Says { from, says } => self.says(n, from, says),
            ExchangeEvent::Compared(c) => {
                self.compared(&c, n.now);
                None
            }
        }
    }

    /// What lies where nobody is was compared with somebody.
    fn compared(&mut self, c: &Compared, now: HostTime) {
        self.counts.compared += 1;
        self.counts.other += c.other.len() as u64;
        if !c.other.is_empty() {
            let (first, more) = (c.other.iter().take(8).collect::<Vec<_>>(), if c.more { " at least" } else { "" });
            self.notes.push(format!(
                "mistake: as of {}{more} {} places aren't as {:?} has them: {first:?}",
                c.at.0,
                c.other.len(),
                c.from
            ));
        }
        // As many as are named at once: whatever else differs isn't found before these are known.
        if c.more && c.other.is_empty() {
            self.notes.push(format!(
                "as of {} {} places can't be compared with {:?}, and there are more",
                c.at.0,
                c.unsure.len(),
                c.from
            ));
        }
        self.versions.heard(c, now);
    }

    /// The places to be asked for since this machine has them wrong.
    fn mend(&mut self, n: &Now<'_>) -> Vec<(MemberKey, Vec<CellKey>)> {
        self.mends.retain(|_, m| n.now < m.until);
        if self.versions.is_empty() {
            return Vec::new();
        }
        let wrong = self.versions.wrong_here(n.linked, n.now);
        let mut out = Vec::new();
        for (m, cells) in wrong {
            let cells: Vec<(CellKey, (Hash, Hash))> =
                cells.into_iter().filter(|(c, _)| n.is_quiet(c)).take(AT_ONCE).collect();
            if !cells.is_empty() {
                let until = n.now.plus(COMES);
                self.mends.extend(cells.iter().map(|(c, (had, is))| ((m, *c), Mend { is: *is, had: *had, until })));
                out.push((m, cells.into_iter().map(|(c, _)| c).collect()));
            }
        }
        out
    }

    /// Those places of `a` that were asked for since this machine has them wrong, and that are the very version that counts. If it is another one, or somebody has come there meanwhile, it goes
    /// in like any answer, and the place is compared anew (@design-reviewer). So does what was voted on while something else was here: it may be falling off a crate by now (@chunks-reviewer).
    fn mends_of(&mut self, n: &Now<'_>, a: &Answer) -> BTreeSet<CellKey> {
        let mut mends = BTreeSet::new();
        if self.mends.is_empty() {
            return mends;
        }
        let here = (n.hashes)(&a.places.iter().map(|(c, _)| *c).collect());
        for (c, is) in &a.places {
            let Some(m) = self.mends.remove(&(a.from, *c)) else { continue };
            self.versions.is_right(c);
            if *is == PlaceIs::Here(m.is) && here.get(c) == Some(&m.had) && n.is_quiet(c) {
                mends.insert(*c);
            }
        }
        mends
    }

    fn ask_at(&mut self, who: &MemberKey, at: HostTime) {
        if let Some(o) = self.of.get_mut(who) {
            o.next = o.next.min(at);
        }
    }

    fn says(&mut self, n: &Now<'_>, from: MemberKey, says: SaysChanged) -> Option<Answer> {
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
        let theirs: Vec<&CellIs> = says.cells.iter().filter(|c| !n.is_mine_too(&from, &c.cell)).collect();
        let here = (n.hashes)(&theirs.iter().map(|c| c.cell).collect());
        let mut same = Vec::new();
        for is in theirs {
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
            o.todo.entry(is.cell).or_insert(Todo { not_before: n.now, under_way: None });
        }
        if let Some(all) = o.all.take_if(|_| !says.more) {
            // Of what they are in and didn't name, nothing is left at theirs.
            for c in (n.held)(&o.range).into_iter().filter(|c| !all.contains(c) && !n.is_mine_too(&from, c)) {
                list.1.insert(c);
                o.todo.entry(c).or_insert(Todo { not_before: n.now, under_way: None });
            }
        }
        let any = !says.cells.is_empty();
        o.on = says.cells.last().filter(|_| says.more).map(|c| (says.at, c.cell));
        o.next = match (o.on, any) {
            (Some(_), _) => n.now,
            (None, true) => o.asked.plus(BUSY),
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

    /// `answer` is in the replica's world. If all that its giver had up to some frame is in with it, that is said by an answer that brings nothing.
    pub fn is_in(&mut self, answer: &Answer) -> Option<Answer> {
        let certain = |is: &PlaceIs| !matches!(is, PlaceIs::Guess(_));
        let new = answer.places.iter().filter(|p| p.1 != PlaceIs::Same);
        let new: Vec<Lack> = new.map(|(cell, _)| Lack { cell: *cell, within: false }).collect();
        self.counts.fetched += new.len() as u64;
        if !new.is_empty() {
            self.gave.push((answer.from, new));
        }
        for (c, is) in &answer.places {
            let Some(w) = self.wanted.get_mut(c) else { continue };
            // Whoever wants it says when it is enough, and not before the next step. An older state, or a guess, may be better in a moment.
            let is_enough = certain(is) && answer.at >= w.up_to;
            w.came = Some(if is_enough { SOON } else { SOON / 2 });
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
            o.todo.remove(c);
            // One of a frame before that list says nothing of what the list named.
            if let Some((_, left)) = o.list.as_mut().filter(|(f, _)| *f <= answer.at) {
                left.remove(c);
            }
        }
        o.moves_on(answer.from)
    }

    /// `answer` didn't go in: its places are asked for again.
    pub fn is_out(&mut self, n: &Now<'_>, answer: &Answer) {
        if let Some(o) = self.of.get_mut(&answer.from) {
            // Also those that were the same, which nobody has asked for yet.
            let left = o.list.iter().flat_map(|(_, left)| left).filter(|c| answer.places.iter().any(|p| p.0 == **c));
            for c in left {
                o.todo.entry(*c).or_insert(Todo { not_before: n.now, under_way: None });
            }
        }
        for (c, _) in &answer.places {
            self.not_had(&answer.from, c, n.now, false);
        }
    }

    fn not_had(&mut self, from: &MemberKey, c: &CellKey, now: HostTime, soon: bool) {
        self.counts.not_had += 1;
        if let Some(t) = self.of.get_mut(from).and_then(|o| o.todo.get_mut(c)) {
            *t = Todo { not_before: now.plus(AGAIN), under_way: None };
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
            let new = Shared { since, after: since, not_before: n.now, done: false };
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

    /// `a` went in, or this player's own counts: either way its giver needn't be asked again for what both are in. Of the places `taken` the giver's copy counts: then all others
    /// who are there are asked once more, since one of them may have a better one than that. Whoever has the best of all never takes one, so it ends.
    fn asked_beside(&mut self, a: &Answer, taken: &[CellKey]) {
        for (c, _) in &a.places {
            if let Some(s) = self.shared.get_mut(&(*c, a.from)).filter(|s| a.at >= s.after) {
                s.done = true;
            }
        }
        for ((_, m), s) in self.shared.iter_mut().filter(|((c, _), _)| taken.contains(c)) {
            if *m != a.from {
                (s.after, s.done) = (s.after.max(a.at.next()), false);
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
            if !o.todo.is_empty() && o.todo.values().all(|t| t.under_way.is_none()) {
                let due = o.todo.iter_mut().filter(|(_, t)| n.now >= t.not_before);
                let due: Vec<(&CellKey, &mut Todo)> = due.take(AT_ONCE).collect();
                if !due.is_empty() && may_ask(m) {
                    let cells = due.into_iter().map(|(c, t)| {
                        t.under_way = Some(n.now.plus(COMES));
                        *c
                    });
                    out.push(Do::Fetch { of: *m, cells: cells.collect() });
                }
            }
            if n.now >= o.next && may_ask(m) {
                out.push(Do::Ask { of: *m, since: o.since, on: o.on });
                (o.asked, o.next, o.hurry) = (n.now, n.now.plus(IDLE), false);
                self.counts.asked += 1;
            }
        }
        out
    }

    /// Whoever has a place somewhere is asked, but not whoever stands where this player does: they have nothing else.
    fn look_who(&mut self, n: &Now<'_>) {
        let own = n.all.range(&n.me).and_then(Range::centres);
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
            if range.centres().is_some() && range.centres() == own && !o.hurry {
                o.next = o.next.max(n.now.plus(SOON));
            }
        }
        // Whoever's part has ended is somewhere no longer, and has one thing left to say. Nobody but them can, and whoever has come somewhere since may be waiting for it; everybody else has time.
        let came = n.all.range(&n.me).map(Range::signed_at);
        for (m, o) in self.of.iter_mut().filter(|(_, o)| o.on.is_none()) {
            if let Some(last) = (n.ended)(m).filter(|last| o.since < Some(*last)) {
                let soon = if came > Some(last) { SOON } else { BUSY };
                o.next = o.next.min(o.asked.plus(soon));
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
        }
        for (c, w) in self.wanted.iter_mut().filter(|(c, w)| w.of.is_none() && !n.is_mine(c)) {
            if w.not_before.is_some_and(|t| n.now < t) {
                continue;
            }
            let there = n.all.in_cell(c).filter(|(m, _)| n.linked.contains(m) && !w.not.contains(m));
            let first = there.min_by_key(|(m, since)| (*since, *m)).map(|(m, _)| m);
            let Some(m) = first.or_else(|| n.linked.iter().find(|m| **m != n.me && !w.not.contains(m)).copied()) else {
                w.not.clear();
                w.not_before = Some(n.now.plus(SOON));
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

impl Of {
    /// Once a list is complete and all in it is in here, so is all of theirs up to its frame: `from`'s.
    fn moves_on(&mut self, from: MemberKey) -> Option<Answer> {
        if self.on.is_some() {
            return None;
        }
        let (at, _) = self.list.take_if(|(_, left)| left.is_empty())?;
        let since = Some(self.since.unwrap_or(Frame(0)));
        self.since = self.since.max(Some(at));
        Some(Answer { from, at, since, places: Vec::new(), also: Vec::new(), bytes: Vec::new() })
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

    /// Whether somebody who has everything of theirs up to there has all they did.
    fn is_enough(&self, has: Option<Frame>) -> bool {
        has >= Some(self.from)
    }

    /// Whether they may go: one of `linked` has all of it, or nobody asks, or it takes too long. Meanwhile they are to be asked.
    pub fn may_go(&mut self, x: &mut Exchange, line: LineId, linked: &[MemberKey], now: HostTime) -> bool {
        let has_all = |m: &MemberKey| self.is_enough(x.has(m));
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
        ended: BTreeMap<MemberKey, Frame>,
        old: BTreeSet<CellKey>,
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
                ended: BTreeMap::new(),
                old: BTreeSet::new(),
            }
        }

        fn with<T>(&mut self, now: f64, f: impl FnOnce(&mut Exchanging, &Now<'_>) -> T) -> T {
            let world = &self.world;
            let n = Now {
                me: ME,
                now: s(now),
                linked: &self.linked,
                all: &self.all,
                hashes: &|of| of.iter().map(|c| (*c, world.get(c).copied().unwrap_or_default())).collect(),
                held: &|r| world.keys().filter(|c| r.holds(c)).copied().collect(),
                unheard: &|_| self.unheard.clone(),
                ended: &|m| self.ended.get(m).copied(),
                old: &|c| self.old.contains(c),
            };
            f(&mut self.x, &n)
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
            self.with(now, |x, n| x.hear(n, ExchangeEvent::Says { from, says }))
        }

        fn came(&mut self, now: f64, from: MemberKey, at: u64, cells: &[(CellKey, Says)]) -> Option<Answer> {
            let any = cells.iter().any(|(_, s)| matches!(s, Says::Here(_) | Says::Guess(_)));
            let bytes: &[u8] = if any { &[1] } else { &[] };
            self.with(now, |x, n| x.came(n, (from, Frame(at)), cells, bytes, true))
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

    /// Ana is too slow, and her part ends with frame 620. This player comes to where she was after that: what she says of that place counts, though they are in it now, and she is asked every
    /// second until her word up to 620 is in, and then no more often than anybody. Of a place that they were in before her end she has nothing to say. Red with places of one's own left out
    /// as ever, and with her asked no sooner than anybody.
    #[test]
    fn whoever_comes_after_a_slow_player_s_end_listens_to_them() {
        let mut g = Game::new();
        g.next(1.0);
        assert_eq!(asks(&g.next(2.0), ANA), Some(None));
        let first = g.says(2.1, ANA, 600, false, &[]).expect("an answer");
        g.goes_in(&first);
        assert_eq!(asks(&g.next(4.0), ANA), None);
        let there = |f: u64| {
            let mut p = present_at(&[(BEN, 6400.0)]);
            let at = Pos::ORIGIN.checked_add(pe_seams::Offset([3201.0, 1.0, 1.0])).expect("in range");
            p.sign(ME, Centres::of(at, ORDINARY).expect("a place"), true, Frame(f), 60).expect("there");
            p
        };
        g.ended = [(ANA, Frame(620))].into();
        let is_mine = |g: &mut Game| g.with(4.0, |_, n| (n.is_mine(&cell(100)), n.is_mine_too(&ANA, &cell(100))));
        g.all = there(610);
        assert_eq!(is_mine(&mut g), (true, true), "they were there with her");
        g.old = [cell(100)].into();
        assert_eq!(is_mine(&mut g), (true, false), "and never got it from her");
        g.old.clear();
        g.all = there(700);
        assert_eq!(is_mine(&mut g), (true, false));
        assert_eq!(asks(&g.next(4.1), ANA), Some(Some(Frame(600))), "at once");
        g.says(4.2, ANA, 620, false, &[is(100, 2)]).expect("an answer");
        assert_eq!(fetches(&g.next(4.3), ANA), [cell(100)]);
        let last = g.came(4.4, ANA, 620, &[(cell(100), Says::Here(Hash([2; 32])))]).expect("it came");
        assert_eq!((g.goes_in(&last), g.since(&ANA)), (Some((Some(Frame(600)), Frame(620))), Some(Frame(620))));
        assert_eq!(asks(&g.next(6.0), ANA), None, "that was all");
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
        assert!(g.x.take_gave().is_empty(), "nothing came with it");
        assert_eq!(fetches(&g.next(2.2), ANA), [cell(101), cell(102)]);
        assert!(fetches(&g.next(2.3), ANA).is_empty(), "they are on their way");
        let here = Says::Here(Hash([2; 32]));
        let one = g.came(2.4, ANA, 480, &[(cell(101), here), (cell(102), Says::NotWhole)]).expect("one came");
        assert_eq!(one.places, [(cell(101), PlaceIs::Here(Hash([2; 32])))]);
        assert_eq!((g.goes_in(&one), g.since(&ANA)), (None, None));
        assert_eq!(g.x.take_gave(), [(ANA, vec![Lack { cell: cell(101), within: false }])], "she has the files there");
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
            g.with(8.5, |x, _| x.asked_beside(&a, &[]));
            assert_eq!(!fetches(&g.next(at as f64 / 20.0), ANA).is_empty(), asked, "{at}");
        }
        g.unheard = vec![(cell(0), ANA, Frame(900))];
        assert_eq!(fetches(&g.next(40.0), ANA), [cell(0)], "she went and came again");
        g.linked = vec![ANA, BEN];
        g.next(41.0);
        assert!(g.x.shared.is_empty());
    }

    /// (@chunks-reviewer) Carl is silent, and this player stands where he was, with Ana and Ben. Hers counts, so Ben is asked once more, as of a frame after that. His doesn't, and
    /// nobody is asked any more. Red with everybody asked only once.
    #[test]
    fn once_another_s_copy_counts_the_others_there_are_asked_again() {
        let mut g = Game::new();
        g.unheard = [ANA, BEN].map(|m| (cell(0), m, Frame(400))).to_vec();
        g.linked = vec![ANA];
        let asked = |g: &mut Game, now: f64| {
            let all = g.next(now);
            [ANA, BEN].map(|m| !fetches(&all, m).is_empty())
        };
        assert_eq!(asked(&mut g, 2.0), [true, true]);
        let guess = [(cell(0), Says::Guess(Hash([3; 32])))];
        let hears = |g: &mut Game, now: f64, m: MemberKey, at: u64, taken: &[CellKey]| {
            let a = g.came(now, m, at, &guess).expect("a guess");
            g.with(now, |x, _| x.asked_beside(&a, taken));
        };
        hears(&mut g, 2.5, BEN, 480, &[]);
        hears(&mut g, 2.6, ANA, 480, &[cell(0)]);
        assert_eq!(asked(&mut g, 8.0), [false, true]);
        hears(&mut g, 8.5, BEN, 480, &[]);
        assert_eq!(asked(&mut g, 14.0), [false, true], "that was before hers was here");
        hears(&mut g, 14.5, BEN, 600, &[]);
        assert_eq!(asked(&mut g, 20.0), [false, false]);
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

    /// Who stands just where this player does has nothing else to tell, but whoever leaves goes only once they were asked. Red with that put off as well:
    /// they would wait until it takes too long.
    #[test]
    fn whoever_leaves_beside_this_player_is_asked_at_once() {
        let mut g = Game::new();
        g.all = present_at(&[(ME, 0.0), (ANA, 0.0), (BEN, 6400.0)]);
        g.next(1.0);
        assert_eq!((asks(&g.next(3.0), ANA), asks(&g.next(3.1), ANA)), (None, None));
        g.with(3.2, |x, n| x.hear(n, ExchangeEvent::Calls { by: ANA }));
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
        g.says(2.1, ANA, 360, true, &there);
        assert_eq!(fetches(&g.next(2.2), ANA), [cell(100)]);
        let empty = g.came(2.3, ANA, 360, &[(cell(100), Says::Here(Hash::ZERO))]).expect("nothing lies there");
        g.goes_in(&empty);
        assert_eq!(g.since(&ANA), Some(Frame(360)));
    }

    /// Whatever is needed now is asked for at once, of whoever is there; if they can't say, of the others in turn. Red with it waiting for the next round.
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

    /// Two of three have something else in a place where nobody is: it is fetched from one of them, once, and what comes counts whatever is here. Where somebody has gone by now
    /// nothing is put right from afar, and what most have as this player does stays. Red with a place fetched that somebody is in.
    #[test]
    fn what_most_others_have_where_nobody_is_is_fetched() {
        let mut g = Game::new();
        let (mine, theirs, third) = (Hash([1; 32]), Hash([2; 32]), Hash([3; 32]));
        let hears = |g: &mut Game, now: f64, from, other: &[(i128, Hash)]| {
            let other = other.iter().map(|(n, h)| (cell(*n), (mine, *h))).collect();
            let c = Compared { from, at: Frame(360), other, unsure: BTreeSet::new(), more: false };
            assert!(g.with(now, |x, n| x.hear(n, ExchangeEvent::Compared(c))).is_none());
        };
        let mends = |g: &mut Game, now: f64| g.with(now, |x, n| x.mend(n));
        g.world.insert(cell(50), mine);
        hears(&mut g, 1.0, ANA, &[(50, theirs), (51, third), (100, theirs)]);
        assert!(mends(&mut g, 1.1).is_empty(), "Ben hasn't said it yet");
        hears(&mut g, 2.0, BEN, &[(50, theirs), (100, theirs)]);
        assert_eq!(mends(&mut g, 2.1), [(ANA, vec![cell(50)])], "Ana is at 100, and 51 is as Ben has it");
        assert!(mends(&mut g, 2.2).is_empty(), "it is on its way");
        let here = Says::Here(theirs);
        let a = g.came(3.0, ANA, 720, &[(cell(50), here), (cell(60), here)]).expect("it came");
        let of = |g: &mut Game, a: &Answer| g.with(3.0, |x, n| x.mends_of(n, a));
        assert_eq!(of(&mut g, &a), BTreeSet::from([cell(50)]));
        assert!(of(&mut g, &a).is_empty(), "once");
        assert_eq!((g.x.notes().len(), g.x.notes().len(), g.x.counts().other), (2, 0, 5));
        // Ana sends another version than the one that was voted on, or while it is on its way somebody comes to stand beside the place, or it changes here.
        for (sent, comes, changes, mended) in
            [(theirs, false, false, 1), (third, false, false, 0), (theirs, true, false, 0), (theirs, false, true, 0)]
        {
            let mut g = Game::new();
            g.world.insert(cell(50), mine);
            hears(&mut g, 1.0, ANA, &[(50, theirs)]);
            hears(&mut g, 2.0, BEN, &[(50, theirs)]);
            assert_eq!(mends(&mut g, 2.1).len(), 1);
            if comes {
                // Their places end at 49.
                g.all = present_at(&[(ME, 0.0), (ANA, 3200.0), (BEN, 47.0 * 32.0)]);
            }
            if changes {
                g.world.insert(cell(50), third);
            }
            let a = g.came(3.0, ANA, 720, &[(cell(50), Says::Here(sent))]).expect("it came");
            assert_eq!((of(&mut g, &a).len(), g.x.versions.len()), (mended, 0), "{comes}, {changes}");
        }
    }

    /// Somebody who is given a world goes on where its giver was with everybody. Red with that left out: each of the others would name all they have.
    #[test]
    fn a_newcomer_goes_on_where_the_giver_was() {
        let mut g = Game::new();
        let words = [(ANA, Frame(360)), (BEN, Frame(720))].into();
        g.x.starts(GoesOn { words, news: [cell(7)].into() });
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
        assert_eq!([None, Some(999), Some(1000)].map(|f| l.is_enough(f.map(Frame))), [false, false, true]);
        assert!(l.may_go(&mut x, line, &[], s(0.0)), "alone");
        assert!(!l.may_go(&mut x, line, &[ANA, BEN], s(0.1)));
        assert!(l.may_go(&mut x, line, &[ANA, BEN], s(5.1)), "nobody asks");
        assert!(l.may_go(&mut x, line, &[ANA], s(15.0)), "it takes too long");
    }
}
