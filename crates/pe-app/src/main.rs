//! pe-app's binary (docs/spec/app.md). It runs a world alone: the simulation thread, with the stand-in agreement
//! (`pe_app::standin`) and pe-replica's replica over M1's ball pit with this machine's member admitted
//! (`pe_app::world`), drawn in VR, where the member's hands follow the headset's tracking, or in the window on the
//! main thread. The network, MCP and configuration join as their crates land.
//!
//! `pe-app [--vr | --vr-auto | --headless] [--seconds <n>] [--open | --join <address>] [--listen <addr>] [--advertise <addr>]...
//! [--identity <path>]`. `--vr` turns VR on, as the configuration will (pe-xr's headset guard): VR opens first, and
//! pe-app goes to the desktop when VR does not open or when its session ends. `--vr-auto` (the kits' launchers, where WiVRn isn't installed) is the
//! same, but a joiner doesn't wait for VR when no OpenXR runtime is registered. `--headless` opens neither a window nor
//! VR: the world runs, with no hands but scripted ones (`--hands`, scripted.rs), until `--seconds` passes or the console asks to quit (tests, and machines with
//! no display). `--seconds` ends the run after `n` seconds, in any mode; without it the window runs until it is
//! closed.
//!
//! Without `--open` or `--join`, a run in VR or in a window opens its own session as `--open` does (option D,
//! app.md 4.1); a headless run, or one with `--alone`, runs the world alone (the headset tests need that). Machines
//! share one world (app.md 4, "Joining from a cut"; `pe_app::net`), and joining by address is the only way in (the
//! user, 2026-11-29): `--open` opens the world alone at once, and the domains this machine opens take joins at its
//! address as its own last choice of who may join says (`pe_app::address`, Anyone until it makes one); `--join
//! <address>` (an IP or a name, port 24642 when none is given) asks that address for its domain's status card, joins
//! at the cut that admits it and imports the world's state there. `--listen` is the UDP address to bind
//! (default 0.0.0.0:24642, M2's dedicated port), `--advertise` an address the welcome names (default: the bound one when it is
//! specific; bound to every interface, this machine's tailnet and default-route addresses, `pe_app::net::route_addresses`), and `--identity` this machine's identity file (default: `identity.seed` in the per-user data
//! folder, `%LOCALAPPDATA%\Primordial Engine` on Windows; made on first use).
//!
//! `--drawn-time present:<ms> | a:<ms> | b:<ms>` overrides X8, the drawn time (render.md 7), for tests: Present with
//! that `L_max`, (a) with that `L_max`, or (b) with that `D_render`. By default VR draws Present at two simulation
//! frames and the desktop (a) (@coordinator-opus). `present:` is Present only in VR: the
//! desktop's display time is the next refresh, not now, so there it is (a) with the measured display period added to
//! `L_max` (render.md 7; @shader-reviewer's nit on 197fc122). Every run ends by printing the
//! presenter's counters (`display:`), and a VR run the measured display lead too.
//!
//! `--simulate-ahead on|off` sets VR's simulate-ahead at start (pe_app::shown, B; on by default, the user 2026-12-21):
//! on, VR draws Shown and the simulation runs to the moment the headset shows; off, VR draws Present at two simulation
//! frames. The dash's Debug views page and the console's `ahead on|off` switch it while running. `--drawn-time` overrides
//! both, and then the switch changes nothing.
//!
//! `--mcp-pipe` and `--mcp-http` start pe-mcp's transports over pe-api, so an agent can read and edit the world for
//! this machine's member (app.md 3.1); `--agent <command> <args>...`, the rest of the line, launches it with the
//! transport's address and a token in its environment. `--agent-name <name>`, before it, is what the world's history
//! calls the agent; by default the command's first word (`cmd` for `cmd /c start ... claude`).
//!
//! `--log <file>` writes every line the console gets, standard output and standard error, to a new UTF-8 file as
//! well, each line prefixed with the seconds since the log opened; it never overwrites a file (`pe_app::log`). With
//! it, a run needs no pipe or redirection, so Ctrl+C reaches pe-app and the file keeps the end lines. The console
//! takes `quit`, which is the same request as Ctrl+C, beside `fault` and `replay`.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use pe_app::clock;
use pe_app::console::{EXIT_INTERRUPTED, Quit, REQUEST_QUIT_LIMIT, Shutdown};
use pe_app::local::{SwitchedHands, SwitchedMove};
use pe_app::net;
use pe_app::scripted::ScriptedHands;
use pe_app::session::{self, Start, Want};
use pe_app::vr::{self, XrWait};
use pe_mcp::auth::Grant;
use pe_mcp::host::HostOpts;
use pe_render::desktop_hand::{DesktopHandFeed, DesktopHandSettings};
use pe_render::desktop_move::DesktopMoveFeed;
use pe_render::display::DisplaySettings;
use pe_render::drawn_time::DrawnTime;
use pe_render::effects::{EffectCommand, EffectSettings};
use pe_render::gpu::ContextError;
use pe_render::notices::StatusLine;
use pe_render::present::{FrameSlot, Presenter};
use pe_render::scene::RenderSettings;
use pe_render::window::{DesktopConfig, DesktopReport, EffectSink, run_desktop};
use pe_seams::world_api::{MemberId, Producer, ProducerKind};
use pe_seams::{Frame, MemberKey, RigPose, SimRate};
use pe_xr::guard::Guard;
use pe_xr::loader::{Discovery, FixedManifest, SystemDiscovery};
use pe_xr::locomotion::MoveRing;
use pe_xr::ring::{DEFAULT_WINDOW_NS, HandRing};

#[cfg(all(feature = "steam-audio-trial", target_arch = "x86_64", any(windows, target_os = "linux")))]
mod steam_audio;

/// The headset's display period until its frame loop reports the runtime's own (`HandRing::set_display_period`).
const VR_PERIOD_NS: i64 = 11_111_111;

/// M1 counts and logs effects; the sound library comes later (app.md 8).
struct LogEffects;

impl EffectSink for LogEffects {
    fn command(&mut self, c: &EffectCommand) {
        pe_app::err!("effect: {c:?}");
    }
}

/// What the menu needs (S3): the first session's role, the folder its copies go to, and the session manager it asks
/// (app.md 4.1), with the current session's admission.
#[derive(Clone)]
struct MenuSeed {
    role: pe_app::menu::Role,
    /// The game starts in the home: the menu starts closed, and this line says when it has something to tell.
    closed: Option<Arc<StatusLine>>,
    files: std::path::PathBuf,
    asker: session::Asker,
    link_notes: pe_app::leave::LinkNotes,
    /// The dashes' poses for others: the menu sets this player's and draws the others' outlines.
    dash_poses: pe_app::dash_pose::DashPoses,
    /// A standing desync: the dash's People page shows it and takes the player's choice.
    desync_choice: pe_app::desync_choice::DesyncChoice,
    /// The admins' question before two histories are joined, on the dash's Domains page.
    joining: pe_app::joining::Question,
    /// The server browser (M2 F1): favourites.toml in the data folder; this machine's key, whose own domain isn't
    /// listed on the LAN.
    data_dir: std::path::PathBuf,
    me: pe_seams::MemberKey,
    /// How the game starts, for Settings (pe_app::launch).
    launch: pe_app::launch::Launch,
    /// The local settings store while voice runs: the dash's mic switch, People and voice volume write it.
    settings: Option<pe_app::settings::Settings>,
}

impl MenuSeed {
    fn ui(self, console: &Arc<Quit>) -> Box<dyn pe_render::menu::Ui> {
        let host = pe_app::menu::AppHost::new(self.files, console.clone())
            .with_sessions(self.asker)
            .with_link_notes(self.link_notes)
            .with_hidden(hidden())
            .with_dash_poses(self.dash_poses)
            .with_desync_choice(self.desync_choice)
            .with_joining(self.joining)
            .with_launch(self.launch);
        let host = match self.settings {
            Some(s) => host.with_settings(s),
            None => host,
        };
        let host = match pe_app::browse::Browser::start(self.data_dir, Some(self.me)) {
            Ok(b) => host.with_browser(Arc::new(b)),
            Err(e) => {
                pe_app::err!("pe-app: the server browser didn't start ({e}); the Sessions page shows no list");
                host
            }
        };
        let menu = pe_app::menu::Menu::new(self.role, Box::new(host));
        Box::new(match self.closed {
            Some(status) => menu.closed(status),
            None => menu,
        })
    }
}

/// The menu (if any), with the frame-rate counter (pe_app::fps), menu or not.
/// The window's or headset's UI, from the inside: `menu`, the Index's panel (pe_app::index), the Archive's
/// (pe_app::archive), the buttons on the files in the world (pe_app::mediaui), which take only the presses no panel did, and
/// the frame counter. Copies of files are saved where the Archive saves, in `data`'s allowed folders.
fn with_fps(
    menu: Option<Box<dyn pe_render::menu::Ui>>,
    data: &std::path::Path,
    status: &Arc<StatusLine>,
) -> Option<Box<dyn pe_render::menu::Ui>> {
    let data = data.to_path_buf();
    // Read again for each copy: the player may have allowed or forgotten a folder since.
    let save: pe_app::mediaui::Save =
        Arc::new(move |name, fill| pe_app::folders::Folders::load(&data).write_with(None, name, |f| fill(f)));
    let index = pe_app::index::IndexUi::new(menu);
    let archive = pe_app::archive::ArchiveUi::new(Some(Box::new(index)));
    let media = pe_app::mediaui::MediaUi::new(Some(Box::new(archive)), hidden(), Some((meshes().clone(), save)));
    Some(Box::new(pe_app::fps::FpsUi::new(Some(Box::new(media))).with_status(status.clone())))
}

/// The menu's role for a session's.
fn menu_role(r: &session::Role) -> pe_app::menu::Role {
    match r {
        session::Role::Opener { .. } => pe_app::menu::Role::Opener,
        session::Role::Joiner { .. } => pe_app::menu::Role::Joiner,
        session::Role::Alone => pe_app::menu::Role::Alone,
    }
}

/// A second pe-app on this machine finds the port taken (Fable's condition 4): say so plainly. A relaunched run (the
/// menu's restart, `PE_MENU_RELAUNCH=1`) waits briefly for the old process to let go of the port. Later sessions in
/// this process take another port instead, and say so beside the invite (D8).
fn port_check(listen: std::net::SocketAddr) {
    let wait_until =
        std::env::var_os(pe_app::menu::RELAUNCHED).map(|_| Instant::now() + pe_app::menu::RELAUNCH_PORT_WAIT);
    let in_use = loop {
        match std::net::UdpSocket::bind(listen) {
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                if wait_until.is_some_and(|t| Instant::now() < t) {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
                break true;
            }
            _ => break false,
        }
    };
    if in_use {
        fail(&format!(
            "another pe-app is running on this machine (UDP {listen} is in use): quit it first, or start this one with \
             --listen <another address>"
        ));
    }
}

/// A world shared with other machines (app.md 4): open it alone, or join from an invite.
enum Shared {
    Open,
    /// `--join <address>`: the domain answering there (join by address, the only way in).
    Join(std::net::SocketAddr),
}

/// How long a headless `--join` keeps asking its address for a card: the opener of a script's pair may still be
/// starting.
const JOIN_RESOLVE_FOR: std::time::Duration = std::time::Duration::from_secs(30);

