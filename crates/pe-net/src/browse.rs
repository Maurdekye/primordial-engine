//! The browse connection's wire format and limits (transport.md 6.9; domain browser M2, Q6).
//!
//! A player who isn't a member lists a browsable domain's top-level objects and copies one out, over a QUIC
//! connection of its own ALPN (`pe-browse/1`) on the member's socket. It is never a peer: the Core keeps it in a map
//! of its own ([`crate::core::Core`]'s browse connections), with none of a member link's state.
//!
//! One request at a time, each on a unidirectional stream from the client, at most [`MAX_REQUEST`] bytes; each reply
//! on a unidirectional stream from the server: its kind, the request id and its declared length first, checked
//! against the kind's bound before a byte more is read, then exactly that many bytes.

use std::time::Duration;

use pe_seams::HostTime;

/// The browse connection's ALPN. A server offers it only while its domain is browsable.
pub const ALPN: &[u8] = b"pe-browse/1";
/// (Private) The machine-wide ask's ALPN, "which domains here admit my key?" (transport.md 6.10): offered only to a
/// connection whose Initial names the reserved tag 0 (`crate::mux::RESERVED`), always, whatever the domain's
/// settings. Its one request is [`Ask::Here`], and its reply [`Body::Here`].
pub const HERE_ALPN: &[u8] = b"pe-here/1";
/// The most cards a [`Body::Here`] carries: a machine holds at most a few domains (pe-app's `MAX_DOMAINS`, 3).
pub const MAX_HERE: usize = 8;
/// A [`Body::Here`]'s byte bound: its count, then each card's length (u16) and bytes.
pub const MAX_HERE_BYTES: usize = 1 + MAX_HERE * (2 + crate::status::MAX_CARD);
/// `pe-here/1` connections a server holds at once, and from one source address; asks a minute from one source
/// address (@engine-architect's caps on the Private design). They count apart from the browse connections'.
pub const HERE_MAX_CONNS: usize = 4;
pub const HERE_PER_SOURCE: usize = 1;
pub const HERE_PER_MIN: usize = 10;
/// An ask's connection idles out after this (@design-reviewer's L1): it carries one request, answered at once.
pub const HERE_IDLE: Duration = Duration::from_secs(5);
/// The browse protocol's version, the request's first byte.
pub const VERSION: u8 = 1;
/// The longest request, in bytes.
pub const MAX_REQUEST: usize = 256;
/// The most roots a list carries, and its body's byte bound.
pub const MAX_LIST: usize = 1024;
pub const MAX_LIST_BYTES: usize = 256 * 1024;
/// The largest copy (`Content::encode`), in bytes; a larger one is refused unsent.
pub const MAX_COPY: usize = 32 << 20;
/// A list's label and a root's name, in bytes (the server cuts longer ones at a character boundary).
pub const MAX_LABEL: usize = 64;
pub const MAX_NAME: usize = 128;
/// A reply's header: kind (1), request id (4), declared body length (4).
pub const HEAD: usize = 9;

/// Browse connections a server holds at once, and from one source address (a /64 for IPv6). Keys are free, so the
/// limits bind by address.
pub const MAX_CONNS: usize = 8;
pub const MAX_PER_SOURCE: usize = 2;
/// `List` requests a second per connection.
pub const LISTS_PER_S: usize = 2;
/// `Object` reply bytes a minute per source address.
pub const COPY_BYTES_PER_MIN: u64 = 64 << 20;
/// A browse connection idles out after `T_IDLE`, and lives at most `T_LIFE`.
pub const T_IDLE: Duration = Duration::from_secs(30);
pub const T_LIFE: Duration = Duration::from_secs(5 * 60);
/// The hard end (both reviewers' Low on slice 2): past `T_LIFE` a reply under way finishes, but no browse connection
/// outlives 15 minutes, so a reader that opens its window a little at a time can't hold a slot for longer. A copy
/// that can't finish within it, on a pathological link, fails "browse hard end" (@engine-architect: a placeable copy
/// is about 1 MiB at most).
pub const T_HARD: Duration = Duration::from_secs(15 * 60);
/// The browse gate's rate cap (transport.md 4.5): a quarter of the smallest live member link's rate, at least
/// `RATE_MIN`; `RATE_ALONE` with no member link. Bytes a second.
pub const RATE_ALONE: u64 = 1024 * 1024;
/// Under the cap, while member links are live, the browse's own rate ([`Rate`]; slice 4's measured rows and
/// @engine-architect's ruling: the cap alone overfills a thin uplink, and the delay guard sees a queue only once it has
/// built). Bytes a second, and the step's period.
pub const RATE_MIN: u64 = 2 * 1024;
pub const RATE_START: u64 = 8 * 1024;
/// The slow start's first threshold (@engine-architect's ruling, with the fast gate signal): a good link's first
/// ramp is fast, and a thin link learns its own at the first shut.
pub const RATE_SSTHRESH: u64 = 64 * 1024;
pub const RATE_STEP: u64 = 1024;
pub const RATE_EVERY: Duration = Duration::from_millis(200);
/// Each `RATE_CALM` without a shut doubles the additive step.
pub const RATE_CALM: Duration = Duration::from_secs(2);
/// A browse that has had nothing held back by the rate for this long starts over at `RATE_START` (keeping the
/// threshold it learnt), as TCP restarts after idle (RFC 7661): a reader who browses cards for a while and then takes
/// a copy doesn't start it at a rate it never used (@engine-architect's condition 2 on slice 4).
pub const RATE_IDLE: Duration = Duration::from_secs(1);
/// The cap's bucket, and the most a reply is ahead of the gate: bytes handed to quinn beyond what the bucket allows.
/// Small, since on a thin uplink every byte past the gate is queue in front of the member link (4 KiB is 80 ms at
/// 400 kbit/s).
pub const CHUNK: u64 = 4 * 1024;
/// The bucket holds at most `BURST` of the rate (at least one packet, `BURST_MIN`, at most `CHUNK`): a burst at the
/// start of a copy, or after the bucket filled while the browse waited, is one queue in front of the member link, and
/// 4 KiB is 80 ms of it at 400 kbit/s (@engine-architect's idle-then-copy row on slice 4).
pub const BURST: Duration = Duration::from_millis(40);
pub const BURST_MIN: u64 = 1200;

