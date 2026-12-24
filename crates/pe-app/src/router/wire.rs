//! Asking a home router to let the game's one port in (transport.md 6.13): PCP (RFC 6887), NAT-PMP (RFC 6886), and UPnP's
//! `WANIPConnection`. Blocking, on [`crate::router`]'s thread.
//!
//! Any device at home can send these answers, or pretend to be the router, so nothing in one is trusted:
//! - **One place:** every packet and request goes to the router's own address, the PC's way out as the operating system
//!   knows it, and only what comes from there is read. A description or a control address anywhere else isn't followed,
//!   nor is a redirect.
//! - **Limits:** each answer has a most size (the header, the body, each value), and each request a time by which it is
//!   over, however slowly it comes. At most [`MAX_PLACES`] descriptions and [`MAX_SERVICES`] services are tried.
//! - **Hints:** the port and the address a router reports are only where a friend's game tries. Whoever connects proves
//!   who they are with their key, as anywhere.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How long an opening is asked for; it is renewed at half of what is given (RFC 6886 3.3).
pub const LEASE: Duration = Duration::from_secs(2 * 3600);
/// What the opening is called in a router's own list.
pub const NAME: &str = "Primordial Engine";
/// How long one web request may take in all.
const T_REQUEST: Duration = Duration::from_secs(5);
/// How long the router has to answer one search.
const T_SEARCH: Duration = Duration::from_millis(1_200);
/// A socket is looked at this often while nothing has come ([`waits`]).
const LOOK: Duration = Duration::from_millis(5);
/// The most of an answer's header and body, and of one value in it.
const MAX_HEAD: usize = 8 * 1024;
const MAX_BODY: usize = 128 * 1024;
const MAX_VALUE: usize = 512;
/// The most descriptions read, and services tried, for one question.
const MAX_PLACES: usize = 3;
const MAX_SERVICES: usize = 4;
/// Other outside ports tried when another device at home has the one asked for.
const OTHER_PORTS: u16 = 3;

/// The services that open ports, as a description names them. Only these exact names go back out in a request.
const SERVICES: [&str; 3] = [
    "urn:schemas-upnp-org:service:WANIPConnection:1",
    "urn:schemas-upnp-org:service:WANIPConnection:2",
    "urn:schemas-upnp-org:service:WANPPPConnection:1",
];
/// What is searched for.
const SEARCHES: [&str; 3] = [
    "urn:schemas-upnp-org:device:InternetGatewayDevice:1",
    "urn:schemas-upnp-org:device:InternetGatewayDevice:2",
    "urn:schemas-upnp-org:service:WANIPConnection:1",
];

/// The router's own ports for these questions. A test's router has others.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ports {
    pub pcp: u16,
    pub ssdp: u16,
}

impl Default for Ports {
    fn default() -> Ports {
        Ports { pcp: 5351, ssdp: 1900 }
    }
}

/// What is asked: that `router` lets UDP `port` in to `here`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ask {
    pub router: Ipv4Addr,
    /// This PC, as the router knows it.
    pub here: Ipv4Addr,
    pub port: u16,
    /// PCP's proof that a later request comes from whoever made the opening: the same in every run on this PC.
    pub nonce: [u8; 12],
    pub at: Ports,
}

/// An opening the router says it made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opening {
    pub outside_port: u16,
    /// The router's address on its other side, if it said.
    pub outside: Option<Ipv4Addr>,
    /// How long it lasts; `None`: until it is closed.
    pub lasts: Option<Duration>,
    /// This game made it. One the player set up in the router is left alone.
    pub ours: bool,
    /// The name the router has it under, by which this game knows its own again: some shorten or change the one given.
    pub name: Option<String>,
    how: How,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum How {
    Pcp,
    NatPmp,
    Upnp(Service),
}

impl Opening {
    /// How it was made, for the console.
    pub fn how(&self) -> &'static str {
        match self.how {
            How::Pcp => "PCP",
            How::NatPmp => "NAT-PMP",
            How::Upnp(_) => "UPnP",
        }
    }
}

