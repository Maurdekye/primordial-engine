//! What the menu decides about how the game starts (the user, 2026-12-22: "no more separate launch options … i want
//! everything accessible from ingame menus", and "All five in v0.3.0"): the headset or the desktop, which VR program
//! runs the headset, the game's sound, the logs folder, network settings and whether an AI agent may connect.
//!
//! - **The menu draws [`Group`]s** ([`Launch::display`], [`Launch::sound`], [`Launch::system`], [`Launch::network`]).
//!   Buttons use `menu::id` and their presses go to [`Launch::press`].
//! - **A choice that only counts at the next start says so.** What this run started with is in [`Launch`]; the choices
//!   are in the settings store.
//! - **A wrong VR program never locks anyone out.** One that doesn't open is passed over for the PC's own default, then
//!   for the desktop (main.rs), and one that ended or froze the game while it opened is dropped at the next start: a mark
//!   beside the settings stands from before it opens until frames are drawn or every try has ended ([`Launch::trying`],
//!   [`Launch::opened`]), the default's try after it included: what the first left behind could end that one (@xr-eng).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use pe_render::menu::Button;

use crate::menu::id;
use crate::settings::{SetError, SettingValue, Settings};

/// Whether an AI agent on this PC may connect when the player has never chosen ([`AGENTS`]). Off (@coordinator-opus,
/// 2026-12-22): what other players write reaches the agent ([`AGENTS_SAYS`]).
pub const AGENTS_BY_DEFAULT: bool = false;
/// Beside the switch, on or off.
pub const AGENTS_SAYS: &str = "Lets AI programs on this PC act in the game as you. Other players can name objects in ways your agent might read \
     as instructions.";

/// The settings' keys.
pub const AGENTS: &str = "game.agents";
pub const RUNTIME: &str = "vr.runtime";
pub const MENU_KNOWN: &str = "menu.known";
pub const SOUND_ON: &str = "sound.on";
pub const SOUND_VOLUME: &str = "sound.volume";

/// The mark that stands while the chosen VR program opens, beside the settings file.
const TRYING: &str = "vr-program.trying";
/// The frames drawn before the display counts as working: the third comes after two were handed over whole.
const WORKING: u32 = 3;
/// One press of quieter or louder, in percent.
const SOUND_STEP: i64 = 10;
/// The VR programs the menu offers at most (`menu::id::RUNTIME` and up, after the system's default).
pub const MAX_PROGRAMS: usize = 7;
/// The logs pe-app opens by itself that are kept.
const KEPT_LOGS: usize = 30;

/// A VR program (an OpenXR runtime) on this PC: its name, and its manifest, which the setting holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    pub name: String,
    pub manifest: PathBuf,
}

/// Some of the menu's page: its lines, and its buttons in order.
#[derive(Clone, Debug, Default)]
pub struct Group {
    pub lines: Vec<String>,
    pub buttons: Vec<Button>,
}

impl Group {
    pub(crate) fn panel_lines(&self) -> impl Iterator<Item = String> + '_ {
        self.lines.iter().flat_map(|text| crate::sessions_page::wrapped(text, 41))
    }
}

/// What this run started with, and the choices for the next one. Cloning shares it.
#[derive(Clone)]
pub struct Launch(Arc<Inner>);

struct Inner {
    start: Started,
    /// The setting as this run found it.
    runtime_at_start: String,
    /// The player is in the headset now, not at the window.
    headset: AtomicBool,
    /// Agents may connect now. Off stays off for the run.
    agents_now: AtomicBool,
    /// Frames drawn, up to [`WORKING`].
    drawn: AtomicU32,
    /// The window says how to open the menu now ([`Launch::at_window`]).
    menu_hint: Arc<AtomicBool>,
}

