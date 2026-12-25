//! What a watch is told of coming and going (api.md 5.4): the few objects callers follow by id, and whether things in the
//! player's range are still on their way.
//!
//! pe-app looks after each publication ([`ChangeLog::look_around`]), at most every [`LOOKS_EVERY`]. It costs what is followed,
//! never what the world holds; and where the whole world is here, nothing comes or goes.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pe_core::coords::CellKey;
use pe_core::{MemberKey, ObjectId};
use pe_seams::world_api::SessionEvent;
use pe_world::WorldSnapshot;
use pe_world::here::Found;

use crate::changes::ChangeLog;
use crate::part::Part;

const LOOKS_EVERY: Duration = Duration::from_millis(250);

/// How long something is followed after a watch last named it. A poll lasts up to 30 s, and an agent thinks between two.
const FOLLOWED_FOR: Duration = Duration::from_secs(120);

/// How many objects are followed at once, for all callers; past it, the one named longest ago is let go.
const MOST: usize = 1_024;

/// How long things have to be on their way before anybody is told: walking brings new cells all the time.
const LOADING_TOLD: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(crate) struct Followed(Mutex<Inner>);

#[derive(Default)]
struct Inner {
    /// Whether each was last told as here, and when a watch last named it.
    ids: BTreeMap<ObjectId, (bool, Instant)>,
    looked: Option<Instant>,
    /// Since when something is on its way, and whether that was told.
    loading: Option<(Instant, bool)>,
    /// The nearest place in range whose latest state nobody has. It was told when there was none before.
    missing: Option<CellKey>,
}

/// Whether the player whose part `part` is has `x`; `None` if it was deleted, which is a change and told as one.
fn is_here(snap: &WorldSnapshot, part: Option<&Part>, x: ObjectId) -> Option<bool> {
    match snap.find(x) {
        Found::Here => Some(part.is_none_or(|p| p.shows_alone(x))),
        Found::Gone { .. } => None,
        Found::Never | Found::NotHere => Some(false),
    }
}

impl ChangeLog {
    /// A watch names `ids`. One that isn't followed yet is as it is in `snap`, and with a cursor it was here: what went after
    /// that cursor is told, and it is never wrong to hear that something isn't here.
    pub fn follow(
        &self,
        ids: impl IntoIterator<Item = ObjectId>,
        cursor: bool,
        snap: &Arc<WorldSnapshot>,
        me: MemberKey,
    ) {
        let now = Instant::now();
        let mut part = None;
        let mut g = self.followed.0.lock().unwrap_or_else(|e| e.into_inner());
        for x in ids {
            if let Some((_, named)) = g.ids.get_mut(&x) {
                *named = now;
                continue;
            }
            let part = part.get_or_insert_with(|| Part::of(snap, Some(me)));
            let here = cursor || is_here(snap, part.as_ref(), x).unwrap_or(true);
            if g.ids.len() >= MOST
                && let Some(oldest) = g.ids.iter().min_by_key(|(_, (_, named))| *named).map(|(x, _)| *x)
            {
                g.ids.remove(&oldest);
            }
            g.ids.insert(x, (here, now));
        }
    }