/// Why there is no opening.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum No {
    /// Nothing at the router's address takes such requests.
    Silent,
    /// The router said no, or something that makes no sense: for the console.
    Refused(String),
}

/// What this game knows of its own openings, besides the last one.
pub struct Mine<'a> {
    /// The name the router had one under before.
    pub name: Option<&'a str>,
    /// Told `true` before a lasting opening is asked for at that outside port, and `false` if the router said no and has
    /// none there.
    pub lasting: &'a mut dyn FnMut(u16, bool),
}

/// When a question is over: at `until`, or once `stop` is set.
#[derive(Clone, Copy)]
pub struct Limit<'a> {
    pub until: Instant,
    pub stop: Option<&'a AtomicBool>,
}

impl Limit<'_> {
    /// At most `most` from now, and never past this one.
    fn within(self, most: Duration) -> Self {
        Limit { until: self.until.min(Instant::now() + most), ..self }
    }

    /// How long the next wait may be; `None` once it is over.
    fn wait(&self) -> Option<Duration> {
        if self.stop.is_some_and(|s| s.load(Ordering::Acquire)) {
            return None;
        }
        let left = self.until.saturating_duration_since(Instant::now());
        (left >= Duration::from_millis(1)).then_some(left.min(LOOK))
    }
}

/// Ask for the opening, or for `last` again. The way that worked last goes first, so there is never a second opening.
pub fn open(ask: &Ask, last: Option<&Opening>, mut mine: Mine, limit: Limit) -> Result<Opening, No> {
    let want = last.map_or(ask.port, |o| o.outside_port);
    let mut by = |web: bool| if web { upnp_open(ask, want, &mut mine, limit) } else { pcp_open(ask, want, limit) };
    let web = matches!(last, Some(Opening { how: How::Upnp(_), .. }));
    by(web).or_else(|why| {
        by(!web).map_err(|no| match (why, no) {
            (No::Refused(a), No::Refused(b)) => No::Refused(format!("{a}; {b}")),
            (No::Silent, no) | (no, No::Silent) => no,
        })
    })
}

/// Close `o`, if this game made it: whether the router said that it is gone.
pub fn close(ask: &Ask, o: &Opening, limit: Limit) -> bool {
    match &o.how {
        _ if !o.ours => false,
        How::Pcp => matches!(pcp_map(ask, o.outside_port, 0, limit), Ok(Ok(_))),
        How::NatPmp => pmp_map(ask, 0, 0, limit).is_ok(),
        How::Upnp(s) => remove(ask, s, o.outside_port, ask.here, o.name.as_deref(), limit) != Gone::Unsaid,
    }
}

/// Close an opening an earlier run left at `outside_port` for `client`, this PC's address then, which the router had under
/// `name`: a router that only makes lasting ones keeps it after a crash. Whether the router said that it is gone.
pub fn close_left(ask: &Ask, outside_port: u16, client: Ipv4Addr, name: Option<&str>, limit: Limit) -> bool {
    let said: Vec<Gone> =
        services(ask, limit).iter().map(|s| remove(ask, s, outside_port, client, name, limit)).collect();
    // Which of its services had it isn't noted, and one that isn't in use may say nothing sensible.
    said.contains(&Gone::Now) || (!said.is_empty() && said.iter().all(|g| *g == Gone::Already))
}

// PCP and NAT-PMP: one small packet each way.

/// PCP's result codes that another version might not give (RFC 6887 7.4).
const PCP_VERSION: u8 = 1;
const UDP: u8 = 17;

