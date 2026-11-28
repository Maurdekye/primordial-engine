//! The Gnomon's Sessions page (M2 F2, app.md 4.4): this domain and who may join it, Favourites and the LAN's domains
//! with their live status, and Add address with a keypad. Drawn by pe-render's `page_list` (a `PageView`), fed from
//! [`crate::browse`]; joins go to the session manager as `Want::JoinAddress`.
//!
//! - **Ids** are [`BASE`] and up, and the keypad's keys pe-render's `KEY_BASE` and up; the menu hands every press of
//!   one to [`SessionsPage::press`]. A row's buttons carry a **slot** that names its domain (its list and address) for
//!   the page's life, not its place in the list, so a press after the list moved still names the domain the player
//!   saw, and a Join's second press joins only that domain (@shader-reviewer's M2 on f4ac4171). The plain page's own buttons (Invite a friend, New session, Cancel) keep the menu's
//!   ids and actions.
//! - **Join asks first,** as the menu's Join does: the first press says what happens on its button ("Press again"),
//!   and only a second press of the same button within 10 s joins.
//! - **A favourite whose key changed** shows it, and its Join reads "Join anyway": the second press takes the new key
//!   and joins.
//! - **The image** is redrawn only when the spec changes (pe-render's cache): the listing's `version`, the typed text, a
//!   message, a hover.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use pe_render::gnomon::{PageHit, PageView};
use pe_render::menu::Button;
use pe_render::page_list::{Field, KEY_BASE, KEYS, ListPage, ListSpec, Row, Section};
use pe_seams::MemberKey;
use pe_world::components::Visibility;

use crate::browse::{Listing, Row as Domain};

/// The page's first id.
pub const BASE: u32 = 0x2_0000;
const VIS: u32 = BASE + 1; // + Visibility::code()
const ADD: u32 = BASE + 10;
const JOIN_TYPED: u32 = BASE + 11;
const CLEAR_TYPED: u32 = BASE + 12;
const FAV_JOIN: u32 = BASE + 0x100;
const FAV_FORGET: u32 = BASE + 0x200;
const LAN_JOIN: u32 = BASE + 0x300;
const LAN_SAVE: u32 = BASE + 0x400;
const LAST: u32 = BASE + 0x500;
/// The rows each list shows at most.
pub const MAX_ROWS: usize = 6;
/// The slots a page hands out before it starts over (each list's ids span this many).
const SLOTS: u32 = 0x100;
/// The longest address typed.
pub const MAX_TYPED: usize = 64;

/// What the page reads each frame besides its own state.
pub struct Ctx<'a> {
    pub listing: Option<&'a Listing>,
    /// Who may join this session's world now, if it has an Access row; with the last change's result.
    pub visibility: Option<Visibility>,
    pub visibility_status: Option<String>,
    /// A swap under way (no joins then), and the last failure.
    pub busy: bool,
    pub failure: Option<String>,
    /// The plain page's buttons for this session (Invite a friend, New session, Cancel), with their status lines.
    pub session_buttons: Vec<Button>,
    pub session_lines: Vec<String>,
    pub now_unix: u64,
}

/// What a press asks the menu to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Join the domain at this address, its card carrying this key if one was saved.
    Join(SocketAddr, Option<MemberKey>),
    SetVisibility(Visibility),
    Favourite(Domain),
    AddFavourite(String),
    Forget(String),
    /// The player chose Join anyway after the key-changed warning: save the new key.
    TrustKey(String, MemberKey),
    /// Paste into the field (the clipboard or the paste file).
    Paste,
}

/// The page (module doc).
pub struct SessionsPage {
    shared: Arc<Mutex<ListPage>>,
    typed: String,
    message: Option<String>,
    /// A Join pressed once, and until when its second press joins.
    confirm: Option<(u32, u64)>,
    /// The rows as last shown, each with its slot, so a press names what the player saw.
    favourites: Vec<(u32, Domain)>,
    lan: Vec<(u32, Domain)>,
    /// Each domain's slot, by its list and address, for the page's life.
    slots: std::collections::BTreeMap<String, u32>,
    /// The rig scale the shared page was made at.
    scale: f64,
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
            shared: Arc::new(Mutex::new(ListPage::new(ListSpec::default(), 1.0))),
            typed: String::new(),
            message: None,
            confirm: None,
            favourites: Vec::new(),
            lan: Vec::new(),
            slots: std::collections::BTreeMap::new(),
            scale: 1.0,
        }
    }
}