/// What a start knows that the menu shows.
pub struct Started {
    pub settings: Settings,
    /// Where the mark goes; `None` without a data folder.
    pub dir: Option<PathBuf>,
    pub programs: Vec<Program>,
    /// The PC's own default, by its manifest.
    pub default: Option<PathBuf>,
    /// What the start itself named (`XR_RUNTIME_JSON`), which beats the setting.
    pub named: Option<PathBuf>,
    /// Agents may connect in this run, by the setting or by an option.
    pub agents: bool,
    /// What turning them off stops.
    pub access: crate::agents::Agents,
    /// The game's sound plays in this run.
    pub sound: bool,
    /// Players' shaders can be drawn in this run.
    pub shaders: bool,
}

impl Launch {
    pub fn new(start: Started) -> Launch {
        let runtime_at_start = text(&start.settings, RUNTIME);
        let agents_now = AtomicBool::new(start.agents);
        Launch(Arc::new(Inner {
            start,
            runtime_at_start,
            headset: AtomicBool::new(false),
            agents_now,
            drawn: AtomicU32::new(0),
            menu_hint: Default::default(),
        }))
    }

    /// The player is in the headset now, or at the window.
    pub fn set_headset(&self, on: bool) {
        self.0.headset.store(on, Ordering::Relaxed);
    }

    pub fn headset(&self) -> bool {
        self.0.headset.load(Ordering::Relaxed)
    }

    fn settings(&self) -> &Settings {
        &self.0.start.settings
    }

    fn programs(&self) -> &[Program] {
        &self.0.start.programs
    }

    fn name_of(&self, manifest: &Path) -> Option<&str> {
        self.programs().iter().find(|p| p.manifest == manifest).map(|p| p.name.as_str())
    }

    /// "System default (SteamVR)".
    fn default_name(&self) -> String {
        match self.0.start.default.as_deref().and_then(|d| self.name_of(d)) {
            Some(n) => format!("System default ({n})"),
            None => "System default".into(),
        }
    }

    fn runtime_name(&self, setting: &str) -> String {
        if setting.is_empty() {
            return self.default_name();
        }
        self.name_of(Path::new(setting)).map_or_else(|| "a program that isn't on this PC now".into(), str::to_owned)
    }

    /// The headset or the desktop, and which VR program; at the window, where its keys are listed.
    pub fn display(&self) -> Group {
        let mut g = self.displays();
        if self.0.start.shaders {
            let on = self.shaders_shown();
            g.lines
                .push(format!("Players' shaders: {}", if on { "on" } else { "off, their things have plain colours" }));
            let label = if on { "Turn players' shaders off" } else { "Turn players' shaders on" };
            g.buttons.push(Button::new(id::SHADERS, label));
        }
        if !self.headset() {
            g.lines.push("Hold H to see all the keys".into());
        }
        g
    }

    fn displays(&self) -> Group {
        let (now, other) =
            if self.headset() { ("in the headset", "on the desktop") } else { ("on the desktop", "in VR") };
        let mut g = Group {
            lines: vec![format!("Now: {now}")],
            buttons: vec![Button::new(id::RESTART, format!("Restart {other}"))],
        };
        if let Some(named) = &self.0.start.named {
            let name = self.name_of(named).unwrap_or("another VR program");
            g.lines.push(format!("VR starts through: {name}, named by the way the game was started"));
            return g;
        }
        let chosen = text(self.settings(), RUNTIME);
        let name = self.runtime_name(&chosen);
        g.lines.push(if chosen == self.0.runtime_at_start {
            format!("VR starts through: {name}")
        } else {
            format!("VR starts through {name} from the next start")
        });
        // With one program there is nothing to choose, unless the setting still names one.
        if self.programs().len() > 1 || !chosen.is_empty() {
            let all = std::iter::once((self.default_name(), String::new()))
                .chain(self.programs().iter().map(|p| (p.name.clone(), p.manifest.to_string_lossy().into_owned())));
            g.buttons.extend(all.take(1 + MAX_PROGRAMS).enumerate().map(|(i, (name, value))| {
                let on = value == chosen;
                let label = if on { format!("• {name}") } else { name };
                Button { id: id::RUNTIME + i as u32, label, enabled: !on }
            }));
        }
        g
    }

