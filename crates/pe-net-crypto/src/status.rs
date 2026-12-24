//! The status card (transport.md 6.8; app.md, "Join by address"): what a visible session answers a status query
//! with. It is an invite you fetch instead of paste, plus what a server browser shows: the domain's label, its
//! admins, its players, the build, the visibility, and whether it takes a join now.
//!
//! - **Signed** by the opener's key (@coordinator-opus's B2) under its own prefix
//!   [`SIGNING_PREFIX`], checked with `verify_strict`. The joiner then pins that same key in TLS, so a forged reply
//!   can't pair one session's key with another's pin or ticket, and a favourite's pinned key means something.
//!   Signing doesn't make the first sight trustworthy: an address answered by someone else's key is trust on first
//!   use, as an invite pasted from a stranger is. The prefix keeps a card's signature from standing for an entry's
//!   (`pe.entry`, seam S1) or a TLS CertificateVerify (which starts with 64 spaces), and the other way round.
//! - **Binary, bounded:** it rides in one datagram, at most `pe_net::status::MAX_CARD` (1,100 B); every field has
//!   its bound ([`MAX_LABEL`] and the rest), so the largest card is about 700 B. Text is UTF-8 with no control
//!   characters, since a browser shows it.
//! - **Never panics** on a peer's bytes: any malformed card is a [`CardError`] (transport.md 2.5).
//!
//! - **Present at** (version 2, M2's domain browser B5): a machine can be connected to several domains, each session on
//!   a port of its own, and present in one. Its cards name the port of the domain it is present in
//!   ([`StatusCard::present`]), so a join by address and a Recent row asked at one port follow the player there. The
//!   card says which: the player is present elsewhere ([`Present::Elsewhere`]: the card's own domain can still be
//!   joined where it answered), or this card's domain is the present one ([`Present::Here`]: join it at that port,
//!   never where it answered, which may be the card keeper, which takes no connection).
//! - **The line** (version 2): the session's line id ([`StatusCard::line`]), the same on every member's card, so an
//!   asker can tell which of the domains it knows a card is for (one it is already in, for one). It is the line's,
//!   not a lasting domain id: it changes when the line does (a desync repair that splits lines).
//!
//! - **Browsable** (version 3, M2's domain browser Q6): whether the domain may be browsed without joining
//!   ([`StatusCard::browsable`]), so a browser can offer Browse on its row; display only, since the answering machine
//!   checks its own replica. A domain that isn't joinable but is browsable (the user's 12-16 ruling: joinable,
//!   browsable and the network level are three settings) answers with a card that carries nothing a join could use:
//!   no pin, players, admins or present port, a zero ticket, and "not joinable".
//!
//! - **The domain id** (version 5, remembered domains): the lasting id of the world the session is of
//!   ([`StatusCard::domain`]), the same on every member's card and on every session (fork, timeline) of that world, so
//!   an asker can tell which remembered domain a card is for. It is a name, not a proof: a remembered domain's row
//!   takes a card only when its signer is one of that domain's people (pe-app's browse).
//!
//! Layout (integers big-endian; a string is a length byte and its UTF-8):
//! `"PEc3"`, key (32), issued (u64 unix s), ticket (8), ticket expiry (u64 unix s), pin flag (u8) [epoch (u64),
//! members (32)], visibility (u8), players (u16), most players (u16, 0 = no limit), joinable flag (u8)
//! [why (string)], build (string), label (string), admins (u8, then each a string), present flag (u8: 0 none,
//! 1 elsewhere, 2 here) [port (u16), never 0], line flag (u8) [line id (32)], flags (u8: bit 0 browsable, bit 1
//! private; any other bit is malformed), tag (4), domain flag (u8) [domain id (16)], signature (64) over
//! [`SIGNING_PREFIX`] and everything before it. Version 4 (`"PEc4"`) is the same without the domain flag.
//! Version 2 (`"PEc2"`) is the same without the flags byte, and version 1 (`"PEc1"`) without the present and line
//! flags too; both are still read, as cards that aren't browsable, so an older build's domain shows as another build
//! instead of as a bad card.

