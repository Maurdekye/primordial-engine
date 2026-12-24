//! quinn-proto's crypto traits over `rustls::quic`, without ring or aws-lc-rs.
//!
//! A port of quinn-proto 0.11's `src/crypto/rustls.rs` and `ring_like.rs` (MIT/Apache-2.0), which compile
//! only with its ring or aws-lc-rs features. The TLS session logic is the same. The four uses of ring
//! (the retry integrity tag, the stateless-reset HMAC, the token key's HKDF and AEAD) use RustCrypto.
//! Changes from the original (transport.md 2.1, 2.5):
//! - 0-RTT and session resumption are off: no early keys, and the configs refuse them.
//! - Nothing a peer sends can panic. A header that can't be unmasked is left as is, and its packet then
//!   fails the AEAD and is dropped. A retry tag for an unknown version is all zeros, and fails to verify.
//! - A config that rustls refuses is an error when the config is built, never when a session starts.

use std::{any::Any, io, sync::Arc};

use aes_gcm::aead::AeadInOut;
use aes_gcm::{Aes128Gcm, Aes256Gcm, KeyInit};
use bytes::BytesMut;
use hmac::{Hmac, Mac};
use quinn_proto::crypto::{self, CryptoError, ExportKeyingMaterialError, KeyPair, Keys, UnsupportedVersion};
use quinn_proto::transport_parameters::TransportParameters;
use quinn_proto::{ConnectError, ConnectionId, Side, TransportError, TransportErrorCode};
use rustls::pki_types::ServerName;
use rustls::quic::{Connection, KeyChange, Secrets, Suite, Version};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::random::Random;

fn rside(s: Side) -> rustls::Side {
    match s {
        Side::Client => rustls::Side::Client,
        Side::Server => rustls::Side::Server,
    }
}

struct TlsSession {
    version: Version,
    got_handshake_data: bool,
    next_secrets: Option<Secrets>,
    inner: Connection,
    suite: Suite,
}

impl TlsSession {
    fn side(&self) -> Side {
        match self.inner {
            Connection::Client(_) => Side::Client,
            Connection::Server(_) => Side::Server,
        }
    }
}

/// What `Connection::handshake_data()` returns: the negotiated ALPN protocol.
pub struct HandshakeData {
    pub protocol: Option<Vec<u8>>,
}

impl crypto::Session for TlsSession {
    fn initial_keys(&self, dst_cid: &ConnectionId, side: Side) -> Keys {
        initial_keys(self.version, *dst_cid, side, &self.suite)
    }

    fn handshake_data(&self) -> Option<Box<dyn Any>> {
        if !self.got_handshake_data {
            return None;
        }
        Some(Box::new(HandshakeData { protocol: self.inner.alpn_protocol().map(|x| x.into()) }))
    }

    /// The peer's raw public key (SubjectPublicKeyInfo DER), as `Vec<CertificateDer<'static>>`.
    fn peer_identity(&self) -> Option<Box<dyn Any>> {
        self.inner
            .peer_certificates()
            .map(|v| -> Box<dyn Any> { Box::new(v.iter().map(|c| c.clone().into_owned()).collect::<Vec<_>>()) })
    }

    fn early_crypto(&self) -> Option<(Box<dyn crypto::HeaderKey>, Box<dyn crypto::PacketKey>)> {
        None // 0-RTT is off (transport.md 2.1)
    }

    fn early_data_accepted(&self) -> Option<bool> {
        None
    }

    fn is_handshaking(&self) -> bool {
        self.inner.is_handshaking()
    }

