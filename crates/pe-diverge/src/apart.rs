//! (Regions, step 4; divergence.md 4.5j) What two sides that didn't hear each other send each other afterwards: what each noted while
//! they were apart, and the history of the places where both did something. Whose is wanted, from when, and of whom it is asked is
//! the driver's to say, as is what is in it: here an answer is bytes.
//!
//! - **Whose it is and who gives it are two things.** It is signed by the member in whose game it was made ([`signed_bytes`]), so
//!   anybody who has it may hand it on, also once that member has gone.
//! - **It says what it holds** ([`Holds`]): the actions in it, and up to which frame it is its side's alone.
//! - **An answer may take its time.** A member's own game has to have come to the end of its side first, and says so until then
//!   ([`Word::NotYet`]). Whoever says nothing for a while is told of as one who hasn't got it.
//!
//! Sans-IO, and it decides nothing that has to agree between machines.

use std::collections::BTreeMap;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use pe_seams::holding::Holds;
use pe_seams::returning::{Kept, Reached, Scripts};
use pe_seams::{CellKey, Frame, Hash, Hasher, HostTime, LineId, MemberKey};

use crate::cells::{ANSWER_PIECE, FLIGHTS, MAX_ANSWER, SILENT, pieces};
use crate::ladder::Diverge;
use crate::msg::{Key, MAX_ITEMS, MAX_SCRIPT_NAME, MAX_WENT, Msg, Part};

/// The most cubes in one request. Whoever answers goes through all of their kept states and notes for each, however few it names: after two minutes apart two others asked for 10,000 places each, 512 at a
/// time, and that took a minute in which nothing else could begin (case 4). At 50 bytes each it is a message of 200 KB.
pub const MAX_CUBES: usize = 4096;
/// Whoever hasn't got an answer for more than this many may have it for fewer: theirs may only have been too long ([`MAX_ANSWER`]).
pub const FEW_CUBES: usize = 512;
/// How long a piece takes on the slowest line that a game can be played over: so much longer nothing may come.
const A_PIECE: Duration = Duration::from_secs(1);
/// How long nothing may come of somebody's notes or their history. Longer than for anything else: the request goes behind the megabytes that this member may just be sending them, and their answer behind
/// what they send. Given up after four seconds, one of three came to know nothing of another one's history though they had it ready, and worked out something else (case 40).
///
/// Notes are asked for once more then, in case the request was lost, and given up after [`NOTES_IN_ALL`]: as long as a return waits for them (`course::HEARD`).
const NOTES: Duration = Duration::from_secs(30);
const NOTES_IN_ALL: Duration = Duration::from_secs(60);
const HISTORY: Duration = Duration::from_secs(60);
/// How long a history is waited for in all from somebody who is heard all the while. They gather one after the other, slowly, and beside a return of their own, and say nothing until it is there. After
/// [`HISTORY`] it is asked for once more ([`ApartPlayers::ask_again`]): if the request was lost they begin, and else they go on. Given up instead, the answer that came later counted for nothing, and the return
/// went on as if that player had nothing (case 4 in 747, @engine-architect).
const WAITED: Duration = Duration::from_secs(600);
/// Requests of one member that wait for this one's driver.
const MOST_ASKED: usize = 8;

/// What is wanted of a time apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApartAsk {
    /// All that was noted from the frame on (`pe_seams::noted`). It has to reach `upto`, by what whoever asks knows so far: somebody who steps something again gives it if that is from after `upto`.
    Noted { upto: Frame },
    /// The history of these cubes from the frame on up to `to`, each alone or with all that lies in it.
    Past { to: Frame, cubes: Vec<(CellKey, bool)> },
    /// What the member asked worked out as of the frame, a hash for each cell.
    Worked,
    /// The state of a cell that somebody has after it was used without it, by the hash of its bytes; `from` is the step of the domain that it is of. `of` is whoever is
    /// asked: anybody who has it gives it as their own.
    Copy { cell: CellKey, hash: Hash },
}

/// Which: `ask`, of `of`'s game, from `from` on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApartOf {
    pub of: MemberKey,
    /// Not of their game now but of one that had ended before they were let in anew at this frame.
    pub old: Option<Frame>,
    pub from: Frame,
    pub ask: ApartAsk,
}

/// What goes with an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Said {
    pub holds: Holds,
    /// The signature of [`signed_bytes`] by the member in whose game it was made.
    pub sig: Vec<u8>,
}

/// What a member answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Word {
    Here(Said),
    /// It will have it in a while.
    NotYet,
    /// It hasn't got it, or no longer.
    Not,
}