/// A headless `--join`'s domain: `addr` asked for its status card until one answers that can be joined, or the run
/// ends with exit code 2 after [`JOIN_RESOLVE_FOR`], as a failed join does.
fn headless_resolve(addr: std::net::SocketAddr) -> pe_net_crypto::identity::Invite {
    let end = std::time::Instant::now() + JOIN_RESOLVE_FOR;
    let mut said = false;
    loop {
        match pe_app::address::resolve(addr, None) {
            Ok((invite, found)) => {
                pe_app::out!("address: {addr} is {}: joining", found.card.label);
                return invite;
            }
            Err(why) if std::time::Instant::now() >= end => {
                pe_app::err!("pe-app: the join failed: {why}");
                std::process::exit(2);
            }
            Err(why) => {
                // The first refusal is said, so the retries' wait isn't silent (xr-eng's N4).
                if !said {
                    pe_app::out!("address: {addr}: {why}; trying again for up to {} s", JOIN_RESOLVE_FOR.as_secs());
                    said = true;
                }
                std::thread::sleep(std::time::Duration::from_millis(500))
            }
        }
    }
}

/// The command line, until configuration lands (app.md 4 step 1).
struct Options {
    vr: bool,
    /// `--vr`, not the launchers' `--vr-auto`: a joiner keeps trying VR even while no runtime is registered.
    vr_asked: bool,
    /// `--window`: the desktop, without looking for a headset, which a player's run does first (pe_app::launch).
    window: bool,
    /// No window and no VR (app.md 4): the main thread waits for `--seconds` or the console's quit.
    headless: bool,
    run_for: Option<Duration>,
    shared: Option<Shared>,
    /// `--alone`: the world alone, with no session. Without it and without `--open` or `--join`, a run in VR or in a
    /// window opens its own session (option D, @coordinator-opus); a headless run stays alone, so tests
    /// and tools never take the port.
    alone: bool,
    listen: std::net::SocketAddr,
    advertise: Vec<std::net::SocketAddr>,
    identity: Option<std::path::PathBuf>,
    /// pe-mcp's transports for an agent (app.md 3.1): a pipe, loopback HTTP, or both; none runs no MCP thread.
    mcp_pipe: bool,
    mcp_http: bool,
    /// The agent's command line, launched with the transport's address and a token in its environment.
    agent: Vec<String>,
    /// `--agent-name`: what the world's history calls the agent (its producer's harness), in place of the command's
    /// first word.
    agent_name: Option<String>,
    /// `--drawn-time`: X8 for every presenter, in place of the defaults (VR Present, the desktop (a)).
    drawn_time: Option<DrawnTime>,
    /// B's delay setting (the user's, app.md 3): how much of the display lead the shown present does
    /// not cover, so the world is drawn that long before the moment shown. 0 by default.
    display_delay: Duration,
    /// `--input-delay N`: the world's input delay an opened session records, in frames (app.md 3.2), 0 to
    /// `genesis::MAX_INPUT_DELAY_FRAMES`, 0 by default. A joiner takes the record's.
    input_delay: u8,
    /// `--range <cells>` (regions, for tests): how far things are there in a preset world this machine opens; 0 for all of
    /// it, and without it as in any new domain. A home has it in its settings. Whoever joins such a world needs regions on, as they
    /// are by themselves.
    range: Option<u32>,
    /// `--preset home|ball-pit|plane|tower|gym|mercaz`, for headless runs and the gym only ([`preset_refusal`]): the world an
    /// `--open` session starts (genesis.rs `HOME`, `PRESET`, `PLANE`, `TOWER`, `GYM`). When not given: My Domain in VR or in
    /// a window (C1, @coordinator-opus), the ball pit with 500
    /// balls headless, as the scripts expect. Only the opener's choice counts: a joiner builds the world its imported record
    /// names, and says so if it was given one (@engine-architect).
    preset: Option<pe_world::preset::Preset>,
    /// `--safe-mode` (the user, 12-01; app.md): this run opens the home's courtyard as shipped, with none of the
    /// player's objects, never opens or saves the home's own files, and falls back to that courtyard again.
    safe_mode: bool,
    /// `--inject-fault-at`: the frame at which this machine injects a deliberate test fault (pe-app's `fault`).
    inject_fault_at: Option<Frame>,
    /// `--arm-fault`: the console's typed `fault` injects that test fault at the next frame.
    arm_fault: bool,
    /// `--arm-kick`: the console's `kick`, `role` and `row` write an admin's entries (pe_app::kick, for test
    /// harnesses).
    arm_kick: bool,
    /// `--slow-frame <ms>`: every simulated frame waits that long, and the console's `slow <ms>` changes it
    /// (pe_app::slowframe; K4's R3').
    slow_frame: Option<u32>,
    /// `--hands <routine|file>`: scripted hands from the start (scripted.rs).
    hands: Option<String>,
    /// `--check-replay`: the opener keeps its final log, and the console's `replay` replays it (pe-app's `replay`).
    check_replay: bool,
    /// `--log`: a file that gets every line the console does, prefixed with the time (pe-app's `log`).
    log: Option<std::path::PathBuf>,
    /// `--watch-shaders`: edited shader files show in the running game ([`watch_shaders`]).
    #[cfg(feature = "shader-reload")]
    watch_shaders: bool,
}

fn options() -> Options {
    let mut o = Options {
        vr: false,
        vr_asked: false,
        window: false,
        headless: false,
        hands: None,
        run_for: None,
        shared: None,
        alone: false,
        listen: std::net::SocketAddr::from(([0, 0, 0, 0], pe_app::address::PORT)),
        advertise: Vec::new(),
        identity: None,
        mcp_pipe: false,
        mcp_http: false,
        agent: Vec::new(),
        agent_name: None,
        drawn_time: None,
        display_delay: Duration::ZERO,
        input_delay: 0,
        range: None,
        preset: None,
        safe_mode: false,
        inject_fault_at: None,
        arm_fault: false,
        arm_kick: false,
        slow_frame: None,
        check_replay: false,
        log: None,
        #[cfg(feature = "shader-reload")]
        watch_shaders: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--vr" => (o.vr, o.vr_asked) = (true, true),
            "--vr-auto" => o.vr = true,
            "--window" => o.window = true,
            "--headless" => o.headless = true,
            "--open" => o.shared = Some(Shared::Open),
            "--alone" => o.alone = true,
            "--join" => {
                let text = args.next().unwrap_or_else(|| usage());
                let addr = pe_app::address::parse_address(&text).unwrap_or_else(|e| fail(&format!("--join: {e}")));
                o.shared = Some(Shared::Join(addr));
            }
            "--listen" => o.listen = args.next().and_then(|a| a.parse().ok()).unwrap_or_else(|| usage()),
            "--advertise" => o.advertise.push(args.next().and_then(|a| a.parse().ok()).unwrap_or_else(|| usage())),
            "--identity" => o.identity = Some(args.next().unwrap_or_else(|| usage()).into()),
            "--mcp-pipe" => o.mcp_pipe = true,
            "--mcp-http" => o.mcp_http = true,
            "--agent-name" => o.agent_name = Some(args.next().filter(|n| !n.is_empty()).unwrap_or_else(|| usage())),
            // The rest of the command line is the agent's.
            "--agent" => o.agent = args.by_ref().collect(),
            "--drawn-time" => o.drawn_time = Some(args.next().and_then(|a| drawn_time(&a)).unwrap_or_else(|| usage())),
            "--simulate-ahead" => {
                let on = match args.next().as_deref() {
                    Some("on") => true,
                    Some("off") => false,
                    _ => usage(),
                };
                pe_app::shown::set_simulate_ahead(on);
            }
            "--display-delay" => {
                let ms = args.next().and_then(|n| n.parse::<f64>().ok()).filter(|ms| *ms >= 0.0);
                o.display_delay =
                    ms.and_then(|ms| Duration::try_from_secs_f64(ms / 1e3).ok()).unwrap_or_else(|| usage());
            }
            "--input-delay" => {
                o.input_delay = args
                    .next()
                    .and_then(|n| n.parse::<u8>().ok())
                    .filter(|n| *n <= pe_app::genesis::MAX_INPUT_DELAY_FRAMES)
                    .unwrap_or_else(|| usage());
            }
            "--preset" => {
                o.preset = Some(match args.next().as_deref() {
                    Some("ball-pit") => pe_world::preset::Preset::BallPit { balls: 500 },
                    Some("plane") => pe_world::preset::Preset::Plane,
                    Some("home") => pe_world::preset::Preset::Home,
                    Some("tower") => pe_world::preset::Preset::Tower,
                    Some("gym") => pe_world::preset::Preset::Gym,
                    Some("mercaz") => pe_world::preset::Preset::Mercaz,
                    _ => usage(),
                })
            }
            "--range" => o.range = Some(args.next().and_then(|n| n.parse().ok()).unwrap_or_else(|| usage())),
            "--safe-mode" => o.safe_mode = true,
            "--arm-fault" => o.arm_fault = true,
            "--arm-kick" => o.arm_kick = true,
            "--slow-frame" => o.slow_frame = Some(args.next().and_then(|a| a.parse().ok()).unwrap_or_else(|| usage())),
            "--hands" => o.hands = Some(args.next().filter(|h| !h.is_empty()).unwrap_or_else(|| usage())),
            "--check-replay" => o.check_replay = true,
            #[cfg(feature = "shader-reload")]
            "--watch-shaders" => o.watch_shaders = true,
            "--log" => o.log = Some(args.next().filter(|p| !p.is_empty()).unwrap_or_else(|| usage()).into()),
            "--inject-fault-at" => {
                o.inject_fault_at =
                    Some(Frame(args.next().and_then(|n| n.parse::<u64>().ok()).unwrap_or_else(|| usage())));
            }
            "--seconds" => {
                let s = args.next().and_then(|n| n.parse::<f64>().ok()).filter(|s| *s > 0.0);
                o.run_for = Some(s.and_then(|s| Duration::try_from_secs_f64(s).ok()).unwrap_or_else(|| usage()));
            }
            _ => usage(),
        }
    }
    o
}

/// `present:<ms>`, `a:<ms>` or `b:<ms>` (milliseconds, may be fractional).
fn drawn_time(arg: &str) -> Option<DrawnTime> {
    let (rule, ms) = arg.split_once(':')?;
    let d = Duration::try_from_secs_f64(ms.parse::<f64>().ok()? / 1e3).ok()?;
    match rule {
        "present" => Some(DrawnTime::Present { l_max: d }),
        "a" => Some(DrawnTime::Extrapolate { l_max: d }),
        "b" => Some(DrawnTime::InterpolateLate { d_render: d }),
        _ => None,
    }
}

/// The blobs of the world being drawn, for the renderer's meshes: one per process, as its renderer is, followed by
/// each session's simulation ([`session::Kept::meshes`]).
fn meshes() -> &'static pe_app::look::MeshStore {
    static MESHES: OnceLock<pe_app::look::MeshStore> = OnceLock::new();
    MESHES.get_or_init(Default::default)
}

