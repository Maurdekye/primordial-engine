//! The status query (transport.md 6.8): a Minecraft-style ping on the session's own socket. A visible session
//! answers a small query with its **status card** (pe-net-crypto's `StatusCard`, opaque here), so a player can see a
//! domain and join it by its address alone. pe-net only carries the bytes; what the card says and who may join are
//! the app's.
//!
//! - **On the same socket as QUIC** (B1, @coordinator-opus): one port to type and one firewall rule.
//!   A status datagram starts with an 8-byte prefix whose first byte is 0, so its QUIC fixed bit (0x40) is clear.
//!   pe-net turns quinn's fixed-bit greasing off (`EndpointConfig::grease_quic_bit`), so no QUIC packet to or from
//!   a pe-net endpoint has that bit clear, and the prefix's other 7 bytes make a stray match negligible anyway.
//!   Status datagrams never reach quinn: one that quinn read as a short-header packet could draw a stateless reset,
//!   which would tell a scanner that a session listens there.
//! - **No amplification:** a query is at least [`QUERY_LEN`] bytes (as a QUIC Initial is) and a reply at most
//!   [`MAX_REPLY`], smaller. Replies are rate-limited per source prefix and in total ([`Limiter`]).
//! - **A nonce** in each query, echoed by the reply: the asker matches replies to its queries and times them (the
//!   ping), and an off-path sender can't answer a query it didn't see.
//! - **Unset, nothing answers** (B7): a Closed session drops every query, so a scan can't find it by this
//!   query. (A QUIC Initial still draws a handshake from any listening endpoint; that is not hidden.)
//! - **Version 2, one endpoint** (`crate::mux`): a query may name a session's tag (all zeros: none), and a reply
//!   carries an **also-here list**, the tags of the machine's other domains that would answer this source too, at
//!   most [`MAX_ALSO`]. A tagless query gets one reply, the present domain's card if it answers this source, else the
//!   oldest open one's that does; the asker sends a tagged query for each tag on the list (@engine-architect on the
//!   one-endpoint design: chosen over a padded "all" query, so a reply stays one card and smaller than its query).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use pe_net_crypto::quinn::Tag;
use pe_seams::HostTime;

/// The version byte after the prefix: 2 since one endpoint (the tag and the also-here list).
pub const VERSION: u8 = 2;
/// A query's prefix (first byte 0: QUIC's fixed bit clear).
pub const QUERY_PREFIX: [u8; 8] = *b"\0PEstat?";
/// A reply's prefix.
pub const REPLY_PREFIX: [u8; 8] = *b"\0PEstat!";
/// A query's least length: the prefix, the version, the nonce, then zeros. A shorter query is dropped.
pub const QUERY_LEN: usize = 1200;
/// The most bytes of card a reply carries.
pub const MAX_CARD: usize = 1100;
/// The prefix, the version and the nonce: a query's and a reply's head.
const HEAD: usize = 8 + 1 + 8;
/// The most tags a reply's also-here list holds: a process holds at most a few domains (pe-app's `MAX_DOMAINS`, 3).
pub const MAX_ALSO: usize = 4;
/// A reply's most bytes: always under [`QUERY_LEN`].
pub const MAX_REPLY: usize = HEAD + 1 + 4 * MAX_ALSO + MAX_CARD;
const _: () = assert!(MAX_REPLY < QUERY_LEN);

/// A query's nonce, echoed by its reply.
pub type Nonce = [u8; 8];

/// Whether a datagram is a status query or reply (by its prefix), never QUIC.
pub fn is_status(data: &[u8]) -> bool {
    data.len() >= 8 && (data[..8] == QUERY_PREFIX || data[..8] == REPLY_PREFIX)
}

/// The tag that names no session in a query: all zeros (the reserved tag, `crate::mux::RESERVED`, which no
/// session's card has).
const NO_TAG: Tag = [0; 4];