/// What the member signs in whose game this was made.
pub fn signed_bytes(line: LineId, what: &ApartOf, holds: &Holds, bytes: &[u8]) -> Vec<u8> {
    let mut h = Hasher::new("pe-diverge/apart/v1");
    h.write(&line.0.0).write(&what.of.0).write_u64(what.from.0);
    h.write_u8(u8::from(what.old.is_some())).write_u64(what.old.unwrap_or_default().0);
    match &what.ask {
        ApartAsk::Noted { upto } => {
            h.write_u8(0).write_u64(upto.0);
        }
        ApartAsk::Worked => {
            h.write_u8(2);
        }
        ApartAsk::Copy { cell, hash } => {
            h.write_u8(3).write(&cell.level.to_le_bytes());
            cell.c.iter().for_each(|v| {
                h.write(&v.to_le_bytes());
            });
            h.write_hash(hash);
        }
        ApartAsk::Past { to, cubes } => {
            h.write_u8(1).write_u64(to.0).write_u64(cubes.len() as u64);
            for (cell, within) in cubes {
                h.write(&cell.level.to_le_bytes()).write_u8(u8::from(*within));
                cell.c.iter().for_each(|v| {
                    h.write(&v.to_le_bytes());
                });
            }
        }
    }
    h.write_u8(u8::from(holds.until.is_some()) | u8::from(holds.stopped) << 1);
    h.write_u64(holds.until.unwrap_or_default().0).write_u64(holds.heads.len() as u64);
    for c in &holds.heads {
        h.write_hash(&c.chain.0).write(&c.author.0).write_u64(c.seq).write_hash(&c.entry.0);
    }
    h.write_u64(holds.but.len() as u64);
    for b in &holds.but {
        h.write_hash(&b.chain.0).write_u64(b.from).write_u64(b.to).write_u64(b.stamp.0);
    }
    h.write_u64(holds.passed.len() as u64);
    for (chain, to) in &holds.passed {
        h.write_hash(&chain.0).write_u64(*to);
    }
    h.write_len_prefixed(bytes);
    // Under a name of its own, so that it is a signature of nothing else.
    [&b"pe-diverge/apart/v1"[..], &h.finish().0].concat()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApartEvent {
    /// Giver's side, answered with [`ApartPlayers::give`].
    Wanted { asker: MemberKey, re: u32, what: ApartOf },
    /// Asker's side: it is here, whole, from `by`. Unchecked, the signature too.
    Came { by: MemberKey, what: ApartOf, said: Said, bytes: Bytes },
    /// `by` hasn't got it; `later`: ask again in a while.
    DidntCome { by: MemberKey, what: ApartOf, later: bool },
    /// `by` has no answer for so many cubes at once: they may have one for some of them ([`FEW_CUBES`]).
    TooMany { by: MemberKey, what: ApartOf },
    /// `by` says where things went in the joining as of `of`, or that they are still at it ([`crate::Course::heard`]).
    Went { by: MemberKey, of: Frame, went: Option<Vec<Reached>> },
    /// `by` gave up working a joining out, and says what stays there ([`crate::Course::heard_kept`]).
    Stays { by: MemberKey, kept: Kept },
    /// `by` offers the real states of these cells ([`Offered`]), or says that they have `got` those that
    /// this member offered.
    Copies { by: MemberKey, got: bool, copies: Vec<Offered> },
    /// `by`'s machine couldn't build these scripts that run, and plays on in its own version.
    CantBuild { by: MemberKey, scripts: Scripts },
}

/// The real state of a cell that somebody has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offered {
    pub cell: CellKey,
    pub hash: Hash,
    /// The step of the domain that it is of.
    pub step: u64,
    /// The hash of its bytes.
    pub bytes: Hash,
}

/// The most copies that one message names.
pub const MAX_COPIES: usize = MAX_ITEMS;

/// A request under way.
#[derive(Clone, Debug)]
struct Flight {
    to: MemberKey,
    line: LineId,
    what: ApartOf,
    /// When it was asked for first, and last.
    first: HostTime,
    asked: HostTime,
    said: Option<Said>,
    /// The pieces that are here, by their number: they may come in any order.
    came: BTreeMap<u32, Bytes>,
    /// How many there are, once one is here.
    of: Option<u32>,
    /// There is no link to them just now ([`ApartPlayers::are_linked`]).
    away: bool,
}

impl Flight {
    fn request(&self, re: u32) -> Msg {
        let ApartOf { of, old, from, ask } = self.what.clone();
        Msg::ApartRequest { at: Key::new(self.line, from), root: Hash::ZERO, re, of, old, ask }
    }

    fn whole(&self) -> Bytes {
        let mut all = BytesMut::with_capacity(self.came.values().map(Bytes::len).sum());
        self.came.values().for_each(|b| all.extend_from_slice(b));
        all.freeze()
    }
}

/// What this member fetches of a time apart, and what is wanted of it.
#[derive(Clone, Debug, Default)]
pub struct ApartPlayers {
    flights: BTreeMap<u32, Flight>,
    last_re: u32,
    /// When something of an answer last came, by whose.
    heard: BTreeMap<MemberKey, HostTime>,
    asked: BTreeMap<(MemberKey, u32), ApartOf>,
    out: Vec<(MemberKey, Msg)>,
    events: Vec<ApartEvent>,
}

impl ApartPlayers {
    /// Asks `to` for `what`. Whether that goes out: not while the same is under way from them, nor with too much under way or asked for
    /// at once.
    pub fn ask(&mut self, line: LineId, to: MemberKey, what: ApartOf, now: HostTime) -> bool {
        let with_them = || self.flights.values().filter(|f| f.to == to);
        let cubes = if let ApartAsk::Past { cubes, .. } = &what.ask { cubes.len() } else { 0 };
        if with_them().any(|f| f.what == what) || with_them().count() >= FLIGHTS || cubes > MAX_CUBES {
            return false;
        }
        self.last_re = self.last_re.wrapping_add(1);
        let f =
            Flight { to, line, what, first: now, asked: now, said: None, came: BTreeMap::new(), of: None, away: false };
        self.out.push((to, f.request(self.last_re)));
        self.flights.insert(self.last_re, f);
        true
    }

