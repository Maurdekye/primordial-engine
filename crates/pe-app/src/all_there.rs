//! (@engine-architect) For the whole games of the tests: at the end nothing is lost, and nothing is there twice. Two who are compared may
//! agree on a world from which something is missing, and two who share no place aren't compared at all. So this looks at all players' worlds
//! together:
//!
//! - **Each thing is there for certain at least once,** unless it was deleted. What a player holds of a place counts if they are in it, or if
//!   nobody is. Guesses don't count, nor does a copy of a place in which somebody else is.
//! - **Nobody who is in a place lacks a thing** that somebody else has there.
//! - **It is in one place** for all who are where they have it.
//!
//! Players' bodies and hands are left out: each sees the others' as they were a moment ago.

use std::collections::BTreeSet;

use pe_seams::{Agreement, CellKey, Class, Frame, MemberKey, ObjectId, Outcome, Pos, Replica};
use pe_world::WorldSnapshot;
use pe_world::edit::{Op, Transaction};
use pe_world::here::Found;

/// How far apart two may have a thing that still moves, in metres.
const NEAR_M: f64 = 1.0;

/// A thing as one player has it.
#[derive(Clone, Copy, Debug)]
struct Thing {
    cell: CellKey,
    at: Pos,
    /// It is no guess, and nothing in its cell is one.
    sure: bool,
}

/// What can be asked of one player's world.
trait Seen {
    fn things(&self) -> BTreeSet<ObjectId>;
    /// `None` if it isn't here, or has no place.
    fn thing(&self, x: ObjectId) -> Option<Thing>;
    fn is_gone(&self, x: ObjectId) -> bool;
    /// Whether the player is present in a cell.
    fn is_in(&self, cell: &CellKey) -> bool;
}

/// One player's world at the end.
pub struct AtEnd {
    who: MemberKey,
    world: std::sync::Arc<WorldSnapshot>,
    ranges: pe_seams::presence::Presences,
    places: pe_world::places::Places,
    made: BTreeSet<ObjectId>,
    /// Bodies and hands, with all that belongs to them.
    players: BTreeSet<ObjectId>,
}

impl AtEnd {
    pub fn of(who: MemberKey, replica: &dyn Replica, agree: &dyn Agreement) -> Option<AtEnd> {
        let world = crate::api::snapshot_of(replica)?;
        let (ranges, places) = (world.ranges()?, world.places());
        let mut tops: BTreeSet<ObjectId> = world.members().filter_map(|(m, _)| world.body_of(m)).collect();
        tops.extend(replica.view().objects.iter().filter(|o| o.hand_of.is_some()).map(|o| o.id));
        let of_a_player =
            |x: &ObjectId| std::iter::successors(Some(*x), |x| world.parent(*x)).any(|x| tops.contains(&x));
        let players = world.all().into_iter().filter(of_a_player).collect();
        let made = made(replica, agree);
        Some(AtEnd { who, ranges, places, made, players, world })
    }
}

/// What the edits made that count here, as far back as they are kept.
fn made(replica: &dyn Replica, agree: &dyn Agreement) -> BTreeSet<ObjectId> {
    let mut out = BTreeSet::new();
    for f in agree.kept_from().0..=replica.frame().0 {
        for e in agree.entries_at(Frame(f)).into_iter().flatten().filter(|e| e.entry.class == Class::Edit) {
            let counts = matches!(replica.outcome(&e.id()), Some((_, Outcome::Applied { .. })));
            let Some(t) = Transaction::decode(&e.entry.payload).filter(|_| counts) else { continue };
            let new = t.ops.iter().filter_map(|op| if let Op::Create { new, .. } = op { Some(*new) } else { None });
            let e = &e.entry;
            out.extend(new.map(|k| ObjectId::created(e.line, e.author, e.chain, e.seq, k)));
        }
    }
    out
}

impl Seen for AtEnd {
    fn things(&self) -> BTreeSet<ObjectId> {
        self.world.all().into_iter().collect()
    }

