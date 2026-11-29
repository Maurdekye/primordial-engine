//! The voice packet (voice-design.md 4). pe-net carries it as opaque bytes on its voice lane and never decodes it.
//!
//! | Field | Size | Meaning |
//! |---|---|---|
//! | version | 1 B | [`VERSION`] |
//! | source/epoch | 1 B | low 2 bits: [`Source`]; high 6 bits: the stream epoch |
//! | frame | QUIC varint, shortest form | the first frame's 20 ms index since the epoch began |
//! | shape | 1 B | low 2 bits: the frame count, 1 to [`MAX_BUNDLE`]; bit 7: the [`Tier`]; the rest 0 |
//! | lengths | a varint each, shortest form | every frame's Opus length but the last's, 1 to [`MAX_OPUS`] |
//! | opus | rest | the frames' Opus packets in order, the last one taking the rest |
//!
//! The normal tier sends one frame per packet, the low-bitrate tier three (60 ms; transport.md 3.7, pe-net
//! voice_tier.rs). Version 2 since the low tier: both sides run one build, as pe-net's datagrams already require.
//! A changed epoch, wrapped or not, only ever means "a new talkspurt, re-anchor": the receiver never orders epochs.

/// The packet format version.
pub const VERSION: u8 = 2;
/// The largest Opus packet (RFC 6716 3.2.1: 1,275 bytes of frame data after the TOC byte).
pub const MAX_OPUS: usize = 1_276;
/// Frames in one packet at most: the low tier's 60 ms.
pub const MAX_BUNDLE: usize = 3;
/// The largest voice packet: version, source/epoch, an 8-byte varint, the shape and one largest Opus packet. A
/// bundle must fit too (the low tier's frames are capped at [`MAX_LOW_OPUS`]).
pub const MAX_PACKET: usize = 3 + 8 + MAX_OPUS;
/// The low tier's largest Opus frame, so three always fit in [`MAX_PACKET`] with their lengths.
pub const MAX_LOW_OPUS: usize = 400;
/// Epochs are 6 bits.
pub const EPOCHS: u8 = 64;
/// The largest frame index a varint holds (RFC 9000 16: 2^62 - 1).
pub const MAX_FRAME: u64 = (1 << 62) - 1;

/// Where a voice stream comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Source {
    /// The player's microphone.
    Mic = 0,
    /// Reserved: the player's agent speaking aloud (Q15, D85). Parsed, so a later build's packets are understood.
    Agent = 1,
}

/// Which encoding a packet carries (pe-net picks one per link).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tier {
    /// About 24 kbit/s, one frame per packet.
    Normal = 0,
    /// About 12 kbit/s, wideband, three frames per packet.
    Low = 1,
}

/// One parsed voice packet, borrowing the Opus bytes: one to [`MAX_BUNDLE`] consecutive frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoicePacket<'a> {
    pub source: Source,
    /// 0..[`EPOCHS`].
    pub epoch: u8,
    /// The first frame's index; frame `i` of the packet is `frame + i`.
    pub frame: u64,
    pub tier: Tier,
    opus: [&'a [u8]; MAX_BUNDLE],
    count: usize,
}

/// Why a packet was refused. Every refusal is counted by the caller, never a panic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    Short,
    Version(u8),
    /// A source this build doesn't know (2 or 3).
    Source(u8),
    /// A varint is truncated or not in its shortest form.
    Varint,
    /// A frame count of 0, or shape bits this build doesn't know.
    Shape(u8),
    /// A frame with no Opus bytes.
    Empty,
    /// More than [`MAX_OPUS`] Opus bytes in a frame, more than [`MAX_PACKET`] bytes in all, or frames past
    /// [`MAX_FRAME`].
    Long,
}

