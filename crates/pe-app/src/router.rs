//! Asking this home's router to open the game's port, so that friends can reach this player without anyone setting up the
//! router (the user, 2026-12-22: "Yes, on by default"; app.md 4.3, "Asking the router"; transport.md 6.13). How it is
//! asked, and why nothing the router says is trusted, is [`wire`].
//!
//! - **What:** the machine's one UDP port, to this PC, and nothing else, while the run holds that port
//!   ([`Presence::held`]). A second copy of the game asks for nothing.
//! - **How long:** two hours at a time, asked for again at half of it; closed when the game quits, when either switch goes
//!   off, and when the PC gets another address. After a crash it ends by itself. A router that only makes lasting openings
//!   keeps it, so it is noted in [`FILE`] before it is asked for, and closed at the next start, unless that opens it
//!   again. The note goes only once the router says that the opening is gone.
//! - **What for:** sessions list the router's outside address among this machine's ([`outside`]), so a friend's game can
//!   try it. Nobody can say from in here that it works: only someone who gets in proves it.
//! - **Local stays local:** some routers put their own address on what they let in, which would make a stranger look like
//!   someone at home. So what comes from the router's address counts as the Internet for the whole run
//!   (`pe_net_crypto::status::set_routers`), whatever was asked: an opening can stand without this game knowing, by hand,
//!   after a crash, or when the router's answer was lost.
//! - **Two switches:** [`ASK`], and "Let other players find me", without which this asks for nothing.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use pe_net_crypto::status::{MAX_ROUTERS, set_routers};

use crate::address::Presence;
use crate::settings::{SettingValue, Settings};

pub mod wire;

use wire::{Ask, Limit, Mine, No, Opening, Ports};

/// The setting "Ask my router to open the port".
pub const ASK: &str = "net.ask_router";
/// The openings a router won't end by itself, in the data folder.
pub const FILE: &str = "router.txt";
/// The most of them noted: one PC is behind few routers.
const MOST_NOTES: usize = 16;
/// How often the switches and the port are looked at, and this PC's way out.
const TICK: Duration = Duration::from_millis(500);
const LOOK: Duration = Duration::from_secs(30);
/// How long one question may take in all, and closing when the game quits.
const T_OPEN: Duration = Duration::from_secs(30);
const T_CLOSE: Duration = Duration::from_secs(2);
/// After a refusal, or no answer, it is asked again.
const AGAIN: Duration = Duration::from_secs(15 * 60);
/// An opening is asked for again at the soonest after this, however short the router made it, and one without an end this
/// often, since a router that restarted has forgotten it.
const RENEW_LEAST: Duration = Duration::from_secs(60);
const RENEW_LASTING: Duration = Duration::from_secs(3600);

/// How it stands, for the settings page and the console.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum State {
    /// A switch is off, or the game has no port of its own.
    #[default]
    Off,
    /// There is no router between this PC and the Internet that can be asked: none was found, or this PC has an address
    /// of its own there.
    NoRouter,
    Asking,
    /// The router says the port is open: where players get in, if it said, and whether this game opened it.
    Open {
        at: Option<SocketAddrV4>,
        ours: bool,
    },
    /// It is open, but the router's own outside address is one behind another router, or the provider's.
    Behind {
        router: Ipv4Addr,
    },
    /// The router said no.
    Refused(String),
    /// The router doesn't take such requests, or has them turned off.
    Silent,
}

impl State {
    /// The one line a player reads.
    pub fn line(&self) -> String {
        match self {
            State::Off => "Off".into(),
            State::NoRouter => "No router found that could be asked".into(),
            State::Asking => "Asking your router…".into(),
            State::Open { at: Some(at), .. } => format!("Your router says it opened the port. Your address: {at}"),
            State::Open { at: None, .. } => "Your router says it opened the port".into(),
            State::Behind { .. } => {
                "Your router opened the port, but another one stands between it and the Internet, so friends may still not \
                 reach you"
                    .into()
            }
            State::Refused(_) => "Your router refused to open the port".into(),
            State::Silent => "Your router doesn't take such requests, or has them turned off (UPnP)".into(),
        }
    }

