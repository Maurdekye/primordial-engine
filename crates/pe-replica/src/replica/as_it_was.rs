//! (Regions, step R) What this machine has only as it was. It keeps cells beyond its player's range as they were when they came,
//! and nobody tells it what happens there. So a script takes something in them for the truth only if nobody else has been there
//! since: else it counts as not here, until the cell comes anew ([`pe_world::stage_part::Others`]).
//!
//! It goes by what everybody signed, as of the step that runs. So it goes back with the state, and it is what others go by who
//! say what a script did that can't run here ([`super::runs`]).

use std::sync::Mutex;

use pe_core::coords::CellKey;
use pe_seams::presence::{Presences, Range};
use pe_seams::who_needs::Roll;
use pe_world::here::{CellState, Here};

use super::telling::Near;
use super::*;

/// How long a stay is kept after its end, in frames: longer than what lies behind a player does at any rate. A copy from before that
/// is old.
const KEPT: u64 = 60 * 60 * 10;

/// The most cells one search is asked about.
const MOST: i128 = 4_096;

/// Up to so many cells of one level are looked at at once. Of more it is asked first whether anybody else was ever near them.
const FEW: i128 = 64;

/// Somebody was in this range from the step of `from` on, up to that of `to`.
#[derive(Clone, Debug)]
struct Stay {
    who: MemberKey,
    range: Range,
    from: Frame,
    to: Option<Frame>,
}

/// Who was where, up to some frame.
#[derive(Clone, Debug, Default)]
pub(super) struct Stays {
    all: Vec<Stay>,
    /// Those that ended before are forgotten.
    known_from: Frame,
}

impl Stays {
    /// At the start of `at` they are as `now` says. Whatever was noted of `at` and later is void.
    pub(super) fn follow(&mut self, now: &Presences, at: Frame) {
        self.all.retain(|s| s.from < at);
        for s in &mut self.all {
            if s.to.is_none_or(|to| to >= at) {
                s.to = (now.range(&s.who) != Some(&s.range)).then_some(at);
            }
        }
        for (who, range) in now.ranges() {
            if !self.all.iter().any(|s| s.to.is_none() && s.who == *who) {
                self.all.push(Stay { who: *who, range: range.clone(), from: at, to: None });
            }
        }
        let old = Frame(at.0.saturating_sub(KEPT));
        let known_from = &mut self.known_from;
        self.all.retain(|s| match s.to {
            Some(to) if to < old => {
                *known_from = to.max(*known_from);
                false
            }
            _ => true,
        });
    }

    /// Whether `now` says anything else than what was last noted.
    pub(super) fn is_new(&self, now: &Presences) -> bool {
        let on = self.all.iter().filter(|s| s.to.is_none());
        let same = |s: &Stay| now.range(&s.who) == Some(&s.range);
        on.clone().count() != now.ranges().count() || !on.clone().all(same)
    }

    /// Whether somebody else than `me` may have changed something in `cell` in the steps from `since` on up to before `until`: they were
    /// in it or next door.
    fn came(&self, cell: &CellKey, me: &MemberKey, (since, until): (Frame, Frame)) -> bool {
        if since >= until {
            return false;
        }
        let there = |r: &Range| {
            r.is_everywhere()
                || r.span(cell.level)
                    .is_some_and(|(lo, hi)| (0..3).all(|a| (lo[a] - 1..=hi[a] + 1).contains(&cell.c[a])))
        };
        since < self.known_from
            || self
                .all
                .iter()
                .any(|s| s.who != *me && s.from < until && s.to.is_none_or(|to| to > since) && there(&s.range))
    }

    /// Whether somebody else than `me` was near these cells at any time.
    fn ever(&self, level: i32, lo: &CellKey, hi: &CellKey, me: &MemberKey) -> bool {
        let there = |r: &Range| {
            r.is_everywhere()
                || r.span(level).is_some_and(|(a, b)| (0..3).all(|i| a[i] - 1 <= hi.c[i] && lo.c[i] <= b[i] + 1))
        };
        self.known_from > Frame(0) || self.all.iter().any(|s| s.who != *me && there(&s.range))
    }
}

/// For the scripts of the step of `f`.
pub(super) struct AsItWas {
    pub(super) near: Near,
    pub(super) roll: Roll,
    /// This machine's player.
    pub(super) me: (MemberKey, usize),
    pub(super) here: Here,
    pub(super) f: Frame,
    /// Which cells are old, of those asked about in this step: many scripts search the same ones, and each has to be held against all
    /// stays of the last minutes.
    old: Mutex<BTreeMap<CellKey, bool>>,
}