    /// Tells `to` where things went in the joining as of `of` ([`crate::course::Do::Say`]).
    pub fn say(&mut self, line: LineId, to: MemberKey, of: Frame, went: Option<Vec<Reached>>) {
        // With too many to name nobody hears of them, and only the comparison afterwards shows it.
        let sizes = |w: &Vec<Reached>| w.iter().flat_map(|g| [g.disputed.len(), g.reached.len()]).collect::<Vec<_>>();
        let fits = |w: &Vec<Reached>| {
            sizes(w).iter().sum::<usize>() <= MAX_WENT
                && sizes(w).iter().all(|n| *n <= MAX_ITEMS)
                && w.len() <= MAX_ITEMS
        };
        let went = went.map(|w| if fits(&w) { w } else { Vec::new() });
        self.out.push((to, Msg::Went { at: Key::new(line, of), root: Hash::ZERO, went }));
    }

    /// Tells `to` that this member gave up working a joining out ([`crate::course::Do::Stays`]).
    pub fn stays(&mut self, line: LineId, to: MemberKey, kept: &Kept) {
        let cells: Vec<CellKey> = kept.cells.iter().copied().collect();
        for some in cells.chunks(MAX_ITEMS) {
            let kept = Kept { cells: some.iter().copied().collect(), ..kept.clone() };
            self.out.push((to, Msg::Stays { at: Key::new(line, kept.of), root: Hash::ZERO, kept }));
        }
    }

    /// Tells `to` that this machine couldn't build these.
    pub fn cant_build(&mut self, line: LineId, to: MemberKey, scripts: &Scripts) {
        let bounded = |(script, name): (&[u8; 32], &String)| {
            let end = (0..=name.len().min(MAX_SCRIPT_NAME)).rev().find(|i| name.is_char_boundary(*i));
            (*script, name[..end.unwrap_or_default()].to_owned())
        };
        let scripts = scripts.iter().take(MAX_ITEMS).map(bounded).collect();
        self.out.push((to, Msg::CantBuild { at: Key::new(line, Frame(0)), root: Hash::ZERO, scripts }));
    }

    pub(crate) fn on_cant_build(&mut self, by: MemberKey, scripts: Scripts) {
        self.events.push(ApartEvent::CantBuild { by, scripts });
    }

    pub(crate) fn on_stays(&mut self, by: MemberKey, kept: Kept) {
        self.events.push(ApartEvent::Stays { by, kept });
    }

    /// Offers `to` the real states of these cells, or says that this member has `got` them ([`ApartEvent::Copies`]): at most [`MAX_COPIES`].
    pub fn tell_copies(&mut self, line: LineId, to: MemberKey, got: bool, copies: Vec<Offered>) {
        debug_assert!(copies.len() <= MAX_COPIES);
        self.out.push((to, Msg::Copies { at: Key::new(line, Frame(0)), root: Hash::ZERO, got, copies }));
    }

    pub(crate) fn on_copies(&mut self, by: MemberKey, got: bool, copies: Vec<Offered>) {
        self.events.push(ApartEvent::Copies { by, got, copies });
    }

    pub(crate) fn on_went(&mut self, by: MemberKey, of: Frame, went: Option<Vec<Reached>>) {
        self.events.push(ApartEvent::Went { by, of, went });
    }

    /// What is under way, and from whom.
    pub fn under_way(&self) -> impl Iterator<Item = (&MemberKey, &ApartOf)> {
        self.flights.values().map(|f| (&f.to, &f.what))
    }

    /// The answer to what `asker` wanted with request `re`; `bytes` goes with [`Word::Here`] alone.
    pub fn give(&mut self, line: LineId, (asker, re): (MemberKey, u32), word: Word, bytes: Bytes) {
        let Some(what) = self.asked.remove(&(asker, re)) else { return };
        let (word, bytes) = match word {
            // Too much for one: the asker has to ask for less.
            Word::Here(_) if bytes.len() > MAX_ANSWER => (Word::Not, Bytes::new()),
            Word::Here(_) => (word, bytes),
            _ => (word, Bytes::new()),
        };
        let mut word = Some(word);
        for (part, bytes) in pieces(&bytes) {
            let at = Key::new(line, what.from);
            self.out.push((asker, Msg::ApartReply { at, root: Hash::ZERO, re, part, word: word.take(), bytes }));
        }
    }

    pub fn events(&mut self) -> Vec<ApartEvent> {
        std::mem::take(&mut self.events)
    }

    /// These are all there are: what was asked of anybody else doesn't come, and what they wanted isn't answered.
    pub fn only_with(&mut self, members: &[MemberKey]) {
        let gone = self.flights.iter().filter(|(_, f)| !members.contains(&f.to)).map(|(re, _)| *re);
        for re in gone.collect::<Vec<_>>() {
            self.give_up(re, false);
        }
        self.asked.retain(|(k, _), _| members.contains(k));
        self.heard.retain(|k, _| members.contains(k));
    }

    /// Those this member has a link to now, and whoever had one a moment ago, `lately`. Whoever hasn't one now gives nothing and is given nothing, as in [`Self::only_with`], but for a history that is under
    /// way from somebody who had one lately: their link may only be quiet for a moment, and without it the return went on as if they had nothing (@engine-architect). Once they are back it is asked for
    /// anew, for they have dropped what was asked of them.
    pub fn are_linked(&mut self, linked: &[MemberKey], lately: impl Fn(&MemberKey) -> bool, now: HostTime) {
        let stays = |f: &Flight| linked.contains(&f.to) || matches!(f.what.ask, ApartAsk::Past { .. }) && lately(&f.to);
        let gone: Vec<u32> = self.flights.iter().filter(|(_, f)| !stays(f)).map(|(re, _)| *re).collect();
        gone.into_iter().for_each(|re| self.give_up(re, false));
        self.asked.retain(|(k, _), _| linked.contains(k));
        self.heard.retain(|k, _| linked.contains(k));
        let back = self.flights.iter_mut().filter_map(|(re, f)| {
            let was = std::mem::replace(&mut f.away, !linked.contains(&f.to));
            (was && !f.away).then_some(*re)
        });
        for re in back.collect::<Vec<_>>() {
            self.ask_again(re, now);
        }
    }