fn pcp_open(ask: &Ask, want: u16, limit: Limit) -> Result<Opening, No> {
    match pcp_map(ask, want, LEASE.as_secs() as u32, limit) {
        Ok(Ok(m)) if m.lasts > 0 && m.port != 0 => {
            return Ok(Opening {
                outside_port: m.port,
                outside: m.outside,
                lasts: Some(lease(m.lasts)),
                ours: true,
                name: None,
                how: How::Pcp,
            });
        }
        Ok(Ok(_)) => return Err(No::Refused("PCP: an opening of no length".into())),
        Ok(Err(PCP_VERSION)) | Err(No::Silent) => {}
        Ok(Err(code)) => return Err(No::Refused(format!("PCP: result {code}"))),
        Err(no) => return Err(no),
    }
    // A router that knows only the older protocol: its outside address is a question of its own.
    let outside = exchange(ask, &[0, 0], limit, |b| {
        (b.len() >= 12 && b[..2] == [0, 128]).then(|| (be16(b, 2), Ipv4Addr::new(b[8], b[9], b[10], b[11])))
    })?;
    if outside.0 != 0 {
        return Err(No::Refused(format!("NAT-PMP: result {}", outside.0)));
    }
    let (port, lasts) = pmp_map(ask, want, LEASE.as_secs() as u32, limit)?;
    if port == 0 || lasts == 0 {
        return Err(No::Refused("NAT-PMP: an opening of no length".into()));
    }
    Ok(Opening {
        outside_port: port,
        outside: Some(outside.1).filter(|a| !a.is_unspecified()),
        lasts: Some(lease(lasts)),
        ours: true,
        name: None,
        how: How::NatPmp,
    })
}

/// How long an opening of `secs` counts: no longer than asked for, since a router that starts again has forgotten it.
fn lease(secs: u32) -> Duration {
    LEASE.min(Duration::from_secs(secs.into()))
}

/// What a PCP router mapped.
struct Mapped {
    port: u16,
    outside: Option<Ipv4Addr>,
    lasts: u32,
}

/// One PCP `MAP` for `lasts` s (0: end it): what it gave, or its result code.
fn pcp_map(ask: &Ask, want: u16, lasts: u32, limit: Limit) -> Result<Result<Mapped, u8>, No> {
    let mut b = [0u8; 60];
    (b[0], b[1]) = (2, 1);
    b[4..8].copy_from_slice(&lasts.to_be_bytes());
    b[8..24].copy_from_slice(&ask.here.to_ipv6_mapped().octets());
    b[24..36].copy_from_slice(&ask.nonce);
    b[36] = UDP;
    b[40..42].copy_from_slice(&ask.port.to_be_bytes());
    b[42..44].copy_from_slice(&want.to_be_bytes());
    b[44..60].copy_from_slice(&Ipv4Addr::UNSPECIFIED.to_ipv6_mapped().octets());
    exchange(ask, &b, limit, |a| pcp_answer(a, ask))
}

fn pcp_answer(a: &[u8], ask: &Ask) -> Option<Result<Mapped, u8>> {
    // The older protocol's word for "not this version", and PCP's own.
    if a.len() >= 4 && a[0] == 0 && a[1] >= 128 {
        return Some(Err(PCP_VERSION));
    }
    if a.len() < 24 || a[0] != 2 || a[1] != 0x81 {
        return None;
    }
    if a.len() < 60 {
        return (a[3] != 0).then_some(Err(a[3]));
    }
    // An answer to another request, or to nobody's.
    if a[24..36] != ask.nonce || a[36] != UDP || be16(a, 40) != ask.port {
        return None;
    }
    if a[3] != 0 {
        return Some(Err(a[3]));
    }
    let outside = <[u8; 16]>::try_from(&a[44..60]).ok().and_then(|o| std::net::Ipv6Addr::from(o).to_ipv4_mapped());
    let lasts = u32::from_be_bytes([a[4], a[5], a[6], a[7]]);
    Some(Ok(Mapped { port: be16(a, 42), outside: outside.filter(|o| !o.is_unspecified()), lasts }))
}

/// One NAT-PMP mapping for `lasts` s (0: end it): its outside port and how long it lasts.
fn pmp_map(ask: &Ask, want: u16, lasts: u32, limit: Limit) -> Result<(u16, u32), No> {
    let mut b = [0u8; 12];
    b[1] = 1;
    b[4..6].copy_from_slice(&ask.port.to_be_bytes());
    b[6..8].copy_from_slice(&want.to_be_bytes());
    b[8..12].copy_from_slice(&lasts.to_be_bytes());
    let (result, port, lasts) = exchange(ask, &b, limit, |a| {
        let whole = a.len() >= 16 && a[..2] == [0, 129] && be16(a, 8) == ask.port;
        whole.then(|| (be16(a, 2), be16(a, 10), u32::from_be_bytes([a[12], a[13], a[14], a[15]])))
    })?;
    if result != 0 { Err(No::Refused(format!("NAT-PMP: result {result}"))) } else { Ok((port, lasts)) }
}

