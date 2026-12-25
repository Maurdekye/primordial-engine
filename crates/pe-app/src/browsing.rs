//! (Domain browser M2, Q6 slice 3b) Browsing a domain without joining it: the requesting side (app.md 4.4 Browse;
//! design api-eng/q6/design.md 6). The serving side is [`crate::serve`].
//!
//! - **Its own endpoint** (agreed with @api-eng): one pe-net Core per process, as a guest on the machine's one socket
//!   ([`crate::way`]; on one of its own if the run holds none), with this machine's identity, so the owner of a
//!   protected object still gets its copy (the server judges by the TLS key). It
//!   starts at the first Browse and stops once no browse is open, and at quit. Like the status asker (transport.md
//!   6.8), it needs no session: it works from the Built-ins sandbox and across Travel.
//! - **A browse** asks the address's card first: the card must say browsable, carry the key the row pinned (if any)
//!   and name its line. The browse then pins the card's key (fable-reviewer's addition: a typed address is browsed
//!   with the key from its own card) and asks for the list.
//! - **Its tab** (crate::mydomain's `Tab::Browse`) shows the list, refreshed every [`REFRESH`] while it is shown, and
//!   closes with the page or after [`LIFE`].
//! - **Take out** asks for one root's copy; the reply goes to the page's own insert (crate::mydomain), and a refusal
//!   is said in player words ([`refused`]).
//! - One request at a time per browse (pe-net's rule): a take-out asked while a list is under way waits its turn.

use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use pe_net::browse::{Ask, Body, Entry, Refused, Request};
use pe_net::core::{BrowseEvent, Config, Core, Lifecycle};
use pe_net::thread::{Command, HostClock, NetHandle};
use pe_seams::MemberKey;
use pe_world::content::Content;

use crate::way::Way;

/// A shown browse tab's list is asked again this often.
pub const REFRESH: Duration = Duration::from_secs(10);
/// A browse ends this long after it opened (pe-net's `T_LIFE` ends its connection then too).
pub const LIFE: Duration = Duration::from_secs(5 * 60);
/// How long the card may take to answer.
pub const CARD_WAIT: Duration = Duration::from_secs(3);
/// A tab counts as shown for this long after the page last said so.
const SHOWN_FOR: Duration = Duration::from_secs(2);
/// The datagrams the machine's one socket holds for the endpoint.
const QUEUE: usize = 256;
/// The worker's pass.
const TICK: Duration = Duration::from_millis(50);
/// (The Private item) How long the machine-wide ask waits for its answer, the handshake included.
pub const HERE_WAIT: Duration = Duration::from_secs(5);

/// (The Private item) The machine-wide ask's answer: the signed cards, or why there are none.
type HereAnswer = Result<Vec<Vec<u8>>, String>;

/// (The Private item) A machine-wide ask under way (`pe-here/1`).
struct HereAsk {
    id: u32,
    started: Instant,
    open: bool,
    asked: bool,
    reply: Sender<HereAnswer>,
}

/// What a browse tab shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Its card is asked, or its connection opens, or its first list is under way.
    Opening,
    /// The domain's roots, from its latest list.
    Listed(Vec<Entry>),
    /// It ended, and why, in player words.
    Ended(String),
}

/// A browse, as the My Domain page reads it.
#[derive(Clone, Debug)]
pub struct Tab {
    pub id: u32,
    /// The domain's name: its card's once it answered, else what the page called it.
    pub label: String,
    pub state: State,
    /// A take-out from it is under way.
    pub taking: bool,
    shown: Instant,
}

impl Tab {
    /// A tab as the page would read it (tests).
    #[cfg(test)]
    pub fn for_test(id: u32, label: &str, state: State) -> Tab {
        Tab { id, label: label.into(), state, taking: false, shown: Instant::now() }
    }
}

/// What a take-out's reply becomes: the copied root's name and its content, or why not in player words.
pub type Done = Box<dyn FnOnce(Result<(String, Content), String>) + Send>;