/// Whether a press is the page's.
pub fn owns(id: u32) -> bool {
    (BASE..LAST).contains(&id) || (KEY_BASE..KEY_BASE + KEYS.len() as u32).contains(&id)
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

impl SessionsPage {
    /// The page for the Gnomon, its spec brought up to date with `ctx` at rig scale `scale`.
    pub fn view(&mut self, ctx: &Ctx, scale: f64) -> Box<dyn PageView> {
        let spec = self.spec(ctx);
        {
            let mut p = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if scale != self.scale {
                self.scale = scale;
                *p = ListPage::new(spec, scale);
            } else {
                p.set(spec);
            }
        }
        Box::new(Shared(self.shared.clone()))
    }

    /// The slot of a domain in a list (`fav` or `lan`), the same for its whole life on the page.
    fn slot(&mut self, list: &str, address: &str) -> u32 {
        let next = self.slots.len() as u32;
        if next >= SLOTS {
            // A page open for very long: start over (a press of an old slot then finds nothing).
            self.slots.clear();
            self.confirm = None;
        }
        let next = self.slots.len() as u32;
        *self.slots.entry(format!("{list} {address}")).or_insert(next)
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

    /// What the page shows now.
    pub fn spec(&mut self, ctx: &Ctx) -> ListSpec {
        let now = ctx.now_unix;
        let mut sections = Vec::new();
        // This domain: who may join, and the plain page's buttons.
        let mut here = Vec::new();
        if let Some(v) = ctx.visibility {
            let buttons = [Visibility::InviteOnly, Visibility::Lan, Visibility::Internet]
                .into_iter()
                .map(|x| {
                    let label = match x {
                        Visibility::InviteOnly => "Invite only",
                        Visibility::Lan => "LAN",
                        Visibility::Internet => "Internet",
                    };
                    let label = if x == v { format!("• {label}") } else { label.to_string() };
                    Button { id: VIS + x.code(), label, enabled: x != v && !ctx.busy }
                })
                .collect();
            here.push(Row {
                text: format!("Who may join: {}", v.label()),
                detail: ctx.visibility_status.clone().unwrap_or_else(|| "Any admin can change it".into()),
                dim: false,
                buttons,
            });
        }
        // The plain page's buttons, three to a row so they never cover the text; its lines as the rows' text.
        let chunks: Vec<&[Button]> = ctx.session_buttons.chunks(3).collect();
        let rows = chunks.len().max(usize::from(!ctx.session_lines.is_empty()));
        for i in 0..rows {
            let text = if i == 0 {
                ctx.session_lines.first().cloned().unwrap_or_else(|| "This session".into())
            } else {
                String::new()
            };
            let detail = if i == 0 {
                ctx.session_lines.get(1..).map(|l| l.join(" · ")).unwrap_or_default()
            } else {
                String::new()
            };
            here.push(Row { text, detail, dim: false, buttons: chunks.get(i).map(|c| c.to_vec()).unwrap_or_default() });
        }
        sections.push(Section { heading: "This domain".into(), rows: here, empty: String::new() });
        let listing = ctx.listing.cloned().unwrap_or_default();
        self.favourites =
            listing.favourites.iter().take(MAX_ROWS).map(|d| (self.slot("fav", &d.address), d.clone())).collect();
        self.lan = listing.lan.iter().take(MAX_ROWS).map(|d| (self.slot("lan", &d.address), d.clone())).collect();
        let fav_rows = self
            .favourites
            .iter()
            .map(|&(i, ref d)| Row {
                text: if d.key_changed { format!("{} (its key changed)", d.label) } else { d.label.clone() },
                detail: detail(d),
                dim: d.not_joinable.is_some(),
                buttons: vec![
                    self.join_button(
                        FAV_JOIN + i,
                        !ctx.busy && (d.not_joinable.is_none() || d.key_changed && d.at.is_some()),
                        d.key_changed,
                        now,
                    ),
                    Button::new(FAV_FORGET + i, "Forget"),
                ],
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
                dim: d.not_joinable.is_some(),
                buttons: vec![
                    self.join_button(LAN_JOIN + i, !ctx.busy && d.not_joinable.is_none(), false, now),
                    Button::new(LAN_SAVE + i, "Save"),
                ],
            })
            .collect();
        sections.push(Section {
            heading: "On this network".into(),
            rows: lan_rows,
            empty: "Looking for domains on this network…".into(),
        });
        let valid = crate::address::parse_address(&self.typed).is_ok() && !self.typed.is_empty();
        let field = Field {
            label: "Join by address".into(),
            text: self.typed.clone(),
            placeholder: "192.168.1.20 or sam-pc:24642".into(),
            buttons: vec![
                self.join_button(JOIN_TYPED, valid && !ctx.busy, false, now),
                Button { id: ADD, label: "Save".into(), enabled: valid },
                Button { id: CLEAR_TYPED, label: "Clear".into(), enabled: !self.typed.is_empty() },
            ],
        };
        let mut lines = Vec::new();
        if let Some(f) = &ctx.failure {
            lines.push(f.clone());
        }
        if let Some(m) = &self.message {
            lines.push(m.clone());
        }
        ListSpec { title: "Sessions".into(), sections, field: Some(field), keypad: true, lines }
    }

    /// The player pressed `id` (one of the page's): what the menu is to do, if anything.
    pub fn press(&mut self, id: u32, now_unix: u64) -> Option<Action> {
        let asked = self.confirm.take().is_some_and(|(c, until)| c == id && now_unix <= until);
        let ask_first = |s: &mut Self| {
            s.confirm = Some((id, now_unix + 10));
            s.message = Some("Press again to join: VR goes off for a few seconds and comes back in that domain".into());
            None
        };
        match id {
            k if (KEY_BASE..KEY_BASE + KEYS.len() as u32).contains(&k) => {
                match KEYS[(k - KEY_BASE) as usize] {
                    "⌫" => {
                        self.typed.pop();
                    }
                    "Paste" => return Some(Action::Paste),
                    key if self.typed.len() < MAX_TYPED => self.typed.push_str(key),
                    _ => {}
                }
                None
            }
            CLEAR_TYPED => {
                self.typed.clear();
                None
            }
            v if (VIS..VIS + 3).contains(&v) => Visibility::of_code(v - VIS).map(Action::SetVisibility),
            JOIN_TYPED => match crate::address::parse_address(&self.typed) {
                Ok(a) if asked => Some(Action::Join(a, None)),
                Ok(_) => ask_first(self),
                Err(e) => {
                    self.message = Some(e);
                    None
                }
            },
            ADD => Some(Action::AddFavourite(self.typed.trim().to_string())),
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
                let a = d.at.or_else(|| crate::address::parse_address(&d.address).ok())?;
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
                Some(Action::Join(d.at?, d.key))
            }
            i if (LAN_SAVE..LAN_SAVE + SLOTS).contains(&i) => {
                self.lan.iter().find(|(s, _)| *s == i - LAN_SAVE).map(|(_, d)| Action::Favourite(d.clone()))
            }
            _ => None,
        }
    }

    /// Text pasted into the field: its first word that parses as an address, else nothing.
    pub fn paste(&mut self, text: &str) {
        match text.split_whitespace().find(|w| crate::address::parse_address(w).is_ok()) {
            Some(w) => self.typed = w.chars().take(MAX_TYPED).collect(),
            None => self.message = Some("The clipboard holds no address".into()),
        }
    }

    /// A line under the lists (an action's result).
    pub fn say(&mut self, m: impl Into<String>) {
        self.message = Some(m.into());
    }

    /// What has been typed.
    pub fn typed(&self) -> &str {
        &self.typed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            favourite: false,
        }
    }

    fn ctx<'a>(l: &'a Listing) -> Ctx<'a> {
        Ctx {
            listing: Some(l),
            visibility: Some(Visibility::InviteOnly),
            visibility_status: None,
            busy: false,
            failure: None,
            session_buttons: vec![Button::new(crate::menu::id::INVITE, "Invite a friend")],
            session_lines: vec!["Invite: 52 min left".into()],
            now_unix: 1_000,
        }
    }

    fn ids(spec: &ListSpec) -> Vec<(u32, bool)> {
        spec.sections.iter().flat_map(|s| &s.rows).flat_map(|r| &r.buttons).map(|b| (b.id, b.enabled)).collect()
    }

    #[test]
    fn typing_an_address_on_the_keypad_then_joining_asks_first() {
        let mut p = SessionsPage::default();
        for k in ["1", "9", "2", ".", "1", "6", "8", ".", "1", ".", "2", "0", "0", "⌫"] {
            let i = KEYS.iter().position(|x| *x == k).unwrap() as u32;
            assert_eq!(p.press(KEY_BASE + i, 1_000), None);
        }
        assert_eq!(p.typed(), "192.168.1.20");
        assert_eq!(p.press(JOIN_TYPED, 1_000), None, "the first press asks");
        assert_eq!(p.spec(&ctx(&Listing::default())).field.unwrap().buttons[0].label, "Press again");
        assert_eq!(p.press(JOIN_TYPED, 1_005), Some(Action::Join("192.168.1.20:24642".parse().unwrap(), None)));
        assert_eq!(p.press(JOIN_TYPED, 1_006), None, "asks again after a join");
        assert_eq!(p.press(JOIN_TYPED, 1_020), None, "10 s passed");
        let paste = KEYS.iter().position(|x| *x == "Paste").unwrap() as u32;
        assert_eq!(p.press(KEY_BASE + paste, 1_000), Some(Action::Paste));
        p.paste("join me at 10.0.0.7:5000 tonight");
        assert_eq!(p.typed(), "10.0.0.7:5000");
    }

    #[test]
    fn the_lists_offer_join_only_for_joinable_domains_and_never_during_a_swap() {
        let l = Listing {
            favourites: vec![Domain { favourite: true, ..domain("10.0.0.1:24642", true) }],
            lan: vec![domain("10.0.0.2:24642", false), domain("10.0.0.3:24642", true)],
            version: 1,
        };
        let mut p = SessionsPage::default();
        let s = p.spec(&ctx(&l));
        let b = ids(&s);
        // Slots: the favourite is fav slot 0, the LAN's two are lan slots 1 and 2 (one map, in the order first seen).
        assert!(
            b.contains(&(FAV_JOIN, true)) && b.contains(&(LAN_JOIN + 1, false)) && b.contains(&(LAN_JOIN + 2, true))
        );
        assert!(b.contains(&(VIS + Visibility::InviteOnly.code(), false)), "the current level isn't pressable");
        assert!(b.contains(&(VIS + Visibility::Lan.code(), true)));
        assert!(b.contains(&(crate::menu::id::INVITE, true)), "the plain page's buttons stay");
        let busy = Ctx { busy: true, ..ctx(&l) };
        assert!(ids(&p.spec(&busy)).iter().filter(|(id, _)| *id == FAV_JOIN || *id == LAN_JOIN + 2).all(|(_, e)| !e));
        assert_eq!(p.press(VIS + Visibility::Lan.code(), 1_000), Some(Action::SetVisibility(Visibility::Lan)));
        assert_eq!(p.press(LAN_SAVE + 2, 1_000), Some(Action::Favourite(l.lan[1].clone())));
        assert_eq!(p.press(FAV_FORGET, 1_000), Some(Action::Forget("10.0.0.1:24642".into())));
        assert_eq!(p.press(LAN_JOIN + 2, 1_000), None);
        assert_eq!(
            p.press(LAN_JOIN + 2, 1_001),
            Some(Action::Join("10.0.0.3:24642".parse().unwrap(), Some(MemberKey([3; 32]))))
        );
    }

    /// A domain that appears in between Join's two presses moves the rows, but the second press still names the
    /// domain the first one did, never the row's new occupant (@shader-reviewer's M2 on f4ac4171).
    #[test]
    fn join_s_second_press_joins_the_domain_the_first_named_even_if_the_rows_moved() {
        let mut l = Listing { favourites: vec![], lan: vec![domain("10.0.0.5:24642", true)], version: 1 };
        let mut p = SessionsPage::default();
        let s = p.spec(&ctx(&l));
        let join = s.sections[2].rows[0].buttons[0].id;
        assert_eq!(p.press(join, 1_000), None, "asks first");
        // A domain that sorts before it arrives: it takes row 0.
        l.lan.insert(0, domain("10.0.0.4:24642", true));
        l.version += 1;
        let s = p.spec(&ctx(&l));
        assert_ne!(s.sections[2].rows[0].buttons[0].id, join, "the new row 0 has its own slot");
        assert_eq!(s.sections[2].rows[1].buttons[0].label, "Press again", "the asked domain still says so");
        assert_eq!(
            p.press(join, 1_001),
            Some(Action::Join("10.0.0.5:24642".parse().unwrap(), Some(MemberKey([3; 32])))),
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
        let l = Listing { favourites: vec![changed], lan: vec![], version: 1 };
        let mut p = SessionsPage::default();
        let s = p.spec(&ctx(&l));
        let row = &s.sections[1].rows[0];
        assert!(row.text.ends_with("(its key changed)"));
        assert_eq!((row.buttons[0].label.as_str(), row.buttons[0].enabled), ("Join anyway", true));
        assert_eq!(p.press(FAV_JOIN, 1_000), None);
        assert_eq!(p.press(FAV_JOIN, 1_001), Some(Action::TrustKey("10.0.0.1:24642".into(), MemberKey([9; 32]))));
    }

    #[test]
    fn every_id_the_page_makes_is_its_own_and_none_is_the_menu_s() {
        let l =
            Listing { favourites: vec![domain("10.0.0.1:1", true)], lan: vec![domain("10.0.0.2:1", true)], version: 1 };
        let mut p = SessionsPage::default();
        let s = p.spec(&ctx(&l));
        for (id, _) in ids(&s) {
            assert!(owns(id) != (id == crate::menu::id::INVITE), "{id:#x}");
        }
        for b in s.field.unwrap().buttons {
            assert!(owns(b.id));
        }
        assert!(owns(KEY_BASE) && owns(KEY_BASE + KEYS.len() as u32 - 1) && !owns(KEY_BASE + KEYS.len() as u32));
    }
}
