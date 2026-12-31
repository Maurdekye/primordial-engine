//! (Regions, step 3c; divergence.md 4.5g) Cells are fetched while a player walks: which of the others is asked for what, how much
//! at once, and what becomes of a request nobody answers. Which cells, in which order and of whom is the driver's to say
//! (pe-seams' `Loading`), as is what is in them: here an answer is bytes.
//!
//! - **One request, one answer.** A request names cells, each alone or with all that lies in it near the asker ([`Zone`]), and the
//!   frame they are wanted of. The answer says of each whether it is here, the same as the asker's old copy, or not to be had from
//!   this member, and then has all that are here in one piece. No tree is walked, so nothing outside the cells is looked at by
//!   either side.
//! - **Answers may be of different frames.** What goes over from one cell to the next meanwhile is told by whoever is there
//!   (@browser-eng), so it isn't in neither.
//! - **The giver signs what it gives** ([`CellsProof`]): the frame, the actions the state was computed with, and each cell's hash.
//!   So it can't give two players different cells, or deny one later (@engine-architect).
//! - **Whoever can't give a cell isn't asked for it again for a while,** and the next one is ([`AGAIN`]). When nobody is left, the
//!   driver hears of it once ([`CellEvent::Nobody`]).
//! - **At most [`FLIGHTS`] requests at a time for each member,** and about what the line carries in a second in all, so that what
//!   somebody walks up to waits no longer than that for what was asked before.
//!
//! Sans-IO, and it decides nothing that has to agree between machines.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use pe_seams::cubes::EVERYTHING;
pub use pe_seams::presence::walking::{CellAsk, Says};
use pe_seams::presence::{Centres, ORDINARY, Zone};
use pe_seams::statement::Short;
use pe_seams::{CellKey, Frame, Hash, Hasher, HostTime, LineId, MemberKey, ObjectId, Pos};

use crate::ladder::Diverge;
use crate::msg::{Key, Msg, Part};

/// The most cells in one request.
pub const MAX_CELLS: usize = 512;
/// One piece of an answer: half a second of a line that carries a megabit.
pub const ANSWER_PIECE: usize = 64 << 10;
/// The longest answer: a cell with this much in it is loaded all the same, but in pieces no asker has to keep more of.
pub const MAX_ANSWER: usize = 64 << 20;
/// Requests under way to one member.
pub const FLIGHTS: usize = 4;
/// How long nothing may come of a request, past the time that what is before it takes.
pub const SILENT: Duration = Duration::from_secs(3);
/// The same of a whole domain ([`Cells::ask_all`]): whoever gives it has to put it together first.
pub const SILENT_ALL: Duration = Duration::from_secs(15);
/// When a member who couldn't give a cell is asked for it again, and one who can in a moment.
pub const AGAIN: Duration = Duration::from_secs(2);
pub const SOON: Duration = Duration::from_millis(100);
/// Requests of one member that wait for this one's driver. An honest one has no more under way: with one more the oldest is over for them.
const MOST_ASKED: usize = 16;
/// What the line carries in a second and what is in a cell, before either is known.
const SPEED_FIRST: usize = 256 << 10;
const SPEED_LEAST: usize = 64 << 10;
const CELL_GUESS: usize = 4 << 10;
/// What a cell counts of which this member only wants to hear whether it is still as here: mostly the answer is one word. If it isn't, what comes is
/// held to [`Cells::an_answer`] by whoever gives it.
const A_WORD: usize = 64;

/// What the giver of cells says of them all, and signs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellsProof {
    /// The set digest of the actions their state was computed with: an earlier action that isn't among them and comes later has no
    /// state here to go into (@chunks-reviewer). Two hashes of a cell can be compared only for the same set, or for the same `acts`.
    pub set: Hash,
    /// Only where members send each other what concerns them, so that no two have the same set: for whoever asked, and for each member
    /// who is present in one of the cells, the hash over the actions that the giver and that one both were to have
    /// ([`pe_seams::statement::Passed::acts`]). By member, at most [`MAX_ACTS`].
    pub acts: Vec<(MemberKey, Short)>,
    /// Over all that comes with the cells and lies in none of them: what reaches in from elsewhere, and what that rests on.
    pub rest: Hash,
    /// The giver's signature of [`signed_bytes`].
    pub sig: Vec<u8>,
}

/// How many members' [`CellsProof::acts`] an answer names at most.
pub const MAX_ACTS: usize = 256;

impl CellsProof {
    /// What `giver` says without a signature.
    pub fn new(set: Hash, rest: Hash, acts: Vec<(MemberKey, Short)>) -> CellsProof {
        CellsProof { set, rest, acts, sig: Vec::new() }
    }

    fn with(&self, who: &MemberKey) -> Option<Short> {
        self.acts.iter().find(|(k, _)| k == who).map(|(_, acts)| *acts)
    }

    /// Whether what `by` gives with this and what `of` gives with `other` was computed with the same actions, as far as both were to
    /// have them. Otherwise one of the two lacks something yet, and that their hashes differ says nothing.
    pub fn is_like(&self, by: &MemberKey, other: &CellsProof, of: &MemberKey) -> bool {
        self.set == other.set || self.with(of).is_some_and(|acts| other.with(by) == Some(acts))
    }

    /// The same with a machine's own state, whose player is `me`: computed with `set`, and `acts` were to have both `me` and `by`.
    pub fn is_like_own(&self, me: &MemberKey, set: &Hash, acts: impl FnOnce() -> Option<Short>) -> bool {
        self.set == *set || self.with(me).is_some_and(|theirs| acts() == Some(theirs))
    }
}

/// What the giver signs: its answer for `cells` as of `at` with `proof`, but for the signature.
pub fn signed_bytes(line: LineId, at: Frame, zone: &Zone, cells: &[(CellAsk, Says)], proof: &CellsProof) -> Vec<u8> {
    let mut h = Hasher::new("pe-diverge/cells given/v1");
    h.write(&line.0.0).write_u64(at.0).write_hash(&proof.set).write_hash(&proof.rest);
    h.write_u64(proof.acts.len() as u64);
    for (who, acts) in &proof.acts {
        h.write(&who.0).write(&acts.0);
    }
    let mut near = Vec::new();
    zone.encode(&mut near);
    h.write_len_prefixed(&near);
    let given = cells.iter().filter_map(|(c, s)| match s {
        Says::Here(hash) => Some((c, hash, false)),
        Says::Guess(hash) => Some((c, hash, true)),
        _ => None,
    });
    for (CellAsk { cell, within, .. }, hash, guess) in given {
        h.write(&cell.level.to_le_bytes());
        cell.c.iter().for_each(|v| {
            h.write(&v.to_le_bytes());
        });
        h.write_u8(u8::from(*within) | u8::from(guess) << 1).write_hash(hash);
    }
    // Under a name of its own, so that it is a signature of nothing else.
    [&b"pe-diverge/cells given/v1"[..], &h.finish().0].concat()
}

/// An answer in the pieces in which it goes, one at least.
pub(crate) fn pieces(bytes: &Bytes) -> impl Iterator<Item = (Part, Bytes)> + '_ {
    let of = bytes.len().div_ceil(ANSWER_PIECE).max(1);
    let one = move |i: usize| {
        let piece = bytes.slice(i * ANSWER_PIECE..((i + 1) * ANSWER_PIECE).min(bytes.len()));
        (Part { i: i as u32, of: of as u32 }, piece)
    };
    (0..of).map(one)
}

/// An answer that comes in [`pieces`]. The lane brings them in any order, so one that comes early waits here for those before it.
#[derive(Clone, Debug, Default)]
struct Pieces {
    came: BytesMut,
    next: u32,
    /// How many there are, once any of them is here.
    of: u32,
    early: BTreeMap<u32, Bytes>,
}

impl Pieces {
    /// Takes a piece. `false` for one that can't belong to this answer: one that is here already, of another number of pieces, or past [`MAX_ANSWER`].
    fn put(&mut self, part: Part, bytes: &Bytes) -> bool {
        let fits = part.i < part.of
            && part.of as usize <= MAX_ANSWER / ANSWER_PIECE
            && (!self.has_any() || part.of == self.of)
            && !self.has(part.i)
            && self.len() + bytes.len() <= MAX_ANSWER;
        if !fits {
            return false;
        }
        self.of = part.of;
        self.early.insert(part.i, bytes.clone());
        while let Some(piece) = self.early.remove(&self.next) {
            self.came.extend_from_slice(&piece);
            self.next += 1;
        }
        true
    }

    /// Whether that piece is here already.
    fn has(&self, i: u32) -> bool {
        i < self.next || self.early.contains_key(&i)
    }

    fn has_any(&self) -> bool {
        self.of > 0
    }

    fn is_whole(&self) -> bool {
        self.has_any() && self.next == self.of
    }

    /// How many bytes of it are here.
    fn len(&self) -> usize {
        self.came.len() + self.early.values().map(Bytes::len).sum::<usize>()
    }

    fn into_bytes(self) -> Bytes {
        self.came.freeze()
    }
}

/// A cell the driver wants, and whom to ask for it, the best first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Want {
    pub ask: CellAsk,
    pub whom: Vec<MemberKey>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CellEvent {
    /// Giver's side: `asker` wants these as of `at`, with the things it has only as a guess there, or only the hashes. Answered
    /// with [`Cells::give`].
    Wanted {
        asker: MemberKey,
        re: u32,
        at: Frame,
        zone: Zone,
        cells: Vec<CellAsk>,
        guessed: Vec<ObjectId>,
        only_hashes: bool,
        /// An older copy will do ([`Cells::ask_old`]).
        old: bool,
        /// It is to be stored, as of the newest frame there is ([`Cells::ask_far`]). With `old` it is for a merge much later, as of `at` or later ([`Cells::ask_real`]).
        far: bool,
        /// About how many bytes may come, 0 for any number.
        most: usize,
    },
    /// Asker's side: `from`'s answer, whole. `arrival` has all that are [`Says::Here`]; unchecked.
    Came {
        from: MemberKey,
        at: Frame,
        zone: Zone,
        cells: Vec<(CellAsk, Says)>,
        proof: Option<CellsProof>,
        arrival: Bytes,
    },
    /// The hashes asked for with [`Cells::ask_hashes`], signed like cells.
    ///
    /// `bytes` is empty but for the cube of everything ([`Cells::ask_common`]).
    Hashes {
        from: MemberKey,
        at: Frame,
        zone: Zone,
        cells: Vec<(CellAsk, Says)>,
        proof: Option<CellsProof>,
        bytes: Bytes,
    },
    /// `from`'s answer to [`Cells::ask_old`], whatever it says. `only_age`: they were only asked how old theirs is. Several questions to one of them can be under way at once.
    Old {
        from: MemberKey,
        only_age: bool,
        at: Frame,
        zone: Zone,
        cells: Vec<(CellAsk, Says)>,
        proof: Option<CellsProof>,
        arrival: Bytes,
    },
    /// `from`'s answer to [`Cells::ask_far`], whatever it says, of the frame that they chose.
    Far {
        from: MemberKey,
        at: Frame,
        zone: Zone,
        cells: Vec<(CellAsk, Says)>,
        proof: Option<CellsProof>,
        arrival: Bytes,
    },
    /// `from`'s answer to [`Cells::ask_real`], whatever it says, of the frame that they chose.
    Real {
        from: MemberKey,
        at: Frame,
        zone: Zone,
        cells: Vec<(CellAsk, Says)>,
        proof: Option<CellsProof>,
        arrival: Bytes,
    },
    /// Nobody of those to ask for it has it, as of the frame `at`. `silent`: one of them may have it all the same, since they didn't
    /// answer, or only "not yet".
    Nobody { cell: CellKey, at: Frame, silent: bool },
    /// `from` was asked for what every part has, or for their whole domain, as of `at` (0: their newest), and says this instead. A [`CellEvent::Nobody`] says the same without them.
    Refused { from: MemberKey, at: Frame, says: Says },
    /// A piece of `from`'s answer doesn't belong to the rest of it, so all of it is thrown away. For the log.
    Misfit { from: MemberKey, at: Frame, why: String },
    /// `asker` has asked for so much since that their oldest question is let go of without an answer, after this many seconds. Said once for each of them, for the log.
    LetGo { asker: MemberKey, waited_s: f64 },
    /// Somebody has all of this cube, and it is more than one answer may bring: it is to be asked for in parts ([`Says::TooMuch`]).
    TooMuch { cell: CellKey },
    /// `from` says that these cells, which they gave, are others now ([`Cells::tell_changed`]). Unchecked.
    Changed { from: MemberKey, cells: Vec<CellKey> },
}

