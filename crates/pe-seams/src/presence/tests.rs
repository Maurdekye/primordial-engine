//! Presence against a plain list: at every frame, for every player, whether each cell is in range, written down cell by cell.

use pe_core::Offset;
use pe_core::coords::cell_size;

use super::*;

const HZ: u32 = 60;
const LEVELS: std::ops::RangeInclusive<i32> = ORDINARY - 2..=ORDINARY + 1;

fn who(n: u8) -> MemberKey {
    MemberKey([n; 32])
}

fn pos(at: [f64; 3]) -> Pos {
    Pos::ORIGIN.checked_add(Offset(at)).unwrap()
}

fn cell(level: i32, c: [i128; 3]) -> CellKey {
    CellKey { level, c }
}

fn centres(at: [f64; 3]) -> Centres {
    Centres::of(pos(at), ORDINARY).unwrap()
}

/// Numbers by a fixed rule (xorshift), so that a failure comes again.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }

    fn between(&mut self, lo: i64, hi: i64) -> i64 {
        lo + self.roll((hi - lo + 1) as u64) as i64
    }
}

/// What a player signs who was at `last` and is at `at` now: each cell's centre stays until they are an eighth past its border.
fn lagging(last: Option<&Centres>, at: Pos, floor: i32) -> Centres {
    let stays = |level: i32| {
        let c = last?.at(level)?;
        let edge = cell_size(level)?;
        let from_origin = (at - Pos::ORIGIN).0;
        let near = |a: usize| {
            let into = from_origin[a] - c.c[a] as f64 * edge;
            (-MARGIN * edge..=(1.0 + MARGIN) * edge).contains(&into)
        };
        // Far up, the cell's corner is no number to reckon with, and nobody gets to its border.
        (level < 10 && (0..3).all(near)).then_some(c)
    };
    Centres::new(floor, |level| stays(level).or_else(|| at.cell(level))).expect("cells of their levels")
}

/// What is true at one frame, at its end.
#[derive(Clone, Default)]
struct Plain {
    reach: Option<i128>,
    /// What the reach was, if it became another one at this very frame.
    was: Option<i128>,
    /// By player: nowhere, or where they signed to be; everywhere, if that is `None`.
    at: BTreeMap<MemberKey, Option<Centres>>,
    over: BTreeSet<MemberKey>,
    /// By player: when they signed it, and the cells they are linked to.
    links: BTreeMap<MemberKey, (u64, BTreeSet<CellKey>)>,
}

impl Plain {
    fn linked(&self, m: &MemberKey, c: &CellKey) -> bool {
        self.links.get(m).is_some_and(|(_, all)| all.contains(c)) && !self.over.contains(m)
    }

    fn range(&self, m: &MemberKey, c: &CellKey) -> bool {
        self.range_by(self.reach, m, c)
    }

    /// Whether they came into this cell's range only by this frame's new reach: where somebody went at the same frame counts first, by the
    /// old one. Then it is a new beginning, also if they had the cell before that.
    fn came_by_reach(&self, m: &MemberKey, c: &CellKey) -> bool {
        self.was.is_some_and(|n| !self.range_by(Some(n), m, c))
    }

    fn range_by(&self, reach: Option<i128>, m: &MemberKey, c: &CellKey) -> bool {
        match (self.at.get(m), reach) {
            (Some(None), Some(_)) => true,
            (Some(Some(at)), Some(n)) => at.at(c.level).is_some_and(|x| (0..3).all(|a| (x.c[a] - c.c[a]).abs() <= n)),
            _ => false,
        }
    }

    fn timed(&self, m: &MemberKey, c: &CellKey) -> bool {
        self.range(m, c) && !self.over.contains(m)
    }
}

/// Everything that happens in a session of `frames` frames, and what is true at the end of each.
fn session(dice: &mut Dice, frames: u64) -> (Vec<(Frame, u64, Event)>, Vec<Plain>) {
    let (mut events, mut all) = (Vec::new(), Vec::new());
    let mut now = Plain { reach: Some(2), ..Plain::default() };
    let mut places: BTreeMap<MemberKey, [f64; 3]> = BTreeMap::new();
    let members: Vec<MemberKey> = (1..=4).map(who).collect();
    let mut last_change = 0;
    // By player: which event says that they are gone, and when that began. Whatever they sign before counts for no time.
    let mut gaps: BTreeMap<MemberKey, (usize, u64)> = BTreeMap::new();
    for f in 0..frames {
        let frame = Frame(f);
        now.was = None;
        for &m in &members {
            let in_gap = |gaps: &BTreeMap<_, (usize, u64)>| gaps.get(&m).is_some_and(|(_, begun)| f < *begun);
            // Now and then somebody turns out to be gone since this frame, and leaves later. Or they come only after it.
            if now.reach.is_some() && !in_gap(&gaps) && dice.roll(60) == 0 {
                let begun = f + 1 + dice.roll(40);
                gaps.insert(m, (events.len(), begun));
                events.push((frame, 0, Event::Ended { who: m, begun: Frame(begun) }));
                now.over.insert(m);
            }
            if now.reach.is_some() && dice.roll(4) == 0 {
                let p = places.entry(m).or_insert([0.0; 3]);
                for x in p.iter_mut() {
                    *x = (*x + dice.between(-30, 30) as f64).clamp(-120.0, 120.0);
                }
                let floor = ORDINARY - 2 + dice.roll(8) as i32 / 7;
                let c = lagging(now.at.get(&m).and_then(Option::as_ref), pos(*p), floor);
                events.push((frame, 3 * f + 1, Event::Signed { who: m, centres: c.clone(), jumps: false }));
                // An end from before they came is about them only as long as its gap goes on.
                if now.at.insert(m, Some(c)).is_none() && !in_gap(&gaps) {
                    now.over.remove(&m);
                }
            }
            // Now and then a script asks something else elsewhere; more often than every quarter of a second doesn't count.
            if now.at.contains_key(&m) && now.reach.is_some() && dice.roll(12) == 0 {
                let mut cells = now.links.get(&m).map(|l| l.1.clone()).unwrap_or_default();
                cells.retain(|_| dice.roll(3) > 0);
                cells.extend((0..dice.roll(12)).map(|_| some_cell(dice)));
                let soon = now.links.get(&m).is_some_and(|l| f < l.0 + 15);
                events.push((frame, 3 * f + 2, Event::Linked { who: m, cells: cells.iter().copied().collect() }));
                if !soon && cells.len() <= MOST_LINKS {
                    now.links.insert(m, (f, cells));
                }
            }
            // Or they go on from here, with a break behind them. Said by somebody whose time never ended, it is nothing.
            if now.at.contains_key(&m) && dice.roll(15) == 0 {
                events.push((frame, 3 * f + 3, Event::GoesOn { who: m }));
                if !in_gap(&gaps) {
                    now.over.remove(&m);
                }
            }
            if now.at.contains_key(&m) && dice.roll(if now.over.contains(&m) { 10 } else { 100 }) == 0 {
                // That is where a gap of theirs begins.
                if let Some((i, begun)) = gaps.get_mut(&m).filter(|(_, begun)| f < *begun) {
                    *begun = f;
                    let (at, seq, _) = events[*i];
                    // Taken out at the very frame where their time ended: there is no gap, only the end.
                    events[*i] = (at, seq, Event::Ended { who: m, begun: frame });
                }
                events.push((frame, 0, Event::Left { who: m }));
                now.at.remove(&m);
                now.over.remove(&m);
                now.links.remove(&m);
            }
        }
        if f > last_change + 20 && dice.roll(40) == 0 {
            last_change = f;
            let reach = match dice.roll(4) {
                0 => None,
                n => Some(n as i128),
            };
            if reach != now.reach {
                let r = reach.map_or(Reach::Everything, |n| Reach::Cells(n as u32));
                events.push((frame, 0, Event::Reach { reach: r, members: members.clone() }));
                if reach.is_none() || now.reach.is_none() {
                    now.at =
                        if reach.is_none() { BTreeMap::new() } else { members.iter().map(|m| (*m, None)).collect() };
                    let gone = gaps.iter().filter(|(_, (_, begun))| f < *begun).map(|(m, _)| *m);
                    now.over = if reach.is_some() { gone.collect() } else { BTreeSet::new() };
                    now.links.clear();
                }
                now.was = now.reach.filter(|_| reach.is_some());
                now.reach = reach;
            }
        }
        all.push(now.clone());
    }
    (events, all)
}

fn start() -> Presences {
    let mut p = Presences::default();
    p.set_reach(Reach::Cells(2), [], Frame(0));
    p
}

