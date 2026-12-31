//! The Domains atlas (app.md 4.4): this domain and who may join it, the players you've been with
//! (wherever each is now, [`crate::recent`]), Favourites and the LAN's domains with their live status, and Join by
//! address from what is typed on the window's keyboard or pasted (the user removed the keypad, 2026-11-29: "we will
//! build an in game keyboard eventually": in VR that types it, pe-render's `keyboard`). Drawn by pe-render's `page_list` (a
//! `PageView`), fed from [`crate::browse`]; joins go to the session manager as `Want::TravelAddress`.
//!
//! - **Ids** are [`BASE`] and up; the menu hands every press of
//!   one to [`SessionsPage::press`]. A row's buttons carry a **slot** that names its domain (its list and address) for
//!   the page's life, not its place in the list, so a press after the list moved still names the domain the player
//!   saw, and a Join's second press joins only that domain (@shader-reviewer's M2 on f4ac4171). The plain page's own buttons (New session, Cancel) keep the menu's
//!   ids and actions.
//! - **Join asks first,** as the menu's Join does: the first press says what happens on its button ("Press again"),
//!   and only a second press of the same button within 10 s joins.
//! - **Connect** (domain browser M2, B7; B1's background connect): every row that can be joined, and the address box,
//!   also offer Connect, which joins that domain in the background and keeps the player where they are
//!   (`Want::Connect`). It asks nothing first, since nothing is left. It is off while a swap runs, and once the
//!   player is in [`crate::session::MAX_DOMAINS`] domains.
//! - **Connected** (B7): while the player is connected to domains besides the present one, a section after "This
//!   domain" lists each, with Enter (`Want::Enter`: one still coming in is entered once it is ready, and offers Stay
//!   here until then) and Disconnect, which asks first (`Want::Disconnect`).
//! - **Domains you're in already** (B7, by the line their card names, `StatusCard::line`): a row for the present domain
//!   says "You're here" and offers nothing; a row for a connected one offers Enter there in place of Join, and no
//!   Connect.
//! - **A favourite whose key changed** shows it, and its Join reads "Join anyway": the second press takes the new key
//!   and joins.
//! - **Typing**: a press on the address box gives it the keyboard ([`SessionsPage::type_keys`]): the window then types
//!   into it instead of walking, and in VR the in-game keyboard opens. Enter is the Join button (it asks first, so two Enters join),
//!   Ctrl+V is Paste, and Escape, a press anywhere off the field and its buttons, or the page closing let go.
//! - **The image** is redrawn only when the spec changes (pe-render's cache): the listing's `version`, the typed text, a
//!   message, a hover.

mod timelines;
use std::sync::{Arc, Mutex};
use timelines::Identity;

use pe_render::gnomon::{PageHit, PageView};
use pe_render::menu::{Button, Typed};
use pe_render::page_list::{DomainMarks, Field, ListPage, ListSpec, Row, Section};
use pe_seams::MemberKey;
use pe_world::agreed::Answer;
use pe_world::components::{Reach, Who};

use crate::address::ANGLES;

use crate::address::LAN_ONLY_ROW;
use crate::browse::{Listing, Row as Domain};
use crate::gov_desk::Change;
use crate::held::Held;
use crate::home::versions::{Health, Listed, Version, Whose};
use crate::joining::{Matter, Press};
use crate::people_page::TAKE_BACK;
use crate::shipped::Shipped;
use crate::textfield::TextField;

/// The page's first id.
pub const BASE: u32 = 0x1_8000;
const _: () = assert!(pe_render::page_list::KEY_BASE + pe_render::page_list::KEYS.len() as u32 <= BASE);
/// Joinable off (+ 0) and on (+ 1); the network level, LAN and VPN (+ 0) and Anyone (+ 1).
const JOIN: u32 = BASE + 1;
const NET: u32 = BASE + 3;
/// (Q6) Browsable off (+ 0) and on (+ 1).
const BROWSE: u32 = BASE + 5;
/// (Q6) This machine answers browse requests: off (+ 0) and on (+ 1). A local setting, not the world's.
const ANSWER: u32 = BASE + 7;
const ADD: u32 = BASE + 10;
const JOIN_TYPED: u32 = BASE + 11;
const CLEAR_TYPED: u32 = BASE + 12;
const PASTE: u32 = BASE + 13;
/// The address box itself: a press gives it the keyboard.
pub(crate) const FIELD: u32 = BASE + 14;
/// Connect to the typed address in the background (B7).
const CONNECT_TYPED: u32 = BASE + 15;
/// (Q6) Browse the typed address without joining it.
const BROWSE_TYPED: u32 = BASE + 16;
const LIST: u32 = BASE + 21;
pub(crate) const FIND: u32 = BASE + 23;
pub(crate) const ACCESS: u32 = BASE + 24;
/// The domain's scripts ([`crate::scripts_page`]).
pub(crate) const SCRIPTS: u32 = BASE + 29;

const PREVIOUS: u32 = BASE + 25;
const NEXT: u32 = BASE + 26;

pub(crate) fn navigation(id: u32) -> bool {
    matches!(id, LIST | FIND | ACCESS | SCRIPTS | PREVIOUS | NEXT | SAVED_HOME) || (SELECT..OPEN).contains(&id)
}

const FAV_JOIN: u32 = BASE + SLOTS;
const FAV_FORGET: u32 = BASE + 2 * SLOTS;
const LAN_JOIN: u32 = BASE + 3 * SLOTS;
const LAN_SAVE: u32 = BASE + 4 * SLOTS;
const REC_JOIN: u32 = BASE + 5 * SLOTS;
const REC_SAVE: u32 = BASE + 6 * SLOTS;
const FAV_CONNECT: u32 = BASE + 7 * SLOTS;
const LAN_CONNECT: u32 = BASE + 8 * SLOTS;
const REC_CONNECT: u32 = BASE + 9 * SLOTS;
/// A connected domain's Disconnect, by its slot.
const DISCONNECT: u32 = BASE + 10 * SLOTS;
/// A connected domain's Enter or Stay here, by its slot (in its row, or in a row for the same domain).
const ENTER: u32 = BASE + 11 * SLOTS;
/// (Q6) Browse a row's domain without joining it, by its slot.
const FAV_BROWSE: u32 = BASE + 12 * SLOTS;
const LAN_BROWSE: u32 = BASE + 13 * SLOTS;
const REC_BROWSE: u32 = BASE + 14 * SLOTS;
/// Who may join, in [`Who::ALL`]'s order, an invited key's Remove by slot, and a recent player's Invite or Remove.
const WHO: u32 = BASE + 17;
const INV_REMOVE: u32 = BASE + 15 * SLOTS;
const REC_INVITE: u32 = BASE + 16 * SLOTS;
const SELECT: u32 = BASE + 17 * SLOTS;
const SAVED_HOME: u32 = BASE + 27;
const ENTER_HOME: u32 = BASE + 28;
/// Open or reopen the home without its scripts, and start the present domain's (crate::held).
const NO_SCRIPTS: u32 = BASE + 30;
const START_SCRIPTS: u32 = BASE + 31;
/// (Regions) How small something may look, in the order of [`ANGLES`].
const RANGE: u32 = BASE + 34;
/// (Regions) Leave one's own version and join the others again ([`crate::own_version`]).
/// Not 35 to 38: the buttons of [`RANGE`] go on there.
const JOIN_AGAIN: u32 = BASE + 41;
/// Any other angle: opens a box for it, and what takes the number in it.
const RANGE_OTHER: u32 = BASE + 39;
const RANGE_SET: u32 = BASE + 40;
/// The most characters of an angle.
const MAX_ANGLE: usize = 9;
/// What the box says while it is open, and to anything that is no such angle (@gnosarium-ux).
const AN_ANGLE: &str = "0 to 15 degrees. The larger the angle, the sooner things disappear.";
const NO_ANGLE: &str = "Enter an angle from 0 to 15.";
/// Who joins as what, and the domain's roles (crate::roles_page).
pub(crate) const JOINS_AS: u32 = BASE + 33;
/// What this player, who is no admin, may do here.
pub(crate) const MAY: u32 = BASE + 32;
const OPEN: u32 = SELECT + SLOTS;
const OPEN_END: u32 = OPEN + Shipped::ALL.len() as u32;
/// Open and Delete of a saved version, by its slot.
const VERSION_OPEN: u32 = OPEN + SLOTS;
const VERSION_DELETE: u32 = OPEN + 2 * SLOTS;
/// What a card of [`crate::joining`] offers, by the press and then by the card's slot.
const JOINS: u32 = OPEN + 3 * SLOTS;
const JOIN_PRESSES: [Press; 5] = [
    Press::Says(Answer::Join),
    Press::Says(Answer::KeepTheirs),
    Press::Says(Answer::KeepOurs),
    Press::TryAgain,
    Press::Cancel,
];
/// How many of the cards the page shows, the first ones.
const MAX_JOINS: usize = 16;
/// Put back of a saved version of a place ([`crate::put_back`]), by its slot: a press looks, and then a hold does it.
const VERSION_BACK: u32 = JOINS + JOIN_PRESSES.len() as u32 * SLOTS;
/// The same answer to every card that waits for one. Each set of them has a button of its own, so a card that comes up during a hold is
/// never answered unread: the hold begins anew.
const JOIN_ALL: u32 = VERSION_BACK + SLOTS;
const CARD_JOIN: u32 = JOIN_ALL + SLOTS;
const CARD_CONNECT: u32 = CARD_JOIN + SLOTS;
const CARD_BROWSE: u32 = CARD_CONNECT + SLOTS;
const FORGET_DOMAIN: u32 = CARD_BROWSE + SLOTS;
const LAST: u32 = FORGET_DOMAIN + SLOTS;
const _: () = assert!(LAST <= crate::scripts_page::BASE);
/// How many saved versions the page lists, the newest.
const MAX_VERSIONS: usize = 64;
// The lines under the rows of Access stay short: a page in parts gives each a single line beside its buttons, and a long
// one shrinks until nobody can read it (the menu's layout check).
/// (Q6) What the Browsable switch does, under it: players who could join copy unprotected objects without joining.
pub const BROWSABLE_SAYS: &str = "Lets others copy things without joining";
/// What the Browsable switch says in the home, which is the player's inventory (the coordinator, after
/// @fable-reviewer's and @design-reviewer's L2).
pub const BROWSABLE_SAYS_HOME: &str = "Lets others copy your things without joining";
/// What the network switch does, under it.
pub const LAN_ONLY_SAYS: &str = "On: closed to the internet";
/// Who may join or browse, under the row that says it: a domain for friends takes those of its admins, and of whoever else
/// may let friends in.
pub fn who_says(w: Who) -> &'static str {
    match w {
        Who::Invited => "Only invited players",
        Who::Friends => "Friends of admins and of some guests",
        Who::Anyone => "Within the settings below",
    }
}
/// The angle that somebody typed, thousandths of a degree, with or without the sign; `None` for anything below 0 or above 15. One that is
/// smaller than a thousandth, but for 0, is a thousandth: 0 is no limit.
fn angle_of(text: &str) -> Option<u32> {
    let t = text.trim();
    let digits = t.strip_suffix('°').unwrap_or(t).trim_end().replace(',', ".");
    let most = f64::from(pe_seams::presence::Reach::MOST_ANGLE);
    let is = digits.parse::<f64>().ok().map(|d| d * 1_000.0).filter(|a| (0.0..=most).contains(a))?;
    Some(if is > 0.0 { is.round().max(1.0) as u32 } else { 0 })
}

/// (Regions) What a player notices of how small something may look, under the row that says it (@gnosarium-ux). The metres are those of a thing a metre across, as which every
/// smaller one counts. Whether time stands still far away goes by the range that follows from the angle.
pub fn range_says(angle: u32) -> String {
    let far = 1.0 / (f64::from(angle) / 1_000.0).to_radians().tan();
    match (angle, pe_seams::presence::Reach::of_angle(angle)) {
        (0, _) => "Everything is shown and moves for everybody, however far away. A large domain can get slow.".into(),
        (_, pe_seams::presence::Reach::Cells(_)) => format!(
            "What looks smaller than this isn't shown, and far from every player it stands still. Small things show up to {far:.0} m from you, larger ones farther."
        ),
        _ => format!(
            "What looks smaller than this isn't shown. Small things show up to {far:.0} m from you, larger ones farther. The whole domain moves for everybody, so a large one can get slow."
        ),
    }
}
/// (Regions) While things that belong around the player are still on their way.
pub const COMING_SAYS: &str = "More is on its way.";
/// (The Private item) A recent player's row whose card came by the machine-wide ask (@fable-reviewer's Q3): this player
/// is invited, or a friend. The card doesn't say which.
pub const INVITED_SAYS: &str = "Open to you";
/// How a first friend gets into an invite only domain, on a row of its own (@fable-reviewer's 5: two players who have
/// never been together have no key to invite).
pub const PRIVATE_FIRST: &str =
    "Someone new: choose Anyone, have them join, choose Invite only again. They stay invited.";

/// (Q6) What the local switch does, under it: no rule obliges a member to serve (fable-reviewer).
pub const ANSWERS_SAYS: &str = "This PC serves players who browse";
/// The most characters a line under the page's rows takes before the page cuts it with an ellipsis (pe-render's
/// page_list: 20 px text over a 1120 px page).
const LINE_CHARS: usize = 100;

/// `text` in lines of at most `max` characters, broken between words (a longer word gets a line of its own).
pub(crate) fn wrapped(text: &str, max: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(l) if l.chars().count() + 1 + word.chars().count() <= max => {
                l.push(' ');
                l.push_str(word);
            }
            _ => lines.push(word.to_string()),
        }
    }
    lines
}

/// (Q6) The served-copy lines the page shows at most.
pub const SERVED_ROWS: usize = 3;

/// How long ago `then` was at `now` (Unix seconds), in a player's words.
pub(crate) fn ago(now: u64, then: u64) -> String {
    match now.saturating_sub(then) {
        s if s < 60 => "just now".into(),
        s if s < 3600 => format!("{} min ago", s / 60),
        s if s < 86_400 => format!("{} h ago", s / 3600),
        s => format!("{} days ago", s / 86_400),
    }
}

/// The slots a page hands out before it starts over (each list's ids span this many).
const SLOTS: u32 = 0xb80;
const MAX_CATALOGUE: usize = crate::session::MAX_DOMAINS
    + Shipped::ALL.len()
    + 2 * MAX_VERSIONS
    + MAX_JOINS
    + pe_world::components::MAX_INVITED
    + crate::recent::MAX_RECENT
    + crate::browse::MAX_FAVOURITES
    + crate::browse::MAX_LAN;
const _: () = assert!(MAX_CATALOGUE < SLOTS as usize);
/// The longest address typed or pasted.
pub const MAX_TYPED: usize = 64;

/// What the page reads each frame besides its own state.
pub struct Ctx<'a> {
    pub listing: Option<&'a Listing>,
    /// This session's world's access settings now (joinable, the network level, browsable), if it has an Access
    /// row; with each one's last change's result.
    pub access: Option<crate::address::AccessNow>,
    pub access_status: crate::address::AccessStatus,
    /// (Regions) Whether this game has domains that aren't there whole for everybody, and whether something that belongs around the
    /// player is still on its way.
    pub ranges: bool,
    pub coming: bool,
    /// (Regions) What stands on top as long as a script that somebody couldn't build keeps them apart ([`crate::own_version`]).
    pub own_version: Option<crate::own_version::Shown>,
    /// This session is the player's home (the Browsable row says it is their inventory).
    pub home: bool,
    /// The temporary courtyard of a safe-mode run, where entering home would just start it over.
    pub in_safe: bool,
    /// The home's own network level, which it opens at next time; another admin's change here doesn't move it.
    pub own_reach: Option<Reach>,
    pub label: &'a str,
    pub shipped: Option<Shipped>,
    /// The saved version that is open here, if one is.
    pub version: Option<Version>,
    /// A swap under way (no joins then), and the last failure.
    pub busy: bool,
    pub failure: Option<String>,
    /// The plain page's buttons for this session (New session, Cancel), with their status lines.
    pub session_buttons: Vec<Button>,
    pub session_lines: Vec<String>,
    pub now_unix: u64,
    /// The page is drawn in the window, which has a keyboard: the address box can take it.
    pub keyboard: bool,
    /// (B7) The domains connected in the background, oldest first, and whether another may be connected now (fewer
    /// than [`crate::session::MAX_DOMAINS`] in all).
    pub connected: Vec<crate::session::Connected>,
    pub connect_room: bool,
    /// (Q10) How far behind this machine runs the present domain, while the indicator's rule shows it
    /// ([`crate::session::View::behind_s`]).
    pub behind_s: Option<u32>,
    /// Who may lose touch with the others if this machine leaves the present domain now ([`crate::unlinked`]).
    pub unlinked: crate::unlinked::Unlinked,
    /// (B7) The present domain's line, which a row's card may name.
    pub here_line: Option<[u8; 32]>,
    /// How far the present domain's tower game is, on the machine that opened it (crate::session::View::install).
    pub install: Option<crate::tower::Install>,
    /// Whether the present domain has its scripts held back.
    pub held: Held,
    /// (Q6) Whether this machine answers browse requests (crate::serve::answers), and the newest copies taken from it
    /// with how many lines its log holds.
    pub answers: bool,
    pub served: (Vec<crate::serve::Served>, usize),
    /// (The Private item) This domain's invited keys, as last read (shown "Player 1a2b": names aren't unique).
    pub invited: Vec<MemberKey>,
    /// This domain's scripts as [`crate::scripts_page`] shows them, where there is one that takes edits.
    pub scripts: Option<ListSpec>,
    /// Two histories that wait for an admin, or are being joined ([`crate::joining::Question::texts`]).
    pub joins: Vec<(Matter, crate::joining::Text)>,
    /// The place that is put back, or looked at for that.
    pub back: Option<(Version, crate::put_back::Step)>,
    /// The agreed table of roles, while the session has one.
    pub gov: Option<crate::people_page::Gov>,
    /// How this player's own request to the admins stands.
    pub mine: crate::asking::Mine,
}

/// `what` a second press does, and whom it may cut off from the others ([`crate::unlinked`]).
pub(crate) fn and_who(what: String, who: &crate::unlinked::Unlinked) -> String {
    match crate::unlinked::warning(who) {
        Some(w) => format!("{what}. {w}"),
        None => what,
    }
}

/// (Q10) A domain's row figure: "4 s behind" (@fable-reviewer's text, ruled by @coordinator-opus), before the row's
/// own detail.
fn with_behind(behind_s: Option<u32>, detail: String) -> String {
    match (behind_s, detail.is_empty()) {
        (Some(n), true) => format!("{n} s behind"),
        (Some(n), false) => format!("{n} s behind · {detail}"),
        (None, _) => detail,
    }
}

/// What a press asks the menu to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Join the domain at this address, its card carrying this key if one was saved. A name is looked up by the
    /// session manager, off the frame thread.
    Join(crate::address::Target, Option<MemberKey>),
    /// (B7) Connect to it in the background, staying where the player is.
    Connect(crate::address::Target, Option<MemberKey>),
    /// (B7) Leave the connected domain with this id.
    Disconnect(u32),
    /// (B7, E2) Be present in the connected domain with this id, once it is ready.
    Enter(u32),
    /// Reopen the saved home using the same route as Inventory.
    EnterHome,
    /// Open the home, or reopen it, with its scripts held back.
    WithoutScripts,
    /// Start the present domain's scripts, which are held back (an admin's edit).
    StartScripts,
    /// (Regions) Leave one's own version, which is saved first, and join the others again.
    JoinAgain,
    /// Leave this domain for a world that comes with the game.
    Open(Shipped),
    /// Leave this domain for a saved version of one, which opens as a session of its own.
    OpenSaved(Version),
    /// Delete a saved version for good.
    DeleteSaved(Version),
    /// Delete what is kept for a merge later.
    DeleteLog(std::path::PathBuf),
    /// A press on the card of two histories.
    Joining(Matter, Press),
    /// What putting this version's place back would change.
    PutBack(Version),
    StopPutBack(Version),
    /// (E2) Call off the Enter that waits for its domain.
    StayHere,
    /// (Q6) Browse the domain at this address without joining it: its card is asked first, and its key must be this
    /// one if one is known; the name is what the page called it.
    Browse(crate::address::Target, Option<MemberKey>, String),
    /// Whether players may join (an admin's edit).
    SetJoinable(bool),
    /// How far joins and browsing reach (an admin's edit).
    SetReach(Reach),
    /// (Q6) Turn browsing without joining on or off (an admin's edit).
    SetBrowsable(bool),
    /// (Q6) Whether this machine answers browse requests (its own setting, nobody else's).
    SetAnswers(bool),
    /// (The Private item) Make this domain Private or not (an admin's edit).
    SetWho(Who),
    /// (Regions) How small something may look, for everybody (an admin's edit): thousandths of a degree.
    SetRange(u32),
    /// (The Private item) Put this key on the domain's invited list, or take it off (an admin's input).
    Invite(MemberKey),
    Uninvite(MemberKey),
    Favourite(Domain),
    AddFavourite(String),
    Forget(String),
    /// Forget one offline visit. Keep files, favourites and recent players.
    ForgetDomain(crate::domains::DomainId, u64),
    /// The player chose Join anyway after the key-changed warning: save the new key.
    TrustKey(String, MemberKey),
    /// Paste into the field (the clipboard or the paste file).
    Paste,
}

/// What a hold does once it is full ([`SessionsPage::held`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Filled {
    /// To one card, or to all that wait.
    Answer(Vec<Matter>, Answer),
    Back(Version),
}

/// One model for the atlas and its two utility pages. Find keeps its own address
/// field and contacts. Those rows name people and endpoints, not unique domains.
struct Catalogue {
    domains: Section,
    access: Vec<Section>,
    find: ListSpec,
}

/// The page (module doc).
pub struct SessionsPage {
    pane: u32,
    /// Who joins as what, or a page under it, in Access' place.
    roles: Option<crate::roles_page::RolesPage>,
    /// That page is on what this player may do, not on who joins as what.
    own: bool,
    can_enter_home: bool,
    /// [`Ctx::connect_room`], as last shown.
    connect_room: bool,
    local_starter: Option<Shipped>,
    pub(crate) directory: Vec<Button>,
    pub(crate) pager: crate::menu::Pager,
    shared: Arc<Mutex<ListPage>>,
    typed: TextField,
    /// The box for another angle, while it is open. It is the one that has the keyboard then.
    angle: Option<TextField>,
    /// The address box has the keyboard (the window's).
    focused: bool,
    message: Option<String>,
    /// A Join pressed once, and until when its second press joins.
    confirm: Option<(u32, u64)>,
    /// As [`Ctx::unlinked`], when last drawn.
    unlinked: crate::unlinked::Unlinked,
    /// The rows as last shown, each with its slot, so a press names what the player saw.
    favourites: Vec<(u32, Domain)>,
    recent: Vec<(u32, Domain)>,
    /// Stable slot for each invited key, including on subsequent pages.
    invited: Vec<(u32, MemberKey)>,
    lan: Vec<(u32, Domain)>,
    /// (B7) The connected domains as last shown, each with its slot.
    connected: Vec<(u32, crate::session::Connected)>,
    /// The saved versions as last shown, each with its slot.
    versions: Vec<(u32, Listed)>,
    /// What is kept for a merge beside them, the same.
    logs: Vec<(u32, crate::home::kept::Listed)>,
    /// Whose card has which slot, and the button that is held and how far, in percent.
    joins: Vec<(u32, Matter)>,
    /// Those that wait for a yes, and the button for all of them, if there are several.
    all: Option<(u32, Vec<Matter>)>,
    /// The version whose place a hold puts back now: the player has read what that changes.
    ready: Option<Version>,
    /// The one that is being put back.
    working: Option<Version>,
    fill: Option<(u32, u8)>,
    /// Each domain's slot, by its list and address, for the page's life.
    slots: std::collections::BTreeMap<Identity, u32>,
    /// Only enabled actions on the selected domain, refreshed on every draw.
    cards: Vec<(u32, Action)>,
}