/// What the bucket holds at most at `rate`.
pub fn depth(rate: u64) -> u64 {
    (u128::from(rate) * BURST.as_nanos() / 1_000_000_000).clamp(u128::from(BURST_MIN), u128::from(CHUNK)) as u64
}

/// The browse's own rate under the cap while member links are live (transport.md 4.5; @engine-architect's ruling),
/// one for every served browse, as the bucket is:
/// - it starts at `RATE_START` and doubles every `RATE_EVERY` up to the threshold (first `RATE_SSTHRESH`);
/// - above it, it rises by the step every `RATE_EVERY`, the step starting at `RATE_STEP` and doubling after each
///   `RATE_CALM` without a shut;
/// - each time the gate shuts, once, on the transition, the rate is halved (never under `RATE_MIN`), the threshold
///   becomes that rate, and the step and its calm start over;
/// - it rises only after a period in which the rate held bytes back (bytes waiting, the bucket spent, or the gate
///   shut), and starts over at `RATE_START` after `RATE_IDLE` with none held back (RFC 7661's rule);
/// - it never exceeds the cap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rate {
    rate: u64,
    ssthresh: u64,
    step: u64,
    calm_since: Option<HostTime>,
    raised: Option<HostTime>,
    open: bool,
    /// The rate held bytes back since the last rise, and when it last did.
    limited: bool,
    limited_at: Option<HostTime>,
}

impl Default for Rate {
    fn default() -> Self {
        Self {
            rate: RATE_START,
            ssthresh: RATE_SSTHRESH,
            step: RATE_STEP,
            calm_since: None,
            raised: None,
            open: true,
            limited: false,
            limited_at: None,
        }
    }
}

impl Rate {
    /// The rate now.
    pub fn now(&self) -> u64 {
        self.rate
    }

    /// The threshold now.
    pub fn ssthresh(&self) -> u64 {
        self.ssthresh
    }

    /// One look at the gate at `now`, `open` or not, under `cap`, `limited` if the rate or the gate held bytes back
    /// since the last look: the rate to send at.
    pub fn step(&mut self, now: HostTime, open: bool, cap: u64, limited: bool) -> u64 {
        if limited {
            self.limited = true;
            self.limited_at = Some(now);
        }
        if self.limited_at.is_none_or(|at| now >= at.plus(RATE_IDLE)) {
            self.rate = RATE_START;
            self.step = RATE_STEP;
            self.calm_since = Some(now);
            // The first look that holds bytes back after idle may rise at once: a copy asked starts its ramp then.
            self.raised = None;
            self.limited = false;
        }
        let calm = *self.calm_since.get_or_insert(now);
        let may_rise = self.raised.is_none_or(|r| now >= r.plus(RATE_EVERY));
        if !open && self.open {
            self.rate = (self.rate / 2).max(RATE_MIN);
            self.ssthresh = self.rate;
            self.step = RATE_STEP;
            self.calm_since = Some(now);
        } else if open && may_rise && self.limited {
            self.limited = false;
            if self.rate < self.ssthresh {
                self.rate = self.rate.saturating_mul(2).min(self.ssthresh);
            } else {
                if now >= calm.plus(RATE_CALM) {
                    self.step = self.step.saturating_mul(2);
                    self.calm_since = Some(now);
                }
                self.rate = self.rate.saturating_add(self.step);
            }
            self.raised = Some(now);
        }
        self.rate = self.rate.min(cap).max(RATE_MIN);
        self.open = open;
        self.rate
    }
}