/// For what somebody is asked for cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum For {
    /// This player is going there, or their word on what is there is wanted.
    Here,
    /// Nobody has them as they are now ([`Cells::ask_old`]).
    Old,
    /// The disk ([`Cells::ask_far`]).
    Far,
    /// What is kept for a merge much later ([`Cells::ask_real`]).
    Real,
}

/// A request under way.
#[derive(Clone, Debug)]
struct Flight {
    to: MemberKey,
    at: Frame,
    zone: Zone,
    cells: Vec<CellAsk>,
    only_hashes: bool,
    what: For,
    asked: HostTime,
    /// When something of it last came, and until when silence is no sign.
    last: HostTime,
    patience: Duration,
    says: Vec<Says>,
    proof: Option<CellsProof>,
    got: Pieces,
}

/// Who has been asked for a cell since it was last said that nobody has it.
#[derive(Clone, Debug, Default)]
struct Round {
    /// Who couldn't give it: as of which frame, and whether they said "not yet".
    said: BTreeMap<MemberKey, (Frame, bool)>,
    /// Whoever was asked last hadn't been before.
    was_new: bool,
}

/// What this member fetches and what is wanted of it.
#[derive(Clone, Debug, Default)]
pub struct Cells {
    at: Frame,
    /// What of a cube is wanted with it; `None` until anything is.
    zone: Option<Zone>,
    wants: Vec<Want>,
    /// Of all that is wanted only these are asked for now ([`Cells::only`]).
    only: Option<BTreeSet<CellKey>>,
    guessed: Vec<ObjectId>,
    flights: BTreeMap<u32, Flight>,
    last_re: u32,
    /// Until when a member isn't asked for a cell again, and as of which frame they were.
    not_of: BTreeMap<(CellKey, MemberKey), (HostTime, Frame)>,
    /// They have all said that they don't have a cell once each is in its round, however long that took.
    tried: BTreeMap<CellKey, Round>,
    /// Who said nothing when they were last asked for a cell, or "not yet": since when they have said nothing at all.
    silent: BTreeMap<(CellKey, MemberKey), HostTime>,
    /// When each last said "not yet" of a cell, if that was their last word on it.
    not_yet: BTreeMap<(CellKey, MemberKey), HostTime>,
    /// The driver heard that nobody has these.
    nobody: BTreeSet<CellKey>,
    speed: Option<usize>,
    a_cell: Option<usize>,
    /// Since when each cell is wanted, and how long one takes from then until it is here, in seconds.
    since: BTreeMap<CellKey, HostTime>,
    takes: Option<f64>,
    /// Who asked and waits for this member's answer, with the number of the question and since when, in the order they came.
    asked: Vec<(MemberKey, u32, HostTime)>,
    /// Those of whom a question was let go of without an answer.
    let_go: BTreeSet<MemberKey>,
    /// ([`Self::who_joins_too`])
    join_too: BTreeSet<MemberKey>,
    /// As of the last [`Self::tick`].
    now: HostTime,
    /// The next request to these names what is asked about again before what is missing.
    asks_again: BTreeSet<MemberKey>,
    out: Vec<(MemberKey, Msg)>,
    events: Vec<CellEvent>,
}

impl Cells {
    /// What is wanted from now on, the first first, all as of `at`, a frame this member has stepped: `guessed` is what it has only as
    /// a guess there, since something it looked for isn't here (@browser-eng). What is under way goes on. What was wanted and
    /// isn't any more is not asked for.
    pub fn want(&mut self, at: Frame, zone: Zone, wants: Vec<Want>, mut guessed: Vec<ObjectId>, now: HostTime) {
        // Past that many, the next request has the rest.
        guessed.truncate(crate::msg::MAX_ITEMS);
        (self.at, self.zone, self.guessed) = (at, Some(zone), guessed);
        let still: BTreeSet<CellKey> = wants.iter().map(|w| w.ask.cell).collect();
        // Whoever couldn't give a cube with all in it may have the cell itself.
        let was: BTreeMap<CellKey, bool> = self.wants.iter().map(|w| (w.ask.cell, w.ask.within)).collect();
        for w in wants.iter().filter(|w| was.get(&w.ask.cell).is_some_and(|within| *within && !w.ask.within)) {
            self.not_of.retain(|(c, _), _| *c != w.ask.cell);
            self.tried.remove(&w.ask.cell);
            self.nobody.remove(&w.ask.cell);
        }
        self.since.retain(|c, _| still.contains(c));
        still.iter().for_each(|c| {
            self.since.entry(*c).or_insert(now);
        });
        self.nobody.retain(|c| still.contains(c));
        self.not_of.retain(|(c, _), _| still.contains(c));
        self.tried.retain(|c, _| still.contains(c));
        self.silent.retain(|(c, _), _| still.contains(c));
        self.not_yet.retain(|(c, _), _| still.contains(c));
        // Whoever can't be asked any more hasn't got it: what everybody else said counts now, and is said once more.
        let whom: BTreeMap<CellKey, &[MemberKey]> = wants.iter().map(|w| (w.ask.cell, &w.whom[..])).collect();
        for ((cell, _), _) in self.silent.extract_if(.., |(c, k), _| whom.get(c).is_some_and(|w| !w.contains(k))) {
            self.nobody.remove(&cell);
        }
        self.wants = wants;
    }

    /// Of what is wanted only these are asked for until this is said again; `None`: all of it. The rest stays wanted, with all that is known of who has it.
    pub fn only(&mut self, cells: Option<BTreeSet<CellKey>>) {
        self.only = cells;
    }

    /// As of when what is wanted is asked for.
    pub fn asks_at(&self) -> Frame {
        self.at
    }

    /// The cells under way, each with the frame it was asked of.
    pub fn under_way(&self) -> BTreeMap<CellKey, Frame> {
        let of = |f: &Flight| f.cells.iter().map(|c| (c.cell, f.at)).collect::<Vec<_>>();
        self.flights.values().filter(|f| !f.only_hashes && f.what == For::Here).flat_map(of).collect()
    }

    /// Whether one of those that `of` holds for may have this cell: they said "not yet" when they were asked last, or nothing. `of` is told
    /// since when they have said nothing at all: a "not yet" begins that anew.
    pub fn may_come(&self, cell: &CellKey, of: &dyn Fn(&MemberKey, HostTime) -> bool) -> bool {
        let all = (*cell, MemberKey([0; 32]))..=(*cell, MemberKey([0xff; 32]));
        self.silent.range(all).any(|((_, m), since)| of(m, *since))
    }

    /// When `m` last said "not yet" of this cell, if they have said nothing else of it since and it is still wanted: it is on its way to them, or they put something together first.
    pub fn said_not_yet(&self, m: &MemberKey, cell: &CellKey) -> Option<HostTime> {
        self.not_yet.get(&(*cell, *m)).copied()
    }

    /// Who said "not yet" of this cell when they were asked last (`true`), or nothing, each with since when they have said nothing at all.
    pub fn unsaid(&self, cell: &CellKey) -> Vec<(MemberKey, HostTime, bool)> {
        let all = (*cell, MemberKey([0; 32]))..=(*cell, MemberKey([0xff; 32]));
        self.silent.range(all).map(|((_, m), since)| (*m, *since, self.said_not_yet(m, cell).is_some())).collect()
    }

    /// Since when this cell is wanted, if it is and hasn't come.
    pub fn wanted_since(&self, cell: &CellKey) -> Option<HostTime> {
        self.since.get(cell).copied()
    }

    /// How long a cell takes from being wanted to being here, seconds, lately: the wait for a request to be free is in it, or
    /// nobody would look far enough ahead when the line is full (@voice-eng).
    pub fn takes(&self) -> f64 {
        self.takes.unwrap_or(1.0)
    }

    /// Asks `from` for the hashes of these cells as of `at`: the answer is a [`CellEvent::Hashes`], or nothing.
    pub fn ask_hashes(
        &mut self,
        line: LineId,
        from: MemberKey,
        (at, zone): (Frame, &Zone),
        cells: &[CellAsk],
        now: HostTime,
    ) {
        for cells in cells.chunks(MAX_CELLS) {
            let cells = cells.iter().map(|c| CellAsk { have: None, ..*c }).collect();
            self.request(line, from, (at, zone.clone()), cells, (true, For::Here, 0), now);
        }
    }

    /// Asks `from`, whose part of the world has ended, for cells they had to themselves as of the last frame of it. The answer is a
    /// [`CellEvent::Came`], or nothing.
    pub fn ask_as_of(
        &mut self,
        line: LineId,
        from: MemberKey,
        (at, zone): (Frame, &Zone),
        cells: &[CellAsk],
        now: HostTime,
    ) {
        // What is a guess here is one of another frame.
        let guessed = std::mem::take(&mut self.guessed);
        for cells in cells.chunks(MAX_CELLS) {
            self.request(line, from, (at, zone.clone()), cells.to_vec(), (false, For::Here, 0), now);
        }
        self.guessed = guessed;
    }

    /// Asks `from` for an older copy of cells that nobody has as they are now, or with `only_age` how old theirs is. `at` is a frame of
    /// which they have a state, and what they give is what stands there, or what they had there before a return, as of a frame of its own. The answer is a [`CellEvent::Old`], or nothing.
    pub fn ask_old(
        &mut self,
        line: LineId,
        from: MemberKey,
        (at, zone): (Frame, &Zone),
        cells: &[CellAsk],
        only_age: bool,
        now: HostTime,
    ) {
        for cells in cells.chunks(MAX_CELLS) {
            self.request(line, from, (at, zone.clone()), cells.to_vec(), (only_age, For::Old, 0), now);
        }
    }

    /// Asks `from` for cells to store, each alone, as of the newest frame that they have a state of: this member isn't there. The answer is a
    /// [`CellEvent::Far`], or nothing.
    pub fn ask_far(&mut self, line: LineId, from: MemberKey, cells: &[CellKey], now: HostTime) {
        // Nothing is asked for by where it lies.
        let centres = Centres::of(Pos::ORIGIN, ORDINARY).expect("a place");
        for cells in cells.chunks(MAX_CELLS) {
            let asks = cells.iter().map(|c| CellAsk { cell: *c, within: false, have: None }).collect();
            let zone = Zone { centres: centres.clone(), cells: 0 };
            self.request(line, from, (Frame(0), zone), asks, (false, For::Far, 0), now);
        }
    }

    /// Asks `from` for places as they really were, for a merge much later: as of `at` if they can go back to it, or else as of the newest frame that they have a state of. `most`: about how many bytes may come.
    /// Whoever is asked takes nothing from it about where this member is or what they have. The answer is a [`CellEvent::Real`], or nothing.
    pub fn ask_real(
        &mut self,
        line: LineId,
        from: MemberKey,
        at: Frame,
        cells: &[(CellKey, bool)],
        most: usize,
        now: HostTime,
    ) {
        // Nothing is asked for by where it lies.
        let centres = Centres::of(Pos::ORIGIN, ORDINARY).expect("a place");
        for cells in cells.chunks(MAX_CELLS) {
            let asks = cells.iter().map(|&(cell, within)| CellAsk { cell, within, have: None }).collect();
            let zone = Zone { centres: centres.clone(), cells: 0 };
            self.request(line, from, (at, zone), asks, (false, For::Real, most), now);
        }
    }

    /// Asks `from` for what every part of the world has, by whoever starts with it: the cube of everything, alone, as of `at`, or of
    /// `from`'s newest stated frame if this member can't name one. The answer is a [`CellEvent::Came`], or a [`CellEvent::Hashes`]
    /// where only the hashes are wanted; [`CellEvent::Nobody`] if they haven't got it or say nothing.
    pub fn ask_common(
        &mut self,
        line: LineId,
        from: MemberKey,
        (at, zone): (Option<Frame>, &Zone),
        only_hashes: bool,
        now: HostTime,
    ) {
        let ask = CellAsk::COMMON;
        self.request(line, from, (at.unwrap_or(Frame(0)), zone.clone()), vec![ask], (only_hashes, For::Here, 0), now);
    }

    /// Asks `from` for their whole domain as of `at`, a frame of which they gave what every part has: the answer is a [`CellEvent::Came`], or a [`CellEvent::Nobody`]
    /// if they can't or nothing comes.
    pub fn ask_all(&mut self, line: LineId, from: MemberKey, (at, zone): (Frame, &Zone), now: HostTime) {
        self.request(line, from, (at, zone.clone()), vec![CellAsk::ALL], (false, For::Here, 0), now);
        if let Some(f) = self.flights.get_mut(&self.last_re) {
            f.patience = f.patience.max(SILENT_ALL);
        }
    }

