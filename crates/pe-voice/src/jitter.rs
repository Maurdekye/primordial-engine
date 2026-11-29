//! One speaker's jitter buffer (voice-design.md 5, with @shader-reviewer's three fixes).
//!
//! The voice thread calls [`JitterBuffer::push`] for each admitted packet and [`JitterBuffer::pull`] once for each
//! 20 ms frame the speaker's PCM ring needs, so playout runs on the output device's clock. A pull says what to
//! decode: an Opus packet, a frame recovered from the next packet's FEC, a concealment (Opus PLC), or silence.
//!
//! - **Bounded:** at most [`WINDOW`] frames, in a fixed array indexed by frame mod [`WINDOW`]; no allocation after
//!   [`JitterBuffer::new`], so a hostile frame index (2^40) neither waits forever nor grows a map.
//! - **Talkspurts:** playout anchors at a talkspurt's first speech packet and waits the target delay `D` before it
//!   starts. A talkspurt starts at a new epoch, or at the first speech packet after playout ran dry (more than
//!   [`CONCEAL_LIMIT`] frames with nothing to play: the speaker stopped, or a long outage). Opus has no marker
//!   bit; a single lost packet is a gap too, so a gap alone never re-anchors. A DTX packet (1-2 bytes of comfort
//!   noise, one per 400 ms of silence) is played while a talkspurt runs, and never starts one.
//! - **Target delay:** `D` = clamp(p95 of the arrival jitter over the last 2 s + 20 ms, 40 ms, 200 ms), 60 ms at
//!   first, recomputed at each talkspurt's anchor only, so it never changes mid-sentence and needs no time-stretch.
//! - **Far ahead:** a frame more than `D` + 1 s ahead of playout re-anchors as a new talkspurt; one ahead of the
//!   window but nearer is dropped. A frame behind playout is late and dropped.
//! - **Drift, both ways:** over each second of pulls, if even the least audio buffered ahead exceeded the ideal
//!   (`D` + one frame) by [`SKIP_EXCESS_NS`], one frame is skipped (the sender's clock runs fast, or a burst after
//!   an outage). If even the most stayed [`INSERT_DEFICIT_NS`] short of it, one concealment is inserted without
//!   advancing (the sender runs slow), so a slow sender never drains into concealment mid-sentence. Both ask the
//!   caller to crossfade.

use crate::packet::MAX_OPUS;
use crate::{FRAME_MS, FRAME_NS};

/// Frames held per speaker: 320 ms, above the largest target delay.
pub const WINDOW: usize = 16;
/// Concealed frames in a row before playout stops: 100 ms.
pub const CONCEAL_LIMIT: u32 = 5;
pub const D_MIN_NS: u64 = 40_000_000;
pub const D_MAX_NS: u64 = 200_000_000;
pub const D_START_NS: u64 = 60_000_000;
/// How far ahead of playout a frame may be, beyond `D`, before it re-anchors.
pub const REANCHOR_AHEAD_NS: u64 = 1_000_000_000;
/// Lead above the ideal, held for a whole window, that skips a frame.
pub const SKIP_EXCESS_NS: u64 = 60_000_000;
/// Lead below the ideal, held for a whole window, that inserts a concealment.
pub const INSERT_DEFICIT_NS: u64 = 20_000_000;
/// Pulls per drift window: 1 s.
pub const DRIFT_PULLS: u32 = (1000 / FRAME_MS) as u32;
/// The jitter estimate's window.
const JITTER_WINDOW_NS: u64 = 2_000_000_000;
const JITTER_SAMPLES: usize = 128;
const JITTER_MIN_SAMPLES: usize = 10;
/// Arrival history older than this doesn't place a new talkspurt's start.
const STALE_NS: u64 = 10_000_000_000;

/// One 20 ms frame of a speaker's packet: a normal-tier packet holds one, a low-tier packet up to three
/// (packet.rs), each pushed on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameIn<'a> {
    pub epoch: u8,
    pub frame: u64,
    pub opus: &'a [u8],
    /// The frame's place in its packet (0 to 2): a low-tier packet's later frames arrive with its first, so
    /// "newest" (the trim while a talkspurt waits) counts from the packet's first frame.
    pub lead: u64,
}

