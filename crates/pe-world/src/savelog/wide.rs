//! What a home's file has of the domain that lies in no object (regions, `42-opening-a-part.md` 5): what no part of it can
//! say ([`Wide`]), and until when time ran in each cell ([`Stood`]).

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::coords::{CellKey, MAX_LEVEL, MIN_LEVEL};
use pe_core::{Frame, Hash, LineId, MemberKey, ObjectId};

use super::by_place::{key, kind, path, top_cubes, within};
use crate::World;
use crate::called::{self, Called};
use crate::cleared::{self, Cleared};
use crate::content::Rd;
use crate::guests::Guests;

/// Facts about the whole domain that a part of it doesn't show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wide {
    /// Whose things went, and up to which step: a cell that isn't here still has theirs in the file
    /// ([`World::clear_late`]).
    pub cleared: Cleared,
    /// What was called back, and at which step, for the same reason ([`World::call_late`]).
    pub called: Called,
    /// What each guest has made, and what lies in each cube of theirs.
    pub guests: Guests,
    /// The height things stand at, and the floor's top ([`crate::preset::home::ground_y`]).
    pub ground: [f64; 2],
    /// What marks where members arrive ([`crate::preset::ARRIVAL`]), if anything does.
    pub arrival: Option<ObjectId>,
    /// The step up to which time ran in the cells that [`Stood`] doesn't name: `None` as long as all of the domain is loaded in
    /// every session, up to the last step then.
    pub rest: Option<u64>,
    /// The last sessions that saved into the file, the newest at the end.
    pub sessions: Vec<Lived>,
    /// What the states of this session's cells contain that are in the file ([`Of::past`]). A step from before the session has none of it.
    pub pasts: Vec<Past>,
    /// Which of them the session itself is in, as [`Of::past`] says it.
    pub now: u32,
}

/// Somebody came back, and what they had done apart was joined: who, and the domain's step of it.
pub type Return = (MemberKey, u64);
/// The returns that a state contains.
pub type Past = BTreeSet<Return>;

/// How old a state of a cell is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Age {
    pub past: Past,
    /// It goes on from the place's real state, and not from an older copy that was used for lack of it.
    pub real: bool,
    /// The domain's step.
    pub step: u64,
    /// Nothing in it is a guess.
    pub sure: bool,
}

impl Age {
    /// Which of two states of a cell counts (`47-storing-far-places.md` 3a): the one that contains more returns, then a real one, then the
    /// later. `None` if each contains a return that the other lacks. The step alone doesn't say it: a return changes what was, also
    /// where time stands still since long ago, and whoever began a place without its state can have gone on for longer.
    pub fn order(&self, other: &Age) -> Option<Ordering> {
        match (self.past.is_superset(&other.past), other.past.is_superset(&self.past)) {
            (true, true) => Some((self.real, self.step, self.sure).cmp(&(other.real, other.step, other.sure))),
            (true, false) => Some(Ordering::Greater),
            (false, true) => Some(Ordering::Less),
            (false, false) => None,
        }
    }
}

/// A session that a file was saved in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lived {
    pub line: LineId,
    /// The domain's steps before it ([`World::steps_before`]).
    pub before: u64,
    /// Up to which step the file has it. `None`: up to the last one in the file, for it is the session that saved that.
    pub last: Option<u64>,
}

/// So many of them stay. Whoever comes back into a session from before more of them has their whole place worked out by the first use.
const SESSIONS: usize = 8;

/// Its heights are numbers: each equals itself.
impl Eq for Wide {}

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

impl Wide {
    /// What `w` says of it, but for what marks where members arrive ([`Wide::find_arrival`]); the rest is `self`'s.
    pub fn of(self, w: &World) -> Wide {
        Wide { cleared: w.cleared().clone(), called: w.called().clone(), guests: w.guests().clone(), ..self }
    }

    /// The session that saved this is over, with `step` as its last one in the file.
    pub(super) fn ended(mut self, step: u64) -> Wide {
        self.sessions.iter_mut().filter(|s| s.last.is_none()).for_each(|s| s.last = Some(step));
        self
    }