    /// How much of a whole domain has come, and of how much, bytes. `None` if there is none on its way, or nothing of it has come.
    pub fn all_loads(&self) -> Option<(usize, usize)> {
        let f = self.flights.values().find(|f| matches!(f.cells[..], [CellAsk::ALL]) && f.got.has_any())?;
        Some((f.got.len(), f.got.of as usize * ANSWER_PIECE))
    }

    /// This member only joins itself, and `asker` wants to know what every part of the world has: it can't tell, and says so at once. If it said
    /// nothing, two who join at the same moment would wait for each other's word (found in a trace by @provenance-eng: 31 s). To anything else it says
    /// nothing, as to any stranger.
    pub(crate) fn has_no_world(&mut self, line: LineId, (asker, re, at): (MemberKey, u32, Frame), cells: &[CellAsk]) {
        if !matches!(cells, [c] if c.cell == EVERYTHING) {
            return;
        }
        self.join_too.insert(asker);
        for (part, bytes) in pieces(&Bytes::new()) {
            let (at, says) = (Key::new(line, at), vec![Says::NotWhole]);
            self.out.push((asker, Msg::CellsReply { at, root: Hash::ZERO, re, part, says, proof: None, bytes }));
        }
    }

    /// What this member has of what `asker` wanted with request `re`: one word for each cell, in the order asked, and all that are
    /// [`Says::Here`] in one piece.
    pub fn give(
        &mut self,
        line: LineId,
        (asker, re, at): (MemberKey, u32, Frame),
        says: Vec<Says>,
        proof: Option<CellsProof>,
        arrival: Bytes,
    ) {
        let Some(i) = self.asked.iter().position(|a| (a.0, a.1) == (asker, re)) else { return };
        self.asked.remove(i);
        // Too much for one: the asker goes elsewhere rather than wait for what never comes whole.
        let (says, arrival) = match arrival.len() > MAX_ANSWER {
            true => (says.into_iter().map(|_| Says::NotWhole).collect(), Bytes::new()),
            false => (says, arrival),
        };
        let mut first = Some((says, proof));
        for (part, bytes) in pieces(&arrival) {
            let (says, proof) = first.take().unwrap_or_default();
            let at = Key::new(line, at);
            self.out.push((asker, Msg::CellsReply { at, root: Hash::ZERO, re, part, says, proof, bytes }));
        }
    }

    /// Tells `to` that what they got of these cells isn't so any more, for something came late that lies before it. `at`: the frame at
    /// which this member noticed, for whoever reads it.
    pub fn tell_changed(&mut self, line: LineId, to: MemberKey, at: Frame, cells: &[CellKey]) {
        for cells in cells.chunks(MAX_CELLS) {
            let (at, cells) = (Key::new(line, at), cells.to_vec());
            self.out.push((to, Msg::CellsChanged { at, root: Hash::ZERO, cells }));
        }
    }

    /// Whether `asker` still waits for the answer to their question `re`. The driver lets go of the others: they aren't given.
    pub fn is_asked(&self, asker: &MemberKey, re: u32) -> bool {
        self.asked.iter().any(|a| (a.0, a.1) == (*asker, re))
    }

    /// The driver doesn't answer this one: `asker` has asked for the same again since.
    pub fn is_over(&mut self, asker: &MemberKey, re: u32) {
        self.asked.retain(|a| (a.0, a.1) != (*asker, re));
    }

    pub fn events(&mut self) -> Vec<CellEvent> {
        std::mem::take(&mut self.events)
    }

    /// Who asked this member how the world begins, while it had no world itself and so knew nobody, since the last call: they join as well, and have none either. They were told that it can't tell.
    pub fn who_joins_too(&mut self) -> BTreeSet<MemberKey> {
        std::mem::take(&mut self.join_too)
    }

    /// This member's world has been replaced by another one: whatever was asked for the one from before no longer counts, whatever frame it is as of. An answer that is here and hasn't been
    /// looked at, or is still on its way, comes to nobody, and who has what is found out anew. What others want of this member stays, and what whoever starts asks for ([`Self::ask_common`],
    /// [`Self::ask_all`]): that is for no world of this member's.
    pub fn forget_asked(&mut self) {
        let starts = |cell: &CellKey| *cell == EVERYTHING;
        self.flights.retain(|_, f| f.cells.iter().any(|a| starts(&a.cell)));
        self.events.retain(|e| match e {
            CellEvent::Came { cells, .. }
            | CellEvent::Hashes { cells, .. }
            | CellEvent::Old { cells, .. }
            | CellEvent::Far { cells, .. }
            | CellEvent::Real { cells, .. } => cells.iter().any(|(a, _)| starts(&a.cell)),
            CellEvent::Nobody { cell, .. } | CellEvent::TooMuch { cell } => starts(cell),
            CellEvent::Wanted { .. }
            | CellEvent::Refused { .. }
            | CellEvent::Misfit { .. }
            | CellEvent::LetGo { .. }
            | CellEvent::Changed { .. } => true,
        });
        (self.zone, self.only) = (None, None);
        self.wants.clear();
        self.guessed.clear();
        self.since.clear();
        self.nobody.clear();
        self.not_of.clear();
        self.tried.clear();
        self.silent.clear();
        self.not_yet.clear();
    }

    /// These are all there are: nothing is asked any more of anybody else, and what they wanted isn't answered.
    pub fn only_with(&mut self, members: &[MemberKey]) {
        self.flights.retain(|_, f| members.contains(&f.to));
        self.asked.retain(|a| members.contains(&a.0));
        self.let_go.retain(|k| members.contains(k));
        self.asks_again.retain(|k| members.contains(k));
    }

    /// Gives up on what doesn't come, asks for what is wanted, and hands over what is to be sent.
    pub(crate) fn tick(&mut self, line: LineId, now: HostTime) -> Vec<(MemberKey, Msg)> {
        self.now = now;
        self.not_of.retain(|_, (until, _)| now < *until);
        let late: Vec<u32> =
            self.flights.iter().filter(|(_, f)| now > f.last.plus(f.patience)).map(|(re, _)| *re).collect();
        for re in late {
            let Some(f) = self.flights.remove(&re) else { continue };
            if f.what != For::Here {
                // Whoever asked counts the time.
                continue;
            }
            // Of hashes alone that says nothing of whether they have the cell: they are still to be asked for it.
            for c in f.cells.iter().filter(|_| !f.only_hashes) {
                self.cant((c.cell, f.at), f.to, (AGAIN, false), now);
                self.silent.entry((c.cell, f.to)).or_insert(now);
            }
            self.no_common(&f);
        }
        self.ask(line, now);
        std::mem::take(&mut self.out)
    }

    /// Nothing came of a request for what every part has.
    fn no_common(&mut self, f: &Flight) {
        if matches!(f.cells[..], [c] if c.cell == EVERYTHING) {
            self.events.push(CellEvent::Nobody { cell: EVERYTHING, at: f.at, silent: false });
        }
    }

    /// `from` couldn't give `cell` as of `at`, and isn't asked for it again for `wait`. `soon`: they'll have it in a moment.
    fn cant(&mut self, (cell, at): (CellKey, Frame), from: MemberKey, (wait, soon): (Duration, bool), now: HostTime) {
        self.not_of.insert((cell, from), (now.plus(wait), at));
        self.tried.entry(cell).or_default().said.insert(from, (at, soon));
    }

    /// Whether each of those to ask for `w` has said that they don't have it since that was last said of all.
    fn all_said(&self, w: &Want) -> bool {
        let tried = self.tried.get(&w.ask.cell);
        w.whom.iter().all(|k| tried.is_some_and(|t| t.said.contains_key(k)))
    }

    /// Whom to ask for `w` now. `None`: nobody has it, by what each of them said last. Whoever has said so isn't asked again before the others have
    /// been: a round of many, or of some who say nothing, takes longer than [`AGAIN`], and would never end. Only whoever will have it in a moment is, by
    /// turns with the others: several of them would keep everybody else from being asked otherwise (@chunks-reviewer).
    fn whom(&self, w: &Want) -> Option<MemberKey> {
        let tried = self.tried.get(&w.ask.cell);
        let mut free = w.whom.iter().copied().filter(|k| !self.not_of.contains_key(&(w.ask.cell, *k)));
        let Some(tried) = tried else { return free.next() };
        let new = free.clone().find(|k| !tried.said.contains_key(k));
        let soon = free.find(|k| tried.said.get(k).is_some_and(|(_, soon)| *soon));
        if tried.was_new { soon.or(new) } else { new.or(soon) }
    }

    /// How much `ask` is counted for.
    fn counts(&self, ask: &CellAsk) -> usize {
        if ask.have.is_some() { A_WORD } else { self.a_cell.unwrap_or(CELL_GUESS) }
    }

    /// Asks for what is wanted, the first first, as much as the line carries. There is always one under way that isn't here at all, however large
    /// cells have turned out: those that are here and may be old are asked for again and again where others are, so the others would never have their turn.
    fn ask(&mut self, line: LineId, now: HostTime) {
        let Some(zone) = self.zone.clone() else { return };
        // How much is in one isn't known before something has come.
        let flights = if self.a_cell.is_none() { 1 } else { FLIGHTS };
        let under_way = self.under_way();
        let of_now: Vec<CellAsk> = self
            .flights
            .values()
            .filter(|f| !f.only_hashes && f.what == For::Here)
            .flat_map(|f| f.cells.clone())
            .collect();
        let before: usize = of_now.iter().map(|a| self.counts(a)).sum();
        let mut room = self.speed.unwrap_or(SPEED_FIRST).max(SPEED_LEAST).saturating_sub(before);
        let mut none_yet = of_now.iter().all(|a| a.have.is_some());
        let mut busy: BTreeMap<MemberKey, usize> = BTreeMap::new();
        self.flights.values().for_each(|f| *busy.entry(f.to).or_default() += 1);
        let mut asks: Vec<(MemberKey, Vec<CellAsk>)> = Vec::new();
        let mut nobody = Vec::new();
        let may = |w: &&Want| self.only.as_ref().is_none_or(|only| only.contains(&w.ask.cell));
        for w in self.wants.iter().filter(may).filter(|w| !under_way.contains_key(&w.ask.cell)) {
            let (to, all_said) = (self.whom(w), self.all_said(w));
            if to.is_none() || all_said {
                nobody.push(w.ask.cell);
            }
            let Some(k) = to else { continue };
            let counts = self.counts(&w.ask);
            // Always one at least, however large it turns out. What is only asked about doesn't wait for room: there is never more of it than some requests
            // hold, and while something large comes, on a long walk for good, it would never have its turn.
            if room < counts && !none_yet && w.ask.have.is_none() {
                continue;
            }
            match asks.iter_mut().find(|(to, cells)| *to == k && cells.len() < MAX_CELLS) {
                Some((_, cells)) => cells.push(w.ask),
                None if busy.get(&k).is_some_and(|n| *n >= flights) => continue,
                None => {
                    *busy.entry(k).or_default() += 1;
                    asks.push((k, vec![w.ask]));
                }
            }
            none_yet &= w.ask.have.is_some();
            room = room.saturating_sub(counts);
        }
        for cell in nobody {
            let tried = self.tried.remove(&cell).unwrap_or_default();
            if self.nobody.insert(cell) {
                let all = (cell, MemberKey([0; 32]))..=(cell, MemberKey([0xff; 32]));
                let silent = self.silent.range(all.clone()).next().is_some();
                let not_of = self.not_of.range(all).map(|(_, (_, at))| *at);
                let at = not_of.chain(tried.said.into_values().map(|(at, _)| at)).min().unwrap_or(self.at);
                self.events.push(CellEvent::Nobody { cell, at, silent });
            }
        }
        for (to, mut cells) in asks {
            // An answer is limited, and whoever gives it goes by the order, but always gives the first of what isn't the same. By turns that is something
            // that is missing here, and something that is another now: neither waits for all of the others.
            if cells.iter().any(|a| a.have.is_some()) && cells.iter().any(|a| a.have.is_none()) {
                let asks_again = self.asks_again.remove(&to);
                if !asks_again {
                    self.asks_again.insert(to);
                }
                cells.sort_by_key(|a| a.have.is_some() != asks_again);
            }
            for c in &cells {
                self.nobody.remove(&c.cell);
                let round = self.tried.entry(c.cell).or_default();
                round.was_new = !round.said.contains_key(&to);
            }
            self.request(line, to, (self.at, zone.clone()), cells, (false, For::Here, self.an_answer()), now);
        }
    }