use crate::identity::{Identity, Invite, PeerId, Pin};

/// The card's first bytes (format version 5, remembered domains: the domain id).
pub const MAGIC: [u8; 4] = *b"PEc5";
/// Version 4's first bytes (one endpoint: the session's tag, and the present one's): read, never written.
pub const MAGIC_V4: [u8; 4] = *b"PEc4";
/// Version 3's first bytes (browsable): read, never written.
pub const MAGIC_V3: [u8; 4] = *b"PEc3";
/// Version 2's first bytes (the present port and the line): read, never written.
pub const MAGIC_V2: [u8; 4] = *b"PEc2";
/// Version 1's first bytes: read, never written.
pub const MAGIC_V1: [u8; 4] = *b"PEc1";
/// What a card's signature covers first, so it can't stand for another signature of the same key.
pub const SIGNING_PREFIX: &[u8] = b"pe.status v1\0";
/// The longest domain label, in bytes.
pub const MAX_LABEL: usize = 64;
/// The longest admin name, in bytes.
pub const MAX_NAME: usize = 32;
/// The most admins named.
pub const MAX_ADMINS: usize = 8;
/// The longest build id (as the hello's, transport.md 6.3).
pub const MAX_BUILD: usize = 64;
/// The longest "why not joinable".
pub const MAX_WHY: usize = 120;

/// How far the domain reaches (app.md 4.3; C12; the network access level since the user's 12-16 ruling): the sources
/// its card is answered to, and a join or a browse is taken from. A domain neither joinable nor browsable has no card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visibility {
    /// Private and local addresses: RFC 1918, link-local, IPv6 ULA, and the CGNAT block (RFC 6598), where Tailscale puts its
    /// peers (B3: "LAN and VPN").
    Lan,
    /// Any address.
    Internet,
}

impl Visibility {
    /// Whether a join from `ip` is taken at this visibility. LAN takes private and local addresses only:
    /// 10/8, 172.16/12, 192.168/16, 169.254/16 and loopback; RFC 6598's CGNAT block (Tailscale's); IPv6 loopback,
    /// fe80::/10 and fc00::/7; and an IPv4-mapped IPv6 address as its IPv4.
    pub fn admits(self, ip: std::net::IpAddr) -> bool {
        use std::net::IpAddr;
        match self {
            Visibility::Internet => true,
            Visibility::Lan => match ip {
                IpAddr::V4(v4) => lan_v4(v4),
                IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                    Some(v4) => lan_v4(v4),
                    None => {
                        let s = v6.segments()[0];
                        v6.is_loopback() || (s & 0xffc0) == 0xfe80 || (s & 0xfe00) == 0xfc00
                    }
                },
            },
        }
    }

    fn byte(self) -> u8 {
        match self {
            Visibility::Lan => 1,
            Visibility::Internet => 2,
        }
    }

    fn of(b: u8) -> Option<Self> {
        match b {
            1 => Some(Visibility::Lan),
            2 => Some(Visibility::Internet),
            _ => None,
        }
    }
}

/// The addresses of the routers this machine is or was behind; 0: none.
static ROUTERS: [std::sync::atomic::AtomicU32; MAX_ROUTERS] = [const { std::sync::atomic::AtomicU32::new(0) }; 4];
/// The most of them.
pub const MAX_ROUTERS: usize = 4;

/// These are the routers between this machine and the Internet (transport.md 6.13), at most [`MAX_ROUTERS`]. Some put their
/// own address on what they let in, so what comes from it counts as the Internet: a stranger never looks like someone at
/// home. It doesn't matter whether one is known to let anybody in, since that can't be known.
pub fn set_routers(routers: &[std::net::Ipv4Addr]) {
    for (i, r) in ROUTERS.iter().enumerate() {
        r.store(routers.get(i).map_or(0, |a| u32::from(*a)), std::sync::atomic::Ordering::Release);
    }
}

