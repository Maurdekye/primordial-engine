use super::*;
use pe_core::coords::Offset;

/// Players by the cell they are in on every level, and `n` more on each side.
struct Around {
    n: i128,
    at: Vec<Pos>,
}

impl Around {
    fn range(&self, p: usize, level: i32) -> Cells {
        let c = self.at[p].cell(level).expect("a level there is").c;
        Cells { level, lo: c.map(|x| x - self.n), hi: c.map(|x| x + self.n) }
    }

    fn those(&self, f: impl Fn(usize) -> bool) -> Players {
        (0..self.at.len()).filter(|&p| f(p)).collect()
    }
}

impl Present for Around {
    fn everywhere(&self) -> bool {
        false
    }
    fn everybody(&self) -> Players {
        self.those(|_| true)
    }
    fn in_cell(&self, cell: &CellKey) -> Players {
        self.those(|p| self.range(p, cell.level).has(cell))
    }
    fn in_cells(&self, cells: &Cells) -> Players {
        self.those(|p| self.range(p, cells.level).meets(cells))
    }
    fn since(&self, _: usize, _: &CellKey) -> Option<Frame> {
        None
    }
    fn key(&self, place: usize) -> Option<MemberKey> {
        Some(MemberKey([place as u8; 32]))
    }
}

fn at(x: f64, y: f64, z: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range")
}

/// A crate's level: cells of 32 m.
const SMALL: i32 = -5;
/// A ship's: 1,024 m.
const LARGE: i32 = 0;

/// Something at `p` on `level`, which may get `far` metres in every direction within two frames.
fn thing(level: i32, p: [f64; 3], far: f64) -> Bunch {
    let mut b = Bunch::default();
    let [x, y, z] = p;
    let cell = at(x, y, z).cell(level).expect("a level there is");
    b.add(cell, at(x - far, y - far, z - far), at(x + far, y + far, z + far));
    b
}

fn both(a: &Bunch, b: &Bunch) -> Bunch {
    let mut out = a.clone();
    out.join(b);
    out
}

fn ps(places: &[usize]) -> Players {
    places.iter().copied().collect()
}

#[test]
fn cells_around_a_box_are_those_it_meets_on_that_level() {
    let c = Cells::around(SMALL, at(-1.0, 0.0, 31.0), at(1.0, 0.5, 33.0)).unwrap();
    assert_eq!((c.lo, c.hi), ([-1, 0, 0], [0, 0, 1]));
    assert!(c.has(&at(-0.5, 0.2, 32.5).cell(SMALL).unwrap()) && !c.has(&at(-0.5, 0.2, 32.5).cell(LARGE).unwrap()));
    assert!(!c.meets(&Cells { level: LARGE, ..c }), "another level's cells are others");
    assert!(c.meets(&Cells { lo: [0, 0, 1], hi: [5, 5, 5], ..c }) && !c.meets(&Cells { lo: [1, 0, 0], ..c }));
    assert_eq!(Cells::around(pe_core::coords::MAX_LEVEL + 1, at(0.0, 0.0, 0.0), at(1.0, 1.0, 1.0)), None);
}

/// A ball rolls from the left, where player 0 is, to player 1. Player 1's cells begin at x = 128, so within 13 m of them they
/// are told, once, and not again as it comes in. Player 0 has it all along; player 2, far away, hears nothing.
/// Red without the strip: they'd be told only once it is in their cells, and see it appear out of nothing.
#[test]
fn a_ball_that_rolls_near_is_told_once_before_it_is_in_range() {
    let by = Around { n: 2, at: vec![at(100.0, 1.0, 1.0), at(200.0, 1.0, 1.0), at(2_000.0, 1.0, 1.0)] };
    let mut heard = Vec::new();
    for x in 60..=170 {
        let (was, now) =
            (thing(SMALL, [f64::from(x - 1), 1.0, 1.0], 13.0), thing(SMALL, [f64::from(x), 1.0, 1.0], 13.0));
        let t = told([&by; 2], [From::Bunch(&was)], &now, false);
        if !t.is_empty() {
            heard.push((x, t));
        }
    }
    assert_eq!(heard, [(115, ps(&[1]))]);
}

