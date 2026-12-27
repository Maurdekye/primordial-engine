//! (Case 45, `l45-1123c`; @engine-architect) After a return, a place full of this player's own work was empty for them for good, and everybody took their world as settled. Nothing compares two certain
//! versions of a place later on, so nothing would ever have shown it. This looks whether what was in this player's own world just before a return went in is still there:
//!
//! - **What is looked for:** what this player made, in all places of the return, and whatever else lay in those where somebody of this side did something while apart ([`Job::did`]): a tower they toppled is
//!   gone as well if its place is. Not what world logic made since the two sides parted, which may come out otherwise when it is worked out again, nor players' bodies and hands. What was a guess counts as well: how it is may be otherwise, but it is there
//!   (`l46-1175e`: 31 of 52 things were one just then, and nobody looked for them).
//!   Nor where the return itself lets one version stay: the player hears of that ([`super::own_kept`]).
//! - **It is all right** if it is there, wherever that is, or if something here says that it was removed. That is looked at every few seconds, since such a mark doesn't last for good.
//! - **Twice:** as the return goes in, but for places that are still on their way, and once more [`AFTER`] everything is settled again, or [`LATEST`] after it went in if that never happens.
//! - **It only says so,** and changes nothing. The second time also if nothing is missing: else nobody could tell that from never having looked.
//!
//! It costs what lies in those places, and nothing else in the world.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use pe_diverge::Job;
use pe_seams::{CellKey, Frame, HostTime, MemberKey, ObjectId};
use pe_sim::hierarchy::Node;
use pe_world::WorldSnapshot;
use pe_world::here::Found;

use super::alike::short;

/// How long after everything is settled again it is looked for the second time.
const AFTER: Duration = Duration::from_secs(30);
/// And how long after the return at the latest.
const LATEST: Duration = Duration::from_secs(300);
/// How often it is looked for what was removed meanwhile.
const EVERY: Duration = Duration::from_secs(10);
/// So many are named.
const NAMED: usize = 5;

/// A thing as it was in this player's own world.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Was {
    cell: CellKey,
    /// This player made it.
    mine: bool,
    /// Whether the return worked its place out here, and of whom it was to be fetched. Both would be a fault of its own.
    worked: bool,
    fetched: Option<Vec<MemberKey>>,
    guess: bool,
}

/// The time until the second look.
#[derive(Clone, Copy, Debug)]
struct Waits {
    /// The frame at which the return went in.
    at: Frame,
    since: HostTime,
    settled: Option<HostTime>,
    next: HostTime,
}

/// What of a return says where something could get lost.
struct Places<'a> {
    all: BTreeSet<CellKey>,
    did: &'a BTreeSet<CellKey>,
    worked: BTreeSet<CellKey>,
    fetch: &'a BTreeSet<CellKey>,
    from: &'a [MemberKey],
    /// When the two sides parted, as [`Node::made`] has it. That is 0 for all that was there from the beginning.
    parted: u32,
}

impl Places<'_> {
    fn of(job: &Job, steps_before: u64) -> Places<'_> {
        let worked: BTreeSet<CellKey> = job.work.keys().copied().collect();
        let mut all = super::its_places(job);
        all.extend(worked.iter().chain(&job.fetch));
        all.retain(|c| !job.one_stays.contains(c));
        Places {
            all,
            did: &job.did,
            worked,
            fetch: &job.fetch,
            from: &job.from,
            parted: Node::made_at(steps_before.saturating_add(job.parted.0)).max(1),
        }
    }
}

/// What the last returns could have lost.
#[derive(Debug, Default)]
pub(super) struct Missing {
    things: BTreeMap<ObjectId, Was>,
    /// How many there were at first: those that were removed since are no longer among them.
    of: usize,
    waits: Option<Waits>,
}

impl Missing {
    /// `job` is about to go in, and `own` is this player's world without it. What an earlier return may have lost is still looked for. How many things there are to look for.
    pub(super) fn goes_in(&mut self, job: &Job, (me, steps_before): (&MemberKey, u64), own: &WorldSnapshot) -> usize {
        self.watches(&Places::of(job, steps_before), me, own);
        self.of
    }