fn be16(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}

/// Send `request` to the router, up to three times, until `answer` reads one. Only the router's own packets arrive: the
/// socket is connected to it.
fn exchange<T>(ask: &Ask, request: &[u8], limit: Limit, answer: impl Fn(&[u8]) -> Option<T>) -> Result<T, No> {
    let silent = |_| No::Silent;
    let s = UdpSocket::bind((ask.here, 0)).map_err(silent)?;
    s.connect((ask.router, ask.at.pcp)).map_err(silent)?;
    s.set_nonblocking(true).map_err(silent)?;
    // PCP's largest packet is 1,100 bytes.
    let mut buf = [0u8; 1_500];
    for ms in [250, 500, 1_000] {
        s.send(request).map_err(silent)?;
        let this = limit.within(Duration::from_millis(ms));
        while let Some(got) = waits(this, || s.recv(&mut buf)) {
            match got {
                Ok(n) => {
                    if let Some(a) = answer(&buf[..n]) {
                        return Ok(a);
                    }
                }
                // The router says nothing listens there.
                Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionRefused) => {
                    return Err(No::Silent);
                }
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }
    Err(No::Silent)
}

/// What `f` gives on a socket that never blocks, once it gives something; `None` if `limit` is over first. No socket here
/// gets a timeout: on Windows a receive that ran into one can write into the stack later ([`pe_net::udp`]).
fn waits<T>(limit: Limit, mut f: impl FnMut() -> io::Result<T>) -> Option<io::Result<T>> {
    loop {
        let wait = limit.wait()?;
        match f() {
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
            done => return Some(done),
        }
        std::thread::sleep(wait);
    }
}

// UPnP: a search, a description, and requests to a service it names.

/// Where at the router a request goes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Place {
    port: u16,
    path: String,
}

