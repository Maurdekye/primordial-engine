//! The connection lifecycle's messages (transport.md 6.3-6.6): the hello, the welcome, and the close reasons.
//!
//! These are pe-net's own bytes. Each travels alone on a unidirectional stream whose first byte names it, and each
//! is bounded: anything malformed or over a bound is a [`FrameError`], never a panic (2.5).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use pe_seams::PeerId;

use crate::lanes::{FrameError, Reader, put_varint};

/// Format version of the hello and the welcome: 2 since one endpoint (the hello's `tag` and `meant`, the welcome's
/// `tags`).
const VERSION: u8 = 2;
/// Bounds on what a peer may send (2.5's "no panics on a peer's input" also means no unbounded allocation).
pub const MAX_BUILD: usize = 64;
pub const MAX_TOKEN: usize = 64;
pub const MAX_ADDRS: usize = 16;
pub const MAX_MEMBERS: usize = 1024;
pub const MAX_AGREE: usize = 64 * 1024;
/// The largest hello and welcome on the wire.
pub const MAX_HELLO: usize = 4 * 1024;
pub const MAX_WELCOME: usize = 1 << 20;

/// What each side says first, after the handshake (6.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hello {
    pub protocol: u16,
    /// The engine build id.
    pub build: Vec<u8>,
    /// The physics self-test's digest, and when it ran (Unix seconds).
    pub selftest: [u8; 32],
    pub selftest_unix_s: u64,
    /// The line it means (`LineId`, `docs/spec/world-model.md` r9).
    pub line: [u8; 32],
    /// The invite id or token.
    pub token: Vec<u8>,
    pub addrs: Vec<SocketAddr>,
    /// Whether its clock is ready (5.4).
    pub clock_ready: bool,
    /// (One endpoint, 6.1) The sender's own session tag on its socket's mux: a dial back to it names it. All zeros on
    /// a socket of its own.
    pub tag: [u8; 4],
    /// (One endpoint) The tag the dialler meant to reach (all zeros: none, or an acceptor's own hello). An acceptor on
    /// a mux refuses a hello that meant another session (`CloseCode::Session`): every session on a machine has the
    /// machine's key, so the pinned key alone can't tell (@engine-architect).
    pub meant: [u8; 4],
}

/// The close reasons of 6.6, sent as QUIC application error codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum CloseCode {
    Left = 0,
    Protocol = 1,
    Build = 2,
    SelfTest = 3,
    Line = 4,
    NotAdmitted = 5,
    Fault = 6,
    Clock = 7,
    Overloaded = 8,
    /// Removed from the session's member list, the present set (M2 F6): its session links are refused until it is
    /// back on the list. A join with an invite's token still goes to the join rule: removal is not a ban.
    Removed = 9,
    /// (The split-on-proof item) The session split from this key: an admin's game held proof that one side cheated, or
    /// the other side's link closed with this code. Every handshake of the key is refused for the rest of the session,
    /// a join's included: unlike a removal, this is no ordinary leave.
    Split = 10,
    /// (One endpoint) The dial reached another session on that machine's mux than the one it meant (the hello's
    /// `meant`): a bug or a spoofed tag. Refused at once, never admitted.
    Session = 11,
}

impl CloseCode {
    pub fn from_u64(v: u64) -> Option<Self> {
        Some(match v {
            0 => Self::Left,
            1 => Self::Protocol,
            2 => Self::Build,
            3 => Self::SelfTest,
            4 => Self::Line,
            5 => Self::NotAdmitted,
            6 => Self::Fault,
            7 => Self::Clock,
            8 => Self::Overloaded,
            9 => Self::Removed,
            10 => Self::Split,
            11 => Self::Session,
            _ => return None,
        })
    }
}

/// A refusal: its code, and the two values that differ (or why), for the joiner to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub code: CloseCode,
    pub detail: String,
}

/// The detail of [`Refusal::removed`], for the removed machine to show.
pub const REMOVED: &str = "removed from this session";

/// The detail of [`Refusal::split`], for the other machine to show.
pub const SPLIT: &str = "this session split from yours";

impl Refusal {
    /// M2 F6: the refusal of a key removed from the session's member list, the present set (its links closed, its
    /// session handshakes refused): code 9, [`CloseCode::Removed`], with the detail [`REMOVED`] to show.
    pub fn removed() -> Refusal {
        Refusal { code: CloseCode::Removed, detail: REMOVED.into() }
    }

    /// (The split-on-proof item) The refusal of every handshake of a key the session split from: code 10,
    /// [`CloseCode::Split`], with the detail [`SPLIT`].
    pub fn split() -> Refusal {
        Refusal { code: CloseCode::Split, detail: SPLIT.into() }
    }

