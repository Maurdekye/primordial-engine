//! Settling stands, and everybody begins anew from one frame ([`Input::Stands`](crate::Input::Stands), world-model.md 3.5f): who has said so, and once all who
//! are there have, from which frame. It follows from the signed entries alone, so it is the same for everybody, also for whoever comes afterwards.

use std::collections::BTreeMap;
use std::sync::Arc;

use pe_core::coords::CellKey;
use pe_core::{EntryRef, Frame, Hash, MemberKey};
use pe_seams::Reason;
use pe_seams::presence::{read_cell, write_cell};

use crate::world::World;

/// How many seconds after the last thing that was missing all begin anew: whoever is a moment behind hears of it before.
pub const ANEW_AFTER_S: u64 = 5;
/// How many seconds somebody has said nothing for whom the others go on without.
pub const HANGS_S: u64 = 600;
/// So many seconds later half of all who are there go on without the other half, though whoever stays isn't among them: their game may be the one that hangs. If both halves do it they have parted as any two may, and
/// become one again as those do.
pub const ALONE_S: u64 = 300;
/// For how many seconds at most somebody's word that they can't say it yet counts.
pub const NOT_YET_S: u64 = 360;
/// That word begins anew if the last one is older than so many seconds: it is said once a minute as long as it holds.
pub const NOT_YET_AGAIN_S: u64 = 120;
/// How many seconds somebody who joins is waited for.
pub const JOINS_S: u64 = 60;
/// So many of the frames from which all began anew are kept. A state from before the newest still needs the one before.
const KEPT: usize = 2;

/// Somebody's last action: its frame, its place in their chain and its id.
pub type LastAct = (Frame, u64, EntryRef);

/// What the author says of settling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stands {
    /// Nothing settles here any more, and the author settles nothing before all begin anew, or they take it back. The newest one counts.
    Still {
        /// The places that the author is in and doesn't have, or only as an old copy, in order: there somebody else's count.
        lacks: Vec<CellKey>,
        /// Those that they have, but only as a guess, in order: there theirs counts only if nobody has it for certain.
        guesses: Vec<CellKey>,
        /// Those whose game hangs, in order, each with their last action that the author has.
        without: Vec<(MemberKey, LastAct)>,
    },
    /// Something could settle after all.
    TakenBack,
    /// The author can't say it yet: they are coming back, or going over to the others' world.
    NotYet,
    /// The author isn't through with what was done from `from` on, and is at it: nothing settles because of them, and it will. It counts for as long as they say it, once a minute, however long that takes.
    Busy { from: Frame, why: Why },
}

/// Why somebody isn't through yet ([`Stands::Busy`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Why {
    /// Their machine builds a script that runs from there on, or is to build it.
    Script = 0,
}

impl Why {
    fn of(n: u8) -> Option<Why> {
        (n == Why::Script as u8).then_some(Why::Script)
    }
}

fn eight(b: &mut &[u8]) -> Option<u64> {
    let (v, rest) = b.split_first_chunk::<8>()?;
    *b = rest;
    Some(u64::from_le_bytes(*v))
}

fn four(b: &mut &[u8]) -> Option<u32> {
    let (v, rest) = b.split_first_chunk::<4>()?;
    *b = rest;
    Some(u32::from_le_bytes(*v))
}

fn key(b: &mut &[u8]) -> Option<[u8; 32]> {
    let (v, rest) = b.split_first_chunk::<32>()?;
    *b = rest;
    Some(*v)
}

fn write_cells(out: &mut Vec<u8>, all: &[CellKey]) {
    out.extend((all.len() as u32).to_le_bytes());
    all.iter().for_each(|c| write_cell(out, c));
}

fn read_cells(b: &mut &[u8]) -> Option<Vec<CellKey>> {
    let mut all: Vec<CellKey> = Vec::new();
    for _ in 0..four(b)? {
        let c = read_cell(b)?;
        if all.last().is_some_and(|l| *l >= c) {
            return None;
        }
        all.push(c);
    }
    Some(all)
}

fn write_acts(out: &mut Vec<u8>, all: &[(MemberKey, LastAct)]) {
    out.push(all.len().min(255) as u8);
    for (m, (at, seq, id)) in all {
        out.extend(m.0);
        out.extend(at.0.to_le_bytes());
        out.extend(seq.to_le_bytes());
        out.extend(id.0.0);
    }
}