    /// Asks once more for what doesn't come. With nothing of it here yet under the same number: whoever is at it goes on, and whoever has dropped it begins. Else under a new one and from the start: they
    /// gather it anew, and pieces of two answers don't go together (@chunks-reviewer). What still comes of the first one then is thrown away.
    fn ask_again(&mut self, re: u32, now: HostTime) {
        let Some(mut f) = self.flights.remove(&re) else { return };
        let mut re = re;
        if !f.came.is_empty() {
            self.last_re = self.last_re.wrapping_add(1);
            re = self.last_re;
            (f.said, f.of) = (None, None);
            f.came.clear();
        }
        f.asked = now;
        self.out.push((f.to, f.request(re)));
        self.flights.insert(re, f);
    }

    fn give_up(&mut self, re: u32, later: bool) {
        if let Some(f) = self.flights.remove(&re) {
            self.events.push(ApartEvent::DidntCome { by: f.to, what: f.what, later });
        }
    }

    /// Gives up on what doesn't come, and hands over what is to be sent.
    pub(crate) fn tick(&mut self, now: HostTime) -> Vec<(MemberKey, Msg)> {
        // What was asked of them before comes first on the line: as long as that comes, so may the rest.
        let last = |f: &Flight| self.heard.get(&f.to).map_or(f.asked, |h| f.asked.max(*h));
        let quiet = |f: &Flight| match f.what.ask {
            ApartAsk::Noted { .. } => NOTES,
            ApartAsk::Past { .. } => HISTORY,
            ApartAsk::Worked | ApartAsk::Copy { .. } => SILENT + A_PIECE,
        };
        // Without a link nothing gets to them: how long that may last isn't said here.
        let late = self.flights.iter().filter(|(_, f)| !f.away && now > last(f).plus(quiet(f)));
        let again = |f: &Flight| match f.what.ask {
            ApartAsk::Past { .. } => now < f.first.plus(WAITED),
            ApartAsk::Noted { .. } => now < f.first.plus(NOTES_IN_ALL),
            ApartAsk::Worked | ApartAsk::Copy { .. } => false,
        };
        for (re, again) in late.map(|(re, f)| (*re, again(f))).collect::<Vec<_>>() {
            if again { self.ask_again(re, now) } else { self.give_up(re, false) }
        }
        std::mem::take(&mut self.out)
    }

    pub(crate) fn on_request(&mut self, asker: MemberKey, re: u32, what: ApartOf) {
        // An honest one has no more under way, and what waits for the driver costs it nothing yet.
        let waiting = self.asked.keys().filter(|(k, _)| *k == asker).count();
        if waiting >= MOST_ASKED || self.asked.contains_key(&(asker, re)) {
            return;
        }
        self.asked.insert((asker, re), what.clone());
        self.events.push(ApartEvent::Wanted { asker, re, what });
    }

    /// A piece of an answer, in whatever order they come (`Lane::Repair` keeps none). `false` for one that nobody asked for, that is here already, or that isn't put
    /// together right.
    pub(crate) fn on_reply(
        &mut self,
        from: MemberKey,
        (re, at): (u32, Frame),
        part: Part,
        word: Option<Word>,
        bytes: &Bytes,
        now: HostTime,
    ) -> bool {
        let Some(f) = self.flights.get_mut(&re).filter(|f| f.to == from && f.what.from == at) else { return false };
        if f.came.contains_key(&part.i) {
            return false;
        }
        let right = word.is_some() == (part.i == 0)
            && f.of.is_none_or(|of| of == part.of)
            && f.came.values().map(Bytes::len).sum::<usize>() + bytes.len() <= MAX_ANSWER
            && part.of as usize <= MAX_ANSWER / ANSWER_PIECE;
        if !right {
            self.give_up(re, false);
            return false;
        }
        match word {
            Some(Word::Here(said)) => f.said = Some(said),
            Some(word) => {
                let many = matches!(&f.what.ask, ApartAsk::Past { cubes, .. } if cubes.len() > FEW_CUBES);
                if !many || word != Word::Not {
                    self.give_up(re, word == Word::NotYet);
                } else if let Some(f) = self.flights.remove(&re) {
                    self.events.push(ApartEvent::TooMany { by: from, what: f.what });
                }
                return true;
            }
            None => {}
        }
        self.heard.insert(from, now);
        f.of = Some(part.of);
        f.came.insert(part.i, bytes.clone());
        if f.came.len() == part.of as usize
            && let Some(mut f) = self.flights.remove(&re)
            && let Some(said) = f.said.take()
        {
            let bytes = f.whole();
            self.events.push(ApartEvent::Came { by: from, what: f.what, said, bytes });
        }
        true
    }
}

impl Diverge {
    /// (Regions, step 4) What is fetched of a time apart, and what is wanted of this member ([`ApartPlayers`]).
    pub fn apart(&mut self) -> &mut ApartPlayers {
        &mut self.apart
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::holding::HeldRun;
    use pe_seams::{ChainHead, ChainId, EntryRef};

    use super::*;

    const LINE: LineId = LineId(Hash([7; 32]));
    const A: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);
    const C: MemberKey = MemberKey([3; 32]);

    fn s(secs: f64) -> HostTime {
        HostTime((secs * 1e9) as i64)
    }

    fn noted(of: MemberKey) -> ApartOf {
        ApartOf { of, old: None, from: Frame(600), ask: ApartAsk::Noted { upto: Frame(900) } }
    }