    fn thing(&self, x: ObjectId) -> Option<Thing> {
        let (cell, at) = (self.places.cell(x)?, self.world.world_transform(x)?.pos);
        let open = self.world.open();
        Some(Thing { cell, at, sure: !open.things.contains_key(&x) && !open.cells.contains_key(&cell) })
    }

    fn is_gone(&self, x: ObjectId) -> bool {
        matches!(self.world.find(x), Found::Gone { .. })
    }

    fn is_in(&self, cell: &CellKey) -> bool {
        self.ranges.has(&self.who, cell)
    }
}

/// Fails, and says what is wrong, if something is lost or there twice. `began`: what was there at the start and has a place, or some of it.
#[track_caller]
pub fn all_there(began: impl IntoIterator<Item = ObjectId>, all: &[AtEnd]) {
    let mut should: BTreeSet<ObjectId> = began.into_iter().collect();
    should.extend(all.iter().flat_map(|w| w.made.iter().copied()));
    // What an edit made without a place is nowhere for all.
    should.retain(|x| all.iter().all(|w| !w.world.exists(*x) || w.places.cell(*x).is_some()));
    let players: BTreeSet<ObjectId> = all.iter().flat_map(|w| w.players.iter().copied()).collect();
    let wrong = wrong(&should, &players, &all.iter().map(|w| w as &dyn Seen).collect::<Vec<_>>());
    assert!(!should.is_empty(), "nothing is looked for");
    assert!(wrong.is_empty(), "{} things aren't as they should be:\n{}", wrong.len(), wrong.join("\n"));
}

