//! Where the others were without one player having been told of it ([`Untold`]): found once, for as many places as are asked about.

use std::cell::{OnceCell, RefCell};
use std::collections::BTreeMap;

use pe_core::coords::{CellKey, MAX_LEVEL, MIN_LEVEL};

use super::way::Way;
use super::{Had, Kind, Presences, Range, Trail, Zone};
use crate::ids::{Frame, MemberKey};
use crate::quick::QuickMap;

/// What is no longer right as of an earlier frame in the copies that one player has, for a look that asks it of thousands of cubes.
///
/// While two walk near each other, hundreds of places that the other one signed lie between a copy and now, and each has cells on every level.
/// To go through all of them again for each cube took a third of a second, four times a second. Here each goes in once, and only the cells
/// that they came to with it. A cube is then looked up. Of somebody who was nowhere near nothing goes in.
pub struct Untold<'a> {
    trail: &'a Trail,
    me: MemberKey,
    told: Option<&'a Range>,
    now: Frame,
    /// By level, the frames since which any of the coordinates there has been told of.
    turns: OnceCell<Vec<Vec<Frame>>>,
    by: RefCell<BTreeMap<MemberKey, Seen>>,
}

/// The same of one of the others, as far back as was asked for.
#[derive(Default)]
struct Seen {
    /// The first of their stays that is in; all after it are.
    first: Option<usize>,
    /// Up to when a copy of each cell they had can be from and still lack what they did there, and the same of each cube around one.
    cells: QuickMap<CellKey, Frame>,
    /// The same of all there are, from when everybody was everywhere.
    all: Option<Frame>,
    /// The highest of `cells`.
    any: Option<Frame>,
    /// On each level, the stay that went in last: its middle cell, how many are on every side of that, and since when.
    last: BTreeMap<i32, ([i128; 3], i128, Frame)>,
}