fn read_acts(b: &mut &[u8]) -> Option<Vec<(MemberKey, LastAct)>> {
    let (&n, rest) = b.split_first()?;
    *b = rest;
    let one = |b: &mut &[u8]| Some((MemberKey(key(b)?), (Frame(eight(b)?), eight(b)?, EntryRef(Hash(key(b)?)))));
    let all = (0..n).map(|_| one(b)).collect::<Option<Vec<_>>>()?;
    all.is_sorted_by(|a, b| a.0 < b.0).then_some(all)
}

impl Stands {
    /// `0 ‖ how many u32 ‖ the places it lacks, in order ‖ how many u32 ‖ those that are a guess, in order ‖ how many u8 ‖ those who hang, in order: 32 ‖ the frame of their last action u64 ‖ its
    /// place u64 ‖ its id 32`; `1`: taken back; `2`: not yet; `3 ‖ since which frame u64 ‖ why u8`: at it.
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Stands::Still { lacks, guesses, without } => {
                out.push(0);
                write_cells(out, lacks);
                write_cells(out, guesses);
                write_acts(out, without);
            }
            Stands::TakenBack => out.push(1),
            Stands::NotYet => out.push(2),
            Stands::Busy { from, why } => {
                out.push(3);
                out.extend(from.0.to_le_bytes());
                out.push(*why as u8);
            }
        }
    }

    pub(crate) fn decode(b: &mut &[u8]) -> Option<Stands> {
        let (&kind, rest) = b.split_first()?;
        *b = rest;
        Some(match kind {
            0 => Stands::Still { lacks: read_cells(b)?, guesses: read_cells(b)?, without: read_acts(b)? },
            1 => Stands::TakenBack,
            2 => Stands::NotYet,
            3 => {
                let from = Frame(eight(b)?);
                let (&why, rest) = b.split_first()?;
                *b = rest;
                Stands::Busy { from, why: Why::of(why)? }
            }
            _ => return None,
        })
    }
}

/// What somebody said last, since all began anew.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Said {
    /// Since when they have said the same kind of thing.
    pub since: Frame,
    /// When they said it last.
    pub at: Frame,
    pub what: Stands,
}

impl Said {
    /// Whether their word stands that nothing settles.
    pub fn stands(&self) -> bool {
        matches!(self.what, Stands::Still { .. })
    }

    /// From which frame on their settling counts. `None`: from none, before all begin anew. Whoever took it back, or can't say it any more, may not know yet that it was
    /// enough before that, and then all begin anew so long after it at most.
    pub fn settles_from(&self, hz: u32) -> Option<Frame> {
        let after = |f: Frame| Frame(f.0.saturating_add(ANEW_AFTER_S * u64::from(hz)));
        match self.what {
            Stands::Still { .. } => None,
            Stands::TakenBack => Some(after(self.at)),
            // Said again and again, it goes by the first.
            Stands::NotYet | Stands::Busy { .. } => Some(after(self.since)),
        }
    }
}

/// All who were there said that nothing settles, and begin anew.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Anew {
    /// The first frame that is stated and compared. Nothing from before it is waited for.
    pub from: Frame,
    /// Whoever said so, each with the places that they were in and didn't have, in order.
    pub said: BTreeMap<MemberKey, Vec<CellKey>>,
    /// Of the same, the places that they had only as a guess, in order.
    pub guesses: BTreeMap<MemberKey, Vec<CellKey>>,
    /// Those whose game hung: their part ends there, and they go over to the others' world once it answers.
    pub without: Vec<(MemberKey, LastAct)>,
}

type SaidRows = BTreeMap<MemberKey, Said>;
type AnewRows = BTreeMap<Frame, Anew>;

/// A part of the world's state, in the table of who is present.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Standing {
    said: Arc<SaidRows>,
    anew: Arc<AnewRows>,
}

/// The keys of its rows begin with these, and have lengths that no other row of the table has.
const OF_SAID: u8 = 0;
const OF_ANEW: u8 = 1;
const SAID_KEY: usize = 33;
const ANEW_KEY: usize = 9;