    fn read_handshake(&mut self, buf: &[u8]) -> Result<bool, TransportError> {
        self.inner.read_hs(buf).map_err(|e| match self.inner.alert() {
            Some(alert) => {
                TransportError { code: TransportErrorCode::crypto(alert.into()), frame: None, reason: e.to_string() }
            }
            None => TransportError {
                code: TransportErrorCode::PROTOCOL_VIOLATION,
                frame: None,
                reason: format!("TLS error: {e}"),
            },
        })?;
        if !self.got_handshake_data {
            let have_server_name = match self.inner {
                Connection::Client(_) => false,
                Connection::Server(ref s) => s.server_name().is_some(),
            };
            if self.inner.alpn_protocol().is_some() || have_server_name || !self.is_handshaking() {
                self.got_handshake_data = true;
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn transport_parameters(&self) -> Result<Option<TransportParameters>, TransportError> {
        match self.inner.quic_transport_parameters() {
            None => Ok(None),
            Some(buf) => {
                TransportParameters::read(self.side(), &mut io::Cursor::new(buf)).map(Some).map_err(Into::into)
            }
        }
    }

    fn write_handshake(&mut self, buf: &mut Vec<u8>) -> Option<Keys> {
        let keys = match self.inner.write_hs(buf)? {
            KeyChange::Handshake { keys } => keys,
            KeyChange::OneRtt { keys, next } => {
                self.next_secrets = Some(next);
                keys
            }
        };
        Some(Keys {
            header: KeyPair { local: Box::new(Hk(keys.local.header)), remote: Box::new(Hk(keys.remote.header)) },
            packet: KeyPair { local: Box::new(Pk(keys.local.packet)), remote: Box::new(Pk(keys.remote.packet)) },
        })
    }

    fn next_1rtt_keys(&mut self) -> Option<KeyPair<Box<dyn crypto::PacketKey>>> {
        let keys = self.next_secrets.as_mut()?.next_packet_keys();
        Some(KeyPair { local: Box::new(Pk(keys.local)), remote: Box::new(Pk(keys.remote)) })
    }

    fn is_valid_retry(&self, orig_dst_cid: &ConnectionId, header: &[u8], payload: &[u8]) -> bool {
        let Some(tag_start) = payload.len().checked_sub(16) else { return false };
        let mut pseudo = Vec::with_capacity(header.len() + payload.len() + orig_dst_cid.len() + 1);
        pseudo.push(orig_dst_cid.len() as u8);
        pseudo.extend_from_slice(orig_dst_cid);
        pseudo.extend_from_slice(header);
        pseudo.extend_from_slice(&payload[..tag_start]);
        match retry_tag_for(self.version, &pseudo) {
            Some(tag) => tag.as_slice() == &payload[tag_start..],
            None => false,
        }
    }

    fn export_keying_material(
        &self,
        output: &mut [u8],
        label: &[u8],
        context: &[u8],
    ) -> Result<(), ExportKeyingMaterialError> {
        self.inner
            .export_keying_material(output, label, Some(context))
            .map(|_| ())
            .map_err(|_| ExportKeyingMaterialError)
    }
}

const RETRY_INTEGRITY_KEY_V1: [u8; 16] =
    [0xbe, 0x0c, 0x69, 0x0b, 0x9f, 0x66, 0x57, 0x5a, 0x1d, 0x76, 0x6b, 0x54, 0xe3, 0x68, 0xc8, 0x4e];
const RETRY_INTEGRITY_NONCE_V1: [u8; 12] = [0x46, 0x15, 0x99, 0xd3, 0x5d, 0x63, 0x2b, 0xf2, 0x23, 0x98, 0x25, 0xbb];

/// RFC 9001 5.8: the AES-128-GCM tag over the retry pseudo-packet, with an empty plaintext. `None` for a
/// version without retry keys.
pub(crate) fn retry_tag_for(version: Version, pseudo_packet: &[u8]) -> Option<[u8; 16]> {
    let (nonce, key) = match version {
        Version::V1 => (RETRY_INTEGRITY_NONCE_V1, RETRY_INTEGRITY_KEY_V1),
        _ => return None,
    };
    let aead = Aes128Gcm::new_from_slice(&key).ok()?;
    let tag = aead.encrypt_inout_detached(&nonce.into(), pseudo_packet, (&mut [][..]).into()).ok()?;
    Some(tag.into())
}

struct Hk(Box<dyn rustls::quic::HeaderProtectionKey>);

impl Hk {
    /// quinn-proto passes the whole packet and the packet number's offset; the sample starts 4 bytes after
    /// the offset (RFC 9001 5.4.2). `None` when the packet is too short: the caller leaves it alone.
    fn split(pn_offset: usize, sample_len: usize, packet: &mut [u8]) -> Option<(&mut u8, &mut [u8], &[u8])> {
        if pn_offset == 0 || packet.len() < pn_offset + 4 + sample_len {
            return None;
        }
        let (header, sample) = packet.split_at_mut(pn_offset + 4);
        let (first, rest) = header.split_at_mut(1);
        let pn_end = Ord::min(pn_offset + 3, rest.len());
        Some((&mut first[0], &mut rest[pn_offset - 1..pn_end], &sample[..sample_len]))
    }
}

impl crypto::HeaderKey for Hk {
    fn decrypt(&self, pn_offset: usize, packet: &mut [u8]) {
        if let Some((first, pn, sample)) = Self::split(pn_offset, self.0.sample_len(), packet) {
            // On error the header stays masked; the packet then fails its AEAD check and is dropped.
            let _ = self.0.decrypt_in_place(sample, first, pn);
        }
    }

    fn encrypt(&self, pn_offset: usize, packet: &mut [u8]) {
        if let Some((first, pn, sample)) = Self::split(pn_offset, self.0.sample_len(), packet) {
            let _ = self.0.encrypt_in_place(sample, first, pn);
        }
    }

    fn sample_size(&self) -> usize {
        self.0.sample_len()
    }
}

struct Pk(Box<dyn rustls::quic::PacketKey>);

impl crypto::PacketKey for Pk {
    fn encrypt(&self, packet: u64, buf: &mut [u8], header_len: usize) {
        let tag_len = self.0.tag_len();
        if buf.len() < header_len + tag_len {
            return; // quinn always reserves the tag; a short buffer would fail the peer's check
        }
        let (header, payload_tag) = buf.split_at_mut(header_len);
        let (payload, tag_storage) = payload_tag.split_at_mut(payload_tag.len() - tag_len);
        if let Ok(tag) = self.0.encrypt_in_place(packet, &*header, payload) {
            tag_storage.copy_from_slice(tag.as_ref());
        }
    }

    fn decrypt(&self, packet: u64, header: &[u8], payload: &mut BytesMut) -> Result<(), CryptoError> {
        let plain_len = self.0.decrypt_in_place(packet, header, payload.as_mut()).map_err(|_| CryptoError)?.len();
        payload.truncate(plain_len);
        Ok(())
    }

    fn tag_len(&self) -> usize {
        self.0.tag_len()
    }

    fn confidentiality_limit(&self) -> u64 {
        self.0.confidentiality_limit()
    }

    fn integrity_limit(&self) -> u64 {
        self.0.integrity_limit()
    }
}

fn initial_keys(version: Version, dst_cid: ConnectionId, side: Side, suite: &Suite) -> Keys {
    let keys = suite.keys(&dst_cid, rside(side), version);
    Keys {
        header: KeyPair { local: Box::new(Hk(keys.local.header)), remote: Box::new(Hk(keys.remote.header)) },
        packet: KeyPair { local: Box::new(Pk(keys.local.packet)), remote: Box::new(Pk(keys.remote.packet)) },
    }
}

fn interpret_version(version: u32) -> Result<Version, UnsupportedVersion> {
    match version {
        // QUIC v1 only: nothing of ours speaks the drafts (@design-reviewer's Low 2).
        0x0000_0001 => Ok(Version::V1),
        _ => Err(UnsupportedVersion),
    }
}

fn to_vec(params: &TransportParameters) -> Vec<u8> {
    let mut bytes = Vec::new();
    params.write(&mut bytes);
    bytes
}

fn initial_suite() -> Suite {
    match crate::quic::tls13_aes_128_gcm_sha256().quic_suite() {
        Some(s) => s,
        #[allow(clippy::unreachable, reason = "the suite is built with Some(QUIC keys)")]
        None => unreachable!("the suite has QUIC keys"),
    }
}

/// A rustls config that QUIC can't use.
#[derive(Debug)]
pub struct ConfigError(pub String);

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unusable TLS config for QUIC: {}", self.0)
    }
}

impl std::error::Error for ConfigError {}

pub struct QuicClientConfig {
    inner: Arc<rustls::ClientConfig>,
    initial: Suite,
}

impl QuicClientConfig {
    /// Wraps a rustls client config. Refuses 0-RTT, and a config rustls can't run QUIC with.
    pub fn new(inner: rustls::ClientConfig) -> Result<Self, ConfigError> {
        if inner.enable_early_data {
            return Err(ConfigError("0-RTT must stay off (transport.md 2.1)".into()));
        }
        let inner = Arc::new(inner);
        let probe = ServerName::try_from("pe").map_err(|e| ConfigError(e.to_string()))?;
        rustls::quic::ClientConnection::new(inner.clone(), Version::V1, probe, Vec::new())
            .map_err(|e| ConfigError(e.to_string()))?;
        Ok(Self { inner, initial: initial_suite() })
    }
}

impl crypto::ClientConfig for QuicClientConfig {
    fn start_session(
        self: Arc<Self>,
        version: u32,
        server_name: &str,
        params: &TransportParameters,
    ) -> Result<Box<dyn crypto::Session>, ConnectError> {
        let version = interpret_version(version)?;
        let name = ServerName::try_from(server_name)
            .map_err(|_| ConnectError::InvalidServerName(server_name.into()))?
            .to_owned();
        let conn = rustls::quic::ClientConnection::new(self.inner.clone(), version, name, to_vec(params))
            .map_err(|_| ConnectError::InvalidServerName(server_name.into()))?;
        Ok(Box::new(TlsSession {
            version,
            got_handshake_data: false,
            next_secrets: None,
            inner: Connection::Client(conn),
            suite: self.initial,
        }))
    }
}

pub struct QuicServerConfig {
    inner: Arc<rustls::ServerConfig>,
    initial: Suite,
}

impl QuicServerConfig {
    /// Wraps a rustls server config. Refuses 0-RTT, and a config rustls can't run QUIC with.
    pub fn new(inner: rustls::ServerConfig) -> Result<Self, ConfigError> {
        if inner.max_early_data_size != 0 {
            return Err(ConfigError("0-RTT must stay off (transport.md 2.1)".into()));
        }
        let inner = Arc::new(inner);
        rustls::quic::ServerConnection::new(inner.clone(), Version::V1, Vec::new())
            .map_err(|e| ConfigError(e.to_string()))?;
        Ok(Self { inner, initial: initial_suite() })
    }
}

impl crypto::ServerConfig for QuicServerConfig {
    fn start_session(self: Arc<Self>, version: u32, params: &TransportParameters) -> Box<dyn crypto::Session> {
        // quinn-proto calls this only for a version `initial_keys` accepted, and `new` checked the config.
        let version = interpret_version(version).unwrap_or(Version::V1);
        match rustls::quic::ServerConnection::new(self.inner.clone(), version, to_vec(params)) {
            Ok(conn) => Box::new(TlsSession {
                version,
                got_handshake_data: false,
                next_secrets: None,
                inner: Connection::Server(conn),
                suite: self.initial,
            }),
            #[allow(
                clippy::unreachable,
                reason = "QuicServerConfig::new built a ServerConnection from this config already"
            )]
            Err(_) => unreachable!("QuicServerConfig::new checked that rustls accepts this config"),
        }
    }

    fn initial_keys(&self, version: u32, dst_cid: &ConnectionId) -> Result<Keys, UnsupportedVersion> {
        let version = interpret_version(version)?;
        Ok(initial_keys(version, *dst_cid, Side::Server, &self.initial))
    }

    fn retry_tag(&self, version: u32, orig_dst_cid: &ConnectionId, packet: &[u8]) -> [u8; 16] {
        let mut pseudo = Vec::with_capacity(packet.len() + orig_dst_cid.len() + 1);
        pseudo.push(orig_dst_cid.len() as u8);
        pseudo.extend_from_slice(orig_dst_cid);
        pseudo.extend_from_slice(packet);
        interpret_version(version).ok().and_then(|v| retry_tag_for(v, &pseudo)).unwrap_or([0; 16])
    }
}