    /// `w`'s session saves it from now on. A world without a line is in none.
    pub(super) fn lives_in(mut self, w: &World) -> Wide {
        let now = Lived { line: w.line(), before: w.steps_before(), last: None };
        if now.line != LineId::default() && self.sessions.last() != Some(&now) {
            self = self.ended(w.steps());
            self.sessions.push(now);
            self.sessions.drain(..self.sessions.len().saturating_sub(SESSIONS));
        }
        self
    }

    /// Up to which frame of the session on `line` the file has what was done in a cell in which time stood still after step `stopped`; 0 if
    /// it has nothing of that session. `last` is the last step in the file. The step alone doesn't say it: the domain may have gone on
    /// in another session since.
    pub fn shared(&self, line: LineId, stopped: u64, last: u64) -> Frame {
        let of = self.sessions.iter().rev().find(|s| s.line == line);
        of.map_or(Frame(0), |s| Frame(s.last.unwrap_or(last).min(stopped).saturating_sub(s.before)))
    }

    /// What a state of `step` contains that `of` is said of; `last`: the session goes on with it.
    pub(super) fn past(&self, of: &Of, step: u64, last: bool) -> Past {
        // The past of an earlier session is everybody's by now.
        if self.sessions.last().is_some_and(|s| step <= s.before) {
            return Past::new();
        }
        let n = if last { self.now } else { of.past };
        n.checked_sub(1).and_then(|n| self.pasts.get(n as usize)).cloned().unwrap_or_default()
    }

    /// Looks for what marks where members arrive among all names in `w`. Every part has it, so this is right in one too.
    pub fn find_arrival(&mut self, w: &World) {
        self.arrival = crate::preset::arrival_marker(w);
    }

    /// Gives `w`, a part of the domain just made of its saved objects, what the whole of it has.
    pub fn put_into(&self, w: &mut World) {
        w.cleared = Arc::new(self.cleared.clone());
        w.called = Arc::new(self.called.clone());
        w.guests = Arc::new(self.guests.clone());
    }

    pub(super) fn encode(&self) -> Vec<u8> {
        let mut b = Vec::new();
        for rows in [cleared::entries(&self.cleared), called::entries(&self.called), self.guests.entries()] {
            b.extend_from_slice(&(rows.len() as u64).to_le_bytes());
            for part in rows.iter().flat_map(|(k, v)| [k, v]) {
                b.push(part.len() as u8);
                b.extend_from_slice(part);
            }
        }
        self.ground.iter().for_each(|y| b.extend_from_slice(&y.to_bits().to_le_bytes()));
        b.extend_from_slice(&self.arrival.unwrap_or(ObjectId::NONE).to_u128().to_le_bytes());
        b.push(u8::from(self.rest.is_some()));
        b.extend_from_slice(&self.rest.unwrap_or(0).to_le_bytes());
        b.push(self.sessions.len() as u8);
        for s in &self.sessions {
            b.extend_from_slice(&s.line.0.0);
            b.extend_from_slice(&s.before.to_le_bytes());
            b.push(u8::from(s.last.is_some()));
            b.extend_from_slice(&s.last.unwrap_or(0).to_le_bytes());
        }
        b.extend_from_slice(&self.now.to_le_bytes());
        b.extend_from_slice(&(self.pasts.len() as u64).to_le_bytes());
        for p in &self.pasts {
            b.extend_from_slice(&(p.len() as u64).to_le_bytes());
            for (who, step) in p {
                b.extend_from_slice(&who.0);
                b.extend_from_slice(&step.to_le_bytes());
            }
        }
        b
    }