/// Since when `is` has held at every frame up to `f`, and didn't begin `anew` after that.
fn without_a_break(
    all: &[Plain],
    f: usize,
    is: impl Fn(&Plain) -> bool,
    anew: impl Fn(&Plain) -> bool,
) -> Option<Frame> {
    let to = (0..=f).rev().take_while(|&g| is(&all[g])).last()?;
    (to..=f).rev().find(|&g| g == to || anew(&all[g])).map(|g| Frame(g as u64))
}

fn some_cell(dice: &mut Dice) -> CellKey {
    let level = dice.between((*LEVELS.start()).into(), (*LEVELS.end()).into()) as i32;
    let far = (160.0 / cell_size(level).unwrap()) as i64 + 1;
    cell(level, std::array::from_fn(|_| dice.between(-far, far).into()))
}

/// The table frame by frame, and the trail that gets everything in a random order, both say what the list says: who is where and
/// since when, who was last, who was next door, who is within a box.
#[test]
fn it_says_what_a_plain_list_of_every_cell_says() {
    let (mut asked, mut linked) = ([0; 5], 0);
    for seed in 1..=30u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let (events, all) = session(&mut dice, 300);
        let mut shuffled = events.clone();
        for i in (1..shuffled.len()).rev() {
            shuffled.swap(i, dice.roll(i as u64 + 1) as usize);
        }
        let mut trail = Trail::new(HZ, Frame(0), start());
        for (f, seq, e) in shuffled {
            trail.add(f, seq, e.clone());
            trail.add(f, seq, e);
        }
        let mut table = start();
        let mut next = events.iter().peekable();
        for (f, is) in all.iter().enumerate() {
            let frame = Frame(f as u64);
            // Within a frame, in the order that events have in one.
            let mut here: Vec<&Event> = Vec::new();
            while let Some((_, _, e)) = next.next_if(|(g, ..)| *g == frame) {
                here.push(e);
            }
            here.sort_by_key(|e| match e {
                Event::Ended { .. } => 0,
                Event::Signed { .. } | Event::Linked { .. } | Event::GoesOn { .. } => 1,
                Event::Left { .. } => 2,
                Event::Reach { .. } => 3,
            });
            here.iter().for_each(|e| step(&mut table, frame, e, HZ, &trail.gaps));
            assert_eq!(trail.at(frame), table, "seed {seed}, frame {f}");
            let rows = table.entries();
            let rows: Vec<(&[u8], &[u8])> = rows.iter().map(|(k, v)| (&k[..], &v[..])).collect();
            assert_eq!(Presences::from_entries(&rows).as_ref(), Some(&table), "read again");
            for i in 0..6 {
                // One of those somebody has a link to, if there are any: by chance alone hardly one is.
                let to = is.links.values().flat_map(|(_, cells)| cells).nth(dice.roll(8) as usize).filter(|_| i == 0);
                let c = to.copied().unwrap_or_else(|| some_cell(&mut dice));
                for m in (1..=4).map(who) {
                    let since = without_a_break(&all, f, |p| p.timed(&m, &c), |p| p.came_by_reach(&m, &c));
                    let since = since.filter(|_| is.timed(&m, &c));
                    assert_eq!(table.may_act(&m, &c), is.range(&m, &c), "seed {seed}, frame {f}, {c:?}");
                    // Time that ended and runs again is a break, though the cell was in range all along.
                    assert_eq!(table.present(&m, &c), since, "seed {seed}, frame {f}, {c:?}");
                    asked[0] += u32::from(since.is_some_and(|s| s != frame));
                }
                // Who has it: also by a link, by which no time runs and nobody may act.
                let mut holds = Vec::new();
                for m in (1..=4).map(who) {
                    let link = without_a_break(&all, f, |p| p.linked(&m, &c), |_| false);
                    let link = link.filter(|_| is.linked(&m, &c));
                    assert_eq!(table.linked(&m, &c), link, "seed {seed}, frame {f}, {c:?}");
                    assert_eq!(table.links(&m).find(|(x, _)| *x == c).map(|(_, f)| f), link);
                    let here = table.present(&m, &c).map(|since| Holder { who: m, since, linked: false });
                    holds.extend(here.or(link.map(|since| Holder { who: m, since, linked: true })));
                    linked += u32::from(link.is_some_and(|s| s != frame) && here.is_none());
                }
                assert_eq!(table.holding(&c).collect::<Vec<_>>(), holds, "seed {seed}, frame {f}, {c:?}");
                assert_eq!(table.runs([c]), (1..=4).any(|m| is.timed(&who(m), &c)));
                if f == 0 {
                    continue;
                }
                let lasts =
                    |m: u8| (0..f).rev().find(|&g| all[g].timed(&who(m), &c)).map(|g| (who(m), Frame(g as u64)));
                let lasts: Vec<_> = (1..=4).filter_map(lasts).collect();
                let latest = lasts.iter().map(|(_, g)| *g).max();
                let last: Vec<_> = lasts.into_iter().filter(|(_, g)| Some(*g) == latest).collect();
                asked[1] += u32::from(latest.is_some_and(|g| g.0 + 1 < frame.0));
                assert_eq!(trail.last_in(&c, frame), last, "seed {seed}, before {f}, {c:?}");
                let has = |p: &Plain, m: &MemberKey| p.timed(m, &c) || p.linked(m, &c);
                let had = |m: u8| Some((who(m), Frame((0..f).rev().find(|&g| has(&all[g], &who(m)))? as u64)));
                let had: Vec<_> = (1..=4).filter_map(had).collect();
                let latest = had.iter().map(|(_, g)| *g).max();
                let had: Vec<_> = had.into_iter().filter(|(_, g)| Some(*g) == latest).collect();
                assert_eq!(trail.last_holding(&c, frame), had, "seed {seed}, before {f}, {c:?}");
                let from = dice.roll(f as u64) as usize;
                let near = |p: &Plain, m: &MemberKey| {
                    (0..27).any(|i| {
                        let d = [i / 9 - 1, i / 3 % 3 - 1, i % 3 - 1];
                        p.timed(m, &cell(c.level, std::array::from_fn(|a| c.c[a] + d[a])))
                    })
                };
                let door: Vec<_> = (1..=4).map(who).filter(|m| (from..=f).any(|g| near(&all[g], m))).collect();
                asked[2] += u32::from(!door.is_empty());
                assert_eq!(trail.next_door(&c, Frame(from as u64), frame), door, "seed {seed}, {from} to {f}, {c:?}");
            }
            // A box: who is in it, and who answers for each cell in it. It has thousands, so only now and then.
            if f % 10 != 0 {
                continue;
            }
            let lo: [f64; 3] = std::array::from_fn(|_| dice.between(-150, 130) as f64 + 0.5);
            let (lo, hi) = (pos(lo), pos(lo.map(|x| x + dice.roll(60) as f64)));
            let pieces = table.answering(lo, hi);
            for level in LEVELS {
                let (a, b) = (lo.cell(level).unwrap().c, hi.cell(level).unwrap().c);
                let mut met = BTreeSet::new();
                for (x, y, z) in
                    (a[0]..=b[0]).flat_map(|x| (a[1]..=b[1]).flat_map(move |y| (a[2]..=b[2]).map(move |z| (x, y, z))))
                {
                    let c = cell(level, [x, y, z]);
                    let there: Vec<MemberKey> = (1..=4).map(who).filter(|m| is.timed(m, &c)).collect();
                    met.extend(there.iter().copied());
                    let of = |p: &&Piece| {
                        let up = around(&c, p.level.max(level)).c;
                        (p.level == level || p.and_smaller && p.level > level)
                            && (0..3).all(|i| p.lo[i] <= up[i] && up[i] <= p.hi[i])
                    };
                    let found: Vec<&Piece> = pieces.iter().filter(of).collect();
                    assert_eq!(found.len(), 1, "seed {seed}, frame {f}, {c:?}: {found:?}");
                    assert_eq!(found[0].who, there, "seed {seed}, frame {f}, {c:?}");
                    asked[3] += u32::from(there.is_empty());
                    asked[4] += u32::from(found[0].and_smaller);
                }
                assert_eq!(
                    table.in_box(level, lo, hi).collect::<BTreeSet<_>>(),
                    met,
                    "seed {seed}, frame {f}, {level}"
                );
            }
        }
    }
    // Each question was asked where the answer isn't the simple one.
    assert!(asked.iter().all(|n| *n > 500) && linked > 500, "{asked:?}, {linked}");
}

