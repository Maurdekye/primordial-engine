//! Where the others were without one player having been told of it ([`Untold`]): found once, for as many places as are asked about.

use std::cell::RefCell;
use std::collections::BTreeMap;

use pe_core::coords::{CellKey, MAX_LEVEL};

use super::way::{Spot, Way};
use super::{Had, Kind, Presences, Range, Trail};
use crate::ids::{Frame, MemberKey};
use crate::quick::QuickMap;

/// What is no longer right as of an earlier frame in the copies that one player has, for a look that asks it of thousands of cubes.
///
/// While two walk near each other, hundreds of places that the other one signed lie between a copy and now, and each has cells on every level.
/// To go through all of them again for each cube took a third of a second, four times a second. Here each centre they had goes in once, with its cells, however
/// often they came back to it: whoever walks to and fro in one room signs some ten places a second, and after ten minutes it took a third of a second again to put
/// in one after the other (case 32). A cube is then looked up. Of somebody who was nowhere near nothing goes in.
pub struct Untold<'a> {
    trail: &'a Trail,
    me: MemberKey,
    told: Option<&'a Range>,
    now: Frame,
    by: RefCell<BTreeMap<MemberKey, Seen>>,
}

/// The same of one of the others, as far back as was asked for.
#[derive(Default)]
struct Seen {
    /// Whatever they had at this frame or later is in.
    from: Option<Frame>,
    /// Which of [`Way::centres`] are.
    has: Vec<bool>,
    /// Up to when a copy of each cell they had can be from and still lack what they did there, and the same of each cube around one.
    cells: QuickMap<CellKey, Frame>,
    /// The same of all there are, from when everybody was everywhere.
    all: Option<Frame>,
    /// The highest of `cells`.
    any: Option<Frame>,
}

impl Trail {
    /// What the others did up to `now` without `me` having been told. `all`: who is where now.
    pub fn untold<'a>(&'a self, me: &MemberKey, all: &'a Presences, now: Frame) -> Untold<'a> {
        Untold { trail: self, me: *me, told: all.range(me), now, by: RefCell::default() }
    }

    /// The last frame from `from` to `to` at which it counts that `who` was somewhere ([`Self::counts`]).
    fn last_counted(&self, who: &MemberKey, from: Frame, mut to: Frame) -> Option<Frame> {
        while from <= to {
            match self.joined.iter().find(|j| (j.from..=j.to).contains(&to) && j.who.contains(who)) {
                Some(j) => to = Frame(j.from.0.checked_sub(1)?),
                None => return Some(to),
            }
        }
        None
    }
}

impl Untold<'_> {
    /// Whether anything in `cube` may be old that was right at `since` ([`Trail::is_old`]). It may say so of more than there is.
    pub fn is_old_in(&self, cube: &CellKey, since: Frame) -> bool {
        // Up to when they weren't told what comes into a place where nobody is.
        let not_yet = self.told.map_or(self.now, |r| Frame(r.told_since().0.saturating_sub(1)));
        // What is here goes up to now. Up to an earlier frame there's no more than that, so it is gone through only if there is any.
        let before = || self.trail.others_near((cube, true), 1, &[self.me], (self.told, 0), (since, not_yet));
        let beside = || match not_yet.cmp(&self.now) {
            std::cmp::Ordering::Equal => self.near(cube, 1, since),
            std::cmp::Ordering::Less => since <= not_yet && self.near(cube, 1, since) && before(),
            std::cmp::Ordering::Greater => before(),
        };
        since < self.trail.old_before
            || self.near(cube, 0, since)
            || beside()
            || self.trail.is_undone((cube, true), self.told, since)
    }

    /// Whether anybody else had a cell in `cube`, or at most `beside` cubes from it, at `from` or later, that wasn't told of.
    fn near(&self, cube: &CellKey, beside: i128, from: Frame) -> bool {
        if from > self.now {
            return false;
        }
        let mut by = self.by.borrow_mut();
        self.trail.stays.iter().filter(|(m, _)| **m != self.me).any(|(m, way)| {
            if by.get(m).and_then(|s| s.from).is_none_or(|f| f > from) {
                // Mostly nobody was anywhere near, and that is found at once.
                let was_near =
                    cube.level > MAX_LEVEL || way.latest(cube, 1 + beside, false, (from, self.now)).is_some();
                if !was_near {
                    return false;
                }
                by.entry(*m).or_default().go_back(self, m, way, from);
            }
            by.get(m).is_some_and(|s| s.has(cube, beside, from))
        })
    }
}