/// HMAC-SHA256 for stateless reset tokens (as quinn's ring `hmac::Key`), keyed from `rng`.
pub struct ResetKey(Hmac<Sha256>);

impl ResetKey {
    pub fn new(rng: &'static dyn Random) -> Result<Self, rustls::Error> {
        let mut k = Zeroizing::new([0u8; 64]);
        crate::random::fill(rng.as_secure_random(), k.as_mut())?;
        <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(k.as_ref())
            .map(Self)
            .map_err(|_| rustls::Error::General("hmac key".into()))
    }
}

impl crypto::HmacKey for ResetKey {
    fn sign(&self, data: &[u8], out: &mut [u8]) {
        let mut m = self.0.clone();
        m.update(data);
        let tag = m.finalize().into_bytes();
        let n = out.len().min(tag.len());
        out[..n].copy_from_slice(&tag[..n]);
    }

    fn signature_len(&self) -> usize {
        32
    }

    fn verify(&self, data: &[u8], signature: &[u8]) -> Result<(), CryptoError> {
        let mut m = self.0.clone();
        m.update(data);
        m.verify_slice(signature).map_err(|_| CryptoError)
    }
}

/// The address-validation token key: an HKDF-SHA256 PRK from a random master key, expanded with each
/// token's random bytes into a one-use AES-256-GCM key, sealed with a zero nonce (as quinn's ring
/// `hkdf::Prk`; @chunks-reviewer's reading of the M0 port).
// Second pass (@design-reviewer's Low 4): the PRK lives as long as the endpoint and `hkdf::Hkdf` isn't
// zeroized on drop; the 64-byte seed it comes from is.
pub struct TokenKey(hkdf::Hkdf<Sha256>);

