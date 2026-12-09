//! This machine's re-simulations, for the re-sim frame budget (replica.md 4.4; the user's direction of 2026-11-30):
//! the predictor that decides whether a rollback fits inline (R1), and the records a debug display reads (R4,
//! [`pe_seams::ResimReport`]).
//!
//! **The predictor.** A rollback costs a restore plus about one ordinary frame per frame re-stepped: the cut frames it
//! crosses add little, since a re-step doesn't take their roots again [V, `restore.rs`'s
//! `measure_resim_costs_on_the_ball_pit`, 2026-12-01: at 500 balls a restore of about 5 ms and a re-step of about
//! 1.1 ms on the PC]. So it keeps two running means, taken with this machine's clock at every restore and every
//! re-step: `restore + frames x step`. They are this machine's own and never in any agreed state.
//!
//! **The records.** One [`Resim`] per rollback re-stepped on the driver's thread, from the restore until the live line
//! is back where it was, with a yield each time the driver's call ended first (its budget spent, the present moved
//! on); and one per re-run job, from its start until it ends, with a yield each advance it ran. A later rollback, a
//! replay or an import ends an open one unfinished.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use pe_seams::{Frame, LateChange, Resim, ResimReport, ResimRunning};

/// The most records kept between two reports: a driver that never asks loses the oldest.
pub const KEPT: usize = 1024;

/// A running mean that weighs the newest sample 1/16: about the last second of rollbacks at a few a frame.
#[derive(Clone, Copy, Debug, Default)]
struct Mean(Option<f64>);

impl Mean {
    fn add(&mut self, x: f64) {
        self.0 = Some(self.0.map_or(x, |m| m + (x - m) / 16.0));
    }

    fn ns(self) -> Option<u64> {
        self.0.map(|m| m.max(0.0) as u64)
    }
}

/// A rollback being re-stepped on the driver's thread.
#[derive(Debug)]
struct Open {
    from: Frame,
    /// Where the live line was before it: the re-steps end there.
    target: Frame,
    frames: u64,
    ns: u64,
    objects: u32,
    yields: Vec<(u64, Duration)>,
}

/// A re-run job, as the live thread sees it.
#[derive(Debug)]
struct OpenJob {
    from: Frame,
    frame: Frame,
    started: Instant,
    objects: u32,
    yields: Vec<(u64, Duration)>,
}

/// The predictor and the records ([`crate::ReplicaImpl`] keeps one).
#[derive(Debug, Default)]
pub struct Resims {
    restore: Mean,
    step: Mean,
    budget: Option<Duration>,
    open: Option<Open>,
    job: Option<OpenJob>,
    ended: VecDeque<Resim>,
    late: VecDeque<LateChange>,
    present: Frame,
    swaps: VecDeque<Duration>,
    swaps_total: u64,
    swap_ns_max: u64,
}

/// Keeps the newest [`KEPT`]: the oldest goes first (@engine-architect's nit: a ring, not a shift).
fn push<T>(v: &mut VecDeque<T>, x: T) {
    if v.len() >= KEPT {
        v.pop_front();
    }
    v.push_back(x);
}

impl Resims {
    pub fn set_budget(&mut self, budget: Option<Duration>) {
        self.budget = budget;
    }

    pub fn budget(&self) -> Option<Duration> {
        self.budget
    }

    /// Start values for the means, kept until this machine has measured its own (a test's, or figures measured
    /// elsewhere).
    pub fn seed(&mut self, restore: Duration, step: Duration) {
        self.restore.0.get_or_insert(restore.as_nanos() as f64);
        self.step.0.get_or_insert(step.as_nanos() as f64);
    }

    /// A re-run job's swap installed, taking `took` on the driver's thread.
    pub fn swapped(&mut self, took: Duration) {
        push(&mut self.swaps, took);
        self.swaps_total += 1;
        self.swap_ns_max = self.swap_ns_max.max(u64::try_from(took.as_nanos()).unwrap_or(u64::MAX));
    }

    /// The swaps so far, and the longest's time on the driver's thread in nanoseconds.
    pub fn swap_totals(&self) -> (u64, u64) {
        (self.swaps_total, self.swap_ns_max)
    }

    /// What a rollback re-stepping `frames` frames is predicted to cost here, once both means are known.
    pub fn predict(&self, frames: u64) -> Option<Duration> {
        let (restore, step) = (self.restore.0?, self.step.0?);
        let ns = restore + step * frames as f64;
        Some(Duration::from_nanos(ns.max(0.0) as u64))
    }