    /// The same for the console, whose log is shared: without the address, and with the router's own reason.
    fn logged(&self) -> String {
        match self {
            State::Open { ours: true, .. } => "it says it opened the port".into(),
            State::Open { ours: false, .. } => "the port is open already, set up by hand".into(),
            State::Refused(why) => format!("it refused to open the port ({why})"),
            s => s.line(),
        }
    }
}

/// What the thread and its owner share.
#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    state: Mutex<State>,
    /// The port asked for, and where players outside get to it.
    at: Mutex<Option<(u16, SocketAddrV4)>>,
}

impl Shared {
    fn set(&self, state: State, at: Option<(u16, SocketAddrV4)>) {
        *self.at.lock().unwrap_or_else(|e| e.into_inner()) = at;
        let was = std::mem::replace(&mut *self.state.lock().unwrap_or_else(|e| e.into_inner()), state.clone());
        if was != state && state != State::Asking {
            crate::out!("router: {}", state.logged());
        }
    }
}

/// This run's asking, on a thread of its own until [`Router::stop`].
pub struct Router {
    shared: Arc<Shared>,
    /// Closed as the thread ends.
    ended: Mutex<Option<Receiver<()>>>,
}

static INSTALLED: OnceLock<Router> = OnceLock::new();

/// The run's, once [`install`]ed.
pub fn installed() -> Option<&'static Router> {
    INSTALLED.get()
}

/// Starts asking for the run (main, once). `data`: the data folder; `seed`: the identity's.
pub fn install(seed: &[u8; 32], presence: Arc<Presence>, settings: Settings, data: &Path) -> std::io::Result<()> {
    let r = Router::start(nonce(seed), presence, settings, data.join(FILE), Box::new(way_out), Ports::default())?;
    let _ = INSTALLED.set(r);
    Ok(())
}

/// Where players outside get to this machine's `port`, by the run's router.
pub fn outside(port: u16) -> Option<SocketAddr> {
    installed()?.outside(port)
}

/// PCP's nonce: the same in every run, so that a run after a crash may take its opening over, and known to nobody else at
/// home, so that nobody else may.
fn nonce(seed: &[u8; 32]) -> [u8; 12] {
    let h = blake3::derive_key("Primordial Engine 2026-12-22 the router's PCP nonce", seed);
    std::array::from_fn(|i| h[i])
}

/// How the thread finds this PC's way out: the router, and this PC's address towards it.
type WayOut = Box<dyn Fn() -> Option<(Ipv4Addr, Ipv4Addr)> + Send>;

impl Router {
    fn start(
        nonce: [u8; 12],
        presence: Arc<Presence>,
        settings: Settings,
        file: PathBuf,
        way: WayOut,
        at: Ports,
    ) -> std::io::Result<Router> {
        let shared = Arc::new(Shared::default());
        let theirs = shared.clone();
        let (over, ended) = channel();
        // Before the first session can let anyone in.
        let (out, mut routers) = (way(), Vec::new());
        mark(&mut routers, out);
        std::thread::Builder::new().name("pe-router".into()).spawn(move || {
            let notes = Notes::read(file);
            let run = Run { nonce, at, way, notes, shared: theirs, open: None, routers, tidied: None, _over: over };
            run.run(out, &presence, &settings);
        })?;
        Ok(Router { shared, ended: Mutex::new(Some(ended)) })
    }

    pub fn state(&self) -> State {
        self.shared.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn outside(&self, port: u16) -> Option<SocketAddr> {
        let at = *self.shared.at.lock().unwrap_or_else(|e| e.into_inner());
        at.filter(|(inside, _)| *inside == port).map(|(_, at)| at.into())
    }

    /// Close the opening and end: waits a little for the router, no longer (quit).
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(e) = self.ended.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _: Result<(), RecvTimeoutError> = e.recv_timeout(T_CLOSE + Duration::from_secs(1));
        }
    }
}