/// What to produce for the next 20 ms frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame<'a> {
    /// Decode this Opus packet.
    Opus(&'a [u8]),
    /// The frame was lost: decode it from this packet's in-band FEC (the next frame's packet, which a later pull
    /// decodes normally).
    Fec(&'a [u8]),
    /// Conceal one frame (Opus PLC).
    Conceal,
    /// Nothing is playing.
    Silence,
}

/// One pull's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pull<'a> {
    /// A frame dropped to shed delay: decode it to keep the decoder's state, and crossfade from its audio into
    /// `frame`'s. `None` when nothing was skipped.
    pub skipped: Option<&'a [u8]>,
    pub frame: Frame<'a>,
    /// Crossfade into this frame (5 ms): set on a skip and on an inserted concealment.
    pub crossfade: bool,
}

/// Counters, for the metrics log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub received: u64,
    pub late: u64,
    pub ahead: u64,
    pub duplicates: u64,
    pub dtx_ignored: u64,
    pub talkspurts: u64,
    pub reanchors_far: u64,
    pub played: u64,
    pub fec: u64,
    pub concealed: u64,
    pub skipped: u64,
    pub inserted: u64,
}

/// Which [`Frame`] a pull answers, before it borrows the scratch buffer.
#[derive(Clone, Copy)]
enum Out {
    Opus,
    Fec,
    Conceal,
    Silence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    /// Anchored at `first`; playout starts at `start_at`.
    Waiting {
        first: u64,
        start_at: u64,
    },
    Playing {
        next: u64,
    },
}

#[derive(Clone)]
struct Slot {
    frame: Option<u64>,
    len: usize,
    bytes: [u8; MAX_OPUS],
}

/// One speaker's (and source's) jitter buffer.
#[derive(Clone)]
pub struct JitterBuffer {
    slots: Box<[Slot; WINDOW]>,
    state: State,
    epoch: Option<u8>,
    /// The newest frame received since the anchor.
    newest: Option<u64>,
    target: u64,
    /// (arrival, arrival - frame * FRAME_NS), the last JITTER_SAMPLES of them, a ring.
    transit: [(u64, i128); JITTER_SAMPLES],
    transit_len: usize,
    transit_at: usize,
    conceal_run: u32,
    lead_min: u64,
    lead_max: u64,
    lead_pulls: u32,
    play: [u8; MAX_OPUS],
    play_len: usize,
    skip: [u8; MAX_OPUS],
    skip_len: usize,
    pub stats: Stats,
}

impl Default for JitterBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl JitterBuffer {
    pub fn new() -> Self {
        let empty = Slot { frame: None, len: 0, bytes: [0; MAX_OPUS] };
        Self {
            slots: Box::new(std::array::from_fn(|_| empty.clone())),
            state: State::Idle,
            epoch: None,
            newest: None,
            target: D_START_NS,
            transit: [(0, 0); JITTER_SAMPLES],
            transit_len: 0,
            transit_at: 0,
            conceal_run: 0,
            lead_min: u64::MAX,
            lead_max: 0,
            lead_pulls: 0,
            play: [0; MAX_OPUS],
            play_len: 0,
            skip: [0; MAX_OPUS],
            skip_len: 0,
            stats: Stats::default(),
        }
    }

    /// Drops everything buffered and waits for the next packet to anchor, keeping the learned target and the stats.
    pub fn restart(&mut self) {
        let (target, stats) = (self.target, self.stats);
        *self = Self::new();
        self.target = target;
        self.stats = stats;
    }

    /// The target delay the current talkspurt plays at.
    pub fn target_ns(&self) -> u64 {
        self.target
    }

    /// Whether a talkspurt is waiting or playing.
    pub fn active(&self) -> bool {
        self.state != State::Idle
    }