/// Players' shaders, one per process as its renderer is: from the blobs of the world being drawn, by the program beside this
/// one, with notes beside the settings.
fn player_shaders() -> &'static pe_app::player_shaders::PlayerShaders {
    use pe_app::player_shaders::{PlayerShaders, Programs, Whose};
    static SHADERS: OnceLock<PlayerShaders> = OnceLock::new();
    SHADERS.get_or_init(|| {
        let notes = pe_app::settings::default_settings_path().ok().map(|p| p.with_file_name("shaders.txt"));
        PlayerShaders::new(meshes().clone(), Programs::here(), notes, Whose::from_env(), settings().clone())
    })
}

/// A presenter drawing by `drawn_time`, showing the simulation's status line (a join's catch-up), in the home's
/// misty light, entering each world from the white void, drawing mesh shapes from the world's blobs and players as
/// the fox.
fn presenter(
    rate: SimRate,
    drawn_time: DrawnTime,
    status: &Arc<StatusLine>,
    fog: &Arc<pe_render::fog::Fog>,
    #[cfg(all(feature = "steam-audio-trial", target_arch = "x86_64", any(windows, target_os = "linux")))] audio: Option<
        &steam_audio::PublishAudio,
    >,
) -> Presenter {
    let display = DisplaySettings { drawn_time, ..DisplaySettings::default() };
    let mut p = Presenter::new(display, EffectSettings::default(), pe_app::look::home_environment(), rate.hz());
    p.set_reveal(Some(pe_app::look::REVEAL_SECS));
    // An Enter's fog closes in over the world drawn before this machine changes domains (session.rs).
    p.set_fog(fog.clone());
    p.set_mesh_source(Arc::new(meshes().clone()));
    // The player's own values of per-player fields, in their own picture (logic.md 7.5).
    p.set_own_looks(pe_app::own_looks::looks);
    // Where this machine's local scripts place objects in the picture.
    p.set_placements(pe_app::local_scripts::placements);
    p.set_face_source(Arc::new(pe_app::picture::Faces::new(meshes().clone(), hidden())));
    p.set_custom_source(Arc::new(player_shaders().clone()));
    // Every player as the fox (render.md 8.5); in a headset you see your own, headless.
    p.set_avatars(true);
    // PE_HAND_SPHERES=1 keeps the hand spheres on the foxes' hands (a debug view).
    p.set_hand_spheres(std::env::var_os("PE_HAND_SPHERES").is_some_and(|v| v == "1"));
    p.set_status(status.clone());
    // The group-tint debug view's groups, from each session's simulation (pe_render::groups).
    p.set_groups(pe_render::groups::slot());
    // The console's `draw latched|simulated` (pe_app::handfeel).
    p.set_own_hands_switch(pe_app::handfeel::console().draw.clone());
    #[cfg(all(feature = "steam-audio-trial", target_arch = "x86_64", any(windows, target_os = "linux")))]
    if let Some(audio) = audio {
        audio.attach(&mut p);
    }
    p
}

/// The console (app.md 4): each line it reads is a command. `quit` is the same request as Ctrl+C: the first one
/// quits gracefully, a second one ends the process at once (console.rs). `fault` fires the test fault `--arm-fault`
/// armed, and is refused without it (pe-app's `fault`). `replay` replays the opener's session from frame 0, with
/// `--check-replay` (`replay` true; pe-app's `replay`). On A, any other line is a joiner's reply code, for the
/// session's hook, which checks it. The thread waits on standard input for the whole run; the process's end ends it.
/// A debug build also takes `panic`, which panics this thread: the test of `--log`'s panic path (tests/console_log.rs).
/// The console's lines, on a thread of its own, for the whole run. A reply code goes to the current opener session's
/// admission (the hidden fallback); `new`, `join <address>`, `enter <address>` and `cancel` ask the session manager (D6), once it runs.
fn read_console(
    replay: bool,
    quit: Arc<Quit>,
    sessions: Arc<OnceLock<session::Asker>>,
    launch: pe_app::launch::Launch,
    data: std::path::PathBuf,
) {
    let read = move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if line == "quit" {
                quit.request_from_app("typed `quit`");
                continue;
            }
            if cfg!(debug_assertions) && line == "panic" {
                panic!("the console's test panic (`panic`, debug builds only)");
            }
            // Undocumented: the menu's New session from the console, for the no-orphan check of a relaunch and a
            // relaunch of a relaunch without a menu press (@coordinator-opus; app.md 4.1).
            if line == "relaunch" {
                pe_app::menu::ask_relaunch(&pe_app::menu::Relaunch::NewSession, !launch.agents_off());
                quit.request_from_app("the console: restarting");
                continue;
            }
            // In-game sessions (app.md 4.1, D6): what the menu's New session, Join, Enter and Cancel do.
            let word = line.split_whitespace().next().unwrap_or_default();
            if line == "new" || line == "cancel" || matches!(word, "join" | "enter" | "travel") {
                let Some(asker) = sessions.get() else {
                    pe_app::err!("pe-app: `{line}` waits for the first session to start");
                    continue;
                };
                if line == "new" {
                    asker.ask(Want::New);
                } else if line == "cancel" {
                    if !asker.ask(Want::Cancel) {
                        pe_app::err!("pe-app: they've let this machine in: the join can't be cancelled now");
                    }
                } else {
                    // By address, the only way in: `join <address>[:port]`, or `enter` to stay in the domain this
                    // machine is in as well (E2), or `travel` to leave it once in the other (T1); the port 24642 when none
                    // is given.
                    let arg = line[word.len()..].trim();
                    // Checked by syntax only: a name is looked up by the session manager, so a slow lookup never
                    // stalls the console (`quit` included; xr-eng's N2).
                    match pe_app::address::parse_target(arg) {
                        Ok(a) => {
                            pe_app::out!("address: asking {a}…");
                            asker.ask(match word {
                                "enter" => Want::EnterAddress(a, None),
                                "travel" => Want::TravelAddress(a, None),
                                _ => Want::JoinAddress(a, None),
                            });
                        }
                        Err(e) => pe_app::err!("pe-app: `{word}` takes an address: {e}"),
                    }
                }
                continue;
            }
            // Join by address (M2): `status <address>` asks a domain for its status card and says what it holds.
            if let Some(arg) = line.strip_prefix("status ") {
                match pe_app::address::parse_address(arg) {
                    Ok(a) => match pe_app::address::query(a, pe_app::address::T_STATUS_WAIT) {
                        Ok(f) => {
                            let c = &f.card;
                            let why = pe_app::address::not_joinable(c, unix_now());
                            pe_app::out!(
                                "status {a}: {} ({}), {} of {} players, admins {}, {} ms; {}",
                                c.label,
                                match c.visibility {
                                    pe_net_crypto::status::Visibility::Lan => "LAN and VPN",
                                    pe_net_crypto::status::Visibility::Internet => "Internet",
                                },
                                c.players,
                                c.max_players,
                                c.admins.join(", "),
                                f.rtt.as_millis(),
                                why.map_or("joinable".to_string(), |w| format!("not joinable: {w}"))
                            );
                        }
                        Err(e) => pe_app::err!("status {a}: {e}"),
                    },
                    Err(e) => pe_app::err!("pe-app: {e}"),
                }
                continue;
            }
            // The domain's access (M2, C12; Q6): `visibility`, or a change (an admin's edit; AccessEdit::on_command).
            if line == "visibility" || line.starts_with("visibility ") {
                match pe_app::address::access() {
                    Some(a) => match a.on_command(&line["visibility".len()..]) {
                        Ok(said) => pe_app::out!("{said}"),
                        Err(e) => pe_app::err!("pe-app: {e}"),
                    },
                    None => pe_app::err!("pe-app: `visibility` needs a session with a member"),
                }
                continue;
            }
            // `friends`, `friend add|remove|hide|confide|unconfide <key>` and `friend name <key> <name>` (crate::friends).
            if let Some(args) = line.strip_prefix("friend").filter(|a| *a == "s" || a.starts_with(' ')) {
                match pe_app::friends::on_command(args.trim(), &data) {
                    Ok(said) => pe_app::out!("{said}"),
                    Err(e) => pe_app::err!("friends: {e}"),
                }
                continue;
            }
            // `online`, and `online on|off`, "Let other players find me" (crate::standing).
            if let Some(args) = line.strip_prefix("online").filter(|a| a.is_empty() || a.starts_with(' ')) {
                match pe_app::standing::on_command(args.trim(), settings()) {
                    Ok(said) => pe_app::out!("{said}"),
                    Err(e) => pe_app::err!("online: {e}"),
                }
                continue;
            }
            // `router`, and `router on|off`, "Ask my router to open the port" (crate::router).
            if let Some(args) = line.strip_prefix("router").filter(|a| a.is_empty() || a.starts_with(' ')) {
                match pe_app::router::on_command(args.trim(), settings()) {
                    Ok(said) => pe_app::out!("{said}"),
                    Err(e) => pe_app::err!("router: {e}"),
                }
                continue;
            }
            // (The Private item) `invite <key>` / `uninvite <key>`: a player named by a key prefix among the invited
            // list and the recent players; the present session writes it at its next frame (crate::invite).
            let invite = line.strip_prefix("invite ").map(|a| (a, true));
            if let Some((arg, on)) = invite.or_else(|| line.strip_prefix("uninvite ").map(|a| (a, false))) {
                let Some(a) = pe_app::address::access() else {
                    pe_app::err!("pe-app: `{line}` needs a session with a member");
                    continue;
                };
                let mut known = a.invited_cached();
                known.extend(
                    pe_app::recent::Recent::load(&data).map(|r| r.list).unwrap_or_default().iter().map(|p| p.key),
                );
                match pe_app::invite::pick(arg, &known) {
                    Ok(k) => {
                        pe_app::invite::ask(k, on);
                        let what = if on { "inviting" } else { "taking back the invite of" };
                        pe_app::out!("{what} {}: queued", pe_app::leave::player(k));
                    }
                    Err(e) => pe_app::err!("pe-app: {e}"),
                }
                continue;
            }
            if line == "replay" {
                if replay {
                    pe_app::replay::request();
                } else {
                    pe_app::err!("pe-app: `replay` is refused: this machine wasn't started with --check-replay");
                }
                continue;
            }
            if line == "hands" || line.starts_with("hands ") {
                match pe_app::scripted::installed() {
                    Some(h) => {
                        if let Err(e) = h.on_command(&line["hands".len()..]) {
                            pe_app::err!("pe-app: {e}");
                        }
                    }
                    None => pe_app::err!("pe-app: `hands` isn't ready yet"),
                }
                continue;
            }
            if line == "spawn" || line.starts_with("spawn ") {
                match pe_app::spawn::installed() {
                    Some(s) => match s.on_command(&line["spawn".len()..]) {
                        Ok(said) => pe_app::out!("{said}"),
                        Err(e) => pe_app::err!("pe-app: {e}"),
                    },
                    None => pe_app::err!(
                        "pe-app: `spawn` needs a session with a member on the plane (the menu's Test course)"
                    ),
                }
                continue;
            }
            // The world's shape limit (the friend test 11-27): `limit`, or `limit shapes <n>` to change it mid-session.
            if line == "limit" || line.starts_with("limit ") {
                match pe_app::spawn::installed() {
                    Some(s) => match s.on_limit(&line["limit".len()..]) {
                        Ok(said) => pe_app::out!("{said}"),
                        Err(e) => pe_app::err!("pe-app: {e}"),
                    },
                    None => pe_app::err!(
                        "pe-app: `limit` needs a session with a member on the plane (the menu's Test course)"
                    ),
                }
                continue;
            }
            // Where cycles of script reads break (logic.md 3.5): `cycles` lists them, `cut <n> [all | default]` pins
            // or clears one, `keep <n>` keeps one this step.
            if line == "cycles" {
                pe_app::out!("{}", pe_app::cycles::on_cycles());
                continue;
            }
            let pin_word =
                |w: &str| line.strip_prefix(w).filter(|a| a.is_empty() || a.starts_with(' ')).map(str::to_owned);
            if let Some((args, keep)) =
                pin_word("cut").map(|a| (a, false)).or_else(|| pin_word("keep").map(|a| (a, true)))
            {
                let said = if keep { pe_app::cycles::on_keep(&args) } else { pe_app::cycles::on_cut(&args) };
                match said {
                    Ok(said) => pe_app::out!("{said}"),
                    Err(e) => pe_app::err!("pe-app: {e}"),
                }
                continue;
            }
            // A test harness's admin verbs (pe_app::kick): `kick`, `role` and `row`, with --arm-kick.
            if let Some((word, args)) = ["kick", "role", "row"]
                .into_iter()
                .find_map(|w| line.strip_prefix(w).filter(|a| a.is_empty() || a.starts_with(' ')).map(|args| (w, args)))
            {
                match pe_app::kick::on_command(word, args) {
                    Ok(said) => pe_app::out!("{said}"),
                    Err(e) => pe_app::err!("pe-app: {e}"),
                }
                continue;
            }
            if line == "fault" {
                match pe_app::fault::on_command(pe_app::fault::armed().as_deref()) {
                    Ok(said) => pe_app::out!("{said}"),
                    Err(e) => pe_app::err!("pe-app: {e}"),
                }
                continue;
            }
            if let Some(arg) = line.strip_prefix("slow").filter(|a| a.is_empty() || a.starts_with(' ')) {
                match pe_app::slowframe::on_command(pe_app::slowframe::armed().as_deref(), arg) {
                    Ok(said) => pe_app::out!("{said}"),
                    Err(e) => pe_app::err!("pe-app: {e}"),
                }
                continue;
            }
            // `groups on|off`: the group-tint debug view (pe_render::groups).
            if let Some(said) = pe_render::groups::on_command(line) {
                match said {
                    Ok(said) => pe_app::out!("{said}"),
                    Err(e) => pe_app::err!("pe-app: {e}"),
                }
                continue;
            }
            // `markers on|off`: the debug markers on objects that draw nothing (pe_render::markers).
            if let Some(said) = pe_render::markers::on_command(line) {
                match said {
                    Ok(said) => pe_app::out!("{said}"),
                    Err(e) => pe_app::err!("pe-app: {e}"),
                }
                continue;
            }
            // `ahead on|off`: VR's simulate-ahead (pe_app::shown, the user's 2026-12-09 option, on by default since
            // 2026-12-21).
            if let Some(said) = pe_app::shown::on_command(line) {
                match said {
                    Ok(said) => pe_app::out!("{said}"),
                    Err(e) => pe_app::err!("pe-app: {e}"),
                }
                continue;
            }
            // `lag on|off`: the lag readout under the frame rate (pe_app::lag).
            if let Some(said) = pe_app::lag::on_command(line) {
                match said {
                    Ok(said) => pe_app::out!("{said}"),
                    Err(e) => pe_app::err!("pe-app: {e}"),
                }
                continue;
            }
            // `resim <part|all> on|off`: the re-sim debug display (pe_app::resimview).
            if let Some(said) = pe_app::resimview::on_command(line) {
                match said {
                    Ok(said) => pe_app::out!("{said}"),
                    Err(e) => pe_app::err!("pe-app: {e}"),
                }
                continue;
            }
            // `hand-mode closed|reach` and `draw latched|simulated` (the headset test's hand feel, pe_app::handfeel).
            if let Some(said) = pe_app::handfeel::console().command(line) {
                match said {
                    Ok(said) => pe_app::out!("{said}"),
                    Err(e) => pe_app::err!("pe-app: {e}"),
                }
                continue;
            }
            pe_app::err!(
                "pe-app: `{line}` isn't a command here: `quit`, `new`, `join <address>`, `cancel`, \
                 `status <address>`, `visibility [invited|friends|anyone|lan on|off|joinable on|off|\
                 browsable on|off]`, `hands <routine|file|stop>`, \
                 `spawn box|sphere|capsule|stack [count]|clear`, `fault` (with --arm-fault), `kick <short key>`, \
                 `role <short key> admin|guest|out|in` or `row <1 to 4> admin|guest` (with --arm-kick), `slow <ms>` (with \
                 --slow-frame), `replay` (--check-replay), `hand-mode closed|reach`, `draw latched|simulated`, \
                 `groups on|off`, `markers on|off` or `lag on|off`"
            );
        }
    };
    if let Err(e) = std::thread::Builder::new().name("pe-console".into()).spawn(read) {
        pe_app::err!("pe-app: the console can't be read ({e}): `quit` and `fault` aren't heard");
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The player's local settings (pe_app::settings), one store for the run: how the game starts
/// (pe_app::launch), voice, the dash's voice controls, world sound, and whose media is hidden.
fn settings() -> &'static pe_app::settings::Settings {
    static SETTINGS: OnceLock<pe_app::settings::Settings> = OnceLock::new();
    SETTINGS.get_or_init(load_settings)
}