impl AsItWas {
    pub(super) fn new(near: Near, roll: Roll, me: (MemberKey, usize), here: Here, f: Frame) -> AsItWas {
        AsItWas { near, roll, me, here, f, old: Mutex::default() }
    }

    /// Whether the copy of `cell`, if one is here, is from before somebody else was there and this machine wasn't told.
    fn is_old(&self, cell: &CellKey) -> bool {
        let mut old = self.old.lock().unwrap_or_else(|e| e.into_inner());
        *old.entry(*cell).or_insert_with(|| self.find_old(cell))
    }

    fn find_old(&self, cell: &CellKey) -> bool {
        let Some(known) = self.here.known(cell) else { return false };
        let (CellState::Whole { since } | CellState::Started { since }) = known.state else { return false };
        let present = &self.near.present;
        let told_from = present.present(&self.me.0, cell).into_iter().chain(present.linked(&self.me.0, cell)).min();
        self.near.stays.came(cell, &self.me.0, (since, told_from.unwrap_or(self.f).min(self.f)))
    }

    /// Whether this machine is told what becomes of `id`, or works it out.
    fn is_followed(&self, id: ObjectId) -> bool {
        self.near.needs(id, &self.roll, None).is_none_or(|who| who.has(self.me.1))
    }
}

impl pe_world::stage_part::Others for AsItWas {
    fn thing(&self, id: ObjectId) -> bool {
        let Some(who) = self.near.needs(id, &self.roll, None) else { return false };
        let Some(cell) = self.near.places.cell(id) else { return false };
        match who.has(self.me.1) {
            // What only comes near is told with its state.
            true => self.near.present.has(&self.me.0, &cell) && self.is_old(&cell),
            false => !who.is_empty() || self.is_old(&cell),
        }
    }

    fn runs_elsewhere(&self, id: ObjectId) -> bool {
        !self.is_followed(id) && self.thing(id)
    }

    fn around(&self, centre: Pos, radius: f32) -> bool {
        let Some(from) = self.here.all_from() else { return false };
        let to = |d: f64| centre.checked_add(Offset([d; 3])).unwrap_or(centre);
        let (lo, hi) = (to(-f64::from(radius)), to(f64::from(radius)));
        let floor = self.near.present.range(&self.me.0).map_or(from, Range::floor);
        (floor..from).any(|level| {
            let (Some(a), Some(b)) = (lo.cell(level), hi.cell(level)) else { return false };
            let many: i128 = (0..3).map(|i| b.c[i] - a.c[i] + 1).product();
            if many > FEW && !self.near.stays.ever(level, &a, &b, &self.me.0) {
                return false;
            }
            if many > MOST {
                return true;
            }
            let on = |i: usize| a.c[i]..=b.c[i];
            on(0)
                .flat_map(|x| on(1).flat_map(move |y| on(2).map(move |z| [x, y, z])))
                .any(|c| self.is_old(&CellKey { level, c }))
        })
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::presence::{Centres, ORDINARY, Reach};

    use super::*;

    const ME: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);

    /// Somebody was in a cell and has left it: what is from before they left is old, what came after isn't. After going back to before
    /// they came nothing is. Red if only who is there now counts, and if what was noted of a later frame stays.
    #[test]
    fn whoever_was_there_since_counts_though_they_left() {
        let mut p = Presences::default();
        p.set_reach(Reach::Cells(1), [], Frame(0));
        let mut stays = Stays::default();
        let cell = |x| CellKey { level: ORDINARY, c: [x, 0, 0] };
        let mut stands = |p: &mut Presences, who, x: f64, f: u64| {
            let at = Pos::ORIGIN.checked_add(Offset([x * 32.0 + 16.0, 1.0, 1.0])).expect("in range");
            p.sign(who, Centres::of(at, ORDINARY).expect("a place"), true, Frame(f), 60).expect("signed");
            if stays.is_new(p) {
                stays.follow(p, Frame(f));
            }
            stays.clone()
        };
        stands(&mut p, ME, 0.0, 10);
        let before = stands(&mut p, B, 20.0, 300);
        let after = stands(&mut p, B, 90.0, 900);
        let old = |s: &Stays, x, since| s.came(&cell(x), &ME, (Frame(since), Frame(950)));
        assert!(old(&after, 20, 500) && old(&after, 21, 100) && old(&after, 22, 899), "there, in range, next door");
        assert!(!old(&after, 20, 900) && !old(&after, 23, 500) && !old(&after, 0, 100));
        assert!(
            after.came(&cell(20), &ME, (Frame(100), Frame(301)))
                && !after.came(&cell(20), &ME, (Frame(100), Frame(300)))
        );
        // Back to frame 250, when B hadn't come.
        let mut back = before;
        let mut then = Presences::default();
        then.set_reach(Reach::Cells(1), [], Frame(0));
        then.sign(ME, Centres::of(Pos::ORIGIN, ORDINARY).expect("a place"), true, Frame(10), 60).expect("signed");
        back.follow(&then, Frame(250));
        assert!(!old(&back, 20, 100));
    }