/// A query with this nonce, naming the session with `tag` (`None`: whichever answers), padded to [`QUERY_LEN`].
pub fn encode_query(nonce: Nonce, tag: Option<Tag>) -> Vec<u8> {
    let mut b = Vec::with_capacity(QUERY_LEN);
    b.extend_from_slice(&QUERY_PREFIX);
    b.push(VERSION);
    b.extend_from_slice(&nonce);
    b.extend_from_slice(&tag.unwrap_or(NO_TAG));
    b.resize(QUERY_LEN, 0);
    b
}

/// A query's nonce and the tag it names, if `data` is a whole query of this version.
pub fn decode_query(data: &[u8]) -> Option<(Nonce, Option<Tag>)> {
    if data.len() < QUERY_LEN || data[..8] != QUERY_PREFIX || data[8] != VERSION {
        return None;
    }
    let tag: Tag = data[HEAD..HEAD + 4].try_into().ok()?;
    Some((data[9..HEAD].try_into().ok()?, (tag != NO_TAG).then_some(tag)))
}

/// A reply carrying `card` for the query with `nonce`, and the machine's other domains' tags that answer the asker
/// (`also`). `None` if the card is over [`MAX_CARD`] or the list over [`MAX_ALSO`].
pub fn encode_reply(nonce: Nonce, also: &[Tag], card: &[u8]) -> Option<Vec<u8>> {
    if card.len() > MAX_CARD || also.len() > MAX_ALSO {
        return None;
    }
    let mut b = Vec::with_capacity(HEAD + 1 + 4 * also.len() + card.len());
    b.extend_from_slice(&REPLY_PREFIX);
    b.push(VERSION);
    b.extend_from_slice(&nonce);
    b.push(also.len() as u8);
    for t in also {
        b.extend_from_slice(t);
    }
    b.extend_from_slice(card);
    Some(b)
}

/// A reply's nonce, also-here list and card, if `data` is a reply of this version within the bounds.
pub fn decode_reply(data: &[u8]) -> Option<(Nonce, Vec<Tag>, &[u8])> {
    if data.len() < HEAD + 1 || data.len() > MAX_REPLY || data[..8] != REPLY_PREFIX || data[8] != VERSION {
        return None;
    }
    let n = usize::from(data[HEAD]);
    if n > MAX_ALSO {
        return None;
    }
    let list = data.get(HEAD + 1..HEAD + 1 + 4 * n)?;
    let also = list.as_chunks::<4>().0.to_vec();
    Some((data[9..HEAD].try_into().ok()?, also, &data[HEAD + 1 + 4 * n..]))
}

/// The reply limits (transport.md 10): per source prefix (an IPv4 /24, an IPv6 /48) and in total, per window.
#[derive(Clone, Debug)]
pub struct LimitParams {
    /// `T_status`: the window.
    pub window: Duration,
    /// `R_status_src`: replies to one source prefix per window.
    pub per_source: u32,
    /// `R_status`: replies in total per window, counted apart for LAN and VPN sources and for the rest, so a scanner
    /// on the Internet can't use up the LAN's (@design-reviewer's L3 on 387d0ab1).
    pub total: u32,
}

impl Default for LimitParams {
    fn default() -> Self {
        // A browser asks each machine every 3 s while its page is open, once and then once per also-here tag (one
        // endpoint: up to 3 domains a machine, pe-app's `MAX_DOMAINS`), so at most 4 queries a round to one machine:
        // 16 a second from one /24 serves a LAN of a dozen open browsers asking a three-domain machine, two dozen
        // asking a one-domain machine (@design-reviewer's L1 on bc85aa468). 64 a second in total is at most ~70 kB/s of
        // replies.
        Self { window: Duration::from_secs(1), per_source: 16, total: 64 }
    }
}

/// Counts replies per source prefix in fixed windows. Its map holds at most `2 × total` prefixes, since a prefix is
/// counted only when it is answered.
#[derive(Debug)]
pub struct Limiter {
    params: LimitParams,
    start: Option<HostTime>,
    /// Replies this window to LAN and VPN sources, and to the rest.
    totals: [u32; 2],
    sources: HashMap<(bool, [u8; 6]), u32>,
}