    fn watches(&mut self, p: &Places<'_>, me: &MemberKey, own: &WorldSnapshot) {
        // Looked up once: each time by itself costs a millisecond or more, and a return may have ten thousand places (@chunks-reviewer).
        let here = own.cells_now();
        for &cell in &p.all {
            for x in here.things_in(&[(cell, false)]) {
                if x.of_player().is_some() {
                    continue;
                }
                let n = own.store().node(x);
                let mine = n.creator == *me;
                if n.creator.is_logic() && n.made >= p.parted || !mine && !p.did.contains(&cell) {
                    continue;
                }
                let fetched = p.fetch.contains(&cell).then(|| p.from.to_vec());
                let guess = own.open().things.contains_key(&x);
                self.things.insert(x, Was { cell, mine, worked: p.worked.contains(&cell), fetched, guess });
            }
        }
        self.of = self.things.len();
        // Not before it is in.
        self.waits = None;
    }

    /// The return is in, and `now` is the world with it. How many things are missing, and the line, if any are.
    pub(super) fn is_in(&mut self, now: &WorldSnapshot, at: Frame, time: HostTime) -> Option<(usize, String)> {
        self.look(now);
        self.waits = Some(Waits { at, since: time, settled: None, next: time.plus(EVERY) });
        // What is still on its way comes with its place.
        let lost = self.not_there(now, |c| now.holds_cell(c));
        (!lost.is_empty()).then(|| (lost.len(), self.line(&lost, "as the return goes in")))
    }

    /// Each tick. `settled`: up to where everything is. Once it has looked for the second time, how many things are missing, and the line.
    pub(super) fn step(
        &mut self,
        settled: Option<Frame>,
        time: HostTime,
        now: impl FnOnce() -> Option<Arc<WorldSnapshot>>,
    ) -> Option<(usize, String)> {
        let w = self.waits.as_mut()?;
        if w.settled.is_none() && settled >= Some(w.at) {
            w.settled = Some(time);
        }
        let is_over = w.settled.is_some_and(|s| time >= s.plus(AFTER)) || time >= w.since.plus(LATEST);
        if !is_over && time < w.next {
            return None;
        }
        w.next = time.plus(EVERY);
        let is_settled = w.settled.is_some();
        let now = now()?;
        self.look(&now);
        if !is_over {
            return None;
        }
        let when = if is_settled {
            format!("{} s after everything settled", AFTER.as_secs())
        } else {
            format!("{} s after the return, and it hasn't settled", LATEST.as_secs())
        };
        let lost = self.not_there(&now, |_| true);
        let line = if lost.is_empty() {
            format!(
                "regions: all {} things that this player's side had before the return are accounted for {when}",
                self.of
            )
        } else {
            self.line(&lost, &when)
        };
        *self = Missing::default();
        Some((lost.len(), line))
    }

    /// What was removed is accounted for, for good.
    fn look(&mut self, now: &WorldSnapshot) {
        self.things.retain(|x, _| !matches!(now.find(*x), Found::Gone { .. }));
    }

    fn not_there(&self, now: &WorldSnapshot, counts: impl Fn(&CellKey) -> bool) -> Vec<(ObjectId, Was)> {
        let lost = self.things.iter().filter(|(x, was)| !now.exists(**x) && counts(&was.cell));
        lost.map(|(x, was)| (*x, was.clone())).collect()
    }

