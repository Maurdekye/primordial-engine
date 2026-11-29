//! Per-speaker admission limits (voice-design.md 3, "Peer safety"; @shader-reviewer's decode budget).
//!
//! A member is authenticated per link, but a buggy or hostile one could still flood the voice thread. Each speaker
//! gets token buckets: at most [`MAX_PACKETS_PER_S`] packets a second (a burst of one second's worth), packets of at
//! most [`super::packet::MAX_PACKET`] bytes, and at most [`DECODE_BUDGET`] of decoded audio a second, counting PLC
//! and FEC, so maximum-size packets at maximum complexity can't starve the other speakers' decodes.

use crate::FRAME_NS;
use crate::packet::MAX_PACKET;

/// Packets a second per speaker: 50 at 20 ms, with room for a burst after an outage.
pub const MAX_PACKETS_PER_S: u64 = 60;
/// Decoded audio per second of wall time per speaker, in nanoseconds of audio: 1.2 s/s.
pub const DECODE_BUDGET: u64 = 1_200_000_000;
const SECOND: u64 = 1_000_000_000;

/// What a limit decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Admit,
    /// Over the packet rate.
    Rate,
    /// Over the packet size.
    Size,
}

/// One speaker's limits.
#[derive(Clone, Debug)]
pub struct Limits {
    packets: Bucket,
    decode: Bucket,
    pub refused_rate: u64,
    pub refused_size: u64,
    pub refused_decode: u64,
}

impl Limits {
    pub fn new(now: u64) -> Self {
        Self {
            packets: Bucket::full(MAX_PACKETS_PER_S * SECOND, MAX_PACKETS_PER_S * SECOND, now),
            decode: Bucket::full(DECODE_BUDGET, DECODE_BUDGET, now),
            refused_rate: 0,
            refused_size: 0,
            refused_decode: 0,
        }
    }

    /// Admits one arriving packet of `len` bytes, or counts why not.
    pub fn admit(&mut self, now: u64, len: usize) -> Verdict {
        if len > MAX_PACKET {
            self.refused_size += 1;
            return Verdict::Size;
        }
        // A packet costs one second of tokens out of a bucket refilled at MAX_PACKETS_PER_S seconds a second.
        if !self.packets.take(now, SECOND) {
            self.refused_rate += 1;
            return Verdict::Rate;
        }
        Verdict::Admit
    }

    /// Whether one more 20 ms frame (a decode, an FEC decode or a concealment) may be produced now. When it
    /// may not, the caller plays silence for that frame and counts it.
    pub fn decode_frame(&mut self, now: u64) -> bool {
        let ok = self.decode.take(now, FRAME_NS);
        self.refused_decode += u64::from(!ok);
        ok
    }
}

/// A token bucket: `rate` tokens a second, holding at most `cap`. Integer arithmetic, so it never drifts.
#[derive(Clone, Debug)]
struct Bucket {
    tokens: u64,
    cap: u64,
    rate: u64,
    at: u64,
}

impl Bucket {
    fn full(cap: u64, rate: u64, now: u64) -> Self {
        Self { tokens: cap, cap, rate, at: now }
    }

    fn take(&mut self, now: u64, cost: u64) -> bool {
        if now > self.at {
            let elapsed = now - self.at;
            // rate * elapsed / SECOND without overflow: a long idle refills to the cap anyway.
            let refill = (u128::from(self.rate) * u128::from(elapsed) / u128::from(SECOND)).min(u128::from(self.cap));
            self.tokens = (self.tokens + refill as u64).min(self.cap);
            self.at = now;
        }
        if self.tokens >= cost {
            self.tokens -= cost;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    #[test]
    fn a_normal_stream_is_always_admitted() {
        let mut l = Limits::new(0);
        for i in 0..50 * 600 {
            let now = i * 20 * MS;
            assert_eq!(l.admit(now, 80), Verdict::Admit);
            assert!(l.decode_frame(now));
        }
        assert_eq!((l.refused_rate, l.refused_size, l.refused_decode), (0, 0, 0));
    }

    #[test]
    fn a_flood_is_held_to_the_rate() {
        let mut l = Limits::new(0);
        let mut admitted = 0;
        // 10 seconds of 1,000 packets a second.
        for i in 0..10_000u64 {
            admitted += u64::from(l.admit(i * MS, 80) == Verdict::Admit);
        }
        // The first second's burst plus 60 a second after it.
        assert!((600..=600 + 60).contains(&admitted), "admitted {admitted}");
        assert_eq!(l.refused_rate, 10_000 - admitted);
    }

    #[test]
    fn oversized_packets_are_refused() {
        let mut l = Limits::new(0);
        assert_eq!(l.admit(0, MAX_PACKET), Verdict::Admit);
        assert_eq!(l.admit(0, MAX_PACKET + 1), Verdict::Size);
        assert_eq!(l.refused_size, 1);
    }

    #[test]
    fn decode_work_is_bounded_at_one_point_two_seconds_a_second() {
        let mut l = Limits::new(0);
        let mut frames = 0u64;
        // Ask for a frame every millisecond for 10 s: 20 times real time.
        for i in 0..10_000u64 {
            frames += u64::from(l.decode_frame(i * MS));
        }
        let audio = frames * FRAME_NS;
        // At most the initial 1.2 s plus 1.2 s per second.
        assert!(audio <= DECODE_BUDGET * 11, "{audio} ns of audio decoded");
        assert!(audio >= DECODE_BUDGET * 10, "{audio} ns of audio decoded");
    }

    #[test]
    fn a_long_idle_does_not_overflow() {
        let mut l = Limits::new(0);
        assert_eq!(l.admit(u64::MAX / 2, 80), Verdict::Admit);
        assert!(l.decode_frame(u64::MAX - 1));
    }
}