fn lan_v4(v4: std::net::Ipv4Addr) -> bool {
    let o = v4.octets();
    if ROUTERS.iter().any(|r| r.load(std::sync::atomic::Ordering::Acquire) == u32::from(v4)) {
        return false;
    }
    v4.is_private() || v4.is_link_local() || v4.is_loopback() || (o[0] == 100 && (o[1] & 0xc0) == 64)
}

/// A session's routing tag on its machine's one socket (pe-net's `mux`): 4 public bytes.
pub type Tag = [u8; 4];

/// A status card's content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusCard {
    /// The opener's key: the key the join pins.
    pub key: PeerId,
    /// When the card was made.
    pub issued_unix_s: u64,
    /// The ticket a join by address carries as its hello's token (B6), and until when the opener takes it.
    pub ticket: [u8; 8],
    pub ticket_expiry_unix_s: u64,
    /// The epoch and members the welcome must match, as an invite's.
    pub pin: Option<Pin>,
    pub visibility: Visibility,
    pub players: u16,
    /// The most players the session takes now; 0 for no limit.
    pub max_players: u16,
    /// `None` if a join is taken now; otherwise why not, in player words ("full").
    pub not_joinable: Option<String>,
    /// The engine build id, as the hello's: a browser shows a different one as incompatible.
    pub build: String,
    /// The domain's label ("My Domain", "Sam's domain").
    pub label: String,
    /// The admins' names, at most [`MAX_ADMINS`].
    pub admins: Vec<String>,
    /// (Version 4, one endpoint) The tag of the machine's session the player is present in, when it isn't this
    /// card's: a browser can ask for that card by its tag. `None` when this card's domain is the present one, or the
    /// card says nothing about it (a minimal card; versions 1 to 3, whose present port is read and dropped).
    pub present: Option<Tag>,
    /// The session's line id (`pe_core::LineId`'s bytes): the same on every member's card, and changed when the line
    /// is (never a lasting domain id). `None` in a version 1 card.
    pub line: Option<[u8; 32]>,
    /// (Q6) The domain may be browsed without joining: a browser offers Browse on its row. Display only: the machine
    /// a browse reaches checks its own replica. `false` in a version 1 or 2 card.
    pub browsable: bool,
    /// The domain is private (invite only; the user's 12-16 ruling): carried in the flags byte so the card's format
    /// moves once. Its meaning is the Private item's; nothing here sets it. `false` in a version 1 or 2 card.
    pub private: bool,
    /// (Version 4, one endpoint) This card's session's tag on its machine's one socket: a join or a browse names it
    /// in its first packet, so the machine's mux routes it to this domain. All zeros in a version 1 to 3 card, which
    /// a dial can't use (pe-net drops a tag no session holds).
    pub tag: Tag,
    /// (Version 5, remembered domains) The lasting id of the world this session is of: its forks and timelines carry
    /// the same one. A name, not a proof (module doc). `None` in a version 1 to 4 card.
    pub domain: Option<[u8; 16]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardError {
    /// A field over its bound, or text with control characters, when encoding.
    Field(&'static str),
    /// Bytes that aren't a card: too short, the wrong magic, a bad length or value, or bytes left over.
    Malformed(&'static str),
    /// The key isn't an Ed25519 point.
    BadKey,
    /// The signature doesn't verify under the card's key.
    BadSignature,
}

impl std::fmt::Display for CardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CardError::Field(w) => write!(f, "status card: {w} is out of bounds"),
            CardError::Malformed(w) => write!(f, "malformed status card: {w}"),
            CardError::BadKey => write!(f, "status card: not an Ed25519 key"),
            CardError::BadSignature => write!(f, "status card: the signature doesn't verify"),
        }
    }
}

impl std::error::Error for CardError {}

fn put_str(b: &mut Vec<u8>, s: &str, max: usize, what: &'static str) -> Result<(), CardError> {
    if s.len() > max || s.chars().any(char::is_control) {
        return Err(CardError::Field(what));
    }
    b.push(s.len() as u8);
    b.extend_from_slice(s.as_bytes());
    Ok(())
}