    /// The game's own sounds: volume, and off. Voices have their own.
    pub fn sound(&self) -> Group {
        if !self.0.start.sound {
            return Group { lines: vec!["Game sound: not playing in this run".into()], buttons: Vec::new() };
        }
        let (on, v) = self.sound_now();
        let button = |id, label: &str, enabled| Button { id, label: label.into(), enabled };
        Group {
            lines: vec![if on { format!("Game sound: {v}%") } else { "Game sound: off".into() }],
            buttons: vec![
                button(id::SOUND_DOWN, "Game sound quieter", on && v > 0),
                button(id::SOUND_UP, "Game sound louder", on && v < 200),
                button(id::SOUND_SWITCH, if on { "Turn game sound off" } else { "Turn game sound on" }, true),
            ],
        }
    }

    fn shaders_shown(&self) -> bool {
        self.settings().get_bool(crate::player_shaders::SHOWN).unwrap_or(true)
    }

    fn sound_now(&self) -> (bool, i64) {
        let s = self.settings();
        (s.get_bool(SOUND_ON).unwrap_or(true), s.get_int(SOUND_VOLUME).unwrap_or(100))
    }

    /// The router can report the player's address. Keep that line on this page alone,
    /// out of press results (which are logged), and hide it as soon as either switch turns off.
    pub fn network(&self, state: Option<&crate::router::State>, elapsed: std::time::Duration) -> Group {
        use crate::router::State;
        let find = self.settings().get_bool(crate::standing::FIND_ME).unwrap_or(true);
        let ask = find && self.settings().get_bool(crate::router::ASK).unwrap_or(true);
        let switch = |id, name: &str, on, enabled| Button {
            id,
            label: format!("{name}: {}", if on { "on" } else { "off" }),
            enabled,
        };
        // Off is also the initial worker state. It never proves that a port has closed.
        let status = match state {
            _ if !ask => "Router requests are off".into(),
            Some(State::Off) if elapsed < std::time::Duration::from_secs(1) => "Checking router status…".into(),
            None | Some(State::Off) => "Router requests unavailable in this game".into(),
            Some(state) => state.line(),
        };
        let mut lines = vec![status];
        if !find {
            lines.push(
                "You and your friends can't see each other online. An open domain can still be found at your address."
                    .into(),
            );
        }
        Group {
            buttons: vec![
                switch(id::FIND_ME, "Let other players find me", find, true),
                switch(id::ASK_ROUTER, "Ask my router to open the port", ask, find),
            ],
            lines,
        }
    }

    /// The logs folder, and agent access.
    pub fn system(&self) -> Group {
        let (now, next) = self.agents();
        let line = match (now, next) {
            (true, _) => "Agent access: on",
            (false, true) => "Agent access: on from the next start",
            (false, false) => "Agent access: off",
        };
        let switch = if now || next { "Turn agent access off" } else { "Turn agent access on" };
        Group {
            lines: vec![line.into(), AGENTS_SAYS.into()],
            buttons: vec![Button::new(id::LOGS, "Open the logs folder"), Button::new(id::AGENTS, switch)],
        }
    }

    /// Whether agents may connect now, and at the next start.
    fn agents(&self) -> (bool, bool) {
        let next = self.settings().get_bool(AGENTS).unwrap_or(AGENTS_BY_DEFAULT);
        (self.0.agents_now.load(Ordering::Relaxed), next)
    }

    /// The player has agent access off, now and for the next start: a restart leaves out the options that let agents in.
    pub fn agents_off(&self) -> bool {
        self.agents() == (false, false)
    }