/// Each player's range on each level, cell by cell: how many there are, each with a number of its own, and which cubes it meets.
#[test]
fn a_range_is_its_cells() {
    let mut dice = Dice(7);
    let mut p = Presences::default();
    p.set_reach(Reach::Cells(2), [], Frame(0));
    p.sign(who(1), lagging(None, pos([10.0, -3.0, 500.0]), ORDINARY - 1), true, Frame(5), HZ).unwrap();
    let r = p.range(&who(1)).unwrap();
    let mut numbers = BTreeSet::new();
    for level in ORDINARY - 1..=ORDINARY + 2 {
        let cells: Vec<CellKey> = r.cells(level).collect();
        assert_eq!(cells.len(), 125);
        for c in cells {
            assert!(r.holds(&c) && r.since(&c) == Some(Frame(5)));
            let n = r.number(&c).expect("a number");
            assert!(numbers.insert(n) && r.numbered(n) == Some(c), "{c:?}");
        }
    }
    assert_eq!((numbers.first(), numbers.last()), (Some(&0), Some(&499)));
    assert_eq!(r.cells(ORDINARY - 2).count(), 0);
    assert_eq!(r.number(&cell(ORDINARY, [90, 0, 0])), None);
    let near: Vec<CellKey> = (ORDINARY - 1..=ORDINARY + 4).flat_map(|l| r.cells(l)).collect();
    let mut met = 0;
    for _ in 0..4_000 {
        let level = ORDINARY - 2 + dice.roll(7) as i32;
        let far = (400.0 / cell_size(level).unwrap()) as i64 + 1;
        let mut c: [i128; 3] = std::array::from_fn(|_| dice.between(-far, far).into());
        c[2] += (500.0 / cell_size(level).unwrap()) as i128;
        let cube = cell(level, c);
        let some = near.iter().any(|n| n.level <= level && around(n, level) == cube);
        assert_eq!(r.meets(&cube), some, "{cube:?}");
        met += u32::from(some);
    }
    assert!((200..3_800).contains(&met), "{met}");
}

/// A session of hours: the few states that are kept say the same as all of them would, and what comes late, or is named late, is
/// worked out from there; and nothing is left over of what was worked out before. Red with the runs that a late event undoes left
/// in their pieces, or with one that it opens again left closed.
#[test]
fn a_long_session_says_the_same_as_one_worked_out_anew() {
    let mut dice = Dice(5);
    let (mut events, mut at) = (Vec::new(), [[0.0f64; 3]; 3]);
    let mut last: [Option<Centres>; 3] = [None, None, None];
    for i in 0..6_000u64 {
        let m = dice.roll(3) as usize;
        at[m] = at[m].map(|x| (x + dice.between(-25, 25) as f64).clamp(-300.0, 300.0));
        let centres = lagging(last[m].as_ref(), pos(at[m]), ORDINARY - 1);
        last[m] = Some(centres.clone());
        events.push((Frame(10 * i), i + 1, Event::Signed { who: who(m as u8 + 1), centres, jumps: false }));
        if i % 500 == 250 {
            let gone = Event::Ended { who: who(m as u8 + 1), begun: Frame(10 * i + 700) };
            events.push((Frame(10 * i + 5), 0, gone));
            events.push((Frame(10 * i + 900), u64::MAX, Event::GoesOn { who: who(m as u8 + 1) }));
        }
    }
    // One of nine comes late, up to 2,900 events after its place.
    let mut waits: Vec<(usize, _)> = Vec::new();
    let mut late = Trail::new(HZ, Frame(0), start());
    let mut early = Trail::new(HZ, Frame(0), start());
    for (i, e) in events.iter().cloned().enumerate() {
        early.add(e.0, e.1, e.2.clone());
        match dice.roll(9) {
            0 => waits.push((i + if dice.roll(40) == 0 { 2_900 } else { 90 }, e)),
            _ => late.add(e.0, e.1, e.2),
        }
        while let Some(k) = waits.iter().position(|(until, _)| *until <= i) {
            let (_, (f, seq, e)) = waits.swap_remove(k);
            late.add(f, seq, e);
        }
    }
    waits.into_iter().for_each(|(_, (f, seq, e))| late.add(f, seq, e));
    // Or many at once, in any order, some of them again; and what has been named as somebody's last frame is there by then, or comes later.
    let mut some = Trail::new(HZ, Frame(0), start());
    let mut left = events.clone();
    while !left.is_empty() {
        let n = (1 + dice.roll(400) as usize).min(left.len());
        let from = if dice.roll(3) == 0 { dice.roll((left.len() - n + 1) as u64) as usize } else { 0 };
        let mut now: Vec<_> = left.drain(from..from + n).collect();
        now.extend(now[..n / 5].to_vec());
        now.sort_by_key(|(f, seq, _)| (f.0 * 7_919).wrapping_add(*seq) % 1_009);
        some.add_all(now);
    }
    let kept = [&early, &late, &some].map(|t| t.kept.len());
    assert!(kept.iter().all(|n| *n < 60), "{kept:?} states");
    let mut found = 0;
    for _ in 0..1_500 {
        let f = Frame(dice.roll(61_000));
        let c = some_cell(&mut dice);
        let from = Frame(dice.roll(f.0 + 1));
        let ask = |t: &Trail| (t.last_in(&c, f), t.last_holding(&c, f), t.next_door(&c, from, f));
        found += u32::from(!ask(&early).0.is_empty());
        assert_eq!(ask(&late), ask(&early), "{c:?} before {f:?}");
        assert_eq!(ask(&some), ask(&early), "many at once: {c:?} before {f:?}");
    }
    assert!((300..1_500).contains(&found), "{found}");
    for f in [1, 9_999, 20_480, 33_333, 60_000] {
        assert_eq!(late.at(Frame(f)), early.at(Frame(f)), "{f}");
        assert_eq!(some.at(Frame(f)), early.at(Frame(f)), "many at once: {f}");
    }
    // Gone along from one frame to the next it says the same as when it is asked for each.
    let frames: std::collections::BTreeSet<Frame> = (0..200).map(|_| Frame(dice.roll(61_000))).collect();
    let mut many = 0;
    some.along(frames, |f, p| {
        assert_eq!(*p, early.at(f), "along: {f:?}");
        many += 1;
    });
    assert!(many > 150, "{many}");
    assert!((0..3).all(|m| late.stays[&who(m + 1)].len() == early.stays[&who(m + 1)].len()));
    assert!((0..3).all(|m| some.stays[&who(m + 1)].len() == early.stays[&who(m + 1)].len()));
}

/// What it costs to hear late of somebody's last seconds, in a session in which others signed much since. Prints both ways.
#[test]
#[ignore = "it measures"]
fn what_it_costs_to_hear_of_many_late() {
    let signed = |m: u8, f: u64, i: u64| {
        // Round a place of 40 m, so that they are in another cell all the time.
        let way = |by: f64| (i as f64 * 0.05 + by).cos() * 20.0;
        let at = [way(0.0), 1.0, way(1.6)];
        let centres = Centres::of(pos(at), ORDINARY - 1).expect("a place");
        (Frame(f), i, Event::Signed { who: who(m), centres, jumps: false })
    };
    let theirs: Vec<_> = (0..600).map(|i| signed(1, 15 * i + 1, i + 1)).collect();
    let mut trail = Trail::new(HZ, Frame(0), start());
    trail.add_all((0..600).map(|i| signed(2, 15 * i, i + 1)).chain(theirs[..500].to_vec()));
    let (mut each, mut once) = (trail.clone(), trail);
    let begun = std::time::Instant::now();
    theirs[500..].iter().cloned().for_each(|(f, seq, e)| each.add(f, seq, e));
    let one_by_one = begun.elapsed();
    let begun = std::time::Instant::now();
    once.add_all(theirs[500..].to_vec());
    println!("100 entries that come late: {one_by_one:?} one by one, {:?} at once", begun.elapsed());
    assert_eq!(once.at(Frame(9_000)), each.at(Frame(9_000)));
}

/// What one look at a session of hours takes, and what the trail holds: 7 players with 10,000 stays each, asked for places where
/// nobody ever was, near them, and in the middle of them. `cargo test --release -- --ignored --nocapture what_a_look_costs`.
#[test]
#[ignore = "a timing"]
fn what_a_look_costs() {
    let mut dice = Dice(3);
    let mut t = Trail::new(HZ, Frame(0), start());
    let mut of: [([f64; 3], Option<Centres>); 7] = Default::default();
    // As it happens, frame by frame: whatever comes late has all after it worked out again.
    for i in 0..10_000u64 {
        for (m, (at, last)) in (1..).zip(&mut of) {
            // Through a square of 2 km, a sign every 32 m.
            let to = [dice.between(-1_000, 1_000) as f64, 1.0, dice.between(-1_000, 1_000) as f64];
            let far = (0..3).map(|a| (to[a] - at[a]).powi(2)).sum::<f64>().sqrt().max(1.0);
            *at = std::array::from_fn(|a| at[a] + (to[a] - at[a]) / far * 32.0);
            let c = lagging(last.as_ref(), pos(*at), ORDINARY - 4);
            *last = Some(c.clone());
            t.add(Frame(60 * i), i + 1, Event::Signed { who: who(m), centres: c, jumps: true });
        }
    }
    let stays: usize = t.stays.values().map(|w| w.len()).sum();
    for (name, far) in [("among them", 0), ("a kilometre from them", 100), ("where nobody ever was", 90_000)] {
        for level in [ORDINARY - 4, ORDINARY, ORDINARY + 3] {
            let cells: Vec<CellKey> = (0..1_000)
                .map(|_| cell(level, [far + i128::from(dice.between(-30, 30)), 0, i128::from(dice.between(-30, 30))]))
                .collect();
            let from = std::time::Instant::now();
            let mut n = 0;
            for c in &cells {
                n += t.last_holding(c, Frame(600_000)).len() + t.next_door(c, Frame(0), Frame(600_000)).len();
            }
            let took = from.elapsed().as_secs_f64() * 1e6 / cells.len() as f64;
            println!("{stays} stays, level {level}, {name}: {took:.1} us a cell ({n} found)");
        }
    }
}