impl StatusCard {
    /// The signed bytes. The card's key must be `identity`'s.
    pub fn sign(&self, identity: &Identity) -> Result<Vec<u8>, CardError> {
        if identity.public() != self.key {
            return Err(CardError::Field("key (not the signer's)"));
        }
        if self.admins.len() > MAX_ADMINS {
            return Err(CardError::Field("admins"));
        }
        let mut b = Vec::with_capacity(512);
        b.extend_from_slice(&MAGIC);
        b.extend_from_slice(&self.key);
        b.extend_from_slice(&self.issued_unix_s.to_be_bytes());
        b.extend_from_slice(&self.ticket);
        b.extend_from_slice(&self.ticket_expiry_unix_s.to_be_bytes());
        match self.pin {
            Some(p) => {
                b.push(1);
                b.extend_from_slice(&p.epoch.to_be_bytes());
                b.extend_from_slice(&p.members);
            }
            None => b.push(0),
        }
        b.push(self.visibility.byte());
        b.extend_from_slice(&self.players.to_be_bytes());
        b.extend_from_slice(&self.max_players.to_be_bytes());
        match &self.not_joinable {
            Some(why) => {
                b.push(1);
                put_str(&mut b, why, MAX_WHY, "why")?;
            }
            None => b.push(0),
        }
        put_str(&mut b, &self.build, MAX_BUILD, "build")?;
        put_str(&mut b, &self.label, MAX_LABEL, "label")?;
        b.push(self.admins.len() as u8);
        for a in &self.admins {
            put_str(&mut b, a, MAX_NAME, "admin name")?;
        }
        match self.present {
            Some(t) => {
                b.push(1);
                b.extend_from_slice(&t);
            }
            None => b.push(0),
        }
        match &self.line {
            Some(d) => {
                b.push(1);
                b.extend_from_slice(d);
            }
            None => b.push(0),
        }
        b.push(u8::from(self.browsable) | (u8::from(self.private) << 1));
        b.extend_from_slice(&self.tag);
        match &self.domain {
            Some(d) => {
                b.push(1);
                b.extend_from_slice(d);
            }
            None => b.push(0),
        }
        let sig = identity.sign_raw(&[SIGNING_PREFIX, &b].concat());
        b.extend_from_slice(&sig);
        Ok(b)
    }