/// One line for each thing that is lost, missing for somebody, or in two places.
fn wrong(should: &BTreeSet<ObjectId>, players: &BTreeSet<ObjectId>, all: &[&dyn Seen]) -> Vec<String> {
    let mut ids = should.clone();
    ids.extend(all.iter().flat_map(|w| w.things()));
    let mut out = Vec::new();
    for x in ids.difference(players).copied() {
        let has: Vec<(usize, Thing)> = all.iter().enumerate().filter_map(|(i, w)| Some((i, w.thing(x)?))).collect();
        let gone: Vec<usize> = (0..all.len()).filter(|i| all[*i].is_gone(x)).collect();
        // Where the player who has it is.
        let there: Vec<&(usize, Thing)> = has.iter().filter(|(i, t)| t.sure && all[*i].is_in(&t.cell)).collect();
        let nobodys = |t: &Thing| all.iter().all(|w| !w.is_in(&t.cell));
        let say = |what: String| format!("{x:?} {what}: {has:?}, deleted for {gone:?}");
        if !gone.is_empty() {
            if let Some((i, _)) = there.first() {
                out.push(say(format!("is there for player {i}, though it was deleted")));
            }
            continue;
        }
        if there.is_empty() && !has.iter().any(|(_, t)| t.sure && nobodys(t)) {
            // What has no place for anybody isn't in one.
            if should.contains(&x) || !has.is_empty() {
                out.push(say("is lost".into()));
            }
            continue;
        }
        let two = there.iter().enumerate().find_map(|(n, (i, a))| {
            let other = there[n + 1..].iter().find(|(_, b)| a.at.dist2(&b.at) > NEAR_M * NEAR_M);
            other.map(|(j, _)| format!("is in two places, for players {i} and {j}"))
        });
        let lacks = || {
            there.iter().find_map(|(i, t)| {
                let is_far = |b: &Thing| b.sure && t.at.dist2(&b.at) > NEAR_M * NEAR_M;
                let without = |j: &usize| {
                    all[*j].is_in(&t.cell) && has.iter().find(|(k, _)| k == j).is_none_or(|(_, b)| is_far(b))
                };
                (0..all.len()).find(without).map(|j| format!("is missing for player {j}, where player {i} has it"))
            })
        };
        out.extend(two.or_else(lacks).map(say));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use pe_seams::Offset;

    use super::*;

    /// Cells of 8 m in a row, by number.
    #[derive(Default)]
    struct ByHand {
        things: BTreeMap<ObjectId, (f64, bool)>,
        gone: BTreeSet<ObjectId>,
        is_in: BTreeSet<i128>,
    }

    fn cell(x: f64) -> CellKey {
        CellKey { level: 0, c: [(x / 8.0).floor() as i128, 0, 0] }
    }

    impl Seen for ByHand {
        fn things(&self) -> BTreeSet<ObjectId> {
            self.things.keys().copied().collect()
        }
        fn thing(&self, x: ObjectId) -> Option<Thing> {
            let (at, sure) = *self.things.get(&x)?;
            Some(Thing { cell: cell(at), at: Pos::ORIGIN.checked_add(Offset([at, 0.0, 0.0])).ok()?, sure })
        }
        fn is_gone(&self, x: ObjectId) -> bool {
            self.gone.contains(&x)
        }
        fn is_in(&self, cell: &CellKey) -> bool {
            self.is_in.contains(&cell.c[0])
        }
    }

    const BALL: ObjectId = ObjectId::from_u128(7);

    /// A player in these cells who has the ball there, for sure or not.
    fn player(is_in: &[i128], ball: Option<(f64, bool)>) -> ByHand {
        let things = ball.map(|b| (BALL, b)).into_iter().collect();
        ByHand { things, gone: BTreeSet::new(), is_in: is_in.iter().copied().collect() }
    }

    fn says(all: &[ByHand]) -> Option<String> {
        let all: Vec<&dyn Seen> = all.iter().map(|w| w as &dyn Seen).collect();
        let mut wrong = wrong(&[BALL].into(), &BTreeSet::new(), &all);
        assert!(wrong.len() <= 1, "{wrong:?}");
        // The printed name of the ball has a colon of its own.
        let of = |w: String| w.strip_prefix(&format!("{BALL:?} ")).unwrap_or(&w).to_string();
        wrong.pop().map(of).map(|w| w.split(": ").next().unwrap_or_default().to_string())
    }

    /// Two players, each in a place of their own, and the ways in which a ball can be missing or there twice without the two differing in
    /// any place they share. Red for each with its rule left out.
    #[test]
    fn what_no_comparison_of_two_shows_is_found() {
        // The first is in cells 0 and 1, the second in 1 and 2; nobody is in 3 and 4.
        let two = |a, b| [player(&[0, 1], a), player(&[1, 2], b)];
        let sure = |x| Some((x, true));
        assert_eq!(says(&two(sure(12.0), sure(12.0))), None);
        assert_eq!(says(&two(sure(12.0), sure(12.4))), None, "it still moves");
        assert_eq!(says(&two(sure(4.0), None)), None, "only the first is there");
        assert_eq!(says(&two(sure(4.0), sure(20.0))).as_deref(), Some("is in two places, for players 0 and 1"));
        assert_eq!(says(&two(None, None)).as_deref(), Some("is lost"));
        assert_eq!(says(&two(sure(28.0), None)), None, "nobody is there, and one still has it");
        // The second is where the first has an old copy with the ball in it, and there is none.
        assert_eq!(says(&two(sure(20.0), None)).as_deref(), Some("is lost"));
        assert_eq!(
            says(&two(sure(20.0), sure(12.0))).as_deref(),
            Some("is missing for player 0, where player 1 has it")
        );
        assert_eq!(says(&two(Some((4.0, false)), None)).as_deref(), Some("is lost"), "a guess");
        assert_eq!(says(&two(sure(12.0), None)).as_deref(), Some("is missing for player 1, where player 0 has it"));
        // The old copy alone is no second one.
        assert_eq!(says(&two(sure(20.0), sure(17.0))), None);
    }

    /// Red with a deletion that one of the two knows of taken for a loss, or for nothing.
    #[test]
    fn what_was_deleted_is_not_lost_but_gone_for_all() {
        let mut two = [player(&[0, 1], None), player(&[1, 2], None)];
        two[0].gone.insert(BALL);
        assert_eq!(says(&two), None);
        two[1] = player(&[1, 2], Some((28.0, true)));
        assert_eq!(says(&two), None, "an old copy of a place nobody is in");
        two[1] = player(&[1, 2], Some((12.0, true)));
        assert_eq!(says(&two).as_deref(), Some("is there for player 1, though it was deleted"));
    }
}