impl TokenKey {
    pub fn new(rng: &'static dyn Random) -> Result<Self, rustls::Error> {
        let mut k = Zeroizing::new([0u8; 64]);
        crate::random::fill(rng.as_secure_random(), k.as_mut())?;
        Ok(Self(hkdf::Hkdf::<Sha256>::new(None, k.as_ref())))
    }
}

impl crypto::HandshakeTokenKey for TokenKey {
    fn aead_from_hkdf(&self, random_bytes: &[u8]) -> Box<dyn crypto::AeadKey> {
        let mut key = Zeroizing::new([0u8; 32]);
        // 32 bytes is always a valid HKDF-SHA256 output length.
        let _ = self.0.expand(random_bytes, key.as_mut());
        match Aes256Gcm::new_from_slice(key.as_ref()) {
            Ok(c) => Box::new(TokenAead(c)),
            #[allow(clippy::unreachable, reason = "the key is a 32-byte array, AES-256-GCM's key length")]
            Err(_) => unreachable!("a 32-byte key"),
        }
    }
}

struct TokenAead(Aes256Gcm);

impl crypto::AeadKey for TokenAead {
    fn seal(&self, data: &mut Vec<u8>, additional_data: &[u8]) -> Result<(), CryptoError> {
        let tag = self
            .0
            .encrypt_inout_detached(&[0u8; 12].into(), additional_data, data.as_mut_slice().into())
            .map_err(|_| CryptoError)?;
        data.extend_from_slice(&tag);
        Ok(())
    }

