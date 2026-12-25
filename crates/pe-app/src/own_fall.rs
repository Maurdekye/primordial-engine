//! (Regions) This player falls, and it is only a guess that they do: what they walked onto isn't here yet
//! (`pe_replica::players::Back`). For the others they stand there, and walk on if they do. So until their place is in they count as being
//! at the height at which the fall began, over or under where they are now, for what is fetched around them and for what is signed.
//! If that went down with them, their floor would soon be too far away to be wanted, and never come.

use pe_seams::{Frame, Offset, Pos};

/// Down faster than this, m/s, is a fall: nobody walks that fast, and a body falls that fast after a quarter of a second.
const FALLS: f64 = 4.0;

#[derive(Debug, Default)]
pub struct OwnFall {
    last: Option<(Frame, Pos)>,
    /// Where they were before they fell, while they do. Only its height counts.
    from: Option<Pos>,
    /// Since when they no longer fall that fast. A correction may slow a single frame, or their time stand still in one.
    slow: Option<Frame>,
}

impl OwnFall {
    /// Where the player counts as being, whose head is at `head` in the world at `frame`. `guess`: whether their body is one.
    pub fn at(&mut self, head: Option<Pos>, guess: bool, frame: Frame, hz: u32) -> Option<Pos> {
        let Some(head) = head.filter(|_| guess) else {
            *self = OwnFall { last: head.map(|h| (frame, h)), ..OwnFall::default() };
            return head;
        };
        // Not measured where nothing was shown since.
        if self.last != Some((frame, head)) {
            if let Some((f, was)) = self.last {
                let took = frame.0.saturating_sub(f.0).max(1) as f64 / f64::from(hz);
                if (head - was).0[1] < -FALLS * took {
                    self.from.get_or_insert(was);
                    self.slow = None;
                } else if frame.0 >= self.slow.get_or_insert(f).0 + u64::from(hz / 4) {
                    self.from = None;
                }
            }
            self.last = Some((frame, head));
        }
        Some(self.place(head))
    }

    /// Where a player whose head is at `head` counts as being: at the height they fell from, while they do.
    pub fn place(&self, head: Pos) -> Pos {
        let up = self.from.map(|from| Offset([0.0, (from - head).0[1], 0.0]));
        up.and_then(|up| head.checked_add(up).ok()).unwrap_or(head)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HZ: u32 = 60;

    fn pos(z: f64, y: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([0.0, y, z])).expect("in range")
    }

    /// The height after `f` frames of falling, as a walked player does.
    fn down(f: u64) -> f64 {
        let t = f as f64 / f64::from(HZ);
        -if t < 2.0 { 7.5 * t * t } else { 30.0 * (t - 1.0) }
    }

    /// How far from `to` they count as being, over the floor and in height.
    fn off(at: Option<Pos>, to: Pos) -> (f64, f64) {
        let d = (at.expect("a place") - to).0;
        (d[0].hypot(d[2]), d[1].abs())
    }

    /// Whoever falls as a guess stays at the height they had, for as long as they do, and goes along with where they walk meanwhile. One
    /// frame in which they stand still, or a correction puts them a little higher, ends no fall. Once they stand again they are where
    /// they are. Red with the place taken from a tick in which nothing new was shown, with all of the place where the fall began, and
    /// with one slow frame for the end of the fall.
    #[test]
    fn who_falls_for_want_of_a_floor_stays_at_their_height() {
        let mut own = OwnFall::default();
        let mut f = 0;
        for _ in 0..60 {
            f += 1;
            let at = pos(f as f64 * 0.05, 0.0);
            assert_eq!(own.at(Some(at), true, Frame(f), HZ), Some(at));
        }
        let along = |n: u64| 3.0 + n as f64 * 0.08;
        for n in 1..=240 {
            for _ in 0..2 {
                let at = own.at(Some(pos(along(n), down(n))), true, Frame(f + n), HZ);
                let (over, high) = off(at, pos(along(n), 0.0));
                assert!(over < 1e-6 && high < 1.0, "after {n} frames: {at:?}");
            }
        }
        f += 240;
        for up in [0.0, 0.3] {
            f += 1;
            let at = own.at(Some(pos(along(240), down(240) + up)), true, Frame(f), HZ);
            assert!(off(at, pos(along(240), 0.0)).1 < 1.0, "{at:?}");
        }
        for n in 241..=300 {
            f += 1;
            let at = own.at(Some(pos(along(n), down(n))), true, Frame(f), HZ);
            assert!(off(at, pos(along(n), 0.0)).1 < 1.0, "after {n} frames: {at:?}");
        }
        // They land 2 m lower, and it is still a guess.
        let stands = pos(along(300), -2.0);
        for n in 1..=60 {
            f += 1;
            let at = own.at(Some(stands), true, Frame(f), HZ);
            assert_eq!(at == Some(stands), n >= 15, "{n} frames after they landed: {at:?}");
        }
    }

    /// Where they are is known: they are there at once, also while they fall. One who goes down as a guess, but no faster than they walk,
    /// is where they are, too.
    #[test]
    fn whoever_falls_for_sure_or_walks_down_is_where_they_are() {
        let mut own = OwnFall::default();
        assert!((0..200).all(|f| own.at(Some(pos(0.0, down(f))), false, Frame(f), HZ) == Some(pos(0.0, down(f)))));
        let stairs = |f: u64| pos(f as f64 * 0.05, f as f64 * -0.05);
        assert!((0..600).all(|f| own.at(Some(stairs(f)), true, Frame(300 + f), HZ) == Some(stairs(f))));

        let mut own = OwnFall::default();
        assert!((0..100).all(|f| own.at(Some(pos(0.0, down(f))), true, Frame(f), HZ).is_some()));
        assert_ne!(own.place(pos(0.0, -9.0)), pos(0.0, -9.0), "they fall");
        assert_eq!(own.at(Some(pos(0.0, -9.0)), false, Frame(100), HZ), Some(pos(0.0, -9.0)), "their place is here");
        assert_eq!((own.at(None, true, Frame(101), HZ), own.place(pos(0.0, -9.0))), (None, pos(0.0, -9.0)), "no body");
    }
}