    fn past(of: MemberKey) -> ApartOf {
        let cubes = vec![(CellKey { level: 0, c: [1, -2, 3] }, false), (CellKey { level: 3, c: [0; 3] }, true)];
        ApartOf { of, old: None, from: Frame(480), ask: ApartAsk::Past { to: Frame(900), cubes } }
    }

    fn said() -> Said {
        let chain = ChainId(Hash([4; 32]));
        let head = ChainHead { chain, author: C, seq: 20, entry: EntryRef(Hash([5; 32])) };
        let but = vec![HeldRun { chain, from: 7, to: 9, stamp: Frame(640) }];
        let passed = vec![(chain, 12)];
        let holds = Holds { until: Some(Frame(870)), stopped: false, heads: vec![head], but, passed };
        Said { holds, sig: vec![1; 64] }
    }

    /// Ten thousand places are three requests. The largest one is no longer than the longest message there is anyway, and comes whole; one place more goes nowhere.
    #[test]
    fn many_places_are_asked_for_at_once() {
        let of = |n: usize| {
            let cubes = (0..n as i128).map(|x| (CellKey { level: -13, c: [x - (1 << 40), x, -x] }, x % 2 == 0));
            ApartOf {
                of: B,
                old: None,
                from: Frame(480),
                ask: ApartAsk::Past { to: Frame(900), cubes: cubes.collect() },
            }
        };
        assert_eq!(10_000_usize.div_ceil(MAX_CUBES), 3);
        let (mut a, mut b) = (ApartPlayers::default(), ApartPlayers::default());
        assert!(!a.ask(LINE, B, of(MAX_CUBES + 1), s(0.0)) && a.ask(LINE, B, of(MAX_CUBES), s(0.0)));
        let out = a.tick(s(0.0));
        assert!(out.iter().all(|(_, m)| m.encode().expect("it fits").len() < crate::msg::MAX_BLOB));
        assert_eq!(pass(out, A, &mut b, s(0.0)), [true]);
        assert!(matches!(&b.events()[..], [ApartEvent::Wanted { asker: A, what, .. }] if *what == of(MAX_CUBES)));

        // Whoever has no answer for so many may have one for fewer, but not if they had none for a few. "Not yet" says nothing about how many they are. Red if any of these is dropped without a word.
        let (not, later) = (|| Word::Not, || Word::NotYet);
        #[allow(clippy::type_complexity, reason = "it is only written here")]
        let all: [(usize, fn() -> Word, bool); 5] = [
            (MAX_CUBES, not, true),
            (FEW_CUBES + 1, not, true),
            (FEW_CUBES, not, false),
            (MAX_CUBES, later, false),
            (FEW_CUBES, later, false),
        ];
        for (n, word, fewer) in all {
            let (mut a, mut b) = (ApartPlayers::default(), ApartPlayers::default());
            assert!(a.ask(LINE, B, of(n), s(0.0)));
            pass(a.tick(s(0.0)), A, &mut b, s(0.0));
            let [ApartEvent::Wanted { re, .. }] = b.events()[..] else { panic!("one is wanted") };
            b.give(LINE, (A, re), word(), Bytes::new());
            pass(b.tick(s(0.1)), B, &mut a, s(0.1));
            let didnt = match fewer {
                true => ApartEvent::TooMany { by: B, what: of(n) },
                false => ApartEvent::DidntCome { by: B, what: of(n), later: word() == Word::NotYet },
            };
            assert_eq!(a.events(), [didnt], "{n}");
        }
    }

    /// Hands over what one has to say to the other, by way of its bytes.
    fn pass(out: Vec<(MemberKey, Msg)>, from: MemberKey, to: &mut ApartPlayers, now: HostTime) -> Vec<bool> {
        let mut took = Vec::new();
        for (_, m) in out {
            took.push(match Msg::decode(&m.encode().expect("it fits")).expect("its own bytes") {
                Msg::ApartRequest { at, re, of, old, ask, .. } => {
                    to.on_request(from, re, ApartOf { of, old, from: at.frame, ask });
                    true
                }
                Msg::ApartReply { at, re, part, word, bytes, .. } => {
                    to.on_reply(from, (re, at.frame), part, word, &bytes, now)
                }
                other => panic!("{other:?}"),
            });
        }
        took
    }

    /// What is asked for comes whole, with what it holds, also from somebody else than it is of; and each request is answered by itself.
    #[test]
    fn what_somebody_noted_comes_whole_from_anybody_who_has_it() {
        let (mut a, mut b) = (ApartPlayers::default(), ApartPlayers::default());
        assert!(a.ask(LINE, B, noted(C), s(0.0)) && a.ask(LINE, B, past(B), s(0.0)));
        assert!(!a.ask(LINE, B, noted(C), s(0.0)), "it is under way");
        let out = a.tick(s(0.0));
        pass(out, A, &mut b, s(0.1));
        let wanted = |re, what| ApartEvent::Wanted { asker: A, re, what };
        assert_eq!(b.events(), [wanted(1, noted(C)), wanted(2, past(B))]);
        let bytes: Bytes = (0..200_000u32).map(|n| n as u8).collect::<Vec<u8>>().into();
        b.give(LINE, (A, 1), Word::Here(said()), bytes.clone());
        b.give(LINE, (A, 1), Word::Not, Bytes::new());
        b.give(LINE, (A, 2), Word::NotYet, bytes.clone());
        let out = b.tick(s(0.1));
        assert_eq!(out.len(), 5, "in pieces, and once");
        assert_eq!(pass(out, B, &mut a, s(0.2)), [true; 5]);
        let came = ApartEvent::Came { by: B, what: noted(C), said: said(), bytes };
        assert_eq!(a.events(), [came, ApartEvent::DidntCome { by: B, what: past(B), later: true }]);
        assert_eq!(a.under_way().count(), 0);
    }

