//! The bounded edit queue between WorldApi's handlers and the simulation thread (api.md 9.2 steps 4-5; app.md 2,
//! 3 step 2; shape agreed with @engine-architect).
//!
//! - API side: `submit` never blocks; a full queue answers `Full` with a retry time (`rate_limited`). It wakes the
//!   simulation thread through the hook pe-app gives at construction. `receipt` blocks only the API thread, until
//!   the ticket's receipt arrives or the deadline passes.
//! - Simulation side: `drain` takes at most `max` per tick, oldest first; it stamps each with the frame it
//!   simulates and submits it to agreement, which assigns the entry id; `settle` hands back that `TxId` and frame,
//!   or why it couldn't be submitted.
//! - The outcome, and the later final, refused or dropped status, come from the per-frame change record (the same
//!   one `watch` reads), not from here. Blob bytes go into the store on the API thread before `submit`.
//! - Receipts are kept until taken or for `RECEIPT_TTL`, so an abandoned ticket can't grow memory.
//! - The re-send backstop (api.md 9.4): `drain` takes a prepared re-send or follow-up from the change log ahead of
//!   fresh changes, so one edit a frame in order keeps the order; its receipt goes back to the log.
//! - The machine lane (api.md 7.1): `submit_machine`, for the build worker's `AttestBuild` and `BuildFailed`, drained
//!   ahead of everything else (an attestation has a deadline; nothing an API change depends on is a machine entry).
//!   No principal, no bucket, no `mine`, never re-sent.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use pe_core::ChainId;
use pe_seams::SubmitError;
use pe_seams::world_api::{Frame, TxId};
use pe_world::edit::Transaction;

/// The most changes waiting for the simulation thread [I].
pub const CAPACITY: usize = 256;
/// The most machine entries waiting [I]: one per pending script version is the normal case.
pub const MACHINE_CAPACITY: usize = 64;
/// How long a receipt waits to be taken.
pub const RECEIPT_TTL: Duration = Duration::from_secs(5);

/// One change for the simulation thread to stamp and submit.
#[derive(Clone, Debug, PartialEq)]
pub struct Submission {
    pub tx: Transaction,
    /// The frame it was resolved against, for pe-api's own reporting (the preconditions catch races at apply).
    pub base: Frame,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Ticket(pub u64);

/// What became of a ticket when the simulation thread drained it.
#[derive(Clone, Debug, PartialEq)]
pub enum Receipt {
    /// Submitted to agreement as entry `change`, stamped `frame`, at `seq` on `chain` (for final cuts' `includes`).
    Submitted { change: TxId, frame: Frame, chain: ChainId, seq: u64 },
    /// Not submitted: agreement's reason (S3 `submit`).
    Refused(SubmitError),
    /// Not submitted, for a reason of this machine's (pe-app's), and nothing was sent: a script commit while a player
    /// joins (app.md 4). The caller gets `unavailable` with this text.
    Unavailable(String),
}

/// The queue is full; try again after this long.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Full {
    pub retry_after: Duration,
}

/// What a waiting ticket is, until it settles.
enum Tag {
    /// A change submitted through the API: who submitted it (for `watch`'s `mine`), and what the backstop keeps.
    Fresh(crate::changes::Owner, Option<crate::changes::Kept>),
    /// A re-send of change `origin` (api.md 9.4).
    Resend { origin: TxId, op_back: Arc<[u32]> },
    /// A re-point follow-up.
    FollowUp,
    /// The machine's own entry (`submit_machine`).
    Machine,
}

struct Inner {
    next: u64,
    pending: VecDeque<(Ticket, Submission)>,
    machine: VecDeque<(Ticket, Submission)>,
    receipts: HashMap<Ticket, (Receipt, Instant)>,
    tags: HashMap<Ticket, Tag>,
    /// Why the queue was closed ([`EditQueue::close`]): every change from then on is answered with it.
    closed: Option<String>,
}

