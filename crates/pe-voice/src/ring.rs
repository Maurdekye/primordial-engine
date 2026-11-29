//! A lock-free single-producer, single-consumer ring of samples, in safe code: each slot is an `AtomicU32` holding
//! an `f32`'s bits. It carries the mic's samples from the capture callback to the voice thread, and each speaker's
//! PCM from the voice thread to the audio callback, so neither real-time side ever takes a lock or allocates
//! (@shader-reviewer's real-time ask).

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

struct Shared {
    slots: Box<[AtomicU32]>,
    /// Samples written and read since the start; their difference is what the ring holds.
    written: AtomicUsize,
    read: AtomicUsize,
    /// Samples the producer dropped because the ring was full, and the consumer asked for but didn't get.
    overflow: AtomicU64,
    underflow: AtomicU64,
}

/// The writing end.
pub struct Producer(Arc<Shared>);
/// The reading end.
pub struct Consumer(Arc<Shared>);

/// A ring holding up to `capacity` samples.
pub fn ring(capacity: usize) -> (Producer, Consumer) {
    let shared = Arc::new(Shared {
        slots: (0..capacity.max(1)).map(|_| AtomicU32::new(0)).collect(),
        written: AtomicUsize::new(0),
        read: AtomicUsize::new(0),
        overflow: AtomicU64::new(0),
        underflow: AtomicU64::new(0),
    });
    (Producer(shared.clone()), Consumer(shared))
}

impl Producer {
    /// Samples the ring holds now.
    pub fn len(&self) -> usize {
        let s = &self.0;
        s.written.load(Ordering::Relaxed) - s.read.load(Ordering::Acquire)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Writes what fits of `samples`; the rest is dropped and counted. Returns how many were written.
    pub fn push(&self, samples: &[f32]) -> usize {
        let s = &self.0;
        let cap = s.slots.len();
        let w = s.written.load(Ordering::Relaxed);
        let room = cap - (w - s.read.load(Ordering::Acquire));
        let n = samples.len().min(room);
        for (i, &x) in samples[..n].iter().enumerate() {
            s.slots[(w + i) % cap].store(x.to_bits(), Ordering::Relaxed);
        }
        s.written.store(w + n, Ordering::Release);
        if n < samples.len() {
            s.overflow.fetch_add((samples.len() - n) as u64, Ordering::Relaxed);
        }
        n
    }

    pub fn overflow(&self) -> u64 {
        self.0.overflow.load(Ordering::Relaxed)
    }
}

impl Consumer {
    /// Samples the ring holds now.
    pub fn len(&self) -> usize {
        let s = &self.0;
        s.written.load(Ordering::Acquire) - s.read.load(Ordering::Relaxed)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Fills `out` with what the ring holds, oldest first, and zeros for the rest (counted as underflow). Returns
    /// how many samples came from the ring.
    pub fn pop(&self, out: &mut [f32]) -> usize {
        let s = &self.0;
        let cap = s.slots.len();
        let r = s.read.load(Ordering::Relaxed);
        let have = s.written.load(Ordering::Acquire) - r;
        let n = out.len().min(have);
        for (i, o) in out[..n].iter_mut().enumerate() {
            *o = f32::from_bits(s.slots[(r + i) % cap].load(Ordering::Relaxed));
        }
        s.read.store(r + n, Ordering::Release);
        out[n..].fill(0.0);
        if n < out.len() {
            s.underflow.fetch_add((out.len() - n) as u64, Ordering::Relaxed);
        }
        n
    }

    /// Drops everything the ring holds.
    pub fn clear(&self) {
        let s = &self.0;
        s.read.store(s.written.load(Ordering::Acquire), Ordering::Release);
    }

    pub fn underflow(&self) -> u64 {
        self.0.underflow.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_come_out_in_order_across_the_wrap() {
        let (p, c) = ring(10);
        let mut out = [0f32; 7];
        let mut next_in = 0f32;
        let mut next_out = 0f32;
        for _ in 0..100 {
            let chunk: Vec<f32> = (0..7).map(|i| next_in + i as f32).collect();
            let n = p.push(&chunk);
            next_in += n as f32;
            let got = c.pop(&mut out);
            for &x in &out[..got] {
                assert_eq!(x, next_out);
                next_out += 1.0;
            }
        }
        assert_eq!(p.overflow(), 0);
    }

    #[test]
    fn a_full_ring_drops_and_an_empty_one_gives_zeros() {
        let (p, c) = ring(4);
        assert_eq!(p.push(&[1.0; 6]), 4);
        assert_eq!(p.overflow(), 2);
        let mut out = [9f32; 6];
        assert_eq!(c.pop(&mut out), 4);
        assert_eq!(out, [1.0, 1.0, 1.0, 1.0, 0.0, 0.0]);
        assert_eq!(c.underflow(), 2);
    }

    #[test]
    fn two_threads_pass_a_million_samples_intact() {
        let (p, c) = ring(1_024);
        let total = 1_000_000usize;
        let writer = std::thread::spawn(move || {
            let mut i = 0usize;
            while i < total {
                let chunk: Vec<f32> = (i..(i + 100).min(total)).map(|x| x as f32).collect();
                i += p.push(&chunk);
                std::thread::yield_now();
            }
        });
        let mut expect = 0usize;
        let mut buf = [0f32; 64];
        while expect < total {
            let want = (total - expect).min(64).min(c.len());
            if want == 0 {
                std::thread::yield_now();
                continue;
            }
            let n = c.pop(&mut buf[..want]);
            for &x in &buf[..n] {
                assert_eq!(x, expect as f32);
                expect += 1;
            }
        }
        writer.join().unwrap();
    }
}