impl Drop for Router {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The opening there is now.
struct Open {
    ask: Ask,
    opening: Opening,
    /// It is over then, unless it was asked for again.
    ends: Instant,
}

/// What comes from `way`'s router counts as the Internet from now on, as from every one before it in this run: an opening
/// there may still stand.
fn mark(routers: &mut Vec<Ipv4Addr>, way: Option<(Ipv4Addr, Ipv4Addr)>) {
    let Some((router, _)) = way.filter(|(r, _)| routers.last() != Some(r)) else { return };
    routers.retain(|r| *r != router);
    routers.push(router);
    if routers.len() > MAX_ROUTERS {
        routers.remove(0);
    }
    set_routers(routers);
}

/// The thread.
struct Run {
    nonce: [u8; 12],
    at: Ports,
    way: WayOut,
    notes: Notes,
    shared: Arc<Shared>,
    open: Option<Open>,
    /// The routers this PC was behind in this run, the last one last ([`mark`]).
    routers: Vec<Ipv4Addr>,
    /// When the openings left behind were last asked to be closed.
    tidied: Option<Instant>,
    /// Dropped with the rest once the thread is through.
    _over: Sender<()>,
}

impl Run {
    fn run(mut self, mut way: Option<(Ipv4Addr, Ipv4Addr)>, presence: &Presence, settings: &Settings) {
        let mut looked = Instant::now();
        let (mut last, mut next) = (None, Instant::now());
        while !self.shared.stop.load(Ordering::Acquire) {
            let on = [ASK, crate::standing::FIND_ME].iter().all(|k| settings.get_bool(k).unwrap_or(true));
            let bound = if on { presence.held().and_then(|m| m.local_addr().ok()) } else { None };
            if looked.elapsed() >= LOOK {
                (way, looked) = ((self.way)(), Instant::now());
                mark(&mut self.routers, way);
            }
            // A socket on one address only is let in to if that is the one towards the router.
            let ask = match (bound, way) {
                (Some(SocketAddr::V4(b)), Some((router, here))) if b.ip().is_unspecified() || *b.ip() == here => {
                    Some(Ask { router, here, port: b.port(), nonce: self.nonce, at: self.at })
                }
                _ => None,
            };
            if ask != last {
                self.close(way);
                (last, next, self.tidied) = (ask, Instant::now(), None);
            }
            match ask {
                Some(ask) if Instant::now() >= next => {
                    next = Instant::now() + self.ask(ask);
                    self.tidy(way);
                }
                Some(_) => {}
                None => self.shared.set(if bound.is_some() { State::NoRouter } else { State::Off }, None),
            }
            if !on {
                self.tidy(way);
            }
            let until = Instant::now() + TICK;
            while Instant::now() < until && !self.shared.stop.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        self.close(way);
    }

    /// Ask for the opening, or for the one there is again: when to ask next.
    fn ask(&mut self, ask: Ask) -> Duration {
        if self.open.is_none() {
            self.shared.set(State::Asking, None);
        }
        let limit = Limit { until: Instant::now() + T_OPEN, stop: Some(&self.shared.stop) };
        let left = |port: u16, name: Option<String>| Left { router: ask.router, client: ask.here, port, name };
        let last = self.open.as_ref().map(|o| &o.opening);
        let name = last.map_or_else(|| self.notes.name(left(ask.port, None).place()), |o| o.name.clone());
        // Noted before the router is asked: its answer may never come, or this run may end first.
        let notes = &mut self.notes;
        let mut lasting = |port: u16, asked: bool| match asked {
            true => notes.put(left(port, name.clone())),
            false => notes.gone(left(port, None).place()),
        };
        match wire::open(&ask, last, Mine { name: name.as_deref(), lasting: &mut lasting }, limit) {
            Ok(o) => {
                if o.ours && o.lasts.is_none() {
                    self.notes.put(left(o.outside_port, o.name.clone()));
                }
                let at = o.outside.filter(|ip| ordinary(*ip)).map(|ip| SocketAddrV4::new(ip, o.outside_port));
                match o.outside.filter(|ip| *ip != ask.router && behind(*ip)) {
                    Some(router) => self.shared.set(State::Behind { router }, None),
                    None => self.shared.set(State::Open { at, ours: o.ours }, at.map(|at| (ask.port, at))),
                }
                let again = o.lasts.map_or(RENEW_LASTING, |l| (l / 2).max(RENEW_LEAST));
                let ends = Instant::now() + o.lasts.unwrap_or(2 * RENEW_LASTING);
                self.open = Some(Open { ask, opening: o, ends });
                again
            }
            // It stands until its time is over: the router may only be starting again.
            Err(_) if self.open.as_ref().is_some_and(|o| Instant::now() < o.ends) => RENEW_LEAST,
            Err(no) => {
                self.forget();
                let state = match no {
                    No::Silent => State::Silent,
                    No::Refused(why) => State::Refused(why),
                };
                self.shared.set(state, None);
                AGAIN
            }
        }
    }

    /// Close what is open. On another network by now, there is nobody to ask: it ends by itself, or at that router's next
    /// start ([`Left`]).
    fn close(&mut self, way: Option<(Ipv4Addr, Ipv4Addr)>) {
        let Some(o) = self.open.take() else { return };
        if way.is_some_and(|(router, _)| router == o.ask.router) {
            let gone = wire::close(&o.ask, &o.opening, Limit { until: Instant::now() + T_CLOSE, stop: None });
            if gone && o.opening.ours {
                self.notes.gone((o.ask.router, o.ask.here, o.opening.outside_port));
            }
        }
        self.forget();
    }

    /// Nothing is known to be open. The router's address goes on counting as the Internet: something may be all the same.
    fn forget(&mut self) {
        self.open = None;
        self.shared.set(State::Off, None);
    }

    /// Close what was left open at this router, by an earlier run or for want of an answer: not the opening there is now,
    /// which may stand at the very place a note is of, whether it has an end or not.
    /// What the router doesn't say is gone stays noted and is tried again; so does what is at another router, for when
    /// this PC is there again.
    fn tidy(&mut self, way: Option<(Ipv4Addr, Ipv4Addr)>) {
        let Some((router, here)) = way.filter(|_| self.tidied.is_none_or(|t| t.elapsed() >= AGAIN)) else { return };
        let now = self.open.as_ref().map(|o| (o.ask.router, o.ask.here, o.opening.outside_port));
        let left = |l: &&Left| l.router == router && Some(l.place()) != now;
        let left: Vec<Left> = self.notes.list.iter().filter(left).cloned().collect();
        for l in left {
            self.tidied = Some(Instant::now());
            let ask = Ask { router, here, port: l.port, nonce: self.nonce, at: self.at };
            let limit = Limit { until: Instant::now() + T_OPEN, stop: Some(&self.shared.stop) };
            if wire::close_left(&ask, l.port, l.client, l.name.as_deref(), limit) {
                self.notes.gone(l.place());
            }
        }
    }
}

/// Whether a router whose outside address is `ip` has another one before the Internet, at home or at the provider.
fn behind(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_private() || ip.is_link_local() || (o[0] == 100 && (o[1] & 0xc0) == 64)
}

/// Whether `ip` can be one machine's on the Internet. What a router says goes to other players, whose games send there: not
/// to a whole network, or to nowhere.
fn ordinary(ip: Ipv4Addr) -> bool {
    let first = ip.octets()[0];
    !behind(ip) && !ip.is_loopback() && first != 0 && first < 224
}

/// Which opening a note is of: the router, this PC's address then, and the outside port.
type PlaceOf = (Ipv4Addr, Ipv4Addr, u16);

/// A lasting opening, as [`FILE`] notes it, with the name the router has it under, if it said.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Left {
    router: Ipv4Addr,
    client: Ipv4Addr,
    port: u16,
    name: Option<String>,
}

impl Left {
    fn place(&self) -> PlaceOf {
        (self.router, self.client, self.port)
    }