impl Trail {
    /// What the others did up to `now` without `me` having been told. `all`: who is where now.
    pub fn untold<'a>(&'a self, me: &MemberKey, all: &'a Presences, now: Frame) -> Untold<'a> {
        Untold { trail: self, me: *me, told: all.range(me), now, turns: OnceCell::new(), by: RefCell::default() }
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
            // The stay that was on at `from`.
            let first = way.partition_point(|s| s.from <= from).saturating_sub(1);
            if by.get(m).and_then(|s| s.first).is_none_or(|f| f > first) {
                // Mostly nobody was anywhere near, and that is found at once.
                let was_near =
                    cube.level > MAX_LEVEL || way.latest(cube, 1 + beside, false, (from, self.now)).is_some();
                if !was_near {
                    return false;
                }
                by.entry(*m).or_default().go_back(self, m, way, first);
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

    /// Their stays from `first` on go in, the newest first.
    fn go_back(&mut self, of: &Untold<'_>, who: &MemberKey, way: &Way, first: usize) {
        let after = self.first.unwrap_or_else(|| way.partition_point(|s| s.from <= of.now));
        let turns = || (MIN_LEVEL..=MAX_LEVEL).map(|l| of.told.map_or_else(Vec::new, |t| t.turns(l))).collect();
        let turns: &Vec<Vec<Frame>> = of.turns.get_or_init(turns);
        for i in (first..after).rev() {
            let (s, next) = (&way[i], way.get(i + 1));
            let last = next.map_or(of.now, |next| Frame(next.from.0.saturating_sub(1)).min(of.now));
            let Some(until) = of.trail.last_counted(who, s.from, last) else { continue };
            // Until somebody signs where they are, they count as where they sign to be then ([`Trail::others_near`]).
            let had = match &s.range {
                Some(Had::All) => next.and_then(|next| next.range.as_ref()).or(s.range.as_ref()),
                r => r.as_ref(),
            };
            match had {
                Some(Had::Zone(z)) => self.put(z, (s.from, until), of.told, turns),
                Some(Had::All) => {
                    let since = match of.told {
                        Some(Range(Kind::Everywhere(since))) => Some(*since),
                        _ => None,
                    };
                    self.all = self.all.max(untold_until(since, (s.from, until)));
                }
                None => {}
            }
        }
        self.first = Some(first.min(after));
    }

    /// The cells of `z`, which they had from `from` on, `until` a frame. All that they had later is in.
    fn put(&mut self, z: &Zone, (from, until): (Frame, Frame), told: Option<&Range>, turns: &[Vec<Frame>]) {
        let n = i128::from(z.cells);
        for level in z.floor()..=MAX_LEVEL {
            let Some(c) = z.centres.at(level).map(|c| c.c) else { continue };
            let last = self.last.insert(level, (c, n, from));
            // Of a cell that was in the later one too, this says no more, unless it has been told of since a frame between the two.
            let turned = |later: Frame| turns[(level - MIN_LEVEL) as usize].iter().any(|t| from < *t && *t <= later);
            let last = last.filter(|(.., later)| !turned(*later));
            if last.is_some_and(|(at, m, _)| at == c && m >= n) {
                continue;
            }
            let is_in = |[x, y, z]: [i128; 3]| {
                last.is_some_and(|(at, m, _)| {
                    (at[0] - x).abs() <= m && (at[1] - y).abs() <= m && (at[2] - z).abs() <= m
                })
            };
            // A cell is told of since the last of its coordinates is.
            let since = |a: usize, x| told.and_then(|t| t.along(level, a, x)).map_or(u64::MAX, |f| f.0);
            for x in c[0] - n..=c[0] + n {
                let of_x = since(0, x);
                for y in c[1] - n..=c[1] + n {
                    let of_y = since(1, y).max(of_x);
                    for z in (c[2] - n..=c[2] + n).filter(|z| !is_in([x, y, *z])) {
                        let since = Some(since(2, z).max(of_y)).filter(|f| *f != u64::MAX).map(Frame);
                        if let Some(f) = untold_until(since, (from, until)) {
                            self.add(CellKey { level, c: [x, y, z] }, f);
                        }
                    }
                }
            }
        }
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
    use pe_core::coords::Pos;

    use super::super::{Centres, Event, ORDINARY, Reach};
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
    /// - with a cell of the later stay left out, though it has been told of since between the two;
    /// - with the frames counted that were joined; and
    /// - with the first answer kept for a copy that is older than the one asked for first.
    #[test]
    fn it_says_of_every_cube_what_going_through_everything_does() {
        let mut found = [0u64; 2];
        for seed in 1..=150u64 {
            let mut dice = dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
            let mut t = Trail::new(60, Frame(0), Presences::default());
            let members = if dice(3) == 0 { ALL.to_vec() } else { Vec::new() };
            t.add(Frame(dice(50)), 0, Event::Reach { reach: Reach::Cells(1 + dice(3) as u8), members });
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
                t.add(Frame(now), turn, event);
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
                    let c = near.map(|x| (x / 2f64.powi(level)).floor() as i128);
                    let cube = if dice(40) == 0 { EVERYTHING } else { CellKey { level, c } };
                    let is = t.is_old_in(&cube, &ME, &all, (since, Frame(to)));
                    assert_eq!(untold.is_old_in(&cube, since), is, "seed {seed}, {cube:?} since {since:?} at {to}");
                    found[usize::from(is)] += 1;
                }
            }
        }
        println!("{found:?}");
        assert!(found.iter().all(|n| *n > 1_000), "it tests nothing: {found:?}");
    }

    /// One look of a player beside whom somebody walks: every cube of their zone from four cells a side up, by copies of all ages.
    /// Prints how long it takes and how long it took with everything gone through for each cube.
    #[test]
    #[ignore = "it measures"]
    fn what_a_look_costs_while_two_walk_together() {
        for (reach, places, apart) in
            [(2, 240, 3.0), (2, 240, 40.0), (2, 2_400, 3.0), (2, 2_400, 40.0), (8, 240, 40.0), (8, 2_400, 40.0)]
        {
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
        }
    }
}
