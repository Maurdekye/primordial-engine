//! Clips: per-joint key tracks, sampled into a [`Pose`]. The sampler keeps no cache: each track is searched for the
//! keys around the time asked, so a sample depends only on the clip and the time (the 11-26 review's choice for a
//! sampler that may one day run on the agreed path). Ideas from ozz-animation's sampling job; our own code.

use crate::math::{Quat, Vec3, lerp3, nlerp};
use crate::skeleton::Pose;

/// How a track moves between its keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interp {
    /// Hold each key until the next.
    Step,
    /// Linear (translation, scale) or normalised-linear (rotation) between keys.
    Linear,
}

/// Keys of one channel: strictly increasing times, one value each.
#[derive(Clone, Debug, PartialEq)]
pub struct Keys<T> {
    pub times: Vec<f32>,
    pub values: Vec<T>,
    pub interp: Interp,
}

/// The keys driving one joint. A missing channel leaves that part of the joint's local transform as it was.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub joint: u16,
    pub translation: Option<Keys<Vec3>>,
    pub rotation: Option<Keys<Quat>>,
    pub scale: Option<Keys<Vec3>>,
}

/// A named moment in a clip (a footstep): `id` at `time`, seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    pub time_bits: u32,
    pub id: u32,
}

impl Event {
    pub fn new(time: f32, id: u32) -> Event {
        Event { time_bits: time.to_bits(), id }
    }
    pub fn time(&self) -> f32 {
        f32::from_bits(self.time_bits)
    }
}

/// A clip.
#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    pub name: String,
    /// Seconds; at least the last key's time.
    pub duration: f32,
    pub tracks: Vec<Track>,
    /// Sorted by time.
    pub events: Vec<Event>,
}

/// Why a clip was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipError {
    /// A track's times are empty, not strictly increasing, not finite, or differ in count from its values.
    Keys(u16),
    /// A track names a joint the skeleton lacks.
    Joint(u16),
    /// The duration is not finite and positive, or is shorter than a key or an event.
    Duration,
}

impl Clip {
    /// Check the clip against a skeleton of `joints` joints.
    pub fn validate(&self, joints: usize) -> Result<(), ClipError> {
        if !(self.duration > 0.0 && self.duration.is_finite()) {
            return Err(ClipError::Duration);
        }
        for t in &self.tracks {
            if t.joint as usize >= joints {
                return Err(ClipError::Joint(t.joint));
            }
            let ok = |times: &[f32], n: usize| {
                !times.is_empty()
                    && times.len() == n
                    && times.iter().all(|x| x.is_finite())
                    && times.windows(2).all(|w| w[0] < w[1])
            };
            let mut last = 0.0f32;
            if let Some(k) = &t.translation {
                if !ok(&k.times, k.values.len()) || !k.values.iter().all(|v| crate::math::finite3(*v)) {
                    return Err(ClipError::Keys(t.joint));
                }
                last = last.max(*k.times.last().unwrap());
            }
            if let Some(k) = &t.rotation {
                if !ok(&k.times, k.values.len()) || !k.values.iter().all(|v| crate::math::finite4(*v)) {
                    return Err(ClipError::Keys(t.joint));
                }
                last = last.max(*k.times.last().unwrap());
            }
            if let Some(k) = &t.scale {
                if !ok(&k.times, k.values.len()) || !k.values.iter().all(|v| crate::math::finite3(*v)) {
                    return Err(ClipError::Keys(t.joint));
                }
                last = last.max(*k.times.last().unwrap());
            }
            if last > self.duration {
                return Err(ClipError::Duration);
            }
        }
        if self.events.iter().any(|e| !(e.time() >= 0.0 && e.time() <= self.duration)) {
            return Err(ClipError::Duration);
        }
        Ok(())
    }

    /// `time` wrapped into `[0, duration)` for a looping clip, or clamped to `[0, duration]` for a one-shot.
    ///
    /// Pass a time already near the clip's range (wrapped in f64 by the caller, or a phase): an f32 hours from zero is
    /// coarse (7.8 ms steps a day in).
    pub fn local_time(&self, time: f32, looping: bool) -> f32 {
        if !time.is_finite() {
            return 0.0;
        }
        if looping {
            let r = time - (time / self.duration).floor() * self.duration;
            if r >= self.duration || r < 0.0 { 0.0 } else { r }
        } else {
            time.clamp(0.0, self.duration)
        }
    }