    /// A card from a peer's bytes, its signature checked under its own key.
    pub fn verify(bytes: &[u8]) -> Result<Self, CardError> {
        let n = bytes.len().checked_sub(64).ok_or(CardError::Malformed("too short"))?;
        let (body, sig) = bytes.split_at(n);
        let mut r = Reader(body);
        let version = match r.take(4)? {
            m if m == MAGIC => 5,
            m if m == MAGIC_V4 => 4,
            m if m == MAGIC_V3 => 3,
            m if m == MAGIC_V2 => 2,
            m if m == MAGIC_V1 => 1,
            _ => return Err(CardError::Malformed("magic")),
        };
        let v2 = version >= 2;
        let key: PeerId = r.array()?;
        if ed25519_dalek::VerifyingKey::from_bytes(&key).is_err() {
            return Err(CardError::BadKey);
        }
        crate::sign::verify_strict(&key, &[SIGNING_PREFIX, body].concat(), sig)
            .map_err(|()| CardError::BadSignature)?;
        let issued_unix_s = r.u64()?;
        let ticket = r.array()?;
        let ticket_expiry_unix_s = r.u64()?;
        let pin = match r.u8()? {
            0 => None,
            1 => Some(Pin { epoch: r.u64()?, members: r.array()? }),
            _ => return Err(CardError::Malformed("pin flag")),
        };
        let visibility = Visibility::of(r.u8()?).ok_or(CardError::Malformed("visibility"))?;
        let players = r.u16()?;
        let max_players = r.u16()?;
        let not_joinable = match r.u8()? {
            0 => None,
            1 => Some(r.string(MAX_WHY)?),
            _ => return Err(CardError::Malformed("joinable flag")),
        };
        let build = r.string(MAX_BUILD)?;
        let label = r.string(MAX_LABEL)?;
        let n_admins = usize::from(r.u8()?);
        if n_admins > MAX_ADMINS {
            return Err(CardError::Malformed("admins"));
        }
        let admins = (0..n_admins).map(|_| r.string(MAX_NAME)).collect::<Result<_, _>>()?;
        let present = match (version, if v2 { r.u8()? } else { 0 }) {
            (_, 0) => None,
            (4 | 5, 1) => Some(r.array()?),
            // Versions 2 and 3 named a port (1 elsewhere, 2 here): read and dropped, since one port carries every
            // session now.
            (2 | 3, 1 | 2) => {
                Some(r.u16()?).filter(|p| *p != 0).ok_or(CardError::Malformed("present port")).map(|_| None)?
            }
            _ => return Err(CardError::Malformed("present flag")),
        };
        let line = match if v2 { r.u8()? } else { 0 } {
            0 => None,
            1 => Some(r.array()?),
            _ => return Err(CardError::Malformed("line flag")),
        };
        let flags = if version >= 3 { r.u8()? } else { 0 };
        if flags & !3 != 0 {
            return Err(CardError::Malformed("flags"));
        }
        let (browsable, private) = (flags & 1 != 0, flags & 2 != 0);
        let tag = if version >= 4 { r.array()? } else { [0; 4] };
        let domain = match if version >= 5 { r.u8()? } else { 0 } {
            0 => None,
            1 => Some(r.array()?),
            _ => return Err(CardError::Malformed("domain flag")),
        };
        if !r.0.is_empty() {
            return Err(CardError::Malformed("bytes left over"));
        }
        Ok(Self {
            key,
            issued_unix_s,
            ticket,
            ticket_expiry_unix_s,
            pin,
            visibility,
            players,
            max_players,
            not_joinable,
            build,
            label,
            admins,
            present,
            line,
            browsable,
            private,
            tag,
            domain,
        })
    }