    fn request(
        &mut self,
        line: LineId,
        to: MemberKey,
        (at, zone): (Frame, Zone),
        cells: Vec<CellAsk>,
        (only_hashes, what, most): (bool, For, usize),
        now: HostTime,
    ) {
        let is_once = |(n, a): (usize, &CellAsk)| cells[..n].iter().all(|b| (b.cell, b.within) != (a.cell, a.within));
        debug_assert!(cells.iter().enumerate().all(is_once), "a place twice in one message is refused: {cells:?}");
        self.last_re = self.last_re.wrapping_add(1);
        let re = self.last_re;
        // What was asked of them before comes first on the line.
        let before = self.flights.values().filter(|f| f.to == to).flat_map(|f| &f.cells);
        let bytes: usize = before.chain(&cells).map(|a| self.counts(a)).sum();
        let takes = bytes as f64 / self.speed.unwrap_or(SPEED_FIRST).max(SPEED_LEAST) as f64;
        let patience = SILENT + Duration::from_secs_f64(takes.min(60.0));
        let root = Hash::ZERO;
        let guessed = if only_hashes || what != For::Here { Vec::new() } else { self.guessed.clone() };
        let near = zone.clone();
        let msg = Msg::CellsRequest {
            at: Key::new(line, at),
            root,
            re,
            only_hashes,
            old: matches!(what, For::Old | For::Real),
            far: matches!(what, For::Far | For::Real),
            zone: near,
            cells: cells.clone(),
            guessed,
            most: u32::try_from(most).unwrap_or(u32::MAX),
        };
        let (says, proof, got) = (Vec::new(), None, Pieces::default());
        let (asked, last) = (now, now);
        let flight = Flight { to, at, zone, cells, only_hashes, what, asked, last, patience, says, proof, got };
        self.flights.insert(re, flight);
        self.out.push((to, msg));
    }

    /// About how many bytes one answer may bring: what the line carries in two seconds.
    fn an_answer(&self) -> usize {
        2 * self.speed.unwrap_or(SPEED_FIRST / 2).max(SPEED_LEAST)
    }

    /// `asker` wants cells of this member.
    pub(crate) fn on_request(
        &mut self,
        asker: MemberKey,
        (re, at, zone): (u32, Frame, Zone),
        (cells, guessed): (Vec<CellAsk>, Vec<ObjectId>),
        (only_hashes, old, far): (bool, bool, bool),
        most: u32,
    ) {
        if self.is_asked(&asker, re) {
            return;
        }
        // (@physics-2) What the driver never answers, since the asker had given it up and asked again meanwhile, must not count for good: after sixteen of those they would never hear
        // anything of this member again.
        if self.asked.iter().filter(|a| a.0 == asker).count() >= MOST_ASKED
            && let Some(i) = self.asked.iter().position(|a| a.0 == asker)
        {
            let (_, old, since) = self.asked.remove(i);
            self.events.retain(|e| !matches!(e, CellEvent::Wanted { asker: k, re, .. } if (*k, *re) == (asker, old)));
            if self.let_go.insert(asker) {
                self.events.push(CellEvent::LetGo { asker, waited_s: self.now.secs_since(since) });
            }
        }
        self.asked.push((asker, re, self.now));
        let most = most as usize;
        self.events.push(CellEvent::Wanted { asker, re, at, zone, cells, guessed, only_hashes, old, far, most });
    }

    /// `from` says that cells they gave are others now. What waits for the driver costs it nothing yet, and it is said again.
    pub(crate) fn on_changed(&mut self, from: MemberKey, cells: Vec<CellKey>) {
        let theirs = |e: &&CellEvent| matches!(e, CellEvent::Changed { from: f, .. } if *f == from);
        if self.events.iter().filter(theirs).count() < MOST_ASKED {
            self.events.push(CellEvent::Changed { from, cells });
        }
    }

    /// A piece of an answer. `false` for one that nobody asked for, or that isn't put together right.
    pub(crate) fn on_reply(
        &mut self,
        from: MemberKey,
        (re, at): (u32, Frame),
        part: Part,
        (says, proof): (Vec<Says>, Option<CellsProof>),
        bytes: &Bytes,
        now: HostTime,
    ) -> bool {
        // Of whoever could name no frame, the answer does. So does an older copy: it may be from before a return.
        let any = |f: &Flight| f.at == Frame(0) || matches!(f.what, For::Old | For::Real);
        let named = |f: &Flight| f.at == at || any(f) && !f.got.has_any();
        let Some(f) = self.flights.get_mut(&re).filter(|f| f.to == from && named(f)) else { return false };
        // The lane brings each once. One that comes twice says nothing against what is here.
        if f.got.has(part.i) {
            return false;
        }
        f.at = at;
        let first = part.i == 0;
        let words = says.len();
        let right = words == if first { f.cells.len() } else { 0 } && f.got.put(part, bytes);
        if !right {
            let Some(f) = self.flights.remove(&re) else { return false };
            let why = format!(
                "piece {} of {}, {} bytes, with {words} words for {} cells; {} bytes of {} pieces were here",
                part.i,
                part.of,
                bytes.len(),
                f.cells.len(),
                f.got.len(),
                f.got.of
            );
            self.events.push(CellEvent::Misfit { from, at, why });
            if f.what != For::Here {
                return false;
            }
            f.cells.iter().for_each(|c| self.cant((c.cell, f.at), from, (AGAIN, false), now));
            self.no_common(&f);
            return false;
        }
        if first {
            (f.says, f.proof) = (says, proof);
        }
        f.last = now;
        let more = !f.got.is_whole();
        // They send one after the other: what was asked of them later waits for this one, and may still come.
        self.flights.range_mut(re..).filter(|(_, f)| f.to == from).for_each(|(_, f)| f.last = now);
        if more {
            return true;
        }
        let Some(f) = self.flights.remove(&re) else { return false };
        self.whole(f, now);
        true
    }

    fn whole(&mut self, f: Flight, now: HostTime) {
        // Of a place where they will be somebody is also given what the giver only guesses.
        let guesses = f.what == For::Here && !f.only_hashes;
        let comes = |s: &Says| matches!(s, Says::Here(_)) || guesses && matches!(s, Says::Guess(_));
        if !f.says.iter().any(comes) {
            if let ([c], [says], false) = (&f.cells[..], &f.says[..], f.only_hashes)
                && c.cell == EVERYTHING
            {
                self.events.push(CellEvent::Refused { from: f.to, at: f.at, says: *says });
            }
            self.no_common(&f);
        }
        let Flight { to: from, at, zone, cells, says, proof, got, asked, only_hashes, what, .. } = f;
        let came = got.into_bytes();
        if what != For::Here {
            let (cells, arrival) = (cells.into_iter().zip(says).collect(), came);
            self.events.push(match what {
                For::Old => CellEvent::Old { from, only_age: only_hashes, at, zone, cells, proof, arrival },
                For::Real => CellEvent::Real { from, at, zone, cells, proof, arrival },
                _ => CellEvent::Far { from, at, zone, cells, proof, arrival },
            });
            return;
        }
        if only_hashes {
            let cells = cells.into_iter().zip(says).collect();
            self.events.push(CellEvent::Hashes { from, at, zone, cells, proof, bytes: came });
            return;
        }
        let here = says.iter().filter(|s| comes(s)).count();
        if let Some(each) = came.len().checked_div(here) {
            let took = now.0.saturating_sub(asked.0).max(1_000_000);
            let half = |was: Option<usize>, is: usize| Some(was.map_or(is, |w| w / 2 + is / 2));
            self.a_cell = half(self.a_cell, each);
            // A short one says nothing: most of its time is the way there and back.
            if came.len() >= SPEED_LEAST / 2 {
                self.speed = half(self.speed, (came.len() as i128 * 1_000_000_000 / i128::from(took)) as usize);
            }
        }
        for (c, s) in cells.iter().zip(&says) {
            self.silent.remove(&(c.cell, from));
            self.not_yet.remove(&(c.cell, from));
            match s {
                // What had no room is asked for with the next request.
                Says::Here(_) | Says::Guess(_) | Says::Same | Says::NoRoom => {}
                Says::NotWhole | Says::NotKept | Says::Older(_) => self.cant((c.cell, at), from, (AGAIN, false), now),
                // Not asked for as it is any more: the driver names its parts next. A cell alone has none, and always comes: whoever says that of one is wrong.
                Says::TooMuch if !c.within => self.cant((c.cell, at), from, (AGAIN, false), now),
                Says::TooMuch => {
                    self.wants.retain(|w| w.ask.cell != c.cell);
                    self.events.push(CellEvent::TooMuch { cell: c.cell });
                }
                Says::NotYet => {
                    self.silent.insert((c.cell, from), now);
                    self.not_yet.insert((c.cell, from), now);
                    self.cant((c.cell, at), from, (SOON, true), now);
                }
            }
        }
        // It is the driver's now, whether it is right or not.
        let given: BTreeSet<CellKey> = (cells.iter().zip(&says))
            .filter(|(_, s)| matches!(s, Says::Here(_) | Says::Guess(_) | Says::Same))
            .map(|(c, _)| c.cell)
            .collect();
        self.wants.retain(|w| !given.contains(&w.ask.cell));
        self.tried.retain(|c, _| !given.contains(c));
        for since in given.iter().filter_map(|c| self.since.remove(c)) {
            let took = now.secs_since(since);
            self.takes = Some(self.takes.map_or(took, |t| t * 0.9 + took * 0.1));
        }
        if !given.is_empty() {
            let cells = cells.into_iter().zip(says).collect();
            self.events.push(CellEvent::Came { from, at, zone, cells, proof, arrival: came });
        }
    }
}

impl Diverge {
    /// (Regions, step 3c) What is fetched and what is wanted of this member ([`Cells`]).
    pub fn cells(&mut self) -> &mut Cells {
        &mut self.cells
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: LineId = LineId(Hash([7; 32]));
    const A: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);
    const F: Frame = Frame(120);

    fn s(secs: f64) -> HostTime {
        HostTime((secs * 1e9) as i64)
    }

    fn cell(n: i128) -> CellKey {
        CellKey { level: -5, c: [n, 0, 0] }
    }

    fn near() -> Zone {
        Zone { centres: Centres::of(pe_seams::Pos::ORIGIN, -5).expect("a place"), cells: 3 }
    }

    fn want(n: i128, whom: &[MemberKey]) -> Want {
        Want { ask: CellAsk { cell: cell(n), within: false, have: None }, whom: whom.to_vec() }
    }

    fn hash(n: i128) -> Hash {
        Hash::of("cells.test", &n.to_le_bytes())
    }

    /// The requests among `out`: to whom, which number, of what frame, and the cells.
    fn asked(out: &[(MemberKey, Msg)]) -> Vec<(MemberKey, u32, Frame, Vec<i128>)> {
        let one = |(to, m): &(MemberKey, Msg)| match m {
            Msg::CellsRequest { at, re, cells, .. } => {
                Some((*to, *re, at.frame, cells.iter().map(|c| c.cell.c[0]).collect()))
            }
            _ => None,
        };
        out.iter().filter_map(one).collect()
    }

    /// An answer in one piece.
    fn answer(c: &mut Cells, from: MemberKey, re: u32, says: Vec<Says>, bytes: usize, now: HostTime) -> bool {
        c.on_reply(from, (re, F), Part::ONLY, (says, None), &Bytes::from(vec![5; bytes]), now)
    }

