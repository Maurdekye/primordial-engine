//! The friend test's menu (S3; @item:primordial-engine/friend-test-xr-eng-s-slices-vr-pointers-menu-and): open at
//! launch, but closed when the game starts in the home ([`Menu::closed`]), toggled by a controller's menu button, the
//! wrist button or the window's Tab key, and aimed at with a pointer (xr.md 5.7) or the mouse.
//!
//! - **Option (D)** (@coordinator-opus): pe-app is always in a session. With no session flag it opens
//!   its own; New session and Join relaunch the process (`Relaunch`), at the very end of this one, after VR has shut
//!   down and the port is closed (Fable's condition 3).
//! - **Joining is by address only** (the user, 2026-11-29: friend codes removed "for now"): the Sessions page's
//!   favourites, the LAN's domains, a pasted or typed address, or `join <address>` on the console. The page says who
//!   may join this domain, so a closed one shows.
//! - **Paste** (ruling (b)): the clipboard, else the paste file beside the identity, with a console line.
//! - **The wrist button** sits on the back of the left wrist and is clicked with the right hand's
//!   pointer. It is the only menu toggle a tracked hand has.
//! - **Quit and Join ask first** (@coordinator-opus, after the friend test's attempts of 2026-11-26):
//!   the first press says what will happen, and only a second press of the same button within [`CONFIRM_S`] does it.
//!   Any other button, or closing the menu, takes the question back.
//! - **Every action is logged** (same ruling): each button pressed, the menu opened or closed, and what the button
//!   said, as `menu: …` lines in the run's log.
//! - **The armillary** has three stations. Domains opens first, including the inventory and the current domain.
//!   Configuration and Kin share the rotating band. The mic, Close and (only when behind) Catch up are fixed.
//!   The diamond grip moves the whole dash. The chosen placement is kept relative to the player's head.
//! - **Voice on the dash** (slice 2; the local settings store, crate::settings, agreed with @voice-eng): the mic
//!   switch turns `voice.mic` on and off and says which it is. Kin lists the other players with Quieter, Louder and
//!   Mute (crate::people_page). Configuration has the voice volume. The switch and page say when voice is off.

mod pager;
pub(crate) use pager::Pager;

use glam::DVec3;
use pe_render::gnomon::{Arrangement, DialSpec, Glyph, Gnomon, Grip, Node, PageHit, Part, Place};
use pe_render::keyboard::layout::Language;
use pe_render::keyboard::{Keyboard, Touch};
use pe_render::menu::{
    Button, MenuPanel, PanelSpec, Typed, Ui, UiInput, UiOutput, button_at, cursor_overlay, place_in_front, ray_overlay,
    wrist_place,
};
use pe_render::pose::WorldPose;

/// The armillary has three primary sections and two subordinate pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Leave,
    Settings,
    Sessions,
    MyDomain,
    People,
}

impl Section {
    const PRIMARY: [Self; 3] = [Self::Settings, Self::Sessions, Self::People];
    fn primary(self) -> Self {
        match self {
            Self::MyDomain => Self::Sessions,
            Self::Leave => Self::Settings,
            other => other,
        }
    }
    pub const ALL: [Section; 5] =
        [Section::Leave, Section::Settings, Section::Sessions, Section::MyDomain, Section::People];

    pub fn name(self) -> &'static str {
        match self {
            Section::Leave => "Leave · Quit",
            Section::Settings => "Configuration",
            Section::Sessions => "Domains",
            Section::MyDomain => "My Domain",
            Section::People => "Kin",
        }
    }

    /// Its node's id on the dial.
    pub fn node(self) -> u32 {
        id::SECTION + Section::ALL.iter().position(|s| *s == self).expect("listed") as u32
    }

    fn glyph(self) -> Glyph {
        match self {
            Section::Leave => Glyph::Exit,
            Section::Settings => Glyph::Settings,
            Section::Sessions => Glyph::Sessions,
            Section::MyDomain => Glyph::Inventory,
            Section::People => Glyph::People,
        }
    }
}

/// What this machine's session is, for the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Its own session, which others join at this machine's address.
    Opener,
    /// Joined, or joining.
    Joiner,
    /// No session (the world alone, as in tests).
    Alone,
}

/// The button that takes a member that joined a domain out of it, into a session of its own.
pub const LEAVE_DOMAIN: &str = "Leave this domain";

/// The dash's line for who may join this domain (the user's bug, 11-29: a closed session must show): the level, and
/// what it means for a player who wants to come in.
pub fn who_may_join_line(v: Option<pe_world::components::Visibility>) -> String {
    use pe_world::components::Visibility as V;
    match v {
        Some(V::Closed) => "Who may join: Closed (nobody can join)".into(),
        Some(V::Lan) => "Who may join: LAN and VPN (join at this machine's address)".into(),
        Some(V::Internet) => "Who may join: Internet (join at this machine's address)".into(),
        None => "Who may join: Closed (this world can't take joins)".into(),
    }
}

/// What the menu asks the process to do after it ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Relaunch {
    /// A new session of its own.
    NewSession,
    /// The game again, in the headset (`true`) or at the window: always a restart, since the display is made once.
    Display(bool),
}

/// What the menu's buttons act through: pe-app's, or a test's.
pub trait MenuHost: Send {
    /// A word starting `prefix` pasted in (review L1): the first such word on the clipboard, else in the paste
    /// file's lines, newest first.
    fn paste_in(&mut self, prefix: &str) -> Result<String, String>;
    /// Leave this session for `r`: in-game, the session manager does it while the process runs (app.md 4.1);
    /// otherwise, or with `PE_MENU_RELAUNCH=1` (D7), end this run and start the process again after VR shut down.
    fn relaunch(&mut self, r: Relaunch);
    /// End the run.
    fn quit(&mut self);
    /// A line in the run's log (and on the console): each menu action.
    fn log(&mut self, line: &str);
    /// The wall clock, Unix seconds (a confirmation's time left).
    fn unix_now(&self) -> u64;
    /// Whether this world takes spawns (the plane's `/Spawned`; S4). No spawn panel without.
    fn can_spawn(&self) -> bool {
        false
    }
    /// Queue a spawn or a clear (crate::spawn): it is applied off the render thread.
    fn spawn(&mut self, _job: crate::spawn::Job) {}
    /// What became of deleting what one player brought, once.
    fn cleared_of(&mut self) -> Option<String> {
        None
    }
    /// How many things that would be, once counted.
    fn counted_of(&mut self) -> Option<crate::spawn::Counted> {
        None
    }
    /// The last spawn's or clear's result, for the panel.
    fn spawn_status(&self) -> Option<String> {
        None
    }
    /// In-game sessions (app.md 4.1): what the session manager shows, `None` when a Join or New session restarts the
    /// process. The role in it replaces the menu's own.
    fn sessions(&self) -> Option<crate::session::View> {
        None
    }
    /// Cancel a swap under way (design d3, L2): `false` once a join said it is ready, or with no manager.
    fn cancel(&mut self) -> bool {
        false
    }
    /// The player read the last failure (D3): it leaves the menu.
    fn dismiss(&mut self) {}
    /// (Join alignment A7; the user's C3 (b)) Ask to join again where this machine was just removed from, as a new
    /// join: `false` with no offer standing.
    fn rejoin(&mut self) -> bool {
        false
    }
    /// (The slow member's jump) The player pressed "catch up": `false` with no session manager.
    fn catch_up(&mut self) -> bool {
        false
    }
    /// (Regions) Leave this player's own version and join the others again: `false` with no session manager.
    fn join_again(&mut self) -> bool {
        false
    }
    /// My Domain's page now (crate::mydomain), `None` to show the plain page instead.
    fn my_domain(&self) -> Option<crate::mydomain::Page> {
        None
    }
    /// Whether this session is the built-ins sandbox (crate::mydomain::BUILTINS).
    fn in_builtins(&self) -> bool {
        false
    }
    /// Do what the page asked for and return its status line.
    fn my_domain_act(
        &mut self,
        _act: crate::mydomain::Act,
        _head: Option<crate::mydomain::TakeOutPose>,
    ) -> Option<String> {
        None
    }
    /// What the session says about a member's link (app.md 4.1): it dropped, or it closed and nobody can come back.
    fn link_note(&self) -> Option<crate::leave::LinkNote> {
        None
    }
    /// The server browser (M2, crate::browse): `None` shows the plain Sessions page.
    fn browser(&self) -> Option<std::sync::Arc<crate::browse::Browser>> {
        None
    }
    /// Join the domain at `addr` (crate::address), its card carrying `pinned` if given; `false` with no manager.
    fn join_address(&mut self, _addr: crate::address::Target, _pinned: Option<pe_seams::MemberKey>) -> bool {
        false
    }
    /// Leave this session for a world that comes with the game ([`crate::shipped`]); `false` with no manager.
    fn open_shipped(&mut self, _w: crate::shipped::Shipped) -> bool {
        false
    }
    /// Leave this session for a saved version of a domain (crate::home::versions); `false` with no manager.
    fn open_saved(&mut self, _v: crate::home::versions::Version) -> bool {
        false
    }
    /// Open the home, or reopen it, with its scripts held back (crate::held); `false` with no manager.
    fn open_without_scripts(&mut self) -> bool {
        false
    }
    /// Start the present domain's scripts, which are held back.
    fn start_scripts(&mut self) {}
    /// (B7) Connect to it in the background, staying where the player is; `false` with no manager.
    fn connect_address(&mut self, _addr: crate::address::Target, _pinned: Option<pe_seams::MemberKey>) -> bool {
        false
    }
    /// (B7) Leave the connected domain with this id; `false` with no manager.
    fn disconnect(&mut self, _id: u32) -> bool {
        false
    }
    /// (B7, E2) Be present in the connected domain with this id, once it is ready; `false` with no manager.
    fn enter(&mut self, _id: u32) -> bool {
        false
    }
    /// This session's world's access settings now (joinable, the network level, browsable) and each one's last
    /// change's result; `None` without an Access row.
    fn access(&self) -> Option<(crate::address::AccessNow, crate::address::AccessStatus)> {
        None
    }
    /// The home's own network level, while the player is in the home (crate::address::HomeReach).
    fn own_reach(&self) -> Option<pe_world::components::Reach> {
        None
    }
    /// The scripts of the domain the player is in (crate::script_list).
    fn scripts(&self) -> Option<std::sync::Arc<crate::script_list::Scripts>> {
        None
    }
    /// Whether players may join (an admin's edit, crate::address::AccessEdit).
    fn set_joinable(&mut self, _on: bool) {}
    /// How far joins and browsing reach (an admin's edit).
    fn set_reach(&mut self, _r: pe_world::components::Reach) {}
    /// (Q6) Whether the world may be browsed without joining (an admin's edit).
    fn set_browsable(&mut self, _on: bool) {}
    /// (The Private item) Who may join or browse the world (an admin's edit).
    fn set_who(&mut self, _who: pe_world::components::Who) {}
    /// (Regions) Whether this game has domains that aren't there whole for everybody.
    fn has_ranges(&self) -> bool {
        false
    }
    /// (Regions) How far things are there (an admin's edit).
    fn set_range(&mut self, _to: crate::address::Distance) {}
    /// The agreed table of roles, for the pages that show it.
    fn gov(&self) -> Option<crate::people_page::Gov> {
        None
    }
    /// Asks for a change of roles, and its number for [`MenuHost::roles_answer`]; `None` without a session.
    fn change_roles(&mut self, _c: crate::gov_desk::Change) -> Option<u64> {
        None
    }
    /// The messages with friends (crate::messages), where this run has them.
    fn mail(&self) -> Option<crate::messages::Mail> {
        None
    }
    /// The clipboard's text, whatever it is.
    fn clipboard_text(&self) -> Option<String> {
        None
    }
    /// The session's desk for roles, for what guests ask and admins answer (crate::asking).
    fn desk(&self) -> Option<std::sync::Arc<crate::gov_desk::GovDesk>> {
        None
    }
    /// What became of a change of roles, once.
    fn roles_answer(&self, _n: u64) -> Option<crate::gov_desk::Answer> {
        None
    }
    /// (The Private item) The present domain's invited keys, as last read.
    fn invited(&self) -> Vec<pe_seams::MemberKey> {
        Vec::new()
    }
    /// Whether this session is the player's home.
    fn in_home(&self) -> bool {
        false
    }
    fn in_safe_courtyard(&self) -> bool {
        false
    }
    /// The local settings store (crate::settings), while voice runs: the mic switch, People and the voice volume
    /// read and write it. `None`: voice isn't in this build or didn't start.
    fn settings(&self) -> Option<crate::settings::Settings> {
        None
    }
    /// The setting that hides a person's pictures, sounds and files (crate::hidden), for People.
    fn hidden(&self) -> Option<crate::hidden::Hidden> {
        None
    }
    /// How the game starts and what of it can be changed (crate::launch): the headset or the desktop, the VR program, the
    /// game's sound, the logs folder and agent access. `None`: nothing of it to change here.
    fn launch(&self) -> Option<crate::launch::Launch> {
        None
    }
    /// The dashes' poses for others (crate::dash_pose): the menu sets this player's open dash and draws the blank
    /// outline of each other player's. `None`: a session no one else sees.
    fn dash_poses(&self) -> Option<crate::dash_pose::DashPoses> {
        None
    }
    /// A standing desync's view and the player's takes (crate::desync_choice): People shows it, and the dial marks
    /// People while it stands. `None`: a session no one else is in.
    fn desync_choice(&self) -> Option<crate::desync_choice::DesyncChoice> {
        None
    }
    /// The admins' question before two histories are joined (crate::joining): Domains shows it, and the dial marks Domains
    /// while it waits for this player.
    fn joining(&self) -> Option<crate::joining::Question> {
        None
    }
}

/// In the log before the number of a pressed button that does nothing: a fault.
const UNANSWERED: &str = "menu: nothing answers to button";

/// Button ids.
pub mod id {
    // 1-3 and 6 were the friend codes' (Invite a friend, Paste reply, Join a session, Copy my reply code), removed
    // with them (11-29).
    pub const NEW_SESSION: u32 = 4;
    pub const LEAVE: u32 = 5;
    pub const QUIT: u32 = 7;
    pub const CLOSE: u32 = 8;
    /// In-game sessions (app.md 4.1): stop the swap under way, and take the failure line down.
    pub const CANCEL: u32 = 9;
    pub const DISMISS: u32 = 10;
    /// Settings: the lag readout on or off (crate::lag).
    pub const LAG: u32 = 11;
    /// Settings: the group-tint debug view on or off (pe_render::groups).
    pub const GROUPS: u32 = 12;
    /// Settings: the debug markers on or off (pe_render::markers).
    pub const MARKERS: u32 = 13;
    /// Settings: the voice volume (`voice.volume`) down and up a step.
    pub const VOICE_DOWN: u32 = 14;
    pub const VOICE_UP: u32 = 15;
    /// Settings: VR's simulate-ahead on or off (crate::shown, the user's option of 2026-12-09, off by default).
    pub const AHEAD: u32 = 16;
    /// In-game sessions: removed from a session this machine joined, ask to join it again (A7, the user's C3 (b)).
    pub const REJOIN: u32 = 17;
    /// In-game sessions: take the others' world now (the slow member's jump, the user's ruling (b): always there).
    pub const CATCH_UP: u32 = 18;
    /// Settings: open the Debug views page (the debug switches, off the Settings page so it fits; 12-21 point 3).
    pub const DEBUG: u32 = 19;
    /// The Debug views page: back to Settings.
    pub const SETTINGS_BACK: u32 = 32;
    pub const NETWORK: u32 = 33;
    pub const FIND_ME: u32 = 34;
    pub const ASK_ROUTER: u32 = 35;
    /// Settings: the re-sim debug display's parts, in `resimview::Part::ALL`'s order (crate::resimview), past the
    /// sections and the mic.
    pub const RESIM: u32 = 50;
    /// The spawn panel's (S4): one per template, in `spawn::Kind::ALL`'s order, then Clear.
    pub const SPAWN: u32 = 20;
    pub const CLEAR: u32 = 31;
    /// The dial's: one per section, in `Section::ALL`'s order, then the mic switch (Close is [`CLOSE`]).
    pub const SECTION: u32 = 40;
    pub const MIC: u32 = 49;
    pub const WRIST: u32 = 100;
    /// How the game starts (crate::launch): restart on the other display, the game's sound, the logs folder and agent
    /// access.
    pub const RESTART: u32 = 110;
    pub const SOUND_DOWN: u32 = 111;
    pub const SOUND_UP: u32 = 112;
    pub const SOUND_SWITCH: u32 = 113;
    pub const LOGS: u32 = 114;
    pub const AGENTS: u32 = 115;
    pub const DISPLAY: u32 = 116;
    pub const SYSTEM: u32 = 117;
    /// Players' shaders on or off (crate::player_shaders).
    pub const SHADERS: u32 = 118;
    /// The VR program: the system's default, then one for each on this PC (`launch::MAX_PROGRAMS`).
    pub const RUNTIME: u32 = 120;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Configuration {
    Sound,
    Display,
    System,
    Network,
    Debug,
}

/// The menu: whether it is open, its panels, and its last message.
pub struct Menu {
    role: Role,
    host: Box<dyn MenuHost>,
    open: bool,
    /// The status line, while it says that the menu, not opened yet, has why the home didn't open ([`Menu::closed`]).
    unread: Option<std::sync::Arc<pe_render::notices::StatusLine>>,
    /// The dash, placed in front of the head when the menu opens.
    dash: Option<Gnomon>,
    /// The open section.
    section: Section,
    configuration: Configuration,
    debug_symbol: pe_render::gnomon::Symbol,
    directory_scroll: Pager,
    button_scroll: Pager,
    /// Pointer and rail. Do not forward a held ray or its release to any control.
    scrolling: Option<(usize, usize)>,
    /// Where the player last put the dash, from their head ([`Gnomon::rel_of`]); `None`: the arrangement's default.
    rel: Option<DVec3>,
    /// A pointer holding the gnomon's tip, and how far along its ray it took it.
    drag: Option<(usize, f64)>,
    /// The wrist button, placed on the left wrist each frame it is tracked.
    wrist: Option<MenuPanel>,
    /// The last thing a button did, shown on the panel: one line per `\n`.
    message: Option<String>,
    /// A press that waits for its second press (Quit, Join): the button, and the Unix second it lapses after.
    confirm: Option<(u32, u64)>,
    /// What that button also says while somebody may lose touch with the others ([`crate::unlinked`]), as of its press.
    cut_off: Option<String>,
    /// A relaunch or quit is under way: the buttons are off.
    leaving: bool,
    /// Dash pose in the drawn playspace. Recompute only at placement or during a drag.
    attachment: Option<(DVec3, glam::DQuat)>,
    camera_parent: bool,
    /// Head in rig metres at first placement, only until the first ray reaches the dash.
    initial_head: Option<DVec3>,
    /// The head this frame, for where a spawn appears.
    head: Option<pe_render::pose::WorldPose>,
    floor_y: Option<f64>,
    /// The hands' pointer origins this frame, as offsets from the origin: a spawn keeps clear of them.
    hands: Vec<[f64; 3]>,
    /// Per pointer, while its select is held: whether the press began on a panel (@ballpit-viz's M1 on S3). A press
    /// belongs to the menu, or not, from its start to its release, so a held grab sweeping across a panel isn't
    /// dropped, and a press dragged off a panel doesn't start one.
    latch: [Option<bool>; 3],
    /// My Domain's map: its selection and the page the dash draws (crate::mydomain).
    my_domain: crate::mydomain::Screen,
    /// The Sessions page with the server browser (M2 F2, crate::sessions_page).
    sessions_page: crate::sessions_page::SessionsPage,
    /// The last frame came from the window, which has a keyboard, or from VR, where the in-game one opens: the address
    /// box can take it.
    keyboard: bool,
    /// The in-game keyboard while a text field is being typed in VR (pe-render's `keyboard`).
    board: Option<Keyboard>,
    /// Where it lies in the drawn playspace: a walk carries it, as the dash.
    board_at: Option<(DVec3, glam::DQuat)>,
    /// Where the player last let go of it, from their head and the way they faced; `None`: below the dash.
    board_rel: Option<(DVec3, glam::DQuat)>,
    /// The People page (crate::people_page).
    people_page: crate::people_page::PeoplePage,
    /// The Scripts page under Domains (crate::scripts_page).
    scripts_page: crate::scripts_page::ScriptsPage,
    /// A change of roles whose answer isn't there yet.
    roles_asked: Option<u64>,
    /// Allow the router worker to pick up the settings at startup and after a switch changes.
    router_changed: std::time::Instant,
    /// The other players in the shown frame, for People ([`others_in`]).
    others: Vec<pe_seams::MemberKey>,
    /// Whose pictures, sounds and files are in that frame, for People ([`crate::hidden::media_of`]).
    media: Vec<pe_seams::MemberKey>,
    /// The other players' heads and hands in the latest frame with a view ([`seen_in`]), which their dashes'
    /// outlines must stand near (crate::dash_pose); kept when a frame has no view, so an outline doesn't flicker.
    seen: Vec<(pe_seams::MemberKey, pe_seams::Pos)>,
    /// Take their world being held (crate::desync_choice): the button, when the hold began, and whether it fired.
    take_hold: Option<(u32, pe_seams::HostTime, bool)>,
    /// (E2) An Enter's fog was closing in at the last frame: the dash closes as it begins.
    fog_closing: bool,
}

/// Where `view` shows the other players: each one's head (`heads`, not `own`) and hands (not `OWN_HAND`). Every
/// admitted member has hands in every world, so a world without bodies shows its players too.
fn seen_in(view: &pe_seams::view::FrameView) -> Vec<(pe_seams::MemberKey, pe_seams::Pos)> {
    let heads = view.heads.iter().filter(|h| !h.own).map(|h| (h.member, h.pos));
    let hands = view
        .objects
        .having(pe_seams::ViewHas::HAND)
        .into_iter()
        .filter(|o| !o.flags.contains(pe_seams::ViewFlags::OWN_HAND))
        .filter_map(|o| o.hand_of.map(|(m, _)| (m, o.pos)));
    heads.chain(hands).collect()
}

/// The other players in `view`, in key order: those with a body (`heads`, not `own`) and the owners of the hands that
/// aren't this player's. Every admitted member has hands in every world, so a world without bodies (the ball pit)
/// lists its players too, as voice plays them (@fable-reviewer).
fn others_in(view: &pe_seams::view::FrameView) -> Vec<pe_seams::MemberKey> {
    let heads = view.heads.iter().filter(|h| !h.own).map(|h| h.member);
    let hands = view
        .objects
        .having(pe_seams::ViewHas::HAND)
        .into_iter()
        .filter(|o| !o.flags.contains(pe_seams::ViewFlags::OWN_HAND))
        .filter_map(|o| o.hand_of.map(|(m, _)| m));
    let mut others: Vec<_> = heads.chain(hands).collect();
    others.sort();
    others.dedup();
    others
}

/// (Regions) Of the `others` in this domain those whom `view` doesn't show, being too far away, beside the `near` ones it does. With the
/// whole world here or on its way, who isn't shown has no body yet, and is listed once they do.
fn far_from(
    view: &pe_seams::view::FrameView,
    near: &[pe_seams::MemberKey],
    others: Vec<pe_seams::MemberKey>,
) -> Vec<pe_seams::MemberKey> {
    if !view.places.as_ref().is_some_and(|p| p.ranged) {
        return Vec::new();
    }
    others.into_iter().filter(|k| !near.contains(k)).collect()
}

impl Menu {
    /// Where this player's dash stands for others (crate::dash_pose): `None` while it's closed.
    fn dash_pose(&self) -> Option<crate::dash_pose::DashPose> {
        let d = self.dash.as_ref().filter(|_| self.open)?;
        let f = d.anchor.rot * DVec3::NEG_Z;
        Some(crate::dash_pose::DashPose {
            at: d.anchor.pos,
            yaw: (-f.x).atan2(-f.z) as f32,
            window: d.arrangement == Arrangement::WINDOW,
            board: self.board.as_ref().map(|k| crate::dash_pose::BoardPose::of(&k.pose)),
        })
    }
}

/// The scale this machine shows every other player at: pe-replica gives each player's rig scale 1 (players.rs), so
/// an outline is never drawn at a size its message claims (crate::dash_pose).
const OTHERS_SCALE: f64 = 1.0;

/// The blank outline of each other player's open dash (the user's pick D), and of the keyboard they type with, where
/// its owner put it in the world, for a player this machine shows, and only within `MAX_FROM_PLAYER` of their head or
/// a hand as shown here
/// (@fable-reviewer). A key it doesn't show (a peer linked but never admitted) draws nothing.
fn outlines(
    theirs: &[(pe_seams::MemberKey, crate::dash_pose::DashPose)],
    seen: &[(pe_seams::MemberKey, pe_seams::Pos)],
) -> Vec<pe_render::scene::Overlay> {
    let mut out = Vec::new();
    let reach = crate::dash_pose::MAX_FROM_PLAYER * OTHERS_SCALE;
    for (member, p) in theirs {
        let near = |place: pe_seams::Pos| seen.iter().any(|(m, at)| m == member && (place - *at).length() <= reach);
        if let Some(k) = p.board.filter(|k| near(k.at)) {
            out.push(pe_render::keyboard::outline_overlay(k.pose(), OTHERS_SCALE));
        }
        if !near(p.at) {
            continue;
        }
        let a = if p.window { Arrangement::WINDOW } else { Arrangement::VR };
        let anchor = pe_render::pose::WorldPose { pos: p.at, rot: glam::DQuat::from_rotation_y(f64::from(p.yaw)) };
        out.extend(pe_render::gnomon::outline_overlays(&anchor, OTHERS_SCALE, &a));
    }
    out
}

/// The wrist button's size against a main panel's (about 12 cm wide).
const WRIST_SCALE: f64 = 0.35;
/// A press of Voices quieter or louder, in percent.
const VOICE_STEP: i64 = 10;
/// A held tip moves only when its ray's point is this far from it, in metres at scale 1.
const DRAG_DEADBAND_M: f64 = 0.002;
/// A ray that meets nothing is drawn this long (metres at a rig scale of 1).
const RAY_LEN: f64 = 2.0;
/// [`HOME_UNOPENED`]'s name among the status line's warnings.
const UNOPENED: &str = "home unopened";
/// What the world says while a menu that started closed has why the home didn't open.
const HOME_UNOPENED: &str = "My Domain couldn't be opened. Open the menu to see why.";
/// The in-game keyboard's language in the settings store: its two letters, English if unset.
pub const LANGUAGE: &str = "keyboard.language";
/// How long a first press of Quit or Join waits for the second, in seconds.
pub const CONFIRM_S: u64 = 10;
/// What Join's first press says in-game (app.md 4.1): nothing restarts, and VR stays on.
pub const JOIN_FIRST_INGAME: &str = "Joining leaves this session: the world stands still\n\
    for a few seconds, then you're in theirs. VR stays on.\n\
    Press Join again to go.";
/// The Debug views page's switch for the lag readout, saying what it is now.
fn lag_label() -> &'static str {
    if crate::lag::shown().load(std::sync::atomic::Ordering::Relaxed) { "Lag readout: on" } else { "Lag readout: off" }
}

/// The Debug views page's switch for the group-tint debug view, saying what it is now.
fn groups_label() -> &'static str {
    if pe_render::groups::shown().load(std::sync::atomic::Ordering::Relaxed) {
        "Physics groups: on"
    } else {
        "Physics groups: off"
    }
}

/// The Debug views page's switch for VR's simulate-ahead (crate::shown), saying what it is now.
fn ahead_label() -> &'static str {
    if crate::shown::simulate_ahead().load(std::sync::atomic::Ordering::Relaxed) {
        "Simulate ahead (VR): on"
    } else {
        "Simulate ahead (VR): off"
    }
}

/// The Debug views page's switch for the debug markers (render.md 6), saying what it is now.
fn markers_label() -> &'static str {
    if pe_render::markers::shown().load(std::sync::atomic::Ordering::Relaxed) {
        "Debug markers: on"
    } else {
        "Debug markers: off"
    }
}