    /// Whether this is a removal ([`CloseCode::Removed`]), whatever its detail says.
    pub fn is_removed(&self) -> bool {
        self.code == CloseCode::Removed
    }
}

/// A hello this side can't send (6.3): a field over the bound every peer's [`Hello::decode`] enforces. Sent, it
/// would be dropped as malformed on arrival, and the connection would only time out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelloError {
    TooLong { field: &'static str, len: usize, max: usize },
}

impl std::fmt::Display for HelloError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HelloError::TooLong { field, len, max } => {
                write!(f, "the hello's {field} is {len} bytes, over its bound of {max}")
            }
        }
    }
}

impl std::error::Error for HelloError {}

impl Hello {
    /// The bounds [`Hello::decode`] enforces, on this side's own hello: one that passes decodes on every peer. The
    /// addresses need no check: [`Hello::encode`] sends at most `MAX_ADDRS` of them.
    pub fn check(&self) -> Result<(), HelloError> {
        for (field, len, max) in [("build id", self.build.len(), MAX_BUILD), ("token", self.token.len(), MAX_TOKEN)] {
            if len > max {
                return Err(HelloError::TooLong { field, len, max });
            }
        }
        Ok(())
    }

    /// The guards of 6.3, in order, between my hello and theirs: the first field that differs refuses; `None` if
    /// they all pass.
    pub fn guard(&self, theirs: &Hello) -> Option<Refusal> {
        let r = |code, what: &str, a: String, b: String| {
            Some(Refusal { code, detail: format!("{what}: ours {a}, theirs {b}") })
        };
        if self.protocol != theirs.protocol {
            return r(CloseCode::Protocol, "protocol", self.protocol.to_string(), theirs.protocol.to_string());
        }
        if self.build != theirs.build {
            return r(CloseCode::Build, "build", printable(&self.build), printable(&theirs.build));
        }
        if self.selftest != theirs.selftest {
            return r(CloseCode::SelfTest, "self-test", short(&self.selftest), short(&theirs.selftest));
        }
        if self.line != theirs.line {
            return r(CloseCode::Line, "line", short(&self.line), short(&theirs.line));
        }
        None
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut o = vec![VERSION];
        o.extend_from_slice(&self.protocol.to_le_bytes());
        put_bytes(&mut o, &self.build);
        o.extend_from_slice(&self.selftest);
        o.extend_from_slice(&self.selftest_unix_s.to_le_bytes());
        o.extend_from_slice(&self.line);
        put_bytes(&mut o, &self.token);
        put_addrs(&mut o, &self.addrs);
        o.push(u8::from(self.clock_ready));
        o.extend_from_slice(&self.tag);
        o.extend_from_slice(&self.meant);
        o
    }

    pub fn decode(b: &[u8]) -> Result<Self, FrameError> {
        if b.len() > MAX_HELLO {
            return Err(FrameError::TooLong);
        }
        let mut r = Reader(b);
        version(&mut r)?;
        let protocol = u16::from_le_bytes(array(&mut r)?);
        let build = get_bytes(&mut r, MAX_BUILD)?;
        let selftest = array(&mut r)?;
        let selftest_unix_s = u64::from_le_bytes(array(&mut r)?);
        let line = array(&mut r)?;
        let token = get_bytes(&mut r, MAX_TOKEN)?;
        let addrs = get_addrs(&mut r)?;
        let clock_ready = match r.u8()? {
            0 => false,
            1 => true,
            k => return Err(FrameError::BadKind(k)),
        };
        let tag = array(&mut r)?;
        let meant = array(&mut r)?;
        end(&r)?;
        Ok(Self { protocol, build, selftest, selftest_unix_s, line, token, addrs, clock_ready, tag, meant })
    }
}

/// What admits a peer (6.4). The member list is only a hint: the joiner re-checks it against the start cut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Welcome {
    pub line: [u8; 32],
    /// Frame 0's session time, in nanoseconds, and the world's tick rate (5.1).
    pub epoch_ns: i64,
    pub rate_hz: u32,
    /// The members, with their keys and last addresses (6.7).
    pub members: Vec<(PeerId, Vec<SocketAddr>)>,
    /// (One endpoint) The members' session tags, as the welcoming member knows them (its own included): the joiner's
    /// mesh dials name them. pe-net fills it as it sends the welcome (`Core::admit`); what the app passes is kept.
    pub tags: Vec<(PeerId, [u8; 4])>,
    /// What pe-agree needs to start the join: pe-agree's bytes.
    pub agree: Vec<u8>,
}