enum Cmd {
    Open {
        id: u32,
        target: crate::address::Target,
        key: Option<MemberKey>,
    },
    /// The card's answer for browse `id`: where to dial, the key to pin and the line to ask for.
    Ready {
        id: u32,
        found: Result<Judged, String>,
    },
    TakeOut {
        id: u32,
        root: u128,
        name: String,
        done: Done,
    },
    Close(u32),
    /// (The Private item) Ask the machine at `addr`, pinning `pin`, which of its domains admit this machine's key.
    Here {
        id: u32,
        addr: SocketAddr,
        pin: MemberKey,
        reply: Sender<HereAnswer>,
    },
}

/// A request waiting for its turn on a browse.
enum Pending {
    List,
    Object { root: u128, name: String, done: Done },
}

/// The worker's own state of one browse.
struct Conn {
    id: u32,
    started: Instant,
    /// Dialled, and the key and line it means.
    dialled: Option<([u8; 32], [u8; 32])>,
    open: bool,
    /// The request in flight: its id and what it was.
    asked: Option<(u32, Pending)>,
    waiting: VecDeque<Pending>,
    last_list: Option<Instant>,
}

/// The process's browses (module doc).
pub struct Browsing {
    seed: [u8; 32],
    /// `None`: the run's ([`Way::run`]).
    way: Option<Way>,
    tabs: Arc<Mutex<Vec<Tab>>>,
    worker: Mutex<Option<(Sender<Cmd>, std::thread::JoinHandle<()>)>>,
    next: AtomicU32,
}

static INSTALLED: OnceLock<Arc<Browsing>> = OnceLock::new();

/// Installs this process's browses with this machine's identity seed (main, once).
pub fn install(seed: [u8; 32]) -> Arc<Browsing> {
    INSTALLED.get_or_init(|| Arc::new(Browsing::new(seed))).clone()
}

/// This process's browses, once installed.
pub fn installed() -> Option<Arc<Browsing>> {
    INSTALLED.get().cloned()
}

/// Why an object that names a file isn't taken out of a domain that is only browsed (@coordinator-opus's words).
pub const JOIN_FOR_FILES: &str = "Join this domain to take out an object with files";

/// A refusal in player words, of `name` (the root asked for) in `domain`.
pub fn refused(r: Refused, domain: &str, name: &str) -> String {
    match r {
        Refused::Unavailable => format!("{domain} can't be browsed now"),
        Refused::Protected => format!("Its owner protected the {name}: only they can take out a copy of it"),
        Refused::Unknown => format!("The {name} isn't in {domain} any more"),
        Refused::TooLarge => format!("The {name} is too large to take out"),
        Refused::Busy => format!("{domain} is too busy: try again"),
        Refused::Files => JOIN_FOR_FILES.into(),
        Refused::NotHere => {
            format!("Not all of the {name} is loaded in {domain} now. Join it and go there to take it out")
        }
    }
}

impl Browsing {
    pub fn new(seed: [u8; 32]) -> Browsing {
        Browsing::by(seed, None)
    }

    /// As [`Browsing::new`], from `way`'s port and not the run's.
    pub fn by(seed: [u8; 32], way: Option<Way>) -> Browsing {
        Browsing { seed, way, tabs: Arc::default(), worker: Mutex::new(None), next: AtomicU32::new(1) }
    }

    /// The browses now, oldest first.
    pub fn tabs(&self) -> Vec<Tab> {
        self.tabs.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Browse the domain at `target` without joining it, its card's key `key` if the row pinned one; `label` is what
    /// the page called it until the card answers. The new browse's id.
    pub fn open(&self, target: crate::address::Target, key: Option<MemberKey>, label: String) -> u32 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let now = Instant::now();
        let tab = Tab { id, label, state: State::Opening, taking: false, shown: now };
        self.tabs.lock().unwrap_or_else(|e| e.into_inner()).push(tab);
        self.send(Cmd::Open { id, target, key });
        id
    }