    /// Whether such a rollback stays inline: always without a budget, and while the costs are unknown; otherwise only
    /// when its prediction fits the budget.
    pub fn fits_inline(&self, frames: u64) -> bool {
        match (self.budget, self.predict(frames)) {
            (Some(budget), Some(predicted)) => predicted <= budget,
            _ => true,
        }
    }

    /// A late change at `frame`, reported in an advance to `present`.
    pub fn late(&mut self, frame: Frame, present: Frame) {
        self.present = self.present.max(present);
        push(&mut self.late, LateChange { frame, behind: present.0.saturating_sub(frame.0) });
    }

    /// The live line restored the keyframe at `k` in `restore`, going back from `target`, the frame it had reached;
    /// `objects` are the restored state's awake bodies. An open rollback ends unfinished.
    pub fn rolled_back(&mut self, k: Frame, target: Frame, restore: Duration, objects: u32) {
        self.restore.add(restore.as_nanos() as f64);
        self.end_open(false);
        let ns = u64::try_from(restore.as_nanos()).unwrap_or(u64::MAX);
        self.open = Some(Open { from: k, target, frames: 0, ns, objects, yields: Vec::new() });
    }

    /// One frame re-stepped on the live line in `took`, with `objects` awake bodies after it.
    pub fn restepped(&mut self, took: Duration, objects: u32) {
        self.step.add(took.as_nanos() as f64);
        if let Some(o) = &mut self.open {
            o.frames += 1;
            o.ns = o.ns.saturating_add(u64::try_from(took.as_nanos()).unwrap_or(u64::MAX));
            o.objects = o.objects.max(objects);
        }
    }

    /// A replay, an import or a cancelled history ended the open rollback unfinished.
    pub fn cut_short(&mut self) {
        self.end_open(false);
    }

    fn end_open(&mut self, finished: bool) {
        if let Some(o) = self.open.take() {
            let took = Duration::from_nanos(o.ns);
            let resim = Resim {
                from: o.from,
                frames: o.frames,
                on_thread: false,
                took,
                objects: o.objects,
                yields: o.yields,
                finished,
            };
            push(&mut self.ended, resim);
        }
    }

    /// The end of an advance to `present`, the live line at `frame`, and the re-run job (its base and frame) if one
    /// runs (`threaded`: on a thread of its own), `live_objects` the live world's awake bodies.
    pub fn advanced(
        &mut self,
        present: Frame,
        frame: Frame,
        job: Option<(Frame, Frame)>,
        threaded: bool,
        live_objects: u32,
    ) {
        self.present = self.present.max(present);
        if let Some(o) = &mut self.open {
            if frame >= o.target {
                self.end_open(true);
            } else {
                o.yields.push((o.frames, Duration::from_nanos(o.ns)));
            }
        }
        match (&mut self.job, job) {
            (Some(j), Some((base, at))) if j.from == base => {
                j.frame = j.frame.max(at);
                j.yields.push((j.frame.0.saturating_sub(j.from.0), j.started.elapsed()));
            }
            (_, job) => {
                self.end_job(threaded, true);
                if let Some((base, at)) = job {
                    let started = Instant::now();
                    self.job =
                        Some(OpenJob { from: base, frame: at, started, objects: live_objects, yields: Vec::new() });
                }
            }
        }
    }

    /// The running job dropped without a swap (missed, lost, cancelled, or an inline rollback covered it): its record
    /// ends unfinished (@engine-architect's L1 on Part 1), not at the next advance as a finished one.
    pub fn job_dropped(&mut self, threaded: bool) {
        self.end_job(threaded, false);
    }

    fn end_job(&mut self, threaded: bool, finished: bool) {
        if let Some(j) = self.job.take() {
            let resim = Resim {
                from: j.from,
                frames: j.frame.0.saturating_sub(j.from.0),
                on_thread: threaded,
                took: j.started.elapsed(),
                objects: j.objects,
                // The last advance's yield is its end, not a yield.
                yields: j.yields[..j.yields.len().saturating_sub(1)].to_vec(),
                finished,
            };
            push(&mut self.ended, resim);
        }
    }