    /// Whoever says nothing for a while hasn't got it, but not while an earlier answer of theirs is still coming. What comes of it later
    /// is thrown away. Red with the time counted for each request by itself.
    #[test]
    fn what_doesn_t_come_is_told_of() {
        let (mut a, mut b) = (ApartPlayers::default(), ApartPlayers::default());
        a.ask(LINE, B, noted(B), s(0.0));
        a.ask(LINE, B, past(B), s(0.0));
        let out = a.tick(s(0.0));
        pass(out, A, &mut b, s(0.0));
        b.give(LINE, (A, 1), Word::Here(said()), Bytes::from(vec![3; 5 * ANSWER_PIECE]));
        b.give(LINE, (A, 2), Word::Here(said()), Bytes::from_static(b"past"));
        let mut out = b.tick(s(0.0));
        let last = out.split_off(5);
        for (i, piece) in out.into_iter().enumerate() {
            let now = s(2.0 * (i + 1) as f64);
            assert!(a.tick(now).is_empty());
            assert_eq!(pass(vec![piece], B, &mut a, now), [true]);
        }
        assert!(matches!(&a.events()[..], [ApartEvent::Came { .. }]), "ten seconds, and all of it");
        a.tick(s(69.9));
        assert_eq!(a.events(), [], "a history may lie behind much else on the line");
        assert_eq!(a.tick(s(70.1)).len(), 1, "it is asked for once more");
        assert_eq!(a.events(), []);
        assert_eq!(pass(last, B, &mut a, s(70.6)), [true]);
        assert!(matches!(&a.events()[..], [ApartEvent::Came { .. }]), "it counts all the same");
        // What somebody worked out is given up sooner. Notes are asked for once more, and given up after a minute.
        let worked = ApartOf { ask: ApartAsk::Worked, ..noted(B) };
        a.ask(LINE, B, noted(B), s(71.0));
        a.ask(LINE, B, worked.clone(), s(71.0));
        a.tick(s(75.1));
        assert_eq!(a.events(), [ApartEvent::DidntCome { by: B, what: worked, later: false }]);
        assert_eq!((a.tick(s(100.9)).len(), a.tick(s(101.1)).len(), a.events()), (0, 1, vec![]));
        assert_eq!((a.tick(s(131.0)).len(), a.events()), (0, vec![]));
        a.tick(s(131.2));
        assert_eq!(a.events(), [ApartEvent::DidntCome { by: B, what: noted(B), later: false }]);
        // Nor from whoever has left.
        a.ask(LINE, B, noted(B), s(140.0));
        a.only_with(&[C]);
        assert_eq!(a.events(), [ApartEvent::DidntCome { by: B, what: noted(B), later: false }]);
    }

    /// (@engine-architect; case 4 in 747) B is busy, and says nothing of its history for nine minutes. It is asked for again each minute, under the same number, so B gathers it only once, and what comes in the end
    /// counts. After ten minutes it is given up, and at once if B isn't heard any more. Red with it given up after one.
    #[test]
    fn a_history_is_waited_for_as_long_as_somebody_is_heard() {
        let (mut a, mut b) = (ApartPlayers::default(), ApartPlayers::default());
        assert!(a.ask(LINE, B, past(B), s(0.0)));
        pass(a.tick(s(0.0)), A, &mut b, s(0.0));
        assert_eq!(b.events(), [ApartEvent::Wanted { asker: A, re: 1, what: past(B) }]);
        for n in 1..=9 {
            let now = s(60.1 * f64::from(n));
            let again = a.tick(now);
            assert_eq!((again.len(), a.events()), (1, vec![]), "{n}");
            pass(again, A, &mut b, now);
            assert_eq!(b.events(), [], "{n}: it is at it");
        }
        b.give(LINE, (A, 1), Word::Here(said()), Bytes::from_static(b"past"));
        assert_eq!(pass(b.tick(s(550.0)), B, &mut a, s(550.0)), [true]);
        assert!(matches!(&a.events()[..], [ApartEvent::Came { .. }]));

        let not = || ApartEvent::DidntCome { by: B, what: past(B), later: false };
        assert!(a.ask(LINE, B, past(B), s(1_000.0)));
        let given_up = (1_000..2_000).find(|n| {
            a.tick(s(f64::from(*n)));
            a.events() == [not()]
        });
        assert!(given_up.is_some_and(|n| (1_600..1_662).contains(&n)), "{given_up:?}");
        assert!(a.ask(LINE, B, past(B), s(3_000.0)));
        a.only_with(&[C]);
        assert_eq!(a.events(), [not()], "it isn't heard any more");
    }