    /// Four others walk about for ten minutes, and scripts on `n` objects around this player search 5 m around themselves in every
    /// step: the time that takes for a step, in milliseconds. Every search gives what it gives when nothing is remembered.
    fn searches(n: u32, steps: u32) -> f64 {
        use pe_world::here::Known;
        let mut p = Presences::default();
        p.set_reach(Reach::Cells(1), [], Frame(0));
        let mut stays = Stays::default();
        let (mut at, end) = ([[0.0f64; 2]; 5], 60 * 600);
        for f in (0..end).step_by(60) {
            for (k, at) in at.iter_mut().enumerate() {
                let turn = f as f64 / 1_500.0 + k as f64 * 1.3;
                if k > 0 {
                    *at = [at[0] + 5.0 * turn.cos(), at[1] + 5.0 * turn.sin()];
                }
                let to = Offset([at[0] + 0.5, 1.0, at[1] + 0.5]);
                let centres = Centres::of(Pos::ORIGIN.checked_add(to).expect("in range"), ORDINARY).expect("a place");
                p.sign(MemberKey([k as u8 + 1; 32]), centres, true, Frame(f), 60).expect("signed");
            }
            if stays.is_new(&p) {
                stays.follow(&p, Frame(f));
            }
        }
        let mut here = Here::only_from(ORDINARY + 4);
        for level in ORDINARY..ORDINARY + 4 {
            let m = 16i128 >> (level - ORDINARY);
            let all = (-m..m).flat_map(|x| (-2..2).flat_map(move |y| (-m..m).map(move |z| [x, y, z])));
            all.for_each(|c| {
                let state = CellState::Whole { since: Frame(end / 2) };
                here.set(CellKey { level, c }, Known { state, within: level == ORDINARY });
            });
        }
        let mut near = Near::default();
        (near.present, near.stays) = (p, Arc::new(stays));
        let step = |f| AsItWas::new(near.clone(), Roll::default(), (ME, 0), here.clone(), Frame(f));
        let mut seed = 7u64;
        let mut next = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 40) as f64 / (1u64 << 24) as f64
        };
        let all: Vec<Pos> = (0..n)
            .map(|_| Offset([next() * 300.0 - 150.0, next() * 10.0, next() * 300.0 - 150.0]))
            .map(|o| Pos::ORIGIN.checked_add(o).expect("in range"))
            .collect();
        use pe_world::stage_part::Others as _;
        let once = step(end);
        let old = all.iter().filter(|p| once.around(**p, 5.0)).count();
        let alone = all.iter().filter(|p| step(end).around(**p, 5.0)).count();
        assert_eq!(old, alone);
        assert!(old > 0 && old < all.len(), "{old} of {n}");
        let from = std::time::Instant::now();
        for f in 0..steps {
            let now = step(end + u64::from(f));
            assert!(all.iter().filter(|p| now.around(**p, 5.0)).count() > 0);
        }
        println!("{n}: {} stays, {old} of them search where somebody else was", near.stays.all.len());
        from.elapsed().as_secs_f64() * 1e3 / f64::from(steps)
    }

    #[test]
    fn a_search_gives_the_same_whoever_searched_before() {
        searches(50, 1);
    }

    #[test]
    #[ignore = "a measurement"]
    fn cost_of_searches_among_walkers() {
        for n in [1_000, 4_000] {
            println!("{n} objects that search: {:.3} ms a step", searches(n, 60));
        }
    }
}
