//! A pretend router, and what happens with honest, refusing and hostile answers.

use super::*;
use std::collections::BTreeMap;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

/// Its address: this machine's too, but not the one the tests of sessions use, since the router's own counts as the
/// Internet while an opening stands.
pub const ROUTER: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 77);
pub const HERE: Ipv4Addr = Ipv4Addr::LOCALHOST;
/// Where it says it is on its other side.
pub const OUTSIDE: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 9);

/// One entry of its list: the PC, its port, the name, and for how long (s).
pub type Line = (Ipv4Addr, u16, String, u32);

/// How it behaves, and what it has open.
#[derive(Default)]
pub struct Table {
    pub list: BTreeMap<u16, Line>,
    pub pcp: bool,
    pub pmp: bool,
    pub upnp: bool,
    /// It makes no openings that end (UPnP's error 725).
    pub lasting_only: bool,
    /// Its outside address is behind another router.
    pub behind: bool,
    /// It lists every entry under this name, whatever name it was given.
    pub renames: Option<&'static str>,
    /// Its entries are switched off.
    pub off: bool,
    /// Its answer to who has a port: this error, or none at all.
    pub lookup: Option<Result<u16, ()>>,
    /// It opens what it is asked for without a word, and doesn't hear a request to close.
    pub mute: bool,
    /// It says its openings last as long as can be said.
    pub forever: bool,
    /// What it answers a search with, in place of its own description's address.
    pub location: Option<String>,
    /// What its description says the control address is.
    pub control: Option<String>,
    /// It answers a web request with this, piece by piece, forever if the function never ends.
    pub web: Option<fn(&mut TcpStream, &AtomicBool)>,
    /// Each opening, renewal and closing it was asked for.
    pub asked: Vec<String>,
    pub nonce: Option<[u8; 12]>,
}

impl Table {
    fn outside(&self) -> Ipv4Addr {
        if self.behind { Ipv4Addr::new(192, 168, 100, 2) } else { OUTSIDE }
    }

    /// Its own small protocols' mapping: the port given, or the next free one.
    fn map(&mut self, inside: u16, want: u16, lasts: u32) -> u16 {
        self.asked.push(format!("map {lasts}"));
        if lasts == 0 {
            self.list.retain(|_, l| (l.0, l.1) != (HERE, inside));
            return 0;
        }
        let mut port = want.max(1);
        while self.list.get(&port).is_some_and(|l| (l.0, l.1) != (HERE, inside)) {
            port += 1;
        }
        self.list.insert(port, (HERE, inside, String::new(), lasts));
        port
    }
}

pub struct Fake {
    pub at: Ports,
    pub web: u16,
    pub table: Arc<Mutex<Table>>,
    stop: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.threads.drain(..).for_each(|t| drop(t.join()));
    }
}

impl Fake {
    pub fn new(table: Table) -> Fake {
        let (table, stop) = (Arc::new(Mutex::new(table)), Arc::new(AtomicBool::new(false)));
        let udp = || {
            let s = UdpSocket::bind((ROUTER, 0)).unwrap();
            s.set_nonblocking(true).unwrap();
            s
        };
        let (small, ssdp, web) = (udp(), udp(), TcpListener::bind((ROUTER, 0)).unwrap());
        let at = Ports { pcp: small.local_addr().unwrap().port(), ssdp: ssdp.local_addr().unwrap().port() };
        let port = web.local_addr().unwrap().port();
        web.set_nonblocking(true).unwrap();
        let mut threads = Vec::new();
        let (t, e) = (table.clone(), stop.clone());
        let soon = || std::thread::sleep(Duration::from_millis(5));
        threads.push(std::thread::spawn(move || {
            let mut b = [0; 1_500];
            while !e.load(Ordering::Acquire) {
                let Ok((n, from)) = small.recv_from(&mut b) else {
                    soon();
                    continue;
                };
                for a in small_answers(&mut t.lock().unwrap(), &b[..n]) {
                    let _ = small.send_to(&a, from);
                }
            }
        }));
        let (t, e) = (table.clone(), stop.clone());
        threads.push(std::thread::spawn(move || {
            let mut b = [0; 1_500];
            while !e.load(Ordering::Acquire) {
                let Ok((_, from)) = ssdp.recv_from(&mut b) else {
                    soon();
                    continue;
                };
                let t = t.lock().unwrap();
                if t.upnp {
                    let l = t.location.clone().unwrap_or_else(|| format!("http://{ROUTER}:{port}/desc/root.xml"));
                    let _ = ssdp.send_to(format!("HTTP/1.1 200 OK\r\nST: x\r\nLocation: {l}\r\n\r\n").as_bytes(), from);
                }
            }
        }));
        let (t, e) = (table.clone(), stop.clone());
        threads.push(std::thread::spawn(move || {
            while !e.load(Ordering::Acquire) {
                match web.accept() {
                    Ok((s, _)) => {
                        s.set_nonblocking(false).unwrap();
                        web_answer(&t, s, &e);
                    }
                    Err(_) => soon(),
                }
            }
        }));
        Fake { at, web: port, table, stop, threads }
    }

