//! (Regions, step 3c; divergence.md 4.5g) A player walks on, and the cells ahead of them come from the others: the words in which
//! cells are asked for and given ([`CellAsk`], [`Says`]), and what the replica does for whoever drives that ([`Walks`]).
//!
//! - **A request names cubes and a [`Zone`]:** everything of each cube that lies in the zone comes with it, on every level. So one
//!   question is enough for a place that isn't here at all, however many small cells it has.
//! - **Whoever gives a cell says whether anything smaller lies in it** ([`crate::cubes`]). Where nothing does, one entry of the
//!   map stands for all of it.
//! - **Every cell that is here has the frame it was right at.** Nobody tells a player what happens in a place they aren't present
//!   in, so what they fetched ahead of their way, or kept behind them, may have changed since. It is asked for again if anybody
//!   else was there meanwhile ([`Trail::others_came`]), and mostly the answer is that it is the same.

use pe_core::coords::{CellKey, MAX_LEVEL, Pos};

use super::way::Way;
use super::{Centres, Had, Kind, Range, Reach, Stay, Trail};
use crate::cubes::is_cube;
use crate::ids::{Frame, Hash, MemberKey, ObjectId};

/// The most cells on every side of a [`Zone`]: two more than the widest range, which is as many as anybody keeps.
pub const MOST_ZONE: u8 = Reach::MOST + 2;

/// All cells near one place: on every level from the smallest up, those at most `cells` from the one at the middle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Zone {
    pub centres: Centres,
    pub cells: u8,
}

impl Zone {
    pub fn holds(&self, cell: &CellKey) -> bool {
        let n = i128::from(self.cells);
        self.centres.at(cell.level).is_some_and(|c| (0..3).all(|a| (c.c[a] - cell.c[a]).abs() <= n))
    }

    pub fn floor(&self) -> i32 {
        self.centres.floor()
    }

    /// Whether any cell of the zone is `cube` or lies in it, on whatever level.
    pub fn meets(&self, cube: &CellKey) -> bool {
        if cube.level > MAX_LEVEL {
            return true;
        }
        let n = i128::from(self.cells);
        (self.floor()..=cube.level).rev().any(|level| {
            let up = (cube.level - level) as u32;
            let c = self.centres.at(level).expect("from its smallest level on").c;
            (0..3).all(|a| (c[a] + n) >> up >= cube.c[a] && (c[a] - n) >> up <= cube.c[a])
        })
    }

    /// Its cells on `level`; none below its smallest.
    pub fn on(&self, level: i32) -> Vec<CellKey> {
        let Some(c) = self.centres.at(level).map(|c| c.c) else { return Vec::new() };
        let n = i128::from(self.cells);
        let one = |a: usize| c[a] - n..=c[a] + n;
        let all = one(0).flat_map(|x| one(1).flat_map(move |y| one(2).map(move |z| CellKey { level, c: [x, y, z] })));
        all.filter(is_cube).collect()
    }

    /// The centres' bytes ‖ `cells u8`.
    pub fn encode(&self, out: &mut Vec<u8>) {
        self.centres.encode(out);
        out.push(self.cells);
    }

    /// Reads [`Self::encode`]'s bytes from the front of `b`; `None` for anything else, and for a zone wider than anybody needs.
    pub fn decode(b: &mut &[u8]) -> Option<Zone> {
        let centres = Centres::decode(b)?;
        let (&cells, rest) = b.split_first()?;
        *b = rest;
        (cells <= MOST_ZONE).then_some(Zone { centres, cells })
    }
}

/// A cube in a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellAsk {
    pub cell: CellKey,
    /// With every smaller cell in it that lies in the request's [`Zone`]. Without it, the cell alone.
    pub within: bool,
    /// The hash of the asker's own copy of it, as of the frame it asks for.
    pub have: Option<Hash>,
}

/// What an answer says of a cube.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Says {
    /// All that was asked for of it is in the answer, with this hash; or only the hash was wanted.
    Here(Hash),
    /// As the asker's own copy.
    Same,
    /// The same, but something of it is a guess at the giver's: only for whoever stores it ([`Walks::give_to_store`]), and nobody goes on
    /// from it.
    Guess(Hash),
    /// Something of it is missing at the giver's, a guess, or old.
    NotWhole,
    /// No state of that frame is kept any more.
    NotKept,
    /// There will be one in a moment.
    NotYet,
    /// There was no more room for it in this answer ([`Wanted::most`]): it is to be asked for next.
    NoRoom,
    /// All that was asked for of this cube is more than one answer may bring ([`Wanted::most`]): it is to be asked for in parts.
    TooMuch,
    /// Only where an older copy was asked for: there is one, in memory or on the disk, as the place was at this frame. 0 is before
    /// the session.
    Older(Frame),
}