impl Seen {
    fn has(&self, cube: &CellKey, beside: i128, from: Frame) -> bool {
        let later = |f: Option<Frame>| f.is_some_and(|f| f >= from);
        let is = |x, y, z| {
            let c = [cube.c[0] + x, cube.c[1] + y, cube.c[2] + z];
            later(self.cells.get(&CellKey { level: cube.level, c }).copied())
        };
        let one = || -beside..=beside;
        later(self.all)
            || if cube.level > MAX_LEVEL {
                later(self.any)
            } else {
                later(self.any) && one().any(|x| one().any(|y| one().any(|z| is(x, y, z))))
            }
    }

    /// All that they had at `from` or later goes in, what they had last first.
    fn go_back(&mut self, of: &Untold<'_>, who: &MemberKey, way: &Way, from: Frame) {
        if self.from.is_none() {
            // As a domain gets a range, everybody is everywhere until they sign where they are. Until then they count as where they sign to be then
            // ([`Trail::others_near`]).
            for i in way.everywhere(of.now) {
                self.put_everywhere(of, who, way, i);
            }
        }
        let mut new: Vec<_> = (way.centres().filter(|(i, ..)| !self.has.get(*i).is_some_and(|has| *has)))
            .filter_map(|(i, spot, c, n)| {
                Some((way.last_at(spot, of.now).filter(|last| *last >= from)?, i, spot, c, n))
            })
            .collect();
        // With the latest first, most of what is around the cells of the others is in already.
        new.sort_unstable_by_key(|(last, i, ..)| (std::cmp::Reverse(*last), *i));
        for (_, i, spot, c, n) in new {
            if self.has.len() <= i {
                self.has.resize(i + 1, false);
            }
            self.has[i] = true;
            self.put(of, who, way, (spot, c, n));
        }
        self.from = Some(from);
    }

    /// The stay `i`, in which they were everywhere.
    fn put_everywhere(&mut self, of: &Untold<'_>, who: &MemberKey, way: &Way, i: usize) {
        let from = way[i].from;
        let Some(until) = of.trail.last_counted(who, from, way.last_frame(i, of.now)) else { return };
        match way.get(i + 1).and_then(|next| next.range.as_ref()) {
            Some(Had::Zone(z)) => {
                for level in z.floor()..=MAX_LEVEL {
                    let Some(c) = z.centres.at(level) else { continue };
                    each_cell(of.told, c, z.cells.into(), |cell, since| {
                        if let Some(f) = untold_until(since, (from, until)) {
                            self.add(cell, f);
                        }
                    });
                }
            }
            _ => {
                let since = match of.told {
                    Some(Range(Kind::Everywhere(since, _))) => Some(*since),
                    _ => None,
                };
                self.all = self.all.max(untold_until(since, (from, until)));
            }
        }
    }

    /// The cells around `c`, at most `n` from it, for all the times they were at that `spot`.
    fn put(&mut self, of: &Untold<'_>, who: &MemberKey, way: &Way, (spot, c, n): (&Spot, CellKey, i128)) {
        // Most cells have been told of since the same frame, or never.
        let mut last: Option<(Option<Frame>, Option<Frame>)> = None;
        each_cell(of.told, c, n, |cell, since| {
            let until = match last {
                Some((as_of, until)) if as_of == since => until,
                _ => untold_there(of, who, way, spot, since),
            };
            last = Some((since, until));
            if let Some(f) = until {
                self.add(cell, f);
            }
        });
    }