    pub(super) fn decode(b: &[u8]) -> Option<Wide> {
        let mut r = Rd(b);
        let mut rows = || -> Option<Rows> {
            let n = r.count(r.0.len())?;
            let mut part = || {
                let len = r.take(1)?[0];
                r.take(len.into()).map(<[u8]>::to_vec)
            };
            (0..n).map(|_| Some((part()?, part()?))).collect()
        };
        let (cleared, called, guests) = (rows()?, rows()?, rows()?);
        fn of(rows: &Rows) -> Vec<(&[u8], &[u8])> {
            rows.iter().map(|(k, v)| (&k[..], &v[..])).collect()
        }
        let (cleared, called) = (cleared::from_entries(&of(&cleared))?, called::from_entries(&of(&called))?);
        let guests = Guests::from_entries(&of(&guests))?;
        let mut n = || r.take(8).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes);
        let ground = [f64::from_bits(n()?), f64::from_bits(n()?)];
        let arrival = ObjectId::from_u128(r.u128()?).some();
        fn maybe(r: &mut Rd<'_>) -> Option<Option<u64>> {
            let has = r.take(1)?[0];
            let n = u64::from_le_bytes(r.take(8)?.try_into().ok()?);
            (has < 2 && (has == 1 || n == 0)).then_some((has == 1).then_some(n))
        }
        let rest = maybe(&mut r)?;
        let count = r.take(1)?[0];
        let lived = |r: &mut Rd<'_>| {
            let line = LineId(Hash(r.take(32)?.try_into().ok()?));
            let before = u64::from_le_bytes(r.take(8)?.try_into().ok()?);
            Some(Lived { line, before, last: maybe(r)? })
        };
        let sessions = (0..count).map(|_| lived(&mut r)).collect::<Option<Vec<_>>>()?;
        let now = r.u32()?;
        let past = |r: &mut Rd<'_>| {
            let one = |r: &mut Rd<'_>| {
                let who = MemberKey(r.take(32)?.try_into().ok()?);
                Some((who, u64::from_le_bytes(r.take(8)?.try_into().ok()?)))
            };
            (0..r.count(r.0.len())?).map(|_| one(r)).collect::<Option<Past>>()
        };
        let count = r.count(r.0.len())?;
        let pasts = (0..count).map(|_| past(&mut r)).collect::<Option<Vec<_>>>()?;
        let right = ground.iter().all(|y| y.is_finite()) && sessions.len() <= SESSIONS && r.0.is_empty();
        right.then_some(Wide { cleared, called, guests, ground, arrival, rest, sessions, pasts, now })
    }
}

/// What of a domain wasn't sure when it was saved ([`crate::open`]): since which of its steps. Whoever opens it can tell a guess
/// from what everybody agreed on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Unsure {
    /// Objects, by their numbers.
    pub things: BTreeMap<u64, u64>,
    /// Cells in which something may be missing or too much.
    pub cells: BTreeMap<CellKey, u64>,
    /// Things that a newer state of their cell didn't have, without a word that they are gone: they are elsewhere, or a state of
    /// where they are now is still to come. Since that state's step.
    pub absent: BTreeMap<u64, u64>,
}

impl Unsure {
    /// Makes `self` what the lists of a change say of it.
    pub(super) fn apply(
        &mut self,
        things: BTreeMap<u64, Option<u64>>,
        cells: BTreeMap<CellKey, Option<u64>>,
        absent: BTreeMap<u64, Option<u64>>,
    ) {
        fn set<K: Ord>(of: &mut BTreeMap<K, u64>, by: BTreeMap<K, Option<u64>>) {
            for (k, since) in by {
                match since {
                    Some(n) => _ = of.insert(k, n),
                    None => _ = of.remove(&k),
                }
            }
        }
        set(&mut self.things, things);
        set(&mut self.cells, cells);
        set(&mut self.absent, absent);
    }
}

/// A cell as bytes: its level and its place.
pub(super) const CELL: usize = 4 + 3 * 16;

pub(super) fn cell_bytes(c: &CellKey) -> [u8; CELL] {
    let mut b = [0; CELL];
    b[..4].copy_from_slice(&c.level.to_le_bytes());
    for (at, x) in b[4..].as_chunks_mut().0.iter_mut().zip(c.c) {
        *at = x.to_le_bytes();
    }
    b
}

