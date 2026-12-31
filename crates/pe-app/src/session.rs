//! In-game sessions (app.md 4.1; design d3 on @item:primordial-engine/pe-app-join-and-start-a-new-session-inside-the-r,
//! approved by @design-reviewer): Join and New session happen inside the running process, so VR never closes.
//!
//! - **What a session is:** everything one world needs and nothing the process keeps. That is the endpoint (pe-net's
//!   thread and socket), agreement, the replica with its script runner, the simulation thread with pe-diverge, pe-api's
//!   ports, the build service, the spawn worker and MCP. [`start`] builds one as main.rs used to at start-up, in the same
//!   order; [`Running::stop`] stops it in the shutdown's order (app.md 4), each step with a bound.
//! - **What the process keeps** ([`Kept`]): the frame slot, the input rings, the display lead, the status line, the
//!   capture queue and the console. A new world goes into the same frame slot after `FrameSlot::begin_world`, and the
//!   presenter starts over at its first view (render.md 3).
//! - **The network and agreement** see what they saw at a relaunch: the same identity, a new endpoint, new connections,
//!   a new chain nonce and a new replica.

use pe_net::mux::Mux;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pe_net_crypto::identity::{Invite, Reply};
use pe_render::notices::StatusLine;
use pe_render::present::{FrameSlot, WorldStart};
use pe_replica::ScriptRunner;
use pe_replica::logic::LogicRunner;
use pe_seams::{FrameClock, LineId, MemberKey, MoveFeed, SimRate};

use crate::api::{self, Ports};
use crate::builds::{self, BuildThread, Builder};
use crate::clock::{HostClock, LocalClock};
use crate::console::Quit;
use crate::home::versions::Version;
use crate::join::T_JOIN;
use crate::local::{SwitchedHands, chain_nonce};
use crate::net::{self, Endpoint, OpenParams, WakeLater};
use crate::shipped::Shipped;
use crate::sim::{self, Budget, Sim, SimThread};
use crate::standin::SoloAgreement;

/// The simulation thread's least stack (app.md 1), raised to what the session's script runner needs.
pub const SIM_STACK: usize = 4 << 20;
/// The stack of a thread that starts sessions ([`start_with`]): the first one ([`start_first`]) and the manager's,
/// which starts every later one. A debug build's start reaches about 1.1 MB deep (`start_with`'s own frame is about
/// 630 KB), past Windows' 1 MB main thread, where it overflowed (@provenance-eng's bisect, 2026-12-09). 8 MB states the
/// margin for both builds; the platform commits only the pages a thread touches.
pub const SESSION_STACK: usize = 8 << 20;
/// A new world's seed, until configuration names the world (app.md 4, step 1).
pub const WORLD_SEED: u64 = 0;
/// The world's name as pe-api reports it, until the invite or the configuration names it (api.md 5.1).
pub const WORLD_NAME: &str = "M1 ball pit";
/// The joiner's wait for the opener's welcome, while the opener answers at all ([`net::NO_ANSWER`]).
pub const JOIN_TIMEOUT: Duration = Duration::from_secs(300);
/// How long an invite stays valid.
pub const INVITE_VALID: Duration = Duration::from_secs(3600);
/// A session's `T_join`, the age past which an opener fails a join that took no step: [`T_JOIN`].
#[cfg(not(test))]
const SESSION_T_JOIN: Duration = T_JOIN;
/// In tests, [`T_JOIN`] plus 60 s, the margin net.rs's `scripted_join` calls `LOADED`: under pe-app's parallel release
/// run on a loaded machine, a joiner's step took more than 30 s, and the opener refused it ("the join took no step for
/// 30 s", @integrator-13's timing-l2-p2.log, two rows). No session test exercises the cut itself; join.rs and net.rs
/// do, with their own `T_join` (@coordinator-opus's ruling (a), 2026-12-03).
#[cfg(test)]
const SESSION_T_JOIN: Duration = Duration::from_secs(T_JOIN.as_secs() + 60);

/// The stop's bounds (design d3 section 2, M1): past one, the thread is left behind, named, and the stop goes on.
pub const SPAWN_STOP: Duration = Duration::from_secs(6);
/// The Index's reader's bound in the stop: one read, which pe-api refuses once its ports are closed.
pub const INDEX_STOP: Duration = Duration::from_secs(2);
/// The Archive's worker's: it may be in a long read or a collider's work, which then ends by itself.
pub const ARCHIVE_STOP: Duration = Duration::from_secs(2);
pub const MCP_STOP: Duration = Duration::from_secs(3);
pub const ATTESTER_STOP: Duration = Duration::from_secs(3);
/// After the leave's own bound (5-15 s, `crate::leave`), for the simulation thread to end.
pub const SIM_STOP: Duration = Duration::from_secs(3);
/// How long a new session tries to bind the port the last one let go of, before it takes another (D8).
pub const REBIND_WAIT: Duration = Duration::from_secs(2);

/// What a session starts as.
#[derive(Clone, Debug)]
pub enum Start {
    /// A session of this machine's own (`--open`, New session, Leave): My Domain when the spec's preset is the home
    /// (C1, the default in VR and in a window), else the preset's world.
    Open,
    /// [`Start::Open`], with My Domain's scripts held back ([`crate::held`]).
    WithoutScripts,
    /// The built-ins (crate::mydomain::BUILTINS): a session of this machine's own on the home's scenery with the
    /// objects that ship with the game, a sandbox that never saves (the user's ruling, 11-28).
    Builtins,
    /// A world that comes with the game ([`crate::shipped`]): a session of this machine's own, fresh, never saved.
    Shipped(Shipped),
    /// A saved version of a domain ([`crate::home::versions`]): a session of its own, saved in that version's folder. Not
    /// the home, which stays as it is.
    Saved(Version),
    /// Join the session this invite names.
    Join(Invite),
    /// The world alone, with no session (`--alone`, tests).
    Alone,
}

/// The process's options every session takes (the command line, until configuration lands).
#[derive(Clone)]
pub struct Spec {
    pub listen: SocketAddr,
    pub advertise: Vec<SocketAddr>,
    /// This machine's identity file, and its seed.
    pub identity: PathBuf,
    pub seed: [u8; 32],
    /// The world an opened session starts (`--preset`); a joiner builds the record's.
    pub preset: pe_world::preset::Preset,
    /// `--safe-mode`: every session this machine opens on the home preset is the courtyard as shipped, with none of the
    /// player's objects, and the home's files are never opened (crate::home), so a home that is itself what's broken
    /// can't stop the start, and nothing done there is saved.
    pub safe: bool,
    /// The session delay an opened session records (`--display-delay`); a joiner takes the record's.
    pub display_delay: Duration,
    /// The world's input delay an opened session records (`--input-delay`, frames); a joiner takes the record's.
    pub input_delay: u8,
    /// (Regions) How small something may look in a world other than a home that this machine opens (`--range`, for tests, which says it in cells), thousandths of a degree; 0 for no
    /// limit. `None`: as in any new domain ([`crate::genesis::new_range`]). A joiner has it with the world.
    pub range: Option<u32>,
    /// `--check-replay`: the first session only (D5).
    pub check_replay: bool,
    /// MCP's options for this machine's member, if a transport is asked for (D4: restarted with each session).
    pub mcp: Option<McpOpts>,
    /// The run's agent access, which starts and stops the MCP threads ([`crate::agents`]).
    pub agents: crate::agents::Agents,
}

/// MCP's options for a member: the transports, the agent's command line and its grant.
pub type McpOpts = Arc<dyn Fn(MemberKey) -> pe_mcp::host::HostOpts + Send + Sync>;

/// What the process keeps across sessions (design d3 section 1).
#[derive(Clone)]
pub struct Kept {
    pub host: HostClock,
    pub slot: Arc<FrameSlot>,
    pub hands: Arc<SwitchedHands>,
    pub moves: Arc<dyn MoveFeed>,
    pub display_lead: Arc<crate::shown::DisplayLead>,
    pub status: Arc<StatusLine>,
    /// (E2) The fog that closes in before an Enter's switch, which the presenter draws (render.md 6).
    pub fog: Arc<pe_render::fog::Fog>,
    /// view_capture's queue, served by the headset or the window; `None` headless.
    pub captures: Option<Arc<pe_render::capture_service::CaptureQueue>>,
    pub quit: Arc<Quit>,
    /// Where the console's reply codes go: the current opener session's admission (the hidden fallback).
    pub replies: Replies,
    /// The menu's note about a member's link (app.md 4.1), which each session's simulation writes; a new session
    /// starts with none.
    pub link_notes: crate::leave::LinkNotes,
    /// The dashes' poses for others (crate::dash_pose), which each session's simulation sends and receives; a new
    /// session starts with no one's.
    pub dash_poses: crate::dash_pose::DashPoses,
    /// A standing desync's view for the dash and the player's takes (crate::desync_choice), which each session's
    /// simulation reads and writes; a new session starts with none.
    pub desync_choice: crate::desync_choice::DesyncChoice,
    /// The admins' question before two histories are joined (crate::joining), as the dash shows it.
    pub joining: crate::joining::Question,
    /// In-game voice (AV1), where it runs: the process's voice thread, which each networked session hands its voice
    /// end at its start and takes back first thing at its stop.
    pub voice: Option<VoiceAttach>,
    /// The running opener's current invite, if one runs: its inviter replaces each one used with a fresh one (joins at
    /// n >= 3), and the menu reads the role's invite through it ([`Asker::view`]).
    pub invite: CurrentInvite,
    /// The blobs of the world being drawn, for the renderer's meshes: each session's simulation points it at its
    /// world's store.
    pub meshes: crate::look::MeshStore,
    /// Players' shaders here, which each session's API reads and commits through (api.md 7.2).
    pub shaders: Option<crate::player_shaders::PlayerShaders>,
    /// (Q10) The present domain's status line's note on the domains connected in the background, which the manager
    /// writes ([`sim::AwayNotes`]).
    pub away_notes: sim::AwayNotes,
    /// Whether the sessions started with this are present: drawn, fed this machine's hands and locomotion, and served
    /// by the dash (its services installed, B4). `false` for a domain connected in the background ([`Kept::away`]).
    pub present: bool,
    /// Where this machine's player is present (`crate::address`, "Present at"): every networked session's card names
    /// the present one's port, and the present one's card is what the card keeper answers with.
    pub presence: Arc<crate::address::Presence>,
    /// (T1) The domains connected in the background, for My Domain's page: kept by the manager, read by every session's
    /// page, so the present one can browse them and take out from them.
    pub away_worlds: crate::mydomain::AwayWorlds,
    /// The running session's pe-api state, for a test to read whose links are up ([`crate::api::ApiShared::here`]).
    #[cfg(test)]
    pub api: Arc<Mutex<Option<Arc<crate::api::ApiShared>>>>,
    /// (B8) The running session's pe-api, for a test to edit its world as this machine's member.
    #[cfg(test)]
    pub world: Arc<Mutex<Option<Arc<dyn pe_seams::world_api::WorldApi>>>>,
    /// A test's quit bound for each session's simulation ([`Sim::with_leave_wait`]); `None` follows the link.
    #[cfg(test)]
    pub leave_wait: Option<Duration>,
}

impl Kept {
    /// What a domain connected in the background starts with (domain browser M2, B1): a frame slot, status line, dash
    /// state and invite slot of its own that nothing draws or reads, no hands and no locomotion (absent), and no
    /// captures; its voice end is kept, not handed to the voice thread. It shares the host clock and the quit. Its
    /// session builds the dash's services but installs none, and its simulation takes none of the console's asks and
    /// beats no stall watch ([`Kept::present`]).
    pub fn away(&self) -> Kept {
        let none: Arc<dyn pe_seams::HandFeed> = Arc::new(Absent);
        Kept {
            host: self.host.clone(),
            slot: Arc::new(FrameSlot::new()),
            hands: Arc::new(SwitchedHands::new(none.clone(), none)),
            moves: Arc::new(Absent),
            display_lead: Arc::new(crate::shown::DisplayLead::default()),
            status: Arc::new(StatusLine::default()),
            fog: Default::default(),
            captures: None,
            quit: self.quit.clone(),
            replies: Arc::new(Mutex::new(None)),
            link_notes: Default::default(),
            dash_poses: Default::default(),
            desync_choice: Default::default(),
            joining: Default::default(),
            // The voice thread's attacher: this session keeps its voice end, and hands it over only when present.
            voice: self.voice.clone(),
            invite: Default::default(),
            meshes: Default::default(),
            shaders: self.shaders.clone(),
            away_notes: Default::default(),
            present: false,
            presence: self.presence.clone(),
            away_worlds: self.away_worlds.clone(),
            #[cfg(test)]
            api: Default::default(),
            #[cfg(test)]
            world: Default::default(),
            #[cfg(test)]
            leave_wait: self.leave_wait,
        }
    }
}

/// No hand and no locomotion: a domain connected in the background has none of this machine's input.
struct Absent;

impl pe_seams::HandFeed for Absent {
    fn hand_at(&self, _: pe_seams::Hand, _: pe_seams::HostTime) -> Option<pe_seams::HandInput> {
        None
    }
}

impl MoveFeed for Absent {
    fn move_at(&self, _: pe_seams::HostTime) -> Option<pe_seams::MoveInput> {
        None
    }
}

impl Kept {
    /// What a session's simulation shows itself to with this `Kept` (B2): the process's, while present.
    pub fn presentation(&self) -> sim::Presentation {
        sim::Presentation {
            present: self.present,
            slot: self.slot.clone(),
            hands: self.hands.clone(),
            moves: self.moves.clone(),
            shown: self.display_lead.clone(),
            status: self.status.clone(),
            link_notes: self.link_notes.clone(),
            dash_poses: self.dash_poses.clone(),
            desync_choice: self.desync_choice.clone(),
            joining: self.joining.clone(),
            meshes: self.meshes.clone(),
            lag: self.present.then(crate::lag::readout),
            groups: self.present.then(pe_render::groups::slot),
            resim: self.present.then(crate::resimview::board),
            slow_frame: if self.present { crate::slowframe::armed() } else { None },
            away_notes: self.away_notes.clone(),
        }
    }
}

/// How long an entered domain's switch waits for a simulation to take its new presentation: it takes it at its next pass, but a long one
/// (an import's, a re-run's) can hold it (@engine-architect's read).
const ENTER_WAIT: Duration = Duration::from_secs(10);

/// How long opening the home waits for the home still being left ([`Leaves::home_left`]) before it cuts that leave short:
/// a leave takes about half a second, so one that takes longer has a dead link [I].
const HOME_LEAVE_WAIT: Duration = Duration::from_secs(2);

/// How often the manager reads a connected domain's import again while it lasts ([`Connected::ready`]).
const IMPORT_POLL: Duration = Duration::from_millis(250);

/// (E2) How often the manager looks whether the fog has closed, before an Enter's switch.
const FOG_POLL: Duration = Duration::from_millis(10);

/// (Q10) How often the manager reads how far behind each domain runs ([`View::behind_s`], [`Connected::behind_s`]).
const BEHIND_POLL: Duration = Duration::from_secs(1);

impl Spec {
    /// What a domain connected in the background binds and advertises (B5, option (a)): a port of the OS's choice on
    /// the same interface, since the present session holds the set one, and the same advertised addresses on that
    /// port (net.rs puts the port in). No agent and no replay check: both are the present session's.
    pub fn away(&self) -> Spec {
        Spec { check_replay: false, mcp: None, ..self.any_port() }
    }

    /// This spec on a port of the OS's choice, on the same interface and with the same advertised addresses on that
    /// port (net.rs puts the port in): for a domain connected in the background, and (B5) for a present session that
    /// starts while a connected one holds the set port, which the card then names (`crate::address`, "Present at").
    pub fn any_port(&self) -> Spec {
        Spec {
            listen: SocketAddr::new(self.listen.ip(), 0),
            advertise: self.advertise.iter().map(|a| SocketAddr::new(a.ip(), 0)).collect(),
            ..self.clone()
        }
    }
}

/// Hands the voice thread a session's voice end (`Some`), or takes it back (`None`). Voice is presentation, never
/// simulation input: the end is split off before the handle becomes the simulation's transport (transport.md 3.7).
pub type VoiceAttach = Arc<dyn Fn(Option<SharedVoiceEnd>) + Send + Sync>;

/// A session's voice end, shared: the session keeps it for as long as it runs, and the voice thread holds it while the
/// session is present, so travelling away and back hands the same end over again (domain browser M2, B2).
pub type SharedVoiceEnd = Arc<Mutex<pe_net::thread::VoiceEnd>>;

/// Where [`Kept::invite`] points: the running opener session's own slot.
pub type CurrentInvite = Arc<Mutex<Option<crate::join::InviteNow>>>;

/// The current opener session's admission, which each session replaces: the console's and the menu's reply codes.
pub type Replies = Arc<Mutex<Option<Sender<Reply>>>>;

/// What the menu shows of the session (`crate::menu`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Role {
    /// Its own session: the invite, its expiry (Unix seconds), and a warning to show beside it (D8's port).
    Opener { invite: String, expires_unix_s: u64, warning: Option<String> },
    /// In someone else's session: whose invite it joined.
    Joiner { opener: MemberKey },
    /// The world alone.
    Alone,
}

/// A session, running.
pub struct Running {
    /// 1 for the process's first session.
    pub ordinal: u32,
    /// Whether it started present ([`Kept::present`]); a domain connected in the background doesn't (B1).
    present: bool,
    pub role: Role,
    pub me: Option<MemberKey>,
    /// The session's display delay (its record's, or the option's): the first presenter's drawn time takes it.
    pub display_delay: Duration,
    /// The world's own sky, light and fog, if it has them ([`crate::look::of`]).
    look: Option<pe_render::present::WorldLook>,
    sim: Option<SimThread>,
    networked: bool,
    /// Set while the voice thread holds this session's end (while it is present).
    voice: Option<VoiceAttach>,
    /// This session's voice end, kept for as long as it runs (B2): handed to the voice thread while present.
    voice_end: Option<SharedVoiceEnd>,
    /// Where its console reply codes go, put in the process's slot ([`Kept::replies`]) while present (B2).
    replies: Option<Sender<Reply>>,
    /// (A7; C3 (b)) The address this session joined, offered again if that domain removes this machine.
    asked: Option<(crate::address::Target, Option<MemberKey>)>,
    ports: Option<Ports>,
    mcp: crate::agents::Slot,
    attester: Option<BuildThread>,
    /// What starts a saved domain's scripts ([`crate::starting`]).
    starting: Option<BuildThread>,
    /// Keeps the home's mark ([`crate::held::follow`]).
    marking: Option<BuildThread>,
    /// What a crash would leave behind ([`crate::held::Mark`]), in a home this session saves.
    mark: Option<Arc<crate::held::Mark>>,
    builder: Option<Arc<Builder>>,
    spawner: Option<Arc<crate::spawn::Spawner>>,
    /// The Index's reader for this session's world (pe_app::index).
    index: Option<Arc<crate::index::Index>>,
    archive: Option<Arc<crate::archive::Archive>>,
    /// My Domain's page for this session (crate::mydomain).
    my_domain: Option<Arc<crate::mydomain::Service>>,
    /// My Domain's saver, while this session is this machine's home (crate::home).
    home: Option<crate::home::Saver>,
    /// It is the home, but nothing saves it: another copy of the game holds it, or the saver didn't start.
    no_saver: bool,
    /// Why it is the built-ins and not My Domain, which was asked for ([`HOME_IS_NEWER`]): the menu's line for it.
    pub home_refused: Option<&'static str>,
    /// Whether this session is this machine's home, saved or not, safe mode's courtyard in its place, or the built-ins
    /// that opened in its place (`home_refused`): there is never a second one beside it ([`back_home`]).
    is_home: bool,
    /// Which saved version of a domain it is, if it is one.
    pub version: Option<Version>,
    /// The domain's name as players see it: the home's label, else the preset's world.
    pub label: String,
    /// Set only for a fresh local start, never inferred from another player's label.
    pub shipped: Option<Shipped>,
    /// The port its endpoint listens on, if networked: the machine's one socket's (one endpoint).
    pub port: Option<u16>,
    /// (One endpoint) Its tag on the machine's socket, if networked.
    pub tag: Option<[u8; 4]>,
    /// The machine's socket, held while this session runs (pe-net's mux).
    mux: Option<Arc<Mux>>,
    /// Its line, if networked: what its status card names (`StatusCard::line`), for the Sessions page (B7).
    pub line: Option<LineId>,
    /// The session it joined through ([`Mark::through`]), which an invite of that player's names at any epoch.
    through: Option<(MemberKey, [u8; 4])>,
    /// The process's presence, which this session's stop ends if it is the present one.
    presence: Arc<crate::address::Presence>,
    /// Who may join (M2): the console's `visibility` and the Sessions page change it through this.
    access: Option<Arc<crate::address::AccessEdit>>,
    /// An opener's current invite: a fresh one replaces each one used (joins at n >= 3).
    invite_now: Option<crate::join::InviteNow>,
    /// The tower game's installer (pe-world `preset::tower`): the opener's, or a world alone's; a joiner's never.
    tower: Option<crate::tower::Installer>,
    /// (Q6) Its browse server (crate::serve), on a networked session other than the built-ins.
    serve: Option<Arc<crate::serve::Serve>>,
}

/// How a session's stop went: each thread left behind past its bound, and the leave's outcome.
#[derive(Debug, Default)]
pub struct StopReport {
    pub left_behind: Vec<&'static str>,
    pub leave: Option<sim::LeaveOutcome>,
    pub stats: Option<sim::SimStats>,
    /// What the player reads if something of theirs had to be saved as they left ([`crate::left_apart`]).
    pub told: Option<String>,
}

/// Why a session didn't start.
#[derive(Debug)]
pub struct Failed(pub String);

/// What the menu says when a later version saved My Domain ([`crate::home::Refused`]), so the built-ins started in its place
/// (release compatibility, A9). It stays until dismissed, so it reads true in any domain.
pub const HOME_IS_NEWER: &str = "A newer version of Primordial Engine saved My Domain, so this version can't open it and \
     started you in Built-ins instead. Nothing in My Domain was changed. Update the game to open it.";

/// The same for a home that another build saved in a way this one can't read, and not by its age (a test kit's).
pub const HOME_IS_ANOTHERS: &str = "Another version of Primordial Engine saved My Domain in a way this version can't read, \
     so it started you in Built-ins instead. Nothing in My Domain was changed. The version that saved it still opens it.";

/// My Domain's page says this once after part of its file was damaged.
pub const MENDED: &str = "Part of My Domain's file was damaged. Everything that could still be read is here, but some \
     things may be missing or older. The damaged file is kept in the home's folder.";

/// What the menu says when My Domain couldn't be read or written (`e`), so the empty courtyard opened in its place
/// (@coordinator-opus, 2026-12-22): what is wrong, that nothing was changed, and what to try. The log has `e` itself.
fn home_unopened(e: &std::io::Error) -> &'static str {
    match e.kind() {
        std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded => {
            "My Domain couldn't be opened, because the disk is full, so you're in an empty courtyard. Your saved home is \
             still there. Nothing you do here is saved. Free some space, then enter My Domain again."
        }
        std::io::ErrorKind::InvalidData => {
            "My Domain couldn't be opened, because its settings file (domain.toml) is damaged, so you're in an empty \
             courtyard. Your saved home is still there. Nothing you do here is saved. Rename that file, then enter My \
             Domain again."
        }
        _ => {
            "My Domain couldn't be opened, because its files can't be read or written now, so you're in an empty \
             courtyard. Your saved home is still there. Nothing you do here is saved. Close anything that may be using \
             its folder (a backup or sync program), then enter My Domain again."
        }
    }
}

/// What My Domain's page says, once, when an older version of the game changed its own copy of the home since this one
/// last opened its own ([`crate::home::BEFORE`]).
pub const OLDER_PLAYED: &str = "You changed My Domain in an older version of the game. Those changes aren't in this home: \
     they're still in that version's own copy.";

/// Said at the start when the game ended while the player's work was being merged into the others' world.
const CUT_OFF: &str = "Your game closed before your work was merged. Both versions are under Domains.";

/// Said on the page of a saved version part of whose file was damaged.
const VERSION_HURT: &str = "Part of this saved version was damaged. You see everything that could be read.";

/// What a session of this machine's own is called that isn't a home.
fn unnamed(shipped: Option<Shipped>, builtins: bool, safe: bool) -> String {
    match shipped {
        _ if builtins => crate::mydomain::BUILTINS.to_string(),
        None if safe => crate::mydomain::SAFE_MODE.to_string(),
        of => of.map_or(WORLD_NAME, Shipped::name).to_string(),
    }
}

/// Reads what a version is merged from later ([`crate::home::apart`]), beside the game, and says on the console whether all of it is there. Nothing is said of a version that has none.
fn look_at_apart(dir: &std::path::Path) {
    let file = dir.join(crate::home::apart::FILE);
    let look = move || {
        crate::world::step_back();
        let bytes = match std::fs::read(&file) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => return crate::err!("version: can't be merged later: {e}"),
        };
        match crate::home::apart::readable(&bytes, &pe_net_crypto::identity::StrictVerifier) {
            Ok(line) => crate::out!("version: {line}"),
            Err(why) => crate::err!("version: can't be merged later: {why}"),
        }
    };
    if let Err(e) = std::thread::Builder::new().name("apart".into()).spawn(look) {
        crate::err!("version: what it is merged from later wasn't looked at: {e}");
    }
}

/// A saved version as a session opens it. Its lock comes first, and nothing is written.
fn open_version(spec: &Spec, v: Version) -> Result<Home, Failed> {
    if spec.safe {
        return Err(Failed("safe mode opens nothing that was saved".into()));
    }
    let versions = crate::home::versions::Versions::beside(&spec.identity);
    let store = versions.store(&v);
    let lock = versions.lock(&v).map_err(|e| Failed(e.to_string()))?;
    let (content, settings, health) = versions.open(&v).map_err(|e| Failed(e.to_string()))?;
    crate::out!("versions: opened as {health:?} ({})", store.dir().display());
    look_at_apart(store.dir());
    let mended = health == crate::home::versions::Health::Hurt;
    Ok(Home {
        version: Some(v),
        store,
        content: Arc::new(content),
        settings,
        lock: Ok(lock),
        older_played: false,
        mended,
        before: None,
    })
}

/// This machine's home as a session opens it.
struct Home {
    /// Not the home but a saved version of a domain: its folder, saved as the home is.
    version: Option<Version>,
    store: crate::home::Store,
    content: Arc<pe_world::content::Content>,
    settings: crate::home::Settings,
    /// Its write lock, held since before it was read, or why this session can't save it.
    lock: Result<crate::home::Lock, String>,
    older_played: bool,
    mended: bool,
    /// The older version's home it found ([`crate::home::Loaded::before`]).
    before: Option<String>,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// `p` with `-s<n>` before its file name's extension: session `n`'s file for a per-session log (D5). Edited as text, so
/// the path keeps its own separators.
pub fn session_path(p: &str, n: u32) -> String {
    if n <= 1 {
        return p.to_string();
    }
    let name_at = p.rfind(['/', '\\']).map_or(0, |i| i + 1);
    match p[name_at..].rfind('.').filter(|&i| i > 0) {
        Some(i) => format!("{}-s{n}{}", &p[..name_at + i], &p[name_at + i..]),
        None => format!("{p}-s{n}"),
    }
}

fn short(k: MemberKey) -> String {
    k.0[..4].iter().map(|b| format!("{b:02x}")).collect()
}

/// The machine's one socket (one endpoint, pe-net's mux), bound at `listen` by the first networked session, waiting up
/// to [`REBIND_WAIT`] while the port is in use (an earlier run's socket closes as its last session ends). Past that,
/// the same interface on a port of the OS's choice, and why (D8): once per machine, since every later session, a
/// domain connected in the background included, registers on the same socket. The wait runs inside
/// [`crate::address::Presence::mux`]'s lock, so a second session starting meanwhile waits on it: for the same socket,
/// which it would have waited for anyway (@engine-architect's nit on bc85aa468).
fn machine_mux(spec: &Spec, presence: &crate::address::Presence) -> Result<(Arc<Mux>, Option<String>), Failed> {
    let mut warning = None;
    let bind = || -> Result<Arc<Mux>, String> {
        let rng = pe_net_crypto::random::os();
        let until = Instant::now() + REBIND_WAIT;
        loop {
            match Mux::bind(spec.listen, rng) {
                Ok(m) => return Ok(Arc::new(m)),
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                    // A named advertised address names the busy port: the OS's port can't be advertised by it.
                    if !spec.advertise.is_empty() {
                        return Err(format!(
                            "port {} is busy (perhaps an earlier copy of the game), and --advertise names it",
                            spec.listen.port()
                        ));
                    }
                    let m = Mux::bind(SocketAddr::new(spec.listen.ip(), 0), rng).map_err(|e| e.to_string())?;
                    let at = m.local_addr().map_or(0, |a| a.port());
                    warning = Some(format!(
                        "port {} was busy, perhaps an earlier copy of the game: this machine listens on port {at} \
                         instead, so a join at the usual port won't reach it",
                        spec.listen.port(),
                    ));
                    return Ok(Arc::new(m));
                }
                Err(e) => return Err(e.to_string()),
            }
        }
    };
    let (mux, _) = presence.mux(bind).map_err(Failed)?;
    if spec.listen.port() == 0 || mux.local_addr().is_ok_and(|a| a.port() == spec.listen.port()) {
        presence.keep(&mux);
    }
    // (The Private item) The machine-wide ask is taken only from a dialler that proves it knows this machine's key.
    mux.set_here_key(Some(pe_net_crypto::identity::Identity::from_seed(&spec.seed).public()));
    Ok((mux, warning))
}

/// A session on the machine's one socket ([`machine_mux`]): its endpoint, why the socket isn't on the set port if it
/// isn't, and the socket, which the session holds for as long as it runs.
fn bind(
    spec: &Spec,
    opener: bool,
    host: &HostClock,
    wake: &WakeLater,
    presence: &crate::address::Presence,
) -> Result<(Endpoint, Option<String>, Arc<Mux>), Failed> {
    let (mux, warning) = machine_mux(spec, presence)?;
    let ep = Endpoint::on_mux(spec.seed, &mux, spec.advertise.clone(), opener, host.clone(), Some(wake.arrival()))
        .map_err(|e| Failed(e.to_string()))?;
    Ok((ep, warning, mux))
}

/// Starts session `ordinal` as `start` asks (design d3 section 2): the endpoint, open or join, the simulation and its
/// options, its thread, pe-api, the build service, the spawn worker and MCP, in main.rs's old order. `cancel` ends a
/// join's waits. A failure leaves nothing running. The tests start theirs with it.
pub fn start(spec: &Spec, kept: &Kept, start: &Start, cancel: &AtomicBool, ordinal: u32) -> Result<Running, Failed> {
    start_deep(spec, kept, start, cancel, ordinal, None)
}

/// The first session, which main.rs starts: session 1.
pub fn start_first(spec: &Spec, kept: &Kept, start: &Start, ends: Option<Ends>) -> Result<Running, Failed> {
    start_deep(spec, kept, start, &AtomicBool::new(false), 1, ends)
}

/// [`start_with`] on a thread of its own with [`SESSION_STACK`], since the caller's stack is the platform's (1 MB for Windows'
/// main thread, 2 MB for a test). The caller waits for it, so nothing else changes: the thread ends before this returns, and
/// the threads the session starts outlive it.
fn start_deep(
    spec: &Spec,
    kept: &Kept,
    start: &Start,
    cancel: &AtomicBool,
    ordinal: u32,
    ends: Option<Ends>,
) -> Result<Running, Failed> {
    std::thread::scope(|scope| {
        let starting = std::thread::Builder::new()
            .name("pe-session-start".into())
            .stack_size(SESSION_STACK)
            .spawn_scoped(scope, || start_with(spec, kept, start, cancel, ordinal, ends, &mut || true))
            .map_err(|e| Failed(format!("the session's thread did not start: {e}")))?;
        starting.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

/// [`start`], with what a join that fails after it starts (at its import) calls with why: the manager's fallback, or
/// the binary's quit; and `ready`, which a join asks just before it tells the inviter it is ready
/// ([`net::Endpoint::join_at_cut_with`]): `false` ends the join as cancelled.
/// What a joining session does when it ends on its own, once each: its join failed while it imported, or (join
/// alignment A7) this machine's own fold ended its membership. Each gets the reason.
pub struct Ends {
    pub join_failed: Box<dyn FnOnce(String) + Send>,
    pub removed: Box<dyn FnOnce(crate::join::OwnEnd, String) + Send>,
}

pub fn start_with(
    spec: &Spec,
    kept: &Kept,
    start: &Start,
    cancel: &AtomicBool,
    ordinal: u32,
    ends: Option<Ends>,
    ready: &mut dyn FnMut() -> bool,
) -> Result<Running, Failed> {
    let rate = SimRate::DEFAULT;
    // Only a running opener has a current invite; this session's sets it once it opens.
    *kept.invite.lock().unwrap_or_else(|e| e.into_inner()) = None;
    #[cfg(test)]
    {
        *kept.api.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *kept.world.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    let (settings, run) = net::runner_settings();
    let runner =
        LogicRunner::new(settings, run).map_err(|e| Failed(format!("the script runner did not start: {e}")))?;
    let sim_stack = SIM_STACK.max(runner.thread_stack());
    let inbox = runner.inbox();
    let runner: Box<dyn ScriptRunner> = Box::new(runner);
    let wake = WakeLater::default();
    let first = ordinal <= 1;
    // My Domain (C1): its content and settings, when this machine opens its own session on the home preset.
    let mut home: Option<Home> = None;
    let mut home_line = None;
    // A home a later version saved: the built-ins in its place, wherever a session of this machine's own was asked for
    // (the process's first, New session, the fallback after a join), so the player has a place to update or join from.
    let (sandbox, mut start, mut home_refused) = (Start::Builtins, start, None);
    let own_home =
        matches!(start, Start::Open | Start::WithoutScripts) && spec.preset == pe_world::preset::Preset::Home;
    // Safe mode: `Store::load` writes (a first run, a damaged file, the one-time moves), so it isn't called at all.
    let mut safe = own_home && spec.safe;
    if safe {
        crate::out!("home: safe mode, the courtyard as shipped; your own home isn't opened, and nothing here is saved");
    } else if own_home {
        let store = crate::home::Store::beside(&spec.identity);
        // The lock before the load, which writes (@engine-architect). While another instance holds it, the home opens as it
        // is, with nothing written, and the session isn't saved.
        let lock = match store.try_lock() {
            Ok(Some(lock)) => Ok(lock),
            Ok(None) => Err(crate::home::LOCKED.to_string()),
            Err(e) => Err(e.to_string()),
        };
        let store = if crate::home::places::is_on() { store.with_tables() } else { store };
        // Always whole, with a range too: everybody holds the whole domain, and only what is near is worked out.
        let loaded = if lock.is_ok() { store.load() } else { store.read() };
        match loaded {
            Ok(crate::home::Loaded { content, settings, note, older_played, mended, before }) => {
                crate::out!("home: {note} ({})", store.dir().display());
                let content = Arc::new(content);
                home = Some(Home { version: None, store, content, settings, lock, older_played, mended, before });
            }
            Err(e) if crate::home::refusal(&e).is_some() => {
                crate::err!("My Domain didn't open ({}): {e}; starting in Built-ins", store.dir().display());
                let newer = matches!(crate::home::refusal(&e), Some(pe_world::content::ContentError::Newer(_)));
                (start, home_refused) = (&sandbox, Some(if newer { HOME_IS_NEWER } else { HOME_IS_ANOTHERS }));
            }
            // Its files can't be read or written now: safe mode's courtyard in its place, so the game still starts. It
            // has no saver, and its page writes nothing to the home (@coordinator-opus).
            Err(e) => {
                crate::err!("My Domain didn't open ({}): {e}; starting in the empty courtyard", store.dir().display());
                (safe, home_refused) = (true, Some(home_unopened(&e)));
            }
        }
    }
    if let Start::Saved(v) = start {
        home = Some(open_version(spec, *v)?);
    }
    let version = home.as_ref().and_then(|h| h.version);
    // Whether a script may have ended the last session here ([`crate::held`]): asked where this session saves the home.
    let (mark, after_crash) = match &home {
        Some(h) if h.lock.is_ok() => {
            let (mark, left) = crate::held::Mark::open(h.store.dir());
            (Some(mark), left && !h.content.scripts.scripts.is_empty())
        }
        _ => (None, false),
    };
    if after_crash {
        crate::out!("home: the game ended soon after a script of it started, so its scripts are held back");
    }
    let hold_scripts = after_crash || matches!(start, Start::WithoutScripts);
    // The built-ins: the home's scenery and the shipped objects, never saved.
    let builtins = matches!(start, Start::Builtins);
    let shipped = if let Start::Shipped(w) = start { Some(*w) } else { None };
    let content = match &home {
        Some(h) => Some(h.content.clone()),
        None if safe => Some(Arc::new(pe_world::preset::courtyard::courtyard())),
        None => builtins.then(|| Arc::new(pe_world::preset::home::starter())),
    };
    let mut voice_end = None;
    // The domain of a session that isn't one's own home, for versions of it: another player's, a built-in room, safe mode's courtyard.
    let mut visited: Option<crate::home::Settings> = None;
    // What of the home couldn't be opened.
    let mut home_left = pe_world::content::Placed::default();
    // A networked session's port, and its card's view of where this machine's player is ("Present at"). A present
    // start becomes where the player is once it runs (below); a domain connected in the background never does.
    let mut port = None;
    // (One endpoint) Its tag on the machine's socket, and the socket, which it holds while it runs.
    let mut tag = None;
    let mut mux: Option<Arc<Mux>> = None;
    let mut line = None;
    // (Q6) The session's browse server: its hook hands it requests; its worker starts once the ports exist.
    let serve = crate::serve::Serve::new(crate::serve::log());
    let present = |hook: &mut net::MemberHook, at: [u8; 4]| {
        if let Some(i) = hook.inviter_mut() {
            i.set_presence(kept.presence.clone(), at);
        }
        hook.set_serve(serve.clone());
    };
    let (sim, role, networked, invite_now) = match start {
        Start::Alone => {
            let frames: Arc<dyn FrameClock> = Arc::new(LocalClock::new((kept.host)(), rate));
            let replica =
                crate::world::open_ball_pit(WORLD_SEED, crate::world::DEV_MEMBER, rate, frames.clone(), runner)
                    .map_err(|e| Failed(format!("the replica did not start: {e}")))?;
            let sim = Sim::new(
                Box::new(SoloAgreement::new(LineId::origin())),
                replica,
                frames,
                kept.slot.clone(),
                Budget::new(rate),
            )
            .with_session_routing()
            .with_local(crate::world::DEV_MEMBER, chain_nonce(), kept.hands.clone())
            .with_display_delay(spec.display_delay)
            .with_input_delay(spec.input_delay);
            (sim, Role::Alone, false, None)
        }
        Start::Open | Start::WithoutScripts | Start::Builtins | Start::Shipped(_) | Start::Saved(_) => {
            let (ep, warning, m) = bind(spec, true, &kept.host, &wake, &kept.presence)?;
            let at = ep.tag();
            (port, tag, mux) = (Some(ep.local_addr().port()), Some(at), Some(m));
            let display_delay_ms = u32::try_from(spec.display_delay.as_millis()).unwrap_or(u32::MAX);
            let p = OpenParams {
                seed: WORLD_SEED,
                preset: match shipped {
                    Some(w) => w.preset(),
                    // Only homes are saved, and so are versions of them.
                    None if builtins || version.is_some() => pe_world::preset::Preset::Home,
                    None => spec.preset,
                },
                rate,
                epoch_lead: Duration::ZERO,
                display_delay_ms,
                input_delay_frames: spec.input_delay,
                home: content,
                home_access: {
                    let settings = home.as_ref().map(|h| &h.settings);
                    if let Some(s) = settings {
                        let most = pe_world::components::MAX_INVITED;
                        if s.invited.len() >= most {
                            let n = s.invited.len();
                            crate::err!("home: domain.toml invites {n} players; a domain holds {most} with its owner");
                        }
                        if s.angle.is_some() && !crate::genesis::states_parts() {
                            crate::err!(
                                "home: it has a range, but this game states no parts: nobody can join (PE_REGIONS=0 turned regions off)"
                            );
                        }
                    }
                    let access = opens_with(settings, safe, spec.range, crate::genesis::new_range());
                    access.map(|a| pe_world::preset::HomeAccess { hold_scripts, ..a })
                },
                // (Remembered domains) The home's lasting id; any other world starts here, with a fresh one.
                domain: home.as_ref().and_then(|h| h.settings.domain),
            };
            let opened = ep
                .open_alone(&p, INVITE_VALID, SESSION_T_JOIN, runner)
                .map_err(|e| Failed(format!("the session did not start: {e}")))?;
            home_line = Some(opened.genesis.line());
            visited = Some(crate::home::Settings { domain: Some(opened.genesis.domain), ..Default::default() });
            home_left = opened.genesis.home_left.clone();
            line = home_line;
            let mut s = opened.session;
            present(&mut s.hook, at);
            if kept.voice.is_some() {
                voice_end = s.handle.voice().map_err(|e| Failed(format!("the voice end did not start: {e}")))?;
            }
            crate::out!("session {ordinal}: open, this machine {}", short(s.me));
            if let Some(w) = &warning {
                crate::err!("pe-app: {w}");
            }
            *kept.replies.lock().unwrap_or_else(|e| e.into_inner()) = Some(opened.replies.clone());
            *kept.invite.lock().unwrap_or_else(|e| e.into_inner()) = Some(opened.invite_now.clone());
            let sim = Sim::new(Box::new(s.node), s.replica, s.frames, kept.slot.clone(), Budget::new(rate))
                .with_session_routing()
                .with_local(s.me, chain_nonce(), kept.hands.clone())
                .with_transport(net::transport(s.handle), Some(Box::new(s.hook)))
                .with_ways_through(Arc::new(own_key(spec)), Arc::new(pe_net_crypto::identity::StrictVerifier))
                .with_linked(s.linked)
                .with_record_delays(&opened.genesis);
            let sim = diverge(sim, &spec.identity)?;
            let sim = if first && spec.check_replay {
                crate::out!("replay: keeping this session's final log; type `replay` to replay it from frame 0");
                sim.with_replay_check(crate::replay::ReplayLog::new(opened.genesis))
            } else {
                sim
            };
            let role =
                Role::Opener { invite: opened.invite.encode(), expires_unix_s: opened.invite.expiry_unix_s, warning };
            (sim, role, true, Some(opened.invite_now))
        }
        Start::Join(invite) => {
            let (mut ep, warning, m) = bind(spec, false, &kept.host, &wake, &kept.presence)?;
            let at = ep.tag();
            (port, tag, mux) = (Some(ep.local_addr().port()), Some(at), Some(m));
            if let Some(w) = warning {
                crate::err!("pe-app: {w}");
            }
            crate::out!("session {ordinal}: joining {}'s session", short(MemberKey(invite.key)));
            ep.dial(invite).map_err(|e| Failed(e.to_string()))?;
            if cancel.load(Ordering::Acquire) {
                let _ = ep.stop();
                return Err(Failed("the join was cancelled".into()));
            }
            // The world's scripts are built before the join's ready (app.md 4), by a build service over the same build
            // folder as the session's, which then finds them saved.
            let builder = join_builder(inbox.clone(), &spec.identity)
                .map_err(|e| {
                    crate::err!("pe-app: no build service for the join, so a world with scripts can't be joined: {e}")
                })
                .ok();
            let prebuild: Box<dyn net::Prebuild> = match &builder {
                Some(b) => Box::new(builds::JoinBuilds(b.clone())),
                None => Box::new(net::NoBuilds),
            };
            let joined = ep.join_at_cut_with(invite, rate, JOIN_TIMEOUT, SESSION_T_JOIN, cancel, ready, &*prebuild);
            // A join that ended mid-build (a cancel, a refusal) leaves no build running into the next session's.
            if let (Err(_), Some(b)) = (&joined, &builder) {
                b.cancel();
            }
            let mut cj = joined.map_err(join_failure)?;
            present(&mut cj.hook, at);
            if kept.voice.is_some() {
                voice_end = cj.handle.voice().map_err(|e| Failed(format!("the voice end did not start: {e}")))?;
            }
            crate::out!(
                "session {ordinal}: admitted at frame {}, {} members, this machine {}",
                cj.admitted.0,
                cj.members.len(),
                short(cj.me)
            );
            let (replies, invite_now, admitted) = (cj.replies.clone(), cj.invite_now.clone(), cj.admitted);
            line = Some(cj.record.line());
            let replica = cj
                .record
                .empty_replica(cj.me, cj.frames.clone(), runner)
                .map_err(|e| Failed(format!("the replica did not start: {e}")))?;
            let (label, domain) = (net::domain_label(&cj.record), Some(cj.record.domain));
            visited = Some(crate::home::Settings { label, domain, ..crate::home::Settings::default() });
            let linked = cj.members.iter().copied().filter(|m| *m != cj.me).collect();
            let sim = Sim::new(Box::new(cj.node), replica, cj.frames, kept.slot.clone(), Budget::new(rate))
                .with_session_routing()
                .with_local(cj.me, chain_nonce(), kept.hands.clone())
                .with_transport(net::transport_with(cj.handle, cj.pending), Some(Box::new(cj.hook)))
                .with_ways_through(Arc::new(own_key(spec)), Arc::new(pe_net_crypto::identity::StrictVerifier))
                .with_linked(linked)
                .with_record_delays(&cj.record);
            let sim = diverge(sim, &spec.identity)?.with_unsure_members(!cj.as_invited);
            // (Join alignment A7) Its own fold ending its membership takes it back to a session of its own.
            let mut sim = match ends {
                Some(Ends { join_failed, removed }) => sim.with_on_join_failed(join_failed).with_on_removed(removed),
                None => sim,
            };
            sim.join_from_image(MemberKey(invite.key), admitted, (kept.host)())
                .map_err(|e| Failed(format!("couldn't join the session: {e}")))?;
            // This member takes joins as every member does (no host; the user, 11-30), so its reply slot and invite
            // are the session's, as the first machine's are.
            *kept.replies.lock().unwrap_or_else(|e| e.into_inner()) = Some(replies);
            *kept.invite.lock().unwrap_or_else(|e| e.into_inner()) = Some(invite_now.clone());
            (sim, Role::Joiner { opener: MemberKey(invite.key) }, true, Some(invite_now))
        }
    };
    let sim = decorate(sim, kept, ordinal, rate)?.with_local_scripts(&inbox);
    // (Regions, step 4) Where versions are kept that a player goes out from, or of single places. In every session that others can join: nobody is sent out with nothing saved (the user, 2026-12-28), so
    // also in a built-in room, in safe mode, and in one's own home while another game has it open. None of them touches the home's own files.
    let of_domain = match (&home, visited) {
        (Some(h), Some(v)) => {
            Some(crate::home::Settings { domain: h.settings.domain.or(v.domain), ..h.settings.clone() })
        }
        (_, v) => v,
    };
    let of_domain = of_domain.map(|s| match s.label.is_empty() {
        true => crate::home::Settings { label: unnamed(shipped, builtins, safe && spec.safe), ..s },
        false => s,
    });
    let sim = match (of_domain, line) {
        (Some(settings), Some(line)) => {
            let versions = crate::home::versions::Versions::beside(&spec.identity);
            sim.with_place_versions(crate::joining::Place { versions, settings, built: (line, WORLD_SEED) })
        }
        _ => sim,
    };
    let sim = if home.is_some() { sim.in_their_own_domain() } else { sim };
    // (Regions, step S) The home's own file gives the places nobody online has, once the saver has it.
    let from_file = crate::home::places::Slot::default();
    let from_home = home.is_some() && crate::home::places::is_on();
    let sim = if from_home {
        sim.with_elsewhere(Box::new(crate::home::places::FromFile::new(from_file.clone())))
    } else {
        sim
    };
    let sim = if crate::home::places::lets_go() { sim.with_places_going() } else { sim };
    let me = sim.local_member();
    let label = match &home {
        Some(h) if version.is_some() => crate::home::versions::title(&h.settings),
        Some(h) => h.settings.label.clone(),
        None if safe && !spec.safe => crate::mydomain::COURTYARD.to_string(),
        None => unnamed(shipped, builtins, safe),
    };
    let ports = {
        let arrival = wake.arrival();
        sim.ports(&label, move || arrival())
    };
    if let Some(p) = ports.as_ref().filter(|_| !matches!(role, Role::Joiner { .. })) {
        p.shared.opened_here();
    }
    let sim = match &ports {
        Some(p) => sim.with_api(p.clone()),
        None => sim,
    };
    // The next world goes into the same frame slot: its first view starts the presenter over (render.md 3). The last
    // session's simulation thread has ended, so no view of the old world comes after this.
    let (display_delay, look) = (sim.display_delay(), sim.look());
    kept.slot.begin_world(WorldStart { display_delay, look });
    let sim = sim::spawn(sim, kept.host.clone(), sim_stack)
        .map_err(|e| Failed(format!("the simulation thread did not start: {e}")))?;
    wake.set(sim.waker());
    // Running now: a present start is where this machine's player is ("Present at"; a world alone is no session's),
    // set only once nothing more can fail before the session runs (@neon-reviewer's Low 3 on 6ba82d7c7).
    if kept.present {
        kept.presence.set(tag);
        if let (Some(m), Some(t)) = (&mux, tag) {
            m.set_default(Some(t));
        }
    }
    // The voice thread takes this session's end only once its simulation runs, so a start that fails hands it none;
    // and only while it is present (B2): a domain connected in the background keeps its end for when it travels.
    let voice_end = voice_end.map(|e| Arc::new(Mutex::new(e)));
    let replies = kept.replies.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let voice = match (&kept.voice, &voice_end) {
        (Some(attach), Some(end)) if kept.present => {
            attach(Some(end.clone()));
            Some(attach.clone())
        }
        _ => None,
    };
    let mut running = Running {
        invite_now,
        ordinal,
        present: kept.present,
        role,
        me,
        display_delay,
        look,
        sim: Some(sim),
        networked,
        voice,
        voice_end,
        replies,
        asked: None,
        ports: None,
        mcp: Default::default(),
        attester: None,
        starting: None,
        marking: None,
        mark: mark.clone(),
        builder: None,
        spawner: None,
        index: None,
        archive: None,
        my_domain: None,
        home: None,
        no_saver: false,
        home_refused,
        // Safe mode's courtyard is the home for this run, and the built-ins that opened in place of a newer version's
        // home stand in for it here too.
        is_home: (home.is_some() && version.is_none()) || safe || home_refused.is_some(),
        version,
        label,
        shipped,
        port,
        tag,
        mux,
        line,
        through: match start {
            Start::Join(i) => Mark::to(i, None).through,
            _ => None,
        },
        presence: kept.presence.clone(),
        access: None,
        tower: None,
        serve: None,
    };
    let Some(ports) = ports else { return Ok(running) };
    // (Q6) A home's `domain.toml` says whether it is browsable: carried into the world, and written back by the saver.
    let home_browsable = home.as_ref().map(|h| h.settings.browsable);
    // (The Private item) Who may join it, and its invited list, are the genesis's (world logic sets them), written back
    // by the saver.
    let home_who = home.as_ref().map(|h| h.settings.access());
    // Its network level is its own, never the last one chosen elsewhere; safe mode's courtyard and built-ins standing in
    // for it have one for the session alone.
    let home_reach: Option<crate::address::HomeReach> = (running.is_home || version.is_some()).then(|| {
        let own = home.as_ref().map(|h| h.settings.reach);
        Arc::new(Mutex::new(own.unwrap_or(pe_world::components::Reach::Lan)))
    });
    // Set once the carry-over has ended; the saver writes the world's value back only from then on.
    let browsable_carried = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Safe mode's courtyard has the home's scenery too, but isn't the home.
    let scenery = (home.is_some() || safe) && home_line.is_some();
    let exclude = scenery.then(|| pe_world::preset::home::scenery_ids().to_vec());
    let service = crate::mydomain::Service::new(
        home.is_some() && version.is_none() && home_line.is_some(),
        crate::home::Store::beside(&spec.identity),
        ports.shared.clone(),
        exclude.unwrap_or_default(),
        me,
    )
    .with_away(kept.away_worlds.clone());
    // Every session builds its dash services; only the present one installs them (B4, B2: Travel swaps them).
    let service = if builtins { service.in_builtins() } else { service };
    let service = match (safe, spec.safe) {
        (true, true) => service.in_safe_courtyard(),
        (true, false) => service.in_place_of_the_home(),
        _ => service,
    };
    // Safe mode holds for every session of the run: the saved home isn't written from a joined domain either.
    running.my_domain = Some(Arc::new(if spec.safe { service.in_safe_mode() } else { service }));
    // (Q6) A networked session answers browse requests from its published snapshots; never the built-ins sandbox, nor
    // safe mode's courtyard.
    if let (true, false, Some(line)) = (running.networked, builtins || safe, running.line) {
        let exclude = running.my_domain.as_ref().map(|m| m.exclude().to_vec()).unwrap_or_default();
        let ctx = crate::serve::Ctx { build: net::build_id().to_vec(), line: line.0.0, exclude };
        serve.attach(ports.shared.clone(), ctx, running.label.clone());
        running.serve = Some(serve);
    }
    if let (Some(Home { store, content, lock, older_played, mended, before, .. }), Some(line)) = (home, home_line) {
        let browsable = (home_browsable.unwrap_or(false), browsable_carried.clone());
        let who = home_who.clone().unwrap_or_else(|| crate::home::Settings::default().access());
        let own_reach = home_reach.clone().unwrap_or_else(|| Arc::new(Mutex::new(pe_world::components::Reach::Lan)));
        let mut told = !older_played;
        // This one first: the other is said again at the next opening.
        let mut lines: Vec<String> = Vec::new();
        if mended && running.my_domain.is_some() {
            lines.push(if version.is_some() { VERSION_HURT } else { MENDED }.into());
        } else if older_played && running.my_domain.is_some() {
            crate::out!("home: an older version changed its own copy since: content.bin in {}", store.dir().display());
            lines.push(OLDER_PLAYED.into());
            told = true;
        }
        // The file is kept whole before anything is saved over it; without that, nothing is saved.
        // A version's damaged file too: a home's own is kept as it is read.
        let part = !home_left.whole() || !content.unread.is_empty() || (mended && version.is_some());
        let changed = part || content.corrected > 0;
        let (lock, kept) = match lock {
            // One that was only put right was kept as it was read.
            Ok(lock) if part => match store.keep_whole() {
                Ok(at) => (Ok(lock), Some(at)),
                Err(e) => (Err(format!("the home's file couldn't be kept as it was ({e})")), None),
            },
            lock => (lock, None),
        };
        for l in &home_left.left {
            let name = content.item_view(l.item).map(|v| v.name).unwrap_or_default();
            crate::err!("home: object {} ({name:?}) couldn't be opened and was left out: {:?}", l.item, l.why);
        }
        if changed {
            lines.extend(crate::home::changed_line(&content, &home_left, kept.as_deref()));
        }
        if let (false, Some(md)) = (lines.is_empty(), &running.my_domain) {
            md.warn(Some(lines.join(" ")));
        }
        // Only once the page has it, and only where this session may write.
        if let (true, Ok(_), Some(before)) = (told, &lock, before) {
            store.told(&before);
        }
        let shared = ports.shared.clone();
        let saver = lock.and_then(|lock| {
            crate::home::Saver::start(store, lock, shared, line, WORLD_SEED, content, browsable, who, own_reach)
                .map_err(|e| e.to_string())
        });
        // Unless the saver says otherwise, no place comes from the home's file.
        let mut file = crate::home::places::Soon::Never;
        match saver {
            Ok(s) => {
                if let Some(md) = &running.my_domain {
                    s.says_on(md.clone());
                }
                if from_home {
                    match s.file() {
                        Ok(f) => file = crate::home::places::Soon::Open(f),
                        Err(e) => crate::err!("home: no thread to read places from its file: {e}"),
                    }
                }
                running.home = Some(s);
            }
            Err(e) => {
                crate::err!("home: the saver didn't start, so this session won't be saved: {e}");
                running.no_saver = true;
                if let Some(md) = &running.my_domain {
                    lines.push(format!("{e}: changes here won't be saved"));
                    md.warn(Some(lines.join(" ")));
                }
            }
        }
        *from_file.lock().unwrap_or_else(|e| e.into_inner()) = file;
    }
    #[cfg(test)]
    {
        *kept.api.lock().unwrap_or_else(|e| e.into_inner()) = Some(ports.shared.clone());
        *kept.world.lock().unwrap_or_else(|e| e.into_inner()) = Some(ports.api());
    }
    let builds = me.and_then(|me| start_builds(inbox, &ports, me, &spec.identity));
    let ports = match builds {
        Some((attester, builder)) => {
            running.attester = Some(attester);
            if let Some(me) = me {
                let (shared, queue) = (ports.shared.clone(), ports.queue.clone());
                if let Some(mark) = mark {
                    let (sent, run) = (mark.clone(), mark.clone());
                    queue.before_code(move || sent.started(Instant::now()));
                    builder.before_run(move || run.started(Instant::now()));
                    running.marking = crate::held::follow(mark, shared.clone())
                        .map_err(|e| crate::err!("home: a crash by another player's script won't be noticed: {e}"))
                        .ok();
                }
                running.starting = crate::starting::spawn(builder.clone(), shared, queue, me)
                    .map_err(|e| crate::err!("pe-app: a saved domain's scripts won't start here: {e}"))
                    .ok();
            }
            running.builder = Some(builder.clone());
            ports.with_builds(builder)
        }
        None => ports,
    };
    let ports = match &kept.shaders {
        Some(s) => ports.with_shaders(Arc::new(s.clone())),
        None => ports,
    };
    let ports = match &kept.captures {
        Some(q) => ports.with_captures(Arc::new(crate::capture::RenderCaptures(q.clone()))),
        None => ports,
    };
    if let Some(me) = me {
        running.spawner = crate::spawn::Spawner::start(&ports, me);
        if let (Some(d), Some(s)) = (&running.my_domain, &running.spawner) {
            d.use_spawner(s.clone());
        }
        if let Some(d) = &running.my_domain {
            let builds = running.builder.clone().map(|b| b as Arc<dyn pe_api::builds::Builds>);
            let scripts = crate::script_list::Scripts::new(ports.shared.clone(), ports.api(), builds, me, after_crash);
            d.use_scripts(Arc::new(scripts));
        }
        running.index = crate::index::Index::start(ports.api(), me);
        if let Some(d) = &running.my_domain {
            let folders = crate::folders::shared(spec.identity.parent().unwrap_or(std::path::Path::new(".")));
            running.archive = crate::archive::Archive::start(
                ports.api(),
                me,
                d.clone(),
                folders,
                vec![Box::new(crate::media::Bring::default())],
            );
        }
        let access = crate::address::make_access(ports.api(), me, home_reach);
        if !matches!(running.role, Role::Joiner { .. }) {
            // The creator's own last choice of who may join, not the world's default (the user's bug, 11-29); the home
            // has a network level of its own. A member that joined takes the domain's as it is.
            crate::address::carry_over(&access);
            if let Some(b) = home_browsable {
                crate::address::carry_browsable(&access, b, browsable_carried.clone());
            }
        }
        running.access = Some(access);
        if !matches!(running.role, Role::Joiner { .. }) {
            let builds = if running.builder.is_some() { Ok(()) } else { Err(crate::tower::Failure::no_builds()) };
            running.tower = Some(crate::tower::Installer::start(ports.shared.clone(), ports.api(), me, builds));
        }
    }
    if let (Some(opts), Some(me)) = (&spec.mcp, me) {
        match spec.agents.run(|| api::spawn_mcp(ports.api(), opts(me))) {
            Ok(slot) => running.mcp = slot,
            Err(e) => crate::err!("pe-app: the MCP thread did not start: {e}"),
        }
    }
    running.ports = Some(ports);
    if kept.present {
        running.install_services();
    }
    Ok(running)
}

/// How many times a join by address dials again after its opener's players changed ([`dial_again_by_address`]).
const ADDRESS_REDIALS: u32 = 3;
/// How long it waits first: the change that ended it (a player leaving, or a link closing) settles meanwhile.
const ADDRESS_REDIAL_AFTER: Duration = Duration::from_millis(500);

/// How often a join by address has dialled again by itself, for each of the two causes ([`dial_again_by_address`]): each
/// has a bound of its own, so a full house waited out leaves the other's tries (@engine-architect).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Redials {
    changed: u32,
    busy: u32,
}

/// How long a join by address that ended with `failure`, after `redials` already, waits before it dials again by itself,
/// and the count with that dial; `None`: it doesn't, and the player is told. Two cases, counted apart:
/// - at most [`ADDRESS_REDIALS`] times, after [`ADDRESS_REDIAL_AFTER`]: a member its opener named left between the
///   welcome and the `Admit` ([`still_counted`]'s case, which the joiner can't fix and the next card already names), or
///   its link closed before it got in ([`LINK_CLOSED`]);
/// - as many players as can are joining already ([`crate::join::BUSY`]): after 1, 2, 4, then 8 s
///   ([`crate::join::BUSY_BACKOFF`]), and only then said (@coordinator-opus's ruling, 2026-12-21).
///
/// Never after a removal, however it is worded: a kick is no ban, so they would be back at once (@engine-architect).
fn dial_again_by_address(failure: Option<&str>, redials: Redials) -> Option<(Duration, Redials)> {
    let f = failure?;
    // Whoever was kicked is told so. After the welcome it reads as a closed link, too.
    if f.contains(pe_net::lifecycle::REMOVED) {
        return None;
    }
    if f.contains(crate::join::BUSY) {
        let wait = crate::join::BUSY_BACKOFF.get(redials.busy as usize).copied()?;
        return Some((wait, Redials { busy: redials.busy + 1, ..redials }));
    }
    (redials.changed < ADDRESS_REDIALS
        && (f.contains(STILL_COUNTED_MARK) || f.contains(LINK_CLOSED) || f.contains(PLAYER_LEFT)))
    .then_some((ADDRESS_REDIAL_AFTER, Redials { changed: redials.changed + 1, ..redials }))
}

/// Whether a join by address that failed with `e` dials again by itself.
#[cfg(test)]
pub(crate) fn dials_again(e: net::NetError) -> bool {
    dial_again_by_address(Some(&format!("Couldn't join: {}", join_failure(e).0)), Redials::default()).is_some()
}

/// A failed join by address that dials again by itself: why it failed, the wait before the dial, and the count with it.
struct Retry {
    why: String,
    wait: Duration,
    redials: Redials,
}

/// The words of [`crate::join::PLAYERS_CHANGED`] that say why: a member the opener's welcome named left before the
/// `Admit`. Without them the menu read it as [`counted_still`]'s case.
const PLAYER_LEFT: &str = "a player there left";

/// What a failed join says, in the menu and in a headless run's log.
fn join_failure(e: net::NetError) -> Failed {
    match e {
        net::NetError::Cancelled => Failed("the join was cancelled".into()),
        e if e.to_string().contains(PLAYER_LEFT) => {
            Failed(format!("couldn't join the session: {PLAYER_LEFT} meanwhile: join again"))
        }
        e if still_counted(&e.to_string()) => Failed(counted_still()),
        e => Failed(format!("couldn't join the session: {e}")),
    }
}

/// A join's failure when the opener's link closed before it got in, without a refusal this machine read: under load
/// (J's D in a loaded debug run) a link drop. A join by address dials again then too, as for a changed pin.
const LINK_CLOSED: &str = "the inviter's link closed";

/// What a join by address does after its redial's wait ([`ADDRESS_REDIAL_AFTER`]): `got`, what the manager's queue
/// gave meanwhile; `stopped`, whether a Cancel or a quit is set.
enum RedialStep {
    /// Nothing came and nothing stopped it: dial again, keeping the count.
    Redial(Want),
    /// The player asked for something meanwhile: that comes first, and the redials end.
    Handle(Want),
    /// A Cancel or a quit is set: the redials end, and the loop goes on to its want.
    End,
    /// The manager's queue closed: the manager stops.
    Closed,
}

fn after_redial_wait(got: Result<Want, std::sync::mpsc::RecvTimeoutError>, stopped: bool, redial: Want) -> RedialStep {
    match got {
        Ok(w) => RedialStep::Handle(w),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) if !stopped => RedialStep::Redial(redial),
        // A Cancel's flag set without its want (Asker::ask sets the flag, then queues the want) waits in the queue.
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => RedialStep::End,
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => RedialStep::Closed,
    }
}

/// The words [`counted_still`]'s line always carries, by which a failure is told to be its case.
const STILL_COUNTED_MARK: &str = "still counts you as a player";

/// A join refused because the opener still counts this machine as a player (design d3, M2), since it left moments
/// ago, its game closed without leaving (a restarted game can't pick up its old place yet, agreement.md 8), or the
/// invite is from before it left: a welcome that names this machine, a welcome whose members aren't the
/// invite's pin, or the opener's own refusal of an invite whose players changed (join.rs, `NotAdmitted`).
fn still_counted(refusal: &str) -> bool {
    refusal.contains("a member already")
        || refusal.contains("the invite pins")
        || refusal.contains("the players changed since the invite was made")
        || refusal.contains(STILL_COUNTED_MARK)
}

/// What the menu says for [`still_counted`] (design d3, M2): the session, not the member it was joined through, still
/// counts this player (no member is the session's host; the user, 11-30). This game can't tell whether the player left
/// or its game closed, so the line says what is true of each (@coordinator-opus's ruling, M3 A8 1h).
fn counted_still() -> String {
    crate::join::STILL_COUNTED.to_string()
}

/// This player's member key.
fn own_key(spec: &Spec) -> pe_net_crypto::identity::Identity {
    pe_net_crypto::identity::Identity::from_seed(&spec.seed)
}

/// pe-diverge (app.md 3, step 5), with fault bundles beside the identity file.
fn diverge(sim: Sim, identity: &std::path::Path) -> Result<Sim, Failed> {
    sim.with_early_entry(crate::world::enters_early())
        .with_diverge(pe_diverge::Config::default(), Some(crate::diverge::bundle_dir(identity)))
        .map_err(|e| Failed(format!("pe-diverge did not start: {e}")))
}

/// The options every session's simulation takes from the process: the shown present, the status line, the lag readout,
/// the hand feel, the moves, the link note, the slowdown, the coalescing window, and this session's tick trace and cut
/// log (D5: one file per session).
fn decorate(sim: Sim, kept: &Kept, ordinal: u32, rate: SimRate) -> Result<Sim, Failed> {
    // The last session's note about a link isn't this one's.
    *kept.link_notes.lock().unwrap_or_else(|e| e.into_inner()) = None;
    kept.dash_poses.clear();
    kept.desync_choice.clear();
    kept.joining.clear();
    let sim = sim
        .with_shown(kept.display_lead.clone())
        .with_status(kept.status.clone())
        .with_hand_feel(crate::handfeel::console())
        .with_moves(kept.moves.clone())
        .with_link_notes(kept.link_notes.clone())
        .with_dash_poses(kept.dash_poses.clone())
        .with_desync_choice(kept.desync_choice.clone())
        .with_joining(kept.joining.clone())
        .with_mesh_store(kept.meshes.clone())
        .with_away_notes(kept.away_notes.clone())
        .with_present(kept.present);
    // The frame-rate label's lag, the groups view, the re-run board and `--slow-frame` are the process's, and show
    // the present domain (B4).
    let sim = if kept.present {
        sim.with_lag(crate::lag::readout())
            .with_groups(pe_render::groups::slot())
            .with_resim(crate::resimview::board())
            .with_slow_frame(crate::slowframe::armed())
    } else {
        sim
    };
    #[cfg(test)]
    let sim = sim.with_leave_wait(kept.leave_wait);
    // `PE_COALESCE_MS=<ms>`: the coalesced pose rollbacks' window (crate::coalesce), 0 for none; default 100 ms.
    // `PE_COALESCE_TICKS=1`, the friend kit's off switch from when the window was in ticks, still turns it off.
    let var = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok());
    let sim = match (var("PE_COALESCE_MS"), var("PE_COALESCE_TICKS")) {
        (Some(ms), _) => {
            crate::out!("coalesced pose rollbacks: window {ms} ms (PE_COALESCE_MS)");
            sim.with_coalesce_window(std::time::Duration::from_millis(ms))
        }
        (None, Some(n)) if n <= 1 => {
            crate::out!("coalesced pose rollbacks: off (PE_COALESCE_TICKS={n})");
            sim.with_coalesce_window(std::time::Duration::ZERO)
        }
        (None, Some(n)) => {
            crate::out!("PE_COALESCE_TICKS={n} ignored: the window is now in host time (PE_COALESCE_MS)");
            sim
        }
        (None, None) => sim,
    };
    let env = |var: &str| std::env::var(var).ok().filter(|p| !p.is_empty()).map(|p| session_path(&p, ordinal));
    let sim = match env("PE_TICK_TRACE") {
        Some(path) => {
            let ms =
                std::env::var("PE_TICK_TRACE_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(crate::trace::LONG_MS);
            match crate::trace::TickTrace::create(std::path::Path::new(&path), ms, rate.hz()) {
                Ok(t) => {
                    crate::out!("tick trace: writing {path} (PE_TICK_TRACE)");
                    sim.with_tick_trace(t)
                }
                Err(e) => {
                    crate::err!("tick trace: couldn't open {path} ({e}); running without it");
                    sim
                }
            }
        }
        None => sim,
    };
    let sim = match env("PE_MOVE_LOG") {
        Some(path) => match crate::movelog::MoveLog::create(std::path::Path::new(&path), (kept.host)()) {
            Ok(l) => {
                crate::out!("move log: writing {path} (PE_MOVE_LOG): this player's own head and stick, each frame");
                sim.with_move_log(l)
            }
            Err(e) => {
                crate::err!("move log: couldn't open {path} ({e}); running without it");
                sim
            }
        },
        None => sim,
    };
    let sim = match env("PE_CUT_LOG") {
        Some(path) => match crate::cutlog::CutLog::create(std::path::Path::new(&path), (kept.host)()) {
            Ok(l) => {
                crate::out!("cut log: writing {path} (PE_CUT_LOG)");
                sim.with_cut_log(l)
            }
            Err(e) => {
                crate::err!("cut log: couldn't open {path} ({e}); running without it");
                sim
            }
        },
        None => sim,
    };
    Ok(sim)
}

/// A build service over this session's runner, with the build folder beside the identity file: the session's, and a
/// joiner's before it is admitted.
fn join_builder(inbox: pe_replica::logic::ModuleInbox, identity: &std::path::Path) -> Result<Arc<Builder>, String> {
    let toolchain = builds::toolchain().clone()?.0;
    let sdk = builds::sdk().clone()?.0;
    let config = builds::BuildConfig::new(toolchain, sdk, builds::build_dir(identity));
    Ok(Arc::new(Builder::new(config, inbox).map_err(|e| e.to_string())?))
}

/// The build service and its attester (builds.rs) over this session's runner and ports, with the build folder beside
/// the identity file. Without a toolchain this machine builds no script, and says so.
pub fn start_builds(
    inbox: pe_replica::logic::ModuleInbox,
    ports: &Ports,
    me: MemberKey,
    identity: &std::path::Path,
) -> Option<(BuildThread, Arc<Builder>)> {
    let started = (|| -> Result<_, String> {
        let builder = join_builder(inbox.clone(), identity)?;
        let thread =
            builds::spawn_attester(builder.clone(), inbox.clone(), ports.shared.clone(), ports.queue.clone(), me)
                .map_err(|e| e.to_string())?;
        Ok((thread, builder))
    })();
    started
        .map_err(|e| {
            crate::err!("pe-app: the build service did not start, so this machine builds no script: {e}");
            inbox.builds_nothing(e);
        })
        .ok()
}

impl Running {
    /// Whether its scripts are held back, as its world has it now.
    fn held(&self) -> crate::held::Held {
        self.my_domain.as_ref().and_then(|d| d.scripts()).map_or_else(Default::default, |s| s.switch.held())
    }

    /// (Q10) How far behind this machine runs its domain ([`sim::Behind`]).
    fn behind(&self) -> sim::Behind {
        #[cfg(test)]
        if let Some(b) = force_behind::get(&self.role) {
            return b;
        }
        self.sim.as_ref().map(SimThread::behind).unwrap_or_default()
    }

    /// Who may lose touch with the others if this machine leaves its domain now ([`crate::unlinked`]).
    fn unlinked(&self) -> crate::unlinked::Unlinked {
        self.sim.as_ref().map(SimThread::unlinked).unwrap_or_default()
    }

    /// (Regions) Whether something its player should have around them is still on its way.
    fn coming(&self) -> bool {
        self.sim.as_ref().is_some_and(SimThread::coming)
    }

    /// (Regions) What its player reads as long as a script that somebody couldn't build keeps them apart ([`crate::own_version`]).
    fn own_version(&self) -> Option<crate::own_version::Shown> {
        self.sim.as_ref().and_then(SimThread::own_version)
    }

    /// Whether it is the home and changes made in it aren't being saved.
    fn unsaved(&self) -> bool {
        self.no_saver || self.home.as_ref().is_some_and(crate::home::Saver::unsaved)
    }

    /// Whether it is the home, or what opened in the home's place.
    pub fn in_home(&self) -> bool {
        self.is_home
    }

    /// How far the tower game's install is, on the machine that opened a tower world ([`crate::tower::Install`]).
    pub fn install(&self) -> Option<crate::tower::Install> {
        self.tower.as_ref().and_then(crate::tower::Installer::state)
    }

    /// Whether its replica still imports: a joiner's world isn't in yet (B2).
    fn importing(&self) -> bool {
        self.sim.as_ref().is_some_and(SimThread::importing)
    }

    /// (T1) Whether nothing can undo any more that this machine is a player of its domain.
    fn settled_in(&self) -> bool {
        #[cfg(test)]
        if matches!(self.role, Role::Joiner { opener } if unsettled_gate::held(&opener)) {
            return false;
        }
        self.sim.as_ref().is_some_and(SimThread::settled_in)
    }

    /// (E2) Whether a joiner's world, in already, has yet to reach the domain's present.
    fn catching_up(&self) -> bool {
        #[cfg(test)]
        if self.port.is_some_and(behind_gate::held) {
            return true;
        }
        self.sim.as_ref().is_some_and(SimThread::catching_up)
    }

    /// (B2) Become the present domain: the frame slot starts over at this world, its simulation shows itself to the
    /// process and reads this machine's input, its dash services are installed, the voice thread takes its end, and
    /// the menu's invite and reply codes are its own. `Err`, with nothing changed but the slot's restart, if its
    /// simulation didn't take the presentation.
    fn arrive(&mut self, kept: &Kept) -> Result<(), String> {
        let sim = self.sim.as_ref().ok_or("it has no simulation")?;
        kept.slot.begin_world(WorldStart { display_delay: self.display_delay, look: self.look });
        sim.present(kept.presentation(), ENTER_WAIT)?;
        self.present = true;
        self.install_services();
        if let (Some(attach), Some(end)) = (&kept.voice, &self.voice_end) {
            attach(Some(end.clone()));
            self.voice = Some(attach.clone());
        }
        *kept.invite.lock().unwrap_or_else(|e| e.into_inner()) = self.invite_now.clone();
        *kept.replies.lock().unwrap_or_else(|e| e.into_inner()) = self.replies.clone();
        // Where this machine's player is now: every card names this session's tag at its next tick, and the
        // machine's socket hands it what no session claimed (one endpoint).
        kept.presence.set(self.tag);
        if let (Some(m), Some(t)) = (&self.mux, self.tag) {
            m.set_default(Some(t));
        }
        Ok(())
    }

    /// (B2) Stop being the present domain: its simulation shows itself to a slot and status line of its own, with no
    /// input, its dash services come out, and the voice thread gives its end back. `Err`, with nothing changed, if its
    /// simulation didn't take the presentation.
    fn depart(&mut self, kept: &Kept) -> Result<(), String> {
        let sim = self.sim.as_ref().ok_or("it has no simulation")?;
        sim.present(kept.away().presentation(), ENTER_WAIT)?;
        self.hand_back();
        Ok(())
    }

    /// Gives back what of this machine only the present domain has. Also of one whose simulation has ended, before another
    /// arrives: stopped later, it would take the voice from that one.
    fn hand_back(&mut self) {
        self.present = false;
        self.uninstall_services();
        if let Some(detach) = self.voice.take() {
            detach(None);
        }
    }

    /// Make this session's dash services the installed ones: it is present (B2).
    fn install_services(&self) {
        if let Some(d) = &self.my_domain {
            crate::mydomain::put(d);
        }
        if self.me.is_none() {
            return;
        }
        if let Some(s) = &self.spawner {
            crate::spawn::put(s);
        }
        if let Some(l) = &self.index {
            crate::index::put(l);
        }
        if let Some(a) = &self.archive {
            crate::archive::put(a);
        }
        if let Some(a) = &self.access {
            crate::address::put_access(a);
        }
        if let Some(p) = &self.ports {
            crate::cycles::install(p.queue.clone());
            crate::gov_desk::install(p.gov.clone());
        }
    }

    /// Take this session's dash services out where they are the installed ones: it is no longer present (B2).
    fn uninstall_services(&self) {
        if let Some(d) = &self.my_domain {
            crate::mydomain::uninstall_if(d);
        }
        if let Some(s) = &self.spawner {
            let _ = crate::spawn::uninstall_if(s);
        }
        if let Some(l) = &self.index {
            let _ = crate::index::uninstall_if(l);
        }
        if let Some(a) = &self.archive {
            let _ = crate::archive::uninstall_if(a);
        }
        if let Some(a) = &self.access {
            crate::address::uninstall_access_if(a);
        }
        if let Some(p) = &self.ports {
            crate::cycles::uninstall_if(&p.queue);
            crate::gov_desk::uninstall_if(&p.gov);
        }
    }

    /// Stops the session (design d3 section 2, M1), in the shutdown's order, each step bounded: pe-api's ports close
    /// first and any build in flight is killed, then the tower's installer, the spawn worker and the Index's reader, MCP
    /// and its agent, the attester, then the graceful leave when others share the world.
    /// `cut_short` (Cancel or Quit during the stop) ends the leave's wait early ([`crate::leave::CUT_WAIT`]).
    /// The simulation thread's end stops pe-net (closing every connection and the socket) and pe-diverge's writer.
    pub fn stop(mut self, cut_short: &AtomicBool) -> StopReport {
        let mut report = StopReport::default();
        // Whatever the rest of the stop meets, the player ended it.
        if let Some(m) = &self.mark {
            m.end();
        }
        // (Q6) Its browse server stops answering first.
        if let Some(s) = self.serve.take() {
            s.stop();
        }
        // Its card goes first: if it was the present session, none is present now ("Present at").
        if let Some(t) = self.tag {
            self.presence.ended(t);
        }
        // Voice first: it is presentation, and the voice thread lets go of this session's end before pe-net stops.
        if let Some(detach) = self.voice.take() {
            detach(None);
        }
        if let Some(p) = &self.ports {
            p.close();
        }
        if let Some(s) = &self.starting {
            s.tell();
        }
        // The builds in flight are killed before anything that may be waiting for one is waited for.
        let kill = || {
            if let Some(b) = self.builder.take() {
                b.cancel();
            }
        };
        if !crate::tower::stop(self.tower.take(), kill, SPAWN_STOP) {
            report.left_behind.push("pe-tower");
        }
        if let Some(d) = self.my_domain.take() {
            crate::mydomain::uninstall_if(&d);
            d.finish();
        }
        if let Some(p) = &self.ports {
            crate::cycles::uninstall_if(&p.queue);
            crate::gov_desk::uninstall_if(&p.gov);
        }
        if let Some(a) = self.access.take() {
            a.end();
            crate::address::uninstall_access_if(&a);
        }
        if let Some(s) = self.spawner.take() {
            // Only this session's own: in tests an opener and a joiner share one process, and each stops its own.
            let _ = crate::spawn::uninstall_if(&s);
            if !s.stop(SPAWN_STOP) {
                report.left_behind.push("pe-spawn");
            }
        }
        if let Some(l) = self.index.take() {
            let _ = crate::index::uninstall_if(&l);
            if !l.stop(INDEX_STOP) {
                report.left_behind.push("pe-index");
            }
        }
        if let Some(a) = self.archive.take() {
            let _ = crate::archive::uninstall_if(&a);
            if !a.stop(ARCHIVE_STOP) {
                report.left_behind.push("pe-archive");
            }
        }
        let mcp = self.mcp.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(m) = mcp {
            match m.stop_within(MCP_STOP) {
                Some(Ok(exited)) => crate::out!("mcp: stopped; the agent {exited:?}"),
                Some(Err(e)) => crate::err!("mcp: {e}"),
                None => report.left_behind.push("mcp"),
            }
        }
        if let Some(a) = self.attester.take()
            && !a.stop_within(ATTESTER_STOP)
        {
            report.left_behind.push("pe-attester");
        }
        if let Some(s) = self.starting.take()
            && !s.stop_within(ATTESTER_STOP)
        {
            report.left_behind.push("pe-starting");
        }
        if let Some(m) = self.marking.take()
            && !m.stop_within(ATTESTER_STOP)
        {
            report.left_behind.push("pe-script-mark");
        }
        if let Some(sim) = self.sim.take() {
            let (leave, stats) = if self.networked {
                let (outcome, stats, told) =
                    sim.leave_and_stop_within(&mut |line| crate::out!("{line}"), cut_short, SIM_STOP);
                report.told = told;
                (Some(outcome), stats)
            } else {
                (None, sim.stop_within(SIM_STOP))
            };
            report.leave = leave;
            match stats {
                Some(s) => {
                    // Session 1's line reads as it always has, for the scripts that read it.
                    if self.ordinal <= 1 {
                        crate::out!("simulation: {s:?}");
                    } else {
                        crate::out!("simulation (session {}): {s:?}", self.ordinal);
                    }
                    report.stats = Some(s);
                }
                None => report.left_behind.push("pe-sim"),
            }
        }
        // My Domain's last save, of the state the simulation last published.
        if let Some(h) = self.home.take() {
            h.stop();
        }
        // The console's replay ask is the present domain's (B4): a connected domain's stop leaves it.
        if self.present {
            crate::replay::clear_request();
        }
        if self.ordinal <= 1 && crate::fault::disarm() {
            crate::out!("FAULT INJECTION: the test fault ended with session 1; later sessions run without it");
        }
        if !report.left_behind.is_empty() {
            crate::err!("pe-app: session {}'s stop left behind: {}", self.ordinal, report.left_behind.join(", "));
        }
        report
    }

    /// The opener's invite, if this is an opener's session: the first one.
    pub fn invite(&self) -> Option<&str> {
        match &self.role {
            Role::Opener { invite, .. } => Some(invite),
            _ => None,
        }
    }

    /// The opener's current invite: the first, or the fresh one that replaced the last one used.
    pub fn current_invite(&self) -> Option<Invite> {
        self.invite_now.as_ref().and_then(|s| s.lock().unwrap_or_else(|e| e.into_inner()).clone()).map(|p| p.invite)
    }
}

/// (Join alignment A7; C3 (b)) What the manager offers after this machine's own fold ended its membership: to ask
/// again where it last joined, only after a void `Admit`, never after a kick, a closing, a full session or a split
/// (@coordinator-opus, 2026-12-09; the split-on-proof item: the way back is a new session together).
fn rejoin_offer(
    end: crate::join::OwnEnd,
    last_join: &Option<(crate::address::Target, Option<MemberKey>)>,
) -> Option<(crate::address::Target, Option<MemberKey>)> {
    use crate::join::OwnEnd::{AdmissionVoid, Apart, ComesInAnew, FarBehind};
    matches!(end, AdmissionVoid | Apart { .. } | FarBehind { .. } | ComesInAnew { .. })
        .then(|| last_join.clone())
        .flatten()
}

// ---- the manager (design d3 section 2) -------------------------------------------------------------------------

/// What the menu and the console ask of the sessions.
#[derive(Clone, Debug)]
pub enum Want {
    /// Leave this session for a new one of this machine's own (New session, Leave).
    New,
    /// Open My Domain again with its scripts held back ([`crate::held`]), from wherever this machine is; the home that runs
    /// ends first.
    WithoutScripts,
    /// Leave this session for the built-ins sandbox (My Domain's Built-ins tab).
    Builtins,
    /// Leave this session for a world that comes with the game, fresh ([`crate::shipped`]). In the home, only once it is
    /// saved.
    Shipped(Shipped),
    /// Leave this session for a saved version of a domain, which opens as a session of its own. What is saved here is saved
    /// first, or this machine stays.
    OpenSaved(Version),
    /// Leave this session and join the one this invite names.
    Join(Invite),
    /// Join the domain at this address (M2, `crate::address`): its status card is asked first, from the running session,
    /// so an address that doesn't answer, or can't be joined, leaves this machine where it is. With a favourite's
    /// saved key, the card must carry it.
    JoinAddress(crate::address::Target, Option<MemberKey>),
    /// Stop a swap under way: a join's waits until it says it is ready, or a leave's wait.
    Cancel,
    /// End the run: leave the session, or stop a join, and end the manager.
    Quit,
    /// A session's end (the Sim's callbacks), by the session's id (its ordinal): the present one's goes back to a
    /// session of this machine's own, saying why; a connected one's is disconnected, saying why. Routed by where that
    /// session is when the end arrives, so a Travel since it started can't misroute it (@engine-architect's High on
    /// B2).
    Ended(u32, End, String),
    /// (Domain browser M2, background connect) Join the domain at this address in the background: this machine stays
    /// present where it is, and the new domain runs connected beside it ([`View::connected`]), at most
    /// [`MAX_DOMAINS`] in all.
    Connect(crate::address::Target, Option<MemberKey>),
    /// Leave the connected domain with this id ([`Connected::id`]).
    Disconnect(u32),
    /// (B2, E2) Be present in the connected domain with this id, without joining again: the present domain becomes a
    /// connected one. It waits until that domain is in and has reached its present, then the fog closes in, and only
    /// then does this machine change domains. Cancel, or another want that changes the present domain, calls it off;
    /// the domain stays connected.
    Enter(u32),
    /// (E2) Enter the domain at this address: [`Want::Connect`], then [`Want::Enter`] by itself. One this machine is
    /// connected to already is entered as it is. A join that fails changes nothing here.
    EnterAddress(crate::address::Target, Option<MemberKey>),
    /// (T1) As [`Want::Enter`], and then leave the domain this machine was in: it stays connected until the other one has
    /// taken this player in for good ([`leave_behind`]), so whatever goes wrong before that changes nothing here.
    Travel(u32),
    /// (T1) Travel to the domain at this address: [`Want::Connect`], then [`Want::Travel`] by itself. Called off before
    /// this machine is there, the domain is left again.
    TravelAddress(crate::address::Target, Option<MemberKey>),
    /// (B6) The connect with this id joined: its thread left the session in the connect's slot for the manager.
    Joined(u32),
    /// (The slow member's jump) The player pressed "catch up": the present session takes the others' world now
    /// ([`sim::SimThread::catch_up_now`]). Its outcome is told as a notice.
    CatchUp,
    /// (Regions) The player leaves their own version and joins the others again ([`crate::own_version`]).
    JoinAgain,
}

/// How a session ended ([`Want::Ended`]).
#[derive(Clone, Debug)]
pub enum End {
    /// Its join failed while it imported.
    JoinFailed,
    /// (Join alignment A7) This machine's own fold ended its membership: offered to ask to join again only after a
    /// void `Admit` (C3 (b)).
    Removed(crate::join::OwnEnd),
}

/// A swap's step, for the menu (D2: the step, a count of seconds, the bound when it is long).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Leaving the session, for at most `bound` (the leave's, with others present).
    Leaving { since: Instant, bound: Option<Duration> },
    /// Joining `who`'s session; `ready` once this machine told them it is ready, when Cancel stops being offered.
    Joining { who: MemberKey, since: Instant, ready: bool },
    /// Starting a session of this machine's own.
    Opening { since: Instant },
    /// Becoming present in the connected domain named `to` ([`Want::Enter`], or [`Want::Travel`] if `leaving` this one):
    /// the fog closes in while `closing`, when Cancel is offered; then the domains change.
    Entering { to: String, since: Instant, closing: bool, leaving: bool },
}

impl Step {
    /// The menu's line for this step, `now` being the time it is drawn.
    pub fn line(&self, now: Instant) -> String {
        let secs = |since: &Instant| now.saturating_duration_since(*since).as_secs();
        match self {
            Step::Leaving { since, bound: Some(b) } => {
                format!("Leaving the session… {} s (up to {} s)", secs(since), b.as_secs())
            }
            Step::Leaving { since, bound: None } => format!("Leaving the session… {} s", secs(since)),
            Step::Joining { who, since, ready: false } => {
                format!("Joining {}'s session… {} s", crate::leave::player(*who), secs(since))
            }
            Step::Joining { who, since, ready: true } => format!(
                "Joining {}'s session… {} s (they've let you in: this can't be cancelled)",
                crate::leave::player(*who),
                secs(since)
            ),
            Step::Opening { since } => format!("Starting a session of your own… {} s", secs(since)),
            Step::Entering { to, since, leaving: true, .. } => format!("Travelling to {to}… {} s", secs(since)),
            Step::Entering { to, since, .. } => format!("Entering {to}… {} s", secs(since)),
        }
    }
}

/// What the menu reads each frame: the running session's role, a swap's step, and the last failure, which stays until
/// the player dismisses it (D3).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    /// The running local starter, if any. A visitor cannot start it over for someone else.
    pub shipped: Option<Shipped>,
    /// The saved version of a domain that is open, if one is.
    pub version: Option<Version>,
    /// Current display name, replaced alongside the role on arrival.
    pub label: String,
    pub role: Option<Role>,
    pub step: Option<Step>,
    pub failure: Option<String>,
    /// (Join alignment A7; the user's C3 (b)) After this machine was removed from a session it joined: where to ask to
    /// join again at once, as a new join (a kick is not a ban). Cleared with the failure line.
    pub rejoin: Option<(crate::address::Target, Option<MemberKey>)>,
    /// Why no friend can use the opener's invite now: the session is full, or a player's join holds it
    /// ([`crate::join::Published`]).
    pub invite_unavailable: Option<&'static str>,
    /// (Background connect) The domains this machine is connected to but not present in, oldest first.
    pub connected: Vec<Connected>,
    /// (Q10) How far behind this machine runs the present domain, in whole seconds, while the indicator's rule shows it
    /// (the Sessions page's row: "4 s behind").
    pub behind_s: Option<u32>,
    /// Who may lose touch with the others if this machine leaves the present domain now ([`crate::unlinked`]).
    pub unlinked: crate::unlinked::Unlinked,
    /// (Regions) Whether something the player should have around them in the present domain is still on its way.
    pub coming: bool,
    /// (Regions) What the player reads as long as a script that somebody couldn't build keeps them apart ([`crate::own_version`]).
    pub own_version: Option<crate::own_version::Shown>,
    /// How far the present domain's tower game is from working buttons, on the machine that opened it; `None` in any
    /// other world, and for a joiner.
    pub install: Option<crate::tower::Install>,
    /// Whether the present domain has its scripts held back, with its session's ordinal ([`tell_held`]).
    pub scripts: (u32, crate::held::Held),
    /// (B7) The present domain's line, if networked: a Sessions page row whose card names it is where the player is.
    pub line: Option<LineId>,
}

/// The most domains this machine is in at once: the present one and the connected ones (the plan's Q3 default, set
/// after B8's measurement; @coordinator-opus).
pub const MAX_DOMAINS: usize = 3;

/// Why a Connect is refused with `connected` domains connected already (besides the present one): `None` if it may go
/// ahead.
fn connect_refusal(connected: usize) -> Option<String> {
    (1 + connected >= MAX_DOMAINS)
        .then(|| format!("you're in {MAX_DOMAINS} domains already, the most at once: disconnect from one first"))
}

/// A domain this machine is connected to in the background, as the menu shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Connected {
    /// The installed home can stay connected while visiting another domain.
    pub home: bool,
    /// Names it for [`Want::Disconnect`]: the session's ordinal, never reused in a run.
    pub id: u32,
    /// The domain's name as players see it.
    pub label: String,
    pub role: Role,
    /// Its world is in: the join's import ended, so it can be travelled to (B2).
    pub ready: bool,
    /// (B6) Its join still runs, in the background: Disconnect cancels it.
    pub joining: bool,
    /// (E2) This machine enters it as soon as it is ready.
    pub entering: bool,
    /// (Q10) How far behind this machine runs it, as [`View::behind_s`].
    pub behind_s: Option<u32>,
    /// As [`View::unlinked`].
    pub unlinked: crate::unlinked::Unlinked,
    /// The port its session listens on (B5: a port of the OS's choice).
    pub port: Option<u16>,
    /// Its line, which its status card names (B7: a row for it offers Travel).
    pub line: Option<LineId>,
}

/// The sessions' manager: a thread that owns the running session and carries out each [`Want`] in turn.
pub struct Manager {
    tx: Sender<Want>,
    view: Arc<Mutex<View>>,
    cancel: Arc<AtomicBool>,
    quitting: Arc<AtomicBool>,
    cut: Arc<AtomicBool>,
    invite: CurrentInvite,
    /// The manager's thread; it ends with the run's final leave, if a session was running.
    thread: Option<std::thread::JoinHandle<Option<sim::LeaveOutcome>>>,
}

/// What the menu and the console send through: cheap to clone.
#[derive(Clone)]
pub struct Asker {
    tx: Sender<Want>,
    view: Arc<Mutex<View>>,
    cancel: Arc<AtomicBool>,
    /// Set by a Quit and never cleared: the manager starts nothing more, whatever it was doing (@design-reviewer's M1).
    quitting: Arc<AtomicBool>,
    /// Cuts the run's final leave short: set by a second Quit, or by a Cancel after the Quit. The first Quit doesn't
    /// set it, so the quitting member's `Leave` goes out and it votes until the others confirm it (app.md 4); `cancel`,
    /// which the first Quit does set, is the swap's: it stops a join in flight and cuts a leave for another session.
    cut: Arc<AtomicBool>,
    /// The running opener's current invite ([`Kept::invite`]).
    invite: CurrentInvite,
}

impl Asker {
    /// Asks for `w`. Cancel and Quit also set the swap's cancel at once, which a join's waits and a leave's wait see
    /// within a few milliseconds; the run's final leave sees only `cut`, which a second Quit, or a Cancel after the
    /// Quit, sets. Once a join has said it is ready, Cancel is refused (design d3, L2): `false`. The
    /// check and the store happen under the view's lock, which the join's `ready` also takes, so a Cancel either
    /// comes before `JoinReady` (and it isn't sent) or is refused.
    pub fn ask(&self, w: Want) -> bool {
        match &w {
            Want::Cancel => {
                let v = self.view.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(v.step, Some(Step::Joining { ready: true, .. })) {
                    return false;
                }
                self.cancel.store(true, Ordering::Release);
                if self.quitting.load(Ordering::Acquire) {
                    self.cut.store(true, Ordering::Release);
                }
            }
            Want::Quit => {
                if self.quitting.swap(true, Ordering::AcqRel) {
                    self.cut.store(true, Ordering::Release);
                }
                self.cancel.store(true, Ordering::Release);
            }
            _ => {}
        }
        self.tx.send(w).is_ok()
    }

    pub fn view(&self) -> View {
        let mut v = self.view.lock().unwrap_or_else(|e| e.into_inner()).clone();
        // An opener's invite is the current one: a fresh one replaces each one used (joins at n >= 3).
        if let Some(Role::Opener { invite, expires_unix_s, .. }) = &mut v.role
            && let Some(now) = current_invite(&self.invite)
        {
            *invite = now.invite.encode();
            *expires_unix_s = now.invite.expiry_unix_s;
            v.invite_unavailable = now.unavailable;
        }
        v
    }

    /// The player dismissed the failure line.
    pub fn dismiss(&self) {
        let mut v = self.view.lock().unwrap_or_else(|e| e.into_inner());
        (v.failure, v.rejoin) = (None, None);
    }

    /// (A7; C3 (b)) The player asked to join again where this machine was removed from: a new join by address. They may be back
    /// in the domain they came from, so it leaves that one only once it is there.
    pub fn rejoin(&self) -> bool {
        let offer = {
            let mut v = self.view.lock().unwrap_or_else(|e| e.into_inner());
            v.failure = None;
            v.rejoin.take()
        };
        offer.is_some_and(|(target, pinned)| self.ask(Want::TravelAddress(target, pinned)))
    }
}

impl Manager {
    /// Takes over `first`, the session main.rs started, and carries out what is asked from now on.
    pub fn spawn(spec: Spec, kept: Kept, first: Running) -> std::io::Result<Manager> {
        let (tx, rx) = std::sync::mpsc::channel();
        let cut_off = (!spec.safe && first.home_refused.is_none())
            .then(|| crate::home::versions::Versions::beside(&spec.identity).cut_off())
            .is_some_and(|n| n.is_ok_and(|n| n > 0));
        let view = Arc::new(Mutex::new(View {
            label: first.label.clone(),
            shipped: first.shipped,
            version: first.version,
            role: Some(first.role.clone()),
            line: first.line,
            failure: first.home_refused.or(cut_off.then_some(CUT_OFF)).map(String::from),
            ..View::default()
        }));
        let cancel = Arc::new(AtomicBool::new(false));
        let quitting = Arc::new(AtomicBool::new(false));
        let cut = Arc::new(AtomicBool::new(false));
        let (v, c, q, k, t) = (view.clone(), cancel.clone(), quitting.clone(), cut.clone(), tx.clone());
        let invite = kept.invite.clone();
        let thread = std::thread::Builder::new()
            .name("pe-session".into())
            .stack_size(SESSION_STACK)
            .spawn(move || manage(&spec, &kept, first, &rx, &t, &v, &c, &q, &k))?;
        Ok(Manager { tx, view, cancel, quitting, cut, invite, thread: Some(thread) })
    }

    pub fn asker(&self) -> Asker {
        Asker {
            tx: self.tx.clone(),
            view: self.view.clone(),
            cancel: self.cancel.clone(),
            quitting: self.quitting.clone(),
            cut: self.cut.clone(),
            invite: self.invite.clone(),
        }
    }

    /// Ends the run: the running session leaves gracefully (or a join in flight stops), and the manager's thread is
    /// joined. Returns how the final leave ended, if a session was running then.
    pub fn quit(mut self) -> Option<sim::LeaveOutcome> {
        let _ = self.asker().ask(Want::Quit);
        self.thread.take().and_then(|t| t.join().ok().flatten())
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        if let Some(t) = self.thread.take() {
            // Dropped without `quit`: no graceful leave is waited for.
            self.quitting.store(true, Ordering::Release);
            self.cancel.store(true, Ordering::Release);
            self.cut.store(true, Ordering::Release);
            let _ = self.tx.send(Want::Quit);
            let _ = t.join();
        }
    }
}

/// The running opener's current invite, if one runs.
fn current_invite(c: &CurrentInvite) -> Option<crate::join::Published> {
    let slot = c.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    slot.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_view(view: &Mutex<View>, f: impl FnOnce(&mut View)) {
    let mut v = view.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut v);
    // Whoever reads the view between two changes sees this one: with no step under way, the present domain is never
    // among the connected ones too (tier 2 run 51041356067).
    #[cfg(test)]
    if v.step.is_none() && v.role.is_some() && v.line.is_some() {
        assert!(v.connected.iter().all(|c| c.line != v.line), "shown as present and as connected at once: {v:?}");
    }
}

/// The menu shows `r` as the present domain, and no longer among the connected ones, in one change.
fn show_present(v: &mut View, r: &Running) {
    (v.role, v.line) = (Some(r.role.clone()), r.line);
    v.label.clone_from(&r.label);
    v.shipped = r.shipped;
    v.version = r.version;
    v.connected.retain(|c| c.id != r.ordinal);
}

/// The manager's loop: one want at a time, until Quit. A Quit is sticky (`quitting`): whatever is under way when it
/// comes, the manager starts nothing more (@design-reviewer's M1). Returns how the run's final leave ended, if a session
/// was running then; only `cut` cuts that leave short.
#[allow(clippy::too_many_arguments)]
fn manage(
    spec: &Spec,
    kept: &Kept,
    first: Running,
    rx: &std::sync::mpsc::Receiver<Want>,
    tx: &Sender<Want>,
    view: &Mutex<View>,
    cancel: &AtomicBool,
    quitting: &AtomicBool,
    cut: &Arc<AtomicBool>,
) -> Option<sim::LeaveOutcome> {
    let mut ordinal = first.ordinal;
    let mut current = Some(first);
    // (B1) The domains connected in the background, oldest first, each with its id.
    let mut away: Vec<(u32, Running)> = Vec::new();
    // (B6) The connects whose join still runs, each on a thread of its own.
    let mut joins: Vec<Pending> = Vec::new();
    // (E1) The domains being left in the background.
    let mut leaves = Leaves::default();
    // (E2) The Enter under way: one at a time, the last one asked for.
    let mut entering: Option<Entering> = None;
    // (T1) The domains to leave once the one this machine travelled to has taken it in for good.
    let mut came_from: Vec<CameFrom> = Vec::new();
    // (T1) A travel's join by address that dials again by itself, and when.
    let mut again: Option<Again> = None;
    // (B6) Wants a redial's wait set aside (a connect's or a session's end): handled once the redial went.
    let mut later: std::collections::VecDeque<Want> = std::collections::VecDeque::new();
    // How often a join by address has dialled again ([`dial_again_by_address`]); the want to handle next without
    // waiting (a redial, or what arrived while one waited); and whether it is the manager's own redial.
    let (mut redials, mut pending, mut redialling) = (Redials::default(), None::<Want>, false);
    // Whether the join being dialled again found the home running in the background ([`back_home`]): it is present
    // only while the redial waits, and goes back there as the redial leaves it.
    let mut home_waits = false;
    // How long the line about held scripts still shows ([`tell_held`]).
    let mut held_until = None;
    let mut role_news = crate::role_news::RoleNews::default();
    let mut mail_news = crate::messages::News::default();
    // (A7; C3 (b)) Where this machine last asked to join, offered again if that session removes it.
    let mut last_join: Option<(crate::address::Target, Option<MemberKey>)> = None;
    loop {
        // (Q10) How far behind each domain runs, every pass: after whatever the last want changed (a Travel's
        // present domain is no longer named as behind), and at least every BEHIND_POLL (@design-reviewer's L2).
        leaves.forget_ended();
        // (E2) An Enter goes on between wants, so a Quit or a Cancel is answered while the fog closes.
        if !quitting.load(Ordering::Acquire) {
            let own = enter_on(kept, view, cancel, &mut entering, &mut came_from, &mut current, &mut away, &joins);
            let_go(own, &mut joins, &mut away, &mut leaves);
            leave_behind(&mut came_from, entering.as_ref(), current.as_ref(), &mut away, &mut leaves);
        }
        show_away(view, kept, &away, &joins, &entering);
        show_behind(view, kept, current.as_ref(), &away);
        let scripts = current.as_ref().map(|r| (r.ordinal, r.is_home, r.held()));
        tell_held(&kept.status, view, scripts, &mut held_until, Instant::now());
        let table = current.as_ref().and_then(|r| Some((r, r.ports.as_ref()?.gov.table()?, r.me?)));
        let role = table.as_ref().map(|(r, t, me)| (r.ordinal, r.label.as_str(), t.as_ref(), *me));
        role_news.look(&kept.status, role, Instant::now());
        let asks = table.as_ref().filter(|(_, t, me)| t.is_admin(me));
        let asks = asks.and_then(|(r, t, _)| Some(r.ports.as_ref()?.gov.asking().asks(t)));
        role_news.look_asks(&kept.status, asks.unwrap_or_default(), Instant::now());
        if let Some(s) = crate::standing::installed() {
            mail_news.look(&kept.status, &s.mail(), Instant::now());
        }
        // What the player asked for meanwhile is in `rx`, and goes first: it ends the redials.
        let mut dials = Redials::default();
        let w = match pending.take().or_else(|| later.pop_front()) {
            Some(w) => w,
            None if again.as_ref().is_some_and(|a| Instant::now() >= a.at) => match rx.try_recv() {
                Ok(w) => w,
                Err(_) => {
                    let a = again.take().expect("just looked");
                    set_view(view, |v| v.step = None);
                    dials = a.redials;
                    Want::TravelAddress(a.to, a.pinned)
                }
            },
            // While the menu shows a connected domain as still importing, its list is read again every IMPORT_POLL, so
            // it says when that domain can be travelled to (B2). Decided by what was shown, not by the imports now: one
            // that ends between the refresh and this check is still shown (@neon-reviewer's Medium).
            // (Q10) Otherwise every BEHIND_POLL, for how far behind each domain runs.
            None => match rx.recv_timeout(match &entering {
                Some(e) if e.fog.is_some() => FOG_POLL,
                Some(_) => IMPORT_POLL,
                None if shows_importing(view) || !came_from.is_empty() || again.is_some() => IMPORT_POLL,
                None => BEHIND_POLL,
            }) {
                Ok(w) => w,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            },
        };
        if quitting.load(Ordering::Acquire) {
            break;
        }
        // Only the manager's own redial keeps the count; any other want starts it over, and a player's own join by
        // address starts with no failure line, so its first failure is new (@shader-reviewer's L1).
        if !std::mem::take(&mut redialling) {
            redials = Redials::default();
            home_waits = false;
            if matches!(w, Want::JoinAddress(..)) {
                set_view(view, |v| v.failure = None);
            }
        }
        // What is about another domain, connected in the background, leaves it going.
        let beside = matches!(
            w,
            Want::Joined(_)
                | Want::Ended(..)
                | Want::CatchUp
                | Want::JoinAgain
                | Want::Connect(..)
                | Want::Disconnect(_)
        );
        if !beside && again.take().is_some() {
            set_view(view, |v| v.step = None);
        }
        let travels = matches!(w, Want::TravelAddress(..));
        let enters = travels || matches!(w, Want::EnterAddress(..));
        let mut by_address = match &w {
            Want::JoinAddress(addr, pinned) => Some((addr.clone(), *pinned)),
            _ => None,
        };
        // (A7; C3 (b)) Where this machine last joined: offered again if it is removed from that session.
        match &w {
            Want::JoinAddress(addr, pinned) => last_join = Some((addr.clone(), *pinned)),
            Want::Join(invite) => {
                last_join = invite.addrs.first().map(|a| (crate::address::Target::At(*a), Some(MemberKey(invite.key))))
            }
            Want::New | Want::WithoutScripts | Want::Builtins | Want::Shipped(_) | Want::OpenSaved(_) => {
                last_join = None;
            }
            _ => {}
        }
        let goes = matches!(w, Want::Travel(_));
        let lost = matches!(w, Want::Ended(..));
        let next = match w {
            // Only an Enter is under way between wants, and it is called off; a stray Cancel only clears the flag.
            Want::Cancel => {
                let own = call_off(kept, view, &mut entering);
                let_go(own, &mut joins, &mut away, &mut leaves);
                cancel.store(false, Ordering::Release);
                continue;
            }
            Want::CatchUp => {
                if let Some(sim) = current.as_ref().and_then(|r| r.sim.as_ref()) {
                    sim.catch_up_now();
                }
                continue;
            }
            Want::JoinAgain => {
                if let Some(sim) = current.as_ref().and_then(|r| r.sim.as_ref()) {
                    sim.join_again();
                }
                continue;
            }
            Want::Quit => break,
            Want::New => Start::Open,
            // A home in the background ends too: it has the home's lock, and its scripts run.
            Want::WithoutScripts => {
                if let Some(at) = away.iter().position(|(_, r)| r.is_home) {
                    leaves.start(away.remove(at).1, false);
                }
                Start::WithoutScripts
            }
            Want::Builtins => Start::Builtins,
            // The home closes for it, so it is saved first: if it can't be, the player stays there and is told why
            // (@coordinator-opus). Its stop saves once more, with what changed since.
            Want::Shipped(w) => {
                if let Some(why) = unsaved_here(current.as_ref(), view) {
                    crate::err!("pe-app: {} not opened: {why}", w.name());
                    continue;
                }
                Start::Shipped(w)
            }
            Want::OpenSaved(v) => {
                // It is here already, or it couldn't be opened: nothing closes for that.
                if current.as_ref().is_some_and(|r| r.version == Some(v)) {
                    continue;
                }
                let versions = crate::home::versions::Versions::beside(&spec.identity);
                if let Err(e) = versions.lock(&v).and_then(|_| versions.open(&v)) {
                    set_view(view, |view| view.failure = Some(format!("That saved version didn't open: {e}")));
                    continue;
                }
                if let Some(why) = unsaved_here(current.as_ref(), view) {
                    crate::err!("pe-app: a saved version not opened: {why}");
                    continue;
                }
                Start::Saved(v)
            }
            // Before anything stops, as a join by address: an invite names no line, so by what else it says.
            Want::Join(invite) => match already_in(&invite, None, current.as_ref(), &away, &joins, &leaves) {
                Some(why) => {
                    set_view(view, |v| (v.failure, v.step) = (Some(format!("Couldn't join: {why}")), None));
                    continue;
                }
                None => Start::Join(invite),
            },
            Want::JoinAddress(target, pinned) => {
                let mine = current.as_ref().and_then(|r| r.me);
                // A redial that ends here still showed the join: without a step cleared, the menu stayed at "joining".
                let ended = |why| set_view(view, |v| (v.failure, v.step) = (Some(why), None));
                match resolve_target(&target, pinned, mine) {
                    // Before anything stops: a domain this machine is in already isn't joined again (it would stop
                    // the present one, and the inviter then refuses a member it has).
                    Ok((invite, _, line))
                        if let Some(why) = already_in(&invite, line, current.as_ref(), &away, &joins, &leaves) =>
                    {
                        ended(format!("Couldn't join: {why}"));
                        continue;
                    }
                    Ok((invite, _, _)) => Start::Join(invite),
                    Err(Unreached::Said(why)) => {
                        ended(why);
                        continue;
                    }
                    Err(Unreached::Failed(why)) => {
                        ended(format!("Couldn't join: {why}"));
                        continue;
                    }
                }
            }
            // (T1) Lost before it had taken this machine in for good: back to the domain it came from.
            Want::Ended(id, end, why)
                if current.as_ref().is_some_and(|r| r.ordinal == id)
                    && let Some(from) = came_from.iter().find(|c| c.to == id).map(|c| c.from)
                    && away.iter().any(|(n, _)| *n == from) =>
            {
                came_from.retain(|c| c.to != id);
                let own = lost_here(kept, view, &mut entering);
                let_go(own, &mut joins, &mut away, &mut leaves);
                let i = away.iter().position(|(n, _)| *n == from).expect("the one it came from is nobody's own");
                let (from, mut back) = away.remove(i);
                let mut gone = current.take().expect("present, as just seen");
                let offer = match end {
                    End::Removed(end) => rejoin_offer(end, &gone.asked),
                    End::JoinFailed => None,
                };
                let line = format!("Couldn't travel to {}: {why}", gone.label);
                // Its simulation may have ended with it, and then shows nothing any more.
                if let Err(e) = gone.depart(kept) {
                    crate::err!("pe-app: {} is gone: {e}", gone.label);
                    gone.hand_back();
                }
                match back.arrive(kept) {
                    Ok(()) => {
                        set_view(view, |v| {
                            show_present(v, &back);
                            (v.failure, v.rejoin) = (Some(line), offer);
                        });
                        leaves.start(gone, true);
                        current = Some(back);
                        continue;
                    }
                    // It can't show either: a session of this machine's own, as after any lost domain.
                    Err(e) => {
                        crate::err!("pe-app: couldn't go back to {}: {e}", back.label);
                        away.push((from, back));
                        current = Some(gone);
                        set_view(view, |v| (v.failure, v.rejoin) = (Some(line), offer));
                        Start::Open
                    }
                }
            }
            Want::Ended(id, end, why) if current.as_ref().is_some_and(|r| r.ordinal == id) => match end {
                End::JoinFailed => {
                    set_view(view, |v| v.failure = Some(format!("Couldn't join: {why}")));
                    Start::Open
                }
                // (Regions, step 4) They were apart from the others for too long ([`crate::way_out`]), and join them again by themselves.
                // What couldn't be reached is offered, as after any end, and so is one that doesn't get in.
                End::Removed(
                    crate::join::OwnEnd::Apart { to, .. }
                    | crate::join::OwnEnd::FarBehind { to, .. }
                    | crate::join::OwnEnd::JoinsAgain { to, .. }
                    | crate::join::OwnEnd::ComesInAnew { to },
                ) if let Some((at, pinned, invite)) = back_to(to, current.as_ref()) => {
                    let line = format!("{why} {}", crate::way_out::JOINS_AGAIN);
                    set_view(view, |v| (v.failure, v.rejoin) = (Some(line), Some((at.clone(), pinned))));
                    last_join = Some((at.clone(), pinned));
                    by_address = Some((at, pinned));
                    Start::Join(invite)
                }
                End::Removed(end) => {
                    let asked = current.as_ref().and_then(|r| r.asked.clone());
                    let offer = rejoin_offer(end, &asked);
                    let label = current.as_ref().map_or("", |r| &r.label);
                    let why = crate::last_admin::at_home(end, label).unwrap_or(why);
                    set_view(view, |v| (v.failure, v.rejoin) = (Some(why), offer));
                    Start::Open
                }
            },
            Want::Connect(target, pinned)
            | Want::EnterAddress(target, pinned)
            | Want::TravelAddress(target, pinned) => {
                let what = if enters { couldnt(travels) } else { "Couldn't connect" };
                if travels {
                    set_view(view, |v| v.failure = None);
                }
                let refused = |why: &str| set_view(view, |v| v.failure = Some(format!("{what}: {why}")));
                let full = connect_refusal(away.len() + joins.len());
                // An Enter may name a domain that is connected already, which only its card tells.
                if let Some(why) = full.as_ref().filter(|_| !enters) {
                    refused(why);
                    continue;
                }
                let mine = current.as_ref().and_then(|r| r.me);
                match resolve_target(&target, pinned, mine) {
                    // The card can take seconds to answer: a Quit meanwhile starts nothing more.
                    Ok(_) if quitting.load(Ordering::Acquire) => break,
                    Ok((invite, _, line)) if enters && let Some(id) = connected_as(&invite, line, &away, &joins) => {
                        pending = Some(if travels { Want::Travel(id) } else { Want::Enter(id) });
                    }
                    Ok((invite, _, line))
                        if let Some(why) = already_in(&invite, line, current.as_ref(), &away, &joins, &leaves) =>
                    {
                        refused(&why);
                    }
                    // With no room for one more, a domain that is to be left anyway makes room, else the one this machine is
                    // in, first, as a plain join does.
                    Ok(_) if full.is_some() && travels => {
                        came_from.retain(|c| away.iter().any(|(n, _)| *n == c.from));
                        pending = Some(if came_from.is_empty() {
                            Want::JoinAddress(target, pinned)
                        } else {
                            leave_now(&mut came_from, 0, &mut away, &mut leaves);
                            Want::TravelAddress(target, pinned)
                        });
                    }
                    Ok(_) if let Some(why) = &full => refused(why),
                    Ok((invite, label, line)) => {
                        ordinal += 1;
                        let asked = (target.clone(), pinned);
                        match start_connect(spec, kept, invite, line, label, asked, tx, ordinal) {
                            Ok(p) => {
                                joins.push(p);
                                if travels {
                                    // One at a time: whichever was under way ends here.
                                    let own = call_off(kept, view, &mut entering);
                                    let_go(own, &mut joins, &mut away, &mut leaves);
                                    let own = Some(Own { to: target, pinned, redials: dials });
                                    entering = Some(Entering {
                                        id: ordinal,
                                        seen_in: None,
                                        fog: None,
                                        leaving: true,
                                        own,
                                        stays: None,
                                    });
                                } else if enters {
                                    pending = Some(Want::Enter(ordinal));
                                }
                            }
                            Err(e) => refused(&e.to_string()),
                        }
                        show_away(view, kept, &away, &joins, &entering);
                    }
                    Err(Unreached::Said(why)) => set_view(view, |v| v.failure = Some(why)),
                    Err(Unreached::Failed(why)) => refused(&why),
                }
                continue;
            }
            Want::Disconnect(id) if joins.iter().any(|p| p.id == id) => {
                let i = joins.iter().position(|p| p.id == id).expect("just found");
                let p = joins.remove(i);
                show_away(view, kept, &away, &joins, &entering);
                leaves.cancel(p, false);
                continue;
            }
            Want::Joined(id) => {
                if let Some(i) = joins.iter().position(|p| p.id == id) {
                    let p = joins.remove(i);
                    if let Some(r) = p.take() {
                        away.push((id, r));
                    }
                    show_away(view, kept, &away, &joins, &entering);
                }
                continue;
            }
            Want::Disconnect(id) => {
                if let Some(i) = away.iter().position(|(n, _)| *n == id) {
                    let (_, r) = away.remove(i);
                    show_away(view, kept, &away, &joins, &entering);
                    // Its leave goes out in full, as the run's final one does: only a second Quit (`cut`), or this
                    // home opened again meanwhile, ends the wait early.
                    leaves.start(r, false);
                }
                continue;
            }
            // The one under way already goes on.
            Want::Enter(id) if entering.as_ref().is_some_and(|e| e.id == id && !e.leaving) => continue,
            Want::Travel(id) if entering.as_ref().is_some_and(|e| e.id == id && e.leaving) => continue,
            Want::Enter(id) | Want::Travel(id) => {
                // The same domain asked for the other way keeps its join.
                let own = call_off(kept, view, &mut entering).filter(|o| *o != id);
                let_go(own, &mut joins, &mut away, &mut leaves);
                if joins.iter().any(|p| p.id == id) || away.iter().any(|(n, _)| *n == id) {
                    entering = Some(Entering { id, seen_in: None, fog: None, leaving: goes, own: None, stays: None });
                } else {
                    let why = format!("{}: that domain isn't connected", couldnt(goes));
                    set_view(view, |v| v.failure = Some(why));
                }
                continue;
            }
            // A connect whose join failed says so.
            Want::Ended(id, _, why) if joins.iter().any(|p| p.id == id) => {
                let i = joins.iter().position(|p| p.id == id).expect("just found");
                let p = joins.remove(i);
                show_away(view, kept, &away, &joins, &entering);
                let entered = entering.as_mut().filter(|e| e.id == id);
                let what = entered.as_ref().map_or("Couldn't connect", |e| couldnt(e.leaving));
                // (T1) As a plain join by address: some failures end by themselves in a moment.
                let own = entered.and_then(|e| e.own.take());
                match own.and_then(|o| dial_again_by_address(Some(&why), o.redials).map(|d| (o, d))) {
                    // Still joining, as far as the menu is concerned, and Cancel ends it.
                    Some((o, (wait, redials))) => {
                        let Role::Joiner { opener: who } = p.role else { unreachable!("a connect joins somebody") };
                        crate::out!(
                            "address: couldn't travel yet ({why}); dialling again in {:.1} s",
                            wait.as_secs_f64()
                        );
                        again = Some(Again { at: Instant::now() + wait, to: o.to, pinned: o.pinned, redials });
                        set_view(view, |v| v.step = Some(Step::Joining { who, since: Instant::now(), ready: false }));
                    }
                    None => set_view(view, |v| v.failure = Some(format!("{what}: {why}"))),
                }
                // Cancelled, so a session its thread finishes after all is left, not handed over unasked.
                leaves.cancel(p, true);
                continue;
            }
            // A connected domain's end disconnects it; one of a session that is gone already is nothing.
            Want::Ended(id, end, why) => {
                if let Some(i) = away.iter().position(|(n, _)| *n == id) {
                    let (_, r) = away.remove(i);
                    let label = r.label.clone();
                    show_away(view, kept, &away, &joins, &entering);
                    let closed = match end {
                        End::Removed(end) => crate::last_admin::at_home(end, &label),
                        End::JoinFailed => None,
                    };
                    let said = closed.unwrap_or_else(|| format!("Disconnected from {label}: {why}"));
                    set_view(view, |v| v.failure = Some(said));
                    leaves.start(r, true);
                }
                continue;
            }
        };
        // The present domain changes otherwise: an Enter under way is called off, and its domain stays connected. A travel goes on
        // from this machine's own session, if the domain it was leaving anyway is lost.
        let own = match lost {
            true => lost_here(kept, view, &mut entering),
            false => call_off(kept, view, &mut entering),
        };
        let_go(own, &mut joins, &mut away, &mut leaves);
        // (T1) Who leaves the domain they have just come to, and doesn't lose it, had wanted to leave the one before it too. Their
        // home may stay.
        if !lost {
            came_from.retain(|c| away.iter().any(|(n, r)| *n == c.from && !r.is_home));
            while !came_from.is_empty() {
                leave_now(&mut came_from, 0, &mut away, &mut leaves);
            }
        }
        // The flag isn't cleared here: a Cancel pressed since the Join (it is queued behind it) cuts the leave short
        // and cancels the join below. A stray Cancel clears it in its own turn above.
        // A Quit that came while this want was handled (past the check at the loop's top; an address probe can take
        // seconds) makes this the run's final leave, so it reads `cut` as the one after the loop does.
        if let Some(mut r) = current.take() {
            if std::mem::take(&mut home_waits) && r.is_home && r.depart(kept).is_ok() {
                away.push((r.ordinal, r));
            } else {
                let flag = if quitting.load(Ordering::Acquire) { cut } else { cancel };
                let _ = stop(r, kept, view, flag);
            }
        }
        if quitting.load(Ordering::Acquire) {
            break;
        }
        // A Cancel while a join was leaving the old session cancels the join: the leave is over (or was cut short), so
        // this machine opens a session of its own (D2, D3).
        let next = match next {
            Start::Join(_) if cancel.load(Ordering::Acquire) => {
                set_view(view, |v| v.failure = Some("Couldn't join: the join was cancelled".into()));
                Start::Open
            }
            n => n,
        };
        cancel.store(false, Ordering::Release);
        ordinal += 1;
        // (One endpoint) Every session is on the machine's one socket, the new present one included.
        let by = by_address.is_some().then_some(redials);
        let (now, retry) =
            swap_in(spec, kept, &next, by, view, cancel, quitting, tx, &mut ordinal, &mut away, &mut leaves);
        current = now;
        // A home that already ran keeps its number.
        if let Some(e) = entering.as_mut().filter(|_| lost) {
            e.stays = current.as_ref().filter(|r| r.is_home && r.ordinal != ordinal).map(|r| r.ordinal);
        }
        if let Some(r) = current.as_mut().filter(|r| matches!(r.role, Role::Joiner { .. })) {
            r.asked = last_join.clone();
            set_view(view, |v| v.rejoin = None);
        }
        // A join by address the opener refused because its players changed meanwhile (another joiner admitted first,
        // or a member gone): dial again with the card as it is now, its builds kept in the cache (app.md 4.3).
        if let Some((addr, pinned)) = by_address
            && let Some(Retry { why, wait, redials: next_redials }) = retry
            && !quitting.load(Ordering::Acquire)
        {
            // Still joining, as far as the menu is concerned, while it waits ([`swap_in`]). Whatever the player asks
            // meanwhile, Cancel included, comes first and ends the redials (@shader-reviewer's M1).
            crate::out!(
                "address: couldn't join {addr} yet ({why}); dialling again in {:.1} s (try {})",
                wait.as_secs_f64(),
                redials.changed + redials.busy + 2
            );
            #[cfg(test)]
            if let Some(gate) = redial_gate::take(spec.listen.port()) {
                gate();
            }
            // A connect's or a session's end meanwhile is no player's want: it is kept for after the redial.
            let until = Instant::now() + wait;
            let got = loop {
                match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                    Ok(w @ (Want::Joined(_) | Want::Ended(..))) => later.push_back(w),
                    got => break got,
                }
            };
            let stopped = cancel.load(Ordering::Acquire) || quitting.load(Ordering::Acquire);
            match after_redial_wait(got, stopped, Want::JoinAddress(addr, pinned)) {
                RedialStep::Redial(w) => {
                    redials = next_redials;
                    redialling = true;
                    // The home it came back to keeps its own id, from before this swap's.
                    home_waits = current.as_ref().is_some_and(|r| r.is_home && r.ordinal != ordinal);
                    pending = Some(w);
                }
                step => {
                    // Not redialled: the menu shows this attempt as it ended.
                    set_view(view, |v| {
                        v.failure = Some(why);
                        v.step = None;
                    });
                    match step {
                        RedialStep::Handle(w) => pending = Some(w),
                        RedialStep::Closed => break,
                        _ => {}
                    }
                }
            }
        }
        if quitting.load(Ordering::Acquire) {
            break;
        }
    }
    let _ = call_off(kept, view, &mut entering);
    // The run's final leave reads `cut`, not the swap's `cancel`, which the Quit itself set: with `cancel` the leave was
    // cut short before it went out, so the others saw this member's link drop, and at n >= 3 lost their quorum.
    // Every connected domain leaves at the same time as the present one, each within its own bound, so a quit
    // waits for the slowest leave, not their sum; a leave that was under way already is waited for too.
    for p in joins.drain(..) {
        leaves.cancel(p, false);
    }
    for (_, r) in away.drain(..) {
        leaves.start(r, false);
    }
    let leave = current.take().and_then(|r| stop(r, kept, view, cut));
    leaves.finish(cut);
    // Every session has let go of the machine's socket: it closes now, before a relaunch binds the port again.
    kept.presence.release_port();
    set_view(view, |v| v.connected.clear());
    kept.away_worlds.lock().unwrap_or_else(|e| e.into_inner()).clear();
    kept.status.set_override(None);
    leave
}

/// Saves what is open before it closes for another domain. If it can't be saved, why: the player stays, and reads that.
fn unsaved_here(current: Option<&Running>, view: &Mutex<View>) -> Option<String> {
    let r = current?;
    let why = r.home.as_ref()?.save_now("leaving").err()?;
    let here = if r.is_home { "My Domain" } else { &r.label };
    let line = format!("You're still in {here}, because it couldn't be saved. {why}");
    set_view(view, |v| v.failure = Some(line));
    Some(why)
}

/// Why an address can't be dialled ([`resolve_target`]).
enum Unreached {
    /// It is this machine's own domain, or none this player may join answered: the line as it shows.
    Said(String),
    /// Why not, for the want to put after its own verb ("Couldn't join: …", "Couldn't connect: …").
    Failed(String),
}

/// The invite a join by address, or a connect, dials, and the domain's name as its card gives it: `target` looked up
/// here, on the manager's thread (never the frame's), and its card asked. `mine` is this machine's member, whose own
/// domain it refuses.
fn resolve_target(
    target: &crate::address::Target,
    pinned: Option<MemberKey>,
    mine: Option<MemberKey>,
) -> Result<(Invite, String, Option<[u8; 32]>), Unreached> {
    let addr = target.lookup().map_err(|why| {
        crate::out!("address: couldn't reach {target}: {why}");
        Unreached::Failed(why.to_string())
    })?;
    match crate::address::resolve_in(addr, pinned, target.tag()) {
        Ok((invite, _)) if mine == Some(MemberKey(invite.key)) => {
            Err(Unreached::Said(format!("{addr} is this machine's own domain")))
        }
        Ok((invite, found)) => {
            crate::out!(
                "address: {addr} answered in {} ms: {} ({} of {} players)",
                found.rtt.as_millis(),
                found.card.label,
                found.card.players,
                found.card.max_players
            );
            Ok((invite, found.card.label, found.card.line))
        }
        Err(why) => {
            crate::out!("address: couldn't reach {addr}: {why}");
            Err(match why {
                crate::way::Missed::Nobody(line) => Unreached::Said(line),
                crate::way::Missed::Why(why) => Unreached::Failed(why),
            })
        }
    }
}

/// (Regions, step 4) Where `r`'s player gets back into the session that they leave, with the invite: at `who`'s, in whose world they go on, by
/// an address this machine knows of them. Else where they had joined it. Whoever let them in back then may be about to leave it themselves.
fn back_to(who: MemberKey, r: Option<&Running>) -> Option<(crate::address::Target, Option<MemberKey>, Invite)> {
    let r = r?;
    let known = crate::recent::find(who).map(|p| p.known()).unwrap_or_default();
    let theirs = known.into_iter().map(|a| (crate::address::Target::At(a), Some(who)));
    let (first, last): (Vec<_>, Vec<_>) = r.asked.iter().cloned().partition(|(_, pinned)| *pinned == Some(who));
    let mut all = first.into_iter().chain(theirs).chain(last);
    all.find_map(|(at, pinned)| resolve_target(&at, pinned, r.me).ok().map(|(invite, ..)| (at, pinned, invite)))
}

/// (E2) How long an Enter waits for a domain whose world is in to reach its present. A machine that can't keep up with
/// two domains at once may never get there while it runs both, so past this its player goes in anyway and sees it catch
/// up (@engine-architect's Medium).
const CATCH_UP_WAIT: Duration = Duration::from_secs(10);

/// (E2) An Enter under way ([`Want::Enter`]).
struct Entering {
    /// The connected domain it goes to ([`Connected::id`]).
    id: u32,
    /// When that domain's world was first seen in: it has [`CATCH_UP_WAIT`] from then to reach its present.
    seen_in: Option<Instant>,
    /// The world the fog closes over ([`FrameSlot::world`]), once the domain is ready for this machine's player.
    fog: Option<u64>,
    /// (T1) The domain this machine is in is left afterwards ([`Want::Travel`]).
    leaving: bool,
    /// (T1) The domain was joined for this alone: called off, it is left again.
    own: Option<Own>,
    /// (T1, @design-reviewer) This machine's home, which had run on in the background and is present only since the domain it was to
    /// leave is lost ([`lost_here`]): it goes to the background again.
    stays: Option<u32>,
}

/// (T1) The join a travel by address made ([`Want::TravelAddress`]), to dial again if it fails for a passing reason.
struct Own {
    to: crate::address::Target,
    pinned: Option<MemberKey>,
    redials: Redials,
}

/// (T1) A travel by address that dials again `at` a time.
struct Again {
    at: Instant,
    to: crate::address::Target,
    pinned: Option<MemberKey>,
    redials: Redials,
}

/// (T1) This machine went from the domain `from` to `to`, `since`: `from` is still connected, and left by
/// [`leave_behind`].
struct CameFrom {
    from: u32,
    to: u32,
    since: Instant,
}

/// (T1) How long the domain this machine came from is kept at most, once it is in the one it travelled to: while another
/// player there is silent, nothing settles, and it would stand in both for as long as that lasts.
const SETTLE_WAIT: Duration = Duration::from_secs(10);

/// (T1) What a failed [`Want::Travel`] or [`Want::Enter`] says first.
fn couldnt(leaving: bool) -> &'static str {
    if leaving { "Couldn't travel" } else { "Couldn't enter" }
}

/// (T1) Leaves the domain this machine travelled from once the one it went to has taken it in for good
/// ([`Running::settled_in`]), or after [`SETTLE_WAIT`]. If this machine went back meanwhile, nothing is left; if it went on
/// to a third domain, the first is left as asked, unless the second was lost: then the player still has it. The second left
/// by this itself, the first waits for the third instead (@engine-architect). One that the player is on the way back to,
/// `entering`, is left only if they don't get there (@design-reviewer).
fn leave_behind(
    came_from: &mut Vec<CameFrom>,
    entering: Option<&Entering>,
    current: Option<&Running>,
    away: &mut Vec<(u32, Running)>,
    leaves: &mut Leaves,
) {
    let mut n = 0;
    while let Some(c) = came_from.get(n) {
        let from = away.iter().position(|(id, _)| *id == c.from);
        let there = current.filter(|r| r.ordinal == c.to);
        let there = there.or_else(|| away.iter().find(|(id, _)| *id == c.to).map(|(_, r)| r));
        let (Some(_), Some(there)) = (from, there) else {
            came_from.remove(n);
            continue;
        };
        let back = entering.is_some_and(|e| e.id == c.from);
        if back || !there.settled_in() && c.since.elapsed() < SETTLE_WAIT {
            n += 1;
            continue;
        }
        leave_now(came_from, n, away, leaves);
        // Whoever waited for that one may go now too.
        n = 0;
    }
}

/// (T1) Leaves the domain that the `n`th of `came_from` came from, now.
fn leave_now(came_from: &mut Vec<CameFrom>, n: usize, away: &mut Vec<(u32, Running)>, leaves: &mut Leaves) {
    let left = came_from.remove(n);
    for c in came_from.iter_mut().filter(|c| c.to == left.from) {
        (c.to, c.since) = (left.to, left.since);
    }
    if let Some(i) = away.iter().position(|(id, _)| *id == left.from) {
        leaves.start(away.remove(i).1, false);
    }
}

/// (T1) Leaves the domain `own`, which was joined only for a travel that was called off or came to nothing: a join still
/// under way is cancelled, one that is in is left.
fn let_go(own: Option<u32>, joins: &mut Vec<Pending>, away: &mut Vec<(u32, Running)>, leaves: &mut Leaves) {
    let Some(id) = own else { return };
    if let Some(i) = joins.iter().position(|p| p.id == id) {
        leaves.cancel(joins.remove(i), false);
    } else if let Some(i) = away.iter().position(|(n, _)| *n == id) {
        leaves.start(away.remove(i).1, false);
    }
}

/// (E2) Takes the Enter under way, if any, as far as it goes now, without waiting: the domain it goes to is waited for
/// until its world is in and at its present, the latter for [`CATCH_UP_WAIT`] at most; then the fog closes in; and once it is shut, the domains change ([`enter`]).
/// A domain that goes away meanwhile, by whatever want, ends it where it is. After a travel, the domain it came from is
/// in `came_from`. Whatever ends it without its getting there, a domain that a travel joined for itself alone comes back, for
/// [`let_go`].
#[allow(clippy::too_many_arguments)]
fn enter_on(
    kept: &Kept,
    view: &Mutex<View>,
    cancel: &AtomicBool,
    entering: &mut Option<Entering>,
    came_from: &mut Vec<CameFrom>,
    current: &mut Option<Running>,
    away: &mut Vec<(u32, Running)>,
    joins: &[Pending],
) -> Option<u32> {
    let e = entering.as_mut()?;
    let Some(i) = away.iter().position(|(n, _)| *n == e.id) else {
        if !joins.iter().any(|p| p.id == e.id) {
            return call_off(kept, view, entering);
        }
        return None;
    };
    let there = &away[i].1;
    let (leaving, stays) = (e.leaving, e.stays);
    let failed = |why: &str| set_view(view, |v| v.failure = Some(format!("{}: {why}", couldnt(leaving))));
    let Some(world) = e.fog else {
        if there.importing() {
            return None;
        }
        let waited = e.seen_in.get_or_insert_with(Instant::now).elapsed();
        if there.catching_up() && waited < CATCH_UP_WAIT {
            if there.behind().cant_catch_up {
                // One joined for this alone is left again, so there is nothing to disconnect.
                let help = if e.own.is_some() { "try again" } else { "disconnect and connect again" };
                failed(&format!("{} fell too far behind: {help}", there.label));
                return call_off(kept, view, entering);
            }
        } else if current.is_none() {
            failed("no domain is present");
            return call_off(kept, view, entering);
        } else {
            let world = kept.slot.world();
            kept.fog.close(world);
            e.fog = Some(world);
            let step = Step::Entering { to: there.label.clone(), since: Instant::now(), closing: true, leaving };
            kept.status.set_override(Some(crate::player_name::dress(&step.line(Instant::now()))));
            set_view(view, |v| v.step = Some(step));
        }
        return None;
    };
    // A Cancel already pressed is in the queue: it is the next want.
    if !kept.fog.shut(world) || cancel.load(Ordering::Acquire) {
        return None;
    }
    set_view(view, |v| {
        if let Some(Step::Entering { closing, .. }) = &mut v.step {
            *closing = false;
        }
    });
    let (id, mut there) = away.remove(i);
    let mut here = current.take().expect("present since the fog began to close: what ends it calls this off");
    let mut own = None;
    match enter(kept, &mut here, &mut there) {
        Ok(()) => {
            set_view(view, |v| show_present(v, &there));
            if leaving && stays != Some(here.ordinal) {
                came_from.push(CameFrom { from: here.ordinal, to: there.ordinal, since: Instant::now() });
            }
            away.push((here.ordinal, here));
            *current = Some(there);
            // The fog isn't opened: it stays shut over the old world's last picture, and the new world's reveal lifts it.
        }
        Err(why) => {
            crate::err!("pe-app: couldn't enter {}: {why}", there.label);
            failed(&why);
            own = e.own.as_ref().map(|_| id);
            away.insert(i, (id, there));
            *current = Some(here);
            kept.fog.open();
        }
    }
    *entering = None;
    kept.status.set_override(None);
    // The step ends last: who waits for its end reads the new list with it.
    show_away(view, kept, away, joins, entering);
    set_view(view, |v| v.step = None);
    own
}

/// (E2) Ends the Enter under way, if any, where it is: the fog recedes, and the domain it went to stays connected. Unless a
/// travel joined it for itself alone: then its id comes back, for [`let_go`].
fn call_off(kept: &Kept, view: &Mutex<View>, entering: &mut Option<Entering>) -> Option<u32> {
    let mut e = entering.take()?;
    open_fog(kept, view, &mut e);
    e.own.map(|_| e.id)
}

/// The fog of `e`, if it was closing, recedes over where this machine is.
fn open_fog(kept: &Kept, view: &Mutex<View>, e: &mut Entering) {
    if e.fog.take().is_some() {
        kept.fog.open();
        kept.status.set_override(None);
        set_view(view, |v| v.step = None);
    }
}

/// (T1, @design-reviewer) The domain this machine is in is gone while it was going to another. Whoever travels was leaving it anyway: that
/// goes on, from wherever this machine is next, and only the fog has to close anew. That one is left then too, but for a home that
/// had run on in the background ([`Entering::stays`]). An Enter is called off, as by [`call_off`].
fn lost_here(kept: &Kept, view: &Mutex<View>, entering: &mut Option<Entering>) -> Option<u32> {
    match entering {
        Some(e) if e.leaving => {
            open_fog(kept, view, e);
            None
        }
        _ => call_off(kept, view, entering),
    }
}

/// (E2) The connected domain, or the connect still joining, that `invite`'s card names, as [`already_in`] tells it.
fn connected_as(invite: &Invite, line: Option<[u8; 32]>, away: &[(u32, Running)], joins: &[Pending]) -> Option<u32> {
    let card = Mark::to(invite, line);
    let away = away.iter().find(|(_, r)| card.names(Mark::of(r))).map(|(id, _)| *id);
    away.or_else(|| joins.iter().find(|p| card.names(p.mark)).map(|p| p.id))
}

/// (B2) `here`, the present domain, departs and `there`, a connected one, arrives, in that order: the old
/// simulation stops drawing into the process's frame slot before the slot starts over at the new world
/// (@engine-architect's read). If `there` can't arrive, `here` arrives again: nothing changed.
fn enter(kept: &Kept, here: &mut Running, there: &mut Running) -> Result<(), String> {
    here.depart(kept)?;
    if let Err(why) = there.arrive(kept) {
        if let Err(back) = here.arrive(kept) {
            crate::err!("pe-app: couldn't come back to {} either: {back}", here.label);
        }
        return Err(why);
    }
    Ok(())
}

/// Why `invite`'s domain is one this machine is in already, present or connected, if it is: a session whose line is
/// the one the card names (`line`, B5), or whose pin now (its epoch and its members' hash, as its own card would carry
/// it; [`crate::join::Published::pin_now`]) is the card's. Both are per domain; a key is not, since one player can be
/// in several domains (@engine-architect). The line is what matches: it holds across epochs, where a session's pin
/// can lag the card's after an epoch change (tier 2 run 49947511863, windows debug). The pin still matches a card
/// with no line (version 1) and an invite, which has none. A session joined, or still being joined, is also known by what
/// it dialled ([`Mark::to`]), as another player's card or another invite may name the same domain at another epoch.
fn already_in(
    invite: &Invite,
    line: Option<[u8; 32]>,
    present: Option<&Running>,
    away: &[(u32, Running)],
    joins: &[Pending],
    leaves: &Leaves,
) -> Option<String> {
    let present = present.map(|r| (Mark::of(r), r.label.as_str()));
    let away: Vec<_> = away.iter().map(|(_, r)| (Mark::of(r), r.label.as_str())).collect();
    let joining: Vec<_> = joins.iter().map(|p| (p.mark, p.label.as_str())).collect();
    let leaving: Vec<_> = leaves.under_way().map(|l| (l.mark, l.label.as_str())).collect();
    in_already(Mark::to(invite, line), present, &away, &joining, &leaving)
}

/// What [`already_in`] knows a domain by: its line, its pin now, and which session it was or is being joined through: a
/// player and that session's tag on their machine, which holds while the domain's pin moves on.
#[derive(Clone, Copy, Debug, Default)]
struct Mark {
    line: Option<[u8; 32]>,
    pin: Option<pe_net_crypto::identity::Pin>,
    through: Option<(MemberKey, [u8; 4])>,
}

impl Mark {
    /// The session `r`'s, now.
    fn of(r: &Running) -> Mark {
        let published = r.invite_now.as_ref().map(|s| s.lock().unwrap_or_else(|e| e.into_inner()));
        let pin = published.and_then(|p| p.as_ref().and_then(|p| p.pin_now));
        Mark { line: r.line.map(|l| l.0.0), pin, through: r.through }
    }

    /// The domain `invite` joins, on `line` if its card named one. A session without a tag isn't told from its machine's
    /// others.
    fn to(invite: &Invite, line: Option<[u8; 32]>) -> Mark {
        let through = (invite.tag != [0; 4]).then_some((MemberKey(invite.key), invite.tag));
        Mark { line, pin: invite.pin, through }
    }

    /// Whether the card's mark `self` names the session marked `s`: the same line, or pin, or session joined through.
    fn names(self, s: Mark) -> bool {
        self.line.is_some_and(|l| s.line == Some(l))
            || self.pin.is_some_and(|p| s.pin == Some(p))
            || self.through.is_some_and(|t| s.through == Some(t))
    }
}

/// [`already_in`] over the sessions' pins and labels.
fn in_already(
    card: Mark,
    present: Option<(Mark, &str)>,
    away: &[(Mark, &str)],
    joining: &[(Mark, &str)],
    leaving: &[(Mark, &str)],
) -> Option<String> {
    if let Some((_, label)) = present.filter(|(m, _)| card.names(*m)) {
        return Some(format!("you're in {label} already"));
    }
    if let Some((_, label)) = away.iter().find(|(m, _)| card.names(*m)) {
        return Some(format!("you're connected to {label} already: enter it from here"));
    }
    if let Some((_, label)) = joining.iter().find(|(m, _)| card.names(*m)) {
        return Some(format!("you're connecting to {label} already"));
    }
    (leaving.iter().find(|(m, _)| card.names(*m)))
        .map(|(_, label)| format!("you're still leaving {label}: try again in a moment"))
}

/// Whether the menu shows a connected domain as still importing.
fn shows_importing(view: &Mutex<View>) -> bool {
    view.lock().unwrap_or_else(|e| e.into_inner()).connected.iter().any(|c| !c.ready && !c.joining)
}

/// The menu's list of connected domains, from `away`, then the connects still joining.
fn show_away(view: &Mutex<View>, kept: &Kept, away: &[(u32, Running)], joins: &[Pending], entering: &Option<Entering>) {
    let entered = |id: u32| entering.as_ref().is_some_and(|e| e.id == id);
    // (T1) My Domain's page reads the connected domains' worlds.
    let worlds = (away.iter())
        .filter_map(|(id, r)| {
            let shared = r.ports.as_ref()?.shared.clone();
            let ready = !r.importing();
            let exclude = r.my_domain.as_ref().map(|s| s.exclude().to_vec()).unwrap_or_default();
            Some(crate::mydomain::AwayWorld { id: *id, label: r.label.clone(), shared, ready, exclude })
        })
        .collect();
    *kept.away_worlds.lock().unwrap_or_else(|e| e.into_inner()) = worlds;
    let joining = joins.iter().map(|p| Connected {
        home: false,
        id: p.id,
        label: p.label.clone(),
        role: p.role.clone(),
        ready: false,
        joining: true,
        entering: entered(p.id),
        behind_s: None,
        unlinked: Default::default(),
        port: None,
        line: p.mark.line.map(|l| LineId(pe_seams::Hash(l))),
    });
    let list = away
        .iter()
        .map(|(id, r)| Connected {
            home: r.my_domain.as_ref().is_some_and(|s| s.is_home()),
            id: *id,
            label: r.label.clone(),
            role: r.role.clone(),
            ready: !r.importing(),
            joining: false,
            entering: entered(*id),
            behind_s: behind_s(r.behind()),
            unlinked: r.unlinked(),
            port: r.port,
            line: r.line,
        })
        .chain(joining)
        .collect();
    set_view(view, |v| v.connected = list);
}

/// (Q10) A figure as the Sessions page shows it: whole seconds, floored, while the indicator's rule shows it. Under
/// 1 s it shows none, so no figure reads "0 s" (@neon-reviewer's retro low; @coordinator-opus's (a), 2026-12-18).
fn behind_s(b: sim::Behind) -> Option<u32> {
    b.shown_s.map(|s| s.floor() as u32).filter(|&n| n > 0)
}

/// (Q10) The present domain's status line's note on the domains connected in the background (`(label, behind)`):
/// "Behind by 4 s in A and 7 s in B" for those slow for 5 s, and "A fell too far behind: disconnect and connect
/// again" for one that can't catch up. This machine is the subject: the players there go on without waiting
/// (@fable-reviewer).
fn away_note(away: &[(&str, sim::Behind)]) -> Option<String> {
    let lost = away
        .iter()
        .filter(|(_, b)| b.cant_catch_up)
        .map(|(label, _)| format!("{label} fell too far behind: disconnect and connect again"));
    let behind: Vec<String> = away
        .iter()
        .filter(|(_, b)| b.slow && !b.cant_catch_up)
        .filter_map(|(label, b)| behind_s(*b).map(|n| format!("{n} s in {label}")))
        .collect();
    let behind = match behind.as_slice() {
        [] => None,
        [one] => Some(format!("Behind by {one}")),
        [first @ .., last] => Some(format!("Behind by {} and {last}", first.join(", "))),
    };
    let parts: Vec<String> = lost.chain(behind).collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// The tower game's install where the player looks, the lobby included, with the menu closed: the world's status line
/// while it prepares, and for a while once it failed. A failure also stays in the menu until the player dismisses it.
fn tell_install(status: &pe_render::notices::StatusLine, view: &Mutex<View>, now: Option<&crate::tower::Install>) {
    use crate::tower::Install;
    // It has a place of its own, so it hides no other line and none ends it (@design-reviewer). Ready, or the player is in
    // another world: it goes.
    status.set_beside(now.filter(|i| matches!(i, Install::Preparing)).and_then(Install::line));
    if let Some(line) = now.filter(|i| matches!(i, Install::Failed(_))).and_then(Install::line) {
        status.note(line.clone(), INSTALL_FAILED);
        set_view(view, |v| v.failure = Some(line));
    }
}

/// What the world says to a player who comes to a domain whose scripts are held back, and for how long: nothing where they
/// asked for it themselves.
fn held_line(home: bool, held: crate::held::Held) -> Option<(&'static str, Duration)> {
    match held {
        crate::held::Held::Yes { after_crash: true, .. } => Some((
            "My Domain closed unexpectedly last time, so its scripts aren't running. You can start them in the menu.",
            Duration::from_secs(15),
        )),
        crate::held::Held::Yes { .. } if !home => {
            Some(("Scripts aren't running here right now.", Duration::from_secs(10)))
        }
        _ => None,
    }
}

/// The present domain's scripts into the view, and [`held_line`] once for each session: as a warning, which a headset shows
/// too. `until` is when it goes, if it shows.
fn tell_held(
    status: &pe_render::notices::StatusLine,
    view: &Mutex<View>,
    now: Option<(u32, bool, crate::held::Held)>,
    until: &mut Option<Instant>,
    at: Instant,
) {
    const NAME: &str = "scripts held";
    use crate::held::Held;
    let (ordinal, home, held) = now.unwrap_or_default();
    let before = view.lock().unwrap_or_else(|e| e.into_inner()).scripts;
    if before != (ordinal, held) {
        set_view(view, |v| v.scripts = (ordinal, held));
        let told = before.0 == ordinal && before.1 != Held::No;
        if held == Held::No {
            *until = None;
        } else if !told {
            let line = held_line(home, held);
            *until = line.map(|(_, long)| at + long);
            status.set_warning(NAME, line.map(|(text, _)| text));
        }
    }
    if until.is_none_or(|t| at >= t) {
        *until = None;
        status.set_warning(NAME, None);
    }
}

/// What the world says while the player is in a home that isn't being saved. The Inventory page has why.
const HOME_UNSAVED: &str = "Changes here aren't being saved. The menu says why, under Inventory.";

/// How long the world says that the tower game couldn't start.
const INSTALL_FAILED: Duration = Duration::from_secs(20);

/// (Q10) The present domain's figure and its tower game's install into the view, and the note on the connected ones
/// where the present domain's status line reads it.
fn show_behind(view: &Mutex<View>, kept: &Kept, current: Option<&Running>, away: &[(u32, Running)]) {
    let present = current.and_then(|r| behind_s(r.behind()));
    if view.lock().unwrap_or_else(|e| e.into_inner()).behind_s != present {
        set_view(view, |v| v.behind_s = present);
    }
    let unlinked = current.map(Running::unlinked).unwrap_or_default();
    if view.lock().unwrap_or_else(|e| e.into_inner()).unlinked != unlinked {
        set_view(view, |v| v.unlinked = unlinked);
    }
    let coming = current.is_some_and(Running::coming);
    if view.lock().unwrap_or_else(|e| e.into_inner()).coming != coming {
        set_view(view, |v| v.coming = coming);
    }
    let own_version = current.and_then(Running::own_version);
    if view.lock().unwrap_or_else(|e| e.into_inner()).own_version != own_version {
        set_view(view, |v| v.own_version = own_version);
    }
    // It lasts as long as it is true, the menu open or closed.
    kept.status.set_warning("home unsaved", current.is_some_and(Running::unsaved).then_some(HOME_UNSAVED));
    let install = current.and_then(Running::install);
    if view.lock().unwrap_or_else(|e| e.into_inner()).install != install {
        tell_install(&kept.status, view, install.as_ref());
        set_view(view, |v| v.install = install);
    }
    let note = away_note(&away.iter().map(|(_, r)| (r.label.as_str(), r.behind())).collect::<Vec<_>>());
    let mut notes = kept.away_notes.lock().unwrap_or_else(|e| e.into_inner());
    if *notes != note {
        *notes = note;
    }
}

/// (B6) A connect whose join runs on a thread of its own, so the manager takes every other want meanwhile
/// (@engine-architect's Medium on B1). Its session comes back through `slot` and [`Want::Joined`]; a failure as
/// [`Want::Ended`].
struct Pending {
    id: u32,
    label: String,
    role: Role,
    /// The domain it joins: a Join or Connect to the same one meanwhile is refused (the already-in guard).
    mark: Mark,
    /// The join's own cancel ([`start_with`]'s).
    cancel: Arc<AtomicBool>,
    /// The leave its thread makes of a session it finished after a cancel ([`Leaves::cancel`]).
    leave: LeaveFlags,
    thread: std::thread::JoinHandle<()>,
    /// Cancelled, and the session the thread made if it finished first. The thread and the manager take it under its
    /// lock, so a cancel and a finished join never cross: one of them stops the session.
    slot: Arc<Mutex<(bool, Option<Running>)>>,
}

impl Pending {
    /// The session its thread made ([`Want::Joined`]).
    fn take(self) -> Option<Running> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).1.take()
    }
}

/// (B6) Starts `invite`'s join in the background as session `id`, on a thread (`pe-connect`) that leaves the
/// session in the slot and asks [`Want::Joined`], or reports its failure as [`Want::Ended`].
#[allow(clippy::too_many_arguments)]
fn start_connect(
    spec: &Spec,
    kept: &Kept,
    invite: Invite,
    line: Option<[u8; 32]>,
    label: String,
    asked: (crate::address::Target, Option<MemberKey>),
    tx: &Sender<Want>,
    id: u32,
) -> std::io::Result<Pending> {
    // The test fault is the first session's alone (app.md 4.1, D5): no replica after it takes it.
    if crate::fault::disarm() {
        crate::out!("FAULT INJECTION: the test fault ended with session 1; later sessions run without it");
    }
    let role = Role::Joiner { opener: MemberKey(invite.key) };
    let mark = Mark::to(&invite, line);
    let cancel = Arc::new(AtomicBool::new(false));
    // A session the thread finishes after a cancel leaves as the manager's would: in full, unless the run's final
    // leave was cut short (a second Quit) (@neon-reviewer).
    let leave = LeaveFlags::default();
    let flags = leave.clone();
    let slot = Arc::new(Mutex::new((false, None)));
    let (spec, kept, tx, c, sl, name) =
        (spec.clone(), kept.clone(), tx.clone(), cancel.clone(), slot.clone(), label.clone());
    let thread = std::thread::Builder::new().name("pe-connect".into()).stack_size(SESSION_STACK).spawn(move || {
        match connect(&spec, &kept, invite, &c, &tx, id) {
            Ok(mut r) => {
                r.label = name;
                r.asked = Some(asked);
                let mut s = sl.lock().unwrap_or_else(|e| e.into_inner());
                if s.0 {
                    // Said under the slot's lock: a Quit that cancelled this waits for the leave from here on.
                    flags.begun.store(true, Ordering::Release);
                    drop(s);
                    disconnect(r, &flags.cut);
                } else {
                    s.1 = Some(r);
                    drop(s);
                    let _ = tx.send(Want::Joined(id));
                }
            }
            Err(e) => {
                crate::err!("pe-app: {e}; staying where you are");
                let _ = tx.send(Want::Ended(id, End::JoinFailed, e.0));
            }
        }
    })?;
    Ok(Pending { id, label, role, mark, cancel, leave, thread, slot })
}

/// (B1) Joins `invite`'s domain in the background as session `id`: it runs beside the present one with
/// [`Kept::away`]'s presentation and [`Spec::away`]'s port, and its failure or end comes back as [`Want::Ended`],
/// never touching the present domain. Runs on its connect's thread (B6).
fn connect(
    spec: &Spec,
    kept: &Kept,
    invite: Invite,
    cancel: &AtomicBool,
    tx: &Sender<Want>,
    id: u32,
) -> Result<Running, Failed> {
    let failed = tx.clone();
    let removed = tx.clone();
    let ends = Ends {
        join_failed: Box::new(move |why| {
            let _ = failed.send(Want::Ended(id, End::JoinFailed, why));
        }),
        removed: Box::new(move |end, why| {
            let _ = removed.send(Want::Ended(id, End::Removed(end), why));
        }),
    };
    #[cfg(test)]
    let held = invite.addrs.first().map_or(0, |a| a.port());
    let mut ready = || {
        // A test's hold of this connect just before its `JoinReady`, by the port it dials.
        #[cfg(test)]
        if let Some(gate) = ready_gate::take(held) {
            gate();
        }
        // The join's last chance to be cancelled: a Disconnect or a Quit until here stops it.
        !cancel.load(Ordering::Acquire)
    };
    start_with(&spec.away(), &kept.away(), &Start::Join(invite), cancel, id, Some(ends), &mut ready)
}

/// (E1) The domains being left in the background, each on a thread of its own (`pe-leave`): a leave waits for the others
/// there to confirm it, up to [`crate::leave::MAX_WAIT`] over a dead link, and the manager answers everything else
/// meanwhile. Three rules go with that (@neon-reviewer): the home still being left is waited for before it opens again
/// ([`Leaves::home_left`]), the run's end waits for every leave ([`Leaves::finish`]), and a domain still being left isn't
/// joined again ([`already_in`]).
#[derive(Default)]
struct Leaves(Vec<Leaving>);

/// One domain being left.
struct Leaving {
    label: String,
    mark: Mark,
    is_home: bool,
    flags: LeaveFlags,
    thread: std::thread::JoinHandle<()>,
}

/// What a leave's thread and the manager share.
#[derive(Clone, Default)]
struct LeaveFlags {
    /// Ends the leave's wait early ([`crate::leave::CUT_WAIT`]).
    cut: Arc<AtomicBool>,
    /// A session is being left: not yet for a cancelled connect, which may never make one.
    begun: Arc<AtomicBool>,
}

impl Leaving {
    fn under_way(&self) -> bool {
        self.flags.begun.load(Ordering::Acquire) && !self.thread.is_finished()
    }
}

impl Leaves {
    /// Leave `r`; `cut`, waiting no longer than its `Leave` needs to go out ([`crate::leave::CUT_WAIT`]).
    fn start(&mut self, r: Running, cut: bool) {
        let flags = LeaveFlags { cut: Arc::new(AtomicBool::new(cut)), begun: Arc::new(AtomicBool::new(true)) };
        let (label, mark, is_home) = (r.label.clone(), Mark::of(&r), r.is_home);
        // In a slot, so a thread that doesn't start leaves the session here to leave.
        let slot = Arc::new(Mutex::new(Some(r)));
        let take = |s: &Mutex<Option<Running>>| s.lock().unwrap_or_else(|e| e.into_inner()).take();
        let (theirs, f) = (slot.clone(), flags.clone());
        let spawned = std::thread::Builder::new().name("pe-leave".into()).stack_size(SESSION_STACK).spawn(move || {
            if let Some(r) = take(&theirs) {
                disconnect(r, &f.cut);
            }
        });
        match spawned {
            Ok(thread) => self.0.push(Leaving { label, mark, is_home, flags, thread }),
            Err(e) => {
                crate::err!("pe-app: no thread to leave {label} on ({e}): leaving it here");
                if let Some(r) = take(&slot) {
                    disconnect(r, &flags.cut);
                }
            }
        }
    }

    /// Cancel the connect `p`: its join stops where it is. A session it finished already is left here, one it finishes
    /// after all on its own thread; `cut` as in [`Leaves::start`].
    fn cancel(&mut self, p: Pending, cut: bool) {
        p.cancel.store(true, Ordering::Release);
        p.leave.cut.store(cut, Ordering::Release);
        let made = {
            let mut slot = p.slot.lock().unwrap_or_else(|e| e.into_inner());
            slot.0 = true;
            slot.1.take()
        };
        match made {
            Some(r) => self.start(r, cut),
            None => {
                self.0.push(Leaving { label: p.label, mark: p.mark, is_home: false, flags: p.leave, thread: p.thread });
            }
        }
    }

    fn under_way(&self) -> impl Iterator<Item = &Leaving> {
        self.0.iter().filter(|l| l.under_way())
    }

    fn forget_ended(&mut self) {
        self.0.retain(|l| !l.thread.is_finished());
    }

    /// Wait until the home isn't being left any more, so it can open again: until then its lock would refuse the new
    /// one's saver, and what the player did there would be lost. Past [`HOME_LEAVE_WAIT`] the leave is cut short: its
    /// last save is made and its lock let go either way, but the others may read that it "left before the session could
    /// confirm it". `false` if the run is ending (`quitting`), so nothing opens.
    fn home_left(&mut self, quitting: &AtomicBool) -> bool {
        let since = Instant::now();
        while let Some(l) = self.under_way().find(|l| l.is_home) {
            if quitting.load(Ordering::Acquire) {
                return false;
            }
            if since.elapsed() >= HOME_LEAVE_WAIT {
                l.flags.cut.store(true, Ordering::Release);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    /// The run's end: wait for every leave under way, each within its own bound; `cut` (a second Quit) ends their waits.
    /// A cancelled connect that has made no session has nothing to leave, and isn't waited for.
    fn finish(self, cut: &AtomicBool) {
        while self.under_way().next().is_some() {
            if cut.load(Ordering::Acquire) {
                self.0.iter().for_each(|l| l.flags.cut.store(true, Ordering::Release));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Leaves a connected domain: its leave, as a session change's (`cut_short` ends the wait), and every thread it ran.
/// The present domain and the menu's step are untouched. On a thread of its own ([`Leaves::start`]).
fn disconnect(r: Running, cut_short: &AtomicBool) {
    // A test's hold of this leave, as over a link that is slow or dead.
    #[cfg(test)]
    if let Some(hold) = r.me.and_then(|me| leave_gate::take(me, r.is_home)) {
        hold(cut_short);
    }
    let label = r.label.clone();
    let report = r.stop(cut_short);
    if !report.left_behind.is_empty() {
        crate::err!("pe-app: leaving {label} left work running: {}", report.left_behind.join(", "));
    }
}

/// Stops `r`, showing the leave on the menu and the status line. Returns how its leave ended, if it was networked.
fn stop(r: Running, kept: &Kept, view: &Mutex<View>, cancel: &AtomicBool) -> Option<sim::LeaveOutcome> {
    let bound = r.networked.then_some(crate::leave::MAX_WAIT);
    let step = Step::Leaving { since: Instant::now(), bound };
    kept.status.set_override(Some(crate::player_name::dress(&step.line(Instant::now()))));
    set_view(view, |v| v.step = Some(step));
    *kept.replies.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let report = r.stop(cancel);
    if let Some(told) = report.told {
        set_view(view, |v| v.failure = Some(told));
    }
    if !report.left_behind.is_empty() {
        set_view(view, |v| {
            v.failure = Some(format!("The last session left work running: {}", report.left_behind.join(", ")))
        });
    }
    report.leave
}

/// This machine's home, present again, if it runs in the background (@engine-architect: the one place every path to a
/// session of one's own goes through: a visit's end, Leave, New session, My Domain's Enter, and a join that failed or
/// was cancelled). A second session of it would load the last save, and the running one's lock would refuse its saver
/// ([`crate::home::LOCKED`]), so what the player did there would be lost. Call it with no session present. A home whose
/// simulation doesn't take the presentation is left, so it saves and lets the lock go, and a fresh one can open.
fn back_home(kept: &Kept, view: &Mutex<View>, away: &mut Vec<(u32, Running)>) -> Option<Running> {
    let i = away.iter().position(|(_, r)| r.is_home)?;
    let (id, mut home) = away.remove(i);
    let step = Step::Entering { to: home.label.clone(), since: Instant::now(), closing: false, leaving: false };
    kept.status.set_override(Some(step.line(Instant::now())));
    set_view(view, |v| v.step = Some(step));
    match home.arrive(kept) {
        Ok(()) => {
            // The running session's pe-api for a test, as `start_with` leaves it (a join that failed has cleared it).
            #[cfg(test)]
            if let Some(p) = &home.ports {
                *kept.api.lock().unwrap_or_else(|e| e.into_inner()) = Some(p.shared.clone());
                *kept.world.lock().unwrap_or_else(|e| e.into_inner()) = Some(p.api());
            }
            Some(home)
        }
        Err(why) => {
            crate::err!(
                "pe-app: couldn't go back to {}, which runs in the background: {why}; opening it again",
                home.label
            );
            // The menu lists it no longer: the fresh one opens before the manager lists the connected domains again.
            kept.away_worlds.lock().unwrap_or_else(|e| e.into_inner()).retain(|w| w.id != id);
            set_view(view, |v| v.connected.retain(|c| c.id != id));
            disconnect(home, &AtomicBool::new(true));
            None
        }
    }
}

/// Starts the session `next` asks for. A join that fails or is cancelled falls back to a session of this machine's
/// own, and the failure stays on the menu (D3). `None` only if even that fails.
///
/// `redials`, for a join by address: how often it has dialled again already. If it will again
/// ([`dial_again_by_address`]), the menu goes on showing the join, also while this machine's own session opens, and the
/// reason comes back in the [`Retry`] instead.
#[allow(clippy::too_many_arguments)]
fn swap_in(
    spec: &Spec,
    kept: &Kept,
    next: &Start,
    redials: Option<Redials>,
    view: &Mutex<View>,
    cancel: &AtomicBool,
    quitting: &AtomicBool,
    tx: &Sender<Want>,
    ordinal: &mut u32,
    away: &mut Vec<(u32, Running)>,
    leaves: &mut Leaves,
) -> (Option<Running>, Option<Retry>) {
    let first_step = || match next {
        Start::Join(i) => Step::Joining { who: MemberKey(i.key), since: Instant::now(), ready: false },
        _ => Step::Opening { since: Instant::now() },
    };
    let step = first_step();
    kept.status.set_override(Some(crate::player_name::dress(&step.line(Instant::now()))));
    set_view(view, |v| {
        v.step = Some(step);
        v.role = None;
        v.label.clear();
        v.shipped = None;
        v.version = None;
    });
    // This session's id is its ordinal: its ends name it, whichever domain is present when they come.
    let id = *ordinal;
    let failed = tx.clone();
    let on_failed: Box<dyn FnOnce(String) + Send> = Box::new(move |why| {
        let _ = failed.send(Want::Ended(id, End::JoinFailed, why));
    });
    let removed = tx.clone();
    let on_removed: Box<dyn FnOnce(crate::join::OwnEnd, String) + Send> = Box::new(move |end, why| {
        let _ = removed.send(Want::Ended(id, End::Removed(end), why));
    });
    // The join's last chance to be cancelled (L2): under the view's lock, as Asker::ask's Cancel.
    let mut ready = || {
        // A test's hold of this joiner just before its `JoinReady`, so the session can move meanwhile.
        #[cfg(test)]
        if let Some(gate) = ready_gate::take(spec.listen.port()) {
            gate();
        }
        let mut v = view.lock().unwrap_or_else(|e| e.into_inner());
        if cancel.load(Ordering::Acquire) {
            return false;
        }
        if let Some(Step::Joining { ready, .. }) = &mut v.step {
            *ready = true;
            kept.status.set_override(Some(
                v.step.as_ref().map(|s| crate::player_name::dress(&s.line(Instant::now()))).unwrap_or_default(),
            ));
        }
        true
    };
    let ends = Ends { join_failed: on_failed, removed: on_removed };
    let started = match next {
        Start::Open if let Some(r) = back_home(kept, view, away) => Ok(r),
        Start::Open | Start::WithoutScripts if !leaves.home_left(quitting) => Err(Failed("the run is ending".into())),
        _ => start_with(spec, kept, next, cancel, *ordinal, Some(ends), &mut ready),
    };
    let mut retry = None;
    let running = match (started, next) {
        (Ok(r), _) => Some(r),
        (Err(e), Start::Join(_) | Start::Open | Start::WithoutScripts) if quitting.load(Ordering::Acquire) => {
            crate::out!("pe-app: {e}; quitting");
            None
        }
        (Err(e), Start::Join(_) | Start::Builtins | Start::Shipped(_) | Start::Saved(_)) => {
            crate::err!("pe-app: {e}; starting a session of your own");
            let why = match next {
                Start::Builtins => format!("Built-ins didn't open: {e}"),
                Start::Shipped(w) => format!("{} didn't open: {e}", w.name()),
                Start::Saved(_) => format!("That saved version didn't open: {e}"),
                _ => format!("Couldn't join: {e}"),
            };
            match redials.and_then(|r| dial_again_by_address(Some(&why), r)) {
                Some((wait, redials)) => {
                    retry = Some(Retry { why, wait, redials });
                    set_view(view, |v| v.step = Some(first_step()));
                }
                None => set_view(view, |v| v.failure = Some(why)),
            }
            *ordinal += 1;
            cancel.store(false, Ordering::Release);
            let own = match back_home(kept, view, away) {
                Some(r) => Ok(r),
                None if !leaves.home_left(quitting) => Err(Failed("the run is ending".into())),
                None => start(spec, kept, &Start::Open, cancel, *ordinal),
            };
            match own {
                Ok(r) => Some(r),
                Err(e) => {
                    crate::err!("pe-app: no session could start: {e}");
                    set_view(view, |v| v.failure = Some(format!("No session could start: {e}")));
                    retry = None;
                    None
                }
            }
        }
        (Err(e), _) => {
            crate::err!("pe-app: no session could start: {e}");
            set_view(view, |v| v.failure = Some(format!("No session could start: {e}")));
            None
        }
    };
    kept.status.set_override(None);
    set_view(view, |v| {
        // Going back to the home in the background showed a step of its own.
        v.step = retry.as_ref().map(|_| first_step());
        match &running {
            // Its home may have come back from the background ([`back_home`]).
            Some(r) => show_present(v, r),
            None => (v.role, v.line) = (None, None),
        }
        // Why a join failed, if one just did or may yet, comes first; My Domain's page says this too.
        if v.failure.is_none() && retry.is_none() {
            v.failure = running.as_ref().and_then(|r| r.home_refused).map(String::from);
        }
    });
    (running, retry)
}

/// (Q10) A test's figure for a session's domain, by its role, in place of its sim's ([`Running::behind`]).
#[cfg(test)]
mod force_behind {
    use super::{Role, sim::Behind};
    use std::sync::Mutex;

    static FORCED: Mutex<Vec<(Role, Behind)>> = Mutex::new(Vec::new());

    /// Forces `b` for `role`'s session until the guard drops.
    pub fn set(role: Role, b: Behind) -> Guard {
        FORCED.lock().unwrap_or_else(|e| e.into_inner()).push((role.clone(), b));
        Guard(role)
    }

    pub fn get(role: &Role) -> Option<Behind> {
        FORCED.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(r, _)| r == role).map(|(_, b)| *b)
    }

    pub struct Guard(Role);

    impl Drop for Guard {
        fn drop(&mut self) {
            FORCED.lock().unwrap_or_else(|e| e.into_inner()).retain(|(r, _)| *r != self.0);
        }
    }
}

/// Tests' holds of a joiner just before its `JoinReady`, by the joiner's listen port: one at a time, each used once
/// (the next attempt, a redial, isn't held).
#[cfg(test)]
pub(crate) mod ready_gate {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    type Gate = Box<dyn FnOnce() + Send>;
    static GATES: Mutex<BTreeMap<u16, Gate>> = Mutex::new(BTreeMap::new());

    pub(crate) fn set(port: u16, gate: Gate) {
        GATES.lock().unwrap_or_else(|e| e.into_inner()).insert(port, gate);
    }

    pub(crate) fn take(port: u16) -> Option<Gate> {
        GATES.lock().unwrap_or_else(|e| e.into_inner()).remove(&port)
    }
}

/// Tests' holds of a player just before the wait for its next dial of a join by address, back in its own session with the
/// join still shown: by the player's listen port, each used once.
#[cfg(test)]
mod redial_gate {
    use std::sync::Mutex;
    use std::sync::mpsc::{Receiver, Sender, channel};

    type Gate = Box<dyn FnOnce() + Send>;
    static GATES: Mutex<Vec<(u16, Gate)>> = Mutex::new(Vec::new());

    /// Holds the player at `port` there: a message says that it waits, and it goes on once the sender is used or dropped.
    pub fn hold(port: u16) -> (Receiver<()>, Sender<()>) {
        let ((at, waits), (go, goes)) = (channel(), channel());
        let gate = Box::new(move || {
            let _ = at.send(());
            let _ = goes.recv();
        });
        GATES.lock().unwrap_or_else(|e| e.into_inner()).push((port, gate));
        (waits, go)
    }

    pub fn take(port: u16) -> Option<Gate> {
        let mut g = GATES.lock().unwrap_or_else(|e| e.into_inner());
        g.iter().position(|(p, _)| *p == port).map(|i| g.remove(i).1)
    }
}

/// Tests' holds of a leave before it starts, by the machine's key and whether it is its home: one at a time, each used
/// once. The hold gets the leave's `cut_short`.
#[cfg(test)]
mod leave_gate {
    use pe_seams::MemberKey;
    use std::sync::{Mutex, atomic::AtomicBool};

    type Hold = Box<dyn FnOnce(&AtomicBool) + Send>;
    static HOLDS: Mutex<Vec<((MemberKey, bool), Hold)>> = Mutex::new(Vec::new());

    pub fn set(me: MemberKey, home: bool, hold: Hold) {
        HOLDS.lock().unwrap_or_else(|e| e.into_inner()).push(((me, home), hold));
    }

    pub fn take(me: MemberKey, home: bool) -> Option<Hold> {
        let mut h = HOLDS.lock().unwrap_or_else(|e| e.into_inner());
        h.iter().position(|(k, _)| *k == (me, home)).map(|i| h.remove(i).1)
    }
}

/// Tests' domains, by the player who opened them, in which nothing settles for whoever joins.
#[cfg(test)]
mod unsettled_gate {
    use std::sync::Mutex;

    use super::MemberKey;

    static HELD: Mutex<Vec<MemberKey>> = Mutex::new(Vec::new());

    pub fn hold(opener: MemberKey) {
        HELD.lock().unwrap_or_else(|e| e.into_inner()).push(opener);
    }

    pub fn release(opener: &MemberKey) {
        HELD.lock().unwrap_or_else(|e| e.into_inner()).retain(|k| k != opener);
    }

    pub fn held(opener: &MemberKey) -> bool {
        HELD.lock().unwrap_or_else(|e| e.into_inner()).contains(opener)
    }
}

/// Tests' machines, by port, whose connected domains never reach their present.
#[cfg(test)]
mod behind_gate {
    use std::sync::Mutex;

    static HELD: Mutex<Vec<u16>> = Mutex::new(Vec::new());

    pub fn hold(port: u16) {
        HELD.lock().unwrap_or_else(|e| e.into_inner()).push(port);
    }

    pub fn held(port: u16) -> bool {
        HELD.lock().unwrap_or_else(|e| e.into_inner()).contains(&port)
    }
}

/// What a domain that this machine opens starts with, set by world logic at genesis: how far things are there, and in a home, a saved
/// version of one and safe mode's courtyard who may join and the invited list (the Private item). Every one has a range (the user: every
/// domain has regions) while a new one's has, which it only hasn't in a game without regions.
///
/// `home`: the settings of a home or a version of it. `asked`: `--range`, for a world that is no home.
fn opens_with(
    home: Option<&crate::home::Settings>,
    safe: bool,
    asked: Option<u32>,
    new: Option<u32>,
) -> Option<pe_world::preset::HomeAccess> {
    if let Some(s) = home {
        // One from before there was an angle has no limit.
        return Some(pe_world::preset::HomeAccess { angle: s.angle.or(new.map(|_| 0)), ..s.access() });
    }
    if safe {
        // Invite only, as a new home is.
        return Some(pe_world::preset::HomeAccess { angle: new, ..crate::home::Settings::default().access() });
    }
    // The planes, the tower, the shipped domains, and the built-ins, which are nobody's home.
    let angle = asked.or(new);
    angle.map(|_| pe_world::preset::HomeAccess { angle, only_range: true, ..Default::default() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_world::components::Who;

    /// (A7; C3 (b)) Only a void `Admit` offers to ask again where this machine last joined; a kick, a closing or a full
    /// session go home with their message alone (@engine-architect's Low on M2).
    #[test]
    fn only_a_withdrawn_admission_offers_to_ask_to_join_again() {
        use crate::join::OwnEnd;
        let at: crate::address::Target = crate::address::Target::At("10.0.0.1:4433".parse().unwrap());
        let last = Some((at.clone(), Some(MemberKey([7; 32]))));
        assert_eq!(rejoin_offer(OwnEnd::AdmissionVoid, &last), last, "withdrawn: offered");
        for end in [OwnEnd::Kicked, OwnEnd::Closed, OwnEnd::Full, OwnEnd::Split] {
            assert_eq!(rejoin_offer(end, &last), None, "{end:?}: no offer");
        }
        assert_eq!(rejoin_offer(OwnEnd::AdmissionVoid, &None), None, "nowhere joined: nothing to offer");
    }
    use crate::sim::tests::StillHands;

    /// The lib's test ports ([`free_port`]); tests/sessions.rs counts in 25000..30000.
    const PORTS: std::ops::Range<u16> = 20_000..25_000;

    /// A loopback UDP port nothing holds now, for a session a test starts there. Handed out from [`PORTS`], below
    /// every OS's ephemeral range (Linux's starts at 32768, Windows' and macOS's at 49152), each checked free by a
    /// bind and never handed out twice in this process. The lib's tests and tests/sessions.rs count in disjoint
    /// ranges, and each process starts at an offset from its id, so two test processes at once (two worktrees' runs)
    /// rarely walk the same ports (@engine-architect). (S3 G5) A port read back from a bind to port 0 is an ephemeral
    /// one, so between its release and the session's bind any parallel test's ephemeral socket could take it; the
    /// session then fell back to a port of the OS's choice (session::bind) and the test asked the old one.
    fn free_port() -> u16 {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let len = u32::from(PORTS.end - PORTS.start);
        let offset = std::process::id().wrapping_mul(97) % len;
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            assert!(n < len, "the lib's test ports ({PORTS:?}) are used up");
            let port = PORTS.start + u16::try_from((offset + n) % len).expect("within the range");
            if std::net::UdpSocket::bind(("127.0.0.1", port)).is_ok() {
                return port;
            }
        }
    }

    /// (Connections both ways, 1a) A run that holds its port keeps the one socket between two sessions, so nothing else
    /// can take the port and the next session is on it again; it closes once the run lets go. Red with nothing held:
    /// the port is free as soon as the first session stops.
    #[test]
    fn a_held_port_stays_open_between_sessions_and_closes_with_the_run() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let port = free_port();
        let taken = || std::net::UdpSocket::bind(("127.0.0.1", port)).is_err();
        let (spec, kept, go) = (spec(254, port), kept(), AtomicBool::new(false));
        kept.presence.hold_port();
        let one = start(&spec, &kept, &Start::Open, &go, 1).expect("the first session");
        let first = Arc::downgrade(one.mux.as_ref().expect("a socket"));
        one.stop(&go);
        assert!(taken(), "the port was let go of between two sessions");
        let two = start(&spec, &kept, &Start::Open, &go, 2).expect("the second session");
        let same = two.mux.as_ref().is_some_and(|m| first.upgrade().is_some_and(|f| Arc::ptr_eq(m, &f)));
        assert!(same, "the second session is on another socket");
        two.stop(&go);
        kept.presence.release_port();
        assert!(until(REBIND_WAIT, || !taken()), "the port stays open after the run let go of it");
    }

    /// (Connections both ways, 1a) A socket taken on another port, while the set one was busy, isn't held: once the set
    /// port is free, the next session is on it.
    #[test]
    fn a_held_port_is_never_the_one_taken_while_the_set_one_was_busy() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let port = free_port();
        let (spec, kept, go) = (spec(255, port), kept(), AtomicBool::new(false));
        kept.presence.hold_port();
        let on = |r: &Running| r.mux.as_ref().and_then(|m| m.local_addr().ok()).map(|a| a.port());
        let busy = std::net::UdpSocket::bind(("127.0.0.1", port)).expect("the port is free");
        let one = start(&spec, &kept, &Start::Open, &go, 1).expect("the first session");
        assert!(on(&one).is_some_and(|p| p != port), "the port wasn't busy");
        drop(busy);
        one.stop(&go);
        let two = start(&spec, &kept, &Start::Open, &go, 2).expect("the second session");
        assert_eq!(on(&two), Some(port), "the next session didn't try the set port again");
        two.stop(&go);
    }

    /// (S3 G5) A test's port is never an ephemeral one, which a parallel test's socket could take before the session
    /// binds it, and never handed out twice. Red on main a33d4624d: a port read back from a bind to port 0.
    #[test]
    fn a_test_port_is_outside_every_ephemeral_range_and_never_handed_out_twice() {
        let ports: Vec<u16> = (0..3).map(|_| free_port()).collect();
        for p in &ports {
            assert!(PORTS.contains(p), "port {p} is outside {PORTS:?}: an ephemeral bind could take it");
        }
        let distinct: std::collections::BTreeSet<u16> = ports.iter().copied().collect();
        assert_eq!(distinct.len(), ports.len(), "a port handed out twice: {ports:?}");
    }

    /// A player's session at `port`: `seed` is its key ([seed; 32]) and names its folder, which every test in this
    /// process shares. So each test's seeds are its own, and none is a seed or fixed key another pe-app test uses
    /// (7, 21-25, 42, 51 in vr.rs, 72, 74; this file's background-connect rows take 63-69, 75-79,
    /// 200-218, the browse rows' 221-224, a slow Enter's 225-226, a domain joined twice's 227-229, a home that can't come back's 199, the friends row's 219-220, the Private rows' 230-232, the Enter rows' 235-240, the present port's 70-71 and 86-89, and the held port's 254-255): two tests running
    /// at once with one seed would share a key, a folder of
    /// saved domains, and the key-indexed test switches (`net::BLIND`, `net::LATE_WELCOME`, `sim::REFUSE_IMAGE`) (S3).
    fn spec(seed: u8, port: u16) -> Spec {
        let dir = std::env::temp_dir().join(format!("pe-app-session-{}-{seed}", std::process::id()));
        Spec {
            listen: SocketAddr::from(([127, 0, 0, 1], port)),
            advertise: Vec::new(),
            identity: dir.join("identity.seed"),
            seed: [seed; 32],
            preset: pe_world::preset::Preset::BallPit { balls: 8 },
            safe: false,
            display_delay: Duration::ZERO,
            input_delay: 0,
            range: None,
            check_replay: false,
            mcp: None,
            agents: Default::default(),
        }
    }

    fn kept() -> Kept {
        let hands: Arc<dyn pe_seams::HandFeed> = Arc::new(StillHands([0.0, 1.0, -0.4]));
        let moves: Arc<dyn MoveFeed> = Arc::new(pe_render::desktop_move::DesktopMoveFeed::default());
        Kept {
            host: crate::clock::shared(),
            slot: Arc::new(FrameSlot::new()),
            hands: Arc::new(SwitchedHands::new(hands.clone(), hands)),
            moves,
            display_lead: Arc::new(crate::shown::DisplayLead::default()),
            status: Arc::new(StatusLine::default()),
            fog: Default::default(),
            captures: None,
            quit: Quit::new(),
            replies: Arc::new(Mutex::new(None)),
            link_notes: Default::default(),
            dash_poses: Default::default(),
            desync_choice: Default::default(),
            joining: Default::default(),
            voice: None,
            invite: Default::default(),
            meshes: Default::default(),
            shaders: None,
            away_notes: Default::default(),
            present: true,
            presence: Default::default(),
            away_worlds: Default::default(),
            api: Default::default(),
            world: Default::default(),
            leave_wait: None,
        }
    }

    /// What a recording voice thread was handed, in order: `true` for a voice end, `false` for `None`.
    type VoiceLog = Arc<Mutex<Vec<bool>>>;

    /// `kept()` with a voice thread that only records what each session hands it: `true` for a voice end, `false` for
    /// the stop's `None`.
    fn kept_with_voice() -> (Kept, VoiceLog) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let l = log.clone();
        let attach: VoiceAttach = Arc::new(move |end| l.lock().unwrap().push(end.is_some()));
        (Kept { voice: Some(attach), ..kept() }, log)
    }

    /// A liveness bound for the multi-join rows' waits: a step that must happen (a link comes up, a card counts a
    /// player, a world holds a hand), not a claim on how fast; a hang, a link that never starts, still fails it.
    /// Derived from what a join may wait for (the session-row flake, measured on the whole lib pinned to 3 cores, as
    /// the macOS runner): an admitted joiner's world waits for a donor that has caught up past its `Admit`, for up to
    /// `T_JOIN` from each donor's first `NotYet` (`crate::image`), and then for its own re-run from the image to the
    /// present; [`CATCH_UP`] covers that re-run and the stagger between the donors' first asks. The old 45 s still
    /// failed there with the join fixes in (rows printing each join's time-to-world, [`world_holds`]).
    const LIVENESS: Duration = Duration::from_secs(crate::join::T_JOIN.as_secs() + CATCH_UP.as_secs());

    /// [`LIVENESS`]'s catch-up allowance: on the 3-core run the members fell up to 38 s behind real time ("Behind by",
    /// "isn't responding"), so a joiner's re-run and the donors' stagger get 60 s. There, with the join fixes in and
    /// the old 45 s, the rows failed 3 runs in 3, and a world held its last hand up to 71 s after the last join's ask.
    const CATCH_UP: Duration = Duration::from_secs(60);

    /// Waits up to [`LIVENESS`] for `who`'s world to hold `n` players' hands, and prints how long that took from
    /// `since` (the ask of the join that brings the last hand), so a slowdown shows in the log even when the row
    /// passes (@engine-architect).
    fn world_holds(slot: &FrameSlot, n: usize, who: &str, since: Instant) -> bool {
        let held = until(LIVENESS, || hands_in(slot) == n);
        let within = if held { "" } else { ", not within the liveness bound" };
        let secs = since.elapsed().as_secs_f64();
        println!("{who}'s world: {n} players' hands {secs:.1} s after the last join was asked{within}");
        held
    }

    /// Waits up to `within` for `ok`.
    /// [`until`] for a status query's answer: tries 250 ms apart, so a test's polling stays within the socket's
    /// per-source status budget (pe-net's `LimitParams`, 8 a second from a /24, loopback's included) and the answer it
    /// waits for isn't the one the limiter drops.
    fn paced(within: Duration, mut ok: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + within;
        while Instant::now() < end {
            if ok() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        ok()
    }

    /// The card of B's session `tag` at `at`, asked by its tag, paced as [`paced`].
    fn card_by(at: SocketAddr, tag: [u8; 4]) -> crate::address::Found {
        let mut got = None;
        paced(Duration::from_secs(10), || {
            got = crate::address::query_for(at, Some(tag), WAIT_CARD).ok();
            got.is_some()
        });
        got.expect("its card, by its tag")
    }

    fn until(within: Duration, mut ok: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + within;
        while Instant::now() < end {
            if ok() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        ok()
    }

    fn invite_of(view: &View) -> Option<String> {
        match &view.role {
            Some(Role::Opener { invite, .. }) => Some(invite.clone()),
            _ => None,
        }
    }

    /// New session twice in one process (design d3, test 3): each new session binds the same port again (no D8
    /// fallback), makes a new invite, publishes its world into the same slot as world n + 1, and the last session's
    /// threads are joined (nothing left behind). The quit ends the manager.
    #[test]
    fn my_domain_opens_in_the_courtyard_saves_at_the_end_and_opens_again() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let mut spec = spec(171, free_port());
        spec.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        let kept = kept();
        let first = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 1).expect("My Domain");
        assert_eq!(first.label, crate::home::DEFAULT_LABEL);
        assert!(first.home.is_some(), "a home session saves");
        let report = first.stop(&AtomicBool::new(false));
        assert!(report.left_behind.is_empty(), "{:?}", report.left_behind);
        let saved = crate::home::content_of(&std::fs::read(store.dir().join(crate::home::CONTENT)).unwrap());
        // A new home starts in the courtyard, with its arrival marker and its dawn ambience, and none of the built-ins
        // in it (the user's rulings, 11-28 and v0.2.0).
        let mut tops: Vec<String> = saved.tops().filter_map(|t| saved.top_view(t)).map(|v| v.name).collect();
        tops.sort();
        let courtyard =
            [pe_world::preset::ARRIVAL, pe_world::preset::courtyard::ROOT, pe_world::preset::courtyard::AMBIENCE];
        assert_eq!(tops, courtyard);
        let second = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 2).expect("My Domain again");
        assert_eq!(second.label, crate::home::DEFAULT_LABEL);
        second.stop(&AtomicBool::new(false));
        // A plane session is no home: it saves nothing.
        spec.preset = pe_world::preset::Preset::Plane;
        let plane = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 3).expect("the plane");
        assert!(plane.home.is_none());
        plane.stop(&AtomicBool::new(false));
        // The built-ins: the home's scenery with the shipped objects, whatever the spec's preset; never saved.
        let before = std::fs::read(store.dir().join(crate::home::CONTENT)).unwrap();
        let sandbox = start(&spec, &kept, &Start::Builtins, &AtomicBool::new(false), 4).expect("the built-ins");
        assert_eq!(sandbox.label, crate::mydomain::BUILTINS);
        assert!(sandbox.home.is_none(), "the built-ins never save");
        let page = sandbox.my_domain.as_ref().expect("My Domain's service").page();
        assert!(page.in_builtins && !page.here);
        assert_eq!(page.builtins.len(), pe_world::preset::home::starter().tops().count());
        sandbox.stop(&AtomicBool::new(false));
        assert_eq!(std::fs::read(store.dir().join(crate::home::CONTENT)).unwrap(), before, "the home is untouched");
        let _ = std::fs::remove_dir_all(store.dir());
    }

    /// (Regions; the user: every domain has them) Whatever a game with regions opens has a range: a home and a version of it, also one saved
    /// before there was any, which has no limit, safe mode's courtyard, the built-ins, and every other world. Who may join is as before in each. In a game without regions
    /// only `--range` gives one. Red as it was: safe mode and the built-ins opened whole.
    #[test]
    fn whatever_opens_has_a_range() {
        use pe_world::components::Who;
        let new = Some(1_000);
        let saved = |text: &str| crate::home::Settings::decode(text);
        for (text, angle) in [("", 0), ("angle = 0", 0), ("angle = 250", 250), ("range = 4", 1_000), ("range = 8", 0)] {
            let a = opens_with(Some(&saved(text)), false, None, new).expect("a home's");
            assert_eq!((a.angle, a.only_range), (Some(angle), false), "{text:?}");
        }
        let safe = opens_with(None, true, None, new).expect("safe mode's");
        assert_eq!((safe.angle, safe.who, safe.only_range), (new, Who::Invited, false));
        for (asked, angle) in [(None, new), (Some(4_366), Some(4_366)), (Some(0), Some(0))] {
            let a = opens_with(None, false, asked, new).expect("the built-ins', and any other world's");
            assert_eq!((a.angle, a.only_range), (angle, true));
        }
        assert_eq!(opens_with(Some(&saved("")), false, None, None).expect("a home's").angle, None, "without regions");
        assert_eq!(opens_with(None, true, None, None).expect("safe mode's").angle, None, "without regions");
        assert_eq!(opens_with(None, false, None, None), None, "without regions");
        assert_eq!(opens_with(None, false, Some(2_000), None).map(|a| a.angle), Some(Some(2_000)));
    }

    /// A saved version opens as a session of its own: the domain's lasting id, its own name, Private, not the home. What is
    /// changed in it is saved in it and there at the next opening, the scenery once, and the home's files stay as they were.
    #[test]
    fn a_saved_version_opens_beside_the_home_and_keeps_its_changes() {
        use crate::home::versions::{About, Versions, Whose};
        let _slot = crate::spawn::test_slot::opens_sessions();
        let mut spec = spec(253, free_port());
        spec.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        let versions = Versions::beside(&spec.identity);
        let _ = std::fs::remove_dir_all(versions.dir());
        let home = store.load().unwrap();
        let files = || {
            let mut f: Vec<_> = std::fs::read_dir(store.dir())
                .unwrap()
                .map(|e| e.unwrap().path())
                .map(|p| (std::fs::read(&p).unwrap_or_default(), p))
                .collect();
            f.sort();
            f
        };
        let before = files();
        let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
        let blobs = pe_world::BlobStore::default();
        let world =
            pe_world::preset::home::home_on(line, 5, blobs, pe_seams::Pos::ORIGIN, &home.content).unwrap().world;
        let about = About {
            whose: Whose::Others,
            saved: 0,
            people: vec![(MemberKey([2; 32]), "Ben".into())],
            merging: false,
            missing: 0,
            place: None,
        };
        // The others had made theirs public: a copy of it isn't.
        let open =
            crate::home::Settings { who: pe_world::components::Who::Anyone, browsable: true, ..home.settings.clone() };
        let made = versions.create(&open, about, (line, 5), &world.snapshot(world.frame()), None).unwrap();
        let v = made.version;
        let kept = kept();
        let again = start(&spec, &kept, &Start::Saved(v), &AtomicBool::new(false), 1);
        assert!(again.is_err(), "one that is being saved elsewhere stays shut");
        drop(made);

        let place = |c: &pe_world::content::Content| {
            let v = c.tops().filter_map(|t| c.top_view(t)).find(|v| v.name == pe_world::preset::ARRIVAL);
            v.map(|v| v.pos)
        };
        let count = home.content.items.len();
        for (n, to) in [(2, [3.0, 4.0]), (3, [5.0, 6.0])] {
            let s = start(&spec, &kept, &Start::Saved(v), &AtomicBool::new(false), n).expect("the version");
            assert!(s.home.is_some() && !s.is_home && s.version == Some(v));
            assert_eq!(s.label, "My Domain, the others' version");
            let snap = s.ports.as_ref().expect("its ports").shared.wait_newer(0, Duration::ZERO).1;
            assert!(snap.home_access().who == pe_world::components::Who::Invited && !snap.browsable());
            assert!(!s.my_domain.as_ref().expect("the page").is_home());
            assert!(move_the_marker(&kept, to));
            s.stop(&AtomicBool::new(false));
            let (content, settings, _) = versions.open(&v).unwrap();
            let at = place(&content).expect("the marker");
            assert!((at[0] - to[0]).abs() < 0.01 && (at[2] - to[1]).abs() < 0.01, "{at:?}");
            assert_eq!(content.items.len(), count, "nothing twice, the scenery neither");
            assert_eq!(settings.domain, home.settings.domain);
            assert!(versions.list().unwrap()[0].about.saved > 0);
        }
        // Part of its file is damaged: it opens with what could be read, and the damaged file is kept whole before anything
        // is saved over it.
        let path = versions.store(&v).content_path();
        let whole = std::fs::read(&path).unwrap();
        // Damage in what a session added last counts as a save that was cut off, and how much that is depends on when it saved.
        let hurt = (0..whole.len()).rev().step_by(61).find_map(|k| {
            let mut hurt = whole.clone();
            hurt[k] ^= 1;
            std::fs::write(&path, &hurt).unwrap();
            versions.open(&v).is_ok_and(|o| o.2 == crate::home::versions::Health::Hurt).then_some(hurt)
        });
        let hurt = hurt.expect("a place in it whose loss shows");
        let s = start(&spec, &kept, &Start::Saved(v), &AtomicBool::new(false), 4).expect("what is left of it");
        assert!(move_the_marker(&kept, [7.0, 8.0]));
        s.stop(&AtomicBool::new(false));
        let aside = std::fs::read_dir(versions.store(&v).dir()).unwrap().map(|e| e.unwrap().path());
        assert!(aside.filter(|p| *p != path).any(|p| std::fs::read(p).is_ok_and(|b| b == hurt)), "the damaged file");
        assert_eq!(files(), before, "the home is as it was");
        versions.delete(&v).unwrap();
        assert!(start(&spec, &kept, &Start::Saved(v), &AtomicBool::new(false), 5).is_err(), "gone");
        assert_eq!(versions.list().unwrap(), []);
        let _ = std::fs::remove_dir_all(store.dir());
        let _ = std::fs::remove_dir_all(versions.dir());
    }

    /// Moves the home's arrival marker through its own pe-api, as My Domain's map moves a thing, so there is something
    /// to save. `false` if it never went in.
    fn move_the_marker(kept: &Kept, to: [f64; 2]) -> bool {
        use pe_seams::world_api::ApplyOpts;
        let world = kept.world.lock().unwrap_or_else(|e| e.into_inner()).clone().expect("the home's pe-api");
        let shared = kept.api.lock().unwrap_or_else(|e| e.into_inner()).clone().expect("its state");
        let me = shared.me().expect("this member");
        let snap = shared.wait_newer(0, Duration::ZERO).1;
        let marker = (snap.content_roots(&[]).into_iter())
            .find(|&id| snap.name(id).as_deref() == Some(pe_world::preset::ARRIVAL))
            .expect("the home's arrival marker");
        let tx = crate::mydomain::move_tx(marker, to, crate::mydomain::ground_of(&snap));
        let mut last = None;
        let moved = until(LIVENESS, || {
            let o = world.apply(&crate::spawn::person(me), tx.clone(), &ApplyOpts::default());
            let done = o.as_ref().is_ok_and(|o| o.refusal.is_none());
            last = Some(o);
            done
        });
        if !moved {
            println!("the marker wasn't moved at frame {}: {last:?}", shared.newest().frame().0);
        }
        moved
    }

    /// (The user, 2026-12-22) From the home, the menu opens each world that comes with the game as a domain of this
    /// machine's own: its own world and name, not the home, never saved, and fresh each time (a new line). The home is
    /// saved with its last change before it closes, and New goes back to it. Red with the world built from the spec's
    /// preset (the home again).
    #[test]
    fn a_shipped_world_opens_from_the_home_which_is_saved_and_comes_back() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let mut spec = spec(252, free_port());
        spec.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        let kept = kept();
        for (n, w) in Shipped::ALL.into_iter().enumerate() {
            let s = start(&spec, &kept, &Start::Shipped(w), &AtomicBool::new(false), 10 + n as u32).expect("it opens");
            assert_eq!(s.label, w.name());
            assert!(s.home.is_none() && !s.is_home, "no home: nothing is saved, and no visit's end comes back to it");
            let snap = s.ports.as_ref().expect("its ports").shared.wait_newer(0, Duration::ZERO).1;
            let root = match w {
                Shipped::TestCourse => pe_world::preset::plane_names::ROOT,
                Shipped::TowerGame => pe_world::preset::tower::names::ROOT,
                Shipped::Mercaz => pe_world::preset::mercaz::names::GROUND,
            };
            assert!(snap.roots().into_iter().any(|r| snap.name(r).as_deref() == Some(root)), "{w:?}: its own world");
            s.stop(&AtomicBool::new(false));
        }
        assert!(!store.dir().join(crate::home::CONTENT).exists(), "the home's files weren't touched");
        let first = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 1).expect("the home");
        let saved = || std::fs::read(store.dir().join(crate::home::CONTENT)).expect("the saved home");
        let before = saved();
        let m = Manager::spawn(spec, kept.clone(), first).expect("the manager");
        let ask = m.asker();
        assert!(move_the_marker(&kept, [2.0, 3.0]), "a change to save");
        let mut lines = vec![ask.view().line.expect("the home's line")];
        for _ in 0..2 {
            assert!(ask.ask(Want::Shipped(Shipped::TestCourse)));
            let there = until(LIVENESS, || {
                let v = ask.view();
                v.step.is_none() && v.line.is_some_and(|l| !lines.contains(&l))
            });
            assert!(there, "{:?}", ask.view());
            assert_eq!(ask.view().failure, None);
            lines.push(ask.view().line.unwrap());
        }
        assert_ne!(saved(), before, "the home was saved with its last change");
        assert!(store.try_lock().unwrap().is_some(), "the home is closed: its lock is free");
        assert!(ask.ask(Want::New));
        assert!(until(LIVENESS, || ask.view().step.is_none() && store.try_lock().unwrap().is_none()), "the home again");
        m.quit();
        let _ = std::fs::remove_dir_all(store.dir());
    }

    /// While the tower game prepares, the world's status line says so; ready takes the line down; a failure says why and
    /// what helps, in the world and in the menu. Leaving the world takes it down too, and another note stays up.
    #[test]
    fn the_tower_games_preparing_and_failure_are_told_where_the_player_looks() {
        use crate::tower::{Failure, Help, Install};
        let (status, view) = (pe_render::notices::StatusLine::default(), Mutex::new(View::default()));
        let step = |now: Option<Install>| {
            tell_install(&status, &view, now.as_ref());
            set_view(&view, |v| v.install = now);
            (status.get(), view.lock().unwrap().failure.clone())
        };
        let (line, menu) = step(Some(Install::Preparing));
        assert!(line.is_some_and(|l| l.starts_with("Preparing the tower game")) && menu.is_none());
        assert_eq!(step(Some(Install::Ready)), (None, None));
        // It hides nothing the simulation says, and a note that comes meanwhile stays its own time.
        let preparing = Install::Preparing.line().unwrap();
        status.set(Some("Resyncing…".into()));
        assert_eq!(step(Some(Install::Preparing)).0, Some(format!("Resyncing… · {preparing}")));
        status.set(None);
        status.note("No headset found.", Duration::from_secs(60));
        assert_eq!(step(Some(Install::Preparing)).0.as_deref(), Some("No headset found."));
        assert_eq!(step(Some(Install::Ready)).0.as_deref(), Some("No headset found."), "ready doesn't end the note");
        step(Some(Install::Preparing));
        status.note("", Duration::ZERO);
        assert_eq!(status.get(), Some(preparing), "the note has ended: the line is back");
        assert_eq!(step(None), (None, None), "the player left");
        let failed = Failure { reason: "its script didn't compile on this PC".into(), help: Help::OpenAgain };
        let said = "The tower game couldn't start: its script didn't compile on this PC. Start it over from the menu.";
        assert_eq!(step(Some(Install::Failed(failed))), (Some(said.into()), Some(said.into())));
        let folder = Failure { reason: "the toolchain folder is missing".into(), help: Help::UnpackAgain };
        assert!(Install::Failed(folder).line().unwrap().ends_with("Unpack the game again."));
    }

    /// (@coordinator-opus) A home that can't be saved doesn't close for a shipped world: the player stays there, with a
    /// line that says why, and its files stay as they are. Red with the save's result ignored.
    #[test]
    fn a_home_that_cant_be_saved_stays_open_when_a_shipped_world_is_asked_for() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let mut spec = spec(253, free_port());
        spec.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        let kept = kept();
        let home = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 1).expect("the home");
        let m = Manager::spawn(spec, kept.clone(), home).expect("the manager");
        let ask = m.asker();
        let line = ask.view().line;
        assert!(move_the_marker(&kept, [2.0, 3.0]), "a change to save");
        // A later version's save, there since: this version never writes over it.
        let theirs = crate::home::newer_home();
        std::fs::write(store.dir().join(crate::home::CONTENT), &theirs).unwrap();
        assert!(ask.ask(Want::Shipped(Shipped::TowerGame)));
        assert!(until(LIVENESS, || ask.view().failure.is_some()), "{:?}", ask.view());
        let v = ask.view();
        assert!(v.failure.as_deref().is_some_and(|f| f.starts_with("You're still in My Domain")), "{:?}", v.failure);
        assert_eq!((v.step, v.line, kept.slot.world()), (None, line, 1), "the home, still open");
        m.quit();
        assert_eq!(std::fs::read(store.dir().join(crate::home::CONTENT)).unwrap(), theirs);
        let _ = std::fs::remove_dir_all(store.dir());
    }

    /// (Release compatibility, A9 piece 2; @engine-architect) While another instance holds the home's lock, the home opens
    /// as it is, an older version's one too, and nothing is written: not the move to `home.bin`, nor a save. The page says
    /// it isn't saved. Once the lock is free, the next session moves it and saves.
    #[test]
    fn a_home_another_instance_holds_opens_and_nothing_is_written() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let mut spec = spec(235, free_port());
        spec.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        let held = store.try_lock().unwrap().expect("the other instance's lock");
        let old = include_bytes!("../../pe-world/tests/data/home-v0.2.0.bin");
        std::fs::write(store.dir().join(crate::home::BEFORE), old).unwrap();
        let names = || -> Vec<_> {
            let mut n: Vec<_> = std::fs::read_dir(store.dir()).unwrap().map(|e| e.unwrap().file_name()).collect();
            n.sort();
            n
        };
        let before = names();
        let kept = kept();
        let s = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 1).expect("the home opens all the same");
        assert_eq!((s.label.as_str(), s.home_refused), (crate::home::DEFAULT_LABEL, None));
        assert!(s.home.is_none(), "nothing saves");
        let page = s.my_domain.as_ref().expect("My Domain's service").page();
        assert!(page.here && !page.items.is_empty(), "its objects are there");
        let line = page.status.expect("a line");
        assert!(line.contains(crate::home::LOCKED) && line.contains("won't be saved"), "{line}");
        // (@coordinator-opus, 2026-12-22) The world says so too, for as long as it's true, beside other lines. Red with the
        // home's state left out.
        // A status line of its own: the session's simulation writes `kept`'s.
        let (view, line) = (Mutex::new(View::default()), self::kept());
        line.status.set(Some("Resyncing…".into()));
        for _ in 0..2 {
            show_behind(&view, &line, Some(&s), &[]);
            assert_eq!(line.status.get(), Some(format!("{HOME_UNSAVED} · Resyncing…")));
            assert_eq!(line.status.warnings(), [HOME_UNSAVED], "the headset's label reads it here");
        }
        show_behind(&view, &line, None, &[]);
        assert_eq!(line.status.get().as_deref(), Some("Resyncing…"), "not in another world");
        line.status.set(None);
        s.stop(&AtomicBool::new(false));
        assert_eq!(names(), before);
        assert_eq!(std::fs::read(store.dir().join(crate::home::BEFORE)).unwrap(), old);
        drop(held);
        let s = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 2).expect("the home");
        assert!(s.home.is_some() && store.dir().join(crate::home::CONTENT).exists(), "moved, and saving");
        show_behind(&view, &line, Some(&s), &[]);
        assert_eq!(line.status.get(), None, "a home that is saved says nothing");
        s.stop(&AtomicBool::new(false));
        assert_eq!(std::fs::read(store.dir().join(crate::home::BEFORE)).unwrap(), old, "the older version's stays");
        // The older version is played again: the next home session's page says so, and the one after has nothing to say.
        std::fs::write(store.dir().join(crate::home::BEFORE), b"changed there").unwrap();
        let s = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 3).expect("the home");
        let line = s.my_domain.as_ref().expect("My Domain's service").page().status;
        assert_eq!(line.as_deref(), Some(OLDER_PLAYED));
        s.stop(&AtomicBool::new(false));
        assert!(!store.load().unwrap().older_played, "told");
        let _ = std::fs::remove_dir_all(store.dir());
    }

    /// A home always opens (world-model.md 3.6a): an object the world refuses is left out, everything else is there, the
    /// page says which it was, and the file is kept whole under a name no later save takes.
    #[test]
    fn a_home_with_an_object_nobody_may_have_opens_without_it_and_keeps_the_file() {
        use pe_sim::Component;
        let _slot = crate::spawn::test_slot::opens_sessions();
        let mut spec = spec(239, free_port());
        spec.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        let mut home = store.load().expect("a new home").content;
        let mut lamp = pe_world::content::Builder::default();
        let light = pe_world::components::Light { intensity: f32::NAN, ..Default::default() };
        let rows =
            [pe_world::edit::Row::of(&pe_sim::Transform::local([1.0, 0.0, 1.0])), pe_world::edit::Row::of(&light)];
        assert_eq!(rows[1].component, pe_world::components::Light::ID);
        lamp.top(&rows, "Broken lamp");
        home.append(&lamp.finish());
        store.save(&home).unwrap();
        let file = std::fs::read(store.dir().join(crate::home::CONTENT)).unwrap();
        let kept = kept();
        let s = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 1).expect("the home opens");
        assert!(s.home.is_some(), "and saves");
        let page = s.my_domain.as_ref().expect("My Domain's service").page();
        assert!(page.items.len() + 1 == home.tops().count(), "everything else is there");
        let line = page.status.expect("a line");
        assert!(
            line.starts_with("One object of My Domain couldn't be opened") && line.contains("Broken lamp"),
            "{line}"
        );
        s.stop(&AtomicBool::new(false));
        let whole = std::fs::read_dir(store.dir()).unwrap().map(|e| e.unwrap().path());
        let whole = whole.filter(|p| p.to_string_lossy().contains("home.bin.whole-")).collect::<Vec<_>>();
        assert!(
            whole.len() == 1 && line.contains(&*whole[0].file_name().unwrap().to_string_lossy()),
            "{whole:?}: {line}"
        );
        assert_eq!(std::fs::read(&whole[0]).unwrap(), file, "the file as it was");
        let _ = std::fs::remove_dir_all(store.dir());
    }

    /// (Release compatibility, A9 piece 0b) With a home a later version saved, this machine starts in the built-ins and
    /// the menu says why, from the first frame and again after New session; a friend can be joined from there; and
    /// nothing done in either place writes in the home's folder.
    #[test]
    fn a_newer_version_s_home_starts_the_built_ins_and_a_join_works_from_there() {
        use crate::mydomain::Act;
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (spec_a, kept_a) = (spec(233, free_port()), kept());
        let a = start(&spec_a, &kept_a, &Start::Open, &AtomicBool::new(false), 1).expect("the friend's session");
        let invite = Invite::decode(a.invite().expect("their invite")).unwrap();
        let friend = MemberKey(invite.key);
        let (mut spec_b, kept_b) = (spec(234, free_port()), kept());
        spec_b.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec_b.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        store.load().expect("a home, with its settings and an older save");
        store.save(&pe_world::preset::home::starter()).unwrap();
        drop(store.try_lock().unwrap().expect("its lock file"));
        std::fs::write(store.dir().join(crate::home::CONTENT), crate::home::newer_home()).unwrap();
        let files = || -> std::collections::BTreeMap<_, _> {
            let all = std::fs::read_dir(store.dir()).unwrap().map(|e| e.unwrap());
            all.map(|e| (e.file_name(), std::fs::read(e.path()).unwrap())).collect()
        };
        let before = files();
        let presses = |md: &crate::mydomain::Service| {
            for act in [Act::AddBuiltin(0), Act::Keep, Act::Clear] {
                md.act(act, None);
                md.finish();
            }
            assert!(!md.page().here);
        };
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("the built-ins, not an error");
        assert_eq!((b.label.as_str(), b.home_refused), (crate::mydomain::BUILTINS, Some(HOME_IS_NEWER)));
        assert!(b.home.is_none(), "nothing saves");
        presses(b.my_domain.as_ref().expect("My Domain's service"));
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("the manager");
        let ask = m.asker();
        assert_eq!(ask.view().failure.as_deref(), Some(HOME_IS_NEWER), "from the first frame");
        ask.dismiss();
        assert!(ask.ask(Want::New));
        let again = until(Duration::from_secs(60), || {
            let v = ask.view();
            v.step.is_none() && v.failure.is_some() && kept_b.slot.world() == 2
        });
        assert!(again, "{:?}", ask.view());
        assert_eq!(ask.view().failure.as_deref(), Some(HOME_IS_NEWER), "New session says it again");
        ask.dismiss();
        assert!(ask.ask(Want::Join(invite)));
        until(Duration::from_secs(60), || {
            let v = ask.view();
            v.step.is_none() && (matches!(v.role, Some(Role::Joiner { .. })) || v.failure.is_some())
        });
        let v = ask.view();
        assert_eq!((v.role, v.failure), (Some(Role::Joiner { opener: friend }), None), "in the friend's domain");
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
        assert_eq!(files(), before, "the home's folder is as it was");
        let _ = std::fs::remove_dir_all(store.dir());
    }

    /// Every file under `dir`, by path from it, with its bytes.
    fn files_under(dir: &std::path::Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        let mut out = std::collections::BTreeMap::new();
        let mut dirs = vec![dir.to_path_buf()];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                } else {
                    out.insert(p.strip_prefix(dir).unwrap().to_path_buf(), std::fs::read(&p).unwrap());
                }
            }
        }
        out
    }

    /// (@coordinator-opus, 2026-12-22) A home whose files can't be read doesn't stop the game: the empty courtyard opens,
    /// the menu says what is wrong from the first frame, nothing is written to the home, from there or at its end, and
    /// once the file is right again, going to My Domain opens it with all it held. Red with the start failing, as it did.
    #[test]
    fn a_home_that_cant_be_read_starts_in_the_empty_courtyard_and_is_left_alone() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let mut spec = spec(254, free_port());
        spec.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        let mut mine = store.load().expect("a new home").content;
        mine.append(&pe_world::preset::home::starter());
        store.save(&mine).unwrap();
        drop(store.try_lock().unwrap().expect("its lock file"));
        let settings = store.dir().join("domain.toml");
        let good = std::fs::read(&settings).expect("its settings");
        // Bytes that are no text at all: the read fails, as a file another program holds does.
        std::fs::write(&settings, [0xff, 0xfe, 0x00, 0xff]).unwrap();
        let before = files_under(store.dir());
        let kept = kept();
        let b = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 1).expect("the game starts all the same");
        assert_eq!(b.label, crate::mydomain::COURTYARD);
        assert!(b.home.is_none() && b.is_home && b.serve.is_none(), "unsaved, unbrowsed, in the home's place");
        let world = b.ports.as_ref().expect("its ports").shared.wait_newer(0, Duration::ZERO).1;
        assert_eq!(world.who(), Who::Invited, "nobody joins it uninvited");
        let level = b.access.as_ref().expect("its access").own_reach();
        assert_eq!(
            level,
            Some(pe_world::components::Reach::Lan),
            "nor from the Internet, whatever was chosen elsewhere"
        );
        let page = b.my_domain.clone().expect("My Domain's service");
        assert!(!page.page().in_safe && !page.is_home(), "Enter is on: it tries the home again");
        assert_eq!(page.act(crate::mydomain::Act::AddBuiltin(0), None), crate::mydomain::COURTYARD_NO_WRITES);
        let m = Manager::spawn(spec, kept, b).expect("the manager");
        let ask = m.asker();
        let said = ask.view().failure.expect("a line from the first frame");
        assert!(said.contains("domain.toml") && said.contains("Nothing you do here is saved"), "{said}");
        assert_eq!(files_under(store.dir()), before, "the home's files are as they were");
        std::fs::write(&settings, &good).unwrap();
        let old = ask.view().line;
        ask.dismiss();
        assert!(ask.ask(Want::New));
        assert!(until(LIVENESS, || ask.view().step.is_none() && ask.view().line != old), "{:?}", ask.view());
        assert_eq!(ask.view().failure, None, "the home opened");
        assert!(store.try_lock().unwrap().is_none(), "and it saves: it holds the lock");
        m.quit();
        let after = files_under(store.dir());
        // The home ran, so it saved itself: the starters fell onto the court, and every object has its size now.
        // Each is still there, the same in all else. The file has the names of the built-in meshes now, which every world
        // has by itself.
        let content = std::path::Path::new(crate::home::CONTENT);
        let objects = |files: &std::collections::BTreeMap<PathBuf, Vec<u8>>| {
            let mut c = crate::home::content_of(&files[content]);
            for it in &mut c.items {
                it.rows
                    .retain(|r| ![pe_sim::ComponentId::TRANSFORM, pe_world::components::ids::SIM_SIZE].contains(&r.0));
            }
            let mut rows: Vec<_> = c.items.into_iter().map(|it| it.rows).collect();
            rows.sort();
            let named = |b: &[u8]| pe_world::components::BuiltinMesh::named(&pe_world::BlobRef::of(b)).is_some();
            c.blobs.retain(|_, b| !named(b));
            (rows, c.blobs)
        };
        let ((rows, blobs), (were, had)) = (objects(&after), objects(&before));
        let differ = rows.iter().zip(&were).filter(|(a, b)| a != b).count();
        assert_eq!((rows.len(), differ), (were.len(), 0), "every object is as it was");
        assert!(blobs.keys().eq(had.keys()), "with its bytes: {} of them, not {}", blobs.len(), had.len());
        let _ = std::fs::remove_dir_all(store.dir());
    }

    /// `--safe-mode` (A1; the user, 12-01: "a version of the default home world with nothing in it … so nothing is
    /// lost"): with a home that holds an object of the player's, and again with one whose save is damaged, the start
    /// opens the shipped courtyard alone, Private, saves nothing, refuses a write to the saved home, and leaves every
    /// file of the home as it was. The next session of the run is the safe courtyard too.
    #[test]
    fn safe_mode_opens_the_bare_courtyard_and_leaves_the_home_s_files_alone() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let mut spec = spec(250, free_port());
        spec.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        let mut mine = store.load().expect("a new home").content;
        mine.append(&pe_world::preset::home::starter());
        store.save(&mine).unwrap();
        spec.safe = true;
        let kept = kept();
        for (ordinal, damaged) in [(1, false), (2, true)] {
            if damaged {
                std::fs::write(store.dir().join(crate::home::CONTENT), b"not a home").unwrap();
            }
            let before = files_under(store.dir());
            let safe = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), ordinal).expect("safe mode");
            assert_eq!(safe.label, crate::mydomain::SAFE_MODE);
            assert!(safe.home.is_none(), "nothing here is saved");
            assert!(safe.is_home, "a visit's end comes back to it");
            assert!(safe.serve.is_none(), "it isn't browsed");
            let snap = safe.ports.as_ref().expect("its ports").shared.wait_newer(0, Duration::ZERO).1;
            assert_eq!(snap.who(), Who::Invited, "Private from its genesis");
            let scenery = pe_world::preset::home::scenery_ids();
            let mut tops: Vec<String> =
                snap.content_roots(&scenery).into_iter().filter_map(|r| snap.name(r).map(|n| n.to_string())).collect();
            tops.sort();
            let courtyard =
                [pe_world::preset::ARRIVAL, pe_world::preset::courtyard::ROOT, pe_world::preset::courtyard::AMBIENCE];
            assert_eq!(tops, courtyard, "the courtyard, and none of the player's objects");
            let page = safe.my_domain.as_ref().expect("My Domain's service");
            assert_eq!(page.exclude(), scenery, "its scenery is never listed or taken out");
            assert!(!page.is_home() && page.page().in_safe, "not the home, and its page says where this is");
            let said = page.act(crate::mydomain::Act::AddBuiltin(0), None);
            assert_eq!(said, crate::mydomain::SAFE_MODE_NO_WRITES);
            safe.stop(&AtomicBool::new(false));
            assert_eq!(files_under(store.dir()), before, "the home's files are as they were (damaged: {damaged})");
        }
        let _ = std::fs::remove_dir_all(store.dir());
    }

    /// (The Private item, P2; the user's 2 b; @design-reviewer's H1 and M1) A home starts Private from its genesis, so
    /// there is no moment it is open: the first read of its access already says Private, with its owner first on the
    /// invited list. A key its `domain.toml` lists is invited too, and the saver writes the list back with the owner on it, so
    /// the list lasts across openings. Switched off, the saver writes that back, and the home opens again not Private,
    /// its list kept.
    #[test]
    fn a_home_is_private_from_its_genesis_and_keeps_its_invited_list_across_openings() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let mut spec = spec(232, free_port());
        spec.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        let friend = MemberKey([0x5a; 32]);
        let mut file = crate::home::Settings { invited: vec![friend], by_name: vec![friend], ..Default::default() };
        std::fs::create_dir_all(store.dir()).unwrap();
        store.save_settings(&file).unwrap();
        let kept = kept();
        let access_now = |r: &Running| r.access.as_ref().and_then(|a| a.read_now().ok());
        let invited =
            |r: &Running| r.ports.as_ref().expect("its ports").shared.wait_newer(0, Duration::ZERO).1.invited();
        let first = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 1).expect("My Domain");
        let me = first.me.expect("the owner");
        assert!(until(LIVENESS, || access_now(&first).is_some()), "its access reads");
        assert_eq!(access_now(&first).map(|a| a.who), Some(Who::Invited), "Private at the first read: no open window");
        assert_eq!(invited(&first), [me, friend], "the owner, then the file's key");
        first.stop(&AtomicBool::new(false));
        file = store.read_settings().expect("domain.toml");
        assert_eq!((file.who, file.invited.clone()), (Who::Invited, vec![me, friend]), "the saver wrote the list back");
        assert_eq!(file.by_name, [friend], "and who is on it by name");
        let second = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 2).expect("My Domain again");
        assert!(until(LIVENESS, || access_now(&second).is_some()), "its access reads");
        assert_eq!(invited(&second), [me, friend], "the list lasts across openings");
        set_who(&second, Who::Anyone);
        let shared = second.ports.as_ref().expect("its ports").shared.clone();
        // The saver's last save reads the newest published snapshot, which follows the change within a frame or so.
        assert!(until(LIVENESS, || shared.wait_newer(0, Duration::ZERO).1.who() == Who::Anyone), "published");
        second.stop(&AtomicBool::new(false));
        let file = store.read_settings().expect("domain.toml");
        assert_eq!((file.who, file.invited.len()), (Who::Anyone, 2), "Private off written back, the list kept");
        let third = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 3).expect("My Domain a third time");
        assert!(until(LIVENESS, || access_now(&third).is_some()), "its access reads");
        assert_eq!(access_now(&third).map(|a| a.who), Some(Who::Anyone), "it opens not Private");
        assert_eq!(invited(&third), [me, friend], "its list kept");
        third.stop(&AtomicBool::new(false));
        let _ = std::fs::remove_dir_all(store.dir());
    }

    /// A home that was at rest opens at rest, through the game's own opening, simulation and saver: its things have their ids,
    /// its piles sleep from the start, and a visit in which nothing happens leaves its file as it was. Red with the piles
    /// left out of the opening, and with the simulation's last state left out. `--check-replay` of a session in it
    /// starts from the same piles: red with them left out of the replay's replica.
    #[test]
    fn a_home_at_rest_opens_at_rest() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let mut spec = spec(200, free_port());
        spec.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        std::fs::create_dir_all(store.dir()).unwrap();
        store.save(&pe_world::preset::home::starter()).unwrap();
        let kept = kept();
        let open = |n| start(&spec, &kept, &Start::Open, &AtomicBool::new(false), n).expect("My Domain");
        // How many of the home's things move by physics, and how many of those sleep.
        let resting = |r: &Running| {
            let shared = &r.ports.as_ref().expect("its ports").shared;
            let mut state = None;
            // Until its thread runs, it says at once that it doesn't answer.
            let answers = until(LIVENESS, || {
                state = shared.state_to_save(LIVENESS);
                state.is_some()
            });
            assert!(answers, "the simulation answers");
            let now = state.expect("just looked at");
            let Some(pe_physics::Keyframe::Grouped(g)) = now.physics.as_deref() else { panic!("by group") };
            let roots = now.world.content_roots(&pe_world::preset::home::scenery_ids());
            let things: Vec<_> = roots.iter().flat_map(|r| now.world.store().subtree(*r)).collect();
            let asleep: Vec<bool> = things.iter().filter_map(|x| g.group_of(*x)).map(|g| g.asleep).collect();
            (asleep.len(), asleep.iter().filter(|a| **a).count())
        };
        let first = open(1);
        assert!(until(LIVENESS, || matches!(resting(&first), (n @ 5.., m) if n == m)), "{:?}", resting(&first));
        first.stop(&AtomicBool::new(false));
        let saved = store.load().unwrap().content;
        assert_eq!(saved.ids.len(), saved.items.len(), "each thing has its id");
        assert!(!saved.piles.is_empty());
        let mut files = Vec::new();
        for n in 2..=3 {
            let again = open(n);
            let (all, asleep) = resting(&again);
            assert!(all >= 5 && all == asleep, "opening {n}: {asleep} of {all} asleep");
            again.stop(&AtomicBool::new(false));
            let now = store.load().unwrap().content;
            assert_eq!((&now.ids, &now.piles), (&saved.ids, &saved.piles), "opening {n}");
            files.push(std::fs::read(store.dir().join("home.bin")).unwrap());
        }
        assert!(files[0] == files[1], "nothing happened, so nothing was written");
        let (piles, cuts, verdict) = crate::sim::tests::replayed_home(saved);
        assert!(piles > 0 && cuts >= 3, "{piles} piles, {cuts} signature frames");
        assert!(matches!(verdict, crate::replay::Verdict::Equal { cuts: n, .. } if n == cuts), "{verdict:?}");
        let _ = std::fs::remove_dir_all(store.dir());
    }

    /// (@design-reviewer) A session of the home takes the home's own network level, not the last one chosen elsewhere,
    /// and so does what stands in for a home that can't be opened (LAN and VPN, for the session). Any other domain has
    /// none of its own. A level chosen in the home is in `domain.toml` at once, not at the next autosave: a crash right
    /// after doesn't open the home to anyone again.
    #[test]
    fn a_home_session_has_its_own_network_level_and_writes_a_change_at_once() {
        use pe_world::components::Reach;
        let _slot = crate::spawn::test_slot::opens_sessions();
        let mut spec = spec(247, free_port());
        spec.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        std::fs::create_dir_all(store.dir()).unwrap();
        store.save_settings(&crate::home::Settings { reach: Reach::Anyone, ..Default::default() }).unwrap();
        let kept = kept();
        let own = |r: &Running| r.access.as_ref().expect("its access").own_reach();
        let home = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 1).expect("My Domain");
        assert!(home.home.is_some(), "it saves");
        assert_eq!(own(&home), Some(Reach::Anyone), "the level its player chose there");
        let access = home.access.clone().expect("its access");
        assert!(until(LIVENESS, || access.read_now().is_ok_and(|a| a.reach == Reach::Anyone)), "its world takes it");
        access.set_reach(Reach::Lan);
        assert!(until(LIVENESS, || own(&home) == Some(Reach::Lan)), "{:?}", access.status());
        let written = || store.read_settings().is_ok_and(|s| s.reach == Reach::Lan);
        assert!(until(crate::home::SAVE_EVERY / 3, written), "in domain.toml without waiting for an autosave");
        home.stop(&AtomicBool::new(false));
        // A home a later version saved: the built-ins stand in for it, at LAN and VPN.
        std::fs::write(store.dir().join(crate::home::CONTENT), crate::home::newer_home()).unwrap();
        let instead = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 2).expect("the built-ins");
        assert_eq!((instead.home_refused, own(&instead)), (Some(HOME_IS_NEWER), Some(Reach::Lan)));
        instead.stop(&AtomicBool::new(false));
        // Safe mode's courtyard too.
        spec.safe = true;
        let safe = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 5).expect("safe mode");
        assert_eq!(own(&safe), Some(Reach::Lan));
        safe.stop(&AtomicBool::new(false));
        spec.safe = false;
        // The built-ins opened by choice, and a plane, are domains like any other.
        let sandbox = start(&spec, &kept, &Start::Builtins, &AtomicBool::new(false), 3).expect("the built-ins");
        assert_eq!(own(&sandbox), None);
        sandbox.stop(&AtomicBool::new(false));
        spec.preset = pe_world::preset::Preset::Plane;
        let plane = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 4).expect("the plane");
        assert_eq!(own(&plane), None);
        plane.stop(&AtomicBool::new(false));
        let _ = std::fs::remove_dir_all(store.dir());
    }

    #[test]
    fn new_session_twice_rebinds_the_same_port_and_leaves_nothing_behind() {
        let _slot = crate::spawn::test_slot::checks_the_slot();
        let port = free_port();
        let (spec, kept) = (spec(31, port), kept());
        let first = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 1).expect("session 1");
        let Role::Opener { invite: first_invite, warning: None, .. } = first.role.clone() else {
            panic!("an opener on its own port: {:?}", first.role)
        };
        let m = Manager::spawn(spec, kept.clone(), first).expect("the manager");
        let ask = m.asker();
        let mut invites = vec![first_invite];
        for n in 2..=3u64 {
            assert!(until(LIVENESS, || kept.slot.newest_current().is_some()), "world {} publishes", n - 1);
            assert!(ask.ask(Want::New));
            assert!(
                until(LIVENESS, || {
                    let v = ask.view();
                    v.step.is_none() && invite_of(&v).is_some_and(|i| !invites.contains(&i))
                }),
                "session {n} opened: {:?}",
                ask.view()
            );
            let v = ask.view();
            assert_eq!(v.failure, None, "nothing failed or was left behind");
            let Some(Role::Opener { invite, warning, .. }) = v.role else { unreachable!() };
            assert_eq!(warning, None, "the same port bound again, no fallback");
            let decoded = Invite::decode(&invite).expect("an invite");
            assert!(decoded.addrs.iter().all(|a| a.port() == port), "{:?}", decoded.addrs);
            invites.push(invite);
            assert_eq!(kept.slot.world(), n, "world {n} in the same slot");
            assert!(until(LIVENESS, || kept.slot.newest_current().is_some()), "world {n} publishes");
        }
        m.quit();
        assert!(crate::spawn::installed().is_none(), "no spawner once the run ended");
        assert!(crate::index::installed().is_none(), "no Index reader once the run ended");
        assert!(crate::archive::installed().is_none(), "no Archive worker once the run ended");
        // The port is free again: every session's network thread ended.
        assert!(std::net::UdpSocket::bind(SocketAddr::from(([127, 0, 0, 1], port))).is_ok());
    }

    /// Joining a running opener through the manager (design d3, test 3): B leaves its own session, joins A's at a cut
    /// on the invite alone, and imports A's world; a join that then fails isn't what happens here.
    #[test]
    fn a_manager_joins_a_running_opener_on_its_invite() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (spec_a, kept_a) = (spec(141, free_port()), kept());
        let a = start(&spec_a, &kept_a, &Start::Open, &AtomicBool::new(false), 1).expect("A's session");
        let invite = Invite::decode(a.invite().expect("A's invite")).unwrap();
        let invite_key = invite.key;
        let (spec_b, kept_b) = (spec(142, free_port()), kept());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        assert!(ask.ask(Want::Join(invite)));
        // Until the join ends either way: B in A's session, or a failure (B's own session is the fallback's role too).
        assert!(
            until(Duration::from_secs(60), || {
                let v = ask.view();
                v.step.is_none() && (matches!(v.role, Some(Role::Joiner { .. })) || v.failure.is_some())
            }),
            "B's join ended: {:?}",
            ask.view()
        );
        let v = ask.view();
        assert_eq!(
            (v.role, v.failure),
            (Some(Role::Joiner { opener: MemberKey(invite_key) }), None),
            "B joined A's session"
        );
        assert_eq!(kept_b.slot.world(), 2, "A's world is B's world 2");
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// Join by address (M2, `crate::address`), two managers in one process over loopback: A's plane starts at LAN and
    /// VPN (the user's 2a) and A's admin closes it; while it is Closed nothing answers at its address, and B stays in
    /// its own session, told so. Once A's admin edit opens it to the LAN again (loopback is LAN-class), the status card
    /// answers and B joins A's session by the address alone.
    #[test]
    fn a_manager_joins_a_visible_opener_by_its_address_alone() {
        use pe_world::components::Visibility;
        let port_a = free_port();
        let (mut spec_a, kept_a) = (spec(61, port_a), kept());
        spec_a.preset = pe_world::preset::Preset::Plane;
        let a = start(&spec_a, &kept_a, &Start::Open, &AtomicBool::new(false), 1).expect("A's session");
        let a_key = a.me.expect("A's member");
        let at_a = SocketAddr::from(([127, 0, 0, 1], port_a));
        let access = a.access.as_ref().expect("A's access handle");
        assert!(
            until(Duration::from_secs(60), || access.now().is_ok_and(|v| v == Visibility::Lan)),
            "a new plane starts at LAN and VPN"
        );
        access.set(Visibility::Closed);
        assert!(
            until(Duration::from_secs(60), || {
                if access.status().joinable.is_some_and(|s| s.contains("refused")) {
                    access.set(Visibility::Closed);
                }
                // Three unanswered queries in a row: one can time out while the card is still up (a flake, 11-30).
                access.now().is_ok_and(|v| v == Visibility::Closed)
                    && (0..3).all(|_| crate::address::query(at_a, Duration::from_millis(300)).is_err())
            }),
            "A's admin closes it: {:?}",
            access.status()
        );
        let (spec_b, kept_b) = (spec(62, free_port()), kept());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        assert!(crate::address::query(at_a, Duration::from_millis(500)).is_err(), "Closed answers nothing");
        assert!(ask.ask(Want::JoinAddress(at_a.into(), None)));
        assert!(until(LIVENESS, || ask.view().failure.is_some()), "{:?}", ask.view());
        let v = ask.view();
        assert!(v.failure.as_deref().is_some_and(|f| f.starts_with("No domain you can join")), "{:?}", v.failure);
        assert!(matches!(v.role, Some(Role::Opener { .. })), "B is still in its own session");
        assert_eq!(kept_b.slot.world(), 1, "no swap");
        ask.dismiss();

        // A's admin opens it to the LAN. Under load pe-api may answer "still catching up" for longer than the change's
        // own retries; a player would press again, and so does the test.
        let access = a.access.as_ref().expect("A's access handle");
        access.set(Visibility::Lan);
        assert!(
            until(Duration::from_secs(60), || {
                if access.status().joinable.is_some_and(|s| s.contains("refused")) {
                    access.set(Visibility::Lan);
                }
                crate::address::query(at_a, Duration::from_millis(300)).is_ok()
            }),
            "A's card answers once its world is open to the LAN: {:?}",
            access.status()
        );
        let found = crate::address::query(at_a, Duration::from_secs(1)).expect("A's card");
        assert_eq!((found.card.key, found.card.players, found.card.not_joinable.clone()), (a_key.0, 1, None));
        assert!(ask.ask(Want::JoinAddress(at_a.into(), Some(a_key))));
        assert!(
            until(Duration::from_secs(60), || {
                let v = ask.view();
                v.step.is_none() && (matches!(v.role, Some(Role::Joiner { .. })) || v.failure.is_some())
            }),
            "B's join ended: {:?}",
            ask.view()
        );
        let v = ask.view();
        assert_eq!((v.role, v.failure), (Some(Role::Joiner { opener: a_key }), None), "B joined A by its address");
        assert_eq!(kept_b.slot.world(), 2, "A's world is B's world 2");
        // Two players now, and the card still takes joins (n >= 3; full only at MAX_PLAYERS, B5).
        assert!(until(LIVENESS, || {
            crate::address::query(at_a, Duration::from_millis(300))
                .is_ok_and(|f| f.card.players == 2 && f.card.not_joinable.is_none())
        }));
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// Sets who may join A's domain through its access handle (one admin edit), pressing again while it is refused
    /// under load, and waits until A's world says so.
    fn set_who(a: &Running, who: Who) {
        let access = a.access.as_ref().expect("A's access handle");
        access.set_who(who);
        assert!(
            until(Duration::from_secs(60), || {
                if access.status().who.is_some_and(|s| s.contains("refused")) {
                    access.set_who(who);
                }
                access.read_now().is_ok_and(|n| n.who == who)
            }),
            "A's domain is for {who:?}: {:?}",
            access.status()
        );
    }

    /// B's manager joins `at` by its address; the join's end: B's role and failure.
    fn join_by_address(ask: &Asker, at: SocketAddr, key: MemberKey) -> (Option<Role>, Option<String>) {
        assert!(ask.ask(Want::JoinAddress(at.into(), Some(key))));
        assert!(
            until(Duration::from_secs(60), || {
                let v = ask.view();
                v.step.is_none() && (matches!(v.role, Some(Role::Joiner { .. })) || v.failure.is_some())
            }),
            "B's join ended: {:?}",
            ask.view()
        );
        let v = ask.view();
        (v.role, v.failure)
    }

    /// (The Private item) A Private domain, though joinable at LAN and VPN, shows a key that isn't invited nothing: its
    /// card answers no status query and the machine-wide ask has nothing for that key, so the join fails without saying
    /// why. The first-friend path: its admin switches Private off, B joins, and Private on again puts B on the invited
    /// list (pe-world seeds the frame's members). B quits (a leave keeps the invite) and joins again while A stays
    /// Private: B's machine gets the card by the ask, and is admitted. (The admission's own refusal, "you can't join
    /// this domain now", has its rows in join.rs.) B's machine asks with the process's browsing identity, so B takes
    /// that seed (the session rows run one at a time).
    #[test]
    fn a_private_domain_refuses_an_uninvited_join_and_a_friend_let_in_once_comes_back() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        crate::browsing::install([95; 32]);
        let (a, a_key, at_a) = visible_opener(230, free_port());
        let listed = |on: bool| {
            assert!(
                paced(LIVENESS, || crate::address::query(at_a, WAIT_CARD).is_ok() == on),
                "A's card answers a status query: {}",
                !on
            )
        };
        set_who(&a, Who::Invited);
        listed(false);
        let b_session = |seed| {
            let (spec_b, kept_b) = (spec(seed, free_port()), kept());
            let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
            Manager::spawn(spec_b, kept_b, b).expect("B's manager")
        };
        let m = b_session(95);
        let ask = m.asker();
        let (role, failure) = join_by_address(&ask, at_a, a_key);
        assert!(matches!(role, Some(Role::Opener { .. })), "B is still in its own: {role:?}");
        let failure = failure.expect("refused");
        assert!(!failure.to_lowercase().contains("private"), "the refusal doesn't say why: {failure}");
        ask.dismiss();
        let cell = pe_seams::SetMatrix::Cell { row: pe_seams::Row::Stranger, role: pe_seams::GUEST_ROLE };
        change_rules(&a, cell);
        // The first friend: Private off, B joins, Private on again.
        set_who(&a, Who::Anyone);
        listed(true);
        assert_eq!(join_by_address(&ask, at_a, a_key), (Some(Role::Joiner { opener: a_key }), None), "B joins");
        set_who(&a, Who::Invited);
        m.quit();
        // B has left: A's card answers only by the ask now, so read it from A's own presence, as B's key asks.
        let b_key = MemberKey(pe_net_crypto::identity::Identity::from_seed(&[95; 32]).public());
        let players = || {
            let cards = a.presence.here_for(b_key, at_a);
            cards.first().and_then(|c| pe_net_crypto::status::StatusCard::verify(c).ok()).map(|c| c.players)
        };
        assert!(until(LIVENESS, || players() == Some(1)), "B left: {:?}", players());
        listed(false);
        // B again, the same key: invited, so B's machine gets the card by the ask and is admitted while A is Private.
        let m = b_session(95);
        let ask = m.asker();
        assert_eq!(join_by_address(&ask, at_a, a_key), (Some(Role::Joiner { opener: a_key }), None), "B is back");
        // On the list since B was there, not by an admin's invite: still nobody's friend.
        assert!(until(LIVENESS, || role_at(&a, b_key).is_some()));
        assert_eq!(role_at(&a, b_key), Some(pe_seams::GUEST_ROLE), "the role strangers get");
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (Friends) A's domain is for friends. B, who has added A, is refused, and learns nothing of the domain: only A's
    /// own adding counts. Once A adds B, B's machine gets the card by the ask and joins.
    #[test]
    fn a_domain_for_friends_takes_whom_its_player_added_and_nobody_for_adding_them() {
        use crate::friends;
        let _slot = crate::spawn::test_slot::opens_sessions();
        crate::browsing::install([95; 32]);
        let (a, a_key, at_a) = visible_opener(230, free_port());
        let b_key = MemberKey(pe_net_crypto::identity::Identity::from_seed(&[95; 32]).public());
        let dir = std::env::temp_dir().join(format!("pe-friends-join-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = |me: MemberKey, name: &str| {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            let s = Arc::new(Mutex::new(friends::Store::load(&dir.join(name), Some(me))));
            friends::OF.lock().unwrap().insert(me, s.clone());
            s
        };
        let (of_a, of_b) = (store(a_key, "a"), store(b_key, "b"));
        friends::add(&of_b, a_key, None).expect("B adds A");
        for (to, note) in friends::notes_for(b_key, [a_key]) {
            friends::told(to, b_key, &note);
        }
        assert!(of_a.lock().unwrap().friends().is_added_by(&b_key), "and A's game knows it");
        set_who(&a, Who::Friends);
        let quiet = paced(LIVENESS, || crate::address::query(at_a, WAIT_CARD).is_err());
        assert!(quiet, "a status query gets no card");
        let (spec_b, kept_b) = (spec(95, free_port()), kept());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b, b).expect("B's manager");
        let ask = m.asker();
        let (role, failure) = join_by_address(&ask, at_a, a_key);
        assert!(matches!(role, Some(Role::Opener { .. })) && failure.is_some(), "refused: {role:?} {failure:?}");
        assert!(a.presence.here_for(b_key, at_a).is_empty(), "A's machine tells B of nothing here");
        ask.dismiss();
        friends::add(&of_a, b_key, None).expect("A adds B");
        assert!(until(LIVENESS, || !a.presence.here_for(b_key, at_a).is_empty()), "now it does");
        assert_eq!(join_by_address(&ask, at_a, a_key), (Some(Role::Joiner { opener: a_key }), None), "B joins");
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
        for k in [a_key, b_key] {
            friends::OF.lock().unwrap().remove(&k);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// (Friends; @design-reviewer) A opens a domain for friends and B, whom A has added, joins. B hasn't added A. A leaves,
    /// and gets back into the domain through B: choosing friends put A on its invited list. Red without that: B's machine,
    /// which goes by B's own friends list, tells A of nothing there.
    #[test]
    fn who_opened_a_domain_for_friends_gets_back_into_it_through_a_friend_who_hasn_t_added_them() {
        use crate::friends;
        let _slot = crate::spawn::test_slot::opens_sessions();
        crate::browsing::install([95; 32]);
        let (a, a_key, _) = visible_opener(95, free_port());
        let b_key = MemberKey(pe_net_crypto::identity::Identity::from_seed(&[230; 32]).public());
        let dir = std::env::temp_dir().join(format!("pe-friends-back-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let of_a = Arc::new(Mutex::new(friends::Store::load(&dir, Some(a_key))));
        friends::OF.lock().unwrap().insert(a_key, of_a.clone());
        friends::add(&of_a, b_key, None).expect("A adds B");
        set_who(&a, Who::Friends);
        let invite = Invite::decode(a.invite().expect("A's invite")).unwrap();
        let port = free_port();
        let b = start(&spec(230, port), &kept(), &Start::Join(invite), &AtomicBool::new(false), 1).expect("B joins");
        assert_eq!(b.me, Some(b_key));
        let _ = a.stop(&AtomicBool::new(false));
        let at_b = SocketAddr::from(([127, 0, 0, 1], port));
        assert!(
            until(LIVENESS, || !b.presence.here_for(a_key, at_b).is_empty()),
            "B's machine tells A of nothing here"
        );
        let (spec_a, kept_a) = (spec(95, free_port()), kept());
        let own = start(&spec_a, &kept_a, &Start::Open, &AtomicBool::new(false), 1).expect("A's own session");
        let m = Manager::spawn(spec_a, kept_a, own).expect("A's manager");
        assert_eq!(join_by_address(&m.asker(), at_b, b_key), (Some(Role::Joiner { opener: b_key }), None), "A is back");
        m.quit();
        let _ = b.stop(&AtomicBool::new(false));
        friends::OF.lock().unwrap().remove(&a_key);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A plane opened at `port` whose card answers on the LAN (a new plane starts at LAN and VPN): the session, its
    /// member, and its address.
    fn visible_opener(seed: u8, port: u16) -> (Running, MemberKey, SocketAddr) {
        use pe_world::components::Visibility;
        let mut spec_a = spec(seed, port);
        spec_a.preset = pe_world::preset::Preset::Plane;
        let a = start(&spec_a, &kept(), &Start::Open, &AtomicBool::new(false), 1).expect("the opener's session");
        let key = a.me.expect("the opener's member");
        let at = SocketAddr::from(([127, 0, 0, 1], port));
        let access = a.access.as_ref().expect("the opener's access handle");
        assert!(
            until(Duration::from_secs(60), || {
                if access.status().joinable.is_some_and(|s| s.contains("refused")) {
                    access.set(Visibility::Lan);
                }
                access.now().is_ok_and(|v| v == Visibility::Lan)
                    && crate::address::query(at, Duration::from_millis(300)).is_ok()
            }),
            "the opener's card answers on the LAN: {:?}",
            access.status()
        );
        (a, key, at)
    }

    /// The role of `key` in the agreed table as `r`'s machine has it.
    fn role_at(r: &Running, key: MemberKey) -> Option<pe_seams::RoleId> {
        let table = r.ports.as_ref().expect("its ports").gov.table()?;
        table.members().get(&key).map(|m| m.held.role)
    }

    /// An admin's change of the matrix or the roles, as the menu presses it, once it counts.
    fn change_rules(admin: &Running, change: pe_seams::SetMatrix) {
        use crate::gov_desk::{Answer, Change};
        let desk = admin.ports.as_ref().expect("its ports").gov.clone();
        let n = desk.press(Change::Rules(change.clone()));
        let mut answer = None;
        assert!(
            until(LIVENESS, || {
                answer = desk.answer(n);
                answer.is_some()
            }),
            "{change:?}: no answer"
        );
        // Some of it may be so from the start.
        let so = [Answer::Took(pe_seams::Verdict::Rules), Answer::Nothing(pe_seams::Why::NoChange)];
        assert!(answer.as_ref().is_some_and(|a| so.contains(a)), "{change:?}: {answer:?}");
    }

    /// (Guest rights) What a domain starts with (the user, 2026-12-23), nobody having changed anything: with A's invitation B
    /// comes into A's home as a guest, and as an admin into any other domain, where a stranger is a guest. Both machines say
    /// so. Red with everybody an admin, and with the home like any other domain.
    #[test]
    fn whoever_comes_in_has_the_role_the_domain_starts_with() {
        use pe_seams::{ADMIN_ROLE, GUEST_ROLE};
        let _slot = crate::spawn::test_slot::opens_sessions();
        let mut spec_a = spec(248, free_port());
        spec_a.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec_a.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        std::fs::create_dir_all(store.dir()).unwrap();
        store.save_settings(&crate::home::Settings { who: Who::Anyone, ..Default::default() }).unwrap();
        let home = start(&spec_a, &kept(), &Start::Open, &AtomicBool::new(false), 1).expect("A's home");
        let access = home.access.as_ref().expect("its access");
        let lan = pe_world::components::Visibility::Lan;
        let open = || {
            if access.status().joinable.is_some_and(|s| s.contains("refused")) {
                access.set(lan);
            }
            access.now().is_ok_and(|v| v == lan)
        };
        assert!(until(LIVENESS, open), "{:?}", access.status());
        let (plane, plane_key, at_plane) = visible_opener(249, free_port());
        for (a, role) in [(home, GUEST_ROLE), (plane, ADMIN_ROLE)] {
            let invite = Invite::decode(a.invite().expect("A's invite")).unwrap();
            let b =
                start(&spec(244, free_port()), &kept(), &Start::Join(invite), &AtomicBool::new(false), 1).expect("B");
            let b_key = b.me.expect("B's key");
            let has = |r: &Running| until(LIVENESS, || role_at(r, b_key) == Some(role));
            assert!(has(&a) && has(&b), "invited: {:?} at A's, {:?} at B's", role_at(&a, b_key), role_at(&b, b_key));
            if role == ADMIN_ROLE {
                let (spec_c, kept_c) = (spec(245, free_port()), kept());
                let c = start(&spec_c, &kept_c, &Start::Open, &AtomicBool::new(false), 1).expect("C's own session");
                let c_key = c.me.expect("C's key");
                let m = Manager::spawn(spec_c, kept_c, c).expect("C's manager");
                let came = join_by_address(&m.asker(), at_plane, plane_key);
                assert_eq!(came, (Some(Role::Joiner { opener: plane_key }), None), "a stranger comes in");
                assert!(until(LIVENESS, || role_at(&a, c_key) == Some(GUEST_ROLE)), "{:?}", role_at(&a, c_key));
                m.quit();
            }
            for r in [b, a] {
                let _ = r.stop(&AtomicBool::new(false));
            }
        }
        let _ = std::fs::remove_dir_all(store.dir());
    }

    /// (Guest rights; agreement.md 8, `Return`) A, the only admin, crashes with B, a guest, there. A's new game dials B,
    /// signs that it wants to come back, and is the admin it was; B is still a guest, and nobody's forger. Red where B needs
    /// a right of its own for it: A is refused, and the domain has no admin any more.
    #[test]
    fn the_only_admin_comes_back_through_a_guest_after_a_crash() {
        use pe_seams::{ADMIN_ROLE, GUEST_ROLE, Row, SetMatrix};
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (mut a, a_key, _) = visible_opener(224, free_port());
        for row in Row::ALL {
            change_rules(&a, SetMatrix::Cell { row, role: GUEST_ROLE });
        }
        // However loaded this PC is: that it closes without them is another test's.
        change_rules(&a, SetMatrix::StaysOpen { secs: 600 });
        let port = free_port();
        let invite = Invite::decode(a.invite().expect("A's invite")).unwrap();
        let b = start(&spec(225, port), &kept(), &Start::Join(invite), &AtomicBool::new(false), 1).expect("B joins");
        let b_key = b.me.expect("B's key");
        let at_b = SocketAddr::from(([127, 0, 0, 1], port));
        assert!(until(LIVENESS, || crate::address::query(at_b, WAIT_CARD).is_ok()), "B's machine answers");
        assert!(until(LIVENESS, || role_at(&b, a_key) == Some(ADMIN_ROLE) && role_at(&b, b_key) == Some(GUEST_ROLE)));
        let since = || {
            let table = b.ports.as_ref().expect("its ports").gov.table()?;
            table.members().get(&a_key).map(|m| m.since)
        };
        let before = since();
        // It ends without a word, as a crash does.
        a.networked = false;
        let _ = a.stop(&AtomicBool::new(false));
        let (spec_a, kept_a) = (spec(224, free_port()), kept());
        let own = start(&spec_a, &kept_a, &Start::Open, &AtomicBool::new(false), 1).expect("A's new game");
        let m = Manager::spawn(spec_a, kept_a, own).expect("A's manager");
        assert_eq!(join_by_address(&m.asker(), at_b, b_key), (Some(Role::Joiner { opener: b_key }), None), "A is back");
        assert!(until(LIVENESS, || since() > before), "a new membership");
        assert_eq!((role_at(&b, a_key), role_at(&b, b_key)), (Some(ADMIN_ROLE), Some(GUEST_ROLE)));
        m.quit();
        let _ = b.stop(&AtomicBool::new(false));
    }

    /// (Guest rights) B, a guest, asks A for a right over the link between them; A's game shows it, A says no, and B's game
    /// hears so. What A then gives all the same, B has.
    #[test]
    fn a_guest_asks_an_admin_and_hears_the_answer() {
        use crate::asking::Mine;
        use crate::gov_desk::GovDesk;
        use pe_seams::{GUEST_ROLE, ROLE_ADMIT, Row, SetMatrix};
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, _, _) = visible_opener(173, free_port());
        for row in Row::ALL {
            change_rules(&a, SetMatrix::Cell { row, role: GUEST_ROLE });
        }
        let invite = Invite::decode(a.invite().expect("A's invite")).unwrap();
        let b =
            start(&spec(174, free_port()), &kept(), &Start::Join(invite), &AtomicBool::new(false), 1).expect("B joins");
        let b_key = b.me.expect("B's key");
        assert!(until(LIVENESS, || role_at(&b, b_key) == Some(GUEST_ROLE) && role_at(&a, b_key) == Some(GUEST_ROLE)));
        let desk = |r: &Running| -> Arc<GovDesk> { r.ports.as_ref().expect("its ports").gov.clone() };
        let (at_a, at_b) = (desk(&a), desk(&b));
        let asks = || at_a.table().map(|t| at_a.asking().asks(&t)).unwrap_or_default();
        let mine = || at_b.table().map(|t| at_b.asking().mine(&t, &b_key));
        at_b.asking().ask(ROLE_ADMIT);
        assert_eq!(mine(), Some(Mine::Asked(ROLE_ADMIT)));
        assert!(until(LIVENESS, || asks() == [(b_key, ROLE_ADMIT)]), "A's game shows it");
        at_a.asking().refuse(b_key);
        assert!(until(LIVENESS, || mine() == Some(Mine::Refused)), "B's game heard the no");
        assert!(asks().is_empty());
        let give = crate::roles_page::allow(&at_a.table().expect("a table"), b_key, ROLE_ADMIT).expect("B is here");
        at_a.press(give);
        let has = || at_b.table().is_some_and(|t| t.rights(&b_key).is_some_and(|r| r & ROLE_ADMIT != 0));
        assert!(until(LIVENESS, has), "A's change reached B");
        for r in [b, a] {
            let _ = r.stop(&AtomicBool::new(false));
        }
    }

    /// (Guest rights) In A's domain only a confidant of an admin comes in as one. B comes with A's invitation and is a
    /// guest; guests may let in their friends. C dials B: refused, until B has added C; then C is a
    /// guest for A too, whose game never let anybody in. Then A makes B a confidant, and B is an admin on both machines.
    #[test]
    fn who_comes_in_gets_the_role_of_whom_they_know_and_a_guest_lets_in_their_friends() {
        use crate::friends;
        use pe_seams::{ADMIN_ROLE, GUEST_RIGHTS, GUEST_ROLE, ROLE_ADMIT, Row, SetMatrix};
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, _) = visible_opener(221, free_port());
        for row in [Row::FriendOfAdmin, Row::FriendOfPlayer, Row::Stranger] {
            change_rules(&a, SetMatrix::Cell { row, role: GUEST_ROLE });
        }
        change_rules(&a, SetMatrix::Rights { role: GUEST_ROLE, rights: GUEST_RIGHTS | ROLE_ADMIT });
        let dir = std::env::temp_dir().join(format!("pe-roles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = |me: MemberKey, name: &str| {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            let s = Arc::new(Mutex::new(friends::Store::load(&dir.join(name), Some(me))));
            friends::OF.lock().unwrap().insert(me, s.clone());
            s
        };
        let port = free_port();
        let invite = Invite::decode(a.invite().expect("A's invite")).unwrap();
        let b = start(&spec(222, port), &kept(), &Start::Join(invite), &AtomicBool::new(false), 1).expect("B joins");
        let b_key = b.me.expect("B's key");
        let c_key = MemberKey(pe_net_crypto::identity::Identity::from_seed(&[223; 32]).public());
        let (of_a, of_b) = (store(a_key, "a"), store(b_key, "b"));
        let has = |key, role| until(LIVENESS, || [&a, &b].iter().all(|r| role_at(r, key) == Some(role)));
        assert!(has(b_key, GUEST_ROLE), "B, with A's invitation");
        let at_b = SocketAddr::from(([127, 0, 0, 1], port));
        assert!(until(LIVENESS, || crate::address::query(at_b, WAIT_CARD).is_ok()), "B's machine answers");
        let (spec_c, kept_c) = (spec(223, free_port()), kept());
        let c = start(&spec_c, &kept_c, &Start::Open, &AtomicBool::new(false), 1).expect("C's own session");
        let m = Manager::spawn(spec_c, kept_c, c).expect("C's manager");
        let ask = m.asker();
        let (_, failure) = join_by_address(&ask, at_b, b_key);
        assert!(failure.as_ref().is_some_and(|f| f.contains(crate::join::NOT_ADMIN)), "a stranger to B: {failure:?}");
        ask.dismiss();
        friends::add(&of_b, c_key, None).expect("B adds C");
        assert_eq!(join_by_address(&ask, at_b, b_key), (Some(Role::Joiner { opener: b_key }), None), "B's friend");
        assert!(has(c_key, GUEST_ROLE), "C, let in by a guest");
        friends::add(&of_a, b_key, None).expect("A adds B");
        friends::confide(&of_a, b_key, true).expect("and confides in them");
        assert!(has(b_key, ADMIN_ROLE), "a confidant of A's");
        m.quit();
        for r in [b, a] {
            let _ = r.stop(&AtomicBool::new(false));
        }
        for k in [a_key, b_key] {
            friends::OF.lock().unwrap().remove(&k);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// (Friends) Two machines in one domain, each with its own list: B adds A, and A's game is told so, over the link
    /// between them; B isn't told it was added, since it wasn't. B takes it back, and A's game is told that too. Then A
    /// adds B while B is away, and B's game is told once B is back. Red with the hook telling nobody; the last part also
    /// with a link that comes up telling nobody.
    #[test]
    fn a_player_s_game_is_told_when_someone_in_the_domain_adds_them_and_takes_it_back() {
        use crate::friends;
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, _) = visible_opener(219, free_port());
        let invite = Invite::decode(a.invite().expect("A's invite")).unwrap();
        let spec_b = spec(220, free_port());
        let join = |i: Invite| start(&spec_b, &kept(), &Start::Join(i), &AtomicBool::new(false), 1);
        let b = join(invite).expect("B");
        let b_key = b.me.expect("B's key");
        let dir = std::env::temp_dir().join(format!("pe-friends-told-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = |me: MemberKey, name: &str| {
            let s = Arc::new(Mutex::new(friends::Store::load(&dir.join(name), Some(me))));
            friends::OF.lock().unwrap().insert(me, s.clone());
            s
        };
        let (of_a, of_b) = (store(a_key, "a"), store(b_key, "b"));
        let added_by = |s: &Mutex<friends::Store>, who: &MemberKey| s.lock().unwrap().friends().is_added_by(who);
        friends::add(&of_b, a_key, None).expect("B adds A");
        assert!(until(LIVENESS, || added_by(&of_a, &b_key)), "A's game was told that B added A");
        assert!(!added_by(&of_b, &a_key), "A hasn't added B");
        friends::remove(&of_b, a_key).expect("B takes it back");
        assert!(until(LIVENESS, || !added_by(&of_a, &b_key)), "and that B took it back");
        let _ = b.stop(&AtomicBool::new(false));
        friends::add(&of_a, b_key, None).expect("A adds B, who is away");
        // Past the round in which A's game tells those present, so only B's new link can tell B.
        std::thread::sleep(Duration::from_secs(1));
        assert!(!added_by(&of_b, &a_key), "nobody could tell B's game");
        // Refused until B's leave is final at A, which then has a fresh invite.
        let mut back = None;
        let returned = until(Duration::from_secs(60), || {
            back = a.current_invite().and_then(|i| join(i).ok());
            back.is_some()
        });
        assert!(returned, "B is back");
        assert!(until(LIVENESS, || added_by(&of_b, &a_key)), "B's game was told that A added B");
        let _ = back.expect("B is back").stop(&AtomicBool::new(false));
        let _ = a.stop(&AtomicBool::new(false));
        for k in [a_key, b_key] {
            friends::OF.lock().unwrap().remove(&k);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// How long a test's single status query waits.
    const WAIT_CARD: Duration = Duration::from_millis(300);

    /// How many players `at`'s card counts now, if it answers within `ASK_CARD`. One query is one datagram each way,
    /// and on a loaded machine one is sometimes lost or late (seen on Windows CI and under a full test run), so it asks
    /// again until it hears or `ASK_CARD` runs out.
    fn players_at(at: SocketAddr) -> Option<u16> {
        let end = std::time::Instant::now() + ASK_CARD;
        loop {
            if let Ok(f) = crate::address::query(at, WAIT_CARD) {
                return Some(f.card.players);
            }
            if std::time::Instant::now() >= end {
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// How long [`players_at`] keeps asking a card that hasn't answered.
    const ASK_CARD: Duration = Duration::from_secs(5);

    /// (Q6 slice 3a) A stranger's own pe-net endpoint browses a session on its socket: nothing while the domain isn't
    /// browsable (the handshake fails on ALPN); once it is, the list is the domain's roots and a free root's copy
    /// decodes, noted in this machine's served-copy log; turned off again, the open browse closes and a new one fails.
    #[test]
    fn a_browsable_session_answers_a_stranger_s_list_and_copy_only_while_browsable() {
        use pe_net::browse::{Ask, Body, Request};
        use pe_net::core::{BrowseEvent, Config, Core, Lifecycle};
        use pe_net::thread::{Command, HostClock, NetControl, NetHandle};
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(221, free_port());
        let line = a.line.expect("A's line").0.0;
        let access = a.access.clone().expect("A's access handle");
        // The stranger: a pe-net endpoint of its own, no session.
        // (One endpoint) A's session's tag, from its card: the browse names it.
        let tag_a = crate::address::query(at_a, WAIT_CARD).expect("A's card").card.tag;
        let t0 = std::time::Instant::now();
        let clock: HostClock =
            Arc::new(move || pe_seams::HostTime(i64::try_from(t0.elapsed().as_nanos()).unwrap_or(i64::MAX)));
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
        let id = pe_net_crypto::identity::Identity::from_seed(&[222; 32]);
        let me = MemberKey(id.public());
        let core = Core::new(Config::new(hello, false), id, [222; 32]).expect("the stranger's core");
        let sock = std::net::UdpSocket::bind("127.0.0.1:0").expect("a socket");
        let mut h = NetHandle::spawn(core, sock, clock, 4096).expect("the stranger's net thread");
        let mut ctl = h.control().expect("control").expect("its control end");
        let next = |ctl: &mut NetControl, conn: u64, wait: Duration| {
            let end = std::time::Instant::now() + wait;
            while std::time::Instant::now() < end {
                while let Some(l) = ctl.poll_lifecycle() {
                    match l {
                        Lifecycle::Browse(e @ (BrowseEvent::Open { conn: c } | BrowseEvent::Reply { conn: c, .. }))
                        | Lifecycle::Browse(e @ BrowseEvent::Closed { conn: c, .. })
                            if c == conn =>
                        {
                            return Some(e);
                        }
                        _ => {}
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            None
        };
        let dial = |ctl: &mut NetControl, conn: u64| {
            assert!(ctl.command(Command::DialBrowse { conn, addr: at_a, pin: a_key, tag: Some(tag_a) }));
            next(ctl, conn, Duration::from_secs(10))
        };
        let ask = |ask| Request { build: crate::net::build_id().to_vec(), line, id: 1, ask };
        // Not browsable (the default): the handshake fails.
        assert!(matches!(dial(&mut ctl, 1), Some(BrowseEvent::Closed { .. })), "not browsable: no browse");
        // Browsable: once A's hook offers it (once a second), a browse opens.
        access.set_browsable(true);
        let mut conn = 2;
        let opened = until(LIVENESS, || {
            conn += 1;
            matches!(dial(&mut ctl, conn), Some(BrowseEvent::Open { .. }))
        });
        assert!(opened, "a browse opens once browsable: {:?}", access.status());
        assert!(ctl.command(Command::BrowseAsk { conn, request: ask(Ask::List) }));
        let Some(BrowseEvent::Reply { reply, .. }) = next(&mut ctl, conn, Duration::from_secs(20)) else {
            panic!("no list")
        };
        let Body::List { roots, .. } = reply.body else { panic!("{reply:?}") };
        let free = roots.iter().find(|e| !e.protected && e.placeable).expect("a root anyone may copy");
        let request = Request { id: 2, ..ask(Ask::Object(free.id)) };
        assert!(ctl.command(Command::BrowseAsk { conn, request }));
        let Some(BrowseEvent::Reply { reply, .. }) = next(&mut ctl, conn, Duration::from_secs(20)) else {
            panic!("no copy")
        };
        let Body::Object(bytes) = reply.body else { panic!("{reply:?}") };
        let piece = pe_world::content::Content::decode(&bytes).expect("the copy decodes");
        assert_eq!(piece.tops().count(), 1);
        assert!(crate::serve::log().lines().iter().any(|s| s.key == me), "the copy is in the served-copy log");
        // Off again: the open browse closes, and a new one fails.
        access.set_browsable(false);
        assert!(
            matches!(next(&mut ctl, conn, Duration::from_secs(20)), Some(BrowseEvent::Closed { .. })),
            "the open browse closes"
        );
        assert!(matches!(dial(&mut ctl, conn + 1), Some(BrowseEvent::Closed { .. })));
        drop(ctl);
        let _ = h.stop();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (Q6 slice 3b; @engine-architect's row) Another machine browses A's domain by its address without joining it: the
    /// card is asked first (not browsable: the browse ends at once, saying so), then the list, then a copy of a
    /// placeable root, which inserts into another world through the take-out's own change. Stopped, browsing leaves no
    /// endpoint running.
    #[test]
    fn a_browse_lists_a_domain_and_its_copy_inserts_elsewhere() {
        use crate::browsing::{Browsing, State};
        use pe_seams::test_util::{EntryBuilder, TestKeys};
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(223, free_port());
        let access = a.access.clone().expect("A's access handle");
        let b = Browsing::new([224; 32]);
        let state = |id| b.tabs().into_iter().find(|t| t.id == id).map(|t| t.state);
        // Not browsable (the default): its card says so, and the browse ends.
        let id = b.open(crate::address::Target::At(at_a), Some(a_key), "A".into());
        assert!(until(LIVENESS, || matches!(state(id), Some(State::Ended(_)))), "{:?}", state(id));
        b.close(id);
        access.set_browsable(true);
        // Browsable: once A's card says so, the list comes.
        let mut id = 0;
        let listed = until(LIVENESS, || {
            if id == 0 || matches!(state(id), Some(State::Ended(_))) {
                b.close(id);
                id = b.open(crate::address::Target::At(at_a), Some(a_key), "A".into());
            }
            matches!(state(id), Some(State::Listed(_)))
        });
        assert!(listed, "listed: {:?}", state(id));
        let Some(State::Listed(roots)) = state(id) else { unreachable!() };
        // A named root, not the list's first: the list follows the world's object ids, which differ each run, and the
        // `World settings` root's `Limits` row has no component in the bare world below (hosted run 49964302517).
        let plane = pe_world::preset::plane_names::ROOT;
        let free = roots.iter().find(|e| e.name == plane).expect("the plane's root is listed").clone();
        assert!(!free.protected && free.placeable, "anyone may copy the plane's root: {free:?}");
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(b.take_out(id, free.id, free.name.clone(), Box::new(move |r| drop(tx.send(r)))));
        let (name, piece) = rx.recv_timeout(LIVENESS).expect("an answer").expect("a copy");
        assert_eq!(name, free.name);
        assert_eq!(piece.tops().count(), 1);
        // It inserts elsewhere, through the take-out's own change.
        let keys = TestKeys::new(1, 1);
        let user = keys.key(0);
        let mut world = pe_world::World::new(1, pe_world::BlobStore::default());
        world.set_member(user, pe_world::perm::ADMIN | pe_world::perm::EDITOR);
        let snap = world.snapshot(pe_seams::Frame(0));
        let take = crate::mydomain::take_out_tx(&piece, 0, &snap, None, None, None).expect("a take-out change");
        let view = pe_api::world::WorldView::new(snap.clone(), None);
        let resolved = pe_api::resolve::resolve_tx(&view, &take, &|_| None).expect("resolved");
        let edit = pe_api::edit::to_world(&resolved, pe_world::edit::Actor::Person, &snap, None).expect("mapped");
        let mut author = EntryBuilder::new(&keys, 0);
        let entry = author.next(pe_seams::Class::Edit, pe_seams::Frame(0), bytes::Bytes::from(edit.tx.encode()));
        let (outcome, _) = world.apply_edit(pe_seams::Frame(0), &entry);
        assert!(matches!(outcome, pe_seams::Outcome::Applied { .. }), "{outcome:?}");
        b.stop();
        assert!(!b.running(), "no browse thread after stop");
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (Domain browser M2, background connect, B1) B, in a domain of its own, connects to A's domain by its address in
    /// the background: B joins A's domain (A's card counts two players) while it stays present where it was, its own
    /// role, its world in the frame slot and that world still drawing. Disconnect leaves A's domain (one player
    /// again), and B is still where it was. Red with the manager ignoring Connect.
    #[test]
    fn a_manager_connects_to_a_domain_in_the_background_and_stays_present_where_it_is() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(63, free_port());
        let (spec_b, kept_b) = (spec(64, free_port()), kept());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        let present = ask.view().role.clone();
        assert!(matches!(present, Some(Role::Opener { .. })), "{present:?}");
        assert!(ask.ask(Want::Connect(at_a.into(), Some(a_key))));
        assert!(
            until(LIVENESS, || {
                let v = ask.view();
                v.step.is_none() && (v.connected.first().is_some_and(|c| !c.joining) || v.failure.is_some())
            }),
            "B's connect ended: {:?}",
            ask.view()
        );
        let v = ask.view();
        assert_eq!(v.failure, None, "B connected");
        assert_eq!(v.connected.len(), 1, "{:?}", v.connected);
        assert_eq!(v.connected[0].role, Role::Joiner { opener: a_key }, "B is in A's domain, in the background");
        assert_eq!(v.role, present, "B is still present where it was");
        assert_eq!(kept_b.slot.world(), 1, "no other world went into B's frame slot");
        let shown = kept_b.slot.newest_current().map(|f| f.frame);
        assert!(
            until(LIVENESS, || kept_b.slot.newest_current().map(|f| f.frame) > shown),
            "B's own domain still draws"
        );
        assert!(until(LIVENESS, || players_at(at_a) == Some(2)), "A's card counts B: {:?}", players_at(at_a));
        let id = v.connected[0].id;
        assert!(ask.ask(Want::Disconnect(id)));
        assert!(until(LIVENESS, || ask.view().connected.is_empty()), "B disconnected: {:?}", ask.view());
        assert!(until(LIVENESS, || players_at(at_a) == Some(1)), "B left A's domain: {:?}", players_at(at_a));
        let v = ask.view();
        assert_eq!((v.role, v.failure), (present, None), "B is still where it was");
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (One endpoint, E4; "Present at") B, present in a visible domain of its own, connects to A's in the background.
    /// Both of B's sessions are on B's one port: a tagless query there gets B's present card (the default), with the
    /// connected session on its also-here list; asked by that tag, the connected session's card (A's domain, B's key)
    /// names B's present session by its tag, and a join asked there follows B to its present domain
    /// (`address::resolve`), on the same port, naming that tag. B's present card names none.
    #[test]
    fn a_join_asked_for_a_connected_domain_follows_the_player_by_its_tag_on_the_one_port() {
        use pe_world::components::Visibility;
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(70, free_port());
        let mut spec_b = spec(71, free_port());
        spec_b.preset = pe_world::preset::Preset::Plane;
        let kept_b = kept();
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let b_key = b.me.expect("B's member");
        let at_b = SocketAddr::from(([127, 0, 0, 1], spec_b.listen.port()));
        let access = b.access.clone().expect("B's access handle");
        assert!(
            until(Duration::from_secs(60), || {
                if access.status().joinable.is_some_and(|s| s.contains("refused")) {
                    access.set(Visibility::Lan);
                }
                access.now().is_ok_and(|v| v == Visibility::Lan) && crate::address::query(at_b, WAIT_CARD).is_ok()
            }),
            "B's own card answers: {:?}",
            access.status()
        );
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        assert!(ask.ask(Want::Connect(at_a.into(), Some(a_key))));
        assert!(
            until(LIVENESS, || ask.view().connected.first().is_some_and(|c| !c.joining)),
            "B connected: {:?}",
            ask.view()
        );
        assert_eq!(ask.view().connected[0].port, Some(at_b.port()), "the connected session is on B's one port");
        let present = kept_b.presence.tag().expect("B is present where it was");
        // A tagless query gets the present card; the connected session is also here once its card is up.
        let connected = || {
            crate::address::query(at_b, WAIT_CARD)
                .ok()
                .filter(|f| f.card.tag == present)
                .and_then(|f| f.also.first().copied())
        };
        let mut tag = None;
        assert!(
            paced(LIVENESS, || {
                tag = connected();
                tag.is_some()
            }),
            "the connected session is also here"
        );
        let tag = tag.expect("its tag");
        let there = card_by(at_b, tag);
        assert_eq!((there.card.tag, there.card.present, MemberKey(there.card.key)), (tag, Some(present), b_key));
        let (invite, found) = crate::address::resolve(at_b, None).expect("a join asked at B's port");
        assert_eq!(
            (invite.addrs, invite.tag, MemberKey(found.card.key)),
            (vec![at_b], present, b_key),
            "B's present one"
        );
        let own = card_by(at_b, present);
        assert_eq!(own.card.present, None, "B's present card names no other");
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// B's own domain, opened at its set port and visible on the LAN, under its manager: the manager, B's key and the
    /// set address.
    fn visible_b(seed: u8) -> (Manager, Kept, MemberKey, SocketAddr) {
        use pe_world::components::Visibility;
        let mut spec_b = spec(seed, free_port());
        spec_b.preset = pe_world::preset::Preset::Plane;
        let kept_b = kept();
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let b_key = b.me.expect("B's member");
        let at_b = SocketAddr::from(([127, 0, 0, 1], spec_b.listen.port()));
        let access = b.access.clone().expect("B's access handle");
        assert!(
            until(Duration::from_secs(60), || {
                if access.status().joinable.is_some_and(|s| s.contains("refused")) {
                    access.set(Visibility::Lan);
                }
                access.now().is_ok_and(|v| v == Visibility::Lan) && crate::address::query(at_b, WAIT_CARD).is_ok()
            }),
            "B's own card answers: {:?}",
            access.status()
        );
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        (m, kept_b, b_key, at_b)
    }

    /// B connects to A's domain in the background and travels there: its own domain stays connected, on the set port.
    /// The id of B's session there.
    fn travel_to(ask: &Asker, at_a: SocketAddr, a_key: MemberKey) -> u32 {
        assert!(ask.ask(Want::Connect(at_a.into(), Some(a_key))));
        assert!(
            until(LIVENESS, || ask.view().connected.first().is_some_and(|c| c.ready)),
            "B connected: {:?}",
            ask.view()
        );
        let there = ask.view().connected[0].id;
        assert!(ask.ask(Want::Enter(there)));
        assert!(
            until(LIVENESS, || {
                let v = ask.view();
                v.step.is_none() && (v.role == Some(Role::Joiner { opener: a_key }) || v.failure.is_some())
            }),
            "B travelled: {:?}",
            ask.view()
        );
        assert_eq!(ask.view().failure, None);
        there
    }

    /// (The Private item, transport.md 6.10) A's domain goes Private: its card answers no status query any more, tagless
    /// or naming its tag, so a typed address finds nothing. A machine whose key it admits (here A's own key, a member
    /// and so invited, asking through the process's browsing endpoint) gets the card by the machine-wide ask, and a
    /// join resolved with that key pinned falls back to it: the invite names A's session. Red with Private cards still
    /// answered, or no ask.
    #[test]
    fn a_private_domain_answers_no_status_query_and_its_card_goes_by_the_ask() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        // The process's browsing endpoint asks with this seed's key, A's own.
        crate::browsing::install([95; 32]);
        let (a, a_key, at_a) = visible_opener(95, free_port());
        let tag = crate::address::query(at_a, WAIT_CARD).expect("A's card while it isn't Private").card.tag;
        let access = a.access.clone().expect("A's access handle");
        access.set_who(Who::Invited);
        assert!(
            paced(Duration::from_secs(60), || crate::address::query_for(at_a, None, WAIT_CARD).is_err()
                && crate::address::query_for(at_a, Some(tag), WAIT_CARD).is_err()),
            "a Private card answers no status query: {:?}",
            access.status()
        );
        let mut got = None;
        assert!(
            paced(LIVENESS, || {
                got = crate::address::resolve_in(at_a, Some(a_key), None).ok();
                got.is_some()
            }),
            "a key the domain admits resolves a join by the ask"
        );
        let (invite, found) = got.expect("resolved");
        assert_eq!((invite.tag, invite.addrs, found.card.private), (tag, vec![at_a], true));
        assert!(crate::address::resolve_in(at_a, None, None).is_err(), "no key known: nothing to ask with");
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (One endpoint, E4) B travels to A's domain, then leaves its own: the session of A's domain on B's machine still
    /// answers at B's set port, its one socket, and a join asked there goes to it by its tag. A New session then
    /// registers on the same socket at once, with no port warning, and becomes the present one there.
    #[test]
    fn a_session_in_the_background_answers_at_the_set_port_and_a_new_one_shares_it() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(86, free_port());
        let (m, kept_b, b_key, at_b) = visible_b(87);
        let ask = m.asker();
        travel_to(&ask, at_a, a_key);
        let home = ask.view().connected[0].clone();
        assert_eq!(home.port, Some(at_b.port()), "B's own domain is on the set port");
        let present = kept_b.presence.tag().expect("B is present in A's domain");
        assert!(ask.ask(Want::Disconnect(home.id)));
        assert!(until(LIVENESS, || ask.view().connected.is_empty()), "{:?}", ask.view());
        // The view says disconnected before the home's session has left the socket: until it has, a tagless query may
        // still be answered by it. So wait for the present one alone (no other on its also-here list).
        assert!(
            paced(LIVENESS, || crate::address::query(at_b, WAIT_CARD)
                .is_ok_and(|f| f.card.tag == present && f.also.is_empty())),
            "B's present session answers at the set port, alone: {:?}",
            crate::address::query(at_b, WAIT_CARD).map(|f| (f.card.label, f.card.tag, f.also))
        );
        let mut got = None;
        assert!(
            paced(LIVENESS, || {
                got = crate::address::resolve(at_b, None).ok();
                got.as_ref().is_some_and(|(i, _)| i.tag == present)
            }),
            "a join asked at the set port goes to the present session: {:?}",
            got.as_ref().map(|(i, f)| (i.tag, f.card.label.clone()))
        );
        let (invite, found) = got.expect("a join asked at the set port");
        assert_eq!((invite.addrs, invite.tag, MemberKey(found.card.key)), (vec![at_b], present, b_key));
        // A New session (it replaces the present one) is on the same socket at once, with no warning.
        assert!(ask.ask(Want::New));
        assert!(
            until(LIVENESS, || {
                let v = ask.view();
                v.step.is_none() && matches!(v.role, Some(Role::Opener { .. }))
            }),
            "B's new domain: {:?}",
            ask.view()
        );
        let v = ask.view();
        assert!(matches!(&v.role, Some(Role::Opener { warning: None, .. })), "no port warning: {:?}", v.role);
        assert_eq!(v.failure, None);
        let new = kept_b.presence.tag().expect("the new session is present");
        assert_ne!(new, present);
        assert!(
            paced(Duration::from_secs(60), || crate::address::query(at_b, WAIT_CARD).is_ok_and(|f| f.card.tag == new)),
            "the new session answers a tagless query at the set port"
        );
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (B1) A background connect to an address where nothing answers fails with a line that says so, and leaves B
    /// where it is: no new world in its frame slot, nothing connected. Red with the manager ignoring Connect (no
    /// failure line).
    #[test]
    fn a_background_connect_nothing_answers_leaves_the_present_domain_as_it_is() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (spec_b, kept_b) = (spec(65, free_port()), kept());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        let present = ask.view().role.clone();
        let nobody = SocketAddr::from(([127, 0, 0, 1], free_port()));
        assert!(ask.ask(Want::Connect(nobody.into(), None)));
        assert!(until(LIVENESS, || ask.view().failure.is_some()), "{:?}", ask.view());
        let v = ask.view();
        assert!(v.failure.as_deref().is_some_and(|f| f.starts_with("No domain you can join")), "{:?}", v.failure);
        assert_eq!((v.role, v.connected.len()), (present, 0), "B is where it was, connected to nothing");
        assert_eq!(kept_b.slot.world(), 1, "no swap");
        m.quit();
    }

    /// (B1) Quitting leaves every connected domain too: A's card counts B, then one player again once B's run ended.
    /// Red with the manager ignoring Connect (A never counts B).
    #[test]
    fn a_quit_leaves_every_connected_domain() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(66, free_port());
        let (spec_b, kept_b) = (spec(67, free_port()), kept());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b, b).expect("B's manager");
        let ask = m.asker();
        assert!(ask.ask(Want::Connect(at_a.into(), Some(a_key))));
        assert!(until(LIVENESS, || players_at(at_a) == Some(2)), "A counts B: {:?}", ask.view());
        m.quit();
        assert!(until(LIVENESS, || players_at(at_a) == Some(1)), "B's quit left A's domain");
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (B1) A connected domain that drops (its join failed, or its membership ended: the Sim's callbacks send
    /// [`Want::Ended`]) is disconnected with a line naming it, and the present domain is left as it is; A sees B go.
    /// The row sends the want itself, as the callbacks do: a removal needs a kick, which is another row's.
    #[test]
    fn a_dropped_connected_domain_is_disconnected_and_the_present_one_stays() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(68, free_port());
        let (spec_b, kept_b) = (spec(69, free_port()), kept());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        let present = ask.view().role.clone();
        assert!(ask.ask(Want::Connect(at_a.into(), Some(a_key))));
        assert!(
            until(LIVENESS, || ask.view().connected.first().is_some_and(|c| !c.joining)),
            "B connected: {:?}",
            ask.view()
        );
        let c = ask.view().connected[0].clone();
        assert!(c.label.contains("domain"), "the card's name for A's domain: {:?}", c.label);
        assert!(ask.ask(Want::Ended(c.id, End::JoinFailed, "removed by an admin".into())));
        assert!(until(LIVENESS, || ask.view().connected.is_empty()), "{:?}", ask.view());
        let v = ask.view();
        assert_eq!(v.failure, Some(format!("Disconnected from {}: removed by an admin", c.label)));
        assert_eq!((v.role, kept_b.slot.world()), (present, 1), "B is where it was");
        assert!(until(LIVENESS, || players_at(at_a) == Some(1)), "B left A's domain: {:?}", players_at(at_a));
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (B2) B connects to A's domain in the background, then travels there: present in A's domain (its role, A's world
    /// in B's frame slot and drawing, voice handed over) with its own domain connected instead, and A counting B all
    /// along (no new join). Then back to its own domain, the same way. Red with the manager ignoring Travel.
    #[test]
    fn a_player_travels_to_a_connected_domain_and_back_without_joining_again() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(75, free_port());
        let (spec_b, (kept_b, voice)) = (spec(76, free_port()), kept_with_voice());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        let start_label = ask.view().label;
        assert!(matches!(ask.view().role, Some(Role::Opener { .. })));
        assert!(ask.ask(Want::Connect(at_a.into(), Some(a_key))));
        assert!(
            until(LIVENESS, || ask.view().connected.first().is_some_and(|c| c.ready)),
            "A's domain is in, in the background: {:?}",
            ask.view()
        );
        assert!(until(LIVENESS, || players_at(at_a) == Some(2)), "A counts B: {:?}", players_at(at_a));
        let there = ask.view().connected[0].clone();
        // (T1) My Domain's connected tabs follow the manager's list: each connected domain, once its world is in.
        let tabs = |kept: &Kept| {
            let w = kept.away_worlds.lock().unwrap().clone();
            w.iter().map(|w| (w.id, w.ready)).collect::<Vec<_>>()
        };
        assert_eq!(tabs(&kept_b), [(there.id, true)]);
        assert_eq!(*voice.lock().unwrap(), [true], "B's own domain holds voice");
        let drawing = |kept: &Kept| {
            let shown = kept.slot.newest_current().map(|f| f.frame);
            until(LIVENESS, || kept.slot.newest_current().map(|f| f.frame) > shown)
        };

        assert!(ask.ask(Want::Enter(there.id)));
        assert!(
            until(LIVENESS, || {
                let v = ask.view();
                v.step.is_none() && (v.role == Some(Role::Joiner { opener: a_key }) || v.failure.is_some())
            }),
            "B travelled: {:?}",
            ask.view()
        );
        let v = ask.view();
        assert_eq!(
            (v.role.clone(), v.failure.clone()),
            (Some(Role::Joiner { opener: a_key }), None),
            "B is in A's domain"
        );
        assert_eq!(v.label, there.label, "Present follows the destination");
        assert_eq!(v.connected.len(), 1, "{:?}", v.connected);
        assert!(
            matches!(v.connected[0].role, Role::Opener { .. }),
            "B's own domain is connected now: {:?}",
            v.connected
        );
        assert_eq!(kept_b.slot.world(), 2, "A's world went into B's frame slot");
        assert!(drawing(&kept_b), "A's domain draws in B's slot");
        assert_eq!(players_at(at_a), Some(2), "A still counts B: B didn't leave or join again");
        assert_eq!(tabs(&kept_b), [(v.connected[0].id, true)], "B's own domain is the connected tab now");
        assert_eq!(*voice.lock().unwrap(), [true, false, true], "voice went with B");

        let home = v.connected[0].id;
        assert!(ask.ask(Want::Enter(home)));
        assert!(
            until(LIVENESS, || {
                let v = ask.view();
                v.step.is_none() && (matches!(v.role, Some(Role::Opener { .. })) || v.failure.is_some())
            }),
            "B travelled back: {:?}",
            ask.view()
        );
        let v = ask.view();
        assert_eq!(v.label, start_label, "Present follows the return");
        assert_eq!(v.failure, None);
        assert_eq!(v.connected.iter().map(|c| c.role.clone()).collect::<Vec<_>>(), [Role::Joiner { opener: a_key }]);
        assert_eq!(kept_b.slot.world(), 3, "B's own world is back in its frame slot");
        assert!(drawing(&kept_b), "B's own domain draws again");
        assert_eq!(players_at(at_a), Some(2), "A still counts B");
        assert_eq!(tabs(&kept_b), [(v.connected[0].id, true)], "A's domain is the connected tab again");
        assert_eq!(*voice.lock().unwrap(), [true, false, true, false, true], "voice came back");
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// `kept()` with a display that draws, its fog closing only as far as the test says ([`pe_render::fog::Fog::drew`]).
    fn kept_drawn() -> Kept {
        let fog = Arc::new(pe_render::fog::Fog::with_unseen(Duration::from_secs(3_600)));
        fog.drew(1, false);
        Kept { fog, ..kept() }
    }

    /// Whether an Enter's fog closes in now, on the menu and in what the display is asked for.
    fn fog_closes(ask: &Asker, kept: &Kept) -> bool {
        matches!(ask.view().step, Some(Step::Entering { closing: true, .. })) && kept.fog.closing(kept.slot.world())
    }

    /// (E2) B enters A's domain, connected already: nothing changes until the fog is shut in the picture. Cancel in it
    /// leaves B where it is, still connected, and the fog recedes. Asked again, and shut, B is in A's domain. On the
    /// way back a Quit in the fog is answered, and A sees B go. Red with the switch not waiting for the fog.
    #[test]
    fn an_enter_changes_domains_only_in_shut_fog_and_cancel_and_quit_are_answered_in_it() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(235, free_port());
        let (spec_b, kept_b) = (spec(236, free_port()), kept_drawn());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        let home = ask.view().role.clone();
        assert!(ask.ask(Want::Connect(at_a.into(), Some(a_key))));
        assert!(until(LIVENESS, || ask.view().connected.first().is_some_and(|c| c.ready)), "{:?}", ask.view());
        let there = ask.view().connected[0].id;

        assert!(ask.ask(Want::Enter(there)));
        assert!(until(LIVENESS, || fog_closes(&ask, &kept_b)), "the fog closes in: {:?}", ask.view());
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(
            (ask.view().role.clone(), kept_b.slot.world()),
            (home.clone(), 1),
            "B is where it was till it's shut"
        );
        assert!(fog_closes(&ask, &kept_b));
        assert!(ask.ask(Want::Cancel));
        assert!(until(LIVENESS, || ask.view().step.is_none()), "called off: {:?}", ask.view());
        assert!(!kept_b.fog.closing(1), "the fog recedes");
        let v = ask.view();
        assert_eq!((v.role, v.failure, v.connected.len()), (home, None, 1), "B stays, connected to A's domain");
        assert!(until(LIVENESS, || !ask.view().connected[0].entering));

        assert!(ask.ask(Want::Enter(there)));
        assert!(until(LIVENESS, || fog_closes(&ask, &kept_b)), "{:?}", ask.view());
        kept_b.fog.drew(1, true);
        let in_a = Some(Role::Joiner { opener: a_key });
        assert!(until(LIVENESS, || ask.view().step.is_none() && ask.view().role == in_a), "{:?}", ask.view());
        assert_eq!(kept_b.slot.world(), 2);

        let back = ask.view().connected[0].id;
        assert!(ask.ask(Want::Enter(back)));
        assert!(until(LIVENESS, || fog_closes(&ask, &kept_b)), "over A's world now: {:?}", ask.view());
        let t = Instant::now();
        m.quit();
        assert!(t.elapsed() < Duration::from_secs(20), "the quit waited for the fog: {:?}", t.elapsed());
        assert!(!kept_b.fog.closing(2), "the fog recedes while B leaves");
        assert!(until(LIVENESS, || players_at(at_a) == Some(1)), "B left A's domain: {:?}", players_at(at_a));
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (E2) A domain that never reaches its present while this machine runs two is entered all the same, once it has had
    /// [`CATCH_UP_WAIT`], and not before (@engine-architect's Medium). Red with no limit: B waits for ever.
    #[test]
    fn an_enter_waits_only_so_long_for_a_domain_to_catch_up() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(225, free_port());
        let port_b = free_port();
        behind_gate::hold(port_b);
        let (spec_b, kept_b) = (spec(226, port_b), kept());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b, b).expect("B's manager");
        let ask = m.asker();
        assert!(ask.ask(Want::Connect(at_a.into(), Some(a_key))));
        assert!(until(LIVENESS, || ask.view().connected.first().is_some_and(|c| c.ready)), "{:?}", ask.view());
        let t = Instant::now();
        assert!(ask.ask(Want::Enter(ask.view().connected[0].id)));
        assert!(until(LIVENESS, || ask.view().connected[0].entering), "{:?}", ask.view());
        let in_a = Some(Role::Joiner { opener: a_key });
        assert!(until(CATCH_UP_WAIT + LIVENESS, || ask.view().role == in_a), "never let in: {:?}", ask.view());
        assert!(t.elapsed() >= CATCH_UP_WAIT, "let in after {:?}, behind its present", t.elapsed());
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (E2) B enters A's domain by its address alone: it joins in the background, held just before its `JoinReady`,
    /// while B stays present at home, and then B is in A's domain without asking again, its home connected. The same
    /// address again is refused there; and back at home it enters the domain B is connected to, with no second join.
    /// Red with the address only connected to.
    #[test]
    fn an_enter_by_address_joins_in_the_background_then_goes_in_by_itself() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(237, free_port());
        let (spec_b, kept_b) = (spec(238, free_port()), kept());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        let home = ask.view().role.clone();
        let in_a = Some(Role::Joiner { opener: a_key });
        let (go, release) = std::sync::mpsc::channel::<()>();
        ready_gate::set(
            at_a.port(),
            Box::new(move || {
                let _ = release.recv_timeout(Duration::from_secs(60));
            }),
        );
        let enter = || Want::EnterAddress(at_a.into(), Some(a_key));
        assert!(ask.ask(enter()));
        assert!(
            until(LIVENESS, || ask.view().connected.first().is_some_and(|c| c.joining && c.entering)),
            "it joins in the background: {:?}",
            ask.view()
        );
        let v = ask.view();
        assert_eq!((v.role, v.step), (home.clone(), None), "B plays on at home meanwhile");
        let _ = go.send(());
        assert!(until(LIVENESS, || ask.view().step.is_none() && ask.view().role == in_a), "{:?}", ask.view());
        let v = ask.view();
        assert_eq!((v.failure, v.connected.len()), (None, 1), "its home is connected");
        let back = v.connected[0].id;

        assert!(ask.ask(enter()));
        assert!(
            until(LIVENESS, || ask.view().failure.is_some_and(|f| f.starts_with("Couldn't enter: you're in"))),
            "{:?}",
            ask.view()
        );
        ask.dismiss();
        assert!(ask.ask(Want::Enter(back)));
        assert!(until(LIVENESS, || ask.view().step.is_none() && ask.view().role == home), "{:?}", ask.view());
        assert!(ask.ask(enter()));
        assert!(until(LIVENESS, || ask.view().step.is_none() && ask.view().role == in_a), "{:?}", ask.view());
        assert_eq!((ask.view().failure, players_at(at_a)), (None, Some(2)), "it never joined twice");
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// B's machine at home, about to travel to A's domain; and what tells that it is there.
    fn traveller(seed: u8, port: u16, kept: &Kept) -> (Manager, Option<Role>) {
        let spec = spec(seed, port);
        let b = start(&spec, kept, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec, kept.clone(), b).expect("B's manager");
        let home = m.asker().view().role;
        (m, home)
    }

    /// (T1) B travels to A's domain: it plays on at home while the join runs, is in A's domain once that is in, and only
    /// then leaves its own, by itself, as soon as nothing can undo its admission any more. Red with the domain only entered:
    /// its home stays connected.
    #[test]
    fn a_travel_joins_first_and_leaves_once_it_is_in_for_good() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(241, free_port());
        let kept_b = kept();
        let (m, home) = traveller(242, free_port(), &kept_b);
        let ask = m.asker();
        let in_a = Some(Role::Joiner { opener: a_key });
        let (go, release) = std::sync::mpsc::channel::<()>();
        ready_gate::set(
            at_a.port(),
            Box::new(move || {
                let _ = release.recv_timeout(Duration::from_secs(60));
            }),
        );
        assert!(ask.ask(Want::TravelAddress(at_a.into(), Some(a_key))));
        assert!(until(LIVENESS, || ask.view().connected.first().is_some_and(|c| c.joining)), "{:?}", ask.view());
        let v = ask.view();
        assert_eq!((v.role, v.step, kept_b.slot.world()), (home, None, 1), "B plays on at home meanwhile");
        let _ = go.send(());
        assert!(until(LIVENESS, || ask.view().role == in_a), "{:?}", ask.view());
        let there = Instant::now();
        assert!(until(LIVENESS, || ask.view().connected.is_empty()), "its home isn't left: {:?}", ask.view());
        assert!(there.elapsed() < SETTLE_WAIT, "left only when the time was up: {:?}", there.elapsed());
        let v = ask.view();
        assert_eq!((v.role, v.failure, v.step), (in_a, None, None));
        assert_eq!(players_at(at_a), Some(2));
        m.quit();
        assert!(until(LIVENESS, || players_at(at_a) == Some(1)), "{:?}", players_at(at_a));
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// B asks to travel to a domain it has just left, until it `is` so. A counts it out as soon as its leave comes, and B may
    /// still be busy leaving: then it is told so, and asks again.
    fn travel_back(ask: &Asker, travel: impl Fn() -> Want, is: impl Fn(&View) -> bool) {
        let asked = Instant::now();
        loop {
            assert!(ask.ask(travel()));
            assert!(until(LIVENESS, || is(&ask.view()) || ask.view().failure.is_some()), "{:?}", ask.view());
            let Some(why) = ask.view().failure else { return };
            assert!(why.contains("you're still leaving ") && asked.elapsed() < LIVENESS, "{why}");
            ask.dismiss();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// (T1) Nothing settles in A's domain, as while a player there is silent. B has its home as long as [`SETTLE_WAIT`] and no
    /// longer. And if A's domain is lost within that time, B is back at home, in the session it never left. Red with the
    /// home left at once: B would open it anew; and with no limit: B stands in both for good.
    #[test]
    fn a_domain_lost_before_it_took_the_player_in_brings_them_back() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(243, free_port());
        let kept_b = kept();
        unsettled_gate::hold(a_key);
        let (m, home) = traveller(244, free_port(), &kept_b);
        let ask = m.asker();
        let in_a = Some(Role::Joiner { opener: a_key });
        let travel = || Want::TravelAddress(at_a.into(), Some(a_key));
        assert!(ask.ask(travel()));
        assert!(until(LIVENESS, || ask.view().role == in_a && ask.view().step.is_none()), "{:?}", ask.view());
        assert_eq!((ask.view().connected.len(), kept_b.slot.world()), (1, 2), "its home is there still");
        let from = ask.view().connected[0].id;
        // Its sessions are counted from 1, the home's: A's is the second.
        assert!(ask.ask(Want::Ended(from + 1, End::JoinFailed, "its link closed".into())));
        assert!(until(LIVENESS, || ask.view().role == home), "{:?}", ask.view());
        let v = ask.view();
        assert_eq!((v.connected.len(), kept_b.slot.world()), (0, 3), "back in the session it had");
        assert!(v.failure.as_ref().is_some_and(|f| f.starts_with("Couldn't travel to ")), "{:?}", v.failure);

        assert!(until(LIVENESS, || players_at(at_a) == Some(1)), "B left A's domain: {:?}", players_at(at_a));
        ask.dismiss();
        travel_back(&ask, travel, |v| v.role == in_a);
        let there = Instant::now();
        assert!(until(SETTLE_WAIT + LIVENESS, || ask.view().connected.is_empty()), "{:?}", ask.view());
        assert!(there.elapsed() + Duration::from_secs(2) >= SETTLE_WAIT, "left after {:?}", there.elapsed());
        assert_eq!(ask.view().role, in_a);
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (T1, @engine-architect) B travels to A's domain, where nothing settles, and at once on to C's, where it does. In the end
    /// it is in C's alone. Red with the home waiting only for A's domain: once that is left, the home stays connected for good.
    #[test]
    fn travelling_on_at_once_leaves_both_domains_behind() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(247, free_port());
        let (c, c_key, at_c) = visible_opener(248, free_port());
        unsettled_gate::hold(a_key);
        let (m, home) = traveller(249, free_port(), &kept());
        let ask = m.asker();
        for (key, at) in [(a_key, at_a), (c_key, at_c)] {
            assert!(ask.ask(Want::TravelAddress(at.into(), Some(key))));
            let there = Some(Role::Joiner { opener: key });
            assert!(until(LIVENESS, || ask.view().role == there && ask.view().step.is_none()), "{:?}", ask.view());
        }
        assert!(until(SETTLE_WAIT + LIVENESS, || ask.view().connected.is_empty()), "{:?}", ask.view());
        let v = ask.view();
        assert_ne!(v.role, home);
        assert_eq!((v.role, v.failure), (Some(Role::Joiner { opener: c_key }), None));
        assert!(until(LIVENESS, || players_at(at_a) == Some(1)), "A still counts B: {:?}", players_at(at_a));
        assert_eq!(players_at(at_c), Some(2));
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
        let _ = c.stop(&AtomicBool::new(false));
    }

    /// (T1, @design-reviewer) B is in A's domain, where nothing has settled yet, and turns back: it enters its home again, and
    /// while the fog closes A's domain does settle. The home isn't left under B's feet: B gets there. Red with it left: the
    /// Enter ends without a word.
    #[test]
    fn whoever_turns_back_in_time_still_has_where_they_came_from() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(229, free_port());
        let kept_b = kept_drawn();
        unsettled_gate::hold(a_key);
        let (m, home) = traveller(230, free_port(), &kept_b);
        let ask = m.asker();
        assert!(ask.ask(Want::TravelAddress(at_a.into(), Some(a_key))));
        assert!(until(LIVENESS, || fog_closes(&ask, &kept_b)), "{:?}", ask.view());
        kept_b.fog.drew(1, true);
        let in_a = Some(Role::Joiner { opener: a_key });
        assert!(until(LIVENESS, || ask.view().role == in_a && ask.view().step.is_none()), "{:?}", ask.view());
        kept_b.fog.drew(2, false);
        let from = ask.view().connected[0].id;
        assert!(ask.ask(Want::Enter(from)));
        assert!(until(LIVENESS, || fog_closes(&ask, &kept_b)), "{:?}", ask.view());
        unsettled_gate::release(&a_key);
        // Long enough for A's domain to settle, and for the manager to look at it many times.
        std::thread::sleep(Duration::from_secs(3));
        assert!(fog_closes(&ask, &kept_b), "called off: {:?}", ask.view());
        kept_b.fog.drew(2, true);
        assert!(until(LIVENESS, || ask.view().role == home && ask.view().step.is_none()), "{:?}", ask.view());
        let v = ask.view();
        assert_eq!(
            (v.failure, v.connected.len(), kept_b.slot.world()),
            (None, 1, 3),
            "home, with A's domain connected"
        );
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// Asks for a travel there and holds it just before it is in: its id, and what lets it go on.
    fn held_travel(ask: &Asker, at: SocketAddr, key: MemberKey) -> (u32, Sender<()>) {
        let (go, release) = std::sync::mpsc::channel::<()>();
        ready_gate::set(
            at.port(),
            Box::new(move || {
                let _ = release.recv_timeout(Duration::from_secs(60));
            }),
        );
        assert!(ask.ask(Want::TravelAddress(at.into(), Some(key))));
        assert!(until(LIVENESS, || ask.view().connected.iter().any(|c| c.joining)), "{:?}", ask.view());
        (ask.view().connected.iter().find(|c| c.joining).expect("just seen").id, go)
    }

    /// (Regions, step 4) B was apart from A for too long and is to go on in A's world: their game there ends, and joins A's again by itself, with a line that says why. Red with the player taken home
    /// and only offered it.
    #[test]
    fn whoever_was_apart_for_too_long_joins_the_others_again() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(57, free_port());
        // B is an admin there too: else their game ends by itself as A leaves, and it is up to chance whether what they are told below still finds it.
        change_rules(&a, pe_seams::SetMatrix::Cell { row: pe_seams::Row::Stranger, role: pe_seams::ADMIN_ROLE });
        let kept_b = kept();
        let (m, _) = traveller(58, free_port(), &kept_b);
        let ask = m.asker();
        assert!(ask.ask(Want::JoinAddress(at_a.into(), Some(a_key))));
        let in_a = || {
            let v = ask.view();
            v.step.is_none() && v.role == Some(Role::Joiner { opener: a_key })
        };
        assert!(until(LIVENESS, in_a), "{:?}", ask.view());
        let (world, there) = (kept_b.slot.world(), 2);
        let end = End::Removed(crate::join::OwnEnd::Apart { saved: true, later: true, to: a_key });
        assert!(ask.ask(Want::Ended(there, end, crate::way_out::line(true, true))));
        assert!(until(LIVENESS, || kept_b.slot.world() > world && in_a()), "{:?}", ask.view());
        let said = ask.view().failure.unwrap_or_default();
        assert!(
            said.contains("saved in your own version under Domains") && said.ends_with(crate::way_out::JOINS_AGAIN),
            "{said}"
        );
        assert!(until(LIVENESS, || players_at(at_a) == Some(2)), "A counts {:?}", players_at(at_a));
        assert_eq!(ask.view().rejoin, None, "they are in, so nothing is offered");

        // Nobody answers there any more: B is at home, reads the same, and can try again.
        let _ = a.stop(&AtomicBool::new(false));
        let end = End::Removed(crate::join::OwnEnd::Apart { saved: true, later: true, to: a_key });
        assert!(ask.ask(Want::Ended(3, end, crate::way_out::line(true, true))));
        assert!(until(LIVENESS, || ask.view().rejoin.is_some() && ask.view().step.is_none()), "{:?}", ask.view());
        assert!(matches!(ask.view().role, Some(Role::Opener { .. })), "{:?}", ask.view());
        m.quit();
    }

    /// (T1, @design-reviewer) B travels from A's domain to C's and at once on to D's. Before C's has taken it in for good, it is
    /// removed from there: it is back in A's, and the travel goes on from there. In the end B is in D's alone. Red with the
    /// travel called off with C's domain.
    #[test]
    fn whoever_is_sent_back_while_a_travel_joins_goes_on_from_there() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let [a, c, d] = [54, 55, 56].map(|seed| visible_opener(seed, free_port()));
        let (m, _) = traveller(53, free_port(), &kept());
        let ask = m.asker();
        let in_domain = |o: &(Running, MemberKey, SocketAddr)| Some(Role::Joiner { opener: o.1 });
        let alone_in =
            |o| until(SETTLE_WAIT + LIVENESS, || ask.view().role == in_domain(o) && ask.view().connected.is_empty());
        assert!(ask.ask(Want::TravelAddress(a.2.into(), Some(a.1))));
        assert!(alone_in(&a), "{:?}", ask.view());

        unsettled_gate::hold(c.1);
        let (c_id, go) = held_travel(&ask, c.2, c.1);
        let _ = go.send(());
        assert!(until(LIVENESS, || ask.view().role == in_domain(&c) && ask.view().step.is_none()), "{:?}", ask.view());
        let (d_id, go) = held_travel(&ask, d.2, d.1);
        let end = End::Removed(crate::join::OwnEnd::Kicked);
        assert!(ask.ask(Want::Ended(c_id, end, "you were removed".into())));
        assert!(until(LIVENESS, || ask.view().role == in_domain(&a) && ask.view().step.is_none()), "{:?}", ask.view());
        let v = ask.view();
        assert!(v.connected.iter().any(|c| c.id == d_id && c.joining), "the join was called off: {v:?}");
        let _ = go.send(());
        assert!(alone_in(&d), "{:?}", ask.view());
        assert!(until(LIVENESS, || players_at(a.2) == Some(1)), "A still counts B: {:?}", players_at(a.2));
        assert_eq!(players_at(d.2), Some(2));
        m.quit();
        for (r, ..) in [a, c, d] {
            let _ = r.stop(&AtomicBool::new(false));
        }
    }

    /// (T1, @design-reviewer) B entered A's domain from its home, which runs on in the background, and travels from there to C's. While that
    /// join runs, A removes B, so B is at home until it is in C's. B was leaving A's domain, not its home: that is in the
    /// background again afterwards, and stays. Red with whatever B came from left.
    #[test]
    fn a_home_that_ran_on_is_not_left_by_a_travel_from_elsewhere() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(51, free_port());
        let (c, c_key, at_c) = visible_opener(52, free_port());
        let mut spec_b = spec(50, free_port());
        spec_b.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec_b.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        let kept_b = kept();
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's home");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        let home = ask.view().line.expect("the home's line");
        let there = travel_to(&ask, at_a, a_key);
        let connected = || ask.view().connected.iter().map(|c| c.line).collect::<Vec<_>>();
        assert_eq!(connected(), [Some(home)], "the home runs on");

        let (_, go) = held_travel(&ask, at_c, c_key);
        let end = End::Removed(crate::join::OwnEnd::Kicked);
        assert!(ask.ask(Want::Ended(there, end, "you were removed".into())));
        assert!(until(LIVENESS, || ask.view().line == Some(home) && ask.view().step.is_none()), "{:?}", ask.view());
        let _ = go.send(());
        let in_c = Some(Role::Joiner { opener: c_key });
        assert!(until(LIVENESS, || ask.view().role == in_c && ask.view().step.is_none()), "{:?}", ask.view());
        // Longer than whatever is to be left stays.
        std::thread::sleep(SETTLE_WAIT + Duration::from_secs(2));
        assert_eq!((ask.view().role, connected()), (in_c, vec![Some(home)]), "{:?}", ask.view());
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
        let _ = c.stop(&AtomicBool::new(false));
        let _ = std::fs::remove_dir_all(store.dir());
    }

    /// (T1, @design-reviewer) B is in A's domain and travels to C's. While that join runs, A removes B. B is told so and is at home for
    /// a moment, the join goes on, and B gets to C's domain, where nobody but C had to let it in. Red with the travel called off
    /// with the domain it was leaving: B stays at home, and is never in C's.
    #[test]
    fn whoever_is_removed_while_a_travel_joins_gets_there_all_the_same() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(57, free_port());
        let (c, c_key, at_c) = visible_opener(58, free_port());
        let (m, _) = traveller(59, free_port(), &kept());
        let ask = m.asker();
        let [in_a, in_c] = [a_key, c_key].map(|k| Some(Role::Joiner { opener: k }));
        let (a_id, go) = held_travel(&ask, at_a, a_key);
        let _ = go.send(());
        assert!(until(LIVENESS, || ask.view().role == in_a && ask.view().connected.is_empty()), "{:?}", ask.view());

        let (c_id, go) = held_travel(&ask, at_c, c_key);
        let end = End::Removed(crate::join::OwnEnd::Kicked);
        assert!(ask.ask(Want::Ended(a_id, end, "you were removed".into())));
        let at_home = |v: &View| matches!(v.role, Some(Role::Opener { .. } | Role::Alone)) && v.step.is_none();
        assert!(until(LIVENESS, || at_home(&ask.view())), "{:?}", ask.view());
        let v = ask.view();
        assert_eq!(v.failure.as_deref(), Some("you were removed"));
        assert!(v.connected.iter().any(|c| c.id == c_id && c.joining), "the join was called off: {v:?}");
        let _ = go.send(());
        assert!(until(LIVENESS, || ask.view().role == in_c), "{:?}", ask.view());
        assert!(until(SETTLE_WAIT + LIVENESS, || ask.view().connected.is_empty()), "{:?}", ask.view());
        assert_eq!((ask.view().role, players_at(at_c)), (in_c, Some(2)));
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
        let _ = c.stop(&AtomicBool::new(false));
    }

    /// (T1, @engine-architect) B travels to A's domain, and falls too far behind there to be let in. It is still at home, is told
    /// to try again, and is in A's domain no more. Red with that domain left connected, B's body standing there.
    #[test]
    fn a_travel_to_a_domain_it_falls_too_far_behind_in_leaves_it_again() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(227, free_port());
        let port_b = free_port();
        behind_gate::hold(port_b);
        let in_a = Role::Joiner { opener: a_key };
        let _forced = force_behind::set(in_a, sim::Behind { cant_catch_up: true, ..Default::default() });
        let (m, home) = traveller(228, port_b, &kept());
        let ask = m.asker();
        assert!(ask.ask(Want::TravelAddress(at_a.into(), Some(a_key))));
        assert!(until(LIVENESS, || ask.view().failure.is_some()), "{:?}", ask.view());
        let v = ask.view();
        assert!(v.failure.as_ref().is_some_and(|f| f.ends_with("fell too far behind: try again")), "{:?}", v.failure);
        assert_eq!((v.role, v.step), (home, None));
        assert!(until(LIVENESS, || players_at(at_a) == Some(1)), "A still counts B: {:?}", players_at(at_a));
        assert!(until(LIVENESS, || ask.view().connected.is_empty()), "{:?}", ask.view());
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (T1) A join that fails costs nothing: B is still at home. One that failed for a passing reason, the link closed
    /// before it was in, is dialled again by itself, and B gets there. Called off, by Cancel, B is at home and not in A's
    /// domain either. Red with the join left standing when it's called off: A still counts B.
    #[test]
    fn a_travel_that_fails_or_is_called_off_changes_nothing() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(245, free_port());
        let kept_b = kept_drawn();
        let (m, home) = traveller(246, free_port(), &kept_b);
        let ask = m.asker();
        let nobody = SocketAddr::from(([127, 0, 0, 1], free_port()));
        assert!(ask.ask(Want::TravelAddress(nobody.into(), None)));
        assert!(until(LIVENESS, || ask.view().failure.is_some()), "{:?}", ask.view());
        let v = ask.view();
        assert_eq!((v.role, v.step, v.connected.len(), kept_b.slot.world()), (home.clone(), None, 0, 1));
        ask.dismiss();

        // Called off in the closing fog, with A's domain in.
        let travel = || Want::TravelAddress(at_a.into(), Some(a_key));
        assert!(ask.ask(travel()));
        assert!(until(LIVENESS, || fog_closes(&ask, &kept_b)), "{:?}", ask.view());
        assert_eq!(players_at(at_a), Some(2));
        assert!(ask.ask(Want::Cancel));
        assert!(until(LIVENESS, || players_at(at_a) == Some(1)), "A still counts B: {:?}", players_at(at_a));
        let v = ask.view();
        assert_eq!((v.role, v.step, v.connected.len(), kept_b.slot.world()), (home.clone(), None, 0, 1));

        // Its link closes before it is in: held there, so it's known when.
        let (go, release) = std::sync::mpsc::channel::<()>();
        ready_gate::set(
            at_a.port(),
            Box::new(move || {
                let _ = release.recv_timeout(Duration::from_secs(60));
            }),
        );
        travel_back(&ask, travel, |v| v.connected.first().is_some_and(|c| c.joining));
        let joining = ask.view().connected[0].id;
        assert!(ask.ask(Want::Ended(joining, End::JoinFailed, LINK_CLOSED.into())));
        assert!(until(LIVENESS, || matches!(ask.view().step, Some(Step::Joining { .. }))), "{:?}", ask.view());
        assert_eq!((ask.view().role, ask.view().failure), (home, None), "it says it is still joining");
        let _ = go.send(());
        let again = |c: &Connected| c.id > joining;
        assert!(until(LIVENESS, || ask.view().connected.first().is_some_and(again)), "dialled again: {:?}", ask.view());
        assert!(until(LIVENESS, || fog_closes(&ask, &kept_b)), "{:?}", ask.view());
        kept_b.fog.drew(1, true);
        let in_a = Some(Role::Joiner { opener: a_key });
        assert!(until(LIVENESS, || ask.view().role == in_a), "{:?}", ask.view());
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (E2) What B enters goes away as the fog closes in: B stays where it is, told why, and the fog recedes. An
    /// address nobody answers at says so, and changes nothing. Red with the lost domain's Enter left standing.
    #[test]
    fn a_domain_lost_in_the_fog_or_never_reached_leaves_the_player_where_they_are() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(239, free_port());
        let (spec_b, kept_b) = (spec(240, free_port()), kept_drawn());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        let home = ask.view().role.clone();
        assert!(ask.ask(Want::EnterAddress(at_a.into(), Some(a_key))));
        assert!(until(LIVENESS, || fog_closes(&ask, &kept_b)), "{:?}", ask.view());
        let there = ask.view().connected[0].id;
        assert!(ask.ask(Want::Ended(there, End::JoinFailed, "its link closed".into())));
        assert!(until(LIVENESS, || ask.view().step.is_none()), "{:?}", ask.view());
        assert!(!kept_b.fog.closing(1), "the fog recedes");
        let v = ask.view();
        assert_eq!((v.role, v.connected.len()), (home.clone(), 0));
        assert!(v.failure.is_some_and(|f| f.ends_with("its link closed")));

        ask.dismiss();
        let nobody = SocketAddr::from(([127, 0, 0, 1], free_port()));
        assert!(ask.ask(Want::EnterAddress(nobody.into(), None)));
        assert!(
            until(LIVENESS, || ask.view().failure.is_some_and(|f| f.starts_with("No domain you can join"))),
            "{:?}",
            ask.view()
        );
        let v = ask.view();
        assert_eq!((v.role, v.step, kept_b.slot.world()), (home, None, 1), "B is where it was");
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (B2; @engine-architect's M on B7) B, present in its own domain and connected to A's, asks to join A's domain
    /// and to connect to it again, and to join by an invite of A's from before B was in, which names an earlier epoch:
    /// each is refused before anything stops, saying B is connected there already, and B stays where it was, still
    /// connected to A. Red for the invite with the session B joined through forgotten once B is in.
    #[test]
    fn a_join_or_connect_to_a_domain_already_connected_is_refused_and_nothing_stops() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(78, free_port());
        let before = Invite::decode(a.invite().expect("A's invite")).unwrap();
        let (spec_b, kept_b) = (spec(79, free_port()), kept());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        let present = ask.view().role.clone();
        assert!(ask.ask(Want::Connect(at_a.into(), Some(a_key))));
        assert!(until(LIVENESS, || ask.view().connected.first().is_some_and(|c| c.ready)), "{:?}", ask.view());
        for (want, verb) in [
            (Want::JoinAddress(at_a.into(), Some(a_key)), "Couldn't join: "),
            (Want::Connect(at_a.into(), Some(a_key)), "Couldn't connect: "),
            (Want::Join(before), "Couldn't join: "),
        ] {
            ask.dismiss();
            assert!(ask.ask(want));
            assert!(until(LIVENESS, || ask.view().failure.is_some()), "{:?}", ask.view());
            let v = ask.view();
            let line = v.failure.clone().unwrap_or_default();
            assert!(line.starts_with(verb) && line.contains("connected to") && line.contains("already"), "{line}");
            assert_eq!((v.role, kept_b.slot.world(), v.connected.len()), (present.clone(), 1, 1), "nothing stopped");
        }
        assert_eq!(players_at(at_a), Some(2), "A still counts B, once");
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// B's connect to A's domain is held just before its `JoinReady`, and C joins A meanwhile, so the domain's pin moves
    /// on. B then asks to join and to connect to the same domain through C, and to join by A's own invite: each is
    /// refused before anything stops, saying B is connecting there already, and the connect goes on. Red with the connect
    /// known by its card's pin alone, and with a join by invite not checked: B leaves its own domain for one it is
    /// already joining.
    #[test]
    fn a_domain_still_being_joined_isnt_joined_again_through_another_player() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(227, free_port());
        let (spec_b, kept_b) = (spec(228, free_port()), kept());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        let present = ask.view().role.clone();
        let card =
            |at: SocketAddr, key| resolve_target(&at.into(), Some(key), None).map(|(i, _, line)| (line, i.pin)).ok();
        let first = card(at_a, a_key).expect("A's card");
        let (held, hold) = std::sync::mpsc::channel::<()>();
        let (go, release) = std::sync::mpsc::channel::<()>();
        ready_gate::set(
            at_a.port(),
            Box::new(move || {
                let _ = held.send(());
                let _ = release.recv_timeout(3 * LIVENESS);
            }),
        );
        assert!(ask.ask(Want::Connect(at_a.into(), Some(a_key))));
        hold.recv_timeout(LIVENESS).expect("B's connect reached its JoinReady");

        let port_c = free_port();
        let at_c = SocketAddr::from(([127, 0, 0, 1], port_c));
        let invite = Invite::decode(a.invite().expect("A's invite")).unwrap();
        let c = start(&spec(229, port_c), &kept(), &Start::Join(invite), &AtomicBool::new(false), 1).expect("C");
        let c_key = c.me.expect("C's key");
        let moved = |c: (Option<[u8; 32]>, Option<_>)| c.0.is_some() && c.0 == first.0 && c.1 != first.1;
        assert!(
            until(LIVENESS, || card(at_c, c_key).is_some_and(moved)
                && a.current_invite().is_some_and(|i| i.pin != first.1)),
            "C's card names A's line at a later epoch: {:?}, then {:?}",
            first,
            card(at_c, c_key)
        );
        let by_invite = a.current_invite().expect("A's invite now");
        for (want, verb) in [
            (Want::JoinAddress(at_c.into(), Some(c_key)), "Couldn't join: "),
            (Want::Connect(at_c.into(), Some(c_key)), "Couldn't connect: "),
            (Want::Join(by_invite), "Couldn't join: "),
        ] {
            ask.dismiss();
            assert!(ask.ask(want));
            assert!(until(LIVENESS, || ask.view().failure.is_some()), "{verb}{:?}", ask.view());
            let v = ask.view();
            let line = v.failure.clone().unwrap_or_default();
            assert!(line.starts_with(verb) && line.contains("you're connecting to"), "{line}");
            assert_eq!((v.role, kept_b.slot.world(), v.connected.len()), (present.clone(), 1, 1), "nothing stopped");
            assert!(v.connected[0].joining, "the connect goes on: {:?}", v.connected);
        }
        let _ = go.send(());
        m.quit();
        let _ = c.stop(&AtomicBool::new(false));
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (B2) The guard matches a domain by its pin alone: a card from the player this machine joined X through, now
    /// in another domain Y, carries Y's pin and may be joined; one carrying X's pin is X, present or connected
    /// (@engine-architect).
    #[test]
    fn the_already_in_guard_matches_a_domains_pin_never_a_players_key() {
        use pe_net_crypto::identity::Pin;
        let x = Pin { epoch: 3, members: [1; 32] };
        let y = Pin { epoch: 1, members: [2; 32] };
        let z = Pin { epoch: 2, members: [3; 32] };
        let p = |pin| Mark { pin: Some(pin), ..Mark::default() };
        let none: &[(Mark, &str)] = &[];
        assert_eq!(
            in_already(p(y), Some((p(z), "Z")), &[(p(x), "X")], none, none),
            None,
            "Y is no domain of this machine's"
        );
        assert_eq!(
            in_already(p(x), Some((p(z), "Z")), &[(p(x), "X")], none, none).as_deref(),
            Some("you're connected to X already: enter it from here")
        );
        assert_eq!(
            in_already(p(z), Some((p(z), "Z")), &[(p(x), "X")], none, none).as_deref(),
            Some("you're in Z already")
        );
        assert_eq!(
            in_already(Mark::default(), Some((Mark::default(), "Z")), none, none, none),
            None,
            "a card with no pin and no line names no domain"
        );
        let later = Pin { epoch: 4, ..x };
        assert_eq!(
            in_already(p(later), None, &[(p(x), "X")], none, none),
            None,
            "another epoch's pin misses on a card with no line: the inviter refuses"
        );
        // (B6) A connect still joining counts too.
        assert_eq!(
            in_already(p(y), Some((p(z), "Z")), &[(p(x), "X")], &[(p(y), "Y")], none).as_deref(),
            Some("you're connecting to Y already")
        );
        // (Tier 2 run 49947511863) The card names the session's line while its pin has moved on an epoch.
        let x_now = Mark { line: Some([7; 32]), pin: Some(x), through: None };
        let z_now = Mark { line: Some([9; 32]), pin: Some(z), through: None };
        assert_eq!(
            in_already(Mark { pin: Some(later), ..x_now }, Some((z_now, "Z")), &[(x_now, "X")], none, none).as_deref(),
            Some("you're connected to X already: enter it from here"),
            "the line holds across epochs"
        );
        assert_eq!(
            in_already(Mark { line: Some([8; 32]), ..p(y) }, Some((z_now, "Z")), &[(x_now, "X")], none, none),
            None,
            "another line is another domain"
        );
        // An invite of the player a connect still joining goes through: the same session of theirs, or another.
        let via = |tag| Mark { through: Some((MemberKey([4; 32]), [tag; 4])), ..p(later) };
        let joining = Mark { pin: Some(x), ..via(1) };
        assert_eq!(
            in_already(via(1), None, none, &[(joining, "X")], none).as_deref(),
            Some("you're connecting to X already")
        );
        assert_eq!(in_already(via(2), None, none, &[(joining, "X")], none), None, "that player's other session");
        // (E1) One still being left isn't joined again until it has gone.
        assert_eq!(
            in_already(p(y), Some((p(z), "Z")), &[(p(x), "X")], none, &[(p(y), "Y")]).as_deref(),
            Some("you're still leaving Y: try again in a moment")
        );
    }

    /// (B2; @engine-architect's High) After B travels from its own domain P to A's T, the ends route by where each
    /// session is now: P's end disconnects P (B stays present in T, with P's line), and then T's end takes B back to a
    /// domain of its own (the present path), never the other way round. The row sends the ends as the callbacks do,
    /// each naming its session.
    #[test]
    fn after_a_travel_each_domains_end_goes_to_where_that_domain_is_now() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(200, free_port());
        let (spec_b, kept_b) = (spec(201, free_port()), kept());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        assert!(ask.ask(Want::Connect(at_a.into(), Some(a_key))));
        assert!(until(LIVENESS, || ask.view().connected.first().is_some_and(|c| c.ready)), "{:?}", ask.view());
        let t = ask.view().connected[0].id;
        assert!(ask.ask(Want::Enter(t)));
        assert!(
            until(LIVENESS, || ask.view().step.is_none() && ask.view().role == Some(Role::Joiner { opener: a_key })),
            "B travelled to A's domain: {:?}",
            ask.view()
        );
        let p = ask.view().connected[0].clone();
        assert!(matches!(p.role, Role::Opener { .. }), "B's own domain is the connected one: {p:?}");

        // The domain B left ends: it is disconnected, and B stays in A's.
        assert!(ask.ask(Want::Ended(p.id, End::JoinFailed, "its link closed".into())));
        assert!(until(LIVENESS, || ask.view().connected.is_empty()), "{:?}", ask.view());
        let v = ask.view();
        assert_eq!(v.failure, Some(format!("Disconnected from {}: its link closed", p.label)));
        assert_eq!(
            (v.role, kept_b.slot.world()),
            (Some(Role::Joiner { opener: a_key }), 2),
            "B is still in A's domain"
        );
        ask.dismiss();

        // The domain B is in ends: the present path takes B to a domain of its own.
        assert!(ask.ask(Want::Ended(t, End::JoinFailed, "removed by an admin".into())));
        assert!(
            until(LIVENESS, || ask.view().step.is_none() && matches!(ask.view().role, Some(Role::Opener { .. }))),
            "B opened a domain of its own: {:?}",
            ask.view()
        );
        assert_eq!(ask.view().failure.as_deref(), Some("Couldn't join: removed by an admin"));
        assert_eq!(kept_b.slot.world(), 3, "a new world of B's own");
        assert!(until(LIVENESS, || players_at(at_a) == Some(1)), "B left A's domain: {:?}", players_at(at_a));
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// Holds `me`'s next leave of its `home`, or of another domain, until the test lets go, or the leave is cut short;
    /// a test that forgets it lets go after 90 s. `(it began, let go)`.
    fn hold_leave(me: MemberKey, home: bool) -> (std::sync::mpsc::Receiver<()>, Sender<()>) {
        let (began, begins) = std::sync::mpsc::channel();
        let (go, goes) = std::sync::mpsc::channel::<()>();
        let hold = move |cut: &AtomicBool| {
            let _ = began.send(());
            let until = Instant::now() + 3 * LIVENESS;
            while !cut.load(Ordering::Acquire) && Instant::now() < until {
                if goes.recv_timeout(Duration::from_millis(5)).is_ok() {
                    return;
                }
            }
        };
        leave_gate::set(me, home, Box::new(hold));
        (begins, go)
    }

    /// (E1) A leave that takes long, as over a dead link, holds nothing up: B disconnects from A's domain, and while that
    /// leave waits, B's manager still answers (a connect there again is told that B is still leaving). B's quit then
    /// waits for the leave, and a second quit cuts it short. Red with the leave on the manager's thread: no answer until
    /// it ends.
    #[test]
    fn a_leave_under_way_holds_up_only_the_quit() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(247, free_port());
        for cut_short in [false, true] {
            assert!(until(LIVENESS, || players_at(at_a) == Some(1)), "A is alone: {:?}", players_at(at_a));
            let (spec_b, kept_b) = (spec(248 + u8::from(cut_short), free_port()), kept());
            let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
            let me = b.me.expect("B");
            let m = Manager::spawn(spec_b, kept_b, b).expect("B's manager");
            let ask = m.asker();
            assert!(ask.ask(Want::Connect(at_a.into(), Some(a_key))));
            assert!(until(LIVENESS, || ask.view().connected.first().is_some_and(|c| c.ready)), "{:?}", ask.view());
            let (begins, go) = hold_leave(me, false);
            assert!(ask.ask(Want::Disconnect(ask.view().connected[0].id)));
            begins.recv_timeout(LIVENESS).expect("the leave began");
            assert!(ask.ask(Want::Connect(at_a.into(), Some(a_key))));
            let told = until(LIVENESS, || ask.view().failure.is_some());
            let why = ask.view().failure.unwrap_or_default();
            assert!(told && why.contains("still leaving"), "the manager answers while the leave waits: {why:?}");
            let quit = std::thread::spawn(move || m.quit());
            std::thread::sleep(Duration::from_millis(700));
            assert!(!quit.is_finished(), "the quit waits for the leave under way");
            if cut_short {
                assert!(ask.ask(Want::Quit));
            } else {
                go.send(()).expect("the leave is still held");
            }
            assert!(until(LIVENESS, || quit.is_finished()), "cut short: {cut_short}: the quit ends with the leave");
            let _ = quit.join();
        }
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (E1; @neon-reviewer) B visits A's domain, disconnects from its own home, whose leave then waits as over a dead
    /// link, and goes home at once. The home opens within seconds, and it is the one that saves: it holds the home's
    /// lock and My Domain has no warning. Red with the home opened beside the one still being left.
    #[test]
    fn a_home_opened_while_it_is_still_being_left_saves() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(250, free_port());
        let mut spec_b = spec(251, free_port());
        spec_b.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec_b.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        let kept_b = kept();
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's home");
        let me = b.me.expect("B");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        let left = ask.view().line.expect("the home's line");
        travel_to(&ask, at_a, a_key);
        let home = ask.view().connected[0].id;
        let (begins, _go) = hold_leave(me, true);
        assert!(ask.ask(Want::Disconnect(home)));
        begins.recv_timeout(LIVENESS).expect("the home's leave began");
        assert!(ask.ask(Want::New));
        assert!(
            until(LIVENESS, || {
                let v = ask.view();
                v.step.is_none() && matches!(v.role, Some(Role::Opener { .. })) && v.line.is_some_and(|l| l != left)
            }),
            "B's home opened again: {:?}",
            ask.view()
        );
        assert!(store.try_lock().expect("its lock file").is_none(), "the new home holds the home's lock");
        let warned = crate::mydomain::installed().and_then(|s| s.page().status);
        assert!(!warned.as_ref().is_some_and(|w| w.contains(crate::home::LOCKED)), "My Domain warns: {warned:?}");
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
        let _ = std::fs::remove_dir_all(store.dir());
    }

    /// (B2) Travel to an id that isn't connected is refused with a line, and nothing changes. Red with the manager
    /// ignoring Travel (no line).
    #[test]
    fn travel_to_a_domain_that_isnt_connected_is_refused() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (spec_b, kept_b) = (spec(77, free_port()), kept());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        let present = ask.view().role.clone();
        assert!(ask.ask(Want::Enter(999)));
        assert!(until(LIVENESS, || ask.view().failure.is_some()), "{:?}", ask.view());
        let v = ask.view();
        assert!(v.failure.as_deref().is_some_and(|f| f.starts_with("Couldn't enter")), "{:?}", v.failure);
        assert_eq!((v.role, kept_b.slot.world()), (present, 1), "nothing changed");
        m.quit();
    }

    /// (B6) A connect held just before its `JoinReady` (a test gate on the port it dials, for up to 60 s), and B quits
    /// meanwhile: the quit returns within seconds, not when the connect's join gives up, and A never counts B. Red with
    /// the join on the manager's thread (B1): the quit waits for the held join.
    #[test]
    fn a_quit_during_a_background_connect_returns_at_once() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(202, free_port());
        let (spec_b, kept_b) = (spec(203, free_port()), kept());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b, b).expect("B's manager");
        let ask = m.asker();
        let (held, hold) = std::sync::mpsc::channel::<()>();
        let (go, release) = std::sync::mpsc::channel::<()>();
        ready_gate::set(
            at_a.port(),
            Box::new(move || {
                let _ = held.send(());
                let _ = release.recv_timeout(Duration::from_secs(60));
            }),
        );
        assert!(ask.ask(Want::Connect(at_a.into(), Some(a_key))));
        hold.recv_timeout(LIVENESS).expect("B's connect reached its JoinReady");
        let t = Instant::now();
        m.quit();
        let took = t.elapsed();
        let _ = go.send(());
        assert!(took < Duration::from_secs(20), "the quit waited for the held connect: {took:?}");
        assert!(until(LIVENESS, || players_at(at_a) == Some(1)), "A doesn't count B: {:?}", players_at(at_a));
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (B6) A connect still joining shows on the menu (`joining`), and Disconnect cancels it at once: the list is empty
    /// again and A never counts B. Red with the join on the manager's thread: nothing shows while it joins.
    #[test]
    fn a_disconnect_cancels_a_connect_that_is_still_joining() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(204, free_port());
        let (spec_b, kept_b) = (spec(205, free_port()), kept());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b, b).expect("B's manager");
        let ask = m.asker();
        let present = ask.view().role.clone();
        let (go, release) = std::sync::mpsc::channel::<()>();
        ready_gate::set(
            at_a.port(),
            Box::new(move || {
                let _ = release.recv_timeout(3 * LIVENESS);
            }),
        );
        assert!(ask.ask(Want::Connect(at_a.into(), Some(a_key))));
        assert!(
            until(LIVENESS, || ask.view().connected.first().is_some_and(|c| c.joining && !c.ready)),
            "the connect shows while it joins: {:?}",
            ask.view()
        );
        let id = ask.view().connected[0].id;
        assert!(ask.ask(Want::Disconnect(id)));
        assert!(until(LIVENESS, || ask.view().connected.is_empty()), "cancelled: {:?}", ask.view());
        let _ = go.send(());
        assert_eq!(ask.view().role, present, "B is where it was");
        assert!(until(LIVENESS, || players_at(at_a) == Some(1)), "A doesn't count B: {:?}", players_at(at_a));
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (Q10) The note's words: whole seconds floored, two domains joined with "and", one that can't catch up first;
    /// under 1 s, no figure and no mention (@neon-reviewer's retro low). Red with the note stubbed.
    #[test]
    fn the_note_says_how_far_behind_this_machine_runs_each_connected_domain() {
        let slow = |s: f64| sim::Behind { shown_s: Some(s), slow: true, cant_catch_up: false };
        let shown = sim::Behind { shown_s: Some(3.0), slow: false, cant_catch_up: false };
        let lost = sim::Behind { shown_s: Some(70.0), slow: true, cant_catch_up: true };
        assert_eq!(away_note(&[("A", shown)]), None, "shown but not slow for 5 s: no note");
        assert_eq!(away_note(&[("A", slow(4.7))]).as_deref(), Some("Behind by 4 s in A"));
        assert_eq!(
            away_note(&[("A", slow(4.7)), ("B", slow(7.2))]).as_deref(),
            Some("Behind by 4 s in A and 7 s in B")
        );
        assert_eq!(
            away_note(&[("A", slow(4.7)), ("B", lost)]).as_deref(),
            Some("B fell too far behind: disconnect and connect again · Behind by 4 s in A")
        );
        assert_eq!((behind_s(slow(4.7)), behind_s(sim::Behind::default())), (Some(4), None));
        // Under 1 s (shown from 0.5 s, and down to 0.05 s while the indicator waits to come down): never "0 s".
        assert_eq!((behind_s(slow(0.5)), behind_s(slow(0.99)), behind_s(slow(1.0))), (None, None, Some(1)));
        assert_eq!(away_note(&[("A", slow(0.7))]), None, "a recovering A under 1 s: no note");
        assert_eq!(away_note(&[("A", slow(0.2)), ("B", slow(7.2))]).as_deref(), Some("Behind by 7 s in B"));
    }

    /// (Q10) B, present in its own domain and connected to A's, runs A's 4.7 s behind (forced, as the sim would report
    /// it): the Sessions page's row shows 4 s, and B's status line ends with "Behind by 4 s in <A's domain>". When it
    /// catches up, both go. Red with the manager's poll stubbed.
    #[test]
    fn a_connected_domain_running_behind_shows_on_its_row_and_the_present_status_line() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(217, free_port());
        let (spec_b, kept_b) = (spec(218, free_port()), kept());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        assert!(ask.ask(Want::Connect(at_a.into(), Some(a_key))));
        assert!(until(LIVENESS, || ask.view().connected.first().is_some_and(|c| c.ready)), "{:?}", ask.view());
        let label = ask.view().connected[0].label.clone();
        let in_a = Role::Joiner { opener: a_key };
        let _forced = force_behind::set(in_a, sim::Behind { shown_s: Some(4.7), slow: true, cant_catch_up: false });
        assert!(until(LIVENESS, || ask.view().connected[0].behind_s == Some(4)), "the row: {:?}", ask.view().connected);
        let line = format!("Behind by 4 s in {label}");
        assert!(
            until(LIVENESS, || kept_b.status.get().is_some_and(|l| l.ends_with(&line))),
            "the present line: {:?}",
            kept_b.status.get()
        );
        drop(_forced);
        assert!(
            until(LIVENESS, || ask.view().connected[0].behind_s.is_none()
                && !kept_b.status.get().is_some_and(|l| l.contains(&line))),
            "both go as it catches up: {:?} {:?}",
            ask.view().connected,
            kept_b.status.get()
        );
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (B1) At most [`MAX_DOMAINS`] at once: a Connect past it is refused before anything is dialled, saying so.
    #[test]
    fn a_connect_past_the_most_domains_is_refused() {
        for n in 0..MAX_DOMAINS - 1 {
            assert_eq!(connect_refusal(n), None, "{n} connected");
        }
        let why = connect_refusal(MAX_DOMAINS - 1).expect("refused at the most");
        assert!(why.contains(&MAX_DOMAINS.to_string()), "{why}");
    }

    /// Waits for `ask`'s manager to be present as `role`, with no step under way.
    fn present_as(ask: &Asker, role: &Role) -> bool {
        until(LIVENESS, || {
            let v = ask.view();
            v.step.is_none() && (v.role.as_ref() == Some(role) || v.failure.is_some())
        }) && ask.view().role.as_ref() == Some(role)
    }

    /// (Domain browser M2, B8) Three domains in one process, over loopback: B, present in its own, connects to A's
    /// and C's (the most, [`MAX_DOMAINS`]); each card counts B. B travels to A's, then straight on to C's, then home:
    /// each a new world in B's frame slot, the other two connected, and both cards counting B all along (no join
    /// again). Quit leaves both.
    #[test]
    fn three_domains_at_once_travel_among_them_and_quit_leaves_them_all() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(206, free_port());
        let (c, c_key, at_c) = visible_opener(207, free_port());
        let (spec_b, kept_b) = (spec(208, free_port()), kept());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        let home = ask.view().role.clone().expect("B's own domain");
        assert!(ask.ask(Want::Connect(at_a.into(), Some(a_key))));
        assert!(ask.ask(Want::Connect(at_c.into(), Some(c_key))));
        assert!(
            until(LIVENESS, || {
                let v = ask.view();
                (v.connected.len() == 2 && v.connected.iter().all(|c| c.ready)) || v.failure.is_some()
            }),
            "both in, in the background: {:?}",
            ask.view()
        );
        assert_eq!(ask.view().failure, None);
        let counts = || (players_at(at_a), players_at(at_c));
        assert!(until(LIVENESS, || counts() == (Some(2), Some(2))), "both cards count B: {:?}", counts());
        let id_of = |role: &Role| ask.view().connected.iter().find(|c| c.role == *role).map(|c| c.id);
        let (in_a, in_c) = (Role::Joiner { opener: a_key }, Role::Joiner { opener: c_key });
        for (to, world) in [(&in_a, 2), (&in_c, 3), (&home, 4)] {
            let id = id_of(to).unwrap_or_else(|| panic!("{to:?} is connected: {:?}", ask.view()));
            assert!(ask.ask(Want::Enter(id)));
            assert!(present_as(&ask, to), "B travelled to {to:?}: {:?}", ask.view());
            let v = ask.view();
            assert_eq!(v.failure, None);
            let mut others: Vec<Role> = v.connected.iter().map(|c| c.role.clone()).collect();
            others.sort_by_key(|r| format!("{r:?}"));
            let mut want: Vec<Role> = [&home, &in_a, &in_c].into_iter().filter(|r| *r != to).cloned().collect();
            want.sort_by_key(|r| format!("{r:?}"));
            assert_eq!(others, want, "the other two are connected");
            assert_eq!(kept_b.slot.world(), world, "{to:?}'s world went into B's frame slot");
            assert_eq!(counts(), (Some(2), Some(2)), "both cards still count B: no leave, no join again");
        }
        m.quit();
        assert!(until(LIVENESS, || counts() == (Some(1), Some(1))), "B's quit left both: {:?}", counts());
        let _ = a.stop(&AtomicBool::new(false));
        let _ = c.stop(&AtomicBool::new(false));
    }

    /// My Domain opens with a script it was saved with: nobody commits it, and it runs, at the place in the order it
    /// had. The next opening finds the module this machine kept.
    #[test]
    fn a_saved_domains_scripts_start_by_themselves() {
        use pe_api::api::WorldSource;
        use pe_world::script::{Ran, tag_desc};
        let _slot = crate::spawn::test_slot::opens_sessions();
        let mut spec = spec(231, free_port());
        spec.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        let _ = std::fs::remove_dir_all(builds::build_dir(&spec.identity));
        let lamp = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../pe-logic/tests/scripts/lamp");
        let archive = pe_logic::build::pack(&lamp).expect("packs");
        let inbox = pe_replica::logic::LogicRunner::with_defaults().expect("a runner").inbox();
        let (stack, source, identity) = (inbox.thread_stack(), archive.clone(), spec.identity.clone());
        let describe = move || {
            let builder = join_builder(inbox, &identity).expect("a build service");
            builder.build(&source).expect("the lamp builds").described
        };
        let lamp = std::thread::Builder::new().stack_size(stack).spawn(describe).unwrap().join().unwrap();
        let mut home = pe_world::preset::home::starter();
        let source = pe_world::BlobRef::of(&archive);
        home.blobs.insert(source.hash, archive);
        let mut components = lamp.components;
        components.push(tag_desc(&pe_seams::Hash(source.hash)));
        components.sort_by_key(|c| c.id());
        let asset = [7; 32];
        home.scripts.scripts.push(pe_world::saved_scripts::SavedScript {
            asset,
            source,
            kind: pe_world::script::Kind::Shared,
            components,
            declared: lamp.modes,
            ran: Some(Ran { born: 7, changed: 9 }),
            by: pe_world::script::Author::LOGIC,
        });
        store.save(&home).expect("saves");
        for opening in 1..=2 {
            let kept = kept();
            let b = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), opening).expect("the home");
            let shared = kept.api.lock().unwrap_or_else(|e| e.into_inner()).clone().expect("the home's pe-api state");
            let runs = || {
                let snap = shared.wait_newer(0, Duration::ZERO).1;
                snap.modules().get(&asset).map(|m| (m.born, m.changed, m.source))
            };
            let started = until(2 * LIVENESS, || runs().is_some());
            let why = || {
                let (snap, facts) = (shared.newest(), crate::api::ApiWorld(shared.clone()).session());
                let (now, once, not) = (facts.caught_up, facts.caught_up_once, facts.scripts_not_running);
                let (idle, waits) = (snap.idle_scripts().len(), snap.pending().len());
                (snap.frame(), now, once, snap.scripts_held().is_some(), idle, waits, not)
            };
            assert!(started, "opening {opening}: it never started: {:?}", why());
            assert_eq!(runs(), Some((7, 9, source)), "opening {opening}");
            let _ = b.stop(&AtomicBool::new(false));
        }
        let _ = std::fs::remove_dir_all(store.dir());
    }

    /// The line about held scripts shows once on coming in, for its time, and goes when they start. Nothing where the player
    /// opened their home without them.
    #[test]
    fn a_domain_without_its_scripts_says_so_once() {
        use crate::held::Held;
        let (status, view, mut until) = (StatusLine::default(), Mutex::new(View::default()), None);
        let t0 = Instant::now();
        let yes = |after_crash| Held::Yes { after_crash, may_start: true };
        let mut says = |now, s: u64| {
            tell_held(&status, &view, now, &mut until, t0 + Duration::from_secs(s));
            status.warnings().into_iter().next().map(|w| w.to_string())
        };
        let crash = Some((1, true, yes(true)));
        assert!(says(crash, 0).is_some_and(|l| l.starts_with("My Domain closed unexpectedly")));
        assert!(says(crash, 14).is_some());
        assert_eq!(says(crash, 15), None);
        assert_eq!(says(crash, 16), None, "once");
        assert_eq!(says(Some((2, true, yes(false))), 20), None, "the player asked for it");
        let friend = Some((3, false, Held::Yes { after_crash: false, may_start: false }));
        assert_eq!(says(friend, 30).as_deref(), Some("Scripts aren't running here right now."));
        assert_eq!(says(Some((3, false, Held::No)), 32), None, "an admin started them");
        assert_eq!(view.lock().unwrap().scripts, (3, Held::No), "the menu reads it here");
        assert!(says(friend, 40).is_some());
        assert_eq!(says(None, 41), None, "gone with the domain");
    }

    /// A home whose last session ended soon after its script started opens with it held back, and so does one the player
    /// asks for; started again, it runs. Closed as it should, the next one starts it at once.
    #[test]
    fn my_domain_opens_without_its_scripts_after_a_crash_or_when_asked() {
        use crate::held::{Held, MARK};
        use pe_sim::FieldKind::{U32, U64};
        use pe_world::script::{STOPS_NAME, script_component_id, tag_desc};
        let _slot = crate::spawn::test_slot::opens_sessions();
        let mut spec = spec(230, free_port());
        spec.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        let mut home = pe_world::preset::home::starter();
        // The smallest script that runs: once the hold goes, it is built and started here, and the mark is there before.
        let source = "#![no_std]
pe_sdk::script!(components: [], systems: []);
";
        let archive = pe_api::builds::archive_of(source).expect("packs");
        let source = pe_world::BlobRef::of(&archive);
        home.blobs.insert(source.hash, archive);
        // What every version has: its tag, and the marks of where it is stopped.
        let v = pe_seams::Hash(source.hash);
        let field = pe_sim::FieldDesc::new;
        let fields = vec![field("step", U64, 0, 1), field("fault", U32, 8, 1), field("system", U32, 12, 1)];
        let id = script_component_id(&v, STOPS_NAME, fields.clone()).expect("an id");
        let mut components = vec![tag_desc(&v), pe_sim::ComponentDesc::new(id, STOPS_NAME, fields).expect("the marks")];
        components.sort_by_key(|c| c.id());
        home.scripts.scripts.push(pe_world::saved_scripts::SavedScript {
            asset: [7; 32],
            source,
            kind: pe_world::script::Kind::Shared,
            components,
            declared: vec![],
            ran: None,
            by: pe_world::script::Author::LOGIC,
        });
        store.save(&home).expect("saves");
        let mark = store.dir().join(MARK);
        let open =
            |how: &Start, ordinal| start(&spec, &kept(), how, &AtomicBool::new(false), ordinal).expect("the home");
        let held =
            |r: &Running| r.my_domain.as_ref().and_then(|d| d.scripts().cloned()).expect("its scripts").switch.held();
        let close = |r: Running| drop(r.stop(&AtomicBool::new(false)));

        let b = open(&Start::WithoutScripts, 1);
        assert_eq!(held(&b), Held::Yes { after_crash: false, may_start: true });
        assert!(!mark.exists(), "nothing runs");
        close(b);
        // What a crash leaves.
        std::fs::write(&mark, "").expect("a mark");
        let b = open(&Start::Open, 2);
        assert_eq!(held(&b), Held::Yes { after_crash: true, may_start: true });
        assert!(!mark.exists(), "said once");
        let scripts = b.my_domain.as_ref().and_then(|d| d.scripts().cloned()).expect("its scripts");
        // The first presses can come before the world takes changes.
        assert!(until(LIVENESS, || {
            scripts.switch.start();
            held(&b) == Held::No
        }));
        // The build has as long as in the test above: other tests may be building too.
        assert!(until(Duration::from_secs(120), || mark.exists()), "its scripts start now");
        close(b);
        assert!(!mark.exists(), "closed as it should");
        let b = open(&Start::Open, 3);
        assert_eq!(held(&b), Held::No, "the hold was for one opening");
        close(b);
        let _ = std::fs::remove_dir_all(store.dir());
    }

    /// (B8) My Domain keeps saving while it is only connected: B, present in its home, travels to A's domain; a move
    /// in the home then (its arrival marker, through the home's own pe-api, as an agent's edit would be) is in the
    /// saved home within the saver's period, while B stays in A's domain.
    #[test]
    fn my_domain_keeps_saving_while_it_is_only_connected() {
        use pe_seams::world_api::ApplyOpts;
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(209, free_port());
        let mut spec_b = spec(210, free_port());
        spec_b.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec_b.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        let kept_b = kept();
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's home");
        let world = kept_b.world.lock().unwrap_or_else(|e| e.into_inner()).clone().expect("the home's pe-api");
        let me = kept_b.api.lock().unwrap_or_else(|e| e.into_inner()).clone().and_then(|s| s.me()).expect("B");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        assert!(ask.ask(Want::Connect(at_a.into(), Some(a_key))));
        assert!(until(LIVENESS, || ask.view().connected.first().is_some_and(|c| c.ready)), "{:?}", ask.view());
        let there = ask.view().connected[0].id;
        assert!(ask.ask(Want::Enter(there)));
        let in_a = Role::Joiner { opener: a_key };
        assert!(present_as(&ask, &in_a), "B travelled to A's domain: {:?}", ask.view());
        assert!(
            until(LIVENESS, || ask.view().connected.iter().any(|c| c.home)),
            "the home stays in Present while connected: {:?}",
            ask.view()
        );
        let saved = || std::fs::read(store.dir().join(crate::home::CONTENT)).ok();
        let before = saved().expect("the home was saved as it opened");
        // The arrival marker moved, as My Domain's map moves a thing.
        let shared = kept_b.api.lock().unwrap_or_else(|e| e.into_inner()).clone().expect("the home's pe-api state");
        let snap = shared.wait_newer(0, Duration::ZERO).1;
        let marker = snap
            .content_roots(&[])
            .into_iter()
            .find(|&id| snap.name(id).as_deref() == Some(pe_world::preset::ARRIVAL))
            .expect("the home's arrival marker");
        let tx = crate::mydomain::move_tx(marker, [2.0, 3.0], crate::mydomain::ground_of(&snap));
        let mut last = None;
        let applied = until(LIVENESS, || {
            let o = world.apply(&crate::spawn::person(me), tx.clone(), &ApplyOpts::default());
            let ok = o.as_ref().is_ok_and(|o| o.refusal.is_none());
            last = Some(o);
            ok
        });
        assert!(applied, "the move went into the home while B is away: {last:?}");
        assert!(
            until(crate::home::SAVE_EVERY + LIVENESS, || saved().is_some_and(|now| now != before)),
            "the home saved the move while B is away"
        );
        crate::home::content_of(&saved().expect("saved"));
        assert_eq!(ask.view().role, Some(in_a), "B is still in A's domain");
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
        let _ = std::fs::remove_dir_all(store.dir());
    }

    /// A home that can't come back from the background is gone from the menu at once, before a fresh one opens in its
    /// place. Red before: both were listed until the manager's next pass.
    #[test]
    fn a_home_that_cant_come_back_is_listed_no_more() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (k, view) = (kept(), Mutex::new(View::default()));
        let mut home =
            start(&spec(199, free_port()), &k, &Start::Alone, &AtomicBool::new(false), 1).expect("a world alone");
        home.is_home = true;
        // Nothing left to take the presentation.
        home.sim.take().expect("its simulation").stop_within(SIM_STOP);
        let mut away = vec![(1, home)];
        show_away(&view, &k, &away, &[], &None);
        assert_eq!(view.lock().unwrap().connected.len(), 1);
        assert!(back_home(&k, &view, &mut away).is_none() && away.is_empty());
        assert!(view.lock().unwrap().connected.is_empty(), "{:?}", view.lock().unwrap().connected);
        assert!(k.away_worlds.lock().unwrap().is_empty(), "nor in My Domain's page");
    }

    /// A visit's end goes back to the player's home that still runs in the background, never to a second session of it:
    /// the second's saver is refused by the first's lock, so changes made there would be lost. B travels from its home
    /// to A's domain, and the visit ends in each way that takes a path of its own: A's domain ends it (a removal; a
    /// closing and a split come the same way, `Want::Ended`), B goes home (`Want::New`: Leave, and My Domain's Enter),
    /// and B's join to a third domain from there is cancelled. Each time B is in the home it left, with nothing else
    /// connected and no warning, and a move made there next is in the saved file. Red with a fresh session opened: two
    /// homes, "changes here won't be saved", and the move not in the file.
    #[test]
    fn a_visits_end_goes_back_to_the_home_still_running_and_saving() {
        use pe_seams::world_api::ApplyOpts;
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(241, free_port());
        // An invite nobody answers.
        let (spec_x, kept_x) = (spec(242, free_port()), kept());
        let x = start(&spec_x, &kept_x, &Start::Open, &AtomicBool::new(false), 1).expect("X's session");
        let dead = Invite::decode(x.invite().expect("X's invite")).unwrap();
        let _ = x.stop(&AtomicBool::new(false));
        let mut spec_b = spec(243, free_port());
        spec_b.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec_b.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        let kept_b = kept();
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's home");
        let me = b.me.expect("B");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        let home = ask.view().line.expect("the home's line");
        let saved = || std::fs::read(store.dir().join(crate::home::CONTENT)).ok();

        for (i, how) in ["removed", "goes home", "a cancelled join"].into_iter().enumerate() {
            // A's side of the last visit's leave is over, so the next join is a new one.
            assert!(until(LIVENESS, || players_at(at_a) == Some(1)), "{how}: A is alone: {:?}", players_at(at_a));
            ask.dismiss();
            let there = travel_to(&ask, at_a, a_key);
            let connected: Vec<_> = ask.view().connected.iter().map(|c| c.line).collect();
            assert_eq!(connected, [Some(home)], "{how}: the home runs on");
            let visit = kept_b.slot.world();
            match how {
                "removed" => {
                    let end = End::Removed(crate::join::OwnEnd::Kicked);
                    assert!(ask.ask(Want::Ended(there, end, "you were removed".into())));
                }
                "goes home" => assert!(ask.ask(Want::New)),
                _ => {
                    assert!(ask.ask(Want::Join(dead.clone())));
                    assert!(until(LIVENESS, || matches!(ask.view().step, Some(Step::Joining { .. }))), "{how}");
                    assert!(ask.ask(Want::Cancel));
                }
            }
            assert!(
                until(LIVENESS, || {
                    let v = ask.view();
                    v.step.is_none() && matches!(v.role, Some(Role::Opener { .. })) && kept_b.slot.world() > visit
                }),
                "{how}: B is in a domain of its own: {:?}",
                ask.view()
            );
            // A move in the home B is in now, through that home's own pe-api.
            let world = kept_b.world.lock().unwrap_or_else(|e| e.into_inner()).clone().expect("the home's pe-api");
            let shared = kept_b.api.lock().unwrap_or_else(|e| e.into_inner()).clone().expect("its state");
            let snap = shared.wait_newer(0, Duration::ZERO).1;
            let marker = snap
                .content_roots(&[])
                .into_iter()
                .find(|&id| snap.name(id).as_deref() == Some(pe_world::preset::ARRIVAL))
                .expect("the home's arrival marker");
            let ground = crate::mydomain::ground_of(&snap);
            let to = [2.0 + i as f64, 3.0];
            let tx = crate::mydomain::move_tx(marker, to, ground);
            let mut last = None;
            let applied = until(LIVENESS, || {
                let o = world.apply(&crate::spawn::person(me), tx.clone(), &ApplyOpts::default());
                let ok = o.as_ref().is_ok_and(|o| o.refusal.is_none());
                last = Some(o);
                ok
            });
            assert!(applied, "{how}: the move went into the home: {last:?}");
            // In the file at its new place: any other autosave changes the file too.
            let kept_it = until(crate::home::SAVE_EVERY + LIVENESS, || {
                let Some(c) = saved().map(|b| crate::home::content_of(&b)) else { return false };
                c.tops().filter_map(|t| c.top_view(t)).any(|v| {
                    let off = (v.pos[0] - to[0]).abs().max((v.pos[2] - to[1]).abs());
                    v.name == pe_world::preset::ARRIVAL && off < 1e-3
                })
            });
            let v = ask.view();
            let warned = crate::mydomain::installed().and_then(|s| s.page().status);
            let connected: Vec<_> = v.connected.iter().map(|c| (c.label.clone(), c.line == Some(home))).collect();
            assert_eq!(
                (v.line == Some(home), connected, kept_it),
                (true, Vec::new(), true),
                "{how}: (the home it left, what else is connected, the move saved); My Domain says {warned:?}"
            );
            assert!(
                !warned.is_some_and(|w| w.contains(crate::home::LOCKED)),
                "{how}: My Domain warns that the home isn't saved"
            );
        }
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
        let _ = std::fs::remove_dir_all(store.dir());
    }

    /// With a home a newer version saved, the built-ins stand in for it: a visit's end goes back to the ones still
    /// running in the background, and says again why they aren't My Domain. Red with only a saved home counting as one:
    /// each visit left another session of the built-ins running.
    #[test]
    fn a_visits_end_goes_back_to_the_built_ins_that_stand_in_for_a_newer_home() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(252, free_port());
        let mut spec_b = spec(253, free_port());
        spec_b.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec_b.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        store.load().expect("a home, with its settings");
        std::fs::write(store.dir().join(crate::home::CONTENT), crate::home::newer_home()).unwrap();
        let kept_b = kept();
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("the built-ins");
        assert_eq!(b.home_refused, Some(HOME_IS_NEWER));
        let m = Manager::spawn(spec_b, kept_b, b).expect("B's manager");
        let ask = m.asker();
        let line = ask.view().line.expect("the built-ins' line");
        ask.dismiss();
        let there = travel_to(&ask, at_a, a_key);
        assert!(ask.ask(Want::Ended(there, End::Removed(crate::join::OwnEnd::Kicked), "you were removed".into())));
        let back = until(LIVENESS, || {
            let v = ask.view();
            v.step.is_none() && matches!(v.role, Some(Role::Opener { .. }))
        });
        assert!(back, "B is in a domain of its own: {:?}", ask.view());
        let v = ask.view();
        assert_eq!((v.line, v.connected.len()), (Some(line), 0), "the ones it left, and nothing else running");
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
        let _ = std::fs::remove_dir_all(store.dir());
    }

    /// A join by address from a visit that dials again (A has no room at first, as in
    /// `a_join_by_address_past_the_cap_asks_again_by_itself_and_gets_in`): B's home, which ran in the background, is
    /// present only while the redial waits, and is in the background again once B is in, on the line it had all along.
    /// Red with the redial stopping the home it came back to: nothing is connected at the end.
    #[test]
    fn a_redial_from_a_visit_leaves_the_home_running_in_the_background() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (x, x_key, at_x) = visible_opener(244, free_port());
        let (a, a_key, at_a) = visible_opener(245, free_port());
        let port_b = free_port();
        let mut spec_b = spec(246, port_b);
        spec_b.preset = pe_world::preset::Preset::Home;
        let store = crate::home::Store::beside(&spec_b.identity);
        let _ = std::fs::remove_dir_all(store.dir());
        let kept_b = kept();
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's home");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        let home = ask.view().line.expect("the home's line");
        travel_to(&ask, at_x, x_key);
        let visit = kept_b.slot.world();

        struct Undo(MemberKey);
        impl Drop for Undo {
            fn drop(&mut self) {
                crate::join::FEW_BUILDERS.lock().unwrap_or_else(|e| e.into_inner()).retain(|f| f.0 != self.0);
            }
        }
        let room = Undo(a_key);
        // No room for anyone: every dial is answered busy.
        crate::join::FEW_BUILDERS.lock().unwrap_or_else(|e| e.into_inner()).push((a_key, 0));
        let (waits, go) = redial_gate::hold(port_b);
        assert!(ask.ask(Want::JoinAddress(at_a.into(), Some(a_key))));
        // B is home, its join still shown: it waits for its next dial.
        waits.recv_timeout(LIVENESS).expect("B waits for its next dial");
        let v = ask.view();
        assert!(matches!(v.step, Some(Step::Joining { .. })) && v.line == Some(home), "home while it waits: {v:?}");
        drop(room);
        drop(go);
        joined_through(&ask, a_key, "B");
        assert!(kept_b.slot.world() >= visit + 2, "the home between, then A's domain");
        assert!(
            until(LIVENESS, || ask.view().connected.iter().map(|c| c.line).eq([Some(home)])),
            "B's home runs on in the background: {:?}",
            ask.view()
        );
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
        let _ = x.stop(&AtomicBool::new(false));
        let _ = std::fs::remove_dir_all(store.dir());
    }

    /// (Domain browser M2, B8) The measurement, not a check (run with `--ignored --nocapture`): what a domain connected
    /// in the background costs its own players, and takes from the present domain, while the present domain takes
    /// every core, as VR would. X is A's domain, with C and B in it; B is present in P, a domain of its own, or in X.
    /// `PE_B8_SPIN` threads at normal priority stand in for the present domain's load all along, and their work rate
    /// shows what the rest takes. Each round goes through `PE_B8_LEVELS` (-2 lowest, -1 below normal, 0 normal, the
    /// Windows thread priority X's sim takes while in the background): B present in X for a window, then back in P with
    /// X in the background at that level for a window, so the machine's other load falls on every arm alike. Each
    /// window samples, at 10 Hz: A's and C's settle lag (their newest frame less their agreed one, in frames) and B's
    /// lag in X (A's newest frame less B's). `PE_B8_ROUNDS` rounds (3) of `PE_B8_WINDOW_S` windows (60 s), the first
    /// 10 s of each after a travel not sampled. The level is process-wide while it runs (reset at its end), so run it
    /// alone, with `PE_B8_MEASURE=1` (without it the row returns at once: candidate runs take ignored rows too).
    #[test]
    #[ignore = "a measurement (domain browser M2, B8), minutes long"]
    fn measure_a_connected_domain_under_load() {
        let env = |k: &str, d: u64| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
        // The candidate runs take every ignored row (`--include-ignored`): this one runs only when asked.
        if env("PE_B8_MEASURE", 0) != 1 {
            println!("b8: skipped (set PE_B8_MEASURE=1 to measure)");
            return;
        }
        let rounds = env("PE_B8_ROUNDS", 3);
        let levels: Vec<i32> = std::env::var("PE_B8_LEVELS")
            .unwrap_or_else(|_| "-2,-1,0".into())
            .split(',')
            .map(|l| l.trim().parse().expect("a level"))
            .collect();
        let window = Duration::from_secs(env("PE_B8_WINDOW_S", 60));
        let settle = Duration::from_secs(10);
        // The level is process-wide: put back however the measurement ends, so other rows' background sims keep
        // normal priority (@engine-architect).
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                crate::world::BACKGROUND_LEVEL.store(i32::MIN, Ordering::Relaxed);
            }
        }
        let _reset = Reset;
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get() as u64);
        let spin = env("PE_B8_SPIN", cores);
        let _slot = crate::spawn::test_slot::opens_sessions();
        let api = |k: &Kept| k.api.lock().unwrap_or_else(|e| e.into_inner()).clone().expect("a running session");
        // X: A opens it, C joins it.
        let kept_a = kept();
        let a = start(&spec(214, free_port()), &kept_a, &Start::Open, &AtomicBool::new(false), 1).expect("A");
        let join = |seed: u8, k: &Kept, spec: &Spec| {
            let invite = a.current_invite().expect("A's invite");
            let r = start(spec, k, &Start::Join(invite), &AtomicBool::new(false), 2).expect("a join");
            assert!(until(LIVENESS, || !r.importing()), "{seed}'s world is in");
            r
        };
        let kept_c = kept();
        let c = join(215, &kept_c, &spec(215, free_port()));
        // B: present in P, its own, and connected to X as a Connect would be.
        let (spec_b, kept_b) = (spec(216, free_port()), kept());
        let mut b_p = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own domain");
        let kept_bx = kept_b.away();
        let mut b_x = join(216, &kept_bx, &spec_b.away());
        let (sa, sc, sb) = (api(&kept_a), api(&kept_c), api(&kept_bx));
        let newest = |s: &crate::api::ApiShared| s.wait_newer(0, Duration::ZERO).1.frame().0 as i64;
        let agreed = |s: &crate::api::ApiShared| s.agreed_snapshot().frame().0 as i64;
        // The present domain's load: busy threads at normal priority, all along.
        let stop = Arc::new(AtomicBool::new(false));
        // The spinners' work done, in batches: what the connected domain takes from the present one shows as less.
        let done = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let spinners: Vec<_> = (0..spin)
            .map(|_| {
                let (stop, done) = (stop.clone(), done.clone());
                std::thread::spawn(move || {
                    let mut x = 0u64;
                    while !stop.load(Ordering::Relaxed) {
                        for i in 0..10_000u64 {
                            x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(i));
                        }
                        done.fetch_add(1, Ordering::Relaxed);
                    }
                    x
                })
            })
            .collect();
        println!("b8: {cores} cores, {spin} spinners, {rounds} rounds through levels {levels:?}, {window:?} windows");
        // One window: the 50th, 90th percentile and largest of each series, in frames (60 Hz: 16.7 ms each).
        type Spread = [i64; 3];
        let spread = |mut v: Vec<i64>| -> Spread {
            v.sort_unstable();
            let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
            [at(0.5), at(0.9), *v.last().expect("samples")]
        };
        let sample = || -> ([Spread; 3], u64) {
            std::thread::sleep(settle);
            let (mut la, mut lc, mut lb) = (Vec::new(), Vec::new(), Vec::new());
            let (from, t0) = (done.load(Ordering::Relaxed), Instant::now());
            let end = Instant::now() + window - settle;
            while Instant::now() < end {
                la.push(newest(&sa) - agreed(&sa));
                lc.push(newest(&sc) - agreed(&sc));
                lb.push(newest(&sa) - newest(&sb));
                std::thread::sleep(Duration::from_millis(100));
            }
            let rate = (done.load(Ordering::Relaxed) - from) as f64 / t0.elapsed().as_secs_f64();
            ([spread(la), spread(lc), spread(lb)], rate as u64)
        };
        // Per level: each away window less the present one before it (settle p50 and p90 for A, C, B; spinner rate).
        let mut rows: Vec<(i32, [[i64; 2]; 3], i64)> = Vec::new();
        for round in 0..rounds {
            for &level in &levels {
                enter(&kept_b, &mut b_p, &mut b_x).expect("B enters X");
                let (present, present_rate) = sample();
                println!(
                    "b8: round {round} present     A settle {:?} C {:?} B behind {:?} spin {present_rate}/s",
                    present[0], present[1], present[2]
                );
                crate::world::BACKGROUND_LEVEL.store(level, Ordering::Relaxed);
                enter(&kept_b, &mut b_x, &mut b_p).expect("B enters P again");
                let (away, away_rate) = sample();
                println!(
                    "b8: round {round} away at {level:>2} A settle {:?} C {:?} B behind {:?} spin {away_rate}/s",
                    away[0], away[1], away[2]
                );
                let d = |i: usize| [away[i][0] - present[i][0], away[i][1] - present[i][1]];
                rows.push((level, [d(0), d(1), d(2)], away_rate as i64 - present_rate as i64));
            }
        }
        for &level in &levels {
            let at: Vec<_> = rows.iter().filter(|r| r.0 == level).collect();
            let fmt = |i: usize| at.iter().map(|r| format!("{:+}/{:+}", r.1[i][0], r.1[i][1])).collect::<Vec<_>>();
            let rate: Vec<String> = at.iter().map(|r| format!("{:+}", r.2)).collect();
            println!(
                "b8: level {level:>2}, away less present: A settle p50/p90 {:?}; C {:?}; B behind {:?}; spin/s {:?}",
                fmt(0),
                fmt(1),
                fmt(2),
                rate
            );
        }
        stop.store(true, Ordering::Relaxed);
        for t in spinners {
            let _ = t.join();
        }
        let report = b_x.stop(&AtomicBool::new(false));
        println!("b8: B's X sim at the end: {:?} ticks", report.stats.map(|s| s.ticks));
        let _ = b_p.stop(&AtomicBool::new(false));
        let _ = c.stop(&AtomicBool::new(false));
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (B8) A Join while connected elsewhere: B, present in its own domain and connected to A's, joins C's by its
    /// address. B is present in C's, A's stays connected (A's card still counts B), and B's own domain, the one it
    /// was present in, is left as a Join always leaves it.
    #[test]
    fn a_join_while_connected_elsewhere_keeps_the_connected_domain() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, a_key, at_a) = visible_opener(211, free_port());
        let (c, c_key, at_c) = visible_opener(212, free_port());
        let (spec_b, kept_b) = (spec(213, free_port()), kept());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        assert!(ask.ask(Want::Connect(at_a.into(), Some(a_key))));
        assert!(until(LIVENESS, || ask.view().connected.first().is_some_and(|c| c.ready)), "{:?}", ask.view());
        assert!(ask.ask(Want::JoinAddress(at_c.into(), Some(c_key))));
        let in_c = Role::Joiner { opener: c_key };
        assert!(present_as(&ask, &in_c), "B joined C's domain: {:?}", ask.view());
        let v = ask.view();
        assert_eq!(v.failure, None);
        assert_eq!(v.connected.iter().map(|c| c.role.clone()).collect::<Vec<_>>(), [Role::Joiner { opener: a_key }]);
        assert_eq!(kept_b.slot.world(), 2, "C's world went into B's frame slot");
        let counts = || (players_at(at_a), players_at(at_c));
        assert!(until(LIVENESS, || counts() == (Some(2), Some(2))), "both cards count B: {:?}", counts());
        m.quit();
        assert!(until(LIVENESS, || counts() == (Some(1), Some(1))), "B's quit left both: {:?}", counts());
        let _ = a.stop(&AtomicBool::new(false));
        let _ = c.stop(&AtomicBool::new(false));
    }

    /// Joins at n >= 3 (@item:primordial-engine/pe-app-pe-net-joins-at-n-3-every-member-accepts-a), four sessions in
    /// one process over loopback: A opens, B joins by A's invite, C by the fresh invite that replaced it once B was in,
    /// then D by A's address. Each joiner's welcome names every member, and its clock needs samples from two thirds of
    /// them (transport.md 5.4), so the members other than A must take its dial: each holds it until A introduces it
    /// (6.7), then admits it. Every joiner ends in A's session, A's card counts four players, every member's link to
    /// every later one is up, and every world holds every player's hands. Red with the members ignoring introductions:
    /// a joiner's held dial still answers clock pings, so its join completes through A, but the other members' links
    /// to it never come up. Red without the members' taking (main before it): C's clock never converges. Red with any
    /// member's refusal ending a joiner's wait for its welcome (main before it): D, reading its welcome late, fails on
    /// B's refusal of its early dial.
    #[test]
    fn a_third_and_fourth_player_join_and_every_member_takes_their_links() {
        four_players(175, false);
    }

    /// Both early dials expire, and A has no image for D. D must get its world from B or C.
    #[test]
    fn a_fourth_player_imports_from_a_backup_after_both_early_dials_expire() {
        four_players(185, true);
    }

    fn four_players(seed: u8, backup: bool) {
        use pe_world::components::Visibility;
        let _slot = crate::spawn::test_slot::opens_sessions();
        let port_a = free_port();
        let (mut spec_a, kept_a) = (spec(seed, port_a), kept());
        spec_a.preset = pe_world::preset::Preset::Plane;
        let a = start(&spec_a, &kept_a, &Start::Open, &AtomicBool::new(false), 1).expect("A's session");
        let a_key = a.me.expect("A's member");
        let at_a = SocketAddr::from(([127, 0, 0, 1], port_a));
        let joined = |ask: &Asker, who: &str| {
            assert!(
                until(Duration::from_secs(90), || {
                    let v = ask.view();
                    v.step.is_none() && (matches!(v.role, Some(Role::Joiner { .. })) || v.failure.is_some())
                }),
                "{who}'s join ended: {:?}",
                ask.view()
            );
            let v = ask.view();
            assert_eq!((v.role, v.failure), (Some(Role::Joiner { opener: a_key }), None), "{who} joined A's session");
        };
        let player = |seed: u8| {
            let (spec, kept) = (spec(seed, free_port()), kept());
            let own = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 1).expect("its own session");
            let m = Manager::spawn(spec, kept.clone(), own).expect("its manager");
            (m, kept)
        };
        // B, by A's invite.
        let first = Invite::decode(a.invite().expect("A's invite")).unwrap();
        assert_eq!(a.current_invite().map(|i| i.id), Some(first.id), "the first invite is the current one");
        let (mb, kept_b) = player(seed + 1);
        assert!(mb.asker().ask(Want::Join(first.clone())));
        joined(&mb.asker(), "B");
        // B is in, so that invite is used and a fresh one replaced it: at the end of A's side of B's join, a final cut
        // after B's import, so C's hello with it can't meet B's join still running.
        assert!(
            until(LIVENESS, || a.current_invite().is_some_and(|i| i.id != first.id)),
            "a fresh invite once B is in"
        );
        let fresh = a.current_invite().unwrap();
        // C, by the fresh invite, made in the epoch after B's join.
        let (mc, kept_c) = player(seed + 2);
        assert!(mc.asker().ask(Want::Join(fresh)));
        joined(&mc.asker(), "C");
        let api = |k: &Kept| k.api.lock().unwrap_or_else(|e| e.into_inner()).clone().expect("a running session");
        let key = |k: &Kept| api(k).me().expect("a player");
        // C has just joined, so under load it may have no verified cut yet when A introduces D, and then it can't
        // tell whether A is an admin (tier 2's unix runs, @world-chunks' WSL runs). Made certain here: C can't tell
        // for 2 s after its first introduction, and B never can, so B takes D's link only once D is a member there,
        // or when D dials it again. In the backup case both stay blind.
        let blind = [(key(&kept_c), (!backup).then_some(Duration::from_secs(2))), (key(&kept_b), None)];
        crate::net::BLIND.lock().unwrap_or_else(|e| e.into_inner()).extend(blind);
        // Taken off again however the test ends, a panic included (@world-chunks' L1).
        struct Unblind(Vec<MemberKey>);
        impl Drop for Unblind {
            fn drop(&mut self) {
                crate::net::BLIND.lock().unwrap_or_else(|e| e.into_inner()).retain(|b| !self.0.contains(&b.0));
            }
        }
        let _unblind = Unblind(blind.iter().map(|b| b.0).collect());
        // D, by A's address, once A's admin opens it to the LAN (pressed again if pe-api refuses under load).
        let access = a.access.as_ref().expect("A's access handle");
        access.set(Visibility::Lan);
        assert!(
            until(Duration::from_secs(60), || {
                if access.status().joinable.is_some_and(|s| s.contains("refused")) {
                    access.set(Visibility::Lan);
                }
                crate::address::query(at_a, Duration::from_millis(300))
                    .is_ok_and(|f| f.card.players == 3 && f.card.not_joinable.is_none())
            }),
            "A's card answers with three players, joinable: {:?}",
            access.status()
        );
        let (md, kept_d) = player(seed + 3);
        // D reads its welcome late, as a join thread starved under load does: by then B, which can't tell A is an
        // admin, has held D's early dial for HOLD and refused it, and that refusal sits behind the welcome. Only a
        // refusal from A ends D's wait for its welcome; B's is dialled past (its failure on a loaded machine, with the
        // inviter's message "this session takes no join from this key now" for D's dial again).
        let late = (key(&kept_d), crate::net::HOLD + Duration::from_secs(4));
        crate::net::LATE_WELCOME.lock().unwrap_or_else(|e| e.into_inner()).push(late);
        struct OnTime(MemberKey);
        impl Drop for OnTime {
            fn drop(&mut self) {
                crate::net::LATE_WELCOME.lock().unwrap_or_else(|e| e.into_inner()).retain(|l| l.0 != self.0);
            }
        }
        let _on_time = OnTime(late.0);
        struct RestoreImage;
        impl Drop for RestoreImage {
            fn drop(&mut self) {
                *crate::sim::REFUSE_IMAGE.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
        }
        let _restore = backup.then(|| {
            *crate::sim::REFUSE_IMAGE.lock().unwrap_or_else(|e| e.into_inner()) = Some((a_key, late.0));
            RestoreImage
        });
        let asked = Instant::now();
        assert!(md.asker().ask(Want::JoinAddress(at_a.into(), Some(a_key))));
        joined(&md.asker(), "D");
        assert!(
            until(LIVENESS, || {
                crate::address::query(at_a, Duration::from_millis(300)).is_ok_and(|f| f.card.players == 4)
            }),
            "A's card counts four players"
        );
        // Every member's link to every later one is up: a direct link, not only the cuts A relays. Read on the earlier
        // member's side, where only pe-net's `LinkUp` adds a key (a joiner starts with every member listed).
        let here = |k: &Kept| api(k).here();
        let (b_key, c_key, d_key) = (key(&kept_b), key(&kept_c), key(&kept_d));
        let started = Instant::now();
        for (who, k, later) in
            [("A", &kept_a, vec![b_key, c_key, d_key]), ("B", &kept_b, vec![c_key, d_key]), ("C", &kept_c, vec![d_key])]
        {
            // On a timeout, every member's links and how long the wait ran: a link still coming up (load) reads
            // apart from one that never started (a race).
            assert!(
                until(LIVENESS, || later.iter().all(|m| here(k).contains(m))),
                "{who}'s links up: {:?}, of {:?}; after {:?}, every member's: A {:?}, B {:?}, C {:?}, D {:?}",
                here(k),
                later,
                started.elapsed(),
                here(&kept_a),
                here(&kept_b),
                here(&kept_c),
                here(&kept_d)
            );
        }
        // Every player's hands in every joiner's world: each came from the cut that admitted it, and the earlier ones
        // applied the later `Admit`s.
        let hands = |slot: &FrameSlot| {
            slot.newest_current().map_or(0, |v| {
                v.objects.iter().filter_map(|o| o.hand_of.map(|h| h.0)).collect::<std::collections::BTreeSet<_>>().len()
            })
        };
        for (who, k) in [("B", &kept_b), ("C", &kept_c), ("D", &kept_d)] {
            assert_eq!(k.slot.world(), 2, "A's world is {who}'s world 2");
            assert!(world_holds(&k.slot, 4, who, asked), "{who}'s world: {} players' hands", hands(&k.slot));
        }
        md.quit();
        mc.quit();
        mb.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// A player with a session of its own and its manager, and the port its sessions listen on.
    fn member(seed: u8) -> (Manager, Kept, u16) {
        let port = free_port();
        let (spec, kept) = (spec(seed, port), kept());
        let own = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 1).expect("its own session");
        let m = Manager::spawn(spec, kept.clone(), own).expect("its manager");
        (m, kept, port)
    }

    /// Waits for `ask`'s join through `through` to end, and checks it got in.
    fn joined_through(ask: &Asker, through: MemberKey, who: &str) {
        let asked = Instant::now();
        assert!(
            until(LIVENESS, || {
                let v = ask.view();
                v.step.is_none() && (matches!(v.role, Some(Role::Joiner { .. })) || v.failure.is_some())
            }),
            "{who}'s join ended: {:?}",
            ask.view()
        );
        let v = ask.view();
        assert_eq!((v.role, v.failure), (Some(Role::Joiner { opener: through }), None), "{who} got in");
        println!("{who} got in {:.1} s after its join was asked", asked.elapsed().as_secs_f64());
    }

    /// The card at `port` on loopback, if it shows `players` players and joinable.
    fn card_shows(port: u16, players: u16) -> Option<pe_net_crypto::status::StatusCard> {
        crate::address::query(SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(300))
            .ok()
            .map(|f| f.card)
            .filter(|c| c.players == players && c.not_joinable.is_none())
    }

    /// The players' hands in the newest world `slot` holds.
    fn hands_in(slot: &FrameSlot) -> usize {
        slot.newest_current().map_or(0, |v| {
            v.objects.iter().filter_map(|o| o.hand_of.map(|h| h.0)).collect::<std::collections::BTreeSet<_>>().len()
        })
    }

    /// Opens A's session (the plane) to the LAN and waits for its card, alone and joinable.
    fn open_on_the_lan(seed: u8) -> (Running, Kept, u16) {
        use pe_world::components::Visibility;
        let port = free_port();
        let (mut spec_a, kept_a) = (spec(seed, port), kept());
        spec_a.preset = pe_world::preset::Preset::Plane;
        let a = start(&spec_a, &kept_a, &Start::Open, &AtomicBool::new(false), 1).expect("A's session");
        let access = a.access.as_ref().expect("A's access handle");
        access.set(Visibility::Lan);
        assert!(
            until(Duration::from_secs(60), || {
                if access.status().joinable.is_some_and(|s| s.contains("refused")) {
                    access.set(Visibility::Lan);
                }
                card_shows(port, 1).is_some()
            }),
            "A's card answers, alone and joinable: {:?}",
            access.status()
        );
        // Only an admin lets others in, and these players know nobody.
        change_rules(&a, pe_seams::SetMatrix::Cell { row: pe_seams::Row::Stranger, role: pe_seams::ADMIN_ROLE });
        (a, kept_a, port)
    }

    fn loopback(port: u16) -> crate::address::Target {
        SocketAddr::from(([127, 0, 0, 1], port)).into()
    }

    fn key_of(k: &Kept) -> MemberKey {
        let api = k.api.lock().unwrap_or_else(|e| e.into_inner()).clone().expect("a running session");
        api.me().expect("a player")
    }

    /// No member is the session's host (the user, 11-30: "there is no host"): every member can be joined through, and
    /// a session stays joinable while anyone is in it. B joins A by address; B's own address then answers with the same
    /// domain, and C joins through B with A still in. A leaves; B and C play on, and D joins through C. Red on main
    /// 1c2b1f78 (only the machine that started the session ran an inviter): B's address never answers.
    #[test]
    fn any_member_can_be_joined_through_and_the_session_outlives_the_one_that_started_it() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, _kept_a, port_a) = open_on_the_lan(111);
        let a_key = a.me.expect("A's member");
        let label = card_shows(port_a, 1).expect("A's card").label;
        // B, through A.
        let (mb, kept_b, port_b) = member(112);
        assert!(mb.asker().ask(Want::JoinAddress(loopback(port_a), Some(a_key))));
        joined_through(&mb.asker(), a_key, "B");
        let b_key = key_of(&kept_b);
        // B answers at its own address: the same domain, by the same name, two players, joinable.
        let mut b_card = None;
        let b_answers = until(LIVENESS, || {
            b_card = card_shows(port_b, 2);
            b_card.is_some()
        });
        assert!(b_answers, "B's card, two players and joinable");
        let b_card = b_card.unwrap();
        assert_eq!((b_card.label.as_str(), b_card.key), (label.as_str(), b_key.0), "B's card: A's domain, signed by B");
        // C, through B, with A still in.
        let (mc, kept_c, port_c) = member(113);
        assert!(mc.asker().ask(Want::JoinAddress(loopback(port_b), Some(b_key))));
        joined_through(&mc.asker(), b_key, "C");
        let c_key = key_of(&kept_c);
        assert!(until(LIVENESS, || card_shows(port_a, 3).is_some()), "A counts C");
        // A leaves: B and C play on, and the session is still joinable through either.
        let _ = a.stop(&AtomicBool::new(false));
        assert!(until(LIVENESS, || card_shows(port_b, 2).is_some()), "B's card after A left");
        assert!(until(LIVENESS, || card_shows(port_c, 2).is_some()), "C's card after A left");
        // D, through C, after A left; its world holds the three players' hands, B's, C's and its own.
        let (md, kept_d, _) = member(114);
        let asked = Instant::now();
        assert!(md.asker().ask(Want::JoinAddress(loopback(port_c), Some(c_key))));
        joined_through(&md.asker(), c_key, "D");
        assert!(until(LIVENESS, || card_shows(port_b, 3).is_some()), "B counts D");
        assert!(
            world_holds(&kept_d.slot, 3, "D", asked),
            "D's world: {} ({:?})",
            hands_in(&kept_d.slot),
            md.asker().view()
        );
        md.quit();
        mc.quit();
        mb.quit();
    }

    /// Two players join at once through two different members (no member is the session's host): C through A and D
    /// through B. Both may write their `Admit` close together, and neither join minds the other's.
    /// Both end in, every card counts four, and C and D have a direct link: neither one's welcome names the other, so
    /// only A's and B's introductions say where they are (transport.md 6.7, "Joiners let in together"). Read on both
    /// sides, since neither started with the other listed.
    #[test]
    fn two_players_join_at_once_through_two_members_and_both_get_in() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, kept_a, port_a) = open_on_the_lan(121);
        let a_key = a.me.expect("A's member");
        let (mb, kept_b, port_b) = member(122);
        assert!(mb.asker().ask(Want::JoinAddress(loopback(port_a), Some(a_key))));
        joined_through(&mb.asker(), a_key, "B");
        let b_key = key_of(&kept_b);
        assert!(until(LIVENESS, || card_shows(port_b, 2).is_some()), "B's card");
        let (mc, kept_c, _) = member(123);
        let (md, kept_d, _) = member(124);
        let asked = Instant::now();
        assert!(mc.asker().ask(Want::JoinAddress(loopback(port_a), Some(a_key))));
        assert!(md.asker().ask(Want::JoinAddress(loopback(port_b), Some(b_key))));
        joined_through(&mc.asker(), a_key, "C");
        joined_through(&md.asker(), b_key, "D");
        for (who, port) in [("A", port_a), ("B", port_b)] {
            assert!(until(LIVENESS, || card_shows(port, 4).is_some()), "{who}'s card counts four");
        }
        assert!(world_holds(&kept_a.slot, 4, "A", asked), "A's world: {}", hands_in(&kept_a.slot));
        let here = |k: &Kept| k.api.lock().unwrap_or_else(|e| e.into_inner()).clone().expect("a session").here();
        let (c_key, d_key) = (key_of(&kept_c), key_of(&kept_d));
        let linked = until(LIVENESS, || here(&kept_c).contains(&d_key) && here(&kept_d).contains(&c_key));
        println!("C and D linked: {linked}, {:.1} s after their joins were asked", asked.elapsed().as_secs_f64());
        assert!(linked, "C and D have no direct link: C has {:?}, D has {:?}", here(&kept_c), here(&kept_d));
        md.quit();
        mc.quit();
        mb.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (@engine-architect, @shader-lang) Two players let in together whose import outlasts their mesh's time (cut to 5 s
    /// for C and 2 s for D here) still link: C's import is held 9 s, past D's mesh and the hold of its last dial, so only
    /// C's own mesh, timed from its first fold, can bring them together.
    #[test]
    fn two_joiners_link_though_one_s_import_outlasts_the_mesh() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, _kept_a, port_a) = open_on_the_lan(144);
        let a_key = a.me.expect("A's member");
        let ((mc, kept_c, _), (md, kept_d, _)) = (member(145), member(146));
        let (c_key, d_key) = (key_of(&kept_c), key_of(&kept_d));
        struct Undo(MemberKey, MemberKey);
        impl Drop for Undo {
            fn drop(&mut self) {
                crate::sim::HOLD_IMPORT.lock().unwrap_or_else(|e| e.into_inner()).retain(|k| *k != self.0);
                net::SHORT_MESH.lock().unwrap_or_else(|e| e.into_inner()).retain(|k| k.0 != self.0 && k.0 != self.1);
            }
        }
        let undo = Undo(c_key, d_key);
        crate::sim::HOLD_IMPORT.lock().unwrap_or_else(|e| e.into_inner()).push(c_key);
        net::SHORT_MESH
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend([(c_key, Duration::from_secs(5)), (d_key, Duration::from_secs(2))]);
        assert!(mc.asker().ask(Want::JoinAddress(loopback(port_a), Some(a_key))));
        assert!(md.asker().ask(Want::JoinAddress(loopback(port_a), Some(a_key))));
        joined_through(&mc.asker(), a_key, "C");
        joined_through(&md.asker(), a_key, "D");
        std::thread::sleep(Duration::from_secs(9));
        assert_ne!(hands_in(&kept_c.slot), 3, "C's import wasn't held: the row tests nothing");
        // Nor may C change a world that isn't there yet, as whoever opened one may from the start (pe-api's `not_ready`).
        let api = |k: &Kept| k.api.lock().unwrap_or_else(|e| e.into_inner()).clone().expect("a session");
        assert!(!api(&kept_c).was_caught_up(), "C's world counts as complete before its import");
        crate::sim::HOLD_IMPORT.lock().unwrap_or_else(|e| e.into_inner()).retain(|k| *k != c_key);
        let released = Instant::now();
        let here = |k: &Kept| k.api.lock().unwrap_or_else(|e| e.into_inner()).clone().expect("a session").here();
        let linked = until(LIVENESS, || here(&kept_c).contains(&d_key) && here(&kept_d).contains(&c_key));
        println!("C and D linked: {linked}, {:.1} s after C's import went on", released.elapsed().as_secs_f64());
        assert!(linked, "no direct link: C has {:?}, D has {:?}", here(&kept_c), here(&kept_d));
        drop(undo);
        md.quit();
        mc.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// The session closes while a player waits to dial it again: the join ends, with its reason, and the menu is free. The
    /// next dial's lookup failed with the join still shown, so the menu stayed at "joining", its buttons off. B is held there
    /// until A has closed: on a slow PC closing took longer than B's wait, and B dialled a session that was just ending.
    #[test]
    fn a_join_by_address_whose_session_closes_between_dials_ends_on_the_menu() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, _kept_a, port_a) = open_on_the_lan(163);
        let a_key = a.me.expect("A's member");
        struct Undo(MemberKey);
        impl Drop for Undo {
            fn drop(&mut self) {
                crate::join::FEW_BUILDERS.lock().unwrap_or_else(|e| e.into_inner()).retain(|f| f.0 != self.0);
            }
        }
        let _undo = Undo(a_key);
        // No room for anyone: every dial is answered busy.
        crate::join::FEW_BUILDERS.lock().unwrap_or_else(|e| e.into_inner()).push((a_key, 0));
        let (mb, _kept_b, port_b) = member(164);
        let (waits, go) = redial_gate::hold(port_b);
        assert!(mb.asker().ask(Want::JoinAddress(loopback(port_a), Some(a_key))));
        waits.recv_timeout(LIVENESS).expect("B waits for its next dial");
        let v = mb.asker().view();
        assert!(matches!(v.step, Some(Step::Joining { .. })) && v.role.is_some(), "in its own session: {v:?}");
        let _ = a.stop(&AtomicBool::new(false));
        drop(go);
        assert!(
            until(LIVENESS, || {
                let v = mb.asker().view();
                v.step.is_none() && v.failure.is_some_and(|f| f.starts_with("You can't join player "))
            }),
            "B's join ended: {:?}",
            mb.asker().view()
        );
        mb.quit();
    }

    /// (@design-reviewer; @coordinator-opus's ruling) As many as can are getting ready (one here,
    /// [`crate::join::FEW_BUILDERS`]): the next player by address is told busy, dials again by itself after 1, 2, 4 and
    /// 8 s, and gets in once there is room, with nothing asked of them. While the card said "joining" instead, the first
    /// answer ended the join.
    #[test]
    fn a_join_by_address_past_the_cap_asks_again_by_itself_and_gets_in() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, kept_a, port_a) = open_on_the_lan(147);
        let a_key = a.me.expect("A's member");
        struct Undo(MemberKey);
        impl Drop for Undo {
            fn drop(&mut self) {
                crate::join::FEW_BUILDERS.lock().unwrap_or_else(|e| e.into_inner()).retain(|f| f.0 != self.0);
            }
        }
        let _undo = Undo(a_key);
        crate::join::FEW_BUILDERS.lock().unwrap_or_else(|e| e.into_inner()).push((a_key, 1));
        let ((mc, _kept_c, port_c), (md, _kept_d, port_d)) = (member(148), member(149));
        let (at_tx, at_rx) = std::sync::mpsc::channel::<()>();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        ready_gate::set(
            port_c,
            Box::new(move || {
                let _ = at_tx.send(());
                let _ = go_rx.recv_timeout(Duration::from_secs(120));
            }),
        );
        let asked = Instant::now();
        assert!(mc.asker().ask(Want::JoinAddress(loopback(port_a), Some(a_key))));
        at_rx.recv_timeout(Duration::from_secs(90)).expect("C welcomed and at its ready");
        assert!(md.asker().ask(Want::JoinAddress(loopback(port_a), Some(a_key))));
        // Past the card's once-a-second tick and D's first dials, all with no room.
        // D's menu says all along that it is joining, and never why a dial failed. (Another line may stand there: under
        // load, that its last session left work running.)
        assert!(until(LIVENESS, || md.asker().view().step.is_some()), "D started its join");
        let watched = Instant::now();
        while watched.elapsed() < Duration::from_millis(2_500) {
            let v = md.asker().view();
            let quiet = v.failure.as_ref().is_none_or(|f| !f.contains("Couldn't join"));
            assert!(v.step.is_some() && quiet, "D still joins by itself: {:?} {:?}", v.step, v.failure);
            std::thread::sleep(Duration::from_millis(2));
        }
        // D's tries end after 15 s, which C's own way in can outlast on a slow PC: D's next wait holds until C is in.
        let (waits, go) = redial_gate::hold(port_d);
        waits.recv_timeout(LIVENESS).expect("D waits for its next dial");
        let _ = go_tx.send(());
        joined_through(&mc.asker(), a_key, "C");
        drop(go);
        joined_through(&md.asker(), a_key, "D");
        assert!(world_holds(&kept_a.slot, 3, "A", asked), "A's world: {}", hands_in(&kept_a.slot));
        md.quit();
        mc.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// Batch joins, measured (@ticket:primordial-engine/batch-joiners-admit-everyone-who-arrives-togethe): `n` players join
    /// A's session of one by A's address, `gap` apart, each from a loopback address of its own as friends in different
    /// houses are. Prints when each was in and how far apart, then checks that every world holds every player's hands and
    /// every pair has a direct link, both ways.
    ///
    /// With `hold`, the first joiner's import is held ([`crate::sim::HOLD_IMPORT`]) once it is asked for, and every other
    /// joiner must hold everyone's hands but the first one's while it still is: a player brings their body in themselves, once
    /// their world is there. An order, not a time, so a join that waits for the first one's import fails here however fast the
    /// machine is (@engine-architect).
    fn flood(seed: u8, n: usize, gap: Duration, hold: bool) {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, kept_a, port_a) = open_on_the_lan(seed);
        let a_key = a.me.expect("A's member");
        let joiners: Vec<(Manager, Kept)> = (1..=n as u8)
            .map(|i| {
                let (mut spec, kept) = (spec(seed + i, free_port()), kept());
                spec.listen.set_ip(std::net::Ipv4Addr::new(127, 0, 0, 10 + i).into());
                let own = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 1).expect("its own session");
                (Manager::spawn(spec, kept.clone(), own).expect("its manager"), kept)
            })
            .collect();
        struct Held(Option<MemberKey>);
        impl Drop for Held {
            fn drop(&mut self) {
                if let Some(k) = self.0.take() {
                    crate::sim::HOLD_IMPORT.lock().unwrap_or_else(|e| e.into_inner()).retain(|h| *h != k);
                }
            }
        }
        let first = key_of(&joiners[0].1);
        let held = Held(hold.then_some(first));
        crate::sim::HOLD_IMPORT.lock().unwrap_or_else(|e| e.into_inner()).extend(held.0);
        let started = Instant::now();
        let mut asked = Vec::new();
        for (m, _) in &joiners {
            asked.push(started.elapsed());
            assert!(m.asker().ask(Want::JoinAddress(loopback(port_a), Some(a_key))));
            std::thread::sleep(gap);
        }
        if hold {
            // Under T_join, past which the inviter gives the held join up.
            let others = until(crate::join::T_JOIN - Duration::from_secs(8), || {
                joiners[1..].iter().all(|(_, k)| hands_in(&k.slot) == n)
            });
            let hands: Vec<usize> = joiners.iter().map(|(_, k)| hands_in(&k.slot)).collect();
            println!(
                "flood of {n}: with the first joiner's import held, the others' worlds are whole: {others}, {:.1} s after \
                 the first ask; hands {hands:?}",
                started.elapsed().as_secs_f64()
            );
            assert!(others, "a joiner waited for the first one's import: hands {hands:?}");
            assert!(hands[0] < n, "the first joiner's import wasn't held: the row tests nothing");
        }
        drop(held);
        let mut took = vec![None; n];
        until(LIVENESS, || {
            for (i, (m, _)) in joiners.iter().enumerate() {
                let v = m.asker().view();
                if took[i].is_none() && v.step.is_none() && matches!(v.role, Some(Role::Joiner { .. })) {
                    took[i] = Some((started.elapsed() - asked[i]).as_secs_f64());
                }
            }
            took.iter().all(Option::is_some)
        });
        let views: Vec<_> = joiners.iter().map(|(m, _)| m.asker().view().failure).collect();
        println!("flood of {n}, {:.1} s apart: each in after {took:.1?} s; failures {views:?}", gap.as_secs_f64());
        assert!(took.iter().all(Option::is_some), "not everyone got in: {took:?}, {views:?}");
        let everyone: Vec<&Kept> = std::iter::once(&kept_a).chain(joiners.iter().map(|(_, k)| k)).collect();
        let keys: Vec<MemberKey> = everyone.iter().map(|k| key_of(k)).collect();
        for (i, k) in everyone.iter().enumerate() {
            assert!(world_holds(&k.slot, n + 1, &format!("player {i}"), started), "{} hands", hands_in(&k.slot));
        }
        let here = |k: &Kept| k.api.lock().unwrap_or_else(|e| e.into_inner()).clone().expect("a session").here();
        let missing = || -> Vec<(usize, usize)> {
            let linked: Vec<_> = everyone.iter().map(|k| here(k)).collect();
            (0..=n)
                .flat_map(|i| (0..=n).map(move |j| (i, j)))
                .filter(|(i, j)| i != j && !linked[*i].contains(&keys[*j]))
                .collect()
        };
        until(LIVENESS, || missing().is_empty());
        println!(
            "flood of {n}: every pair linked by {:.1} s; missing {:?}",
            started.elapsed().as_secs_f64(),
            missing()
        );
        assert!(missing().is_empty(), "pairs with no direct link: {:?}", missing());
        for (m, _) in joiners {
            m.quit();
        }
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// Three friends join by address at once: the other two get in while the first one's import is held, so none waits
    /// for another's whole join, and each links to every other.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "release only: four sessions")]
    fn three_players_who_join_at_once_get_in_together_and_link_to_each_other() {
        flood(233, 3, Duration::ZERO, true);
    }

    /// A full house at once: seven join a session of one.
    #[test]
    #[ignore = "run alone: eight sessions in one process, timed"]
    fn seven_players_who_join_at_once_fill_the_session() {
        flood(237, 7, Duration::ZERO, false);
    }

    /// (@engine-architect's condition) D asks a second after C, so its welcome names C, still taking the world: D's clock
    /// needs a sample from C (two thirds of {A, C}, rounded up), whose link must be up. C's import is held, and D gets in
    /// all the same.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "release only: three sessions")]
    fn a_player_who_joins_a_second_behind_another_does_not_wait_for_its_import() {
        flood(246, 2, Duration::from_secs(1), true);
    }

    /// The two-joins test's other order, made deterministic (its failure on a loaded 2-vCPU runner): D joins through B
    /// and is held at its ready while C, through A, is admitted first. C's `Admit` fails D's join no more (batch joins):
    /// D goes on from its ready and gets in.
    #[test]
    fn a_join_through_a_member_whose_session_grew_before_its_ready_goes_on_and_gets_in() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (a, kept_a, port_a) = open_on_the_lan(131);
        let a_key = a.me.expect("A's member");
        let (mb, kept_b, port_b) = member(132);
        assert!(mb.asker().ask(Want::JoinAddress(loopback(port_a), Some(a_key))));
        joined_through(&mb.asker(), a_key, "B");
        let b_key = key_of(&kept_b);
        assert!(until(LIVENESS, || card_shows(port_b, 2).is_some()), "B's card");
        let (md, _kept_d, port_d) = member(134);
        let (at_tx, at_rx) = std::sync::mpsc::channel::<()>();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        ready_gate::set(
            port_d,
            Box::new(move || {
                let _ = at_tx.send(());
                let _ = go_rx.recv_timeout(Duration::from_secs(120));
            }),
        );
        assert!(md.asker().ask(Want::JoinAddress(loopback(port_b), Some(b_key))));
        at_rx.recv_timeout(Duration::from_secs(90)).expect("D welcomed by B and at its ready");
        let (mc, _kept_c, _) = member(133);
        let asked = Instant::now();
        assert!(mc.asker().ask(Want::JoinAddress(loopback(port_a), Some(a_key))));
        joined_through(&mc.asker(), a_key, "C");
        let _ = go_tx.send(());
        joined_through(&md.asker(), b_key, "D");
        assert!(world_holds(&kept_a.slot, 4, "A", asked), "A's world: {}", hands_in(&kept_a.slot));
        md.quit();
        mc.quit();
        mb.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// Batch 8's D, made deterministic (@provenance-eng, @integrator-1): a joiner by address is held just before its
    /// `JoinReady` while another joiner, C by invite, is admitted: A's session grows between D's welcome and its
    /// ready. That fails D's join no more (batch joins): D goes on from its ready and gets in.
    #[test]
    fn a_join_by_address_whose_session_grew_before_its_ready_goes_on_and_gets_in() {
        use pe_world::components::Visibility;
        let _slot = crate::spawn::test_slot::opens_sessions();
        let port_a = free_port();
        let (mut spec_a, kept_a) = (spec(91, port_a), kept());
        spec_a.preset = pe_world::preset::Preset::Plane;
        let a = start(&spec_a, &kept_a, &Start::Open, &AtomicBool::new(false), 1).expect("A's session");
        let a_key = a.me.expect("A's member");
        let at_a = SocketAddr::from(([127, 0, 0, 1], port_a));
        let manager = |seed: u8, port: u16| {
            let (spec, kept) = (spec(seed, port), kept());
            let own = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 1).expect("its own session");
            Manager::spawn(spec, kept, own).expect("its manager")
        };
        let joined = |ask: &Asker, who: &str| {
            assert!(
                until(Duration::from_secs(90), || {
                    let v = ask.view();
                    v.step.is_none() && (matches!(v.role, Some(Role::Joiner { .. })) || v.failure.is_some())
                }),
                "{who}'s join ended: {:?}",
                ask.view()
            );
            let v = ask.view();
            assert_eq!((v.role, v.failure), (Some(Role::Joiner { opener: a_key }), None), "{who} joined A's session");
        };
        // A open to the LAN, pressed again if pe-api refuses the change under load, as in J's test.
        let access = a.access.as_ref().expect("A's access handle");
        access.set(Visibility::Lan);
        assert!(
            until(Duration::from_secs(60), || {
                if access.status().joinable.is_some_and(|s| s.contains("refused")) {
                    access.set(Visibility::Lan);
                }
                crate::address::query(at_a, Duration::from_millis(300))
                    .is_ok_and(|f| f.card.players == 1 && f.card.not_joinable.is_none())
            }),
            "A's card answers, joinable: {:?}",
            access.status()
        );
        // D, by address, held at its first ready until C is in.
        let port_d = free_port();
        let (at_tx, at_rx) = std::sync::mpsc::channel::<()>();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        ready_gate::set(
            port_d,
            Box::new(move || {
                let _ = at_tx.send(());
                let _ = go_rx.recv_timeout(Duration::from_secs(120));
            }),
        );
        let md = manager(94, port_d);
        assert!(md.asker().ask(Want::JoinAddress(at_a.into(), Some(a_key))));
        at_rx.recv_timeout(Duration::from_secs(90)).expect("D welcomed and at its ready");
        // C, by A's invite, builds beside D and is admitted first: A's session grows under D's welcome. D is held
        // through C's whole join, so a loaded machine needs the session tests' `T_join` (SESSION_T_JOIN): with 30 s, C's
        // join outlasted D's while D was held, and A refused D, "the join took no step for 30 s" (@integrator-13's
        // timing-l2-p2.log).
        let mc = manager(93, free_port());
        assert!(mc.asker().ask(Want::Join(Invite::decode(a.invite().expect("A's invite")).unwrap())));
        joined(&mc.asker(), "C");
        let _ = go_tx.send(());
        joined(&md.asker(), "D");
        md.quit();
        mc.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// A join to an invite nobody answers, cancelled (design d3, test 3): B is back in a session of its own within a
    /// second, the failure says it was cancelled, and the join's network thread is gone (its port binds again).
    #[test]
    fn a_cancelled_join_to_an_invite_nobody_answers_opens_a_session_of_your_own() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (spec_a, kept_a) = (spec(151, free_port()), kept());
        let a = start(&spec_a, &kept_a, &Start::Open, &AtomicBool::new(false), 1).expect("A's session");
        let invite = Invite::decode(a.invite().expect("A's invite")).unwrap();
        let _ = a.stop(&AtomicBool::new(false));
        // A's port stays held by a socket that never answers, so a parallel test's session can't take the freed port
        // and answer B's join with another key (a local run, 2026-12-15: "peer key is not the pinned key").
        let _nobody = std::net::UdpSocket::bind(spec_a.listen).ok();
        let port = free_port();
        let (spec_b, (kept_b, voice)) = (spec(152, port), kept_with_voice());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        assert!(ask.ask(Want::Join(invite)));
        assert!(
            until(LIVENESS, || matches!(ask.view().step, Some(Step::Joining { ready: false, .. }))),
            "B is joining: {:?}",
            ask.view()
        );
        std::thread::sleep(Duration::from_millis(500));
        let asked = Instant::now();
        assert!(ask.ask(Want::Cancel), "Cancel is taken before JoinReady");
        // The cancel ends the join, never the join's timeout: its failure line comes well inside it. Then B opens a
        // session of its own, a start a loaded machine slows (over 20 s in pe-app's parallel release run,
        // @integrator-13's timing-l2-p2.log), so that wait is only a hang guard.
        assert!(
            until(JOIN_TIMEOUT / 2, || ask.view().failure.is_some()),
            "the join ended within half its timeout: {:?}",
            ask.view()
        );
        let cancelled = asked.elapsed();
        assert!(
            until(JOIN_TIMEOUT / 2, || {
                let v = ask.view();
                v.step.is_none() && matches!(v.role, Some(Role::Opener { .. }))
            }),
            "B is back in a session of its own: {:?}",
            ask.view()
        );
        let v = ask.view();
        assert!(v.failure.as_deref().is_some_and(|f| f.contains("cancelled")), "{:?}", v.failure);
        crate::out!("cancel to the join's end: {} ms", cancelled.as_millis());
        let Some(Role::Opener { warning, .. }) = v.role else { unreachable!() };
        assert_eq!(warning, None, "the join's endpoint let the port go before the new session bound it");
        // The cancel itself is quick; the rest is the new session's start.
        crate::out!("cancel to a session of its own: {} ms", asked.elapsed().as_millis());
        // Voice (AV1): B's own session handed its end over and took it back; the cancelled join handed nothing; the
        // fallback session holds voice, once.
        assert_eq!(*voice.lock().unwrap(), [true, false, true], "voice's handovers");
        m.quit();
        assert_eq!(*voice.lock().unwrap(), [true, false, true, false], "the quit took voice back");
        assert!(std::net::UdpSocket::bind(SocketAddr::from(([127, 0, 0, 1], port))).is_ok());
    }

    /// Leaving A's session and at once joining A again on the same invite (design d3, test 3, M2). While B is in it, and
    /// while its leave is under way, B's own game says so and nothing stops. After that B is refused within
    /// seconds, never at the join's timeout, with M2's message while A still counts B, or, once B's leave is final
    /// there, as an invite already used (joins at n >= 3: an invite is single-use, and A has a fresh one), and B is back
    /// in a session of its own; or, if A's app admits that fresh join, B is in. Never as "removed": a player who left
    /// isn't kicked (tier 2 run 48927258977, windows-x64).
    #[test]
    fn rejoining_a_session_just_left_is_answered_at_once() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (spec_a, kept_a) = (spec(161, free_port()), kept());
        let a = start(&spec_a, &kept_a, &Start::Open, &AtomicBool::new(false), 1).expect("A's session");
        let invite = Invite::decode(a.invite().expect("A's invite")).unwrap();
        let (spec_b, kept_b) = (spec(162, free_port()), kept());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        assert!(ask.ask(Want::Join(invite.clone())));
        assert!(
            until(Duration::from_secs(60), || {
                let v = ask.view();
                v.step.is_none() && matches!(v.role, Some(Role::Joiner { .. }))
            }),
            "B joined A: {:?}",
            ask.view()
        );
        assert!(ask.ask(Want::Join(invite.clone())));
        assert!(until(LIVENESS, || ask.view().failure.is_some()), "{:?}", ask.view());
        let v = ask.view();
        assert!(v.failure.is_some_and(|f| f.starts_with("Couldn't join: you're in ")), "in it already");
        assert!(matches!(v.role, Some(Role::Joiner { .. })) && kept_b.slot.world() == 2, "nothing stopped");
        ask.dismiss();
        assert!(ask.ask(Want::New));
        let home = |v: &View| v.step.is_none() && matches!(v.role, Some(Role::Opener { .. }));
        assert!(until(Duration::from_secs(60), || home(&ask.view())), "B is in a session of its own: {:?}", ask.view());
        // At once, and again while B's own game is still leaving: the same invite names B's old membership.
        let until_said = Instant::now() + Duration::from_secs(60);
        let asked = loop {
            let asked = Instant::now();
            assert!(ask.ask(Want::Join(invite.clone())));
            assert!(
                until(LIVENESS, || {
                    let v = ask.view();
                    let refused = v.failure.is_some() && matches!(v.role, Some(Role::Opener { .. }));
                    v.step.is_none() && (refused || matches!(v.role, Some(Role::Joiner { .. })))
                }),
                "the rejoin ended: {:?}",
                ask.view()
            );
            if !ask.view().failure.is_some_and(|f| f.contains("you're still leaving ")) {
                break asked;
            }
            assert!(Instant::now() < until_said, "the leave never ended");
            ask.dismiss();
            std::thread::sleep(Duration::from_millis(20));
        };
        let took = asked.elapsed();
        let v = ask.view();
        crate::out!("rejoin answered in {} ms: {:?}", took.as_millis(), v.failure);
        match &v.failure {
            // Which of the three it is depends on when B's `Leave` folds in at A: before it, A still counts B; after
            // it, B's join is a fresh one, admitted or refused for a join's own reasons (the used invite). A player who
            // left is never told "removed" (@coordinator-opus' ruling; pe-net spares a join under way, `drop_link`).
            Some(f) => {
                assert!(!f.contains(pe_net::lifecycle::REMOVED), "a player who left is never told removed: {f}");
                assert!(
                    f.contains("still counts you as a player") || f.contains(crate::join::INVITE_USED),
                    "M2's message, or the used invite's: {f}"
                );
                assert!(!f.contains("  "), "one sentence after another: {f}");
                assert!(matches!(v.role, Some(Role::Opener { .. })), "back in a session of its own: {:?}", v.role);
            }
            None => assert!(matches!(v.role, Some(Role::Joiner { .. }))),
        }
        assert!(took < JOIN_TIMEOUT / 2, "not a wait for the join's timeout: {took:?}");
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// B in A's session, and an invite nobody answers: a join to it would wait for the join's timeout (300 s).
    fn joined_with_a_dead_invite(seed: u8) -> (Manager, Asker, Kept, Invite, Running, VoiceLog) {
        let (spec_x, kept_x) = (spec(seed, free_port()), kept());
        let x = start(&spec_x, &kept_x, &Start::Open, &AtomicBool::new(false), 1).expect("X's session");
        let dead = Invite::decode(x.invite().expect("X's invite")).unwrap();
        let _ = x.stop(&AtomicBool::new(false));
        let (spec_a, kept_a) = (spec(seed + 1, free_port()), kept());
        let a = start(&spec_a, &kept_a, &Start::Open, &AtomicBool::new(false), 1).expect("A's session");
        let invite = Invite::decode(a.invite().expect("A's invite")).unwrap();
        let (spec_b, (kept_b, voice)) = (spec(seed + 2, free_port()), kept_with_voice());
        let b = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("B's own session");
        let m = Manager::spawn(spec_b, kept_b.clone(), b).expect("B's manager");
        let ask = m.asker();
        assert!(ask.ask(Want::Join(invite)));
        // Until the join ends, joined or failed: it has its own bounds, so the join's timeout is only a hang guard (a
        // 60 s bound ran out under pe-app's parallel release run, @integrator-13's timing-l2-p2.log).
        until(JOIN_TIMEOUT, || {
            let v = ask.view();
            v.step.is_none() && (matches!(v.role, Some(Role::Joiner { .. })) || v.failure.is_some())
        });
        let v = ask.view();
        assert!(v.step.is_none() && matches!(v.role, Some(Role::Joiner { .. })), "B joined A: {v:?}");
        (m, ask, kept_b, dead, a, voice)
    }

    /// A Quit pressed right after a Join, while the manager leaves the old session for it, ends the manager within
    /// the leave's bound and starts nothing: no join, no session of its own (@design-reviewer's M1). Without the sticky
    /// quit the join to the dead invite would hold the quit until it gave up ([`net::NO_ANSWER`]).
    #[test]
    fn a_quit_while_a_join_leaves_ends_the_manager_and_dials_nobody() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (m, ask, kept_b, dead, a, voice) = joined_with_a_dead_invite(191);
        let world = kept_b.slot.world();
        let asked = Instant::now();
        assert!(ask.ask(Want::Join(dead)));
        assert!(ask.ask(Want::Quit));
        m.quit();
        let took = asked.elapsed();
        assert!(took < crate::leave::MAX_WAIT + Duration::from_secs(1), "the quit waited {took:?}");
        assert_eq!(kept_b.slot.world(), world, "no session started after the quit");
        // Voice (AV1): B's own session and B in A's each handed voice over and took it back, and nothing after: the
        // voice thread holds no end, so the mic is closed.
        assert_eq!(*voice.lock().unwrap(), [true, false, true, false], "voice's handovers");
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// A Cancel pressed right after a Join, while the manager leaves the old session for it, cancels the join: B opens
    /// a session of its own within seconds, and the menu says the join was cancelled (@design-reviewer's M1).
    #[test]
    fn a_cancel_while_a_join_leaves_opens_a_session_of_your_own() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let (m, ask, _, dead, a, _) = joined_with_a_dead_invite(195);
        let asked = Instant::now();
        assert!(ask.ask(Want::Join(dead)));
        assert!(ask.ask(Want::Cancel));
        // As in the cancelled join above: the cancel shows within half the join's timeout (a join to the dead invite
        // would wait all of it), and the session of B's own that follows has a hang guard, not a bound (it was still
        // opening at 20 s in pe-app's parallel release run, @integrator-13's timing-l2-p2.log).
        assert!(
            until(JOIN_TIMEOUT / 2, || ask.view().failure.as_deref().is_some_and(|f| f.contains("cancelled"))),
            "the join was cancelled: {:?}",
            ask.view()
        );
        crate::out!("cancel while leaving, to its failure line: {} ms", asked.elapsed().as_millis());
        assert!(
            until(JOIN_TIMEOUT / 2, || {
                let v = ask.view();
                v.step.is_none() && matches!(v.role, Some(Role::Opener { .. }))
            }),
            "B is in a session of its own: {:?}",
            ask.view()
        );
        let v = ask.view();
        assert!(v.failure.as_deref().is_some_and(|f| f.contains("cancelled")), "{:?}", v.failure);
        m.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// M2's refusals read as M2's message; others don't.
    #[test]
    fn both_welcome_refusals_of_a_member_still_counted_read_as_m2() {
        assert!(still_counted("this machine is a member already"));
        assert!(still_counted("its members are not the ones the invite pins (epoch 0)"));
        assert!(still_counted("refused: NotAdmitted: not admitted: the players changed since the invite was made"));
        assert!(!still_counted("the inviter is not among its members"));
    }

    /// D's failure in batch 8 (@provenance-eng): a join by address refused because the opener's players changed between
    /// its welcome and its `Admit` dials again, at most ADDRESS_REDIALS times; any other failure doesn't.
    #[test]
    fn a_join_by_address_refused_as_the_players_changed_dials_again_a_few_times() {
        let changed = format!("Couldn't join: {}", counted_still());
        assert!(changed.contains(STILL_COUNTED_MARK), "the mark is in counted_still's line");
        assert!(still_counted(&format!("refused: NotAdmitted: not admitted: {}", crate::join::PLAYERS_CHANGED)));
        let again = |f: Option<&str>, changed| dial_again_by_address(f, Redials { changed, busy: 0 }).is_some();
        for n in 0..ADDRESS_REDIALS {
            assert!(again(Some(&changed), n), "dial {n}");
        }
        assert!(!again(Some(&changed), ADDRESS_REDIALS), "bounded");
        let dropped = "Couldn't join: couldn't join the session: refused: the inviter's link closed";
        assert!(again(Some(dropped), 0), "a link dropped before it got in: J's D under load");
        // A member its welcome named left meanwhile: refused, named, and it dials again.
        let after_welcome =
            |why: &str| net::NetError::Refused(format!("the inviter's link closed: NotAdmitted: {why}"));
        let said = join_failure(after_welcome(&format!("not admitted: {}", crate::join::PLAYERS_CHANGED))).0;
        assert_eq!(said, "couldn't join the session: a player there left meanwhile: join again");
        assert!(again(Some(&format!("Couldn't join: {said}")), 0), "it dials again");
        // A player who just left, whose key the session still names: its own game stops the join. The inviter's own
        // refusal reads the same.
        let refused = format!("NotAdmitted: not admitted: {}", crate::join::STILL_COUNTED);
        for e in [net::NetError::Welcome("this machine is a member already".into()), net::NetError::Refused(refused)] {
            assert_eq!(
                join_failure(e).0,
                "That session still counts you as a player. Wait a few seconds and join again."
            );
        }
        // Any other refusal after the welcome dials again as a closed link did, and says why.
        let said = join_failure(after_welcome("not admitted: this machine no longer held the epoch's certified cut")).0;
        assert!(said.contains("certified cut") && again(Some(&format!("Couldn't join: {said}")), 0), "{said}");
        assert!(!again(Some("Couldn't join: refused: NotAdmitted: not admitted: full"), 0));
        assert!(!again(None, 0), "joined");
        // As many as can are joining: asked again after 1, 2, 4 and 8 s, then the player is told.
        let busy = join_failure(net::NetError::Refused(format!("NotAdmitted: not admitted: {}", crate::join::BUSY))).0;
        let mut tried = Redials::default();
        let mut waits = Vec::new();
        while let Some((wait, now)) = dial_again_by_address(Some(&busy), tried) {
            waits.push(wait.as_secs());
            tried = now;
        }
        assert_eq!(waits, [1, 2, 4, 8], "{busy}");
        // The two causes are counted apart: four busy answers leave every try after a change, and the other way round.
        let (wait, tried) = dial_again_by_address(Some(&changed), tried).expect("a change after a busy opener");
        assert_eq!((wait, tried), (ADDRESS_REDIAL_AFTER, Redials { changed: 1, busy: 4 }));
        let spent = Redials { changed: ADDRESS_REDIALS, busy: 0 };
        assert_eq!(dial_again_by_address(Some(&busy), spent).map(|(w, _)| w.as_secs()), Some(1));
    }

    /// @shader-reviewer's M1: during a join by address's redial wait, whatever the player asks comes first and ends the
    /// redials, a Cancel included; only a quiet wait with nothing stopping it dials again.
    #[test]
    fn a_want_during_the_redial_wait_comes_first_and_ends_the_redials() {
        use std::sync::mpsc::RecvTimeoutError;
        let addr: std::net::SocketAddr = "127.0.0.1:24642".parse().unwrap();
        let redial = || Want::JoinAddress(addr.into(), None);
        assert!(matches!(after_redial_wait(Err(RecvTimeoutError::Timeout), false, redial()), RedialStep::Redial(_)));
        assert!(matches!(after_redial_wait(Ok(Want::Cancel), false, redial()), RedialStep::Handle(Want::Cancel)));
        assert!(matches!(after_redial_wait(Ok(Want::New), false, redial()), RedialStep::Handle(Want::New)));
        assert!(matches!(after_redial_wait(Err(RecvTimeoutError::Timeout), true, redial()), RedialStep::End));
        assert!(matches!(after_redial_wait(Err(RecvTimeoutError::Disconnected), false, redial()), RedialStep::Closed));
    }

    /// A quit's bound in the session tests that check it settles: [`crate::leave::MAX_WAIT`] plus 60 s, the margin the
    /// session tests' `T_join` takes for a loaded machine ([`SESSION_T_JOIN`]).
    const QUIT_WAIT: Duration = Duration::from_secs(crate::leave::MAX_WAIT.as_secs() + 60);

    /// A player's quit at n = 3 is a graceful leave (app.md 4): C's `Leave` goes out and the two others confirm it, so
    /// they go on at n = 2 instead of seeing C's link drop below their quorum. Over loopback: A opens, B and C join by
    /// invite, then C's manager quits. Red with the run's final leave cut short by the Quit's own `cancel` (main before
    /// it): the leave never went out (`NotSent`), and A and B said C "left before the session could confirm it" (seen
    /// in the S1 harness's n = 3 runs on PC and laptop). C's quit waits [`QUIT_WAIT`], not the link's bound: on
    /// loopback that is [`crate::leave::MIN_WAIT`], 5 s, and under pe-app's parallel run on a loaded machine A and B
    /// confirmed C's leave later than that (C's leave `Unconfirmed`, five sightings to 2026-12-08).
    #[test]
    fn a_quit_at_three_players_settles_the_leave() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let port_a = free_port();
        let (mut spec_a, kept_a) = (spec(81, port_a), kept());
        spec_a.preset = pe_world::preset::Preset::Plane;
        let a = start(&spec_a, &kept_a, &Start::Open, &AtomicBool::new(false), 1).expect("A's session");
        let a_key = a.me.expect("A's member");
        let player = |seed: u8, leave_wait: Option<Duration>| {
            let (spec, kept) = (spec(seed, free_port()), Kept { leave_wait, ..kept() });
            let own = start(&spec, &kept, &Start::Open, &AtomicBool::new(false), 1).expect("its own session");
            let slot = kept.slot.clone();
            (Manager::spawn(spec, kept, own).expect("its manager"), slot)
        };
        let joined = |m: &Manager, who: &str| {
            let ask = m.asker();
            assert!(
                until(Duration::from_secs(90), || {
                    let v = ask.view();
                    v.step.is_none() && (matches!(v.role, Some(Role::Joiner { .. })) || v.failure.is_some())
                }),
                "{who}'s join ended: {:?}",
                ask.view()
            );
            let v = ask.view();
            assert_eq!((v.role, v.failure), (Some(Role::Joiner { opener: a_key }), None), "{who} joined A's session");
        };
        let first = Invite::decode(a.invite().expect("A's invite")).unwrap();
        let (mb, _) = player(82, None);
        assert!(mb.asker().ask(Want::Join(first.clone())));
        joined(&mb, "B");
        assert!(
            until(LIVENESS, || a.current_invite().is_some_and(|i| i.id != first.id)),
            "a fresh invite once B is in"
        );
        let (mc, c_slot) = player(83, Some(QUIT_WAIT));
        let c_asked = Instant::now();
        assert!(mc.asker().ask(Want::Join(a.current_invite().unwrap())));
        joined(&mc, "C");
        // A liveness precondition, not a timing claim (`LIVENESS`): C's world holds all three players' hands, so its
        // links to A and B are up before it quits. Under pe-app's parallel run on a loaded machine C's join could end
        // before then, and its quit found nobody to tell (`NotSent { others: [] }` after the whole `QUIT_WAIT`,
        // @world-chunks, 2026-12-10). The leave's own bound below is unchanged.
        assert!(
            world_holds(&c_slot, 3, "C", c_asked),
            "C's world before its quit: {} players' hands",
            hands_in(&c_slot)
        );
        let asked = Instant::now();
        let outcome = mc.quit();
        if asked.elapsed() > crate::leave::MIN_WAIT {
            // Past the link's bound on loopback: the watch on this row greps for it (it passes either way).
            eprintln!("a_quit_at_three_players: C's quit took {:?}, past MIN_WAIT", asked.elapsed());
        }
        // The quit's time tells a slow confirmation (past the old 5 s bound) from a leave that never settles.
        assert!(
            matches!(outcome, Some(sim::LeaveOutcome::Settled { .. })),
            "C's leave after {:?}: {outcome:?}",
            asked.elapsed()
        );
        assert!(asked.elapsed() < QUIT_WAIT, "the quit took {:?}", asked.elapsed());
        mb.quit();
        let _ = a.stop(&AtomicBool::new(false));
    }

    /// (@engine-architect's ruling 2026-12-10) A quit straight after the join's handshake, before B's import: B can't
    /// sign a `Leave` yet (the quit row's `NotSent` above), so the join is cancelled instead. B sends `JoinCancelled`
    /// to A, A ends the join and writes B's departure (its `Admit` is in), and B's player is told the join was
    /// cancelled. A plays on alone and joinable. Red with the cancel off [V]: B's quit waited for the import
    /// (agreement refused the `Leave` until then) and ended `Settled` after 0.93 s on an idle machine; under load, an
    /// import slower than the bound ends `NotSent` (the quit row above). With it, the quit ended in 0.27 s.
    ///
    /// B's import is held (`sim::HOLD_IMPORT`), so the quit lands mid-join however late a loaded machine runs it: with
    /// no hold, B's import settled first under pe-app's parallel run (`Settled { after: 197.7 ms }`, 2 of 2 full runs).
    /// The row waits past `DONOR_GRACE` before quitting to show the hold, not the timing, keeps the join open.
    #[test]
    fn a_quit_before_the_import_cancels_the_join() {
        let _slot = crate::spawn::test_slot::opens_sessions();
        let port_a = free_port();
        let (mut spec_a, kept_a) = (spec(84, port_a), kept());
        spec_a.preset = pe_world::preset::Preset::Plane;
        let a = start(&spec_a, &kept_a, &Start::Open, &AtomicBool::new(false), 1).expect("A's session");
        let a_key = a.me.expect("A's member");
        let (spec_b, kept_b) = (spec(85, free_port()), kept());
        let own = start(&spec_b, &kept_b, &Start::Open, &AtomicBool::new(false), 1).expect("its own session");
        let b_key = own.me.expect("B's member");
        crate::sim::HOLD_IMPORT.lock().unwrap_or_else(|e| e.into_inner()).push(b_key);
        struct Release(MemberKey);
        impl Drop for Release {
            fn drop(&mut self) {
                crate::sim::HOLD_IMPORT.lock().unwrap_or_else(|e| e.into_inner()).retain(|k| *k != self.0);
            }
        }
        let _release = Release(b_key);
        let mb = Manager::spawn(spec_b, kept_b, own).expect("its manager");
        let ask = mb.asker();
        assert!(ask.ask(Want::Join(Invite::decode(a.invite().expect("A's invite")).unwrap())));
        // Liveness bound: the handshake's end, not its speed.
        assert!(
            until(LIVENESS, || {
                let v = ask.view();
                v.step.is_none() && (matches!(v.role, Some(Role::Joiner { .. })) || v.failure.is_some())
            }),
            "B's join ended: {:?}",
            ask.view()
        );
        assert_eq!(ask.view().role, Some(Role::Joiner { opener: a_key }), "B is admitted");
        // Past `DONOR_GRACE` (1 s), when B would ask for the world: its import is held, so the join is still open.
        std::thread::sleep(sim::DONOR_GRACE * 2);
        let asked = Instant::now();
        let outcome = mb.quit();
        let took = asked.elapsed();
        eprintln!("a_quit_before_the_import: B's quit took {took:?}");
        assert_eq!(outcome, Some(sim::LeaveOutcome::JoinCancelled), "B's quit after {took:?}");
        // B's departure (or, on the lost cancel's path, the kick after B's link closed) leaves A alone and joinable.
        assert!(until(LIVENESS, || card_shows(port_a, 1).is_some()), "A's card after B's cancel");
        // The cancel itself reached A, not only B's closed link (@design-reviewer's L1): A wrote B's departure.
        let report = a.stop(&AtomicBool::new(false));
        let stats = report.stats.expect("A's stats");
        assert_eq!(stats.join_departures, 1, "A's departure for B's cancel");
    }

    /// A first Quit stops a join in flight (`cancel`) but leaves the run's final leave to go out; a second Quit, or a
    /// Cancel after the Quit, cuts that leave short (`cut`).
    #[test]
    fn only_a_second_quit_or_a_cancel_after_it_cuts_the_final_leave_short() {
        let asker = || {
            let (tx, rx) = std::sync::mpsc::channel();
            let ask = Asker {
                tx,
                view: Default::default(),
                cancel: Default::default(),
                quitting: Default::default(),
                cut: Default::default(),
                invite: Default::default(),
            };
            (ask, rx)
        };
        let flags = |a: &Asker| [&a.quitting, &a.cancel, &a.cut].map(|f| f.load(Ordering::Acquire));
        let (a, _rx) = asker();
        assert!(a.ask(Want::Quit));
        assert_eq!(flags(&a), [true, true, false], "a first Quit: quitting and the swap's cancel, not cut");
        assert!(a.ask(Want::Quit));
        assert_eq!(flags(&a), [true, true, true], "a second Quit cuts the leave short");
        let (b, _rx) = asker();
        assert!(b.ask(Want::Cancel));
        assert_eq!(flags(&b), [false, true, false], "a Cancel alone cuts nothing final");
        assert!(b.ask(Want::Quit));
        assert!(b.ask(Want::Cancel));
        assert_eq!(flags(&b), [true, true, true], "a Cancel after the Quit cuts the leave short");
    }

    /// Cancel is refused once the join told the inviter it is ready (L2), and doesn't touch the swap's flag.
    #[test]
    fn cancel_is_refused_once_the_join_said_it_is_ready() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let who = MemberKey([7; 32]);
        let view = Arc::new(Mutex::new(View {
            step: Some(Step::Joining { who, since: Instant::now(), ready: true }),
            ..View::default()
        }));
        let cancel = Arc::new(AtomicBool::new(false));
        let ask = Asker {
            tx,
            view: view.clone(),
            cancel: cancel.clone(),
            quitting: Default::default(),
            cut: Default::default(),
            invite: Default::default(),
        };
        assert!(!ask.ask(Want::Cancel));
        assert!(!cancel.load(Ordering::Acquire));
        assert!(ask.ask(Want::Quit), "Quit stays");
        assert!(cancel.load(Ordering::Acquire), "and stops the wait");
        view.lock().unwrap().step = Some(Step::Joining { who, since: Instant::now(), ready: false });
        cancel.store(false, Ordering::Release);
        assert!(ask.ask(Want::Cancel), "before JoinReady");
        assert!(cancel.load(Ordering::Acquire));
    }

    /// `-s<n>` before the extension, from session 2 on (D5).
    #[test]
    fn a_later_session_writes_its_own_files() {
        assert_eq!(session_path("/a/cuts.txt", 1), "/a/cuts.txt");
        assert_eq!(session_path("/a/cuts.txt", 2), "/a/cuts-s2.txt");
        assert_eq!(session_path(r"C:\a.b\trace", 3), r"C:\a.b\trace-s3");
    }

    /// The menu's lines for a swap's steps (D2): the step, its seconds, the bound when it is long, and no Cancel once
    /// the join said it is ready.
    #[test]
    fn a_swap_s_steps_read_with_their_seconds_and_bound() {
        let t0 = Instant::now();
        let later = t0 + Duration::from_secs(4);
        let leaving = Step::Leaving { since: t0, bound: Some(crate::leave::MAX_WAIT) };
        assert_eq!(leaving.line(later), "Leaving the session… 4 s (up to 15 s)");
        let who = MemberKey([0xab; 32]);
        let ready = Step::Joining { who, since: t0, ready: true };
        assert!(ready.line(later).contains("can't be cancelled"), "{}", ready.line(later));
    }
}