    /// The whole domain comes from one member, in pieces, and it is known how much of it is here. Its giver has to put it together first, so silence says nothing for a
    /// while; and as long as pieces come it may take any time. If it stops, that is said once. Red with the time of a cell for it.
    #[test]
    fn a_whole_domain_may_take_its_time() {
        let mut c = Cells::default();
        c.ask_all(LINE, A, (F, &near()), s(0.0));
        let out = c.tick(LINE, s(0.0));
        let [(A, Msg::CellsRequest { at, re, cells, only_hashes: false, .. })] = &out[..] else { panic!("{out:?}") };
        assert_eq!((at.frame, &cells[..]), (F, &[CellAsk::ALL][..]));
        assert_eq!(c.all_loads(), None, "nothing is here yet");
        c.tick(LINE, s(14.0));
        let piece = |c: &mut Cells, i: u32, now: f64| {
            let says = if i == 0 { vec![Says::Here(hash(1))] } else { Vec::new() };
            c.on_reply(A, (*re, F), Part { i, of: 3 }, (says, None), &Bytes::from(vec![1; ANSWER_PIECE]), s(now))
        };
        assert!(piece(&mut c, 0, 14.5));
        assert_eq!(c.all_loads(), Some((ANSWER_PIECE, 3 * ANSWER_PIECE)));
        c.tick(LINE, s(29.0));
        assert!(piece(&mut c, 1, 29.0));
        c.tick(LINE, s(43.0));
        assert!(c.events().is_empty());
        let mut stops = c.clone();
        assert!(piece(&mut c, 2, 43.5));
        let events = c.events();
        assert!(
            matches!(&events[..], [CellEvent::Came { from: A, at: F, arrival, .. }] if arrival.len() == 3 * ANSWER_PIECE)
        );
        assert_eq!(c.all_loads(), None);
        stops.tick(LINE, s(80.0));
        assert!(matches!(stops.events()[..], [CellEvent::Nobody { cell: EVERYTHING, .. }]));
        assert_eq!(stops.all_loads(), None);
    }

    /// (Case 4, `l4-753d`, @engine-architect) The world that it was asked for is gone. The answer that is here comes to nobody any more, nor does the one still on its way, and nobody is asked for what
    /// was wanted then. Whoever said that they don't have a place is asked for it at once when it is wanted again, and if they still don't, that is said again. What others have asked and what whoever
    /// starts waits for stays. Red with the answers that are here left there, with those on their way taken, and with what each said before remembered.
    #[test]
    fn what_was_asked_for_the_world_before_comes_to_nobody() {
        let mut c = Cells { a_cell: Some(1), ..Cells::default() };
        c.want(F, near(), vec![want(1, &[A]), want(2, &[B]), want(3, &[A])], Vec::new(), s(0.0));
        let out = asked(&c.tick(LINE, s(0.0)));
        let of = |out: &[(MemberKey, u32, Frame, Vec<i128>)], who: MemberKey| {
            out.iter().find(|(to, ..)| *to == who).map(|(_, re, _, cells)| (*re, cells.clone())).expect("it is asked")
        };
        let ((of_a, cells), (of_b, _)) = (of(&out, A), of(&out, B));
        assert_eq!(cells, [1, 3]);
        assert!(answer(&mut c, A, of_a, vec![Says::Here(hash(1)), Says::NotWhole], 10, s(0.1)));
        // Nobody has the third one, and that has been said.
        assert_eq!(asked(&c.tick(LINE, s(0.2))), []);
        c.on_request(B, (7, F, near()), (vec![CellAsk::COMMON], Vec::new()), (false, false, false), 0);
        c.ask_all(LINE, A, (F, &near()), s(0.2));
        let all = c.last_re;
        assert_eq!(asked(&c.tick(LINE, s(0.2))), [(A, all, F, vec![0])], "that goes out");
        c.forget_asked();
        let events = c.events();
        assert!(matches!(events[..], [CellEvent::Wanted { asker: B, re: 7, .. }]), "{events:?}");
        assert!(!answer(&mut c, B, of_b, vec![Says::Here(hash(2))], 10, s(0.3)), "it was asked for before");
        assert!(c.events().is_empty() && c.under_way().keys().eq([&EVERYTHING]));
        assert!(answer(&mut c, A, all, vec![Says::Here(hash(9))], 10, s(0.3)), "whoever starts waits for it");
        assert!(matches!(c.events()[..], [CellEvent::Came { from: A, .. }]));
        assert_eq!(asked(&c.tick(LINE, s(0.4))), [], "nothing is wanted yet");
        c.want(F, near(), vec![want(3, &[A])], Vec::new(), s(0.5));
        let (re, cells) = of(&asked(&c.tick(LINE, s(0.5))), A);
        assert_eq!(cells, [3], "at once");
        assert!(answer(&mut c, A, re, vec![Says::NotWhole], 0, s(0.6)));
        c.tick(LINE, s(0.7));
        assert!(
            matches!(&c.events()[..], [CellEvent::Nobody { cell: x, .. }] if *x == cell(3)),
            "and it is said again"
        );
    }

    /// The lane brings the pieces of an answer in any order. Whatever comes first, all of it is put together as it was given, also for whoever named no frame. Red with only the next piece taken: a newcomer got the whole domain seven times and
    /// threw it away each time (case 26, two real games).
    #[test]
    fn the_pieces_of_an_answer_come_in_any_order() {
        let whole: Vec<u8> = (0..3 * ANSWER_PIECE + 100).map(|i| (i / 1000) as u8).collect();
        let all: Vec<(Part, Bytes)> = pieces(&Bytes::from(whole.clone())).collect();
        assert_eq!(all.len(), 4);
        let asks = |common: bool| {
            let mut c = Cells::default();
            match common {
                true => c.ask_common(LINE, A, (None, &near()), false, s(0.0)),
                false => c.ask_all(LINE, A, (F, &near()), s(0.0)),
            }
            c.tick(LINE, s(0.0));
            c
        };
        let put = |c: &mut Cells, n: usize| {
            let (part, bytes) = &all[n];
            let says = if n == 0 { vec![Says::Here(hash(1))] } else { Vec::new() };
            c.on_reply(A, (1, F), *part, (says, None), bytes, s(0.1))
        };
        for order in [[0, 1, 2, 3], [3, 2, 1, 0], [1, 0, 3, 2], [0, 3, 1, 2], [2, 3, 0, 1]] {
            for common in [false, true] {
                let mut c = asks(common);
                for (k, n) in order.into_iter().enumerate() {
                    assert!(c.events().is_empty(), "{order:?}: it isn't whole yet");
                    assert!(put(&mut c, n), "{order:?}, {n}");
                    let here: usize = order[..=k].iter().map(|n| all[*n].1.len()).sum();
                    let loads = (k < 3 && !common).then_some((here, 4 * ANSWER_PIECE));
                    assert_eq!(c.all_loads(), loads, "{order:?}: what came early counts");
                }
                let events = c.events();
                let [CellEvent::Came { from: A, at: F, cells, arrival, .. }] = &events[..] else {
                    panic!("{order:?}: {} events", events.len())
                };
                assert!(cells[0].1 == Says::Here(hash(1)) && arrival[..] == whole[..], "{order:?}: other bytes");
            }
        }
        // One that comes twice changes nothing.
        let mut c = asks(false);
        assert_eq!([2, 2, 0, 0, 1, 2, 3].map(|n| put(&mut c, n)), [true, false, true, false, true, false, true]);
        let events = c.events();
        assert!(matches!(&events[..], [CellEvent::Came { arrival, .. }] if arrival[..] == whole[..]));
        // One of another answer ends it, and the log hears why.
        let mut c = asks(false);
        assert!(put(&mut c, 2));
        assert!(!c.on_reply(A, (1, F), Part { i: 1, of: 3 }, (Vec::new(), None), &all[1].1, s(0.2)));
        let events = c.events();
        assert!(
            matches!(&events[..], [CellEvent::Misfit { from: A, .. }, CellEvent::Nobody { cell: EVERYTHING, .. }]),
            "{events:?}"
        );
        // With one that never comes it is given up after its time.
        let mut c = asks(false);
        assert_eq!([3, 0, 2].map(|n| put(&mut c, n)), [true; 3]);
        c.tick(LINE, s(14.0));
        assert!(c.events().is_empty());
        c.tick(LINE, s(30.0));
        assert!(matches!(c.events()[..], [CellEvent::Nobody { cell: EVERYTHING, .. }]));
    }

    /// Where members send each other what concerns them, no two have the same actions. Two are compared by those that both were to have:
    /// with each other, and with this machine. Where one of them says nothing of the other they aren't. Red with the sets alone.
    #[test]
    fn two_are_compared_by_the_actions_both_were_to_have() {
        let says = |set, acts: &[(MemberKey, u8)]| {
            let acts = acts.iter().map(|(k, n)| (*k, Short([*n; 16]))).collect();
            CellsProof::new(hash(set), hash(0), acts)
        };
        let (me, a) = (MemberKey([9; 32]), says(1, &[(B, 5), (MemberKey([9; 32]), 6)]));
        for (b, alike) in [
            (says(2, &[(A, 5)]), true),
            (says(2, &[(A, 4)]), false),
            (says(2, &[]), false),
            (says(2, &[(me, 5)]), false),
            (says(1, &[]), true),
        ] {
            assert_eq!((a.is_like(&A, &b, &B), b.is_like(&B, &a, &A)), (alike, alike), "{b:?}");
        }
        let own = |set, acts: Option<u8>| a.is_like_own(&me, &hash(set), || acts.map(|n| Short([n; 16])));
        assert_eq!([own(1, None), own(2, Some(6)), own(2, Some(5)), own(2, None)], [true, true, false, false]);
    }

    /// Cells of the same giver go in one request, in the order wanted, all of one frame, and nothing is asked for twice.
    #[test]
    fn what_one_has_is_asked_for_at_once() {
        let mut c = Cells::default();
        c.want(F, near(), vec![want(3, &[A, B]), want(1, &[B]), want(2, &[A])], Vec::new(), s(0.0));
        let out = c.tick(LINE, s(0.0));
        assert_eq!(asked(&out), [(A, 1, F, vec![3, 2]), (B, 2, F, vec![1])]);
        assert!(c.tick(LINE, s(0.1)).is_empty());
        // Wanted of a newer frame meanwhile: what is under way isn't asked for again. The next request to the same one waits for the first answer.
        c.want(Frame(124), near(), vec![want(3, &[A, B]), want(4, &[A])], Vec::new(), s(0.2));
        assert_eq!(asked(&c.tick(LINE, s(0.2))), []);
        assert!(answer(&mut c, A, 1, vec![Says::Here(hash(3)), Says::Here(hash(2))], 100, s(0.3)));
        let [CellEvent::Came { from: A, at: F, cells, arrival, .. }] = &c.events()[..] else { panic!("one answer") };
        assert_eq!((cells.len(), arrival.len()), (2, 100));
        assert_eq!(asked(&c.tick(LINE, s(0.4))), [(A, 3, Frame(124), vec![4])], "what came isn't asked for again");
        assert!((c.takes() - 0.3).abs() < 0.01, "{}", c.takes());
    }

    /// Until it is known how much is in a cell, one request goes to each member. After that several wait behind each other on a slow line, and none of them
    /// is given up while something comes of one before it: each is asked for once. But one that nothing comes of is given up, though something comes of
    /// one after it. Red with each waiting for its own time, and with all of them waiting for any.
    #[test]
    fn what_waits_behind_something_large_isn_t_asked_for_twice() {
        let mut c = Cells::default();
        let all = |from: i128| (from..80).map(|n| want(n, &[A])).collect::<Vec<_>>();
        c.want(F, near(), all(0), Vec::new(), s(0.0));
        let first = asked(&c.tick(LINE, s(0.0)));
        let [(A, re, F, named)] = &first[..] else { panic!("one: {first:?}") };
        assert!(asked(&c.tick(LINE, s(0.1))).is_empty(), "nothing is known yet");
        let n = named.len() as i128;
        assert!(answer(&mut c, A, *re, (0..n).map(|n| Says::Here(hash(n))).collect(), 64 << 10, s(0.2)));
        // One place after the other, as somebody walks.
        let mut under_way = Vec::new();
        for k in 0..3 {
            c.want(F, near(), vec![want(100 + k, &[A])], Vec::new(), s(0.3));
            under_way.extend(asked(&c.tick(LINE, s(0.3))));
        }
        let res: Vec<u32> = under_way.iter().map(|(_, re, ..)| *re).collect();
        assert_eq!(res.len(), 3);
        // The second one comes for twelve seconds, a piece each second. Nothing ever comes of the first.
        let mut again = Vec::new();
        for i in 0..12u32 {
            let now = s(1.0 + f64::from(i));
            let says = if i == 0 { vec![Says::Here(hash(101))] } else { Vec::new() };
            let piece = Bytes::from(vec![5; ANSWER_PIECE]);
            assert!(c.on_reply(A, (res[1], F), Part { i, of: 12 }, (says, None), &piece, now), "{i}");
            c.want(F, near(), vec![want(100, &[A]), want(102, &[A])], Vec::new(), now);
            again.extend(asked(&c.tick(LINE, now)).into_iter().flat_map(|(.., cells)| cells));
        }
        assert!(again.contains(&100) && !again.contains(&102), "asked for again: {again:?}");
        assert!(answer(&mut c, A, res[2], vec![Says::Here(hash(102))], 100, s(12.5)), "it was only waiting");
    }