    /// Stops every agent now, off this thread, which draws.
    fn stop_agents(&self) {
        self.0.agents_now.store(false, Ordering::Relaxed);
        let access = self.0.start.access.clone();
        let stop = move || match access.turn_off(crate::session::MCP_STOP) {
            0 => crate::out!("mcp: agent access was turned off: nothing listens any more"),
            n => crate::err!("mcp: agent access was turned off; {n} server thread(s) are still ending"),
        };
        if let Err(e) = std::thread::Builder::new().name("pe-agents-off".into()).spawn(stop) {
            crate::err!("mcp: agent access couldn't be turned off on its own thread ({e})");
            self.0.start.access.turn_off(crate::session::MCP_STOP);
        }
    }

    /// A press of one of the groups' buttons, but the restart, which the menu does: the message, or `None` if `b` isn't
    /// one of them.
    pub fn press(&self, b: u32) -> Option<String> {
        let (on, v) = self.sound_now();
        Some(match b {
            id::SOUND_DOWN | id::SOUND_UP => {
                let step = if b == id::SOUND_UP { SOUND_STEP } else { -SOUND_STEP };
                let v = (v + step).clamp(0, 200);
                self.set(SOUND_VOLUME, SettingValue::Int(v), format!("Game sound {v}%"))
            }
            id::SOUND_SWITCH => {
                let said = if on { "Game sound off" } else { "Game sound on" };
                self.set(SOUND_ON, SettingValue::Bool(!on), said.into())
            }
            id::FIND_ME | id::ASK_ROUTER => {
                // Recheck a press from before discovery was turned off. Keep the router preference for next time.
                let key = if b == id::FIND_ME {
                    crate::standing::FIND_ME
                } else if self.settings().get_bool(crate::standing::FIND_ME).unwrap_or(true) {
                    crate::router::ASK
                } else {
                    return None;
                };
                let on = !self.settings().get_bool(key).unwrap_or(true);
                self.set(key, SettingValue::Bool(on), String::new())
            }
            id::SHADERS => {
                let on = !self.shaders_shown();
                let said = if on { "Players' shaders on" } else { "Players' shaders off" };
                self.set(crate::player_shaders::SHOWN, SettingValue::Bool(on), said.into())
            }
            id::LOGS => {
                match crate::log::folder().ok_or_else(|| "this run keeps no log".into()).and_then(open_folder) {
                    Ok(()) => "The logs folder is open on your desktop".into(),
                    Err(e) => format!("Couldn't open the logs folder: {e}"),
                }
            }
            id::AGENTS => {
                let (now, next) = self.agents();
                let on = !(now || next);
                if now {
                    self.stop_agents();
                }
                let said = match (on, now) {
                    (true, _) => "Agent access on from the next start",
                    (false, true) => "Agent access off: any agent is disconnected",
                    (false, false) => "Agent access off",
                };
                self.set(AGENTS, SettingValue::Bool(on), said.into())
            }
            b if is_runtime(b) => {
                let value = match (b - id::RUNTIME) as usize {
                    0 => String::new(),
                    i => self.programs().get(i - 1)?.manifest.to_string_lossy().into_owned(),
                };
                let when = if value == self.0.runtime_at_start { "" } else { " from the next start" };
                let said = format!("VR starts through {}{when}", self.runtime_name(&value));
                self.set(RUNTIME, SettingValue::Text(value), said)
            }
            _ => return None,
        })
    }

    fn set(&self, key: &str, value: SettingValue, said: String) -> String {
        match self.settings().set(key, value) {
            Ok(()) => said,
            // Set in memory only, so a choice for the next start is lost with this run.
            Err(SetError::Save(e)) => {
                let sep = if said.is_empty() { "" } else { "\n" };
                format!("{said}{sep}It couldn't be saved, so it lasts for this run only: {e}")
            }
            Err(e) => format!("Couldn't change it: {e}"),
        }
    }