    /// (@engine-architect, @chunks-reviewer) The link to B is quiet for a moment while its history is under way. The request stays, nothing is asked meanwhile, and once B is back it is asked for again, under the
    /// same number: also if B had dropped it, the history comes. Notes aren't waited for. Whoever had no link for longer isn't either. Red with the request dropped as soon as there is no link.
    #[test]
    fn a_history_outlasts_a_moment_without_a_link() {
        let (mut a, mut b) = (ApartPlayers::default(), ApartPlayers::default());
        assert!(a.ask(LINE, B, past(B), s(0.0)) && a.ask(LINE, B, noted(B), s(0.0)));
        pass(a.tick(s(0.0)), A, &mut b, s(0.0));
        assert_eq!(b.events().len(), 2);
        let not = |what| ApartEvent::DidntCome { by: B, what, later: false };
        // B has no link to A either, and forgets what A wanted.
        b.are_linked(&[], |_| true, s(55.0));
        a.are_linked(&[B], |_| true, s(54.0));
        for n in 55..65 {
            a.are_linked(&[C], |_| true, s(f64::from(n)));
            assert_eq!(a.tick(s(f64::from(n))), [], "{n}: nothing gets to B");
        }
        assert_eq!(a.events(), [not(noted(B))]);
        a.are_linked(&[B], |_| true, s(65.0));
        let again = a.tick(s(65.0));
        assert_eq!(again.len(), 1);
        pass(again, A, &mut b, s(65.0));
        assert_eq!(b.events(), [ApartEvent::Wanted { asker: A, re: 1, what: past(B) }]);
        a.are_linked(&[B], |_| true, s(66.0));
        assert_eq!(a.tick(s(66.0)), [], "once");
        b.give(LINE, (A, 1), Word::Here(said()), Bytes::from_static(b"past"));
        assert_eq!(pass(b.tick(s(70.0)), B, &mut a, s(70.0)), [true]);
        assert!(matches!(&a.events()[..], [ApartEvent::Came { .. }]));

        assert!(a.ask(LINE, B, past(B), s(100.0)));
        a.are_linked(&[C], |_| true, s(101.0));
        assert_eq!(a.events(), []);
        a.are_linked(&[C], |_| false, s(131.0));
        assert_eq!(a.events(), [not(past(B))]);
    }

    /// (@chunks-reviewer) Two of three pieces of a history are here when the link breaks for ten seconds. B gathers it anew, and it comes to something else, or to more pieces. That one counts, whole, and what
    /// still comes of the first one doesn't. The same without a break, if the third one never comes. Red with the pieces kept and the same number: then the two get mixed, or it is given up.
    #[test]
    fn two_answers_to_one_request_are_never_mixed() {
        for (breaks, pieces) in [(true, 3), (true, 4), (false, 3), (false, 4)] {
            let (mut a, mut b) = (ApartPlayers::default(), ApartPlayers::default());
            assert!(a.ask(LINE, B, past(B), s(0.0)));
            pass(a.tick(s(0.0)), A, &mut b, s(0.0));
            b.events();
            b.give(LINE, (A, 1), Word::Here(said()), Bytes::from(vec![3; 3 * ANSWER_PIECE]));
            let mut first = b.tick(s(1.0));
            assert_eq!(first.len(), 3);
            let last = first.split_off(2);
            assert_eq!(pass(first, B, &mut a, s(1.0)), [true; 2]);
            let now = if breaks { s(11.0) } else { s(61.1) };
            if breaks {
                a.are_linked(&[C], |_| true, s(2.0));
                assert_eq!(a.tick(s(2.0)), []);
            }
            a.are_linked(&[B], |_| true, now);
            pass(a.tick(now), A, &mut b, now);
            let [ApartEvent::Wanted { re, .. }] = b.events()[..] else { panic!("it is asked for again") };
            assert_eq!(pass(last, B, &mut a, now), [false], "of the first one");
            let bytes = Bytes::from(vec![4; pieces * ANSWER_PIECE]);
            b.give(LINE, (A, re), Word::Here(said()), bytes.clone());
            assert_eq!(pass(b.tick(now), B, &mut a, now), vec![true; pieces]);
            assert_eq!(
                a.events(),
                [ApartEvent::Came { by: B, what: past(B), said: said(), bytes }],
                "{breaks}, {pieces}"
            );
        }
    }

    /// (@provenance-eng) The line promises no order: an answer comes whole whichever piece is here first, and one that comes twice changes nothing. Red with
    /// only the next one taken.
    #[test]
    fn the_pieces_of_an_answer_may_come_in_any_order() {
        let bytes: Bytes = (0..200_000u32).map(|n| (n / 1_000) as u8).collect::<Vec<u8>>().into();
        for order in [[0, 1, 2, 3], [3, 2, 1, 0], [1, 0, 3, 2], [2, 3, 0, 1], [0, 3, 1, 2]] {
            let (mut a, mut b) = (ApartPlayers::default(), ApartPlayers::default());
            a.ask(LINE, B, noted(C), s(0.0));
            pass(a.tick(s(0.0)), A, &mut b, s(0.1));
            b.give(LINE, (A, 1), Word::Here(said()), bytes.clone());
            let out = b.tick(s(0.1));
            assert_eq!(out.len(), 4);
            for (n, i) in order.into_iter().enumerate() {
                assert_eq!((a.under_way().count(), a.events()), (1, vec![]), "{order:?}, before piece {i}");
                assert_eq!(pass(vec![out[i].clone()], B, &mut a, s(0.2)), [true], "{order:?}, piece {i}");
                if n < 3 {
                    assert_eq!(pass(vec![out[i].clone()], B, &mut a, s(0.2)), [false], "{order:?}, piece {i} again");
                }
            }
            let came = ApartEvent::Came { by: B, what: noted(C), said: said(), bytes: bytes.clone() };
            assert_eq!((a.under_way().count(), a.events()), (0, vec![came]), "{order:?}");
        }
        // One that never comes: nothing is handed over, and whoever sent the rest is told of as one who hasn't got it.
        for lost in 0..4 {
            let (mut a, mut b) = (ApartPlayers::default(), ApartPlayers::default());
            a.ask(LINE, B, noted(C), s(0.0));
            pass(a.tick(s(0.0)), A, &mut b, s(0.1));
            b.give(LINE, (A, 1), Word::Here(said()), bytes.clone());
            let mut out = b.tick(s(0.1));
            out.remove(lost);
            assert_eq!(pass(out, B, &mut a, s(0.2)), [true; 3], "without piece {lost}");
            a.tick(s(30.1));
            assert_eq!((a.under_way().count(), a.events()), (1, vec![]), "without piece {lost}");
            // It is asked for once more, and nothing comes of that either.
            assert_eq!((a.tick(s(30.3)).len(), a.under_way().count(), a.events()), (1, 1, vec![]));
            a.tick(s(60.4));
            let not = ApartEvent::DidntCome { by: B, what: noted(C), later: false };
            assert_eq!((a.under_way().count(), a.events()), (0, vec![not]), "without piece {lost}");
        }
    }