    /// (@engine-architect) Where others are, what is here is asked about again with each frame that is stated. That takes no place's turn that isn't here
    /// at all, however large those have turned out: one of them is always under way, and comes first in its answer. Red with every cell counted for
    /// the same: a newcomer asked for what they had, again and again, and never got the rest.
    #[test]
    fn what_is_missing_doesn_t_wait_for_what_may_be_old() {
        let mut c = Cells::default();
        c.want(F, near(), vec![want(0, &[A])], Vec::new(), s(0.0));
        c.tick(LINE, s(0.0));
        assert!(
            answer(&mut c, A, 1, vec![Says::Here(hash(0))], 200 << 10, s(4.0)),
            "more than the line carries in a second"
        );
        c.events();
        let again = |n: i128| {
            let w = want(n, &[A]);
            Want { ask: CellAsk { have: Some(hash(n)), ..w.ask }, ..w }
        };
        let wants = || (1..26).map(again).chain([want(100, &[A]), want(101, &[A])]).collect::<Vec<_>>();
        c.want(F, near(), wants(), Vec::new(), s(4.1));
        let [(A, re, F, named)] = &asked(&c.tick(LINE, s(4.1)))[..] else { panic!("one request") };
        assert_eq!((named[0], named.len()), (100, 26), "{named:?}");
        // The second one waits for the first, and what is asked for again doesn't hold it up.
        let says = std::iter::once(Says::Here(hash(100))).chain((1..26).map(|_| Says::Same)).collect();
        assert!(answer(&mut c, A, *re, says, 200 << 10, s(8.0)));
        let wants = (1..26).map(again).chain([want(101, &[A])]).collect();
        c.want(F, near(), wants, Vec::new(), s(8.1));
        let next = asked(&c.tick(LINE, s(8.1)));
        assert!(next[0].3.contains(&101), "{next:?}");
        assert_eq!((next[0].3[0], next[0].3.len()), (1, 26), "what may be old has its turn as well");
    }

    /// (@chunks-reviewer) What is nearest goes first, missing or not, and one large place takes up all the room. What may be old is asked about all the same. Red
    /// with it held to the room that is left.
    #[test]
    fn what_may_be_old_doesn_t_wait_for_something_large() {
        let mut c = Cells::default();
        c.want(F, near(), vec![want(0, &[A])], Vec::new(), s(0.0));
        c.tick(LINE, s(0.0));
        assert!(answer(&mut c, A, 1, vec![Says::Here(hash(0))], 200 << 10, s(4.0)));
        let again = |n: i128| {
            let w = want(n, &[A]);
            Want { ask: CellAsk { have: Some(hash(n)), ..w.ask }, ..w }
        };
        c.want(
            F,
            near(),
            [want(100, &[A]), want(101, &[A])].into_iter().chain((1..26).map(again)).collect(),
            Vec::new(),
            s(4.1),
        );
        let asks = asked(&c.tick(LINE, s(4.1)));
        let named: Vec<i128> = asks.into_iter().flat_map(|(.., named)| named).collect();
        assert_eq!(named, std::iter::once(100).chain(1..26).collect::<Vec<_>>());
        // And while that is on its way.
        c.want(F, near(), vec![want(101, &[A]), again(30)], Vec::new(), s(4.2));
        let asks = asked(&c.tick(LINE, s(4.2)));
        assert_eq!(asks.into_iter().flat_map(|(.., named)| named).collect::<Vec<_>>(), [30]);
    }

    /// (@engine-architect) The turns are each giver's own. Red with one for all of them: of two who are both asked for both, one would always hear first
    /// of what is missing, and the other never.
    #[test]
    fn with_each_of_two_what_is_missing_goes_first_every_other_time() {
        let mut c = Cells::default();
        let of = |k: MemberKey, from: i128| {
            let again = move |n: i128| {
                let w = want(n, &[k]);
                Want { ask: CellAsk { have: Some(hash(n)), ..w.ask }, ..w }
            };
            (from..from + 25).map(again).chain([want(from + 99, &[k])])
        };
        let mut first = Vec::new();
        for i in 0..4 {
            let now = f64::from(i);
            c.want(F, near(), of(A, 0).chain(of(B, 1000)).collect(), Vec::new(), s(now));
            let asks = asked(&c.tick(LINE, s(now)));
            assert_eq!(asks.iter().map(|(to, _, _, named)| (*to, named.len())).collect::<Vec<_>>(), [(A, 26), (B, 26)]);
            first.push([&asks[0], &asks[1]].map(|(.., named)| named[0] % 1000 == 99));
            for (to, re, _, named) in asks {
                assert!(answer(&mut c, to, re, vec![Says::NoRoom; named.len()], 0, s(now + 0.1)));
            }
        }
        assert_eq!(first, [[true; 2], [false; 2], [true; 2], [false; 2]]);
    }

    /// More than one answer may bring is to be asked for in parts, and what had no room comes next time. Neither is said to be nobody's.
    #[test]
    fn what_is_too_much_for_one_answer_is_said_to_be_that() {
        let mut c = Cells::default();
        let within = |n| {
            let w = want(n, &[A, B]);
            Want { ask: CellAsk { within: true, ..w.ask }, ..w }
        };
        c.want(F, near(), vec![within(0), want(1, &[A]), want(2, &[A])], Vec::new(), s(0.0));
        let out = c.tick(LINE, s(0.0));
        assert!(matches!(&out[..], [(A, Msg::CellsRequest { most: 262_144, .. })]), "{out:?}");
        assert!(answer(&mut c, A, 1, vec![Says::TooMuch, Says::Here(hash(1)), Says::NoRoom], 100, s(0.1)));
        let events = c.events();
        assert!(
            matches!(&events[..], [CellEvent::TooMuch { cell: big }, CellEvent::Came { .. }] if *big == cell(0)),
            "{events:?}"
        );
        let next = |c: &mut Cells, at| -> Vec<i128> {
            asked(&c.tick(LINE, s(at))).into_iter().flat_map(|(.., cells)| cells).collect()
        };
        assert_eq!(next(&mut c, 0.1), [2], "at once");
        // The driver names the cell alone, and its parts.
        c.want(F, near(), vec![want(2, &[A]), want(0, &[A]), want(20, &[A])], Vec::new(), s(0.2));
        assert_eq!(next(&mut c, 0.2), [0, 20]);
        assert!(c.events().is_empty());
        // Whoever says it of a cell alone hasn't given it: the next one is asked. Red with it named to the driver, who asks the same one at once.
        let mut c = Cells::default();
        c.want(F, near(), vec![want(0, &[A, B])], Vec::new(), s(0.0));
        assert_eq!(asked(&c.tick(LINE, s(0.0))), [(A, 1, F, vec![0])]);
        assert!(answer(&mut c, A, 1, vec![Says::TooMuch], 0, s(0.1)));
        assert_eq!(asked(&c.tick(LINE, s(0.1))), [(B, 2, F, vec![0])]);
        assert!(c.events().is_empty());
    }

    /// Before a joiner's world has started, agreement names nobody as present, tick after tick. What the joiner asked for to start
    /// with is still taken. Once it's known who is there, what somebody else was asked for is forgotten. Red with nobody known taken
    /// for nobody there: every answer was a stale one, and no one ever came into a domain of cells.
    #[test]
    fn what_a_joiner_asked_for_is_taken_before_anybody_is_known() {
        let mut d = crate::Diverge::new(MemberKey([9; 32]), crate::Config::default());
        d.set_members(&[]);
        for re in [1, 2] {
            d.cells().ask_common(LINE, A, (None, &near()), false, s(0.0));
            assert_eq!(d.cells().tick(LINE, s(0.0)).len(), 1);
            d.set_members(if re == 1 { &[] } else { &[B] });
            assert_eq!(answer(d.cells(), A, re, vec![Says::Here(hash(0))], 10, s(0.1)), re == 1);
            assert_eq!(d.cells().events().len(), usize::from(re == 1));
        }
    }

    /// Whoever hasn't got a cell whole isn't asked for it again for two seconds, and the next one is. Red with the same one asked
    /// over and over: a cell that only the second one has never comes.
    #[test]
    fn the_next_one_is_asked_where_the_first_can_t() {
        let mut c = Cells::default();
        c.want(F, near(), vec![want(1, &[A, B]), want(2, &[A, B])], Vec::new(), s(0.0));
        c.tick(LINE, s(0.0));
        assert!(answer(&mut c, A, 1, vec![Says::NotWhole, Says::Here(hash(2))], 10, s(0.1)));
        assert_eq!(asked(&c.tick(LINE, s(0.2))), [(B, 2, F, vec![1])]);
        assert!(answer(&mut c, B, 2, vec![Says::NotKept], 0, s(0.3)));
        c.events();
        assert!(c.tick(LINE, s(0.4)).is_empty());
        assert_eq!(c.events(), [CellEvent::Nobody { cell: cell(1), at: F, silent: false }]);
        c.tick(LINE, s(1.0));
        assert_eq!(c.events(), [], "said once");
        assert_eq!(asked(&c.tick(LINE, s(2.2))), [(A, 3, F, vec![1])], "and then the first again");
        // In a moment is soon.
        assert!(answer(&mut c, A, 3, vec![Says::NotYet], 0, s(2.3)));
        c.want(F, near(), vec![want(1, &[A])], Vec::new(), s(2.4));
        assert_eq!(asked(&c.tick(LINE, s(2.45))), [(A, 4, F, vec![1])]);
    }

    /// Whoever hasn't got a cube with all in it is asked for the cell alone at once. Red if they are left out for two seconds.
    #[test]
    fn a_cube_nobody_has_whole_is_asked_for_alone_at_once() {
        let mut c = Cells::default();
        let mut cube = want(1, &[A]);
        cube.ask.within = true;
        c.want(F, near(), vec![cube.clone()], Vec::new(), s(0.0));
        c.tick(LINE, s(0.0));
        assert!(answer(&mut c, A, 1, vec![Says::NotWhole], 0, s(0.1)));
        c.tick(LINE, s(0.1));
        assert_eq!(c.events(), [CellEvent::Nobody { cell: cell(1), at: F, silent: false }]);
        c.want(F, near(), vec![cube.clone()], Vec::new(), s(0.2));
        assert!(c.tick(LINE, s(0.2)).is_empty(), "not the same again");
        cube.ask.within = false;
        c.want(F, near(), vec![cube], Vec::new(), s(0.3));
        assert_eq!(asked(&c.tick(LINE, s(0.3))), [(A, 2, F, vec![1])]);
    }

    /// Somebody who says nothing, or "not yet", may have the cell: that nobody has it isn't said for sure until they have answered. Red with
    /// silence taken for a no: whoever goes on alone would keep an old version though somebody has a newer one; and with the silence
    /// of somebody who has left still counted.
    #[test]
    fn whoever_says_nothing_may_have_it() {
        let nobody = |c: &mut Cells| -> Vec<bool> {
            let one = |e| if let CellEvent::Nobody { silent, .. } = e { Some(silent) } else { None };
            c.events().into_iter().filter_map(one).collect()
        };
        let mut c = Cells::default();
        c.want(F, near(), vec![want(1, &[A])], Vec::new(), s(0.0));
        c.tick(LINE, s(0.0));
        c.tick(LINE, s(3.5));
        assert_eq!(nobody(&mut c), [true]);
        let since = |c: &Cells, t: f64| c.may_come(&cell(1), &|m, since| *m == A && since == s(t));
        assert!(since(&c, 3.5));
        assert_eq!(asked(&c.tick(LINE, s(5.6))), [(A, 2, F, vec![1])]);
        assert!(answer(&mut c, A, 2, vec![Says::NotWhole], 0, s(5.7)));
        c.tick(LINE, s(5.8));
        assert_eq!(nobody(&mut c), [false], "now it is a no");
        assert_eq!(c.said_not_yet(&A, &cell(1)), None, "silence and a no are no \"not yet\"");
        assert!(!c.may_come(&cell(1), &|_, _| true));
        c.tick(LINE, s(7.8));
        assert!(answer(&mut c, A, 3, vec![Says::NotYet], 0, s(7.9)));
        c.tick(LINE, s(7.95));
        assert_eq!(nobody(&mut c), [true]);
        // Asked twice more without a word: they have said nothing since that "not yet".
        assert_eq!(asked(&c.tick(LINE, s(8.1))), [(A, 4, F, vec![1])]);
        c.tick(LINE, s(12.0));
        assert_eq!(asked(&c.tick(LINE, s(14.1))), [(A, 5, F, vec![1])]);
        c.tick(LINE, s(18.0));
        assert!(since(&c, 7.9));
        assert_eq!(c.said_not_yet(&A, &cell(1)), Some(s(7.9)));
        assert_eq!(c.unsaid(&cell(1)), [(A, s(7.9), true)]);
        // One says nothing and the other one no. Once the first has left it is a no.
        let mut c = Cells::default();
        c.want(F, near(), vec![want(1, &[A, B])], Vec::new(), s(0.0));
        c.tick(LINE, s(0.0));
        assert_eq!(asked(&c.tick(LINE, s(3.5))), [(B, 2, F, vec![1])]);
        assert!(answer(&mut c, B, 2, vec![Says::NotWhole], 0, s(3.6)));
        c.tick(LINE, s(3.7));
        assert_eq!(nobody(&mut c), [true]);
        c.want(F, near(), vec![want(1, &[B])], Vec::new(), s(3.8));
        c.tick(LINE, s(3.8));
        assert_eq!(nobody(&mut c), [false]);
    }

