//! Claims count only as far as they are plausible (agreement.md 3; the coordinator's ruling, after
//! @fable-reviewer): the own budget in `submit`, implausible chains, and the halving memory.

use super::*;

/// The world's clock at 60 Hz until host time `t0`, then 120 Hz, frames continuous across the change. Each phase ticks
/// through [`At`], which reads the phase's rate.
struct StepClock {
    t0: i64,
}

impl StepClock {
    const F0: u64 = 1_800;

    fn frame_at(&self, now: HostTime) -> Frame {
        if now.0 < self.t0 {
            Frame((now.0 as i128 * 60 / SEC as i128) as u64)
        } else {
            Frame(Self::F0 + ((now.0 - self.t0) as i128 * 120 / SEC as i128) as u64)
        }
    }

    fn host_time_of(&self, frame: Frame) -> HostTime {
        if frame.0 < Self::F0 {
            HostTime(((frame.0 as i128 * SEC as i128 + 59) / 60) as i64)
        } else {
            HostTime(self.t0 + (((frame.0 - Self::F0) as i128 * SEC as i128 + 119) / 120) as i64)
        }
    }
}

/// [`StepClock`] at one rate, for the ticks of each phase.
struct At<'a>(&'a StepClock, u32);

impl FrameClock for At<'_> {
    fn rate_hz(&self) -> u32 {
        self.1
    }
    fn frame_at(&self, now: HostTime) -> Option<Frame> {
        (now.0 >= 0).then(|| self.0.frame_at(now))
    }
    fn host_time_of(&self, frame: Frame) -> HostTime {
        self.0.host_time_of(frame)
    }
}

/// The honest author's side of the rate-change test: what it has signed and sent.
struct Signer {
    b: EntryBuilder,
    sent: u64,
    first: Option<Frame>,
    last: Frame,
}

impl Signer {
    /// Ticks `node` at frame `f`'s host time at `rate`, then sends entries stamped `f` until `due` are out.
    fn send(&mut self, keys: &TestKeys, node: &mut Node, step: &StepClock, f: u64, due: u64, rate: u32) {
        use crate::codec::{Wire, encode};
        let at = step.host_time_of(Frame(f));
        let _ = node.tick(at, &At(step, rate));
        while self.sent < due {
            let e = self.b.next(Class::Input, Frame(f), Bytes::from_static(b"x"));
            self.sent += 1;
            self.first.get_or_insert(Frame(f));
            self.last = Frame(f);
            let _ = node.receive(keys.key(1), Lane::Action, &encode(&Wire::Entries(vec![e])), at);
        }
    }
}

/// @chunks-reviewer's Low on the anchor: an honest chain signed at its full budget for 30 s at 60 Hz, then judged at
/// 120 Hz. Against its first entry the span fails the 120 Hz allowance (asserted here, so the test isn't vacuous), but
/// the span check starts again at the rate change, so the chain is never implausible.
#[test]
fn an_honest_full_budget_chain_across_a_rate_change_is_never_implausible() {
    let (keys, mut node, _) = lone_node(8);
    let cfg = NodeConfig::new(LineId::origin(), keys.sorted_keys(), genesis_cut());
    let (b60, b120) = (cfg.rate_budget(60), cfg.rate_budget(120));
    let step = StepClock { t0: 30 * SEC };
    let mut s = Signer { b: EntryBuilder::new(&keys, 1), sent: 0, first: None, last: Frame(0) };
    // 30 s at 60 Hz: the burst, then the rate per frame, as an honest submit's bucket allows.
    for f in 0..StepClock::F0 {
        let due = b60.burst as u64 + (b60.per_s / 60.0 * f as f64) as u64;
        s.send(&keys, &mut node, &step, f, due, 60);
    }
    let at_change = s.sent;
    // 2 s at 120 Hz, at the new rate per frame.
    for f in StepClock::F0..StepClock::F0 + 240 {
        let due = at_change + (b120.per_s / 120.0 * (f - StepClock::F0) as f64) as u64;
        s.send(&keys, &mut node, &step, f, due, 120);
    }
    // Without the restart at the change, the span from the first entry fails the 120 Hz allowance.
    let span = s.last.0 - s.first.unwrap().0;
    let allowed = b120.per_s / 120.0 * span as f64 + 2.0 * b120.burst as f64;
    assert!((s.sent - 1) as f64 > allowed, "not a test: {} entries over {span} frames fit {allowed}", s.sent - 1);
    assert_eq!(node.implausible(&keys.key(1)), 0, "an honest chain across a rate change was found implausible");
    assert_eq!(node.deferred_entries() + node.held_entries(), s.sent as usize, "entries went missing");
}