pub struct EditQueue {
    inner: Mutex<Inner>,
    settled: Condvar,
    capacity: usize,
    wake: Box<dyn Fn() + Send + Sync>,
    /// The change log every submitted change is tracked in, where its receipt is made, so final cuts decide it
    /// whether or not anyone takes the receipt (@chunks-reviewer's Low on c322084e). Set by `Api::new`.
    log: std::sync::OnceLock<std::sync::Arc<crate::changes::ChangeLog>>,
    before_code: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl EditQueue {
    /// A queue of `capacity` that calls `wake` (the simulation thread's waker) on every submit.
    pub fn new(capacity: usize, wake: impl Fn() + Send + Sync + 'static) -> Self {
        assert!(capacity > 0);
        EditQueue {
            inner: Mutex::new(Inner {
                next: 1,
                pending: VecDeque::new(),
                machine: VecDeque::new(),
                receipts: HashMap::new(),
                tags: HashMap::new(),
                closed: None,
            }),
            settled: Condvar::new(),
            capacity,
            wake: Box::new(wake),
            log: std::sync::OnceLock::new(),
            before_code: std::sync::OnceLock::new(),
        }
    }

    /// Calls `f` before each change that may start a script is handed over, a commit or this machine's vote for one, on
    /// the thread that submits it (the first given wins).
    pub fn before_code(&self, f: impl Fn() + Send + Sync + 'static) {
        let _ = self.before_code.set(Box::new(f));
    }

    fn code_comes(&self, tx: &Transaction) {
        use pe_world::edit::Op;
        if let Some(f) = self.before_code.get()
            && tx.ops.iter().any(|o| matches!(o, Op::CommitScript { .. } | Op::AttestBuild { .. }))
        {
            f();
        }
    }

    /// Tracks every submitted change in `log` from now on (the first log given wins).
    pub fn track_into(&self, log: std::sync::Arc<crate::changes::ChangeLog>) {
        let _ = self.log.set(log);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Closes the queue (the session ended, app.md 4.1): every change still waiting for the simulation thread, and
    /// every one submitted from now on, is answered `Unavailable(why)` at once, so no caller waits out its deadline.
    pub fn close(&self, why: &str) {
        let waiting: Vec<Ticket> = {
            let mut g = self.lock();
            g.closed = Some(why.to_string());
            let pending: Vec<Ticket> = g.pending.drain(..).map(|(t, _)| t).collect();
            pending.into_iter().chain(g.machine.drain(..).map(|(t, _)| t)).collect()
        };
        for t in waiting {
            self.settle(t, Receipt::Unavailable(why.to_string()));
        }
        self.settled.notify_all();
    }

    /// A ticket answered at once, when the queue is closed.
    fn closed_ticket(&self) -> Option<Ticket> {
        let (t, why) = {
            let mut g = self.lock();
            let why = g.closed.clone()?;
            let t = Ticket(g.next);
            g.next += 1;
            (t, why)
        };
        self.settle(t, Receipt::Unavailable(why));
        Some(t)
    }

    /// Hands a change to the simulation thread. Never blocks.
    pub fn submit(&self, s: Submission) -> Result<Ticket, Full> {
        self.submit_as(s, None)
    }

    /// `submit`, remembering who submitted it, so the change log can tell `watch` it is that caller's own.
    pub fn submit_as(&self, s: Submission, owner: Option<crate::changes::Owner>) -> Result<Ticket, Full> {
        self.submit_tagged(s, owner.map(|o| Tag::Fresh(o, None)))
    }

    /// `submit_as`, with what the re-send backstop keeps of the change (api.md 9.4).
    pub fn submit_kept(
        &self,
        s: Submission,
        owner: crate::changes::Owner,
        kept: crate::changes::Kept,
    ) -> Result<Ticket, Full> {
        self.submit_tagged(s, Some(Tag::Fresh(owner, Some(kept))))
    }

    /// The machine lane (api.md 7.1): the build worker's `AttestBuild` or `BuildFailed`, drained ahead of the
    /// backstop's re-sends and fresh changes. Never blocks; `Full` past [`MACHINE_CAPACITY`].
    pub fn submit_machine(&self, tx: Transaction) -> Result<Ticket, Full> {
        if let Some(t) = self.closed_ticket() {
            return Ok(t);
        }
        self.code_comes(&tx);
        let t = {
            let mut g = self.lock();
            if g.machine.len() >= MACHINE_CAPACITY {
                return Err(Full { retry_after: Duration::from_millis(50) });
            }
            let t = Ticket(g.next);
            g.next += 1;
            g.machine.push_back((t, Submission { tx, base: 0 }));
            g.tags.insert(t, Tag::Machine);
            t
        };
        (self.wake)();
        Ok(t)
    }

    fn submit_tagged(&self, s: Submission, tag: Option<Tag>) -> Result<Ticket, Full> {
        if let Some(t) = self.closed_ticket() {
            return Ok(t);
        }
        self.code_comes(&s.tx);
        let t = {
            let mut g = self.lock();
            if g.pending.len() >= self.capacity {
                // About one tick at 60 Hz drains a batch; ask for a short wait.
                return Err(Full { retry_after: Duration::from_millis(50) });
            }
            let t = Ticket(g.next);
            g.next += 1;
            g.pending.push_back((t, s));
            if let Some(tag) = tag {
                g.tags.insert(t, tag);
            }
            t
        };
        (self.wake)();
        Ok(t)
    }

    /// Simulation side: at most `max` waiting changes, oldest first: the machine's own entries, then the backstop's
    /// re-sends and follow-ups, then fresh changes.
    pub fn drain(&self, max: usize) -> Vec<(Ticket, Submission)> {
        let mut out = {
            let mut g = self.lock();
            let n = max.min(g.machine.len());
            g.machine.drain(..n).collect::<Vec<_>>()
        };
        if let Some(log) = self.log.get() {
            while out.len() < max {
                let Some(taken) = log.take(Instant::now()) else { break };
                let (sub, tag) = match taken {
                    crate::changes::Taken::Resend { origin, sub, op_back } => (sub, Tag::Resend { origin, op_back }),
                    crate::changes::Taken::FollowUp(sub) => (sub, Tag::FollowUp),
                };
                let mut g = self.lock();
                let t = Ticket(g.next);
                g.next += 1;
                g.tags.insert(t, tag);
                out.push((t, sub));
            }
        }
        let mut g = self.lock();
        let n = (max - out.len()).min(g.pending.len());
        out.extend(g.pending.drain(..n));
        out
    }

    /// Simulation side: what became of a drained ticket.
    pub fn settle(&self, t: Ticket, r: Receipt) {
        let tag = self.lock().tags.remove(&t);
        if let Some(log) = self.log.get() {
            match (&r, tag) {
                (Receipt::Submitted { change, frame, chain, seq }, Some(Tag::Resend { origin, op_back })) => {
                    let carrier = crate::resend::Carrier { entry: (*change).into(), chain: *chain, seq: *seq };
                    log.carried(origin, carrier, *frame, op_back);
                    return;
                }
                (Receipt::Refused(_) | Receipt::Unavailable(_), Some(Tag::Resend { origin, .. })) => {
                    log.resend_refused(origin);
                    return;
                }
                (Receipt::Submitted { change, frame, chain, seq }, Some(Tag::Fresh(owner, Some(kept)))) => {
                    log.track_own(*change, *chain, *seq, *frame, owner, kept);
                }
                (Receipt::Submitted { change, frame, chain, seq }, Some(Tag::Fresh(owner, None))) => {
                    log.track(*change, *chain, *seq, *frame, Some(owner));
                }
                (Receipt::Submitted { change, frame, chain, seq }, Some(Tag::FollowUp | Tag::Machine) | None) => {
                    log.track(*change, *chain, *seq, *frame, None);
                }
                (Receipt::Refused(_) | Receipt::Unavailable(_), _) => {}
            }
        }
        let now = Instant::now();
        let mut g = self.lock();
        g.receipts.retain(|_, (_, at)| now.duration_since(*at) < RECEIPT_TTL);
        g.receipts.insert(t, (r, now));
        drop(g);
        self.settled.notify_all();
    }

    /// API side: the ticket's receipt, waiting until `deadline`; `None` on timeout (or if it expired untaken).
    pub fn receipt(&self, t: Ticket, deadline: Instant) -> Option<Receipt> {
        let mut g = self.lock();
        loop {
            if let Some((r, _)) = g.receipts.remove(&t) {
                return Some(r);
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            g = self.settled.wait_timeout(g, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Changes waiting for the simulation thread.
    pub fn len(&self) -> usize {
        let g = self.lock();
        g.pending.len() + g.machine.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_world::edit::Actor;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn sub(label: &str) -> Submission {
        Submission {
            tx: Transaction {
                inline: vec![],
                actor: Actor::Person,
                label: Some(label.into()),
                preconditions: vec![],
                ops: vec![],
                blobs: vec![],
            },
            base: 4,
        }
    }

    /// A session's end (app.md 4.1): closing the queue answers the changes still waiting, a caller waiting for its
    /// receipt included, `Unavailable` at once, and every change submitted afterwards too; nothing is left to drain.
    #[test]
    fn a_closed_queue_answers_every_change_unavailable_at_once() {
        let q = Arc::new(EditQueue::new(8, || {}));
        let waiting = q.submit(sub("fresh")).unwrap();
        let machine = q.submit_machine(sub("attest").tx).unwrap();
        let qq = q.clone();
        let waiter = std::thread::spawn(move || qq.receipt(waiting, Instant::now() + Duration::from_secs(30)));
        std::thread::sleep(Duration::from_millis(50));
        let asked = Instant::now();
        q.close("the session ended");
        let unavailable = |r: Option<Receipt>| matches!(r, Some(Receipt::Unavailable(w)) if w == "the session ended");
        assert!(unavailable(waiter.join().unwrap()), "the waiting caller is answered");
        assert!(asked.elapsed() < Duration::from_secs(1), "at once: {:?}", asked.elapsed());
        assert!(unavailable(q.receipt(machine, Instant::now())), "the machine lane's too");
        assert_eq!(q.len(), 0);
        assert!(q.drain(8).is_empty(), "nothing reaches the simulation");
        let late = q.submit(sub("after")).expect("answered, not refused as full");
        assert!(unavailable(q.receipt(late, Instant::now())));
        let late = q.submit_machine(sub("after").tx).unwrap();
        assert!(unavailable(q.receipt(late, Instant::now())));
        assert!(q.drain(8).is_empty());
    }

    /// Who asked hears of each change that may start a script, before the simulation can have it. Of no other.
    #[test]
    fn code_is_told_before_it_is_handed_over() {
        use pe_world::edit::{AssetTarget, Op};
        let q = Arc::new(EditQueue::new(8, || {}));
        let told = Arc::new(Mutex::new(Vec::new()));
        let (t, weak) = (told.clone(), Arc::downgrade(&q));
        q.before_code(move || t.lock().unwrap().push(weak.upgrade().unwrap().len()));
        let with = |op| {
            let mut s = sub("code");
            s.tx.ops.push(op);
            s
        };
        let h = pe_core::Hash([1; 32]);
        q.submit(sub("fresh")).unwrap();
        assert!(told.lock().unwrap().is_empty());
        q.submit(with(Op::commit_script(AssetTarget::New(0), None, vec![].into(), h, h, h, 0))).unwrap();
        q.submit_machine(with(Op::AttestBuild { script: [1; 32], version: h, module: h }).tx).unwrap();
        assert_eq!(*told.lock().unwrap(), [1, 2], "each while it isn't in the queue yet");
    }

    #[test]
    fn the_machine_lane_drains_first_and_is_nobodys() {
        let q = EditQueue::new(8, || {});
        q.submit(sub("fresh")).unwrap();
        let m = q.submit_machine(sub("attest").tx).unwrap();
        assert_eq!(q.len(), 2);
        let got = q.drain(2);
        let labels: Vec<_> = got.iter().map(|(_, s)| s.tx.label.clone().unwrap()).collect();
        assert_eq!((got[0].0, labels), (m, vec!["attest".to_string(), "fresh".to_string()]));
        // Its own bound, apart from the API's.
        for _ in 0..MACHINE_CAPACITY {
            q.submit_machine(sub("x").tx).unwrap();
        }
        assert!(q.submit_machine(sub("x").tx).is_err());
        assert!(q.submit(sub("fresh")).is_ok());
    }

    #[test]
    fn submit_drain_settle_receipt_across_threads() {
        let woken = Arc::new(AtomicUsize::new(0));
        let w = woken.clone();
        let q = Arc::new(EditQueue::new(8, move || {
            w.fetch_add(1, Ordering::SeqCst);
        }));
        let a = q.submit(sub("a")).unwrap();
        let b = q.submit(sub("b")).unwrap();
        assert_eq!(woken.load(Ordering::SeqCst), 2);
        // The simulation thread drains a bounded batch, oldest first, and settles later.
        let sim = {
            let q = q.clone();
            std::thread::spawn(move || {
                let got = q.drain(1);
                assert_eq!(got[0].1.tx.label.as_deref(), Some("a"));
                std::thread::sleep(Duration::from_millis(30));
                q.settle(
                    got[0].0,
                    Receipt::Submitted {
                        change: TxId([9; 32]),
                        frame: 5,
                        chain: ChainId(pe_core::Hash([1; 32])),
                        seq: 2,
                    },
                );
            })
        };
        let r = q.receipt(a, Instant::now() + Duration::from_secs(5));
        assert_eq!(
            r,
            Some(Receipt::Submitted {
                change: TxId([9; 32]),
                frame: 5,
                chain: ChainId(pe_core::Hash([1; 32])),
                seq: 2
            })
        );
        sim.join().unwrap();
        assert_eq!(q.len(), 1);
        // Not settled: the wait ends at its deadline.
        assert_eq!(q.receipt(b, Instant::now() + Duration::from_millis(20)), None);
        q.drain(10);
        q.settle(b, Receipt::Refused(SubmitError::TooLate));
        assert_eq!(q.receipt(b, Instant::now()), Some(Receipt::Refused(SubmitError::TooLate)));
        // Taken once.
        assert_eq!(q.receipt(b, Instant::now()), None);
    }

    #[test]
    fn a_full_queue_answers_with_a_retry_time() {
        let q = EditQueue::new(2, || {});
        q.submit(sub("1")).unwrap();
        q.submit(sub("2")).unwrap();
        let e = q.submit(sub("3")).unwrap_err();
        assert!(e.retry_after > Duration::ZERO);
        q.drain(1);
        assert!(q.submit(sub("3")).is_ok());
    }
}