/// The limits a server keeps (the constants above; a test shrinks them).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_conns: usize,
    pub max_per_source: usize,
    pub lists_per_s: usize,
    pub copy_bytes_per_min: u64,
    pub t_idle: Duration,
    pub t_life: Duration,
    pub t_hard: Duration,
    /// (Private) The `pe-here/1` caps: connections at once, from one source address, and asks a minute from one.
    pub here_max_conns: usize,
    pub here_per_source: usize,
    pub here_per_min: usize,
    pub here_idle: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_conns: MAX_CONNS,
            max_per_source: MAX_PER_SOURCE,
            lists_per_s: LISTS_PER_S,
            copy_bytes_per_min: COPY_BYTES_PER_MIN,
            t_idle: T_IDLE,
            t_life: T_LIFE,
            t_hard: T_HARD,
            here_max_conns: HERE_MAX_CONNS,
            here_per_source: HERE_PER_SOURCE,
            here_per_min: HERE_PER_MIN,
            here_idle: HERE_IDLE,
        }
    }
}

/// What a request asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// The domain's top-level objects.
    List,
    /// A copy of one root (its `ObjectId`, as a u128).
    Object(u128),
    /// (Private, `pe-here/1` only) The cards of the domains on this machine that admit the asker's key from its
    /// address. The request's line is all zeros: it names no domain.
    Here,
}

/// A request, client to server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// The engine build id, as the hello's ([`crate::lifecycle::MAX_BUILD`]).
    pub build: Vec<u8>,
    /// The line the requester means (the card's).
    pub line: [u8; 32],
    pub id: u32,
    pub ask: Ask,
}

/// Why a server won't answer. `Unavailable` stands for every reason the domain won't answer, so nothing is probed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Refused {
    Unavailable = 1,
    /// Someone else protected it (or something under or holding it); nobody is named.
    Protected = 2,
    Unknown = 3,
    TooLarge = 4,
    /// A rate limit.
    Busy = 5,
    /// It names a file, whose bytes only the domain's members fetch.
    Files = 6,
    /// The machine that answers has only a part of the domain, and not all of this object or not for sure.
    NotHere = 7,
}

impl Refused {
    fn of(b: u8) -> Option<Self> {
        Some(match b {
            1 => Self::Unavailable,
            2 => Self::Protected,
            3 => Self::Unknown,
            4 => Self::TooLarge,
            5 => Self::Busy,
            6 => Self::Files,
            7 => Self::NotHere,
            _ => return None,
        })
    }
}

/// One root on a list: exactly what the My Domain page's tab shows, and no more.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: u128,
    pub name: String,
    /// x and z relative to the domain's origin, in whole centimetres (a map icon's place).
    pub at_cm: [i32; 2],
    /// The icon's shape (pe-app's `Glyph`, by its code).
    pub glyph: u8,
    pub protected: bool,
    /// Its copy is within [`MAX_COPY`] and every blob within insert's bound, so a take-out can place it. Also of one that the
    /// answering machine hasn't got all of: asked for it, it says so ([`Refused::NotHere`]).
    pub placeable: bool,
    /// It, or something under it, names a file (a picture, a sound), so it is never placeable: only members fetch the
    /// file's bytes.
    pub files: bool,
}

/// A reply's body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Body {
    List {
        label: String,
        roots: Vec<Entry>,
    },
    /// `Content::encode` of the copy, which pe-net never decodes.
    Object(bytes::Bytes),
    Refused(Refused),
    /// (Private) The answer to [`Ask::Here`]: signed status cards (pe-net-crypto's, opaque here), at most
    /// [`MAX_HERE`], each at most `status::MAX_CARD` bytes. Empty when no domain here admits the asker.
    Here(Vec<Vec<u8>>),
}

/// A reply, server to client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub id: u32,
    pub body: Body,
}

/// What breaks the wire format: the connection closes as a fault.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    TooLong,
    Short,
    Trailing,
    Version(u8),
    Kind(u8),
    Count(usize),
    Text,
    Flags(u8),
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fault::TooLong => write!(f, "browse: over its bound"),
            Fault::Short => write!(f, "browse: short"),
            Fault::Trailing => write!(f, "browse: bytes left over"),
            Fault::Version(v) => write!(f, "browse: version {v}"),
            Fault::Kind(k) => write!(f, "browse: kind {k}"),
            Fault::Count(n) => write!(f, "browse: {n} roots, over {MAX_LIST}"),
            Fault::Text => write!(f, "browse: text not UTF-8"),
            Fault::Flags(b) => write!(f, "browse: flags {b:#x}"),
        }
    }
}