    fn open<'a>(&self, data: &'a mut [u8], additional_data: &[u8]) -> Result<&'a mut [u8], CryptoError> {
        let n = data.len().checked_sub(16).ok_or(CryptoError)?;
        let (body, tag) = data.split_at_mut(n);
        let tag: &aes_gcm::Tag = (&*tag).try_into().map_err(|_| CryptoError)?;
        self.0
            .decrypt_inout_detached(&[0u8; 12].into(), additional_data, (&mut *body).into(), tag)
            .map_err(|_| CryptoError)?;
        Ok(body)
    }
}

/// A session's routing tag on a socket several sessions share (transport.md 6.1, "One endpoint"): 4 public bytes,
/// drawn when the session starts. A new connection names it in the first 4 bytes of the destination connection id
/// its client picks ([`Cids::initial_dcid_for`]), so the socket's reader routes the client's Initials to that
/// session before any handshake. Every id after that is one the receiving session issued itself, routed by exact
/// lookup ([`Cids::with_claim`]).
pub type Tag = [u8; 4];

/// Claims a connection id for its session before quinn hands it out: true takes it, false (an id another session
/// on the socket already holds) makes the generator draw again.
pub type Claim = Arc<dyn Fn(&[u8]) -> bool + Send + Sync>;

/// Connection ids from the crate's one randomness source. quinn-proto's own generators draw on
/// `rand::rng()` (the thread's generator), so a seeded harness run would not repeat (transport.md 8).
/// Install with `EndpointConfig::cid_generator(move || Box::new(Cids::new(rng)))`.
///
/// On a shared socket ([`Tag`]), [`Cids::with_claim`] registers each id in the socket's routing table as it is
/// generated, synchronously, so before quinn sends it. The ids stay random: nothing in them names the session, so a
/// migrated path stays unlinkable (RFC 9000 9.5).
pub struct Cids {
    rng: &'static dyn Random,
    claim: Option<Claim>,
}