    /// pe-app, on the simulation thread, after each publication: tells what `me` has got or lost since the last look.
    pub fn look_around(&self, snap: &Arc<WorldSnapshot>, me: Option<MemberKey>, now: Instant) {
        let mut g = self.followed.0.lock().unwrap_or_else(|e| e.into_inner());
        let g = &mut *g;
        if g.looked.is_some_and(|t| now.saturating_duration_since(t) < LOOKS_EVERY) {
            return;
        }
        g.looked = Some(now);
        g.ids.retain(|_, (_, named)| now.saturating_duration_since(*named) < FOLLOWED_FOR);
        let part = Part::of(snap, me);

        let (mut came, mut went, mut here) = (vec![], vec![], vec![]);
        for (x, (was, _)) in &mut g.ids {
            // A made-up id in a world that is whole is no news.
            let is = is_here(snap, part.as_ref(), *x).filter(|is| *is || part.is_some());
            if is == Some(true) && part.is_some() {
                here.push(*x);
            }
            match is {
                Some(true) if !*was => came.push(*x),
                Some(false) if *was => went.push(*x),
                _ => continue,
            }
            *was = !*was;
        }
        if let Some(me) = me {
            self.seen.note(snap, me, here);
        }
        if !(came.is_empty() && went.is_empty()) {
            self.range(came, went);
        }

        // Told once for each visit, however many places it goes through.
        let missing = part.as_ref().and_then(Part::latest_missing);
        let news = match (g.missing, missing) {
            (None, Some((_, away_m))) => Some((false, away_m)),
            // It has come, unless the player has only left it.
            (Some(cell), None) => match &part {
                Some(p) => p.nearest(cell, [1; 3]).map(|(_, away_m)| (true, away_m)),
                None => Some((true, 0.0)),
            },
            _ => None,
        };
        g.missing = missing.map(|(cell, _)| cell);
        if let Some((here, away_m)) = news {
            self.session_event(SessionEvent::LatestMissing { here, away_m });
        }

        if part.is_some_and(|p| p.is_loading()) {
            let (since, told) = g.loading.get_or_insert((now, false));
            if !*told && now.saturating_duration_since(*since) >= LOADING_TOLD {
                *told = true;
                self.session_event(SessionEvent::Surroundings { loading: true });
            }
        } else if matches!(g.loading.take(), Some((_, true))) {
            self.session_event(SessionEvent::Surroundings { loading: false });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changes::FeedItem;
    use crate::part::tests::{ALICE, id, town, without};
    use pe_core::Hash;
    use pe_seams::presence::ORDINARY;
    use pe_seams::world_api::Cursor;
    use pe_world::presence::{Copied, Start, Started};
    use pe_world::test_util::start_cells;

    /// What the feed says after `read`, as short words, and moves `read` on.
    fn heard(log: &ChangeLog, read: &mut Cursor) -> Vec<String> {
        let say = |i: &Arc<FeedItem>| match i.as_ref() {
            FeedItem::Range { came, went } => {
                let short = |ids: &[ObjectId]| ids.iter().map(|x| x.to_u128()).collect::<Vec<_>>();
                Some(format!("came {:?} went {:?}", short(came), short(went)))
            }
            FeedItem::Session(e) => Some(format!("{e:?}")),
            _ => None,
        };
        let got = log.feed().read(Some(&*read), say, usize::MAX, Duration::ZERO).unwrap();
        *read = got.cursor;
        got.items
    }

    /// Alice follows a box in the last cell of her range, one past it, a group far away with a lamp beside her, and an id
    /// nobody knows. Each is told when that changes, once, and never where the whole world is here. Red without the look.
    #[test]
    #[ignore = "the old way: somebody may lack a part of the domain (tag regions-parts/all)"]
    fn what_comes_and_goes_is_told_to_whoever_follows_it() {
        let snap = |w: &pe_world::World| w.snapshot(pe_core::Frame(4));
        let log = ChangeLog::new();
        let mut read = log.feed().now_cursor();
        let mut w = town();
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        log.follow([11, 12, 20, 99].map(id), false, &snap(&w), ALICE);
        log.look_around(&snap(&w), Some(ALICE), at(0));
        assert!(heard(&log, &mut read).is_empty(), "as they were when she began");

        // The cell of the box at the edge is on its way again.
        w.set_here(without(&[], &[2]));
        log.look_around(&snap(&w), Some(ALICE), at(100));
        assert!(heard(&log, &mut read).is_empty(), "too soon to look again");
        log.look_around(&snap(&w), Some(ALICE), at(300));
        assert_eq!(heard(&log, &mut read), ["came [] went [11]"]);
        log.look_around(&snap(&w), Some(ALICE), at(1_400));
        assert_eq!(heard(&log, &mut read), ["Surroundings { loading: true }"], "for more than a second");
        // It has come; and the lamp beside her is gone, with which the town was shown.
        w.set_here(without(&[], &[]));
        w.delete_for_test(id(21), pe_core::Frame(4));
        log.look_around(&snap(&w), Some(ALICE), at(1_700));
        assert_eq!(heard(&log, &mut read), ["came [11] went [20]", "Surroundings { loading: false }"]);
        // Whoever goes on from a cursor hears of what isn't here by now; of a deleted one its deletion tells.
        log.follow([21, 98].map(id), true, &snap(&w), ALICE);
        log.look_around(&snap(&w), Some(ALICE), at(2_000));
        assert_eq!(heard(&log, &mut read), ["came [] went [98]"]);

        // The place of the box past her range began empty, which is none of hers. Then two in range do, and the latest of
        // both comes, one after the other.
        w.set_member(ALICE, pe_world::perm::EDITOR);
        let cell = |x: i128| CellKey { level: ORDINARY, c: [x, 0, 0] };
        let empty = |x: i128| Started::From(vec![Start::Empty { lowest: cell(x), size: [1; 3] }]);
        let came = |x: i128| {
            let copy = Copied { hash: Hash([9; 32]), step: 9 };
            Started::Here { cell: cell(x), copy, shared: pe_core::Frame(0), bytes: Hash([8; 32]) }
        };
        for (n, (s, says)) in [
            (empty(3), ""),
            (empty(2), "LatestMissing { here: false, away_m: 32.0 }"),
            (empty(0), ""),
            (came(2), ""),
            (came(0), "LatestMissing { here: true, away_m: 0.0 }"),
            (empty(0), "LatestMissing { here: false, away_m: 0.0 }"),
        ]
        .into_iter()
        .enumerate()
        {
            start_cells(&mut w, ALICE, pe_core::Frame(20 + n as u64), s);
            log.look_around(&snap(&w), Some(ALICE), at(2_300 + 300 * n as u64));
            assert_eq!(heard(&log, &mut read).join(" "), says, "{n}");
        }
        // Bob, near the town, has nothing to do with it; and walking away isn't its coming.
        log.look_around(&snap(&w), Some(MemberKey([2; 32])), at(4_100));
        assert!(heard(&log, &mut read).iter().all(|s| !s.contains("Latest")));

        // The whole world is here for everybody: what there is has come, and nothing else is said.
        let whole = pe_world::World::new(1, pe_world::BlobStore::default());
        log.look_around(&whole.snapshot(pe_core::Frame(5)), Some(ALICE), at(5_000));
        assert!(heard(&log, &mut read).is_empty());
        // Nobody has asked for two minutes.
        log.look_around(&snap(&w), Some(ALICE), at(200_000));
        assert!(log.followed.0.lock().unwrap().ids.is_empty());
    }
}