/// Everybody's cells are about one place. Red without the check: a place on one level says nothing then of that on another.
#[test]
fn centres_are_all_about_one_place() {
    let of = |x: i128| {
        Centres::new(ORDINARY, |l| {
            Some(cell(l, [if (ORDINARY + 1..=ORDINARY + 3).contains(&l) { x } else { 0 }, 0, 0]))
        })
    };
    assert!(of(0).is_some() && of(1).is_some() && of(-1).is_some());
    assert_eq!((of(2), of(-2)), (None, None));
    // The same from bytes: 1 is what stays behind by less than a cell, and 2 written in its place isn't.
    let mut b = Vec::new();
    of(1).expect("it is").encode(&mut b);
    assert!(Centres::decode(&mut &b[..]).is_some());
    let at = b.iter().rposition(|x| *x == 2).expect("the zigzag of 1");
    b[at] = 4;
    assert_eq!(Centres::decode(&mut &b[..]), None);
}

/// What the world says of somebody's gap is taken as it is now: the last word of its end, and of where they go on.
#[test]
fn a_gap_is_as_the_world_has_it_now() {
    let c = cell(ORDINARY, [0; 3]);
    let mut t = Trail::new(HZ, Frame(0), start());
    t.add(Frame(10), 1, Event::Signed { who: who(1), centres: centres([16.0; 3]), jumps: false });
    let gap = |last, again: Option<u64>| Gap { begun: Frame(200), last: Frame(last), again: again.map(Frame) };
    let runs = |t: &Trail| [99, 100, 299, 300, 399, 400].map(|f| t.at(Frame(f)).runs([c]));
    t.end(who(1), &gap(100, None));
    assert_eq!(runs(&t), [true, false, false, false, false, false]);
    for _ in 0..2 {
        t.end(who(1), &gap(100, Some(300)));
        assert_eq!(runs(&t), [true, false, false, true, true, true]);
    }
    t.end(who(1), &gap(100, Some(400)));
    assert_eq!(runs(&t), [true, false, false, false, false, true]);
    t.end(who(1), &gap(100, None));
    assert_eq!(runs(&t), [true, false, false, false, false, false]);
}

/// Since when all that is in range of a cube has been: the same as one looks up cell by cell, while the player goes on, jumps and
/// comes back.
#[test]
fn the_newest_cell_in_a_cube_is_found_without_looking_at_each() {
    let (mut p, mut dice) = (Presences::default(), Dice(11));
    p.set_reach(Reach::Cells(2), [], Frame(0));
    let mut found = BTreeSet::new();
    for (i, x) in [10.0, 40.0, 75.0, 700.0, 690.0, 640.0].into_iter().enumerate() {
        let at = Frame(100 + 100 * i as u64);
        p.sign(who(1), lagging(None, pos([x, -3.0, 2.0 * x]), ORDINARY - 1), true, at, HZ).expect("it counts");
        let r = p.range(&who(1)).expect("there");
        let cells: Vec<CellKey> = (ORDINARY - 1..=ORDINARY + 3).flat_map(|l| r.cells(l)).collect();
        let zone = Zone { centres: r.centres().expect("somewhere").clone(), cells: 2 + RING };
        let ring: Vec<CellKey> = (ORDINARY - 1..=ORDINARY + 3).flat_map(|l| zone.on(l)).collect();
        for _ in 0..600 {
            let level = ORDINARY - 2 + dice.roll(6) as i32;
            let size = cell_size(level).expect("a size");
            let near = [x, -3.0, 2.0 * x].map(|a| (a / size).floor() as i128);
            let cube = cell(level, near.map(|a| a + i128::from(dice.between(-3, 3))));
            let lies_in = |c: &&CellKey| c.level <= level && around(c, level) == cube;
            let newest = cells.iter().filter(lies_in).filter_map(|c| r.since(c)).max();
            assert_eq!(r.newest_in(&cube, true), newest, "{cube:?} at {at:?}");
            assert_eq!(r.newest_in(&cube, false), r.since(&cube));
            let newest_ring = ring.iter().filter(lies_in).map(|c| r.ring_since(c).expect("in the ring")).max();
            assert_eq!(r.ring_newest_in(&cube, true), newest_ring, "{cube:?} at {at:?}");
            assert_eq!(r.ring_newest_in(&cube, false), r.ring_since(&cube));
            found.extend(newest);
        }
    }
    assert!(found.len() > 4, "{found:?}");
    assert_eq!(Range::everywhere(Frame(7)).newest_in(&cell(ORDINARY, [90, 0, 0]), true), Some(Frame(7)));
}

/// A player walks along x, a cell every hundred frames. Each cell comes into the ring first, then into range, then into the ring behind
/// them, and is gone: since when they have had it in one or the other goes on through all of that, and begins anew after a break. The
/// table's record has it too. Red with the ring counted only from where it is a ring, and with a break that is forgotten.
#[test]
fn since_when_a_cell_is_in_the_ring_goes_on_through_the_range() {
    let mut p = Presences::default();
    p.set_reach(Reach::Cells(1), [], Frame(0));
    let mut stands = |x: i128, at: u64, jumps| {
        let x = 32.0 * x as f64 + 16.0;
        p.sign(who(1), Centres::of(pos([x, 1.0, 1.0]), ORDINARY).expect("a place"), jumps, Frame(at), HZ)
            .expect("it counts");
        let r = p.range(&who(1)).expect("there").clone();
        assert_eq!(Range::decode(&r.encode()), Some(r.clone()));
        let of = |x| (r.since(&cell(ORDINARY, [x, 0, 0])), r.ring_since(&cell(ORDINARY, [x, 0, 0])));
        [of(5), of(9)].map(|(range, ring)| (range.map(|f| f.0), ring.map(|f| f.0)))
    };
    assert_eq!(stands(2, 100, true)[0], (None, None));
    assert_eq!(stands(3, 200, false)[0], (None, Some(200)));
    assert_eq!(stands(4, 300, false)[0], (Some(300), Some(200)));
    assert_eq!(stands(6, 500, false)[0], (Some(300), Some(200)));
    assert_eq!(stands(7, 600, false), [(None, Some(200)), (None, Some(600))]);
    assert_eq!(stands(8, 700, false), [(None, None), (Some(700), Some(600))]);
    assert_eq!(stands(7, 800, false), [(None, Some(800)), (None, Some(600))]);
    // To the side of it the same goes for the other coordinates.
    p.go_on(who(1), Frame(900));
    let r = p.range(&who(1)).expect("there");
    assert_eq!(r.ring_since(&cell(ORDINARY, [5, 2, -2])), Some(Frame(900)));
    assert_eq!(
        (r.ring_since(&cell(ORDINARY, [5, 3, 0])), Range::everywhere(Frame(7)).ring_since(&cell(ORDINARY, [90, 0, 0]))),
        (None, Some(Frame(7)))
    );
}

/// (@chunks-reviewer) Whoever is everywhere may have had a range before, and only that. A row that says "everywhere, and before that everywhere" for a megabyte is none. Red with it read before that is looked at: the stack ends.
#[test]
fn a_range_that_was_everywhere_before_again_and_again_is_none() {
    let once = [&[2][..], &7u64.to_le_bytes()].concat();
    assert_eq!(Range::decode(&once), None);
    assert_eq!(Range::decode(&once.repeat(111_112)), None);
    assert_eq!(Range::decode(&[&once[..], &Range::everywhere(Frame(3)).encode()].concat()), None);
}