/// Whose pictures, sounds and files this player hides, from [`settings`].
fn hidden() -> pe_app::hidden::Hidden {
    pe_app::hidden::Hidden::new(settings().clone())
}

/// The settings file's store; one that doesn't load leaves this run on the defaults.
fn load_settings() -> pe_app::settings::Settings {
    match pe_app::settings::default_settings_path().and_then(|p| pe_app::settings::Settings::load(&p)) {
        Ok((s, skipped)) => {
            for line in skipped {
                pe_app::err!("settings: skipped {line:?}");
            }
            s
        }
        Err(e) => {
            pe_app::err!("settings: not loaded ({e}); using defaults for this run");
            pe_app::settings::Settings::in_memory()
        }
    }
}

fn main() {
    // Not a game at all: the trial of a player's shader, which the game starts (pe_app::shader_trial).
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some(pe_app::shader_trial::FLAG) {
        std::process::exit(pe_app::shader_trial::serve(args.next().as_deref()));
    }
    let mut options = options();
    if options.safe_mode
        && (options.alone || options.preset.is_some() || matches!(options.shared, Some(Shared::Join(_))))
    {
        fail("--safe-mode opens the default home on its own: it excludes --alone, --join and --preset");
    }
    if options.safe_mode {
        options.shared = Some(Shared::Open);
    }
    if options.alone && options.shared.is_some() {
        fail("--alone excludes --open and --join");
    }
    if options.shared.is_none() && !options.alone && !options.headless {
        options.shared = Some(Shared::Open);
    }
    if options.window && (options.vr || options.headless) {
        fail("--window excludes --vr, --vr-auto and --headless");
    }
    // A player's run, not a test's or a tool's: it uses a headset if one is ready, keeps a log, and takes the menu's
    // choices (pe_app::launch).
    let player = !options.headless && !options.alone;
    options.vr |= player && !options.window;
    // `PE_XR_REAL=0` keeps our own tools and test runs out of the headset of a PC someone may be using: the window
    // opens at once and says why, and nothing is tried again (pe-xr's guard; @coordinator-opus).
    let vr_refused = if options.vr { Guard::from_env(true).check().err() } else { None };
    options.vr &= vr_refused.is_none();
    // This build is a trial (pe_app::trial): before anything of the player's is read, it gets a data folder of its own.
    // Only for a player: a tool's run on the same PC would copy the player's data long before they start this build themselves, and then they'd get that old copy.
    let first = player || std::env::var(pe_app::trial::AS_PLAYER).is_ok_and(|v| v.trim() == "1");
    if options.identity.is_none() && !first {
        fail("a run of this test build without a player needs --identity");
    }
    let began =
        options.identity.is_none().then(|| net::real_data_folder().and_then(|real| pe_app::trial::begin(&real)));
    let began = began.transpose().unwrap_or_else(|e| {
        pe_app::err!("{}", pe_app::trial::name());
        pe_app::err!("pe-app: {e}");
        // The console may close with the game, and nothing else has said it.
        if player {
            pe_app::err!("Press Enter to close this.");
            // Without anybody to press it, half a minute.
            if !std::io::stdin().read_line(&mut String::new()).is_ok_and(|n| n > 0) {
                std::thread::sleep(Duration::from_secs(30));
            }
        }
        std::process::exit(2)
    });
    // The run's log (`--log`, pe-app's `log`), before anything else prints: it never overwrites a file. pe-xr's,
    // pe-mcp's and Box3D's lines come through it too, with or without a log. Neither starts a thread.
    if let Some(path) = &options.log {
        if let Err(e) = pe_app::log::open(path) {
            let why = if e.kind() == std::io::ErrorKind::AlreadyExists {
                "it exists, and pe-app never overwrites a log: name a new file".to_string()
            } else {
                e.to_string()
            };
            fail(&format!("the log {} can't be opened: {why}", path.display()));
        }
        pe_app::log::install_panic_hook();
    } else if player {
        let data = pe_app::settings::default_settings_path();
        match data.and_then(|p| pe_app::launch::open_own_log(p.parent().unwrap_or(&p))) {
            Ok(()) => pe_app::log::install_panic_hook(),
            Err(e) => pe_app::err!("pe-app: this run keeps no log: {e}"),
        }
    }
    pe_app::out!("{}", pe_app::trial::name());
    match began {
        Some(pe_app::trial::Began::Copied { files, bytes }) => {
            pe_app::out!(
                "a trial build: it copied {files} files ({bytes} bytes) into a data folder of its own, and leaves the player's as it is"
            );
        }
        Some(_) => pe_app::out!("a trial build: it has a data folder of its own"),
        None => {}
    }
    pe_xr::diag::set_sink(pe_app::log::err_line);
    pe_mcp::host::set_line_sink(pe_app::log::err_line);
    pe_physics::set_warning_sink(pe_app::log::err_line);
    // Before any thread starts (console.rs): Ctrl+C or closing the console quits gracefully.
    let console = Quit::install().unwrap_or_else(|e| {
        pe_app::err!("pe-app: {e}; Ctrl+C ends the process without leaving");
        Quit::new()
    });
    // A loop that makes no progress for 2 s says so in the log (pe_app::stall). Its thread starts after Quit::install,
    // so on unix it inherits the blocked quit signals: a thread started before would take SIGINT or SIGHUP itself,
    // and their default action ends the process at once.
    pe_app::stall::watch(&pe_app::stall::BEATS, pe_app::log::err_line);
    // Others share the world (`--open` or `--join`): the quit then leaves gracefully (app.md 4).
    // Which sources this build came from, and its commit (app.md 4, "The build id").
    pe_app::out!("{}", pe_app::net::source_line());
    // Which pe-sdk scripts build against: PE_SDK, beside the executable, or the source tree (builds::sdk); and which
    // toolchain builds them: a kit's copy beside the executable, or CARGO's (builds::toolchain).
    for line in [pe_app::builds::sdk_line(), pe_app::builds::toolchain_line()] {
        match line {
            Ok(line) => pe_app::out!("{line}"),
            Err(warning) => pe_app::err!("{warning}"),
        }
    }
    // A deliberate test fault on this machine only (M1 demo step 7, pe-app's `fault`), armed before any replica is made.
    // `--check-replay` replays from the genesis record, which only the opener has, and a test fault would replay too.
    if options.check_replay && !matches!(options.shared, Some(Shared::Open)) {
        fail("--check-replay needs --open: only the opener's session starts at frame 0");
    }
    if options.arm_kick {
        pe_app::kick::arm();
        pe_app::out!("pe-app: `kick <short key>` is armed (a test harness's admin kick; not the player-facing kick)");
    }
    if options.check_replay && (options.arm_fault || options.inject_fault_at.is_some()) {
        fail("--check-replay excludes a test fault: the replay would compute the fault again");
    }
    let fault = match (options.inject_fault_at, options.arm_fault) {
        (Some(_), true) => fail("--inject-fault-at and --arm-fault exclude each other"),
        (Some(at), false) => Some(pe_app::fault::Fault::new(at)),
        (None, true) => Some(pe_app::fault::Fault::typed()),
        (None, false) => None,
    };
    if let Some(fault) = fault {
        match pe_app::fault::arm(fault) {
            Ok(line) => pe_app::out!("{line}"),
            Err(e) => fail(&e),
        }
    }
    // The replay costs (pe_replica::costs; the 11-27 test's profiling), armed before any replica is made, as the fault
    // is: the times alone by default, everything with `PE_REPLAY_COSTS=all`, nothing with `0`. The end line's
    // `replay_costs` shows them. They change no state.
    let setting = std::env::var("PE_REPLAY_COSTS").ok();
    match pe_app::world::cost_probe_for(setting.as_deref()) {
        None => pe_app::out!("replay costs: off (PE_REPLAY_COSTS=0)"),
        Some(probe) => {
            if probe.lock().is_ok_and(|p| !p.times_only) {
                pe_app::out!("replay costs: what the physics read too (PE_REPLAY_COSTS=all)");
            }
            pe_app::world::arm_cost_probe(probe);
        }
    }
    // (Regions) On by itself: this game states its parts of a domain with a range, members send each other only what concerns the
    // other, and whoever comes back does so by place (pe_app::genesis::set_parts_only). For tests, `PE_REGIONS=0` leaves all of it off,
    // and `PE_REGIONS=1` the second and third. Everybody in a domain needs the same, or is refused as another build.
    match regions_on(std::env::var("PE_REGIONS").ok().as_deref(), options.range) {
        Regions::On => {
            pe_app::genesis::set_parts_only();
            pe_app::out!("regions: on");
        }
        Regions::Parts => {
            pe_app::genesis::set_states_parts(true);
            pe_app::out!("regions: parts of a domain with a range are stated, no more (PE_REGIONS=1 or --range)");
        }
        Regions::Off => pe_app::out!("regions: off (PE_REGIONS=0)"),
    }
    // `PE_PHYSICS_WORKERS=<n>`: physics worker threads for every replica (pe_app::genesis::set_physics_workers; the
    // re-solve ladder's E2 trial), set before any replica is made. 1 by default; it changes no result.
    if let Some(n) = std::env::var("PE_PHYSICS_WORKERS").ok().and_then(|v| v.trim().parse::<i32>().ok()) {
        let n = pe_app::genesis::set_physics_workers(n);
        pe_app::out!("physics workers: {n} (PE_PHYSICS_WORKERS)");
    }
    // `PE_SKIP_REPLAY_ROOTS=0`: every cut frame, re-stepped or not, takes its root again (E3 off, and the live line's
    // unsigned cuts; pe_app::genesis::set_skip_replay_roots).
    if std::env::var("PE_SKIP_REPLAY_ROOTS").is_ok_and(|v| v.trim() == "0") {
        pe_app::genesis::set_skip_replay_roots(false);
        pe_app::out!("roots at every cut: taken (PE_SKIP_REPLAY_ROOTS=0)");
    }
    // `PE_KEPT_VIEW=0` builds every object of every frame's view, `PE_KEPT_VIEW=check` checks the kept list against that
    // (pe_app::genesis::set_kept_view). Neither changes what is shown.
    match std::env::var("PE_KEPT_VIEW").as_deref().map(str::trim) {
        Ok("0") => {
            pe_app::genesis::set_kept_view(pe_app::genesis::KeptView::Off);
            pe_app::out!("the view: every object built at every frame (PE_KEPT_VIEW=0)");
        }
        Ok("check") => {
            pe_app::genesis::set_kept_view(pe_app::genesis::KeptView::Checked);
            pe_app::out!("the view: checked against one built anew at every frame (PE_KEPT_VIEW=check)");
        }
        _ => {}
    }
    let (sig_thread, sig_check) = pe_app::world::sig_switches();
    if !sig_thread {
        pe_app::out!("signed roots: taken in the step (PE_SIG_THREAD=0)");
    }
    if sig_check {
        pe_app::out!(
            "signed roots: each compared with the step's own, and each world a swap hands over with one built anew (PE_SIG_CHECK=1)"
        );
    }
    // A deliberate slowdown on this machine only (K4's R3'), armed before any replica is made, as the fault is. It changes
    // no state, so `--check-replay` may run with it (the replay waits too).
    if let Some(ms) = options.slow_frame {
        match pe_app::slowframe::arm(ms) {
            Ok(line) => pe_app::out!("{line}"),
            Err(e) => fail(&e),
        }
    }
    let networked = options.shared.is_some();
    let (vr, headless, run_for) = (options.vr, options.headless, options.run_for);
    if vr && headless {
        fail("--vr and --headless exclude each other");
    }
    if let Some(why) = preset_refusal(options.preset, headless) {
        fail(why);
    }
    let started = Instant::now();

    // Each GPU context's backend, adapter and driver, as it is made (render.md 4).
    pe_render::gpu::set_context_log(|d| pe_app::out!("render: {d}"));
    let rate = SimRate::DEFAULT;
    let host = clock::shared();
    let slot = Arc::new(FrameSlot::new());
    if player && !options.mcp_pipe {
        options.mcp_http |= settings().get_bool(pe_app::launch::AGENTS).unwrap_or(pe_app::launch::AGENTS_BY_DEFAULT);
    }
    #[cfg(all(feature = "steam-audio-trial", target_arch = "x86_64", any(windows, target_os = "linux")))]
    let mut audio_trial = steam_audio::AudioTrial::from_env(headless);
    #[cfg(all(feature = "steam-audio-trial", target_arch = "x86_64", any(windows, target_os = "linux")))]
    let audio = audio_trial.as_ref().map(|t| t.publisher(hidden()));
    // In-game voice (AV1) plays through Steam Audio, so it runs only where the trial does. Its thread lasts the whole
    // run, a world alone included, since the console's `new` and `join` can start a shared session later: each
    // networked session hands it that session's voice end (session.rs), and the mic is open only while one does.
    #[cfg(all(feature = "steam-audio-trial", target_arch = "x86_64", any(windows, target_os = "linux")))]
    let audio_settings = settings().clone();
    #[cfg(all(feature = "steam-audio-trial", target_arch = "x86_64", any(windows, target_os = "linux")))]
    let voice = audio_trial.as_mut().and_then(|trial| steam_audio::voice::start(trial, audio_settings.clone()));
    // The dash's voice controls write the store voice reads, only while voice runs.
    #[cfg(all(feature = "steam-audio-trial", target_arch = "x86_64", any(windows, target_os = "linux")))]
    let voice_settings = voice.as_ref().map(|_| audio_settings.clone());
    #[cfg(not(all(feature = "steam-audio-trial", target_arch = "x86_64", any(windows, target_os = "linux"))))]
    let voice_settings: Option<pe_app::settings::Settings> = None;
    #[cfg(all(feature = "steam-audio-trial", target_arch = "x86_64", any(windows, target_os = "linux")))]
    let voice_attach = voice.as_ref().map(steam_audio::voice::Voice::attacher);
    // The world's sound sources (world-model.md 3.2 `Sound`), heard through Steam Audio's mix as voice is, for the
    // whole run.
    #[cfg(all(feature = "steam-audio-trial", target_arch = "x86_64", any(windows, target_os = "linux")))]
    let _world_sound = audio_trial.as_mut().and_then(|trial| {
        use pe_render::mesh::MeshSource;
        // Sound files come from the present world's blobs, as the meshes drawn do.
        let blobs = std::sync::Arc::new(|h: &[u8; 32]| meshes().mesh(&pe_seams::BlobRef(pe_seams::Hash(*h))));
        steam_audio::worldsound::start(trial, audio_settings, blobs)
    });
    #[cfg(not(all(feature = "steam-audio-trial", target_arch = "x86_64", any(windows, target_os = "linux"))))]
    let voice_attach = None;
    #[cfg(all(feature = "steam-audio-trial", target_arch = "x86_64", any(windows, target_os = "linux")))]
    let sound = _world_sound.is_some();
    #[cfg(not(all(feature = "steam-audio-trial", target_arch = "x86_64", any(windows, target_os = "linux"))))]
    let sound = false;
    let agents = pe_app::agents::Agents::default();
    // The VR programs on this PC, for the menu's choice: read, none opened.
    let vr_programs = if player { pe_xr::loader::installed() } else { Default::default() };
    let program = |m: pe_xr::loader::Manifest| pe_app::launch::Program { name: m.name, manifest: m.path };
    let launch = pe_app::launch::Launch::new(pe_app::launch::Started {
        dir: pe_app::settings::default_settings_path().ok().and_then(|p| p.parent().map(std::path::Path::to_path_buf)),
        programs: vr_programs.runtimes.into_iter().take(pe_app::launch::MAX_PROGRAMS).map(program).collect(),
        default: vr_programs.default,
        named: std::env::var_os("XR_RUNTIME_JSON").map(Into::into),
        agents: options.mcp_pipe || options.mcp_http,
        access: agents.clone(),
        sound,
        shaders: pe_app::player_shaders::Whose::from_env() != pe_app::player_shaders::Whose::Nobodys,
        settings: settings().clone(),
    });
    // The local player's hands (app.md 3, step 2): VR's ring while an XR session runs, the desktop hand otherwise.
    let ring = Arc::new(HandRing::new(DEFAULT_WINDOW_NS, VR_PERIOD_NS));
    // The simulation reads hands only up to the newest sample (shown.rs), so pe-xr extrapolates past it for at most
    // its own display period, which a read never needs (xr.md 6.2): the ring's lookahead stays at zero.
    let desktop_hand = Arc::new(DesktopHandFeed::default());
    // The desktop's keys and look (friend-test L4b), which a script's body steps stand in for.
    let desktop_moves = Arc::new(DesktopMoveFeed::default());
    // Scripted hands (scripted.rs) over the desktop hand, and their body steps over the desktop's locomotion: `--hands`
    // or the console's `hands` plays a script.
    let scripted = Arc::new(ScriptedHands::new(slot.clone(), desktop_hand.clone()).with_moves(desktop_moves.clone()));
    if let Some(what) = &options.hands {
        match pe_app::scripted::load(what) {
            Ok(script) => scripted.start(script),
            Err(e) => fail(&format!("--hands: {e}")),
        }
    }
    pe_app::scripted::install(scripted.clone());
    let hands = Arc::new(SwitchedHands::new(ring.clone(), scripted.clone()));
    // The local player's locomotion (friend-test L4b), switched with the hands: the desktop's keys and look (or a
    // script's body steps), and pe-xr's move ring (L4a) while an XR session runs, written each focused display frame.
    let vr_moves = Arc::new(MoveRing::default());
    let moves = Arc::new(SwitchedMove::new(vr_moves.clone(), scripted));
    // B (app.md 3): the display lead the VR sink measures under Shown, for the simulation's shown present.
    let display_lead = Arc::new(pe_app::shown::DisplayLead::default());
    // The window's status line (render.md 8.1): a joiner's "Joining: catching up…", and a swap's steps.
    let status = Arc::new(StatusLine::default());
    if let Some(r) = vr_refused {
        pe_app::err!("pe-app: {r}; the desktop instead");
        status.note(r.reason, NO_VR_NOTE);
    }
    // Before the first renderer: one made earlier would not follow the files.
    #[cfg(feature = "shader-reload")]
    if options.watch_shaders {
        watch_shaders(&status);
    }
    let fog = Arc::new(pe_render::fog::Fog::default());
    // pe-api's ports (app.md 3.1) whenever the replica is pe-world's and this machine has a member: the build thread
    // submits its attestations through their edit queue (@engine-architect). The MCP thread only when a
    // transport is asked for, restarted with each session (D4).
    let mcp_wanted = options.mcp_pipe || options.mcp_http;
    if !mcp_wanted && !options.agent.is_empty() {
        fail("--agent needs --mcp-pipe or --mcp-http");
    }
    if options.agent_name.is_some() && options.agent.is_empty() {
        fail("--agent-name needs --agent, after it: --agent takes the rest of the line");
    }
    // view_capture's queue (api.md 8), served by the headset's loop or the window's, whichever draws. Headless draws
    // nothing, so it has no queue, and pe-api answers view_capture with `capture_unavailable` at once.
    let captures = (mcp_wanted && !headless).then(pe_render::capture_service::CaptureQueue::new);
    // This machine's identity: every session's, so each is the same member. The build service's folder and the
    // menu's files sit beside it.
    let identity =
        options.identity.clone().map_or_else(net::default_identity_path, Ok).unwrap_or_else(|e| fail(&e.to_string()));
    // One player, one running game (M3 A8, 1i): held until the process ends. Before anything of the identity's is read.
    let _identity_held = networked.then(|| match net::hold_identity(&identity, net::IDENTITY_WAIT) {
        Ok(Some(held)) => Some(held),
        Ok(None) => fail(net::IDENTITY_IN_USE),
        Err(e) => {
            // A folder that can't lock files is no reason not to play.
            pe_app::out!(
                "the identity file {} can't be locked ({e}): don't start a second game on it",
                identity.display()
            );
            None
        }
    });
    net::set_sig_boot_file(&identity);
    // Each session's entry log on disk (pe-agree's spill), under the per-user data folder beside the identity. Named
    // before the first session starts, which builds its agreement node (S1 finding 3: named after it, the first
    // session had no spill, and a re-run below what memory keeps lost its change for good).
    pe_app::net::set_spill_root(identity.parent().unwrap_or_else(|| std::path::Path::new(".")));
    let seed = if networked {
        net::identity_seed(&identity)
            .unwrap_or_else(|e| fail(&format!("the identity file {}: {e}", identity.display())))
    } else {
        [0; 32]
    };
    if networked {
        // The player's name (A1), found without asking. Only where it came from is said: logs are shared.
        match pe_app::player_name::find() {
            Some(f) => {
                pe_app::out!("name: from {}", f.source.label());
                pe_app::player_name::set_mine(f.name);
            }
            None => pe_app::out!("name: none found"),
        }
        port_check(options.listen);
        // Who may join the sessions this machine opens: its own last choice, carried over every domain change (the
        // user's bug, 11-29), Anyone until it makes one. The home has a network level of its own.
        let dir = identity.parent().map_or_else(|| std::path::PathBuf::from("."), std::path::Path::to_path_buf);
        let chosen = pe_app::address::load_carried(&dir);
        // (Q6) Whether this machine answers browse requests, and its log of copies taken from it.
        pe_app::serve::load_answers(&dir);
        pe_app::serve::install_log(&dir);
        // (Q6 slice 3b) Browsing other domains without joining them, as this machine.
        pe_app::browsing::install(seed);
        let j = if chosen.joinable { "joinable" } else { "not joinable" };
        let net = chosen.reach.unwrap_or(pe_app::address::NEW_REACH).label();
        let who = chosen.who.label();
        pe_app::out!("address: the domains this machine opens: {j}, for {who}, network {net}; the home has its own");
    }
    let mcp: Option<session::McpOpts> = mcp_wanted.then(|| {
        let (name, agent, pipe, http) =
            (options.agent_name.clone(), options.agent.clone(), options.mcp_pipe, options.mcp_http);
        let file = Some(pe_app::menu::files_dir(&identity).join("mcp.json"));
        Arc::new(move |member| mcp_opts(name.as_deref(), &agent, pipe, http, &file, member)) as session::McpOpts
    });
    let spec = session::Spec {
        listen: options.listen,
        advertise: options.advertise.clone(),
        identity: identity.clone(),
        seed,
        preset: options.preset.unwrap_or(if options.headless && !options.safe_mode {
            pe_world::preset::Preset::BallPit { balls: 500 }
        } else {
            pe_world::preset::Preset::Home
        }),
        safe: options.safe_mode,
        display_delay: options.display_delay,
        input_delay: options.input_delay,
        range: options.range,
        check_replay: options.check_replay,
        mcp,
        agents: agents.clone(),
    };
    let replies: session::Replies = Arc::new(Mutex::new(None));
    // The menu's note about a member's link (app.md 4.1): it dropped, or it closed and New session makes a new invite.
    let link_notes = pe_app::leave::LinkNotes::default();
    // The dash's pose for others (pe_app::dash_pose): the blank outline other players see of an open dash.
    let dash_poses = pe_app::dash_pose::DashPoses::default();
    // A standing desync's notice and choice (pe_app::desync_choice), read by the dash's People page.
    let desync_choice = pe_app::desync_choice::DesyncChoice::default();
    let joining = pe_app::joining::Question::default();
    let kept = session::Kept {
        host: host.clone(),
        slot: slot.clone(),
        hands: hands.clone(),
        moves: moves.clone(),
        display_lead: display_lead.clone(),
        status: status.clone(),
        fog: fog.clone(),
        captures: captures.clone(),
        quit: console.clone(),
        replies: replies.clone(),
        link_notes: link_notes.clone(),
        dash_poses: dash_poses.clone(),
        desync_choice: desync_choice.clone(),
        joining: joining.clone(),
        voice: voice_attach,
        invite: Default::default(),
        meshes: meshes().clone(),
        shaders: Some(player_shaders().clone()),
        away_notes: Default::default(),
        present: true,
        presence: Default::default(),
        away_worlds: Default::default(),
    };
    if networked {
        // This machine's port stays open until the run ends, also between two sessions.
        kept.presence.hold_port();
        pe_app::way::install(kept.presence.clone());
        // Who of this player's friends is online, for the whole run, also between two sessions.
        if let Err(e) = pe_app::standing::install(seed, kept.presence.clone(), settings().clone()) {
            pe_app::err!("friends: no connections to them, so nobody shows as online: {e}");
        }
        // This home's router is asked to let friends in at the same port; not by a run without a player, as a script's.
        let data = identity.parent().unwrap_or_else(|| std::path::Path::new("."));
        if !options.headless
            && let Err(e) = pe_app::router::install(&seed, kept.presence.clone(), settings().clone(), data)
        {
            pe_app::err!("router: it isn't asked to open the port: {e}");
        }
    }
    // The console from now (@coordinator-opus): `quit` ends a joiner that is still waiting.
    let sessions: Arc<OnceLock<session::Asker>> = Arc::new(OnceLock::new());
    let data = identity.parent().map_or_else(|| std::path::PathBuf::from("."), std::path::Path::to_path_buf);
    read_console(options.check_replay, console.clone(), sessions.clone(), launch.clone(), data);
    // The first session (D9, @coordinator-opus): a headless `--join` joins before anything else, and a
    // failure ends the run with exit code 2, as the scripts expect. In VR or a window, `--join` opens a session of
    // this machine's own first and joins in-game, so the display starts at once and the menu shows the join.
    let first_start = match &options.shared {
        None => Start::Alone,
        Some(Shared::Join(addr)) if headless => Start::Join(headless_resolve(*addr)),
        Some(_) => Start::Open,
    };
    if matches!(options.shared, Some(Shared::Join(_))) && options.preset.is_some() {
        pe_app::out!("--preset is ignored when joining: the world is the one the opener's record names");
    }
    // A first join that fails, or (join alignment A7) whose own fold ends its membership, quits the binary.
    let ends = matches!(first_start, Start::Join(_)).then(|| {
        let (quit, quit2) = (console.clone(), console.clone());
        session::Ends {
            join_failed: Box::new(move |why: String| {
                pe_app::err!("pe-app: the join failed: {why}");
                quit.request_from_app("the join failed")
            }),
            removed: Box::new(move |_, why: String| {
                pe_app::err!("pe-app: {why}");
                quit2.request_from_app("removed from the session")
            }),
        }
    });
    // On a thread with a stated stack: a debug build's start is deeper than Windows' 1 MB main thread.
    let first = session::start_first(&spec, &kept, &first_start, ends).unwrap_or_else(|e| fail(&e.to_string()));
    let display_delay = first.display_delay;
    let (first_role, in_home) = (first.role.clone(), first.in_home());
    let presence = kept.presence.clone();
    let manager = session::Manager::spawn(spec, kept, first)
        .unwrap_or_else(|e| fail(&format!("the session manager did not start: {e}")));
    let asker = manager.asker();
    let _ = sessions.set(asker.clone());
    if let (Some(Shared::Join(addr)), false) = (&options.shared, headless) {
        pe_app::out!("joining the domain at {addr} in-game: this machine's own session runs meanwhile");
        asker.ask(Want::JoinAddress((*addr).into(), None));
    }
    // The menu (S3), for a session shared with others: its role follows the manager's (app.md 4.1).
    let data_dir = identity.parent().map_or_else(|| std::path::PathBuf::from("."), std::path::Path::to_path_buf);
    let mut menu_seed = networked.then(|| MenuSeed {
        role: menu_role(&first_role),
        closed: (in_home && !matches!(options.shared, Some(Shared::Join(_)))).then(|| status.clone()),
        files: pe_app::menu::files_dir(&identity),
        asker: asker.clone(),
        link_notes: link_notes.clone(),
        dash_poses: dash_poses.clone(),
        desync_choice: desync_choice.clone(),
        joining: joining.clone(),
        data_dir: data_dir.clone(),
        me: pe_seams::MemberKey(pe_net_crypto::identity::Identity::from_seed(&seed).public()),
        launch: launch.clone(),
        settings: voice_settings.clone(),
    });

    // The quit (app.md 4), run once: by the main thread at the end of the run, or by the console's request. The
    // manager stops the session it runs, in the shutdown's order (crate::session's `Running::stop`).
    let quit_captures = captures.clone();
    let shutdown: Shutdown = Box::new(move || {
        // The voice thread stops and is joined before the audio trial whose bus it feeds.
        #[cfg(all(feature = "steam-audio-trial", target_arch = "x86_64", any(windows, target_os = "linux")))]
        drop(voice);
        #[cfg(all(feature = "steam-audio-trial", target_arch = "x86_64", any(windows, target_os = "linux")))]
        drop(audio_trial);
        close_captures(&quit_captures);
        player_shaders().close();
        // (Q6) Browses end, and their endpoint with them, before the sessions stop.
        if let Some(b) = pe_app::browsing::installed() {
            b.stop();
        }
        // Friends hear goodbye, and the port is the sessions' alone again.
        if let Some(s) = pe_app::standing::installed() {
            s.stop();
        }
        // The router closes the port again.
        if let Some(r) = pe_app::router::installed() {
            r.stop();
        }
        manager.quit();
        // The manager let go of the port as it ended; again here, in case its thread panicked, so a relaunch finds it free.
        presence.release_port();
    });

    if headless {
        // No window and no VR (app.md 4): the world runs until `--seconds` passes or the console asks to quit, and the
        // main thread runs the quit itself, as in VR. The desktop hand has no window to feed it, so no hands move.
        console.poll();
        pe_app::out!("headless: running until --seconds passes, Ctrl+C or a typed `quit`");
        #[cfg(all(feature = "steam-audio-trial", target_arch = "x86_64", any(windows, target_os = "linux")))]
        {
            let render = steam_audio::headless::render_requested();
            if audio.is_some() || render {
                let presenter = presenter(rate, options.drawn_time.unwrap_or_default(), &status, &fog, audio.as_ref());
                steam_audio::headless::run(presenter, &slot, &console, run_for, render);
                console.quitting();
                shutdown();
                console.finished();
                // As every quit path does: a relaunch asked for (the console's `relaunch`) runs now.
                pe_app::menu::relaunch_if_asked();
                return;
            }
        }
        wait_headless(run_for.map(|d| started + d), &console);
        console.quitting();
        shutdown();
        console.finished();
        pe_app::menu::relaunch_if_asked();
        return;
    }

    if vr {
        console.poll();
        hands.use_vr(true);
        moves.use_vr(true);
        let guard = Guard::from_env(true);
        let report = vr::ReportSlot::default();
        // B (render.md 7, app.md 3), when simulate-ahead is on: the world at the moment shown, less the user's delay
        // setting (0 by default). Off (the default, the user 2026-12-09), Present at two simulation frames. The sink
        // follows the switch each drawn frame (`ahead`), unless `--drawn-time` fixed the rule.
        let ahead = options.drawn_time.is_none().then_some(vr::Ahead { delay: display_delay, hz: rate.hz() });
        let drawn_time = options.drawn_time.unwrap_or_else(|| {
            vr::Ahead::rule(
                display_delay,
                rate.hz(),
                pe_app::shown::simulate_ahead().load(std::sync::atomic::Ordering::Relaxed),
            )
        });
        // A joiner started for VR tries again while VR doesn't start or ends (`VR_RETRY_*`): its person may still have
        // the headset off from sending the reply code (@coordinator-opus).
        let mut retries = if matches!(options.shared, Some(Shared::Join(_))) { VR_RETRIES } else { 0 };
        let mut tries = 0;
        // The graphics card's resets of the last minute (render.md 4.1), and whether VR is starting again after one.
        let mut resets: Vec<Instant> = Vec::new();
        let mut after_reset = false;
        // `--vr`, or VR ran and ended: a headset that drops off WiVRn takes its registration with it, and comes back.
        let mut keep_trying = options.vr_asked;
        // The VR program the player chose goes first; if it doesn't open, the PC's own default is tried as if nothing
        // had been chosen (pe_app::launch). One that only found no headset is tried again first at a joiner's next round.
        let mut default_next = false;
        let (mut chosen, dropped) = launch.take_chosen();
        if let Some(line) = dropped {
            pe_app::err!("vr: {line}");
            status.note(line, NO_VR_NOTE);
        }
        loop {
            let drawing = vr::Drawing {
                presenter: presenter(
                    rate,
                    drawn_time,
                    &status,
                    &fog,
                    #[cfg(all(
                        feature = "steam-audio-trial",
                        target_arch = "x86_64",
                        any(windows, target_os = "linux")
                    ))]
                    audio.as_ref(),
                ),
                render: vr::render_settings(std::env::var(vr::ONE_PASS_VAR).ok().as_deref()),
                effects: Box::new(LogEffects),
                captures: captures.clone(),
                report: report.clone(),
                shown: Some(display_lead.clone()),
                ahead,
                // The menu, with the frame-rate counter under the wrist button (pe_app::fps), menu or not.
                ui: with_fps(menu_seed.clone().map(|s| s.ui(&console)), &data_dir, &status),
                // The move feed the drawn rig turns with (locomotion L4c): pe-xr's MoveRing once L4a/L4b wire it, the
                // same Arc the simulation samples.
                // L4c: the sink's drawn rig reads the same ring the simulation does.
                moves: Some(vr_moves.clone()),
            };
            let mut may_start_later = true;
            let using = chosen.clone().filter(|_| !std::mem::take(&mut default_next));
            if using.is_some() {
                launch.trying();
            }
            let discovery: Box<dyn Discovery> = match &using {
                Some(m) => Box::new(FixedManifest(m.clone())),
                None => Box::new(SystemDiscovery),
            };
            let opened = vr::start(&*discovery, &guard, ring.clone(), vr_moves.clone(), slot.clone(), drawing);
            let why = match opened {
                Ok(xr) => {
                    launch.set_headset(true);
                    keep_trying = true;
                    if std::mem::take(&mut after_reset) {
                        status.note("The graphics card reset. The picture is back.", Duration::from_secs(6));
                    }
                    // TODO(pe-render): in VR mode the main thread pumps a window's events and input, the desktop
                    // window draws on the XR device while the session is idle or stopping (xr.md 3.1), and the XR
                    // thread draws the desktop mirror (app.md 1, render.md 10). Until pe-render has that window the
                    // main thread waits here; xr.md 3.3's retry after a lost session comes with it (a joiner's
                    // retry below is the friend test's stand-in).
                    let waited = wait_vr(&xr, run_for.map(|d| started + d), &console);
                    pe_app::out!("vr: {waited:?}; at its end {:?}", xr.stop());
                    launch.set_headset(false);
                    launch.opened();
                    match report.lock().ok().and_then(|mut r| r.take()) {
                        Some(r) => {
                            pe_app::out!("vr display lead (ms): {:?}", r.lead_ms);
                            pe_app::out!("display (vr, {drawn_time:?}): {:?}", r.render);
                        }
                        None => pe_app::out!("display (vr): no report (the XR thread has not ended)"),
                    }
                    if waited == XrWait::Running || console.requested() {
                        console.quitting();
                        shutdown();
                        console.finished();
                        // After the XR thread stopped (the session and instance gone) and the quit closed the port.
                        pe_app::menu::relaunch_if_asked();
                        return;
                    }
                    if matches!(waited, XrWait::Ended(e) if e.card_reset) {
                        resets.retain(|t| t.elapsed() < VR_RESETS_WITHIN);
                        resets.push(Instant::now());
                        // Anyone's VR comes back after a reset, as a joiner's does: the runtime and the driver may take a
                        // while. If the card resets each time, the window is next.
                        after_reset = resets.len() <= VR_RESETS_BEAR;
                        (tries, retries) = if after_reset { (0, VR_RETRIES) } else { (0, 0) };
                        "the graphics card reset".to_string()
                    } else {
                        "the VR session ended".to_string()
                    }
                }
                Err(why) => {
                    if let Some(m) = using {
                        let absent = matches!(why, vr::NotStarted::NotOpened(pe_xr::open::NotOpened::HeadsetAbsent));
                        default_next = !pe_xr::loader::is_default(&m);
                        let line = launch.chosen_failed(&m, absent, default_next);
                        pe_app::err!("vr: {line} ({why})");
                        status.note(line, NO_VR_NOTE);
                        if !absent {
                            chosen = None;
                        }
                        if default_next {
                            continue;
                        }
                    }
                    launch.opened();
                    may_start_later = why.may_start_later();
                    why.to_string()
                }
            };
            vr_moves.clear();
            let over = run_for.is_some_and(|d| started.elapsed() >= d);
            if tries >= retries || !(may_start_later || keep_trying) || over || console.requested() {
                pe_app::err!("pe-app: {why}; the desktop instead");
                if !may_start_later {
                    pe_app::err!(
                        "pe-app: to play in VR, connect the headset (WiVRn: put it on and connect), then start pe-app again"
                    );
                    pe_app::err!("pe-app: with --vr, a joiner keeps trying VR until the headset is there");
                    status.note("No headset found. To play in VR, connect it, then start PE again.", NO_VR_NOTE);
                }
                break;
            }
            tries += 1;
            pe_app::err!(
                "pe-app: {why}; trying VR again in {} s ({tries} of {retries}): put the headset on, or type quit",
                VR_RETRY_EVERY.as_secs()
            );
            let again = Instant::now() + VR_RETRY_EVERY;
            while Instant::now() < again && !console.requested() {
                std::thread::sleep(Duration::from_millis(100));
            }
            if console.requested() {
                console.quitting();
                shutdown();
                console.finished();
                // A relaunch asked for while VR is retried (the console's `relaunch`) runs now, as on every quit path.
                pe_app::menu::relaunch_if_asked();
                return;
            }
        }
        hands.use_vr(false);
        moves.use_vr(false);
        vr_moves.clear();
    }

    // A request during VR, or before the window: quit now. Otherwise a request runs the quit on its own thread.
    if let Some(now) = console.arm(shutdown) {
        now();
        console.finished();
        pe_app::menu::relaunch_if_asked();
        return;
    }
    let cfg = DesktopConfig {
        title: pe_app::trial::name(),
        size: [1280, 720],
        present_mode: pe_render::wgpu::PresentMode::Fifo,
        vertical_fov: 1.0,
        clock: host,
        presenter: presenter(
            rate,
            options.drawn_time.unwrap_or_default(),
            &status,
            &fog,
            #[cfg(all(feature = "steam-audio-trial", target_arch = "x86_64", any(windows, target_os = "linux")))]
            audio.as_ref(),
        ),
        render: RenderSettings::default(),
        hand: DesktopHandSettings::default(),
        eye: RigPose { position: [0.0, 1.4, 0.0], orientation: [0.0, 0.0, 0.0, 1.0] },
        // What is left of the run after VR, never zero, which the window would take as no time at all.
        run_for: run_for.map(|d| d.saturating_sub(started.elapsed()).max(Duration::from_millis(1))),
        // A test aid: PE_WINDOW_SNAPSHOT=<png path> saves the window's own frame (read back, never a screen capture)
        // 4 s into the run, the menu included.
        snapshot: std::env::var_os("PE_WINDOW_SNAPSHOT").map(|p| (Duration::from_secs(4), p.into())),
        captures: captures.clone(),
        // The menu, if VR didn't take it (a run in the window, or VR that ended), with the frame-rate counter at the top
        // of the window (pe_app::fps), menu or not.
        ui: with_fps(menu_seed.take().map(|s| s.ui(&console)), &data_dir, &status),
        menu_hint: Some(launch.menu_hint()),
        moves: Some(desktop_moves),
        walk: Default::default(),
        on_frame: Some(pe_app::local_scripts::display_frame),
    };
    // The window, its surface and its GPU context are made on this thread, one context at a time (app.md 4): the XR
    // thread has dropped its own context before `wait` answers.
    let window = run_desktop(cfg, slot, desktop_hand, Box::new(LogEffects));
    report_window(window);
    match console.take() {
        Some(shutdown) => {
            shutdown();
            console.finished();
            pe_app::menu::relaunch_if_asked();
        }
        // A console request is running the quit, and ends the process when it is done; if it hasn't within the leave's
        // longest bound (a panic in it), end the process here.
        None => {
            let done = console.wait_quit(REQUEST_QUIT_LIMIT);
            if !done {
                pe_app::err!("pe-app: the console's quit did not finish; ending now");
            }
            pe_app::net::end_spills();
            std::process::exit(if done { 0 } else { EXIT_INTERRUPTED });
        }
    }
}