pub(super) fn cell_from(b: &[u8]) -> Option<CellKey> {
    let mut r = Rd(b);
    let level = r.u32()? as i32;
    let c = [r.u128()? as i128, r.u128()? as i128, r.u128()? as i128];
    ((MIN_LEVEL..=MAX_LEVEL).contains(&level) && r.0.is_empty()).then_some(CellKey { level, c })
}

/// Until when time ran somewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Until {
    /// Up to this step of the domain ([`World::steps`]).
    Step(u64),
    /// It is loaded in the session that saved it, or was as that ended: up to the last step in the file.
    Last,
}

/// Until when time ran in a cell, or in a cube and everything smaller in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Note {
    pub cell: CellKey,
    pub until: Until,
    pub within: bool,
    pub of: Of,
}

/// What else is known of the state that the file has of a cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Of {
    /// Which of [`Wide::pasts`] it is in, from 1 on; 0 for none, which contains no return. Of a cell in which time runs for the session itself,
    /// that one's ([`Wide::now`]).
    pub past: u32,
    /// It didn't go on from the place's real state ([`Age::real`]).
    pub unreal: bool,
    /// The cell's hash, if it came from somebody else and all of it is in the file.
    pub hash: Hash,
}

const LAST: u64 = u64::MAX;

impl Note {
    /// How long one is as bytes: the cell, the step, whether it is one of all in it and of a state that isn't the real one, the past and
    /// the hash.
    pub(super) const LEN: usize = CELL + 8 + 1 + 4 + 32;

    pub fn new(cell: CellKey, until: Until, within: bool) -> Note {
        Note { cell, until, within, of: Of::default() }
    }

    pub(super) fn to_bytes(self) -> [u8; Note::LEN] {
        let mut b = Vec::with_capacity(Note::LEN);
        b.extend_from_slice(&cell_bytes(&self.cell));
        let step = match self.until {
            Until::Step(n) => n,
            Until::Last => LAST,
        };
        b.extend_from_slice(&step.to_le_bytes());
        b.push(u8::from(self.within) | u8::from(self.of.unreal) << 1);
        b.extend_from_slice(&self.of.past.to_le_bytes());
        b.extend_from_slice(&self.of.hash.0);
        b.try_into().expect("as long as that")
    }

    pub(super) fn from_bytes(b: &[u8]) -> Option<Note> {
        let mut r = Rd(b);
        let cell = cell_from(r.take(CELL)?)?;
        let step = r.take(8).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes)?;
        let marks = r.take(1)?[0];
        let (within, unreal) = (marks & 1 != 0, marks & 2 != 0);
        let past = r.u32()?;
        let of = Of { past, unreal, hash: Hash(r.take(32)?.try_into().ok()?) };
        let until = if step == LAST { Until::Last } else { Until::Step(step) };
        (marks < 4 && r.0.is_empty()).then_some(Note { cell, until, within, of })
    }

    /// Its key in the table of contents.
    pub(super) fn key(&self) -> Vec<u8> {
        note_key(&self.cell)
    }
}

pub(super) fn note_key(c: &CellKey) -> Vec<u8> {
    key(kind::STOOD, &[&path(c)])
}

/// Until when time ran in each cell that isn't as [`Wide::rest`] says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stood(BTreeMap<Vec<u8>, Note>);

impl Stood {
    /// Notes `n`, which takes the place of all said of the cells it is about.
    pub fn set(&mut self, n: Note) {
        if n.within {
            let (from, to) = within(kind::STOOD, &n.cell);
            let old: Vec<Vec<u8>> = self.0.range(from..to).map(|(k, _)| k.clone()).collect();
            for k in &old {
                self.0.remove(k);
            }
        }
        self.0.insert(n.key(), n);
    }

    /// Until when time ran in `cell`; `None` if nothing here says so.
    pub fn until(&self, cell: &CellKey) -> Option<Until> {
        self.note(cell).map(|n| n.until)
    }

    /// The note that says something of `cell`: its own, or that of a cube around it.
    pub fn note(&self, cell: &CellKey) -> Option<&Note> {
        let mut c = *cell;
        loop {
            if let Some(n) = self.0.get(&note_key(&c)).filter(|n| c == *cell || n.within) {
                return Some(n);
            }
            if c.level >= MAX_LEVEL {
                return None;
            }
            c = c.parent();
        }
    }