    /// The VR program the player chose, to open before the PC's own default, and a line for them if the choice was
    /// dropped: the mark still stood, so the game ended while that program opened.
    pub fn take_chosen(&self) -> (Option<PathBuf>, Option<String>) {
        let chosen = text(self.settings(), RUNTIME);
        if self.0.start.named.is_some() || chosen.is_empty() {
            return (None, None);
        }
        let mark = self.0.start.dir.as_ref().map(|d| d.join(TRYING));
        if mark.as_deref().is_some_and(Path::exists) {
            let name = self.runtime_name(&chosen);
            let _ = self.settings().set(RUNTIME, SettingValue::Text(String::new()));
            self.opened();
            let line = format!("{name} didn't finish starting last time, so VR uses the system default again.");
            return (None, Some(line));
        }
        (Some(chosen.into()), None)
    }

    /// The chosen VR program is about to be opened: the mark stands from now until this try draws, a later one in the
    /// same run too.
    pub fn trying(&self) {
        self.0.drawn.store(0, Ordering::Relaxed);
        if let Some(d) = &self.0.start.dir
            && let Err(e) = std::fs::write(d.join(TRYING), "")
        {
            crate::err!("vr: couldn't mark that the chosen program is being tried ({e})");
        }
    }

    /// A frame is being drawn, in the headset or at the window: once a few were, the display works.
    pub fn drew(&self) {
        if self.0.drawn.load(Ordering::Relaxed) < WORKING && self.0.drawn.fetch_add(1, Ordering::Relaxed) + 1 == WORKING
        {
            self.opened();
        }
    }

    /// The window's flag for its line on how to open the menu.
    pub fn menu_hint(&self) -> Arc<AtomicBool> {
        self.0.menu_hint.clone()
    }

    /// A frame of the window, its menu `open` or not, `by_hand` if the player has just opened it. The window says how to
    /// open a closed menu until the player has done so once on this PC (the user, 2026-12-22). An opening in the headset
    /// doesn't count, as it shows nobody the key.
    pub fn at_window(&self, open: bool, by_hand: bool) {
        let known = || self.settings().get_bool(MENU_KNOWN) == Some(true);
        if by_hand
            && !known()
            && let Err(e) = self.settings().set(MENU_KNOWN, SettingValue::Bool(true))
        {
            crate::err!("menu: couldn't keep that it was opened once ({e})");
        }
        self.0.menu_hint.store(!open && !known(), Ordering::Relaxed);
    }

    /// The game got past opening VR, one way or the other: the mark goes.
    pub fn opened(&self) {
        if let Some(d) = &self.0.start.dir {
            let _ = std::fs::remove_file(d.join(TRYING));
        }
    }

    /// What the player reads when the chosen program didn't open, for want of a headset (`absent`) or another reason, and
    /// whether the PC's default is tried after it.
    pub fn chosen_failed(&self, manifest: &Path, absent: bool, then_default: bool) -> String {
        let name = self.name_of(manifest).unwrap_or("The chosen VR program");
        let what = if absent { "found no headset" } else { "didn't start" };
        let then = if then_default { ", so the game tried the system default" } else { "" };
        format!("{name} {what}{then}. You can change it in the menu.")
    }
}

/// Whether `b` is one of the VR programs' buttons.
pub fn is_runtime(b: u32) -> bool {
    (id::RUNTIME..=id::RUNTIME + MAX_PROGRAMS as u32).contains(&b)
}

fn text(s: &Settings, key: &str) -> String {
    match s.get(key) {
        Some(SettingValue::Text(t)) => t,
        _ => String::new(),
    }
}

/// How loud the game's own sounds play now, 0 to 2: the volume, or nothing when they are off.
pub fn sound_gain(s: &Settings) -> f32 {
    if s.get_bool(SOUND_ON).unwrap_or(true) { s.get_int(SOUND_VOLUME).unwrap_or(100) as f32 / 100.0 } else { 0.0 }
}

