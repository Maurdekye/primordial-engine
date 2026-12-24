//! The worlds that lists are being read from, page by page (api.md 5.2). Every page of a list is of one state, and
//! pe-app drops the states it keeps as soon as a rollback changes them: with several players, within a few frames. So
//! the API keeps the one a list was cut in itself, until nobody has asked for the next page for [`KEEP`].

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use pe_seams::world_api::ConnectionId;
use pe_world::WorldSnapshot;

/// How long after a page the next one can still be asked for: an agent thinks in between.
pub const KEEP: Duration = Duration::from_secs(60);
/// The lists one connection can be reading at once.
pub const LISTS: usize = 4;

/// How far a list was read. One more than [`LISTS`], and the first of these goes, of equal ones the one asked for
/// longest ago: most queries are cut and nobody wants their second page.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Read {
    /// Only a repeated request still needs it.
    ToItsEnd,
    ItsFirstPage,
    Further,
}

struct Held {
    key: u64,
    by: ConnectionId,
    world: Arc<WorldSnapshot>,
    read: Read,
    until: Instant,
}

#[derive(Default)]
struct Lists {
    last: u64,
    /// The one asked for last at the end, so the first to run out is the first.
    held: Vec<Held>,
    /// Whether a thread is waiting to give them up ([`Pages::run_out`]).
    waiting: bool,
}

/// The lists being read.
pub struct Pages {
    lists: Arc<Mutex<Lists>>,
    keep: Duration,
}

impl Default for Pages {
    fn default() -> Pages {
        Pages { lists: Arc::default(), keep: KEEP }
    }
}

fn lock(lists: &Mutex<Lists>) -> MutexGuard<'_, Lists> {
    lists.lock().unwrap_or_else(|e| e.into_inner())
}

impl Pages {
    /// The world of `by`'s list `key`, unless it was given up. Another connection's is none of its business.
    pub fn world(&self, key: u64, by: ConnectionId, now: Instant) -> Option<Arc<WorldSnapshot>> {
        let g = lock(&self.lists);
        g.held.iter().find(|h| h.key == key && h.by == by && now < h.until).map(|h| h.world.clone())
    }

    /// `by` was given a page of `world`, with `more` after it or not: of its list `list`, or the first of a new one. Keeps
    /// the world for the next page, and gives the list's key.
    pub fn keep(
        &self,
        by: ConnectionId,
        list: Option<u64>,
        world: &Arc<WorldSnapshot>,
        more: bool,
        now: Instant,
    ) -> u64 {
        let mut g = lock(&self.lists);
        let key = list.unwrap_or_else(|| {
            g.last += 1;
            g.last
        });
        // Dropped after the lock: a world's last copy takes time.
        let _again: Vec<_> = g.held.extract_if(.., |h| h.key == key).collect();
        let mine = || g.held.iter().enumerate().filter(|(_, h)| h.by == by);
        let over = mine().min_by_key(|(_, h)| h.read).filter(|_| mine().count() >= LISTS).map(|(n, _)| n);
        let _over = over.map(|n| g.held.remove(n));
        let read = match (more, list) {
            (false, _) => Read::ToItsEnd,
            (true, None) => Read::ItsFirstPage,
            (true, Some(_)) => Read::Further,
        };
        g.held.push(Held { key, by, world: world.clone(), read, until: now + self.keep });
        if !g.waiting {
            g.waiting = self.run_out();
        }
        drop(g);
        key
    }

    /// Starts a thread that gives up each list as it runs out, and ends with the last: nobody may ask for anything again,
    /// and a world held for long grows towards a full copy. Whether it started; if not, the next page tries again.
    fn run_out(&self) -> bool {
        let lists = Arc::downgrade(&self.lists);
        let run = move || {
            // The API may go before its lists do.
            while let Some(lists) = lists.upgrade() {
                let mut g = lock(&lists);
                let now = Instant::now();
                let over: Vec<_> = g.held.extract_if(.., |h| now >= h.until).collect();
                let next = g.held.iter().map(|h| h.until).min();
                g.waiting = next.is_some();
                drop(g);
                drop((over, lists));
                let Some(next) = next else { return };
                std::thread::sleep(next.saturating_duration_since(now));
            }
        };
        std::thread::Builder::new().name("api-lists".into()).spawn(run).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn world() -> Arc<WorldSnapshot> {
        pe_world::World::new(1, pe_world::BlobStore::default()).snapshot(pe_core::Frame(0))
    }

    const ME: ConnectionId = ConnectionId(1);

    /// A list is kept for [`KEEP`] from its last page, not from its first; and its world goes then though nobody asks
    /// for anything any more. Red without the thread.
    #[test]
    fn a_list_nobody_goes_on_with_is_given_up() {
        let (p, w, t) = (Pages::default(), world(), Instant::now());
        let list = p.keep(ME, None, &w, true, t);
        let later = t + KEEP - Duration::from_secs(1);
        assert_eq!(p.keep(ME, Some(list), &w, true, later), list, "one key for all its pages");
        assert!(p.world(list, ME, later + KEEP - Duration::from_secs(1)).is_some());
        assert!(p.world(list, ME, later + KEEP).is_none());

        let (p, w) = (Pages { keep: Duration::from_millis(50), ..Default::default() }, world());
        // The second time, the first one's thread has ended.
        for _ in 0..2 {
            p.keep(ME, None, &w, true, Instant::now());
            let end = Instant::now() + Duration::from_secs(20);
            while Arc::strong_count(&w) > 1 || lock(&p.lists).waiting {
                assert!(Instant::now() < end, "its world is still held");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    /// Past [`LISTS`], the list somebody is reading outlasts those of which only the first page was wanted, and one read
    /// to its end goes first. Another connection has its own. Red with the one asked for longest ago given up.
    #[test]
    fn the_list_being_read_stays() {
        let (p, w, t) = (Pages::default(), world(), Instant::now());
        let new = || p.keep(ME, None, &w, true, t);
        let there = |list| p.world(list, ME, t).is_some();
        let (long, done) = (new(), new());
        p.keep(ME, Some(long), &w, true, t);
        let (a, b) = (new(), new());
        p.keep(ME, Some(done), &w, false, t);
        let other = p.keep(ConnectionId(2), None, &w, true, t);
        let c = new();
        assert_eq!([long, done, a, b, c].map(there), [true, false, true, true, true]);
        let d = new();
        assert_eq!([long, a, b, c, d].map(there), [true, false, true, true, true]);
        assert!(!there(other) && p.world(other, ConnectionId(2), t).is_some());
    }
}