    fn of(line: &str) -> Option<Left> {
        let mut words = line.splitn(4, ' ');
        let (router, client) = (words.next()?.parse().ok()?, words.next()?.parse().ok()?);
        Some(Left { router, client, port: words.next()?.parse().ok()?, name: words.next().map(String::from) })
    }
}

/// The lasting openings this game has made, or may have, and that no router has said are gone: in memory and in [`FILE`].
struct Notes {
    file: PathBuf,
    /// The oldest first.
    list: Vec<Left>,
}

impl Notes {
    fn read(file: PathBuf) -> Notes {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let list = text.lines().filter_map(Left::of).take(MOST_NOTES).collect();
        Notes { file, list }
    }

    /// The name the router has this one under, if it is noted.
    fn name(&self, place: PlaceOf) -> Option<String> {
        self.list.iter().find(|l| l.place() == place)?.name.clone()
    }

    /// `l` is asked for, or open; a name known before stays.
    fn put(&mut self, mut l: Left) {
        let known = self.name(l.place());
        l.name = l.name.filter(|n| !n.contains(char::is_control)).or(known);
        if self.list.contains(&l) {
            return;
        }
        self.list.retain(|x| x.place() != l.place());
        self.list.push(l);
        if self.list.len() > MOST_NOTES {
            self.list.remove(0);
        }
        self.write();
    }