/// Opens `dir` in the desktop's file browser.
fn open_folder(dir: PathBuf) -> Result<(), String> {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let null = std::process::Stdio::null;
    let mut cmd = std::process::Command::new(program);
    let mut child = cmd.arg(&dir).stdin(null()).stdout(null()).stderr(null()).spawn().map_err(|e| e.to_string())?;
    // Its end is waited for off this thread, which draws. Its exit code says nothing: explorer's is 1 when it worked.
    let _ = std::thread::Builder::new().name("pe-open-folder".into()).spawn(move || child.wait());
    Ok(())
}

const LOG_PREFIX: &str = "pe-app-";
const LOG_SUFFIX: &str = ".log";

/// Opens a log of this run's own in `<data>/logs`, for a player's run started without `--log`, and removes the oldest
/// beyond [`KEPT_LOGS`]. Only files named as this function names them are ever removed.
pub fn open_own_log(data: &Path) -> std::io::Result<()> {
    let dir = data.join("logs");
    std::fs::create_dir_all(&dir)?;
    // Milliseconds since 1970 have 13 digits until the year 2286, so the names sort by age.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    crate::log::open(&dir.join(format!("{LOG_PREFIX}{now:013}{LOG_SUFFIX}")))?;
    prune(&dir, KEPT_LOGS);
    Ok(())
}