    /// The records since the last call, and what is under way (the live line at `frame`).
    pub fn report(&mut self, frame: Frame, threaded: bool) -> ResimReport {
        let mut running = Vec::new();
        if let Some(o) = &self.open {
            running.push(ResimRunning {
                on_thread: false,
                behind: self.present.0.saturating_sub(frame.0),
                objects: o.objects,
            });
        }
        if let Some(j) = &self.job {
            let behind = self.present.0.saturating_sub(j.frame.0);
            running.push(ResimRunning { on_thread: threaded, behind, objects: j.objects });
        }
        ResimReport {
            ended: std::mem::take(&mut self.ended).into(),
            running,
            late: std::mem::take(&mut self.late).into(),
            restore_ns: self.restore.ns(),
            step_ns: self.step.ns(),
            routing: pe_seams::ResimRouting::default(),
            swaps: std::mem::take(&mut self.swaps).into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn the_prediction_is_the_restore_and_a_step_per_frame_and_fits_only_within_the_budget() {
        let mut r = Resims::default();
        assert!(r.fits_inline(1_000), "costs unknown: inline");
        r.rolled_back(Frame(10), Frame(20), 5 * MS, 3);
        for _ in 0..10 {
            r.restepped(MS, 4);
        }
        assert_eq!(r.predict(3), Some(8 * MS));
        assert!(r.fits_inline(100), "no budget: inline");
        r.set_budget(Some(8 * MS));
        assert!(r.fits_inline(3) && !r.fits_inline(4));
    }

    #[test]
    fn an_inline_rollback_yields_each_call_it_isn_t_back_and_ends_finished() {
        let mut r = Resims::default();
        r.late(Frame(10), Frame(20));
        r.rolled_back(Frame(8), Frame(20), 2 * MS, 3);
        for _ in 0..5 {
            r.restepped(MS, 7);
        }
        r.advanced(Frame(21), Frame(13), None, false, 0);
        let running = r.report(Frame(13), false);
        assert_eq!(running.running, vec![ResimRunning { on_thread: false, behind: 8, objects: 7 }]);
        assert_eq!(running.late, vec![LateChange { frame: Frame(10), behind: 10 }]);
        for _ in 0..7 {
            r.restepped(MS, 2);
        }
        r.advanced(Frame(22), Frame(22), None, false, 0);
        let done = r.report(Frame(22), false);
        assert!(done.running.is_empty());
        let e = &done.ended[0];
        assert_eq!(
            (e.from, e.frames, e.on_thread, e.took, e.objects, e.finished),
            (Frame(8), 12, false, 14 * MS, 7, true)
        );
        assert_eq!(e.yields, vec![(5, 7 * MS)]);
    }

    #[test]
    fn a_later_rollback_ends_the_open_one_unfinished() {
        let mut r = Resims::default();
        r.rolled_back(Frame(8), Frame(20), MS, 1);
        r.restepped(MS, 1);
        r.rolled_back(Frame(5), Frame(20), MS, 1);
        let rep = r.report(Frame(5), false);
        assert_eq!(rep.ended.len(), 1);
        assert!(!rep.ended[0].finished);
        assert_eq!(rep.ended[0].frames, 1);
    }

    /// @engine-architect's L1 on Part 1: a job dropped without a swap ends its record unfinished, at once.
    #[test]
    fn a_dropped_job_ends_its_record_unfinished() {
        let mut r = Resims::default();
        r.advanced(Frame(100), Frame(100), Some((Frame(40), Frame(60))), true, 9);
        r.job_dropped(true);
        r.advanced(Frame(101), Frame(101), None, true, 9);
        let rep = r.report(Frame(101), true);
        assert_eq!(rep.ended.len(), 1, "{:?}", rep.ended);
        assert!(!rep.ended[0].finished);
        assert!(rep.running.is_empty());
    }

    /// The records' cap keeps the newest.
    #[test]
    fn the_records_keep_the_newest_at_the_cap() {
        let mut r = Resims::default();
        for f in 0..KEPT as u64 + 3 {
            r.late(Frame(f), Frame(f + 1));
        }
        let rep = r.report(Frame(0), false);
        assert_eq!(rep.late.len(), KEPT);
        assert_eq!(rep.late[0].frame, Frame(3));
    }

    #[test]
    fn a_job_is_one_record_from_its_start_to_its_end() {
        let mut r = Resims::default();
        r.advanced(Frame(100), Frame(100), Some((Frame(40), Frame(40))), true, 9);
        r.advanced(Frame(101), Frame(101), Some((Frame(40), Frame(70))), true, 2);
        let rep = r.report(Frame(101), true);
        assert_eq!(rep.running, vec![ResimRunning { on_thread: true, behind: 31, objects: 9 }]);
        r.advanced(Frame(102), Frame(102), Some((Frame(40), Frame(96))), true, 2);
        r.advanced(Frame(103), Frame(103), None, true, 2);
        let e = &r.report(Frame(103), true).ended[0];
        assert_eq!((e.from, e.frames, e.on_thread, e.objects, e.finished), (Frame(40), 56, true, 9, true));
        assert_eq!(
            e.yields.iter().map(|y| y.0).collect::<Vec<_>>(),
            vec![30],
            "one yield per advance it ran, the last its end"
        );
    }
}