/// The proof in a first id made from something only the right diallers know ([`Cids::proving`]).
fn proof(what: &[u8], known: &[u8; 32], r: &[u8]) -> [u8; 8] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(what);
    h.update(known);
    h.update(r);
    let d = h.finalize();
    let mut out = [0u8; 8];
    out.copy_from_slice(&d[..8]);
    out
}

impl Cids {
    /// Connection id length: 8 bytes, as quinn-proto's default.
    pub const LEN: usize = 8;
    /// The client's first destination connection id's length: 20 bytes, as quinn-proto's default.
    pub const INITIAL_LEN: usize = 20;
    /// How many draws [`Cids::with_claim`]'s generator makes before it hands out an id its claim refused: two
    /// sessions drawing the same 8 random bytes is about 2^-64 per pair, so this bounds a loop that can't happen.
    const DRAWS: usize = 16;

    pub fn new(rng: &'static dyn Random) -> Self {
        Self { rng, claim: None }
    }

    /// As [`Cids::new`], with each generated id offered to `claim` first; an id it refuses is drawn again.
    pub fn with_claim(rng: &'static dyn Random, claim: Claim) -> Self {
        Self { rng, claim: Some(claim) }
    }

    /// The client's first destination connection id, from `rng`, 20 bytes as quinn-proto's default.
    /// Install with `ClientConfig::initial_dst_cid_provider(Cids::initial_dcid(rng))`: the default draws
    /// on the thread's generator too.
    pub fn initial_dcid(rng: &'static dyn Random) -> Arc<dyn Fn() -> ConnectionId + Send + Sync> {
        Arc::new(move || {
            let mut b = [0u8; Self::INITIAL_LEN];
            let _ = rng.as_secure_random().fill(&mut b);
            ConnectionId::new(&b)
        })
    }

    /// [`Cids::initial_dcid`] for a dial to the session tagged `tag` on a shared socket: `tag` then 16 random bytes.
    /// The client keeps this id on its Initials until the server answers (RFC 9000 7.2), so every retransmission
    /// routes alike.
    pub fn initial_dcid_for(rng: &'static dyn Random, tag: Tag) -> Arc<dyn Fn() -> ConnectionId + Send + Sync> {
        Arc::new(move || {
            let mut b = [0u8; Self::INITIAL_LEN];
            let _ = rng.as_secure_random().fill(&mut b[4..]);
            b[..4].copy_from_slice(&tag);
            ConnectionId::new(&b)
        })
    }

    /// (The Private item) The machine-wide ask's first destination id, proving the dialler knows the machine's key
    /// `key` before anything comes back (@design-reviewer's M1): the reserved tag 0, 8 random bytes `r`, then the
    /// first 8 bytes of SHA-256("pe-here/1" || key || r). A prober with only an address can't make one, so the
    /// machine stays silent to it ([`Cids::here_proved`]). Not bound to a time: no shared "now" is assumed, so a replay
    /// of a seen id by an on-path attacker completes a handshake (it already sees the address).
    pub fn initial_dcid_here(rng: &'static dyn Random, key: [u8; 32]) -> Arc<dyn Fn() -> ConnectionId + Send + Sync> {
        Self::proving(rng, [0; 4], b"pe-here/1", key)
    }

    /// (The Private item) Whether `dcid` is a machine-wide ask's first id made with `key` ([`Cids::initial_dcid_here`]):
    /// the reserved tag, and the proof over its `r` (compared in constant time).
    pub fn here_proved(dcid: &[u8], key: &[u8; 32]) -> bool {
        Self::proved(dcid, [0; 4], b"pe-here/1", key)
    }

    /// (Standing connections) A standing connection's first destination id: `tag`, then the proof that the dialler knows
    /// `secret`, which the two players' games agreed on. Without it nothing comes back, so a stranger can't tell that
    /// the game runs here. As for the ask, a replay by who already saw the id completes a handshake and no more.
    pub fn initial_dcid_standing(
        rng: &'static dyn Random,
        tag: Tag,
        secret: [u8; 32],
    ) -> Arc<dyn Fn() -> ConnectionId + Send + Sync> {
        Self::proving(rng, tag, b"pe-standing/1", secret)
    }

    /// (Standing connections) Whether `dcid` was made with `tag` and `secret` ([`Cids::initial_dcid_standing`]).
    pub fn standing_proved(dcid: &[u8], tag: Tag, secret: &[u8; 32]) -> bool {
        Self::proved(dcid, tag, b"pe-standing/1", secret)
    }