/// A joiner started for VR tries VR again this often, and this many times (3 minutes), before the desktop: while it
/// doesn't start (no headset yet), or after its session ends (@coordinator-opus).
const VR_RETRY_EVERY: Duration = Duration::from_secs(5);
const VR_RETRIES: u32 = 36;
/// VR starts again after a graphics card reset, unless there were more than [`VR_RESETS_BEAR`] within this long.
const VR_RESETS_WITHIN: Duration = Duration::from_secs(60);
const VR_RESETS_BEAR: usize = 3;
/// How long the window says why it opened instead of VR.
const NO_VR_NOTE: Duration = Duration::from_secs(15);

/// VR's wait (app.md 4): until the session ends, `--seconds` passes or the console asks to quit, in short slices so a
/// request is seen within one.
fn wait_vr(xr: &vr::XrThread, deadline: Option<Instant>, console: &Quit) -> XrWait {
    const SLICE: Duration = Duration::from_millis(100);
    loop {
        let left = deadline.map_or(SLICE, |t| t.saturating_duration_since(Instant::now()).min(SLICE));
        let waited = xr.wait(left);
        let over = deadline.is_some_and(|t| Instant::now() >= t);
        if waited != XrWait::Running || over || console.requested() {
            return waited;
        }
    }
}

/// Headless's wait (app.md 4): until `deadline` passes or the console asks to quit, in short slices so a request is
/// seen within one. Without a deadline it waits for the console alone.
fn wait_headless(deadline: Option<Instant>, console: &Quit) {
    const SLICE: Duration = Duration::from_millis(100);
    while !console.requested() {
        let left = deadline.map_or(SLICE, |t| t.saturating_duration_since(Instant::now()).min(SLICE));
        if left.is_zero() {
            return;
        }
        std::thread::sleep(left);
    }
}