impl<'a> VoicePacket<'a> {
    /// A packet of `frames`, the first at index `frame`.
    ///
    /// # Panics
    /// With no frames or more than [`MAX_BUNDLE`]: the sender's own bug.
    pub fn new(source: Source, epoch: u8, frame: u64, tier: Tier, frames: &[&'a [u8]]) -> Self {
        assert!((1..=MAX_BUNDLE).contains(&frames.len()), "{} frames in one packet", frames.len());
        let mut opus: [&[u8]; MAX_BUNDLE] = [&[]; MAX_BUNDLE];
        opus[..frames.len()].copy_from_slice(frames);
        Self { source, epoch, frame, tier, opus, count: frames.len() }
    }

    /// The packet's frames' Opus bytes, in order.
    pub fn frames(&self) -> &[&'a [u8]] {
        &self.opus[..self.count]
    }

    /// Parses a packet from a peer's bytes.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, Refused> {
        let [version, tag, rest @ ..] = bytes else { return Err(Refused::Short) };
        if *version != VERSION {
            return Err(Refused::Version(*version));
        }
        if bytes.len() > MAX_PACKET {
            return Err(Refused::Long);
        }
        let source = match tag & 3 {
            0 => Source::Mic,
            1 => Source::Agent,
            other => return Err(Refused::Source(other)),
        };
        let (frame, used) = read_varint(rest).ok_or(Refused::Varint)?;
        let [shape, rest @ ..] = &rest[used..] else { return Err(Refused::Short) };
        let mut rest = rest;
        let count = usize::from(shape & 3);
        if count == 0 || shape & 0x7c != 0 {
            return Err(Refused::Shape(*shape));
        }
        let tier = if shape & 0x80 == 0 { Tier::Normal } else { Tier::Low };
        if frame > MAX_FRAME - (count as u64 - 1) {
            return Err(Refused::Long);
        }
        let mut lens = [0usize; MAX_BUNDLE];
        for len in &mut lens[..count - 1] {
            let (n, used) = read_varint(rest).ok_or(Refused::Varint)?;
            rest = &rest[used..];
            *len = usize::try_from(n).map_err(|_| Refused::Long)?;
        }
        let mut opus: [&[u8]; MAX_BUNDLE] = [&[]; MAX_BUNDLE];
        for (i, o) in opus[..count].iter_mut().enumerate() {
            let len = if i + 1 == count { rest.len() } else { lens[i] };
            if len == 0 {
                return Err(Refused::Empty);
            }
            if len > MAX_OPUS {
                return Err(Refused::Long);
            }
            let (this, more) = rest.split_at_checked(len).ok_or(Refused::Short)?;
            *o = this;
            rest = more;
        }
        Ok(Self { source, epoch: tag >> 2, frame, tier, opus, count })
    }

    /// Appends the packet's bytes to `out`.
    ///
    /// # Panics
    /// On a packet this build would refuse: an epoch of 64 or more, frames past [`MAX_FRAME`], a frame's Opus
    /// bytes empty or over [`MAX_OPUS`], or more than [`MAX_PACKET`] bytes in all. Those are the sender's own bugs,
    /// never a peer's input.
    pub fn write(&self, out: &mut Vec<u8>) {
        assert!(self.epoch < EPOCHS, "epoch {} is over 6 bits", self.epoch);
        assert!(self.frame <= MAX_FRAME - (self.count as u64 - 1), "frames past 62 bits");
        let start = out.len();
        out.push(VERSION);
        out.push(self.epoch << 2 | self.source as u8);
        write_varint(self.frame, out);
        out.push((self.tier as u8) << 7 | self.count as u8);
        for o in &self.frames()[..self.count - 1] {
            write_varint(o.len() as u64, out);
        }
        for o in self.frames() {
            assert!(!o.is_empty() && o.len() <= MAX_OPUS, "opus packet of {} bytes", o.len());
            out.extend_from_slice(o);
        }
        assert!(out.len() - start <= MAX_PACKET, "voice packet of {} bytes", out.len() - start);
    }
}

/// The low tier's sender side: collects 20 ms frames into packets of up to [`MAX_BUNDLE`], each ending at a frame
/// index that is 2 mod 3, so packets line up however a talkspurt starts. A gap (the gate closed) sends the frames
/// held so far at once: [`Bundler::push`] when the next frame isn't the one after, [`Bundler::flush`] when the
/// capture has moved past without one.
pub struct Bundler {
    first: u64,
    count: usize,
    lens: [usize; MAX_BUNDLE],
    bytes: [[u8; MAX_LOW_OPUS]; MAX_BUNDLE],
    out: Vec<u8>,
}