/// A button's name for the log.
fn button_name(b: u32) -> String {
    match b {
        id::NEW_SESSION => "New session".into(),
        id::LEAVE => "Leave".into(),
        id::QUIT => "Quit".into(),
        id::CLOSE => "Close menu".into(),
        id::CANCEL => "Cancel".into(),
        id::CATCH_UP => "Catch up".into(),
        id::DISMISS => "OK".into(),
        id::REJOIN => "Ask to join again".into(),
        id::CLEAR => "Clear".into(),
        id::MIC => "Mic".into(),
        id::LAG => "Lag readout".into(),
        id::GROUPS => "Physics groups".into(),
        id::MARKERS => "Debug markers".into(),
        id::AHEAD => "Simulate ahead".into(),
        id::VOICE_DOWN => "Voices quieter".into(),
        id::VOICE_UP => "Voices louder".into(),
        id::DEBUG => "Debug views".into(),
        id::DISPLAY => "Display".into(),
        id::SYSTEM => "System".into(),
        id::NETWORK => "Network".into(),
        id::FIND_ME => "Let other players find me".into(),
        id::ASK_ROUTER => "Ask my router to open the port".into(),
        id::RESTART => "Restart on the other display".into(),
        id::SOUND_DOWN => "Game sound quieter".into(),
        id::SOUND_UP => "Game sound louder".into(),
        id::SOUND_SWITCH => "Game sound".into(),
        id::LOGS => "Open the logs folder".into(),
        id::AGENTS => "Agent access".into(),
        id::SHADERS => "Players' shaders".into(),
        b if crate::launch::is_runtime(b) => format!("VR program {}", b - id::RUNTIME),
        id::SETTINGS_BACK => "Back to Configuration".into(),
        b if (id::RESIM..id::RESIM + crate::resimview::Part::ALL.len() as u32).contains(&b) => {
            crate::resimview::Part::ALL[(b - id::RESIM) as usize].name().into()
        }
        b if (id::SECTION..id::SECTION + Section::ALL.len() as u32).contains(&b) => {
            format!("section {}", Section::ALL[(b - id::SECTION) as usize].name())
        }
        b if (id::SPAWN..id::SPAWN + crate::spawn::Kind::ALL.len() as u32).contains(&b) => {
            crate::spawn::Kind::ALL[(b - id::SPAWN) as usize].name().into()
        }
        b => format!("button {b}"),
    }
}