/// Nobody who signs where they are is anywhere they can't have got to, unless they say that they jumped; and that not twice
/// within a second. Going there and back by jumps is a break.
#[test]
fn a_place_is_reached_or_jumped_to() {
    let mut p = start();
    let here = centres([16.0, 16.0, 16.0]);
    let far = centres([16.0 + 100.0 * 32.0, 16.0, 16.0]);
    assert_eq!(p.sign(who(1), here.clone(), false, Frame(100), HZ), Ok(()), "a first one is anywhere");
    let c = cell(ORDINARY, [0; 3]);
    assert_eq!(p.sign(who(1), far.clone(), false, Frame(101), HZ), Err(NotThere::TooFar));
    assert_eq!(p.present(&who(1), &c), Some(Frame(100)), "it changed nothing");
    let mut slowly = p.clone();
    assert_eq!(slowly.sign(who(1), far.clone(), false, Frame(120), HZ), Ok(()), "3.2 km in a third of a second");
    assert_eq!(p.sign(who(1), far.clone(), true, Frame(101), HZ), Ok(()));
    assert_eq!(p.present(&who(1), &c), None);
    assert_eq!(p.sign(who(1), here.clone(), true, Frame(160), HZ), Err(NotThere::TooSoon));
    assert_eq!(p.sign(who(1), here.clone(), true, Frame(161), HZ), Ok(()));
    assert_eq!(p.present(&who(1), &c), Some(Frame(161)), "there and back is a break");
    // Next to it, each level a little late: no frame has to go by for that.
    let next = centres([-1.0, 16.0, 16.0]);
    assert_eq!(p.sign(who(1), next, false, Frame(161), HZ), Ok(()));
    assert_eq!(Presences::default().sign(who(1), here, false, Frame(1), HZ), Err(NotThere::Everything));
}

/// Somebody is gone: time stops because of them where it is named, also when it is named much later, and what they did counts
/// until they are taken out. Then they come back, and it begins anew.
#[test]
fn an_end_has_two_frames() {
    let here = centres([16.0; 3]);
    let c = cell(ORDINARY, [0; 3]);
    let signed = |centres: &Centres| Event::Signed { who: who(1), centres: centres.clone(), jumps: false };
    let mut trail = Trail::new(HZ, Frame(0), start());
    trail.add(Frame(10), 1, signed(&here));
    trail.add(Frame(400), 0, Event::Left { who: who(1) });
    trail.add(Frame(450), 9, signed(&here));
    assert_eq!(trail.last_in(&c, Frame(430)), [(who(1), Frame(399))]);
    let ended = Event::Ended { who: who(1), begun: Frame(400) };
    trail.add(Frame(100), 0, ended.clone());
    assert_eq!(trail.last_in(&c, Frame(430)), [(who(1), Frame(99))]);
    for (f, runs, acts) in
        [(99, true, true), (100, false, true), (399, false, true), (400, false, false), (450, true, true)]
    {
        let at = trail.at(Frame(f));
        assert_eq!((at.runs([c]), at.may_act(&who(1), &c)), (runs, acts), "{f}");
        assert_eq!(at.present(&who(1), &c).is_some(), runs);
    }
    // Of one end, what is named later takes the place of what was named before, lower or higher.
    for last in [60, 200] {
        trail.add(Frame(last), 0, ended.clone());
        assert_eq!(trail.last_in(&c, Frame(430)), [(who(1), Frame(last - 1))]);
        assert_eq!(trail.events().filter(|(_, _, e)| **e == ended).count(), 1);
    }
    assert_eq!(trail.at(Frame(460)).present(&who(1), &c), Some(Frame(450)));
}

/// Somebody comes at 100, or goes on there, and their machine is gone before anything of that has settled: the last state they
/// have part in is one from before, or that very one. Then no time ran because of them at all, up to where they are taken out,
/// however long that took. Red without the gaps in `step`: what they sign at 100 undoes an end that is not after it.
#[test]
fn whoever_is_gone_at_once_was_never_there() {
    let here = centres([16.0; 3]);
    let c = cell(ORDINARY, [0; 3]);
    let signed = |f: u64| (Frame(f), f, Event::Signed { who: who(1), centres: here.clone(), jumps: false });
    let ended = |last: u64, begun: u64| (Frame(last), 0, Event::Ended { who: who(1), begun: Frame(begun) });
    let left = |f: u64| (Frame(f), 0, Event::Left { who: who(1) });
    let went_on = [signed(10), ended(40, 80), (Frame(100), 100, Event::GoesOn { who: who(1) })];
    let (came, went_on) = (vec![signed(100)], went_on.to_vec());
    // At 40 the gap before ends as well: two of them at one frame.
    for (before, last) in [(&came, 90), (&came, 100), (&went_on, 40), (&went_on, 90), (&went_on, 100)] {
        let mut trail = Trail::new(HZ, Frame(0), start());
        for (f, seq, e) in before.iter().cloned().chain([left(900), signed(950)]) {
            trail.add(f, seq, e);
        }
        assert!(trail.at(Frame(899)).runs([c]), "nobody knows of it yet");
        let was = trail.last_in(&c, Frame(100));
        let (f, seq, e) = ended(last, 900);
        trail.add(f, seq, e);
        // They move meanwhile, as far as their last entries say.
        let (f, seq, e) = signed(130);
        trail.add(f, seq, e);
        for f in [100, 101, 130, 899] {
            let at = trail.at(Frame(f));
            assert_eq!((at.runs([c]), at.may_act(&who(1), &c)), (false, true), "{last}: {f}");
        }
        assert_eq!(trail.last_in(&c, Frame(900)), was, "{last}: who was there before");
        assert_eq!(trail.at(Frame(950)).present(&who(1), &c), Some(Frame(950)), "{last}: back");
    }
}

/// Somebody whose time ended goes on: present again in all they have in range, since then only, and so not in what they left in
/// between. As often as it happens; and an end that is named later still reaches only up to where they went on. Red with the
/// frames from before the break kept, or with only one break remembered.
#[test]
fn whoever_goes_on_has_a_break_behind_them() {
    let (here, there) = (centres([16.0; 3]), centres([336.0, 16.0, 16.0]));
    let (c, d) = (cell(ORDINARY, [0; 3]), cell(ORDINARY, [10, 0, 0]));
    let signed = |centres: &Centres| Event::Signed { who: who(1), centres: centres.clone(), jumps: true };
    let mut trail = Trail::new(HZ, Frame(0), start());
    trail.add(Frame(10), 1, signed(&here));
    // Nobody knows of an end yet, so this says nothing.
    trail.add(Frame(300), 3, Event::GoesOn { who: who(1) });
    assert_eq!(trail.at(Frame(310)).present(&who(1), &c), Some(Frame(10)));
    let ended = |begun: u64| Event::Ended { who: who(1), begun: Frame(begun) };
    trail.add(Frame(101), 0, ended(280));
    let since = |trail: &Trail, f: u64, c: &CellKey| trail.at(Frame(f)).present(&who(1), c);
    let of = |trail: &Trail| [100, 101, 299, 300, 500].map(|f| since(trail, f, &c));
    assert_eq!(of(&trail), [Some(Frame(10)), None, None, Some(Frame(300)), Some(Frame(300))]);
    assert_eq!(trail.last_in(&c, Frame(300)), [(who(1), Frame(100))]);
    // Elsewhere in between: the cells of before are nobody's.
    trail.add(Frame(200), 2, signed(&there));
    assert_eq!([100, 250, 300].map(|f| since(&trail, f, &d)), [None, None, Some(Frame(300))]);
    assert_eq!(since(&trail, 400, &c), None);
    assert_eq!(trail.last_in(&c, Frame(999)), [(who(1), Frame(100))]);
    // Another time, and the first break is still there.
    trail.add(Frame(401), 0, ended(580));
    trail.add(Frame(600), 4, Event::GoesOn { who: who(1) });
    trail.add(Frame(91), 0, ended(280));
    let all = [90, 91, 299, 300, 400, 401, 599, 600].map(|f| trail.at(Frame(f)).range(&who(1)).is_some());
    assert_eq!(all, [true, false, false, true, true, false, false, true]);
}