    /// Takes in one admitted packet that arrived at `now`.
    pub fn push(&mut self, now: u64, packet: &FrameIn) {
        self.stats.received += 1;
        let dtx = packet.opus.len() <= 2;
        let frame = packet.frame;
        if self.epoch != Some(packet.epoch) || self.state == State::Idle {
            if dtx {
                self.stats.dtx_ignored += 1;
                return;
            }
            if self.epoch != Some(packet.epoch) {
                self.reset_transit();
            }
            self.epoch = Some(packet.epoch);
            self.anchor(now, frame);
            self.store(frame, packet.opus);
            self.sample(now, frame);
            return;
        }
        // While a talkspurt waits to start, keep only the newest `D` of it: after an outage the held packets arrive
        // in one burst, and playing them from the oldest would add the outage to the delay.
        let keep = self.target / FRAME_NS;
        let sent_with = frame.saturating_sub(packet.lead);
        if let State::Waiting { first, start_at } = self.state
            && sent_with > first + keep
            && (frame - first).saturating_mul(FRAME_NS) <= self.target.saturating_add(REANCHOR_AHEAD_NS)
        {
            let new_first = sent_with - keep;
            for f in first..new_first.min(first + WINDOW as u64) {
                let slot = &mut self.slots[(f % WINDOW as u64) as usize];
                if slot.frame == Some(f) {
                    slot.frame = None;
                    self.stats.late += 1;
                }
            }
            self.state = State::Waiting { first: new_first, start_at };
        }
        let window_end = match self.state {
            State::Waiting { first, .. } => first,
            State::Playing { next } => next,
            State::Idle => unreachable!("handled above"),
        };
        if let State::Waiting { first, start_at } = self.state
            && frame < first
            && self.newest.is_some_and(|n| n - frame <= keep)
        {
            // An earlier frame of the same talkspurt overtaken by a later one, before playout started.
            self.state = State::Waiting { first: frame, start_at };
            self.store(frame, packet.opus);
            self.sample(now, frame);
            return;
        }
        if frame < window_end {
            self.stats.late += 1;
            return;
        }
        let ahead = frame - window_end;
        if ahead >= WINDOW as u64 {
            if ahead.saturating_mul(FRAME_NS) > self.target.saturating_add(REANCHOR_AHEAD_NS) {
                self.stats.reanchors_far += 1;
                // A new frame base: the old arrivals' transit times no longer compare with the new ones'.
                self.reset_transit();
                if dtx {
                    self.state = State::Idle;
                    self.clear();
                } else {
                    self.anchor(now, frame);
                    self.store(frame, packet.opus);
                }
            } else {
                self.stats.ahead += 1;
            }
            return;
        }
        self.store(frame, packet.opus);
        self.sample(now, frame);
    }

    /// What to produce for the next 20 ms frame of this speaker, at `now`.
    pub fn pull(&mut self, now: u64) -> Pull<'_> {
        self.skip_len = usize::MAX;
        let next = match self.state {
            State::Idle => return self.answer(Out::Silence, false),
            State::Waiting { first, start_at } => {
                if now < start_at {
                    return self.answer(Out::Silence, false);
                }
                self.state = State::Playing { next: first };
                self.reset_drift();
                first
            }
            State::Playing { next } => next,
        };
        let mut next = next;
        let mut crossfade = false;

        // Drift, both ways, judged over a whole window of pulls.
        let lead = self.newest.filter(|&n| n >= next).map_or(0, |n| (n - next + 1) * FRAME_NS);
        self.lead_min = self.lead_min.min(lead);
        self.lead_max = self.lead_max.max(lead);
        self.lead_pulls += 1;
        if self.lead_pulls >= DRIFT_PULLS {
            let ideal = self.target + FRAME_NS;
            let (min, max) = (self.lead_min, self.lead_max);
            self.reset_drift();
            if min > ideal + SKIP_EXCESS_NS {
                if let Some(len) = self.take(next) {
                    self.skip_len = len;
                    let (play, skip) = (&self.play, &mut self.skip);
                    skip[..len].copy_from_slice(&play[..len]);
                }
                next += 1;
                crossfade = true;
                self.stats.skipped += 1;
            } else if max + INSERT_DEFICIT_NS < ideal {
                self.stats.inserted += 1;
                self.state = State::Playing { next };
                return self.answer(Out::Conceal, true);
            }
        }