    /// An answer nobody asked for, from somebody else, without a word, with a second one or of another number of pieces brings nothing in.
    #[test]
    fn an_answer_that_doesn_t_fit_is_thrown_away() {
        let here = || Some(Word::Here(said()));
        let gives = |from: MemberKey, re: u32, at: u64, parts: Vec<(Part, Option<Word>)>| {
            let mut a = ApartPlayers::default();
            a.ask(LINE, B, noted(B), s(0.0));
            let mut took = Vec::new();
            for (part, word) in parts {
                took.push(a.on_reply(from, (re, Frame(at)), part, word, &Bytes::from_static(b"notes"), s(0.1)));
            }
            (took, a.events().iter().any(|e| matches!(e, ApartEvent::Came { .. })))
        };
        let two = |i| Part { i, of: 2 };
        assert_eq!(gives(B, 1, 600, vec![(Part::ONLY, here())]), (vec![true], true));
        assert_eq!(gives(C, 1, 600, vec![(Part::ONLY, here())]), (vec![false], false));
        assert_eq!(gives(B, 2, 600, vec![(Part::ONLY, here())]), (vec![false], false));
        assert_eq!(gives(B, 1, 601, vec![(Part::ONLY, here())]), (vec![false], false));
        assert_eq!(gives(B, 1, 600, vec![(Part::ONLY, None)]), (vec![false], false));
        assert_eq!(gives(B, 1, 600, vec![(two(1), here())]), (vec![false], false));
        assert_eq!(gives(B, 1, 600, vec![(two(0), here()), (two(1), here())]), (vec![true, false], false));
        assert_eq!(gives(B, 1, 600, vec![(two(0), here()), (Part { i: 1, of: 3 }, None)]), (vec![true, false], false));
        assert_eq!(gives(B, 1, 600, vec![(two(1), None), (Part { i: 0, of: 3 }, here())]), (vec![true, false], false));
        assert_eq!(gives(B, 1, 600, vec![(two(0), here()), (two(1), None)]), (vec![true, true], true));
        assert_eq!(gives(B, 1, 600, vec![(Part { i: 0, of: u32::MAX }, here())]), (vec![false], false));
    }

    /// Whatever is said of it is under the signature: whose it is, from when, which cubes, what it holds, and what it is.
    #[test]
    fn all_of_it_is_signed() {
        let of = |what: &ApartOf, holds: &Holds, b: &[u8]| signed_bytes(LINE, what, holds, b);
        let (what, holds) = (past(B), said().holds);
        let ApartAsk::Past { to, cubes } = what.ask.clone() else { panic!("a past") };
        let asks = |cubes: Vec<(CellKey, bool)>| ApartOf { ask: ApartAsk::Past { to, cubes }, ..what.clone() };
        let mut all = vec![
            of(&what, &holds, b"past"),
            of(&what, &holds, b"pasT"),
            of(&noted(B), &holds, b"past"),
            of(&ApartOf { ask: ApartAsk::Worked, ..noted(B) }, &holds, b"past"),
            of(&ApartOf { ask: ApartAsk::Copy { cell: cubes[0].0, hash: Hash([1; 32]) }, ..noted(B) }, &holds, b"past"),
            of(&ApartOf { ask: ApartAsk::Copy { cell: cubes[0].0, hash: Hash([2; 32]) }, ..noted(B) }, &holds, b"past"),
            of(&ApartOf { ask: ApartAsk::Copy { cell: cubes[1].0, hash: Hash([1; 32]) }, ..noted(B) }, &holds, b"past"),
            of(&ApartOf { of: C, ..what.clone() }, &holds, b"past"),
            of(&ApartOf { from: Frame(481), ..what.clone() }, &holds, b"past"),
            of(&ApartOf { old: Some(Frame(0)), ..what.clone() }, &holds, b"past"),
            of(&ApartOf { old: Some(Frame(9)), ..what.clone() }, &holds, b"past"),
            of(&asks(vec![(cubes[0].0, true), cubes[1]]), &holds, b"past"),
            of(&asks(vec![cubes[0]]), &holds, b"past"),
            of(&what, &Holds { until: Some(Frame(871)), ..holds.clone() }, b"past"),
            of(&what, &Holds { stopped: true, ..holds.clone() }, b"past"),
            of(&what, &Holds { but: vec![], ..holds.clone() }, b"past"),
            of(&what, &Holds { but: vec![HeldRun { stamp: Frame(1), ..holds.but[0] }], ..holds.clone() }, b"past"),
            of(&what, &Holds { heads: vec![], ..holds.clone() }, b"past"),
            of(&what, &Holds { passed: vec![], ..holds.clone() }, b"past"),
            of(&what, &Holds { passed: vec![(holds.passed[0].0, 13)], ..holds.clone() }, b"past"),
            signed_bytes(LineId(Hash([8; 32])), &what, &holds, b"past"),
        ];
        let many = all.len();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), many);
    }
}