/// Player 1 is 500 m off and has only the ship, which is large. What the ship may meet in the next step is needed by them too,
/// whichever of the two moves, and a chain counts: a stone falls onto the crate that stands on the ship. Player 0 stands there.
/// Red with only a member's own cell asked: player 1's ship sails on as if nothing had hit it.
#[test]
fn whoever_has_only_the_ship_is_told_of_what_it_is_about_to_meet() {
    let by = Around { n: 2, at: vec![at(10.0, 1.0, 1.0), at(500.0, 1.0, 1.0)] };
    let ship = thing(LARGE, [10.0, 0.0, 0.0], 1.0);
    let (crate_, stone) = (thing(SMALL, [12.0, 3.0, 0.0], 0.1), thing(SMALL, [12.0, 4.2, 0.0], 0.5));
    assert_eq!(ship.needed(&by), ps(&[0, 1]));
    assert_eq!(
        (crate_.needed(&by), stone.needed(&by)),
        (ps(&[0]), ps(&[0])),
        "a crate by itself is no business of theirs"
    );
    // The crate comes near the ship, or the ship near the crate: either way they are one bunch from here on.
    let loaded = both(&ship, &crate_);
    assert_eq!(told([&by; 2], [From::Bunch(&ship), From::Bunch(&crate_)], &loaded, false), ps(&[1]));
    assert_eq!(told([&by; 2], [From::Bunch(&loaded)], &loaded, false), Players::NONE);
    // Then the stone above the crate.
    let all = both(&loaded, &stone);
    assert_eq!(told([&by; 2], [From::Bunch(&loaded), From::Bunch(&stone)], &all, false), ps(&[1]));
}

/// A rock in the sea, fixed and small, ahead of the ship: whoever has only the ship is told of it as the ship comes near, once,
/// and whoever is present at the rock never. A resting ship doesn't ask.
/// Red without fixed things: their ship sails through the rock.
#[test]
fn a_fixed_thing_near_what_moves_is_told_to_whoever_needs_the_mover() {
    let by = Around { n: 2, at: vec![at(10.0, 1.0, 1.0), at(500.0, 1.0, 1.0)] };
    let ship = thing(LARGE, [10.0, 0.0, 0.0], 1.0);
    let cell = at(40.0, 0.0, 0.0).cell(SMALL).unwrap();
    assert_eq!(told([&by; 2], [From::Fixed { cell, by: None }], &ship, false), ps(&[1]));
    assert_eq!(
        told([&by; 2], [From::Fixed { cell, by: Some(&ship) }], &ship, false),
        Players::NONE,
        "near it a frame ago already"
    );
}

/// Player 1 walks up to a heap that slides: what comes into their range because they moved comes with its cells. What an action
/// put there, they work out from the action.
#[test]
fn what_one_walks_up_to_or_an_action_made_is_not_told() {
    let (was, now) = (thing(SMALL, [100.0, 1.0, 1.0], 13.0), thing(SMALL, [100.2, 1.0, 1.0], 13.0));
    let by = |x: f64| Around { n: 2, at: vec![at(100.0, 1.0, 1.0), at(x, 1.0, 1.0)] };
    assert_eq!(now.needed(&by(400.0)), ps(&[0]));
    assert_eq!(now.needed(&by(180.0)), ps(&[0, 1]));
    assert_eq!(told([&by(180.0); 2], [From::Bunch(&was)], &now, false), Players::NONE);
    assert_eq!(told([&by(180.0); 2], [From::Action], &now, false), Players::NONE);
    // Something a script made: whoever has the maker made it too, the other one is told.
    let far = thing(SMALL, [20.0, 1.0, 1.0], 13.0);
    assert_eq!(told([&by(180.0); 2], [From::Bunch(&far)], &now, false), ps(&[1]));
}

struct Everywhere;

impl Present for Everywhere {
    fn everywhere(&self) -> bool {
        true
    }
    fn everybody(&self) -> Players {
        ps(&[0, 1])
    }
    fn in_cell(&self, _: &CellKey) -> Players {
        panic!("nothing is looked up in a world without ranges")
    }
    fn in_cells(&self, _: &Cells) -> Players {
        panic!("nothing is looked up in a world without ranges")
    }
    fn since(&self, _: usize, _: &CellKey) -> Option<Frame> {
        None
    }
    fn key(&self, place: usize) -> Option<MemberKey> {
        Some(MemberKey([place as u8; 32]))
    }
}