    /// Write the clip's channels at `time` (already local: [`Clip::local_time`]) into `pose`. Joints the clip
    /// doesn't drive keep their transforms.
    pub fn sample(&self, time: f32, pose: &mut Pose) {
        for t in &self.tracks {
            let j = &mut pose.0[t.joint as usize];
            if let Some(k) = &t.translation {
                j.t = sample_keys(k, time, lerp3);
            }
            if let Some(k) = &t.rotation {
                j.r = sample_keys(k, time, nlerp);
            }
            if let Some(k) = &t.scale {
                j.s = sample_keys(k, time, lerp3);
            }
        }
    }

    /// The events in the half-open interval `(from, to]` of local time, in order, for a clip that may have wrapped
    /// once (looping: `to < from` means it passed the end). Edge-detected, as ozz's track triggering: an event fires
    /// once as playback passes it, whatever the frame rate.
    pub fn events_between(&self, from: f32, to: f32, out: &mut Vec<Event>) {
        out.clear();
        if to >= from {
            out.extend(self.events.iter().filter(|e| e.time() > from && e.time() <= to));
        } else {
            out.extend(self.events.iter().filter(|e| e.time() > from));
            out.extend(self.events.iter().filter(|e| e.time() <= to));
        }
    }
}

fn sample_keys<T: Copy>(k: &Keys<T>, time: f32, mix: fn(T, T, f32) -> T) -> T {
    let n = k.times.len();
    // The first key at or after `time`.
    let hi = k.times.partition_point(|&x| x < time);
    if hi == 0 {
        return k.values[0];
    }
    if hi >= n {
        return k.values[n - 1];
    }
    let lo = hi - 1;
    match k.interp {
        Interp::Step => {
            if k.times[hi] == time {
                k.values[hi]
            } else {
                k.values[lo]
            }
        }
        Interp::Linear => {
            let (t0, t1) = (k.times[lo], k.times[hi]);
            mix(k.values[lo], k.values[hi], (time - t0) / (t1 - t0))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::{QUAT_ID, Transform, from_axis_angle};

    fn clip() -> Clip {
        Clip {
            name: "walk".into(),
            duration: 1.0,
            tracks: vec![Track {
                joint: 1,
                translation: Some(Keys {
                    times: vec![0.0, 0.5, 1.0],
                    values: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0; 3]],
                    interp: Interp::Linear,
                }),
                rotation: Some(Keys {
                    times: vec![0.0, 1.0],
                    values: vec![QUAT_ID, from_axis_angle([0.0, 1.0, 0.0], 1.0)],
                    interp: Interp::Step,
                }),
                scale: None,
            }],
            events: vec![Event::new(0.25, 1), Event::new(0.75, 2)],
        }
    }

    #[test]
    fn samples_between_keys_and_clamps_outside() {
        let c = clip();
        c.validate(2).unwrap();
        assert_eq!(c.validate(1), Err(ClipError::Joint(1)));
        let mut p = Pose(vec![Transform::IDENTITY; 2]);
        c.sample(0.25, &mut p);
        assert_eq!(p.0[1].t, [0.5, 0.0, 0.0]);
        assert_eq!(p.0[1].r, QUAT_ID, "step holds the first key");
        assert_eq!(p.0[0], Transform::IDENTITY, "an undriven joint keeps its transform");
        c.sample(-3.0, &mut p);
        assert_eq!(p.0[1].t, [0.0; 3]);
        c.sample(1.0, &mut p);
        assert_eq!(p.0[1].r, from_axis_angle([0.0, 1.0, 0.0], 1.0));
    }

    #[test]
    fn local_time_wraps_or_clamps_and_events_fire_once_across_a_wrap() {
        let c = clip();
        assert_eq!(c.local_time(2.25, true), 0.25);
        assert_eq!(c.local_time(-0.25, true), 0.75);
        assert_eq!(c.local_time(2.25, false), 1.0);
        assert_eq!(c.local_time(f32::NAN, true), 0.0);
        let mut ev = Vec::new();
        c.events_between(0.2, 0.3, &mut ev);
        assert_eq!(ev.iter().map(|e| e.id).collect::<Vec<_>>(), vec![1]);
        c.events_between(0.8, 0.3, &mut ev);
        assert_eq!(ev.iter().map(|e| e.id).collect::<Vec<_>>(), vec![1]);
        c.events_between(0.5, 0.25, &mut ev);
        assert_eq!(ev.iter().map(|e| e.id).collect::<Vec<_>>(), vec![2, 1]);
        c.events_between(0.25, 0.25, &mut ev);
        assert!(ev.is_empty());
    }
}