    pub fn ask(&self) -> Ask {
        Ask { router: ROUTER, here: HERE, port: 24_642, nonce: [7; 12], at: self.at }
    }

    pub fn open_ports(&self) -> Vec<u16> {
        self.table.lock().unwrap().list.keys().copied().collect()
    }
}

/// Its answers to a PCP or NAT-PMP packet. Before PCP's own goes one with another nonce, which is not for this game.
fn small_answers(t: &mut Table, b: &[u8]) -> Vec<Vec<u8>> {
    let o = t.outside().octets();
    match b.first() {
        Some(2) if t.pcp && b.len() == 60 => {
            let lasts = u32::from_be_bytes(b[4..8].try_into().unwrap());
            if t.mute && lasts == 0 {
                return vec![];
            }
            let mut a = b.to_vec();
            (a[1], a[3]) = (0x81, 0);
            let nonce: [u8; 12] = b[24..36].try_into().unwrap();
            if *t.nonce.get_or_insert(nonce) != nonce {
                a[3] = 2;
                return vec![a];
            }
            let port = t.map(be16(b, 40), be16(b, 42), lasts);
            if t.forever && lasts > 0 {
                a[4..8].copy_from_slice(&u32::MAX.to_be_bytes());
            }
            a[42..44].copy_from_slice(&port.to_be_bytes());
            a[44..60].copy_from_slice(&Ipv4Addr::from(o).to_ipv6_mapped().octets());
            let mut other = a.clone();
            other[24] ^= 1;
            other[42..44].copy_from_slice(&9u16.to_be_bytes());
            vec![vec![], vec![2], other, a]
        }
        Some(2) if t.pmp => vec![vec![0, 130, 0, 1, 0, 0, 0, 1]],
        Some(0) if t.pmp && b.len() == 2 => vec![vec![0, 128, 0, 0, 0, 0, 0, 1, o[0], o[1], o[2], o[3]]],
        Some(0) if t.pmp && b.len() == 12 => {
            let lasts = u32::from_be_bytes(b[8..12].try_into().unwrap());
            let port = t.map(be16(b, 4), be16(b, 6), lasts).to_be_bytes();
            let mut a = vec![0, 129, 0, 0, 0, 0, 0, 1, b[4], b[5], port[0], port[1]];
            a.extend_from_slice(&lasts.to_be_bytes());
            vec![a]
        }
        _ => vec![],
    }
}

