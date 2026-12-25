//! (Regions, step 4) Places that are here, and in which time stood still until somebody came, get the minute they missed beside the game
//! ([`pe_seams::Places::wake_here`]): on one thread, the first first. In a test of a session on scripted time, in the tick.

use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};

use pe_seams::{Places, Sealed, WakePlace};

/// How many are begun in one tick at most.
const AT_ONCE: usize = 4;

#[derive(Default)]
pub struct Waking {
    inline: bool,
    thread: Option<(Sender<WakePlace>, Receiver<Option<Sealed>>)>,
}

impl Waking {
    pub fn inline() -> Waking {
        Waking { inline: true, thread: None }
    }

    /// Each tick, after the replica's.
    pub fn step(&mut self, places: &mut dyn Places) {
        let jobs = places.wake_here(AT_ONCE);
        if self.inline {
            for job in jobs {
                put_in(places, job());
            }
            return;
        }
        for job in jobs {
            // Begun with the first one, and anew if it died.
            let begun = self.thread.get_or_insert_with(begin);
            if let Err(e) = begun.0.send(job) {
                let again = begin();
                let _ = again.0.send(e.0);
                self.thread = Some(again);
            }
        }
        while let Some((_, woken)) = &self.thread {
            match woken.try_recv() {
                Ok(w) => put_in(places, w),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => self.thread = None,
            }
        }
    }
}

fn put_in(places: &mut dyn Places, woken: Option<Sealed>) {
    if let Some(woken) = woken
        && let Err(e) = places.put_in(woken)
    {
        crate::err!("regions: a place that woke here couldn't go in: {e:?}");
    }
}

fn begin() -> (Sender<WakePlace>, Receiver<Option<Sealed>>) {
    let (to, jobs) = channel::<WakePlace>();
    let (says, back) = channel();
    let run = move || {
        crate::world::lower_priority();
        while let Ok(job) = jobs.recv() {
            if says.send(job()).is_err() {
                break;
            }
        }
    };
    // Without a thread the jobs' sender finds nobody there, and the next one is tried anew.
    let _ = std::thread::Builder::new().name("pe-wake".into()).spawn(run);
    (to, back)
}