/// Somebody at a button is linked to the place of the gate that its script asks about: they have it as those there do, and yet no
/// time runs there and they may not act there. The list is always whole, and changes at most four times a second. Red with a
/// link that counts as being there, with the frames of cells that stay in the list begun anew, or without that limit.
#[test]
fn a_link_has_a_cell_but_no_time_runs_there() {
    let mut p = start();
    let (gate, other) = (cell(ORDINARY, [40, 0, 0]), cell(ORDINARY - 3, [9, 9, 9]));
    assert_eq!(p.link(who(1), &[gate], Frame(5), HZ), Err(NotThere::Nowhere));
    p.sign(who(1), centres([16.0; 3]), false, Frame(5), HZ).unwrap();
    p.link(who(1), &[gate], Frame(10), HZ).unwrap();
    assert!(!p.runs([gate]) && !p.may_act(&who(1), &gate) && p.present(&who(1), &gate).is_none());
    let (lo, hi) = (pos([40.0 * 32.0 + 1.0, 1.0, 1.0]), pos([40.0 * 32.0 + 3.0, 1.0, 1.0]));
    let within = |p: &Presences, level: i32| (p.in_box(level, lo, hi).count(), p.holding_in(level, lo, hi).count());
    assert_eq!([within(&p, ORDINARY), within(&p, ORDINARY - 3)], [(0, 1), (0, 0)]);
    assert_eq!(p.holding(&gate).collect::<Vec<_>>(), [Holder { who: who(1), since: Frame(10), linked: true }]);
    assert_eq!(p.link(who(1), &[other], Frame(24), HZ), Err(NotThere::TooSoon));
    assert_eq!(p.link(who(1), &[gate, other], Frame(25), HZ), Err(NotThere::NoLinks), "not in order");
    p.link(who(1), &[other, gate], Frame(25), HZ).unwrap();
    assert_eq!(p.links(&who(1)).collect::<Vec<_>>(), [(other, Frame(25)), (gate, Frame(10))]);
    let many: Vec<CellKey> = (0..=MOST_LINKS as i128).map(|x| cell(ORDINARY, [x, 0, 0])).collect();
    assert_eq!(p.link(who(1), &many, Frame(60), HZ), Err(NotThere::NoLinks));
    // Whoever is there as well is there, and somebody whose time has ended has neither.
    p.sign(who(1), centres([40.0 * 32.0 + 16.0, 16.0, 16.0]), true, Frame(70), HZ).unwrap();
    assert_eq!(p.holding(&gate).collect::<Vec<_>>(), [Holder { who: who(1), since: Frame(70), linked: false }]);
    p.end(who(1));
    assert_eq!((p.holding(&gate).count(), p.links(&who(1)).count()), (0, 0));
    p.go_on(who(1), Frame(90));
    assert_eq!(p.links(&who(1)).collect::<Vec<_>>(), [(other, Frame(90)), (gate, Frame(90))]);
    p.leave(&who(1));
    assert_eq!(p, start(), "nothing of it is left");
}

/// From "everything" to a range, everybody stays present everywhere until they say where they are; and back, nothing is left.
#[test]
fn from_everything_to_a_range_nobody_is_missing() {
    let mut p = Presences::default();
    let c = cell(ORDINARY, [40, 0, 0]);
    p.set_reach(Reach::NEAR, [who(1), who(2)], Frame(50));
    assert_eq!(p.in_cell(&c).collect::<Vec<_>>(), [(who(1), Frame(50)), (who(2), Frame(50))]);
    p.sign(who(1), centres([16.0; 3]), false, Frame(80), HZ).expect("from everywhere to anywhere");
    assert_eq!(p.in_cell(&c).collect::<Vec<_>>(), [(who(2), Frame(50))]);
    assert_eq!(p.present(&who(1), &cell(ORDINARY, [2, -2, 1])), Some(Frame(50)), "never away");
    p.set_reach(Reach::FAR, [], Frame(90));
    assert_eq!(p.present(&who(1), &cell(ORDINARY, [2, -2, 1])), Some(Frame(50)));
    assert_eq!(p.present(&who(1), &cell(ORDINARY, [3, -2, 1])), Some(Frame(90)));
    p.set_reach(Reach::Everything, [], Frame(95));
    assert!(p.is_empty() && p.entries().is_empty());
    assert_eq!(p, Presences::default());
    let all = Presences::of_everything([who(1)]);
    assert!(all.runs([c]) && all.present(&who(1), &c) == Some(Frame(0)));
}

/// What isn't written the one way it is written is refused, and nothing panics.
#[test]
fn only_what_it_writes_is_read() {
    let mut dice = Dice(99);
    let mut p = start();
    p.sign(who(1), lagging(None, pos([-33.0, 5.0, 1.0e7]), ORDINARY - 6), true, Frame(3), HZ).unwrap();
    p.sign(who(1), lagging(None, pos([-3.0, 70.0, 1.0e7]), ORDINARY - 5), false, Frame(9), HZ).unwrap();
    p.sign(who(2), centres([1.0; 3]), false, Frame(3), HZ).unwrap();
    p.end(who(2));
    let rows = p.entries();
    let read = |rows: &[(Vec<u8>, Vec<u8>)]| {
        let rows: Vec<(&[u8], &[u8])> = rows.iter().map(|(k, v)| (&k[..], &v[..])).collect();
        Presences::from_entries(&rows)
    };
    assert_eq!(read(&rows), Some(p.clone()));
    let mut other = 0;
    for _ in 0..20_000 {
        let mut r = rows.clone();
        let (_, v) = &mut r[1 + dice.roll(2) as usize];
        match dice.roll(3) {
            0 => v.truncate(dice.roll(v.len() as u64) as usize),
            1 => v.push(dice.roll(256) as u8),
            _ => {
                let i = dice.roll(v.len() as u64) as usize;
                v[i] ^= 1 << dice.roll(8);
            }
        }
        if let Some(q) = read(&r) {
            assert_eq!(q.entries(), r, "read, but written another way");
            assert_ne!(q, p);
            other += 1;
        }
    }
    assert!(other > 100, "{other}: another frame, say, is a range too");
    let mut b = Vec::new();
    p.range(&who(1)).and_then(Range::centres).unwrap().encode(&mut b);
    assert!(b.len() < 30, "{} bytes", b.len());
}

/// A player on the way at `speed`, at every frame: what they sign, and how much.
fn walk(speed: f64, seconds: u64, mut each: impl FnMut(Pos, &Centres, Frame)) -> (f64, f64) {
    // Not along an axis, so that no border is met twice at once by luck.
    let way = [0.6, 0.0, 0.8].map(|x| x * speed / f64::from(HZ));
    let mut last: Option<(Centres, Frame)> = None;
    let (mut entries, mut bytes) = (0, 0);
    for f in 0..seconds * u64::from(HZ) {
        let at = pos(std::array::from_fn(|a| 7.3 + way[a] * f as f64));
        let going = Going { at, speed, scale: 1.0 };
        if let Some(c) = going.signs(last.as_ref().map(|(c, f)| (c, *f)), Frame(f), HZ) {
            let mut b = Vec::new();
            c.encode(&mut b);
            (entries, bytes) = (entries + 1, bytes + b.len());
            last = Some((c, Frame(f)));
        }
        let (c, _) = last.as_ref().expect("signed at once");
        each(at, c, Frame(f));
    }
    (f64::from(entries) / seconds as f64, bytes as f64 / f64::from(entries))
}

/// Whoever goes, at whatever speed, is always in the range they signed, near its middle; what they sign counts; and it is little.
#[test]
fn whoever_goes_is_in_the_range_they_signed() {
    for (speed, most) in
        [(0.0, 0.02), (0.05, 1.0), (1.5, 3.0), (20.0, 4.0), (100.0, 4.1), (400.0, 13.0), (5_000.0, 60.0)]
    {
        let mut p = start();
        let (rate, size) = walk(speed, 60, |at, c, f| {
            if p.range(&who(1)).and_then(Range::centres) != Some(c) {
                p.sign(who(1), c.clone(), false, f, HZ).unwrap_or_else(|e| panic!("{speed} m/s, {f:?}: {e:?}"));
            }
            let r = p.range(&who(1)).unwrap();
            assert!(r.floor() <= ORDINARY, "the cells of ordinary things at any speed");
            for level in r.floor()..=ORDINARY + 3 {
                let is = at.cell(level).unwrap();
                assert!(r.holds(&is), "{speed} m/s, {f:?}, {level}");
                let off = (0..3).map(|a| (is.c[a] - r.centre(level).unwrap().c[a]).abs()).max().unwrap();
                assert!(off <= 1, "{speed} m/s, {f:?}, {level}: {off} cells off");
            }
        });
        println!("  {speed} m/s: {rate:.2} entries in a second, {size:.1} bytes each besides the entry's own 225");
        assert!(rate <= most, "{speed} m/s: {rate}");
    }
}

/// Going back and forth over a border by less than the margin signs nothing, and so does a speed that goes up and down a little.
#[test]
fn nobody_flickers() {
    let mut last = Going { at: pos([31.0, 5.0, 5.0]), speed: 1.4, scale: 1.0 }.signs(None, Frame(0), HZ).unwrap();
    for (i, x) in [32.5, 31.0, 33.0, 31.9, 33.5].into_iter().enumerate() {
        let g = Going { at: pos([x, 5.0, 5.0]), speed: 1.4, scale: 1.0 };
        if let Some(c) = g.signs(Some((&last, Frame(0))), Frame(60 * (i as u64 + 1)), HZ) {
            last = c;
        }
        assert_eq!(last.at(ORDINARY).unwrap().c[0], 0, "{x}");
    }
    let g = Going { at: pos([36.5, 5.0, 5.0]), speed: 1.4, scale: 1.0 };
    let c = g.signs(Some((&last, Frame(0))), Frame(900), HZ).expect("past the margin");
    assert_eq!(c.at(ORDINARY).unwrap().c[0], 1);
    // Down again only at two thirds of the speed at which it went up.
    let at = |speed: f64, last: &Centres| {
        Going { at: pos([5.0; 3]), speed, scale: 1.0 }
            .signs(Some((last, Frame(0))), Frame(60), HZ)
            .unwrap_or(last.clone())
    };
    let slow = Going { at: pos([5.0; 3]), speed: 3.9, scale: 1.0 }.signs(None, Frame(0), HZ).unwrap();
    let fast = at(4.1, &slow);
    assert_eq!((slow.floor(), fast.floor()), (2 - CHUNK_EXP, 3 - CHUNK_EXP));
    assert_eq!(at(2.8, &fast).floor(), fast.floor(), "it flickers");
    assert_eq!(at(2.6, &fast).floor(), slow.floor());
}