/// What the world's history calls the agent: `--agent-name` if given, else the command's first word as a file stem
/// (`claude` for `tools/claude.exe`, and for `C:\tools\claude.exe` on Windows only, where a backslash
/// separates path components; `cmd` for `cmd /c start ... claude`).
fn harness_name(name: Option<&str>, command: &[String]) -> Option<String> {
    if let Some(n) = name {
        return Some(n.to_owned());
    }
    command.first().map(|c| {
        let stem = std::path::Path::new(c).file_stem().map(|s| s.to_string_lossy().into_owned());
        stem.unwrap_or_else(|| c.clone())
    })
}

/// pe-mcp's options: the transports asked for, and the agent's command line and grant. The agent acts for this
/// machine's member, as an agent (pe-world's `Actor::Agent`), named by `--agent-name` or else its command.
fn mcp_opts(
    agent_name: Option<&str>,
    agent: &[String],
    pipe: bool,
    http: bool,
    connection_file: &Option<std::path::PathBuf>,
    member: MemberKey,
) -> HostOpts {
    let harness = harness_name(agent_name, agent);
    let producer = Producer { kind: ProducerKind::Agent, harness, principal: None, requested_by: None };
    let mut opts = HostOpts::new(Grant { member: MemberId::from(member), producer, confirm: false });
    opts.pipe = pipe;
    opts.http = http;
    opts.cmd = agent.to_vec();
    // With no `--agent`, the endpoint and a token go to a file for an agent started by hand (the friend test 11-27:
    // the user's own agent drives the running game): `mcp.json` in the menu's folder beside the identity file.
    if agent.is_empty() && http {
        opts.connection_file = connection_file.clone();
    }
    opts
}