/// An address's prefix for the per-source limit: an IPv4 /24, an IPv6 /48 (IPv4-mapped IPv6 as its IPv4), with
/// whether it is IPv6.
fn prefix(ip: IpAddr) -> (bool, [u8; 6]) {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    };
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            (false, [o[0], o[1], o[2], 0, 0, 0])
        }
        IpAddr::V6(v6) => {
            let o = v6.octets();
            (true, [o[0], o[1], o[2], o[3], o[4], o[5]])
        }
    }
}

impl Limiter {
    pub fn new(params: LimitParams) -> Self {
        Self { params, start: None, totals: [0; 2], sources: HashMap::new() }
    }

    /// Whether a reply to `from` may go now; counts it if so.
    pub fn allow(&mut self, now: HostTime, from: SocketAddr) -> bool {
        if self.start.is_none_or(|s| now >= s.plus(self.params.window) || now < s) {
            self.start = Some(now);
            self.totals = [0; 2];
            self.sources.clear();
        }
        let class = usize::from(!pe_net_crypto::status::Visibility::Lan.admits(from.ip()));
        if self.totals[class] >= self.params.total {
            return false;
        }
        let n = self.sources.entry(prefix(from.ip())).or_insert(0);
        if *n >= self.params.per_source {
            return false;
        }
        *n += 1;
        self.totals[class] += 1;
        true
    }
}

/// A reply to one of my queries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    /// Where the query went (a broadcast address, for LAN discovery).
    pub asked: SocketAddr,
    /// Where the reply came from: the address to dial.
    pub from: SocketAddr,
    /// The round trip: the ping.
    pub rtt: Duration,
    pub card: Vec<u8>,
    /// (One endpoint) The machine's other domains that answer this asker too: ask each with its tag.
    pub also: Vec<Tag>,
}

/// The asker's side, sans-IO: it makes queries and matches replies to them by nonce. A query to one address takes
/// one reply; a broadcast's takes one from each address that answers, until it expires.
#[derive(Debug)]
pub struct Asker {
    /// `T_status_wait`: how long a query waits for replies.
    wait: Duration,
    cap: usize,
    pending: HashMap<Nonce, Pending>,
}

#[derive(Debug)]
struct Pending {
    at: HostTime,
    to: SocketAddr,
    broadcast: bool,
    answered: Vec<SocketAddr>,
}

/// Whether an address is a broadcast one (IPv4's limited broadcast, or a directed one the caller says is).
fn limited_broadcast(a: SocketAddr) -> bool {
    matches!(a.ip(), IpAddr::V4(v4) if v4.is_broadcast())
}

impl Asker {
    /// `wait`: how long a query takes replies; `cap`: the most queries waiting at once (the oldest goes first).
    pub fn new(wait: Duration, cap: usize) -> Self {
        Self { wait, cap: cap.max(1), pending: HashMap::new() }
    }

    /// A query to `to` with `nonce` (from the OS's randomness), to send from the asker's socket. `broadcast`: more
    /// than one host may answer (a directed broadcast; the limited broadcast is always one).
    pub fn ask(&mut self, now: HostTime, to: SocketAddr, nonce: Nonce, broadcast: bool) -> Vec<u8> {
        self.ask_for(now, to, nonce, broadcast, None)
    }

    /// [`Asker::ask`], naming the session with `tag` (`None`: whichever answers).
    pub fn ask_for(
        &mut self,
        now: HostTime,
        to: SocketAddr,
        nonce: Nonce,
        broadcast: bool,
        tag: Option<Tag>,
    ) -> Vec<u8> {
        self.expire(now);
        if self.pending.len() >= self.cap
            && let Some(oldest) = self.pending.iter().min_by_key(|(_, p)| p.at).map(|(n, _)| *n)
        {
            self.pending.remove(&oldest);
        }
        let broadcast = broadcast || limited_broadcast(to);
        self.pending.insert(nonce, Pending { at: now, to, broadcast, answered: Vec::new() });
        encode_query(nonce, tag)
    }