    /// First ids of `tag`, 8 random bytes `r`, then the first 8 bytes of SHA-256(`what` || `known` || r).
    fn proving(
        rng: &'static dyn Random,
        tag: Tag,
        what: &'static [u8],
        known: [u8; 32],
    ) -> Arc<dyn Fn() -> ConnectionId + Send + Sync> {
        Arc::new(move || {
            let mut b = [0u8; Self::INITIAL_LEN];
            b[..4].copy_from_slice(&tag);
            let _ = rng.as_secure_random().fill(&mut b[4..12]);
            let proof = proof(what, &known, &b[4..12]);
            b[12..].copy_from_slice(&proof);
            ConnectionId::new(&b)
        })
    }

    fn proved(dcid: &[u8], tag: Tag, what: &[u8], known: &[u8; 32]) -> bool {
        if dcid.len() != Self::INITIAL_LEN || dcid[..4] != tag {
            return false;
        }
        let want = proof(what, known, &dcid[4..12]);
        dcid[12..].iter().zip(want).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
    }

    /// The tag a client's first destination connection id names ([`Cids::initial_dcid_for`]): its first 4 bytes, for
    /// an id of [`Cids::INITIAL_LEN`]; `None` for any other length (a Retry's, or a peer that isn't pe-net).
    pub fn tag_of_initial(dcid: &[u8]) -> Option<Tag> {
        (dcid.len() == Self::INITIAL_LEN).then(|| [dcid[0], dcid[1], dcid[2], dcid[3]])
    }

    fn draw(&self) -> [u8; Self::LEN] {
        let mut b = [0u8; Self::LEN];
        // On a failed read the id is all zeros: still valid, only less private (getrandom doesn't fail on
        // the supported platforms).
        let _ = self.rng.as_secure_random().fill(&mut b);
        b
    }
}

impl quinn_proto::ConnectionIdGenerator for Cids {
    fn generate_cid(&mut self) -> ConnectionId {
        let Some(claim) = &self.claim else { return ConnectionId::new(&self.draw()) };
        let mut b = self.draw();
        let mut taken = claim(&b);
        for _ in 1..Self::DRAWS {
            if taken {
                break;
            }
            b = self.draw();
            taken = claim(&b);
        }
        // Can't happen at 2^-64 a pair: a claim refusing every draw is broken, and an unclaimed id would misroute
        // (@engine-architect on f4792cb13), so the suites catch it.
        debug_assert!(taken, "a claim refused {} fresh connection ids", Self::DRAWS);
        ConnectionId::new(&b)
    }

    fn cid_len(&self) -> usize {
        Self::LEN
    }

    fn cid_lifetime(&self) -> Option<std::time::Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (The Private item) The ask's first id carries its proof: made with the machine's key it proves, with another
    /// key or altered by a bit it doesn't, and a tagged id never does.
    #[test]
    fn the_ask_s_first_id_proves_the_dialler_knows_the_key() {
        let (key, other) = ([7u8; 32], [8u8; 32]);
        let id = Cids::initial_dcid_here(crate::random::os(), key)();
        assert_eq!((id.len(), &id[..4]), (Cids::INITIAL_LEN, &[0u8; 4][..]), "the reserved tag");
        assert!(Cids::here_proved(&id, &key));
        assert!(!Cids::here_proved(&id, &other), "another key's");
        let mut bent = id.to_vec();
        bent[19] ^= 1;
        assert!(!Cids::here_proved(&bent, &key), "a bit off");
        let tagged = Cids::initial_dcid_for(crate::random::os(), [0; 4])();
        assert!(!Cids::here_proved(&tagged, &key), "random bytes in place of the proof");
        assert!(!Cids::here_proved(&id[..8], &key), "too short");
    }