/// Refuses any capture still waiting, so an agent's view_capture doesn't hold the MCP thread, and with it the quit,
/// until its deadline; the queue stays closed, so a later order is refused at once. At the end of a run nothing draws
/// any more by then. On a console request the window may still draw while the quit runs, but it serves no capture
/// after this.
fn close_captures(captures: &Option<Arc<pe_render::capture_service::CaptureQueue>>) {
    if let Some(q) = captures {
        q.close();
    }
}

fn report_window(window: Result<DesktopReport, ContextError>) {
    match window {
        Ok(r) => {
            pe_app::out!("window: {} frames on {}, {} skipped", r.frames, r.adapter, r.skipped);
            if r.resets > 0 {
                pe_app::out!("window: the graphics card reset {} times", r.resets);
            }
            if let Some(d) = &r.render {
                pe_app::out!("display (desktop): {d:?}");
            }
        }
        Err(e) => pe_app::err!("window: {e:?}"),
    }
}

/// (Regions) How much of regions this game uses.
#[derive(Debug, PartialEq, Eq)]
enum Regions {
    Off,
    /// It states its parts of a domain with a range, without which nobody can join there.
    Parts,
    On,
}

/// All of it unless `PE_REGIONS` says less. Whoever opens a world with `--range` states parts in any case.
fn regions_on(told: Option<&str>, range: Option<u32>) -> Regions {
    match told.map(str::trim) {
        Some("0") if range.is_none_or(|n| n == 0) => Regions::Off,
        Some("0" | "1") => Regions::Parts,
        _ => Regions::On,
    }
}