    /// (The Private item, transport.md 6.10) Asks the machine at `addr`, whose key is `pin`, which of its domains admit
    /// this machine's key: their signed cards (Private ones included), or why there are none. Blocks up to
    /// [`HERE_WAIT`], so never on the frame thread.
    pub fn ask_here(&self, addr: SocketAddr, pin: MemberKey) -> HereAnswer {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (reply, rx) = channel();
        self.send(Cmd::Here { id, addr, pin, reply });
        rx.recv_timeout(HERE_WAIT + Duration::from_secs(1)).unwrap_or_else(|_| Err(format!("{addr} didn't answer")))
    }

    /// The page shows browse `id` now: its list is refreshed while it does.
    pub fn shown(&self, id: u32) {
        let mut tabs = self.tabs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = tabs.iter_mut().find(|t| t.id == id) {
            t.shown = Instant::now();
        }
    }

    /// Ask browse `id` for a copy of `root` (named `name` on its list); `done` takes the answer, on the browse's
    /// thread. `false` (and `done` not called) if that browse isn't listed now.
    pub fn take_out(&self, id: u32, root: u128, name: String, done: Done) -> bool {
        {
            let mut tabs = self.tabs.lock().unwrap_or_else(|e| e.into_inner());
            let Some(t) = tabs.iter_mut().find(|t| t.id == id && matches!(t.state, State::Listed(_))) else {
                return false;
            };
            t.taking = true;
        }
        self.send(Cmd::TakeOut { id, root, name, done });
        true
    }

    /// End browse `id`, and take its tab away.
    pub fn close(&self, id: u32) {
        self.tabs.lock().unwrap_or_else(|e| e.into_inner()).retain(|t| t.id != id);
        self.send(Cmd::Close(id));
    }

    /// End every browse (the My Domain page closed).
    pub fn close_all(&self) {
        let ids: Vec<u32> = self.tabs().iter().map(|t| t.id).collect();
        for id in ids {
            self.close(id);
        }
    }

    /// End every browse and wait for the endpoint to stop (quit).
    pub fn stop(&self) {
        self.close_all();
        let w = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some((tx, t)) = w {
            drop(tx);
            let _ = t.join();
        }
    }

    /// Whether the worker's thread runs (until quit).
    pub fn running(&self) -> bool {
        self.worker.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|(_, t)| !t.is_finished())
    }

    /// Hands `c` to the worker, starting it if it isn't running.
    fn send(&self, c: Cmd) {
        let mut w = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        let c = match w.as_ref() {
            Some((tx, t)) if !t.is_finished() => match tx.send(c) {
                Ok(()) => return,
                Err(e) => e.0,
            },
            _ => c,
        };
        // Nothing to start for a close.
        if matches!(c, Cmd::Close(_)) {
            return;
        }
        let (tx, rx) = channel();
        let _ = tx.send(c);
        let (seed, way, tabs) = (self.seed, self.way.clone(), self.tabs.clone());
        let spawned = std::thread::Builder::new().name("pe-browse".into()).spawn(move || run(seed, way, tabs, rx));
        match spawned {
            Ok(t) => *w = Some((tx, t)),
            Err(e) => {
                let why = format!("Browsing couldn't start: {e}");
                for t in self.tabs.lock().unwrap_or_else(|e| e.into_inner()).iter_mut() {
                    t.state = State::Ended(why.clone());
                }
            }
        }
    }
}

/// Sets browse `id`'s tab with `f`.
fn tab(tabs: &Mutex<Vec<Tab>>, id: u32, f: impl FnOnce(&mut Tab)) {
    if let Some(t) = tabs.lock().unwrap_or_else(|e| e.into_inner()).iter_mut().find(|t| t.id == id) {
        f(t);
    }
}

