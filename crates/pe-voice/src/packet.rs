//! The voice packet (voice-design.md 4). pe-net carries it as opaque bytes on its voice lane and never decodes it.
//!
//! | Field | Size | Meaning |
//! |---|---|---|
//! | version | 1 B | [`VERSION`] |
//! | source/epoch | 1 B | low 2 bits: [`Source`]; high 6 bits: the stream epoch |
//! | frame | QUIC varint, shortest form | 20 ms frame index since the epoch began |
//! | opus | rest | one Opus packet, 1 to [`MAX_OPUS`] bytes |
//!
//! A changed epoch, wrapped or not, only ever means "a new talkspurt, re-anchor": the receiver never orders epochs.

/// The packet format version.
pub const VERSION: u8 = 1;
/// The largest Opus packet (RFC 6716 3.2.1: 1,275 bytes of frame data after the TOC byte).
pub const MAX_OPUS: usize = 1_276;
/// The largest voice packet: version, source/epoch, an 8-byte varint and the largest Opus packet.
pub const MAX_PACKET: usize = 2 + 8 + MAX_OPUS;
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

/// One parsed voice packet, borrowing the Opus bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoicePacket<'a> {
    pub source: Source,
    /// 0..[`EPOCHS`].
    pub epoch: u8,
    pub frame: u64,
    pub opus: &'a [u8],
}

/// Why a packet was refused. Every refusal is counted by the caller, never a panic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    Short,
    Version(u8),
    /// A source this build doesn't know (2 or 3).
    Source(u8),
    /// The frame varint is truncated or not in its shortest form.
    Varint,
    /// No Opus bytes.
    Empty,
    /// More than [`MAX_OPUS`] Opus bytes.
    Long,
}

impl<'a> VoicePacket<'a> {
    /// Parses a packet from a peer's bytes.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, Refused> {
        let [version, tag, rest @ ..] = bytes else { return Err(Refused::Short) };
        if *version != VERSION {
            return Err(Refused::Version(*version));
        }
        let source = match tag & 3 {
            0 => Source::Mic,
            1 => Source::Agent,
            other => return Err(Refused::Source(other)),
        };
        let (frame, used) = read_varint(rest).ok_or(Refused::Varint)?;
        let opus = &rest[used..];
        if opus.is_empty() {
            return Err(Refused::Empty);
        }
        if opus.len() > MAX_OPUS {
            return Err(Refused::Long);
        }
        Ok(Self { source, epoch: tag >> 2, frame, opus })
    }

    /// Appends the packet's bytes to `out`.
    ///
    /// # Panics
    /// On a packet this build would refuse: an epoch of 64 or more, a frame past [`MAX_FRAME`], or Opus bytes
    /// empty or over [`MAX_OPUS`]. Those are the sender's own bugs, never a peer's input.
    pub fn write(&self, out: &mut Vec<u8>) {
        assert!(self.epoch < EPOCHS, "epoch {} is over 6 bits", self.epoch);
        assert!(!self.opus.is_empty() && self.opus.len() <= MAX_OPUS, "opus packet of {} bytes", self.opus.len());
        out.push(VERSION);
        out.push(self.epoch << 2 | self.source as u8);
        write_varint(self.frame, out);
        out.extend_from_slice(self.opus);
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

    #[test]
    fn packets_round_trip_at_every_varint_length() {
        let opus = [0x78, 1, 2, 3];
        for frame in [0, 63, 64, 16_383, 16_384, 0x3fff_ffff, 0x4000_0000, MAX_FRAME] {
            for (source, epoch) in [(Source::Mic, 0), (Source::Agent, 63)] {
                let p = VoicePacket { source, epoch, frame, opus: &opus };
                let b = bytes(p);
                assert_eq!(VoicePacket::parse(&b), Ok(p), "frame {frame}");
                assert_eq!(b.len(), 2 + varint_len(frame) + opus.len());
            }
        }
    }

    #[test]
    fn known_encodings() {
        let p = VoicePacket { source: Source::Mic, epoch: 5, frame: 37, opus: &[9] };
        assert_eq!(bytes(p), [1, 5 << 2, 37, 9]);
        let p = VoicePacket { source: Source::Agent, epoch: 0, frame: 15_293, opus: &[9] };
        // RFC 9000 A.1's two-byte example: 15,293 is 0x7bbd.
        assert_eq!(bytes(p), [1, 1, 0x7b, 0xbd, 9]);
    }

    #[test]
    fn a_longer_varint_form_is_refused() {
        // 37 in two bytes (RFC 9000 A.1: 0x4025) is a valid QUIC encoding, but not the shortest.
        assert_eq!(VoicePacket::parse(&[1, 0, 0x40, 0x25, 9]), Err(Refused::Varint));
        assert_eq!(VoicePacket::parse(&[1, 0, 0x80, 0, 0, 37, 9]), Err(Refused::Varint));
    }

    #[test]
    fn malformed_packets_are_refused() {
        assert_eq!(VoicePacket::parse(&[]), Err(Refused::Short));
        assert_eq!(VoicePacket::parse(&[1]), Err(Refused::Short));
        assert_eq!(VoicePacket::parse(&[2, 0, 0, 9]), Err(Refused::Version(2)));
        assert_eq!(VoicePacket::parse(&[1, 2, 0, 9]), Err(Refused::Source(2)));
        assert_eq!(VoicePacket::parse(&[1, 3, 0, 9]), Err(Refused::Source(3)));
        assert_eq!(VoicePacket::parse(&[1, 0]), Err(Refused::Varint));
        assert_eq!(VoicePacket::parse(&[1, 0, 0x7b]), Err(Refused::Varint));
        assert_eq!(VoicePacket::parse(&[1, 0, 0]), Err(Refused::Empty));
        let mut long = vec![1, 0, 0];
        long.extend(std::iter::repeat_n(0, MAX_OPUS));
        assert!(VoicePacket::parse(&long).is_ok());
        long.push(0);
        assert_eq!(VoicePacket::parse(&long), Err(Refused::Long));
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        // Every one- and two-byte string, then a deterministic sweep of longer ones.
        for a in 0..=255u8 {
            let _ = VoicePacket::parse(&[a]);
            for b in 0..=255u8 {
                let _ = VoicePacket::parse(&[a, b]);
                let _ = VoicePacket::parse(&[1, a, b]);
                let _ = VoicePacket::parse(&[1, 0, a, b]);
            }
        }
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..100_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let len = (x % 1_400) as usize;
            let buf: Vec<u8> = (0..len).map(|i| (x >> (i % 56)) as u8 ^ i as u8).collect();
            if let Ok(p) = VoicePacket::parse(&buf) {
                assert_eq!(bytes(p), buf, "a parsed packet writes back to the same bytes");
            }
        }
    }
}