fn loading<'a>(p: &'a Presences, trail: &'a Trail, at: [f64; 3], velocity: [f64; 3], frame: u64) -> Loading<'a> {
    Loading {
        who: who(1),
        at: pos(at),
        velocity: Offset(velocity),
        takes: 1.0,
        frame: Frame(frame),
        presences: p,
        trail,
        far: &[],
        alone: &[],
    }
}

/// At every speed a cell is wanted at least as long before it is needed as it takes to come, but for those that come near from
/// the side; and one that was dropped isn't wanted again within a few steps back.
#[test]
fn what_is_ahead_is_wanted_in_time() {
    for speed in [1.5, 20.0, 100.0, 400.0] {
        let mut p = start();
        let trail = Trail::new(HZ, Frame(0), start());
        let mut wanted: BTreeMap<CellKey, Frame> = BTreeMap::new();
        let (mut late, mut all) = (0, 0);
        let mut needed = BTreeSet::new();
        // Long enough to come into several new cells.
        walk(speed, 20 + (150.0 / speed) as u64, |at, c, f| {
            let new = p.range(&who(1)).and_then(Range::centres) != Some(c);
            if new {
                p.sign(who(1), c.clone(), false, f, HZ).unwrap();
            }
            let v = Offset([0.6 * speed, 0.0, 0.8 * speed]);
            let l = Loading { at, velocity: v, ..loading(&p, &trail, [0.0; 3], [0.0; 3], f.0) };
            if new || f.0 % 6 == 0 {
                let is = at.cell(ORDINARY).unwrap().c;
                let far = 6 + (2.0 * speed / 32.0) as i128;
                let near = (-far..=far).flat_map(|x| (-far..=far).map(move |z| [is[0] + x, is[1], is[2] + z]));
                for c in near.map(|c| cell(ORDINARY, c)) {
                    if l.wants(&c) {
                        wanted.entry(c).or_insert(f);
                        assert!(l.keeps(&c), "wanted and dropped");
                    }
                }
            }
            if new && f.0 > 5 * u64::from(HZ) {
                // Straight ahead and at most one cell to a side: what they run into.
                for c in p.range(&who(1)).unwrap().cells(ORDINARY).filter(|c| needed.insert(*c)) {
                    let to = (0..3).map(|a| (c.c[a] as f64 + 0.5) * 32.0 - (at - Pos::ORIGIN).0[a]).collect::<Vec<_>>();
                    let (along, aside) = (to[0] * 0.6 + to[2] * 0.8, (to[0] * 0.8 - to[2] * 0.6).abs());
                    if along > 0.0 && aside < 32.0 && to[1].abs() < 20.0 {
                        all += 1;
                        late += u32::from(wanted.get(&c).is_none_or(|w| f.0 - w.0 < u64::from(HZ)));
                    }
                }
            }
        });
        assert!(all > 2 && late == 0, "{speed} m/s: {late} of {all} came late");
    }
    // Four metres back over the border they came by: nothing that went is wanted again.
    let mut p = start();
    p.sign(who(1), centres([16.0; 3]), false, Frame(0), HZ).unwrap();
    let trail = Trail::new(HZ, Frame(0), start());
    let had: Vec<CellKey> = (-6..=6).map(|x| cell(ORDINARY, [x, 0, 0])).collect();
    let before: Vec<bool> = had.iter().map(|c| loading(&p, &trail, [16.0; 3], [0.0; 3], 0).wants(c)).collect();
    p.sign(who(1), centres([40.0, 16.0, 16.0]), false, Frame(60), HZ).unwrap();
    let l = loading(&p, &trail, [40.0, 16.0, 16.0], [0.0; 3], 60);
    assert!(had.iter().zip(before).filter(|(_, b)| *b).all(|(c, _)| l.keeps(c)), "one step on, and it is dropped");
}

/// (@engine-architect) Whoever sets out signs no small cells any more. Those that are here stay with the cell of 8 m around them, and so nothing is
/// missing where they stop. But not while somebody else has the cell of 32 m around them, nor once somebody else has been in them, and not further away. Whoever was only beside them
/// changes nothing: what came in from there was told to everybody. Red with
/// small ones kept by what is signed alone, and with the others left out of it.
#[test]
fn small_cells_stay_while_somebody_walks() {
    let (small, near, far) = ([16.5, 1.5, 16.5], [20.5, 1.5, 16.5], [80.5, 1.5, 16.5]);
    let is = |at: [f64; 3]| pos(at).cell(ORDINARY - 7).expect("a cell of 25 cm");
    let signed = |m: u8, at: [f64; 3], floor: i32| (who(m), Centres::of(pos(at), floor).expect("a place"));
    // Somebody else: nobody; one far off; one who only runs past 60 m from there, without small cells of their own; and one who stood 4 m from there and
    // went far off again.
    let (off, past) = ([4000.0, 1.5, 16.5], [80.5, 1.5, 16.5]);
    let cases = [
        (vec![], [true, true, false]),
        (vec![(90, signed(2, off, ORDINARY - 8))], [true, true, false]),
        (vec![(90, signed(2, past, ORDINARY - 2))], [false; 3]),
        (vec![(90, signed(2, near, ORDINARY - 8)), (1800, signed(2, off, ORDINARY - 8))], [true, false, false]),
    ];
    for (n, (others, keeps)) in cases.into_iter().enumerate() {
        let mut p = Presences::default();
        let mut trail = Trail::new(HZ, Frame(0), Presences::default());
        p.set_reach(Reach::Cells(1), [], Frame(0));
        trail.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
        let mine = [(0, signed(1, small, ORDINARY - 8)), (60, signed(1, small, ORDINARY - 2))];
        for (seq, (f, (who, centres))) in (1..).zip(mine.into_iter().chain(others)) {
            p.sign(who, centres.clone(), f == 1800, Frame(f), HZ).expect("signed");
            trail.add(Frame(f), seq, Event::Signed { who, centres, jumps: f == 1800 });
        }
        let l = loading(&p, &trail, small, [0.0, 0.0, 5.0], 2400);
        assert!(!l.wants(&is(small)), "nothing small is asked for on the way");
        assert_eq!([small, near, far].map(|at| l.keeps(&is(at))), keeps, "case {n}");
    }
}

/// The ground first, then what moves, then large before small; what is out of reach is left out.
#[test]
fn the_ground_comes_first() {
    let mut p = start();
    p.sign(who(1), Centres::of(pos([16.0; 3]), ORDINARY - 3).unwrap(), false, Frame(0), HZ).unwrap();
    let trail = Trail::new(HZ, Frame(0), start());
    let l = loading(&p, &trail, [16.0; 3], [0.0; 3], 9);
    let still = |level, c| Lack { cube: cell(level, c), moves: false };
    let ground = still(ORDINARY, [0, 0, 0]);
    let pebble = still(ORDINARY - 3, [4, 4, 5]);
    let moving = Lack { cube: cell(ORDINARY, [2, 0, 0]), moves: true };
    let house = still(ORDINARY + 3, [1, 0, 0]);
    let crate_ = still(ORDINARY, [2, 1, 0]);
    let small = still(ORDINARY - 1, [4, 1, 1]);
    let away = still(ORDINARY, [9, 0, 0]);
    let speck = still(ORDINARY - 4, [8, 8, 8]);
    let some = [small, away, crate_, house, moving, speck, pebble, ground];
    assert_eq!(l.first(some), [ground, pebble, moving, house, crate_, small]);
    let turned: Vec<Lack> = some.into_iter().rev().collect();
    assert_eq!(l.first(turned), [ground, pebble, moving, house, crate_, small]);
}