impl Standing {
    /// Whether a row under a key that long is one of these.
    pub(crate) fn is_row(key: &[u8]) -> bool {
        matches!(key.len(), SAID_KEY | ANEW_KEY)
    }

    /// `0 ‖ who 32`: since when and when they said it last, u64 each, and what ([`Stands::encode`]). `1 ‖ the frame from which all began anew,
    /// big-endian`: `how many u8 ‖ who said so, in order: 32 ‖ how many u32 ‖ the places they lacked ‖ how many u32 ‖ those they guessed`, and those who hung as in [`Stands::encode`].
    pub(crate) fn entries(&self) -> impl Iterator<Item = (Vec<u8>, Vec<u8>)> + '_ {
        let said = self.said.iter().map(|(m, s)| {
            let mut v = [s.since.0.to_le_bytes(), s.at.0.to_le_bytes()].concat();
            s.what.encode(&mut v);
            ([&[OF_SAID][..], &m.0].concat(), v)
        });
        let anew = self.anew.iter().map(|(f, a)| {
            let mut v = vec![a.said.len().min(255) as u8];
            for (m, lacks) in &a.said {
                v.extend(m.0);
                write_cells(&mut v, lacks);
                write_cells(&mut v, a.guesses.get(m).map_or(&[][..], |g| &g[..]));
            }
            write_acts(&mut v, &a.without);
            ([&[OF_ANEW][..], &f.0.to_be_bytes()].concat(), v)
        });
        said.chain(anew)
    }

    /// From its rows; `None` for any that [`Self::entries`] wouldn't write.
    pub(crate) fn from_entries(rows: &[(&[u8], &[u8])]) -> Option<Standing> {
        let (mut said, mut anew) = (SaidRows::new(), AnewRows::new());
        for &(k, mut v) in rows {
            let (&of, k) = k.split_first()?;
            let double = match of {
                OF_SAID => {
                    let who = MemberKey(k.try_into().ok()?);
                    let (since, at) = (Frame(eight(&mut v)?), Frame(eight(&mut v)?));
                    said.insert(who, Said { since, at, what: Stands::decode(&mut v)? }).is_some()
                }
                OF_ANEW => {
                    let from = Frame(u64::from_be_bytes(k.try_into().ok()?));
                    let (&n, rest) = v.split_first()?;
                    v = rest;
                    let mut by: BTreeMap<MemberKey, Vec<CellKey>> = BTreeMap::new();
                    let mut guesses = BTreeMap::new();
                    for _ in 0..n {
                        let who = MemberKey(key(&mut v)?);
                        if by.last_key_value().is_some_and(|(l, _)| *l >= who) {
                            return None;
                        }
                        by.insert(who, read_cells(&mut v)?);
                        guesses.insert(who, read_cells(&mut v)?);
                    }
                    anew.insert(from, Anew { from, said: by, guesses, without: read_acts(&mut v)? }).is_some()
                }
                _ => return None,
            };
            if double || !v.is_empty() {
                return None;
            }
        }
        Some(Standing { said: Arc::new(said), anew: Arc::new(anew) })
    }

    /// What `who` said counts for nothing any more: they are gone, or have no part of their own.
    pub(crate) fn drop_word_of(&mut self, who: &MemberKey) {
        if self.said.contains_key(who) {
            Arc::make_mut(&mut self.said).remove(who);
        }
    }

    pub(crate) fn newest(&self) -> Option<&Anew> {
        self.anew.last_key_value().map(|(_, a)| a)
    }

    /// The frames from which all began anew, in order.
    pub(crate) fn from(&self) -> impl Iterator<Item = Frame> + '_ {
        self.anew.keys().copied()
    }

    /// Those whose settling waits, each with the frame from which on it counts.
    pub(crate) fn holds(&self, hz: u32) -> impl Iterator<Item = (MemberKey, Option<Frame>)> + '_ {
        self.said.iter().map(move |(m, s)| (*m, s.settles_from(hz)))
    }

    /// Something of each kind, for the tests that spoil every kind of row.
    #[cfg(any(test, feature = "test-util"))]
    pub(crate) fn sample(a: MemberKey, b: MemberKey) -> Standing {
        let lacks = vec![CellKey { level: pe_seams::presence::ORDINARY, c: [7, 0, -2] }];
        let without = vec![(b, (Frame(2), 7, EntryRef(Hash([3; 32]))))];
        let guesses = vec![CellKey { level: pe_seams::presence::ORDINARY, c: [8, 0, -2] }];
        let what = Stands::Still { lacks: lacks.clone(), guesses: guesses.clone(), without: without.clone() };
        let said = [(a, Said { since: Frame(3), at: Frame(4), what })].into();
        let anew = Anew { from: Frame(2), said: [(a, lacks)].into(), guesses: [(a, guesses)].into(), without };
        Standing { said: Arc::new(said), anew: Arc::new([(anew.from, anew)].into()) }
    }
}