    /// The invite this card stands for, to dial at `addr` (the address that answered): its ticket as the invite's
    /// id, so pe-net's dial carries it in the hello's token.
    pub fn invite(&self, addr: std::net::SocketAddr) -> Invite {
        Invite {
            id: self.ticket,
            key: self.key,
            expiry_unix_s: self.ticket_expiry_unix_s,
            addrs: vec![addr],
            pin: self.pin,
            tag: self.tag,
        }
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], CardError> {
        if self.0.len() < n {
            return Err(CardError::Malformed("too short"));
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], CardError> {
        self.take(N)?.try_into().map_err(|_| CardError::Malformed("too short"))
    }

    fn u8(&mut self) -> Result<u8, CardError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, CardError> {
        Ok(u16::from_be_bytes(self.array()?))
    }

    fn u64(&mut self) -> Result<u64, CardError> {
        Ok(u64::from_be_bytes(self.array()?))
    }

    fn string(&mut self, max: usize) -> Result<String, CardError> {
        let n = usize::from(self.u8()?);
        if n > max {
            return Err(CardError::Malformed("text too long"));
        }
        let s = std::str::from_utf8(self.take(n)?).map_err(|_| CardError::Malformed("text not UTF-8"))?;
        if s.chars().any(char::is_control) {
            return Err(CardError::Malformed("control characters"));
        }
        Ok(s.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(id: &Identity) -> StatusCard {
        StatusCard {
            tag: [0; 4],
            key: id.public(),
            issued_unix_s: 1_800_000_000,
            ticket: [7; 8],
            ticket_expiry_unix_s: 1_800_000_120,
            pin: Some(Pin { epoch: 3, members: [9; 32] }),
            visibility: Visibility::Lan,
            players: 1,
            max_players: 2,
            not_joinable: None,
            build: "pe-app src 0123456789ab; scripts 0123456789ab; core 0123456789ab".into(),
            label: "Sam's domain".into(),
            admins: vec!["Sam".into()],
            present: None,
            line: Some([5; 32]),
            browsable: false,
            private: false,
            domain: Some([3; 16]),
        }
    }

    fn biggest(id: &Identity) -> StatusCard {
        StatusCard {
            pin: Some(Pin { epoch: u64::MAX, members: [0xff; 32] }),
            not_joinable: Some("w".repeat(MAX_WHY)),
            build: "b".repeat(MAX_BUILD),
            label: "é".repeat(MAX_LABEL / 2),
            admins: vec!["n".repeat(MAX_NAME); MAX_ADMINS],
            present: Some([0xff; 4]),
            line: Some([0xff; 32]),
            tag: [0xfe; 4],
            ..card(id)
        }
    }

    #[test]
    fn a_card_round_trips_and_becomes_an_invite() {
        let id = Identity::from_seed(&[1; 32]);
        let c = card(&id);
        let bytes = c.sign(&id).unwrap();
        assert_eq!(StatusCard::verify(&bytes).unwrap(), c);
        let addr = "192.168.1.5:24642".parse().unwrap();
        let i = c.invite(addr);
        assert_eq!(
            (i.id, i.key, i.expiry_unix_s, i.addrs, i.pin),
            (c.ticket, c.key, c.ticket_expiry_unix_s, vec![addr], c.pin)
        );
        let none = StatusCard { pin: None, not_joinable: Some("full".into()), admins: vec![], ..c };
        assert_eq!(StatusCard::verify(&none.sign(&id).unwrap()).unwrap(), none);
    }

    /// Re-signs `body` (a card's bytes without the signature) under `id`.
    fn signed(id: &Identity, body: &[u8]) -> Vec<u8> {
        [body.to_vec(), id.sign_raw(&[SIGNING_PREFIX, body].concat()).to_vec()].concat()
    }

    /// (One endpoint) A version 4 card signs the session's tag and the present one's with the rest. Versions 1 to 3
    /// still read, with no tag (all zeros) and no present tag, a version 2 or 3 present port read and dropped. A
    /// malformed present flag, line flag, flags byte or present port isn't a card.
    #[test]
    fn the_tags_round_trip_and_older_cards_still_read() {
        let id = Identity::from_seed(&[1; 32]);
        let at = StatusCard { present: Some([1, 2, 3, 4]), tag: [9, 8, 7, 6], ..card(&id) };
        let bytes = at.sign(&id).unwrap();
        assert_eq!(&bytes[..4], b"PEc5");
        assert_eq!(StatusCard::verify(&bytes).unwrap(), at);
        assert_eq!(at.invite("10.0.0.1:1".parse().unwrap()).tag, [9, 8, 7, 6], "the invite names the session");
        // Older versions, cut from a v5 card with no present, line or domain: its tail is present 0, line 0, flags,
        // tag, domain 0.
        let bare = StatusCard { line: None, browsable: true, tag: [9, 8, 7, 6], domain: None, ..card(&id) };
        let v5 = bare.sign(&id).unwrap();
        let body = &v5[..v5.len() - 64 - 1];
        let older = |magic: &[u8; 4], cut: usize| {
            let mut b = body[..body.len() - cut].to_vec();
            b[..4].copy_from_slice(magic);
            StatusCard::verify(&signed(&id, &b))
        };
        assert_eq!(older(b"PEc4", 0).unwrap(), bare.clone(), "v4: no domain");
        assert_eq!(older(b"PEc3", 4).unwrap(), StatusCard { tag: [0; 4], ..bare.clone() }, "v3: no tag");
        assert_eq!(older(b"PEc2", 5).unwrap(), StatusCard { tag: [0; 4], browsable: false, ..bare.clone() }, "v2");
        assert_eq!(older(b"PEc1", 7).unwrap(), StatusCard { tag: [0; 4], browsable: false, ..bare.clone() }, "v1");
        assert_eq!(older(b"PEc2", 7), Err(CardError::Malformed("too short")), "v2 cut to v1's length");
        // A v3 card naming a present port: read, the port dropped; a port of 0 isn't a card.
        let mut v3 = body[..body.len() - 4].to_vec();
        v3[..4].copy_from_slice(b"PEc3");
        let flag = v3.len() - 3;
        v3[flag] = 2;
        v3.splice(flag + 1..flag + 1, [0xc3, 0x50]);
        assert_eq!(StatusCard::verify(&signed(&id, &v3)).unwrap(), StatusCard { tag: [0; 4], ..bare.clone() });
        v3[flag + 1..flag + 3].copy_from_slice(&[0, 0]);
        assert_eq!(StatusCard::verify(&signed(&id, &v3)), Err(CardError::Malformed("present port")));
        // A v5 tail: present flag, line flag, flags, tag (4), domain flag.
        let body = &v5[..v5.len() - 64];
        let n = body.len() - 1;
        let bad = |at: usize, v: u8| {
            let mut b = body.to_vec();
            b[at] = v;
            StatusCard::verify(&signed(&id, &b))
        };
        assert_eq!(bad(n - 7, 3), Err(CardError::Malformed("present flag")));
        assert_eq!(bad(n - 6, 2), Err(CardError::Malformed("line flag")));
        assert_eq!(bad(n - 5, 4), Err(CardError::Malformed("flags")));
        assert_eq!(bad(n, 2), Err(CardError::Malformed("domain flag")));
        // The domain id is signed with the rest, and round-trips.
        let named = StatusCard { domain: Some([0xab; 16]), ..at.clone() };
        assert_eq!(StatusCard::verify(&named.sign(&id).unwrap()).unwrap(), named);
        // Private is the flags byte's bit 1, signed with the rest, beside browsable; the line is signed too.
        let private = StatusCard { private: true, browsable: true, ..at.clone() };
        assert_eq!(StatusCard::verify(&private.sign(&id).unwrap()).unwrap(), private);
        let d = StatusCard { line: Some([9; 32]), ..at.clone() };
        assert_eq!(StatusCard::verify(&d.sign(&id).unwrap()).unwrap(), d);
    }

    /// (Q6) Browsable is signed with the rest; a version 2 card reads as not browsable. A card that isn't joinable
    /// (browsable only) round-trips with nothing a join could use; a visibility byte of 0 (no level) isn't a card.
    #[test]
    fn browsable_round_trips_and_a_card_that_isn_t_joinable_carries_no_join() {
        let id = Identity::from_seed(&[1; 32]);
        let open = StatusCard { browsable: true, ..card(&id) };
        assert_eq!(StatusCard::verify(&open.sign(&id).unwrap()).unwrap(), open);
        // Version 2: the v5 body without its flags byte, tag and domain (flag and id), under v2's magic.
        let v5 = open.sign(&id).unwrap();
        let mut body = v5[..v5.len() - 64 - 5 - 17].to_vec();
        body[..4].copy_from_slice(b"PEc2");
        let v2 = [body.clone(), id.sign_raw(&[SIGNING_PREFIX, &body].concat()).to_vec()].concat();
        assert_eq!(
            StatusCard::verify(&v2).unwrap(),
            StatusCard { browsable: false, tag: [0; 4], domain: None, ..open.clone() }
        );
        // Browsable, not joinable: nothing a join could use.
        let minimal = StatusCard {
            tag: [0; 4],
            ticket: [0; 8],
            ticket_expiry_unix_s: 0,
            pin: None,
            visibility: Visibility::Lan,
            players: 0,
            max_players: 0,
            not_joinable: Some("closed".into()),
            admins: vec![],
            present: None,
            browsable: true,
            ..card(&id)
        };
        assert_eq!(StatusCard::verify(&minimal.sign(&id).unwrap()).unwrap(), minimal);
        // The visibility byte (just after the pin flag, 0 here) set to 0, signed by hand: no level, not a card.
        let b = minimal.sign(&id).unwrap();
        let at = 4 + 32 + 8 + 8 + 8 + 1;
        assert_eq!(b[at], 1, "the visibility byte");
        let mut body = b[..b.len() - 64].to_vec();
        body[at] = 0;
        let forged = [body.clone(), id.sign_raw(&[SIGNING_PREFIX, &body].concat()).to_vec()].concat();
        assert_eq!(StatusCard::verify(&forged), Err(CardError::Malformed("visibility")));
    }

    #[test]
    fn lan_admits_private_local_and_tailscale_addresses_only() {
        let lan = |s: &str| Visibility::Lan.admits(s.parse().unwrap());
        for a in [
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.5",
            "169.254.9.9",
            "127.0.0.1",
            "::1",
            "fe80::1",
            "fd7a:115c:a1e0::1",
            "::ffff:192.168.1.5",
        ] {
            assert!(lan(a), "{a}");
        }
        for a in
            ["8.8.8.8", "172.32.0.1", "100.63.255.255", "100.128.0.1", "192.169.0.1", "2001:db8::1", "::ffff:8.8.8.8"]
        {
            assert!(!lan(a), "{a}");
        }
        // RFC 6598's CGNAT block, where Tailscale puts its peers: its first, a middle and its last address.
        for o in [[100, 64, 0, 1], [100, 101, 102, 103], [100, 127, 255, 255]] {
            assert!(Visibility::Lan.admits(std::net::Ipv4Addr::from(o).into()), "{o:?}");
        }
        assert!(Visibility::Internet.admits("8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn the_biggest_card_fits_a_status_reply() {
        let id = Identity::from_seed(&[1; 32]);
        let n = biggest(&id).sign(&id).unwrap().len();
        // pe_net::status::MAX_CARD is 1,100 B (this crate can't name pe-net).
        assert!(n <= 1_100, "{n} bytes");
        assert!(n < 800, "about 700 B: {n}");
    }

    #[test]
    fn fields_over_their_bounds_or_with_controls_are_refused_when_signing() {
        let id = Identity::from_seed(&[1; 32]);
        let over = |f: fn(&mut StatusCard)| {
            let mut c = card(&id);
            f(&mut c);
            c.sign(&id)
        };
        assert_eq!(over(|c| c.label = "x".repeat(MAX_LABEL + 1)), Err(CardError::Field("label")));
        assert_eq!(over(|c| c.label = "a\nb".into()), Err(CardError::Field("label")));
        assert_eq!(over(|c| c.admins = vec![String::new(); MAX_ADMINS + 1]), Err(CardError::Field("admins")));
        assert_eq!(over(|c| c.build = "x".repeat(MAX_BUILD + 1)), Err(CardError::Field("build")));
        assert!(card(&id).sign(&Identity::from_seed(&[2; 32])).is_err(), "only the card's own key signs it");
    }

    #[test]
    fn a_changed_byte_or_another_key_fails_the_signature() {
        let id = Identity::from_seed(&[1; 32]);
        let bytes = card(&id).sign(&id).unwrap();
        for i in 0..bytes.len() {
            let mut b = bytes.clone();
            b[i] ^= 1;
            assert!(StatusCard::verify(&b).is_err(), "byte {i}");
        }
        // Another key in the key field: the signature is the first key's, so it fails (or the key isn't a point).
        let mut b = bytes.clone();
        b[4..36].copy_from_slice(&Identity::from_seed(&[2; 32]).public());
        assert_eq!(StatusCard::verify(&b), Err(CardError::BadSignature));
    }

    #[test]
    fn malformed_bytes_are_errors_never_panics() {
        let id = Identity::from_seed(&[1; 32]);
        let good = biggest(&id).sign(&id).unwrap();
        for n in 0..good.len() {
            assert!(StatusCard::verify(&good[..n]).is_err(), "cut at {n}");
        }
        let mut x = 0x2545_f491_4f6c_dd1du64;
        for _ in 0..2_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let len = (x % 900) as usize;
            let b: Vec<u8> = (0..len).map(|i| (x >> (i % 56)) as u8).collect();
            let _ = StatusCard::verify(&b);
            let mut m = good.clone();
            m[(x as usize) % good.len()] = x as u8;
            let _ = StatusCard::verify(&m);
        }
    }
}