#[test]
fn in_a_world_without_ranges_nothing_is_told_or_looked_up() {
    let b = thing(SMALL, [0.0; 3], 13.0);
    assert_eq!(told([&Everywhere; 2], [From::Bunch(&b)], &b, false), Players::NONE);
}

/// Three machines with a part each beside one with everything, in a toy world: things of two sizes on a line, which move, bump
/// into each other and into fixed ones, in chains. Each steps what it has and what it's told. Whatever a player needs, their
/// machine has exactly as the whole world has it, at every frame.
/// Red (`rule`): each thing by itself; what is about to be hit left out unless it moves too; fixed things left out.
#[test]
fn three_parts_with_what_they_are_told_are_the_whole_world() {
    let wrong = |rule: Rule| (0..60).map(|seed| toy(seed, rule)).fold((0, 0), |a, r| (a.0 + r.0, a.1 + r.1));
    let (bad, tells) = wrong(Rule::Right);
    assert_eq!(bad, 0, "a player's part isn't the whole world's");
    assert!(tells > 200, "too little happens at the borders: {tells}");
    for rule in [Rule::Alone, Rule::NoFixed, Rule::MoverOnly] {
        assert!(wrong(rule).0 > 0, "{rule:?} should go wrong");
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Rule {
    Right,
    /// Each thing by itself, whatever it is about to meet.
    Alone,
    /// Fixed things aren't told.
    NoFixed,
    /// What is about to be hit counts only if it moves itself.
    MoverOnly,
}

/// A thing on the line, in decimetres: its place, its way in one step, how far it reaches, whether it's large, whether it's
/// fixed, and something that every bump changes.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Toy {
    x: i64,
    v: i64,
    r: i64,
    large: bool,
    fixed: bool,
    val: u64,
}

type Toys = std::collections::BTreeMap<u32, Toy>;

const FASTEST: i64 = 20;

fn mix(a: u64, b: u64) -> u64 {
    let z = (a ^ b.rotate_left(23)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z ^ (z >> 29)
}

/// Whether two may touch in the coming step.
fn close(a: &Toy, b: &Toy) -> bool {
    (a.x - b.x).abs() <= a.r + b.r + a.v.abs() + b.v.abs() + 1
}

/// Those that may touch in the coming step, in chains, fixed ones in none; one that rests beside another that rests is left
/// alone unless something moves in the chain.
fn bunches(w: &Toys, rule: Rule) -> Vec<Vec<u32>> {
    let mut left: Vec<u32> = w.iter().filter(|(_, t)| !t.fixed).map(|(i, _)| *i).collect();
    let mut out = Vec::new();
    while let Some(first) = left.pop() {
        let (mut b, mut k) = (vec![first], 0);
        while k < b.len() && rule != Rule::Alone {
            let a = w[&b[k]];
            left.retain(|j| {
                let c = &w[j];
                let counts = rule != Rule::MoverOnly || (a.v != 0 && c.v != 0);
                let joins = counts && close(&a, c);
                if joins {
                    b.push(*j);
                }
                !joins
            });
            k += 1;
        }
        b.sort_unstable();
        out.push(b);
    }
    out
}

/// One step: whoever may touch something changes by all of it.
fn step(w: &Toys) -> Toys {
    let mut out = w.clone();
    for b in bunches(w, Rule::Right) {
        let near = |f: bool| w.iter().filter(move |(_, t)| t.fixed == f);
        let walls: Vec<u64> = near(true)
            .filter(|(_, f)| b.iter().any(|i| w[i].v != 0 && close(&w[i], f)))
            .map(|(i, f)| mix(u64::from(*i), f.x as u64))
            .collect();
        if b.iter().all(|i| w[i].v == 0) {
            continue;
        }
        let all = b.iter().fold(7, |h, i| mix(h, mix(w[i].val, w[i].x as u64)));
        let all = walls.iter().fold(all, |h, x| mix(h, *x));
        for i in &b {
            let t = out.get_mut(i).unwrap();
            if b.len() > 1 || !walls.is_empty() {
                t.val = mix(t.val, all);
                t.v = (t.val % 5) as i64 * if t.large { 2 } else { FASTEST / 4 } * if t.val & 64 == 0 { 1 } else { -1 };
            }
            t.x += t.v;
        }
    }
    out
}

fn pos_of(x: i64) -> Pos {
    at(x as f64 / 10.0, 0.0, 0.0)
}

fn level(t: &Toy) -> i32 {
    if t.large { LARGE - 1 } else { SMALL }
}

fn bunch_of(w: &Toys, ids: &[u32]) -> Bunch {
    let mut out = Bunch::default();
    for t in ids.iter().filter_map(|i| w.get(i)) {
        let far = t.r + 2 * FASTEST + 1;
        out.add(pos_of(t.x).cell(level(t)).unwrap(), pos_of(t.x - far), pos_of(t.x + far));
    }
    out
}

/// What fixed things are near something in `ids` that moves.
fn beside(w: &Toys, ids: &[u32]) -> Vec<u32> {
    let near = |f: &Toy| ids.iter().filter_map(|i| w.get(i)).any(|t| t.v != 0 && close(t, f));
    w.iter().filter(|(_, f)| f.fixed && near(f)).map(|(i, _)| *i).collect()
}

/// The players don't walk, so what they start with is what they need at the start. Gives how often a part was wrong, and how
/// often somebody was told something.
fn toy(seed: u64, rule: Rule) -> (u32, u32) {
    let mut r = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut n = |k: u64| {
        r = r.wrapping_add(0x9E37_79B9_7F4A_7C15);
        mix(r, r >> 7) % k
    };
    const WIDE: u64 = 12_000;
    let mut whole: Toys = (0..70)
        .map(|i| {
            let (large, fixed) = (i % 9 == 0, i % 5 == 4);
            let v = if fixed { 0 } else { (n(5) as i64 - 2) * FASTEST / 4 };
            (i, Toy { x: n(WIDE) as i64, v, r: if large { 60 } else { 4 }, large, fixed, val: n(u64::MAX) })
        })
        .collect();
    let by = Around { n: 1, at: (0..3).map(|_| pos_of(n(WIDE) as i64)).collect() };
    // Of everything at one frame: who needs it, by its bunch, or for a fixed one by its cell and what moves near it.
    let needs = |w: &Toys| -> std::collections::BTreeMap<u32, Players> {
        let mut out: std::collections::BTreeMap<u32, Players> = w
            .iter()
            .filter(|(_, t)| t.fixed)
            .map(|(i, t)| (*i, by.in_cell(&pos_of(t.x).cell(level(t)).unwrap())))
            .collect();
        for ids in bunches(w, rule) {
            let who = bunch_of(w, &ids).needed(&by);
            out.extend(ids.iter().map(|i| (*i, who)));
            if rule != Rule::NoFixed {
                beside(w, &ids).into_iter().for_each(|f| *out.get_mut(&f).unwrap() |= who);
            }
        }
        out
    };
    let mut parts: Vec<Toys> = {
        let who = needs(&whole);
        (0..3).map(|p| whole.iter().filter(|(i, _)| who[i].has(p)).map(|(i, t)| (*i, *t)).collect()).collect()
    };
    let (mut wrong, mut tells) = (0, 0);
    for _ in 0..200 {
        let before = whole.clone();
        whole = step(&before);
        // Whoever computed a thing rightly tells it: here the whole world stands for them, as somebody always has it.
        let mut told_now: Vec<(u32, Players)> = Vec::new();
        let was: Vec<(Vec<u32>, Bunch, Vec<u32>)> = bunches(&before, rule)
            .into_iter()
            .map(|ids| {
                let (b, f) = (bunch_of(&before, &ids), beside(&before, &ids));
                (ids, b, f)
            })
            .collect();
        for ids in bunches(&whole, rule) {
            let now = bunch_of(&whole, &ids);
            for i in &ids {
                let from = was.iter().find(|w| w.0.contains(i)).unwrap();
                told_now.push((*i, told([&by; 2], [From::Bunch(&from.1)], &now, false)));
            }
            for f in beside(&whole, &ids).into_iter().filter(|_| rule != Rule::NoFixed) {
                let cell = pos_of(whole[&f].x).cell(level(&whole[&f])).unwrap();
                let mut lack = Players::ALL;
                let near: Vec<&Bunch> = was.iter().filter(|w| w.2.contains(&f)).map(|w| &w.1).collect();
                for b in near.iter().map(|b| Some(*b)).chain([None]) {
                    lack = lack & told([&by; 2], [From::Fixed { cell, by: b }], &now, false);
                }
                told_now.push((f, lack));
            }
        }
        let who = needs(&whole);
        for (p, part) in parts.iter_mut().enumerate() {
            *part = step(part);
            for (i, _) in told_now.iter().filter(|(_, t)| t.has(p)) {
                part.insert(*i, whole[i]);
                tells += 1;
            }
            part.retain(|i, _| who[i].has(p));
            let right = whole.iter().filter(|(i, _)| who[i].has(p));
            wrong += u32::from(!right.eq(part.iter()));
        }
        if wrong > 0 {
            break;
        }
    }
    (wrong, tells)
}

/// Everybody holds the whole domain, so where nobody is, everybody is told, however far away they are: once as a ball comes there, once as it stands, and
/// again as something takes it along there and as that is over. Nobody but whoever is near is told in between. Whoever comes near while it runs is told, for they have it as
/// it was. Red if only those who have the place beside their range are told, and if what runs there counts as had.
#[test]
fn everybody_is_told_what_comes_where_nobody_is() {
    use crate::presence::{Centres, Reach};
    let keys = [1u8, 2, 3].map(|k| MemberKey([k; 32]));
    let mut now = Presences::default();
    now.set_reach(Reach::Cells(1), [], Frame(0));
    let mut roll = Roll::default();
    let signs = |now: &mut Presences, who: usize, x: f64, f: u64| {
        let centres = Centres::of(at(x, 1.0, 1.0), SMALL).expect("a level there is");
        now.sign(keys[who], centres, true, Frame(f), 60).expect("in reach");
    };
    // The first one's cells end at 64 m. The other two are far away, by themselves.
    [16.0, 1_000.0, 5_000.0].into_iter().enumerate().for_each(|(who, x)| signs(&mut now, who, x, 5));
    assert!(roll.take_in(&now));
    let by = Signed { now: &now, roll: &roll, since: None, whole: false };
    let ball = |x: f64| thing(SMALL, [x, 1.0, 1.0], 13.0);
    let (inside, out, on) = (ball(63.0), ball(65.0), ball(65.5));
    let (none, far) = (Players::NONE, ps(&[1, 2]));
    assert_eq!((inside.needed(&by), out.needed(&by), out.near(&by)), (ps(&[0]), ps(&[0, 1, 2]), ps(&[0])));
    // It rolls out, and it stands at once, or it goes on together with what is still inside.
    assert_eq!(told([&by; 2], [From::Ran(&inside, none)], &out, false), far);
    assert_eq!(told([&by; 2], [From::Ran(&inside, none)], &out, true), far);
    assert_eq!(told([&by; 2], [From::Ran(&out, none)], &on, true), none, "they know that it runs");
    assert_eq!(told([&by; 2], [From::Ran(&on, none)], &on, false), far, "it stands");
    assert_eq!(told([&by; 2], [From::Kept(&on, none)], &on, false), none);
    // Something hits it.
    assert_eq!(told([&by; 2], [From::Kept(&on, none), From::Ran(&inside, none)], &on, true), far);
    // The third one jumps there while it runs, and while it stands.
    let mut then = now.clone();
    signs(&mut then, 2, 130.0, 200);
    let by = Signed { now: &then, roll: &roll, since: None, whole: false };
    let near = ball(90.0);
    assert!(near.near(&by).has(2) && !near.near(&by).has(1));
    let long = Signed { since: Some(Frame(100)), ..by };
    let hears = |was| told([&by, &long], [was], &near, true);
    assert!(hears(From::Ran(&near, none)).has(2), "what ran there without them");
    // Since when somebody has been anywhere counts, not since when they have been there.
    assert_eq!(
        (
            then.range(&keys[2]).map(crate::presence::Range::told_since),
            by.in_gap(&at(300.0, 1.0, 1.0).cell(SMALL).unwrap())
        ),
        (Some(Frame(5)), ps(&[0, 1, 2]))
    );
}

/// By what players signed: who is in range of a cell, on every level, and since when; whose state goes over the line; and each
/// keeps their place in the roll when somebody else goes.
#[test]
fn the_signed_presences_answer_by_a_roll_that_keeps_its_places() {
    use crate::presence::{Centres, Reach};
    let keys = [3u8, 1, 2].map(|k| MemberKey([k; 32]));
    let mut now = Presences::default();
    now.set_reach(Reach::Cells(2), [], Frame(0));
    let signs = |now: &mut Presences, who: usize, x: f64, f: u64| {
        let centres = Centres::of(at(x, 1.0, 1.0), SMALL).expect("a level there is");
        now.sign(keys[who], centres, false, Frame(f), 60).expect("in reach");
    };
    let mut roll = Roll::default();
    signs(&mut now, 0, 16.0, 5);
    assert!(roll.take_in(&now));
    signs(&mut now, 1, 80.0, 9);
    signs(&mut now, 2, 500.0, 9);
    assert!(roll.take_in(&now));
    let p = keys.map(|k| roll.place(&k).expect("on it"));
    assert_eq!(p[0], 0, "whoever was there first keeps their place, though their key isn't the lowest");
    let by = Signed { now: &now, roll: &roll, since: None, whole: false };
    let cell = at(40.0, 1.0, 1.0).cell(SMALL).unwrap();
    assert_eq!(by.in_cell(&cell), ps(&[p[0], p[1]]));
    assert_eq!(by.in_cell(&at(40.0, 1.0, 1.0).cell(LARGE).unwrap()), ps(&p));
    let near = |x: f64, y: f64| Cells::around(SMALL, at(x, 1.0, 1.0), at(y, 1.0, 1.0)).unwrap();
    assert_eq!((by.in_cells(&near(170.0, 440.0)), by.in_cells(&near(170.0, 400.0))), (ps(&[p[2]]), Players::NONE));
    assert_eq!(speaker(&by, ps(&p), &cell), Some(p[0]), "the longest there");
    assert_eq!(speaker(&by, ps(&[p[1], p[2]]), &at(500.0, 1.0, 1.0).cell(SMALL).unwrap()), Some(p[2]), "there at all");
    assert_eq!(speaker(&by, Players::NONE, &cell), None);
    // By what they have had for long enough: the second one came at frame 9, the first one's further cells later still.
    let since = |f: u64| Signed { now: &now, roll: &roll, since: Some(Frame(f)), whole: false };
    assert_eq!((since(8).in_cell(&cell), since(9).in_cell(&cell)), (ps(&[p[0]]), ps(&[p[0], p[1]])));
    assert_eq!(
        (since(8).in_cells(&near(20.0, 40.0)), since(4).in_cells(&near(20.0, 40.0))),
        (ps(&[p[0]]), Players::NONE)
    );
    let mut on = now.clone();
    signs(&mut on, 0, 48.0, 20);
    let old = Signed { now: &on, roll: &roll, since: Some(Frame(8)), whole: false };
    let (further, all) = (near(100.0, 110.0), near(90.0, 110.0));
    let new = Signed { since: None, ..old };
    assert!(new.in_cells(&further).has(p[0]) && !old.in_cells(&further).has(p[0]), "it just came into range");
    assert!(old.in_cells(&all).has(p[0]), "one of these they had before");
    // A ball in that further cell: whoever has it long enough isn't told, the one it is new to is.
    let ball = thing(SMALL, [104.0, 1.0, 1.0], 1.0);
    assert!(told([&new, &old], [From::Bunch(&ball)], &ball, false).has(p[0]));
    assert!(!told([&new, &new], [From::Bunch(&ball)], &ball, false).has(p[0]));
    assert!(!told([&new, &old], [From::Kept(&ball, ps(&[p[0]]))], &ball, false).has(p[0]), "only once");
    // Whoever is linked to a cell elsewhere has it too, that one alone, and from then on.
    let mut linked = now.clone();
    linked.link(keys[2], &[cell], Frame(30), 60).expect("in reach");
    let by = Signed { now: &linked, roll: &roll, since: None, whole: false };
    assert_eq!((by.in_cell(&cell), by.in_cells(&near(39.0, 41.0))), (ps(&p), ps(&p)));
    assert!(!by.in_cell(&at(-40.0, 1.0, 1.0).cell(SMALL).unwrap()).has(p[2]));
    let old = Signed { since: Some(Frame(29)), ..by };
    assert!(!old.in_cell(&cell).has(p[2]) && !old.in_cells(&near(39.0, 41.0)).has(p[2]));
    assert_eq!(by.since(p[2], &cell), Some(Frame(30)));
    let ball = thing(SMALL, [40.0, 1.0, 1.0], 1.0);
    assert!(ball.needed(&by).has(p[2]) && !ball.needed(&Signed { now: &now, ..by }).has(p[2]));
    now.leave(&keys[0]);
    assert!(roll.take_in(&now));
    let by = Signed { now: &now, roll: &roll, since: None, whole: false };
    assert_eq!(by.in_cell(&cell), ps(&[p[1]]));
    assert!(
        !by.everywhere()
            && Signed { now: &Presences::of_everything(keys), roll: &roll, since: None, whole: false }.everywhere()
    );
}

/// Somebody stands, walks, runs and stops, and signs as a machine does ([`Going`]). Whatever block of small cells they are said to have been beside for some time, they were beside
/// it at each frame since; and whoever walks up and down beside something is said to have been. Red with a whole cell less for what a centre may be behind
/// and how far a range goes, and with only the block's own level asked.
#[test]
fn whoever_has_been_beside_small_cells_was_so_all_the_while() {
    use crate::presence::{Centres, Going, Reach, SMALLEST};
    let me = MemberKey([1; 32]);
    let mut seed = 7u64;
    let mut rnd = move |n: u64| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) % n
    };
    let (mut yes, mut only_larger) = (0, 0);
    for n in [1, 2, 4] {
        let mut now = Presences::default();
        now.set_reach(Reach::Cells(n), [], Frame(0));
        let (mut x, mut v) = ([0.0f64; 3], [0.0f64; 3]);
        let mut last: Option<(Centres, Frame)> = None;
        let mut ranges: Vec<Range> = Vec::new();
        for f in 1..=2_400u64 {
            if f % 90 == 1 {
                let speed = [0.0, 0.2, 1.4, 1.4, 5.0][rnd(5) as usize];
                // Back towards where they began, so that they stay about there.
                v = std::array::from_fn(|a| -x[a].signum() * speed * (0.2 + rnd(8) as f64 / 10.0));
            }
            (0..3).for_each(|a| x[a] += v[a] / 60.0);
            let at = Pos::ORIGIN.checked_add(Offset(x)).expect("in range");
            let speed = v.iter().map(|v| v * v).sum::<f64>().sqrt();
            let going = Going { at, speed, scale: 1.0 };
            if let Some(c) = going.signs(last.as_ref().map(|(c, f)| (c, *f)), Frame(f), 60) {
                now.sign(me, c.clone(), true, Frame(f), 60).expect("signed");
                last = Some((c, Frame(f)));
            }
            let is = now.range(&me).expect("signed").clone();
            ranges.push(is.clone());
            for _ in 0..8 {
                let level = SMALLEST + rnd(7) as i32;
                let spot = |by: f64, m: [f64; 3]| Pos::ORIGIN.checked_add(Offset(m.map(|m| m + by))).expect("in range");
                let m: [f64; 3] = std::array::from_fn(|_| rnd(400) as f64 / 10.0 - 20.0);
                let half = 2.0 + rnd(12) as f64;
                let block = Cells::around(level, spot(-half, m), spot(half, m)).expect("a level there is");
                let by = 1 + rnd(f);
                if block.have_been_beside(&is, Frame(by)) {
                    yes += 1;
                    only_larger += u32::from(!is.since_by(level, block.lo, block.hi, Frame(by)));
                    let since = &ranges[by as usize - 1..];
                    assert!(since.iter().all(|r| block.are_beside(r)), "{n} cells, {f}, since {by}: {block:?}");
                }
            }
        }
    }
    assert!(yes > 2_000 && only_larger > 100, "{yes} {only_larger}");
}
