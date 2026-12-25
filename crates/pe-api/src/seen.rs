//! When, and how far from the player, each object was last here, for whoever asks for one that isn't any more (`last_seen`,
//! api.md 5.2.1).
//!
//! It is noted of what a query answered with and of what a watch follows, never of everything that passes by: that would cost
//! what the world holds. Where the whole world is here nothing is noted, since nothing is ever elsewhere.
//!
//! One machine plays as one member in a domain, and its agents as that member too, so there is one player it can be far from.

use std::collections::BTreeMap;
use std::sync::Mutex;

use pe_core::{MemberKey, ObjectId};
use pe_seams::world_api::Frame;
use pe_world::WorldSnapshot;

/// How many objects are remembered at least, the ones seen last.
const KEPT: usize = 4_096;

#[derive(Default)]
pub struct Seen(Mutex<BTreeMap<ObjectId, (Frame, f64)>>);

impl Seen {
    /// `ids` are here for `me` in `snap`. An older look than the one noted changes nothing, so it goes by the frame of what was
    /// read, never by when it was asked for. Of a player without a body nobody can say how far away anything is.
    pub fn note(&self, snap: &WorldSnapshot, me: MemberKey, ids: impl IntoIterator<Item = ObjectId>) {
        let mut ids = ids.into_iter().peekable();
        if ids.peek().is_none() {
            return;
        }
        let Some(body) = snap.body_of(me) else { return };
        let frame = snap.frame().0;
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        for x in ids {
            if g.get(&x).is_none_or(|(f, _)| *f <= frame)
                && let Some(away_m) = snap.distance(body, x)
            {
                g.insert(x, (frame, away_m));
            }
        }
        // Half of it goes at once, so that noting stays cheap.
        if g.len() > 2 * KEPT {
            let mut frames: Vec<Frame> = g.values().map(|(f, _)| *f).collect();
            let (_, oldest, _) = frames.select_nth_unstable_by(KEPT - 1, |a, b| b.cmp(a));
            let oldest = *oldest;
            // Of those of the oldest frame, as many as there is room for.
            let mut room = KEPT - g.values().filter(|(f, _)| *f > oldest).count();
            g.retain(|_, (f, _)| {
                *f > oldest
                    || (*f == oldest && room > 0 && {
                        room -= 1;
                        true
                    })
            });
        }
    }

    pub fn last(&self, x: ObjectId) -> Option<(Frame, f64)> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).get(&x).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::part::tests::{ALICE, id, town, with_body};
    use pe_world::World;

    /// What was read last counts, by the frame it was read of: an older look that is noted later changes nothing. Only the
    /// newest are kept. Red without the frame's comparison.
    #[test]
    fn the_newest_look_counts_and_the_oldest_go() {
        let mut w = town();
        let snap = |w: &World| w.snapshot(pe_core::Frame(4));
        let seen = Seen::default();
        seen.note(&snap(&w), ALICE, [id(11)]);
        assert_eq!(seen.last(id(11)), None, "she has no body to be away from");
        with_body(&mut w);
        let older = snap(&w);
        w.set_frame(pe_core::Frame(9));
        let newer = snap(&w);
        seen.note(&newer, ALICE, [id(11), id(77)]);
        seen.note(&older, ALICE, [id(11), id(12)]);
        let at = |n: u128| seen.last(id(n)).map(|(f, away)| (f, away.round()));
        assert_eq!((at(11), at(12), at(77)), (Some((9, 79.0)), Some((4, 99.0)), None));

        let mut g = seen.0.lock().unwrap();
        g.extend((1_000..1_000 + 2 * KEPT as u128).map(|n| (id(n), (5, 1.0))));
        drop(g);
        seen.note(&newer, ALICE, [id(10)]);
        assert_eq!(seen.0.lock().unwrap().len(), KEPT);
        assert_eq!((at(10).is_some(), at(11).is_some(), at(12)), (true, true, None));
    }
}