/// What somebody wants of this machine.
#[derive(Clone, Copy, Debug)]
pub struct Wanted<'a> {
    pub asker: MemberKey,
    /// [`Frame`] 0 for the newest stated one: only for the cube of everything alone, which somebody asks for who starts and has
    /// stated nothing ([`crate::Replica::start_in_part`]).
    pub at: Frame,
    pub cells: &'a [CellAsk],
    pub zone: &'a Zone,
    /// What the asker has only as a guess there: it comes along as it is.
    pub guessed: &'a [ObjectId],
    /// The hashes alone are wanted, by a second one for its word.
    pub only_hashes: bool,
    /// Only what lies in the cells is given: it is of a frame long ago, and nobody goes on from there.
    pub alone: bool,
    /// About how many bytes may come, 0 for any number. An answer comes whole or not at all, and one name stands for everything near the asker in a cube of
    /// 16 km: so it has to be asked for in parts if that is much. Of a cube that the asker has already ([`CellAsk::have`]) an eighth of
    /// it: mostly little in it is another now, and only that is to come.
    pub most: usize,
}

/// What this machine gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gave {
    /// Of which frame: the one wanted, or the newest for whoever could name none ([`Wanted::at`]). [`Frame`] 0 where there is
    /// nothing.
    pub at: Frame,
    /// A word for each cube, in the order asked.
    pub says: Vec<Says>,
    /// The digest of the actions its state was computed with.
    pub set: Hash,
    /// Over all that comes along and lies in none of the cells; [`Hash::ZERO`] for nothing.
    pub rest: Hash,
    /// All that is [`Says::Here`], in one piece; empty if only hashes were wanted.
    pub bytes: Vec<u8>,
}

impl Gave {
    /// One word for all of them.
    pub fn none(cells: usize, word: Says) -> Gave {
        Gave { at: Frame(0), says: vec![word; cells], set: Hash::ZERO, rest: Hash::ZERO, bytes: Vec::new() }
    }
}

/// What becomes of a copy of a cube that somebody has whose own part ended, when they go on with that of the others
/// ([`Trail::left_to`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Left {
    /// Somebody else had it since, so theirs counts.
    Theirs,
    /// Nobody has: it stands there as it is.
    Stands,
    /// And they were there themselves when their part ended: it goes on where they go on.
    Runs,
    /// Nobody has, as far as they had said, but somebody has begun it anew since: it doesn't go in, and is kept as it was at this frame, for the two to
    /// become one.
    Begun(Frame),
    /// Not the same for all in it: to be asked for the cell itself, and for each smaller cube in it.
    Parts,
}

/// What came from somebody, unchecked.
#[derive(Clone, Copy, Debug)]
pub struct Came<'a> {
    pub at: Frame,
    /// What was asked for, each with their word.
    pub cells: &'a [(CellAsk, Says)],
    pub zone: &'a Zone,
    pub rest: Hash,
    pub bytes: &'a [u8],
}

/// Checks what came to be stored and makes of it what the file takes ([`Walks::for_the_disk`]).
pub type ForTheDisk = Box<dyn FnOnce() -> Result<crate::Sealed, &'static str> + Send>;

/// Why something that came didn't go in. Nothing was changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotTaken {
    /// It isn't what was asked for, or not what its giver said: a fault of theirs.
    Wrong(&'static str),
    /// This machine keeps no state from so far back any more. It is to be asked for as of a later frame.
    TooOld,
    /// This machine hasn't stepped that frame.
    Ahead,
    /// It has the whole world.
    Whole,
}

/// What a driver knows of the cells that its replica doesn't.
pub trait Sees {
    /// Whether this cell is to be here. If it isn't, neither is any smaller one in it.
    fn wants(&self, cell: &CellKey) -> bool;
    /// What of it goes into a request at once.
    fn zone(&self) -> &Zone;
    /// Whether what was right in this cell at `since` may not be any more, with nobody having told this player.
    fn doubts(&self, cell: &CellKey, since: Frame) -> bool;
    /// The same of anything in this cube, on any level.
    fn doubts_in(&self, cube: &CellKey, since: Frame) -> bool;
    /// Whether nobody has this cube whole, so its cells are asked for one by one.
    fn apart(&self, cube: &CellKey) -> bool;
    /// Every cell of this level that may be wanted.
    fn on(&self, level: i32) -> Vec<CellKey>;
}