    /// Everybody is asked once before anybody is asked again, so it's known in time that nobody has a cell: also of two who say nothing, for whom
    /// three seconds are waited each, and of many whose answers take a while together. Whoever says "not yet" is asked again in between. Red with
    /// whoever is free asked first: the round never ended (@chunks-reviewer).
    #[test]
    fn a_round_ends_however_many_there_are() {
        let ends = |c: &mut Cells| c.events().iter().any(|e| matches!(e, CellEvent::Nobody { .. }));
        let mut c = Cells::default();
        c.want(F, near(), vec![want(1, &[A, B])], Vec::new(), s(0.0));
        let mut asks = Vec::new();
        let ended = (0..200).map(|i| f64::from(i) * 0.1).find(|t| {
            asks.extend(asked(&c.tick(LINE, s(*t))).into_iter().map(|a| a.0));
            ends(&mut c)
        });
        assert_eq!(asks, [A, B]);
        assert!(ended.is_some_and(|t| (6.0..7.5).contains(&t)), "{ended:?}");
        assert!(c.may_come(&cell(1), &|m, since| *m == A && since < s(4.0)), "since they were given up first");
        assert!(matches!(c.unsaid(&cell(1))[..], [(A, _, false), (B, _, false)]));
        assert_eq!((c.wanted_since(&cell(1)), c.wanted_since(&cell(2))), (Some(s(0.0)), None));

        let many: Vec<MemberKey> = (1..=20).map(|n| MemberKey([n; 32])).collect();
        for soon in [false, true] {
            let mut c = Cells::default();
            c.want(F, near(), vec![want(1, &many)], Vec::new(), s(0.0));
            let (mut asks, mut t) = (Vec::new(), 0.0);
            while !ends(&mut c) {
                assert!(t < 10.0, "{asks:?}");
                for (to, re, ..) in asked(&c.tick(LINE, s(t))) {
                    let says = if soon && to == many[0] { Says::NotYet } else { Says::NotWhole };
                    assert!(answer(&mut c, to, re, vec![says], 0, s(t + 0.15)));
                    asks.push(to);
                }
                t += 0.151;
            }
            let of_first = asks.iter().filter(|k| **k == many[0]).count();
            assert_eq!(asks.iter().collect::<BTreeSet<_>>().len(), 20);
            assert!(if soon { of_first > 5 } else { asks.len() == 20 }, "{asks:?}");
        }

        // Two who will have it in a moment are asked by turns with whoever has it.
        let (mut c, c3) = (Cells::default(), MemberKey([3; 32]));
        c.want(F, near(), vec![want(1, &[A, B, c3])], Vec::new(), s(0.0));
        let mut asks = Vec::new();
        for i in 0..6 {
            let t = 0.151 * f64::from(i);
            for (to, re, ..) in asked(&c.tick(LINE, s(t))) {
                let says = if to == c3 { Says::Here(hash(1)) } else { Says::NotYet };
                assert!(answer(&mut c, to, re, vec![says], 10, s(t + 0.15)));
                asks.push(to);
            }
        }
        assert_eq!(asks, [A, B, A, c3], "by turns, and then it is here");

        // Whoever didn't answer when they were asked for hashes alone hasn't said that they don't have it.
        let mut c = Cells::default();
        let ask = CellAsk { cell: cell(1), within: false, have: None };
        c.ask_hashes(LINE, A, (F, &near()), &[ask], s(0.0));
        c.tick(LINE, s(0.0));
        c.tick(LINE, s(3.5));
        c.want(F, near(), vec![want(1, &[B, A])], Vec::new(), s(3.6));
        assert_eq!(asked(&c.tick(LINE, s(3.6))), [(B, 2, F, vec![1])]);
        assert!(answer(&mut c, B, 2, vec![Says::NotWhole], 0, s(3.7)));
        assert_eq!(asked(&c.tick(LINE, s(3.8))), [(A, 3, F, vec![1])]);
        assert_eq!(c.events(), []);
    }

    /// A request that brings nothing for three seconds is given up, and what comes of it later is thrown away. One that keeps
    /// coming isn't, however long it takes.
    #[test]
    fn a_silent_giver_is_left_and_a_slow_one_isn_t() {
        let mut c = Cells::default();
        c.want(F, near(), vec![want(1, &[A, B])], Vec::new(), s(0.0));
        c.tick(LINE, s(0.0));
        assert!(c.tick(LINE, s(2.9)).is_empty());
        assert_eq!(asked(&c.tick(LINE, s(3.5))), [(B, 2, F, vec![1])]);
        assert!(!answer(&mut c, A, 1, vec![Says::Here(hash(1))], 10, s(3.6)), "too late");
        for i in 0..5 {
            let says = if i == 0 { vec![Says::Here(hash(1))] } else { Vec::new() };
            let now = s(6.0 + 2.5 * f64::from(i));
            assert!(c.tick(LINE, now).is_empty(), "piece {i}");
            assert!(c.on_reply(B, (2, F), Part { i, of: 5 }, (says, None), &Bytes::from(vec![1; 9]), now));
        }
        assert!(matches!(&c.events()[..], [CellEvent::Came { from: B, arrival, .. }] if arrival.len() == 45));
    }

    /// An answer to something else, with a word where none belongs, without a word for each cell, or from somebody who wasn't asked, brings
    /// nothing in.
    #[test]
    fn an_answer_that_doesn_t_fit_is_thrown_away() {
        let says = || vec![Says::Here(hash(1))];
        let given = |from, re, part, says: Vec<Says>| {
            let mut c = Cells::default();
            c.want(F, near(), vec![want(1, &[A])], Vec::new(), s(0.0));
            c.tick(LINE, s(0.0));
            let took = c.on_reply(from, (re, F), part, (says, None), &Bytes::from_static(b"cells"), s(0.1));
            (took, c.events().iter().filter(|e| !matches!(e, CellEvent::Misfit { .. })).count())
        };
        assert_eq!(given(A, 1, Part::ONLY, says()), (true, 1));
        assert_eq!(given(B, 1, Part::ONLY, says()), (false, 0));
        assert_eq!(given(A, 2, Part::ONLY, says()), (false, 0));
        assert_eq!(given(A, 1, Part { i: 1, of: 2 }, says()), (false, 0));
        assert_eq!(given(A, 1, Part::ONLY, Vec::new()), (false, 0));
        assert_eq!(given(A, 1, Part { i: 0, of: u32::MAX }, says()), (false, 0));
    }

    /// About a second's worth is under way: with cells of 50 KB each on a line that carries 200 KB a second, four, and the first of
    /// the list first.
    #[test]
    fn no_more_is_under_way_than_the_line_carries_in_a_second() {
        let mut c = Cells::default();
        // More than the first round's guess of what goes over the line.
        let mut left: Vec<i128> = (0..200).collect();
        let list = |left: &[i128]| left.iter().map(|&n| want(n, &[A])).collect::<Vec<_>>();
        let (mut now, mut most) = (0.0, 0);
        c.want(F, near(), list(&left), Vec::new(), s(0.0));
        for round in 0..200 {
            for (_, re, _, cells) in asked(&c.tick(LINE, s(now))) {
                assert_eq!(cells[0], left[0], "the first of what isn't under way");
                left.retain(|n| !cells.contains(n));
                now += cells.len() as f64 * 0.25;
                if round > 6 {
                    most = most.max(cells.len());
                }
                let says = cells.iter().map(|n| Says::Here(hash(*n))).collect();
                let bytes = Bytes::from(vec![0; cells.len() * 50_000]);
                let pieces: Vec<Bytes> = bytes.chunks(ANSWER_PIECE).map(Bytes::copy_from_slice).collect();
                let mut says = Some(says);
                for (i, b) in pieces.iter().enumerate() {
                    let part = Part { i: i as u32, of: pieces.len() as u32 };
                    assert!(c.on_reply(A, (re, F), part, (says.take().unwrap_or_default(), None), b, s(now)));
                }
            }
            if left.is_empty() {
                break;
            }
        }
        assert!(left.is_empty() && (3..=5).contains(&most), "{left:?}, {most} at once");
    }

    /// The giver's side: a request is handed to the driver once, and its answer goes out in pieces that the asker puts together
    /// again. Nobody has more than sixteen waiting, and nothing goes to somebody who has left.
    #[test]
    fn what_is_given_comes_whole() {
        let (mut giver, mut asker) = (Cells::default(), Cells::default());
        asker.want(F, near(), vec![want(1, &[A]), want(2, &[A])], vec![ObjectId::from_u128(5)], s(0.0));
        for (_, m) in asker.tick(LINE, s(0.0)) {
            let Msg::CellsRequest { at, re, only_hashes, old, far, zone, cells, guessed, most, .. } =
                Msg::decode(&m.encode().unwrap()).unwrap()
            else {
                panic!("a request")
            };
            giver.on_request(B, (re, at.frame, zone.clone()), (cells.clone(), guessed), (only_hashes, old, far), most);
            giver.on_request(B, (re, at.frame, zone), (cells, Vec::new()), (only_hashes, old, far), most);
        }
        let events = giver.events();
        let [
            CellEvent::Wanted {
                asker: B,
                re,
                at: F,
                zone,
                cells,
                guessed,
                only_hashes: false,
                old: false,
                far: false,
                most: 262_144,
            },
        ] = &events[..]
        else {
            panic!("{events:?}")
        };
        assert_eq!(*zone, near());
        assert_eq!((cells.len(), &guessed[..]), (2, &[ObjectId::from_u128(5)][..]));
        let bytes: Bytes = (0..200_000u32).map(|n| n as u8).collect::<Vec<u8>>().into();
        let given = vec![Says::Here(hash(1)), Says::Same];
        let says = |acts: u8| CellsProof::new(hash(8), hash(9), vec![(B, Short([acts; 16]))]);
        let signs = |cells: &[(CellAsk, Says)]| signed_bytes(LINE, F, &near(), cells, &says(1));
        let proof = |of: &[(CellAsk, Says)]| Some(CellsProof { sig: signs(of), ..says(1) });
        let of: Vec<_> = cells.iter().copied().zip(given.clone()).collect();
        assert_ne!(signs(&of), signs(&[(of[0].0, Says::Here(hash(3))), of[1]]), "another hash");
        assert_ne!(signs(&of), signs(&[(of[0].0, Says::Guess(hash(1))), of[1]]), "a guess");
        assert_ne!(signs(&of), signs(&[(CellAsk { within: true, ..of[0].0 }, of[0].1), of[1]]), "with all in it");
        assert_ne!(signs(&of), signed_bytes(LINE, F, &near(), &of, &says(2)), "other actions");
        giver.give(LINE, (B, *re, F), given, proof(&of), bytes.clone());
        giver.give(LINE, (B, *re, F), vec![Says::Same, Says::Same], None, Bytes::new());
        let out = giver.tick(LINE, s(0.1));
        assert_eq!(out.len(), 4, "in pieces, and once");
        for (_, m) in out {
            let Msg::CellsReply { at, re, part, says, proof, bytes, .. } = Msg::decode(&m.encode().unwrap()).unwrap()
            else {
                panic!("a reply")
            };
            assert!(asker.on_reply(A, (re, at.frame), part, (says, proof), &bytes, s(0.2)));
        }
        let events = asker.events();
        let [CellEvent::Came { arrival, cells, proof: Some(p), .. }] = &events[..] else { panic!("{events:?}") };
        assert_eq!((arrival, cells[1].1, &p.sig), (&bytes, Says::Same, &signs(&of)));

        for re in 100..200 {
            giver.on_request(B, (re, F, near()), (Vec::new(), Vec::new()), (false, false, false), 0);
        }
        let re = |e: &CellEvent| if let CellEvent::Wanted { re, .. } = e { *re } else { panic!("{e:?}") };
        let events = giver.events();
        let (said, wants): (Vec<_>, Vec<_>) = events.iter().partition(|e| matches!(e, CellEvent::LetGo { .. }));
        assert!(matches!(said[..], [CellEvent::LetGo { asker: B, .. }]), "once: {said:?}");
        assert_eq!(wants.into_iter().map(re).collect::<Vec<_>>(), (184..200).collect::<Vec<_>>());
        giver.only_with(&[A]);
        giver.give(LINE, (B, 199, F), Vec::new(), None, Bytes::new());
        assert!(giver.tick(LINE, s(0.3)).is_empty());
    }