fn label_of(tabs: &Mutex<Vec<Tab>>, id: u32) -> String {
    let tabs = tabs.lock().unwrap_or_else(|e| e.into_inner());
    tabs.iter().find(|t| t.id == id).map_or_else(|| "That domain".into(), |t| t.label.clone())
}

/// A card judged for a browse: where to dial, its key, its line, its name and its session's tag.
type Judged = (SocketAddr, MemberKey, [u8; 32], String, [u8; 4]);

/// The card at `target`, judged for a browse: where to dial, its key, its line and its name.
fn card_for(way: &Way, target: &crate::address::Target, key: Option<MemberKey>) -> Result<Judged, String> {
    let addr = target.lookup()?;
    // (One endpoint) A LAN row of a machine's other domain names it by its tag. (The Private item) Nothing answering,
    // a known key asks the machine which of its domains admit this one (a Private one's card goes only that way).
    let (_, found) = way.card(addr, key, target.tag(), CARD_WAIT)?;
    let card = found.card;
    let name = card.label.clone();
    if !card.browsable {
        return Err(format!("{name} can't be browsed: its admins haven't made it browsable"));
    }
    if key.is_some_and(|k| k.0 != card.key) {
        return Err(format!("{name} answered with another key than the one saved for it"));
    }
    let line = card.line.ok_or_else(|| format!("{name} can't be browsed: its card names no line"))?;
    // (One endpoint) A card without a tag (an older build's) can't be dialled.
    if card.tag == [0; 4] {
        return Err(format!("{name} runs another version of the game ({})", card.build));
    }
    Ok((found.from, MemberKey(card.key), line, name, card.tag))
}