impl Default for Bundler {
    fn default() -> Self {
        Self {
            first: 0,
            count: 0,
            lens: [0; MAX_BUNDLE],
            bytes: [[0; MAX_LOW_OPUS]; MAX_BUNDLE],
            out: Vec::with_capacity(MAX_PACKET),
        }
    }
}

impl Bundler {
    /// Takes frame `index`'s Opus bytes (at most [`MAX_LOW_OPUS`]); hands each packet that completes to `emit`.
    ///
    /// # Panics
    /// On Opus bytes empty or over [`MAX_LOW_OPUS`]: the low encoder's output is capped there.
    pub fn push(&mut self, source: Source, epoch: u8, index: u64, opus: &[u8], mut emit: impl FnMut(&[u8])) {
        assert!(!opus.is_empty() && opus.len() <= MAX_LOW_OPUS, "low-tier frame of {} bytes", opus.len());
        if self.count > 0 && index != self.first + self.count as u64 {
            self.send(source, epoch, &mut emit);
        }
        if self.count == 0 {
            self.first = index;
        }
        self.bytes[self.count][..opus.len()].copy_from_slice(opus);
        self.lens[self.count] = opus.len();
        self.count += 1;
        if index % MAX_BUNDLE as u64 == MAX_BUNDLE as u64 - 1 || self.count == MAX_BUNDLE {
            self.send(source, epoch, &mut emit);
        }
    }

    /// The capture's next frame index is `next`: if the frame after those held has passed unsent, send them now.
    pub fn flush(&mut self, source: Source, epoch: u8, next: u64, mut emit: impl FnMut(&[u8])) {
        if self.count > 0 && next > self.first + self.count as u64 {
            self.send(source, epoch, &mut emit);
        }
    }

    /// Drops what is held (a new epoch).
    pub fn clear(&mut self) {
        self.count = 0;
    }

    fn send(&mut self, source: Source, epoch: u8, emit: &mut impl FnMut(&[u8])) {
        let mut frames: [&[u8]; MAX_BUNDLE] = [&[]; MAX_BUNDLE];
        for (i, f) in frames[..self.count].iter_mut().enumerate() {
            *f = &self.bytes[i][..self.lens[i]];
        }
        self.out.clear();
        VoicePacket::new(source, epoch, self.first, Tier::Low, &frames[..self.count]).write(&mut self.out);
        self.count = 0;
        emit(&self.out);
    }
}

/// A QUIC varint (RFC 9000 16), in its shortest form only: every value has exactly one encoding, as pe-net's
/// framing requires of its own (transport.md 3.6).
fn read_varint(bytes: &[u8]) -> Option<(u64, usize)> {
    let first = *bytes.first()?;
    let len = 1usize << (first >> 6);
    let raw = bytes.get(..len)?;
    let mut value = u64::from(first & 0x3f);
    for &b in &raw[1..] {
        value = value << 8 | u64::from(b);
    }
    (varint_len(value) == len).then_some((value, len))
}

fn varint_len(value: u64) -> usize {
    match value {
        0..=0x3f => 1,
        0x40..=0x3fff => 2,
        0x4000..=0x3fff_ffff => 4,
        _ => 8,
    }
}