    /// (Standing connections) Its first id proves the secret it was made with under its own tag, and nothing else: not
    /// another secret, not another tag, and not the machine-wide ask's proof with the same 32 bytes.
    #[test]
    fn a_standing_connection_s_first_id_proves_its_secret() {
        let (tag, secret) = ([0, 0, 0, 1], [7u8; 32]);
        let id = Cids::initial_dcid_standing(crate::random::os(), tag, secret)();
        assert_eq!((id.len(), Cids::tag_of_initial(&id)), (Cids::INITIAL_LEN, Some(tag)));
        assert!(Cids::standing_proved(&id, tag, &secret));
        assert!(!Cids::standing_proved(&id, tag, &[8; 32]), "another secret");
        assert!(!Cids::standing_proved(&id, [0, 0, 0, 2], &secret), "another tag");
        let mut ask = Cids::initial_dcid_here(crate::random::os(), secret)().to_vec();
        ask[..4].copy_from_slice(&tag);
        assert!(!Cids::standing_proved(&ask, tag, &secret), "the ask's proof");
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    /// (One endpoint, E1) A tagged first destination id is the tag then 16 random bytes, 20 in all, and reads back;
    /// an id of another length names no tag.
    #[test]
    fn a_tagged_initial_dcid_names_its_tag_and_nothing_else_does() {
        let rng: &'static dyn Random = &crate::random::OsRandom;
        let make = Cids::initial_dcid_for(rng, [1, 2, 3, 4]);
        let (a, b) = (make(), make());
        assert_eq!((a.len(), &a[..4]), (Cids::INITIAL_LEN, &[1u8, 2, 3, 4][..]));
        assert_ne!(a[4..], b[4..], "the rest is random");
        assert_eq!(Cids::tag_of_initial(&a), Some([1, 2, 3, 4]));
        assert_eq!(Cids::tag_of_initial(&a[..8]), None);
        assert_eq!(Cids::tag_of_initial(&Cids::initial_dcid(rng)()).map(|t| t.len()), Some(4), "any 20-byte id");
    }

    /// (One endpoint, E1) A claiming generator offers each id to its claim before handing it out, and draws again
    /// when the claim refuses (an id another session on the socket holds); without a claim, it never asks.
    #[test]
    fn a_claiming_generator_registers_each_id_and_draws_again_on_a_refusal() {
        use quinn_proto::ConnectionIdGenerator;
        use std::sync::Mutex;
        let rng: &'static dyn Random = &crate::random::OsRandom;
        let offered = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        let seen = offered.clone();
        // Refuses every first offer, takes the second.
        let claim: Claim = Arc::new(move |id: &[u8]| {
            let mut o = seen.lock().unwrap();
            o.push(id.to_vec());
            o.len().is_multiple_of(2)
        });
        let mut g = Cids::with_claim(rng, claim);
        let id = g.generate_cid();
        let o = offered.lock().unwrap().clone();
        assert_eq!(o.len(), 2, "refused once, then taken");
        assert_eq!(&id[..], &o[1][..], "the taken one is handed out");
        assert_eq!((id.len(), g.cid_len()), (Cids::LEN, Cids::LEN));
        // A claim that never takes one: the draws are bounded, and an id still comes out in a release build; a debug
        // build stops on it (a broken claim).
        let never: Claim = Arc::new(|_: &[u8]| false);
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            Cids::with_claim(rng, never).generate_cid().len()
        }));
        assert_eq!(out.is_err(), cfg!(debug_assertions));
        if let Ok(n) = out {
            assert_eq!(n, Cids::LEN);
        }
    }

    // RFC 9001 A.4: the Retry packet for the A.2 client's DCID; its last 16 bytes are the tag.
    #[test]
    fn rfc9001_a4_retry_tag() {
        let data = include_str!("../tests/data/rfc9001-appendix-a.txt");
        let retry = hex(data.lines().find(|l| l.starts_with("a4_retry ")).unwrap().split_once(' ').unwrap().1);
        let odcid = [0x83, 0x94, 0xc8, 0xf0, 0x3e, 0x51, 0x57, 0x08];
        let (packet, tag) = retry.split_at(retry.len() - 16);
        let mut pseudo = vec![odcid.len() as u8];
        pseudo.extend_from_slice(&odcid);
        pseudo.extend_from_slice(packet);
        assert_eq!(retry_tag_for(Version::V1, &pseudo).unwrap().to_vec(), tag);
        assert!(retry_tag_for(Version::V2, &pseudo).is_none());
        assert!(retry_tag_for(Version::V1Draft, &pseudo).is_none());
        assert!(interpret_version(0xff00_001d).is_err() && interpret_version(0xff00_0022).is_err());
        assert!(interpret_version(1).is_ok());
    }
}