impl Welcome {
    pub fn encode(&self) -> Vec<u8> {
        let mut o = vec![VERSION];
        o.extend_from_slice(&self.line);
        o.extend_from_slice(&self.epoch_ns.to_le_bytes());
        o.extend_from_slice(&self.rate_hz.to_le_bytes());
        let members = &self.members[..self.members.len().min(MAX_MEMBERS)];
        put_varint(&mut o, members.len() as u64);
        for (k, a) in members {
            o.extend_from_slice(&k.0);
            put_addrs(&mut o, a);
        }
        put_bytes(&mut o, &self.agree);
        let tags = &self.tags[..self.tags.len().min(MAX_MEMBERS)];
        put_varint(&mut o, tags.len() as u64);
        for (k, t) in tags {
            o.extend_from_slice(&k.0);
            o.extend_from_slice(t);
        }
        o
    }

    pub fn decode(b: &[u8]) -> Result<Self, FrameError> {
        if b.len() > MAX_WELCOME {
            return Err(FrameError::TooLong);
        }
        let mut r = Reader(b);
        version(&mut r)?;
        let line = array(&mut r)?;
        let epoch_ns = i64::from_le_bytes(array(&mut r)?);
        let rate_hz = u32::from_le_bytes(array(&mut r)?);
        let n = bounded(&mut r, MAX_MEMBERS)?;
        let mut members = Vec::with_capacity(n.min(64));
        for _ in 0..n {
            let key = pe_seams::MemberKey(array(&mut r)?);
            members.push((key, get_addrs(&mut r)?));
        }
        let agree = get_bytes(&mut r, MAX_AGREE)?;
        let n = bounded(&mut r, MAX_MEMBERS)?;
        let mut tags = Vec::with_capacity(n.min(64));
        for _ in 0..n {
            tags.push((pe_seams::MemberKey(array(&mut r)?), array(&mut r)?));
        }
        end(&r)?;
        Ok(Self { line, epoch_ns, rate_hz, members, agree, tags })
    }
}

fn version(r: &mut Reader<'_>) -> Result<(), FrameError> {
    match r.u8()? {
        VERSION => Ok(()),
        v => Err(FrameError::BadVersion(v)),
    }
}

fn end(r: &Reader<'_>) -> Result<(), FrameError> {
    if r.0.is_empty() { Ok(()) } else { Err(FrameError::TooLong) }
}

fn array<const N: usize>(r: &mut Reader<'_>) -> Result<[u8; N], FrameError> {
    r.bytes(N)?.try_into().map_err(|_| FrameError::Truncated)
}

fn bounded(r: &mut Reader<'_>, max: usize) -> Result<usize, FrameError> {
    let n = usize::try_from(r.varint()?).map_err(|_| FrameError::TooLong)?;
    if n > max { Err(FrameError::TooLong) } else { Ok(n) }
}

fn put_bytes(o: &mut Vec<u8>, b: &[u8]) {
    put_varint(o, b.len() as u64);
    o.extend_from_slice(b);
}

fn get_bytes(r: &mut Reader<'_>, max: usize) -> Result<Vec<u8>, FrameError> {
    let n = bounded(r, max)?;
    Ok(r.bytes(n)?.to_vec())
}

/// A rendezvous record (6.7): a peer's key, its session's tag on its machine's socket (all zeros: not known) and its
/// addresses. A dial that names no session is dropped at that socket (6.1), so the addresses alone reach nobody.
pub fn encode_rendezvous(key: &PeerId, tag: [u8; 4], addrs: &[SocketAddr]) -> Vec<u8> {
    let mut o = key.0.to_vec();
    o.extend_from_slice(&tag);
    put_addrs(&mut o, addrs);
    o
}

pub fn decode_rendezvous(b: &[u8]) -> Result<(PeerId, [u8; 4], Vec<SocketAddr>), FrameError> {
    let mut r = Reader(b);
    let key = pe_seams::MemberKey(array(&mut r)?);
    let tag = array(&mut r)?;
    let addrs = get_addrs(&mut r)?;
    end(&r)?;
    Ok((key, tag, addrs))
}

/// The largest rendezvous record: a key, a tag and `MAX_ADDRS` IPv6 addresses.
pub const MAX_RENDEZVOUS: usize = 32 + 4 + 8 + MAX_ADDRS * 19;

fn put_addrs(o: &mut Vec<u8>, a: &[SocketAddr]) {
    let a = &a[..a.len().min(MAX_ADDRS)];
    put_varint(o, a.len() as u64);
    for s in a {
        match s.ip() {
            IpAddr::V4(ip) => {
                o.push(4);
                o.extend_from_slice(&ip.octets());
            }
            IpAddr::V6(ip) => {
                o.push(6);
                o.extend_from_slice(&ip.octets());
            }
        }
        o.extend_from_slice(&s.port().to_le_bytes());
    }
}