fn invalid() -> Reason {
    Reason::Invalid { field: None }
}

impl World {
    /// What everybody said of settling since all began anew last.
    pub fn stands(&self) -> &BTreeMap<MemberKey, Said> {
        &self.present.standing.said
    }

    /// The newest frame from which all begin anew, also if it is still to come, and what was said for it.
    pub fn anew(&self) -> Option<&Anew> {
        self.present.standing.newest()
    }

    /// Whether `who` may bring back whole what nobody has any more since all began anew ([`crate::edit::Op::Bring`]): whoever may change what others made. Before that only an admin may.
    pub fn may_bring_since_anew(&self, who: &MemberKey) -> bool {
        use crate::world::perm::{EDIT, OTHERS};
        self.anew().is_some_and(|a| a.from <= self.frame()) && self.permits(*who, EDIT | OTHERS)
    }

    /// Whether `who`, a member, is still coming in: they have said nowhere yet that they are there, and aren't waited for any longer.
    pub fn is_long_in_joining(&self, who: &MemberKey, frame: Frame) -> bool {
        !self.present.at.known(who) && frame.0 >= self.came(who).0 + JOINS_S * u64::from(self.rate.hz())
    }

    /// Whether `who` has let go of their own part, and takes the others' instead of it: nothing of theirs is waited for (@engine-architect).
    pub fn goes_over(&self, who: &MemberKey) -> bool {
        self.left(who).is_some_and(|l| l.until.is_some() && l.on.is_none())
    }