/// The worker, until `rx` ends (quit): each browse's requests and replies. The endpoint runs only while a browse
/// needs it, so no socket or pe-net thread is left open between browses.
fn run(seed: [u8; 32], way: Option<Way>, tabs: Arc<Mutex<Vec<Tab>>>, rx: Receiver<Cmd>) {
    let way = || way.clone().unwrap_or_else(Way::run);
    let (ready_tx, ready_rx) = channel::<Cmd>();
    let mut net: Option<NetHandle> = None;
    let mut conns: Vec<Conn> = Vec::new();
    let mut asks: Vec<HereAsk> = Vec::new();
    let mut req_id = 1u32;
    loop {
        // Commands.
        loop {
            // The cards' answers first, on the worker's own channel: the commands' channel then ends when `Browsing`
            // lets go of its end (quit), which a sender held here would prevent.
            let c = match ready_rx.try_recv() {
                Ok(c) => Ok(c),
                Err(_) => rx.recv_timeout(if conns.is_empty() && asks.is_empty() { TICK * 10 } else { TICK }),
            };
            let c = match c {
                Ok(c) => c,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    end(net.as_mut(), &mut conns, &tabs);
                    for a in asks.drain(..) {
                        let _ = a.reply.send(Err("browsing stopped".into()));
                    }
                    if let Some(n) = net.take() {
                        let _ = n.stop();
                    }
                    return;
                }
            };
            match c {
                Cmd::Open { id, target, key } => {
                    conns.push(Conn {
                        id,
                        started: Instant::now(),
                        dialled: None,
                        open: false,
                        asked: None,
                        waiting: VecDeque::new(),
                        last_list: None,
                    });
                    let (back, way) = (ready_tx.clone(), way());
                    // The lookup and the card's answer take seconds: off this thread.
                    let _ = std::thread::Builder::new().name("pe-browse-card".into()).spawn(move || {
                        let _ = back.send(Cmd::Ready { id, found: card_for(&way, &target, key) });
                    });
                }
                Cmd::Ready { id, found } => {
                    let Some(c) = conns.iter_mut().find(|c| c.id == id) else { continue };
                    match found {
                        Ok((addr, key, line, name, tag)) => {
                            tab(&tabs, id, |t| t.label = name);
                            if net.is_none() {
                                match endpoint(seed, &way()) {
                                    Ok(n) => net = Some(n),
                                    Err(e) => {
                                        let why = format!("Browsing couldn't start: {e}");
                                        tab(&tabs, id, |t| t.state = State::Ended(why));
                                        conns.retain(|c| c.id != id);
                                        continue;
                                    }
                                }
                            }
                            let Some(n) = net.as_mut() else { continue };
                            c.dialled = Some((key.0, line));
                            c.waiting.push_back(Pending::List);
                            n.command(Command::DialBrowse { conn: u64::from(id), addr, pin: key, tag: Some(tag) });
                        }
                        Err(why) => {
                            tab(&tabs, id, |t| t.state = State::Ended(why));
                            conns.retain(|c| c.id != id);
                        }
                    }
                }
                Cmd::TakeOut { id, root, name, done } => match conns.iter_mut().find(|c| c.id == id) {
                    Some(c) => c.waiting.push_back(Pending::Object { root, name, done }),
                    None => done(Err(format!("{}: the browse ended", label_of(&tabs, id)))),
                },
                Cmd::Here { id, addr, pin, reply } => {
                    if net.is_none() {
                        match endpoint(seed, &way()) {
                            Ok(n) => net = Some(n),
                            Err(e) => {
                                let _ = reply.send(Err(format!("couldn't ask {addr}: {e}")));
                                continue;
                            }
                        }
                    }
                    let Some(n) = net.as_mut() else { continue };
                    n.command(Command::DialHere { conn: u64::from(id), addr, pin });
                    asks.push(HereAsk { id, started: Instant::now(), open: false, asked: false, reply });
                }
                Cmd::Close(id) => {
                    if let Some(i) = conns.iter().position(|c| c.id == id) {
                        let c = conns.remove(i);
                        if let (Some(_), Some(n)) = (c.dialled, net.as_mut()) {
                            n.command(Command::CloseBrowse(u64::from(id)));
                        }
                        fail(c, "the browse was closed");
                    }
                }
            }
        }
        // The machine's socket is being opened again: what was open on it is over.
        if net.as_ref().is_some_and(|n| !n.running()) {
            net = None;
            for c in std::mem::take(&mut conns) {
                let why = format!("{} can't be reached now: browse it again", label_of(&tabs, c.id));
                tab(&tabs, c.id, |t| (t.state, t.taking) = (State::Ended(why.clone()), false));
                fail(c, &why);
            }
            for a in asks.drain(..) {
                let _ = a.reply.send(Err("the network changed".into()));
            }
        }
        // pe-net's news; none while nothing is open (the endpoint stops).
        let Some(n) = net.as_mut() else { continue };
        while let Some(l) = n.poll_lifecycle() {
            let Lifecycle::Browse(e) = l else { continue };
            if !on_here(&e, &mut asks) {
                on_event(e, &mut conns, &tabs);
            } else if let BrowseEvent::Reply { conn, .. } = e {
                // (Private) Its one answer is in: close at once, so it holds none of the server's slots
                // (@engine-architect's M2).
                n.command(Command::CloseBrowse(conn));
            }
        }
        // (The Private item) The asks: once open, the one request; past their wait, an answer that says so.
        let now = Instant::now();
        asks.retain_mut(|a| {
            if now.duration_since(a.started) >= HERE_WAIT {
                n.command(Command::CloseBrowse(u64::from(a.id)));
                let _ = a.reply.send(Err("no answer in time".into()));
                return false;
            }
            if a.open && !a.asked {
                let request = Request { build: crate::net::build_id().to_vec(), line: [0; 32], id: 1, ask: Ask::Here };
                a.asked = n.command(Command::BrowseAsk { conn: u64::from(a.id), request });
            }
            true
        });
        // Requests and timers.
        let now = Instant::now();
        let mut over = Vec::new();
        for c in conns.iter_mut() {
            // Past its life it asks nothing new (no refresh, no take-out), and a reply under way still finishes, as the
            // server lets it (@engine-architect's Low 1); it ends once nothing is asked.
            if now.duration_since(c.started) >= LIFE {
                for p in std::mem::take(&mut c.waiting) {
                    if let Pending::Object { name, done, .. } = p {
                        done(Err(format!("The {name} wasn't taken out: the browse ended after 5 minutes")));
                    }
                }
                if c.asked.is_none() {
                    over.push(c.id);
                }
                continue;
            }
            let shown = tabs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|t| t.id == c.id && now.duration_since(t.shown) < SHOWN_FOR);
            if c.open
                && c.asked.is_none()
                && c.waiting.is_empty()
                && shown
                && c.last_list.is_none_or(|at| now.duration_since(at) >= REFRESH)
            {
                c.waiting.push_back(Pending::List);
            }
            if c.open
                && c.asked.is_none()
                && let (Some(p), Some((_, line))) = (c.waiting.pop_front(), c.dialled)
            {
                let ask = match &p {
                    Pending::List => Ask::List,
                    Pending::Object { root, .. } => Ask::Object(*root),
                };
                let request = Request { build: crate::net::build_id().to_vec(), line, id: req_id, ask };
                if n.command(Command::BrowseAsk { conn: u64::from(c.id), request }) {
                    c.asked = Some((req_id, p));
                    if matches!(c.asked, Some((_, Pending::List))) {
                        c.last_list = Some(now);
                    }
                } else {
                    c.waiting.push_front(p);
                }
                req_id = req_id.wrapping_add(1).max(1);
            }
        }
        for id in over {
            if let Some(i) = conns.iter().position(|c| c.id == id) {
                let c = conns.remove(i);
                n.command(Command::CloseBrowse(u64::from(id)));
                tabs.lock().unwrap_or_else(|e| e.into_inner()).retain(|t| t.id != id);
                fail(c, "the browse ended after 5 minutes");
            }
        }
        // Nothing open: the endpoint stops (the next browse starts it again).
        if conns.is_empty()
            && asks.is_empty()
            && let Some(n) = net.take()
        {
            let _ = n.stop();
        }
    }
}