impl Place {
    /// The place `url` names, as said by a description at `base`; `None` if it isn't at the router, or isn't plain text.
    fn of(url: &str, base: Option<&Place>, router: Ipv4Addr) -> Option<Place> {
        if url.is_empty() || url.len() > MAX_VALUE || !url.bytes().all(|b| b.is_ascii_graphic()) {
            return None;
        }
        if url.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://")) {
            let (host, path) = url[7..].split_at(url[7..].find('/').unwrap_or(url.len() - 7));
            let at = host.parse().or_else(|_| host.parse().map(|ip| SocketAddrV4::new(ip, 80))).ok()?;
            let path = if path.is_empty() { "/".into() } else { path.into() };
            return (*at.ip() == router && at.port() != 0).then_some(Place { port: at.port(), path });
        }
        let base = base?;
        if url.contains("://") {
            return None;
        }
        let path = if url.starts_with('/') {
            url.into()
        } else {
            format!("{}/{url}", base.path.rsplit_once('/').map_or("", |(dir, _)| dir))
        };
        Some(Place { port: base.port, path })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Service {
    kind: &'static str,
    at: Place,
}

/// The descriptions the router says it has. Another device's answer isn't read.
fn search(ask: &Ask, limit: Limit) -> Vec<Place> {
    let mut found: Vec<Place> = Vec::new();
    let Ok(s) = UdpSocket::bind((ask.here, 0)) else { return found };
    if s.set_nonblocking(true).is_err() {
        return found;
    }
    let mut buf = [0u8; 2_048];
    for _ in 0..2 {
        for what in SEARCHES {
            // To everyone, as the protocol has it, and to the router alone, which many answer too.
            for to in [Ipv4Addr::new(239, 255, 255, 250), ask.router] {
                let text = format!(
                    "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\nST: {what}\r\n\r\n"
                );
                let _ = s.send_to(text.as_bytes(), (to, ask.at.ssdp));
            }
        }
        let this = limit.within(T_SEARCH);
        while let Some(got) = waits(this, || s.recv_from(&mut buf)) {
            match got {
                Ok((n, from)) if from.ip() == ask.router => {
                    if let Some(p) = location(&buf[..n]).and_then(|l| Place::of(&l, None, ask.router))
                        && !found.contains(&p)
                        && found.len() < MAX_PLACES
                    {
                        found.push(p);
                    }
                }
                Ok(_) => {}
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        if !found.is_empty() {
            break;
        }
    }
    found
}

/// The description's address in a search's answer.
fn location(answer: &[u8]) -> Option<String> {
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut r = httparse::Response::new(&mut headers);
    if !r.parse(answer).ok()?.is_complete() || r.code != Some(200) {
        return None;
    }
    let l = r.headers.iter().find(|h| h.name.eq_ignore_ascii_case("location"))?;
    std::str::from_utf8(l.value).ok().map(|v| v.trim().to_string())
}

/// The services at the router that open ports, those that know its outside address first.
fn services(ask: &Ask, limit: Limit) -> Vec<Service> {
    let mut out: Vec<Service> = Vec::new();
    for place in search(ask, limit) {
        let Ok((200, text)) = http(ask, &place, "GET", "", "", limit) else { continue };
        let base = value(&text, "URLBase").and_then(|b| Place::of(b, None, ask.router)).unwrap_or(place);
        for block in text.split("<service>").skip(1) {
            let block = block.split("</service>").next().unwrap_or_default();
            let kind = value(block, "serviceType").and_then(|k| SERVICES.into_iter().find(|s| *s == k));
            let at =
                value(block, "controlURL").and_then(|u| Place::of(&u.replace("&amp;", "&"), Some(&base), ask.router));
            if let (Some(kind), Some(at)) = (kind, at) {
                let s = Service { kind, at };
                if !out.contains(&s) && out.len() < MAX_SERVICES {
                    out.push(s);
                }
            }
        }
    }
    out
}

fn upnp_open(ask: &Ask, want: u16, mine: &mut Mine, limit: Limit) -> Result<Opening, No> {
    let mut found: Vec<(Service, Option<Ipv4Addr>)> = Vec::new();
    for s in services(ask, limit) {
        let ip = soap(ask, &s, "GetExternalIPAddress", &[], limit).ok();
        let ip = ip.as_deref().and_then(|t| value(t, "NewExternalIPAddress")).and_then(|v| v.parse().ok());
        found.push((s, ip.filter(|a: &Ipv4Addr| !a.is_unspecified())));
    }
    // A router lists a service for each kind of line it could have; the one in use knows its address.
    found.sort_by_key(|(_, ip)| ip.is_none());
    let mut why = No::Silent;
    for (s, outside) in found {
        match add(ask, &s, want, mine, limit) {
            Ok(Added { outside_port, lasts, ours, name }) => {
                return Ok(Opening { outside_port, outside, lasts, ours, name, how: How::Upnp(s) });
            }
            Err(no) => why = no,
        }
    }
    Err(why)
}

/// UPnP's error codes for a request it could take in another form (`WANIPConnection`, 2.4.16).
const INVALID: u16 = 402;
const TAKEN: u16 = 718;
const ONLY_LASTING: u16 = 725;
/// Its word for "no such entry": the only one that says so.
const NO_ENTRY: u16 = 714;

/// An opening as [`Opening`] says it.
struct Added {
    outside_port: u16,
    lasts: Option<Duration>,
    ours: bool,
    name: Option<String>,
}

/// Open `want`, or a port near it if another device has that.
fn add(ask: &Ask, s: &Service, want: u16, mine: &mut Mine, limit: Limit) -> Result<Added, No> {
    let others = (0..=OTHER_PORTS).filter_map(|n| ask.port.checked_add(n)).filter(|p| *p != want);
    let mut why = No::Silent;
    for port in [want].into_iter().chain(others) {
        // Some routers would give it to this PC without a word to the one that has it. So one that doesn't say who has it
        // isn't asked for it.
        let was = entry(ask, s, port, limit)?;
        match &was {
            Some(e) if (e.client, e.port) != (ask.here, ask.port) => {
                why = No::Refused("UPnP: other devices at home have the port".into());
                continue;
            }
            Some(e) if !e.is_ours(mine.name) && !e.enabled => {
                why = No::Refused("UPnP: an opening set up by hand is switched off".into());
                continue;
            }
            Some(e) if !e.is_ours(mine.name) => {
                return Ok(Added { outside_port: port, lasts: e.lasts, ours: false, name: None });
            }
            _ => {}
        }
        let map = |lasts: Duration| {
            let (outside, inside) = (port.to_string(), ask.port.to_string());
            let (here, lasts) = (ask.here.to_string(), lasts.as_secs().to_string());
            let args = [
                ("NewRemoteHost", ""),
                ("NewExternalPort", outside.as_str()),
                ("NewProtocol", "UDP"),
                ("NewInternalPort", inside.as_str()),
                ("NewInternalClient", here.as_str()),
                ("NewEnabled", "1"),
                ("NewPortMappingDescription", NAME),
                ("NewLeaseDuration", lasts.as_str()),
            ];
            soap(ask, s, "AddPortMapping", &args, limit)
        };
        let (mut r, mut lasts) = (map(LEASE), Some(LEASE));
        if matches!(r, Err(Fault::Code(ONLY_LASTING | INVALID))) {
            (mine.lasting)(port, true);
            (r, lasts) = (map(Duration::ZERO), None);
            if was.is_none() && matches!(r, Err(Fault::Code(_))) {
                (mine.lasting)(port, false);
            }
        }
        match r {
            Ok(_) => {
                let now = entry(ask, s, port, limit).ok().flatten();
                let now = now.filter(|e| (e.client, e.port) == (ask.here, ask.port)).and_then(|e| e.name);
                let name = now.or_else(|| mine.name.map(String::from));
                return Ok(Added { outside_port: port, lasts, ours: true, name });
            }
            Err(Fault::Code(TAKEN)) => why = No::Refused("UPnP: other devices at home have the port".into()),
            Err(Fault::Code(c)) => return Err(No::Refused(format!("UPnP: error {c}"))),
            Err(Fault::No(no)) => return Err(no),
        }
    }
    Err(why)
}

/// What a router's list has at an outside port.
struct Entry {
    client: Ipv4Addr,
    port: u16,
    name: Option<String>,
    enabled: bool,
    /// How long it still lasts; `None`: until it is taken off.
    lasts: Option<Duration>,
}

impl Entry {
    /// Whether this game made it, going by its name: the one it gives, or the one the router had it under (`known`).
    fn is_ours(&self, known: Option<&str>) -> bool {
        self.name.as_deref().is_some_and(|n| n == NAME || Some(n) == known)
    }
}

/// What the router's list has at `outside_port`; `Ok(None)` only if it says that nothing is there.
fn entry(ask: &Ask, s: &Service, outside_port: u16, limit: Limit) -> Result<Option<Entry>, No> {
    let port = outside_port.to_string();
    let args = [("NewRemoteHost", ""), ("NewExternalPort", port.as_str()), ("NewProtocol", "UDP")];
    let t = match soap(ask, s, "GetSpecificPortMappingEntry", &args, limit) {
        Ok(t) => t,
        Err(Fault::Code(NO_ENTRY)) => return Ok(None),
        Err(Fault::Code(c)) => return Err(No::Refused(format!("UPnP: error {c} to who has the port"))),
        Err(Fault::No(no)) => return Err(no),
    };
    // Something is there, so what can't be read is another device's.
    let secs = value(&t, "NewLeaseDuration").and_then(|v| v.parse::<u32>().ok()).filter(|s| *s > 0);
    Ok(Some(Entry {
        client: value(&t, "NewInternalClient").and_then(|v| v.parse().ok()).unwrap_or(Ipv4Addr::UNSPECIFIED),
        port: value(&t, "NewInternalPort").and_then(|v| v.parse().ok()).unwrap_or(0),
        name: value(&t, "NewPortMappingDescription").map(String::from),
        enabled: !matches!(value(&t, "NewEnabled"), Some("0" | "false" | "no")),
        lasts: secs.map(lease),
    }))
}

/// What the router said about an entry that was to go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gone {
    Now,
    Already,
    /// Nothing, or that something is there which this game may not have made.
    Unsaid,
}

/// Take this game's entry for `client` at `outside_port`, which the router had under `name`, off its list; anyone else's
/// stays.
fn remove(ask: &Ask, s: &Service, outside_port: u16, client: Ipv4Addr, name: Option<&str>, limit: Limit) -> Gone {
    match entry(ask, s, outside_port, limit) {
        Ok(None) => return Gone::Already,
        // One port has one entry.
        Ok(Some(e)) if e.client != client => return Gone::Already,
        Ok(Some(e)) if e.is_ours(name) => {}
        _ => return Gone::Unsaid,
    }
    let port = outside_port.to_string();
    let args = [("NewRemoteHost", ""), ("NewExternalPort", port.as_str()), ("NewProtocol", "UDP")];
    match soap(ask, s, "DeletePortMapping", &args, limit) {
        Ok(_) => Gone::Now,
        Err(Fault::Code(NO_ENTRY)) => Gone::Already,
        Err(_) => Gone::Unsaid,
    }
}

/// Why a request to a service gave nothing.
#[derive(Debug)]
enum Fault {
    Code(u16),
    No(No),
}

/// One request to a service: its answer's text.
fn soap(ask: &Ask, s: &Service, action: &str, args: &[(&str, &str)], limit: Limit) -> Result<String, Fault> {
    let kind = s.kind;
    let args: String = args.iter().map(|(k, v)| format!("<{k}>{v}</{k}>")).collect();
    let body = format!(
        "<?xml version=\"1.0\"?>\r\n<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body><u:{action} xmlns:u=\"{kind}\">{args}\
         </u:{action}></s:Body></s:Envelope>\r\n"
    );
    let headers = format!("Content-Type: text/xml; charset=\"utf-8\"\r\nSOAPAction: \"{kind}#{action}\"\r\n");
    match http(ask, &s.at, "POST", &headers, &body, limit) {
        Ok((200, text)) => Ok(text),
        Ok((status, text)) => Err(match value(&text, "errorCode").and_then(|c| c.parse().ok()) {
            Some(code) => Fault::Code(code),
            None => Fault::No(No::Refused(format!("UPnP: status {status}"))),
        }),
        Err(no) => Err(Fault::No(no)),
    }
}

/// The text between `<name>` and `</name>`, the first time it comes. The answers wanted are flat, so this is all the
/// reading they need; one that is longer than [`MAX_VALUE`] is none.
fn value<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}");
    let mut from = 0;
    loop {
        let at = from + text.get(from..)?.find(&open)? + open.len();
        from = at;
        // With attributes, or none; not a longer name.
        let rest = text.get(at..)?;
        if !rest.starts_with(['>', ' ', '\t', '\r', '\n']) {
            continue;
        }
        let rest = &rest[rest.find('>')? + 1..];
        let v = rest[..rest.find('<')?].trim();
        return (v.len() <= MAX_VALUE && rest[rest.find('<')?..].starts_with(&format!("</{name}"))).then_some(v);
    }
}