struct Rd<'a>(&'a [u8]);

impl Rd<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], Fault> {
        if self.0.len() < n {
            return Err(Fault::Short);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, Fault> {
        Ok(self.take(1)?[0])
    }
    fn arr<const N: usize>(&mut self) -> Result<[u8; N], Fault> {
        let mut a = [0; N];
        a.copy_from_slice(self.take(N)?);
        Ok(a)
    }
    fn bytes(&mut self, max: usize) -> Result<Vec<u8>, Fault> {
        let n = usize::from(self.u8()?);
        if n > max {
            return Err(Fault::TooLong);
        }
        Ok(self.take(n)?.to_vec())
    }
    fn text(&mut self, max: usize) -> Result<String, Fault> {
        String::from_utf8(self.bytes(max)?).map_err(|_| Fault::Text)
    }
    fn end(&self) -> Result<(), Fault> {
        if self.0.is_empty() { Ok(()) } else { Err(Fault::Trailing) }
    }
}

/// `s` cut to at most `max` bytes at a character boundary.
fn cut(s: &str, max: usize) -> &str {
    let mut n = s.len().min(max);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    &s[..n]
}

fn put_text(b: &mut Vec<u8>, s: &str, max: usize) {
    let s = cut(s, max);
    b.push(s.len() as u8);
    b.extend_from_slice(s.as_bytes());
}

impl Request {
    /// The request's bytes; `None` if its build id is over the hello's bound.
    pub fn encode(&self) -> Option<Vec<u8>> {
        if self.build.len() > crate::lifecycle::MAX_BUILD {
            return None;
        }
        let mut b = vec![VERSION, self.build.len() as u8];
        b.extend_from_slice(&self.build);
        b.extend_from_slice(&self.line);
        b.extend_from_slice(&self.id.to_le_bytes());
        match self.ask {
            Ask::List => b.push(0),
            Ask::Object(o) => {
                b.push(1);
                b.extend_from_slice(&o.to_le_bytes());
            }
            Ask::Here => b.push(2),
        }
        Some(b)
    }

    pub fn decode(b: &[u8]) -> Result<Self, Fault> {
        if b.len() > MAX_REQUEST {
            return Err(Fault::TooLong);
        }
        let mut r = Rd(b);
        let v = r.u8()?;
        if v != VERSION {
            return Err(Fault::Version(v));
        }
        let build = r.bytes(crate::lifecycle::MAX_BUILD)?;
        let line = r.arr::<32>()?;
        let id = u32::from_le_bytes(r.arr()?);
        let ask = match r.u8()? {
            0 => Ask::List,
            1 => Ask::Object(u128::from_le_bytes(r.arr()?)),
            2 => Ask::Here,
            k => return Err(Fault::Kind(k)),
        };
        r.end()?;
        Ok(Self { build, line, id, ask })
    }
}

const K_LIST: u8 = 1;
const K_OBJECT: u8 = 2;
const K_REFUSED: u8 = 3;
const K_HERE: u8 = 4;

/// A reply's header, read before its body: the kind and the declared length, checked against the kind's bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Head {
    pub kind: u8,
    pub id: u32,
    pub len: usize,
}

impl Head {
    /// The header from a reply's first [`HEAD`] bytes: a fault if its kind is unknown or its length over the kind's
    /// bound.
    pub fn read(b: &[u8; HEAD]) -> Result<Self, Fault> {
        let kind = b[0];
        let id = u32::from_le_bytes([b[1], b[2], b[3], b[4]]);
        let len = u32::from_le_bytes([b[5], b[6], b[7], b[8]]) as usize;
        let max = match kind {
            K_LIST => MAX_LIST_BYTES,
            K_OBJECT => MAX_COPY,
            K_REFUSED => 1,
            K_HERE => MAX_HERE_BYTES,
            k => return Err(Fault::Kind(k)),
        };
        if len > max {
            return Err(Fault::TooLong);
        }
        Ok(Self { kind, id, len })
    }
}