    /// (@physics-2) Some questions are never answered: the asker had given them up and asked for the same again, and only the newer one is. Whoever has asked so for longer than that still gets answers,
    /// however many were left, and no more than sixteen of one member ever wait. Red with those counted for good: after the sixteenth nothing of theirs is even heard.
    #[test]
    fn whoever_was_not_answered_sixteen_times_is_still_answered() {
        let mut giver = Cells::default();
        // How many questions are heard, and after how long one was let go of, if that is said.
        let heard = |giver: &mut Cells| {
            let events = giver.events();
            let waited =
                |e: &CellEvent| if let CellEvent::LetGo { waited_s, .. } = e { Some(waited_s.round()) } else { None };
            let wants = events.iter().filter(|e| matches!(e, CellEvent::Wanted { .. })).count();
            (wants, events.iter().find_map(waited))
        };
        for re in 1..=100 {
            giver.on_request(B, (re, F, near()), (Vec::new(), Vec::new()), (false, false, false), 0);
            // Of every two one is left, and with the thirty-second question B's first one goes: sixteen are left by then.
            let waited = (re == 32).then_some(30.0);
            assert_eq!(heard(&mut giver), (1, waited), "question {re} is heard");
            // Every other one is left.
            if re % 2 == 0 {
                giver.give(LINE, (B, re, F), Vec::new(), None, Bytes::new());
                let out = giver.tick(LINE, s(f64::from(re)));
                assert!(matches!(out[..], [(B, Msg::CellsReply { re: of, .. })] if of == re), "{re}: {out:?}");
                assert!(!giver.is_asked(&B, re));
            }
            // Nobody else's go for theirs.
            giver.on_request(A, (re, F, near()), (Vec::new(), Vec::new()), (false, false, false), 0);
            assert_eq!(heard(&mut giver).0, 1, "A's {re}");
            assert!([A, B].iter().all(|k| (1..=re).filter(|n| giver.is_asked(k, *n)).count() <= 16));
        }
        assert!(giver.is_asked(&B, 99) && !giver.is_asked(&B, 1) && giver.is_asked(&A, 85) && !giver.is_asked(&A, 84));
        giver.give(LINE, (B, 1, F), Vec::new(), None, Bytes::new());
        assert!(giver.tick(LINE, s(200.0)).is_empty(), "nobody waits for that any more");
    }

    /// (@chunks-reviewer) Somebody waits for the whole domain, which takes long to put together, and asks for the same place again and again meanwhile. Each of those takes the last one's place, so
    /// they still get the domain. Red with the ones before counted as well.
    #[test]
    fn what_is_asked_again_pushes_nothing_out() {
        let mut giver = Cells::default();
        let ask = |giver: &mut Cells, re: u32, cell: CellAsk| {
            giver.on_request(B, (re, F, near()), (vec![cell], Vec::new()), (false, false, false), 0);
        };
        ask(&mut giver, 1, CellAsk::ALL);
        for re in 2..=40 {
            ask(&mut giver, re, CellAsk { cell: cell(1), within: false, have: None });
            if re > 2 {
                giver.is_over(&B, re - 1);
            }
        }
        assert!(giver.events().iter().all(|e| matches!(e, CellEvent::Wanted { .. })));
        assert!(giver.is_asked(&B, 1) && giver.is_asked(&B, 40) && !giver.is_asked(&B, 39));
        giver.give(LINE, (B, 1, F), vec![Says::Here(hash(1))], None, Bytes::from_static(b"all of it"));
        assert!(matches!(giver.tick(LINE, s(1.0))[..], [(B, Msg::CellsReply { re: 1, .. })]));
    }

    /// That cells are others now goes in as many messages as it takes, and no more than sixteen of one member wait.
    #[test]
    fn what_has_changed_is_said() {
        let (mut giver, mut asker) = (Cells::default(), Cells::default());
        let cells: Vec<CellKey> = (0..MAX_CELLS as i128 + 3).map(cell).collect();
        giver.tell_changed(LINE, B, F, &cells);
        let mut heard = Vec::new();
        for (to, m) in giver.tick(LINE, s(0.0)) {
            let Msg::CellsChanged { cells, .. } = Msg::decode(&m.encode().unwrap()).unwrap() else { panic!("{m:?}") };
            assert_eq!(to, B);
            asker.on_changed(A, cells);
        }
        for e in asker.events() {
            let CellEvent::Changed { from: A, cells } = e else { panic!("{e:?}") };
            heard.push(cells);
        }
        assert_eq!((heard.len(), heard.concat()), (2, cells));
        (0..40).for_each(|n| asker.on_changed(if n % 2 == 0 { A } else { B }, vec![cell(n)]));
        assert_eq!(asker.events().len(), 32);
    }

    /// Only the hashes: what a second one has of the same cells at the same frame, or that they can't say.
    #[test]
    fn a_second_one_is_asked_for_the_hashes_alone() {
        let mut c = Cells::default();
        let asks = [1, 2].map(|n| CellAsk { cell: cell(n), within: true, have: Some(hash(n)) });
        c.ask_hashes(LINE, B, (F, &near()), &asks, s(0.0));
        let out = c.tick(LINE, s(0.0));
        assert!(matches!(&out[..], [(B, Msg::CellsRequest { only_hashes: true, .. })]));
        assert!(c.under_way().is_empty(), "nothing is fetched");
        assert!(answer(&mut c, B, 1, vec![Says::Here(hash(1)), Says::NotWhole], 0, s(0.1)));
        let alone = |n| CellAsk { cell: cell(n), within: true, have: None };
        let cells = vec![(alone(1), Says::Here(hash(1))), (alone(2), Says::NotWhole)];
        assert_eq!(
            c.events(),
            [CellEvent::Hashes { from: B, at: F, zone: near(), cells, proof: None, bytes: Bytes::new() }]
        );
    }

    /// An older copy, or how old it is: whatever they say comes as what it is, also a "no", and says nothing of who has the cell now. If
    /// nothing comes, whoever asked counts the time. Red with a "no" kept for the ordinary asking, and with nobody told of it.
    #[test]
    fn an_older_copy_is_asked_for_beside_everything_else() {
        let mut c = Cells::default();
        let ask = CellAsk { cell: cell(1), within: false, have: None };
        c.ask_old(LINE, A, (F, &near()), &[ask], true, s(0.0));
        c.ask_old(LINE, B, (F, &near()), &[ask], false, s(0.0));
        let out = c.tick(LINE, s(0.0));
        let is = |i: usize, of: MemberKey, age: bool| {
            let (to, m) = &out[i];
            let m = Msg::decode(&m.encode().unwrap()).unwrap();
            *to == of && matches!(m, Msg::CellsRequest { only_hashes, old: true, .. } if only_hashes == age)
        };
        assert!(is(0, A, true) && is(1, B, false), "{out:?}");
        assert!(answer(&mut c, A, 1, vec![Says::Older(Frame(70))], 0, s(0.1)));
        assert!(answer(&mut c, B, 2, vec![Says::NotWhole], 0, s(0.1)));
        let old = |from, only_age, says| CellEvent::Old {
            from,
            only_age,
            at: F,
            zone: near(),
            cells: vec![(ask, says)],
            proof: None,
            arrival: Bytes::new(),
        };
        assert_eq!(c.events(), [old(A, true, Says::Older(Frame(70))), old(B, false, Says::NotWhole)]);
        // Neither has been asked for the cell as it is now.
        c.want(F, near(), vec![want(1, &[B, A])], vec![], s(0.2));
        assert_eq!(asked(&c.tick(LINE, s(0.2))), [(B, 3, F, vec![1])]);
        c.ask_old(LINE, A, (F, &near()), &[ask], true, s(0.3));
        c.tick(LINE, s(0.3));
        c.tick(LINE, s(60.0));
        assert!(!c.may_come(&cell(1), &|m, _| *m == A), "nobody thinks that they have it");
    }

    /// (Case 44) What somebody had in a place before a return is from an earlier frame than the one that is asked about, and it comes whole all the same, as of that one. A cell as it is now has to be of the
    /// frame asked for. Red if both have to be.
    #[test]
    fn an_older_copy_may_be_of_an_earlier_frame() {
        let ask = CellAsk { cell: cell(1), within: false, have: None };
        let of = |i: u32| Part { i, of: 2 };
        let (earlier, piece) = (Frame(F.0 - 1), Bytes::from(vec![1; ANSWER_PIECE]));
        for old in [true, false] {
            let mut c = Cells::default();
            if old {
                c.ask_old(LINE, A, (F, &near()), &[ask], false, s(0.0));
            } else {
                c.want(F, near(), vec![want(1, &[A])], vec![], s(0.0));
            }
            assert_eq!(c.tick(LINE, s(0.0)).len(), 1);
            assert_eq!(c.on_reply(A, (1, earlier), of(0), (vec![Says::Here(hash(1))], None), &piece, s(0.1)), old);
            assert!(
                !c.on_reply(A, (1, Frame(1)), of(1), (vec![], None), &piece, s(0.1)),
                "both pieces are of one frame"
            );
            assert_eq!(c.on_reply(A, (1, earlier), of(1), (vec![], None), &piece, s(0.2)), old);
            let came = c.events();
            let is = |e: &CellEvent| matches!(e, CellEvent::Old { at, arrival, .. } if *at == earlier && arrival.len() == 2 * ANSWER_PIECE);
            assert!(came.iter().all(is) && came.len() == usize::from(old), "{came:?}");
        }
    }

    /// Cells to store are asked for under a tag of their own, of whichever frame the giver has, and what comes of it says nothing of who has
    /// them for a player who walks there. Red if the answer has to be of the frame asked for, and with a "no" kept for the ordinary asking.
    #[test]
    fn cells_to_store_are_asked_for_beside_everything_else() {
        let mut c = Cells::default();
        c.ask_far(LINE, A, &[cell(1), cell(2)], s(0.0));
        let out = c.tick(LINE, s(0.0));
        let [(A, m)] = &out[..] else { panic!("{out:?}") };
        let bytes = m.encode().unwrap();
        assert_eq!(bytes[1], 30);
        assert!(matches!(Msg::decode(&bytes).unwrap(), Msg::CellsRequest { far: true, old: false, .. }));
        assert!(answer(&mut c, A, 1, vec![Says::Here(hash(1)), Says::NotWhole], 10, s(0.1)));
        let [CellEvent::Far { from: A, at: F, cells, arrival, .. }] = &c.events()[..] else { panic!("an answer") };
        assert_eq!((cells[0].1, cells[1].1, arrival.len()), (Says::Here(hash(1)), Says::NotWhole, 10));
        c.want(F, near(), vec![want(2, &[A])], vec![], s(0.2));
        assert_eq!(asked(&c.tick(LINE, s(0.2))), [(A, 2, F, vec![2])], "asked at once");
    }

    #[test]
    fn a_place_for_a_merge_later_is_asked_for_apart_from_all_others() {
        let mut c = Cells::default();
        c.ask_real(LINE, A, Frame(7), &[(cell(1), true)], 1_000, s(0.0));
        let out = c.tick(LINE, s(0.0));
        let [(A, m)] = &out[..] else { panic!("{out:?}") };
        let back = Msg::decode(&m.encode().unwrap()).unwrap();
        let Msg::CellsRequest { at, far: true, old: true, most: 1_000, cells, .. } = back else { panic!("{m:?}") };
        assert_eq!((at.frame, cells[0].within), (Frame(7), true));
        // Of another frame than the one asked for.
        assert!(answer(&mut c, A, 1, vec![Says::Here(hash(1))], 10, s(0.1)));
        let [CellEvent::Real { from: A, at: F, cells, .. }] = &c.events()[..] else { panic!("an answer") };
        assert_eq!(cells[0].1, Says::Here(hash(1)));
    }
}