/// Why `--preset` is refused, if it is: only headless runs (tests and tools) choose a world with it. A player opens the
/// others from the menu (the user, 2026-12-22: "no more separate launch options for launching into those worlds"). The
/// home is what a player's run opens anyway, so naming it is no error. The gym, the physics-based player's test world, is
/// for our own tests in a headset, and no menu lists it.
fn preset_refusal(preset: Option<pe_world::preset::Preset>, headless: bool) -> Option<&'static str> {
    use pe_world::preset::Preset;
    match preset {
        None | Some(Preset::Home | Preset::Gym) => None,
        Some(_) if headless => None,
        Some(_) => Some(
            "the game starts in your home now, so --preset is only for --headless runs. Start it without --preset, then \
             open the test course or the tower game from the menu, on the page that lists domains",
        ),
    }
}

/// `--watch-shaders` (render.md 6.1): each saved shader file shows in this game within about a second, or the console
/// and a warning, in the headset too, say what is wrong with it, for as long as it is.
#[cfg(feature = "shader-reload")]
fn watch_shaders(status: &Arc<StatusLine>) {
    use pe_render::reload::{Report, SOURCE_DIR, watch};
    /// The warning's name on the status line.
    const MISTAKE: &str = "shaders";
    let status = status.clone();
    let say = move |r| match r {
        Report::Swapped { after } => {
            pe_app::out!("shaders: reloaded in {} ms", after.as_millis());
            status.set_warning(MISTAKE, None);
            status.note("Shaders reloaded.", Duration::from_secs(2));
        }
        Report::Refused { error } => {
            pe_app::err!("shaders: the ones before stay: {error}");
            let first = error.lines().next().unwrap_or_default();
            let line = format!("Shader mistake: {}", first.chars().take(120).collect::<String>());
            status.set_warning(MISTAKE, Some(&line));
        }
    };
    match watch(std::path::Path::new(SOURCE_DIR), say) {
        Ok(()) => pe_app::out!("shaders: watching {SOURCE_DIR}"),
        Err(e) => fail(&format!("--watch-shaders: {e}")),
    }
}

fn usage() -> ! {
    fail(
        "usage: pe-app [--vr | --window | --headless] [--seconds <n>] [--open | --join <invite>] [--listen <addr>] \
         [--alone] [--advertise <addr>]... [--identity <path>] [--drawn-time present:<ms>|a:<ms>|b:<ms>] [--simulate-ahead on|off] [--display-delay <ms>] [--input-delay <0-5>] [--range <cells>] [--safe-mode] [--mcp-pipe] \
         [--mcp-http] [--arm-fault | --inject-fault-at <frame>] [--slow-frame <ms>] [--check-replay] [--hands <routine|file>] [--log <file>] \
         [--agent-name <name>] [--agent <command> <args>...]",
    )
}

fn fail(msg: &str) -> ! {
    pe_app::err!("pe-app: {msg}");
    std::process::exit(2)
}

#[cfg(test)]
mod tests {
    use super::{Regions, harness_name, preset_refusal, regions_on};

    /// Players set nothing, and have regions.
    #[test]
    fn regions_are_on_unless_a_test_says_otherwise() {
        for told in [None, Some(""), Some("2"), Some(" 2 ")] {
            assert_eq!(regions_on(told, None), Regions::On, "{told:?}");
        }
        assert_eq!(regions_on(Some("1"), None), Regions::Parts);
        assert_eq!((regions_on(Some("0"), None), regions_on(Some("0"), Some(0))), (Regions::Off, Regions::Off));
        assert_eq!(
            regions_on(Some("0"), Some(2)),
            Regions::Parts,
            "whoever opens a world with a range states its parts"
        );
    }

    /// A player's run never starts in another world than the home; a headless one still chooses.
    #[test]
    fn only_a_headless_run_takes_another_preset() {
        use pe_world::preset::Preset;
        for p in [Preset::BallPit { balls: 500 }, Preset::Plane, Preset::Tower, Preset::Mercaz] {
            assert!(preset_refusal(Some(p), false).is_some_and(|w| w.contains("from the menu")), "{p:?}");
            assert_eq!(preset_refusal(Some(p), true), None, "{p:?}");
        }
        assert_eq!((preset_refusal(None, false), preset_refusal(Some(Preset::Home), false)), (None, None));
        assert_eq!(preset_refusal(Some(Preset::Gym), false), None, "our own test world, which no menu lists");
    }

    #[test]
    fn the_agent_is_named_by_agent_name_or_else_by_its_command() {
        let line = |s: &str| s.split(' ').map(str::to_owned).collect::<Vec<_>>();
        let through_cmd = line("cmd /c start Claude /wait claude");
        assert_eq!(harness_name(None, &through_cmd).as_deref(), Some("cmd"));
        assert_eq!(harness_name(Some("claude"), &through_cmd).as_deref(), Some("claude"));
        assert_eq!(harness_name(None, &line("tools/claude.exe --verbose")).as_deref(), Some("claude"));
        // A backslash separates path components only on Windows (tier 2 run 44331596600 failed elsewhere).
        if cfg!(windows) {
            assert_eq!(harness_name(None, &line(r"C:\tools\claude.exe --verbose")).as_deref(), Some("claude"));
        }
        assert_eq!(harness_name(None, &[]), None);
    }
}