/// Fails every take-out `c` holds, saying `why`.
fn fail(c: Conn, why: &str) {
    let asked = c.asked.into_iter().map(|(_, p)| p);
    for p in asked.chain(c.waiting) {
        if let Pending::Object { name, done, .. } = p {
            done(Err(format!("The {name} wasn't taken out: {why}")));
        }
    }
}

fn end(mut net: Option<&mut NetHandle>, conns: &mut Vec<Conn>, tabs: &Mutex<Vec<Tab>>) {
    for c in std::mem::take(conns) {
        if let (Some(_), Some(n)) = (c.dialled, net.as_deref_mut()) {
            n.command(Command::CloseBrowse(u64::from(c.id)));
        }
        tabs.lock().unwrap_or_else(|e| e.into_inner()).retain(|t| t.id != c.id);
        fail(c, "browsing stopped");
    }
}

/// (The Private item) A machine-wide ask's news, if `e` is one's: open, its answer (then it closes), or its end.
fn on_here(e: &BrowseEvent, asks: &mut Vec<HereAsk>) -> bool {
    let id = match e {
        BrowseEvent::Open { conn } | BrowseEvent::Reply { conn, .. } | BrowseEvent::Closed { conn, .. } => *conn,
        BrowseEvent::Request { .. } => return false,
    };
    let Some(i) = asks.iter().position(|a| u64::from(a.id) == id) else { return false };
    match e {
        BrowseEvent::Open { .. } => asks[i].open = true,
        BrowseEvent::Reply { reply, .. } => {
            let a = asks.remove(i);
            let answer = match &reply.body {
                Body::Here(cards) => Ok(cards.clone()),
                Body::Refused(r) => Err(format!("refused: {r:?}")),
                _ => Err("answered with something else".into()),
            };
            let _ = a.reply.send(answer);
        }
        BrowseEvent::Closed { why, .. } => {
            let a = asks.remove(i);
            let _ = a.reply.send(Err(why.clone()));
        }
        BrowseEvent::Request { .. } => {}
    }
    true
}