/// Its web side: the description, and the service. Its reads have no limit: whoever asked goes away in their own time.
fn web_answer(t: &Mutex<Table>, mut s: TcpStream, stop: &AtomicBool) {
    let (mut got, mut b) = (Vec::new(), [0; 4_096]);
    let text = loop {
        let Ok(n) = s.read(&mut b) else { return };
        got.extend_from_slice(&b[..n]);
        let text = String::from_utf8_lossy(&got).into_owned();
        let whole = if text.starts_with("GET") { text.ends_with("\r\n\r\n") } else { text.contains("</s:Envelope>") };
        if whole {
            break text;
        }
        if n == 0 {
            return;
        }
    };
    let web = t.lock().unwrap().web;
    if let Some(f) = web {
        return f(&mut s, stop);
    }
    if text.contains("#GetSpecificPortMappingEntry\"") && t.lock().unwrap().lookup == Some(Err(())) {
        // Until whoever asked goes away.
        while matches!(s.read(&mut b), Ok(1..)) {}
        return;
    }
    let mut t = t.lock().unwrap();
    let (status, body) = if text.starts_with("GET /desc/root.xml ") {
        let control = t.control.clone().unwrap_or_else(|| "ctl?a=1&amp;b=2".into());
        let service = |kind: &str| {
            format!("<service><serviceType>{kind}</serviceType><controlURL>{control}</controlURL></service>")
        };
        let other = service("urn:schemas-upnp-org:service:Layer3Forwarding:1");
        (200, format!("<root><serviceList>{other}{}</serviceList></root>", service(SERVICES[0])))
    } else if text.starts_with("POST /desc/ctl?a=1&b=2 ") {
        service(&mut t, &text)
    } else {
        (404, String::new())
    };
    if t.mute && (text.contains("#AddPortMapping\"") || text.contains("#DeletePortMapping\"")) && status == 200 {
        return;
    }
    // In chunks, as some routers send.
    let (a, z) = body.split_at(body.len() / 2);
    let chunk = |c: &str| if c.is_empty() { String::new() } else { format!("{:x}\r\n{c}\r\n", c.len()) };
    let _ = write!(s, "HTTP/1.1 {status} X\r\nTransfer-Encoding: chunked\r\n\r\n{}{}0\r\n\r\n", chunk(a), chunk(z));
}

fn service(t: &mut Table, text: &str) -> (u16, String) {
    let arg = |n: &str| value(text, n).unwrap_or_default().to_string();
    let fault = |c: u16| (500, format!("<s:Fault><UPnPError><errorCode>{c}</errorCode></UPnPError></s:Fault>"));
    let outside = arg("NewExternalPort").parse().unwrap_or(0);
    if text.contains("#GetExternalIPAddress\"") {
        return (200, format!("<NewExternalIPAddress>{}</NewExternalIPAddress>", t.outside()));
    }
    if text.contains("#GetSpecificPortMappingEntry\"") {
        if let Some(Ok(c)) = t.lookup {
            return fault(c);
        }
        return match t.list.get(&outside) {
            Some((client, port, name, lasts)) => (
                200,
                format!(
                    "<NewInternalPort>{port}</NewInternalPort><NewInternalClient>{client}</NewInternalClient>\
                     <NewEnabled>{}</NewEnabled><NewPortMappingDescription>{}</NewPortMappingDescription>\
                     <NewLeaseDuration>{lasts}</NewLeaseDuration>",
                    u8::from(!t.off),
                    t.renames.unwrap_or(name)
                ),
            ),
            None => fault(714),
        };
    }
    if text.contains("#DeletePortMapping\"") {
        if t.mute {
            return (200, String::new());
        }
        t.asked.push(format!("delete {outside}"));
        return if t.list.remove(&outside).is_some() { (200, String::new()) } else { fault(714) };
    }
    let lasts: u32 = arg("NewLeaseDuration").parse().unwrap();
    t.asked.push(format!("add {outside} {lasts}"));
    if t.lasting_only && lasts != 0 {
        return fault(ONLY_LASTING);
    }
    let line = (
        arg("NewInternalClient").parse().unwrap(),
        arg("NewInternalPort").parse().unwrap(),
        arg("NewPortMappingDescription"),
        lasts,
    );
    // It doesn't mind taking it from another device: asking first is this game's to do.
    t.list.insert(outside, line);
    (200, String::new())
}

fn soon(s: u64) -> Limit<'static> {
    Limit { until: Instant::now() + Duration::from_secs(s), stop: None }
}