    /// Whether `inner` is `outer` or lies in it.
    pub(super) fn lies_in(inner: &CellKey, outer: &CellKey) -> bool {
        let up = outer.level - inner.level;
        up >= 0 && (0..3).all(|a| inner.c[a] >> up.min(127) == outer.c[a])
    }

    pub fn notes(&self) -> impl Iterator<Item = &Note> {
        self.0.values()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Notes that say of every cell that time runs in it, for a session that has all of the domain loaded.
    pub fn everywhere() -> Vec<Note> {
        top_cubes().into_iter().map(|cell| Note::new(cell, Until::Last, true)).collect()
    }

    /// The session that saved this is over: what ran up to its last step, `step`, has stood still since.
    pub fn ended(&self, step: u64) -> Vec<Note> {
        let last = self.0.values().filter(|n| n.until == Until::Last);
        last.map(|n| Note { until: Until::Step(step), ..*n }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guests::Count;

    fn cell(level: i32, x: i128) -> CellKey {
        CellKey { level, c: [x, 0, -1] }
    }

    fn lived(n: u8, before: u64, last: Option<u64>) -> Lived {
        Lived { line: LineId(Hash([n; 32])), before, last }
    }

    /// What a file has of a session: up to where it was saved in that one, and in a cell no further than time ran there. What was played
    /// since in another session isn't of it, though the steps went on. Red with the cell's step alone.
    #[test]
    fn a_file_knows_what_it_has_of_a_session() {
        let line = |n: u8| LineId(Hash([n; 32]));
        let mut w = World::new(1, crate::BlobStore::default());
        let mut wide = Wide::default().lives_in(&w);
        assert_eq!(wide.sessions, [], "a world on no line");
        for (n, before, end) in [(1, 0, 500), (2, 500, 900), (3, 900, 1_000)] {
            w.switch_line(line(n));
            w.set_steps_before(before);
            wide = wide.lives_in(&w).lives_in(&w);
            assert_eq!(wide.sessions.len(), usize::from(n));
            if n < 3 {
                wide = wide.ended(end);
            }
        }
        let shared = |n, stopped| wide.shared(line(n), stopped, 1_000).0;
        assert_eq!([shared(1, 300), shared(1, 700), shared(2, 700), shared(2, 1_000)], [300, 500, 200, 400]);
        assert_eq!([shared(2, 300), shared(3, 950), shared(3, 2_000), shared(4, 950)], [0, 50, 100, 0]);
        for n in 10..30 {
            w.switch_line(line(n));
            wide = wide.lives_in(&w);
        }
        assert!(wide.sessions.len() == SESSIONS && wide.sessions.iter().filter(|s| s.last.is_none()).count() == 1);
        assert_eq!(Wide::decode(&wide.encode()), Some(wide));
    }

    #[test]
    fn what_is_wide_is_as_it_was_written() {
        let mut guests = Guests::default();
        guests.members.insert(MemberKey([4; 32]), Count { things: 2, parts: 9 });
        guests.cubes.insert([1, -2, 3], Count { things: 1, parts: 1 });
        let w = Wide {
            cleared: [(MemberKey([9; 32]), 77)].into(),
            called: [(ObjectId::from_u128(7), 78)].into(),
            guests,
            ground: [1.25, -0.3],
            arrival: Some(ObjectId::from_u128(1 << 90)),
            rest: Some(0),
            sessions: vec![lived(1, 0, Some(70)), lived(2, 70, None)],
            pasts: vec![[(MemberKey([4; 32]), 80)].into(), [(MemberKey([4; 32]), 80), (MemberKey([5; 32]), 81)].into()],
            now: 2,
        };
        for w in [w.clone(), Wide::default(), Wide { rest: None, ..w }] {
            let b = w.encode();
            assert_eq!(Wide::decode(&b), Some(w));
            for cut in 0..b.len() {
                assert_eq!(Wide::decode(&b[..cut]), None, "cut at {cut}");
            }
            assert_eq!(Wide::decode(&[&b[..], &[0]].concat()), None);
        }
        for until in [Until::Last, Until::Step(5)] {
            for of in [Of::default(), Of { past: 7, unreal: true, hash: Hash([3; 32]) }] {
                let n = Note { of, ..Note::new(cell(-5, -9), until, true) };
                assert_eq!(Note::from_bytes(&n.to_bytes()), Some(n));
            }
        }
    }

    /// Which of two states counts, by the cases in `47-storing-far-places.md` 3a. Red by the step alone in all but the last two.
    #[test]
    fn the_state_with_more_returns_counts_then_the_real_one() {
        let back = |n: u8| (MemberKey([n; 32]), 10 * u64::from(n));
        let age =
            |past: &[u8], real, step| Age { past: past.iter().map(|n| back(*n)).collect(), real, step, sure: true };
        let old = age(&[1], true, 3_000);
        for (newer, what) in [
            (age(&[1, 2], true, 100), "a return changed a place at rest"),
            (age(&[1, 2], false, 100), "the returns come first"),
            (age(&[1], true, 3_001), "later"),
        ] {
            assert_eq!(
                (newer.order(&old), old.order(&newer)),
                (Some(Ordering::Greater), Some(Ordering::Less)),
                "{what}"
            );
        }
        assert_eq!(age(&[1], false, 4_000).order(&old), Some(Ordering::Less), "begun without the real one");
        assert_eq!(age(&[2], true, 4_000).order(&old), None, "each lacks one");
        assert_eq!(Age { sure: false, ..old.clone() }.order(&old), Some(Ordering::Less), "a guess of the same step");
        assert_eq!(old.order(&old), Some(Ordering::Equal));

        // In the file, what an earlier session's states contained counts as everybody's.
        let wide = Wide {
            sessions: vec![lived(1, 0, Some(70)), lived(2, 70, None)],
            pasts: vec![old.past.clone()],
            now: 1,
            ..Wide::default()
        };
        let of = Of { past: 1, ..Of::default() };
        assert_eq!([(70, false), (71, false), (71, true)].map(|(s, l)| wide.past(&of, s, l).len()), [0, 1, 1]);
        assert_eq!([(71, false), (71, true)].map(|(s, l)| wide.past(&Of::default(), s, l).len()), [0, 1]);
    }

    /// A cube's note stands for all in it until one of those has its own, and takes those away when it is set again.
    #[test]
    fn a_cube_s_note_is_one_of_all_in_it() {
        let mut s = Stood::default();
        let (cube, inner) = (cell(-3, 1), cell(-5, 5));
        assert_eq!(inner.parent().parent(), cube);
        let note = |cell, step, within| Note::new(cell, Until::Step(step), within);
        s.set(note(cube, 10, true));
        let ten = Some(Until::Step(10));
        assert_eq!([cube, inner, cell(-5, 9)].map(|c| s.until(&c)), [ten, ten, None]);
        s.set(note(inner, 20, false));
        assert_eq!(s.until(&inner), Some(Until::Step(20)));
        assert_eq!(s.until(&cell(-6, 10)), Some(Until::Step(10)), "that one says nothing of what is smaller");
        s.set(note(cube, 30, false));
        assert_eq!(
            (s.until(&cube), s.until(&inner), s.until(&cell(-5, 4))),
            (Some(Until::Step(30)), Some(Until::Step(20)), None)
        );
        s.set(Note::new(cube, Until::Last, true));
        assert_eq!((s.until(&inner), s.notes().count()), (Some(Until::Last), 1));
        assert_eq!(s.ended(99), [note(cube, 99, true)]);
        s.set(note(cell(-9, 77), 3, false));
        Stood::everywhere().into_iter().for_each(|n| s.set(n));
        assert_eq!(
            (s.notes().count(), s.until(&cell(-9, 77)), s.until(&inner)),
            (8, Some(Until::Last), Some(Until::Last))
        );
    }
}