    /// `cell`, and all around it. What is around one that is in has a frame no lower than that one's.
    fn add(&mut self, mut cell: CellKey, f: Frame) {
        while self.cells.get(&cell).is_none_or(|has| *has < f) {
            self.cells.insert(cell, f);
            if cell.level == MAX_LEVEL {
                self.any = self.any.max(Some(f));
                return;
            }
            cell = CellKey { level: cell.level + 1, c: cell.c.map(|x| x >> 1) };
        }
    }
}

/// Every cell on the level of `c` at most `n` from it, and since when it has been told of, if it is: since the last of its coordinates.
fn each_cell(told: Option<&Range>, c: CellKey, n: i128, mut each: impl FnMut(CellKey, Option<Frame>)) {
    let since = |a: usize, x| told.and_then(|t| t.along(c.level, a, x)).map_or(u64::MAX, |f| f.0);
    for x in c.c[0] - n..=c.c[0] + n {
        let of_x = since(0, x);
        for y in c.c[1] - n..=c.c[1] + n {
            let of_y = since(1, y).max(of_x);
            for z in c.c[2] - n..=c.c[2] + n {
                let since = Some(since(2, z).max(of_y)).filter(|f| *f != u64::MAX).map(Frame);
                each(CellKey { level: c.level, c: [x, y, z] }, since);
            }
        }
    }
}

/// [`untold_until`] over all the times somebody was at `spot`: the last of them that began before it was told of says most.
fn untold_there(of: &Untold<'_>, who: &MemberKey, way: &Way, spot: &Spot, since: Option<Frame>) -> Option<Frame> {
    let before = match since {
        Some(f) => Frame(f.0.checked_sub(1)?).min(of.now),
        None => of.now,
    };
    let stays = way.times(spot, before).flat_map(|time| time.rev()).filter(|i| way[*i].from <= before);
    // Mostly the first: only what was joined since doesn't count, and what had no frame at all.
    stays
        .filter_map(|i| of.trail.last_counted(who, way[i].from, way.last_frame(i, of.now)))
        .next()
        .map(|f| f.min(before))
}

/// Up to when a copy can be from and lack what somebody did in a cell they had `from` a frame `until` another, if it has been told of `since`
/// then: whoever is told as of the copy's frame, or the one they came at if that is later, lacks nothing.
fn untold_until(since: Option<Frame>, (from, until): (Frame, Frame)) -> Option<Frame> {
    match since {
        Some(since) if since <= from => None,
        Some(since) => Some(until.min(Frame(since.0 - 1))),
        None => Some(until),
    }
}

#[cfg(test)]
mod tests {
    use pe_core::Offset;
    use pe_core::coords::{Pos, cell_size};

    use super::super::{Centres, Event, ORDINARY, Reach, Zone};
    use super::*;
    use crate::cubes::EVERYTHING;
    use crate::statement::Gap;

    const ME: MemberKey = MemberKey([1; 32]);
    const YOU: MemberKey = MemberKey([2; 32]);
    const ALL: [MemberKey; 3] = [ME, YOU, MemberKey([3; 32])];

    fn dice(mut n: u64) -> impl FnMut(u64) -> u64 {
        move |of| {
            n ^= n << 13;
            n ^= n >> 7;
            n ^= n << 17;
            n % of
        }
    }

    fn at(p: [f64; 3], floor: i32) -> Centres {
        Centres::of(Pos::ORIGIN.checked_add(Offset(p)).expect("in range"), floor).expect("a place")
    }