/// [`super::open`] with nothing noted.
fn open(ask: &Ask, last: Option<&Opening>, limit: Limit) -> Result<Opening, No> {
    super::open(ask, last, Mine { name: last.and_then(|o| o.name.as_deref()), lasting: &mut |_, _| {} }, limit)
}

/// PCP, and NAT-PMP where the router says it knows no other: open, ask again for the same one, close. An answer meant for
/// another request, or too short to be one, is passed over.
#[test]
fn a_router_opens_the_port_by_its_small_protocols() {
    for (pcp, how) in [(true, "PCP"), (false, "NAT-PMP")] {
        let r = Fake::new(Table { pcp, pmp: !pcp, ..Table::default() });
        let ask = r.ask();
        let o = open(&ask, None, soon(20)).expect(how);
        assert_eq!((o.how(), o.outside_port, o.outside), (how, 24_642, Some(OUTSIDE)));
        assert_eq!((o.lasts, o.ours), (Some(LEASE), true));
        assert_eq!(open(&ask, Some(&o), soon(20)).as_ref(), Ok(&o), "renewed");
        assert_eq!(r.open_ports(), [24_642]);
        assert!(close(&ask, &o, soon(5)));
        assert!(r.open_ports().is_empty(), "{how}: closed");
    }
    let r = Fake::new(Table { pcp: true, forever: true, ..Table::default() });
    let o = open(&r.ask(), None, soon(20)).expect("open");
    assert_eq!(o.lasts, Some(LEASE), "asked for again all the same: a router that starts again has forgotten it");
    r.table.lock().unwrap().mute = true;
    assert!(!close(&r.ask(), &o, soon(5)), "nobody said that it is closed");
}

/// What a router doesn't say is free isn't asked for: another device may have it, and some routers would hand it over
/// without a word. Red before: no answer, or any error, counted as free.
#[test]
fn a_port_the_router_says_nothing_about_is_left_alone() {
    let other = (Ipv4Addr::new(127, 0, 0, 5), 24_642, "a console".to_string(), 0);
    for lookup in [Ok(501), Err(())] {
        let list = [(24_642, other.clone())].into();
        let r = Fake::new(Table { upnp: true, lookup: Some(lookup), list, ..Table::default() });
        assert!(open(&r.ask(), None, soon(20)).is_err(), "{lookup:?}");
        let t = r.table.lock().unwrap();
        assert!(t.asked.is_empty() && t.list == [(24_642, other.clone())].into(), "{lookup:?}: {:?}", t.asked);
    }
}

/// A router that lists this game's opening under another name: it is this game's all the same, asked for again and closed,
/// also by a later run that has the name noted. Without the name it is nobody's to close.
#[test]
fn an_opening_under_another_name_is_still_this_game_s() {
    let r = Fake::new(Table { upnp: true, renames: Some("UDP rule 1"), ..Table::default() });
    let ask = r.ask();
    let o = open(&ask, None, soon(20)).expect("open");
    assert_eq!((o.ours, o.name.as_deref()), (true, Some("UDP rule 1")));
    assert_eq!(open(&ask, Some(&o), soon(20)).as_ref(), Ok(&o), "renewed");
    assert!(!close_left(&ask, 24_642, HERE, None, soon(5)) && r.open_ports() == [24_642]);
    assert!(close(&ask, &o, soon(5)) && r.open_ports().is_empty());
    let o = open(&ask, None, soon(20)).expect("open");
    assert!(close_left(&ask, 24_642, HERE, o.name.as_deref(), soon(5)) && r.open_ports().is_empty());
}