impl Reply {
    /// The reply's bytes; `None` if it breaks a bound (a list over [`MAX_LIST`] roots or [`MAX_LIST_BYTES`], a copy
    /// over [`MAX_COPY`]): the server answers `TooLarge` then.
    pub fn encode(&self) -> Option<Vec<u8>> {
        let (kind, body) = match &self.body {
            Body::List { label, roots } => {
                if roots.len() > MAX_LIST {
                    return None;
                }
                let mut b = Vec::with_capacity(4 + roots.len() * 48);
                put_text(&mut b, label, MAX_LABEL);
                b.extend_from_slice(&(roots.len() as u16).to_le_bytes());
                for e in roots {
                    b.extend_from_slice(&e.id.to_le_bytes());
                    put_text(&mut b, &e.name, MAX_NAME);
                    b.extend_from_slice(&e.at_cm[0].to_le_bytes());
                    b.extend_from_slice(&e.at_cm[1].to_le_bytes());
                    b.push(e.glyph);
                    b.push(u8::from(e.protected) | (u8::from(e.placeable) << 1) | (u8::from(e.files) << 2));
                }
                if b.len() > MAX_LIST_BYTES {
                    return None;
                }
                (K_LIST, b)
            }
            Body::Object(o) => {
                if o.len() > MAX_COPY {
                    return None;
                }
                (K_OBJECT, o.to_vec())
            }
            Body::Refused(r) => (K_REFUSED, vec![*r as u8]),
            Body::Here(cards) => {
                if cards.len() > MAX_HERE || cards.iter().any(|c| c.len() > crate::status::MAX_CARD) {
                    return None;
                }
                let mut b = vec![cards.len() as u8];
                for c in cards {
                    b.extend_from_slice(&(c.len() as u16).to_le_bytes());
                    b.extend_from_slice(c);
                }
                (K_HERE, b)
            }
        };
        let mut b = Vec::with_capacity(HEAD + body.len());
        b.push(kind);
        b.extend_from_slice(&self.id.to_le_bytes());
        b.extend_from_slice(&(body.len() as u32).to_le_bytes());
        b.extend_from_slice(&body);
        Some(b)
    }

    /// A whole reply: its header, then exactly its declared length.
    pub fn decode(b: &[u8]) -> Result<Self, Fault> {
        let head: &[u8; HEAD] = b.get(..HEAD).and_then(|h| h.try_into().ok()).ok_or(Fault::Short)?;
        let h = Head::read(head)?;
        let rest = &b[HEAD..];
        if rest.len() < h.len {
            return Err(Fault::Short);
        }
        if rest.len() > h.len {
            return Err(Fault::Trailing);
        }
        Self::body(h, rest)
    }

    /// The body of a reply whose header is `h`: exactly `h.len` bytes.
    pub fn body(h: Head, b: &[u8]) -> Result<Self, Fault> {
        let body = match h.kind {
            K_LIST => {
                let mut r = Rd(b);
                let label = r.text(MAX_LABEL)?;
                let n = usize::from(u16::from_le_bytes(r.arr()?));
                if n > MAX_LIST {
                    return Err(Fault::Count(n));
                }
                let mut roots = Vec::with_capacity(n);
                for _ in 0..n {
                    let id = u128::from_le_bytes(r.arr()?);
                    let name = r.text(MAX_NAME)?;
                    let at_cm = [i32::from_le_bytes(r.arr()?), i32::from_le_bytes(r.arr()?)];
                    let glyph = r.u8()?;
                    let flags = r.u8()?;
                    if flags & !7 != 0 {
                        return Err(Fault::Flags(flags));
                    }
                    let [protected, placeable, files] = [1, 2, 4].map(|f| flags & f != 0);
                    roots.push(Entry { id, name, at_cm, glyph, protected, placeable, files });
                }
                r.end()?;
                Body::List { label, roots }
            }
            K_OBJECT => Body::Object(bytes::Bytes::copy_from_slice(b)),
            K_REFUSED => {
                let mut r = Rd(b);
                let c = r.u8()?;
                r.end()?;
                Body::Refused(Refused::of(c).ok_or(Fault::Kind(c))?)
            }
            K_HERE => {
                let mut r = Rd(b);
                let n = usize::from(r.u8()?);
                if n > MAX_HERE {
                    return Err(Fault::Count(n));
                }
                let mut cards = Vec::with_capacity(n);
                for _ in 0..n {
                    let len = usize::from(u16::from_le_bytes(r.arr()?));
                    if len > crate::status::MAX_CARD {
                        return Err(Fault::TooLong);
                    }
                    cards.push(r.take(len)?.to_vec());
                }
                r.end()?;
                Body::Here(cards)
            }
            k => return Err(Fault::Kind(k)),
        };
        Ok(Self { id: h.id, body })
    }
}

/// The source a limit counts: an IPv4 address, or an IPv6 address's /64.
pub fn source(a: std::net::SocketAddr) -> [u8; 16] {
    match a.ip().to_canonical() {
        std::net::IpAddr::V4(v) => {
            let mut k = [0; 16];
            k[..4].copy_from_slice(&v.octets());
            k[15] = 4;
            k
        }
        std::net::IpAddr::V6(v) => {
            let mut k = [0; 16];
            k[..8].copy_from_slice(&v.octets()[..8]);
            k[15] = 6;
            k
        }
    }
}

/// The browse gate's token bucket (transport.md 4.4): `rate` bytes a second, at most [`CHUNK`] held.
#[derive(Clone, Debug)]
pub struct Bucket {
    tokens: u64,
    at: Option<HostTime>,
}