    /// Three walk and jump about, each with a smallest level of their own, on both sides of the origin; some are everywhere at first, and some turn
    /// out to have been gone, or to have been somewhere that was joined since. For any cube, copy and frame it is the same as going through
    /// all that they signed for that one cube, in whatever order it is asked. Red
    /// - with only the cells themselves and no cube around them;
    /// - with only the last time counted that they were at a place, though it has been told of since before that;
    /// - with the frames counted that were joined; and
    /// - with the first answer kept for a copy that is older than the one asked for first.
    #[test]
    fn it_says_of_every_cube_what_going_through_everything_does() {
        let (mut found, mut alone) = ([0u64; 2], [0u64; 4]);
        for seed in 1..=150u64 {
            let mut dice = dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
            let mut t = Trail::new(60, Frame(0), Presences::default());
            let members = if dice(3) == 0 { ALL.to_vec() } else { Vec::new() };
            t.add(Frame(dice(50)), 0, Event::Reach { reach: Reach::Cells(1 + dice(3) as u32), members });
            let floors = [0; 3].map(|_| ORDINARY - 3 + dice(3) as i32);
            let mut place = [[0.0f64; 3]; 3];
            let mut now = 50;
            for turn in 1..90u64 {
                now += dice(30);
                let who = dice(3) as usize;
                let jumps = turn < 6 || dice(25) == 0;
                for x in &mut place[who] {
                    *x = if jumps { dice(300) as f64 - 150.0 } else { *x + dice(13) as f64 - 6.0 };
                }
                let event = Event::Signed { who: ALL[who], centres: at(place[who], floors[who]), jumps };
                // Now and then it becomes known only later, and all since is worked out again.
                let at = if dice(8) == 0 { now.saturating_sub(dice(400)) } else { now };
                t.add(Frame(at), turn, event);
            }
            if dice(3) == 0 {
                t.undoes(&YOU, Frame(now / 2), Frame(now * 3 / 4));
            }
            if dice(3) == 0 {
                t.joined([YOU].into(), Frame(now / 3), Frame(now / 3 + dice(now / 3)));
            }
            if dice(4) == 0 {
                t.end(YOU, &Gap { begun: Frame(now), last: Frame(now * 4 / 5), again: None });
            }
            // Somebody's time ended, and they went on after that. Some do so earlier or later than it was thought at first.
            if dice(2) == 0 {
                let gap =
                    |again: u64| Gap { begun: Frame(now / 2), last: Frame(now * 2 / 5), again: Some(Frame(again)) };
                t.end(ALL[2], &gap(now * 3 / 5));
                if dice(2) == 0 {
                    t.end(ALL[2], &gap(now * 11 / 20));
                }
            }
            if dice(3) == 0 {
                t.began_with_all(Frame(dice(now / 2)));
            }
            for to in [now + dice(50), now, now * 2 / 3] {
                let all = t.at(Frame(to));
                let untold = t.untold(&ME, &all, Frame(to));
                for _ in 0..150 {
                    let since = Frame(if dice(2) == 0 { dice(to + 3) } else { to.saturating_sub(dice(60)) });
                    let level = ORDINARY - 4 + dice(9) as i32;
                    let near = place[dice(3) as usize].map(|x| x + dice(120) as f64 - 60.0);
                    let c = near.map(|x| (x / cell_size(level).expect("a level there is")).floor() as i128);
                    let cube = if dice(40) == 0 { EVERYTHING } else { CellKey { level, c } };
                    let is = t.is_old_in(&cube, &ME, &all, (since, Frame(to)));
                    assert_eq!(untold.is_old_in(&cube, since), is, "seed {seed}, {cube:?} since {since:?} at {to}");
                    found[usize::from(is)] += 1;
                    if cube.level > MAX_LEVEL {
                        continue;
                    }
                    // Of a cell alone, also between any two frames, and with what this player had left out or not.
                    let (told, had) = (all.range(&ME).filter(|_| dice(3) > 0), 2 * dice(2) as u32);
                    let time = (since, Frame(since.0 + if dice(2) == 0 { dice(60) } else { dice(to + 1) }));
                    let (of, beside) = ((&cube, false), dice(2) as u32);
                    let is = t.others_near(of, beside, &[ME], (told, had), time);
                    let one_by_one = t.others_near_one_by_one(of, beside, &[ME], (told, had), time);
                    assert_eq!(is, one_by_one, "seed {seed}, {cube:?}, {time:?}, {beside} beside, had {had}");
                    let along = t.had_all_along(&ME, &cube, had, time);
                    assert_eq!(
                        along,
                        t.had_all_along_one_by_one(&ME, &cube, had, time),
                        "seed {seed}, {cube:?}, {time:?}"
                    );
                    alone[usize::from(is)] += 1;
                    alone[2 + usize::from(along)] += 1;
                }
            }
        }
        println!("{found:?}, {alone:?}");
        assert!(found.iter().chain(&alone).all(|n| *n > 1_000), "it tests nothing: {found:?}, {alone:?}");
    }

