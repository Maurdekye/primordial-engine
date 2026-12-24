use super::wire::tests::{Fake, HERE, OUTSIDE, ROUTER, Table};
use super::*;
use pe_net::mux::Mux;
use std::net::IpAddr;

/// One test at a time: the router's address is the process's.
static ONE: Mutex<()> = Mutex::new(());

/// A run's asking of a pretend router, with a port of its own held.
struct Home {
    router: Router,
    settings: Settings,
    port: u16,
    dir: PathBuf,
    presence: Arc<Presence>,
}

impl Home {
    fn new(name: &str, fake: &Fake) -> Home {
        Home::with(name, fake, true)
    }

    /// `ask`: whether "Ask my router to open the port" is on.
    fn with(name: &str, fake: &Fake, ask: bool) -> Home {
        Home::after(name, fake, ask, |_, _| {})
    }

    /// The same, after `first` has seen the notes and the port this run will have.
    fn after(name: &str, fake: &Fake, ask: bool, first: impl FnOnce(&mut Notes, u16)) -> Home {
        let dir = std::env::temp_dir().join(format!("pe-router-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let presence = Arc::new(Presence::default());
        presence.hold_port();
        let bind = || Mux::bind((HERE, 0).into(), pe_net_crypto::random::os()).map(Arc::new).map_err(|e| e.to_string());
        let (mux, _) = presence.mux(bind).unwrap();
        presence.keep(&mux);
        let settings = Settings::in_memory();
        settings.set(ASK, SettingValue::Bool(ask)).unwrap();
        first(&mut Notes::read(dir.join(FILE)), mux.local_addr().unwrap().port());
        let router = Router::start(
            [7; 12],
            presence.clone(),
            settings.clone(),
            dir.join(FILE),
            Box::new(|| Some((ROUTER, HERE))),
            fake.at,
        )
        .unwrap();
        Home { router, settings, port: mux.local_addr().unwrap().port(), dir, presence }
    }

    fn until(&self, what: impl Fn(&State) -> bool) -> State {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let s = self.router.state();
            if what(&s) || Instant::now() > end {
                return s;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn end(self) {
        self.router.stop();
        self.presence.release_port();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn is_open(s: &State) -> bool {
    matches!(s, State::Open { .. })
}

fn is_local(ip: Ipv4Addr) -> bool {
    pe_net_crypto::status::Visibility::Lan.admits(IpAddr::V4(ip))
}

fn soon(what: impl Fn() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(20);
    while !what() {
        if Instant::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

fn left(router: Ipv4Addr, port: u16, name: Option<&str>) -> Left {
    Left { router, client: HERE, port, name: name.map(String::from) }
}

/// The port may be open in the router without this game knowing: by hand, or because an answer was lost. So whoever comes
/// from the router's address is never someone at home, whether this game asked, asks, or got no answer when it closed.
/// Red before: only while this game believed in an opening.
#[test]
fn what_comes_from_the_router_never_counts_as_local() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    set_routers(&[]);
    assert!(is_local(ROUTER));
    let fake = Fake::new(Table { pcp: true, ..Table::default() });
    let h = Home::with("local", &fake, false);
    assert!(!is_local(ROUTER), "from the start, though nothing is asked for");
    h.settings.set(ASK, SettingValue::Bool(true)).unwrap();
    assert!(is_open(&h.until(is_open)));
    fake.table.lock().unwrap().mute = true;
    h.settings.set(ASK, SettingValue::Bool(false)).unwrap();
    assert_eq!(h.until(|s| *s == State::Off), State::Off);
    assert!(!is_local(ROUTER), "nobody said that it is closed");
    h.end();
    // On to other networks and back: each router stays one, the oldest makes room.
    let (mut seen, at) = (Vec::new(), |n: u8| Ipv4Addr::new(127, 0, 1, n));
    for n in [1, 2, 3, 4, 1, 5] {
        mark(&mut seen, Some((at(n), HERE)));
        mark(&mut seen, None);
    }
    assert_eq!(seen, [at(3), at(4), at(1), at(5)]);
    assert!(is_local(at(2)) && [1, 3, 4, 5].iter().all(|n| !is_local(at(*n))));
    set_routers(&[]);
}

/// What a router says its outside address is goes to friends only if it can be one machine's on the Internet.
#[test]
fn only_an_ordinary_address_goes_to_friends() {
    for ip in [[1, 1, 1, 1], [8, 8, 8, 8], [100, 63, 255, 255], [203, 0, 113, 9], [223, 0, 0, 1]] {
        assert!(ordinary(ip.into()), "{ip:?}");
    }
    let near = [[10, 0, 0, 1], [100, 64, 0, 1], [169, 254, 9, 9], [172, 16, 0, 1], [192, 168, 0, 1]];
    let nobody = [[0, 0, 0, 1], [127, 0, 0, 1], [224, 0, 0, 1], [240, 0, 0, 1], [255, 255, 255, 255]];
    for ip in near.into_iter().chain(nobody) {
        assert!(!ordinary(ip.into()), "{ip:?}");
    }
}

/// A lasting opening is noted before the router is asked for it, and until the router says that it is gone: also if its
/// answers are lost. Red before: the first was never noted, and the second forgotten.
#[test]
fn a_lasting_opening_is_noted_until_the_router_says_it_is_gone() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let fake = Fake::new(Table { upnp: true, lasting_only: true, mute: true, ..Table::default() });
    let h = Home::new("lost", &fake);
    let (dir, file) = (h.dir.clone(), h.dir.join(FILE));
    let kept = dir.with_extension("kept");
    assert!(matches!(h.until(|s| matches!(s, State::Refused(_))), State::Refused(_)));
    let noted = Notes::read(file.clone()).list;
    assert_eq!((fake.open_ports(), &noted), (vec![h.port], &vec![left(ROUTER, h.port, None)]), "open, unknown to us");
    std::fs::copy(&file, &kept).unwrap();
    h.end();

    // The next start doesn't ask for one, but closes that one, once the router answers.
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::rename(&kept, &file).unwrap();
    fake.table.lock().unwrap().mute = false;
    let h = Home::with("lost", &fake, false);
    assert!(soon(|| fake.open_ports().is_empty() && !file.exists()), "{:?}", Notes::read(file.clone()).list);

    // Open, and closed without an answer: still noted.
    h.settings.set(ASK, SettingValue::Bool(true)).unwrap();
    assert!(is_open(&h.until(is_open)));
    fake.table.lock().unwrap().mute = true;
    h.router.stop();
    assert_eq!(Notes::read(file).list, [left(ROUTER, h.port, Some(wire::NAME))]);
    h.end();
}

/// A note can be of the very place where the router now makes an opening that ends: a new router at the same address. That
/// opening isn't taken for the one left behind. Red before: it was closed at once, and the page went on saying it is open.
#[test]
fn the_opening_there_is_now_isnt_taken_for_one_left_behind() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let fake = Fake::new(Table { upnp: true, ..Table::default() });
    fake.table.lock().unwrap().list.insert(9, (HERE, 9, wire::NAME.to_string(), 0));
    let h = Home::after("same", &fake, true, |notes, port| {
        notes.put(left(ROUTER, port, None));
        notes.put(left(ROUTER, 9, None));
    });
    let file = h.dir.join(FILE);
    let noted = || Notes::read(file.clone()).list.iter().map(|l| l.port).collect::<Vec<_>>();
    assert!(is_open(&h.until(is_open)));
    assert!(soon(|| noted() == [h.port]), "the other one is closed: {:?}", noted());
    assert_eq!(fake.open_ports(), [h.port], "and this one stands");
    h.router.stop();
    assert!(fake.open_ports().is_empty() && !file.exists(), "closed as the game quits, and the note goes with it");
    h.end();
}

/// The notes come back as they were, each router's its own, and the newest are kept.
#[test]
fn the_notes_hold_an_opening_at_each_router() {
    let file = std::env::temp_dir().join(format!("pe-router-notes-{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&file);
    let mut n = Notes::read(file.clone());
    let other = Ipv4Addr::new(192, 168, 7, 1);
    n.put(left(ROUTER, 9, None));
    n.put(left(other, 9, Some("UDP rule 1")));
    n.put(left(other, 9, None));
    n.put(left(ROUTER, 9, Some("two\nlines")));
    let want = [left(ROUTER, 9, None), left(other, 9, Some("UDP rule 1"))];
    assert_eq!((&n.list[..], &Notes::read(file.clone()).list[..]), (&want[..], &want[..]));
    n.gone(want[0].place());
    assert_eq!(Notes::read(file.clone()).list, want[1..]);
    for port in 0..MOST_NOTES as u16 {
        n.put(left(ROUTER, port, None));
    }
    assert_eq!((n.list.len(), n.list[0].port), (MOST_NOTES, 0), "the oldest goes");
    for port in 0..MOST_NOTES as u16 {
        n.gone(left(ROUTER, port, None).place());
    }
    assert!(!file.exists(), "nothing is left");
}

/// The port is opened as the run holds it, and its outside address is listed for that port alone; either switch closes it,
/// and so does quitting.
#[test]
fn the_port_is_open_while_the_game_runs_and_both_switches_are_on() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let fake = Fake::new(Table { pcp: true, ..Table::default() });
    let h = Home::new("switches", &fake);
    let at = SocketAddrV4::new(OUTSIDE, h.port);
    assert_eq!(h.until(is_open), State::Open { at: Some(at), ours: true });
    assert_eq!((h.router.outside(h.port), h.router.outside(h.port ^ 1)), (Some(at.into()), None));
    for key in [ASK, crate::standing::FIND_ME] {
        h.settings.set(key, SettingValue::Bool(false)).unwrap();
        assert_eq!(h.until(|s| *s == State::Off), State::Off, "{key}");
        assert!(fake.open_ports().is_empty() && h.router.outside(h.port).is_none(), "{key}");
        h.settings.set(key, SettingValue::Bool(true)).unwrap();
        assert!(is_open(&h.until(is_open)), "{key}");
    }
    assert_eq!(fake.open_ports(), [h.port]);
    h.end();
    assert!(fake.open_ports().is_empty(), "closed as the game quits");
}

/// A router behind another one: said, and its address isn't given to friends. One that refuses, or says nothing, is said
/// too.
#[test]
fn the_page_says_when_an_opening_won_t_help() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let settled = |s: &State| !matches!(s, State::Off | State::Asking);
    let fake = Fake::new(Table { pmp: true, behind: true, ..Table::default() });
    let h = Home::new("behind", &fake);
    assert_eq!(h.until(settled), State::Behind { router: Ipv4Addr::new(192, 168, 100, 2) });
    assert_eq!(h.router.outside(h.port), None);
    h.end();
    let fake = Fake::new(Table { pcp: true, nonce: Some([9; 12]), ..Table::default() });
    let h = Home::new("refused", &fake);
    assert!(matches!(h.until(settled), State::Refused(_)));
    h.end();
    let fake = Fake::new(Table::default());
    let h = Home::new("silent", &fake);
    assert_eq!(h.until(settled), State::Silent);
    h.end();
}

/// A router that only makes lasting openings: after a crash the next start closes the one left there, unless it asks for
/// the same one, which it closes as it quits. One at another router is kept in mind.
#[test]
fn an_opening_a_crash_left_is_closed_at_the_next_start() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let fake = Fake::new(Table { upnp: true, lasting_only: true, ..Table::default() });
    let ours = || (HERE, 9, wire::NAME.to_string(), 0);
    fake.table.lock().unwrap().list.insert(9, ours());
    let dir = std::env::temp_dir().join(format!("pe-router-left-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut notes = Notes::read(dir.join(FILE));
    notes.put(left(ROUTER, 9, None));
    let away = left(Ipv4Addr::new(192, 168, 7, 1), 9, None);
    notes.put(away.clone());
    let h = Home::new("left", &fake);
    assert!(is_open(&h.until(is_open)));
    let list = || Notes::read(dir.join(FILE)).list;
    let want = [away.clone(), left(ROUTER, h.port, Some(wire::NAME))];
    assert!(soon(|| fake.open_ports() == [h.port] && list() == want), "the old one is gone: {:?}", list());
    h.router.stop();
    assert_eq!((fake.open_ports(), list()), (vec![], vec![away]), "that router isn't this one");
    h.end();
}

#[test]
fn linux_s_table_names_the_router() {
    let table = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\n\
                 tun0\t0000000A\t00000000\t0001\t0\t0\t0\t000000FF\n\
                 wlan0\t00000000\tFE01A8C0\t0003\t0\t0\t600\t00000000\n\
                 eth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\n";
    let want = u32::from_str_radix("0101A8C0", 16).unwrap().to_ne_bytes();
    assert_eq!(default_route(table), Some(Ipv4Addr::from(want)));
    assert_eq!(default_route("Iface\n"), None);
}