fn get_addrs(r: &mut Reader<'_>) -> Result<Vec<SocketAddr>, FrameError> {
    let n = bounded(r, MAX_ADDRS)?;
    let mut v = Vec::with_capacity(n);
    for _ in 0..n {
        let ip = match r.u8()? {
            4 => IpAddr::V4(Ipv4Addr::from(array::<4>(r)?)),
            6 => IpAddr::V6(Ipv6Addr::from(array::<16>(r)?)),
            k => return Err(FrameError::BadKind(k)),
        };
        v.push(SocketAddr::new(ip, u16::from_le_bytes(array(r)?)));
    }
    Ok(v)
}

fn short(h: &[u8; 32]) -> String {
    h[..6].iter().map(|b| format!("{b:02x}")).collect()
}

fn printable(b: &[u8]) -> String {
    String::from_utf8_lossy(b).chars().map(|c| if c.is_control() { '?' } else { c }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello() -> Hello {
        Hello {
            protocol: 1,
            build: b"pe 0.1".to_vec(),
            selftest: [7; 32],
            selftest_unix_s: 1_800_000_000,
            line: [9; 32],
            token: vec![1, 2, 3],
            addrs: vec!["192.0.2.1:4433".parse().unwrap(), "[2001:db8::1]:4433".parse().unwrap()],
            clock_ready: true,
            tag: [0; 4],
            meant: [0; 4],
        }
    }

    /// `check` refuses exactly what `decode` would drop: a build id or token one byte over its bound.
    #[test]
    fn check_refuses_what_decode_would_drop() {
        let mut h = hello();
        h.build = vec![b'x'; MAX_BUILD];
        h.token = vec![1; MAX_TOKEN];
        assert_eq!(h.check(), Ok(()));
        assert_eq!(Hello::decode(&h.encode()).unwrap(), h);
        let mut long = h.clone();
        long.build.push(b'x');
        assert_eq!(long.check(), Err(HelloError::TooLong { field: "build id", len: MAX_BUILD + 1, max: MAX_BUILD }));
        assert_eq!(Hello::decode(&long.encode()), Err(FrameError::TooLong));
        let mut long = h;
        long.token.push(1);
        assert_eq!(long.check(), Err(HelloError::TooLong { field: "token", len: MAX_TOKEN + 1, max: MAX_TOKEN }));
        assert_eq!(Hello::decode(&long.encode()), Err(FrameError::TooLong));
    }

    #[test]
    fn hello_and_welcome_round_trip() {
        let h = hello();
        assert_eq!(Hello::decode(&h.encode()).unwrap(), h);
        let w = Welcome {
            line: [9; 32],
            epoch_ns: -5,
            rate_hz: 60,
            members: vec![(pe_seams::MemberKey([3; 32]), h.addrs.clone())],
            agree: vec![0xaa; 100],
            tags: vec![(pe_seams::MemberKey([3; 32]), [1, 2, 3, 4])],
        };
        assert_eq!(Welcome::decode(&w.encode()).unwrap(), w);
        let mut tagged = h.clone();
        (tagged.tag, tagged.meant) = ([5; 4], [6; 4]);
        assert_eq!(Hello::decode(&tagged.encode()).unwrap(), tagged, "the tag and meant round trip");
    }

    #[test]
    fn the_guards_refuse_in_order() {
        let a = hello();
        assert_eq!(a.guard(&a), None);
        let mut b = hello();
        b.line = [8; 32];
        b.build = b"pe 0.2".to_vec();
        let r = a.guard(&b).unwrap();
        assert_eq!(r.code, CloseCode::Build, "the build is checked before the line");
        assert!(r.detail.contains("pe 0.1") && r.detail.contains("pe 0.2"), "{}", r.detail);
        b.build = a.build.clone();
        assert_eq!(a.guard(&b).unwrap().code, CloseCode::Line);
        b.protocol = 2;
        assert_eq!(a.guard(&b).unwrap().code, CloseCode::Protocol);
    }

    #[test]
    fn malformed_bytes_are_errors_never_panics() {
        let h = hello().encode();
        for n in 0..h.len() {
            assert!(Hello::decode(&h[..n]).is_err(), "truncated at {n}");
        }
        let mut long = h.clone();
        long.push(0);
        assert!(Hello::decode(&long).is_err());
        // A member count far past the bound is refused before any allocation.
        let mut w = vec![VERSION];
        w.extend_from_slice(&[0; 44]);
        w.extend_from_slice(&[0xc0, 0, 0, 0, 0x40, 0, 0, 0]); // 2^30, in its minimal 8-byte form
        assert_eq!(Welcome::decode(&w), Err(FrameError::TooLong));
        // Every single-byte change: an error or a value, never a panic.
        for i in 0..h.len() {
            for v in [0u8, 0x3f, 0x80, 0xff] {
                let mut m = h.clone();
                m[i] = v;
                let _ = Hello::decode(&m);
            }
        }
    }
}