    /// Those whose word it takes: all members, but for whoever has been joining for long, and whoever goes over to the others' world. They may be stuck because nothing settles.
    pub fn who_is_there(&self, frame: Frame) -> impl Iterator<Item = MemberKey> + '_ {
        let all = self.members.keys().copied().filter(|m| *m != MemberKey::LOGIC);
        all.filter(move |m| !self.is_long_in_joining(m, frame) && !self.goes_over(m))
    }

    /// Whose side goes on of two that are as large as each other: whoever opened the session, or else the lowest key.
    pub fn who_stays(&self, there: &[MemberKey]) -> Option<MemberKey> {
        let mut opened = there.iter().filter(|m| self.came(m) == Frame(0));
        opened.next().filter(|_| opened.next().is_none()).or(there.iter().min()).copied()
    }

    /// From which frame on `by`, if they have said that nothing settles, may name `who` as somebody whose game hangs.
    pub fn hangs_from(&self, by: &MemberKey, who: &MemberKey) -> Option<Frame> {
        let hz = u64::from(self.rate.hz());
        let stands = self.stands();
        let since = stands.get(by).filter(|s| s.stands())?.since;
        let word = match stands.get(who) {
            Some(s) if s.stands() => return None,
            Some(Said { since, at, what: Stands::NotYet }) => (*at).min(Frame(since.0 + NOT_YET_S * hz)),
            Some(s) => s.at,
            None => Frame(0),
        };
        Some(Frame(since.max(word).0 + HANGS_S * hz))
    }

    pub(crate) fn stands_input(&mut self, frame: Frame, author: MemberKey, what: Stands) -> Result<(), Reason> {
        if !self.permits(author, 0) {
            return Err(Reason::NoPermission);
        }
        // They have a part of their own, and nothing is decided yet.
        let has_let_go = self.goes_over(&author);
        if !self.present.at.known(&author) || self.anew().is_some_and(|a| frame < a.from) {
            return Err(invalid());
        }
        let was = self.stands().get(&author);
        match &what {
            Stands::Still { lacks, guesses, without } => {
                // Else one signature would say two things of it.
                let both = guesses.iter().any(|c| lacks.binary_search(c).is_ok());
                let hangs = |(m, (at, ..)): &(MemberKey, LastAct)| {
                    let word = self.stands().get(m).map_or(Frame(0), |s| s.at);
                    let long = self.hangs_from(&author, m).is_some_and(|f| frame >= f);
                    *m != author && self.members.contains_key(m) && *at >= word && *at < frame && long
                };
                if has_let_go || both || !without.iter().all(hangs) {
                    return Err(invalid());
                }
            }
            Stands::TakenBack if !was.is_some_and(Said::stands) => return Err(invalid()),
            Stands::Busy { from, .. } if *from > frame => return Err(invalid()),
            Stands::TakenBack | Stands::NotYet | Stands::Busy { .. } => {}
        }
        let hz = u64::from(self.rate.hz());
        let again = matches!(what, Stands::NotYet | Stands::Busy { .. });
        let goes_on = |s: &&Said| !again || frame.0 <= s.at.0 + NOT_YET_AGAIN_S * hz;
        let same = was.filter(|s| std::mem::discriminant(&s.what) == std::mem::discriminant(&what)).filter(goes_on);
        let since = same.map_or(frame, |s| s.since);
        Arc::make_mut(&mut self.present.standing.said).insert(author, Said { since, at: frame, what });
        Ok(())
    }

    /// At each frame's end: once all who are there have said that nothing settles, it is written down from where all begin anew. Somebody's leaving may be the last thing
    /// that was missing, so it isn't the work of one entry.
    pub(crate) fn end_frame_standing(&mut self, frame: Frame) {
        if let Some(a) = self.anew().filter(|a| a.from == frame && !a.without.is_empty()).cloned() {
            let by = a.said.keys().next().copied();
            for (who, last) in a.without {
                if self.members.contains_key(&who)
                    && let Some(by) = by
                {
                    let came = self.came(&who);
                    self.present.ends_at(who, came, frame, by, last);
                }
            }
        }
        if !self.stands().values().any(Said::stands) {
            return;
        }
        let there: Vec<MemberKey> = self.who_is_there(frame).collect();
        let (said, missing): (Vec<MemberKey>, Vec<MemberKey>) =
            there.iter().copied().partition(|m| self.stands().get(m).is_some_and(Said::stands));
        let word = |m: &MemberKey| match self.stands().get(m).map(|s| &s.what) {
            Some(Stands::Still { lacks, guesses, without }) => Some((lacks, without, guesses)),
            _ => None,
        };
        let mut without: Vec<(MemberKey, LastAct)> = Vec::new();
        for m in &missing {
            let mut named = said.iter().map(|by| word(by)?.1.iter().find(|(w, _)| w == m).map(|(_, act)| *act));
            let Some(act) = named.next().flatten().filter(|act| named.all(|a| a == Some(*act))) else { return };
            without.push((*m, act));
        }
        // Two halves don't both go on alone at once: of two as large as each other the one with whoever stays comes first ([`ALONE_S`]).
        let more = (said.len() * 2).cmp(&there.len());
        let alone = || {
            let long = |by: &MemberKey, m: &MemberKey| {
                self.hangs_from(by, m).is_some_and(|f| frame.0 >= f.0 + ALONE_S * u64::from(self.rate.hz()))
            };
            said.iter().all(|by| missing.iter().all(|m| long(by, m)))
        };
        let stays = || self.who_stays(&there).is_some_and(|m| said.contains(&m));
        let may = more.is_gt() || more.is_eq() && (stays() || alone());
        if said.is_empty() || !missing.is_empty() && !may {
            return;
        }
        let from = Frame(frame.0.saturating_add(ANEW_AFTER_S * u64::from(self.rate.hz())));
        let guesses = said.iter().filter_map(|m| Some((*m, word(m)?.2.clone()))).collect();
        let said = said.iter().filter_map(|m| Some((*m, word(m)?.0.clone()))).collect();
        let standing = &mut self.present.standing;
        standing.said = Arc::default();
        let anew = Arc::make_mut(&mut standing.anew);
        anew.insert(from, Anew { from, said, guesses, without });
        while anew.len() > KEPT {
            anew.pop_first();
        }
    }
}

#[cfg(test)]
#[path = "stands_tests.rs"]
mod tests;