    /// A datagram arrived on the asker's socket: the reply to one of its queries, or `None`.
    pub fn answer(&mut self, now: HostTime, from: SocketAddr, data: &[u8]) -> Option<Answer> {
        self.expire(now);
        let (nonce, also, card) = decode_reply(data)?;
        let p = self.pending.get_mut(&nonce)?;
        if p.answered.contains(&from) {
            return None;
        }
        let answer = Answer {
            asked: p.to,
            from,
            rtt: Duration::from_nanos(u64::try_from(now.0.saturating_sub(p.at.0)).unwrap_or(0)),
            card: card.to_vec(),
            also,
        };
        if p.broadcast {
            p.answered.push(from);
        } else {
            self.pending.remove(&nonce);
        }
        Some(answer)
    }

    /// Drop queries older than the wait.
    pub fn expire(&mut self, now: HostTime) {
        let wait = self.wait;
        self.pending.retain(|_, p| now < p.at.plus(wait) && now >= p.at);
    }

    /// Queries still waiting.
    pub fn waiting(&self) -> usize {
        self.pending.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: i64) -> HostTime {
        HostTime(n * 1_000_000)
    }

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    #[test]
    fn a_query_and_a_reply_round_trip_within_their_bounds() {
        let q = encode_query([1; 8], None);
        assert_eq!(q.len(), QUERY_LEN);
        assert!(is_status(&q));
        assert_eq!(decode_query(&q), Some(([1; 8], None)));
        assert_eq!(decode_query(&encode_query([1; 8], Some([4, 3, 2, 1]))), Some(([1; 8], Some([4, 3, 2, 1]))));
        assert_eq!(decode_query(&q[..QUERY_LEN - 1]), None, "a short query is dropped");
        let r = encode_reply([1; 8], &[[7; 4], [8; 4]], b"card").unwrap();
        assert!(is_status(&r));
        assert_eq!(decode_reply(&r), Some(([1; 8], vec![[7; 4], [8; 4]], &b"card"[..])));
        assert_eq!(decode_reply(&encode_reply([1; 8], &[], b"c").unwrap()), Some(([1; 8], vec![], &b"c"[..])));
        assert_eq!(decode_query(&r), None);
        let most = encode_reply([0; 8], &[[1; 4]; MAX_ALSO], &[0; MAX_CARD]).unwrap();
        assert!(most.len() == MAX_REPLY && most.len() < QUERY_LEN, "never amplifies");
        assert_eq!(encode_reply([0; 8], &[], &[0; MAX_CARD + 1]), None);
        assert_eq!(encode_reply([0; 8], &[[1; 4]; MAX_ALSO + 1], b"c"), None);
        let mut lying = r.clone();
        lying[HEAD] = 9;
        assert_eq!(decode_reply(&lying), None, "a list longer than the most");
        let mut other = q.clone();
        other[8] = VERSION + 1;
        assert_eq!(decode_query(&other), None, "another version");
    }

    #[test]
    fn the_prefix_has_quic_s_fixed_bit_clear() {
        assert_eq!(QUERY_PREFIX[0] & 0x40, 0);
        assert_eq!(REPLY_PREFIX[0] & 0x40, 0);
        assert!(!is_status(&[0x40, b'P', b'E', b's', b't', b'a', b't', b'?']));
    }

    #[test]
    fn malformed_bytes_never_panic() {
        for len in 0..40 {
            for fill in [0u8, 0xff, b'?'] {
                let mut b = vec![fill; len];
                if len >= 8 {
                    b[..8].copy_from_slice(&REPLY_PREFIX);
                }
                let _ = decode_reply(&b);
                let _ = decode_query(&b);
                let _ = is_status(&b);
            }
        }
    }

