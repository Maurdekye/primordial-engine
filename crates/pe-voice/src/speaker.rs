//! One remote speaker's receive side (voice-design.md 3 and 5): its packets are parsed, admitted under its limits,
//! buffered, and turned into one 20 ms frame of PCM per pull through a [`Decode`] (pe-app wires the Opus codec).
//!
//! A decoder that fails on a frame, or panics (a peer's bytes must never take the voice thread down), gives
//! silence for that frame; a panic also resets the decoder. Both are counted.

use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::FRAME_SAMPLES;
use crate::jitter::{Frame, FrameIn, JitterBuffer};
use crate::limits::{Limits, Verdict};
use crate::packet::{Refused, Source, Tier, VoicePacket};

/// The codec, one instance per speaker and source: mono 48 kHz, 20 ms frames.
pub trait Decode {
    /// Decodes `opus` into `out`. `false` if the packet doesn't decode.
    fn decode(&mut self, opus: &[u8], out: &mut [f32; FRAME_SAMPLES]) -> bool;
    /// Recovers the frame before `next` from `next`'s in-band FEC.
    fn decode_fec(&mut self, next: &[u8], out: &mut [f32; FRAME_SAMPLES]) -> bool;
    /// Conceals one lost frame.
    fn conceal(&mut self, out: &mut [f32; FRAME_SAMPLES]) -> bool;
    /// Back to a fresh decoder (after a panic).
    fn reset(&mut self);
}

/// Samples of the crossfade after a skipped frame: 5 ms.
pub const CROSSFADE: usize = 240;

/// What a pull produced, for the mixer and the metrics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Produced {
    Audio,
    Silence,
}

/// Counters beyond the jitter buffer's and the limits'.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpeakerStats {
    pub refused: u64,
    pub wrong_source: u64,
    pub decode_errors: u64,
    pub decoder_panics: u64,
    /// Packets of the low-bitrate tier taken in.
    pub low_packets: u64,
}

/// One speaker's mic stream (the agent source, Q15, would be a second `Speaker`).
pub struct Speaker<D: Decode> {
    jitter: JitterBuffer,
    limits: Limits,
    decoder: D,
    source: Source,
    skipped: Box<[f32; FRAME_SAMPLES]>,
    pub stats: SpeakerStats,
}

impl<D: Decode> Speaker<D> {
    pub fn new(now: u64, source: Source, decoder: D) -> Self {
        Self {
            jitter: JitterBuffer::new(),
            limits: Limits::new(now),
            decoder,
            source,
            skipped: Box::new([0.0; FRAME_SAMPLES]),
            stats: SpeakerStats::default(),
        }
    }

    pub fn jitter(&self) -> &JitterBuffer {
        &self.jitter
    }