/// UPnP: another device's port is left to it and the next one asked for; what a player set up by hand is used and never
/// closed; one that lasts is asked for only where there is no other; and only this game's own entry is taken off.
#[test]
fn a_router_opens_the_port_by_upnp_and_nobody_else_loses_theirs() {
    let other = (Ipv4Addr::new(127, 0, 0, 5), 24_642, "a console".to_string(), 0);
    let r = Fake::new(Table { upnp: true, list: [(24_642, other.clone())].into(), ..Table::default() });
    let ask = r.ask();
    let o = open(&ask, None, soon(20)).expect("open");
    assert_eq!((o.how(), o.outside_port, o.outside, o.lasts), ("UPnP", 24_643, Some(OUTSIDE), Some(LEASE)));
    assert_eq!(open(&ask, Some(&o), soon(20)).as_ref(), Ok(&o), "renewed at the same port");
    close(&ask, &o, soon(5));
    assert_eq!(r.table.lock().unwrap().list, [(24_642, other.clone())].into(), "theirs stays");

    let by_hand = (HERE, 24_642, "my game".to_string(), 0);
    let r = Fake::new(Table { upnp: true, list: [(24_642, by_hand.clone())].into(), ..Table::default() });
    let ask = r.ask();
    let o = open(&ask, None, soon(20)).expect("open");
    assert_eq!((o.outside_port, o.ours), (24_642, false));
    close(&ask, &o, soon(5));
    close_left(&ask, 24_642, HERE, None, soon(5));
    assert_eq!(r.table.lock().unwrap().list, [(24_642, by_hand.clone())].into());
    // One that is switched off lets nobody in, and stays as it is.
    let r = Fake::new(Table { upnp: true, off: true, list: [(24_642, by_hand.clone())].into(), ..Table::default() });
    let o = open(&r.ask(), None, soon(20)).expect("open");
    assert_eq!((o.outside_port, o.ours), (24_643, true));
    assert_eq!(r.table.lock().unwrap().list.get(&24_642), Some(&by_hand));

    let r = Fake::new(Table { upnp: true, lasting_only: true, ..Table::default() });
    let ask = r.ask();
    let o = open(&ask, None, soon(20)).expect("open");
    assert_eq!((o.lasts, o.ours), (None, true));
    assert_eq!(r.table.lock().unwrap().asked, ["add 24642 7200", "add 24642 0"]);
    close_left(&ask, 24_642, Ipv4Addr::new(127, 0, 0, 5), None, soon(5));
    assert_eq!(r.open_ports(), [24_642], "another PC's");
    assert!(close_left(&ask, 24_642, HERE, None, soon(5)));
    assert!(r.open_ports().is_empty());
    assert!(close_left(&ask, 24_642, HERE, None, soon(5)), "the router says that it is gone");
}

/// Nothing at the router's address, and one that hears and says nothing.
#[test]
fn a_router_that_says_nothing_is_silent_and_a_quit_isn_t_kept_waiting() {
    let r = Fake::new(Table::default());
    let ask = r.ask();
    assert_eq!(open(&ask, None, soon(20)), Err(No::Silent));
    let (stop, t0) = (AtomicBool::new(true), Instant::now());
    assert!(open(&ask, None, Limit { until: t0 + Duration::from_secs(20), stop: Some(&stop) }).is_err());
    assert!(t0.elapsed() < Duration::from_secs(1), "{:?}", t0.elapsed());
}

/// Only the router is talked to. A description, or a control address, that names another machine isn't followed, and
/// neither is a redirect to one: that machine hears nothing.
#[test]
fn an_answer_that_points_to_another_machine_is_not_followed() {
    let elsewhere = TcpListener::bind((HERE, 0)).unwrap();
    elsewhere.set_nonblocking(true).unwrap();
    let url = format!("http://{}/desc/root.xml", elsewhere.local_addr().unwrap());
    let there = |t: Table| {
        let r = Fake::new(Table { upnp: true, ..t });
        let got = open(&r.ask(), None, soon(20));
        assert!(got.is_err() && r.open_ports().is_empty(), "{got:?}");
        assert!(elsewhere.accept().is_err(), "nobody came");
    };
    there(Table { location: Some(url.clone()), ..Table::default() });
    there(Table { control: Some(url), ..Table::default() });
    /// Where the redirect points.
    static TO: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    TO.store(elsewhere.local_addr().unwrap().port().into(), Ordering::Release);
    let web = |s: &mut TcpStream, _: &AtomicBool| {
        let to = TO.load(Ordering::Acquire);
        let _ = write!(s, "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{to}/\r\nContent-Length: 0\r\n\r\n");
    };
    there(Table { web: Some(web), ..Table::default() });
}