/// One browse event from pe-net.
fn on_event(e: BrowseEvent, conns: &mut Vec<Conn>, tabs: &Mutex<Vec<Tab>>) {
    let id = match &e {
        BrowseEvent::Open { conn } | BrowseEvent::Reply { conn, .. } | BrowseEvent::Closed { conn, .. } => *conn,
        // A request is a server's: this endpoint serves nothing.
        BrowseEvent::Request { .. } => return,
    };
    let Ok(id) = u32::try_from(id) else { return };
    let Some(i) = conns.iter().position(|c| c.id == id) else { return };
    let label = label_of(tabs, id);
    match e {
        BrowseEvent::Open { .. } => conns[i].open = true,
        BrowseEvent::Reply { reply, .. } => {
            let c = &mut conns[i];
            let Some((asked, p)) = c.asked.take() else { return };
            if asked != reply.id {
                c.asked = Some((asked, p));
                return;
            }
            match (p, reply.body) {
                (Pending::List, Body::List { roots, .. }) => tab(tabs, id, |t| t.state = State::Listed(roots)),
                (Pending::List, Body::Refused(r)) => {
                    tab(tabs, id, |t| t.state = State::Ended(refused(r, &label, "")));
                }
                (Pending::Object { name, done, .. }, Body::Object(bytes)) => {
                    tab(tabs, id, |t| t.taking = false);
                    done(
                        Content::decode(&bytes)
                            .map(|piece| (name.clone(), piece))
                            .map_err(|e| format!("The {name} from {label} couldn't be read: {e}")),
                    );
                }
                (Pending::Object { name, done, .. }, Body::Refused(r)) => {
                    tab(tabs, id, |t| t.taking = false);
                    done(Err(refused(r, &label, &name)));
                }
                (Pending::Object { name, done, .. }, _) => {
                    tab(tabs, id, |t| t.taking = false);
                    done(Err(format!("{label} answered the {name} with something else")));
                }
                (Pending::List, _) => {}
            }
        }
        BrowseEvent::Closed { .. } => {
            let c = conns.remove(i);
            let why =
                if c.open { format!("{label} ended the browse") } else { format!("{label} can't be browsed now") };
            tab(tabs, id, |t| (t.state, t.taking) = (State::Ended(why.clone()), false));
            fail(c, &why);
        }
        BrowseEvent::Request { .. } => {}
    }
}

/// The endpoint: this machine's identity, a guest on its one socket, or else on one of its own (IPv4: sessions listen on IPv4,
/// so a typed IPv6 address isn't browsed yet).
fn endpoint(seed: [u8; 32], way: &Way) -> std::io::Result<NetHandle> {
    let hello = pe_net::lifecycle::Hello {
        protocol: 1,
        build: crate::net::build_id().to_vec(),
        selftest: [0; 32],
        selftest_unix_s: 0,
        line: [0; 32],
        token: Vec::new(),
        addrs: Vec::new(),
        clock_ready: false,
        tag: [0; 4],
        meant: [0; 4],
    };
    let identity = pe_net_crypto::identity::Identity::from_seed(&seed);
    let mut rng = [0u8; 32];
    let _ = pe_net_crypto::random::os().fill(&mut rng);
    let place = way.guest(QUEUE);
    let mut cfg = Config::new(hello, false);
    cfg.mux = place.as_ref().map(|p| p.ids());
    let core = Core::new(cfg, identity, rng).map_err(|e| std::io::Error::other(format!("{e:?}")))?;
    let t0 = Instant::now();
    let clock: HostClock =
        Arc::new(move || pe_seams::HostTime(i64::try_from(t0.elapsed().as_nanos()).unwrap_or(i64::MAX)));
    match place {
        Some(place) => NetHandle::spawn_on(core, place, clock, 1024, None),
        None => NetHandle::spawn(core, UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?, clock, 1024),
    }
}