impl Menu {
    pub fn new(role: Role, host: Box<dyn MenuHost>) -> Menu {
        pe_render::gnomon::prepare_instrument();
        Menu {
            role,
            host,
            open: true,
            unread: None,
            dash: None,
            section: Section::Sessions,
            configuration: Configuration::Sound,
            debug_symbol: pe_render::gnomon::Symbol::Debug,
            directory_scroll: Default::default(),
            button_scroll: Default::default(),
            scrolling: None,
            rel: None,
            drag: None,
            wrist: None,
            message: None,
            confirm: None,
            cut_off: None,
            leaving: false,
            attachment: None,
            camera_parent: false,
            initial_head: None,
            head: None,
            floor_y: None,
            hands: Vec::new(),
            latch: [None; 3],
            my_domain: Default::default(),
            sessions_page: Default::default(),
            keyboard: false,
            board: None,
            board_at: None,
            board_rel: None,
            people_page: Default::default(),
            scripts_page: Default::default(),
            roles_asked: None,
            router_changed: std::time::Instant::now(),
            others: Vec::new(),
            media: Vec::new(),
            seen: Vec::new(),
            take_hold: None,
            fog_closing: false,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The session's role: the manager's while one runs the sessions (between two, the last one's), else the menu's.
    fn role(&self, view: Option<&crate::session::View>) -> Role {
        use crate::session::Role as S;
        match view.and_then(|v| v.role.as_ref()) {
            Some(S::Opener { .. }) => Role::Opener,
            Some(S::Joiner { .. }) => Role::Joiner,
            Some(S::Alone) => Role::Alone,
            None => self.role,
        }
    }

    /// The open section.
    pub fn section(&self) -> Section {
        self.section
    }

    /// The open section's page now.
    pub fn page(&self, now_unix: u64) -> PanelSpec {
        self.page_of(self.section, now_unix)
    }

    fn panels(&mut self, page: &mut PanelSpec, custom: bool) -> (PanelSpec, [Option<f64>; 2]) {
        let root = self.section.primary();
        let buttons = match root {
            Section::Settings => {
                let mut categories = Vec::new();
                let launch = self.host.launch().is_some();
                if launch {
                    categories.push(Button::new(id::DISPLAY, "Display"));
                }
                categories.push(Button::new(Section::Settings.node(), if launch { "Sound" } else { "Voice" }));
                if launch {
                    categories.push(Button::new(id::SYSTEM, "System"));
                    categories.push(Button::new(id::NETWORK, "Network"));
                }
                categories.push(Button::new(id::DEBUG, "Debug views"));
                categories.push(Button::new(Section::Leave.node(), Section::Leave.name()));
                categories
            }
            Section::People => self.people_page.directory.clone(),
            _ if self.section == Section::MyDomain => vec![
                Button::new(Section::Sessions.node(), "Domains"),
                Button::new(Section::MyDomain.node(), "Inventory"),
            ],
            _ if custom => self.sessions_page.directory.clone(),
            _ => vec![
                Button::new(Section::Sessions.node(), "Current domain"),
                Button::new(Section::MyDomain.node(), "Inventory"),
            ],
        };
        let mut directory = PanelSpec {
            title: Some(root.name().into()),
            lines: if buttons.is_empty() { vec!["No one else is here".into()] } else { vec![] },
            buttons,
            left: false,
        };
        self.directory_scroll.window(&mut directory.buttons);
        let right = if custom {
            match self.section {
                Section::People => self.people_page.pager.fraction(),
                Section::Sessions => self.sessions_page.pager.fraction(),
                _ => None,
            }
        } else {
            if self.section == Section::Settings {
                page.buttons
                    .retain(|b| b.id != id::DEBUG && b.id != id::SETTINGS_BACK && b.id != Section::Leave.node());
                if self.configuration == Configuration::Sound {
                    page.title = Some(if self.host.launch().is_some() { "Sound" } else { "Voice" }.into());
                }
            }
            self.button_scroll.window(&mut page.buttons);
            self.button_scroll.fraction()
        };
        (directory, [self.directory_scroll.fraction(), right])
    }

    fn scroll_to(&mut self, rail: usize, at: f64) {
        self.confirm = None;
        if rail == 0 {
            self.directory_scroll.scroll(at);
        } else if self.dash.as_ref().is_some_and(Gnomon::has_custom) {
            match self.section {
                Section::People => self.people_page.pager.scroll(at),
                Section::Sessions => self.sessions_page.scroll(at),
                _ => {}
            }
        } else {
            self.button_scroll.scroll(at);
        }
    }

    /// The open section's own page (`PageView`), if it draws one: Sessions with the server browser (M2 F2), People
    /// (crate::people_page), or My Domain's map while the host has one (crate::mydomain).
    fn sync_custom(&mut self, now_unix: u64) -> Option<Box<dyn pe_render::gnomon::PageView>> {
        self.hear_roles();
        let browser = self.host.browser();
        if let Some(b) = &browser {
            b.set_open(self.open && self.section == Section::Sessions);
        }
        match self.section {
            Section::Sessions => {
                // Shipped worlds remain available even if discovery failed to start.
                if browser.is_none() && self.host.launch().is_none() {
                    return None;
                }
                let plain = self.spec(now_unix);
                let listing = browser.as_ref().map(|b| b.listing());
                let view = self.host.sessions();
                let (access, access_status) =
                    self.host.access().map_or((None, Default::default()), |(a, s)| (Some(a), s));
                let connected = view.as_ref().map(|v| v.connected.clone()).unwrap_or_default();
                let behind_s = view.as_ref().and_then(|v| v.behind_s);
                let here_line = view.as_ref().and_then(|v| v.line);
                let install = view.as_ref().and_then(|v| v.install.clone());
                let gov = self.host.gov();
                let ctx = crate::sessions_page::Ctx {
                    listing: listing.as_ref(),
                    access,
                    access_status,
                    ranges: self.host.has_ranges(),
                    coming: view.as_ref().is_some_and(|v| v.coming),
                    own_version: view.as_ref().and_then(|v| v.own_version.clone()),
                    home: self.host.in_home(),
                    in_safe: self.host.in_safe_courtyard(),
                    own_reach: self.host.own_reach(),
                    label: view.as_ref().map_or("", |v| v.label.as_str()),
                    busy: self.leaving || view.as_ref().is_some_and(|v| v.step.is_some()),
                    failure: view.as_ref().and_then(|v| v.failure.clone()),
                    session_buttons: plain.buttons,
                    session_lines: plain.lines,
                    now_unix,
                    keyboard: self.keyboard,
                    connect_room: 1 + connected.len() < crate::session::MAX_DOMAINS,
                    connected,
                    behind_s,
                    unlinked: view.as_ref().map(|v| v.unlinked.clone()).unwrap_or_default(),
                    here_line: here_line.map(|l| l.0.0),
                    shipped: view.as_ref().and_then(|v| v.shipped),
                    version: view.as_ref().and_then(|v| v.version),
                    install,
                    held: view.as_ref().map(|v| v.scripts.1).unwrap_or_default(),
                    answers: crate::serve::answers(),
                    served: crate::serve::log().newest(crate::sessions_page::SERVED_ROWS),
                    invited: self.host.invited(),
                    scripts: self.host.scripts().map(|s| {
                        // Only the names of its rows are read while another page of Domains shows.
                        if self.sessions_page.shows_scripts() {
                            self.scripts_page.spec(&s, std::time::Instant::now())
                        } else {
                            self.scripts_page.close();
                            Default::default()
                        }
                    }),
                    joins: self.host.joining().map(|j| j.texts(now_unix)).unwrap_or_default(),
                    back: self.host.joining().and_then(|j| j.back()),
                    mine: match (self.host.desk(), &gov) {
                        (Some(d), Some((t, me, _))) => d.asking().mine(t, me),
                        _ => Default::default(),
                    },
                    gov,
                };
                Some(self.sessions_page.view(&ctx))
            }
            Section::People => {
                let settings = self.host.settings();
                let split = self.host.desync_choice().map(|c| c.view().rows).unwrap_or_default();
                self.people_page.set_split(split);
                let unlinked = self.host.sessions().map(|v| v.unlinked).unwrap_or_default();
                self.people_page.set_unlinked(unlinked);
                // (The Private item) Invite and Remove while the domain has an Access row.
                let invited = self.host.access().map(|_| self.host.invited());
                self.people_page.set_invited(invited);
                let gov = self.host.gov();
                let asks = match (self.host.desk(), &gov) {
                    (Some(d), Some((t, me, _))) if t.is_admin(me) => d.asking().asks(t),
                    _ => Vec::new(),
                };
                self.people_page.set_asks(asks, std::time::Instant::now());
                self.people_page.set_gov(gov);
                if let Some(said) = self.host.cleared_of() {
                    self.people_page.note(said);
                }
                if let Some((who, n, reach)) = self.host.counted_of() {
                    self.people_page.counted(who, n, reach);
                }
                let now = std::time::Instant::now();
                if self.people_page.kin_due(now)
                    && let Some(b) = &browser
                {
                    let (kin, read) = b.kin();
                    self.people_page.set_kin(kin, read.err(), now);
                }
                self.people_page.set_mail(self.host.mail());
                self.people_page.set_media(self.host.hidden().map(|h| (h, self.media.clone())));
                Some(self.people_page.view(&self.others, settings.as_ref()))
            }
            Section::MyDomain => {
                let p = self.host.my_domain()?;
                let note = p.status.clone().or_else(|| self.message.clone());
                self.my_domain.show(&p, note.as_deref());
                // (Q6) A browse's list is refreshed while its tab shows.
                if let (Some(id), Some(b)) = (self.my_domain.browse_id(), crate::browsing::installed()) {
                    b.shown(id);
                }
                Some(self.my_domain.view())
            }
            _ => None,
        }
    }

    /// A press of one of the Sessions page's own buttons (crate::sessions_page).
    fn press_sessions(&mut self, b: u32) {
        let now = self.host.unix_now();
        self.host.log(&format!("menu: sessions page {b:#x}"));
        if !crate::sessions_page::navigation(b) {
            self.host.dismiss();
        }
        if let Some(action) = self.sessions_page.press(b, now) {
            self.sessions_action(action);
        }
    }

    /// What Kin asked for about one person (crate::kin_page): a visit goes the Domains page's way, a change of the friends
    /// list to a thread of its own, since it waits for the disk.
    fn do_kin(&mut self, act: crate::kin_page::Act) {
        use crate::kin_page::Act;
        use crate::sessions_page::Action;
        let Some(browser) = self.host.browser() else { return };
        let who = match &act {
            Act::Connect(to, k) | Act::Join(to, k) => {
                let join = matches!(act, Act::Join(..));
                let (to, k) = (to.clone(), Some(*k));
                self.sessions_action(if join { Action::Join(to, k) } else { Action::Connect(to, k) });
                self.people_page.note("On the way: Domains shows how far.".into());
                return;
            }
            Act::Add(k) | Act::Remove(k) | Act::HideAdded(k) | Act::Confide(k, _) => *k,
        };
        // By key in its short form, as every line of the log names a player.
        let name = crate::people_page::name(&who);
        self.host.log(&format!("menu: people: asked: {}", crate::kin_page::done(&act, &name, Ok(()))));
        let answers = self.people_page.answers();
        let job = move || {
            let how = match &act {
                Act::Add(k) => browser.add_friend(*k),
                Act::Remove(k) => browser.remove_friend(*k),
                Act::HideAdded(k) => browser.hide_added(*k),
                Act::Confide(k, on) => browser.confide(*k, *on),
                Act::Connect(..) | Act::Join(..) => Ok(()),
            };
            let said = crate::kin_page::done(&act, &name, how);
            *answers.lock().unwrap_or_else(|e| e.into_inner()) = Some(said);
        };
        if let Err(e) = std::thread::Builder::new().name("pe-friends".into()).spawn(job) {
            self.people_page.note(format!("Couldn't change it: {e}"));
        }
    }

    /// An admin's answer to what a guest asked: a No every game hears, or a change of their roles.
    fn answer_ask(&mut self, (who, right, allow): crate::people_page::Answered) {
        let (Some(desk), Some((table, ..))) = (self.host.desk(), self.host.gov()) else { return };
        // A No is about the player; what is allowed is only what the admin read.
        if allow && !desk.asking().still(&table, who, right) {
            return self.people_page.note(format!("{} doesn't ask for that any more", crate::people_page::name(&who)));
        }
        let (name, what) = (crate::people_page::name(&who), crate::roles_page::asks_to(right));
        self.host.log(&format!("menu: roles: {name} {what}: {}", if allow { "allowed" } else { "no" }));
        if !allow {
            desk.asking().refuse(who);
        } else if let Some(c) = crate::roles_page::allow(&table, who, right) {
            self.roles_asked = self.host.change_roles(c);
        }
    }

    /// A press on a page about roles (crate::roles_page), under Kin or Domains.
    fn press_roles(&mut self, b: u32) {
        if let Some(right) = crate::roles_page::RolesPage::asked(b) {
            self.host.log(&format!("menu: roles: {}", crate::roles_page::asks_to(right)));
            if let Some(d) = self.host.desk() {
                d.asking().ask(right);
            }
            return;
        }
        // Any number does for a new role's id.
        let fresh = self.host.unix_now() as u32;
        let change = if self.section == Section::People {
            self.people_page.press_rights(b, fresh)
        } else {
            self.sessions_page.press_roles(b, self.host.gov().as_ref(), fresh)
        };
        if let Some(c) = change {
            self.host.log(&format!("menu: roles: {c:?}"));
            self.roles_asked = self.host.change_roles(c);
        }
    }

    /// What became of the last change of roles, under the page, if it says anything.
    fn hear_roles(&mut self) {
        let Some(a) = self.roles_asked.and_then(|n| self.host.roles_answer(n)) else { return };
        self.roles_asked = None;
        if let Some(said) = crate::roles_page::told(&a) {
            self.host.log(&format!("menu: roles: {said}"));
            match self.section {
                Section::People => self.people_page.note(said.into()),
                _ => self.sessions_page.say(said),
            }
        }
    }

    /// Whether the Sessions page with the server browser is what the open dash shows.
    fn sessions_shown(&self) -> bool {
        self.open
            && self.section == Section::Sessions
            && (self.host.browser().is_some() || self.host.launch().is_some())
    }

    /// Keys typed on the window while the Sessions page's address box has the keyboard (crate::sessions_page).
    fn type_sessions(&mut self, keys: &[Typed]) {
        let now = self.host.unix_now();
        let busy = self.leaving || self.host.sessions().is_some_and(|v| v.step.is_some());
        if let Some(action) = self.sessions_page.type_keys(keys, busy, now) {
            self.host.log("menu: sessions page typed");
            self.sessions_action(action);
        }
    }

    /// What a press on the Sessions page asked for.
    fn sessions_action(&mut self, action: crate::sessions_page::Action) {
        use crate::sessions_page::Action;
        let browser = self.host.browser();
        let said = match action {
            Action::Join(addr, pinned) => {
                if self.host.join_address(addr.clone(), pinned) {
                    format!("Asking {addr}…")
                } else {
                    "Joining by address needs the in-game sessions".into()
                }
            }
            Action::Connect(addr, pinned) => {
                if self.host.connect_address(addr.clone(), pinned) {
                    format!("Connecting to {addr} in the background…")
                } else {
                    "Connecting needs the in-game sessions".into()
                }
            }
            // (Q6) Browse without joining: its tab opens on the My Domain page.
            Action::Browse(addr, key, label) => match crate::browsing::installed() {
                Some(b) => {
                    let id = b.open(addr, key, label.clone());
                    self.section = Section::MyDomain;
                    self.my_domain.show_browse(id);
                    format!("Browsing {label}…")
                }
                None => "Browsing needs the in-game sessions".into(),
            },
            Action::Enter(id) => {
                if self.host.enter(id) {
                    "Entering…".into()
                } else {
                    "Entering needs the in-game sessions".into()
                }
            }
            Action::EnterHome => {
                if self.leaving
                    || self.host.in_home()
                    || self.host.in_safe_courtyard()
                    || self.host.sessions().is_some_and(|v| v.step.is_some() || v.connected.iter().any(|c| c.home))
                {
                    return;
                }
                self.host.my_domain_act(crate::mydomain::Act::Enter, None).unwrap_or_default()
            }
            Action::WithoutScripts => {
                if self.host.open_without_scripts() {
                    "Opening My Domain without its scripts…".into()
                } else {
                    "Opening My Domain needs the in-game sessions".into()
                }
            }
            Action::StartScripts => {
                self.host.start_scripts();
                "The scripts are starting.".into()
            }
            Action::JoinAgain if self.host.join_again() => "Your own version is saved first.".into(),
            Action::JoinAgain => "That needs the in-game sessions".into(),
            Action::Open(w) => {
                if self.host.open_shipped(w) {
                    format!("Opening the {}…", w.name().to_lowercase())
                } else {
                    "Opening another world needs the in-game sessions".into()
                }
            }
            Action::OpenSaved(v) => {
                if self.host.open_saved(v) {
                    "Opening the saved version…".into()
                } else {
                    "Opening a saved version needs the in-game sessions".into()
                }
            }
            Action::DeleteSaved(v) => match &browser {
                Some(br) => {
                    br.delete_saved(v);
                    "Deleting it…".into()
                }
                None => String::new(),
            },
            Action::DeleteLog(dir) => match &browser {
                Some(br) => {
                    br.delete_log(dir);
                    "Deleting it…".into()
                }
                None => String::new(),
            },
            Action::PutBack(v) => {
                if let Some(j) = self.host.joining() {
                    j.ask(crate::put_back::Ask::Look(v));
                }
                String::new()
            }
            Action::StopPutBack(v) => {
                if let Some(j) = self.host.joining() {
                    j.ask(crate::put_back::Ask::Stop(v));
                }
                String::new()
            }
            Action::Joining(matter, press) => {
                if let Some(j) = self.host.joining() {
                    j.press(matter, press);
                }
                String::new()
            }
            Action::StayHere => {
                if self.host.cancel() {
                    "You're staying here".into()
                } else {
                    String::new()
                }
            }
            Action::Disconnect(id) => {
                if self.host.disconnect(id) {
                    "Disconnecting…".into()
                } else {
                    "Disconnecting needs the in-game sessions".into()
                }
            }
            Action::SetJoinable(on) => {
                self.host.set_joinable(on);
                format!("Joinable: turning it {}…", if on { "on" } else { "off" })
            }
            Action::SetReach(r) => {
                self.host.set_reach(r);
                let what = if r == pe_world::components::Reach::Lan { "on" } else { "off" };
                format!("{}: turning it {what}…", crate::address::LAN_ONLY_ROW)
            }
            Action::SetBrowsable(on) => {
                self.host.set_browsable(on);
                format!("Browsable: turning it {}…", if on { "on" } else { "off" })
            }
            Action::SetWho(who) => {
                self.host.set_who(who);
                format!("Visibility: setting {}…", who.label())
            }
            Action::SetRange(to) => {
                self.host.set_range(to);
                format!("{}: setting {}…", crate::address::RANGE_ROW, to.label())
            }
            Action::Invite(k) => {
                crate::invite::ask(k, true);
                format!("Inviting {}…", crate::leave::player(k))
            }
            Action::Uninvite(k) => {
                crate::invite::ask(k, false);
                format!("Taking back the invite of {}…", crate::leave::player(k))
            }
            Action::SetAnswers(on) => match crate::serve::set_answers(on) {
                Ok(()) if on => "This machine answers browsing again".into(),
                Ok(()) => "This machine no longer answers browsing".into(),
                Err(e) => format!("This machine's browsing switch is set, but wasn't saved: {e}"),
            },
            Action::Favourite(row) => match browser.map(|br| br.favourite(&row)) {
                Some(Ok(())) => format!("Saved {}", row.label),
                Some(Err(e)) => format!("Couldn't save the favourites: {e}"),
                None => String::new(),
            },
            Action::AddFavourite(a) => match browser.map(|br| br.add(&a)) {
                Some(Ok(())) => format!("Saved {a}"),
                Some(Err(e)) => e,
                None => String::new(),
            },
            Action::ForgetDomain(id, visit) => {
                if browser.is_some_and(|br| br.forget_offline_visit(id, visit)) {
                    self.sessions_page.reset_pane();
                    "Forgot this domain".into()
                } else {
                    "This domain changed. Check the list again.".into()
                }
            }
            Action::Forget(a) => match browser.map(|br| br.unfavourite(&a)) {
                Some(Ok(())) => format!("Forgot {a}"),
                Some(Err(e)) => format!("Couldn't save the favourites: {e}"),
                None => String::new(),
            },
            Action::TrustKey(a, k) => {
                if let Some(br) = &browser
                    && let Err(e) = br.trust_new_key(&a, k)
                {
                    crate::err!("menu: couldn't save the favourites: {e}");
                }
                match crate::address::parse_target(&a) {
                    Ok(addr) if self.host.join_address(addr.clone(), Some(k)) => format!("Asking {addr}…"),
                    Ok(_) => "Joining by address needs the in-game sessions".into(),
                    Err(e) => e,
                }
            }
            Action::Paste => match self.host.paste_in("") {
                Ok(t) => {
                    self.sessions_page.paste(&t);
                    String::new()
                }
                Err(e) => format!("Couldn't paste: {e}"),
            },
        };
        if !said.is_empty() {
            self.host.log(&format!("menu: {said}"));
            self.sessions_page.say(said);
        }
    }

    /// A section's page now: its title, its buttons, then its lines and the last message.
    pub fn page_of(&self, s: Section, now_unix: u64) -> PanelSpec {
        let mut spec = match s {
            Section::Sessions => {
                let mut page = self.spec(now_unix);
                if !self.leaving && !self.host.sessions().is_some_and(|v| v.step.is_some()) {
                    page.buttons.push(Button::new(Section::MyDomain.node(), "Inventory"));
                }
                return page;
            }
            Section::Leave => {
                let view = self.host.sessions();
                let swapping = view.as_ref().is_some_and(|v| v.step.is_some());
                let mut b = Vec::new();
                if !swapping && matches!(self.role(view.as_ref()), Role::Joiner) {
                    b.push(Button::new(id::LEAVE, LEAVE_DOMAIN));
                }
                b.push(Button::new(id::QUIT, "Quit"));
                PanelSpec { left: false, title: None, buttons: b, lines: Vec::new() }
            }
            Section::MyDomain => self.side_spec(),
            Section::People => PanelSpec {
                left: false,
                title: None,
                buttons: Vec::new(),
                lines: vec!["Your contacts will be here:".into(), "friends, requests, confidants, blocked".into()],
            },
            Section::Settings => {
                let mut buttons = Vec::new();
                let mut lines = Vec::new();
                if let Some(v) = self.host.settings().and_then(|s| s.get_int("voice.volume")) {
                    buttons.push(Button { id: id::VOICE_DOWN, label: "Voices quieter".into(), enabled: v > 0 });
                    buttons.push(Button { id: id::VOICE_UP, label: "Voices louder".into(), enabled: v < 200 });
                    lines.push(format!("Voice volume: {v}%"));
                }
                if self.configuration == Configuration::Debug {
                    // (12-21 point 3) The debug switches have a page of their own, so Settings fits above the dial.
                    buttons.clear();
                    lines.clear();
                    buttons.extend([
                        Button::new(id::LAG, lag_label()),
                        Button::new(id::GROUPS, groups_label()),
                        Button::new(id::MARKERS, markers_label()),
                        Button::new(id::AHEAD, ahead_label()),
                    ]);
                    buttons.extend(crate::resimview::Part::ALL.iter().enumerate().map(|(i, p)| {
                        let state = if crate::resimview::shown(*p) { "on" } else { "off" };
                        Button::new(id::RESIM + i as u32, format!("{}: {state}", p.name()))
                    }));
                    buttons.push(Button::new(id::SETTINGS_BACK, "Back to Configuration"));
                } else {
                    if let Some(l) = self.host.launch() {
                        let group = match self.configuration {
                            Configuration::Sound => l.sound(),
                            Configuration::Display => l.display(),
                            Configuration::System => l.system(),
                            Configuration::Network => {
                                let state = crate::router::installed().map(|router| router.state());
                                l.network(state.as_ref(), self.router_changed.elapsed())
                            }
                            Configuration::Debug => unreachable!(),
                        };
                        if self.configuration != Configuration::Sound {
                            buttons.clear();
                            lines.clear();
                        }
                        lines.extend(group.panel_lines());
                        buttons.extend(group.buttons);
                    }
                    buttons.push(Button::new(id::DEBUG, "Debug views"));
                    buttons.push(Button::new(Section::Leave.node(), Section::Leave.name()));
                }
                PanelSpec { left: false, title: None, buttons, lines }
            }
        };
        spec.title = Some(match s {
            Section::Settings if self.configuration == Configuration::Debug => "Debug views".into(),
            Section::Settings if self.configuration == Configuration::Display => "Display".into(),
            Section::Settings if self.configuration == Configuration::System => "System".into(),
            Section::Settings if self.configuration == Configuration::Network => "Network".into(),
            _ => s.name().into(),
        });
        self.confirming(&mut spec.buttons, now_unix);
        if self.leaving {
            spec.buttons.iter_mut().for_each(|x| x.enabled = false);
        }
        spec.lines.extend(self.cut_off_lines(now_unix));
        if let Some(m) = &self.message {
            spec.lines.extend(m.lines().map(crate::player_name::dress));
        }
        spec
    }

    /// Who may lose touch with the others if `b` leaves now ([`crate::unlinked`]). Quit and Restart leave every domain this
    /// machine is in, the other buttons only the present one.
    fn cut_off_by(&self, b: u32) -> crate::unlinked::Unlinked {
        let Some(view) = self.host.sessions() else { return Default::default() };
        match b {
            id::QUIT | id::RESTART => view.connected.into_iter().fold(view.unlinked, |u, c| u.and(c.unlinked)),
            id::LEAVE | id::NEW_SESSION => view.unlinked,
            _ => Default::default(),
        }
    }

    /// The question's lines about them: as they were at the press, for as long as they are true.
    fn cut_off_lines(&self, now_unix: u64) -> Vec<String> {
        let asked = self.confirm.filter(|(b, until)| now_unix <= *until && !self.cut_off_by(*b).is_none());
        let text = asked.and(self.cut_off.as_deref()).map(crate::player_name::dress).unwrap_or_default();
        crate::sessions_page::wrapped(&text, 41)
    }

    /// A press waiting for its second says so on its button.
    fn confirming(&self, b: &mut [Button], now_unix: u64) {
        if let Some((c, until)) = self.confirm
            && now_unix <= until
            && let Some(x) = b.iter_mut().find(|x| x.id == c)
        {
            x.label = match c {
                id::QUIT => "Press again to quit".into(),
                id::RESTART => "Press again to restart".into(),
                id::LEAVE | id::NEW_SESSION if self.cut_off_by(c).is_none() => return,
                id::LEAVE | id::NEW_SESSION => "Press again to leave".into(),
                _ => "Press again to join".into(),
            };
        }
    }

    /// Whether the world mic is open: the store's `voice.mic`, off without voice.
    fn mic_on(&self) -> bool {
        self.host.settings().and_then(|s| s.get_bool("voice.mic")).unwrap_or(false)
    }

    /// The dial now.
    /// A desync stands, or a friend wrote: the dial marks Kin (crate::desync_choice, crate::messages).
    fn standing_alert(&self) -> bool {
        self.host.desync_choice().is_some_and(|c| c.view().alert)
            || self.host.mail().is_some_and(|m| !m.unread().is_empty())
    }

    pub fn dial(&self) -> DialSpec {
        let mut nodes: Vec<Node> = Section::PRIMARY
            .iter()
            .map(|s| Node { id: s.node(), label: s.name().into(), glyph: s.glyph(), place: Place::Orbit })
            .collect();
        if let Some(v) = self.host.sessions()
            && v.step.is_none()
            && v.behind_s.is_some()
            && self.role(Some(&v)) != Role::Alone
            && !self.leaving
        {
            nodes.push(Node { id: id::CATCH_UP, label: "Catch up".into(), glyph: Glyph::CatchUp, place: Place::Aux });
        }
        let (label, glyph) = if self.mic_on() { ("Mic on", Glyph::Mic) } else { ("Mic off", Glyph::MicOff) };
        nodes.push(Node { id: id::MIC, label: label.into(), glyph, place: Place::Left });
        nodes.push(Node { id: id::CLOSE, label: "Close".into(), glyph: Glyph::Close, place: Place::Right });
        DialSpec {
            nodes,
            selected: Some(self.section.primary().node()),
            alert: self.standing_alert().then_some(Section::People.node()),
            waits: self.host.joining().is_some_and(|j| j.waits()).then_some(Section::Sessions.node()),
        }
    }

    /// The Sessions page's content now.
    pub fn spec(&self, now_unix: u64) -> PanelSpec {
        let mut b = Vec::new();
        let mut lines = Vec::new();
        let view = self.host.sessions();
        // A swap under way (D2): its step and seconds, Cancel while it can be, Quit; nothing else to press.
        if let Some(step) = view.as_ref().and_then(|v| v.step.as_ref()) {
            lines.push(step.line(std::time::Instant::now()));
            let cancellable = matches!(
                step,
                crate::session::Step::Leaving { .. }
                    | crate::session::Step::Joining { ready: false, .. }
                    | crate::session::Step::Entering { closing: true, .. }
            );
            if cancellable {
                b.push(Button::new(id::CANCEL, "Cancel"));
            }
            let asked = self.confirm.is_some_and(|(c, until)| c == id::QUIT && now_unix <= until);
            b.push(Button::new(id::QUIT, if asked { "Press again to quit" } else { "Quit" }));
            b.push(Button::new(id::CLOSE, "Close menu"));
            if self.leaving {
                for x in &mut b {
                    x.enabled = false;
                }
            }
            lines.extend(self.cut_off_lines(now_unix));
            if let Some(m) = &self.message {
                lines.extend(m.lines().map(crate::player_name::dress));
            }
            return PanelSpec { left: false, title: Some(Section::Sessions.name().into()), buttons: b, lines };
        }
        // The last swap's failure stays until it is dismissed (D3).
        if let Some(f) = view.as_ref().and_then(|v| v.failure.as_ref()) {
            lines.extend(f.lines().map(crate::player_name::dress));
            if view.as_ref().is_some_and(|v| v.rejoin.is_some()) {
                b.push(Button::new(id::REJOIN, "Ask to join again"));
            }
            b.push(Button::new(id::DISMISS, "OK"));
        }
        // D8: the port this session took instead, which others join at.
        if let Some(crate::session::Role::Opener { warning: Some(w), .. }) = view.as_ref().and_then(|v| v.role.as_ref())
        {
            lines.push(w.clone());
        }
        match &self.role(view.as_ref()) {
            // Every member is a member alike (no host; the user, 11-30): each sees who may join and can be joined
            // through. The buttons differ only by where this machine came from: one that joined leaves this domain,
            // one that started it starts another.
            Role::Opener => {
                b.push(Button::new(id::NEW_SESSION, "New session"));
                if self.host.in_builtins() {
                    lines.push(crate::mydomain::BUILTINS_NOTE.into());
                }
                lines.push(who_may_join_line(self.host.access().map(|(a, _)| a.visibility())));
            }
            Role::Joiner => {
                b.push(Button::new(id::LEAVE, LEAVE_DOMAIN));
                lines.push(who_may_join_line(self.host.access().map(|(a, _)| a.visibility())));
            }
            Role::Alone => {
                b.push(Button::new(id::NEW_SESSION, "New session"));
            }
        }
        // A member's link (@coordinator-opus): the note under the status. The world plays on, so nothing else changes.
        if let Some(note) = self.host.link_note() {
            lines.extend(note.lines);
        }
        self.confirming(&mut b, now_unix);
        if self.leaving {
            for x in &mut b {
                x.enabled = false;
            }
        }
        lines.extend(self.cut_off_lines(now_unix));
        if let Some(m) = &self.message {
            lines.extend(m.lines().map(crate::player_name::dress));
        }
        PanelSpec { left: false, title: Some(Section::Sessions.name().into()), buttons: b, lines }
    }

    /// What can't be called back fires only once held for [`HOLD_S`](crate::desync_choice::HOLD_S), like a lever: Take their
    /// world (crate::desync_choice), and an admin's answer about two histories (crate::joining). `held` is the page button a
    /// pointer holds down this frame. The button fills as the hold goes; let go early and nothing happens.
    fn hold_take(&mut self, held: Option<u32>, now: pe_seams::HostTime) {
        let take = held.filter(|b| match self.section {
            Section::People => crate::people_page::is_held(*b),
            Section::Sessions => self.sessions_page.held(*b).is_some(),
            _ => false,
        });
        match (take, self.take_hold) {
            (Some(b), Some((h, start, fired))) if h == b => {
                if !fired && now.secs_since(start) >= crate::desync_choice::HOLD_S {
                    self.take_hold = Some((b, start, true));
                    self.held_through(b);
                }
            }
            (Some(b), _) => self.take_hold = Some((b, now, false)),
            (None, Some((b, _, false))) => {
                self.take_hold = None;
                if crate::sessions_page::owns(b) {
                    self.sessions_page.say("Hold it until it fills; nothing was done.");
                } else {
                    self.people_page.note("Hold it until it fills; nothing was changed.".into());
                }
            }
            (None, _) => self.take_hold = None,
        }
        let fill = self.take_hold.filter(|(_, _, fired)| !fired).map(|(b, start, _)| {
            let part = (now.secs_since(start) / crate::desync_choice::HOLD_S).clamp(0.0, 1.0);
            // In 5 % steps, so the page is drawn again at most 20 times in a hold.
            (b, ((part * 20.0).floor() as u8) * 5)
        });
        self.people_page.set_fill(fill);
        self.sessions_page.set_fill(fill);
    }

    /// The hold of `b` is full.
    fn held_through(&mut self, b: u32) {
        use crate::sessions_page::Filled;
        if let (Some(held), Some(j)) = (self.sessions_page.held(b), self.host.joining()) {
            self.host.log(&format!("menu: sessions: held through: {held:?}"));
            match held {
                Filled::Answer(all, answer) => {
                    all.into_iter().for_each(|m| j.press(m, crate::joining::Press::Says(answer)));
                }
                Filled::Back(v) => j.ask(crate::put_back::Ask::Go(v)),
            }
        } else if let Some(act) = self.people_page.confide_of(b) {
            self.do_kin(act);
        } else if let (Some(who), Some(choice)) = (self.people_page.take_of(b), self.host.desync_choice()) {
            choice.press(who);
            let them = crate::people_page::name(&who).replacen("Player", "player", 1);
            self.host.log(&format!("menu: people: take their world: {them}"));
            self.people_page.note(format!("Taking {them}'s world…"));
        }
    }

    /// Press button `b`.
    pub fn press(&mut self, b: u32) {
        use pe_render::gnomon::Symbol;
        // Only a deliberate press changes the illustrated setting. Hover, ray capture and
        // a scroll release over another row leave the selected model alone.
        match b {
            id::DEBUG => self.debug_symbol = Symbol::Debug,
            id::LAG => self.debug_symbol = Symbol::Lag,
            id::GROUPS => self.debug_symbol = Symbol::Groups,
            id::MARKERS => self.debug_symbol = Symbol::Beacon,
            id::AHEAD => self.debug_symbol = Symbol::Ahead,
            i if (id::RESIM..id::RESIM + crate::resimview::Part::ALL.len() as u32).contains(&i) => {
                self.debug_symbol = Symbol::Trace((i - id::RESIM) as usize);
            }
            _ => {}
        }
        if crate::sessions_page::owns(b) {
            return self.press_sessions(b);
        }
        if crate::scripts_page::owns(b) {
            self.host.log(&format!("menu: scripts page {b:#x}"));
            if let Some(s) = self.host.scripts()
                && self.scripts_page.press(b, &s, std::time::Instant::now())
            {
                self.sessions_page.pager = Default::default();
            }
            return;
        }
        if crate::roles_page::owns(b) {
            return self.press_roles(b);
        }
        // A press of anything else lets go of the keyboard.
        self.sessions_page.unfocus();
        if crate::people_page::owns(b) {
            let settings = self.host.settings();
            if let Some(said) = self.people_page.press(b, settings.as_ref()) {
                self.host.log(&format!("menu: people: {said}"));
            }
            if let Some(answer) = self.people_page.take_answer() {
                self.answer_ask(answer);
            }
            if let Some(who) = self.people_page.take_count() {
                self.host.spawn(crate::spawn::Job::CountOf(who));
            }
            if let Some(who) = self.people_page.take_clear() {
                let name = crate::people_page::name(&who);
                self.host.log(&format!("menu: people: delete everything {name} brought"));
                self.host.spawn(crate::spawn::Job::ClearOf(who));
                self.people_page.note(format!("Deleting what {name} brought…"));
            }
            if let Some(act) = self.people_page.take_act() {
                self.do_kin(act);
            }
            return;
        }
        if self.section == Section::MyDomain
            && self.dash.as_ref().is_some_and(Gnomon::has_custom)
            && crate::mydomain::bid::is_mine(b)
        {
            self.my_domain_hit(PageHit::Button(b));
            return;
        }
        let now = self.host.unix_now();
        // The second press of a button that asked first; any other press takes the question back.
        let confirmed = self.confirm.take().is_some_and(|(c, until)| c == b && now <= until);
        let view = self.host.sessions();
        let ingame = view.is_some();
        if !confirmed {
            self.cut_off = crate::unlinked::warning(&self.cut_off_by(b));
            if let Some(w) = &self.cut_off {
                self.host.log(&format!("menu: {}: {w}", button_name(b)));
            }
        }
        let msg = match b {
            // Leaving goes at once, but for somebody who may lose touch: then the second press does.
            id::NEW_SESSION | id::LEAVE if !confirmed && self.cut_off.is_some() => {
                self.confirm = Some((b, now + CONFIRM_S));
                Some(String::new())
            }
            id::NEW_SESSION | id::LEAVE if ingame => {
                self.host.relaunch(Relaunch::NewSession);
                Some(String::new())
            }
            id::NEW_SESSION | id::LEAVE => {
                self.leaving = true;
                self.host.relaunch(Relaunch::NewSession);
                Some("Restarting in a new session of your own…".into())
            }
            id::CANCEL => Some(if self.host.cancel() {
                "Cancelled".into()
            } else {
                "They've let you in: this join can't be cancelled now".into()
            }),
            id::DISMISS => {
                self.host.dismiss();
                Some(String::new())
            }
            id::REJOIN => Some(if self.host.rejoin() { "Asking to join again…".into() } else { String::new() }),
            id::CATCH_UP => Some(if self.host.catch_up() { "Catching up…".into() } else { String::new() }),
            id::QUIT if confirmed => {
                self.leaving = true;
                self.host.quit();
                Some("Quitting…".into())
            }
            id::QUIT => {
                self.confirm = Some((b, now + CONFIRM_S));
                Some("Quit the game? Press Quit again to quit.".into())
            }
            id::CLOSE => {
                if self.open {
                    self.toggle();
                }
                None
            }
            b if (id::SPAWN..id::SPAWN + crate::spawn::Kind::ALL.len() as u32).contains(&b) => {
                let k = crate::spawn::Kind::ALL[(b - id::SPAWN) as usize];
                if let Some(h) = self.head {
                    // The head's level forward, from the same helper that places the panel.
                    let f = place_in_front(&h, 1.0, 0.0, 1.0).pos - h.pos;
                    let at = crate::spawn::in_front((h.pos - pe_seams::Pos::ORIGIN).0, f.0, k, &self.hands);
                    self.host.spawn(crate::spawn::Job::Spawn(k, at));
                }
                None
            }
            id::CLEAR => {
                self.host.spawn(crate::spawn::Job::Clear);
                None
            }
            id::WRIST => {
                self.toggle();
                None
            }
            id::MIC => Some(match self.host.settings() {
                Some(s) => {
                    let on = !self.mic_on();
                    let said = if on { "Mic on: players near you hear you" } else { "Mic off: no one hears you" };
                    match s.set("voice.mic", crate::settings::SettingValue::Bool(on)) {
                        Ok(()) => said.into(),
                        // Set in memory, so the switch did switch; only the file failed.
                        Err(crate::settings::SetError::Save(e)) => format!("{said} (for this run: not saved, {e})"),
                        Err(e) => format!("Couldn't switch the mic: {e}"),
                    }
                }
                // Not in this build, or it didn't start: either way, nothing to switch (@neon-reviewer).
                None => "Voice isn't running".into(),
            }),
            id::VOICE_DOWN | id::VOICE_UP => self.host.settings().map(|s| {
                let now = s.get_int("voice.volume").unwrap_or(100);
                let step = if b == id::VOICE_UP { VOICE_STEP } else { -VOICE_STEP };
                let v = (now + step).clamp(0, 200);
                match s.set("voice.volume", crate::settings::SettingValue::Int(v)) {
                    Ok(()) => format!("Voice volume {v}%"),
                    Err(crate::settings::SetError::Save(e)) => {
                        format!("Voice volume {v}% (for this run: not saved, {e})")
                    }
                    Err(e) => format!("Couldn't change it: {e}"),
                }
            }),
            id::LAG => Some(crate::lag::set_shown(!crate::lag::shown().load(std::sync::atomic::Ordering::Relaxed))),
            id::GROUPS => Some(pe_render::groups::toggle()),
            id::MARKERS => Some(pe_render::markers::toggle()),
            id::AHEAD => Some(crate::shown::set_simulate_ahead(
                !crate::shown::simulate_ahead().load(std::sync::atomic::Ordering::Relaxed),
            )),
            b if (id::RESIM..id::RESIM + crate::resimview::Part::ALL.len() as u32).contains(&b) => {
                let part = crate::resimview::Part::ALL[(b - id::RESIM) as usize];
                Some(crate::resimview::set_shown(part, !crate::resimview::shown(part)))
            }
            id::RESTART => self.host.launch().map(|l| {
                let to = !l.headset();
                let place = if to { "in VR" } else { "on the desktop" };
                if confirmed {
                    self.leaving = true;
                    self.host.relaunch(Relaunch::Display(to));
                    format!("Restarting {place}…")
                } else {
                    self.confirm = Some((b, now + CONFIRM_S));
                    format!("Restart the game {place}? You leave this domain.")
                }
            }),
            b if (id::SOUND_DOWN..=id::AGENTS).contains(&b) || b == id::SHADERS || crate::launch::is_runtime(b) => {
                self.host.launch().and_then(|l| l.press(b))
            }
            id::FIND_ME | id::ASK_ROUTER
                if self.section == Section::Settings
                    && self.configuration == Configuration::Network
                    && !self.leaving =>
            {
                let result = self.host.launch().and_then(|l| l.press(b));
                if result.is_some() {
                    self.router_changed = std::time::Instant::now();
                }
                result
            }
            id::DEBUG | id::DISPLAY | id::SYSTEM | id::NETWORK | id::SETTINGS_BACK => {
                self.section = Section::Settings;
                self.button_scroll = Pager::default();
                self.configuration = match b {
                    id::DEBUG => Configuration::Debug,
                    id::DISPLAY => Configuration::Display,
                    id::SYSTEM => Configuration::System,
                    id::NETWORK => Configuration::Network,
                    _ => Configuration::Sound,
                };
                self.message = None;
                None
            }
            b if (id::SECTION..id::SECTION + Section::ALL.len() as u32).contains(&b) => {
                self.directory_scroll = Pager::default();
                self.button_scroll = Pager::default();
                self.section = Section::ALL[(b - id::SECTION) as usize];
                self.configuration = Configuration::Sound;
                self.sessions_page.reset_pane();
                self.message = None;
                self.people_page.clear();
                None
            }
            _ => {
                self.host.log(&format!("{UNANSWERED} {b}"));
                None
            }
        };
        if b != id::WRIST && b != id::CLOSE {
            let said = msg.as_deref().map(|m| format!(": {}", m.replace('\n', " "))).unwrap_or_default();
            self.host.log(&format!("menu: {}{said}", button_name(b)));
        }
        // An empty message clears the last one (the manager's lines say what is under way).
        match msg {
            Some(m) if m.is_empty() => self.message = None,
            Some(m) => self.message = Some(m),
            None => {}
        }
        // People draws its own page, so a dial press's result (the mic switch) goes under its list too
        // (@neon-reviewer).
        if matches!(b, id::MIC | id::CATCH_UP)
            && self.section == Section::People
            && let Some(m) = &self.message
        {
            self.people_page.note(m.clone());
        }
    }

    /// The menu starts closed: the game starts in the home (the user, 2026-12-01: "no prompts, no ui, nothing"). If the
    /// home didn't open, the menu has why, so the status line says so until the menu is first opened.
    pub fn closed(mut self, status: std::sync::Arc<pe_render::notices::StatusLine>) -> Menu {
        self.open = false;
        if self.host.sessions().is_some_and(|v| v.failure.is_some()) {
            status.set_warning(UNOPENED, Some(HOME_UNOPENED));
            self.unread = Some(status);
        }
        self
    }

    fn toggle(&mut self) {
        self.open = !self.open;
        if let Some(status) = self.unread.take() {
            status.set_warning(UNOPENED, None);
        }
        self.host.log(if self.open { "menu: opened" } else { "menu: closed" });
        if self.open {
            self.dash = None; // placed again in front of the head
        } else {
            self.confirm = None;
            self.drag = None;
            self.scrolling = None;
        }
    }

    /// A hit on My Domain's map: the screen's answer, done by the host.
    fn my_domain_hit(&mut self, h: PageHit) {
        let Some(p) = self.host.my_domain() else { return };
        if let Some(act) = self.my_domain.hit(&p, h) {
            self.host.log(&format!("my domain: {act:?}"));
            self.message = self
                .host
                .my_domain_act(act, self.head.map(|head| crate::mydomain::TakeOutPose { head, floor_y: self.floor_y }));
        }
    }

    /// The spawn panel: a button per template, Clear, and the last result.
    fn side_spec(&self) -> PanelSpec {
        let mut buttons: Vec<Button> = crate::spawn::Kind::ALL
            .iter()
            .enumerate()
            .map(|(i, k)| Button::new(id::SPAWN + i as u32, k.name()))
            .collect();
        buttons.push(Button::new(id::CLEAR, "Clear"));
        if self.leaving {
            buttons.iter_mut().for_each(|b| b.enabled = false);
        }
        if !self.host.can_spawn() {
            return PanelSpec {
                left: false,
                title: None,
                buttons: Vec::new(),
                lines: vec!["Nothing to take out in this domain".into()],
            };
        }
        PanelSpec { left: false, title: None, buttons, lines: self.host.spawn_status().into_iter().collect() }
    }

    /// Whether a text field of the shown page has the keyboard.
    fn field_focused(&self) -> bool {
        match self.section {
            Section::People => self.open && self.people_page.focused(),
            _ => self.sessions_shown() && self.sessions_page.focused(),
        }
    }

    /// Every field lets go of the keyboard.
    fn unfocus(&mut self) {
        self.sessions_page.unfocus();
        self.people_page.unfocus();
    }

    /// Whether a text field is being typed where there is no other keyboard.
    fn typing_in_vr(&self, input: &UiInput) -> bool {
        self.open && input.draw_rays && !input.keyboard && self.field_focused()
    }

    /// The language the in-game keyboard opens in: the last one used.
    fn board_language(&self) -> Language {
        match self.host.settings().and_then(|s| s.get(LANGUAGE)) {
            Some(crate::settings::SettingValue::Text(t)) => Language::from_code(&t).unwrap_or_default(),
            _ => Language::default(),
        }
    }

    /// The in-game keyboard for this frame, where it stands now, while a text field is being typed in VR.
    fn open_board(&mut self, input: &UiInput, parent: WorldPose) -> Option<Keyboard> {
        if !self.typing_in_vr(input) {
            (self.board, self.board_at) = (None, None);
            return None;
        }
        let scale = input.scale;
        let mut k = self.board.take().unwrap_or_else(|| Keyboard::new(input.head, scale, self.board_language()));
        k.scale = scale;
        k.pose = match (self.board_at, self.board_rel, &self.dash) {
            (Some((at, rot)), _, _) => parent.moved(parent.rot * at * scale).with_rot(parent.rot * rot),
            (None, Some((at, rot)), _) => {
                let yaw = level(input.head.rot);
                input.head.moved(yaw * at * scale).with_rot(yaw * rot)
            }
            (None, None, Some(d)) => pe_render::keyboard::below(&d.anchor, scale),
            (None, None, None) => return None,
        };
        self.place_board(&k, parent, scale);
        Some(k)
    }

    fn place_board(&mut self, k: &Keyboard, parent: WorldPose, scale: f64) {
        self.board_at = Some(lies_from(&parent, &k.pose, scale));
    }

    /// The keyboard's frame: what it typed. Letting go of its handle keeps its place for the next time.
    fn step_board(&mut self, k: &mut Keyboard, input: &UiInput, parent: WorldPose, touches: &[Touch]) -> Vec<Typed> {
        let (dragged, language) = (k.dragged(), k.language());
        let typed = k.step(input.now, touches);
        if dragged {
            self.place_board(k, parent, input.scale);
            if !k.dragged() {
                let head = input.head.with_rot(level(input.head.rot));
                self.board_rel = Some(lies_from(&head, &k.pose, input.scale));
                self.host.log("menu: moved the keyboard");
            }
        }
        if k.language() != language
            && let Some(s) = self.host.settings()
        {
            let code = crate::settings::SettingValue::Text(k.language().code().into());
            if let Err(e) = s.set(LANGUAGE, code) {
                self.host.log(&format!("menu: the keyboard's language wasn't saved ({e})"));
            }
        }
        typed
    }

    fn attach(&mut self, parent: pe_render::pose::WorldPose, scale: f64) {
        self.attachment = self.dash.as_ref().map(|d| {
            let inv = parent.rot.inverse();
            (inv * pe_render::pose::offset_vec(d.anchor.pos - parent.pos) / scale, inv * d.anchor.rot)
        });
    }
}

/// The way a head faces, level.
fn level(rot: glam::DQuat) -> glam::DQuat {
    let f = rot * DVec3::NEG_Z;
    glam::DQuat::from_rotation_y((-f.x).atan2(-f.z))
}

/// Where `at` lies from `from`, at scale 1.
fn lies_from(from: &WorldPose, at: &WorldPose, scale: f64) -> (DVec3, glam::DQuat) {
    let inv = from.rot.inverse();
    (inv * pe_render::pose::offset_vec(at.pos - from.pos) / scale, inv * at.rot)
}

impl Ui for Menu {
    fn frame(&mut self, input: &UiInput) -> UiOutput {
        if let Some(l) = self.host.launch() {
            l.drew();
        }
        if input.toggled {
            self.toggle();
        }
        if let Some(l) = self.host.launch().filter(|_| !input.draw_rays) {
            l.at_window(self.open, input.toggled && self.open);
        }
        // (E2) The dash closes as an Enter's fog begins to: fog doesn't hide it (render.md 6). Opened again, it offers
        // Cancel.
        let step = self.host.sessions().and_then(|v| v.step);
        let closing = matches!(step, Some(crate::session::Step::Entering { closing: true, .. }));
        if closing && !std::mem::replace(&mut self.fog_closing, closing) && self.open {
            self.toggle();
        }
        self.fog_closing = closing;
        let now = self.host.unix_now();
        let mut out = UiOutput::default();
        self.keyboard = input.keyboard || input.draw_rays;
        let head = input.head;
        let scale = input.scale;
        // The other players for People, read only while it shows (the object list is long). Kept when a frame has no
        // view, so the list doesn't flicker.
        if self.open
            && self.section == Section::People
            && let Some(view) = &input.view
        {
            self.others = others_in(view);
            let far = far_from(view, &self.others, crate::player_name::others());
            self.others.extend(&far);
            self.others.sort();
            self.people_page.set_far(far);
            self.media = crate::hidden::media_of(view);
        }
        let poses = self.host.dash_poses();
        if poses.is_some()
            && let Some(view) = &input.view
        {
            self.seen = seen_in(view);
        }
        // The head places it once. Only virtual locomotion carries it after that.
        let f = input.parent.rot * DVec3::NEG_Z;
        let parent = input.parent.with_rot(glam::DQuat::from_rotation_y((-f.x).atan2(-f.z)));
        // The window draws no rays and uses desktop spacing.
        if self.open {
            let arrangement = if input.draw_rays { Arrangement::VR } else { Arrangement::WINDOW };
            // Recover an initial untracked pose without mistaking a stick move or turn
            // for a tracking jump. The camera and feet have different origins.
            let local_head = parent.rot.inverse() * pe_render::pose::offset_vec(head.pos - parent.pos) / scale;
            let place_now = self.dash.as_ref().is_none_or(|d| d.arrangement != arrangement)
                || self.camera_parent != input.camera_parent
                || self.initial_head.is_some_and(|p| p.distance(local_head) > 1.);
            if place_now {
                // The in-game keyboard comes along.
                self.board_at = None;
                self.camera_parent = input.camera_parent;
                self.initial_head = input.draw_rays.then_some(local_head);
            }
            let (dial, mut page) = (self.dial(), self.page(now));
            let custom = self.sync_custom(now);
            let (directory, rails) = self.panels(&mut page, custom.is_some());
            let place = || {
                let rel = self.rel.unwrap_or_else(|| Gnomon::default_rel(&arrangement));
                Gnomon::anchor_at(&head, rel, scale)
            };
            if let Some(d) = self.dash.as_mut() {
                // Moving an open instrument preserves its clock, including an in-flight turn.
                if place_now {
                    d.arrangement = arrangement;
                    d.set_anchor(place(), scale);
                } else if let Some((offset, rotation)) = self.attachment {
                    d.set_anchor(parent.moved(parent.rot * offset * scale).with_rot(parent.rot * rotation), scale);
                }
                d.dial = dial;
                d.set_page(page);
            } else {
                self.dash = Some(Gnomon::new(dial, page, place(), scale, arrangement));
                if input.draw_rays && !input.keyboard {
                    pe_render::keyboard::prepare(self.board_language());
                }
            }
            if place_now {
                self.attach(parent, scale);
            }
            if let Some(d) = self.dash.as_mut() {
                d.set_directory(directory, rails);
                d.set_custom(custom);
                d.advance(input.now, false);
            }
        }
        let mut board = self.open_board(input, parent);
        let mut touches = Vec::new();
        self.head = Some(head);
        self.floor_y = input
            .view
            .as_ref()
            .filter(|view| view.heads.iter().any(|head| head.own))
            .map(|view| (view.local_rig.pos - pe_seams::Pos::ORIGIN).0[1]);
        self.hands =
            input.rays.iter().filter(|r| r.pointer < 2).map(|r| (r.origin - pe_seams::Pos::ORIGIN).0).collect();
        // The wrist button follows the left hand; it is gone while that hand isn't tracked. The panel is kept while it
        // shows, so its image is made once, not every frame: a new image each frame was a new GPU texture each frame
        // (friend test 2026-11-26, the VR stall on NVIDIA 620.73 with the menu closed).
        match (input.wrist, self.wrist.as_mut()) {
            (Some(w), Some(p)) => {
                p.pose = wrist_place(&w, scale);
                p.scale = WRIST_SCALE * scale;
            }
            (Some(w), None) => {
                let spec = PanelSpec {
                    left: false,
                    title: None,
                    buttons: vec![Button::new(id::WRIST, "Menu")],
                    lines: Vec::new(),
                };
                self.wrist = Some(MenuPanel::new(spec, wrist_place(&w, scale), WRIST_SCALE * scale));
            }
            (None, _) => self.wrist = None,
        }
        // The pointer holding the tip moves the dash first, so this frame's hits see it where it now is.
        if let Some((p, dist)) = self.drag {
            match input.rays.iter().find(|r| r.pointer == p) {
                Some(r) if r.pressed && self.open => {
                    // Aim jitter under 2 mm is ignored: a held trigger or pinch shakes the ray (@xr-eng).
                    if let Some(d) = self.dash.as_mut()
                        && (r.at(dist) - d.tip()).length() > DRAG_DEADBAND_M * scale
                    {
                        d.move_tip_to(r.at(dist), &head);
                        self.attach(parent, scale);
                    }
                }
                _ => {
                    self.drag = None;
                    if let Some(d) = &self.dash {
                        self.rel = Some(Gnomon::rel_of(&head, &d.anchor, scale));
                        self.attach(parent, scale);
                        self.host.log("menu: moved the dash");
                    }
                }
            }
        }
        // Each ray: the nearest part it meets, and its presses.
        let (mut dial_hover, mut page_hover, mut wrist_hover) = (None, None, None);
        let (mut dial_held, mut page_held, mut wrist_held) = (false, false, false);
        // The page button a pointer holds down this frame: Take their world fires only after a hold.
        let mut held_button: Option<u32> = None;
        let mut grip = if self.drag.is_some() { Grip::Held } else { Grip::Plain };
        let mut presses = Vec::new();
        let mut points = Vec::new();
        let mut hits = Vec::new();
        let mut seen = [false; 3];
        // A press the in-game keyboard took: the field it types into keeps it.
        let mut on_board = false;
        for r in &input.rays {
            /// What a ray meets: a part of the dash, or the wrist button and its button there.
            enum On {
                Dash(Part),
                Wrist(Option<u32>),
            }
            let mut best: Option<(On, f64, pe_seams::Pos)> = None;
            if self.open
                && let Some(d) = &self.dash
                && let Some((part, h)) = d.hit(r.origin, r.dir)
            {
                best = Some((On::Dash(part), h.distance, h.point));
            }
            // The left hand can't click its own wrist.
            if let Some(w) = self.wrist.as_ref().filter(|_| r.pointer != 0)
                && let Some(h) = w.hit(r.origin, r.dir)
                && best.as_ref().is_none_or(|b| h.distance < b.1)
            {
                best = Some((On::Wrist(button_at(&w.spec, h.uv)), h.distance, h.point));
            }
            if matches!(best, Some((On::Dash(_), _, _))) {
                self.initial_head = None;
            }
            if let Some((pointer, side)) = self.scrolling
                && pointer == r.pointer
            {
                if pointer < 3 {
                    seen[pointer] = true;
                    out.took[pointer] = true;
                }
                if !r.pressed {
                    self.scrolling = None;
                    if pointer < 3 {
                        self.latch[pointer] = None;
                    }
                } else if let Some(d) = &self.dash
                    && let Some(at) = d.rail_fraction(side, r.origin, r.dir)
                {
                    hits.push((r, d.rail_point(side, at)));
                    self.scroll_to(side, at);
                }
                continue;
            }
            // The dragging pointer is the dash's until it lets go, and its ray ends at the tip.
            if self.drag.is_some_and(|(p, _)| p == r.pointer)
                && let Some(d) = &self.dash
            {
                if r.pointer < 3 {
                    seen[r.pointer] = true;
                    out.took[r.pointer] = true;
                }
                hits.push((r, d.tip()));
                continue;
            }
            // The in-game keyboard's: a ray that holds a key or its handle, or meets it before the dash. A press begun
            // elsewhere (a grab in the world, a button) goes on where it began.
            if let Some(k) = &board
                && let Some(point) = {
                    let holds = k.holds(r.pointer);
                    let met = k.hit(r.origin, r.dir).filter(|(_, h)| best.as_ref().is_none_or(|b| h.distance < b.1));
                    let free = r.pointer < 3 && (!r.pressed || r.clicks > 0 || self.latch[r.pointer].is_none());
                    match met {
                        Some((_, h)) if holds || free => Some(h.point),
                        _ if holds => Some(k.held_point(r.origin, r.dir).unwrap_or_else(|| r.at(RAY_LEN * scale))),
                        _ => None,
                    }
                }
            {
                // As on the dash, only a click presses: the palm-up pinch is held without one.
                let click = r.clicks > 0;
                seen[r.pointer] = true;
                self.latch[r.pointer] = r.pressed.then_some(true);
                out.took[r.pointer] = r.pressed || click;
                on_board |= click;
                touches.push(Touch { pointer: r.pointer, origin: r.origin, dir: r.dir, pressed: r.pressed, click });
                hits.push((r, point));
                continue;
            }
            // Whose press this is: decided when it begins (a click, or a held select with no latch yet), kept
            // until its release.
            let mine = match r.pointer {
                p @ 0..3 => {
                    seen[p] = true;
                    if r.clicks > 0 || (r.pressed && self.latch[p].is_none()) {
                        self.latch[p] = Some(best.is_some());
                    }
                    let mine = self.latch[p] == Some(true);
                    if !r.pressed {
                        self.latch[p] = None;
                    }
                    out.took[p] = mine;
                    mine
                }
                _ => best.is_some(),
            };
            let held = r.pressed && mine;
            match best {
                Some((on, distance, point)) => {
                    hits.push((r, point));
                    let click = r.clicks > 0 && mine;
                    match on {
                        On::Dash(Part::Scroll(side)) => {
                            if click
                                && self.scrolling.is_none()
                                && let Some(at) =
                                    self.dash.as_ref().and_then(|d| d.rail_fraction(side, r.origin, r.dir))
                            {
                                self.scroll_to(side, at);
                                self.scrolling = r.pressed.then_some((r.pointer, side));
                            }
                        }
                        On::Dash(Part::Grip) => {
                            grip = if grip == Grip::Held { grip } else { Grip::Hover };
                            if click && self.drag.is_none() {
                                self.drag = Some((r.pointer, distance));
                                grip = Grip::Held;
                            }
                        }
                        On::Dash(Part::Page(b)) => {
                            page_hover = page_hover.or(b.map(PageHit::Button));
                            page_held |= held && b.is_some();
                            held_button = held_button.or(b.filter(|_| held));
                            presses.extend(b.filter(|_| click));
                        }
                        // A custom page's point (`PageView`): My Domain's map takes it (below, in its section only).
                        On::Dash(Part::PageAt(uv)) => {
                            page_hover = page_hover.or(Some(PageHit::Point(uv)));
                            page_held |= held;
                            points.extend(click.then_some(uv));
                        }
                        On::Dash(Part::Dial(n)) => {
                            dial_hover = dial_hover.or(n);
                            dial_held |= held && n.is_some();
                            presses.extend(n.filter(|_| click));
                        }
                        On::Wrist(b) => {
                            wrist_hover = wrist_hover.or(b);
                            wrist_held |= held && b.is_some();
                            presses.extend(b.filter(|_| click));
                        }
                    }
                }
                // While the menu is open every ray shows; closed, only one that touches the wrist button.
                None if input.draw_rays && self.open => hits.push((r, r.at(RAY_LEN * scale))),
                None => {}
            }
        }
        // A pointer missing this frame (an untracked hand) has let go.
        for (p, seen) in seen.into_iter().enumerate() {
            if !seen {
                self.latch[p] = None;
                if self.scrolling.is_some_and(|(who, _)| who == p) {
                    self.scrolling = None;
                }
            }
        }
        // A click that met no button lets go of the keyboard; a button's press decides for itself (Self::press).
        if presses.is_empty() && !on_board && input.rays.iter().any(|r| r.clicks > 0) {
            self.unfocus();
        }
        let previous = self.section;
        let strike = !presses.is_empty() || !points.is_empty();
        for b in presses {
            self.press(b);
        }
        self.hold_take(held_button, input.now);
        let mut typed = input.typed.clone();
        if let Some(k) = &mut board {
            typed.extend(self.step_board(k, input, parent, &touches));
            out.felt = k.felt();
            if k.clicked() {
                crate::click::press();
            }
        }
        if !self.sessions_shown() {
            self.sessions_page.unfocus();
        } else if !typed.is_empty() {
            self.type_sessions(&typed);
        }
        if !self.open || self.section != Section::People {
            self.people_page.unfocus();
        } else if self.people_page.focused() && !typed.is_empty() {
            // Nothing of it in the log: it is what one player writes to another.
            let host = &self.host;
            self.people_page.type_keys(&typed, || host.clipboard_text());
        }
        out.menu_open = self.open;
        out.text = input.keyboard && self.field_focused();
        if self.section == Section::MyDomain {
            for uv in points {
                self.my_domain_hit(PageHit::Point(uv));
            }
        }
        // (Q6) Browses close with the My Domain page (design 6).
        if !(self.open && self.section == Section::MyDomain)
            && let Some(b) = crate::browsing::installed()
            && !b.tabs().is_empty()
        {
            b.close_all();
        }
        // A press may have changed the page or the dial.
        let (dial, mut page) = (self.dial(), self.page(now));
        let custom = if self.open { self.sync_custom(now) } else { None };
        let panels = self.open.then(|| self.panels(&mut page, custom.is_some()));
        if self.open
            && let Some(d) = self.dash.as_mut()
        {
            if previous != self.section {
                page_hover = None;
                page_held = false;
            }
            let (directory, rails) = panels.unwrap();
            d.set_directory(directory, rails);
            d.dial = dial;
            d.set_page(page);
            d.set_custom(custom);
            d.symbol = match self.section {
                Section::Settings => Some(match self.configuration {
                    Configuration::Debug => self.debug_symbol,
                    Configuration::Sound => pe_render::gnomon::Symbol::Voice,
                    Configuration::Display => pe_render::gnomon::Symbol::Display,
                    Configuration::System | Configuration::Network => pe_render::gnomon::Symbol::System,
                }),
                Section::Leave => Some(pe_render::gnomon::Symbol::Door),
                _ => None,
            };
            d.advance(input.now, strike);
            out.overlays.extend(d.overlays(
                (dial_hover, dial_hover.filter(|_| dial_held)),
                (page_hover, page_held),
                grip,
            ));
        }
        if !self.open
            && let Some(d) = self.dash.as_mut()
        {
            let tail = d.withdraw(input.now);
            if tail.is_empty() {
                self.dash = None;
            }
            out.overlays.extend(tail);
        }
        if let Some(w) = self.wrist.as_mut() {
            out.overlays.push(w.overlay(wrist_hover, wrist_hover.filter(|_| wrist_held)));
        }
        // Gone in the frame its field lets go.
        self.board = board.filter(|_| self.typing_in_vr(input));
        if let Some(poses) = poses {
            poses.set_mine(self.dash_pose(), input.now);
            out.overlays.extend(outlines(&poses.theirs(input.now), &self.seen));
        }
        if let Some(k) = &mut self.board {
            let people = self.section == Section::People;
            k.show(if people { self.people_page.shown() } else { self.sessions_page.shown() });
            out.overlays.extend(k.overlays());
        }
        if input.draw_rays {
            let eye = head.pos;
            for (r, end) in hits {
                if let Some(o) = ray_overlay(r.origin, end, eye, 0.003 * scale) {
                    out.overlays.push(o);
                }
                out.overlays.push(cursor_overlay(end, eye, 0.012 * scale));
            }
        }
        out
    }
}

// ---- pe-app's host: the clipboard and files, the opener's admission, the quit and the relaunch ---------------------

/// The menu's host in pe-app.
pub struct AppHost {
    /// Where copies and pastes go as files: `friend-test` beside the identity file.
    dir: std::path::PathBuf,
    /// The opener's admission: a pasted reply code goes where the console's does.
    quit: std::sync::Arc<crate::console::Quit>,
    /// In-game sessions (app.md 4.1): the manager's asker.
    sessions: Option<crate::session::Asker>,
    /// The simulation's note about members' links ([`crate::sim::Sim::with_link_notes`]).
    notes: Option<crate::leave::LinkNotes>,
    /// The server browser (M2 F1), for the Sessions page.
    browser: Option<std::sync::Arc<crate::browse::Browser>>,
    /// The local settings store while voice runs (crate::settings).
    settings: Option<crate::settings::Settings>,
    /// Whose pictures, sounds and files this player hides (crate::hidden).
    hidden: Option<crate::hidden::Hidden>,
    /// How the game starts (crate::launch).
    launch: Option<crate::launch::Launch>,
    /// The dashes' poses for others (crate::dash_pose).
    dash_poses: Option<crate::dash_pose::DashPoses>,
    /// A standing desync (crate::desync_choice).
    desync_choice: Option<crate::desync_choice::DesyncChoice>,
    /// The admins' question (crate::joining).
    joining: Option<crate::joining::Question>,
}

impl AppHost {
    pub fn new(dir: std::path::PathBuf, quit: std::sync::Arc<crate::console::Quit>) -> AppHost {
        AppHost {
            dir,
            quit,
            sessions: None,
            notes: None,
            browser: None,
            settings: None,
            hidden: None,
            launch: None,
            dash_poses: None,
            desync_choice: None,
            joining: None,
        }
    }

    /// Show the simulation's note about members' links: the same `notes` as [`crate::sim::Sim::with_link_notes`].
    /// The Sessions page lists favourites and the LAN's domains through `browser` (M2 F1).
    pub fn with_browser(mut self, browser: std::sync::Arc<crate::browse::Browser>) -> AppHost {
        self.browser = Some(browser);
        self
    }

    /// Other players see the blank outline of this player's open dash, and this player theirs, through `poses`
    /// (crate::dash_pose), which the session's simulation sends and receives.
    pub fn with_dash_poses(mut self, poses: crate::dash_pose::DashPoses) -> AppHost {
        self.dash_poses = Some(poses);
        self
    }

    /// People shows a standing desync and takes the player's choice through `choice` (crate::desync_choice), which
    /// the session's simulation reads and writes.
    pub fn with_desync_choice(mut self, choice: crate::desync_choice::DesyncChoice) -> AppHost {
        self.desync_choice = Some(choice);
        self
    }

    /// Domains shows the admins' question and takes their answer through `joining`, which the session's simulation reads and
    /// writes.
    pub fn with_joining(mut self, joining: crate::joining::Question) -> AppHost {
        self.joining = Some(joining);
        self
    }

    /// The mic switch, People and the voice volume use `settings`, the store voice reads (crate::settings).
    pub fn with_settings(mut self, settings: crate::settings::Settings) -> AppHost {
        self.settings = Some(settings);
        self
    }

    /// People hides a person's pictures, sounds and files through `hidden`, which what draws and plays them reads.
    pub fn with_hidden(mut self, hidden: crate::hidden::Hidden) -> AppHost {
        self.hidden = Some(hidden);
        self
    }

    /// Settings has the start controls, on `launch`.
    pub fn with_launch(mut self, launch: crate::launch::Launch) -> AppHost {
        self.launch = Some(launch);
        self
    }

    pub fn with_link_notes(mut self, notes: crate::leave::LinkNotes) -> AppHost {
        self.notes = Some(notes);
        self
    }

    /// Join, New session and Leave go to the session manager instead of a restart, unless `PE_MENU_RELAUNCH=1` (D7).
    pub fn with_sessions(mut self, asker: crate::session::Asker) -> AppHost {
        if relaunch_kept() {
            crate::out!("menu: PE_MENU_RELAUNCH=1: Join and New session restart the process");
        } else {
            self.sessions = Some(asker);
        }
        self
    }
}

/// D7: `PE_MENU_RELAUNCH=1` keeps the restart for Join and New session, for the first VR test of the in-game join.
pub fn relaunch_kept() -> bool {
    std::env::var_os("PE_MENU_RELAUNCH").is_some_and(|v| v == "1")
}

/// The clipboard, kept for the run: on X11 and Wayland the copying process serves it, so it must outlive the copy.
static CLIPBOARD: std::sync::Mutex<Option<arboard::Clipboard>> = std::sync::Mutex::new(None);

fn with_clipboard<T>(f: impl FnOnce(&mut arboard::Clipboard) -> Result<T, arboard::Error>) -> Result<T, String> {
    let mut c = CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
    if c.is_none() {
        *c = Some(arboard::Clipboard::new().map_err(|e| e.to_string())?);
    }
    f(c.as_mut().expect("just made")).map_err(|e| e.to_string())
}

/// The folder for the menu's files beside the identity file at `identity`.
pub fn files_dir(identity: &std::path::Path) -> std::path::PathBuf {
    identity.parent().map_or_else(|| std::path::PathBuf::from("friend-test"), |d| d.join("friend-test"))
}

impl MenuHost for AppHost {
    fn paste_in(&mut self, prefix: &str) -> Result<String, String> {
        let path = self.dir.join("paste.txt");
        let file = std::fs::read_to_string(&path).unwrap_or_default();
        pick(with_clipboard(|c| c.get_text()), &file, &path.display().to_string(), prefix)
    }

    fn relaunch(&mut self, r: Relaunch) {
        if let (Some(asker), Relaunch::NewSession) = (&self.sessions, &r) {
            if !asker.ask(crate::session::Want::New) {
                crate::err!("menu: the session manager has ended");
            }
            return;
        }
        ask_relaunch(&r, self.launch.as_ref().is_none_or(|l| !l.agents_off()));
        self.quit.request_from_app("the menu: restarting");
    }

    fn sessions(&self) -> Option<crate::session::View> {
        self.sessions.as_ref().map(|a| a.view())
    }

    fn browser(&self) -> Option<std::sync::Arc<crate::browse::Browser>> {
        self.browser.clone()
    }

    fn settings(&self) -> Option<crate::settings::Settings> {
        self.settings.clone()
    }

    fn hidden(&self) -> Option<crate::hidden::Hidden> {
        self.hidden.clone()
    }

    fn launch(&self) -> Option<crate::launch::Launch> {
        self.launch.clone()
    }

    fn dash_poses(&self) -> Option<crate::dash_pose::DashPoses> {
        self.dash_poses.clone()
    }

    fn desync_choice(&self) -> Option<crate::desync_choice::DesyncChoice> {
        self.desync_choice.clone()
    }

    fn joining(&self) -> Option<crate::joining::Question> {
        self.joining.clone()
    }

    fn join_address(&mut self, addr: crate::address::Target, pinned: Option<pe_seams::MemberKey>) -> bool {
        self.sessions.as_ref().is_some_and(|a| a.ask(crate::session::Want::TravelAddress(addr, pinned)))
    }

    fn open_shipped(&mut self, w: crate::shipped::Shipped) -> bool {
        self.sessions.as_ref().is_some_and(|a| a.ask(crate::session::Want::Shipped(w)))
    }

    fn open_saved(&mut self, v: crate::home::versions::Version) -> bool {
        self.sessions.as_ref().is_some_and(|a| a.ask(crate::session::Want::OpenSaved(v)))
    }

    fn open_without_scripts(&mut self) -> bool {
        self.sessions.as_ref().is_some_and(|a| a.ask(crate::session::Want::WithoutScripts))
    }

    fn start_scripts(&mut self) {
        if let Some(s) = crate::mydomain::installed().and_then(|d| d.scripts().cloned()) {
            s.switch.start();
        }
    }

    fn connect_address(&mut self, addr: crate::address::Target, pinned: Option<pe_seams::MemberKey>) -> bool {
        self.sessions.as_ref().is_some_and(|a| a.ask(crate::session::Want::Connect(addr, pinned)))
    }

    fn disconnect(&mut self, id: u32) -> bool {
        self.sessions.as_ref().is_some_and(|a| a.ask(crate::session::Want::Disconnect(id)))
    }

    fn enter(&mut self, id: u32) -> bool {
        self.sessions.as_ref().is_some_and(|a| a.ask(crate::session::Want::Enter(id)))
    }

    fn access(&self) -> Option<(crate::address::AccessNow, crate::address::AccessStatus)> {
        let a = crate::address::access()?;
        a.cached().map(|now| (now, a.status()))
    }

    fn own_reach(&self) -> Option<pe_world::components::Reach> {
        crate::address::access()?.own_reach()
    }

    fn scripts(&self) -> Option<std::sync::Arc<crate::script_list::Scripts>> {
        crate::mydomain::installed()?.scripts().cloned()
    }

    fn set_joinable(&mut self, on: bool) {
        if let Some(a) = crate::address::access() {
            a.set_joinable(on);
        }
    }

    fn set_reach(&mut self, r: pe_world::components::Reach) {
        if let Some(a) = crate::address::access() {
            a.set_reach(r);
        }
    }

    fn set_browsable(&mut self, on: bool) {
        if let Some(a) = crate::address::access() {
            a.set_browsable(on);
        }
    }

    fn set_who(&mut self, who: pe_world::components::Who) {
        if let Some(a) = crate::address::access() {
            a.set_who(who);
        }
    }

    fn has_ranges(&self) -> bool {
        crate::address::access().is_some_and(|a| a.has_ranges())
    }

    fn set_range(&mut self, to: crate::address::Distance) {
        if let Some(a) = crate::address::access() {
            a.set_range(to);
        }
    }

    fn gov(&self) -> Option<crate::people_page::Gov> {
        let me = crate::mydomain::installed()?.me()?;
        Some((crate::gov_desk::desk()?.table()?, me, self.in_home()))
    }

    fn mail(&self) -> Option<crate::messages::Mail> {
        Some(crate::standing::installed()?.mail())
    }

    fn clipboard_text(&self) -> Option<String> {
        with_clipboard(|c| c.get_text()).ok()
    }

    fn desk(&self) -> Option<std::sync::Arc<crate::gov_desk::GovDesk>> {
        crate::gov_desk::desk()
    }

    fn change_roles(&mut self, c: crate::gov_desk::Change) -> Option<u64> {
        Some(crate::gov_desk::desk()?.press(c))
    }

    fn roles_answer(&self, n: u64) -> Option<crate::gov_desk::Answer> {
        crate::gov_desk::desk()?.answer(n)
    }

    fn invited(&self) -> Vec<pe_seams::MemberKey> {
        crate::address::access().map(|a| a.invited_cached()).unwrap_or_default()
    }

    fn in_home(&self) -> bool {
        crate::mydomain::installed().is_some_and(|s| s.is_home())
    }
    fn in_safe_courtyard(&self) -> bool {
        crate::mydomain::installed().is_some_and(|s| s.is_safe_courtyard())
    }

    fn cancel(&mut self) -> bool {
        self.sessions.as_ref().is_some_and(|a| a.ask(crate::session::Want::Cancel))
    }

    fn dismiss(&mut self) {
        if let Some(a) = &self.sessions {
            a.dismiss();
        }
    }

    fn rejoin(&mut self) -> bool {
        self.sessions.as_ref().is_some_and(|a| a.rejoin())
    }
    fn catch_up(&mut self) -> bool {
        self.sessions.as_ref().is_some_and(|a| a.ask(crate::session::Want::CatchUp))
    }
    fn join_again(&mut self) -> bool {
        self.sessions.as_ref().is_some_and(|a| a.ask(crate::session::Want::JoinAgain))
    }

    fn quit(&mut self) {
        self.quit.request_from_app("the menu's Quit");
    }

    fn log(&mut self, line: &str) {
        crate::out!("{line}");
    }

    fn unix_now(&self) -> u64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
    }

    fn can_spawn(&self) -> bool {
        crate::spawn::installed().is_some_and(|s| s.available())
    }

    fn spawn(&mut self, job: crate::spawn::Job) {
        if let Some(s) = crate::spawn::installed() {
            s.ask(job);
        }
    }

    fn cleared_of(&mut self) -> Option<String> {
        crate::spawn::installed().and_then(|s| s.take_of_status())
    }

    fn counted_of(&mut self) -> Option<crate::spawn::Counted> {
        crate::spawn::installed().and_then(|s| s.take_counted())
    }

    fn spawn_status(&self) -> Option<String> {
        crate::spawn::installed().and_then(|s| s.status())
    }

    fn my_domain(&self) -> Option<crate::mydomain::Page> {
        crate::mydomain::installed().map(|s| s.page())
    }

    fn in_builtins(&self) -> bool {
        crate::mydomain::installed().is_some_and(|s| s.is_builtins())
    }

    fn my_domain_act(
        &mut self,
        act: crate::mydomain::Act,
        head: Option<crate::mydomain::TakeOutPose>,
    ) -> Option<String> {
        let enter = match act {
            crate::mydomain::Act::Enter => Some((crate::session::Want::New, "Going to My Domain…")),
            crate::mydomain::Act::EnterBuiltins => Some((crate::session::Want::Builtins, "Going to Built-ins…")),
            _ => None,
        };
        if let Some((want, line)) = enter {
            return Some(match &self.sessions {
                Some(a) if a.ask(want) => line.into(),
                _ => "Enter needs in-game sessions (they're off in this run)".into(),
            });
        }
        crate::mydomain::installed().map(|s| s.act(act, head))
    }

    fn link_note(&self) -> Option<crate::leave::LinkNote> {
        self.notes.as_ref().and_then(|n| n.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }
}

// ---- the relaunch (option D) ----------------------------------------------------------------------------------------

static RELAUNCH: std::sync::Mutex<Option<Vec<String>>> = std::sync::Mutex::new(None);

/// Set on a relaunched process (@engine-architect's L3 on S3): its port check waits up to [`RELAUNCH_PORT_WAIT`] for
/// the old process to let go of the port.
pub const RELAUNCHED: &str = "PE_RELAUNCHED";
pub const RELAUNCH_PORT_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Remember to start pe-app again as `r` asks, once this run has ended; without its agent options unless `agents`.
pub fn ask_relaunch(r: &Relaunch, agents: bool) {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let args = relaunch_args(std::env::args().skip(1), r, agents, stamp);
    *RELAUNCH.lock().unwrap_or_else(|e| e.into_inner()) = Some(args);
}

/// This run's arguments for the next: the session flags (`--open`, `--alone`, `--join <address>`) replaced by `r`'s,
/// and `--log`'s file renamed with `-r<stamp>` (a log is never overwritten). The rest is kept. Everything from
/// `--agent` on is the agent's command (@api-eng's 1), so it is copied through as it was, after the session flags. A
/// change of display replaces the display's flags too, by `--vr-auto` or `--window`. Without `agents` (the player turned
/// agent access off, crate::launch) the options that let agents in are left out, the agent's command with them.
pub fn relaunch_args(args: impl Iterator<Item = String>, r: &Relaunch, agents: bool, stamp: u64) -> Vec<String> {
    let mut out = Vec::new();
    let mut agent = Vec::new();
    let mut it = args;
    while let Some(a) = it.next() {
        match a.as_str() {
            "--agent" => {
                agent.push(a);
                agent.extend(it.by_ref());
                if !agents {
                    agent.clear();
                }
            }
            "--open" | "--alone" => {}
            "--mcp-http" | "--mcp-pipe" if !agents => {}
            "--agent-name" if !agents => {
                it.next();
            }
            "--vr" | "--vr-auto" | "--window" if matches!(r, Relaunch::Display(_)) => {}
            "--join" => {
                it.next();
            }
            "--log" => {
                if let Some(p) = it.next() {
                    out.push(a);
                    out.push(renamed(&p, stamp));
                }
            }
            _ => out.push(a),
        }
    }
    match r {
        Relaunch::NewSession => out.push("--open".into()),
        Relaunch::Display(vr) => {
            out.push(if *vr { "--vr-auto" } else { "--window" }.into());
            out.push("--open".into());
        }
    }
    out.extend(agent);
    out
}

/// A pasted code starting `prefix`: from the clipboard's text, else from the paste file's lines, newest first (ruling
/// (b): the file also serves while the clipboard holds another program's text). The error names both sources.
pub fn pick(clip: Result<String, String>, file: &str, file_name: &str, prefix: &str) -> Result<String, String> {
    if let Ok(t) = &clip
        && let Some(code) = code_in(t, prefix)
    {
        return Ok(code);
    }
    if let Some(code) = file.lines().rev().find_map(|l| code_in(l, prefix)) {
        return Ok(code);
    }
    let clip = match clip {
        Ok(t) if t.trim().is_empty() => "the clipboard is empty".to_string(),
        Ok(_) => format!("the clipboard holds no {prefix} code"),
        Err(e) => format!("the clipboard can't be read ({e})"),
    };
    Err(format!("{clip}, and {file_name} has none"))
}

/// The first whitespace-separated word of `text` that starts with `prefix`, its trailing punctuation dropped: a code
/// pasted inside a sentence ("here: pe1:…") still works.
pub fn code_in(text: &str, prefix: &str) -> Option<String> {
    text.split_whitespace()
        .find(|w| w.starts_with(prefix))
        .map(|w| w.trim_end_matches(['.', ',', ';', ')', '"', '\'']).to_string())
}

/// `p` with `-r<stamp>` before its file name's extension. Edited as text, so the path keeps its own separators.
pub fn renamed(p: &str, stamp: u64) -> String {
    let name_at = p.rfind(['/', '\\']).map_or(0, |i| i + 1);
    match p[name_at..].rfind('.').filter(|&i| i > 0) {
        Some(i) => format!("{}-r{stamp}{}", &p[..name_at + i], &p[name_at + i..]),
        None => format!("{p}-r{stamp}"),
    }
}

/// If the menu asked, start pe-app again now: called as this run ends, after VR has shut down and the port is
/// closed (Fable's condition 3). The environment's per-process log paths are renamed as `--log`'s is.
pub fn relaunch_if_asked() {
    let Some(args) = RELAUNCH.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            crate::err!("pe-app: couldn't restart ({e}): start it again by hand");
            return;
        }
    };
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(&args).env(RELAUNCHED, "1");
    for var in [
        "PE_CUT_LOG",
        "PE_TICK_TRACE",
        #[cfg(feature = "steam-audio-trial")]
        "PE_STEAM_AUDIO_LOG",
    ] {
        if let Some(p) = std::env::var_os(var).filter(|p| !p.is_empty()) {
            cmd.env(var, renamed(&p.to_string_lossy(), stamp));
        }
    }
    // On unix the new run replaces this process (@coordinator-opus): the same process id, so the
    // terminal's run.sh still waits for it, Ctrl-C still reaches it, and nothing is left running when it ends. Every
    // file and socket of this run is close-on-exec. Windows has no exec: the new process shares this console, and
    // run-windows.ps1 waits for every pe-app.exe of its kit.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        crate::out!("pe-app: restarting in place (process {}) with {}", std::process::id(), args.join(" "));
        let e = cmd.exec();
        crate::err!("pe-app: couldn't restart ({e}): start it again by hand");
    }
    #[cfg(not(unix))]
    match cmd.spawn() {
        Ok(child) => crate::out!("pe-app: restarted as process {} with {}", child.id(), args.join(" ")),
        Err(e) => crate::err!("pe-app: couldn't restart ({e}): start it again by hand"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_render::menu::UiRay;
    use pe_seams::{HostTime, Offset, Pos, RigPose, RigTransform};
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<String>>>);

    struct FakeHost {
        log: Log,
        paste: Result<String, String>,
        now: u64,
        /// The world takes spawns (S4's panel shows).
        spawns: bool,
        note: Option<crate::leave::LinkNote>,
        /// This session is the built-ins sandbox.
        builtins: bool,
    }

    impl MenuHost for FakeHost {
        fn in_builtins(&self) -> bool {
            self.builtins
        }
        fn paste_in(&mut self, prefix: &str) -> Result<String, String> {
            self.paste.clone().map(|t| code_in(&t, prefix).unwrap_or(t))
        }
        fn relaunch(&mut self, r: Relaunch) {
            self.log.0.lock().unwrap().push(format!("relaunch {r:?}"));
        }
        fn quit(&mut self) {
            self.log.0.lock().unwrap().push("quit".into());
        }
        fn log(&mut self, line: &str) {
            self.log.0.lock().unwrap().push(line.into());
        }
        fn unix_now(&self) -> u64 {
            self.now
        }
        fn can_spawn(&self) -> bool {
            self.spawns
        }
        fn spawn(&mut self, job: crate::spawn::Job) {
            self.log.0.lock().unwrap().push(format!("{job:?}"));
        }
        fn spawn_status(&self) -> Option<String> {
            self.spawns.then(|| "Box: spawned".into())
        }
        fn link_note(&self) -> Option<crate::leave::LinkNote> {
            self.note.clone()
        }
    }

    fn opener(paste: Result<String, String>, _clipboard: bool) -> (Menu, Log) {
        let log = Log::default();
        let host = FakeHost { log: log.clone(), paste, now: 1_000, spawns: false, note: None, builtins: false };
        (Menu::new(Role::Opener, Box::new(host)), log)
    }

    #[cfg(debug_assertions)]
    #[test]
    fn every_vr_dash_page_renders_its_labels_inside_their_boxes() {
        audit_vr_dash(false);
    }

    #[cfg(debug_assertions)]
    #[test]
    #[ignore = "requires a software render adapter"]
    fn every_vr_dash_page_reads_back_in_the_software_renderer() {
        audit_vr_dash(true);
    }

    #[cfg(debug_assertions)]
    fn audit_vr_dash(readback: bool) {
        use glam::{DQuat, Vec4};
        use pe_render::camera::{Camera, DepthRange, Fov};
        use pe_render::gpu::AdapterChoice;
        use pe_render::menu::{METRES_PER_PX, audit_rendered_text};
        use pe_render::pose::WorldPose;
        use pe_render::scene::{RenderSettings, Scene};
        use pe_render::testing::TestRenderer;
        use std::time::Duration;

        let (mut menu, _) = opener(Ok(String::new()), true);
        let now = 1_000;
        let starter = pe_world::preset::home::starter();
        let domain = crate::mydomain::Page {
            here: true,
            items: crate::mydomain::offline_items(&starter),
            builtins: crate::mydomain::builtin_items(&starter),
            ..Default::default()
        };
        let listing = crate::browse::Listing::default();
        let head = WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY };
        let anchor = Gnomon::anchor_at(&head, Gnomon::default_rel(&Arrangement::VR), 1.0);
        let facing = |rotation: DQuat| {
            [-0.032, 0.032].map(|x| {
                let fov = Fov { left: -0.8, right: 0.7, up: 0.75, down: -0.8 };
                Camera::placed(head.with_rot(rotation).moved(rotation * DVec3::X * x), fov, DepthRange::VR)
            })
        };
        let mut renderer = readback.then(|| {
            TestRenderer::new(AdapterChoice::SoftwareOnly, RenderSettings::default()).expect("software adapter")
        });
        // Every cut label of every page, so that one run names them all.
        let mut cut = Vec::new();
        let mut check = |menu: &Menu, view, name: &str, width, hover| {
            let mut dash = Gnomon::new(menu.dial(), menu.page_of(menu.section, now), anchor, 1.0, Arrangement::VR);
            dash.set_custom(view);
            let (frame, labels) = audit_rendered_text(|| dash.overlays((None, None), (hover, false), Grip::Plain));
            let page = &frame[frame.len() - 2];
            assert_eq!(page.image.width, width, "{name}");
            assert_eq!(page.image.rgba.len(), (page.image.width * page.image.height * 4) as usize);
            let page_height = f64::from(page.image.height) * METRES_PER_PX;
            let scale = (f64::from(page.size[1]) / page_height).min(1.0);
            assert!(scale > 0.0);
            let expected_width = f64::from(width) * METRES_PER_PX * scale;
            assert!((f64::from(page.size[0]) - expected_width).abs() < 1e-6, "{name}: {:?}", page.size);
            let eyes = facing(page.pose.rot);
            for eye in eyes {
                let transform = eye.projection() * eye.model(&page.pose, [1.; 3]);
                let r = page.radius.unwrap();
                for (x, y) in [(-0.5, -0.5), (-0.5, 0.5), (0.5, -0.5), (0.5, 0.5)] {
                    let angle = page.size[0] * x / r;
                    let clip = transform * Vec4::new(r * angle.sin(), page.size[1] * y, r * (1. - angle.cos()), 1.0);
                    assert!(clip.x.abs() < clip.w && clip.y.abs() < clip.w, "{name}: {clip:?}");
                }
            }
            assert!(labels.len() > menu.dial().nodes.len(), "{name} must render its page and dial labels");
            for label in labels {
                // The dense pages (Find, the inventory) have small text; the others stay readable from the wrist.
                let large =
                    ["Access", "Rights", "Role", "A role", "A friend", "Messages", "What you may", "Who joins", "Kin"];
                let least = if large.iter().any(|l| name.starts_with(l)) { 28.0 } else { 16.0 };
                if label.outside_box || label.text != label.shown || label.pixels < least {
                    cut.push(format!("{name}: {label:?}"));
                }
            }
            if let Some(renderer) = &mut renderer {
                let scene = Scene { overlays: frame, ..Scene::default() };
                let save = std::env::var_os("PE_ARMILLARY_PREVIEW").map(std::path::PathBuf::from);
                let size = if save.is_some() { [1080, 1080] } else { [640, 640] };
                for (side, eye) in eyes.into_iter().enumerate() {
                    let image = renderer
                        .capture(&scene, eye, size)
                        .expect("render the dash")
                        .wait(&renderer.context().device, Duration::from_secs(60))
                        .expect("read back the dash frame");
                    if let Some(path) = &save {
                        std::fs::write(path.join(format!("{name}-{side}.png")), image.encode_png()).unwrap();
                    }
                    assert_eq!([image.width, image.height], size);
                    assert!(image.rgba.as_chunks::<4>().0.iter().any(|p| p[0] > 150), "{name}: the dash is visible");
                }
            }
        };

        let roles = std::cell::RefCell::new((None::<crate::people_page::Gov>, crate::asking::Mine::None));
        let who = std::cell::Cell::new(pe_world::components::Who::default());
        let sessions = |menu: &mut Menu, sample: bool| -> Box<dyn pe_render::gnomon::PageView> {
            menu.sessions_page.undrawn();
            let plain = menu.spec(now);
            let ctx = crate::sessions_page::Ctx {
                listing: Some(&listing),
                access: Some(crate::address::AccessNow {
                    reach: pe_world::components::Reach::Anyone,
                    joinable: true,
                    browsable: false,
                    who: who.get(),
                    // Of the three the longest sentence, so the render check sees it.
                    range: Some(pe_world::components::SimRange::WIDEST),
                }),
                ranges: true,
                coming: false,
                own_version: None,
                access_status: Default::default(),
                // The home's longer Browsable words, so the render check sees them.
                home: true,
                in_safe: false,
                own_reach: Some(pe_world::components::Reach::Lan),
                label: "My Domain",
                busy: false,
                failure: None,
                session_buttons: plain.buttons,
                session_lines: plain.lines,
                now_unix: now,
                keyboard: true,
                connected: ["Water Court", "Sunset Terrace"]
                    .into_iter()
                    .enumerate()
                    .map(|(i, label)| crate::session::Connected {
                        id: i as u32 + 2,
                        home: false,
                        label: label.into(),
                        role: crate::session::Role::Joiner { opener: pe_seams::MemberKey([i as u8; 32]) },
                        ready: true,
                        joining: false,
                        entering: false,
                        behind_s: None,
                        unlinked: Default::default(),
                        port: None,
                        line: None,
                    })
                    .collect(),
                behind_s: None,
                unlinked: Default::default(),
                connect_room: false,
                here_line: None,
                shipped: None,
                version: None,
                install: None,
                held: crate::held::Held::No,
                answers: true,
                served: (Vec::new(), 0),
                invited: Vec::new(),
                scripts: None,
                joins: Vec::new(),
                back: None,
                gov: roles.borrow().0.clone(),
                mine: roles.borrow().1,
            };
            if sample { Box::new(menu.sessions_page.sample_columns(&ctx)) } else { menu.sessions_page.view(&ctx) }
        };
        for section in Section::ALL {
            menu.section = section;
            let (view, width, hover) = match section {
                Section::Sessions => (Some(sessions(&mut menu, false)), 1120, None),
                Section::People => {
                    let others = (1..=16).map(|i| pe_seams::MemberKey([i; 32])).collect::<Vec<_>>();
                    (Some(menu.people_page.view(&others, None)), 1120, None)
                }
                Section::MyDomain => {
                    menu.my_domain.show(&domain, None);
                    (Some(menu.my_domain.view()), 960, Some(PageHit::Button(pe_render::page_map::ICON_BASE)))
                }
                _ => (None, 960, None),
            };
            check(&menu, view, section.name(), width, hover);
        }
        menu.section = Section::Sessions;
        let sample = sessions(&mut menu, true);
        check(&menu, Some(sample), "Domain marks", 1120, None);
        for (id, name) in [(crate::sessions_page::FIND, "Find"), (crate::sessions_page::ACCESS, "Access")] {
            menu.sessions_page = Default::default();
            menu.sessions_page.press(id, now);
            let view = sessions(&mut menu, false);
            check(&menu, Some(view), name, 1120, None);
        }
        // The longest line under Visibility.
        who.set(pe_world::components::Who::Friends);
        let view = sessions(&mut menu, false);
        check(&menu, Some(view), "Access for friends", 1120, None);
        who.set(Default::default());
        // The pages on roles (guest rights, piece 7), as an admin and as a guest.
        use crate::roles_page;
        use pe_seams::{ADMIN_RIGHTS, GUEST_RIGHTS, GovTable, MemberKey, ROLE_ADMIT, Row as Who};
        let [ana, lee, sam] = [21, 22, 23].map(|i| MemberKey([i; 32]));
        let rights = [(ana, ADMIN_RIGHTS), (lee, ADMIN_RIGHTS), (sam, GUEST_RIGHTS | pe_world::perm::OTHERS)];
        let mut table = GovTable::of_rights(pe_seams::Frame(0), rights);
        let mut step = |m: pe_seams::SetMatrix| {
            let op = pe_seams::membership::GovOp::Matrix(m);
            let act = pe_seams::membership::Act { by: ana, at: pe_seams::Frame(1), op, proof: Vec::new() };
            assert!(table.step(&act).has_effect(), "it counts");
            std::sync::Arc::new(table.clone())
        };
        let three = step(pe_seams::SetMatrix::Cell { row: Who::Stranger, role: pe_seams::GUEST_ROLE });
        let names = ["Builder", "Stage hand", "Referee with a name as long as one may be"];
        let mut many = three.clone();
        for (role, name) in (7..).zip(names) {
            many = step(pe_seams::SetMatrix::New { role, name: name.chars().take(32).collect(), rights: GUEST_RIGHTS });
        }
        menu.section = Section::Sessions;
        for (table, tag) in [(&three, ""), (&many, ", many roles")] {
            roles.borrow_mut().0 = Some((table.clone(), ana, true));
            menu.sessions_page = Default::default();
            menu.sessions_page.press(crate::sessions_page::ACCESS, now);
            menu.sessions_page.press(crate::sessions_page::JOINS_AS, now);
            for (page, open) in [
                ("Who joins as what", None),
                ("Roles", Some(roles_page::ROLES)),
                ("A role", Some(roles_page::OPEN + 1)),
            ] {
                if let Some(id) = open {
                    menu.sessions_page.press_roles(id, roles.borrow().0.as_ref(), 0);
                }
                let view = sessions(&mut menu, false);
                check(&menu, Some(view), &format!("{page}{tag}"), 1120, None);
            }
        }
        roles.borrow_mut().0 = Some((three.clone(), sam, true));
        menu.sessions_page = Default::default();
        menu.sessions_page.press(crate::sessions_page::ACCESS, now);
        let view = sessions(&mut menu, false);
        check(&menu, Some(view), "Access as a guest", 1120, None);
        menu.sessions_page.press(crate::sessions_page::MAY, now);
        use crate::asking::Mine;
        for (mine, name) in [(Mine::Asked(ROLE_ADMIT), "Asked"), (Mine::Refused, "Refused")] {
            roles.borrow_mut().1 = mine;
            let view = sessions(&mut menu, false);
            check(&menu, Some(view), &format!("What you may do here, {name}"), 1120, None);
        }
        menu.section = Section::People;
        menu.people_page = Default::default();
        menu.people_page.set_gov(Some((three.clone(), ana, true)));
        let earlier = std::time::Instant::now().checked_sub(Duration::from_secs(5)).expect("a PC on for that long");
        menu.people_page.set_asks(vec![(sam, ROLE_ADMIT)], earlier);
        menu.people_page.set_invited(Some(Vec::new()));
        let view = menu.people_page.view(&[lee, sam], None);
        check(&menu, Some(view), "Kin, asked", 1120, None);
        menu.people_page.set_asks(Vec::new(), std::time::Instant::now());
        let row = menu.people_page.spec(&[sam], None).sections.remove(0).rows.remove(0);
        let open = row.buttons.iter().find(|b| b.label == "Rights").expect("their rights").id;
        menu.people_page.press(open, None);
        menu.people_page.undrawn();
        let view = menu.people_page.view(&[lee, sam], None);
        check(&menu, Some(view), "Rights", 1120, None);
        let friend = crate::friends::Person {
            key: MemberKey([24; 32]),
            shown: "Kim".into(),
            name: Some("Kim".into()),
            own_name: None,
            friend: true,
            confidant: false,
            added_me: true,
            says_added: false,
            online: Some(Default::default()),
        };
        menu.people_page = Default::default();
        let kin = crate::friends::Kin { friends: vec![friend], recent: Vec::new() };
        menu.people_page.set_kin(kin, None, std::time::Instant::now());
        drop(menu.people_page.view(&[], None));
        let kim = menu.people_page.directory.iter().find(|b| b.label.starts_with("Kim")).expect("Kim").id;
        menu.people_page.press(kim, None);
        let view = menu.people_page.view(&[], None);
        check(&menu, Some(view), "A friend", 1120, None);
        // The messages with them: three of the longest, one of which waits, while another is being written.
        let mail = std::env::temp_dir().join(format!("pe-menu-mail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&mail);
        let (folder, mail) = (mail.clone(), crate::messages::Mail::default());
        mail.load(&folder);
        let long = "We're building the bridge over the canal tonight, bring the long planks and the lamp if you still \
            have them. If nobody is at the gate, come in by the garden.";
        for text in [long, "On my way", long, "Two more minutes"] {
            mail.send(MemberKey([24; 32]), text, crate::net::unix_now() - 90).unwrap();
        }
        menu.people_page.set_mail(Some(mail.clone()));
        let row = |p: &mut crate::people_page::PeoplePage, label: &str| {
            drop(p.view(&[], None));
            p.button_of(label).unwrap_or_else(|| panic!("no {label}"))
        };
        menu.people_page.undrawn();
        let view = menu.people_page.view(&[], None);
        check(&menu, Some(view), "A friend, who was written to", 1120, None);
        let open = row(&mut menu.people_page, "Open");
        menu.people_page.press(open, None);
        menu.people_page.undrawn();
        let view = menu.people_page.view(&[], None);
        check(&menu, Some(view), "Messages", 1120, None);
        let field = menu.people_page.field_of().expect("the field");
        menu.people_page.press(field, None);
        let keys: Vec<Typed> = long.chars().map(Typed::Char).collect();
        menu.people_page.type_keys(&keys, || None);
        menu.people_page.undrawn();
        let view = menu.people_page.view(&[], None);
        check(&menu, Some(view), "Messages, writing", 1120, None);
        // One of theirs without a space in the widest letters, and the page's own line under the messages.
        let wide = "W".repeat(crate::messages::MOST_CHARS);
        mail.put(
            MemberKey([24; 32]),
            crate::messages::Message::test(false, 1, crate::net::unix_now() - 60, &wide, false),
        );
        let delete = row(&mut menu.people_page, "Delete");
        menu.people_page.press(delete, None);
        menu.people_page.undrawn();
        let view = menu.people_page.view(&[], None);
        check(&menu, Some(view), "Messages, theirs and asked first", 1120, None);
        let _ = std::fs::remove_dir_all(folder);
        menu.section = Section::MyDomain;
        menu.my_domain.hit(&domain, PageHit::Button(crate::mydomain::bid::TAB));
        menu.my_domain.show(&domain, None);
        check(&menu, Some(menu.my_domain.view()), "Built-ins", 960, None);
        menu.role = Role::Joiner;
        menu.section = Section::Leave;
        check(&menu, None, "Leave as a joiner", 960, None);
        menu.section = Section::Sessions;
        menu.sessions_page = Default::default();
        let view = sessions(&mut menu, false);
        check(&menu, Some(view), "Sessions as a joiner", 1120, None);
        // The question before leaving, for three players.
        let (mut menu, _, state) = in_game(Err("x".into()));
        let who = [2, 3, 4].map(|i| pe_seams::MemberKey([i; 32])).to_vec();
        state.lock().unwrap().role = Some(crate::session::Role::Joiner { opener: pe_seams::MemberKey([1; 32]) });
        state.lock().unwrap().unlinked = who.into();
        for b in [id::QUIT, id::LEAVE] {
            menu.press(b);
            // A page of its own each time: one that is shown already is drawn anew off this thread.
            menu.sessions_page = Default::default();
            menu.section = Section::Leave;
            check(&menu, None, "Leave, asked first", 960, None);
            menu.section = Section::Sessions;
            let view = sessions(&mut menu, false);
            check(&menu, Some(view), "Sessions, asked first", 1120, None);
        }
        assert!(cut.is_empty(), "{}", cut.join("\n"));
    }

    /// What the menu did to its host, without its log lines.
    fn calls(l: &Log) -> Vec<String> {
        l.0.lock().unwrap().iter().filter(|c| !c.starts_with("menu: ")).cloned().collect()
    }

    /// (12-21 point 3) Settings keeps voice and a Debug views button; the debug switches have their own page, with a
    /// way back, so each page fits above the dial. Leaving the section closes the Debug views page. Red before: every
    /// switch was on Settings.
    #[test]
    fn the_debug_switches_have_their_own_page() {
        let (mut m, _) = opener(Ok(String::new()), true);
        let ids = |m: &Menu| m.page_of(Section::Settings, 1_000).buttons.iter().map(|b| b.id).collect::<Vec<_>>();
        let main = ids(&m);
        assert!(main.contains(&id::DEBUG), "{main:?}");
        for d in [id::LAG, id::GROUPS, id::MARKERS, id::AHEAD, id::RESIM] {
            assert!(!main.contains(&d), "{d} isn't on Settings: {main:?}");
        }
        m.press(Section::Settings.node());
        m.press(id::DEBUG);
        assert_eq!(m.page(1_000).title.as_deref(), Some("Debug views"));
        let debug = ids(&m);
        let resim = (0..crate::resimview::Part::ALL.len() as u32).map(|i| id::RESIM + i);
        for d in [id::LAG, id::GROUPS, id::MARKERS, id::AHEAD].into_iter().chain(resim) {
            assert!(debug.contains(&d), "{d} is on Debug views: {debug:?}");
        }
        assert_eq!(debug.last(), Some(&id::SETTINGS_BACK));
        m.press(id::SETTINGS_BACK);
        assert_eq!(ids(&m), main);
        m.press(id::DEBUG);
        m.press(Section::People.node());
        m.press(Section::Settings.node());
        assert_eq!(ids(&m), main, "a section change closes Debug views");
    }

    #[test]
    fn network_controls_work_without_voice_and_keep_the_router_preference() {
        use crate::{router::ASK, standing::FIND_ME};
        let settings = crate::settings::Settings::in_memory();
        let launch = crate::launch::Launch::new(crate::launch::Started {
            settings: settings.clone(),
            dir: None,
            programs: Vec::new(),
            default: None,
            named: None,
            agents: false,
            access: Default::default(),
            sound: false,
            shaders: false,
        });
        let host = AppHost::new(Default::default(), crate::console::Quit::new()).with_launch(launch.clone());
        let mut m = Menu::new(Role::Opener, Box::new(host));
        m.press(Section::Settings.node());
        let mut page = m.page(1000);
        let (groups, _) = m.panels(&mut page, false);
        let network = groups.buttons.iter().find(|b| b.label == "Network").expect("Network in Configuration");
        m.press(network.id);
        let panel = |m: &mut Menu| {
            let mut page = m.page(1000);
            m.panels(&mut page, false);
            page
        };
        let page = panel(&mut m);
        assert_eq!(page.title.as_deref(), Some("Network"));
        let [find, ask] = page.buttons.as_slice() else { panic!("two network switches") };
        assert_eq!(find.label, "Let other players find me: on");
        assert_eq!(ask.label, "Ask my router to open the port: on");
        assert!(find.enabled && ask.enabled);
        assert_eq!(page.lines, ["Router requests unavailable in this game"], "no router in this run");
        use crate::router::State;
        use std::time::Duration;
        let report = |state: &State| launch.network(Some(state), Duration::ZERO);
        assert_eq!(report(&State::Off).lines, ["Checking router status…"]);
        assert_eq!(
            launch.network(Some(&State::Off), Duration::from_secs(1)).lines,
            ["Router requests unavailable in this game"]
        );
        let addr = "192.0.2.7:24642";
        let open = crate::router::State::Open { at: Some(addr.parse().unwrap()), ours: true };
        let wrapped = report(&open).panel_lines().collect::<Vec<_>>();
        assert!(wrapped.len() > 1 && wrapped.iter().all(|line| line.chars().count() <= 41));
        assert_eq!(wrapped.join(" "), open.line());
        assert!(wrapped.iter().any(|line| line.contains(addr)));
        for state in [crate::router::State::NoRouter, crate::router::State::Refused("detail".into())] {
            assert_eq!(report(&state).lines, [state.line()]);
        }
        m.press(find.id);
        assert!(!report(&open).lines.join(" ").contains(addr), "stale router report");
        let off = panel(&mut m);
        assert_eq!(settings.get_bool(FIND_ME), Some(false));
        assert!(!off.buttons[1].enabled);
        assert_eq!(off.lines[0], "Router requests are off");
        assert!(off.lines.join(" ").contains("An open domain can still be found at your address."));
        m.press(ask.id); // stale press while discovery is off
        assert_eq!(settings.get_bool(ASK), Some(true));
        m.press(find.id);
        assert!(panel(&mut m).buttons[1].enabled);
        m.press(ask.id);
        assert_eq!(settings.get_bool(ASK), Some(false));
        assert_eq!(settings.get_bool(FIND_ME), Some(true));
        assert_eq!(panel(&mut m).buttons[1].label, "Ask my router to open the port: off");
        assert_eq!(report(&open).lines, ["Router requests are off"]);
        m.press(find.id);
        m.press(find.id);
        assert_eq!(settings.get_bool(ASK), Some(false));
        m.press(id::SYSTEM);
        m.press(ask.id);
        assert_eq!(settings.get_bool(ASK), Some(false), "a press from a closed page");
    }

    /// Restart asks first, then ends this run for one on the other display: the display's options change, the rest of the
    /// line stays. A host with nothing to change shows no page for it.
    #[test]
    fn restart_asks_first_and_starts_on_the_other_display() {
        struct Starts(std::sync::mpsc::Sender<Relaunch>, crate::launch::Launch);
        impl MenuHost for Starts {
            fn paste_in(&mut self, _: &str) -> Result<String, String> {
                Err(String::new())
            }
            fn relaunch(&mut self, r: Relaunch) {
                let _ = self.0.send(r);
            }
            fn quit(&mut self) {}
            fn log(&mut self, _: &str) {}
            fn unix_now(&self) -> u64 {
                1_000
            }
            fn launch(&self) -> Option<crate::launch::Launch> {
                Some(self.1.clone())
            }
        }
        let launch = crate::launch::Launch::new(crate::launch::Started {
            settings: crate::settings::Settings::in_memory(),
            dir: None,
            programs: Vec::new(),
            default: None,
            named: None,
            agents: true,
            access: Default::default(),
            sound: true,
            shaders: true,
        });
        launch.set_headset(true);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut m = Menu::new(Role::Opener, Box::new(Starts(tx, launch)));
        m.press(Section::Settings.node());
        let mut sound = m.page(1000);
        let (categories, _) = m.panels(&mut sound, false);
        assert_eq!(
            categories.buttons.iter().take(3).map(|b| b.label.as_str()).collect::<Vec<_>>(),
            ["Display", "Sound", "System"]
        );
        assert!(sound.buttons.iter().any(|b| b.id == id::SOUND_SWITCH));
        m.press(id::SYSTEM);
        let mut system = m.page(1000);
        m.panels(&mut system, false);
        assert!(system.lines.join(" ").contains(crate::launch::AGENTS_SAYS));
        assert!(system.lines.iter().all(|l| l.chars().count() <= 41));
        assert_eq!(system.buttons.iter().map(|b| b.id).collect::<Vec<_>>(), [id::LOGS, id::AGENTS]);
        m.press(id::DISPLAY);
        let restart = |m: &Menu| m.page(1_000).buttons.iter().find(|b| b.id == id::RESTART).unwrap().label.clone();
        assert_eq!(restart(&m), "Restart on the desktop");
        m.press(id::RESTART);
        assert_eq!(restart(&m), "Press again to restart");
        assert!(rx.try_recv().is_err(), "it asks first");
        m.press(id::RESTART);
        assert_eq!(rx.try_recv(), Ok(Relaunch::Display(false)));
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let was = args(&["--vr", "--listen", "127.0.0.1:1", "--join", "192.0.2.1"]);
        let line = relaunch_args(was.into_iter(), &Relaunch::Display(false), true, 7);
        assert_eq!(line, args(&["--listen", "127.0.0.1:1", "--window", "--open"]));
        let back = relaunch_args(line.into_iter(), &Relaunch::Display(true), true, 7);
        assert_eq!(back, args(&["--listen", "127.0.0.1:1", "--vr-auto", "--open"]));
        let (mut m, _) = opener(Ok(String::new()), true);
        m.press(Section::Settings.node());
        let mut page = m.page(1000);
        assert!(m.panels(&mut page, false).0.buttons.iter().all(|b| !matches!(b.id, id::DISPLAY | id::SYSTEM)));
    }

    /// Every button on every page of the menu does something when it is pressed there, not only by its own function.
    /// Red with the switch for players' shaders left out of [`Menu::press`].
    #[test]
    fn every_button_on_the_menus_pages_is_answered() {
        use crate::launch::{Launch, Program, Started};
        struct Host(Log, crate::settings::Settings, Launch);
        impl MenuHost for Host {
            fn paste_in(&mut self, _: &str) -> Result<String, String> {
                Err(String::new())
            }
            fn relaunch(&mut self, _: Relaunch) {}
            fn quit(&mut self) {}
            fn log(&mut self, line: &str) {
                self.0.0.lock().unwrap().push(line.into());
            }
            fn unix_now(&self) -> u64 {
                1_000
            }
            fn can_spawn(&self) -> bool {
                true
            }
            fn settings(&self) -> Option<crate::settings::Settings> {
                Some(self.1.clone())
            }
            fn launch(&self) -> Option<Launch> {
                Some(self.2.clone())
            }
        }
        // The menu after these presses, in a game of its own.
        let menu = |way: &[u32]| {
            let settings = crate::settings::Settings::in_memory();
            let program = |name: &str| Program { name: name.into(), manifest: format!("/vr/{name}.json").into() };
            let launch = Launch::new(Started {
                settings: settings.clone(),
                dir: None,
                programs: vec![program("one"), program("two")],
                default: None,
                named: None,
                agents: false,
                access: Default::default(),
                sound: true,
                shaders: true,
            });
            let log = Log::default();
            let mut m = Menu::new(Role::Opener, Box::new(Host(log.clone(), settings, launch)));
            way.iter().for_each(|b| m.press(*b));
            (m, log)
        };
        // These switch something for the whole process, which other tests look at, or open a window on the desktop.
        let resim = id::RESIM..id::RESIM + crate::resimview::Part::ALL.len() as u32;
        let left =
            |b: u32| matches!(b, id::LAG | id::GROUPS | id::MARKERS | id::AHEAD | id::LOGS) || resim.contains(&b);
        let sections = Section::ALL.map(|s| vec![s.node()]);
        let settings =
            [id::DISPLAY, id::SYSTEM, id::NETWORK, id::DEBUG].map(|page| vec![Section::Settings.node(), page]);
        let mut pressed = std::collections::BTreeSet::new();
        for way in sections.iter().chain(&settings) {
            let (mut m, _) = menu(way);
            let mut page = m.page(1_000);
            let (directory, _) = m.panels(&mut page, false);
            for b in page.buttons.iter().chain(&directory.buttons).filter(|b| b.enabled && !left(b.id)) {
                let (mut m, log) = menu(way);
                m.press(b.id);
                let log = log.0.lock().unwrap();
                assert!(!log.iter().any(|l| l.starts_with(UNANSWERED)), "{:?}: {log:?}", b.label);
                pressed.insert(b.id);
            }
        }
        for b in [id::SHADERS, id::RESTART, id::SOUND_SWITCH, id::AGENTS, id::VOICE_UP, id::ASK_ROUTER, id::RUNTIME + 1]
        {
            assert!(pressed.contains(&b), "{} is on no page", button_name(b));
        }
    }

    /// The Settings page's switch for the lag readout (crate::lag): each press flips it, and its label and the
    /// message say what it is now. (The only test that touches the process's switch; it leaves it as it found it.)
    #[test]
    fn the_settings_page_switches_the_lag_readout() {
        use std::sync::atomic::Ordering;
        let (mut m, _) = opener(Ok(String::new()), true);
        m.press(id::DEBUG);
        let was = crate::lag::shown().load(Ordering::Relaxed);
        let label = |m: &Menu| m.page_of(Section::Settings, 1_000).buttons[0].label.clone();
        assert_eq!(label(&m), if was { "Lag readout: on" } else { "Lag readout: off" });
        m.press(id::LAG);
        assert_eq!(crate::lag::shown().load(Ordering::Relaxed), !was);
        assert_eq!(label(&m), if was { "Lag readout: off" } else { "Lag readout: on" });
        assert_eq!(m.message.as_deref(), Some(if was { "Lag readout off" } else { "Lag readout on" }));
        m.press(id::LAG);
        assert_eq!(crate::lag::shown().load(Ordering::Relaxed), was);
    }

    /// And the group-tint debug view's (pe_render::groups), the same way; it leaves the switch as it found it.
    #[test]
    fn the_settings_page_switches_the_group_tint() {
        use std::sync::atomic::Ordering;
        let (mut m, _) = opener(Ok(String::new()), true);
        m.press(id::DEBUG);
        let shown = || pe_render::groups::shown().load(Ordering::Relaxed);
        let was = shown();
        let label = |m: &Menu| m.page_of(Section::Settings, 1_000).buttons[1].label.clone();
        assert_eq!(label(&m), if was { "Physics groups: on" } else { "Physics groups: off" });
        m.press(id::GROUPS);
        assert_eq!(shown(), !was);
        assert_eq!(label(&m), if was { "Physics groups: off" } else { "Physics groups: on" });
        assert_eq!(m.message.as_deref(), Some(if was { "Physics groups tint off" } else { "Physics groups tint on" }));
        m.press(id::GROUPS);
        assert_eq!(shown(), was);
    }

    /// And the debug markers' (pe_render::markers, render.md 6): off by default, on and off from Settings.
    #[test]
    fn the_settings_page_switches_the_debug_markers() {
        use std::sync::atomic::Ordering;
        let (mut m, _) = opener(Ok(String::new()), true);
        m.press(id::DEBUG);
        let shown = || pe_render::markers::shown().load(Ordering::Relaxed);
        assert!(!shown(), "off by default");
        let label = |m: &Menu| m.page_of(Section::Settings, 1_000).buttons[2].label.clone();
        assert_eq!(label(&m), "Debug markers: off");
        m.press(id::MARKERS);
        assert!(shown());
        assert_eq!(label(&m), "Debug markers: on");
        assert_eq!(m.message.as_deref(), Some("Debug markers on"));
        m.press(id::MARKERS);
        assert!(!shown());
    }

    /// And VR's simulate-ahead (crate::shown): on by default (the user, 2026-12-21, after the 2026-12-09 off-by-default
    /// trial), off and on again from Settings. (The only test that touches the process's switch; it leaves it on.)
    #[test]
    fn the_settings_page_switches_simulate_ahead_on_by_default() {
        use std::sync::atomic::Ordering;
        let (mut m, _) = opener(Ok(String::new()), true);
        m.press(id::DEBUG);
        let on = || crate::shown::simulate_ahead().load(Ordering::Relaxed);
        assert!(on(), "on by default");
        let label = |m: &Menu| m.page_of(Section::Settings, 1_000).buttons[3].label.clone();
        assert_eq!(label(&m), "Simulate ahead (VR): on");
        m.press(id::AHEAD);
        assert!(!on());
        assert_eq!(label(&m), "Simulate ahead (VR): off");
        assert!(m.message.as_deref().is_some_and(|s| s.starts_with("Simulate ahead off")), "{:?}", m.message);
        m.press(id::AHEAD);
        assert!(on());
        assert!(m.message.as_deref().is_some_and(|s| s.starts_with("Simulate ahead on")), "{:?}", m.message);
    }

    /// The menu's log lines.
    fn logged(l: &Log) -> Vec<String> {
        l.0.lock().unwrap().iter().filter(|c| c.starts_with("menu: ")).cloned().collect()
    }

    /// A host whose sessions a manager runs (app.md 4.1): `FakeHost`, with the manager's view and its answers.
    struct InGame {
        inner: FakeHost,
        view: Arc<Mutex<crate::session::View>>,
    }

    impl MenuHost for InGame {
        fn paste_in(&mut self, prefix: &str) -> Result<String, String> {
            self.inner.paste_in(prefix)
        }
        fn relaunch(&mut self, r: Relaunch) {
            self.inner.relaunch(r)
        }
        fn quit(&mut self) {
            self.inner.quit()
        }
        fn log(&mut self, line: &str) {
            self.inner.log(line)
        }
        fn unix_now(&self) -> u64 {
            self.inner.unix_now()
        }
        fn sessions(&self) -> Option<crate::session::View> {
            Some(self.view.lock().unwrap().clone())
        }
        fn cancel(&mut self) -> bool {
            let ready =
                matches!(self.view.lock().unwrap().step, Some(crate::session::Step::Joining { ready: true, .. }));
            self.inner.log.0.lock().unwrap().push(format!("cancel {}", !ready));
            !ready
        }
        fn dismiss(&mut self) {
            self.view.lock().unwrap().failure = None;
            self.inner.log.0.lock().unwrap().push("dismiss".into());
        }
        fn catch_up(&mut self) -> bool {
            self.inner.log.0.lock().unwrap().push("catch up".into());
            true
        }
    }

    /// A host with voice: `FakeHost` with a settings store (crate::settings).
    struct Voiced {
        inner: FakeHost,
        settings: crate::settings::Settings,
    }

    impl MenuHost for Voiced {
        fn paste_in(&mut self, prefix: &str) -> Result<String, String> {
            self.inner.paste_in(prefix)
        }
        fn relaunch(&mut self, r: Relaunch) {
            self.inner.relaunch(r)
        }
        fn quit(&mut self) {
            self.inner.quit()
        }
        fn log(&mut self, line: &str) {
            self.inner.log(line)
        }
        fn unix_now(&self) -> u64 {
            self.inner.unix_now()
        }
        fn settings(&self) -> Option<crate::settings::Settings> {
            Some(self.settings.clone())
        }
    }

    /// A host with the Domains page's browser and the settings: `FakeHost` with both.
    struct Browsing {
        inner: FakeHost,
        browser: Arc<crate::browse::Browser>,
        settings: crate::settings::Settings,
        poses: crate::dash_pose::DashPoses,
        mail: Option<crate::messages::Mail>,
    }

    impl MenuHost for Browsing {
        fn mail(&self) -> Option<crate::messages::Mail> {
            self.mail.clone()
        }
        fn paste_in(&mut self, prefix: &str) -> Result<String, String> {
            self.inner.paste_in(prefix)
        }
        fn relaunch(&mut self, r: Relaunch) {
            self.inner.relaunch(r)
        }
        fn quit(&mut self) {
            self.inner.quit()
        }
        fn log(&mut self, line: &str) {
            self.inner.log(line)
        }
        fn unix_now(&self) -> u64 {
            self.inner.unix_now()
        }
        fn settings(&self) -> Option<crate::settings::Settings> {
            Some(self.settings.clone())
        }
        fn browser(&self) -> Option<Arc<crate::browse::Browser>> {
            Some(self.browser.clone())
        }
        fn dash_poses(&self) -> Option<crate::dash_pose::DashPoses> {
            Some(self.poses.clone())
        }
    }

    /// In VR a press on the address box opens the in-game keyboard, which types into it with either hand; moved, it
    /// opens there the next time, in the language last used; a press elsewhere on the menu closes it. The window has a
    /// keyboard of its own, so none opens there.
    #[test]
    fn the_in_game_keyboard_opens_on_the_address_box_in_vr_and_types_into_it() {
        use pe_render::keyboard::layout::Key;
        let dir = std::env::temp_dir().join(format!("pe-menu-keyboard-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let settings = crate::settings::Settings::in_memory();
        let inner = FakeHost {
            log: Log::default(),
            paste: Err("x".into()),
            now: 1_000,
            spawns: false,
            note: None,
            builtins: false,
        };
        let browser = Arc::new(crate::browse::Browser::start(dir.clone(), None).unwrap());
        let poses = crate::dash_pose::DashPoses::default();
        let host = Browsing { inner, browser, settings: settings.clone(), poses: poses.clone(), mail: None };
        let mut m = Menu::new(Role::Opener, Box::new(host));
        m.press(Section::Sessions.node());
        let still = || input(None, 0, false, false);
        m.frame(&still());
        assert!(m.board.is_none());
        pe_render::keyboard::make_ready(Language::English);
        m.press(crate::sessions_page::FIELD);
        m.frame(&still());
        m.frame(&still());
        assert!(m.board.is_some(), "the box has the keyboard, and VR has no other");
        let sent = poses.due(HostTime(0)).and_then(|b| crate::dash_pose::DashPose::decode(&b)).flatten().expect("open");
        let shown = sent.board.expect("others learn where it stands").pose();
        let own = m.board.as_ref().unwrap().pose;
        assert!(shown.pos == own.pos && shown.rot.dot(own.rot).abs() > 1.0 - 1e-9, "{shown:?} {own:?}");
        // One click with the right hand's ray, which the input's own head aims.
        let tap = |m: &mut Menu, key: Key| {
            let to = m.board.as_ref().unwrap().key_point(key).unwrap_or_else(|| panic!("no {key:?}"));
            let out = m.frame(&input(Some(to), 1, false, false));
            assert!(out.took[1], "the world doesn't see the press");
            m.frame(&still());
        };
        for c in "sam".chars() {
            tap(&mut m, Key::Char(c));
        }
        tap(&mut m, Key::Left);
        tap(&mut m, Key::Backspace);
        assert_eq!(m.sessions_page.typed(), "sm");
        // The next language's board, which the menu would have made meanwhile: until it shows, no press counts.
        pe_render::keyboard::make_ready(Language::German);
        tap(&mut m, Key::Language);
        assert_eq!(settings.get(LANGUAGE), Some(crate::settings::SettingValue::Text("DE".into())));
        // Its handle, taken and carried to the right.
        let from = m.board.as_ref().unwrap().pose.pos;
        let handle = m.board.as_ref().unwrap().handle_point(true);
        m.frame(&input(Some(handle), 1, false, false));
        let mut held = input(Some(handle), 0, false, false);
        held.rays[0].pressed = true;
        held.rays[0].dir = (held.rays[0].dir + DVec3::new(0.2, 0.0, 0.0)).normalize();
        m.frame(&held);
        m.frame(&still());
        let moved = m.board.as_ref().unwrap().pose.pos;
        assert!((moved - from).length() > 0.05);
        // A press on the dial closes it; the next time it opens where it was let go.
        m.frame(&input(node(&m, Section::People.node()), 1, false, false));
        m.frame(&still());
        assert!(m.board.is_none() && !m.sessions_page.focused());
        m.press(Section::Sessions.node());
        m.press(crate::sessions_page::FIELD);
        m.frame(&still());
        let k = m.board.as_ref().expect("open again");
        assert!((k.pose.pos - moved).length() < 1e-6 && k.language() == Language::German);
        // On the window the box is typed into without it.
        let window = UiInput { draw_rays: false, keyboard: true, ..still() };
        assert!(m.frame(&window).text && m.board.is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The in-game keyboard writes to a friend: it opens on the field, Enter sends, and it stays for the next one. Nothing
    /// written is in the log, and leaving the page closes it.
    #[test]
    fn a_message_is_written_with_the_in_game_keyboard() {
        use pe_render::keyboard::layout::Key;
        let dir = std::env::temp_dir().join(format!("pe-menu-message-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = Log::default();
        let inner = FakeHost {
            log: log.clone(),
            paste: Err("x".into()),
            now: 1_000,
            spawns: false,
            note: None,
            builtins: false,
        };
        let browser = Arc::new(crate::browse::Browser::start(dir.clone(), None).unwrap());
        let mail = crate::messages::Mail::default();
        mail.load(&dir);
        let settings = crate::settings::Settings::in_memory();
        let host = Browsing { inner, browser, settings, poses: Default::default(), mail: Some(mail.clone()) };
        let mut m = Menu::new(Role::Opener, Box::new(host));
        pe_render::keyboard::make_ready(Language::English);
        let kim = pe_seams::MemberKey([24; 32]);
        let person = crate::friends::Person {
            key: kim,
            shown: "Kim".into(),
            name: None,
            own_name: None,
            friend: true,
            confidant: false,
            added_me: true,
            says_added: false,
            online: None,
        };
        let kin = crate::friends::Kin { friends: vec![person], recent: Vec::new() };
        // Not read again from the empty list while the test runs.
        m.people_page.set_kin(kin, None, std::time::Instant::now() + std::time::Duration::from_secs(3600));
        m.press(Section::People.node());
        let still = || input(None, 0, false, false);
        m.frame(&still());
        let open = m.people_page.button_of("Open").expect("their messages");
        m.press(open);
        m.frame(&still());
        assert!(m.board.is_none());
        let field = m.people_page.field_of().expect("the field");
        m.press(field);
        m.frame(&still());
        m.frame(&still());
        for key in [Key::Char('q'), Key::Char('z'), Key::Enter, Key::Char('z'), Key::Char('x')] {
            let to = m.board.as_ref().expect("open").key_point(key).unwrap_or_else(|| panic!("no {key:?}"));
            m.frame(&input(Some(to), 1, false, false));
            m.frame(&still());
        }
        let texts = || mail.shown(&kim).list.into_iter().map(|m| m.text).collect::<Vec<_>>();
        assert_eq!((texts(), m.people_page.shown().text.as_str()), (vec!["qz".to_string()], "zx"));
        m.press(Section::Sessions.node());
        m.frame(&still());
        assert!(m.board.is_none() && !m.people_page.focused());
        assert_eq!(texts().len(), 1);
        let said = log.0.lock().unwrap().join("\n");
        assert!(!["qz", "zx", "Kim"].iter().any(|w| said.contains(w)), "{said}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A menu whose address box is being typed into in VR, with its folder to delete.
    fn typing(tag: &str) -> (Menu, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("pe-menu-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let inner = FakeHost {
            log: Log::default(),
            paste: Err("x".into()),
            now: 1_000,
            spawns: false,
            note: None,
            builtins: false,
        };
        let browser = Arc::new(crate::browse::Browser::start(dir.clone(), None).unwrap());
        let settings = crate::settings::Settings::in_memory();
        let host = Browsing { inner, browser, settings, poses: Default::default(), mail: None };
        let mut m = Menu::new(Role::Opener, Box::new(host));
        pe_render::keyboard::make_ready(Language::English);
        m.press(Section::Sessions.node());
        m.press(crate::sessions_page::FIELD);
        for _ in 0..2 {
            m.frame(&input(None, 0, false, false));
        }
        assert!(m.board.is_some());
        (m, dir)
    }

    /// The palm-up pinch holds a press without ever clicking: over a key it types nothing, as it presses no button.
    #[test]
    fn a_press_without_a_click_types_nothing() {
        use pe_render::keyboard::layout::Key;
        let (mut m, dir) = typing("pinch");
        let mut pinch = input(m.board.as_ref().unwrap().key_point(Key::Char('a')), 0, false, false);
        pinch.rays[0].pressed = true;
        for _ in 0..3 {
            m.frame(&pinch);
        }
        assert_eq!(m.sessions_page.typed(), "");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// When the menu is placed in front of the player again, the keyboard comes with it.
    #[test]
    fn the_keyboard_comes_along_when_the_menu_is_placed_again() {
        let (mut m, dir) = typing("along");
        let from = |m: &Menu| {
            let (d, k) = (m.dash.as_ref().unwrap().anchor.pos, m.board.as_ref().unwrap().pose.pos);
            (d, pe_render::pose::offset_vec(k - d))
        };
        let (dash, lies) = from(&m);
        let mut there = input(None, 0, false, false);
        there.head.pos = there.head.pos.checked_add(Offset([1.5, 0.0, 0.0])).unwrap();
        m.frame(&there);
        let (moved, now) = from(&m);
        assert!((moved - dash).length() > 1.4, "the menu was placed again");
        assert!((now - lies).length() < 1e-6, "{now:?} {lies:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A press that began on a key in front of a menu button presses no button, neither the one behind the key nor the
    /// one the ray has reached when it is let go, and the world never sees it.
    #[test]
    fn a_press_on_a_key_never_reaches_the_menu_behind_it() {
        use pe_render::keyboard::layout::Key;
        let (mut m, dir) = typing("behind");
        // The dial has unfolded: before that its stations lie on one another.
        let input = |to, clicks| UiInput { now: HostTime::from_millis(3_000), ..input(to, clicks, false, false) };
        let still = input(None, 0);
        m.frame(&still);
        let behind = node(&m, Section::People.node()).expect("on the dial");
        let other = node(&m, Section::Settings.node()).expect("on the dial");
        let to = |p: Pos| pe_render::pose::offset_vec(p - still.head.pos);
        // The board stands before the dial, upright, with a letter on the line to the first one and clear of the second.
        let found = ['q', 'p', 'z', 'm'].into_iter().find(|&c| {
            let k = m.board.as_mut().unwrap();
            k.pose = still.head.moved(to(behind) * 0.8).with_rot(glam::DQuat::IDENTITY);
            let off = pe_render::pose::offset_vec(k.key_point(Key::Char(c)).unwrap() - k.pose.pos);
            k.pose = k.pose.moved(-off);
            k.hit(still.head.pos, to(other).normalize()).is_none()
        });
        let letter = found.expect("a letter whose board leaves the second one free");
        let pose = m.board.as_ref().unwrap().pose;
        m.board_at = Some(lies_from(&still.parent, &pose, 1.0));
        assert!(m.frame(&input(Some(behind), 1)).took[1]);
        assert_eq!(m.sessions_page.typed(), letter.to_string(), "the key was pressed");
        let mut held = input(Some(other), 0);
        held.rays[0].pressed = true;
        for _ in 0..3 {
            assert!(m.frame(&held).took[1], "the world doesn't see it");
        }
        m.frame(&input(Some(other), 0));
        assert_eq!(m.section(), Section::Sessions);
        assert!(m.board.is_some() && m.sessions_page.focused());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A host whose world has split (crate::desync_choice): `FakeHost` with the shared choice slot.
    struct Split {
        inner: FakeHost,
        choice: crate::desync_choice::DesyncChoice,
    }

    impl MenuHost for Split {
        fn paste_in(&mut self, prefix: &str) -> Result<String, String> {
            self.inner.paste_in(prefix)
        }
        fn relaunch(&mut self, r: Relaunch) {
            self.inner.relaunch(r)
        }
        fn quit(&mut self) {
            self.inner.quit()
        }
        fn log(&mut self, line: &str) {
            self.inner.log(line)
        }
        fn unix_now(&self) -> u64 {
            self.inner.unix_now()
        }
        fn desync_choice(&self) -> Option<crate::desync_choice::DesyncChoice> {
            Some(self.choice.clone())
        }
    }

    /// The dial marks Kin while a desync stands; Take their world presses only after a 1.5 s hold, once however
    /// long it's held, and a hold let go early presses nothing and says so.
    #[test]
    fn take_their_world_is_a_hold_and_the_dial_marks_people() {
        use crate::desync_choice::{DesyncChoice, Row, View};
        use pe_seams::MemberKey;
        let a = MemberKey([0xa1; 32]);
        let log = Log::default();
        let choice = DesyncChoice::default();
        let inner = FakeHost {
            log: log.clone(),
            paste: Err(String::new()),
            now: 1_000,
            spawns: false,
            note: None,
            builtins: false,
        };
        let mut m = Menu::new(Role::Opener, Box::new(Split { inner, choice: choice.clone() }));
        assert_eq!(m.dial().alert, None);
        choice.set_view(View { alert: true, rows: vec![Row { who: a, detail: "Worlds split".into(), take: true }] });
        assert_eq!(m.dial().alert, Some(Section::People.node()));

        m.press(Section::People.node());
        assert!(m.sync_custom(1_000).is_some());
        let spec = m.people_page.spec(&m.others, None);
        let take = spec.sections[0].rows[0].buttons[0].id;
        assert!(crate::people_page::is_take(take));
        let at = |s: f64| HostTime(0).plus(std::time::Duration::from_secs_f64(s));

        // Let go early: nothing is pressed, and the page says why.
        m.hold_take(Some(take), at(0.0));
        m.hold_take(Some(take), at(1.0));
        assert_eq!(m.people_page.spec(&m.others, None).fill, Some((take, 65)));
        m.hold_take(None, at(1.1));
        assert!(choice.take_presses().is_empty());
        let lines = m.people_page.spec(&m.others, None).lines;
        assert!(lines.iter().any(|l| l == "Hold it until it fills; nothing was changed."), "{lines:?}");

        // Held through: one press, however long it's held.
        m.hold_take(Some(take), at(2.0));
        m.hold_take(Some(take), at(3.6));
        m.hold_take(Some(take), at(5.0));
        assert_eq!(choice.take_presses(), vec![a]);
        assert_eq!(m.people_page.spec(&m.others, None).fill, None);
        m.hold_take(None, at(5.1));
        assert!(choice.take_presses().is_empty());
        let lines = m.people_page.spec(&m.others, None).lines;
        assert!(lines.iter().any(|l| l == "Taking player a1a1a1a1's world…"), "{lines:?}");

        choice.set_view(View::default());
        assert_eq!(m.dial().alert, None);
    }

    /// People's list: other players' bodies and other players' hands, each once, in key order; this player's own head
    /// and hands are left out. With no heads at all (a world without bodies, the ball pit), the hands still name them.
    #[test]
    fn people_lists_bodies_and_hand_owners_but_not_this_player() {
        use pe_seams::{MemberKey, ObjectId};
        let (me, a, b) = (MemberKey([1; 32]), MemberKey([2; 32]), MemberKey([3; 32]));
        let hand = |n: u128, of: MemberKey, own: bool| hand_object(n, of, own, Pos::ORIGIN);
        let head = |member, own| pe_seams::view::HeadView {
            member,
            body: ObjectId::from_u128(99),
            pos: Pos::ORIGIN,
            rotation: [0.0, 0.0, 0.0, 1.0],
            own,
            away: false,
        };
        let mut v = pe_seams::view::FrameView {
            objects: vec![hand(1, me, true), hand(2, b, false), hand(3, b, false)].into(),
            ..bare_view()
        };
        assert_eq!(others_in(&v), vec![b], "no bodies: the other player's hands name them, once");
        v.heads = vec![head(me, true), head(a, false), head(b, false)];
        assert_eq!(others_in(&v), vec![a, b]);
    }

    /// In a domain with a range Kin has everybody who is in it, also who is too far away to be in the view.
    #[test]
    fn people_lists_who_is_far_away_too() {
        let [a, b] = [2, 3].map(|n| pe_seams::MemberKey([n; 32]));
        let whole =
            pe_seams::view::FrameView { objects: vec![hand_object(2, b, false, Pos::ORIGIN)].into(), ..bare_view() };
        assert_eq!(far_from(&whole, &others_in(&whole), vec![a, b]), vec![]);
        let places = pe_seams::ViewPlaces {
            me: Pos::ORIGIN,
            ranged: true,
            around: 2,
            cells: Default::default(),
            with_place: Default::default(),
        };
        let part = pe_seams::view::FrameView { places: Some(places), ..whole };
        assert_eq!(far_from(&part, &others_in(&part), vec![a, b]), vec![a]);
        let mut coming = part;
        coming.places.as_mut().unwrap().ranged = false;
        assert_eq!(far_from(&coming, &others_in(&coming), vec![a, b]), vec![], "the rest is on its way");
    }

    /// A hand of `of`'s at `pos`, this player's own if `own`.
    fn hand_object(n: u128, of: pe_seams::MemberKey, own: bool, pos: Pos) -> pe_seams::ViewObject {
        use pe_seams::{Hand, ObjectId, ViewFlags, ViewObject};
        ViewObject {
            id: ObjectId::from_u128(n),
            class: pe_seams::ObjectClass::World,
            pos,
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
            linear_velocity: [0.0; 3],
            angular_velocity: [0.0; 3],
            shape: None,
            light: None,
            sound: None,
            drawn: None,
            face: None,
            file: None,
            radius: 0.05,
            hand_of: Some((of, Hand::Left)),
            body_of: None,
            held_by: None,
            grip: None,
            fingers: None,
            flags: if own { ViewFlags::OWN_HAND } else { ViewFlags::default() },
            version: None,
        }
    }

    /// A frame view holding nothing.
    fn bare_view() -> pe_seams::view::FrameView {
        pe_seams::view::FrameView {
            frame: pe_seams::Frame(1),
            domain: pe_seams::DomainId(0),
            sim_time: HostTime(0),
            final_frame: None,
            health: pe_seams::Health::Agreed,
            local_rig: RigTransform { pos: Pos::ORIGIN, rotation: [0.0, 0.0, 0.0, 1.0], scale: 1.0 },
            objects: Default::default(),
            effects: vec![],
            retracted: vec![],
            counters: pe_seams::ViewCounters::default(),
            changes: vec![],
            activations: vec![],
            activations_retracted: vec![],
            hits: vec![],
            hits_from: None,
            unlisted_corrections: None,
            heads: vec![],
            places: None,
        }
    }

    struct Posed {
        inner: FakeHost,
        poses: crate::dash_pose::DashPoses,
    }

    impl MenuHost for Posed {
        fn paste_in(&mut self, prefix: &str) -> Result<String, String> {
            self.inner.paste_in(prefix)
        }
        fn relaunch(&mut self, r: Relaunch) {
            self.inner.relaunch(r)
        }
        fn quit(&mut self) {
            self.inner.quit()
        }
        fn log(&mut self, line: &str) {
            self.inner.log(line)
        }
        fn unix_now(&self) -> u64 {
            self.inner.unix_now()
        }
        fn dash_poses(&self) -> Option<crate::dash_pose::DashPoses> {
            Some(self.poses.clone())
        }
    }

    fn posed() -> (Menu, crate::dash_pose::DashPoses) {
        let poses = crate::dash_pose::DashPoses::default();
        let inner = FakeHost {
            log: Log::default(),
            paste: Err("x".into()),
            now: 1_000,
            spawns: false,
            note: None,
            builtins: false,
        };
        (Menu::new(Role::Opener, Box::new(Posed { inner, poses: poses.clone() })), poses)
    }

    fn head_view(member: pe_seams::MemberKey, head: &pe_render::pose::WorldPose) -> pe_seams::view::HeadView {
        let q = head.rot.as_quat();
        pe_seams::view::HeadView {
            member,
            body: pe_seams::ObjectId::from_u128(9),
            pos: head.pos,
            rotation: [q.x, q.y, q.z, q.w],
            own: false,
            away: false,
        }
    }

    /// The dash's pose for others (app.md 4.1c): an open dash goes out as where it stands in the world, a closed one
    /// as closed; another player's open dash shows as the blank outline there, at scale 1, if this machine shows that
    /// player (a head, or hands without one) within `MAX_FROM_PLAYER` of it; a key it doesn't show draws nothing.
    #[test]
    fn an_open_dash_goes_out_as_its_pose_and_others_show_as_blank_outlines() {
        use crate::dash_pose::{BoardPose, DashPose};
        let (mut m, poses) = posed();
        // The menu starts open.
        let mine = input(None, 0, false, false);
        let plain = m.frame(&mine).overlays.len();
        let sent = DashPose::decode(&poses.due(HostTime(0)).expect("it opened")).expect("a dash pose").expect("open");
        let d = m.dash.as_ref().expect("open");
        assert_eq!(sent.at, d.anchor.pos);
        let turn = glam::DQuat::from_rotation_y(f64::from(sent.yaw));
        assert!((turn * DVec3::NEG_Z - d.anchor.rot * DVec3::NEG_Z).length() < 1e-6, "its heading");
        assert!(!sent.window && sent.board.is_none(), "a headset's dash, and nobody types");

        // Another player 3 m away, their dash 0.7 m in front of them; a player with hands and no head (a world
        // without bodies), their dash beside their hands; one whose dash claims to stand 10 m from their head; a
        // headless one whose dash claims 10 m from their hands; and a key this machine doesn't show at all (a peer
        // linked but never admitted).
        let key = |b: u8| pe_seams::MemberKey([b; 32]);
        let (them, ghost, liar, drifter, stranger) = (key(5), key(6), key(7), key(8), key(9));
        let place = |x: f64, z: f64| Pos::ORIGIN.checked_add(Offset([x, 1.1, z])).unwrap();
        let theirs = DashPose { at: place(0.0, -2.3), yaw: std::f32::consts::PI, window: false, board: None };
        let ghosts = DashPose { at: place(4.0, 0.0), yaw: 0.0, window: true, board: None };
        let lies = DashPose { at: place(0.0, -13.0), yaw: 0.0, window: false, board: None };
        let drifts = DashPose { at: place(-4.0, -10.0), yaw: 0.0, window: false, board: None };
        let strange = DashPose { at: place(1.0, -1.0), yaw: 0.0, window: false, board: None };
        for (k, p) in [(them, theirs), (ghost, ghosts), (liar, lies), (drifter, drifts), (stranger, strange)] {
            assert!(poses.receive(k, &DashPose::encode(Some(&p)), HostTime(0)));
        }
        let head = |x: f64| pe_render::pose::WorldPose {
            pos: Pos::ORIGIN.checked_add(Offset([x, 1.6, -3.0])).unwrap(),
            rot: glam::DQuat::from_rotation_y(std::f64::consts::PI),
        };
        let view = pe_seams::view::FrameView {
            heads: vec![head_view(them, &head(0.0)), head_view(liar, &head(0.3))],
            objects: vec![
                hand_object(1, ghost, false, place(4.0, 0.6)),
                hand_object(2, drifter, false, place(-4.0, 0.0)),
            ]
            .into(),
            ..bare_view()
        };
        let with = UiInput { view: Some(Arc::new(view)), ..input(None, 0, false, false) };
        let out = m.frame(&with).overlays;
        assert_eq!(out.len(), plain + 4, "two blank hoops each: not the liar's, drifter's or stranger's");
        let at = |p: &DashPose, a: &Arrangement| {
            let anchor = pe_render::pose::WorldPose { pos: p.at, rot: glam::DQuat::from_rotation_y(f64::from(p.yaw)) };
            pe_render::gnomon::outline_overlays(&anchor, 1.0, a)
        };
        for w in at(&theirs, &Arrangement::VR).iter().chain(&at(&ghosts, &Arrangement::WINDOW)) {
            assert!(out.iter().any(|o| (o.pose.pos - w.pose.pos).length() < 1e-6 && o.size == w.size), "{:?}", w.pose);
        }
        // A frame without a view keeps the players it checked against.
        assert_eq!(m.frame(&input(None, 0, false, false)).overlays.len(), plain + 4);

        // They type: one empty rectangle more, where their keyboard stands; none for one far from them.
        for (z, more) in [(-2.4, 5), (-9.0, 4)] {
            let board = Some(BoardPose { at: place(0.0, z), yaw: 3.0, pitch: -0.7 });
            assert!(poses.receive(them, &DashPose::encode(Some(&DashPose { board, ..theirs })), HostTime(0)));
            let out = m.frame(&input(None, 0, false, false)).overlays;
            assert_eq!(out.len(), plain + more);
            assert_eq!(out.iter().any(|o| o.pose.pos == place(0.0, z)), more == 5);
        }

        // Closed: this player's dash goes out as closed.
        m.frame(&input(None, 0, true, false));
        assert_eq!(poses.due(HostTime(1)).map(|b| DashPose::decode(&b)), Some(Some(None)));
    }

    /// An open dash stays put while its owner looks around, and so does its outline for others: the owner's head
    /// yaws 90 degrees over half a second, its pose going out every 100 ms as it does, and the other player's outline
    /// stays on the owner's dash every frame, between messages too (@fable-reviewer's swing).
    #[test]
    fn the_outline_stays_on_the_owners_dash_while_the_owner_turns() {
        use crate::dash_pose::DashPoses;
        let (mut owner, owner_poses) = posed();
        let (mut other, other_poses): (Menu, DashPoses) = posed();
        let a = pe_seams::MemberKey([5; 32]);
        let base = input(None, 0, false, false);
        let start = base.head.pos.checked_add(Offset([2.0, 0.0, 0.0])).unwrap();
        for step in 0..=45i64 {
            let now = HostTime(step * 11_111_111);
            let yaw = std::f64::consts::FRAC_PI_2 * step as f64 / 45.0;
            let head = pe_render::pose::WorldPose { pos: start, rot: glam::DQuat::from_rotation_y(yaw) };
            owner.frame(&UiInput { now, head, ..input(None, 0, false, false) });
            if let Some(b) = owner_poses.due(now) {
                assert!(other_poses.receive(a, &b, now));
            }
            let view = pe_seams::view::FrameView { heads: vec![head_view(a, &head)], ..bare_view() };
            let out =
                other.frame(&UiInput { now, view: Some(Arc::new(view)), ..input(None, 0, false, false) }).overlays;
            let d = owner.dash.as_ref().expect("open");
            let want = pe_render::gnomon::outline_overlays(&d.anchor, 1.0, &Arrangement::VR);
            for w in &want {
                let near = out.iter().filter(|o| o.size == w.size).map(|o| (o.pose.pos - w.pose.pos).length());
                let off = near.fold(f64::INFINITY, f64::min);
                assert!(off < 0.01, "step {step}: the outline is {off} m off the owner's dash");
            }
        }
    }

    /// With voice, the mic switch turns `voice.mic` off and on and the dial says which; Settings' voice buttons step
    /// `voice.volume`; People lists the other players and its presses reach their keys in the same store.
    #[test]
    fn the_dash_s_voice_controls_write_the_local_settings_store() {
        let log = Log::default();
        let settings = crate::settings::Settings::in_memory();
        let inner = FakeHost {
            log: log.clone(),
            paste: Err("x".into()),
            now: 1_000,
            spawns: false,
            note: None,
            builtins: false,
        };
        let mut m = Menu::new(Role::Opener, Box::new(Voiced { inner, settings: settings.clone() }));
        let mic =
            |m: &Menu| m.dial().nodes.iter().find(|n| n.id == id::MIC).map(|n| (n.label.clone(), n.glyph)).unwrap();
        assert_eq!(mic(&m), ("Mic on".into(), Glyph::Mic), "the world mic is open by default (Q14)");
        m.press(id::MIC);
        assert_eq!(settings.get_bool("voice.mic"), Some(false));
        assert_eq!(mic(&m), ("Mic off".into(), Glyph::MicOff));
        assert_eq!(m.message.as_deref(), Some("Mic off: no one hears you"));
        m.press(id::MIC);
        assert_eq!(settings.get_bool("voice.mic"), Some(true));

        m.press(Section::Settings.node());
        let spec = m.page(1_000);
        assert_eq!(spec.buttons[0].label, "Voices quieter");
        assert!(spec.lines.iter().any(|l| l == "Voice volume: 100%"), "{:?}", spec.lines);
        m.press(id::VOICE_UP);
        assert_eq!(settings.get_int("voice.volume"), Some(110));
        m.press(id::VOICE_DOWN);
        m.press(id::VOICE_DOWN);
        assert_eq!(settings.get_int("voice.volume"), Some(90));

        let other = pe_seams::MemberKey([7; 32]);
        m.others = vec![other];
        m.press(Section::People.node());
        assert!(m.sync_custom(1_000).is_some(), "People draws its own page");
        let spec = m.people_page.spec(&m.others, Some(&settings));
        let mute = spec.sections[0].rows[0].buttons[2].id;
        m.press(mute);
        assert_eq!(crate::people_page::player(&settings, &other), (100, true));
        assert!(
            logged(&log).iter().any(|l| l == "menu: people: Player 07070707 muted, for you only"),
            "{:?}",
            logged(&log)
        );
    }

    /// A menu in-game: the manager's view says it is in its own session, whose invite is `pe1:mine`.
    fn in_game(paste: Result<String, String>) -> (Menu, Log, Arc<Mutex<crate::session::View>>) {
        let log = Log::default();
        let inner = FakeHost { log: log.clone(), paste, now: 1_000, spawns: false, note: None, builtins: false };
        let view = Arc::new(Mutex::new(crate::session::View {
            role: Some(crate::session::Role::Opener {
                invite: "pe1:mine".into(),
                expires_unix_s: 1_000 + 30 * 60,
                warning: None,
            }),
            ..Default::default()
        }));
        // The menu's own role is stale on purpose: the manager's replaces it.
        let host = InGame { inner, view: view.clone() };
        (Menu::new(Role::Alone, Box::new(host)), log, view)
    }

    fn ids(m: &Menu) -> Vec<u32> {
        m.spec(1_000).buttons.iter().map(|b| b.id).collect()
    }

    /// During a swap (D2) the menu shows its step, Cancel while it can be, Quit and Close, and nothing else; Cancel
    /// goes to the manager, and once the join said it is ready, Cancel is gone.
    #[test]
    fn during_a_swap_the_menu_shows_its_step_and_cancel_until_the_join_is_ready() {
        let (mut m, log, view) = in_game(Err("x".into()));
        let who = pe_seams::MemberKey([0xcd; 32]);
        let since = std::time::Instant::now();
        view.lock().unwrap().step = Some(crate::session::Step::Joining { who, since, ready: false });
        assert_eq!(ids(&m), [id::CANCEL, id::QUIT, id::CLOSE]);
        assert!(m.spec(1_000).lines[0].starts_with("Joining "), "{:?}", m.spec(1_000).lines);
        m.press(id::CANCEL);
        assert_eq!(calls(&log), ["cancel true"]);
        view.lock().unwrap().step = Some(crate::session::Step::Joining { who, since, ready: true });
        assert_eq!(ids(&m), [id::QUIT, id::CLOSE], "no Cancel once they've let this machine in");
        assert!(m.spec(1_000).lines[0].contains("can't be cancelled"));
        view.lock().unwrap().step = Some(crate::session::Step::Leaving { since, bound: Some(crate::leave::MAX_WAIT) });
        assert_eq!(ids(&m), [id::CANCEL, id::QUIT, id::CLOSE], "a leave can be cut short");
        assert!(m.spec(1_000).lines[0].contains("up to 15 s"), "{:?}", m.spec(1_000).lines);
        view.lock().unwrap().step = Some(crate::session::Step::Opening { since });
        assert_eq!(ids(&m), [id::QUIT, id::CLOSE]);
        // (E2) An Enter can be called off while its fog closes in, not once the domains change.
        let entering =
            |closing| Some(crate::session::Step::Entering { to: "Ana's".into(), since, closing, leaving: false });
        view.lock().unwrap().step = entering(true);
        assert_eq!(ids(&m), [id::CANCEL, id::QUIT, id::CLOSE]);
        view.lock().unwrap().step = entering(false);
        assert_eq!(ids(&m), [id::QUIT, id::CLOSE]);
        // The dash, open since the launch, closes as the fog begins to close, once: opened again, it stays.
        m.frame(&input(None, 0, false, false));
        assert!(m.open);
        view.lock().unwrap().step = entering(true);
        m.frame(&input(None, 0, false, false));
        assert!(!m.open, "fog doesn't hide the dash, so it closes");
        m.frame(&input(None, 0, true, false));
        m.frame(&input(None, 0, false, false));
        assert!(m.open, "opened in the fog, for its Cancel");
        // Quit still asks first, and its button says so. The fog still closes in, so Cancel stands before it.
        m.press(id::QUIT);
        let spec = m.spec(1_000);
        let quit = spec.buttons.iter().find(|b| b.id == id::QUIT).expect("Quit");
        assert_eq!(quit.label, "Press again to quit");
        m.press(id::QUIT);
        assert_eq!(calls(&log), ["cancel true", "quit"]);
    }

    #[test]
    fn catch_up_is_fixed_and_only_appears_while_behind() {
        let (mut m, log, view) = in_game(Err("x".into()));
        let visible = |m: &Menu| m.dial().nodes.iter().any(|n| n.id == id::CATCH_UP && n.place == Place::Aux);
        assert!(!visible(&m));
        assert!(!ids(&m).contains(&id::CATCH_UP));
        view.lock().unwrap().behind_s = Some(2);
        for s in Section::ALL {
            m.section = s;
            assert!(visible(&m));
        }
        m.section = Section::Sessions;
        m.press(id::CATCH_UP);
        assert_eq!(calls(&log), ["catch up"]);
        assert!(m.spec(1_000).lines.iter().any(|l| l == "Catching up…"), "{:?}", m.spec(1_000).lines);
        view.lock().unwrap().role = Some(crate::session::Role::Joiner { opener: pe_seams::MemberKey([1; 32]) });
        assert!(visible(&m));
        view.lock().unwrap().role = Some(crate::session::Role::Alone);
        assert!(!visible(&m), "no one to catch up with");
        let (m, _) = opener(Err("x".into()), false);
        assert!(!m.spec(1_000).buttons.iter().any(|b| b.id == id::CATCH_UP), "no manager, no session to catch up in");
    }

    /// A failure stays on the menu until OK (D3); the joined role offers Leave; D8's warning sits beside the invite.
    #[test]
    fn a_failure_stays_until_ok_and_the_role_follows_the_manager() {
        let (mut m, log, view) = in_game(Err("x".into()));
        view.lock().unwrap().failure = Some("Couldn't join: timed out waiting for the welcome".into());
        let s = m.spec(1_000);
        assert_eq!(s.lines[0], "Couldn't join: timed out waiting for the welcome");
        assert_eq!(s.buttons[0].id, id::DISMISS);
        m.press(id::DISMISS);
        assert_eq!(calls(&log), ["dismiss"]);
        assert!(!m.spec(1_000).buttons.iter().any(|b| b.id == id::DISMISS));
        view.lock().unwrap().role = Some(crate::session::Role::Joiner { opener: pe_seams::MemberKey([1; 32]) });
        assert_eq!(ids(&m), [id::LEAVE]);
        let leave: Vec<u32> = m.page_of(Section::Leave, 1_000).buttons.iter().map(|b| b.id).collect();
        assert_eq!(leave, [id::LEAVE, id::QUIT], "the Leave page follows the manager too");
        view.lock().unwrap().role = Some(crate::session::Role::Opener {
            invite: "pe1:mine".into(),
            expires_unix_s: 1_000 + 60,
            warning: Some("Port 4000 was busy: this session took 4001".into()),
        });
        assert!(m.spec(1_000).lines.iter().any(|l| l.contains("Port 4000 was busy")), "{:?}", m.spec(1_000).lines);
    }

    #[test]
    fn a_relaunch_keeps_the_options_swaps_the_session_and_renames_the_log() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let was = args(&["--vr", "--preset", "plane", "--join", "192.168.1.20", "--log", "/l/run.log", "--alone"]);
        assert_eq!(
            relaunch_args(was.clone().into_iter(), &Relaunch::NewSession, true, 7),
            args(&["--vr", "--preset", "plane", "--log", "/l/run-r7.log", "--open"])
        );
        // The agent's command is its own (@api-eng's 1): copied through, after the session flags.
        let with_agent = args(&["--vr", "--join", "10.0.0.2", "--agent", "python", "x.py", "--log", "a", "--open"]);
        assert_eq!(
            relaunch_args(with_agent.into_iter(), &Relaunch::NewSession, true, 7),
            args(&["--vr", "--open", "--agent", "python", "x.py", "--log", "a", "--open"])
        );
        // Access the player turned off stays off (@design-reviewer): no option lets an agent in again.
        let served = args(&["--mcp-http", "--vr", "--mcp-pipe", "--agent-name", "a", "--agent", "python", "x.py"]);
        assert_eq!(
            relaunch_args(served.clone().into_iter(), &Relaunch::Display(false), false, 7),
            args(&["--window", "--open"])
        );
        assert_eq!(
            relaunch_args(served.into_iter(), &Relaunch::Display(false), true, 7),
            args(&["--mcp-http", "--mcp-pipe", "--agent-name", "a", "--window", "--open", "--agent", "python", "x.py"])
        );
        assert_eq!(renamed("trace", 9), "trace-r9");
        assert_eq!(renamed("/a/b/cuts.txt", 9), "/a/b/cuts-r9.txt");
        assert_eq!(renamed(r"C:\a.b\run.log", 9), r"C:\a.b\run-r9.log");
        assert_eq!(renamed(r"C:\a.b\run", 9), r"C:\a.b\run-r9");
        assert_eq!(renamed("/a/.hidden", 9), "/a/.hidden-r9");
    }

    /// @ticket:primordial-engine/friend-test-rejoining-after-a-drop-is-refused-wi (@coordinator-opus): a
    /// member's link note shows under the status. Whether the link dropped or closed, the world plays on, so the
    /// buttons and the status lines stay as they were, for the opener and a joiner alike.
    #[test]
    fn a_link_note_shows_under_the_status_and_changes_nothing_else() {
        let m = pe_seams::MemberKey([0xab; 32]);
        let host = |n| FakeHost {
            log: Log::default(),
            paste: Err("x".into()),
            now: 1_000,
            spawns: false,
            note: n,
            builtins: false,
        };
        for role in [|| Role::Opener, || Role::Joiner] {
            let plain = Menu::new(role(), Box::new(host(None))).spec(1_000);
            for note in [crate::leave::LinkNote::dropped(m), crate::leave::LinkNote::gone(m)] {
                let shown = Menu::new(role(), Box::new(host(Some(note.clone())))).spec(1_000);
                assert_eq!(shown.buttons, plain.buttons, "{note:?}");
                assert_eq!(shown.lines, [plain.lines.clone(), note.lines].concat());
            }
        }
    }

    /// In the built-ins sandbox the Sessions page names it, so a guest knows nothing there is kept (@gnosarium-ux;
    /// @coordinator-opus).
    #[test]
    fn the_sandbox_says_so_on_the_sessions_page() {
        let log = Log::default();
        let host = FakeHost { log, paste: Err("x".into()), now: 1_000, spawns: false, note: None, builtins: true };
        let m = Menu::new(Role::Opener, Box::new(host));
        assert_eq!(m.spec(1_000).lines[0], crate::mydomain::BUILTINS_NOTE);
    }

    /// Join by address only (11-29): the opener's Sessions page has New session and no friend code, and it says who
    /// may join, so a closed domain shows (the user's bug, 11-29).
    #[test]
    fn the_opener_menu_offers_new_session_and_says_who_may_join() {
        use pe_world::components::Visibility as V;
        let (m, _) = opener(Err("empty".into()), true);
        let s = m.spec(1_000);
        assert_eq!(s.buttons.iter().map(|b| b.id).collect::<Vec<_>>(), [id::NEW_SESSION]);
        assert_eq!(s.lines, [who_may_join_line(None)]);
        assert!(m.is_open(), "open at launch");
        assert_eq!(who_may_join_line(Some(V::Closed)), "Who may join: Closed (nobody can join)");
        assert!(who_may_join_line(Some(V::Lan)).starts_with("Who may join: LAN and VPN"));
        assert!(who_may_join_line(Some(V::Internet)).starts_with("Who may join: Internet"));
    }

    /// No member is the session's host (the user, 11-30): a member that joined sees who may join too, as the one that
    /// started the session does, and its button leaves this domain. No line on either says whose session it is.
    #[test]
    fn a_member_that_joined_sees_who_may_join_and_leaves_this_domain() {
        let host = FakeHost {
            log: Log::default(),
            paste: Err("x".into()),
            now: 1_000,
            spawns: false,
            note: None,
            builtins: false,
        };
        let m = Menu::new(Role::Joiner, Box::new(host));
        let s = m.spec(1_000);
        assert_eq!(s.buttons.iter().map(|b| (b.id, b.label.as_str())).collect::<Vec<_>>(), [(id::LEAVE, LEAVE_DOMAIN)]);
        assert_eq!(s.lines, [who_may_join_line(None)]);
        let (started, _) = opener(Err("empty".into()), true);
        for line in s.lines.iter().chain(started.spec(1_000).lines.iter()) {
            assert!(!line.contains("session") && !line.contains("host"), "{line}");
        }
    }

    /// Quit asks first: a second press of the same button within `CONFIRM_S` does it, and its button says so
    /// meanwhile; a lapse, another button or closing the menu takes the question back.
    #[test]
    fn quit_asks_first_and_a_lapse_or_another_button_takes_it_back() {
        let (mut m, log) = opener(Err("x".into()), true);
        m.press(id::QUIT);
        assert!(calls(&log).is_empty());
        let quit = |m: &Menu, now| {
            m.page_of(Section::Leave, now).buttons.iter().find(|b| b.id == id::QUIT).unwrap().label.clone()
        };
        assert_eq!(quit(&m, 1_000), "Press again to quit");
        assert_eq!(quit(&m, 1_000 + CONFIRM_S + 1), "Quit", "lapsed");
        m.press(id::QUIT);
        assert_eq!(calls(&log), ["quit"]);
        assert!(m.spec(1_000).buttons.iter().all(|b| !b.enabled));

        let (mut n, log) = opener(Err("x".into()), true);
        n.press(id::QUIT);
        n.press(id::DISMISS);
        n.press(id::QUIT);
        assert!(calls(&log).is_empty(), "another button took the question back");
        n.toggle();
        n.toggle();
        n.press(id::QUIT);
        assert!(calls(&log).is_empty(), "closing the menu took it back");
        n.press(id::QUIT);
        assert_eq!(calls(&log), ["quit"]);
    }

    /// While a player may lose touch with the others, Leave, New session, Quit and Restart name them first, and a second
    /// press always goes. The line is as it was at the press while others join it, and goes when it is no longer true.
    #[test]
    fn leaving_asks_while_somebody_may_lose_touch() {
        let [c, x] = [2, 3].map(|i| pe_seams::MemberKey([i; 32]));
        let joined = crate::session::Role::Joiner { opener: pe_seams::MemberKey([1; 32]) };
        let says = |m: &Menu, who: &[pe_seams::MemberKey]| {
            let text = crate::player_name::dress(&crate::unlinked::warning(&who.to_vec().into()).unwrap());
            [m.spec(1_000), m.page_of(Section::Leave, 1_000)].iter().all(|s| s.lines.join(" ").contains(&text))
        };
        let quiet = |m: &Menu| !m.spec(1_000).lines.iter().any(|l| l.contains("lose touch") || l.contains("connected"));
        let own = in_game(Err("x".into())).2.lock().unwrap().role.clone();
        for (b, role, goes) in [
            (id::LEAVE, Some(joined.clone()), "relaunch NewSession"),
            (id::NEW_SESSION, own, "relaunch NewSession"),
            (id::QUIT, Some(joined.clone()), "quit"),
        ] {
            let (mut m, log, view) = in_game(Err("x".into()));
            view.lock().unwrap().role = role;
            view.lock().unwrap().unlinked = vec![c].into();
            assert!(quiet(&m), "nothing before the press");
            m.press(b);
            assert!(calls(&log).is_empty() && says(&m, &[c]), "{:?}", m.spec(1_000).lines);
            view.lock().unwrap().unlinked = vec![c, x].into();
            assert!(says(&m, &[c]), "it doesn't change while it is read");
            m.press(b);
            assert_eq!(calls(&log), [goes], "the second press goes");
        }
        // Once everybody is connected the line goes, and Leave needs no second press.
        let (mut m, log, view) = in_game(Err("x".into()));
        view.lock().unwrap().role = Some(joined);
        view.lock().unwrap().unlinked = vec![c].into();
        m.press(id::LEAVE);
        let label = |m: &Menu| m.spec(1_000).buttons[0].label.clone();
        assert_eq!(label(&m), "Press again to leave");
        view.lock().unwrap().unlinked = Default::default();
        assert!(quiet(&m) && label(&m) == LEAVE_DOMAIN, "{:?}", m.spec(1_000));
        m.press(id::LEAVE);
        assert_eq!(calls(&log), ["relaunch NewSession"]);
    }

    /// With nobody to cut off, Leave goes at the first press, as always.
    #[test]
    fn leaving_goes_at_once_with_everybody_connected() {
        let (mut m, log, view) = in_game(Err("x".into()));
        view.lock().unwrap().role = Some(crate::session::Role::Joiner { opener: pe_seams::MemberKey([1; 32]) });
        m.press(id::LEAVE);
        assert_eq!(calls(&log), ["relaunch NewSession"]);
    }

    /// Quit leaves the domains in the background too, so somebody there counts for it, and not for Leave.
    #[test]
    fn quit_asks_for_a_domain_in_the_background_and_leave_does_not() {
        let c = pe_seams::MemberKey([2; 32]);
        let (mut m, log, view) = in_game(Err("x".into()));
        view.lock().unwrap().role = Some(crate::session::Role::Joiner { opener: pe_seams::MemberKey([1; 32]) });
        view.lock().unwrap().connected = vec![crate::session::Connected {
            home: true,
            id: 7,
            label: "My Domain".into(),
            role: crate::session::Role::Alone,
            ready: true,
            joining: false,
            entering: false,
            behind_s: None,
            unlinked: vec![c].into(),
            port: None,
            line: None,
        }];
        m.press(id::QUIT);
        let text = crate::player_name::dress(&crate::unlinked::warning(&vec![c].into()).unwrap());
        assert!(m.spec(1_000).lines.join(" ").contains(&text), "{:?}", m.spec(1_000).lines);
        assert_eq!(m.cut_off_by(id::RESTART).who, [c], "and so does Restart");
        m.press(id::LEAVE);
        assert_eq!(calls(&log), ["relaunch NewSession"], "it stays in that one");
    }

    /// A first press that lapsed is a first press again (FakeHost's clock: `now`).
    #[test]
    fn a_lapsed_question_asks_again() {
        let log = Log::default();
        let host = FakeHost {
            log: log.clone(),
            paste: Err("x".into()),
            now: 2_000,
            spawns: false,
            note: None,
            builtins: false,
        };
        let mut m = Menu::new(Role::Alone, Box::new(host));
        m.confirm = Some((id::QUIT, 2_000 - 1));
        m.press(id::QUIT);
        assert!(calls(&log).is_empty(), "lapsed: this press asks again");
        m.press(id::QUIT);
        assert_eq!(calls(&log), ["quit"]);
    }

    /// Every action is logged: the button, and what it said on one line.
    #[test]
    fn each_menu_action_is_logged() {
        let (mut m, log) = opener(Err("x".into()), true);
        m.press(id::CLOSE);
        m.toggle();
        m.press(id::QUIT);
        let l = logged(&log);
        assert_eq!(l, ["menu: closed", "menu: opened", "menu: Quit: Quit the game? Press Quit again to quit."]);
    }

    #[test]
    fn a_paste_takes_the_code_from_the_file_when_the_clipboard_holds_something_else() {
        // AppHost::paste_in's lookup, given the clipboard's text and the file's.
        let file = "pe1:older\nsome note\npe1:friend\n\n";
        let p =
            |clip: Result<&str, &str>, prefix| pick(clip.map(Into::into).map_err(Into::into), file, "p.txt", prefix);
        assert_eq!(p(Ok("hello"), "pe1:"), Ok("pe1:friend".into()), "the newest line with an invite");
        assert_eq!(p(Ok("see pe1:clip, thanks"), "pe1:"), Ok("pe1:clip".into()), "the clipboard first");
        assert_eq!(p(Err("no X11"), "pe1:"), Ok("pe1:friend".into()), "a clipboard that can't be read");
        assert_eq!(p(Ok("hello"), "pe1r:"), Err("the clipboard holds no pe1r: code, and p.txt has none".into()));
        assert_eq!(p(Ok(" "), "pe1r:"), Err("the clipboard is empty, and p.txt has none".into()));
    }

    #[test]
    fn a_joiner_leaves_into_a_new_session() {
        let log = Log::default();
        let host =
            FakeHost { log: log.clone(), paste: Err("x".into()), now: 0, spawns: false, note: None, builtins: false };
        let mut m = Menu::new(Role::Joiner, Box::new(host));
        let ids: Vec<u32> = m.spec(0).buttons.iter().map(|b| b.id).collect();
        assert_eq!(ids, [id::LEAVE]);
        m.press(id::LEAVE);
        assert_eq!(calls(&log), ["relaunch NewSession"]);
    }

    fn at(d: [f64; 3]) -> Pos {
        Pos::ORIGIN.checked_add(Offset(d)).unwrap()
    }

    /// The head at 1.6 m looking along -Z, and (with `to`) a ray from the head to that point.
    fn input(to: Option<Pos>, clicks: u32, toggled: bool, wrist: bool) -> UiInput {
        let rig = RigTransform { pos: Pos::ORIGIN, rotation: [0.0, 0.0, 0.0, 1.0], scale: 1.0 };
        let head = pe_render::pose::rig_to_world(
            &rig,
            &RigPose { position: [0.0, 1.6, 0.0], orientation: [0.0, 0.0, 0.0, 1.0] },
        );
        let mut rays = Vec::new();
        if let Some(to) = to {
            let dir = pe_render::pose::offset_vec(to - head.pos).normalize();
            rays.push(UiRay { pointer: 1, origin: head.pos, dir, pressed: clicks > 0, clicks });
        }
        let grip = RigPose { position: [-0.2, 1.1, -0.3], orientation: [0.0, 0.0, 0.0, 1.0] };
        UiInput {
            camera_parent: false,
            parent: pe_render::pose::WorldPose { pos: rig.pos, rot: glam::DQuat::IDENTITY },
            now: HostTime(0),
            head,
            scale: 1.0,
            aspect: 16.0 / 9.0,
            rays,
            toggled,
            wrist: wrist.then(|| pe_render::pose::rig_to_world(&rig, &grip)),
            draw_rays: true,
            view: None,
            turns: 0,
            typed: Vec::new(),
            keyboard: false,
        }
    }

    fn button(m: &Menu, b: u32) -> Option<Pos> {
        m.dash.as_ref().and_then(|d| d.button_point(b))
    }

    fn node(m: &Menu, n: u32) -> Option<Pos> {
        m.dash.as_ref().and_then(|d| d.node_point(n))
    }

    /// Ten mechanical layers, three stations, mic and close, the page and the grip.
    const DASH: usize = 10 + 3 + 2 + 3 + 5; // including the central proof and two guides per panel

    /// (The user, 2026-12-01: "no prompts, no ui, nothing") Started in the home, the menu is closed: nothing is drawn but
    /// its wrist button, and a click meets nothing. The first frames may come before the headset is tracked or on a
    /// head; opened later, the menu stands in front of the head as it is then. Red with the menu left open.
    #[test]
    fn a_menu_that_starts_closed_opens_in_front_of_the_head_as_it_is_then() {
        let (m, log) = opener(Err("x".into()), true);
        let status = std::sync::Arc::new(pe_render::notices::StatusLine::default());
        let mut m = m.closed(status.clone());
        let mut desk = input(Some(at([0.0, 1.2, -1.0])), 1, false, true);
        desk.head.pos = Pos::ORIGIN;
        let out = m.frame(&desk);
        assert!(!m.is_open() && m.dash.is_none() && out.overlays.len() < DASH, "closed at the start");
        assert!(!out.took[1] && !out.menu_open, "the click is the world's");
        assert_eq!(status.get(), None, "nothing to tell");
        let worn = input(None, 0, true, false);
        assert!(m.frame(&worn).menu_open && m.is_open());
        let anchor = m.dash.as_ref().expect("the dash").anchor.pos;
        let front = Gnomon::anchor_at(&worn.head, Gnomon::default_rel(&Arrangement::VR), 1.0).pos;
        assert!((anchor - front).length() < 1e-6, "in front of the head, not of the desk: {anchor:?}");
        assert!(calls(&log).is_empty());
    }

    /// A home that didn't open is told with the menu closed too, in VR as in the window: the status line says that the
    /// menu has why, for as long as the menu wasn't opened. Red with nothing said.
    #[test]
    fn a_closed_menu_says_that_the_home_didnt_open_until_it_is_opened() {
        let (m, _, view) = in_game(Err("x".into()));
        view.lock().unwrap().failure = Some("My Domain couldn't be opened, because the disk is full.".into());
        let status = std::sync::Arc::new(pe_render::notices::StatusLine::default());
        let mut m = m.closed(status.clone());
        for _ in 0..3 {
            m.frame(&input(None, 0, false, false));
            assert_eq!(status.get().as_deref(), Some(HOME_UNOPENED));
        }
        m.frame(&input(None, 0, true, false));
        assert_eq!(status.get(), None, "the menu says it now");
        assert!(m.spec(1_000).lines.iter().any(|l| l.contains("the disk is full")));
    }

    #[test]
    fn a_click_presses_the_button_the_ray_points_at_and_the_toggle_closes_the_menu() {
        let (mut m, log) = opener(Err("x".into()), true);
        let out = m.frame(&input(None, 0, false, false));
        assert_eq!(out.overlays.len(), DASH, "open at launch, on Sessions");
        assert_eq!(m.section(), Section::Sessions);
        // Hover only: the dash, the ray and its cursor; nothing pressed.
        let new = button(&m, id::NEW_SESSION);
        let out = m.frame(&input(new, 0, false, false));
        assert_eq!(out.overlays.len(), DASH + 2);
        assert!(calls(&log).is_empty() && !out.took[1]);
        // A click on New session.
        let out = m.frame(&input(new, 1, false, false));
        assert!(out.took[1], "the press went to the menu");
        assert_eq!(calls(&log), ["relaunch NewSession"]);
        // The menu button closes it: no dash, and a ray that meets nothing is not drawn while closed.
        let out = m.frame(&input(new, 0, true, false));
        assert!(!m.is_open());
        assert!(out.overlays.is_empty(), "{}", out.overlays.len());
    }

    #[test]
    fn panels_grow_from_points_and_close_without_taking_input() {
        let (mut m, log) = opener(Err("x".into()), true);
        let frame = |m: &mut Menu, t, toggle, target: Option<Pos>| {
            let mut i = input(target, u32::from(target.is_some()), toggle, false);
            i.now = HostTime::from_millis(t);
            m.frame(&i)
        };
        let width = |o: &UiOutput| o.overlays[o.overlays.len() - 2].size[0];
        let start = frame(&mut m, 0, false, None);
        let deployed = frame(&mut m, 2000, false, None);
        assert!(width(&start) < width(&deployed) * 0.05);
        let close = frame(&mut m, 2100, true, None);
        assert!(!m.is_open());
        assert_eq!(width(&close), width(&deployed));
        let new = button(&m, id::NEW_SESSION);
        let halfway = frame(&mut m, 2370, false, new);
        assert!(!halfway.took[1]);
        assert!(width(&halfway) < width(&close) && width(&halfway) > width(&start));
        assert!(frame(&mut m, 3000, false, None).overlays.is_empty());
        assert!(!calls(&log).contains(&"relaunch NewSession".into()));
    }

    #[test]
    fn a_second_ray_can_change_pages_while_the_band_is_still_turning() {
        let (mut m, _) = opener(Err("x".into()), true);
        let frame = |m: &mut Menu, t, select: Option<Section>| {
            let aim = select.and_then(|s| node(m, s.node()));
            let mut i = input(aim, u32::from(select.is_some()), false, false);
            i.now = HostTime::from_millis(t);
            m.frame(&i)
        };
        frame(&mut m, 0, None);
        frame(&mut m, 1800, None);
        let people = node(&m, Section::People.node());
        let out = frame(&mut m, 1800, Some(Section::People));
        assert!(out.took[1]);
        assert_eq!(m.section(), Section::People);
        assert_eq!(node(&m, Section::People.node()), people, "the press starts from the displayed pose");
        frame(&mut m, 2090, None);
        assert_ne!(node(&m, Section::People.node()), people);
        let settings = node(&m, Section::Settings.node());
        let out = frame(&mut m, 2090, Some(Section::Settings));
        assert!(out.took[1]);
        assert_eq!(m.section(), Section::Settings);
        assert_eq!(node(&m, Section::Settings.node()), settings);
        frame(&mut m, 3100, None);
        assert_ne!(node(&m, Section::Settings.node()), settings);
    }

    #[test]
    fn the_dial_opens_each_section_and_close_closes_the_dash() {
        let (mut m, log) = opener(Err("x".into()), true);
        m.frame(&input(None, 0, false, false));
        for s in Section::PRIMARY {
            let n = node(&m, s.node());
            m.frame(&input(n, 1, false, false));
            assert_eq!(m.section(), s);
            m.frame(&input(None, 0, false, false));
            assert_eq!(
                m.dash.as_ref().unwrap().page.spec.title.as_deref(),
                Some(if s == Section::Settings { "Voice" } else { s.name() }),
                "its page shows"
            );
        }
        // Leave · Quit holds Quit, which still asks first.
        for child in [Section::MyDomain, Section::Leave] {
            let parent = child.primary();
            m.frame(&input(node(&m, parent.node()), 1, false, false));
            m.frame(&input(None, 0, false, false));
            let at = button(&m, child.node()).expect("subpage on parent");
            m.frame(&input(Some(at), 1, false, false));
            assert_eq!(m.section(), child);
            assert_eq!(m.dial().selected, Some(parent.node()));
            m.frame(&input(None, 0, false, false));
        }
        m.frame(&input(None, 0, false, false));
        let quit = button(&m, id::QUIT);
        m.frame(&input(quit, 1, false, false));
        m.frame(&input(None, 0, false, false));
        assert_eq!(m.page(1_000).buttons[0].label, "Press again to quit");
        // Another section takes the question back.
        m.frame(&input(node(&m, Section::People.node()), 1, false, false));
        assert!(m.confirm.is_none());
        // Without voice, the mic switch says so, on the open page: People's own list page.
        m.frame(&input(node(&m, id::MIC), 1, false, false));
        let people = m.people_page.spec(&[], None);
        assert_eq!(people.lines.last().map(String::as_str), Some("Voice isn't running"), "{:?}", people.lines);
        // Close, at the diameter's right end.
        m.frame(&input(node(&m, id::CLOSE), 1, false, false));
        assert!(!m.is_open());
        assert!(logged(&log).iter().any(|l| l == "menu: section My Domain"), "{:?}", logged(&log));
    }

    #[test]
    fn grabbing_the_tip_moves_the_dash_and_it_keeps_that_place_from_the_head() {
        let (mut m, log) = opener(Err("x".into()), true);
        m.frame(&input(None, 0, false, false));
        let tip = m.dash.as_ref().unwrap().tip();
        let out = m.frame(&input(Some(tip), 1, false, false));
        assert!(out.took[1] && m.drag.is_some(), "the press took the tip");
        // Held, the ray swings 0.3 m to the right at the same distance: the tip follows it.
        let d = (tip - at([0.0, 1.6, 0.0])).length();
        let mut swung = input(Some(tip), 0, false, false);
        swung.rays[0].pressed = true;
        let dir = pe_render::pose::offset_vec(tip - at([0.0, 1.6, 0.0])) + glam::DVec3::new(0.3, 0.0, 0.0);
        swung.rays[0].dir = dir.normalize();
        let out = m.frame(&swung);
        assert!(out.took[1], "dragging: still the dash's");
        let moved = m.dash.as_ref().unwrap().tip();
        assert!((moved - swung.rays[0].at(d)).length() < 1e-6, "the rig pose is f32");
        assert!((moved - tip).0[0] > 0.2, "to the right");
        // Let go: the place is kept. Closed and opened again, the dash comes back there.
        m.frame(&input(None, 0, false, false));
        assert!(m.drag.is_none() && m.rel.is_some());
        assert!(logged(&log).iter().any(|l| l == "menu: moved the dash"));
        m.frame(&input(None, 0, true, false));
        m.frame(&input(None, 0, true, false));
        assert!((m.dash.as_ref().unwrap().tip() - moved).length() < 1e-6);
    }

    #[test]
    fn configuration_projects_an_icon_inside_the_globe_with_true_depth() {
        let (mut m, _) = opener(Err("x".into()), true);
        m.press(Section::Settings.node());
        m.press(id::DEBUG);
        let mut i = input(None, 0, false, false);
        m.frame(&i);
        i.now = HostTime::from_millis(3000);
        let view = m.frame(&i);
        let g = m.dash.as_ref().unwrap();
        let globe_y = g.arrangement.height * 0.5 + 0.008;
        let mut z = vec![];
        for o in &view.overlays {
            let p = g.anchor.rot.inverse() * pe_render::pose::offset_vec(o.pose.pos - g.anchor.pos);
            if p.x.abs() < 0.14 && (p.y - globe_y).abs() < 0.14 && o.size[0] < 0.23 {
                z.push(p.z);
            }
        }
        assert!(z.len() >= 3, "the debug category needs a model in the empty globe");
        assert!(z.iter().any(|a| z.iter().any(|b| (a - b).abs() > 0.055)), "flat icon");
    }

    #[test]
    fn the_scroll_rail_keeps_the_ray_through_release_over_a_switch() {
        let (mut m, _) = opener(Err("x".into()), true);
        m.press(Section::Settings.node());
        m.press(id::DEBUG);
        m.frame(&input(None, 0, false, false));
        let point = |m: &Menu, at| m.dash.as_ref().unwrap().rail_point(1, at);
        assert_eq!(m.button_scroll.fraction(), Some(0.));
        let hit = m.frame(&input(Some(point(&m, 0.)), 1, false, false));
        assert!(hit.took[1]);
        assert_eq!(m.scrolling, Some((1, 1)));
        let mut drag = input(Some(point(&m, 1.)), 0, false, false);
        drag.rays[0].pressed = true;
        m.frame(&drag);
        assert_eq!(m.button_scroll.fraction(), Some(1.));
        let last = m.dash.as_ref().unwrap().page.spec.buttons.last().unwrap().id;
        let before = m.message.clone();
        let mut release = input(button(&m, last), 1, false, false);
        release.rays[0].pressed = false;
        assert!(m.frame(&release).took[1]);
        assert!(m.scrolling.is_none());
        assert_eq!(m.message, before);
        assert_eq!(m.dash.as_ref().unwrap().symbol, Some(pe_render::gnomon::Symbol::Debug));
    }

    #[test]
    fn desktop_body_changes_keep_the_dash_in_front_of_the_head() {
        let (mut m, _) = opener(Err("x".into()), true);
        let mut i = input(None, 0, false, false);
        i.draw_rays = false;
        let feet = i.parent;
        let expected = Gnomon::anchor_at(&i.head, Gnomon::default_rel(&Arrangement::WINDOW), i.scale);
        for camera in [true, false, true] {
            i.camera_parent = camera;
            i.parent = if camera { i.head } else { feet };
            m.frame(&i);
            assert!((m.dash.as_ref().unwrap().anchor.pos - expected.pos).length() < 1e-7, "camera={camera}");
        }
    }

    #[test]
    fn an_untouched_dash_recovers_from_a_headset_on_the_floor() {
        let (mut m, _) = opener(Err("x".into()), true);
        let mut i = input(None, 0, false, false);
        let head = i.head;
        i.head.pos = Pos::ORIGIN;
        m.frame(&i);
        i.head = head;
        m.frame(&i);
        let expected = Gnomon::anchor_at(&head, Gnomon::default_rel(&Arrangement::VR), i.scale);
        assert!((m.dash.as_ref().unwrap().anchor.pos - expected.pos).length() < 1e-7);
    }

    #[test]
    fn only_rig_motion_carries_the_open_dash() {
        let (mut m, _) = opener(Err("x".into()), true);
        let mut i = input(None, 0, false, false);
        m.frame(&i);
        let anchor = m.dash.as_ref().unwrap().anchor;
        // Merely pointing at the menu finishes initial placement, even without clicking.
        let target = button(&m, id::NEW_SESSION).unwrap();
        m.frame(&input(Some(target), 0, false, false));
        i.head.pos = at([1.7, 1.6, 0.]);
        m.frame(&i);
        assert_eq!(m.dash.as_ref().unwrap().anchor, anchor, "physical steps must leave the dash in place");
        i.parent.pos = at([0.14, 0., -0.1]);
        let turn = glam::DQuat::from_rotation_y(0.74);
        i.parent.rot = turn * glam::DQuat::from_rotation_x(0.23);
        m.frame(&i);
        let carried = m.dash.as_ref().unwrap().anchor;
        let expected = i.parent.moved(turn * pe_render::pose::offset_vec(anchor.pos - Pos::ORIGIN));
        assert!((carried.pos - expected.pos).length() < 1e-7);
        assert!(carried.rot.abs_diff_eq(turn * anchor.rot, 1e-7));
    }

    #[test]
    fn replacing_the_open_dash_keeps_the_globe_deployed() {
        for walk in [true, false] {
            let (mut m, _) = opener(Err("x".into()), true);
            let mut i = input(None, 0, false, false);
            let closed = m.frame(&i).overlays[0].size[0];
            i.now = HostTime::from_millis(3000);
            let open = m.frame(&i).overlays[0].size[0];
            assert!(open > 5.0 * closed);
            if walk {
                i.head.pos = at([1.6, 1.6, 0.0]);
            } else {
                i.draw_rays = false;
            }
            let moved = m.frame(&i).overlays[0].size[0];
            assert!(moved > 0.8 * open, "walk={walk} globe shrank from {open} to {moved}");
        }
    }

    #[test]
    fn the_window_gets_the_desktop_arrangement() {
        let (mut m, _) = opener(Err("x".into()), true);
        let mut i = input(None, 0, false, false);
        i.draw_rays = false;
        m.frame(&i);
        assert_eq!(m.dash.as_ref().unwrap().arrangement, Arrangement::WINDOW);
    }

    #[test]
    fn a_press_belongs_to_the_menu_or_not_from_its_start_to_its_release() {
        let (mut m, log) = opener(Err("x".into()), true);
        m.frame(&input(None, 0, false, false));
        let join = button(&m, id::NEW_SESSION);
        let held = |on: bool, clicks: u32| {
            let mut i = input(join, 1, false, false);
            let r = &mut i.rays[0];
            if !on {
                r.dir = -r.dir; // behind the head, away from the dash
            }
            r.clicks = clicks;
            i
        };
        // A press that begins off the dash and is dragged onto it, held: never the menu's.
        assert!(!m.frame(&held(false, 1)).took[1]);
        assert!(!m.frame(&held(true, 0)).took[1], "a held grab crossing the dash stays the hand's");
        assert!(calls(&log).is_empty(), "and presses no button");
        // Released (a frame without the select), then a press that begins on the dash and is dragged off: the menu's.
        let mut up = held(false, 0);
        up.rays[0].pressed = false;
        assert!(!m.frame(&up).took[1]);
        assert!(m.frame(&held(true, 1)).took[1]);
        assert!(m.frame(&held(false, 0)).took[1], "dragged off, it still starts no grab");
    }

    #[test]
    fn the_my_domain_page_holds_the_test_objects_and_spawns_in_front_of_the_head() {
        let log = Log::default();
        let host = FakeHost {
            log: log.clone(),
            paste: Err("x".into()),
            now: 1_000,
            spawns: true,
            note: None,
            builtins: false,
        };
        let mut m = Menu::new(Role::Opener, Box::new(host));
        m.press(Section::MyDomain.node());
        let page = m.page(1_000);
        let labels: Vec<&str> = page.buttons.iter().map(|b| b.label.as_str()).collect();
        // The spawn buttons' ids end before Clear's: 11 kinds fill 20..=30, so a 12th needs Clear moved.
        assert!(id::SPAWN + crate::spawn::Kind::ALL.len() as u32 <= id::CLEAR);
        // Light to heavy, the Index, then Clear: 12 buttons.
        assert_eq!(
            labels,
            [
                "Box",
                "Sphere",
                "Capsule",
                "Box stack",
                "Sack",
                "Barrel",
                "Low crate",
                "Big crate",
                "Platform",
                "Slab",
                "Index",
                "Clear"
            ]
        );
        assert_eq!(page.lines, ["Box: spawned"], "the last result shows");
        m.frame(&input(None, 0, false, false));
        // The head is at (0, 1.6, 0) facing -Z: a box 0.5 m ahead and 0.2 m down, a stack 0.8 m ahead on the floor.
        m.press(id::SPAWN);
        m.press(id::SPAWN + 3);
        m.press(id::CLEAR);
        let c = calls(&log);
        assert_eq!(c.len(), 3);
        assert!(c[0].starts_with("Spawn(Box, [-0.25, 1.4") && c[0].contains(", -0.5"), "{}", c[0]);
        assert!(c[1].starts_with("Spawn(Stack, [-0.25, 0.01, -0.8"), "{}", c[1]);
        assert_eq!(c[2], "Clear");
    }

    #[test]
    fn the_my_domain_page_says_so_where_the_world_takes_no_spawns() {
        let (mut m, _) = opener(Err("x".into()), true);
        m.press(Section::MyDomain.node());
        let page = m.page(1_000);
        assert!(page.buttons.is_empty());
        assert_eq!(page.lines, ["Nothing to take out in this domain"]);
    }

    #[test]
    fn the_wrist_button_is_there_while_the_left_hand_is_tracked() {
        let (mut m, _) = opener(Err("x".into()), true);
        let out = m.frame(&input(None, 0, false, true));
        assert_eq!(out.overlays.len(), DASH + 1, "the dash and the wrist button");
        let out = m.frame(&input(None, 0, false, false));
        assert_eq!(out.overlays.len(), DASH, "no wrist: no wrist button");
    }
}