        let frame = if let Some(len) = self.take(next) {
            self.play_len = len;
            if len > 2 {
                self.conceal_run = 0;
            }
            self.stats.played += 1;
            Some(true)
        } else if let Some(len) = self.peek(next + 1).filter(|&len| len > 2) {
            self.play_len = len;
            self.conceal_run = 0;
            self.stats.fec += 1;
            Some(false)
        } else {
            None
        };
        self.state = State::Playing { next: next + 1 };
        match frame {
            Some(true) => self.answer(Out::Opus, crossfade),
            Some(false) => self.answer(Out::Fec, crossfade),
            None => {
                self.conceal_run += 1;
                if self.conceal_run > CONCEAL_LIMIT {
                    self.state = State::Idle;
                    self.clear();
                    self.answer(Out::Silence, false)
                } else {
                    self.stats.concealed += 1;
                    self.answer(Out::Conceal, crossfade)
                }
            }
        }
    }

    /// Builds the answer from the scratch buffers.
    fn answer(&self, out: Out, crossfade: bool) -> Pull<'_> {
        let frame = match out {
            Out::Opus => Frame::Opus(&self.play[..self.play_len]),
            Out::Fec => Frame::Fec(&self.play[..self.play_len]),
            Out::Conceal => Frame::Conceal,
            Out::Silence => Frame::Silence,
        };
        let skipped = (self.skip_len != usize::MAX).then(|| &self.skip[..self.skip_len]);
        Pull { skipped: if crossfade { skipped } else { None }, frame, crossfade }
    }

    /// Anchors a talkspurt at `frame`, which arrived at `now`. Playout starts `D` after the frame's jitter-free
    /// arrival (its frame time plus the least transit seen lately), so the first packet's own lateness isn't added
    /// to the whole talkspurt's delay; with no recent arrivals, `D` after `now`. Never before `now`, never later
    /// than `now` + `D`.
    fn anchor(&mut self, now: u64, frame: u64) {
        self.clear();
        let (target, base) = self.estimate(now);
        self.target = target;
        let late_by = base.map_or(0, |min| {
            let ideal = i128::from(frame) * i128::from(FRAME_NS) + min;
            u64::try_from(i128::from(now) - ideal).unwrap_or(0)
        });
        let start_at = now.saturating_add(target.saturating_sub(late_by));
        self.state = State::Waiting { first: frame, start_at };
        self.conceal_run = 0;
        self.stats.talkspurts += 1;
    }

    fn clear(&mut self) {
        for slot in self.slots.iter_mut() {
            slot.frame = None;
        }
        self.newest = None;
    }

    fn store(&mut self, frame: u64, opus: &[u8]) {
        let slot = &mut self.slots[(frame % WINDOW as u64) as usize];
        if slot.frame == Some(frame) {
            self.stats.duplicates += 1;
            return;
        }
        slot.frame = Some(frame);
        slot.len = opus.len();
        slot.bytes[..opus.len()].copy_from_slice(opus);
        self.newest = Some(self.newest.map_or(frame, |n| n.max(frame)));
    }

    /// Moves frame `frame`'s bytes to `play`, if held.
    fn take(&mut self, frame: u64) -> Option<usize> {
        let slot = &mut self.slots[(frame % WINDOW as u64) as usize];
        if slot.frame != Some(frame) {
            return None;
        }
        slot.frame = None;
        self.play[..slot.len].copy_from_slice(&slot.bytes[..slot.len]);
        Some(slot.len)
    }

    /// Copies frame `frame`'s bytes to `play` without consuming them, if held.
    fn peek(&mut self, frame: u64) -> Option<usize> {
        let slot = &self.slots[(frame % WINDOW as u64) as usize];
        if slot.frame != Some(frame) {
            return None;
        }
        self.play[..slot.len].copy_from_slice(&slot.bytes[..slot.len]);
        Some(slot.len)
    }

    fn reset_drift(&mut self) {
        self.lead_min = u64::MAX;
        self.lead_max = 0;
        self.lead_pulls = 0;
    }

    /// Forgets the arrival history. The ring then fills from slot 0, so `transit[..transit_len]` is always the
    /// valid part.
    fn reset_transit(&mut self) {
        self.transit_len = 0;
        self.transit_at = 0;
    }

    fn sample(&mut self, now: u64, frame: u64) {
        let transit = i128::from(now) - i128::from(frame) * i128::from(FRAME_NS);
        self.transit[self.transit_at] = (now, transit);
        self.transit_at = (self.transit_at + 1) % JITTER_SAMPLES;
        self.transit_len = (self.transit_len + 1).min(JITTER_SAMPLES);
    }

    /// The target delay from the last 2 s of arrivals (p95 of each arrival's lateness relative to the earliest one,
    /// plus a frame, clamped), and the least transit among them. Arrivals more than `STALE_NS` before `now` are too
    /// old to say where the sender's clock is now (it drifts, about 6 ms a minute at 100 ppm), so the base is `None`.
    fn estimate(&self, now: u64) -> (u64, Option<i128>) {
        let newest = (0..self.transit_len).map(|i| self.transit[i].0).max().unwrap_or(0);
        let mut recent = [0i128; JITTER_SAMPLES];
        let mut n = 0;
        for &(at, transit) in &self.transit[..self.transit_len] {
            if newest - at <= JITTER_WINDOW_NS {
                recent[n] = transit;
                n += 1;
            }
        }
        if n < JITTER_MIN_SAMPLES {
            return (D_START_NS, None);
        }
        let recent = &mut recent[..n];
        recent.sort_unstable();
        let base = recent[0];
        let p95 = recent[(n - 1) * 95 / 100] - base;
        let p95 = u64::try_from(p95).unwrap_or(u64::MAX);
        let fresh = now.saturating_sub(newest) <= STALE_NS;
        (p95.saturating_add(FRAME_NS).clamp(D_MIN_NS, D_MAX_NS), fresh.then_some(base))
    }
}

#[cfg(test)]
#[path = "jitter_tests.rs"]
mod tests;