/// The pe-render page, shared between the menu (which sets its spec) and the Gnomon (which draws it).
struct Shared(Arc<Mutex<ListPage>>);

impl PageView for Shared {
    fn size_m(&self) -> [f64; 2] {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).size_m()
    }
    fn image(&mut self, hover: Option<PageHit>, pressed: bool) -> Arc<pe_render::scene::OverlayImage> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).image(hover, pressed)
    }
    fn hit(&self, uv: [f64; 2]) -> Option<PageHit> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).hit(uv)
    }
}

impl Default for SessionsPage {
    fn default() -> Self {
        SessionsPage {
            pane: LIST,
            roles: None,
            own: false,
            can_enter_home: false,
            connect_room: true,
            local_starter: None,
            directory: Vec::new(),
            pager: Default::default(),
            shared: Arc::new(Mutex::new(ListPage::new(ListSpec::default(), 1.0))),
            typed: TextField::new(MAX_TYPED),
            angle: None,
            focused: false,
            message: None,
            confirm: None,
            unlinked: Default::default(),
            favourites: Vec::new(),
            recent: Vec::new(),
            invited: Vec::new(),
            lan: Vec::new(),
            connected: Vec::new(),
            versions: Vec::new(),
            logs: Vec::new(),
            joins: Vec::new(),
            all: None,
            ready: None,
            working: None,
            fill: None,
            slots: std::collections::BTreeMap::new(),
            cards: Vec::new(),
        }
    }
}

/// Whether a press is the page's.
pub fn owns(id: u32) -> bool {
    (BASE..LAST).contains(&id)
}

/// A ping as the page shows it: in buckets, so a round whose pings moved a little draws nothing new
/// (@shader-reviewer's M1 on f4ac4171).
pub fn ping_bucket(ms: u32) -> &'static str {
    match ms {
        0..10 => "under 10 ms",
        10..50 => "10-50 ms",
        50..150 => "50-150 ms",
        _ => "over 150 ms",
    }
}

/// (One endpoint) Where a LAN row's Join, Connect and Browse go: its own session on its machine, by its card's tag
/// (one machine can have several domains open, each a row: `crate::browse`). A favourite or a recent player is asked
/// by its address alone, and followed to wherever its player is.
fn lan_target(d: &Domain) -> Option<crate::address::Target> {
    Some(crate::address::Target::session(d.at?, d.tag))
}

fn detail(d: &Domain) -> String {
    let mut parts = Vec::new();
    if let Some((n, max)) = d.players {
        parts.push(if max > 0 { format!("{n} of {max} players") } else { format!("{n} players") });
    }
    if let Some(ms) = d.ping_ms {
        parts.push(ping_bucket(ms).to_string());
    }
    if let Some(why) = &d.not_joinable {
        parts.push(why.clone());
    }
    if parts.is_empty() { d.address.clone() } else { format!("{} · {}", d.address, parts.join(" · ")) }
}

/// A recent player's row text: the player.
pub fn player_text(d: &Domain) -> String {
    d.player.map_or_else(|| d.address.clone(), |k| crate::leave::capitalized(crate::leave::player(k)))
}

/// A recent player's detail: the domain its machine answers for now, and that domain's status; or why nothing answers.
pub fn player_detail(d: &Domain) -> String {
    if d.at.is_none() || d.label.is_empty() {
        return d.not_joinable.clone().unwrap_or_else(|| crate::browse::NOT_ANSWERING.into());
    }
    // Its card doesn't say where the player is, and nobody may join it: the row offers Browse alone.
    if d.browse_only() {
        return format!("{} can be browsed, not joined", d.label);
    }
    let mut parts = vec![format!("in {}", d.label)];
    if let Some((n, max)) = d.players {
        parts.push(if max > 0 { format!("{n} of {max} players") } else { format!("{n} players") });
    }
    if let Some(ms) = d.ping_ms {
        parts.push(ping_bucket(ms).to_string());
    }
    parts.push(d.not_joinable.clone().unwrap_or_else(|| "joinable".into()));
    if d.invited {
        parts.push(INVITED_SAYS.into());
    }
    parts.join(" · ")
}

impl SessionsPage {
    /// Forget the image drawn last, so that the next view draws its own at once instead of on another thread.
    #[cfg(test)]
    pub fn undrawn(&mut self) {
        self.shared = Arc::new(Mutex::new(ListPage::new(ListSpec::default(), 1.0)));
    }

