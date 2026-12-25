//! How many stream bytes quinn may hold of one link (transport.md 4.2, quinn's `send_window`), sans-IO. All that the peer hasn't
//! acknowledged counts, so a fixed one lets no more than itself through in a round trip: at 64 KiB and 120 ms a
//! world came at 0.5 MB/s, whatever the line carries.
//!
//! It follows the line, and never builds a queue that a player's hands and voice would wait in (@engine-architect, @design-reviewer):
//! - **It starts at `W_send`** and doubles each round trip in which it was used up, until the delay guard shuts for the first time.
//! - **A queue, or a silent link, takes it back to `W_send`** in the same step. The controller's own window is no help
//!   there: Cubic gives way to loss alone, and a deep buffer loses nothing.
//! - **From then on it grows by a quarter** each round trip, while the guard is open.
//! - **At most `W_send` past the controller's window,** which is what may wait unsent in quinn, and at most `W_send_most`.

use std::time::Duration;

use pe_seams::HostTime;

/// So long unused, it starts at `W_send` again: what comes next doesn't go out all at once.
const UNUSED: Duration = Duration::from_secs(2);

/// What a link is like now.
#[derive(Clone, Copy, Debug)]
pub struct Line {
    pub srtt: Duration,
    /// The congestion controller's window.
    pub cwnd: u64,
    /// No queue worth speaking of stands on it, and it isn't silent.
    pub open: bool,
    /// Stream bytes wait for room.
    pub full: bool,
}

#[derive(Debug)]
pub struct Window {
    least: u64,
    most: u64,
    now: u64,
    /// The guard has shut on this link before.
    shut: bool,
    grew: HostTime,
    used: HostTime,
}

impl Window {
    pub fn new(least: u64, most: u64) -> Self {
        Self {
            least,
            most: most.max(least),
            now: least,
            shut: false,
            grew: HostTime(i64::MIN),
            used: HostTime(i64::MIN),
        }
    }

    /// How many bytes it is from now on.
    pub fn step(&mut self, now: HostTime, line: Line) -> u64 {
        // Whether or not anything waits: what comes now is written right after this, with whatever window it finds (@design-reviewer).
        if now >= self.used.plus(UNUSED) {
            (self.now, self.grew) = (self.least, now);
        }
        if !line.open {
            (self.shut, self.grew) = (true, now);
            self.now = self.least;
        } else if line.full && now >= self.grew.plus(line.srtt.max(Duration::from_millis(1))) {
            self.now += if self.shut { self.now / 4 } else { self.now };
            self.grew = now;
        }
        if line.full {
            self.used = now;
        }
        self.now = self.now.min(line.cwnd.saturating_add(self.least)).min(self.most).max(self.least);
        self.now
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const K: u64 = 1024;

    fn ms(n: i64) -> HostTime {
        HostTime(n * 1_000_000)
    }

    fn line(open: bool, full: bool) -> Line {
        Line { srtt: Duration::from_millis(100), cwnd: 100 << 20, open, full }
    }

    /// In a round trip each: twice as much until the guard shuts, `W_send` at once then, and a quarter more after that.
    #[test]
    fn it_doubles_until_the_guard_shuts_and_then_grows_by_a_quarter() {
        let mut w = Window::new(64 * K, 8 << 20);
        let at = |w: &mut Window, t: i64, open: bool| w.step(ms(t), line(open, true));
        assert_eq!([0, 50, 100, 150, 200, 300].map(|t| at(&mut w, t, true) / K), [64, 64, 128, 128, 256, 512]);
        assert_eq!(at(&mut w, 310, false), 64 * K);
        assert_eq!([320, 409, 410, 510, 610].map(|t| at(&mut w, t, true) / K), [64, 64, 80, 100, 125]);
        assert_eq!((7..80).map(|n| at(&mut w, n * 100 + 10, true)).max(), Some(8 << 20), "and no further");
    }

    /// It stays where it is while nothing waits for room, and starts over after two seconds of that.
    #[test]
    fn it_grows_only_while_it_is_used_up() {
        let mut w = Window::new(64 * K, 8 << 20);
        assert_eq!((0..100).map(|n| w.step(ms(n * 100), line(true, false))).max(), Some(64 * K));
        for n in 100..104 {
            w.step(ms(n * 100), line(true, true));
        }
        assert_eq!(w.step(ms(11_000), line(true, false)), 512 * K);
        assert_eq!(w.step(ms(12_200), line(true, true)), 1024 * K, "a short break changes nothing");
        assert_eq!(w.step(ms(14_300), line(true, false)), 64 * K, "a long one does, before anything new is written");
        assert_eq!([14_310, 14_410].map(|t| w.step(ms(t), line(true, true)) / K), [64, 128]);
    }

    /// Past what the controller lets out, no more than `W_send` may wait.
    #[test]
    fn it_stays_near_the_controller_s_window() {
        let mut w = Window::new(64 * K, 8 << 20);
        let small = Line { cwnd: 100 * K, ..line(true, true) };
        assert_eq!((0..20).map(|n| w.step(ms(n * 100), small)).max(), Some(164 * K));
        assert_eq!(w.step(ms(2_001), Line { cwnd: 3 * K, ..small }), 67 * K, "as soon as that is cut");
        assert_eq!(w.step(ms(2_002), Line { cwnd: 0, ..small }), 64 * K);
    }

    /// With the same bounds it is what it was: fixed.
    #[test]
    fn it_can_be_kept_fixed() {
        let mut w = Window::new(64 * K, 64 * K);
        assert_eq!((0..20).map(|n| w.step(ms(n * 100), line(true, true))).max(), Some(64 * K));
    }
}