impl Default for Bucket {
    fn default() -> Self {
        Self { tokens: BURST_MIN, at: None }
    }
}

impl Bucket {
    /// Refill to `now` at `rate`, and return the bytes it holds.
    pub fn fill(&mut self, now: HostTime, rate: u64) -> u64 {
        if let Some(at) = self.at {
            let ns = u64::try_from(now.0.saturating_sub(at.0)).unwrap_or(0);
            let add = u64::try_from(u128::from(ns) * u128::from(rate) / 1_000_000_000).unwrap_or(u64::MAX);
            if add == 0 {
                return self.tokens; // keep `at`, so short steps still add up
            }
            self.tokens = self.tokens.saturating_add(add).min(depth(rate));
        }
        self.at = Some(now);
        self.tokens
    }

    pub fn spend(&mut self, n: u64) {
        self.tokens = self.tokens.saturating_sub(n);
    }

    /// When the bucket holds `want` bytes (at most its depth at `rate`) at `rate`, if it holds fewer now: `None` while it holds
    /// enough (something else, quinn's window, is what waits).
    pub fn ready_at(&self, now: HostTime, rate: u64, want: u64) -> Option<HostTime> {
        let need = want.min(depth(rate)).checked_sub(self.tokens).filter(|n| *n > 0)?;
        let ns = u128::from(need) * 1_000_000_000 / u128::from(rate.max(1));
        let at = self.at.unwrap_or(now).plus(Duration::from_nanos(u64::try_from(ns).unwrap_or(u64::MAX)));
        Some(at.max(now.plus(Duration::from_millis(1))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(ask: Ask) -> Request {
        Request { build: b"pe 0.2".to_vec(), line: [9; 32], id: 7, ask }
    }

    #[test]
    fn a_request_round_trips_and_breaks_on_every_bound() {
        for ask in [Ask::List, Ask::Object(u128::MAX - 3)] {
            let b = req(ask).encode().unwrap();
            assert!(b.len() <= MAX_REQUEST);
            assert_eq!(Request::decode(&b), Ok(req(ask)));
            assert_eq!(Request::decode(&b[..b.len() - 1]), Err(Fault::Short));
            let mut more = b.clone();
            more.push(0);
            assert_eq!(Request::decode(&more), Err(Fault::Trailing));
        }
        let mut b = req(Ask::List).encode().unwrap();
        b[0] = 2;
        assert_eq!(Request::decode(&b), Err(Fault::Version(2)));
        assert_eq!(Request::decode(&vec![1; MAX_REQUEST + 1]), Err(Fault::TooLong));
        let mut long = req(Ask::List);
        long.build = vec![b'x'; crate::lifecycle::MAX_BUILD + 1];
        assert_eq!(long.encode(), None);
        let mut b = req(Ask::List).encode().unwrap();
        *b.last_mut().unwrap() = 9;
        assert_eq!(Request::decode(&b), Err(Fault::Kind(9)));
    }

    fn entry(i: u128) -> Entry {
        Entry {
            id: i,
            name: format!("Lamp {i}"),
            at_cm: [150, -200],
            glyph: 3,
            protected: i.is_multiple_of(2),
            placeable: !i.is_multiple_of(3),
            files: i.is_multiple_of(3),
        }
    }

    #[test]
    fn a_reply_round_trips_and_its_bounds_hold_both_ways() {
        let list = Reply { id: 4, body: Body::List { label: "Sam's".into(), roots: (0..5).map(entry).collect() } };
        let obj = Reply { id: 5, body: Body::Object(bytes::Bytes::from_static(b"content")) };
        let no = Reply { id: 6, body: Body::Refused(Refused::Protected) };
        for r in [&list, &obj, &no] {
            let b = r.encode().unwrap();
            assert_eq!(Reply::decode(&b).as_ref(), Ok(r));
            assert_eq!(Reply::decode(&b[..b.len() - 1]), Err(Fault::Short), "a short stream");
            let mut more = b.clone();
            more.push(0);
            assert_eq!(Reply::decode(&more), Err(Fault::Trailing), "bytes left over");
        }
        // The declared length is checked against the kind's bound before any body is read.
        let mut head = [0u8; HEAD];
        head[0] = K_OBJECT;
        head[5..9].copy_from_slice(&((MAX_COPY + 1) as u32).to_le_bytes());
        assert_eq!(Head::read(&head), Err(Fault::TooLong), "an oversized declared length");
        head[0] = K_LIST;
        head[5..9].copy_from_slice(&((MAX_LIST_BYTES + 1) as u32).to_le_bytes());
        assert_eq!(Head::read(&head), Err(Fault::TooLong));
        head[0] = 9;
        assert_eq!(Head::read(&head), Err(Fault::Kind(9)));
        // A count over the cap.
        let mut body = vec![0u8];
        body.extend_from_slice(&((MAX_LIST + 1) as u16).to_le_bytes());
        let h = Head { kind: K_LIST, id: 1, len: body.len() };
        assert_eq!(Reply::body(h, &body), Err(Fault::Count(MAX_LIST + 1)));
        // The encoder keeps its own bounds: no list over the cap, no copy over MAX_COPY.
        let over = Reply {
            id: 1,
            body: Body::List { label: String::new(), roots: (0..=MAX_LIST as u128).map(entry).collect() },
        };
        assert_eq!(over.encode(), None);
        let big = Reply { id: 1, body: Body::Object(bytes::Bytes::from(vec![0; MAX_COPY + 1])) };
        assert_eq!(big.encode(), None);
        // Unknown flags and codes are faults.
        let mut b = list.encode().unwrap();
        *b.last_mut().unwrap() = 8;
        assert_eq!(Reply::decode(&b), Err(Fault::Flags(8)));
        let mut b = no.encode().unwrap();
        *b.last_mut().unwrap() = 0;
        assert_eq!(Reply::decode(&b), Err(Fault::Kind(0)));
    }

    /// (Private) The ask and its answer round-trip, and their bounds hold both ways: at most `MAX_HERE` cards, each
    /// at most a status card's bound.
    #[test]
    fn the_ask_and_its_cards_round_trip_within_their_bounds() {
        let ask = Request { build: b"pe 0.2".to_vec(), line: [0; 32], id: 3, ask: Ask::Here };
        assert_eq!(Request::decode(&ask.encode().unwrap()), Ok(ask));
        for cards in [vec![], vec![vec![1u8; 10], vec![2u8; crate::status::MAX_CARD]]] {
            let r = Reply { id: 3, body: Body::Here(cards) };
            assert_eq!(Reply::decode(&r.encode().unwrap()), Ok(r));
        }
        let many = Reply { id: 3, body: Body::Here(vec![vec![1]; MAX_HERE + 1]) };
        assert_eq!(many.encode(), None, "no more than MAX_HERE cards");
        let big = Reply { id: 3, body: Body::Here(vec![vec![1; crate::status::MAX_CARD + 1]]) };
        assert_eq!(big.encode(), None, "no card over a status card's bound");
        // Decoding: a count over the cap, a card over its bound, a length past the end.
        let h = |b: &[u8]| Head { kind: K_HERE, id: 3, len: b.len() };
        let body = [(MAX_HERE + 1) as u8];
        assert_eq!(Reply::body(h(&body), &body), Err(Fault::Count(MAX_HERE + 1)));
        let mut body = vec![1u8];
        body.extend_from_slice(&((crate::status::MAX_CARD + 1) as u16).to_le_bytes());
        assert_eq!(Reply::body(h(&body), &body), Err(Fault::TooLong));
        let body = [1u8, 5, 0, 1, 2];
        assert_eq!(Reply::body(h(&body), &body), Err(Fault::Short));
        let mut head = [0u8; HEAD];
        head[0] = K_HERE;
        head[5..9].copy_from_slice(&((MAX_HERE_BYTES + 1) as u32).to_le_bytes());
        assert_eq!(Head::read(&head), Err(Fault::TooLong));
    }

    #[test]
    fn long_names_are_cut_at_a_character_boundary() {
        let mut e = entry(1);
        e.name = "é".repeat(100);
        let r = Reply { id: 1, body: Body::List { label: "ü".repeat(40), roots: vec![e] } };
        let Body::List { label, roots } = Reply::decode(&r.encode().unwrap()).unwrap().body else { panic!() };
        assert_eq!((label.len(), roots[0].name.len()), (64, 128));
    }

    #[test]
    fn sources_count_ipv4_by_address_and_ipv6_by_its_64() {
        let a = |s: &str| source(s.parse().unwrap());
        assert_eq!(a("10.0.0.1:1"), a("10.0.0.1:2"));
        assert_ne!(a("10.0.0.1:1"), a("10.0.0.2:1"));
        assert_eq!(a("[2001:db8:1:2::1]:1"), a("[2001:db8:1:2:ffff::9]:1"));
        assert_ne!(a("[2001:db8:1:2::1]:1"), a("[2001:db8:1:3::1]:1"));
        assert_eq!(a("[::ffff:10.0.0.1]:1"), a("10.0.0.1:9"), "a mapped IPv4 address is the IPv4 one");
    }

    /// The rate (@engine-architect's ruling, and design-reviewer's condition): a slow start doubling to the first
    /// threshold, then a step that doubles after each calm `RATE_CALM`; a shut halves once however long the gate stays
    /// shut, and the threshold becomes that rate; never over the cap or under the minimum.
    #[test]
    fn the_rate_slow_starts_halves_once_per_shut_and_learns_its_threshold() {
        let ms = |n: i64| HostTime(1_000_000_000 + n * 1_000_000);
        let cap = 1 << 30;
        let mut r = Rate::default();
        assert_eq!(r.step(ms(0), true, cap, true), 16 << 10, "the first look that holds bytes back rises at once");
        let mut t = 0;
        let mut tick = |r: &mut Rate, open: bool| {
            t += 200;
            r.step(ms(t), open, cap, true)
        };
        let ramp: Vec<u64> = (0..2).map(|_| tick(&mut r, true)).collect();
        assert_eq!(ramp, [32 << 10, 64 << 10], "doubling to the threshold");
        assert_eq!(tick(&mut r, true), (64 << 10) + RATE_STEP, "past the threshold: additive");
        // A shut held for five looks halves once.
        let at = r.now();
        let held: Vec<u64> = (0..5).map(|_| tick(&mut r, false)).collect();
        assert!(held.iter().all(|x| *x == at / 2), "{held:?}");
        assert_eq!(r.ssthresh(), at / 2, "the threshold learnt is the halved rate");
        // Open again: additive at the first step, the step doubling after each calm 2 s.
        assert_eq!(tick(&mut r, true), at / 2 + RATE_STEP);
        for _ in 0..9 {
            tick(&mut r, true);
        }
        let before = r.now();
        assert_eq!(tick(&mut r, true), before + 2 * RATE_STEP, "after a calm 2 s the step doubles");
        // Never under the minimum, never over the cap.
        for _ in 0..20 {
            tick(&mut r, false);
            tick(&mut r, true);
        }
        assert!(r.now() >= RATE_MIN);
        assert_eq!(Rate::default().step(ms(0), true, 3 * 1024, true), 3 * 1024);
        assert_eq!(Rate::default().step(ms(0), true, 1, true), RATE_MIN, "the minimum stands under a tiny cap");
    }

    /// (@engine-architect's condition 2 on slice 4) The rate rises only while it holds bytes back, and starts over at
    /// `RATE_START`, keeping the threshold it learnt, after `RATE_IDLE` with nothing held back.
    #[test]
    fn the_rate_rises_only_while_it_holds_bytes_back_and_starts_over_after_idle() {
        let ms = |n: i64| HostTime(1_000_000_000 + n * 1_000_000);
        let cap = 1 << 30;
        let mut r = Rate::default();
        let idle: Vec<u64> = (0..50).map(|i| r.step(ms(i * 200), true, cap, false)).collect();
        assert!(idle.iter().all(|x| *x == RATE_START), "no rise with nothing held back: {idle:?}");
        let busy: Vec<u64> = (50..54).map(|i| r.step(ms(i * 200), true, cap, true)).collect();
        assert_eq!(busy, [16 << 10, 32 << 10, 64 << 10, (64 << 10) + RATE_STEP], "rises once held back");
        // A shut learns a threshold; then 1 s with nothing held back starts over, below the threshold learnt.
        r.step(ms(54 * 200), false, cap, true);
        let learnt = r.ssthresh();
        assert_eq!(learnt, ((64 << 10) + RATE_STEP) / 2);
        assert_eq!(r.step(ms(54 * 200 + 1_000), true, cap, false), RATE_START, "idle 1 s: starts over");
        assert_eq!(r.ssthresh(), learnt, "the threshold learnt stays");
        let again: Vec<u64> = (1..=3).map(|i| r.step(ms(54 * 200 + 1_000 + i * 200), true, cap, true)).collect();
        assert_eq!(again, [16 << 10, 32 << 10, learnt], "slow start again, to the threshold learnt");
    }

    #[test]
    fn the_bucket_refills_at_its_rate_up_to_its_depth() {
        assert_eq!((depth(1000), depth(50_000), depth(1 << 20)), (BURST_MIN, 2000, CHUNK), "40 ms of the rate");
        let mut b = Bucket::default();
        let t0 = HostTime(1_000_000_000);
        assert_eq!(b.fill(t0, 1000), BURST_MIN);
        b.spend(BURST_MIN);
        assert_eq!(b.fill(t0.plus(Duration::from_millis(500)), 1000), 500);
        assert_eq!(b.fill(t0.plus(Duration::from_secs(1000)), 1000), BURST_MIN, "full is one packet at a low rate");
        assert_eq!(b.fill(t0.plus(Duration::from_secs(2000)), 1 << 20), CHUNK, "and at most a chunk at a high one");
        b.spend(CHUNK);
        let t = t0.plus(Duration::from_secs(2000));
        assert_eq!(b.ready_at(t, 1000, 100), Some(t.plus(Duration::from_millis(100))));
        assert_eq!(Bucket::default().ready_at(t, 1000, 100), None, "it holds enough");
    }
}