/// Broken, oversized, endless and slow answers: each question is over in its time, with nothing opened, and no more kept
/// in memory than the limits say.
#[test]
fn a_hostile_answer_ends_in_its_time_and_opens_nothing() {
    type Web = fn(&mut TcpStream, &AtomicBool);
    let cases: [(&str, &str, Web); 6] = [
        ("not the web", "no web answer", |s, _| drop(s.write_all(b"\0\0\0\0garbage\r\n\r\n"))),
        ("cut off", "cut off", |s, _| drop(s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n<root>"))),
        ("a huge length", "too long", |s, _| {
            drop(s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 99999999999\r\n\r\n<root>"))
        }),
        ("a header with no end", "a header too long", |s, stop| {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nX: ");
            while !stop.load(Ordering::Acquire) && s.write_all(&[b'a'; 1_024]).is_ok() {}
        }),
        ("a body with no end", "too long", |s, stop| {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
            while !stop.load(Ordering::Acquire) && s.write_all(b"4\r\nroot\r\n").is_ok() {}
        }),
        ("byte by byte", "too slow", |s, stop| {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\n\r\n");
            while !stop.load(Ordering::Acquire) && s.write_all(b"<").is_ok() {
                std::thread::sleep(Duration::from_millis(100));
            }
        }),
    ];
    for (what, why, web) in cases {
        let r = Fake::new(Table { upnp: true, web: Some(web), ..Table::default() });
        let place = Place { port: r.web, path: "/desc/root.xml".into() };
        let t0 = Instant::now();
        let got = http(&r.ask(), &place, "GET", "", "", soon(60));
        assert!(matches!(&got, Err(No::Refused(w)) if w.contains(why)), "{what}: {got:?}");
        assert!(t0.elapsed() < T_REQUEST + Duration::from_secs(2), "{what}: {:?}", t0.elapsed());
        assert!(r.open_ports().is_empty());
    }
}

/// What is taken from an answer: whole values of a sane length, and places at the router.
#[test]
fn values_and_places_are_read_strictly() {
    let t = "<aB>no</aB><a>1</a><a dt=\"x\"> 2 </a><b>3<c>4</c></b><d>5";
    assert_eq!((value(t, "a"), value(t, "c"), value(t, "b"), value(t, "d")), (Some("1"), Some("4"), None, None));
    assert_eq!(value("<a dt=\"x\"> 2 </a>", "a"), Some("2"));
    assert_eq!(value(&format!("<a>{}</a>", "x".repeat(MAX_VALUE + 1)), "a"), None);
    let router = Ipv4Addr::new(192, 0, 2, 1);
    let base = Place { port: 5_000, path: "/a/b.xml".into() };
    let at = |u: &str| Place::of(u, Some(&base), router).map(|p| (p.port, p.path));
    assert_eq!(at("/ctl"), Some((5_000, "/ctl".into())));
    assert_eq!(at("ctl"), Some((5_000, "/a/ctl".into())));
    assert_eq!(at("HTTP://192.0.2.1/x"), Some((80, "/x".into())));
    assert_eq!(at("http://192.0.2.1:81"), Some((81, "/".into())));
    let bad = ["", "http://192.0.2.2/x", "http://router/x", "https://192.0.2.1/", "http://192.0.2.1:0/", "/a b"];
    for u in bad.into_iter().chain(["/a\r\nX: y", "http://192.0.2.1@evil/x", "http://"]) {
        assert_eq!(at(u), None, "{u:?}");
    }
    assert_eq!(at(&format!("/{}", "a".repeat(MAX_VALUE))), None);
    for (body, whole) in [
        ("4\r\nroot\r\n0\r\n\r\n", true),
        ("4\r\nroot0\r\n\r\n", false),
        ("ffffffffffffffff\r\nroot\r\n0\r\n\r\n", false),
        ("zz\r\n\r\n", false),
    ] {
        assert_eq!(matches!(chunks(body.as_bytes()), Chunks::Whole(b) if b == b"root"), whole, "{body:?}");
    }
}