    #[test]
    fn the_limiter_bounds_each_source_prefix_and_the_total() {
        let p = LimitParams { window: Duration::from_secs(1), per_source: 2, total: 5 };
        let mut l = Limiter::new(p);
        assert!(l.allow(ms(0), addr("10.0.0.1:1")));
        assert!(l.allow(ms(1), addr("10.0.0.2:1")), "the same /24, its second");
        assert!(!l.allow(ms(2), addr("10.0.0.3:1")), "the /24 is spent");
        assert!(l.allow(ms(3), addr("10.0.1.1:1")));
        assert!(l.allow(ms(4), addr("10.0.2.1:1")));
        assert!(l.allow(ms(5), addr("10.0.3.1:1")));
        assert!(!l.allow(ms(6), addr("10.0.4.1:1")), "the LAN's total is spent");
        for i in 0..5u8 {
            assert!(
                l.allow(ms(7), SocketAddr::new(std::net::Ipv4Addr::new(198, 51, i, 1).into(), 1)),
                "the Internet's own"
            );
        }
        assert!(!l.allow(ms(8), addr("198.51.9.1:1")), "and that total is spent too");
        assert!(l.allow(ms(1_000), addr("10.0.0.3:1")), "a new window");
        assert!(l.allow(ms(1_001), addr("[::ffff:10.0.0.4]:1")), "IPv4-mapped counts as its IPv4 /24");
        assert!(!l.allow(ms(1_002), addr("10.0.0.5:1")), "so that /24 is spent again");
    }

    #[test]
    fn an_asker_takes_one_reply_to_an_address_and_one_per_host_to_a_broadcast() {
        let mut a = Asker::new(Duration::from_secs(2), 8);
        let to = addr("192.168.1.5:24642");
        let q = a.ask(ms(0), to, [3; 8], false);
        assert_eq!(decode_query(&q), Some(([3; 8], None)));
        let tagged = a.ask_for(ms(0), addr("192.168.1.7:24642"), [6; 8], false, Some([1, 2, 3, 4]));
        assert_eq!(decode_query(&tagged), Some(([6; 8], Some([1, 2, 3, 4]))));
        let r = encode_reply([3; 8], &[[9; 4]], b"x").unwrap();
        let got = a.answer(ms(12), to, &r).unwrap();
        assert_eq!((got.asked, got.from, got.rtt, &got.card[..]), (to, to, Duration::from_millis(12), &b"x"[..]));
        assert_eq!(got.also, [[9; 4]], "the also-here list");
        assert_eq!(a.answer(ms(13), to, &r), None, "answered once");
        assert_eq!(a.answer(ms(13), to, &encode_reply([4; 8], &[], b"x").unwrap()), None, "a nonce nobody asked");

        let all = addr("255.255.255.255:24642");
        a.ask(ms(100), all, [5; 8], false);
        let r = encode_reply([5; 8], &[], b"y").unwrap();
        assert!(a.answer(ms(101), addr("192.168.1.5:24642"), &r).is_some());
        assert!(a.answer(ms(102), addr("192.168.1.6:24642"), &r).is_some());
        assert_eq!(a.answer(ms(103), addr("192.168.1.6:24642"), &r), None, "one per host");
        assert_eq!(a.answer(ms(2_100), addr("192.168.1.7:24642"), &r), None, "expired");
        assert_eq!(a.waiting(), 0);
    }

    #[test]
    fn an_asker_keeps_at_most_its_cap() {
        let mut a = Asker::new(Duration::from_secs(2), 2);
        a.ask(ms(0), addr("10.0.0.1:1"), [1; 8], false);
        a.ask(ms(1), addr("10.0.0.2:1"), [2; 8], false);
        a.ask(ms(2), addr("10.0.0.3:1"), [3; 8], false);
        assert_eq!(a.waiting(), 2);
        assert_eq!(
            a.answer(ms(3), addr("10.0.0.1:1"), &encode_reply([1; 8], &[], b"").unwrap()),
            None,
            "the oldest went"
        );
    }
}