    /// The page for the Gnomon, which applies the rig scale when it places the overlay.
    pub fn view(&mut self, ctx: &Ctx) -> Box<dyn PageView> {
        let spec = self.visible(ctx);
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).set(spec);
        Box::new(Shared(self.shared.clone()))
    }

    /// Exercise the columns for facts that have no live source yet, only in the eye-view fixture.
    #[cfg(all(test, debug_assertions))]
    pub fn sample_columns(&mut self, ctx: &Ctx) -> ListPage {
        let mut spec = self.spec(ctx);
        spec.sections.truncate(1);
        spec.field = None;
        let rows = &mut spec.sections[0].rows;
        rows.retain(|r| r.text == "Water Court" || r.text == "My Domain");
        let away = rows.iter_mut().find(|row| row.text == "Water Court").unwrap();
        away.marks =
            Some(DomainMarks { saved: Some(true), joined: Some(true), read_only: Some(true), friend_open: Some(true) });
        rows.push(Row {
            text: "Observatory".into(),
            marks: Some(DomainMarks { friend_open: Some(true), ..Default::default() }),
            buttons: vec![Button::new(0, "Join")],
            ..Default::default()
        });
        ListPage::new(spec, 1.0)
    }

    /// The slot of a domain in a list (`fav` or `lan`), the same for its whole life on the page.
    fn slot(&mut self, list: &str, address: &str) -> u32 {
        self.identify(Identity::Local(format!("{list} {address}")))
    }

    fn identify(&mut self, key: Identity) -> u32 {
        let next = self.slots.len() as u32;
        *self.slots.entry(key).or_insert(next)
    }

    /// The cards of [`crate::joining`], each a section with its buttons in the last row, and what a press does.
    fn join_cards(&mut self, ctx: &Ctx) -> (Vec<Section>, Vec<String>) {
        let cards: Vec<_> = ctx.joins.iter().take(MAX_JOINS).collect();
        self.joins = cards.iter().map(|(m, _)| (self.slot("join", &format!("{m:?}")), m.clone())).collect();
        let (mut sections, mut says) = (Vec::new(), Vec::new());
        // Those beyond the ones shown don't count: nobody has read them.
        let waits = |t: &crate::joining::Text| t.buttons.iter().any(|(p, _)| *p == Press::Says(Answer::Join));
        let all: Vec<Matter> = cards.iter().filter(|(_, t)| waits(t)).map(|(m, _)| m.clone()).collect();
        self.all = (all.len() > 1).then(|| (JOIN_ALL + self.slot("all", &format!("{all:?}")), all));
        if let Some((id, all)) = &self.all {
            let row = Row {
                text: format!("{} of these wait for a yes", all.len()),
                buttons: vec![Button { id: *id, label: "Join all".into(), enabled: !ctx.busy }],
                ..Default::default()
            };
            sections.push(Section { heading: "Before they are joined".into(), rows: vec![row], empty: String::new() });
        }
        for ((slot, _), (_, t)) in self.joins.iter().zip(cards) {
            let mut rows: Vec<Row> =
                t.rows.iter().map(|[a, b]| Row { text: a.clone(), detail: b.clone(), ..Default::default() }).collect();
            let button = |(press, label): &(Press, String)| {
                let n = JOIN_PRESSES.iter().position(|p| p == press)? as u32;
                Some(Button { id: JOINS + n * SLOTS + slot, label: label.clone(), enabled: !ctx.busy })
            };
            let buttons: Vec<Button> = t.buttons.iter().filter_map(button).collect();
            if !buttons.is_empty() {
                rows.push(Row { buttons, ..Default::default() });
            }
            sections.push(Section { heading: t.title.clone(), rows, empty: String::new() });
            if !t.note.is_empty() && !says.contains(&t.note) {
                says.push(t.note);
            }
        }
        (sections, says.iter().flat_map(|s| wrapped(s, LINE_CHARS)).collect())
    }

    /// The card and the press that `id` stands for.
    fn join_of(&self, id: u32) -> Option<(Matter, Press)> {
        let i = id.checked_sub(JOINS).filter(|_| id < VERSION_BACK)?;
        let matter = self.joins.iter().find(|(s, _)| *s == i % SLOTS)?.1.clone();
        Some((matter, JOIN_PRESSES[(i / SLOTS) as usize]))
    }

    /// What a hold of `id` answers once it is full; the other buttons of a card take a press.
    pub fn held(&self, id: u32) -> Option<Filled> {
        if let Some(v) = self.back_of(id) {
            return (self.ready == Some(v)).then_some(Filled::Back(v));
        }
        if let Some((_, all)) = self.all.as_ref().filter(|(b, _)| *b == id) {
            return Some(Filled::Answer(all.clone(), Answer::Join));
        }
        match self.join_of(id)? {
            (m, Press::Says(a)) => Some(Filled::Answer(vec![m], a)),
            _ => None,
        }
    }

    /// The version whose **Put back** `id` is.
    fn back_of(&self, id: u32) -> Option<Version> {
        let i = id.checked_sub(VERSION_BACK).filter(|_| id < JOIN_ALL)?;
        self.versions.iter().find(|(s, _)| *s == i).map(|(_, l)| l.version)
    }

    /// The button that is held, and how far in percent.
    pub fn set_fill(&mut self, fill: Option<(u32, u8)>) {
        self.fill = fill;
    }

    fn join_button(&self, id: u32, enabled: bool, anyway: bool, now: u64) -> Button {
        let asked = self.confirm.is_some_and(|(c, until)| c == id && now <= until);
        let label = if asked {
            "Press again"
        } else if anyway {
            "Join anyway"
        } else {
            "Join"
        };
        Button { id, label: label.into(), enabled }
    }

    /// (Q6) A row's Browse: on while its card says browsable and it answered from an address, off for a favourite whose
    /// key changed (a browse pins the card's key).
    fn browse_button(id: u32, d: &Domain) -> Button {
        Button { id, label: "Browse".into(), enabled: d.browsable && d.at.is_some() && !d.key_changed }
    }

    /// (B7) A row's Connect: on for a domain that can be joined, with room for another, and no swap under way.
    fn connect_button(id: u32, joinable: bool, ctx: &Ctx) -> Button {
        Button { id, label: "Connect".into(), enabled: joinable && ctx.connect_room && !ctx.busy }
    }

    /// (B7, E2) A connected domain's Enter, off during a swap; Stay here while it waits for the domain to be ready.
    fn enter_button(slot: u32, c: &crate::session::Connected, ctx: &Ctx) -> Button {
        let label = if c.entering { "Stay here" } else { "Enter" };
        Button { id: ENTER + slot, label: label.into(), enabled: !ctx.busy }
    }

    /// (B7) A row's Join and Connect, or, for a domain the player is in already (the line its card names), what
    /// stands in for them: "You're here" for the present one; Enter (its connected row's) and "Connected" for a
    /// connected one, or "Connecting" while its world is still coming in.
    fn join_buttons(&self, d: &Domain, join: Button, connect: Button, ctx: &Ctx) -> [Button; 2] {
        let off = |id: u32, label: &str| Button { id, label: label.into(), enabled: false };
        match d.line {
            Some(l) if ctx.here_line == Some(l) => [off(join.id, "You're here"), off(connect.id, "Connect")],
            Some(l) => match self.connected.iter().find(|(_, c)| c.line.is_some_and(|x| x.0.0 == l)) {
                Some((i, c)) => {
                    let label = if c.ready { "Connected" } else { "Connecting" };
                    [Self::enter_button(*i, c, ctx), off(connect.id, label)]
                }
                None => [join, connect],
            },
            None => [join, connect],
        }
    }

    /// The worlds that come with the game ([`crate::shipped`]), always there, each with Open, which asks first.
    fn shipped_rows(&self, ctx: &Ctx) -> Vec<Row> {
        let row = |(i, w): (usize, Shipped)| {
            let id = OPEN + i as u32;
            let asked = self.confirm.is_some_and(|(c, until)| c == id && ctx.now_unix <= until);
            let label = if asked {
                "Press again"
            } else if ctx.shipped == Some(w) {
                "Start over"
            } else {
                "Open"
            };
            Row {
                text: w.name().into(),
                detail: match (w, ctx.install.as_ref().and_then(crate::tower::Install::line)) {
                    (Shipped::TowerGame, Some(line)) => line,
                    _ => w.says().into(),
                },
                dim: false,
                marks: Some(DomainMarks { saved: Some(false), joined: Some(false), ..Default::default() }),
                buttons: vec![Button { id, label: label.into(), enabled: !ctx.busy }],
            }
        };
        Shipped::ALL.into_iter().enumerate().map(row).collect()
    }

    /// The saved versions beside the home, newest first, each with Open and Delete, which ask first. The one that is open
    /// is this domain's own row.
    fn version_rows(&self, ctx: &Ctx) -> Vec<Row> {
        let kept = ctx.listing.and_then(|l| l.kept.as_ref());
        let asked = |id: u32| self.confirm.is_some_and(|(c, until)| c == id && ctx.now_unix <= until);
        let row = |(i, v): &(u32, Listed)| {
            let (open, delete) = (VERSION_OPEN + i, VERSION_DELETE + i);
            // Without the people: they stand below.
            let whose =
                crate::home::versions::name(&crate::home::versions::About { people: Vec::new(), ..v.about.clone() });
            let label = if v.label.is_empty() { "A domain" } else { &v.label };
            let mut said: Vec<String> = Vec::new();
            if let Some((_, why)) = kept.filter(|k| k.0 == v.version) {
                said.push(format!("Couldn't be deleted: {why}"));
            }
            let health: Option<String> = match v.health {
                Health::Whole => None,
                Health::Hurt => Some("Part of it is damaged".into()),
                Health::Lost => Some("It can't be read".into()),
                Health::Newer => Some("Saved by a newer version of the game. Update to open it".into()),
            };
            said.extend(health);
            if v.about.whose == Whose::Own {
                use crate::home::apart::Later;
                let later = match v.later {
                    Later::Unsaid => None,
                    Later::Can => Some("Can be merged later"),
                    Later::WithTheirs => Some("Can be merged later, together with what an admin there has kept"),
                    Later::Lacks => Some("Can't be merged: some of what was done is missing"),
                    Later::CameAfter => {
                        Some("Can't be merged: your world began after the others were cut off from each other")
                    }
                    Later::Newer => Some("A newer version of the game can merge it"),
                    Later::Unreadable => Some("Can't be merged: what's needed for it is damaged"),
                };
                said.extend(later.map(String::from));
            }
            let who: Vec<String> = v.about.people.iter().map(|p| crate::player_name::dress(&p.1)).collect();
            if let Some((last, rest)) = who.split_last().filter(|_| v.about.whose == Whose::Others) {
                let and = if rest.is_empty() { String::new() } else { format!("{} and ", rest.join(", ")) };
                said.push(format!("With {and}{last}"));
            }
            if v.about.saved > 0 {
                said.push(ago(ctx.now_unix, v.about.saved));
            }
            said.push(crate::picture::bytes_text(v.bytes));
            if v.about.missing > 0 {
                said.push("Some pictures or files hadn't arrived".into());
            }
            Row {
                text: format!("{label}, {whose}"),
                detail: said.join(" / "),
                dim: matches!(v.health, Health::Lost | Health::Newer),
                marks: Some(DomainMarks { saved: Some(true), joined: Some(false), ..Default::default() }),
                buttons: vec![
                    Button {
                        id: open,
                        label: if asked(open) { "Press again" } else { "Open" }.into(),
                        enabled: !ctx.busy && !ctx.in_safe && matches!(v.health, Health::Whole | Health::Hurt),
                    },
                    Button {
                        id: delete,
                        label: if asked(delete) { "Press again" } else { "Delete" }.into(),
                        enabled: !ctx.busy,
                    },
                ],
            }
        };
        // One of a place can be put back where it is from, and says below how that goes.
        let of_a_place = |(i, v): &(u32, Listed)| {
            let mut rows = vec![row(&(*i, v.clone()))];
            if v.about.place.is_some() {
                let at = ctx.back.as_ref().filter(|(of, _)| *of == v.version).map(|(_, step)| step);
                let busy = ctx.back.as_ref().is_some_and(|(_, s)| crate::put_back::under_way(s));
                let whole = matches!(v.health, Health::Whole | Health::Hurt);
                let its = busy && at.is_some();
                let label = if its { "Stop" } else { "Put back" };
                // There is nothing to hold it for.
                let same = matches!(at, Some(crate::put_back::Step::Ready { back: 0, gone: 0, .. }));
                let enabled = its || !ctx.busy && !busy && whole && !same;
                rows[0].buttons.insert(1, Button { id: VERSION_BACK + i, label: label.into(), enabled });
                if let Some(step) = at {
                    let [text, detail] = crate::put_back::text(step);
                    rows.push(Row { text, detail, ..Default::default() });
                }
            }
            rows
        };
        self.versions.iter().flat_map(of_a_place).collect()
    }

    /// What is kept on this PC beside the versions, so that they can be merged later, each with whom it is for, its size and Delete, which asks first.
    fn log_rows(&self, ctx: &Ctx) -> Vec<Row> {
        let row = |(i, l): &(u32, crate::home::kept::Listed)| {
            let id = VERSION_DELETE + i;
            let asked = self.confirm.is_some_and(|(c, until)| c == id && ctx.now_unix <= until);
            let label = if l.label.is_empty() { "A domain" } else { &l.label };
            let who: Vec<String> = l.out.iter().map(|k| crate::leave::player(*k)).collect();
            let names = match who.split_last() {
                Some((last, [])) => last.clone(),
                Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
                None => "somebody".into(),
            };
            let were = if who.len() > 1 { "were" } else { "was" };
            use crate::home::kept::Why;
            let what = match l.why {
                Why::Unreadable => "It can't be read".into(),
                Why::Own => "Your game closed while you were cut off. This can be merged later".into(),
                Why::Open => format!("Kept because {names} {were} cut off when you left"),
                Why::Over => format!("Needed to merge what {names} did while cut off"),
            };
            let mut said = vec![what, crate::picture::bytes_text(l.bytes)];
            if l.written {
                said.push("Still being written".into());
            }
            Row {
                text: format!("{label}, kept for merging"),
                detail: said.join(" / "),
                dim: false,
                marks: Some(DomainMarks { saved: Some(true), joined: Some(false), ..Default::default() }),
                buttons: vec![Button {
                    id,
                    label: if asked { "Press again" } else { "Delete" }.into(),
                    enabled: !ctx.busy && !l.written,
                }],
            }
        };
        self.logs.iter().map(row).collect()
    }

    pub(crate) fn scroll(&mut self, at: f64) {
        self.confirm = None;
        self.focused = false;
        self.pager.scroll(at);
    }

    /// Whether the domain's scripts are what it shows.
    pub(crate) fn shows_scripts(&self) -> bool {
        self.pane == SCRIPTS
    }

    pub fn reset_pane(&mut self) {
        self.pane = LIST;
        self.pager = Default::default();
        self.focused = false;
        self.angle = None;
        self.confirm = None;
        self.roles = None;
    }

    // The list includes every domain once. Find and Access are tools for discovery and management.
    fn visible(&mut self, ctx: &Ctx) -> ListSpec {
        let Catalogue { domains, access, find: mut spec } = self.catalogue(ctx);
        // The catalogue assigns connection IDs before selection. Follow the same key when rows reorder.
        let mut keys = vec![LIST];
        keys.extend(self.connected.iter().map(|(slot, _)| SELECT + *slot));
        if !ctx.home && !self.connected.iter().any(|(_, c)| c.home) {
            keys.push(SAVED_HOME);
        }
        keys.extend(self.versions.iter().map(|(slot, _)| SELECT + *slot));
        keys.extend(self.logs.iter().map(|(slot, _)| SELECT + *slot));
        keys.extend(
            Shipped::ALL
                .into_iter()
                .filter(|w| Some(*w) != ctx.shipped)
                .map(|w| SELECT + self.slot("shipped", w.key())),
        );
        let mut domains = domains;
        self.add_timelines(ctx, &mut domains.rows, &mut keys, &mut spec.lines);
        if self
            .confirm
            .is_some_and(|(id, _)| (FORGET_DOMAIN..LAST).contains(&id) && !self.cards.iter().any(|(k, _)| *k == id))
        {
            self.confirm = None;
        }
        let scripts = self.pane == SCRIPTS && ctx.scripts.is_some();
        if self.pane != FIND && self.pane != ACCESS && !scripts && !keys.contains(&self.pane) {
            self.reset_pane();
        }
        self.directory.push(Button::new(FIND, "Find"));
        if ctx.access.is_some() || self.pane == ACCESS {
            self.directory.push(Button::new(ACCESS, "Access"));
        }
        if ctx.scripts.is_some() {
            self.directory.push(Button::new(SCRIPTS, "Scripts"));
        }
        for button in &mut self.directory {
            button.enabled = button.id != self.pane;
        }
        if let Some(s) = ctx.scripts.clone().filter(|_| scripts) {
            spec = s;
        } else if self.pane != FIND {
            spec.field = None;
            let table = ctx.gov.as_ref().filter(|_| self.pane == ACCESS);
            if let (Some(roles), Some((table, me, _))) = (&mut self.roles, table) {
                let page = if self.own && !table.is_admin(me) {
                    roles.own(table, *me, ctx.mine)
                } else {
                    roles.matrix(table, *me)
                };
                (spec.title, spec.sections) = (page.title, page.sections);
                spec.lines = page.lines.into_iter().chain(self.message.clone()).collect();
            } else if self.pane == ACCESS {
                spec.field = self.angle_field(ctx);
                spec.sections = access;
            } else {
                let mut selected = domains;
                let mut iter = keys.into_iter();
                let mut keep = false;
                selected.rows.retain(|r| {
                    if r.marks.is_some() {
                        keep = iter.next() == Some(self.pane);
                    }
                    keep
                });
                spec.sections = vec![selected];
            }
        }
        if self.pane == LIST {
            let (cards, says) = self.join_cards(ctx);
            spec.sections.splice(0..0, cards);
            spec.lines.splice(0..0, says);
            if let Some(shown) = &ctx.own_version {
                // By name first: a player's key isn't found any more once it is cut in two.
                let pieces = wrapped(&crate::player_name::dress(&shown.line), LINE_CHARS);
                let mut rows: Vec<Row> = pieces.into_iter().map(|text| Row { text, ..Default::default() }).collect();
                if shown.joins_again {
                    let again = Button::new(JOIN_AGAIN, "Leave and join again");
                    rows.push(Row { buttons: vec![again], ..Default::default() });
                }
                spec.sections.insert(0, Section { rows, ..Default::default() });
            }
        }
        spec.fill = self.fill;
        let ready = |s: &crate::put_back::Step| matches!(s, crate::put_back::Step::Ready { .. });
        self.ready = ctx.back.as_ref().filter(|(_, s)| ready(s)).map(|b| b.0);
        self.working = ctx.back.as_ref().filter(|(_, s)| crate::put_back::under_way(s)).map(|b| b.0);
        let its = self.ready.and_then(|v| self.versions.iter().find(|(_, l)| l.version == v));
        if its.is_some_and(|(slot, _)| self.pane == SELECT + slot) {
            spec.lines.splice(0..0, wrapped(crate::put_back::SAYS, LINE_CHARS));
        }
        spec = crate::player_name::dress_list(spec);
        spec.paged = self.pager.apply(&mut spec.sections, PREVIOUS, NEXT);
        // Cancellation and recovery stay reachable even when a join started from Find.
        if self.pane != LIST && (ctx.busy || ctx.failure.is_some()) {
            let rows = ctx
                .session_buttons
                .chunks(3)
                .map(|chunk| Row { buttons: chunk.to_vec(), ..Default::default() })
                .collect();
            spec.sections.insert(0, Section { rows, ..Default::default() });
        }
        spec
    }

    /// Build the complete list before choosing which pane to display.
    #[cfg(test)]
    fn spec(&mut self, ctx: &Ctx) -> ListSpec {
        let Catalogue { domains, access, find: mut spec } = self.catalogue(ctx);
        spec.sections.splice(0..0, std::iter::once(domains).chain(access));
        crate::player_name::dress_list(spec)
    }

    fn catalogue(&mut self, ctx: &Ctx) -> Catalogue {
        self.connect_room = ctx.connect_room;
        self.can_enter_home = !ctx.home && !ctx.in_safe && !ctx.busy && !ctx.connected.iter().any(|c| c.home);
        if self.local_starter != ctx.shipped {
            // Never carry an Open confirmation across a change to Start over, or vice versa.
            self.local_starter = ctx.shipped;
            if self.confirm.is_some_and(|(id, _)| (OPEN..OPEN_END).contains(&id)) {
                self.confirm = None;
                self.message = None;
            }
        }
        // Keep the old image while the worker draws. No hit or pending
        // confirmation may carry across to a recycled slot.
        self.cards.clear();
        if self.need_fresh_slots(ctx) {
            self.slots.clear();
            if self.pane >= SELECT {
                self.reset_pane();
            }
            self.confirm = None;
            self.shared.lock().unwrap_or_else(|e| e.into_inner()).invalidate_hits();
        }
        self.unlinked.clone_from(&ctx.unlinked);
        let now = ctx.now_unix;
        let mut sections = Vec::new();
        // (Regions) How far things are there, a section of its own.
        let mut distance = Vec::new();
        // This domain: its four access settings in the user's order (2026-12-22: "visibility (3 options), LAN toggle,
        // joinable toggle, and browsable toggle"), and the plain page's buttons. Each row shows its
        // own last change's result (@design-reviewer's L1), else what it does.
        let mut here = Vec::new();
        self.invited = ctx
            .invited
            .iter()
            .take(pe_world::components::MAX_INVITED)
            .map(|k| (self.slot("inv", &format!("{:?}", k.0)), *k))
            .collect();
        // Everybody else sees the settings, greyed.
        let admin = ctx.gov.as_ref().is_none_or(|(t, me, _)| crate::may::May::by(t, me).admin);
        if let Some(a) = ctx.access {
            if !admin {
                let role = ctx.gov.as_ref().and_then(|(t, me, _)| crate::roles_page::role_of(t, me));
                here.push(Row {
                    text: crate::may::ADMINS_ONLY.into(),
                    detail: format!("Your role here: {}", role.unwrap_or_default()),
                    buttons: vec![Button::new(MAY, "Your rights")],
                    ..Default::default()
                });
            }
            let pick = |base: u32, now: u32, labels: &[&str]| -> Vec<Button> {
                (0..)
                    .zip(labels)
                    .map(|(x, label)| Button {
                        id: base + x,
                        label: if x == now { format!("• {label}") } else { label.to_string() },
                        enabled: x != now && !ctx.busy && admin,
                    })
                    .collect()
            };
            let said = |s: &Option<String>, or: &str| s.clone().unwrap_or_else(|| or.into());
            let on_off = |b: bool| if b { "on" } else { "off" };
            // (The Private item) Who may join.
            let who = Who::ALL.iter().position(|w| *w == a.who).unwrap_or_default();
            here.push(Row {
                text: format!("Visibility: {}", a.who.label()),
                detail: said(&ctx.access_status.who, who_says(a.who)),
                marks: None,
                dim: false,
                buttons: pick(WHO, who as u32, &Who::ALL.map(Who::label)),
            });
            if let Some((table, ..)) = &ctx.gov {
                here.push(Row {
                    text: "Who joins as what".into(),
                    detail: crate::roles_page::joins_as(table),
                    buttons: vec![Button::new(JOINS_AS, "Open")],
                    ..Default::default()
                });
                here.push(crate::roles_page::stays_open(table, admin && !ctx.busy));
            }
            // While the home's own level differs (another admin changed it here), the row says so and the level here can
            // be pressed too, to keep it as the home's own (@design-reviewer).
            let own = ctx.own_reach.filter(|o| ctx.home && *o != a.reach);
            let lan = |r: Reach| on_off(r == Reach::Lan);
            let mut levels = pick(NET, u32::from(a.reach == Reach::Lan), &["Off", "On"]);
            if own.is_some() {
                levels.iter_mut().for_each(|b| b.enabled = !ctx.busy && admin);
            }
            here.push(Row {
                text: match own {
                    Some(o) => format!("{LAN_ONLY_ROW}: {} now, {} next time", lan(a.reach), lan(o)),
                    None => format!("{LAN_ONLY_ROW}: {}", lan(a.reach)),
                },
                detail: said(&ctx.access_status.reach, LAN_ONLY_SAYS),
                marks: None,
                dim: false,
                buttons: levels,
            });
            let join_says =
                if a.joinable { "Players can join at this machine's address" } else { "Nobody can join now" };
            here.push(Row {
                text: format!("Joinable: {}", on_off(a.joinable)),
                detail: said(&ctx.access_status.joinable, join_says),
                marks: None,
                dim: false,
                buttons: pick(JOIN, u32::from(a.joinable), &["Off", "On"]),
            });
            here.push(Row {
                text: format!("Browsable: {}", on_off(a.browsable)),
                detail: said(&ctx.access_status.browsable, if ctx.home { BROWSABLE_SAYS_HOME } else { BROWSABLE_SAYS }),
                marks: None,
                dim: false,
                buttons: pick(BROWSE, u32::from(a.browsable), &["Off", "On"]),
            });
            if ctx.ranges {
                let angle = a.range.unwrap_or(0);
                let now = ANGLES.iter().position(|d| *d == angle).map_or(u32::MAX, |k| k as u32);
                let says = if ctx.coming { COMING_SAYS.into() } else { range_says(angle) };
                let is = crate::address::angle_label(angle);
                let is = if angle == 0 { format!("{is} (everything)") } else { is };
                let mut buttons =
                    pick(RANGE, now, &ANGLES.map(crate::address::angle_label).each_ref().map(String::as_str));
                // Also where it is another one already: it can be changed.
                let label = if now == u32::MAX { "• Other…" } else { "Other…" };
                let enabled = !ctx.busy && admin && ctx.keyboard;
                buttons.push(Button { id: RANGE_OTHER, label: label.into(), enabled });
                distance.push(Row {
                    text: format!("{}: {is}", crate::address::RANGE_ROW),
                    buttons,
                    ..Default::default()
                });
                // It is too long for the place beside the buttons: two lines of their own.
                let mut lines = wrapped(&said(&ctx.access_status.range, &says), LINE_CHARS).into_iter();
                let (text, detail) = (lines.next().unwrap_or_default(), lines.collect::<Vec<_>>().join(" "));
                distance.push(Row { text, detail, dim: true, ..Default::default() });
            }
            // (Q6) This machine's own switch, and the copies taken from it (on this machine only).
            here.push(Row {
                text: format!("This machine answers browsing: {}", on_off(ctx.answers)),
                detail: ANSWERS_SAYS.into(),
                marks: None,
                dim: false,
                // Its own buttons: a local setting, not an edit, so a swap under way doesn't disable it
                // (@design-reviewer's Low: `pick` would).
                buttons: (0..2u32)
                    .map(|x| {
                        let label = ["Off", "On"][x as usize];
                        let now = u32::from(ctx.answers);
                        Button {
                            id: ANSWER + x,
                            label: if x == now { format!("• {label}") } else { label.into() },
                            enabled: x != now,
                        }
                    })
                    .collect(),
            });
            let (lines, all) = &ctx.served;
            if lines.is_empty() {
                here.push(Row {
                    text: "Copies taken from this machine: none".into(),
                    detail: String::new(),
                    marks: None,
                    dim: true,
                    buttons: Vec::new(),
                });
            }
            for (i, s) in lines.iter().enumerate() {
                let times = if s.count > 1 { format!(" ({} times)", s.count) } else { String::new() };
                let more = if i == 0 && *all > lines.len() {
                    format!(" · {} more", all - lines.len())
                } else {
                    String::new()
                };
                here.push(Row {
                    text: if i == 0 {
                        format!("Copies taken from this machine: {}{times}", s.name)
                    } else {
                        format!("{}{times}", s.name)
                    },
                    detail: format!("by {}, {}{more}", crate::leave::player(s.key), ago(now, s.last_unix_s)),
                    marks: None,
                    dim: false,
                    buttons: Vec::new(),
                });
            }
            // (The Private item) The invited, last, and only while an invitation makes a difference (@gnosarium-ux).
            if a.who == Who::Invited {
                here.push(Row {
                    text: PRIVATE_FIRST.into(),
                    detail: String::new(),
                    marks: None,
                    dim: true,
                    buttons: Vec::new(),
                });
            }
            for (i, k) in self.invited.iter().filter(|_| a.who != Who::Anyone) {
                here.push(Row {
                    text: format!("Invited: {}", crate::leave::capitalized(crate::leave::player(*k))),
                    detail: String::new(),
                    marks: None,
                    dim: false,
                    buttons: vec![Button { id: INV_REMOVE + *i, label: TAKE_BACK.into(), enabled: !ctx.busy && admin }],
                });
            }
        }
        // Keep the current session, the player's saved home and background connections together.
        // Home doubles as the inventory. A player who is there sees just one row for it.
        let mut domains = Vec::new();
        let mut actions = ctx.session_buttons.clone();
        let inventory =
            Button { id: crate::menu::Section::MyDomain.node(), label: "Inventory".into(), enabled: !ctx.busy };
        let home_connected = ctx.connected.iter().any(|d| d.home);
        let asked = self.confirm.is_some_and(|(id, until)| id == NO_SCRIPTS && now <= until);
        let without = match (asked, ctx.home) {
            (true, _) => "Press again to reopen",
            (_, true) => "Reopen without scripts",
            _ => "Open without scripts",
        };
        let without = Button { id: NO_SCRIPTS, label: without.into(), enabled: !ctx.busy && !ctx.in_safe };
        if let Held::Yes { may_start, .. } = ctx.held {
            let enabled = may_start && !ctx.busy;
            actions.insert(0, Button { id: START_SCRIPTS, label: "Start the scripts".into(), enabled });
        }
        if ctx.home {
            actions.extend([inventory.clone(), without.clone()]);
        }
        let mut starters = self.shipped_rows(ctx);
        if let Some(current) = ctx.shipped {
            let index = Shipped::ALL.iter().position(|&w| w == current).expect("every starter has a row");
            actions.extend(starters.remove(index).buttons);
        }
        let current = if ctx.home {
            "My Domain"
        } else if ctx.label.is_empty() {
            "Current domain"
        } else {
            ctx.label
        };
        domains.push(Row {
            text: current.into(),
            detail: if ctx.busy {
                "Changing domains".into()
            } else if ctx.shipped == Some(Shipped::TowerGame)
                && let Some(line) = ctx.install.as_ref().and_then(crate::tower::Install::line)
            {
                with_behind(ctx.behind_s, format!("Here / {line}"))
            } else if let Held::Yes { may_start, .. } = ctx.held {
                let line = match (ctx.home, may_start) {
                    (true, _) => "Scripts aren't running in this visit",
                    (_, true) => "Scripts aren't running here right now",
                    _ => "Scripts aren't running here right now, and only an admin can start them",
                };
                with_behind(ctx.behind_s, format!("Here / {line}"))
            } else {
                let here = if ctx.version.is_some() { "Here / Changes here are kept" } else { "Here" };
                with_behind(ctx.behind_s, here.into())
            },
            marks: Some(DomainMarks {
                joined: (!ctx.busy).then_some(true),
                saved: (!ctx.busy).then_some(ctx.home || ctx.version.is_some()),
                ..Default::default()
            }),
            dim: false,
            buttons: actions.drain(..actions.len().min(3)).collect(),
        });
        for group in actions.chunks(3) {
            domains.push(Row {
                text: String::new(),
                detail: String::new(),
                marks: None,
                dim: false,
                buttons: group.to_vec(),
            });
        }
        // (B7) The domains connected in the background, while there are any.
        self.connected = ctx
            .connected
            .iter()
            // The installed home and the background list are sampled separately during travel.
            .filter(|c| !(ctx.home && c.home))
            .map(|c| (self.slot("con", &c.id.to_string()), c.clone()))
            .collect();
        if !self.connected.is_empty() {
            let rows = self.connected.iter().flat_map(|&(i, ref c)| {
                let asked = self.confirm.is_some_and(|(id, until)| id == DISCONNECT + i && now <= until);
                let row = Row {
                    text: if c.home { "My Domain".into() } else { c.label.clone() },
                    detail: if c.ready && c.entering {
                        with_behind(c.behind_s, "It's catching up: you'll enter it soon".into())
                    } else if c.ready {
                        with_behind(c.behind_s, "Connected in the background".into())
                    } else if c.entering {
                        "Connecting: you'll enter it once its world is in".into()
                    } else {
                        "Connecting: its world is still coming in".into()
                    },
                    marks: Some(DomainMarks { joined: Some(c.ready), saved: Some(c.home), ..Default::default() }),
                    dim: false,
                    buttons: {
                        let mut buttons = vec![
                            Self::enter_button(i, c, ctx),
                            Button {
                                id: DISCONNECT + i,
                                label: if asked { "Press again" } else { "Disconnect" }.into(),
                                enabled: !ctx.busy,
                            },
                        ];
                        if c.home {
                            buttons.push(inventory.clone());
                        }
                        buttons
                    },
                };
                // A row holds three buttons.
                let more = c.home.then(|| Row { buttons: vec![without.clone()], ..Default::default() });
                std::iter::once(row).chain(more)
            });
            domains.extend(rows);
        }
        // The home is the only independently identified saved domain today. When the
        // catalogue grows, merge by domain identity before paging, never by name or address.
        if !ctx.home && !home_connected {
            domains.push(Row {
                text: "My Domain".into(),
                marks: Some(DomainMarks { saved: Some(true), joined: Some(false), ..Default::default() }),
                buttons: vec![
                    Button {
                        id: ENTER_HOME,
                        label: if ctx.in_safe { "Safe mode" } else { "Enter" }.into(),
                        enabled: self.can_enter_home,
                    },
                    inventory,
                    without,
                ],
                ..Default::default()
            });
        }
        self.versions = (ctx.listing.map_or(&[][..], |l| &l.saved).iter())
            .filter(|v| ctx.version != Some(v.version))
            .take(MAX_VERSIONS)
            .map(|v| (self.slot("version", &format!("{:?}", v.version)), v.clone()))
            .collect();
        self.logs = (ctx.listing.map_or(&[][..], |l| &l.logs).iter())
            .take(MAX_VERSIONS)
            .map(|l| (self.slot("log", &l.dir.to_string_lossy()), l.clone()))
            .collect();
        domains.extend(self.version_rows(ctx));
        domains.extend(self.log_rows(ctx));
        domains.extend(starters);
        let domains = Section { rows: domains, ..Default::default() };
        let mut access =
            vec![Section { heading: "Access".into(), rows: here, empty: "No access settings in this domain.".into() }];
        if !distance.is_empty() {
            access.push(Section { heading: "Distance".into(), rows: distance, ..Default::default() });
        }
        let fallback = Listing::default();
        let listing = ctx.listing.unwrap_or(&fallback);
        // The players you've been with (U3 a, 11-30): wherever each is now, joined through that player's machine.
        self.recent = (listing.recent.iter().take(crate::recent::MAX_RECENT))
            .map(|d| (self.slot("rec", &d.player.map_or_else(String::new, |k| format!("{:?}", k.0))), d.clone()))
            .collect();
        let rec_rows = self
            .recent
            .iter()
            .map(|&(i, ref d)| Row {
                text: player_text(d),
                detail: player_detail(d),
                marks: None,
                dim: d.not_joinable.is_some(),
                buttons: {
                    let joinable = d.at.is_some() && d.not_joinable.is_none();
                    let join = self.join_button(REC_JOIN + i, !ctx.busy && joinable, false, now);
                    let [a, b] = self.join_buttons(d, join, Self::connect_button(REC_CONNECT + i, joinable, ctx), ctx);
                    let save = Button { id: REC_SAVE + i, label: "Save".into(), enabled: d.at.is_some() };
                    let mut buttons = vec![a, b, Self::browse_button(REC_BROWSE + i, d), save];
                    // (The Private item) Invite this player to the present domain, or take the invite back.
                    if ctx.access.is_some()
                        && let Some(k) = d.player
                    {
                        let label = if ctx.invited.contains(&k) { TAKE_BACK } else { "Invite" };
                        buttons.push(Button { id: REC_INVITE + i, label: label.into(), enabled: !ctx.busy && admin });
                    }
                    buttons
                },
            })
            .collect();
        sections.push(Section {
            heading: "Players you've been with".into(),
            rows: rec_rows,
            empty: "Players you've been in a domain with show here, with where each is now".into(),
        });
        self.favourites = listing
            .favourites
            .iter()
            .take(crate::browse::MAX_FAVOURITES)
            .map(|d| (self.slot("fav", &d.address), d.clone()))
            .collect();
        // (One endpoint) A machine's domains share its address: each is its own row by its session's tag.
        self.lan = listing
            .lan
            .iter()
            .take(crate::browse::MAX_LAN)
            .map(|d| (self.slot("lan", &format!("{} {:?}", d.address, d.tag)), d.clone()))
            .collect();
        let fav_rows = self
            .favourites
            .iter()
            .map(|&(i, ref d)| Row {
                text: if d.key_changed { format!("{} (its key changed)", d.label) } else { d.label.clone() },
                detail: detail(d),
                marks: None,
                dim: d.not_joinable.is_some(),
                buttons: {
                    let join = self.join_button(
                        FAV_JOIN + i,
                        !ctx.busy && (d.not_joinable.is_none() || d.key_changed && d.at.is_some()),
                        d.key_changed,
                        now,
                    );
                    let connect = Self::connect_button(FAV_CONNECT + i, d.not_joinable.is_none(), ctx);
                    let [a, b] = self.join_buttons(d, join, connect, ctx);
                    vec![a, b, Self::browse_button(FAV_BROWSE + i, d), Button::new(FAV_FORGET + i, "Forget")]
                },
            })
            .collect();
        sections.push(Section {
            heading: "Favourites".into(),
            rows: fav_rows,
            empty: "No favourites yet: add an address below, or save one from the LAN".into(),
        });
        let lan_rows = self
            .lan
            .iter()
            .map(|&(i, ref d)| Row {
                text: d.label.clone(),
                detail: detail(d),
                marks: None,
                dim: d.not_joinable.is_some(),
                buttons: {
                    let join = self.join_button(LAN_JOIN + i, !ctx.busy && d.not_joinable.is_none(), false, now);
                    let connect = Self::connect_button(LAN_CONNECT + i, d.not_joinable.is_none(), ctx);
                    let [a, b] = self.join_buttons(d, join, connect, ctx);
                    vec![a, b, Self::browse_button(LAN_BROWSE + i, d), Button::new(LAN_SAVE + i, "Save")]
                },
            })
            .collect();
        sections.push(Section {
            heading: "On this network".into(),
            rows: lan_rows,
            empty: "Looking for domains on this network…".into(),
        });
        // Syntax only, since this runs every frame: a lookup here took 5.3 s a frame in the live v0.1.1 test.
        let valid = crate::address::parse_target(self.typed.text()).is_ok();
        let field = Field {
            label: "Join by address".into(),
            text: self.typed.text().into(),
            caret: self.typed.caret(),
            placeholder: "192.168.1.20 or sam-pc:24642".into(),
            buttons: vec![
                self.join_button(JOIN_TYPED, valid && !ctx.busy, false, now),
                Self::connect_button(CONNECT_TYPED, valid, ctx),
                Button { id: BROWSE_TYPED, label: "Browse".into(), enabled: valid },
                Button { id: ADD, label: "Save".into(), enabled: valid },
                Button { id: CLEAR_TYPED, label: "Clear".into(), enabled: !self.typed.text().is_empty() },
                Button { id: PASTE, label: "Paste".into(), enabled: true },
            ],
            id: ctx.keyboard.then_some(FIELD),
            focused: self.focused && ctx.keyboard,
        };
        // The fallback page already includes the failure. Show its wrapped form
        // once, in place of routine status until the player dismisses it.
        let mut lines = if let Some(f) = &ctx.failure {
            wrapped(&crate::player_name::dress(f), LINE_CHARS)
        } else {
            ctx.session_lines.clone()
        };

        if let Some(m) = &self.message {
            lines.extend(wrapped(&crate::player_name::dress(m), LINE_CHARS));
        }
        let find = ListSpec {
            paged: false,
            tabs: Vec::new(),
            title: "Domains".into(),
            sections,
            field: Some(field),
            keypad: false,
            lines,
            fill: None,
            roomy: false,
        };
        Catalogue { domains, access, find }
    }

    /// The box for another angle, while it is open.
    fn angle_field(&self, ctx: &Ctx) -> Option<Field> {
        let text = self.angle.as_ref().filter(|_| ctx.access.is_some() && ctx.ranges)?;
        let set = Button { id: RANGE_SET, label: "Set".into(), enabled: angle_of(text.text()).is_some() && !ctx.busy };
        Some(Field {
            label: "Angle in degrees".into(),
            text: text.text().into(),
            caret: text.caret(),
            placeholder: "1".into(),
            buttons: vec![
                set,
                Button { id: CLEAR_TYPED, label: "Clear".into(), enabled: !text.text().is_empty() },
                Button { id: PASTE, label: "Paste".into(), enabled: true },
            ],
            id: ctx.keyboard.then_some(FIELD),
            focused: self.focused && ctx.keyboard,
        })
    }

    /// The box that has the keyboard, or gets it.
    fn text_box(&mut self) -> &mut TextField {
        self.angle.as_mut().unwrap_or(&mut self.typed)
    }

    /// A press of `id` on the pages of roles ([`crate::roles_page::owns`]): the change to sign, if it asks for one.
    pub fn press_roles(&mut self, id: u32, gov: Option<&crate::people_page::Gov>, fresh: u32) -> Option<Change> {
        self.message = None;
        if let Some(change) = crate::roles_page::stays_open_pressed(id) {
            return Some(change);
        }
        let roles = self.roles.as_mut()?;
        if roles.leaves(id) {
            self.roles = None;
            self.pager = Default::default();
            return None;
        }
        roles.press(id, &gov?.0, None, fresh)
    }

    /// The player pressed `id` (one of the page's): what the menu is to do, if anything.
    pub fn press(&mut self, id: u32, now_unix: u64) -> Option<Action> {
        // The box and its own buttons keep the keyboard; any other press lets go.
        self.focused =
            matches!(id, FIELD | JOIN_TYPED | CONNECT_TYPED | BROWSE_TYPED | ADD | CLEAR_TYPED | PASTE | RANGE_SET)
                && (self.focused || id == FIELD);
        let asked = self.confirm.take().is_some_and(|(c, until)| c == id && now_unix <= until);
        let ask_first = |s: &mut Self| {
            s.confirm = Some((id, now_unix + 10));
            let what = if s.connect_room {
                "Press again to join: you leave this domain once you're in that one".into()
            } else {
                let n = crate::session::MAX_DOMAINS;
                format!("Press again to join: you're in {n} domains, so you leave this one first")
            };
            s.message = Some(and_who(what, &s.unlinked));
            None
        };
        match id {
            i if (CARD_JOIN..LAST).contains(&i) => {
                let action = &self.cards.iter().find(|(key, _)| *key == i)?.1;
                if matches!(action, Action::Join(..)) && !asked {
                    return ask_first(self);
                }
                if matches!(action, Action::ForgetDomain(..)) && !asked {
                    self.confirm = Some((id, now_unix + 10));
                    return None;
                }
                Some(action.clone())
            }
            ENTER_HOME if self.pane == SAVED_HOME && self.can_enter_home => Some(Action::EnterHome),
            NO_SCRIPTS if asked => Some(Action::WithoutScripts),
            NO_SCRIPTS => {
                self.confirm = Some((id, now_unix + 10));
                self.message = Some(
                    "Everything is there, but no script runs. For taking out a script that breaks your domain.".into(),
                );
                None
            }
            START_SCRIPTS => Some(Action::StartScripts),
            JOIN_AGAIN => Some(Action::JoinAgain),
            i if navigation(i) => {
                if matches!(i, PREVIOUS | NEXT) {
                    self.pager.turn(i == NEXT);
                } else {
                    self.pane = i;
                    self.angle = None;
                    self.pager = Default::default();
                    self.roles = None;
                }
                self.message = None;
                None
            }
            JOINS_AS | MAY => {
                (self.roles, self.pager) = (Some(Default::default()), Default::default());
                self.own = id == MAY;
                self.message = None;
                None
            }
            FIELD => None,
            PASTE => Some(Action::Paste),
            CLEAR_TYPED => {
                self.text_box().set("");
                None
            }
            RANGE_OTHER => {
                self.angle = Some(TextField::new(MAX_ANGLE));
                (self.focused, self.message) = (true, Some(AN_ANGLE.into()));
                None
            }
            RANGE_SET => {
                let to = self.angle.as_ref().and_then(|t| angle_of(t.text()));
                match to {
                    Some(m) => {
                        (self.angle, self.focused, self.message) = (None, false, None);
                        Some(Action::SetRange(m))
                    }
                    None => {
                        self.message = Some(NO_ANGLE.into());
                        None
                    }
                }
            }
            v if v == JOIN || v == JOIN + 1 => Some(Action::SetJoinable(v == JOIN + 1)),
            v if v == NET || v == NET + 1 => Some(Action::SetReach(if v == NET { Reach::Anyone } else { Reach::Lan })),
            v if v == BROWSE || v == BROWSE + 1 => Some(Action::SetBrowsable(v == BROWSE + 1)),
            v if (WHO..WHO + 3).contains(&v) => Some(Action::SetWho(Who::ALL[(v - WHO) as usize])),
            v if (RANGE..RANGE + ANGLES.len() as u32).contains(&v) => {
                (self.angle, self.message) = (None, None);
                Some(Action::SetRange(ANGLES[(v - RANGE) as usize]))
            }
            i if (INV_REMOVE..INV_REMOVE + SLOTS).contains(&i) => {
                self.invited.iter().find(|(slot, _)| *slot == i - INV_REMOVE).map(|(_, k)| Action::Uninvite(*k))
            }
            i if (REC_INVITE..REC_INVITE + SLOTS).contains(&i) => {
                let k = self.recent.iter().find(|(s, _)| *s == i - REC_INVITE)?.1.player?;
                Some(if self.invited.iter().any(|(_, key)| *key == k) {
                    Action::Uninvite(k)
                } else {
                    Action::Invite(k)
                })
            }
            v if v == ANSWER || v == ANSWER + 1 => Some(Action::SetAnswers(v == ANSWER + 1)),
            JOIN_TYPED => match crate::address::parse_target(self.typed.text()) {
                Ok(a) if asked => Some(Action::Join(a, None)),
                Ok(_) => ask_first(self),
                Err(e) => {
                    self.message = Some(e);
                    None
                }
            },
            CONNECT_TYPED => match crate::address::parse_target(self.typed.text()) {
                Ok(a) => Some(Action::Connect(a, None)),
                Err(e) => {
                    self.message = Some(e);
                    None
                }
            },
            BROWSE_TYPED => match crate::address::parse_target(self.typed.text()) {
                Ok(a) => Some(Action::Browse(a, None, self.typed.text().trim().to_string())),
                Err(e) => {
                    self.message = Some(e);
                    None
                }
            },
            ADD => Some(Action::AddFavourite(self.typed.text().trim().to_string())),
            // (Q6) A row's Browse: its card's address and key, as its Connect's.
            i if (FAV_BROWSE..FAV_BROWSE + SLOTS).contains(&i) => {
                let d = self.favourites.iter().find(|(s, _)| *s == i - FAV_BROWSE)?.1.clone();
                d.browsable.then_some(())?;
                Some(Action::Browse(d.at?.into(), d.key, d.label))
            }
            i if (LAN_BROWSE..LAN_BROWSE + SLOTS).contains(&i) => {
                let d = self.lan.iter().find(|(s, _)| *s == i - LAN_BROWSE)?.1.clone();
                d.browsable.then_some(())?;
                Some(Action::Browse(lan_target(&d)?, d.key, d.label))
            }
            i if (REC_BROWSE..REC_BROWSE + SLOTS).contains(&i) => {
                let d = self.recent.iter().find(|(s, _)| *s == i - REC_BROWSE)?.1.clone();
                d.browsable.then_some(())?;
                Some(Action::Browse(d.at?.into(), d.key, d.label))
            }
            i if (FAV_CONNECT..FAV_CONNECT + SLOTS).contains(&i) => {
                let d = self.favourites.iter().find(|(s, _)| *s == i - FAV_CONNECT)?.1.clone();
                let a =
                    d.at.map(crate::address::Target::At).or_else(|| crate::address::parse_target(&d.address).ok())?;
                Some(Action::Connect(a, d.key))
            }
            i if (LAN_CONNECT..LAN_CONNECT + SLOTS).contains(&i) => {
                let d = self.lan.iter().find(|(s, _)| *s == i - LAN_CONNECT)?.1.clone();
                Some(Action::Connect(lan_target(&d)?, d.key))
            }
            i if (REC_CONNECT..REC_CONNECT + SLOTS).contains(&i) => {
                let d = self.recent.iter().find(|(s, _)| *s == i - REC_CONNECT)?.1.clone();
                Some(Action::Connect(d.at?.into(), d.key))
            }
            i if (ENTER..ENTER + SLOTS).contains(&i) => {
                let c = &self.connected.iter().find(|(s, _)| *s == i - ENTER)?.1;
                Some(if c.entering { Action::StayHere } else { Action::Enter(c.id) })
            }
            i if (DISCONNECT..DISCONNECT + SLOTS).contains(&i) => {
                let c = self.connected.iter().find(|(s, _)| *s == i - DISCONNECT)?.1.clone();
                if asked {
                    return Some(Action::Disconnect(c.id));
                }
                self.confirm = Some((id, now_unix + 10));
                self.message = Some(and_who(format!("Press again to disconnect: you leave {}", c.label), &c.unlinked));
                None
            }
            i if (FAV_JOIN..FAV_JOIN + SLOTS).contains(&i) => {
                let d = self.favourites.iter().find(|(s, _)| *s == i - FAV_JOIN)?.1.clone();
                if !asked {
                    return ask_first(self);
                }
                if d.key_changed
                    && let Some(k) = d.key
                {
                    return Some(Action::TrustKey(d.address, k));
                }
                let a =
                    d.at.map(crate::address::Target::At).or_else(|| crate::address::parse_target(&d.address).ok())?;
                Some(Action::Join(a, d.key))
            }
            i if (FAV_FORGET..FAV_FORGET + SLOTS).contains(&i) => self
                .favourites
                .iter()
                .find(|(s, _)| *s == i - FAV_FORGET)
                .map(|(_, d)| Action::Forget(d.address.clone())),
            i if (LAN_JOIN..LAN_JOIN + SLOTS).contains(&i) => {
                let d = self.lan.iter().find(|(s, _)| *s == i - LAN_JOIN)?.1.clone();
                if !asked {
                    return ask_first(self);
                }
                Some(Action::Join(lan_target(&d)?, d.key))
            }
            i if (LAN_SAVE..LAN_SAVE + SLOTS).contains(&i) => {
                self.lan.iter().find(|(s, _)| *s == i - LAN_SAVE).map(|(_, d)| Action::Favourite(d.clone()))
            }
            // A recent player: its machine's address, its card's key pinned, as a LAN row's.
            i if (REC_JOIN..REC_JOIN + SLOTS).contains(&i) => {
                let d = self.recent.iter().find(|(s, _)| *s == i - REC_JOIN)?.1.clone();
                if !asked {
                    return ask_first(self);
                }
                Some(Action::Join(d.at?.into(), d.key))
            }
            i if (REC_SAVE..REC_SAVE + SLOTS).contains(&i) => {
                let d = self.recent.iter().find(|(s, _)| *s == i - REC_SAVE)?.1.clone();
                let at = d.at?;
                Some(Action::Favourite(Domain { address: at.to_string(), ..d }))
            }
            i if (VERSION_OPEN..VERSION_OPEN + SLOTS).contains(&i) => {
                let v = self.versions.iter().find(|(s, _)| *s == i - VERSION_OPEN)?.1.version;
                if asked {
                    return Some(Action::OpenSaved(v));
                }
                self.confirm = Some((id, now_unix + 10));
                self.message = Some(
                    "Press again to open it: you leave this domain. Only players you invite can join it, and changes in it \
                     are kept"
                        .into(),
                );
                None
            }
            i if (VERSION_DELETE..VERSION_DELETE + SLOTS).contains(&i) => {
                if let Some((_, l)) = self.logs.iter().find(|(s, _)| *s == i - VERSION_DELETE) {
                    if asked {
                        return Some(Action::DeleteLog(l.dir.clone()));
                    }
                    self.message = Some(match l.out.is_empty() {
                        true => "Press again to delete it. What you did while you were cut off is gone then.".into(),
                        false => "Press again to delete it. Merging then needs another admin who was there.".into(),
                    });
                    self.confirm = Some((id, now_unix + 10));
                    return None;
                }
                let v = self.versions.iter().find(|(s, _)| *s == i - VERSION_DELETE)?.1.version;
                if asked {
                    return Some(Action::DeleteSaved(v));
                }
                self.confirm = Some((id, now_unix + 10));
                self.message =
                    Some("Press again to delete this version from this PC. It can't be brought back.".into());
                None
            }
            i if (VERSION_BACK..JOIN_ALL).contains(&i) => {
                let v = self.back_of(i)?;
                if self.working == Some(v) {
                    return Some(Action::StopPutBack(v));
                }
                (self.ready != Some(v)).then_some(Action::PutBack(v))
            }
            i if (JOINS..VERSION_BACK).contains(&i) => match self.join_of(i)? {
                // Those are held until they fill ([`Self::held`]).
                (_, Press::Says(_)) => None,
                (matter, press) => Some(Action::Joining(matter, press)),
            },
            i if (OPEN..OPEN_END).contains(&i) => {
                let w = *Shipped::ALL.get((i - OPEN) as usize)?;
                if asked {
                    return Some(Action::Open(w));
                }
                self.confirm = Some((id, now_unix + 10));
                let name = w.name().to_lowercase();
                let what = if self.local_starter == Some(w) {
                    format!("Press again to start the {name} over: everything you did here is lost")
                } else {
                    format!(
                        "Press again to open the {name}: you leave this domain, and nothing in the new one is saved"
                    )
                };
                self.message = Some(and_who(what, &self.unlinked));
                None
            }
            _ => None,
        }
    }

    /// Text pasted into the field: its first word that parses as an address, else nothing.
    pub fn paste(&mut self, text: &str) {
        use crate::address::{Target, parse_target};
        let whole = text.trim();
        if let Some(angle) = &mut self.angle {
            match angle_of(whole) {
                Some(a) => angle.set(&(f64::from(a) / 1_000.0).to_string()),
                None => self.message = Some(NO_ANGLE.into()),
            }
            return;
        }
        // A clipboard of one word may be a bare name (`sam-pc`). In a sentence any word is a valid name, so take an
        // IP address first, then a name with a port, then a dotted name.
        let pick = if !whole.contains(char::is_whitespace) && parse_target(whole).is_ok() {
            Some(whole)
        } else {
            let words: Vec<&str> = whole
                .split_whitespace()
                .map(|w| {
                    w.trim_matches(|c| matches!(c, ',' | ';' | '"' | '\'' | '(' | ')' | '<' | '>'))
                        .trim_end_matches('.')
                })
                .collect();
            let first = |keep: &dyn Fn(&str) -> bool| words.iter().copied().find(|w| keep(w));
            first(&|w| matches!(parse_target(w), Ok(Target::At(_))))
                .or_else(|| first(&|w| w.contains(':') && parse_target(w).is_ok()))
                .or_else(|| first(&|w| w.contains('.') && parse_target(w).is_ok()))
        };
        match pick {
            Some(w) => self.typed.set(w),
            None => self.message = Some("The clipboard holds no address".into()),
        }
    }

    /// Keys typed while the box has the keyboard, in order (the window's [`Typed`]): what the menu is to do, if
    /// anything. Enter is a press of Join (refused while `busy`, as the button is then disabled), Ctrl+V of Paste;
    /// Escape lets go. An edit takes back a Join that asked first, so the second Enter joins what is shown.
    pub fn type_keys(&mut self, keys: &[Typed], busy: bool, now_unix: u64) -> Option<Action> {
        if !self.focused {
            return None;
        }
        for k in keys {
            match k {
                Typed::Enter if busy => {}
                Typed::Enter => {
                    let id = if self.angle.is_some() { RANGE_SET } else { JOIN_TYPED };
                    return self.press(id, now_unix);
                }
                Typed::Escape => {
                    self.focused = false;
                    return None;
                }
                Typed::Paste => return self.press(PASTE, now_unix),
                edit => {
                    if self.text_box().key(edit) && self.confirm.take().is_some() {
                        self.message = None;
                    }
                }
            }
        }
        None
    }

    /// The box's name, its text and its caret, for the in-game keyboard's own line.
    pub fn shown(&self) -> pe_render::keyboard::Shown {
        let (name, text) = match &self.angle {
            Some(m) => ("Angle", m),
            None => ("Address", &self.typed),
        };
        pe_render::keyboard::Shown { name: name.into(), text: text.text().into(), caret: text.caret() }
    }

    /// Whether the address box has the keyboard.
    pub fn focused(&self) -> bool {
        self.focused
    }

    /// The box lets go of the keyboard (the page closed, or a press elsewhere on the dash).
    pub fn unfocus(&mut self) {
        self.focused = false;
    }

    /// A line under the lists (an action's result).
    pub fn say(&mut self, m: impl Into<String>) {
        self.message = Some(m.into());
    }

    /// What has been typed.
    pub fn typed(&self) -> &str {
        self.typed.text()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(s: &str) -> TextField {
        let mut f = TextField::new(MAX_TYPED);
        f.set(s);
        f
    }

    fn at(s: &str) -> crate::address::Target {
        crate::address::Target::At(s.parse().unwrap())
    }

    /// A LAN row's session at `s` ([`domain`]'s tag): what its Join, Connect and Browse name.
    fn lan_at(s: &str) -> crate::address::Target {
        crate::address::Target::Session(s.parse().unwrap(), [1, 2, 3, 4])
    }

    fn domain(addr: &str, joinable: bool) -> Domain {
        Domain {
            address: addr.into(),
            at: Some(addr.parse().unwrap()),
            label: format!("domain at {addr}"),
            players: Some((1, 2)),
            ping_ms: Some(4),
            not_joinable: (!joinable).then(|| "full".into()),
            key: Some(MemberKey([3; 32])),
            key_changed: false,
            line: None,
            browsable: false,
            favourite: false,
            player: None,
            tag: Some([1, 2, 3, 4]),
            invited: false,
            domain: None,
        }
    }

    fn ctx<'a>(l: &'a Listing) -> Ctx<'a> {
        Ctx {
            listing: Some(l),
            label: "Current domain",
            access: Some(crate::address::AccessNow {
                reach: Reach::Lan,
                joinable: false,
                browsable: false,
                who: Who::Anyone,
                range: None,
            }),
            access_status: Default::default(),
            ranges: false,
            coming: false,
            own_version: None,
            home: false,
            in_safe: false,
            own_reach: None,
            busy: false,
            failure: None,
            session_buttons: vec![Button::new(crate::menu::id::NEW_SESSION, "New session")],
            session_lines: vec!["Who may join: Closed (nobody can join)".into()],
            now_unix: 1_000,
            keyboard: true,
            connected: Vec::new(),
            connect_room: true,
            behind_s: None,
            unlinked: Default::default(),
            here_line: None,
            shipped: None,
            version: None,
            install: None,
            held: Held::No,
            answers: true,
            scripts: None,
            joins: Vec::new(),
            back: None,
            served: (Vec::new(), 0),
            invited: Vec::new(),
            gov: None,
            mine: Default::default(),
        }
    }

    /// Two histories that wait for an admin stand above the domains, each with its own buttons, and what a press does stands once
    /// below. An answer takes a hold and no press; Try again and Cancel take a press; a button keeps its card when another goes.
    #[test]
    fn two_histories_stand_above_the_domains_and_an_answer_is_held() {
        use crate::joining::Text;
        use pe_world::agreed::Whose;
        let l = Listing::default();
        let matter = |k: u8| vec![Whose::Return { who: MemberKey([k; 32]), began: pe_seams::Frame(5) }];
        let card = |title: &str, buttons: &[(Press, &str)], note: &'static str| Text {
            title: title.into(),
            rows: vec![["one".into(), "two".into()]],
            note,
            buttons: buttons.iter().map(|(p, l)| (*p, l.to_string())).collect(),
        };
        let yes = Press::Says(Answer::Join);
        let ana = (matter(1), card("Ana", &[(yes, "Join them")], "What it does."));
        let sam = (matter(2), card("Sam", &[(yes, "Join them")], "What it does."));
        let kim = (matter(3), card("Kim", &[(Press::Cancel, "Cancel")], ""));
        let mut p = SessionsPage::default();
        let spec = p.visible(&Ctx { joins: vec![ana.clone(), sam.clone(), kim.clone()], ..ctx(&l) });
        // A long list has the row that turns its pages above everything.
        let heads: Vec<_> = spec.sections.iter().map(|s| s.heading.as_str()).skip_while(|h| h.is_empty()).collect();
        assert_eq!(heads[..4], ["Before they are joined", "Ana", "Sam", "Kim"]);
        assert!(heads.len() > 4 || spec.paged, "the domains follow");
        assert_eq!(spec.lines.iter().filter(|l| *l == "What it does.").count(), 1);
        let all = "Before they are joined";
        let button = |spec: &ListSpec, of: &str| {
            let card = spec.sections.iter().find(|s| s.heading == of).expect("its card");
            card.rows.last().unwrap().buttons[0].id
        };
        let (b_all, b_sam) = (button(&spec, all), button(&spec, "Sam"));
        assert_eq!(p.held(b_all), Some(Filled::Answer(vec![matter(1), matter(2)], Answer::Join)), "Kim's doesn't wait");
        assert!(p.press(b_all, 1_000).is_none());
        assert_eq!(p.held(b_sam), Some(Filled::Answer(vec![matter(2)], Answer::Join)));
        assert!(p.press(b_sam, 1_000).is_none(), "a press alone answers nothing");
        p.set_fill(Some((b_sam, 40)));
        let spec = p.visible(&Ctx { joins: vec![sam, kim], ..ctx(&l) });
        assert_eq!((button(&spec, "Sam"), spec.fill), (b_sam, Some((b_sam, 40))));
        assert_eq!(p.held(b_sam), Some(Filled::Answer(vec![matter(2)], Answer::Join)));
        assert_eq!(p.held(b_all), None, "one alone needs no button for all");
        // With all three of them this one is on the next page.
        let b_kim = button(&spec, "Kim");
        assert_eq!(p.held(b_kim), None);
        assert_eq!(p.press(b_kim, 1_000), Some(Action::Joining(matter(3), Press::Cancel)));
        p.visible(&ctx(&l));
        assert_eq!(p.held(b_sam), None, "its card is gone");

        // Another one comes up while the button for all is held: that one's button is another.
        let bo = (matter(4), card("Bo", &[(yes, "Join them")], "What it does."));
        let two = p.visible(&Ctx { joins: vec![ana.clone(), bo.clone()], ..ctx(&l) });
        let cat = (matter(5), card("Cat", &[(yes, "Join them")], "What it does."));
        let three = p.visible(&Ctx { joins: vec![ana, bo, cat], ..ctx(&l) });
        assert_ne!(button(&two, all), button(&three, all));
        assert_eq!(p.held(button(&two, all)), None);
    }

    /// A home opens without its scripts from any domain, at the second press; where they are held back the row says so, and
    /// an admin starts them.
    #[test]
    fn the_home_opens_without_its_scripts_and_an_admin_starts_them() {
        let l = Listing::default();
        let find = |p: &mut SessionsPage, c: &Ctx, id| {
            let rows = p.catalogue(c).domains.rows;
            rows.into_iter().find_map(|r| r.buttons.iter().find(|b| b.id == id).cloned().map(|b| (b.label, b.enabled)))
        };
        let away = ctx(&l);
        let mut p = SessionsPage::default();
        assert_eq!(find(&mut p, &away, NO_SCRIPTS), Some(("Open without scripts".into(), true)));
        assert_eq!(p.press(NO_SCRIPTS, 1_000), None);
        assert!(p.message.as_ref().is_some_and(|m| m.contains("no script runs")), "{:?}", p.message);
        assert_eq!(find(&mut p, &away, NO_SCRIPTS), Some(("Press again to reopen".into(), true)));
        assert_eq!(p.press(NO_SCRIPTS, 1_011), None, "too late");
        assert_eq!(p.press(NO_SCRIPTS, 1_012), Some(Action::WithoutScripts));
        assert_eq!(find(&mut p, &away, START_SCRIPTS), None, "they run");

        let held = |may_start| Held::Yes { after_crash: false, may_start };
        let home = Ctx { home: true, held: held(true), ..ctx(&l) };
        assert_eq!(find(&mut p, &home, NO_SCRIPTS), Some(("Reopen without scripts".into(), true)));
        assert_eq!(find(&mut p, &home, START_SCRIPTS), Some(("Start the scripts".into(), true)));
        assert_eq!(p.catalogue(&home).domains.rows[0].detail, "Here / Scripts aren't running in this visit");
        assert_eq!(p.press(START_SCRIPTS, 1_020), Some(Action::StartScripts));
        let guest = Ctx { held: held(false), ..ctx(&l) };
        assert_eq!(find(&mut p, &guest, START_SCRIPTS), Some(("Start the scripts".into(), false)));
        assert!(p.catalogue(&guest).domains.rows[0].detail.contains("only an admin can start them"));
        let safe = Ctx { in_safe: true, ..ctx(&l) };
        assert!(!find(&mut p, &safe, NO_SCRIPTS).unwrap().1, "safe mode runs none anyway");
    }

    /// The Scripts tab opens the domain's scripts, beside the buttons that hold them back and start them. Every button and
    /// tab on the page has an id of its own.
    /// Red: with one id for the tab and "Reopen without scripts", the tab's second press reopens the home.
    #[test]
    fn the_scripts_tab_opens_the_scripts() {
        let l = Listing::default();
        let scripts = Some(SessionsPage::default().spec(&ctx(&l)));
        let home = Ctx { home: true, held: Held::Yes { after_crash: false, may_start: true }, scripts, ..ctx(&l) };
        let mut p = SessionsPage::default();
        let shown = p.visible(&home);
        let buttons = shown.sections.iter().flat_map(|s| &s.rows).flat_map(|r| &r.buttons);
        let mut ids: Vec<u32> = buttons.chain(&p.directory).map(|b| b.id).collect();
        assert!([SCRIPTS, NO_SCRIPTS, START_SCRIPTS].iter().all(|i| ids.contains(i)), "{ids:x?}");
        let all = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), all, "two with one id");
        for now in [1_000, 1_001] {
            assert_eq!(p.press(SCRIPTS, now), None);
            assert!(p.shows_scripts());
        }
    }

    /// A guest sees Access with every setting greyed, and why; this machine's own switch stays theirs.
    #[test]
    fn access_is_greyed_for_a_guest() {
        let l = Listing::default();
        let [ana, sam] = [1, 2].map(|n| MemberKey([n; 32]));
        let rights = [(ana, pe_seams::ADMIN_RIGHTS), (sam, pe_seams::GUEST_RIGHTS)];
        let table = std::sync::Arc::new(pe_seams::GovTable::of_rights(pe_seams::Frame(0), rights));
        let settings = |me: MemberKey| {
            let mut p = SessionsPage::default();
            let s = p.spec(&Ctx { gov: Some((table.clone(), me, false)), invited: vec![ana], ..ctx(&l) });
            let rows = s.sections.into_iter().flat_map(|x| x.rows).collect::<Vec<_>>();
            let live = |head: &str| {
                let r = rows.iter().find(|r| r.text.starts_with(head)).expect("its row");
                r.buttons.iter().any(|b| b.enabled)
            };
            let why = rows.iter().any(|r| r.text == crate::may::ADMINS_ONLY);
            let heads = ["Visibility", "Open without admins", LAN_ONLY_ROW, "Joinable", "Browsable"];
            (heads.map(live), live("This machine answers"), why)
        };
        assert_eq!(settings(ana), ([true; 5], true, false));
        assert_eq!(settings(sam), ([false; 5], true, true));
        // From there, what they may do.
        let mut p = SessionsPage::default();
        p.press(ACCESS, 1_000);
        p.press(MAY, 1_000);
        let s = p.visible(&Ctx { gov: Some((table, sam, false)), ..ctx(&l) });
        assert_eq!(s.title, "What you may do here");
    }

    /// Who joins as what opens from Access, in its place, and Back leads there again; another entry on the left leaves it.
    #[test]
    fn who_joins_as_what_opens_under_access() {
        let l = Listing::default();
        let me = MemberKey([1; 32]);
        let table = pe_seams::GovTable::of_rights(pe_seams::Frame(0), [(me, pe_seams::ADMIN_RIGHTS)]);
        let gov = Some((std::sync::Arc::new(table), me, true));
        let c = Ctx { gov: gov.clone(), ..ctx(&l) };
        let mut p = SessionsPage::default();
        p.press(ACCESS, 1_000);
        let row = |s: &ListSpec, text: &str| s.sections.iter().flat_map(|x| &x.rows).find(|r| r.text == text).cloned();
        let access = p.visible(&c);
        let open = row(&access, "Who joins as what").expect("its line");
        assert_eq!(open.detail, "Friends of an admin: Admin. Anyone else: Admin");
        assert_eq!(p.press(open.buttons[0].id, 1_000), None);
        let page = p.visible(&c);
        assert!(row(&page, "Confidants").is_some() && row(&page, "Browsable: off").is_none(), "{page:?}");
        let guest = row(&page, "Anyone else").unwrap().buttons.into_iter().find(|b| b.label == "Guest").unwrap();
        assert!(matches!(p.press_roles(guest.id, gov.as_ref(), 0), Some(Change::Rules(_))));
        let back = page.sections[0].rows[0].buttons[0].id;
        assert_eq!(p.press_roles(back, gov.as_ref(), 0), None);
        assert!(row(&p.visible(&c), "Browsable: off").is_some());
        p.press(open.buttons[0].id, 1_000);
        p.press(FIND, 1_000);
        p.press(ACCESS, 1_000);
        assert!(row(&p.visible(&c), "Confidants").is_none(), "Access itself again");
    }

    /// Access says how long the domain stays open without an admin, also a time that isn't one of the choices, and each
    /// choice changes it to what it says.
    #[test]
    fn how_long_it_stays_open_without_an_admin_is_a_row_of_access() {
        let l = Listing::default();
        let me = MemberKey([1; 32]);
        let shown = |table: &pe_seams::GovTable| {
            let gov = Some((std::sync::Arc::new(table.clone()), me, true));
            let mut p = SessionsPage::default();
            p.press(ACCESS, 1_000);
            let s = p.visible(&Ctx { gov: gov.clone(), ..ctx(&l) });
            let row = s
                .sections
                .into_iter()
                .flat_map(|x| x.rows)
                .find(|r| r.text.starts_with("Open without admins"))
                .unwrap();
            let says: Vec<_> = row.buttons.iter().map(|b| (b.label.clone(), b.enabled)).collect();
            let does: Vec<_> = row
                .buttons
                .iter()
                .map(|b| match p.press_roles(b.id, gov.as_ref(), 0) {
                    Some(Change::Rules(pe_seams::SetMatrix::StaysOpen { secs })) => secs,
                    other => panic!("{other:?}"),
                })
                .collect();
            (row.text, says, does)
        };
        let mut table = pe_seams::GovTable::of_rights(pe_seams::Frame(0), [(me, pe_seams::ADMIN_RIGHTS)]);
        let (text, says, does) = shown(&table);
        assert_eq!(text, "Open without admins: 30 s");
        assert_eq!(
            says,
            [("• 30 s", false), ("2 min", true), ("10 min", true), ("1 hour", true)].map(|(t, on)| (t.to_string(), on))
        );
        assert_eq!(does, [30, 120, 600, 3_600]);
        let op = pe_seams::GovOp::Matrix(pe_seams::SetMatrix::StaysOpen { secs: 45 });
        assert!(table.step(&pe_seams::Act { by: me, at: pe_seams::Frame(1), op, proof: Vec::new() }).has_effect());
        let (text, says, _) = shown(&table);
        assert_eq!(text, "Open without admins: 45 s");
        assert!(says.iter().all(|(_, on)| *on), "none of them is the one now: {says:?}");
    }

    /// A failed join's reason shows whole: the page cuts a line that is too long, and the way on comes last (M3 A8, 1h).
    #[test]
    fn a_long_failure_is_broken_into_lines_that_fit() {
        let l = Listing::default();
        let why = format!("Couldn't join: {}and that is all.", "it says a lot, ".repeat(9));
        let s = SessionsPage::default().spec(&Ctx { failure: Some(why.clone()), ..ctx(&l) });
        assert!(s.lines.len() > 1 && s.lines.iter().all(|l| l.chars().count() <= LINE_CHARS), "{:?}", s.lines);
        assert_eq!(s.lines.join(" "), why, "nothing lost");
        // A player it names by key goes by name, also where the key form would have been broken over two lines.
        crate::player_name::note([(pe_seams::MemberKey([0x5e; 32]), "Wilhelmina")], false);
        let start = "nine char ".repeat(9);
        let why = format!("{start}so player 5e5e5e5e left");
        let s = SessionsPage::default().spec(&Ctx { failure: Some(why), ..ctx(&l) });
        assert!(s.lines.iter().all(|l| l.chars().count() <= LINE_CHARS), "{:?}", s.lines);
        assert_eq!(s.lines.join(" "), format!("{start}so Wilhelmina left"));
    }

    /// (The Private item) The Private row switches Private; under it each invited key is a row ("Player 1a2b") whose
    /// Remove takes the invite back; a recent player's row offers Invite, or Remove once invited. Red with no Private
    /// row.
    #[test]
    fn the_private_row_its_invited_list_and_a_recent_player_s_invite() {
        let (sam, ana) = (MemberKey([0x1a; 32]), MemberKey([0x2b; 32]));
        let l = Listing {
            recent: vec![
                Domain { player: Some(sam), key: Some(sam), ..domain("10.0.0.7:24642", true) },
                Domain { player: Some(ana), key: Some(ana), ..domain("10.0.0.8:24642", true) },
            ],
            ..Listing::default()
        };
        let mut c = ctx(&l);
        c.access = c.access.map(|a| crate::address::AccessNow { who: Who::Invited, ..a });
        c.invited = vec![sam];
        let mut p = SessionsPage::default();
        let s = p.spec(&c);
        let rows: Vec<&Row> = s.sections.iter().flat_map(|x| &x.rows).collect();
        let row = |t: &str| rows.iter().find(|r| r.text == t).copied().unwrap_or_else(|| panic!("{t}: {rows:?}"));
        let who = row("Visibility: Invite only");
        assert_eq!(who.detail, who_says(Who::Invited));
        let labels: Vec<(&str, bool)> = who.buttons.iter().map(|b| (b.label.as_str(), b.enabled)).collect();
        assert_eq!(labels, [("• Invite only", false), ("Friends", true), ("Anyone", true)]);
        assert_eq!(p.press(who.buttons[1].id, 1_000), Some(Action::SetWho(Who::Friends)));
        assert_eq!(p.press(who.buttons[2].id, 1_000), Some(Action::SetWho(Who::Anyone)));
        let invited = row("Invited: Player 1a1a1a1a");
        assert_eq!(p.press(invited.buttons[0].id, 1_000), Some(Action::Uninvite(sam)));
        let button = |r: &Row, label: &str| r.buttons.iter().find(|b| b.label == label).map(|b| b.id);
        let recent = &s.sections.iter().find(|x| x.heading == "Players you've been with").unwrap().rows;
        assert_eq!(p.press(button(&recent[0], TAKE_BACK).expect("invited"), 1_000), Some(Action::Uninvite(sam)));
        assert_eq!(
            p.press(button(&recent[1], "Invite").expect("not invited: Invite"), 1_000),
            Some(Action::Invite(ana))
        );
        // The settings in the user's order, the invited after them, and none while the domain is open to anyone.
        let texts = |s: &ListSpec| -> Vec<String> {
            let starts = ["Visibility", "LAN and VPN only", "Joinable", "Browsable", "Invited"];
            let rows = s.sections.iter().flat_map(|x| &x.rows);
            rows.filter_map(|r| starts.iter().find(|t| r.text.starts_with(**t)).map(|t| t.to_string())).collect()
        };
        assert_eq!(texts(&s), ["Visibility", "LAN and VPN only", "Joinable", "Browsable", "Invited"]);
        c.access = c.access.map(|a| crate::address::AccessNow { who: Who::Anyone, ..a });
        assert_eq!(texts(&p.spec(&c)), ["Visibility", "LAN and VPN only", "Joinable", "Browsable"]);
        // A recent player's card that came by the machine-wide ask says so.
        let by_ask = Domain { invited: true, label: "Sam's home".into(), ..domain("10.0.0.7:24642", true) };
        assert!(player_detail(&by_ask).ends_with(INVITED_SAYS), "{}", player_detail(&by_ask));
        // A domain that can only be browsed isn't where the player is said to be; a full one is, and says so.
        let why = |w: &str| Some(w.to_string());
        let shut = Domain {
            players: Some((0, 0)),
            browsable: true,
            not_joinable: why(crate::address::NOT_OPEN),
            invited: false,
            ..by_ask.clone()
        };
        assert_eq!(player_detail(&shut), format!("{} can be browsed, not joined", shut.label));
        let full = Domain { players: Some((8, 8)), not_joinable: why(crate::address::FULL), ..shut };
        let says = player_detail(&full);
        assert!(says.starts_with("in ") && says.contains(crate::address::FULL), "{says}");
        // No Access row (no domain to invite to): no Invite.
        let s = p.spec(&Ctx { access: None, ..ctx(&l) });
        let recent = &s.sections.iter().find(|x| x.heading == "Players you've been with").unwrap().rows;
        assert!(recent.iter().all(|r| button(r, "Invite").is_none() && button(r, TAKE_BACK).is_none()));
    }

    fn ids(spec: &ListSpec) -> Vec<(u32, bool)> {
        spec.sections.iter().flat_map(|s| &s.rows).flat_map(|r| &r.buttons).map(|b| (b.id, b.enabled)).collect()
    }

    /// The players you've been with (U3 a, 11-30): each row names the player, says the domain its machine answers for
    /// and whether it is joinable, or "not answering"; Join asks first, then joins at that machine's address with its
    /// key pinned, and Save keeps that machine as a favourite. No row speaks of a host.
    #[test]
    fn the_players_you_ve_been_with_show_where_each_is_and_join_through_them() {
        let sam = MemberKey([7; 32]);
        let here = Domain {
            label: "Ana's domain".into(),
            player: Some(sam),
            key: Some(sam),
            ..domain("10.0.0.7:24642", true)
        };
        let gone = Domain {
            address: "10.0.0.8:24642".into(),
            at: None,
            label: String::new(),
            players: None,
            ping_ms: None,
            not_joinable: Some(crate::browse::NOT_ANSWERING.into()),
            player: Some(MemberKey([8; 32])),
            ..domain("10.0.0.8:24642", true)
        };
        let l = Listing { recent: vec![here.clone(), gone], version: 1, ..Listing::default() };
        let mut p = SessionsPage::default();
        let s = p.spec(&ctx(&l));
        let rec = s.sections.iter().find(|s| s.heading == "Players you've been with").unwrap();
        assert_eq!(rec.heading, "Players you've been with");
        let (a, b) = (&rec.rows[0], &rec.rows[1]);
        assert_eq!(a.text, crate::leave::capitalized(crate::leave::player(sam)));
        assert_eq!(a.detail, "in Ana's domain · 1 of 2 players · under 10 ms · joinable");
        assert!(a.buttons[0].enabled && a.buttons[1].enabled && a.buttons[3].enabled, "Join, Connect and Save");
        assert!(!a.buttons[2].enabled, "Browse: its card doesn't say browsable");
        assert_eq!(b.detail, crate::browse::NOT_ANSWERING);
        // (The Private item) Invite stays: an invite is by key, and the player needn't be answering.
        assert!(
            b.buttons.iter().filter(|b| b.label != "Invite").all(|b| !b.enabled),
            "nothing to join, connect or save"
        );
        for r in &rec.rows {
            assert!(!r.detail.contains("host") && !r.text.contains("host"), "{r:?}");
        }
        let (join, save) = (a.buttons[0].id, a.buttons[3].id);
        assert_eq!(p.press(join, 1_000), None, "Join asks first");
        assert_eq!(p.press(join, 1_001), Some(Action::Join(here.at.unwrap().into(), Some(sam))));
        assert_eq!(p.press(save, 1_002), Some(Action::Favourite(here)));
    }

    /// The live v0.1.1 test (2026-11-29): one digit on the keypad, and the page, built every frame, took 5.3 s a frame
    /// in a name lookup of `2`. The keypad is gone, but Paste can still bring half an address: the page builds at once,
    /// with Join off.
    #[test]
    fn a_half_typed_address_builds_the_page_without_a_lookup() {
        let mut p = SessionsPage { typed: typed("2"), ..Default::default() };
        let t = std::time::Instant::now();
        for _ in 0..100 {
            let join = p.spec(&ctx(&Listing::default())).field.unwrap().buttons[0].clone();
            assert!(!join.enabled, "`2` is no address yet");
        }
        assert!(t.elapsed() < std::time::Duration::from_millis(500), "{:?}", t.elapsed());
        assert_eq!(p.press(JOIN_TYPED, 1_000), None, "Join does nothing for `2`");
    }

    #[test]
    fn pasting_an_address_then_joining_asks_first() {
        let mut p = SessionsPage::default();
        let s = p.spec(&ctx(&Listing::default()));
        assert!(!s.keypad, "no keypad (the user, 2026-11-29)");
        let labels: Vec<String> = s.field.unwrap().buttons.into_iter().map(|b| b.label).collect();
        assert_eq!(labels, ["Join", "Connect", "Browse", "Save", "Clear", "Paste"]);
        assert_eq!(p.press(PASTE, 1_000), Some(Action::Paste));
        p.paste("192.168.1.20");
        assert_eq!(p.typed(), "192.168.1.20");
        assert_eq!(p.press(JOIN_TYPED, 1_000), None, "the first press asks");
        assert_eq!(p.spec(&ctx(&Listing::default())).field.unwrap().buttons[0].label, "Press again");
        assert_eq!(p.press(JOIN_TYPED, 1_005), Some(Action::Join(at("192.168.1.20:24642"), None)));
        assert_eq!(p.press(JOIN_TYPED, 1_006), None, "asks again after a join");
        assert_eq!(p.press(JOIN_TYPED, 1_020), None, "10 s passed");
        // What the first press promises: with as many domains as there may be, this one is left first.
        let said = |p: &SessionsPage| p.message.clone().unwrap_or_default();
        assert!(said(&p).ends_with("you leave this domain once you're in that one"), "{}", said(&p));
        let l = Listing::default();
        p.spec(&Ctx { connect_room: false, ..ctx(&l) });
        assert_eq!(p.press(JOIN_TYPED, 1_040), None);
        assert!(said(&p).ends_with("you're in 3 domains, so you leave this one first"), "{}", said(&p));
        p.paste("join me at 10.0.0.7:5000 tonight");
        assert_eq!(p.typed(), "10.0.0.7:5000", "in a sentence, the IP address, not the first word");
        p.paste("I'm at sam-pc.home:24642, see you.");
        assert_eq!(p.typed(), "sam-pc.home:24642");
        p.paste("  sam-pc\t\r\n");
        assert_eq!(p.typed(), "sam-pc", "one word may be a bare name");
        p.paste("no address here");
        assert_eq!(p.typed(), "sam-pc", "nothing taken from a sentence without one");
    }

    fn chars(s: &str) -> Vec<Typed> {
        s.chars().map(Typed::Char).collect()
    }

    /// Typing on the window's keyboard (@coordinator-opus, 2026-12-08: the player can "enter an ip address"): a press
    /// on the box takes the keyboard, Backspace edits, Enter is Join (asking first), Ctrl+V is Paste, Escape lets go.
    #[test]
    fn the_address_box_takes_the_window_s_keyboard_and_enter_joins_after_asking() {
        let mut p = SessionsPage::default();
        let l = Listing::default();
        assert_eq!(p.type_keys(&chars("10.0.0.7"), false, 1_000), None);
        assert_eq!(p.typed(), "", "no keys before the box has the keyboard");
        let f = p.spec(&ctx(&l)).field.unwrap();
        assert!(!f.focused && f.id == Some(FIELD));
        assert_eq!(p.press(FIELD, 1_000), None);
        assert!(p.focused() && p.spec(&ctx(&l)).field.unwrap().focused, "drawn with the caret");
        let keys = [chars("10.0.0.7"), chars("7"), vec![Typed::Backspace], chars(":5000")].concat();
        assert_eq!(p.type_keys(&keys, false, 1_000), None);
        assert_eq!(p.typed(), "10.0.0.7:5000");
        assert_eq!(p.type_keys(&[Typed::Enter], true, 1_000), None, "no join during a swap (Join is off)");
        assert_eq!(p.type_keys(&[Typed::Enter], false, 1_000), None, "Enter asks first, as Join does");
        assert_eq!(p.spec(&ctx(&l)).field.unwrap().buttons[0].label, "Press again");
        assert_eq!(p.type_keys(&[Typed::Enter], false, 1_002), Some(Action::Join(at("10.0.0.7:5000"), None)));
        assert!(p.focused(), "Join keeps the keyboard");
        // An edit takes back the question: the second Enter joins what is shown.
        assert_eq!(p.type_keys(&[Typed::Enter], false, 1_003), None);
        assert_eq!(p.type_keys(&[Typed::Backspace, Typed::Char('1')], false, 1_003), None);
        assert_eq!(p.spec(&ctx(&l)).field.unwrap().buttons[0].label, "Join");
        assert_eq!(p.type_keys(&[Typed::Enter], false, 1_004), None, "asks again");
        assert_eq!(p.type_keys(&[Typed::Enter], false, 1_005), Some(Action::Join(at("10.0.0.7:5001"), None)));
        assert_eq!(p.type_keys(&[Typed::Paste], false, 1_006), Some(Action::Paste));
        p.type_keys(&chars(&"9".repeat(100)), false, 1_006);
        assert_eq!(p.typed().chars().count(), MAX_TYPED, "no longer than an address");
        assert_eq!(p.type_keys(&[Typed::Escape, Typed::Char('x')], false, 1_007), None);
        assert!(!p.focused(), "Escape lets go");
        assert!(!p.typed().ends_with('x'), "and the keys after it go nowhere");
        // A press of anything but the box and its buttons lets go; Clear keeps it.
        p.press(FIELD, 1_008);
        p.press(CLEAR_TYPED, 1_008);
        assert!(p.focused() && p.typed().is_empty());
        p.press(JOIN, 1_009);
        assert!(!p.focused());
        // Without a keyboard (VR) the box is no button and shows no caret.
        p.press(FIELD, 1_010);
        let f = p.spec(&Ctx { keyboard: false, ..ctx(&l) }).field.unwrap();
        assert!(f.id.is_none() && !f.focused);
    }

    #[test]
    fn a_slot_rollover_cannot_forget_an_unseen_favourite() {
        let mut p = SessionsPage { pane: FIND, ..Default::default() };
        let mut l = Listing { favourites: vec![domain("192.0.2.1:24642", true)], ..Default::default() };
        let mut old = p.view(&ctx(&l));
        let image = old.image(None, false);
        let forget = Some(PageHit::Button(FAV_FORGET));
        let uv = (0..100)
            .flat_map(|y| (0..100).map(move |x| [x as f64 / 100.0, y as f64 / 100.0]))
            .find(|&uv| old.hit(uv) == forget)
            .expect("visible Forget button");

        // Churn through enough addresses that the replacement gets the same slot.
        for i in 0..(SLOTS as usize - MAX_CATALOGUE) {
            p.slot("lan", &i.to_string());
        }
        l.favourites[0] = domain("192.0.2.2:24642", true);
        let mut next = p.view(&ctx(&l));
        assert_eq!(next.hit(uv), None, "rollover frame, before drawing");
        assert!(Arc::ptr_eq(&image, &next.image(None, false)), "keep the old image while the worker draws");
        p.shared.lock().unwrap().settle();
        assert_eq!(next.hit(uv), None, "ready but still unseen");
        assert!(!Arc::ptr_eq(&image, &next.image(None, false)));
        assert_eq!(next.hit(uv), forget);
        assert_eq!(p.press(FAV_FORGET, 1_000), Some(Action::Forget("192.0.2.2:24642".into())));
    }

    #[test]
    fn a_swap_does_not_mark_the_changing_domain_joined() {
        for home in [false, true] {
            let mut p = SessionsPage::default();
            let l = Listing::default();
            let mut c = Ctx { label: "", home, busy: true, ..ctx(&l) };
            let changing = p.catalogue(&c).domains;
            assert_eq!(changing.rows[0].detail, "Changing domains");
            assert_eq!(changing.rows[0].marks, Some(DomainMarks::default()));
            c.busy = false;
            let current = p.catalogue(&c).domains;
            assert_eq!(current.rows[0].detail, "Here");
            assert_eq!(
                current.rows[0].marks,
                Some(DomainMarks { saved: Some(home), joined: Some(true), ..Default::default() })
            );
        }
    }

    #[test]
    fn the_lists_offer_join_only_for_joinable_domains_and_never_during_a_swap() {
        let l = Listing {
            favourites: vec![Domain { favourite: true, ..domain("10.0.0.1:24642", true) }],
            lan: vec![domain("10.0.0.2:24642", false), domain("10.0.0.3:24642", true)],
            version: 1,
            ..Listing::default()
        };
        let mut p = SessionsPage::default();
        let s = p.spec(&ctx(&l));
        let b = ids(&s);
        // Slots: the favourite is fav slot 0, the LAN's two are lan slots 1 and 2 (one map, in the order first seen).
        assert!(
            b.contains(&(FAV_JOIN, true)) && b.contains(&(LAN_JOIN + 1, false)) && b.contains(&(LAN_JOIN + 2, true))
        );
        assert!(b.contains(&(JOIN, false)) && b.contains(&(JOIN + 1, true)), "the current setting isn't pressable");
        assert!(b.contains(&(crate::menu::id::NEW_SESSION, true)), "the plain page's buttons stay");
        let busy = Ctx { busy: true, ..ctx(&l) };
        assert!(ids(&p.spec(&busy)).iter().filter(|(id, _)| *id == FAV_JOIN || *id == LAN_JOIN + 2).all(|(_, e)| !e));
        assert_eq!(p.press(JOIN + 1, 1_000), Some(Action::SetJoinable(true)));
        // The three settings, each its own row and switch (the user's 12-16 ruling); each row says what it does,
        // or its own last result.
        let rows = |s: &ListSpec| -> Vec<(String, String)> {
            s.sections.iter().flat_map(|x| &x.rows).map(|r| (r.text.clone(), r.detail.clone())).collect()
        };
        assert!(b.contains(&(NET, true)) && b.contains(&(NET + 1, false)), "{b:?}");
        assert!(b.contains(&(BROWSE, false)) && b.contains(&(BROWSE + 1, true)), "{b:?}");
        let r = rows(&s);
        assert!(r.contains(&("Joinable: off".into(), "Nobody can join now".into())), "{r:?}");
        assert!(r.iter().any(|(t, _)| t == "LAN and VPN only: on"), "{r:?}");
        assert!(r.contains(&("Browsable: off".into(), BROWSABLE_SAYS.into())), "{r:?}");
        assert_eq!(p.press(NET, 1_000), Some(Action::SetReach(Reach::Anyone)));
        assert_eq!(p.press(BROWSE + 1, 1_000), Some(Action::SetBrowsable(true)));
        let open = crate::address::AccessNow {
            reach: Reach::Anyone,
            joinable: true,
            browsable: true,
            who: Who::Anyone,
            range: None,
        };
        let status =
            crate::address::AccessStatus { browsable: Some("Browsable: on (…)".into()), ..Default::default() };
        let on = p.spec(&Ctx { access: Some(open), access_status: status, home: true, ..ctx(&l) });
        let b = ids(&on);
        assert!(b.contains(&(JOIN, true)) && b.contains(&(JOIN + 1, false)));
        assert!(b.contains(&(NET, false)) && b.contains(&(NET + 1, true)));
        assert!(b.contains(&(BROWSE, true)) && b.contains(&(BROWSE + 1, false)));
        let r = rows(&on);
        assert!(r.contains(&("Browsable: on".into(), "Browsable: on (…)".into())), "its own result: {r:?}");
        assert!(r.contains(&("Joinable: on".into(), "Players can join at this machine's address".into())), "{r:?}");
        let home = p.spec(&Ctx { access: Some(open), home: true, ..ctx(&l) });
        assert!(rows(&home).iter().any(|(_, d)| d == BROWSABLE_SAYS_HOME), "the home says it is the inventory");
        // Another admin changed the network level of a home: the row says both, and the level here can be kept.
        let lan = crate::address::AccessNow { reach: Reach::Lan, ..open };
        let held = p.spec(&Ctx { access: Some(lan), home: true, own_reach: Some(Reach::Anyone), ..ctx(&l) });
        assert!(rows(&held).iter().any(|(t, _)| t == "LAN and VPN only: on now, off next time"), "{:?}", rows(&held));
        assert!(ids(&held).contains(&(NET, true)) && ids(&held).contains(&(NET + 1, true)));
        let same = p.spec(&Ctx { access: Some(lan), home: true, own_reach: Some(Reach::Lan), ..ctx(&l) });
        assert!(ids(&same).contains(&(NET, true)) && ids(&same).contains(&(NET + 1, false)));
        assert_eq!(p.press(BROWSE, 1_000), Some(Action::SetBrowsable(false)));
        assert_eq!(p.press(NET + 1, 1_000), Some(Action::SetReach(Reach::Lan)));
        let none = p.spec(&Ctx { access: None, ..ctx(&l) });
        let gone = |id: u32| !ids(&none).iter().any(|(i, _)| *i == id);
        assert!([JOIN, JOIN + 1, NET, NET + 1, BROWSE, BROWSE + 1].into_iter().all(gone), "no Access row: no switch");
        // (Q6) This machine's own switch: on by default, the same off whatever the busy state (it is no edit), and
        // the copies taken from it with the player who took each, newest first, a repeat counted.
        assert!(ids(&s).contains(&(ANSWER, true)) && ids(&s).contains(&(ANSWER + 1, false)));
        assert!(rows(&s).contains(&("This machine answers browsing: on".into(), ANSWERS_SAYS.into())));
        assert!(rows(&s).iter().any(|(t, _)| t == "Copies taken from this machine: none"));
        let busy = p.spec(&Ctx { busy: true, ..ctx(&l) });
        assert!(ids(&busy).contains(&(ANSWER, true)), "a swap under way doesn't disable this machine's own switch");
        assert!(ids(&busy).contains(&(BROWSE + 1, false)), "while the world's switches wait");
        assert_eq!(p.press(ANSWER, 1_000), Some(Action::SetAnswers(false)));
        assert_eq!(p.press(ANSWER + 1, 1_000), Some(Action::SetAnswers(true)));
        let k = MemberKey([5; 32]);
        let lamp = crate::serve::Served { key: k, name: "Lamp".into(), count: 3, last_unix_s: 940 };
        let crate_ = crate::serve::Served { key: k, name: "Crate".into(), count: 1, last_unix_s: 900 };
        let taken = p.spec(&Ctx { answers: false, served: (vec![lamp, crate_], 5), ..ctx(&l) });
        let r = rows(&taken);
        assert!(r.iter().any(|(t, _)| t == "This machine answers browsing: off"), "{r:?}");
        let who = crate::leave::player(k);
        assert!(
            r.iter().any(|(t, d)| t == "Copies taken from this machine: Lamp (3 times)"
                && d.starts_with(&format!("by {who}, "))
                && d.ends_with(" · 3 more")),
            "{r:?}"
        );
        assert!(r.iter().any(|(t, d)| t == "Crate" && d.starts_with(&format!("by {who}, "))), "{r:?}");
        assert_eq!(p.press(LAN_SAVE + 2, 1_000), Some(Action::Favourite(l.lan[1].clone())));
        assert_eq!(p.press(FAV_FORGET, 1_000), Some(Action::Forget("10.0.0.1:24642".into())));
        assert_eq!(p.press(LAN_JOIN + 2, 1_000), None);
        assert_eq!(
            p.press(LAN_JOIN + 2, 1_001),
            Some(Action::Join(lan_at("10.0.0.3:24642"), Some(MemberKey([3; 32]))))
        );
    }

    /// (Regions) How small something may look is a section of its own after Access: five choices and any other, each with its own sentence, the
    /// present one marked and not to be pressed. Greyed for whoever is no admin; not there in a game that has no such domains.
    #[test]
    fn how_small_something_may_look_is_five_choices_with_a_sentence_each() {
        let l = Listing::default();
        let mut p = SessionsPage::default();
        let with = |range| crate::address::AccessNow { range, ..ctx(&l).access.unwrap() };
        let section = |s: &ListSpec| s.sections.iter().find(|s| s.heading == "Distance").cloned();
        assert!(
            section(&p.spec(&Ctx { access: Some(with(Some(500))), ..ctx(&l) })).is_none(),
            "no regions, no section"
        );
        let mut said = std::collections::BTreeSet::new();
        for (range, title, marked) in [
            (None, "0° (everything)", Some(4)),
            (Some(0), "0° (everything)", Some(4)),
            (Some(1_000), "1°", Some(0)),
            (Some(500), "0.5°", Some(1)),
            (Some(250), "0.25°", Some(2)),
            (Some(100), "0.1°", Some(3)),
            (Some(15_000), "15°", None),
            (Some(1), "0.001°", None),
        ] {
            let spec = p.spec(&Ctx { access: Some(with(range)), ranges: true, ..ctx(&l) });
            let after = spec.sections.iter().position(|s| s.heading == "Access").unwrap() + 1;
            assert_eq!(spec.sections[after].heading, "Distance");
            let rows = section(&spec).unwrap().rows;
            assert_eq!(rows[0].text, format!("Smallest size shown: {title}"));
            for (k, (b, name)) in rows[0].buttons.iter().zip(["1°", "0.5°", "0.25°", "0.1°", "0°"]).enumerate() {
                let is = marked == Some(k);
                assert_eq!((b.enabled, b.label.clone()), (!is, if is { format!("• {name}") } else { name.into() }));
            }
            let sentence = [&rows[1].text, &rows[1].detail].map(String::as_str).join(" ");
            assert_eq!(sentence.trim(), range_says(range.unwrap_or(0)));
            assert!([&rows[1].text, &rows[1].detail].iter().all(|s| s.chars().count() <= LINE_CHARS), "{sentence}");
            said.insert(sentence);
        }
        assert_eq!(said.len(), 7, "a domain from before there was an angle says what one without a limit does");
        let has = |angle: u32, what: &str| range_says(angle).contains(what);
        assert!(
            [(1_000, "to 57 m"), (500, "to 115 m"), (250, "to 229 m"), (100, "to 573 m")]
                .iter()
                .all(|(a, m)| has(*a, m))
        );
        assert_eq!([1_000, 500, 250, 100].map(|a| has(a, "stands still")), [true, true, false, false]);
        assert_eq!([0, 1, 2, 3, 4].map(|k| p.press(RANGE + k, 1_000)), ANGLES.map(|d| Some(Action::SetRange(d))));
        assert_eq!(p.press(JOIN_AGAIN, 1_000), Some(Action::JoinAgain), "a number of its own");
        // What is under way, and why it wasn't taken.
        let far = Ctx { access: Some(with(Some(500))), ranges: true, coming: true, ..ctx(&l) };
        assert_eq!(section(&p.spec(&far)).unwrap().rows[1].text, COMING_SAYS);
        let status = crate::address::AccessStatus { range: Some("no".into()), ..Default::default() };
        assert_eq!(section(&p.spec(&Ctx { access_status: status, ..far })).unwrap().rows[1].text, "no");
        // Somebody who is no admin sees it, greyed.
        let (me, admin) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let rights = [(me, pe_seams::GUEST_RIGHTS), (admin, pe_seams::ADMIN_RIGHTS)];
        let table = std::sync::Arc::new(pe_seams::GovTable::of_rights(pe_seams::Frame(0), rights));
        let c = Ctx { access: Some(with(Some(1_000))), ranges: true, gov: Some((table, me, false)), ..ctx(&l) };
        let rows = section(&p.spec(&c)).unwrap().rows;
        assert!(rows[0].buttons.len() == 6 && rows[0].buttons.iter().all(|b| !b.enabled), "{:?}", rows[0]);
    }

    /// Any other angle is typed, in the window and in VR, or pasted. The box is open only while it is wanted, and has the keyboard instead of the address's. Red with a comma that isn't read,
    /// and with what is typed going into the address.
    #[test]
    fn any_angle_can_be_typed() {
        let l = Listing::default();
        let mut p = SessionsPage::default();
        let access = crate::address::AccessNow { range: Some(300), ..ctx(&l).access.unwrap() };
        let c = Ctx { access: Some(access), ranges: true, ..ctx(&l) };
        assert_eq!(p.press(ACCESS, 1), None);
        // Access has more rows than fit at once, and these are its last ones.
        assert!(p.visible(&c).paged);
        assert_eq!(p.press(NEXT, 1), None);
        let shown = p.visible(&c);
        let distance = shown.sections.iter().find(|s| s.heading == "Distance").unwrap();
        assert_eq!(distance.rows.len(), 2, "its sentence is beside its buttons: {:?}", distance.rows);
        let row = distance.rows[0].clone();
        assert_eq!(row.buttons[5], Button { id: RANGE_OTHER, label: "• Other…".into(), enabled: true });
        assert!(shown.field.is_none() && !p.focused());
        assert_eq!(p.press(RANGE_OTHER, 2), None);
        assert!(p.focused() && p.shown().name == "Angle");
        let keys = |s: &str| s.chars().map(Typed::Char).collect::<Vec<_>>();
        assert_eq!(p.type_keys(&keys("15.1"), false, 3), None);
        assert!(!p.visible(&c).field.unwrap().buttons[0].enabled, "too large");
        assert_eq!((p.press(RANGE_SET, 3), p.message.as_deref()), (None, Some(NO_ANGLE)));
        assert_eq!(p.press(CLEAR_TYPED, 3), None);
        assert_eq!(p.type_keys(&keys("0,3"), false, 4), None);
        assert_eq!(p.visible(&c).field.unwrap().text, "0,3");
        assert_eq!(p.typed(), "", "nothing of it goes into the address");
        assert_eq!(p.type_keys(&[Typed::Enter], false, 5), Some(Action::SetRange(300)));
        assert!(p.visible(&c).field.is_none() && !p.focused());
        assert_eq!(p.press(RANGE_OTHER, 6), None);
        p.paste(" 0.75° ");
        assert_eq!(p.press(RANGE_SET, 6), Some(Action::SetRange(750)));
        let read = ["15", "15.001", "-1", "0", "0.00001", "2°", "", "x", "NaN", ".5"].map(angle_of);
        assert_eq!(read, [Some(15_000), None, None, Some(0), Some(1), Some(2_000), None, None, None, Some(500)]);
        // Another page closes it.
        assert_eq!((p.press(RANGE_OTHER, 7), p.press(FIND, 7)), (None, None));
        assert_eq!(p.shown().name, "Address");
    }

    /// A domain that appears in between Join's two presses moves the rows, but the second press still names the
    /// domain the first one did, never the row's new occupant (@shader-reviewer's M2 on f4ac4171).
    #[test]
    fn join_s_second_press_joins_the_domain_the_first_named_even_if_the_rows_moved() {
        let mut l = Listing { lan: vec![domain("10.0.0.5:24642", true)], version: 1, ..Listing::default() };
        let mut p = SessionsPage::default();
        let s = p.spec(&ctx(&l));
        let lan = |s: &ListSpec| s.sections.iter().position(|s| s.heading == "On this network").unwrap();
        let join = s.sections[lan(&s)].rows[0].buttons[0].id;
        assert_eq!(p.press(join, 1_000), None, "asks first");
        // A domain that sorts before it arrives: it takes row 0.
        l.lan.insert(0, domain("10.0.0.4:24642", true));
        l.version += 1;
        let s = p.spec(&ctx(&l));
        assert_ne!(s.sections[lan(&s)].rows[0].buttons[0].id, join, "the new row 0 has its own slot");
        assert_eq!(s.sections[lan(&s)].rows[1].buttons[0].label, "Press again", "the asked domain still says so");
        assert_eq!(
            p.press(join, 1_001),
            Some(Action::Join(lan_at("10.0.0.5:24642"), Some(MemberKey([3; 32])))),
            "the domain first named, not row 0's"
        );
        // Gone from the list: a press of its slot does nothing.
        l.lan.remove(1);
        let _ = p.spec(&ctx(&l));
        assert_eq!(p.press(join, 1_002), None);
        assert_eq!(p.press(join, 1_003), None);
    }

    #[test]
    fn pings_show_in_buckets() {
        assert_eq!(
            [ping_bucket(3), ping_bucket(10), ping_bucket(49), ping_bucket(149), ping_bucket(900)],
            ["under 10 ms", "10-50 ms", "10-50 ms", "50-150 ms", "over 150 ms"]
        );
    }

    #[test]
    fn a_favourite_whose_key_changed_says_so_and_join_anyway_takes_the_new_key() {
        let changed = Domain {
            favourite: true,
            key_changed: true,
            not_joinable: Some("it answers with another key than the saved one".into()),
            key: Some(MemberKey([9; 32])),
            ..domain("10.0.0.1:24642", true)
        };
        let l = Listing { favourites: vec![changed], version: 1, ..Listing::default() };
        let mut p = SessionsPage::default();
        let s = p.spec(&ctx(&l));
        let row = &s.sections.iter().find(|s| s.heading == "Favourites").unwrap().rows[0];
        assert!(row.text.ends_with("(its key changed)"));
        assert_eq!((row.buttons[0].label.as_str(), row.buttons[0].enabled), ("Join anyway", true));
        assert_eq!(p.press(FAV_JOIN, 1_000), None);
        assert_eq!(p.press(FAV_JOIN, 1_001), Some(Action::TrustKey("10.0.0.1:24642".into(), MemberKey([9; 32]))));
    }

    /// (B7) Every row that can be joined, and the typed address, offer Connect beside Join: one press connects in
    /// the background (nothing is left, so it asks nothing first), with the row's key pinned as its Join's. It is off
    /// for a domain that can't be joined, during a swap, and once the player is in the most domains.
    #[test]
    fn connect_joins_in_the_background_at_one_press_while_there_is_room() {
        let sam = MemberKey([7; 32]);
        let l = Listing {
            favourites: vec![Domain { favourite: true, ..domain("10.0.0.1:24642", true) }],
            lan: vec![domain("10.0.0.2:24642", false), domain("10.0.0.3:24642", true)],
            recent: vec![Domain { player: Some(sam), key: Some(sam), ..domain("10.0.0.7:24642", true) }],
            version: 1,
            ..Listing::default()
        };
        let mut p = SessionsPage { typed: typed("10.0.0.9"), ..Default::default() };
        let s = p.spec(&ctx(&l));
        let b = ids(&s);
        // Slots, in the order first seen: the recent player 0, the favourite 1, the LAN's two 2 and 3.
        for on in [REC_CONNECT, FAV_CONNECT + 1, LAN_CONNECT + 3] {
            assert!(b.contains(&(on, true)), "{on:#x}: {b:x?}");
        }
        assert!(b.contains(&(LAN_CONNECT + 2, false)), "a domain that can't be joined can't be connected");
        let field = s.field.clone().unwrap();
        assert_eq!((field.buttons[1].id, field.buttons[1].label.as_str()), (CONNECT_TYPED, "Connect"));
        assert_eq!(
            p.press(LAN_CONNECT + 3, 1_000),
            Some(Action::Connect(lan_at("10.0.0.3:24642"), Some(MemberKey([3; 32]))))
        );
        assert_eq!(p.press(REC_CONNECT, 1_000), Some(Action::Connect(at("10.0.0.7:24642"), Some(sam))));
        assert_eq!(
            p.press(FAV_CONNECT + 1, 1_000),
            Some(Action::Connect(at("10.0.0.1:24642"), Some(MemberKey([3; 32]))))
        );
        assert_eq!(p.press(CONNECT_TYPED, 1_000), Some(Action::Connect(at("10.0.0.9:24642"), None)));
        // No room, or a swap: every Connect is off.
        for c in [Ctx { connect_room: false, ..ctx(&l) }, Ctx { busy: true, ..ctx(&l) }] {
            let off = ids(&p.spec(&c));
            for id in [REC_CONNECT, FAV_CONNECT + 1, LAN_CONNECT + 3, CONNECT_TYPED] {
                assert!(!off.contains(&(id, true)), "{id:#x}");
            }
            assert!(!p.spec(&c).field.unwrap().buttons[1].enabled);
        }
    }

    #[test]
    fn an_enter_left_over_from_another_session_cannot_restart_safe_mode() {
        let mut p = SessionsPage::default();
        let listing = Listing::default();
        let mut c = ctx(&listing);
        p.press(SAVED_HOME, 1000);
        let old = p.visible(&c).sections[0].rows[0].buttons[0].clone();
        assert_eq!(p.press(old.id, 1000), Some(Action::EnterHome));
        c.in_safe = true;
        let page = p.visible(&c);
        let buttons = &page.sections[0].rows[0].buttons;
        assert!(!buttons[0].enabled && buttons[0].label == "Safe mode");
        assert!(buttons[1].enabled && buttons[1].label == "Inventory");
        assert_eq!(p.press(old.id, 1001), None);
    }

    #[test]
    fn only_the_local_starter_has_start_over_on_the_current_row() {
        let listing = Listing::default();
        for w in Shipped::ALL {
            let mut p = SessionsPage::default();
            let mut c = Ctx { label: w.name(), shipped: Some(w), ..ctx(&listing) };
            let page = p.visible(&c);
            assert_eq!(p.directory.iter().filter(|b| b.label == w.name()).count(), 1);
            let start =
                page.sections[0].rows.iter().flat_map(|r| &r.buttons).find(|b| b.label == "Start over").unwrap().id;
            assert_eq!(p.press(start, 1000), None);
            assert!(p.message.as_ref().unwrap().contains("everything you did here is lost"));
            assert_eq!(p.press(start, 1001), Some(Action::Open(w)));
            c.shipped = None;
            let visitor = p.visible(&c);
            assert!(!visitor.sections[0].rows.iter().flat_map(|r| &r.buttons).any(|b| b.label == "Start over"));
            // A visit and a local starter with the same name get distinct, numbered entries.
            let name = w.name();
            let same: Vec<_> = p.directory.iter().filter(|b| b.label.rsplit(" / ").next() == Some(name)).collect();
            assert_eq!(same.len(), 2);
            assert_eq!(same[0].id, LIST);
            assert_eq!(same[0].label, format!("1 / {name}"));
            assert!(!same[0].enabled);
            assert_eq!(same[1].label, format!("2 / {name}"));
            assert!(same[1].enabled);
            let starter = same[1].id;
            assert_eq!(p.press(starter, 1001), None);
            let local = p.visible(&c);
            let row = &local.sections[0].rows[0];
            assert_eq!(row.text, name);
            assert_eq!(row.buttons[0].label, "Open");
            assert_eq!(p.press(row.buttons[0].id, 1002), None);
            assert_eq!(p.press(row.buttons[0].id, 1003), Some(Action::Open(w)));
        }
    }

    #[test]
    fn the_shipped_world_stays_selected_when_a_connection_arrives() {
        let mut p = SessionsPage::default();
        let listing = Listing::default();
        let mut c = Ctx { listing: None, ..ctx(&listing) };
        p.visible(&c);
        for w in Shipped::ALL {
            let select = p.directory.iter().find(|b| b.label == w.name()).unwrap().id;
            assert!(navigation(select));
            assert_eq!(p.press(select, 1000), None);
            let page = p.visible(&c);
            let row = &page.sections[0].rows[0];
            assert_eq!(row.text, w.name());
            let open = row.buttons[0].id;
            assert!(!navigation(open));
            assert_eq!(p.press(open, 1000), None);
            c.connected = vec![connected(9, "Ana", true, 4)];
            let after = p.visible(&c);
            assert_eq!(after.sections[0].rows[0].buttons[0].id, open);
            assert_eq!(p.press(open, 1001), Some(Action::Open(w)));
            c.connected.clear();
        }
    }

    /// The worlds that come with the game are listed with nothing else known (offline, no favourites), each with an Open
    /// that asks first and then names its own world; never during a swap. Red with the rows left off, or with the
    /// second press opening the other one.
    #[test]
    fn the_worlds_that_come_with_the_game_are_always_listed_and_open_after_asking() {
        let l = Listing::default();
        let mut p = SessionsPage::default();
        let c = Ctx { listing: None, ..ctx(&l) };
        let rows = |s: &ListSpec| {
            s.sections[0]
                .rows
                .iter()
                .filter(|r| r.buttons.iter().any(|b| (OPEN..OPEN_END).contains(&b.id)))
                .cloned()
                .collect::<Vec<_>>()
        };
        let shown = rows(&p.spec(&c));
        assert_eq!(
            shown.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
            ["Test course", "Tower game", "The Mercaz"]
        );
        for (w, r) in Shipped::ALL.into_iter().zip(&shown) {
            let open = &r.buttons[0];
            assert_eq!((open.label.as_str(), open.enabled), ("Open", true));
            assert!(owns(open.id));
            assert_eq!(p.press(open.id, 1_000), None, "asks first");
            let asked = rows(&p.spec(&c));
            let again = asked.iter().filter(|r| r.buttons[0].label == "Press again").map(|r| r.text.as_str());
            assert_eq!(again.collect::<Vec<_>>(), [w.name()]);
            assert_eq!(p.press(open.id, 1_001), Some(Action::Open(w)));
        }
        let failed = crate::tower::Failure {
            reason: "its script didn't compile on this PC".into(),
            help: crate::tower::Help::OpenAgain,
        };
        let c = Ctx { install: Some(crate::tower::Install::Failed(failed)), ..c };
        let told = rows(&p.spec(&c));
        assert!(told[1].detail.contains("didn't compile") && told[1].buttons[0].enabled, "and it can be opened again");
        assert_eq!(told[0].detail, Shipped::TestCourse.says());
        assert!(rows(&p.spec(&Ctx { busy: true, ..c })).iter().all(|r| !r.buttons[0].enabled), "not during a swap");
    }

    fn saved(n: u8) -> Listed {
        Listed {
            version: Version { domain: [7; 16], id: crate::home::versions::VersionId([n; 16]) },
            label: "Ann's garden".into(),
            about: crate::home::versions::About {
                whose: Whose::Others,
                saved: 990,
                people: vec![(MemberKey([2; 32]), "Ben".into()), (MemberKey([3; 32]), "Cleo".into())],
                merging: false,
                missing: 0,
                place: None,
            },
            bytes: 12 << 20,
            health: Health::Whole,
            later: crate::home::apart::Later::Unsaid,
        }
    }

    /// A saved version of a place has **Put back**: a press looks at what that would change, the row below says it, and only then a hold
    /// does it. A version of a whole domain has none, and neither has one that is under way.
    #[test]
    fn a_version_of_a_place_is_put_back_after_a_look_and_a_hold() {
        use crate::put_back::Step;
        let mut place = saved(3);
        place.about.place = Some(crate::home::versions::Place { name: "Mill".into(), pair: [1; 16], until: 0 });
        let v = place.version;
        let l = Listing { saved: vec![saved(2), place], ..Listing::default() };
        let mut p = SessionsPage::default();
        let back = |p: &mut SessionsPage, step: Option<Step>| {
            let rows = p.catalogue(&Ctx { back: step.map(|s| (v, s)), ..ctx(&l) }).domains.rows;
            let at = rows.iter().position(|r| r.buttons.iter().any(|b| b.label == "Put back"));
            let at = at.expect("the version of the place");
            assert_eq!(rows.iter().filter(|r| r.buttons.iter().any(|b| b.label == "Put back")).count(), 1);
            let b = rows[at].buttons.iter().find(|b| b.label == "Put back").unwrap().clone();
            (b, rows.get(at + 1).filter(|r| r.marks.is_none()).map(|r| r.text.clone()))
        };
        let (b, below) = back(&mut p, None);
        assert_eq!((b.enabled, below), (true, None));
        assert_eq!(p.held(b.id), None, "nobody has read yet what it changes");
        assert_eq!(p.press(b.id, 1_000), Some(Action::PutBack(v)));
        let (b, below) = back(&mut p, Some(Step::Ready { back: 3, gone: 14, skipped: 0 }));
        assert_eq!(below.as_deref(), Some("3 things come back, 14 go"));
        p.visible(&Ctx { back: Some((v, Step::Ready { back: 3, gone: 14, skipped: 0 })), ..ctx(&l) });
        assert_eq!((p.held(b.id), p.press(b.id, 1_000)), (Some(Filled::Back(v)), None));
        // While it is at it, the same button stops it.
        let at_it = Some((v, Step::Working { done: 1, all: 3 }));
        let rows = p.catalogue(&Ctx { back: at_it.clone(), ..ctx(&l) }).domains.rows;
        assert!(rows.iter().any(|r| r.text == "Putting it back: 1 of 3 things"));
        let labels =
            |label: &str| rows.iter().flat_map(|r| &r.buttons).filter(|b| b.label == label).collect::<Vec<_>>();
        assert!(labels("Put back").is_empty() && labels("Stop").len() == 1);
        assert!(labels("Stop")[0].enabled && labels("Stop")[0].id == b.id);
        p.visible(&Ctx { back: at_it, ..ctx(&l) });
        assert_eq!((p.held(b.id), p.press(b.id, 1_000)), (None, Some(Action::StopPutBack(v))));
    }

    /// Each saved version has a row with who was in it, when and how large, and opens or goes at the second press. The one that
    /// is open is this domain's row; a damaged one says so and can still be deleted; the list is one of the page's panes.
    #[test]
    fn saved_versions_are_listed_and_open_or_go_after_asking() {
        let lost = Listed { health: Health::Lost, label: String::new(), ..saved(3) };
        let own = Listed { about: crate::home::versions::About { whose: Whose::Own, ..saved(4).about }, ..saved(4) };
        let mut l = Listing { saved: vec![saved(1), saved(2), lost, own], ..Listing::default() };
        let mut p = SessionsPage::default();
        let rows = |p: &mut SessionsPage, c: &Ctx| -> Vec<Row> {
            let is = |r: &Row| r.buttons.iter().any(|b| (VERSION_OPEN..CARD_JOIN).contains(&b.id));
            p.spec(c).sections[0].rows.iter().filter(|r| is(r)).cloned().collect()
        };
        let shown = rows(&mut p, &ctx(&l));
        assert_eq!(
            shown.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
            [
                "Ann's garden, the others' version",
                "Ann's garden, the others' version",
                "A domain, the others' version",
                "Ann's garden, your version",
            ]
        );
        assert_eq!(shown[0].detail, "With Ben and Cleo / just now / 12.0 MB");
        assert_eq!(shown[3].detail, "just now / 12.0 MB");
        assert!(shown[2].detail.starts_with("It can't be read") && shown[2].dim);
        assert_eq!((shown[2].buttons[0].enabled, shown[2].buttons[1].enabled), (false, true));
        for (button, action) in [(0, Action::OpenSaved(saved(2).version)), (1, Action::DeleteSaved(saved(2).version))] {
            let id = shown[1].buttons[button].id;
            assert!(owns(id));
            assert_eq!(p.press(id, 1_000), None, "asks first");
            let asked = rows(&mut p, &ctx(&l));
            assert_eq!(
                (asked[1].buttons[button].label.as_str(), asked[0].buttons[button].label != "Press again"),
                ("Press again", true)
            );
            // A newer one that comes in between moves the rows, and not what was asked.
            l.saved.rotate_right(1);
            rows(&mut p, &ctx(&l));
            assert_eq!(p.press(id, 1_001), Some(action));
            l.saved.rotate_left(1);
        }
        l.kept = Some((saved(1).version, "it's open".into()));
        let c = Ctx { version: Some(saved(2).version), label: "Ann's garden, the others' version", ..ctx(&l) };
        let shown = rows(&mut p, &c);
        assert_eq!(shown.len(), 3, "the open one has the first row");
        assert!(shown[0].detail.starts_with("Couldn't be deleted: it's open"));
        assert_eq!(p.spec(&c).sections[0].rows[0].detail, "Here / Changes here are kept");
        // Each row of a domain has its own pane.
        p.visible(&ctx(&l));
        let named = |n: &str| p.directory.iter().filter(|b| b.label.contains(n)).count();
        assert_eq!((named("the others' version"), named("Test course")), (3, 1));
        assert!(rows(&mut p, &Ctx { busy: true, ..ctx(&l) }).iter().flat_map(|r| &r.buttons).all(|b| !b.enabled));
        assert!(rows(&mut p, &Ctx { in_safe: true, ..ctx(&l) }).iter().all(|r| !r.buttons[0].enabled));
    }

    /// A player's own version says whether it can be merged later. What is kept for a merge beside it has a row with whom it is for and how large it is, and goes at the second press; not while a game writes it.
    #[test]
    fn what_a_merge_needs_is_listed_and_goes_after_asking() {
        use crate::home::apart::Later;
        let own = |n: u8, later| Listed {
            about: crate::home::versions::About { whose: Whose::Own, ..saved(n).about },
            later,
            ..saved(n)
        };
        use crate::home::kept::Why;
        let log = |n: u8, why, out: &[u8], written| crate::home::kept::Listed {
            why,
            dir: format!("log-{n}").into(),
            label: "Ann's garden".into(),
            out: out.iter().map(|k| MemberKey([*k; 32])).collect(),
            bytes: 70 << 20,
            written,
        };
        let l = Listing {
            saved: vec![own(1, Later::Can), own(2, Later::Lacks)],
            logs: vec![
                log(1, Why::Over, &[2], false),
                log(2, Why::Own, &[], false),
                log(3, Why::Over, &[2, 3], true),
                log(4, Why::Open, &[2], false),
                log(5, Why::Unreadable, &[], false),
            ],
            ..Listing::default()
        };
        let mut p = SessionsPage::default();
        let rows = p.catalogue(&ctx(&l)).domains.rows;
        let detail = |has: &str| rows.iter().filter(|r| r.detail.contains(has)).count();
        assert_eq!((detail("Can be merged later"), detail("Can't be merged: some")), (1, 1));
        let logs: Vec<&Row> = rows.iter().filter(|r| r.text == "Ann's garden, kept for merging").collect();
        assert_eq!(logs.iter().map(|r| r.buttons[0].enabled).collect::<Vec<_>>(), [true, true, false, true, true]);
        assert!(logs[3].detail.starts_with("Kept because ") && logs[3].detail.contains(" was cut off when you left"));
        assert!(logs[4].detail.starts_with("It can't be read"), "nobody knows whether it can be merged");
        assert!(logs[0].detail.starts_with("Needed to merge what ") && logs[0].detail.ends_with("70.0 MB"));
        assert!(logs[1].detail.starts_with("Your game closed") && logs[2].detail.ends_with("Still being written"));
        let id = logs[1].buttons[0].id;
        assert_eq!(p.press(id, 1_000), None, "asks first");
        assert_eq!(p.press(id, 1_001), Some(Action::DeleteLog("log-2".into())));
        // Each has a pane of its own.
        p.visible(&ctx(&l));
        assert_eq!(p.directory.iter().filter(|b| b.label.contains("kept for merging")).count(), 5);
    }

    /// (Q10) How far behind this machine runs a domain shows on its row while the indicator's rule shows it: "4 s
    /// behind" before the connected row's detail, and on This domain's first row for the present one. Red with the
    /// figure left off the page.
    #[test]
    fn a_domain_s_row_says_how_far_behind_this_machine_runs_it() {
        let l = Listing::default();
        let mut p = SessionsPage::default();
        let con = |id: u32, behind_s| crate::session::Connected {
            home: false,
            id,
            label: "Ana's domain".into(),
            role: crate::session::Role::Joiner { opener: MemberKey([id as u8; 32]) },
            ready: true,
            joining: false,
            entering: false,
            behind_s,
            unlinked: Default::default(),
            port: None,
            line: None,
        };
        let s = p.spec(&Ctx { connected: vec![con(4, Some(4))], behind_s: Some(2), ..ctx(&l) });
        assert!(s.sections[0].rows[1].detail.starts_with("4 s behind"));
        assert!(s.sections[0].rows[1].detail.ends_with("Connected in the background"));
        assert!(s.sections[0].rows.iter().any(|r| r.detail.starts_with("2 s behind")), "{:?}", s.sections[0].rows);
        let s = p.spec(&Ctx { connected: vec![con(4, None)], ..ctx(&l) });
        assert!(!s.sections[0].rows[1].detail.contains("behind ·"), "none while hidden");
        assert!(s.sections[0].rows.iter().all(|r| !r.detail.contains("s behind")));
    }

    /// The connected rows follow the current domain. Disconnect asks first and keeps its target when the list moves.
    #[test]
    fn connected_domains_show_and_disconnect_asks_first() {
        let l = Listing::default();
        let mut p = SessionsPage::default();
        let home = p.spec(&Ctx { home: true, ..ctx(&l) });
        assert_eq!(home.sections[0].rows.len(), 1 + Shipped::ALL.len());
        assert!(home.sections[0].rows[0].buttons.iter().any(|b| b.id == crate::menu::Section::MyDomain.node()));
        let away = p.spec(&ctx(&l));
        assert_eq!(away.sections[0].rows.len(), 2 + Shipped::ALL.len());
        assert_eq!(away.sections[0].rows[1].text, "My Domain");
        let con = |id: u32, label: &str| crate::session::Connected {
            home: false,
            id,
            label: label.into(),
            role: crate::session::Role::Joiner { opener: MemberKey([id as u8; 32]) },
            ready: true,
            joining: false,
            entering: false,
            behind_s: None,
            unlinked: Default::default(),
            port: None,
            line: None,
        };
        let two = Ctx { connected: vec![con(4, "Ana's domain"), con(6, "Sam's domain")], ..ctx(&l) };
        let s = p.spec(&two);
        let rows = &s.sections[0].rows[1..];
        assert_eq!((rows[0].text.as_str(), rows[1].text.as_str()), ("Ana's domain", "Sam's domain"));
        let sam = rows[1].buttons[1].clone();
        assert_eq!(sam.label, "Disconnect");
        assert_eq!(p.press(sam.id, 1_000), None, "asks first");
        assert!(p.message.as_deref().is_some_and(|m| m.contains("Sam's domain")), "{:?}", p.message);
        // Ana's domain goes: Sam's moves up, and its button says so.
        let one = Ctx { connected: vec![con(6, "Sam's domain")], ..ctx(&l) };
        let s = p.spec(&one);
        assert_eq!(s.sections[0].rows[1].buttons[1].label, "Press again");
        assert_eq!(p.press(sam.id, 1_001), Some(Action::Disconnect(6)), "the domain first named");
        // A swap under way: no Disconnect.
        assert!(!p.spec(&Ctx { busy: true, ..one }).sections[0].rows[1].buttons[1].enabled);
    }

    /// (B7) A connected domain, connected in the background (ready: its world is in).
    fn connected(id: u32, label: &str, ready: bool, line: u8) -> crate::session::Connected {
        crate::session::Connected {
            home: false,
            id,
            label: label.into(),
            role: crate::session::Role::Joiner { opener: MemberKey([id as u8; 32]) },
            ready,
            joining: false,
            entering: false,
            behind_s: None,
            unlinked: Default::default(),
            port: None,
            line: Some(pe_seams::LineId(pe_seams::Hash([line; 32]))),
        }
    }

    fn turn(page: &ListSpec, label: &str) -> Option<u32> {
        page.sections
            .iter()
            .flat_map(|s| &s.rows)
            .flat_map(|r| &r.buttons)
            .find(|b| b.label == label && b.enabled)
            .map(|b| b.id)
    }

    #[test]
    fn access_pages_reach_every_invitee_and_remove_never_changes_target() {
        let listing = Listing::default();
        let mut c = ctx(&listing);
        c.invited = (1..=64).map(|i| MemberKey([i; 32])).collect();
        // The list is there while an invitation makes a difference.
        c.access = c.access.map(|a| crate::address::AccessNow { who: Who::Invited, ..a });
        let mut p = SessionsPage::default();
        p.press(ACCESS, 0);
        let mut seen = Vec::new();
        let mut last = 0;
        loop {
            let page = p.visible(&c);
            assert!(page.sections.iter().map(|s| s.rows.len()).sum::<usize>() <= 9);
            for r in page.sections.iter().flat_map(|s| &s.rows).filter(|r| r.text.starts_with("Invited:")) {
                last = r.buttons[0].id;
                let Some(Action::Uninvite(key)) = p.press(last, 0) else { panic!("missing key") };
                seen.push(key);
            }
            let Some(next) = turn(&page, "Next") else { break };
            assert!(seen.len() <= 64);
            p.press(next, 0);
        }
        assert_eq!(seen, c.invited);
        c.invited.reverse();
        p.visible(&c);
        assert_eq!(p.press(last, 0), Some(Action::Uninvite(MemberKey([64; 32]))));
        c.invited.clear();
        let short = p.visible(&c);
        assert!(turn(&short, "Next").is_none(), "clamped to the last remaining page");
        // By invitation the last row left is the line on how to invite somebody new.
        assert!(short.sections.iter().flat_map(|s| &s.rows).any(|r| r.text == PRIVATE_FIRST));
        assert!(p.press(last, 0).is_none(), "a departed row cannot remove another invite");
    }

    #[test]
    fn find_pages_keep_the_field_and_reach_the_last_saved_address() {
        let l = Listing {
            favourites: (1..=64).map(|i| domain(&format!("192.0.2.{i}:24642"), true)).collect(),
            ..Default::default()
        };
        let c = ctx(&l);
        let mut p = SessionsPage::default();
        p.press(FIND, 0);
        let mut page = p.visible(&c);
        assert_eq!(turn(&page, "Previous"), None);
        for _ in 0..16 {
            let Some(next) = turn(&page, "Next") else { break };
            p.press(next, 0);
            page = p.visible(&c);
            assert!(page.field.is_some());
        }
        let forget = page
            .sections
            .iter()
            .flat_map(|s| &s.rows)
            .find(|row| row.text.ends_with("192.0.2.64:24642"))
            .and_then(|row| row.buttons.iter().find(|b| b.label == "Forget"))
            .expect("last favourite")
            .id;
        assert_eq!(p.press(forget, 0), Some(Action::Forget("192.0.2.64:24642".into())));
        p.press(turn(&page, "Previous").expect("can turn back"), 0);
        assert!(turn(&p.visible(&c), "Next").is_some());
    }

    #[test]
    fn domains_opens_with_each_connection_and_no_discovery_rows() {
        let listing = Listing { lan: vec![domain("192.0.2.3:24642", true)], ..Listing::default() };
        let ctx = Ctx { connected: vec![connected(4, "Ana's domain", true, 1)], ..ctx(&listing) };
        let mut page = SessionsPage::default();
        page.view(&ctx);
        let lock = page.shared.lock().unwrap();
        let spec = lock.spec();
        assert!(page.directory.iter().any(|b| b.label == "Ana's domain"));
        assert!(!spec.sections.iter().any(|s| s.rows.iter().any(|r| r.text == "Ana's domain")));
        assert!(spec.field.is_none());
        assert!(!ids(spec).contains(&(ENTER, true)));
        drop(lock);
        let pick = page.directory.iter().find(|b| b.label == "Ana's domain").unwrap().id;
        page.press(pick, 0);
        let selected = page.visible(&ctx);
        let spec = &selected;
        assert!(ids(spec).contains(&(ENTER, true)));
        assert!(!ids(spec).iter().any(|(id, _)| (LAN_JOIN..LAN_JOIN + SLOTS).contains(id)));
    }

    fn cards(remembered: bool, lines: &[u8]) -> crate::browse::DomainRow {
        let id = [0x82; 16];
        let sessions = lines
            .iter()
            .map(|&line| {
                let mut row = domain("192.0.2.4:24642", true);
                row.line = Some([line; 32]);
                row.tag = Some([line; 4]);
                row.domain = Some(id);
                row.browsable = true;
                crate::browse::LiveSession { via: row.key.unwrap(), row }
            })
            .collect();
        crate::browse::DomainRow {
            id,
            label: "Water Court".into(),
            remembered,
            saved_locally: remembered,
            admitted_unix: None,
            joined_now: false,
            read_only: false,
            sessions,
        }
    }

    fn offline(i: u8, then: u64) -> crate::browse::DomainRow {
        let mut d = cards(true, &[]);
        d.id = [i; 16];
        d.saved_locally = false;
        d.admitted_unix = Some(then);
        d.label = "Sam's domain".into();
        d
    }

    #[test]
    fn directory_warns_only_on_lookalikes() {
        let mut l = Listing { domains: vec![cards(false, &[121])], ..Default::default() };
        let mut p = SessionsPage::default();
        p.visible(&ctx(&l));
        let pick = p.directory.iter().find(|b| b.label == "Water Court").expect("a new domain").id;
        p.press(pick, 0);
        let page = p.visible(&ctx(&l));
        let card = &page.sections[0].rows[0];
        assert!(!card.text.contains("Unverified"));
        assert!(!card.text.contains("79797979"));
        assert_eq!(card.marks.unwrap().friend_open, Some(true));
        l.domains.push(offline(0x82, 800));
        let page = p.visible(&ctx(&l));
        assert!(p.directory.iter().any(|b| b.label.starts_with("Unverified")));
        assert!(page.sections[0].rows[0].text.contains("Unverified"));
        l.domains.pop();
        l.domains[0].label = "My Domain".into();
        p.visible(&ctx(&l));
        assert_eq!(p.directory.iter().filter(|b| b.label == "My Domain").count(), 1);
        assert!(p.directory.iter().any(|b| b.label.contains("Unverified")));
    }

    #[test]
    fn directory_distinguishes_same_named_visits_even_in_the_same_minute() {
        let l = Listing { domains: vec![offline(10, 880), offline(11, 878), offline(12, 640)], ..Default::default() };
        let mut p = SessionsPage::default();
        p.visible(&ctx(&l));
        let names: std::collections::BTreeSet<_> =
            p.directory.iter().filter(|b| b.label.contains("Sam's domain")).map(|b| &b.label).collect();
        assert_eq!(names.len(), 3);
        assert_eq!(names.iter().filter(|name| name.contains("2 min ago")).count(), 2);
        assert!(names.iter().any(|name| name.contains("6 min ago")));
    }

    #[test]
    fn directory_forget_expires_when_a_session_appears() {
        let mut l = Listing { domains: vec![offline(0x82, 600)], ..Default::default() };
        let mut p = SessionsPage::default();
        p.visible(&ctx(&l));
        let pick = p.directory.iter().find(|b| b.label == "Sam's domain").unwrap().id;
        p.press(pick, 0);
        let page = p.visible(&ctx(&l));
        let forget = page.sections[0].rows[0].buttons.iter().find(|b| b.label == "Forget").expect("offline visit").id;
        assert_eq!(p.press(forget, 1000), None);
        assert_eq!(p.visible(&ctx(&l)).sections[0].rows[0].buttons[0].label, "Press again");
        l.domains[0].sessions = cards(false, &[120]).sessions;
        let page = p.visible(&ctx(&l));
        assert!(!ids(&page).iter().any(|&(id, _)| id == forget));
        assert_eq!(p.press(forget, 1001), None);
    }

    #[test]
    fn directory_recognizes_a_new_connection_before_the_browser_refreshes() {
        let l = Listing { domains: vec![cards(false, &[119])], ..Default::default() };
        let mut c = Ctx { connected: vec![connected(19, "Water Court", false, 119)], ..ctx(&l) };
        let mut p = SessionsPage::default();
        p.visible(&c);
        let pick = p.directory.iter().rev().find(|b| b.label.contains("Water Court")).unwrap().id;
        p.press(pick, 0);
        let connecting = p.visible(&c);
        let card = &connecting.sections[0].rows[0];
        assert_eq!(card.detail, "Connecting");
        assert!(card.buttons.iter().all(|b| !b.enabled));
        let _joined = crate::domains::joined_on(l.domains[0].id, [119; 32]);
        c.connected[0].ready = true;
        let page = p.visible(&c);
        assert_eq!(p.directory.iter().filter(|b| b.label.contains("Water Court")).count(), 1);
        assert_eq!(page.sections[0].rows.len(), 1);
        let connected = &page.sections[0].rows[0];
        assert_eq!(connected.detail, "Connected in the background");
        assert_eq!(connected.marks.unwrap().friend_open, Some(true));
        assert!(connected.buttons.iter().any(|b| b.label == "Enter"));
    }

    #[test]
    fn atlas_shows_two_timelines_once_and_keeps_join_pinned_to_the_second() {
        let l = Listing { domains: vec![cards(true, &[81, 82])], ..Default::default() };
        let c = Ctx { home: true, here_line: Some([81; 32]), ..ctx(&l) };
        let mut p = SessionsPage::default();
        let page = p.visible(&c);
        assert_eq!(p.directory.iter().filter(|b| b.label == "My Domain").count(), 1);
        assert!(!p.directory.iter().any(|b| b.label == "Water Court"));
        let timelines: Vec<_> = page.sections[0].rows.iter().filter(|r| r.marks.is_some()).collect();
        assert_eq!(timelines.len(), 2);
        assert_eq!(timelines[0].marks.as_ref().unwrap().friend_open, Some(true));
        assert_eq!(timelines[1].marks.as_ref().unwrap().joined, Some(false));
        assert!(!timelines[1].buttons.iter().any(|b| b.label == "Inventory"));
        let join = timelines[1].buttons.iter().find(|b| b.label == "Join" && b.enabled).unwrap().id;
        assert_eq!(p.press(join, 1_000), None);
        let d = &l.domains[0].sessions[1].row;
        assert_eq!(p.press(join, 1_001), Some(Action::Join(lan_target(d).unwrap(), d.key)));
    }

    #[test]
    fn atlas_keeps_an_unverified_home_copy_apart_even_with_the_same_line() {
        let mut copy = cards(false, &[83]);
        copy.label = "My Domain".into();
        let l = Listing { domains: vec![cards(true, &[]), copy], ..Default::default() };
        let c = Ctx {
            connected: vec![crate::session::Connected { home: true, ..connected(12, "Home", true, 83) }],
            ..ctx(&l)
        };
        let mut p = SessionsPage::default();
        p.visible(&c);
        let pick = p.directory.iter().find(|b| b.label.contains("Unverified")).expect("separate warning").id;
        p.press(pick, 0);
        let page = p.visible(&c);
        let row = &page.sections[0].rows[0];
        let marks = row.marks.as_ref().unwrap();
        assert_ne!(marks.saved, Some(true));
        assert_ne!(marks.joined, Some(true));
        assert!(row.detail.contains("Unverified") || row.text.contains("Unverified"));
        assert!(!row.buttons.iter().any(|b| matches!(b.label.as_str(), "Inventory" | "Enter" | "Disconnect")));
    }

    #[test]
    fn atlas_refuses_a_stale_confirmation_when_the_timeline_changes() {
        let mut l = Listing { domains: vec![cards(false, &[84])], ..Default::default() };
        let mut p = SessionsPage::default();
        p.visible(&ctx(&l));
        let pick = p.directory.iter().find(|b| b.label.contains("Water Court")).expect("open via friend").id;
        p.press(pick, 0);
        let page = p.visible(&ctx(&l));
        let join = page.sections[0].rows[0].buttons.iter().find(|b| b.label == "Join").unwrap().id;
        assert_eq!(p.press(join, 1_000), None);
        l.domains[0].sessions[0].row.line = Some([85; 32]);
        let changed = p.visible(&ctx(&l));
        assert!(!ids(&changed).iter().any(|&(id, _)| id == join));
        assert_eq!(p.press(join, 1_001), None);
    }

    #[test]
    fn atlas_joining_a_copy_does_not_make_it_the_saved_home() {
        let d = cards(true, &[]);
        let _joined = crate::domains::joined_on(d.id, [86; 32]);
        let l = Listing { domains: vec![d], ..Default::default() };
        let c = Ctx { here_line: Some([86; 32]), label: "My Domain", ..ctx(&l) };
        let mut p = SessionsPage::default();
        let page = p.visible(&c);
        assert_eq!(p.directory.iter().filter(|b| b.label == "My Domain").count(), 1);
        assert!(p.directory[0].label.contains("Unverified"));
        let row = &page.sections[0].rows[0];
        assert_eq!(row.marks.unwrap().saved, Some(false));
        assert_eq!(row.marks.unwrap().joined, Some(true));
        assert!(!row.buttons.iter().any(|b| b.label == "Inventory"));
        p.press(SAVED_HOME, 0);
        let home = p.visible(&c);
        assert_eq!(home.sections[0].rows.len(), 1);
        assert_eq!(home.sections[0].rows[0].marks.unwrap().joined, Some(false));
    }

    #[test]
    fn a_known_session_of_home_elsewhere_has_its_own_label_and_no_home_controls() {
        let d = cards(true, &[118]);
        let _joined = crate::domains::joined_on(d.id, [118; 32]);
        let l = Listing { domains: vec![d], ..Default::default() };
        let c = Ctx { here_line: Some([118; 32]), label: "My Domain", ..ctx(&l) };
        let mut p = SessionsPage::default();
        let page = p.visible(&c);
        assert!(p.directory[0].label.starts_with("Copy of My Domain, via "));
        let row = &page.sections[0].rows[0];
        assert_eq!(row.marks.unwrap().saved, Some(false));
        assert!(!row.buttons.iter().any(|b| b.label == "Inventory"));
    }

    #[test]
    fn forgetting_is_bound_to_the_visit_and_requires_two_presses() {
        let mut l = Listing { domains: vec![offline(77, 700)], ..Default::default() };
        let mut p = SessionsPage::default();
        p.visible(&ctx(&l));
        let pick = p.directory.iter().find(|b| b.label == "Sam's domain").unwrap().id;
        p.press(pick, 0);
        let page = p.visible(&ctx(&l));
        let forget = page.sections[0].rows[0].buttons[0].id;
        assert_eq!(p.press(forget, 1000), None);
        l.domains[0].admitted_unix = Some(900);
        p.visible(&ctx(&l));
        assert_eq!(p.press(forget, 1001), None);
        let pick = p.directory.iter().find(|b| b.label == "Sam's domain").unwrap().id;
        p.press(pick, 0);
        let fresh = p.visible(&ctx(&l)).sections[0].rows[0].buttons[0].id;
        assert_eq!(p.press(fresh, 1002), None);
        assert_eq!(p.press(fresh, 1003), Some(Action::ForgetDomain([77; 16], 900)));
    }

    #[test]
    fn atlas_groups_two_local_sessions_and_keeps_their_actions_on_their_own_lines() {
        let mut d = cards(true, &[87, 88, 89]);
        d.saved_locally = false;
        let _a = crate::domains::joined_on(d.id, [87; 32]);
        let _b = crate::domains::joined_on(d.id, [88; 32]);
        d.sessions[2].row.not_joinable = Some("full".into());
        let l = Listing { domains: vec![d], ..Default::default() };
        let c = Ctx {
            label: "Water Court",
            here_line: Some([87; 32]),
            connected: vec![connected(16, "Water Court", true, 88)],
            ..ctx(&l)
        };
        let mut p = SessionsPage::default();
        let page = p.visible(&c);
        assert_eq!(p.directory.iter().filter(|b| b.label == "Water Court").count(), 1);
        let rows = &page.sections[0].rows;
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].detail, "Here");
        let enter = rows[1].buttons.iter().find(|b| b.label == "Enter").unwrap();
        assert_eq!(p.press(enter.id, 0), Some(Action::Enter(16)));
        assert!(rows[2].detail.contains("full"));
        let buttons = &rows[2].buttons;
        assert!(!buttons[0].enabled && !buttons[1].enabled && buttons[2].enabled);
        assert_eq!(p.press(buttons[1].id, 0), None);
        let r = &l.domains[0].sessions[2].row;
        assert_eq!(p.press(buttons[2].id, 0), Some(Action::Browse(lan_target(r).unwrap(), r.key, r.label.clone())));
    }

    #[test]
    fn atlas_keeps_an_offline_selection_even_when_more_than_half_the_slots_are_full() {
        let domains = (0..=SLOTS / 2)
            .map(|i| {
                let mut d = cards(true, &[]);
                d.saved_locally = false;
                d.id = u128::from(i).to_le_bytes();
                d.label = format!("Court {i}");
                d
            })
            .collect();
        let mut listing = Listing { domains, ..Default::default() };
        let mut p = SessionsPage::default();
        p.visible(&ctx(&listing));
        let pick = p.directory.iter().find(|b| b.label == "Court 777").unwrap().id;
        p.press(pick, 0);
        listing.domains.reverse();
        let page = p.visible(&ctx(&listing));
        let row = &page.sections[0].rows[0];
        assert_eq!(row.text, "Court 777");
        assert!(row.buttons.is_empty());
        assert_eq!(row.marks.unwrap().friend_open, Some(false));
    }

    #[test]
    fn one_list_keeps_the_saved_home_alongside_other_domains_and_combines_its_marks() {
        let l = Listing::default();
        let mut p = SessionsPage::default();
        let mut c = Ctx { label: "West Quay", ..ctx(&l) };
        // Also cover the stale background snapshot just after travelling home.
        for (here, connected_home) in [(false, false), (false, true), (true, false), (true, true)] {
            c.home = here;
            c.connected.clear();
            if connected_home {
                c.connected.push(crate::session::Connected { home: true, ..connected(9, "Home", true, 7) });
            }
            p.reset_pane();
            p.visible(&c);
            assert_eq!(p.directory.iter().filter(|r| r.label == "West Quay").count(), usize::from(!here));
            assert_eq!(p.directory.iter().filter(|r| r.label == "My Domain").count(), 1);
            let home = p.directory.iter().find(|r| r.label == "My Domain").unwrap().id;
            p.press(home, 0);
            let spec = p.visible(&c);
            let rows = &spec
                .sections
                .iter()
                .find(|s| s.rows.iter().any(|r| r.text == "My Domain"))
                .expect("home visible on opening without changing categories")
                .rows;

            let homes: Vec<_> = rows.iter().filter(|r| r.text == "My Domain").collect();
            assert_eq!(homes.len(), 1);
            assert_eq!(
                homes[0].detail,
                if here {
                    "Here"
                } else if connected_home {
                    "Connected in the background"
                } else {
                    ""
                }
            );
            assert_eq!(
                homes[0].marks,
                Some(DomainMarks { saved: Some(true), joined: Some(here || connected_home), ..Default::default() })
            );
            assert!(homes[0].buttons.iter().any(|b| b.label == "Inventory"));
            assert_eq!(homes[0].buttons.iter().any(|b| b.label == "Enter"), !here);
            if !here && !connected_home {
                assert_eq!(homes[0].buttons[0].label, "Enter");
                assert_eq!(p.press(homes[0].buttons[0].id, 1000), Some(Action::EnterHome));
                c.busy = true;
                // Recovery controls precede the selected domain while busy.
                assert!(ids(&p.visible(&c)).contains(&(ENTER_HOME, false)));
                assert_eq!(p.press(ENTER_HOME, 1001), None);
                c.busy = false;
            }
        }
    }

    #[test]
    fn atlas_panes_keep_actions_scoped_and_home_appears_once_even_when_connected() {
        let l = Listing::default();
        let mut p = SessionsPage::default();
        let home = crate::session::Connected { home: true, ..connected(11, "Our house", true, 7) };
        let c = Ctx { connected: vec![home], label: "West Quay", ..ctx(&l) };
        let here = p.visible(&c);
        assert_eq!(here.sections.len(), 1);
        let rows = &here.sections[0].rows;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text, "West Quay");
        assert_eq!(p.directory.iter().filter(|b| !b.enabled).map(|b| b.id).collect::<Vec<_>>(), [LIST]);
        assert_eq!(
            p.directory.iter().map(|b| b.label.as_str()).collect::<Vec<_>>(),
            ["West Quay", "My Domain", "Test course", "Tower game", "The Mercaz", "Find", "Access"]
        );
        p.press(p.directory[1].id, 0);
        let detail = p.visible(&c);
        assert!(detail.sections[0].rows[0].buttons.iter().any(|b| b.id == crate::menu::Section::MyDomain.node()));
        p.press(FIND, 1000);
        assert_eq!(p.visible(&c).field.unwrap().id, Some(FIELD));
        p.press(FIELD, 1000);
        assert!(p.focused());
        p.press(ACCESS, 1000);
        let access = p.visible(&c);
        assert!(access.field.is_none() && !p.focused());
        assert!(ids(&access).contains(&(JOIN + 1, true)));
        let busy = Ctx { busy: true, session_buttons: vec![Button::new(crate::menu::id::CANCEL, "Cancel")], ..c };
        assert!(ids(&p.visible(&busy)).contains(&(crate::menu::id::CANCEL, true)));
        p.press(LIST, 1000);
        assert_eq!(p.visible(&busy).sections.len(), 1);
        p.press(FIND, 1000);
        p.reset_pane();
        assert_eq!(p.pane, LIST);
    }

    /// (B7, E2) Each connected domain offers Enter, at one press. One still coming in says so, and once its Enter was
    /// pressed, that this machine will enter it, with Stay here in Enter's place.
    #[test]
    fn a_connected_domain_offers_enter_and_one_still_coming_in_stay_here() {
        let l = Listing::default();
        let mut p = SessionsPage::default();
        let c = Ctx {
            connected: vec![connected(4, "Ana's domain", true, 1), connected(6, "Sam's domain", false, 2)],
            ..ctx(&l)
        };
        let s = p.spec(&c);
        let rows = &s.sections[0].rows[1..];
        let (ana, sam) = (&rows[0].buttons[0], &rows[1].buttons[0]);
        assert_eq!((ana.label.as_str(), ana.enabled, sam.label.as_str(), sam.enabled), ("Enter", true, "Enter", true));
        assert!(rows[1].detail.starts_with("Connecting"), "{}", rows[1].detail);
        assert_eq!(p.press(ana.id, 1_000), Some(Action::Enter(4)), "one press");
        assert_eq!(p.press(sam.id, 1_000), Some(Action::Enter(6)), "it is entered once its world is in");
        let mut c = c;
        c.connected[1].entering = true;
        let row = p.spec(&c).sections[0].rows[2].clone();
        assert!(row.detail.contains("you'll enter it"), "{}", row.detail);
        assert_eq!(row.buttons[0].label, "Stay here");
        assert_eq!(p.press(row.buttons[0].id, 1_000), Some(Action::StayHere));
        // Its world is in and it has yet to reach its present: the row says why nothing happens yet.
        c.connected[1].ready = true;
        let row = p.spec(&c).sections[0].rows[2].clone();
        assert!(row.detail.contains("catching up") && row.buttons[0].label == "Stay here", "{row:?}");
        assert!(!p.spec(&Ctx { busy: true, ..c }).sections[0].rows[1].buttons[0].enabled, "not during a swap");
    }

    /// (B7) A row whose card names the present domain's line says "You're here" and offers nothing to join; one whose
    /// card names a connected domain's line offers Enter there in place of Join, and no Connect; others are as they
    /// were.
    #[test]
    fn rows_for_domains_you_re_in_already_offer_enter_or_nothing() {
        let row = |addr: &str, line: u8| Domain { line: Some([line; 32]), ..domain(addr, true) };
        let l = Listing {
            lan: vec![row("10.0.0.1:24642", 1), row("10.0.0.2:24642", 2), row("10.0.0.3:24642", 3)],
            version: 1,
            ..Listing::default()
        };
        let mut p = SessionsPage::default();
        let c = Ctx { here_line: Some([1; 32]), connected: vec![connected(6, "Sam's domain", true, 2)], ..ctx(&l) };
        let s = p.spec(&c);
        let lan = &s.sections.iter().find(|s| s.heading == "On this network").unwrap().rows;
        let labels = |r: &Row| r.buttons.iter().map(|b| (b.label.clone(), b.enabled)).collect::<Vec<_>>();
        assert_eq!(labels(&lan[0])[..2], [("You're here".into(), false), ("Connect".into(), false)]);
        assert_eq!(labels(&lan[1])[..2], [("Enter".into(), true), ("Connected".into(), false)]);
        assert_eq!(labels(&lan[2])[..2], [("Join".into(), true), ("Connect".into(), true)]);
        assert_eq!(p.press(lan[1].buttons[0].id, 1_000), Some(Action::Enter(6)), "Enter Sam's domain");
        // Still being joined: it isn't connected yet, and Enter waits for it.
        let c = Ctx { connected: vec![connected(6, "Sam's domain", false, 2)], ..c };
        let s = p.spec(&c);
        let sam = &s.sections.iter().find(|s| s.heading == "On this network").unwrap().rows[1];
        assert_eq!(labels(sam)[..2], [("Enter".into(), true), ("Connecting".into(), false)]);
    }

    #[test]
    fn every_id_the_page_makes_is_its_own_and_none_is_the_menu_s() {
        let l = Listing {
            favourites: vec![domain("10.0.0.1:1", true)],
            lan: vec![domain("10.0.0.2:1", true)],
            recent: vec![Domain { player: Some(MemberKey([7; 32])), ..domain("10.0.0.7:1", true) }],
            saved: vec![saved(1), saved(2)],
            version: 1,
            ..Listing::default()
        };
        let mut p = SessionsPage::default();
        let s = p.spec(&Ctx { connected: vec![connected(4, "Ana's domain", true, 1)], ..ctx(&l) });
        for (id, _) in ids(&s) {
            let menu = [crate::menu::id::NEW_SESSION, crate::menu::Section::MyDomain.node()];
            assert_eq!(owns(id), !menu.contains(&id), "{id:#x}");
        }
        let field = s.field.unwrap();
        assert!(field.id.is_some_and(owns), "the address box");
        for b in field.buttons {
            assert!(owns(b.id));
        }
        assert!(!owns(pe_render::page_list::KEY_BASE), "no keypad");
    }

    /// (One endpoint) Two domains open on one machine are two LAN rows at one address: each has its own buttons, and
    /// each Join names its own session by its tag. Red with rows slotted by address alone (one slot for both).
    #[test]
    fn two_domains_of_one_machine_are_two_rows_each_joining_its_own() {
        let one = Domain { tag: Some([1; 4]), label: "one".into(), ..domain("10.0.0.3:24642", true) };
        let two = Domain { tag: Some([2; 4]), label: "two".into(), ..domain("10.0.0.3:24642", true) };
        let l = Listing { lan: vec![one, two], ..Listing::default() };
        let mut p = SessionsPage::default();
        let s = p.spec(&ctx(&l));
        let lan = &s.sections.iter().find(|x| x.heading == "On this network").unwrap().rows;
        let join = |r: &Row| r.buttons.iter().find(|b| b.label == "Join").expect("Join").id;
        assert_ne!(join(&lan[0]), join(&lan[1]), "a slot each");
        let at: std::net::SocketAddr = "10.0.0.3:24642".parse().unwrap();
        for (r, t) in [(&lan[0], [1; 4]), (&lan[1], [2; 4])] {
            assert_eq!(p.press(join(r), 1_000), None, "asks first");
            assert_eq!(
                p.press(join(r), 1_001),
                Some(Action::Join(crate::address::Target::Session(at, t), Some(MemberKey([3; 32]))))
            );
        }
    }

    /// (Q6 slice 3b) A row whose card says browsable offers Browse, which browses its card's address with its key and
    /// name; a row whose card doesn't has it off, and pressing it does nothing; the typed address browses too, its key
    /// left to its card. Red with no Browse button. (One endpoint) A LAN row names its session by its card's tag, so
    /// a machine's other domain is the one browsed, joined or connected; a favourite is asked by its address alone.
    #[test]
    fn a_browsable_row_offers_browse_and_a_press_browses_it() {
        let ana = MemberKey([4; 32]);
        let row = |label: &str, at: &str, browsable| Domain {
            address: at.into(),
            at: Some(at.parse().unwrap()),
            label: label.into(),
            players: Some((1, 8)),
            ping_ms: Some(3),
            not_joinable: None,
            key: Some(ana),
            key_changed: false,
            line: Some([2; 32]),
            browsable,
            favourite: false,
            player: None,
            tag: Some([1, 2, 3, 4]),
            invited: false,
            domain: None,
        };
        let l = Listing {
            lan: vec![row("Ana's domain", "10.0.0.3:24642", true), row("Sam's domain", "10.0.0.4:24642", false)],
            favourites: vec![Domain { favourite: true, ..row("Ana's domain", "10.0.0.3:24642", true) }],
            ..Listing::default()
        };
        let ana_s = crate::address::Target::Session("10.0.0.3:24642".parse().unwrap(), [1, 2, 3, 4]);
        let mut p = SessionsPage::default();
        let s = p.spec(&ctx(&l));
        let lan = &s.sections.iter().find(|x| x.heading == "On this network").unwrap().rows;
        let button = |r: &Row, label: &str| r.buttons.iter().find(|b| b.label == label).cloned().expect(label);
        let browse = |r: &Row| button(r, "Browse");
        assert!(browse(&lan[0]).enabled, "browsable: on");
        assert!(!browse(&lan[1]).enabled, "not browsable: off");
        assert_eq!(
            p.press(browse(&lan[0]).id, 1_000),
            Some(Action::Browse(ana_s.clone(), Some(ana), "Ana's domain".into()))
        );
        assert_eq!(p.press(browse(&lan[1]).id, 1_000), None);
        assert_eq!(p.press(button(&lan[0], "Connect").id, 1_000), Some(Action::Connect(ana_s.clone(), Some(ana))));
        let join = button(&lan[0], "Join").id;
        assert_eq!(p.press(join, 1_000), None, "asks first");
        assert_eq!(p.press(join, 1_001), Some(Action::Join(ana_s, Some(ana))));
        let fav = &s.sections.iter().find(|x| x.heading == "Favourites").unwrap().rows;
        assert_eq!(
            p.press(browse(&fav[0]).id, 1_002),
            Some(Action::Browse(at("10.0.0.3:24642"), Some(ana), "Ana's domain".into())),
            "a favourite by its address"
        );
        p.paste("10.0.0.9");
        assert_eq!(p.press(BROWSE_TYPED, 1_000), Some(Action::Browse(at("10.0.0.9:24642"), None, "10.0.0.9".into())));
    }

    /// Disconnect names who may lose touch in the domain it leaves.
    #[test]
    fn disconnect_names_who_may_lose_touch() {
        let (l, c) = (Listing::default(), MemberKey([9; 32]));
        for who in [vec![], vec![c]] {
            let away =
                crate::session::Connected { unlinked: who.clone().into(), ..connected(7, "Water Court", true, 7) };
            let mut p = SessionsPage::default();
            let s = p.spec(&Ctx { connected: vec![away], ..ctx(&l) });
            let buttons = s.sections.iter().flat_map(|x| &x.rows).flat_map(|r| &r.buttons);
            let id = buttons.into_iter().find(|b| b.label == "Disconnect").expect("its button").id;
            assert_eq!(p.press(id, 1_000), None);
            let said = p.message.clone().expect("what the second press does");
            let named = crate::unlinked::warning(&vec![c].into()).is_some_and(|w| said.ends_with(&w));
            assert_eq!(named, !who.is_empty(), "{said}");
            assert_eq!(p.press(id, 1_001), Some(Action::Disconnect(7)));
        }
    }

    /// Opening another world and joining another domain each name who may lose touch by it; with
    /// everybody connected they say what they always did.
    #[test]
    fn leaving_for_another_domain_names_who_may_lose_touch() {
        let l = Listing::default();
        let c = MemberKey([9; 32]);
        for who in [vec![], vec![c]] {
            let mut p = SessionsPage::default();
            p.spec(&Ctx { unlinked: who.clone().into(), ..ctx(&l) });
            p.typed.set("10.0.0.7");
            for id in [OPEN, JOIN_TYPED] {
                assert_eq!(p.press(id, 1_000), None);
                let said = p.message.clone().expect("what the second press does");
                let named = crate::unlinked::warning(&vec![c].into()).is_some_and(|w| said.ends_with(&w));
                assert_eq!(named, !who.is_empty(), "{said}");
            }
        }
    }
}