    fn line(&self, lost: &[(ObjectId, Was)], when: &str) -> String {
        let mine = lost.iter().filter(|(_, was)| was.mine).count();
        // This player's own first.
        let (own, rest): (Vec<_>, Vec<_>) = lost.iter().partition(|(_, was)| was.mine);
        let say = |(x, was): &&(ObjectId, Was)| {
            let (c, id) = (was.cell, x.to_u128());
            let from = was.fetched.as_ref().map(|all| all.iter().map(short).collect::<Vec<_>>().join(" or "));
            let how = match (was.worked, from) {
                (true, None) => "worked out here".to_string(),
                (false, Some(from)) => format!("fetched from {from}"),
                (true, Some(from)) => format!("worked out here and also to be fetched from {from}"),
                (false, None) => "neither worked out nor fetched".to_string(),
            };
            let guess = if was.guess { ", a guess before" } else { "" };
            format!("{id:032x} in {}:{},{},{} ({how}{guess})", c.level, c.c[0], c.c[1], c.c[2])
        };
        let named: Vec<String> = own.iter().chain(&rest).take(NAMED).map(say).collect();
        format!(
            "regions: {} of the {} things that this player's side had before the return are missing {when}, {mine} of them made by this player: {}{}",
            lost.len(),
            self.of,
            named.join(", "),
            if lost.len() > NAMED { " and more" } else { "" }
        )
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::Pos;
    use pe_sim::Transform;
    use pe_world::here::{CellState, Known};
    use pe_world::{BlobStore, World, perm};

    use super::*;

    const ME: MemberKey = MemberKey([1; 32]);
    const OTHER: MemberKey = MemberKey([2; 32]);
    /// This player made the first three, and the other one made the tower next to them.
    const MARK: ObjectId = ObjectId::from_u128(101);
    const LAMP: ObjectId = ObjectId::from_u128(102);
    const CHAIR: ObjectId = ObjectId::from_u128(103);
    const TOWER: ObjectId = ObjectId::from_u128(104);

    fn at(s: u64) -> HostTime {
        HostTime(s as i64 * 1_000_000_000)
    }

    fn pos(x: f64) -> Pos {
        Pos::ORIGIN.checked_add(pe_seams::Offset([x, 1.0, 1.0])).expect("in range")
    }

    /// Before the return: all four in one place.
    fn own() -> World {
        let mut w = World::new(1, BlobStore::default());
        w.set_member(ME, perm::EDITOR);
        w.set_member(OTHER, perm::EDITOR);
        for (x, by) in [(MARK, ME), (LAMP, ME), (CHAIR, ME), (TOWER, OTHER)] {
            w.create(x, None, by, pe_world::GENESIS).expect("a new thing");
            w.insert(x, Transform::at(pos(1.0))).expect("it is there");
        }
        w
    }

    fn cell_of(w: &World, x: ObjectId) -> CellKey {
        w.places().cell(x).expect("it lies somewhere")
    }

    /// What is said as the return goes in and once everything has settled, if it leaves `now`.
    fn says(did: bool, now: &World) -> [Option<(usize, String)>; 2] {
        let w = own();
        let cell = cell_of(&w, MARK);
        let all: BTreeSet<CellKey> = [cell].into();
        let did = if did { all.clone() } else { BTreeSet::new() };
        let mut m = Missing::default();
        let p = Places { all: all.clone(), did: &did, worked: all.clone(), fetch: &all, from: &[OTHER], parted: 5 };
        m.watches(&p, &ME, &w.snapshot(Frame(0)));
        let now = now.snapshot(Frame(0));
        let first = m.is_in(&now, Frame(100), at(10));
        let here = || Some(Arc::clone(&now));
        assert_eq!(m.step(Some(Frame(99)), at(50), here), None, "it hasn't settled");
        assert_eq!(m.step(Some(Frame(100)), at(60), here), None, "it has only just settled");
        let second = m.step(Some(Frame(900)), at(90), here);
        assert_eq!(m.step(Some(Frame(900)), at(900), here), None, "that was all");
        [first, second]
    }

    /// One thing went without a word, one was removed and one lies far away now. Only the first is missing, and it is said twice. Red if what was removed isn't looked for.
    #[test]
    fn what_a_return_lost_is_said_and_what_was_removed_or_moved_is_not() {
        let mut now = own();
        now.delete_for_test(LAMP, Frame(5));
        now.insert(CHAIR, Transform::at(pos(5_000.0))).expect("it is there");
        assert_ne!(cell_of(&now, CHAIR), cell_of(&now, MARK), "it tests nothing");
        let [first, second] = says(true, &now);
        assert_eq!(first, None);
        let (n, line) = second.expect("it looks");
        assert!(n == 0 && line.contains("all 4 things") && line.contains("accounted for"), "{line}");

        now.destroy_for_test(MARK);
        for (n, line) in says(true, &now).map(|s| s.expect("it says so")) {
            assert!(n == 1 && line.contains("1 of the") && line.contains("1 of them made by this player"), "{line}");
            assert!(line.contains(&format!("{:032x} in ", MARK.to_u128())), "{line}");
            assert!(line.contains("worked out here and also to be fetched from 02020202"), "{line}");
        }
    }

    /// What was a guess before the return is looked for like the rest, and said to have been one. Red with guesses left out.
    #[test]
    fn what_was_a_guess_is_missing_too() {
        let mut w = own();
        let all: BTreeSet<CellKey> = [cell_of(&w, MARK)].into();
        w.mark_open([MARK], Frame(3));
        let p =
            Places { all: all.clone(), did: &all, worked: all.clone(), fetch: &BTreeSet::new(), from: &[], parted: 5 };
        let mut m = Missing::default();
        m.watches(&p, &ME, &w.snapshot(Frame(0)));
        let mut now = own();
        now.destroy_for_test(MARK);
        let (n, line) = m.is_in(&now.snapshot(Frame(0)), Frame(100), at(10)).expect("it says so");
        assert!(n == 1 && line.contains("(worked out here, a guess before)"), "{line}");
    }

    /// What somebody else made counts only where somebody of this side did something. Red if it counts nowhere, or everywhere.
    #[test]
    fn what_others_made_is_looked_for_where_this_side_did_something() {
        let mut now = own();
        now.destroy_for_test(TOWER);
        let n = |did: bool| says(did, &now).map(|s| s.map(|(n, _)| n));
        assert_eq!(n(true), [Some(1), Some(1)]);
        assert_eq!(n(false), [None, Some(0)]);
    }

    /// What was there from the beginning is made by world logic too, and a return may not lose it either. What logic made since the two sides parted may come out otherwise. Red if neither counts,
    /// or both.
    #[test]
    fn what_logic_made_is_looked_for_if_both_sides_had_it() {
        for (made, of) in [(4, 1), (5, 0)] {
            let mut w = World::new(1, BlobStore::default());
            w.create_at(TOWER, None, None, MemberKey::LOGIC, pe_world::GENESIS, made).expect("a new thing");
            w.insert(TOWER, Transform::at(pos(1.0))).expect("it is there");
            let all: BTreeSet<CellKey> = [cell_of(&w, TOWER)].into();
            let p = Places { all: all.clone(), did: &all, worked: all.clone(), fetch: &all, from: &[], parted: 5 };
            let mut m = Missing::default();
            m.watches(&p, &ME, &w.snapshot(Frame(0)));
            assert_eq!(m.of, of, "made at {made}");
        }
    }

    /// (@chunks-reviewer) What lies in the places is looked up once, however many there are. Red with each place looked up by itself: a return with ten thousand of them would hold up the game for seconds.
    #[test]
    fn many_places_are_looked_up_once() {
        let w = own();
        let mark = cell_of(&w, MARK);
        let all: BTreeSet<CellKey> =
            (0..500).map(|n| CellKey { c: [mark.c[0] + n, mark.c[1], mark.c[2]], ..mark }).collect();
        let p = Places { all: all.clone(), did: &all, worked: all.clone(), fetch: &all, from: &[], parted: 5 };
        let own = w.snapshot(Frame(0));
        let (mut m, before) = (Missing::default(), pe_world::tree::taken());
        m.watches(&p, &ME, &own);
        assert_eq!((pe_world::tree::taken() - before, m.of), (1, 4));
    }

    /// While a place is on its way nothing in it is missing yet, and later it is. Red if the first look counts it.
    #[test]
    fn what_is_still_on_its_way_is_missing_only_later() {
        let mut now = own();
        let cell = cell_of(&now, MARK);
        now.destroy_for_test(MARK);
        let mut here = pe_world::here::Here::only_from(cell.level + 1);
        here.set(cell, Known { state: CellState::Coming, within: false });
        now.set_here(here);
        assert_eq!(says(true, &now).map(|s| s.map(|(n, _)| n)), [None, Some(1)]);
    }

    /// A mark of what was removed may be over by the second look. It is looked at before that. And if nothing ever settles, it is said all the same. Red with only the two looks.
    #[test]
    fn what_was_removed_counts_as_removed_though_nothing_says_so_any_more() {
        let w = own();
        let all: BTreeSet<CellKey> = [cell_of(&w, MARK)].into();
        let p = Places { all: all.clone(), did: &all, worked: all.clone(), fetch: &all, from: &[], parted: 5 };
        let mut m = Missing::default();
        m.watches(&p, &ME, &w.snapshot(Frame(0)));
        let (mut marked, mut over) = (own(), own());
        marked.delete_for_test(LAMP, Frame(5));
        over.destroy_for_test(LAMP);
        let [w, marked, over] = [w, marked, over].map(|w| w.snapshot(Frame(0)));
        assert_eq!(m.is_in(&w, Frame(100), at(10)), None);
        assert_eq!(m.step(None, at(21), || Some(Arc::clone(&marked))), None);
        assert_eq!(m.step(None, at(309), || Some(Arc::clone(&over))), None);
        let (n, line) = m.step(None, at(310), || Some(Arc::clone(&over))).expect("it looks at last");
        assert!(n == 0 && line.contains("it hasn't settled"), "{line}");
    }
}