    /// The router says that there is no such opening.
    fn gone(&mut self, place: PlaceOf) {
        let was = self.list.len();
        self.list.retain(|l| l.place() != place);
        if self.list.len() != was {
            self.write();
        }
    }

    fn write(&self) {
        if self.list.is_empty() {
            let _ = std::fs::remove_file(&self.file);
            return;
        }
        let mut text =
            "# Openings this game made in a router and closes when it quits, or at its next start.\n".to_string();
        for l in &self.list {
            let name = l.name.as_ref().map(|n| format!(" {n}")).unwrap_or_default();
            text += &format!("{} {} {}{name}\n", l.router, l.client, l.port);
        }
        let tmp = self.file.with_extension("tmp");
        if let Err(e) = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &self.file)) {
            crate::err!("router: couldn't note its opening, which a crash would leave there: {e}");
        }
    }
}

/// This PC's way to the Internet, if it leads through a router with an address of its own network: the router's address, and
/// this PC's own towards it. `None` on a public address, and where the system doesn't say. A VPN that takes everything
/// counts if its far end has such an address, and so does a hotel's or an office's network: from here they look like a home.
fn way_out() -> Option<(Ipv4Addr, Ipv4Addr)> {
    let router = next_hop().filter(Ipv4Addr::is_private)?;
    // `connect` only asks the system for the route: nothing is sent.
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect((router, 9)).ok()?;
    match s.local_addr().ok()? {
        SocketAddr::V4(a) if a.ip().is_private() => Some((router, *a.ip())),
        _ => None,
    }
}

#[cfg(windows)]
fn next_hop() -> Option<Ipv4Addr> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetBestRoute, MIB_IPFORWARDROW};
    let mut row = MIB_IPFORWARDROW::default();
    // Any public address: it is only looked up. Both addresses are in network order, as they lie in memory.
    let anywhere = u32::from_ne_bytes([1, 1, 1, 1]);
    // SAFETY: `row` is a valid place for the answer, which is read only if the call says it wrote one.
    let ok = unsafe { GetBestRoute(anywhere, 0, &mut row) } == 0;
    ok.then(|| Ipv4Addr::from(row.dwForwardNextHop.to_ne_bytes()))
}

#[cfg(target_os = "linux")]
fn next_hop() -> Option<Ipv4Addr> {
    default_route(&std::fs::read_to_string("/proc/net/route").ok()?)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn next_hop() -> Option<Ipv4Addr> {
    None
}

/// The gateway of the default route with the smallest metric in Linux's table: interface, destination, gateway, flags,
/// three figures of no interest up to the metric; addresses as they lie in memory, in hex.
#[cfg(any(test, target_os = "linux"))]
fn default_route(table: &str) -> Option<Ipv4Addr> {
    let hex = |s: &str| u32::from_str_radix(s, 16).ok();
    let rows = table.lines().skip(1).filter_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        let (to, gateway, flags) = (hex(f.get(1)?)?, hex(f.get(2)?)?, hex(f.get(3)?)?);
        // Up, and through a gateway.
        let through = to == 0 && hex(f.get(7)?)? == 0 && flags & 3 == 3;
        through.then_some((f.get(6)?.parse::<u32>().ok()?, Ipv4Addr::from(gateway.to_ne_bytes())))
    });
    rows.min_by_key(|(metric, _)| *metric).map(|(_, gateway)| gateway)
}

/// The console's `router`, and `router on|off` for "Ask my router to open the port".
pub fn on_command(args: &str, settings: &Settings) -> Result<String, String> {
    match args {
        "" => {
            let on = if settings.get_bool(ASK).unwrap_or(true) { "on" } else { "off" };
            let state = installed().map_or(State::Off, Router::state);
            Ok(format!("router: {} (asking it to open the port: {on})", state.logged()))
        }
        "on" | "off" => {
            settings.set(ASK, SettingValue::Bool(args == "on")).map_err(|e| e.to_string())?;
            Ok(if args == "on" { "router: asked to open the port" } else { "router: the port is closed again" }.into())
        }
        _ => Err("say `router`, `router on` or `router off`".into()),
    }
}

#[cfg(test)]
mod tests;