fn prune(dir: &Path, keep: usize) {
    let ours = |n: &str| {
        n.strip_prefix(LOG_PREFIX)
            .and_then(|r| r.strip_suffix(LOG_SUFFIX))
            .is_some_and(|d| d.len() == 13 && d.bytes().all(|b| b.is_ascii_digit()))
    };
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| ours(n))
        .collect();
    names.sort();
    let old = names.len().saturating_sub(keep);
    for n in &names[..old] {
        let _ = std::fs::remove_file(dir.join(n));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pe-launch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn program(name: &str) -> Program {
        Program { name: name.into(), manifest: format!("/vr/{name}.json").into() }
    }

    /// A start with SteamVR as the PC's default and Virtual Desktop beside it, its settings in `dir`.
    fn launch(dir: &Path, agents: bool) -> Launch {
        let (settings, skipped) = Settings::load(&dir.join("settings.txt")).unwrap();
        assert!(skipped.is_empty(), "{skipped:?}");
        let programs = vec![program("SteamVR"), program("Virtual Desktop")];
        Launch::new(Started {
            settings,
            dir: Some(dir.into()),
            default: Some(programs[0].manifest.clone()),
            programs,
            named: None,
            agents,
            access: Default::default(),
            sound: true,
            shaders: true,
        })
    }

    fn labels(g: &Group) -> Vec<(u32, &str, bool)> {
        g.buttons.iter().map(|b| (b.id, b.label.as_str(), b.enabled)).collect()
    }

    /// (The user, 2026-12-22: "hide it after the first time the menu's opened") The window says how to open the closed
    /// menu until it was opened by hand once, also after a restart; not while it's open, nor for one that opened by
    /// itself. Red with the opening not kept.
    #[test]
    fn the_window_says_how_to_open_the_menu_until_it_was_opened_once() {
        let dir = temp("menu-hint");
        let l = launch(&dir, true);
        let hint = l.menu_hint();
        let at = |l: &Launch, open, by_hand| {
            l.at_window(open, by_hand);
            l.menu_hint().load(Ordering::Relaxed)
        };
        assert!(!hint.load(Ordering::Relaxed), "nothing before the window's first frame");
        assert!(at(&l, false, false));
        assert!(!at(&l, true, false), "open by itself: a joiner's start");
        assert!(at(&l, false, false), "which taught no key");
        assert!(at(&launch(&dir, true), false, false), "the next start still says it");
        assert!(!at(&l, true, true));
        assert!(!at(&l, false, false), "opened once, then closed");
        assert!(!hint.load(Ordering::Relaxed), "the window reads the same flag");
        assert!(!at(&launch(&dir, true), false, false), "for good on this PC");
        assert_eq!(l.display().lines.last().map(String::as_str), Some("Hold H to see all the keys"));
        l.set_headset(true);
        assert!(l.display().lines.iter().all(|x| !x.contains("Hold H")));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The restart offers the other display than the one the player is at.
    #[test]
    fn the_restart_offers_the_other_display() {
        let dir = temp("restart");
        let l = launch(&dir, true);
        let g = l.display();
        assert_eq!((g.lines[0].as_str(), labels(&g)[0].1), ("Now: on the desktop", "Restart in VR"));
        l.set_headset(true);
        let g = l.display();
        assert_eq!((g.lines[0].as_str(), labels(&g)[0].1), ("Now: in the headset", "Restart on the desktop"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Choosing a VR program is for the next start and says so; that start opens it first, and its own menu shows it as
    /// the one in use. An attempt that never ended drops the choice at the start after, with a line that names it.
    #[test]
    fn a_chosen_vr_program_is_tried_next_time_and_dropped_if_it_ended_the_game() {
        let dir = temp("runtime");
        let l = launch(&dir, true);
        assert_eq!(l.take_chosen(), (None, None), "nothing chosen: the PC's own default");
        let want = [(id::RUNTIME, "• System default (SteamVR)", false), (id::RUNTIME + 1, "SteamVR", true)];
        assert_eq!(labels(&l.display())[1..3], want);
        assert_eq!(l.press(id::RUNTIME + 2).as_deref(), Some("VR starts through Virtual Desktop from the next start"));
        assert_eq!(l.display().lines[1], "VR starts through Virtual Desktop from the next start");
        assert!(!l.display().buttons[3].enabled, "it is the chosen one");
        let l = launch(&dir, true);
        assert_eq!(l.display().lines[1], "VR starts through: Virtual Desktop");
        assert_eq!(l.take_chosen(), (Some("/vr/Virtual Desktop.json".into()), None));
        l.trying();
        l.drew();
        l.drew();
        assert!(dir.join(TRYING).exists(), "a first frame isn't proof yet");
        l.drew();
        // It drew, so the next start tries it again; this one the game doesn't come back from.
        let l = launch(&dir, true);
        assert!(l.take_chosen().0.is_some());
        l.trying();
        let (chosen, said) = launch(&dir, true).take_chosen();
        assert_eq!(chosen, None);
        assert!(said.is_some_and(|s| s.starts_with("Virtual Desktop didn't finish starting")));
        assert_eq!(launch(&dir, true).take_chosen(), (None, None), "the default from now on");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (@xr-eng) VR that ended and is tried again in the same run: its frames take the mark away too.
    #[test]
    fn a_second_try_in_the_same_run_clears_its_mark_when_it_draws() {
        let dir = temp("second-try");
        let l = launch(&dir, true);
        for _ in 0..2 {
            l.trying();
            l.drew();
            l.drew();
            assert!(dir.join(TRYING).exists(), "a first frame isn't proof yet");
            l.drew();
            assert!(!dir.join(TRYING).exists(), "it drew");
        }
    }

    /// A chosen program that has gone from the PC says so, and the default can be chosen again.
    #[test]
    fn a_chosen_program_that_has_gone_can_be_changed_back() {
        let dir = temp("gone");
        let l = launch(&dir, true);
        l.settings().set(RUNTIME, SettingValue::Text("/vr/gone.json".into())).unwrap();
        assert!(l.display().lines[1].contains("isn't on this PC"), "{:?}", l.display().lines);
        assert!(l.display().buttons[1].enabled);
        l.press(id::RUNTIME);
        assert_eq!(text(l.settings(), RUNTIME), "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The volume and the switch are kept, and off is silent whatever the volume.
    #[test]
    fn the_games_sound_has_a_volume_and_an_off_that_are_kept() {
        let dir = temp("sound");
        let l = launch(&dir, true);
        assert_eq!(l.press(id::SOUND_DOWN).as_deref(), Some("Game sound 90%"));
        assert_eq!(sound_gain(l.settings()), 0.9);
        assert_eq!(l.press(id::SOUND_SWITCH).as_deref(), Some("Game sound off"));
        let l = launch(&dir, true);
        assert_eq!((l.sound().lines[0].as_str(), sound_gain(l.settings())), ("Game sound: off", 0.0));
        assert_eq!(labels(&l.sound())[2], (id::SOUND_SWITCH, "Turn game sound on", true));
        l.press(id::SOUND_SWITCH);
        assert_eq!((l.sound().lines[0].as_str(), sound_gain(l.settings())), ("Game sound: 90%", 0.9));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Players' shaders go off and on at once, and the choice is kept.
    #[test]
    fn players_shaders_have_one_switch() {
        let dir = temp("shaders");
        let l = launch(&dir, true);
        let shown = |l: &Launch| {
            let (g, says) = (l.display(), "Players' shaders: ");
            let line = g.lines.iter().find_map(|l| l.strip_prefix(says)).unwrap().to_owned();
            (line, g.buttons.iter().find(|b| b.id == id::SHADERS).unwrap().label.clone())
        };
        assert_eq!(shown(&l), ("on".into(), "Turn players' shaders off".into()));
        assert_eq!(l.press(id::SHADERS).as_deref(), Some("Players' shaders off"));
        let l = launch(&dir, true);
        assert_eq!(shown(&l), ("off, their things have plain colours".into(), "Turn players' shaders on".into()));
        assert_eq!(l.press(id::SHADERS).as_deref(), Some("Players' shaders on"));
        assert_eq!(l.settings().get_bool(crate::player_shaders::SHOWN), Some(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Agent access is off until the player turns it on, which counts from the next start and says so. Off counts at
    /// once, also for a run an option turned it on for. What it lets in is said beside it either way.
    #[test]
    fn agent_access_turns_off_at_once_and_on_at_the_next_start() {
        let dir = temp("agents");
        let l = launch(&dir, false);
        assert_eq!(l.system().lines, ["Agent access: off", AGENTS_SAYS]);
        assert_eq!(l.press(id::AGENTS).as_deref(), Some("Agent access on from the next start"));
        assert_eq!(l.system().lines, ["Agent access: on from the next start", AGENTS_SAYS]);
        let next = launch(&dir, true);
        assert_eq!((next.agents(), next.system().lines[0].as_str()), ((true, true), "Agent access: on"));
        assert_eq!(next.press(id::AGENTS).as_deref(), Some("Agent access off: any agent is disconnected"));
        assert_eq!((next.agents(), next.system().lines[0].as_str()), ((false, false), "Agent access: off"));
        let by_option = launch(&dir, true);
        assert_eq!((by_option.agents(), by_option.agents_off()), ((true, false), false), "an option counts until off");
        assert_eq!(by_option.system().buttons[1].label, "Turn agent access off");
        by_option.press(id::AGENTS);
        assert!(by_option.agents_off(), "and a restart keeps it off");
        by_option.press(id::AGENTS);
        assert!(!by_option.agents_off(), "on from the next start");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Only the oldest of pe-app's own logs go; nothing else in the folder is touched.
    #[test]
    fn only_the_oldest_of_its_own_logs_are_removed() {
        let dir = temp("logs");
        let own = ["pe-app-1000000000001.log", "pe-app-1000000000002.log", "pe-app-1000000000003.log"];
        for n in own.into_iter().chain(["pe-app-1.log", "x"]) {
            std::fs::write(dir.join(n), "").unwrap();
        }
        prune(&dir, 2);
        let mut left: Vec<_> =
            std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["pe-app-1.log", own[1], own[2], "x"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