    /// Drops what the jitter buffer holds (it went unpulled while the speaker had no slot) and resets the decoder; the
    /// limits stay.
    pub fn restart(&mut self) {
        self.jitter.restart();
        // The decoder's state is as stale as the buffer was: the next talkspurt decodes from a fresh one.
        self.decoder.reset();
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Takes in one voice packet from this speaker's peer, arrived at `now`: each of its frames goes to the jitter
    /// buffer, from either tier. Frames heard twice around a tier change (pe-net's grace, voice_tier.rs) are
    /// duplicates there. The decoder runs on across a change: Opus decodes any stream of valid packets, and a
    /// changed encoder costs at most the transition's artifacts (pe-app's opus tests).
    pub fn receive(&mut self, now: u64, bytes: &[u8]) -> Result<(), Refused> {
        if self.limits.admit(now, bytes.len()) != Verdict::Admit {
            return Ok(()); // counted by the limits
        }
        let packet = VoicePacket::parse(bytes).inspect_err(|_| self.stats.refused += 1)?;
        if packet.source != self.source {
            self.stats.wrong_source += 1;
            return Ok(());
        }
        for (i, opus) in packet.frames().iter().enumerate() {
            self.jitter
                .push(now, &FrameIn { epoch: packet.epoch, frame: packet.frame + i as u64, opus, lead: i as u64 });
        }
        if packet.tier == Tier::Low {
            self.stats.low_packets += 1;
        }
        Ok(())
    }

    /// Fills `out` with this speaker's next 20 ms.
    pub fn next_frame(&mut self, now: u64, out: &mut [f32; FRAME_SAMPLES]) -> Produced {
        let pull = self.jitter.pull(now);
        if pull.frame == Frame::Silence {
            out.fill(0.0);
            return Produced::Silence;
        }
        // Each produced frame, and a skipped one decoded for its state, spends the decode budget.
        let has_skip = pull.skipped.is_some();
        let mut ok = true;
        if let Some(skipped) = pull.skipped
            && self.limits.decode_frame(now)
        {
            ok &= guarded(&mut self.decoder, &mut self.stats, |d| d.decode(skipped, &mut self.skipped));
        }
        if !self.limits.decode_frame(now) {
            out.fill(0.0);
            return Produced::Silence;
        }
        let frame = pull.frame;
        ok &= guarded(&mut self.decoder, &mut self.stats, |d| match frame {
            Frame::Opus(b) => d.decode(b, out),
            Frame::Fec(next) => d.decode_fec(next, out),
            Frame::Conceal => d.conceal(out),
            Frame::Silence => unreachable!("handled above"),
        });
        if !ok {
            self.stats.decode_errors += 1;
            out.fill(0.0);
            return Produced::Silence;
        }
        if has_skip {
            for (i, (o, s)) in out.iter_mut().zip(self.skipped.iter()).take(CROSSFADE).enumerate() {
                let w = (i as f32 + 0.5) / CROSSFADE as f32;
                *o = *o * w + *s * (1.0 - w);
            }
        }
        Produced::Audio
    }
}

/// Runs a decoder call, turning a panic into a failed frame and a reset decoder.
fn guarded<D: Decode>(decoder: &mut D, stats: &mut SpeakerStats, f: impl FnOnce(&mut D) -> bool) -> bool {
    match catch_unwind(AssertUnwindSafe(|| f(decoder))) {
        Ok(ok) => ok,
        Err(_) => {
            stats.decoder_panics += 1;
            decoder.reset();
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    /// A fake codec: a packet's first byte is a level the frame holds; FEC gives half of it; PLC repeats the last.
    #[derive(Default)]
    struct Fake {
        last: f32,
        resets: u32,
    }

    impl Decode for Fake {
        fn decode(&mut self, opus: &[u8], out: &mut [f32; FRAME_SAMPLES]) -> bool {
            if opus[0] == 0xff {
                panic!("a hostile packet");
            }
            if opus[0] == 0xfe {
                return false;
            }
            self.last = f32::from(opus[0]) / 100.0;
            out.fill(self.last);
            true
        }
        fn decode_fec(&mut self, next: &[u8], out: &mut [f32; FRAME_SAMPLES]) -> bool {
            out.fill(f32::from(next[0]) / 200.0);
            true
        }
        fn conceal(&mut self, out: &mut [f32; FRAME_SAMPLES]) -> bool {
            out.fill(self.last);
            true
        }
        fn reset(&mut self) {
            self.resets += 1;
            self.last = 0.0;
        }
    }

    fn packet(frame: u64, level: u8) -> Vec<u8> {
        let mut out = Vec::new();
        VoicePacket::new(Source::Mic, 0, frame, Tier::Normal, &[&[level, 1, 2, 3]]).write(&mut out);
        out
    }

    /// A restart (a speaker that waited for a slot) resets the decoder with the buffer, so nothing stale is decoded
    /// against (@shader-reviewer's Low on 488e304c).
    #[test]
    fn a_restart_resets_the_decoder_too() {
        let mut s = Speaker::new(0, Source::Mic, Fake::default());
        s.receive(0, &packet(0, 10)).unwrap();
        s.restart();
        assert_eq!(s.decoder.resets, 1);
    }

    #[test]
    fn packets_play_after_the_start_delay() {
        let mut s = Speaker::new(0, Source::Mic, Fake::default());
        let mut out = [0f32; FRAME_SAMPLES];
        let mut levels = Vec::new();
        for i in 0..20u64 {
            s.receive(i * 20 * MS, &packet(i, 10 + i as u8)).unwrap();
            if s.next_frame(i * 20 * MS + MS, &mut out) == Produced::Audio {
                levels.push((out[0] * 100.0).round() as u8);
            }
        }
        assert_eq!(levels, (10..10 + levels.len() as u8).collect::<Vec<_>>());
        assert!(levels.len() >= 15);
    }

    #[test]
    fn a_panicking_decoder_gives_silence_and_is_reset() {
        // Packets arrive in step with playback, as in the test above (all queued up front, the buffer would drop
        // the early ones as late, the hostile one with them).
        let mut s = Speaker::new(0, Source::Mic, Fake::default());
        let mut out = [1f32; FRAME_SAMPLES];
        let mut produced = Vec::new();
        for i in 0..20u64 {
            let level = if i == 5 { 0xff } else { 20 };
            s.receive(i * 20 * MS, &packet(i, level)).unwrap();
            produced.push(s.next_frame(i * 20 * MS + MS, &mut out));
        }
        assert_eq!(s.stats.decoder_panics, 1);
        assert_eq!(s.decoder.resets, 1);
        assert_eq!(s.stats.decode_errors, 1);
        assert!(produced.iter().filter(|p| **p == Produced::Audio).count() >= 14);
    }

    #[test]
    fn malformed_and_foreign_packets_are_counted() {
        let mut s = Speaker::new(0, Source::Mic, Fake::default());
        assert!(s.receive(0, &[9, 9, 9]).is_err());
        let mut agent = Vec::new();
        VoicePacket::new(Source::Agent, 0, 0, Tier::Normal, &[&[1]]).write(&mut agent);
        s.receive(0, &agent).unwrap();
        assert_eq!((s.stats.refused, s.stats.wrong_source), (1, 1));
    }

    /// Frames 0..60 at 20 ms, sent as the tier `tier_of(frame)` says: a normal packet per frame, or a low packet of
    /// three each 60 ms. Returns each pull's level (0 for silence) once playout has started.
    fn play(tier_of: impl Fn(u64) -> Tier) -> (Vec<u8>, Speaker<Fake>) {
        let mut s = Speaker::new(0, Source::Mic, Fake::default());
        let mut out = [0f32; FRAME_SAMPLES];
        let mut levels = Vec::new();
        for i in 0..60u64 {
            let at = i * 20 * MS;
            match tier_of(i) {
                Tier::Normal => s.receive(at, &packet(i, 10 + i as u8)).unwrap(),
                Tier::Low if i % 3 == 2 => {
                    let f = |k: u64| [10 + k as u8, 1, 2];
                    let (a, b, c) = (f(i - 2), f(i - 1), f(i));
                    let mut p = Vec::new();
                    VoicePacket::new(Source::Mic, 0, i - 2, Tier::Low, &[&a, &b, &c]).write(&mut p);
                    s.receive(at, &p).unwrap();
                }
                Tier::Low => {}
            }
            if s.next_frame(at + MS, &mut out) == Produced::Audio {
                levels.push((out[0] * 100.0).round() as u8);
            }
        }
        (levels, s)
    }

    /// A low-tier packet's three frames play in order, as three normal packets would; its jitter target covers the
    /// 40 ms the first frame waited for the packet to fill.
    #[test]
    fn a_low_tier_stream_plays_every_frame_in_order() {
        let (levels, s) = play(|_| Tier::Low);
        assert_eq!(levels, (10..10 + levels.len() as u8).collect::<Vec<_>>());
        assert!(levels.len() >= 50, "{} frames played", levels.len());
        assert_eq!(s.stats.low_packets, 20);
        assert_eq!(s.jitter().stats.concealed, 0);
    }

    /// Switching tiers mid-talkspurt, up and down, loses nothing when the sender's switch keeps pe-net's rule
    /// (voice_tier.rs: a move up still sends the low packet being filled).
    #[test]
    fn a_tier_change_mid_talkspurt_plays_on() {
        // Low to 20, Normal from 18 (the low packet 18-20 still goes), Low again from 39.
        let (levels, s) = play(|i| match i {
            0..=17 => Tier::Low,
            18..=20 => {
                if i == 20 {
                    Tier::Low
                } else {
                    Tier::Normal
                }
            }
            21..=38 => Tier::Normal,
            _ => Tier::Low,
        });
        assert_eq!(levels, (10..10 + levels.len() as u8).collect::<Vec<_>>());
        assert!(levels.len() >= 50, "{} frames played", levels.len());
        assert_eq!(s.jitter().stats.concealed, 0);
    }

    /// A talkspurt that starts in Normal keeps Normal's shorter target, so after a move down its first low packet's
    /// first frame or two may come too late and be concealed (the next talkspurt's target covers the low tier).
    #[test]
    fn a_move_down_mid_talkspurt_costs_at_most_two_frames() {
        let (levels, s) = play(|i| if i < 30 { Tier::Normal } else { Tier::Low });
        let j = s.jitter().stats;
        println!(
            "{levels:?}
{j:?}"
        );
        assert!(j.concealed + j.fec <= 2, "{j:?}");
        assert!(levels.len() >= 50, "{} frames played", levels.len());
    }

    #[test]
    fn a_flood_is_cut_to_the_limits() {
        let mut s = Speaker::new(0, Source::Mic, Fake::default());
        for i in 0..1_000u64 {
            s.receive(i * MS, &packet(i, 5)).unwrap();
        }
        assert!(s.limits().refused_rate > 300);
    }
}
