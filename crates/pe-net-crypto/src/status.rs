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
//! Layout (integers big-endian; a string is a length byte and its UTF-8):
//! `"PEc1"`, key (32), issued (u64 unix s), ticket (8), ticket expiry (u64 unix s), pin flag (u8) [epoch (u64),
//! members (32)], visibility (u8), players (u16), most players (u16, 0 = no limit), joinable flag (u8)
//! [why (string)], build (string), label (string), admins (u8, then each a string), signature (64) over
//! [`SIGNING_PREFIX`] and everything before it.

use crate::identity::{Identity, Invite, PeerId, Pin};

/// The card's first bytes (format version 1).
pub const MAGIC: [u8; 4] = *b"PEc1";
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

/// Who may join by address (app.md; C12). An Invite-only session answers no query, so it has no card.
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

fn lan_v4(v4: std::net::Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_private() || v4.is_link_local() || v4.is_loopback() || (o[0] == 100 && (o[1] & 0xc0) == 64)
}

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
    /// `None` if a join is taken now; otherwise why not, in player words ("full", "a player is joining").
    pub not_joinable: Option<String>,
    /// The engine build id, as the hello's: a browser shows a different one as incompatible.
    pub build: String,
    /// The domain's label ("My Domain", "Sam's domain").
    pub label: String,
    /// The admins' names, at most [`MAX_ADMINS`].
    pub admins: Vec<String>,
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
        let sig = identity.sign_raw(&[SIGNING_PREFIX, &b].concat());
        b.extend_from_slice(&sig);
        Ok(b)
    }

    /// A card from a peer's bytes, its signature checked under its own key.
    pub fn verify(bytes: &[u8]) -> Result<Self, CardError> {
        let n = bytes.len().checked_sub(64).ok_or(CardError::Malformed("too short"))?;
        let (body, sig) = bytes.split_at(n);
        let mut r = Reader(body);
        if r.take(4)? != MAGIC {
            return Err(CardError::Malformed("magic"));
        }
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
        }
    }

    fn biggest(id: &Identity) -> StatusCard {
        StatusCard {
            pin: Some(Pin { epoch: u64::MAX, members: [0xff; 32] }),
            not_joinable: Some("w".repeat(MAX_WHY)),
            build: "b".repeat(MAX_BUILD),
            label: "é".repeat(MAX_LABEL / 2),
            admins: vec!["n".repeat(MAX_NAME); MAX_ADMINS],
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