    /// One look of a player beside whom somebody walks: every cube of their zone from four cells a side up, by copies of all ages.
    /// Prints how long it takes and how long it took with everything gone through for each cube.
    #[test]
    #[ignore = "it measures"]
    fn what_a_look_costs_while_two_walk_together() {
        // The last ones as in case 32: ten places a second, for one, ten and sixty minutes.
        for (reach, places, apart) in [
            (2, 240, 3.0),
            (2, 240, 40.0),
            (2, 2_400, 3.0),
            (2, 2_400, 40.0),
            (8, 2_400, 40.0),
            (2, 600, 140.0),
            (2, 6_000, 140.0),
            (2, 36_000, 140.0),
            (2, 6_000, 3.0),
            (2, 36_000, 3.0),
        ] {
            let (mut t, floor) = (Trail::new(60, Frame(0), Presences::default()), ORDINARY - 9);
            t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(reach), members: vec![] });
            for i in 0..places {
                // Round a place of 20 m, at 1.5 m a second.
                let way = |by: f64| (i as f64 * 0.0375 + by).cos() * 10.0;
                for (who, off) in [(ME, 0.0), (YOU, apart)] {
                    let p = [way(0.0) + off, 1.0, way(1.6)];
                    t.add(Frame(15 * i + 1), i, Event::Signed { who, centres: at(p, floor), jumps: false });
                }
            }
            let now = Frame(15 * places);
            let all = t.at(now);
            let centres = all.range(&ME).and_then(|r| r.centres()).expect("somewhere").clone();
            let zone = Zone { centres, cells: reach + 1 };
            let cubes: Vec<CellKey> = (floor + 2..=ORDINARY + 8).flat_map(|l| zone.on(l)).collect();
            let since = |i: usize| Frame(now.0 * (i as u64 * 7 % 10) / 10);
            let ask = |f: &dyn Fn(&CellKey, Frame) -> bool| {
                let begun = std::time::Instant::now();
                let old = cubes.iter().enumerate().filter(|(i, c)| f(c, since(*i))).count();
                (old, begun.elapsed())
            };
            let untold = t.untold(&ME, &all, now);
            let new = ask(&|c, since| untold.is_old_in(c, since));
            let cells: usize = untold.by.borrow().values().map(|s| s.cells.len()).sum();
            let few = if reach > 2 || places > 240 {
                (0, Default::default())
            } else {
                ask(&|c, f| t.is_old_in(c, &ME, &all, (f, now)))
            };
            println!(
                "reach {reach}, {places} places, {apart} m apart, {} cubes: {new:?}, {cells} cells; before: {few:?}",
                cubes.len()
            );
            // And of 500 small places alone, as answers about them are looked through.
            let small: Vec<CellKey> = (floor + 6..=floor + 8).flat_map(|l| zone.on(l)).cycle().take(500).collect();
            let alone = |f: &dyn Fn(&CellKey, Frame) -> bool| {
                let begun = std::time::Instant::now();
                let old = small.iter().enumerate().filter(|(i, c)| f(c, since(*i))).count();
                (old, begun.elapsed())
            };
            let is_old = alone(&|c, f| t.is_old(c, &ME, &all, (f, now)));
            let newest = alone(&|c, f| t.is_newest((c, false), &YOU, (f, now), |_| false));
            let last = alone(&|c, _| t.last_by(&YOU, c, now).is_some());
            let one = alone(&|c, f| t.others_near_one_by_one((c, false), 1, &[ME], (None, 0), (f, now)));
            println!(
                "   500 places: old {is_old:?}, newest {newest:?}, last by {last:?}, others near one by one {one:?}"
            );
        }
    }
}