/// What a replica does for a player who has a part of the world and walks ([`crate::Replica::walks`]).
pub trait Walks {
    /// Whether all of the world is here, so that nothing is ever asked for.
    fn is_whole(&self) -> bool;
    /// The newest frame of which this machine can ask for cells and give some; `None` before it stated any.
    fn asks_as_of(&self) -> Option<Frame>;
    /// Whether more may be asked for as of `at`: this machine keeps its state of that frame, and what comes can still go in there.
    fn goes_in_at(&self, at: Frame) -> bool;
    /// Something is on its way here as of each of these frames: what is needed to put it in there is kept until this is called without them, but no
    /// longer than others keep their states to give ([`Self::give`]).
    fn keep_since(&mut self, at: Vec<Frame>);
    /// This machine has only a part from now on, though all is here yet: what it doesn't keep goes with [`Self::drop_unkept`].
    fn become_part(&mut self);
    /// What is wanted and isn't here, or may be old, the largest cubes first: at most `most`. It costs the cells that are
    /// wanted, not what lies in them or elsewhere.
    fn lacks(&self, sees: &dyn Sees, most: usize) -> Vec<CellAsk>;
    /// `asks`, with the hash of its own copy as of `at` where this machine has one already. Without those that have come and are only still to be
    /// stepped in: asked for again, they would come once more, whole.
    fn with_own(&self, at: Frame, zone: &Zone, asks: Vec<CellAsk>) -> Vec<CellAsk>;
    /// Where something looked in the newest frame, in places that are missing and that nobody tells of, each from its lowest corner
    /// to its highest: a thing that moves far from this player. They are to be here too.
    fn looked_out(&self) -> Vec<(Pos, Pos)>;
    /// What is only a guess here as of `at`, and what a cube that is asked for again holds together with others.
    fn guesses(&self, at: Frame, zone: &Zone, asks: &[CellAsk]) -> Vec<ObjectId>;
    /// What this machine has of what somebody wants. `sure`: whether what it has of a cell, right at that frame, still is.
    fn give(&self, wanted: &Wanted<'_>, sure: &dyn Fn(&CellKey, Frame) -> bool) -> Gave;
    /// What this machine has of these cells, each alone, for somebody who isn't there and stores them, as of the newest state that it can
    /// give: what is a guess too, said to be that.
    fn give_to_store(
        &self,
        asker: MemberKey,
        cells: &[CellAsk],
        zone: &Zone,
        sure: &dyn Fn(&CellKey, Frame) -> bool,
    ) -> Gave {
        let _ = (asker, zone, sure);
        Gave::none(cells.len(), Says::NotWhole)
    }
    /// What came to be stored, for the domain's file: it isn't taken in. The rest is done on whatever thread, and gives pe-world's
    /// `savelog::FromFar`, or why it isn't what its giver says.
    fn for_the_disk(&self, came: &Came<'_>) -> Result<ForTheDisk, NotTaken> {
        let _ = came;
        Err(NotTaken::Whole)
    }
    /// Takes in what came, if all of it is what it says it is. The frames from then on are stepped again with it, unless nothing
    /// lies in it: how many things came.
    fn take(&mut self, came: &Came<'_>) -> Result<usize, NotTaken>;
    /// Lets what isn't kept go: at most `most` cells at a time. `keeps`: whether a cell stays, `meets`: whether anything in a cube
    /// does. Those that go, each with all in it if so said.
    fn drop_unkept(
        &mut self,
        keeps: &dyn Fn(&CellKey) -> bool,
        meets: &dyn Fn(&CellKey) -> bool,
        most: usize,
    ) -> Vec<(CellKey, bool)>;
}

impl Had {
    /// Whether any cell of it is `cube` or beside it, or `within` lies in one of these, that somebody whose range is `told` hasn't had
    /// since `by` or longer.
    fn is_near(&self, cube: &CellKey, within: bool, told: Option<&Range>, by: Frame) -> bool {
        let is_told = |level, a, x| told.and_then(|t| t.along(level, a, x)).is_some_and(|since| since <= by);
        let Had::Zone(z) = self else {
            return !told.is_some_and(|t| matches!(t.0, Kind::Everywhere(since) if since <= by));
        };
        let (n, top) = (i128::from(z.cells), cube.level.min(MAX_LEVEL));
        let from = if within { z.floor() } else { cube.level };
        (from..=top).rev().any(|level| {
            let Some(c) = z.centres.at(level).map(|c| c.c) else { return false };
            let beside = |a: usize| {
                let is = move |x: &i128| cube.level > MAX_LEVEL || (x >> (top - level)).abs_diff(cube.c[a]) <= 1;
                (c[a] - n..=c[a] + n).filter(is)
            };
            // A cell is told of if it is along each axis, and any three make one.
            (0..3).all(|a| beside(a).next().is_some()) && !(0..3).all(|a| beside(a).all(|x| is_told(level, a, x)))
        })
    }
}

impl Trail {
    /// What becomes of `me`'s copy of a cube, with every smaller cell in it if `within`. My part ended with frame `last` and I go on at
    /// `now`; the copy was right as of `since`. Whoever stood next to it doesn't have it, so nothing of it is lost through them.
    ///
    /// `nobodys`: whether everybody who was asked for a cell has said that they haven't got it, so whoever has come there since waits for
    /// me. The trail alone doesn't say that: they may have asked for it before my part ended, and come with it. It isn't mine either if
    /// somebody still had it when my part had ended, whose own has ended since: theirs is newer, and is to be asked for.
    pub fn left_to(
        &self,
        me: &MemberKey,
        cube: &CellKey,
        within: bool,
        since: Frame,
        (last, now): (Frame, Frame),
        nobodys: &dyn Fn(&CellKey) -> bool,
    ) -> Left {
        // At the last frame itself it is over already.
        let mine = self.held(|m| m == me, cube, within, (Frame(last.0.saturating_sub(1)), last));
        let from = if mine { last } else { since };
        match self.held(|m| m != me, cube, within, (from, now)) {
            true if within => Left::Parts,
            true if !nobodys(cube) || self.held(|m| m != me, cube, false, (from, last)) => Left::Theirs,
            _ if mine => Left::Runs,
            _ => Left::Stands,
        }
    }

    /// Whether one of these had a cell from `from` to `to`: `cube`, or if `within` any in it.
    fn held(&self, of: impl Fn(&MemberKey) -> bool, cube: &CellKey, within: bool, (from, to): (Frame, Frame)) -> bool {
        from <= to
            && self.stays.iter().filter(|(m, _)| of(m)).any(|(_, stays)| {
                let first = stays.partition_point(|s| s.from <= from).saturating_sub(1);
                stays[first..].iter().take_while(|s| s.from <= to).any(|s| s.has_any(cube, within))
            })
    }

    /// Whether what `me` had of `cube`, and `within` of all in it, as it was at the start of frame `since`, was still the newest there was at the start
    /// of `at`: nobody else was there, or had it by a link, after `me` had it last. Those who are `gone` can't give theirs any more, so an older
    /// one counts.
    pub fn is_newest(
        &self,
        (cube, within): (&CellKey, bool),
        me: &MemberKey,
        (since, at): (Frame, Frame),
        gone: impl Fn(&MemberKey) -> bool,
    ) -> bool {
        let Some(to) = at.0.checked_sub(1).map(Frame) else { return true };
        let from = self.last_by(me, cube, at).map_or(since, |f| since.max(f.next()));
        // Of somebody who was heard again since, and whose time apart is in, it isn't that time that makes it old.
        let others = self.stays.iter().filter(|(m, _)| *m != me && !gone(m));
        !others.into_iter().any(|(m, stays)| {
            let first = stays.partition_point(|s| s.from <= from).saturating_sub(1);
            let these = stays[first..].iter().take_while(|s| s.from <= to).enumerate();
            these.filter(|(_, s)| s.has_any(cube, within)).any(|(i, s)| {
                let last = stays.get(first + i + 1).map_or(to, |next| Frame(next.from.0.saturating_sub(1)).min(to));
                self.counts(m, s.from.max(from), last)
            })
        })
    }

    /// Whether somebody but `me` who hadn't got this cell came to have it after `from`, up to `to`: what they said of it as of `from`
    /// doesn't hold any more. Of two who come to have it at `to` itself it is theirs who had it last before that; if both had it as
    /// long, they have the same.
    pub fn others_got(&self, cell: &CellKey, me: &MemberKey, (from, to): (Frame, Frame)) -> bool {
        self.stays.iter().filter(|(m, _)| *m != me).any(|(m, stays)| {
            let first = stays.partition_point(|s| s.from <= from);
            let mut had = first.checked_sub(1).is_some_and(|i| stays[i].has(cell));
            stays[first..].iter().take_while(|s| s.from <= to).any(|s| {
                let was = std::mem::replace(&mut had, s.has(cell));
                had && !was && (s.from < to || self.last_by(m, cell, to) > self.last_by(me, cell, to))
            })
        })
    }

    /// Whether anybody but `me` was present from `from` to `to` in `cube` or beside it, on its own level or, `within`, on any
    /// smaller one: then something may be other there than it was. It costs what the others signed since.
    pub fn others_came(&self, cube: &CellKey, within: bool, me: &MemberKey, time: (Frame, Frame)) -> bool {
        self.others_came_untold(cube, within, me, None, time)
    }

    /// The same, but where `me`, whose range is `told`, was told all along what they did, it doesn't count: this machine worked out what came of
    /// it as theirs did. So two who stand together don't ask each other for all that lies around them. Of a cube, `within`, it may
    /// say so of more than there is in it.
    pub fn others_came_untold(
        &self,
        cube: &CellKey,
        within: bool,
        me: &MemberKey,
        told: Option<&Range>,
        (from, to): (Frame, Frame),
    ) -> bool {
        if from > to {
            return false;
        }
        // Whoever has cells in or beside the cube has some on its own level at most two from it, since all of theirs are about one
        // place. Mostly nobody does, and that is found at once.
        let any = |way: &Way| cube.level > MAX_LEVEL || way.latest(cube, 2, false, (from, to)).is_some();
        self.stays.iter().filter(|(m, way)| *m != me && any(way)).any(|(m, stays)| {
            // The stay that was on at `from`, and those that began until `to`.
            let first = stays.partition_point(|s| s.from <= from).saturating_sub(1);
            let near = |s: &Stay| s.range.as_ref().is_some_and(|r| r.is_near(cube, within, told, s.from.max(from)));
            let these = stays[first..].iter().take_while(|s| s.from <= to).enumerate();
            these.filter(|(_, s)| near(s)).any(|(i, s)| {
                let last = stays.get(first + i + 1).map_or(to, |next| Frame(next.from.0.saturating_sub(1)).min(to));
                self.counts(m, s.from.max(from), last)
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use pe_core::Offset;
    use pe_core::coords::Pos;

    use super::super::{Event, ORDINARY, Presences};
    use super::*;

    const ME: MemberKey = MemberKey([1; 32]);
    const YOU: MemberKey = MemberKey([2; 32]);

    fn at(x: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, 1.0, 1.0])).expect("in range")
    }

    fn cell(level: i32, x: i128) -> CellKey {
        CellKey { level, c: [x, 0, 0] }
    }

    /// Against every cell near it: whatever the zone holds, each cube around that meets it, and no other does.
    #[test]
    fn a_cube_meets_a_zone_if_one_of_its_cells_lies_in_it() {
        let zone = Zone { centres: Centres::of(at(37.0), ORDINARY - 3).expect("a place"), cells: 1 };
        let mut around = std::collections::BTreeSet::new();
        for level in ORDINARY - 3..=ORDINARY + 2 {
            let on = zone.on(level);
            assert_eq!(on.len(), 27);
            for c in on {
                assert!(zone.holds(&c));
                for up in 0..=(ORDINARY + 2 - level) {
                    around.insert(CellKey { level: level + up, c: c.c.map(|v| v >> up) });
                }
            }
        }
        for level in ORDINARY - 3..=ORDINARY + 2 {
            for i in 0..12i128.pow(3) {
                let c =
                    CellKey { level, c: [i / 144 - 4 + (1 << (ORDINARY + 2 - level)), i / 12 % 12 - 6, i % 12 - 6] };
                assert_eq!(zone.meets(&c), around.contains(&c), "{c:?}");
            }
        }
        assert!(zone.on(ORDINARY - 4).is_empty() && !zone.holds(&cell(ORDINARY - 4, 0)));
        let mut b = Vec::new();
        zone.encode(&mut b);
        assert_eq!(Zone::decode(&mut &b[..]), Some(zone));
        *b.last_mut().expect("bytes") = MOST_ZONE + 1;
        assert_eq!(Zone::decode(&mut &b[..]), None);
    }

    /// Whoever was there or next door meanwhile may have changed something; whoever was there before, elsewhere, or is this
    /// player, hasn't. Red without the cells beside it, and with the stay left out that was on when it began.
    #[test]
    fn a_place_is_doubted_only_if_somebody_else_was_there() {
        let mut t = Trail::new(60, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
        let mut stands = |who, f, seq, x: f64| {
            let centres = Centres::of(at(x), ORDINARY).expect("a place");
            t.add(Frame(f), seq, Event::Signed { who, centres, jumps: true });
        };
        // The other one stands in cell 10, and from frame 1,000 in cell 20.
        stands(YOU, 100, 1, 10.5 * 32.0);
        stands(YOU, 1_000, 2, 20.5 * 32.0);
        stands(ME, 100, 1, 0.5 * 32.0);
        let came = |x, from, to| t.others_came(&cell(ORDINARY, x), false, &ME, (Frame(from), Frame(to)));
        assert!(came(10, 500, 600) && came(11, 500, 600) && came(12, 500, 600), "there, in range, next door");
        assert!(!came(13, 500, 600) && !came(0, 500, 600));
        assert!(!came(10, 1_000, 2_000) && came(20, 500, 1_000) && !came(20, 500, 999));
        assert!(!came(10, 0, 99) && !came(10, 700, 600));
        // A cube of 256 m has cell 10 in it, and nobody is in it on its own level.
        let cube = cell(ORDINARY + 3, 1);
        assert!(t.others_came(&cube, true, &ME, (Frame(500), Frame(600))));
        assert!(!t.others_came(&cell(ORDINARY, 40), true, &ME, (Frame(0), Frame(2_000))));
    }

    /// Two stand in one place: whatever the other one does beside a cell that neither is told of, this player is told of and works
    /// out as they do. From before that they may have done something there. Once they stand a cell further, it counts again on
    /// their side and not on the other one. A cube never says less than any cell in it. Red with everybody counted who is near.
    #[test]
    fn what_is_told_of_the_place_next_door_makes_nothing_old() {
        let mut t = Trail::new(60, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
        let floor = ORDINARY - 3;
        let mut stands = |who, f, seq, x: f64| {
            let centres = Centres::of(at(x), floor).expect("a place");
            t.add(Frame(f), seq, Event::Signed { who, centres, jumps: true });
        };
        stands(YOU, 100, 1, 10.5 * 32.0);
        stands(ME, 500, 1, 10.5 * 32.0);
        stands(YOU, 1_000, 2, 11.5 * 32.0);
        let presences = t.at(Frame(2_000));
        let told = presences.range(&ME);
        assert!(told.is_some());
        let time = |from: u64, to: u64| (Frame(from), Frame(to));
        let came = |x, from, to| t.others_came_untold(&cell(ORDINARY, x), false, &ME, told, time(from, to));
        assert!(t.others_came(&cell(ORDINARY, 12), false, &ME, time(600, 900)), "it tests nothing");
        assert!(!came(12, 600, 900) && !came(8, 600, 900), "I am told what they do in 11 and 9");
        assert!(came(12, 400, 900) && came(8, 499, 900), "not before I came");
        assert!(came(12, 600, 1_000) && came(13, 600, 1_000), "they are in 12 from 1,000 on");
        assert!(!came(8, 600, 2_000) && !came(9, 600, 2_000));

        let mut some = 0;
        for (from, to) in [time(600, 900), time(400, 900), time(600, 2_000)] {
            for level in floor..=ORDINARY + 2 {
                for i in 0..20i128.pow(2) {
                    let up = level - ORDINARY;
                    let middle = if up < 0 { 11 << -up } else { 11 >> up };
                    let cube = CellKey { level, c: [middle + i / 20 - 10, i % 20 - 10, 0] };
                    let within = t.others_came_untold(&cube, true, &ME, told, (from, to));
                    let alone = |c: &CellKey| t.others_came_untold(c, false, &ME, told, (from, to));
                    let mut below = vec![cube];
                    while let Some(c) = below.pop() {
                        assert!(within || !alone(&c), "{c:?} in {cube:?} from {from:?} to {to:?}");
                        some += u64::from(within);
                        let eight = (0..8).map(|i| [i & 1, i >> 1 & 1, i >> 2]);
                        let eight = eight.map(|d| std::array::from_fn(|a| 2 * c.c[a] + d[a]));
                        let eight = eight.map(|small| CellKey { level: c.level - 1, c: small });
                        below.extend(eight.filter(|_| c.level > floor));
                    }
                    assert!(!within || (from, to) != time(600, 900), "{cube:?}");
                }
            }
        }
        assert!(some > 0, "it tests nothing");
    }

    /// What somebody had of a place is the newest until another one was there after them, or had it by a link. Whoever is gone doesn't count, for
    /// theirs can't be had. If they were there together and one stayed on, theirs is newer; and nobody else's is while they are there themselves.
    /// Red with everybody counted who was there since it came into memory.
    #[test]
    fn what_is_in_memory_is_the_newest_until_somebody_else_was_there() {
        let third = MemberKey([3; 32]);
        let mut t = Trail::new(60, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
        let mut stands = |who, f, seq, x: f64| {
            let centres = Centres::of(at(x), ORDINARY).expect("a place");
            t.add(Frame(f), seq, Event::Signed { who, centres, jumps: true });
        };
        // Both are in cell 10 from 100 on. This player goes at 500 and the other one at 600. A third one is there from 900 to 950.
        let (there, away) = (10.5 * 32.0, 40.5 * 32.0);
        for (who, goes) in [(ME, 500), (YOU, 600)] {
            stands(who, 100, 1, there);
            stands(who, goes, 2, away);
        }
        stands(third, 900, 1, there);
        stands(third, 950, 2, away);
        let is = |who: MemberKey, since: u64, at: u64, gone: Option<MemberKey>| {
            t.is_newest((&cell(ORDINARY, 10), false), &who, (Frame(since), Frame(at)), |m| gone == Some(*m))
        };
        assert!(is(ME, 0, 400, None) && is(ME, 0, 500, None), "while they are there");
        assert!(!is(ME, 0, 501, None) && !is(ME, 0, 800, None), "the other one stayed on");
        assert!(is(ME, 0, 800, Some(YOU)), "who is gone");
        assert!(is(YOU, 0, 800, None) && is(YOU, 0, 900, None) && !is(YOU, 0, 901, None));
        // It came into memory without anybody going there.
        assert!(is(ME, 600, 800, None) && !is(ME, 600, 901, None));
        let cube = |at: u64| t.is_newest((&cell(ORDINARY + 3, 1), true), &YOU, (Frame(0), Frame(at)), |_| false);
        assert!(!cube(901), "a cube with cell 10 in it");
    }

    /// Two sides are one again: where the other one was while they were apart doesn't make a place here old, but where they were before
    /// and after it does, and so does whoever else was there. Their end is no end then. Red with the time apart counted, with all of a
    /// longer stay left out, with somebody else's left out too, and with the end kept.
    #[test]
    fn where_the_other_side_was_makes_nothing_old_once_that_is_in() {
        let third = MemberKey([3; 32]);
        let mut t = Trail::new(60, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
        let stands = |t: &mut Trail, who, f, seq, x: f64| {
            let centres = Centres::of(at(x), ORDINARY).expect("a place");
            t.add(Frame(f), seq, Event::Signed { who, centres, jumps: true });
        };
        stands(&mut t, YOU, 100, 1, 10.5 * 32.0);
        stands(&mut t, third, 100, 1, 50.5 * 32.0);
        t.add(Frame(1_000), 0, Event::Ended { who: YOU, begun: Frame(1_060) });
        assert_eq!(t.at(Frame(1_500)).present(&YOU, &cell(ORDINARY, 10)), None);
        // Apart from 1,000 to 2,000. Meanwhile they walked to 20 and back, and the third one to 60.
        t.joined([YOU].into(), Frame(1_000), Frame(2_000));
        stands(&mut t, YOU, 1_200, 2, 20.5 * 32.0);
        stands(&mut t, YOU, 1_800, 3, 10.5 * 32.0);
        stands(&mut t, third, 1_300, 2, 60.5 * 32.0);
        let came = |x, from, to| t.others_came(&cell(ORDINARY, x), false, &ME, (Frame(from), Frame(to)));
        assert!(!came(20, 500, 3_000) && !came(10, 1_000, 2_000) && !came(10, 1_300, 2_000));
        assert!(came(10, 500, 1_500), "they had been there before");
        assert!(came(10, 1_000, 2_001) && came(10, 2_500, 3_000), "and still were after it");
        assert!(came(60, 1_000, 2_000), "the third one was on this side");
        assert!(t.at(Frame(1_500)).present(&YOU, &cell(ORDINARY, 20)).is_some(), "their time had never ended");
        assert_eq!(t.last_by(&YOU, &cell(ORDINARY, 20), Frame(5_000)), Some(Frame(1_799)));
        // If they really are gone, that is named anew.
        t.add(Frame(2_500), 0, Event::Ended { who: YOU, begun: Frame(2_560) });
        assert_eq!(t.at(Frame(3_000)).present(&YOU, &cell(ORDINARY, 10)), None);
    }

    /// Whoever goes on with the others' part keeps of their own what nobody else had since: where they stood it runs on, elsewhere
    /// it stands. Where others came after the end it is theirs, unless all of them say that they haven't got it. Red if whoever stood
    /// next door counts, if one who came after the end doesn't, if their word doesn't count, and if one who had left before the end
    /// does.
    #[test]
    fn whoever_goes_on_keeps_what_nobody_else_had_since() {
        let mut t = Trail::new(60, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
        let mut stands = |who, f, seq, x: f64| {
            let centres = Centres::of(at(x), ORDINARY).expect("a place");
            t.add(Frame(f), seq, Event::Signed { who, centres, jumps: true });
        };
        // I stand in cell 0, have 1 and -1, and have seen 10 and 20 before. The other one was in 1 until frame 300, then in 10,
        // and goes to 3 after my part has ended at 1,000: they have 2 to 4 from there on. Then they come to where I stand.
        stands(ME, 100, 1, 0.5 * 32.0);
        stands(YOU, 100, 1, 1.5 * 32.0);
        stands(YOU, 300, 2, 10.5 * 32.0);
        stands(YOU, 1_500, 3, 3.5 * 32.0);
        stands(YOU, 1_700, 4, 0.5 * 32.0);
        let ended = |who, last: u64| Event::Ended { who, begun: Frame(last + 60) };
        t.add(Frame(1_000), 0, ended(ME, 1_000));
        // They found nothing in 0, and had 1 from me before my part ended. Of 3 they say it too, and I wasn't there.
        let nobodys = |c: &CellKey| [0, 3].iter().any(|x| *c == cell(ORDINARY, *x));
        let time = (Frame(1_000), Frame(2_000));
        let of = |x, within, since| t.left_to(&ME, &cell(ORDINARY, x), within, Frame(since), time, &nobodys);
        assert_eq!([-1, 0, 1].map(|x| of(x, false, 100)), [Left::Theirs, Left::Runs, Left::Theirs]);
        assert_eq!([2, 3, 4].map(|x| of(x, false, 100)), [Left::Theirs, Left::Stands, Left::Theirs]);
        assert_eq!((of(10, false, 200), of(10, false, 1_600)), (Left::Theirs, Left::Stands));
        assert_eq!((of(20, false, 200), of(20, true, 200)), (Left::Stands, Left::Stands));
        assert_eq!((of(0, true, 100), of(2, true, 100)), (Left::Parts, Left::Parts));
        // A cube of 256 m with all of these.
        let all = t.left_to(&ME, &cell(ORDINARY + 3, 0), true, Frame(100), time, &nobodys);
        assert_eq!(all, Left::Parts);
    }

    /// Two whose parts ended at the same frame in the same place: whoever goes on first has it, and it is theirs for the other one, though
    /// that one had heard before that nobody has it. Red with that word taken as good for ever, and with nobody asked who had it longer.
    #[test]
    fn of_two_whose_parts_ended_in_one_place_the_first_to_go_on_has_it() {
        let place = cell(ORDINARY, 0);
        for (first, second) in [(ME, YOU), (YOU, ME)] {
            let mut t = Trail::new(60, Frame(0), Presences::default());
            t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
            for who in [ME, YOU] {
                let centres = Centres::of(at(0.5 * 32.0), ORDINARY).expect("a place");
                t.add(Frame(10), 1, Event::Signed { who, centres, jumps: true });
                t.add(Frame(100), 0, Event::Ended { who, begun: Frame(160) });
            }
            // Each heard at 900 that nobody has it.
            let of = |t: &Trail, me: MemberKey, now: u64| {
                let nobodys = |c: &CellKey| !t.others_got(c, &me, (Frame(900), Frame(now)));
                t.left_to(&me, &place, false, Frame(10), (Frame(100), Frame(now)), &nobodys)
            };
            assert_eq!(of(&t, first, 999), Left::Runs);
            t.add(Frame(1_000), 2, Event::GoesOn { who: first });
            assert_eq!((of(&t, first, 1_000), of(&t, second, 999)), (Left::Runs, Left::Runs));
            assert_eq!(of(&t, second, 1_500), Left::Theirs);
            // Whoever had it, left and came back has come to have it, too.
            t.add(Frame(1_100), 0, Event::Ended { who: first, begun: Frame(1_160) });
            t.add(Frame(1_300), 3, Event::GoesOn { who: first });
            let got = |from| t.others_got(&place, &second, (Frame(from), Frame(1_500)));
            assert!(got(1_050) && got(1_200) && !got(1_300));
            // Asked again as of a later frame, they still have it.
            assert!(!t.others_got(&place, &second, (Frame(1_300), Frame(1_500))));
        }
        // One part ended later: that one went on there without the other, so theirs is the newer one, whoever asks first.
        let mut t = Trail::new(60, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
        for (who, last) in [(ME, 100), (YOU, 300)] {
            let centres = Centres::of(at(0.5 * 32.0), ORDINARY).expect("a place");
            t.add(Frame(10), 1, Event::Signed { who, centres, jumps: true });
            t.add(Frame(last), 0, Event::Ended { who, begun: Frame(last + 60) });
        }
        let of = |me, last| t.left_to(&me, &place, false, Frame(10), (Frame(last), Frame(1_000)), &|_| true);
        assert_eq!((of(ME, 100), of(YOU, 300)), (Left::Theirs, Left::Runs));
        // Both go on at the same frame: with the same end they have the same, else whoever had it longer.
        for (yours, theirs) in [(100, false), (300, true)] {
            let mut t = Trail::new(60, Frame(0), Presences::default());
            t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
            for (who, last) in [(ME, 100), (YOU, yours)] {
                let centres = Centres::of(at(0.5 * 32.0), ORDINARY).expect("a place");
                t.add(Frame(10), 1, Event::Signed { who, centres, jumps: true });
                t.add(Frame(last), 0, Event::Ended { who, begun: Frame(last + 60) });
                t.add(Frame(1_000), 2, Event::GoesOn { who });
            }
            let got = |me| t.others_got(&place, me, (Frame(900), Frame(1_000)));
            assert_eq!((got(&ME), got(&YOU)), (theirs, false));
        }
    }
}
