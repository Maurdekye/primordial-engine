//! The armillary is a local instrument. Its springs use seconds on the UI clock.
//! State advances on input edges, so sampling twice for a pick and draw has no cost in travel.
use std::f64::consts::{PI, TAU};

use glam::DQuat;
use pe_seams::HostTime;

const PITCH: f64 = PI / 3.;
const INDEX: f64 = 0.730;
const CATCH: f64 = 0.085;
// The reading surfaces collapse just ahead of the rings. Input releases on the close edge.
const CLOSE: f64 = 0.68;
const OPEN_INDEX: f64 = 1.280;
const PERIOD: f64 = 8.;
const RATIOS: [f64; 3] = [1., -1.5, 2.];

fn ease(x: f64) -> f64 {
    let x = x.clamp(0., 1.);
    x * x * x * (10. + x * (-15. + 6. * x))
}

// Unit step on a torsion spring. Remove the last fifth's tail to seat it exactly.
fn spring(t: f64, travel: f64, omega: f64, damping: f64) -> f64 {
    let x = (t / travel).clamp(0., 1.);
    let f = (1. - damping * damping).sqrt();
    let a = omega * x;
    1. - (-damping * a).exp() * ((a * f).cos() + damping / f * (a * f).sin()) * (1. - ease((x - 0.8) * 5.))
}

fn capture(x: f64, t: f64) -> f64 {
    x + (1. - x) * ease((t + CATCH) / (CATCH * 1.65))
}

#[derive(Clone, Copy)]
pub(super) struct Pose {
    pub phase: f64,
    pub aperture: f64,
    pub proof: f64,
    pub band: f64,
    pub unfold: f64,
    pub spin: f64,
    pub seat: f64,
    pub drive: f64,
    pub recoil: f64,
    pub pulse: f64,
}

impl Pose {
    pub fn growth(self) -> f64 {
        0.014 + 0.986 * self.unfold.clamp(0., 1.)
    }

    pub fn withdrawing(self, elapsed: f64) -> Option<Self> {
        let t = elapsed / CLOSE;
        if t >= 1. || self.unfold <= 0. {
            return None;
        }
        let shrink = 1. - ease(t);
        Some(Self {
            unfold: self.unfold * (1. - ease(t / 0.86)),
            proof: self.proof * shrink,
            aperture: self.aperture * shrink,
            band: self.band * shrink,
            drive: self.drive - 2.8 * ease(t),
            seat: self.seat * shrink,
            pulse: 0.,
            recoil: self.recoil * shrink,
            ..self
        })
    }

    pub fn axes(&self) -> [DQuat; 3] {
        let p = self.phase;
        let precession = 0.11 * p.sin() + self.recoil;
        RATIOS.map(|ratio| {
            let roll = match ratio {
                1. => 0.,
                2. => -PITCH,
                _ => PITCH,
            };
            let pitch = 0.8 + 0.17 * (p + roll * 2.).sin() + ratio * (self.drive * 0.56 + precession);
            DQuat::from_rotation_z(roll + ratio * (self.drive * 0.41 + 0.14 * p.cos())) * DQuat::from_rotation_x(pitch)
        })
    }
}

pub(super) struct Clock {
    opened: Option<HostTime>,
    indexed: Option<HostTime>,
    contact: Option<HostTime>,
    from: f64,
    target: f64,
    slot: usize,
    release: f64,
}

impl Clock {
    pub fn new(slot: usize) -> Self {
        let target = slot as f64 * PITCH;
        Self { opened: None, indexed: None, contact: None, from: target, target, slot, release: 1. }
    }

    pub fn advance(&mut self, now: HostTime, slot: usize, strike: bool) -> Pose {
        self.opened.get_or_insert(now);
        if slot != self.slot {
            let current = self.sample(now);
            self.from = current.spin;
            let delta = (slot as f64 * PITCH - self.from + PI).rem_euclid(TAU) - PI;
            self.target = self.from + delta;
            self.release = current.seat;
            self.indexed = Some(now);
            self.slot = slot;
        }
        if strike {
            self.contact = Some(now);
        }
        self.sample(now)
    }

    pub fn sample(&self, now: HostTime) -> Pose {
        let age = |stamp: Option<HostTime>| stamp.map_or(PERIOD, |at| now.secs_since(at).max(0.));
        let op = age(self.opened);
        let t = age(self.indexed);
        let hit = age(self.contact);
        let phase = TAU * (op % PERIOD) / PERIOD;
        let turn = capture(spring(t, 1.30, 6.6, 0.79), t - INDEX);
        let spin = self.from + (self.target - self.from) * turn;
        let seat = ease((op - OPEN_INDEX) / CATCH) * (self.release * (1. - ease(t / 0.15)) + ease((t - INDEX) / CATCH));
        let recoil = 0.19 * (spring(hit, 0.50, 6.9, 0.56) - spring(hit - 0.25, 1.12, 6.7, 0.72));
        let band = capture(spring(op - 0.30, 1.53, 6.3, 0.74), op - OPEN_INDEX);
        Pose {
            phase,
            aperture: spring(op - 0.09, 1.68, 6.7, 0.68),
            proof: ease((op - 0.22) / 1.00),
            band,
            unfold: spring(op, 1.12, 7.2, 0.83),
            spin,
            seat,
            drive: spin - 2.8 * (1. - spring(op, 2.12, 6.2, 0.66)),
            recoil,
            pulse: (-hit / 0.14).exp(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn at(t: i64) -> HostTime {
        HostTime::from_millis(t)
    }

    #[test]
    fn the_catch_is_clocked_in_seconds_and_hits_its_seat_exactly() {
        let mut c = Clock::new(0);
        assert_eq!(c.advance(at(0), 0, false).aperture, 0.);
        let s = c.advance(at(2000), 5, true);
        assert_eq!((s.spin, s.seat, s.pulse), (0., 1., 1.));
        assert_eq!(c.advance(at(2150), 5, false).seat, 0.);
        let p = c.advance(at(2730), 5, false);
        assert!(p.spin < 0. && p.seat < 1e-10);
        let p = c.advance(at(2816), 5, false);
        assert!((p.spin + PITCH).abs() < 1e-10 && p.seat == 1.);
        let later = c.advance(at(16_002_816), 5, false);
        assert_eq!(p.spin, later.spin);
        assert!((p.phase - later.phase).abs() < 1e-9);
    }

    #[test]
    fn redirect_at_the_current_angle_without_jumping_or_replaying_the_press() {
        let mut c = Clock::new(0);
        c.advance(at(0), 0, false);
        c.advance(at(2000), 2, true);
        let p = c.advance(at(2291), 2, false);
        let q = c.advance(at(2291), 4, false);
        assert_eq!((q.spin, q.pulse, q.seat), (p.spin, p.pulse, p.seat));
        let end = c.advance(at(5000), 4, false);
        assert!((end.spin - 4. * PITCH).sin().abs() < 1e-9);
        assert!((end.spin - p.spin).abs() <= PI);
    }
}