fn write_varint(value: u64, out: &mut Vec<u8>) {
    assert!(value <= MAX_FRAME, "frame {value} is over 62 bits");
    let len = varint_len(value);
    let tag = (len.trailing_zeros() as u64) << (8 * len as u64 - 2);
    out.extend_from_slice(&(value | tag).to_be_bytes()[8 - len..]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(p: VoicePacket) -> Vec<u8> {
        let mut out = Vec::new();
        p.write(&mut out);
        out
    }

    fn one(source: Source, epoch: u8, frame: u64, opus: &[u8]) -> VoicePacket<'_> {
        VoicePacket::new(source, epoch, frame, Tier::Normal, &[opus])
    }

    #[test]
    fn packets_round_trip_at_every_varint_length() {
        let opus = [0x78, 1, 2, 3];
        for frame in [0, 63, 64, 16_383, 16_384, 0x3fff_ffff, 0x4000_0000, MAX_FRAME - 2] {
            for (source, epoch) in [(Source::Mic, 0), (Source::Agent, 63)] {
                let p = one(source, epoch, frame, &opus);
                let b = bytes(p);
                assert_eq!(VoicePacket::parse(&b), Ok(p), "frame {frame}");
                assert_eq!(b.len(), 3 + varint_len(frame) + opus.len());
                let low = VoicePacket::new(source, epoch, frame, Tier::Low, &[&opus, &[1; 70], &[2]]);
                let b = bytes(low);
                assert_eq!(VoicePacket::parse(&b), Ok(low), "frame {frame}");
                assert_eq!(low.frames(), [&opus[..], &[1; 70], &[2]]);
                assert_eq!(b.len(), 3 + varint_len(frame) + 1 + 2 + opus.len() + 70 + 1);
            }
        }
    }

    #[test]
    fn known_encodings() {
        let p = one(Source::Mic, 5, 37, &[9]);
        assert_eq!(bytes(p), [2, 5 << 2, 37, 1, 9]);
        let p = one(Source::Agent, 0, 15_293, &[9]);
        // RFC 9000 A.1's two-byte example: 15,293 is 0x7bbd.
        assert_eq!(bytes(p), [2, 1, 0x7b, 0xbd, 1, 9]);
        let p = VoicePacket::new(Source::Mic, 0, 6, Tier::Low, &[&[7], &[8, 8], &[9]]);
        assert_eq!(bytes(p), [2, 0, 6, 0x83, 1, 2, 7, 8, 8, 9]);
    }

    #[test]
    fn a_longer_varint_form_is_refused() {
        // 37 in two bytes (RFC 9000 A.1: 0x4025) is a valid QUIC encoding, but not the shortest.
        assert_eq!(VoicePacket::parse(&[2, 0, 0x40, 0x25, 1, 9]), Err(Refused::Varint));
        assert_eq!(VoicePacket::parse(&[2, 0, 0x80, 0, 0, 37, 1, 9]), Err(Refused::Varint));
        // A frame length in a longer form than it needs.
        assert_eq!(VoicePacket::parse(&[2, 0, 0, 2, 0x40, 1, 7, 9]), Err(Refused::Varint));
    }

    #[test]
    fn malformed_packets_are_refused() {
        assert_eq!(VoicePacket::parse(&[]), Err(Refused::Short));
        assert_eq!(VoicePacket::parse(&[2]), Err(Refused::Short));
        assert_eq!(VoicePacket::parse(&[1, 0, 0, 9]), Err(Refused::Version(1)), "AV1's version 1");
        assert_eq!(VoicePacket::parse(&[2, 2, 0, 1, 9]), Err(Refused::Source(2)));
        assert_eq!(VoicePacket::parse(&[2, 3, 0, 1, 9]), Err(Refused::Source(3)));
        assert_eq!(VoicePacket::parse(&[2, 0]), Err(Refused::Varint));
        assert_eq!(VoicePacket::parse(&[2, 0, 0x7b]), Err(Refused::Varint));
        assert_eq!(VoicePacket::parse(&[2, 0, 0]), Err(Refused::Short), "no shape");
        assert_eq!(VoicePacket::parse(&[2, 0, 0, 0, 9]), Err(Refused::Shape(0)), "no frames");
        assert_eq!(VoicePacket::parse(&[2, 0, 0, 0x05, 9]), Err(Refused::Shape(5)), "unknown shape bits");
        assert_eq!(VoicePacket::parse(&[2, 0, 0, 1]), Err(Refused::Empty));
        assert_eq!(VoicePacket::parse(&[2, 0, 0, 2, 0, 9]), Err(Refused::Empty), "an empty first frame");
        assert_eq!(VoicePacket::parse(&[2, 0, 0, 2, 5, 9]), Err(Refused::Short), "a length past the end");
        assert_eq!(VoicePacket::parse(&[2, 0, 0, 2, 1, 9]), Err(Refused::Empty), "no last frame");
        // The last frames past 2^62 - 1.
        let mut far = vec![2, 0];
        write_varint(MAX_FRAME - 1, &mut far);
        far.extend([3, 1, 1, 7, 8, 9]);
        assert_eq!(VoicePacket::parse(&far), Err(Refused::Long));
        let mut long = vec![2, 0, 0, 1];
        long.extend(std::iter::repeat_n(0, MAX_OPUS));
        assert!(VoicePacket::parse(&long).is_ok());
        long.push(0);
        assert_eq!(VoicePacket::parse(&long), Err(Refused::Long));
        // Each frame within MAX_OPUS, the whole over MAX_PACKET.
        let mut big = vec![2, 0, 0, 2, 0x44, 0x00];
        big.extend(std::iter::repeat_n(1, 0x400 + 700));
        assert_eq!(VoicePacket::parse(&big), Err(Refused::Long));
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        // Every one- and two-byte string in each position, then a deterministic sweep of longer ones.
        for a in 0..=255u8 {
            let _ = VoicePacket::parse(&[a]);
            for b in 0..=255u8 {
                let _ = VoicePacket::parse(&[a, b]);
                let _ = VoicePacket::parse(&[2, a, b]);
                let _ = VoicePacket::parse(&[2, 0, a, b]);
                let _ = VoicePacket::parse(&[2, 0, 0, a, b]);
                let _ = VoicePacket::parse(&[2, 0, 0, 3, a, b, 9]);
            }
        }
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut parsed = 0;
        for _ in 0..100_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let len = (x % 1_400) as usize;
            let mut buf: Vec<u8> = (0..len).map(|i| (x >> (i % 56)) as u8 ^ i as u8).collect();
            if buf.len() > 6 && x & 1 == 0 {
                // Mostly-valid bundles: a good header, then lengths and frames as the bytes fall.
                buf[..4].copy_from_slice(&[2, 0, 0, 0x81 + (x >> 8) as u8 % 3]);
                buf[4] &= 0x3f;
                buf[5] &= 0x3f;
            }
            if let Ok(p) = VoicePacket::parse(&buf) {
                parsed += 1;
                assert_eq!(bytes(p), buf, "a parsed packet writes back to the same bytes");
            }
        }
        assert!(parsed > 1_000, "the sweep reaches the frame parsing: {parsed} parsed");
    }

    fn bundles(frames: &[u64], flush_at: Option<u64>) -> Vec<(u64, usize)> {
        let mut b = Bundler::default();
        let mut out = Vec::new();
        let mut check = |p: &[u8]| {
            let p = VoicePacket::parse(p).unwrap();
            assert_eq!((p.tier, p.epoch), (Tier::Low, 1));
            for (i, o) in p.frames().iter().enumerate() {
                let f = p.frame + i as u64;
                assert_eq!(*o, [f as u8 + 1], "frame {f} holds its own bytes");
            }
            out.push((p.frame, p.frames().len()));
        };
        for &f in frames {
            b.push(Source::Mic, 1, f, &[f as u8 + 1], &mut check);
        }
        if let Some(next) = flush_at {
            b.flush(Source::Mic, 1, next, &mut check);
        }
        out
    }

    #[test]
    fn the_bundler_ends_packets_on_frames_2_mod_3_and_sends_at_a_gap() {
        assert_eq!(bundles(&[0, 1, 2, 3, 4, 5], None), [(0, 3), (3, 3)]);
        assert_eq!(bundles(&[4, 5, 6, 7, 8], None), [(4, 2), (6, 3)], "a talkspurt starting mid-bundle");
        assert_eq!(bundles(&[0, 1, 5, 6], None), [(0, 2), (5, 1)], "the gap sends 0-1 at once");
        assert_eq!(bundles(&[9, 10], Some(11)), [], "frame 11 may still come");
        assert_eq!(bundles(&[9, 10], Some(12)), [(9, 2)], "frame 11 passed unsent");
    }
}