/// The one who has been there longest is asked first; where nobody is, the last who was, and whoever was next door since. What
/// a far ship runs into is loaded only where nobody is. Red with the last one taken from everybody: the player is there without
/// having it, and so is the last themselves.
#[test]
fn whoever_had_it_last_is_asked() {
    let c = cell(ORDINARY, [0; 3]);
    let mut trail = Trail::new(HZ, Frame(0), start());
    let mut sign = |n: u8, f: u64, x: f64, jumps: bool| {
        let e = Event::Signed { who: who(n), centres: centres([x, 16.0, 16.0]), jumps };
        trail.add(Frame(f), f, e);
    };
    sign(2, 10, 16.0, false);
    sign(3, 20, 16.0, false);
    sign(3, 100, 16.0 + 32.0 * 3.0, true);
    sign(4, 5, 16.0 + 32.0 * 40.0, false);
    // Who asks: they sign cells down to 8 m. Whoever signs only larger ones doesn't ask for those of 8 m either.
    trail.add(
        Frame(300),
        300,
        Event::Signed { who: who(1), centres: Centres::of(pos([16.0; 3]), SMALL).unwrap(), jumps: false },
    );
    let now = trail.at(Frame(300));
    let whom = loading(&now, &trail, [16.0; 3], [0.0; 3], 300).whom(&c);
    assert_eq!(whom, Whom { state: vec![who(2)], told: vec![who(2), who(3)] });
    trail.add(Frame(200), 200, Event::Signed { who: who(2), centres: centres([-3_000.0, 16.0, 16.0]), jumps: true });
    let now = trail.at(Frame(300));
    let l = loading(&now, &trail, [16.0; 3], [0.0; 3], 300);
    assert_eq!(l.whom(&c), Whom { state: vec![who(2)], told: vec![who(2), who(3)] });
    assert_eq!(l.whom(&cell(ORDINARY, [900, 0, 0])), Whom::default(), "nobody was ever there");
    let later = Loading { frame: Frame(400), ..l };
    assert_eq!(later.whom(&c), l.whom(&c), "there for a while and still without it");
    let ship =
        [(pos([5_000.0, 0.0, 0.0]), pos([5_100.0, 20.0, 30.0])), (pos([1_290.0, 0.0, 0.0]), pos([1_300.0, 9.0, 9.0]))];
    let l = Loading { far: &ship, ..l };
    assert!(l.wants(&cell(ORDINARY, [157, 0, 0])) && l.keeps(&cell(ORDINARY, [157, 0, 0])));
    assert!(!l.wants(&cell(ORDINARY, [40, 0, 0])), "somebody is there and tells of it");
    // Nothing small in nobody's ring: nobody gives that, and nothing stands in for it.
    let of = |level: i32| pos([5_000.5, 0.5, 0.5]).cell(level).expect("a cell");
    assert!(l.wants(&of(SMALL)) && !l.wants(&of(SMALL - 1)) && !l.keeps(&of(SMALL - 1)));
    let linked = [(cell(ORDINARY, [40, 0, 0]), true), (cell(ORDINARY, [50, 0, 0]), false)];
    let l = Loading { alone: &linked, ..l };
    assert!(
        linked.iter().all(|(c, _)| l.wants(c) && l.keeps(c)) && !l.wants(&cell(ORDINARY, [41, 0, 0])),
        "those alone"
    );
    // What a script waits for comes after the ground and before what is seen, and what it may ask for one day comes last.
    let all = [50, 2, 40, 0].map(|x| Lack { cube: cell(ORDINARY, [x, 0, 0]), moves: false });
    let order: Vec<i128> = l.first(all).iter().map(|l| l.cube.c[0]).collect();
    assert_eq!(order, [0, 40, 2, 50]);
}

/// A domain that was all there gets a range, and everybody signs where they are in the frame in which the trail begins: the time in which they were
/// everywhere has no frame in it. So nobody counts as gone from a place since before that. Red with whoever isn't in the trail taken
/// for never there: what they had changed since the last save would go from memory.
#[test]
fn before_the_trail_begins_nothing_is_known_of_anybody() {
    let everywhere = || {
        let mut p = Presences::of_everything([who(1), who(2)]);
        p.set_reach(Reach::Cells(1), [who(1), who(2)], Frame(100));
        p
    };
    for signed in [100, 104] {
        let mut trail = Trail::new(HZ, Frame(100), everywhere());
        for n in [1, 2] {
            let e = Event::Signed { who: who(n), centres: centres([16.0; 3]), jumps: true };
            trail.add(Frame(signed), 1, e);
        }
        let far = cell(ORDINARY, [50, 0, 0]);
        let from = |f: u64| trail.had_by_nobody_since(&far, Frame(f));
        assert_eq!([from(60), from(99), from(signed), from(200)], [false, false, true, true], "signed at {signed}");
        assert!(!trail.had_by_nobody_since(&cell(ORDINARY, [0; 3]), Frame(200)), "they are there");
    }
}

/// Each cell up to eight around has a number of its own, on every level from the smallest up, whatever the range is. The one
/// somebody is in takes one byte, those up to three around two.
#[test]
fn every_cell_around_has_a_number_and_near_ones_a_small_one() {
    let c = centres([100.0, -40.0, 7.0]);
    let mut seen = std::collections::BTreeSet::new();
    for level in [c.floor(), c.floor() + 1, c.floor() + 31] {
        let mid = c.at(level).expect("a level there is").c;
        for (x, y, z) in (-8..=8).flat_map(|x| (-8..=8).flat_map(move |y| (-8..=8).map(move |z| (x, y, z)))) {
            let cell = CellKey { level, c: [mid[0] + x, mid[1] + y, mid[2] + z] };
            let n = c.number(&cell).expect("near enough");
            assert_eq!(c.numbered(n), Some(cell));
            assert!(seen.insert(n), "{cell:?}");
            let far = x.abs().max(y.abs()).max(z.abs());
            assert!((far > 0 || n < 1 << 7) && (far > 3 || n < 1 << 14), "{far}: {n}");
        }
        assert_eq!(c.number(&CellKey { level, c: [mid[0] + 9, mid[1], mid[2]] }), None);
    }
    let mid = |level: i32| CellKey { level, c: [0; 3] };
    assert_eq!([c.number(&mid(c.floor() - 1)), c.number(&mid(c.floor() + 32))], [None; 2]);
    assert_eq!(c.numbered(u32::MAX), None);
}

/// How many cells an angle takes, on both sides of each border, and by the rule itself: whatever is as wide as that at the most distance, and a little past it by how somebody signs where they are, lies
/// in the range. The angle that is given for a number of cells is the smallest one for it. Red with a cell too few, and with the margin left out.
#[test]
fn an_angle_takes_so_many_cells() {
    let all = [(15_000, 1), (2_000, 2), (1_000, 4), (500, 8), (458, 8)];
    for (angle, cells) in all {
        assert_eq!(Reach::of_angle(angle), Reach::Cells(cells), "{angle}");
    }
    assert!([457, 250, 100, 1, 0].iter().all(|a| Reach::of_angle(*a) == Reach::All));
    for angle in 458..=Reach::MOST_ANGLE {
        let Reach::Cells(n) = Reach::of_angle(angle) else { panic!("{angle}") };
        // Its width, 2 m for the least size that counts, by the angle in radians.
        let far = 2.0 / (f64::from(angle) / 1_000.0).to_radians();
        assert!(f64::from(n) * 32.0 >= far + 32.0 * MARGIN + 1.7, "{angle}: {n}");
        assert!(f64::from(n - 1) * 32.0 < far + 32.0 * MARGIN + 1.8, "{angle}: {n} is one too many");
    }
    for n in 1..=Reach::MOST {
        let angle = Reach::angle_of(n);
        assert_eq!([angle, angle - 1].map(|a| Reach::of_angle(a) == Reach::Cells(n)), [true, false], "{n}");
    }
}

/// An angle that somebody chose themselves is in their row as they signed it last, and comes back from it; whoever leaves has none. Red with it left out of the row.
#[test]
fn an_angle_of_ones_own_is_kept() {
    let mut p = Presences::default();
    p.set_reach(Reach::NEAR, [], Frame(0));
    p.choose(who(1), Some(500));
    assert_eq!(p.angle(&who(1)), None, "nobody is there yet");
    for n in [1, 2] {
        p.sign(who(n), Centres::of(Pos::ORIGIN, ORDINARY).expect("a place"), false, Frame(1), 60).expect("there");
    }
    let without = p.entries();
    for angle in [Some(500), Some(0), None, Some(15_000)] {
        p.choose(who(1), angle);
        assert_eq!((p.angle(&who(1)), p.angle(&who(2))), (angle, None));
        let rows = p.entries();
        assert_eq!(rows == without, angle.is_none());
        let rows: Vec<(&[u8], &[u8])> = rows.iter().map(|(k, v)| (&k[..], &v[..])).collect();
        assert_eq!(Presences::from_entries(&rows).as_ref(), Some(&p), "{angle:?}");
    }
    p.leave(&who(1));
    assert_eq!(p.angle(&who(1)), None);
}