/// One web request to the router: the status and the body. A redirect is an answer like any other, not followed.
fn http(ask: &Ask, to: &Place, method: &str, headers: &str, body: &str, limit: Limit) -> Result<(u16, String), No> {
    let bad = |what: &str| No::Refused(format!("UPnP: {what}"));
    let this = limit.within(T_REQUEST);
    let left = this.until.saturating_duration_since(Instant::now()).min(Duration::from_secs(2));
    if this.wait().is_none() || left.is_zero() {
        return Err(bad("no time left"));
    }
    let at = SocketAddrV4::new(ask.router, to.port);
    let mut t = TcpStream::connect_timeout(&at.into(), left).map_err(|_| bad("no connection"))?;
    t.set_nonblocking(true).map_err(|_| bad("no connection"))?;
    let length = if method == "GET" { String::new() } else { format!("Content-Length: {}\r\n", body.len()) };
    let request = format!(
        "{method} {} HTTP/1.1\r\nHost: {at}\r\nConnection: close\r\nUser-Agent: UPnP/1.1\r\n{headers}{length}\r\n{body}",
        to.path
    );
    let mut rest = request.as_bytes();
    while !rest.is_empty() {
        match waits(this, || t.write(rest)) {
            Some(Ok(n)) if n > 0 => rest = &rest[n..],
            _ => return Err(bad("no connection")),
        }
    }
    let (mut got, mut buf, mut ended) = (Vec::new(), [0u8; 4_096], false);
    loop {
        match read_answer(&got, ended) {
            Answer::More if ended => return Err(bad("an answer cut off")),
            Answer::More => {}
            Answer::Bad(what) => return Err(bad(what)),
            Answer::Whole(status, body) => return Ok((status, String::from_utf8_lossy(&body).into_owned())),
        }
        match waits(this, || t.read(&mut buf)) {
            None => return Err(bad("an answer too slow")),
            Some(Ok(0)) => ended = true,
            Some(Ok(n)) => got.extend_from_slice(&buf[..n]),
            // What came before a reset is judged as if it had ended there.
            Some(Err(_)) => ended = true,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Answer {
    More,
    Whole(u16, Vec<u8>),
    Bad(&'static str),
}

/// The answer in `got` so far. `ended`: nothing more comes.
fn read_answer(got: &[u8], ended: bool) -> Answer {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut r = httparse::Response::new(&mut headers);
    let head = match r.parse(&got[..got.len().min(MAX_HEAD)]) {
        Ok(httparse::Status::Complete(n)) => n,
        Ok(httparse::Status::Partial) if got.len() < MAX_HEAD => return Answer::More,
        Ok(httparse::Status::Partial) => return Answer::Bad("a header too long"),
        Err(_) => return Answer::Bad("no web answer"),
    };
    let status = r.code.unwrap_or(0);
    let body = &got[head..];
    let header = |name: &str| {
        let h = r.headers.iter().find(|h| h.name.eq_ignore_ascii_case(name))?;
        std::str::from_utf8(h.value).ok().map(str::trim)
    };
    if header("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        return match chunks(body) {
            _ if body.len() > 2 * MAX_BODY => Answer::Bad("an answer too long"),
            Chunks::More => Answer::More,
            Chunks::Bad => Answer::Bad("a broken or too long answer"),
            Chunks::Whole(b) => Answer::Whole(status, b),
        };
    }
    match header("content-length").map(str::parse::<usize>) {
        Some(Err(_)) => Answer::Bad("no web answer"),
        Some(Ok(n)) if n > MAX_BODY => Answer::Bad("an answer too long"),
        Some(Ok(n)) if body.len() >= n => Answer::Whole(status, body[..n].to_vec()),
        Some(Ok(_)) => Answer::More,
        None if body.len() > MAX_BODY => Answer::Bad("an answer too long"),
        None if ended => Answer::Whole(status, body.to_vec()),
        None => Answer::More,
    }
}

enum Chunks {
    More,
    Bad,
    Whole(Vec<u8>),
}

/// A body sent in chunks, put together.
fn chunks(mut b: &[u8]) -> Chunks {
    // Read once the last chunk is there: a body sent byte by byte isn't put together again at each one.
    if !b.ends_with(b"\r\n\r\n") {
        return Chunks::More;
    }
    let mut out = Vec::new();
    loop {
        let (at, n) = match httparse::parse_chunk_size(b) {
            Ok(httparse::Status::Complete((at, n))) => (at, n),
            Ok(httparse::Status::Partial) => return Chunks::More,
            Err(_) => return Chunks::Bad,
        };
        if n == 0 {
            return Chunks::Whole(out);
        }
        let Some(n) = usize::try_from(n).ok().filter(|n| *n <= MAX_BODY - out.len()) else { return Chunks::Bad };
        let Some(chunk) = b.get(at..at + n) else { return Chunks::More };
        out.extend_from_slice(chunk);
        match b.get(at + n..at + n + 2) {
            Some(b"\r\n") => b = &b[at + n + 2..],
            Some(_) => return Chunks::Bad,
            None => return Chunks::More,
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
