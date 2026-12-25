//! The dash's People page (Gnomon slice 2, @gnosarium-ux; the coordinator's ruling that per-player voice mute and
//! volume live here, agreed with @voice-eng): one row per other player in this domain, with Quieter, Louder and
//! Mute. The values are the local settings store's `voice.player.<member key>.volume` and `.muted`
//! (crate::settings): local, never sent, never shown to the other player. The voice thread reads them when the
//! store's generation changes, so the page needs no voice API.
//!
//! - **Who:** the other players in the shown frame: those with a body (`FrameView::heads`, not `own`) and the owners
//!   of the hands that aren't this player's, so a world without bodies lists its players too (menu.rs `others_in`).
//! - **Names:** the engine has none yet, so a player shows as "Player" and the first 4 bytes of their key, as the
//!   console does, until contacts give names.
//! - **Without voice** (a build without Steam Audio, or voice didn't start): the rows show, with no buttons, and say
//!   so.
//! - **Ids:** [`BASE`] + a player's slot × [`PER`] + the action. A player keeps their slot for the page's life, so a
//!   press names who the player saw even if the list has changed since.
//!
//! - **Worlds split** (M2 F6, crate::desync_choice): while this machine is desynced, a section above lists the
//!   members it differs from, each with why, and **Take their world** where the choice is open. The menu fires it
//!   only after a 1.5 s hold, drawn as the button filling ([`PeoplePage::set_fill`]).
//!
//! - **Pictures, sounds and files** (crate::hidden): a section of its own lists whoever's are in the world, here or gone,
//!   each with Hide or Show, with or without voice. For this player only, like the voice rows.
//!
//! It draws through pe-render's list page (page_list.rs), like the Sessions page.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use pe_render::gnomon::{PageHit, PageView};
use pe_render::menu::{Button, Typed};
use pe_render::page_list::{ListPage, ListSpec, Row, Section};
use pe_seams::MemberKey;

use crate::friends::{Kin, Person};
use crate::hidden::Hidden;
use crate::kin_page::{self, Act};
use crate::messages::Mail;
use crate::roles_page::RolesPage;
use crate::settings::{SettingValue, Settings, player_key};
use crate::talk_page::TalkPage;

/// The page's first button id (the Sessions page's end below, My Domain's 0x100000 above).
pub const BASE: u32 = 0x3_8000;
/// Ids per player.
const PER: u32 = KIN + crate::kin_page::IDS;
const QUIETER: u32 = 0;
const LOUDER: u32 = 1;
const MUTE: u32 = 2;
const TAKE: u32 = 3;
/// Off the invited list. Not "Remove", which would read as out of the domain (@gnosarium-ux).
pub(crate) const TAKE_BACK: &str = "Take back invite";
/// (The Private item) Invite this player to the domain, or take the invite back.
const INVITE: u32 = 4;
/// Hide this person's pictures, sounds and files from this player, or show them again (crate::hidden).
const HIDE: u32 = 5;
/// What this player may do in the domain (crate::roles_page).
const RIGHTS: u32 = 6;
/// An admin's answer to what this player asks (crate::asking).
const ALLOW: u32 = 7;
const NO: u32 = 8;
/// Delete everything they made here; the second press does it.
const BROUGHT: u32 = 9;
/// The first of what Kin shows of somebody besides their voice (crate::kin_page).
const KIN: u32 = 10;
/// The most slots before the page starts over.
const SLOTS: u32 = 0x1000;
const PREVIOUS: u32 = BASE + SLOTS * PER;
const NEXT: u32 = PREVIOUS + 1;
const SELECT: u32 = NEXT + 1;
/// The page of the messages with one person (crate::talk_page).
const TALK: u32 = SELECT + SLOTS;
const LAST: u32 = TALK + crate::talk_page::IDS;
/// A press of Quieter or Louder, in percent (10 % steps, agreed with @voice-eng).
pub const STEP: i64 = 10;
/// The store's range for a player's volume.
const MAX: i64 = 200;

/// Whether a press is the page's.
pub fn owns(id: u32) -> bool {
    (BASE..LAST).contains(&id)
}

/// Whether `id` is a row's Take their world (held, not pressed: menu.rs).
pub fn is_take(id: u32) -> bool {
    (BASE..PREVIOUS).contains(&id) && (id - BASE) % PER == TAKE
}

/// Whether `id` is held until it fills, not pressed: Take their world, or the confidant mark.
pub fn is_held(id: u32) -> bool {
    is_take(id) || (BASE..PREVIOUS).contains(&id) && (id - BASE) % PER == KIN + kin_page::CONFIDE
}

/// How long the people besides those here are kept before they are read again.
const KIN_EVERY: std::time::Duration = std::time::Duration::from_millis(500);
/// How long a first press waits for the second.
const ASKED: std::time::Duration = std::time::Duration::from_secs(10);

/// How long an answer to a guest stays grey once what stands there has changed, so that a press already on its way goes
/// nowhere.
const SETTLE: std::time::Duration = std::time::Duration::from_secs(1);
/// The longest a count of somebody's things is waited for.
const COUNTING: std::time::Duration = std::time::Duration::from_secs(30);

/// Whom an admin answered, the right they asked for as it was drawn, and whether it is allowed.
pub type Answered = (MemberKey, u32, bool);

/// A player by key, as every line the game makes names one; the page's rows are drawn with names
/// ([`crate::player_name::dress_list`]).
pub fn name(k: &MemberKey) -> String {
    crate::leave::capitalized(crate::leave::player(*k))
}

/// What a change says, with how setting it went.
fn settled(said: String, set: Result<(), crate::settings::SetError>) -> String {
    match set {
        Ok(()) => said,
        // Set in memory, so it took effect; only the file failed.
        Err(crate::settings::SetError::Save(e)) => format!("{said} (for this run: not saved, {e})"),
        Err(e) => format!("Couldn't change it: {e}"),
    }
}

/// A player's volume and mute in `s`, at their defaults (100 %, not muted) if unset.
pub fn player(s: &Settings, k: &MemberKey) -> (i64, bool) {
    let volume = s.get_int(&player_key(&k.0, "volume")).unwrap_or(100);
    let muted = s.get_bool(&player_key(&k.0, "muted")).unwrap_or(false);
    (volume, muted)
}

/// The page (module doc).
pub struct PeoplePage {
    selected: Option<MemberKey>,
    pub(crate) directory: Vec<Button>,
    pub(crate) pager: crate::menu::Pager,
    shared: Arc<Mutex<ListPage>>,
    /// Each player's slot, for the page's life.
    slots: BTreeMap<MemberKey, u32>,
    /// The last press's result, under the list.
    message: Option<String>,
    /// The members this machine's world has split from (crate::desync_choice), shown above the voice rows.
    split: Vec<crate::desync_choice::Row>,
    /// A Take their world being held, and how far, in percent.
    fill: Option<(u32, u8)>,
    /// (The Private item) The domain's invited keys while it has an Access row to invite to; `None`: no Invite.
    invited: Option<Vec<MemberKey>>,
    /// (Regions) Who of the others is in this domain, but too far away to be seen.
    far: Vec<MemberKey>,
    /// (crate::hidden) Whose pictures, sounds and files are in the world, and the setting that hides them.
    media: Option<(Hidden, Vec<MemberKey>)>,
    /// The agreed table of roles, this machine's member, and whether the domain is saved.
    gov: Option<Gov>,
    /// The people besides those here: the friends, then the others (crate::friends), and when they were read.
    kin: Option<(Kin, std::time::Instant)>,
    /// Why the friends list couldn't be read, if so.
    kin_failed: Option<String>,
    /// A button that waits for its second press, and until when.
    asked: Option<(u32, std::time::Instant)>,
    /// Who may lose touch with the others if this player leaves the present domain (crate::unlinked).
    unlinked: crate::unlinked::Unlinked,
    /// What a press asked for, for the menu ([`PeoplePage::take_act`]), and what became of it, from another thread.
    act: Option<Act>,
    /// What guests ask of this admin, and an answer pressed ([`PeoplePage::take_answer`]).
    asks: Vec<(MemberKey, u32)>,
    /// When what they ask changed last, and when the players who ask did.
    asks_since: [Option<std::time::Instant>; 2],
    answer: Option<Answered>,
    /// Whose things to count, then to delete, for the menu ([`PeoplePage::take_count`], [`PeoplePage::take_clear`]).
    count_of: Option<MemberKey>,
    clear_of: Option<MemberKey>,
    /// Whose things are being counted, by the button that asked, and how long that is waited for.
    counting: Option<(MemberKey, u32, std::time::Instant)>,
    said: Arc<Mutex<Option<String>>>,
    /// Whose rights are open, always the selected player's, and what that page shows.
    rights: Option<MemberKey>,
    roles: RolesPage,
    /// The messages with friends, and the page of those with one, always the selected player.
    mail: Option<Mail>,
    talk: TalkPage,
}

/// What the pages on roles read: the agreed table, this machine's member, and whether the domain is saved.
pub type Gov = (Arc<pe_seams::GovTable>, MemberKey, bool);

impl Default for PeoplePage {
    fn default() -> Self {
        PeoplePage {
            selected: None,
            directory: Vec::new(),
            pager: Default::default(),
            shared: Arc::new(Mutex::new(ListPage::new(ListSpec::default(), 1.0))),
            slots: BTreeMap::new(),
            message: None,
            split: Vec::new(),
            fill: None,
            invited: None,
            far: Vec::new(),
            media: None,
            gov: None,
            kin: None,
            kin_failed: None,
            asked: None,
            unlinked: Default::default(),
            act: None,
            asks: Vec::new(),
            asks_since: [None; 2],
            answer: None,
            count_of: None,
            clear_of: None,
            counting: None,
            said: Default::default(),
            rights: None,
            roles: Default::default(),
            mail: None,
            talk: Default::default(),
        }
    }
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

impl PeoplePage {
    /// Forget the image drawn last, so that the next view draws its own at once instead of on another thread.
    #[cfg(test)]
    pub fn undrawn(&mut self) {
        self.shared = Arc::new(Mutex::new(ListPage::new(ListSpec::default(), 1.0)));
    }

    /// The first button of the page drawn last with that label, and its field's box.
    #[cfg(test)]
    pub fn button_of(&self, label: &str) -> Option<u32> {
        let page = self.shared.lock().unwrap();
        let rows = page.spec().sections.iter().flat_map(|s| &s.rows);
        rows.flat_map(|r| &r.buttons).find(|b| b.label == label).map(|b| b.id)
    }

    #[cfg(test)]
    pub fn field_of(&self) -> Option<u32> {
        self.shared.lock().unwrap().spec().field.as_ref()?.id
    }

    /// The page for the Gnomon: `others` are the other players here, `settings` the store (`None` without voice).
    pub fn view(&mut self, others: &[MemberKey], settings: Option<&Settings>) -> Box<dyn PageView> {
        if let Some(said) = self.said.lock().unwrap_or_else(|e| e.into_inner()).take() {
            self.message = Some(said);
        }
        // Those who aren't here, the friends first.
        let away: Vec<Person> = (self.kin.iter())
            .flat_map(|(k, _)| k.friends.iter().chain(&k.recent))
            .filter(|p| !others.contains(&p.key))
            .cloned()
            .collect();
        // Reserve space for the whole frame before assigning either panel. Recycling mid-list
        // could give two names the same id, or redirect a still-visible Invite to a newcomer.
        let new = others
            .iter()
            .chain(self.split.iter().map(|r| &r.who))
            .chain(self.media.iter().flat_map(|(_, keys)| keys))
            .chain(away.iter().map(|p| &p.key))
            .filter(|k| !self.slots.contains_key(*k))
            .count();
        if self.slots.len() + new > SLOTS as usize {
            self.slots.clear();
            (self.fill, self.asked, self.counting) = (None, None, None);
            self.shared.lock().unwrap_or_else(|e| e.into_inner()).invalidate_hits();
        }
        let mut all = others.iter().chain(away.iter().map(|p| &p.key));
        let selected = self.selected.filter(|k| all.clone().any(|a| a == k)).or_else(|| all.next().copied());
        self.selected = selected;
        // Their page closes with them: it never goes on as somebody else's.
        if self.rights.is_some() && self.rights != selected {
            self.close_rights();
        }
        if self.talk.who().is_some_and(|k| Some(k) != selected || self.mail.is_none() || self.person(&k).is_none()) {
            self.talk.close();
        }
        let unread = self.mail.as_ref().map(Mail::unread).unwrap_or_default();
        let entry = |k: &MemberKey, label: String| {
            let label = crate::player_name::dress(&label);
            unread.get(k).map_or(label.clone(), |n| format!("{label} · {n} new"))
        };
        self.directory = others
            .iter()
            .map(|k| Button { id: SELECT + self.slot(k), label: entry(k, name(k)), enabled: Some(*k) != selected })
            .collect();
        for p in &away {
            let id = SELECT + self.slot(&p.key);
            self.directory.push(Button {
                id,
                label: entry(&p.key, kin_page::entry(p)),
                enabled: Some(p.key) != selected,
            });
        }
        let here = selected.filter(|k| others.contains(k));
        let spec = match (self.rights.is_some(), here, selected) {
            _ if self.talk.who().is_some() => self.talk_spec(settings),
            (true, Some(k), _) => self.rights_of(&k),
            (_, Some(_), _) => self.spec(here.as_slice(), settings),
            (_, None, Some(k)) => self.of_away(&k),
            _ => self.spec(&[], settings),
        };
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).set(spec);
        Box::new(Shared(self.shared.clone()))
    }

    /// The messages with friends, where this run has them.
    pub fn set_mail(&mut self, mail: Option<Mail>) {
        self.mail = mail;
    }

    /// The page of the messages with the selected player, which are read by showing it.
    fn talk_spec(&mut self, settings: Option<&Settings>) -> ListSpec {
        let (Some(k), Some(mail)) = (self.talk.who(), &self.mail) else { return ListSpec::default() };
        let Some(p) = self.kin.iter().flat_map(|(x, _)| x.friends.iter().chain(&x.recent)).find(|p| p.key == k) else {
            return ListSpec::default();
        };
        mail.read(&k);
        let find_me = settings.and_then(|s| s.get_bool(crate::standing::FIND_ME)).unwrap_or(true);
        self.talk.spec(p, &mail.shown(&k), TALK, find_me, crate::net::unix_now())
    }

    /// Whether a field of the page has the keyboard.
    pub fn focused(&self) -> bool {
        self.talk.focused()
    }

    pub fn unfocus(&mut self) {
        self.talk.unfocus();
    }

    /// What is being written, for the in-game keyboard's own line.
    pub fn shown(&self) -> pe_render::keyboard::Shown {
        self.talk.shown()
    }

    /// Keys typed while it does; `pasted`: what the clipboard holds.
    pub fn type_keys(&mut self, keys: &[Typed], pasted: impl Fn() -> Option<String>) {
        if let Some(mail) = &self.mail {
            self.talk.type_keys(keys, mail, pasted, crate::net::unix_now());
        }
    }

    fn slot(&mut self, k: &MemberKey) -> u32 {
        let next = self.slots.len() as u32;
        *self.slots.entry(*k).or_insert(next)
    }

    /// (The Private item) The domain's invited keys, while it has an Access row (each row then offers Invite or
    /// Remove); `None` offers none.
    pub fn set_invited(&mut self, invited: Option<Vec<MemberKey>>) {
        self.invited = invited;
    }

    /// Whether the people besides those here are to be read again: they are kept for a moment, not read every frame.
    pub fn kin_due(&self, now: std::time::Instant) -> bool {
        self.kin.as_ref().is_none_or(|(_, at)| now.duration_since(*at) >= KIN_EVERY)
    }

    /// The friends and the others, as read at `now`, and why the friends list couldn't be, if so.
    pub fn set_kin(&mut self, kin: Kin, failed: Option<String>, now: std::time::Instant) {
        (self.kin, self.kin_failed) = (Some((kin, now)), failed);
    }

    fn person(&self, k: &MemberKey) -> Option<&Person> {
        self.kin.iter().flat_map(|(x, _)| x.friends.iter().chain(&x.recent)).find(|p| p.key == *k)
    }

    /// As [`crate::session::View::unlinked`], for a Join from here.
    pub fn set_unlinked(&mut self, who: crate::unlinked::Unlinked) {
        self.unlinked = who;
    }

    /// The last press's result, in lines that stay readable.
    fn said(&self) -> Vec<String> {
        const LINE: usize = 72;
        self.message.iter().flat_map(|m| crate::sessions_page::wrapped(m, LINE)).collect()
    }

    /// What a press asked for, once.
    pub fn take_act(&mut self) -> Option<Act> {
        self.act.take()
    }

    /// What guests ask of this admin (crate::asking), as it is at `now`.
    pub fn set_asks(&mut self, asks: Vec<(MemberKey, u32)>, now: std::time::Instant) {
        if self.asks != asks {
            self.asks_since[0] = Some(now);
            if !self.asks.iter().map(|a| a.0).eq(asks.iter().map(|a| a.0)) {
                self.asks_since[1] = Some(now);
            }
        }
        self.asks = asks;
    }

    /// Whether Allow, and whether No, have stood long enough to be pressed. No waits only for the players to stay the same, so
    /// a game that asks for something else all the time can't keep it grey.
    fn answers_ready(&self, now: std::time::Instant) -> [bool; 2] {
        self.asks_since.map(|s| s.is_none_or(|s| now.saturating_duration_since(s) >= SETTLE))
    }

    /// An admin's answer to a guest, once.
    pub fn take_answer(&mut self) -> Option<Answered> {
        self.answer.take()
    }

    /// Whose things to count before the question, once.
    pub fn take_count(&mut self) -> Option<MemberKey> {
        self.count_of.take()
    }

    /// How many things of `who`'s would go: the question, with the button's second press now waited for.
    /// In a domain with a range only what is near could be counted, and more may lie anywhere: the question says so, and is asked also
    /// where there is nothing near.
    pub fn counted(&mut self, who: MemberKey, n: usize, reach: crate::spawn::Reach) {
        let Some((_, id, _)) = self.counting.take_if(|c| c.0 == who) else { return };
        let name = name(&who);
        if reach == crate::spawn::Reach::Near {
            self.asked = Some((id, std::time::Instant::now() + ASKED));
            self.message = Some(match n {
                0 => format!(
                    "There may be things {name} made, here or farther away. Press again to delete what {name} made in this whole domain. It can't be undone."
                ),
                n => {
                    let things = if n == 1 { "thing" } else { "things" };
                    format!(
                        "Press again to delete what {name} made in this whole domain: at least {n} {things}. It can't be undone."
                    )
                }
            });
            return;
        }
        self.message = Some(match n {
            0 => format!("Nothing {name} made is here to delete"),
            n => {
                self.asked = Some((id, std::time::Instant::now() + ASKED));
                let things = if n == 1 { "the one thing" } else { "things" };
                let n = if n == 1 { String::new() } else { format!("{n} ") };
                format!("Press again to delete {n}{things} {name} made here.")
            }
        });
    }

    fn close_rights(&mut self) {
        (self.rights, self.pager) = (None, Default::default());
        self.roles.close();
    }

    /// Whose things an admin deletes, once.
    pub fn take_clear(&mut self) -> Option<MemberKey> {
        self.clear_of.take()
    }

    /// The line that deletes what `k` made here, for an admin; `None` without a table of roles.
    fn brought(&mut self, k: &MemberKey) -> Option<Row> {
        let (table, me, _) = self.gov.as_ref()?;
        // Not an admin's, who may have built the whole domain; away, by what the table keeps about them.
        let last = table.standing(k);
        let is_admin = match table.contains(k) {
            true => table.is_admin(k),
            false => last.chosen.map_or(last.named, |h| h.role == pe_seams::ADMIN_ROLE),
        };
        let now = std::time::Instant::now();
        let may = table.is_admin(me) && !is_admin;
        let detail = if is_admin { "Not while they're an admin" } else { "What somebody holds stays" };
        let id = BASE + self.slot(k) * PER + BROUGHT;
        let again = self.asked.is_some_and(|(a, until)| a == id && now < until);
        let counting = self.counting.is_some_and(|(_, a, until)| a == id && now < until);
        let label = if again { "Press again" } else { ["Delete all", "Counting…"][usize::from(counting)] };
        let enabled = may && !counting;
        Some(Row {
            text: "Everything they brought".into(),
            detail: detail.into(),
            buttons: vec![Button { id, label: label.into(), enabled }],
            ..Default::default()
        })
    }

    /// Where another thread leaves what became of it.
    pub fn answers(&self) -> Arc<Mutex<Option<String>>> {
        self.said.clone()
    }

    /// The friendship with `k`, and what they have open.
    fn kin_section(&mut self, k: &MemberKey) -> Option<(Section, Vec<String>)> {
        let base = BASE + self.slot(k) * PER + KIN;
        let asked = self.asked.filter(|(_, until)| std::time::Instant::now() < *until).map(|(id, _)| id);
        let p = self.person(k)?;
        let mut rows = kin_page::rows(p, base, asked);
        let mail = self.mail.as_ref().map(|m| m.shown(k));
        // Under whether they are online: for those who can write or be written to, or did.
        if let Some(shown) = mail.filter(|m| p.friend || p.added_me || !m.list.is_empty()) {
            let detail = crate::talk_page::teaser(&shown, crate::net::unix_now());
            let buttons = vec![Button::new(base + kin_page::MESSAGES, "Open")];
            rows.insert(1, Row { text: "Messages".into(), detail, buttons, ..Default::default() });
        }
        Some((Section { heading: "Friends".into(), rows, empty: String::new() }, kin_page::lines(p)))
    }

    /// The page of somebody who isn't here.
    fn of_away(&mut self, k: &MemberKey) -> ListSpec {
        let title = self.person(k).map_or_else(|| name(k), |p| p.shown.clone());
        let (section, mut lines) = self.kin_section(k).unwrap_or_default();
        lines.extend(self.kin_failed.iter().cloned().chain(self.said()));
        let mut sections = vec![Section { heading: String::new(), ..section }];
        // They may have left things behind.
        if self.gov.as_ref().is_some_and(|(t, me, _)| t.is_admin(me)) {
            let rows = self.brought(k).into_iter().collect();
            sections.push(Section { heading: "In this domain".into(), rows, empty: String::new() });
        }
        let paged = self.pager.apply(&mut sections, PREVIOUS, NEXT);
        crate::player_name::dress_list(ListSpec {
            paged,
            title,
            sections,
            lines,
            fill: self.fill,
            ..Default::default()
        })
    }

    /// The agreed table of roles, while the session has one.
    pub fn set_gov(&mut self, gov: Option<Gov>) {
        if gov.is_none() {
            self.rights = None;
        }
        self.gov = gov;
    }

    /// The page on what `k` may do here.
    fn rights_of(&mut self, k: &MemberKey) -> ListSpec {
        let Some((table, me, keeps)) = self.gov.clone() else { return ListSpec::default() };
        let mut spec = self.roles.person(&table, me, *k, &name(k), keeps);
        // Under their rights, not on the list of roles to pick from.
        if !self.roles.over() {
            let row = self.brought(k);
            spec.sections[0].rows.extend(row);
        }
        spec.lines.extend(self.message.iter().cloned());
        spec.paged = self.pager.apply(&mut spec.sections, PREVIOUS, NEXT);
        crate::player_name::dress_list(spec)
    }

    /// A press of `id` on that page ([`crate::roles_page::owns`]): the change to sign, if it asks for one.
    pub fn press_rights(&mut self, id: u32, fresh: u32) -> Option<crate::gov_desk::Change> {
        self.message = None;
        if self.roles.leaves(id) {
            self.close_rights();
            return None;
        }
        let (table, ..) = self.gov.clone()?;
        self.roles.press(id, &table, Some(self.rights?), fresh)
    }

    /// (Regions) Who of the others is in this domain, but too far away to be seen.
    pub fn set_far(&mut self, far: Vec<MemberKey>) {
        self.far = far;
    }

    /// (crate::hidden) Whose pictures, sounds and files are in the world, and the setting that hides them.
    pub fn set_media(&mut self, media: Option<(Hidden, Vec<MemberKey>)>) {
        self.media = media;
    }

    /// The split rows to show (crate::desync_choice's view).
    pub fn set_split(&mut self, rows: Vec<crate::desync_choice::Row>) {
        self.split = rows;
    }

    /// The Take their world being held and how far, in percent; `None` when nothing is held.
    pub fn set_fill(&mut self, fill: Option<(u32, u8)>) {
        self.fill = fill;
    }

    /// Whose world `id` (a Take their world, [`is_take`]) takes.
    pub fn take_of(&self, id: u32) -> Option<MemberKey> {
        if !is_take(id) {
            return None;
        }
        let slot = (id - BASE) / PER;
        self.slots.iter().find(|(_, s)| **s == slot).map(|(k, _)| *k)
    }

    /// Whom `id` (the confidant mark's, [`is_held`]) makes a confidant, or no longer one.
    pub fn confide_of(&self, id: u32) -> Option<Act> {
        if !is_held(id) || is_take(id) {
            return None;
        }
        let slot = (id - BASE) / PER;
        let p = self.person(self.slots.iter().find(|(_, s)| **s == slot)?.0)?;
        p.friend.then_some(Act::Confide(p.key, !p.confidant))
    }

    /// What the page shows now.
    pub fn spec(&mut self, others: &[MemberKey], settings: Option<&Settings>) -> ListSpec {
        let split = self.split.clone();
        let split_rows: Vec<Row> = split
            .iter()
            .map(|r| {
                let id = BASE + self.slot(&r.who) * PER + TAKE;
                let buttons = if r.take { vec![Button::new(id, "Take their world")] } else { Vec::new() };
                Row { text: name(&r.who), detail: r.detail.clone(), marks: None, dim: false, buttons }
            })
            .collect();
        let [allow, no] = self.answers_ready(std::time::Instant::now());
        let asks: Vec<Row> = (self.asks.clone().iter())
            .map(|(k, right)| {
                let id = BASE + self.slot(k) * PER;
                Row {
                    text: name(k),
                    detail: crate::roles_page::asks_to(*right),
                    buttons: vec![
                        Button { id: id + ALLOW, label: "Allow".into(), enabled: allow },
                        Button { id: id + NO, label: "No".into(), enabled: no },
                    ],
                    ..Default::default()
                }
            })
            .collect();
        let invited = self.invited.clone();
        let gov = self.gov.clone();
        let admin = gov.as_ref().is_none_or(|(t, me, _)| crate::may::May::by(t, me).admin);
        let invite = |id: u32, k: &MemberKey| {
            invited.as_ref().map(|i| {
                let label = if i.contains(k) { TAKE_BACK } else { "Invite" };
                Button { enabled: admin, ..Button::new(id + INVITE, label) }
            })
        };
        let held = |k: &MemberKey| gov.as_ref().and_then(|(t, ..)| crate::roles_page::role_of(t, k));
        let more = |id: u32, k: &MemberKey| {
            invite(id, k).into_iter().chain(held(k).map(|_| Button::new(id + RIGHTS, "Rights")))
        };
        let far = self.far.clone();
        let rows = others
            .iter()
            .map(|k| {
                let id = BASE + self.slot(k) * PER;
                let mut role = held(k).map(|r| format!("{r} · ")).unwrap_or_default();
                if far.contains(k) {
                    role += "far away · ";
                }
                let Some(s) = settings else {
                    let buttons = more(id, k).collect();
                    return Row {
                        text: name(k),
                        detail: format!("{role}Voice isn't running"),
                        marks: None,
                        dim: true,
                        buttons,
                    };
                };
                let (volume, muted) = player(s, k);
                let voice = if muted { format!("Muted (voice {volume}%)") } else { format!("Voice {volume}%") };
                let detail = format!("{role}{voice}");
                Row {
                    text: name(k),
                    detail,
                    marks: None,
                    dim: muted,
                    buttons: vec![
                        Button { id: id + QUIETER, label: "Quieter".into(), enabled: volume > 0 },
                        Button { id: id + LOUDER, label: "Louder".into(), enabled: volume < MAX },
                        Button::new(id + MUTE, if muted { "Unmute" } else { "Mute" }),
                    ]
                    .into_iter()
                    .chain(more(id, k))
                    .collect(),
                }
            })
            .collect();
        let mut lines = Vec::new();
        if split.iter().any(|r| r.take) {
            lines.push("Hold Take their world until it fills. Your world becomes theirs:".to_string());
            lines.push("everything you both did is in it, but things may have ended up".into());
            lines.push("differently where the worlds differed.".into());
        }
        if invited.is_some() && !admin {
            lines.push("Only admins can invite players.".into());
        }
        lines.push("Only you hear these changes; no one is told.".to_string());
        lines.extend(self.said());
        let mut sections = Vec::new();
        if !asks.is_empty() {
            sections.push(Section { heading: "Asking".into(), rows: asks, empty: String::new() });
        }
        if !split_rows.is_empty() {
            sections.push(Section { heading: "Worlds split".into(), rows: split_rows, empty: String::new() });
        }
        sections.push(Section { heading: "In this domain".into(), rows, empty: "No one else is here".into() });
        if let [k] = others
            && let Some((section, about)) = self.kin_section(k)
        {
            sections.push(section);
            lines.extend(about);
        }
        if let Some((hidden, people)) = self.media.clone().filter(|m| !m.1.is_empty()) {
            let row = |k: &MemberKey| {
                let id = BASE + self.slot(k) * PER + HIDE;
                let off = hidden.hides(k);
                let (detail, label) = if off { ("Hidden, for you only", "Show") } else { ("Shown", "Hide") };
                Row {
                    marks: None,
                    text: name(k),
                    detail: detail.into(),
                    dim: off,
                    buttons: vec![Button::new(id, label)],
                }
            };
            let rows = people.iter().map(row).collect();
            sections.push(Section { heading: "Pictures, sounds and files".into(), rows, empty: String::new() });
        }
        let paged = self.pager.apply(&mut sections, PREVIOUS, NEXT);
        crate::player_name::dress_list(ListSpec {
            paged,
            tabs: Vec::new(),
            title: "Kin".into(),
            sections,
            field: None,
            keypad: false,
            lines,
            fill: self.fill,
            roomy: false,
        })
    }

    /// A press of `id` ([`owns`]): changes the store and says what changed, or `None` if the press names no one.
    pub fn press(&mut self, id: u32, settings: Option<&Settings>) -> Option<String> {
        if (TALK..LAST).contains(&id) {
            if let Some(mail) = &self.mail {
                self.talk.press(id - TALK, mail, crate::net::unix_now());
            }
            return None;
        }
        self.talk.unfocus();
        if (SELECT..TALK).contains(&id) {
            self.talk.close();
            self.selected = self.slots.iter().find_map(|(k, s)| (*s == id - SELECT).then_some(*k));
            self.pager = Default::default();
            self.roles.close();
            self.rights = self.rights.and(self.selected);
            return None;
        }
        if matches!(id, PREVIOUS | NEXT) {
            self.pager.turn(id == NEXT);
            return None;
        }
        let (slot, action) = ((id - BASE) / PER, (id - BASE) % PER);
        let k = *self.slots.iter().find(|(_, s)| **s == slot)?.0;
        if action == RIGHTS {
            self.selected = Some(k);
            (self.rights, self.message, self.pager) = (Some(k), None, Default::default());
            self.roles.close();
            return None;
        }
        if matches!(action, ALLOW | NO) {
            let right = self.asks.iter().find(|a| a.0 == k)?.1;
            if self.answers_ready(std::time::Instant::now())[usize::from(action == NO)] {
                (self.answer, self.message) = (Some((k, right, action == ALLOW)), None);
            }
            return None;
        }
        if action == BROUGHT {
            if !self.brought(&k)?.buttons[0].enabled {
                return None;
            }
            let now = std::time::Instant::now();
            if self.asked.take().is_some_and(|(a, until)| a == id && now < until) {
                (self.clear_of, self.message) = (Some(k), None);
            } else {
                (self.count_of, self.counting) = (Some(k), Some((k, id, now + COUNTING)));
                self.message = Some(format!("Counting what {} made here…", name(&k)));
            }
            return None;
        }
        if action >= KIN {
            if action == KIN + kin_page::MESSAGES {
                (self.selected, self.message, self.pager) = (Some(k), None, Default::default());
                self.talk.open(k);
                return None;
            }
            // The hold does this one ([`PeoplePage::confide_of`]).
            if action == KIN + kin_page::CONFIDE {
                return None;
            }
            let asked = self.asked.take().is_some_and(|(a, until)| a == id && std::time::Instant::now() < until);
            match kin_page::press(self.person(&k)?, action - KIN, asked)? {
                Ok(act) => (self.act, self.message) = (Some(act), None),
                Err(first) => {
                    self.asked = Some((id, std::time::Instant::now() + ASKED));
                    let leaves = kin_page::is_join(action - KIN);
                    let who = if leaves { self.unlinked.clone() } else { Default::default() };
                    self.message = Some(crate::sessions_page::and_who(first, &who));
                }
            }
            return None;
        }
        // (The Private item) The present session writes it at its next frame (crate::invite).
        if action == INVITE {
            let on = !self.invited.as_ref()?.contains(&k);
            crate::invite::ask(k, on);
            let said =
                if on { format!("Inviting {}…", name(&k)) } else { format!("Taking back {}'s invite…", name(&k)) };
            self.message = Some(said.clone());
            return Some(said);
        }
        if action == HIDE {
            let (hidden, _) = self.media.as_ref()?;
            let off = !hidden.hides(&k);
            let what = if off { "hidden, for you only" } else { "shown again" };
            let said = settled(format!("{}'s pictures, sounds and files: {what}", name(&k)), hidden.set(&k, off));
            self.message = Some(said.clone());
            return Some(said);
        }
        let s = settings?;
        let (volume, muted) = player(s, &k);
        let (key, value, said) = match action {
            QUIETER | LOUDER => {
                let v = if action == QUIETER { volume - STEP } else { volume + STEP }.clamp(0, MAX);
                (player_key(&k.0, "volume"), SettingValue::Int(v), format!("{}: voice {v}%", name(&k)))
            }
            MUTE => {
                let said = if muted { "unmuted" } else { "muted, for you only" };
                (player_key(&k.0, "muted"), SettingValue::Bool(!muted), format!("{} {said}", name(&k)))
            }
            _ => return None,
        };
        let said = settled(said, s.set(&key, value));
        self.message = Some(said.clone());
        Some(said)
    }

    /// Shows a result from outside the page (the dial's mic switch) under the list.
    pub fn note(&mut self, said: String) {
        self.message = Some(said);
    }

    /// Takes the last result down (the section changed).
    pub fn clear(&mut self) {
        self.selected = None;
        self.pager = Default::default();
        self.message = None;
        (self.asked, self.counting) = (None, None);
        self.talk.close();
        self.close_rights();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Joining somebody's domain from their page leaves this one, so its first press names who may lose touch by it.
    /// Taking a friend off the list leaves nothing.
    #[test]
    fn joining_from_kin_names_who_may_lose_touch() {
        let (kim, lee) = (MemberKey([0x74; 32]), MemberKey([0x75; 32]));
        let open = crate::standing::OpenDomain {
            label: "Water Court".into(),
            players: 1,
            max_players: 8,
            not_joinable: None,
            browsable: false,
            line: None,
            domain: None,
            at: "192.0.2.7:24642".parse().unwrap(),
            tag: [1; 4],
        };
        let person = Person {
            key: kim,
            shown: "Kim".into(),
            name: None,
            own_name: None,
            friend: true,
            confidant: false,
            added_me: true,
            says_added: false,
            online: Some(crate::standing::Online { domains: vec![open] }),
        };
        let mut p = PeoplePage::default();
        p.set_kin(Kin { friends: vec![person], recent: Vec::new() }, None, std::time::Instant::now());
        p.set_unlinked(vec![lee].into());
        drop(p.view(&[], None));
        for (label, named) in [("Join", true), ("Remove friend", false)] {
            let spec = p.of_away(&kim);
            let mut buttons = spec.sections.iter().flat_map(|s| &s.rows).flat_map(|r| &r.buttons);
            let id = buttons.find(|b| b.label == label).expect(label).id;
            p.press(id, None);
            let said = p.message.clone().expect("asks first");
            assert_eq!(said.contains(&crate::unlinked::warning(&vec![lee].into()).unwrap()), named, "{said}");
            assert!(p.said().iter().all(|l| l.chars().count() <= 72) && p.take_act().is_none());
        }
    }

    /// Each player's row says their role and leads to their rights; those stay open for whoever is chosen on the left, and
    /// close with Back.
    #[test]
    fn a_player_s_rights_open_from_their_row() {
        let (me, sam) = (MemberKey([0x71; 32]), MemberKey([0x72; 32]));
        let table = pe_seams::GovTable::of_rights(
            pe_seams::Frame(0),
            [(me, pe_seams::ADMIN_RIGHTS), (sam, pe_seams::GUEST_RIGHTS)],
        );
        let mut p = PeoplePage::default();
        p.set_gov(Some((Arc::new(table), me, true)));
        let row = p.spec(&[sam], None).sections[0].rows[0].clone();
        assert!(row.detail.starts_with("Guest · "), "{row:?}");
        let rights = row.buttons.iter().find(|b| b.label == "Rights").expect("its button").id;
        assert_eq!(p.press(rights, None), None);
        p.view(&[sam], None);
        assert!(p.rights == Some(sam) && p.selected == Some(sam));
        // The list is longer than its window: every line of it, turned through.
        let lines = |p: &mut PeoplePage| {
            let mut rows = Vec::new();
            p.pager = Default::default();
            for _ in 0..3 {
                rows.extend(p.rights_of(&sam).sections.into_iter().flat_map(|s| s.rows));
                p.press(NEXT, None);
            }
            p.pager = Default::default();
            rows
        };
        let line = |p: &mut PeoplePage, t: &str| lines(p).into_iter().find(|r| r.text == t).expect("its line");
        let on = line(&mut p, "Change what others made").buttons[1].id;
        assert!(matches!(p.press_rights(on, 0), Some(crate::gov_desk::Change::Standing(s)) if s.key == sam));
        // Everything they brought goes at the second press, and only an admin's.
        let all = |p: &mut PeoplePage| line(p, "Everything they brought").buttons[0].clone();
        let delete = all(&mut p);
        assert!(delete.enabled && delete.label == "Delete all" && owns(delete.id), "{delete:?}");
        p.press(delete.id, None);
        assert_eq!((p.take_count(), p.take_clear(), all(&mut p).label.as_str()), (Some(sam), None, "Counting…"));
        p.press(delete.id, None);
        use crate::spawn::Reach::{All, Near};
        p.counted(me, 3, All);
        assert_eq!((p.take_clear(), all(&mut p).enabled), (None, false), "not before it says how many");
        p.counted(sam, 214, All);
        assert!(
            p.message.as_ref().is_some_and(|m| m.starts_with("Press again to delete 214 things ")),
            "{:?}",
            p.message
        );
        assert_eq!((p.take_clear(), all(&mut p).label.as_str()), (None, "Press again"));
        p.press(delete.id, None);
        assert_eq!((p.take_clear(), p.take_clear()), (Some(sam), None));
        p.press(delete.id, None);
        p.counted(sam, 0, All);
        assert_eq!(all(&mut p).label, "Delete all", "there is nothing to ask about");
        // With a range the question says that it is about the whole domain, and is asked with nothing near too.
        for (n, says) in [(214, "in this whole domain: at least 214 things."), (0, "There may be things ")] {
            p.press(delete.id, None);
            p.counted(sam, n, Near);
            assert!(p.message.as_ref().is_some_and(|m| m.contains(says)), "{:?}", p.message);
            assert_eq!((p.take_clear(), all(&mut p).label.as_str()), (None, "Press again"));
            p.press(delete.id, None);
            assert_eq!(p.take_clear(), Some(sam));
        }
        p.take_count();
        let table = p.gov.clone().unwrap().0;
        p.set_gov(Some((table.clone(), sam, true)));
        assert!(!all(&mut p).enabled, "a guest's is grey");
        p.press(delete.id, None);
        p.press(delete.id, None);
        assert_eq!((p.take_count(), p.take_clear()), (None, None));
        p.set_gov(Some((table, me, true)));
        assert!(!p.brought(&me).unwrap().buttons[0].enabled, "an admin may have built all of it");
        let back = lines(&mut p).into_iter().flat_map(|r| r.buttons).find(|b| b.label == "Back").expect("a way back");
        p.press_rights(back.id, 0);
        assert!(p.rights.is_none(), "Back");
        p.press(rights, None);
        p.set_gov(None);
        assert!(p.rights.is_none(), "no table, no page");
    }

    /// Whoever leaves takes their page with them. Red where the page goes on as the next player's.
    #[test]
    fn a_press_on_the_rights_of_somebody_who_left_changes_nobody() {
        let [me, sam, kim] = [0x71, 0x72, 0x73].map(|b| MemberKey([b; 32]));
        let table = |here: &[MemberKey]| {
            let rights =
                here.iter().map(|k| (*k, if *k == me { pe_seams::ADMIN_RIGHTS } else { pe_seams::GUEST_RIGHTS }));
            Some((Arc::new(pe_seams::GovTable::of_rights(pe_seams::Frame(0), rights)), me, true))
        };
        let mut p = PeoplePage::default();
        p.set_gov(table(&[me, kim, sam]));
        let row = p.spec(&[kim, sam], None).sections[0].rows[1].clone();
        p.press(row.buttons.iter().find(|b| b.label == "Rights").expect("its button").id, None);
        p.view(&[kim, sam], None);
        let rows = p.rights_of(&sam).sections.into_iter().flat_map(|s| s.rows);
        let admin = rows.flat_map(|r| r.buttons).find(|b| b.label == "Admin").expect("the role's button");
        // They leave between the last picture and the press, then the page is drawn again.
        p.set_gov(table(&[me, kim]));
        let named = |c: Option<crate::gov_desk::Change>| match c {
            Some(crate::gov_desk::Change::Standing(s)) => Some(s.key),
            _ => None,
        };
        assert_ne!(named(p.press_rights(admin.id, 0)), Some(kim));
        p.view(&[kim], None);
        assert_eq!((p.selected, p.rights), (Some(kim), None));
        assert_eq!(named(p.press_rights(admin.id, 0)), None);
        // Another player chosen on the left is another page, on purpose.
        p.set_gov(table(&[me, kim, sam]));
        p.press(row.buttons.iter().find(|b| b.label == "Rights").unwrap().id, None);
        let to = p.directory.iter().find(|b| b.enabled || p.directory.len() == 1).expect("a player").id;
        p.press(to, None);
        assert_eq!(p.rights, p.selected);
    }

    /// Kin lists the friends and the others after the players here, each once, and opens their page; the confidant mark is
    /// held, never pressed.
    #[test]
    fn kin_shows_the_friends_who_are_elsewhere() {
        let person = |n: u8, friend| Person {
            key: MemberKey([n; 32]),
            shown: format!("Friend {n}"),
            name: None,
            own_name: None,
            friend,
            confidant: false,
            added_me: false,
            says_added: false,
            online: None,
        };
        let kin = Kin { friends: vec![person(0x31, true), person(0x32, true)], recent: vec![person(0x33, false)] };
        let mut p = PeoplePage::default();
        let now = std::time::Instant::now();
        assert!(p.kin_due(now));
        p.set_kin(kin, None, now);
        assert!(!p.kin_due(now));
        p.view(&[MemberKey([0x31; 32])], None);
        let labels: Vec<_> = p.directory.iter().map(|b| b.label.clone()).collect();
        assert_eq!(labels[1..], ["Friend 50", "Friend 51"], "who is here stands there once");
        p.press(p.directory[1].id, None);
        p.view(&[MemberKey([0x31; 32])], None);
        let page = p.of_away(&MemberKey([0x32; 32]));
        assert_eq!(page.title, "Friend 50");
        let button = |s: &ListSpec, label: &str| {
            s.sections.iter().flat_map(|x| &x.rows).flat_map(|r| &r.buttons).find(|b| b.label == label).unwrap().id
        };
        let mark = button(&page, "Make confidant");
        assert!(is_held(mark) && !is_take(mark));
        assert_eq!(p.press(mark, None), None);
        assert_eq!(p.take_act(), None, "a press alone does nothing");
        assert_eq!(p.confide_of(mark), Some(Act::Confide(MemberKey([0x32; 32]), true)));
        let remove = button(&page, "Remove friend");
        p.press(remove, None);
        assert_eq!(p.take_act(), None);
        p.press(remove, None);
        assert_eq!(p.take_act(), Some(Act::Remove(MemberKey([0x32; 32]))));
    }

    const A: MemberKey = MemberKey([0xa1; 32]);
    const B: MemberKey = MemberKey([0xb2; 32]);

    fn ids(spec: &ListSpec, row: usize) -> Vec<(u32, String, bool)> {
        spec.sections[0].rows[row].buttons.iter().map(|b| (b.id, b.label.clone(), b.enabled)).collect()
    }

    #[test]
    fn kin_recycles_slots_between_frames_and_suspends_the_old_invite() {
        let mut p = PeoplePage::default();
        p.set_invited(Some(vec![]));
        let mut old = p.view(&[A], None);
        let image = old.image(None, false);
        let invite = Some(PageHit::Button(BASE + INVITE));
        let uv = (0..100)
            .flat_map(|y| (0..100).map(move |x| [x as f64 / 100., y as f64 / 100.]))
            .find(|&uv| old.hit(uv) == invite)
            .expect("drawn Invite");
        for n in 1..SLOTS {
            let mut key = [0; 32];
            key[..4].copy_from_slice(&n.to_le_bytes());
            p.slot(&MemberKey(key));
        }
        let mut next = p.view(&[A, B], None);
        assert_eq!(next.hit(uv), None, "do not reuse the drawn Invite for a different player");
        assert_eq!(p.directory[0].id, SELECT + p.slots[&A]);
        assert_ne!(p.directory[0].id, p.directory[1].id);
        assert!(Arc::ptr_eq(&image, &next.image(None, false)));
        p.shared.lock().unwrap().settle();
        next.image(None, false);
        assert_eq!(next.hit(uv), invite);
    }

    #[test]
    fn kin_has_a_bounded_page_and_keeps_each_players_button_ids() {
        let mut p = PeoplePage::default();
        let members: Vec<_> = (0..18).map(|i| MemberKey([i; 32])).collect();
        p.set_invited(Some(vec![]));
        let first = p.spec(&members, None);
        let rows: Vec<_> = first.sections.iter().flat_map(|s| &s.rows).collect();
        assert!(rows.len() <= 7);
        let next = rows.iter().flat_map(|r| &r.buttons).find(|b| b.label == "Next").unwrap();
        p.press(next.id, None);
        let page = p.spec(&members, None);
        let target = page.sections.iter().flat_map(|s| &s.rows).find(|r| r.text == name(&members[6])).unwrap();
        assert_eq!(target.buttons[0].id, BASE + 6 * PER + INVITE);
        p.clear();
        assert_eq!(p.spec(&members, None), first);
    }

    /// (The Private item) While the domain has an Access row, each player's row offers Invite, or to take it back once
    /// invited, voice or not; a press asks the present session to write it (crate::invite). Without one, no such
    /// button.
    #[test]
    fn a_player_s_row_offers_invite_or_remove_while_there_is_a_domain_to_invite_to() {
        let mut p = PeoplePage::default();
        let label = |spec: &ListSpec, row: usize| spec.sections[0].rows[row].buttons.last().map(|b| b.label.clone());
        let spec = p.spec(&[A, B], None);
        assert!(spec.sections[0].rows.iter().all(|r| r.buttons.is_empty()), "no Access row: no Invite");
        p.set_invited(Some(vec![A]));
        let spec = p.spec(&[A, B], None);
        assert_eq!(
            (label(&spec, 0).as_deref(), label(&spec, 1).as_deref()),
            (Some("Take back invite"), Some("Invite"))
        );
        let s = Settings::in_memory();
        let spec = p.spec(&[A, B], Some(&s));
        assert_eq!(label(&spec, 1).as_deref(), Some("Invite"), "beside the voice buttons");
        let invite = spec.sections[0].rows[1].buttons.last().unwrap().id;
        assert!(p.press(invite, Some(&s)).is_some_and(|m| m.starts_with("Inviting")));
        assert!(crate::invite::take().contains(&(B, true)));
        // A guest's is grey, and the page says why.
        let table = pe_seams::GovTable::of_rights(
            pe_seams::Frame(0),
            [(A, pe_seams::GUEST_RIGHTS), (B, pe_seams::ADMIN_RIGHTS)],
        );
        p.set_gov(Some((std::sync::Arc::new(table), A, false)));
        let spec = p.spec(&[B], None);
        let button = spec.sections[0].rows[0].buttons.iter().find(|b| b.label == "Invite").unwrap();
        assert!(!button.enabled && spec.lines.iter().any(|l| l == "Only admins can invite players."), "{spec:?}");
    }

    /// What a guest asks stands above everything else, with an admin's two answers.
    #[test]
    fn an_admin_answers_what_a_guest_asks() {
        let mut p = PeoplePage::default();
        let now = std::time::Instant::now();
        let before = now.checked_sub(2 * SETTLE).expect("a PC on for two seconds");
        p.set_asks(vec![(B, pe_seams::ROLE_ADMIT)], before);
        let spec = p.spec(&[A], None);
        let row = &spec.sections[0].rows[0];
        assert_eq!(
            (spec.sections[0].heading.as_str(), row.detail.as_str()),
            ("Asking", "asks to let their friends in")
        );
        let labels: Vec<&str> = row.buttons.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(labels, ["Allow", "No"]);
        for (b, allowed) in row.buttons.iter().zip([true, false]) {
            assert_eq!(p.press(b.id, None), None);
            assert_eq!((p.take_answer(), p.take_answer()), (Some((B, pe_seams::ROLE_ADMIT, allowed)), None));
        }
        // They ask for something else just before the press: Allow stays grey for a moment, and gives nothing.
        let (allow, no) = (row.buttons[0].id, row.buttons[1].id);
        p.set_asks(vec![(B, pe_world::perm::OTHERS)], now);
        let row = p.spec(&[A], None).sections[0].rows[0].clone();
        assert!(!row.buttons[0].enabled && row.buttons[1].enabled, "{row:?}");
        p.press(allow, None);
        assert_eq!(p.take_answer(), None);
        p.press(no, None);
        assert_eq!(p.take_answer(), Some((B, pe_world::perm::OTHERS, false)));
        // Somebody new above them: both wait, for the lines have moved.
        p.set_asks(vec![(A, pe_seams::ROLE_ADMIT), (B, pe_world::perm::OTHERS)], now);
        p.press(no, None);
        assert_eq!(p.take_answer(), None);
        p.set_asks(Vec::new(), now);
        assert_eq!(p.spec(&[A], None).sections[0].heading, "In this domain");
    }

    /// Each other player gets a row with Quieter, Louder and Mute; the presses change the local store's per-player
    /// keys, which the voice thread reads, and the row shows the new value.
    #[test]
    fn a_player_s_row_changes_their_voice_in_the_local_store() {
        let s = Settings::in_memory();
        let mut p = PeoplePage::default();
        let spec = p.spec(&[A, B], Some(&s));
        assert_eq!(spec.sections[0].rows.len(), 2);
        assert_eq!(spec.sections[0].rows[0].text, "Player a1a1a1a1");
        assert_eq!(spec.sections[0].rows[0].detail, "Voice 100%");
        let b = ids(&spec, 1);
        assert_eq!(b.iter().map(|x| x.1.as_str()).collect::<Vec<_>>(), ["Quieter", "Louder", "Mute"]);
        assert!(b.iter().all(|x| owns(x.0)));

        // B quieter twice, then muted: A is untouched.
        assert_eq!(p.press(b[0].0, Some(&s)).unwrap(), "Player b2b2b2b2: voice 90%");
        p.press(b[0].0, Some(&s));
        assert_eq!(p.press(b[2].0, Some(&s)).unwrap(), "Player b2b2b2b2 muted, for you only");
        assert_eq!(player(&s, &B), (80, true));
        assert_eq!(player(&s, &A), (100, false));
        let spec = p.spec(&[A, B], Some(&s));
        assert_eq!(spec.sections[0].rows[1].detail, "Muted (voice 80%)");
        assert!(spec.sections[0].rows[1].dim);
        assert_eq!(ids(&spec, 1)[2].1, "Unmute");
        assert_eq!(spec.lines.last().unwrap(), "Player b2b2b2b2 muted, for you only");
    }

    /// Who is far away can be muted, and given or refused rights, as if they stood beside this player, and their row says where they
    /// are.
    #[test]
    fn a_far_player_s_row_says_so() {
        let s = Settings::in_memory();
        let mut p = PeoplePage::default();
        p.set_far(vec![B]);
        let spec = p.spec(&[A, B], Some(&s));
        assert_eq!([0, 1].map(|i| spec.sections[0].rows[i].detail.clone()), ["Voice 100%", "far away · Voice 100%"]);
        assert_eq!(ids(&spec, 1).len(), 3);
        assert_eq!(p.spec(&[B], None).sections[0].rows[0].detail, "far away · Voice isn't running");
    }

    /// Louder stops at the store's 200 %, Quieter at 0 %, and the button greys out at each end.
    #[test]
    fn the_volume_stops_at_its_range_and_the_button_greys() {
        let s = Settings::in_memory();
        let mut p = PeoplePage::default();
        let louder = ids(&p.spec(&[A], Some(&s)), 0)[1].0;
        for _ in 0..15 {
            p.press(louder, Some(&s));
        }
        assert_eq!(player(&s, &A).0, 200);
        assert!(!ids(&p.spec(&[A], Some(&s)), 0)[1].2, "Louder greyed at 200 %");
        let quieter = louder - 1;
        for _ in 0..25 {
            p.press(quieter, Some(&s));
        }
        assert_eq!(player(&s, &A).0, 0);
        assert!(!ids(&p.spec(&[A], Some(&s)), 0)[0].2, "Quieter greyed at 0 %");
    }

    /// Whoever's media is in the world has a row to hide it, gone or not, and without voice too.
    #[test]
    fn a_person_s_media_is_hidden_from_its_own_section() {
        let hidden = Hidden::new(Settings::in_memory());
        let mut p = PeoplePage::default();
        p.set_media(Some((hidden.clone(), vec![B])));
        let spec = p.spec(&[A], None);
        assert_eq!(spec.sections.len(), 2);
        let row = &spec.sections[1].rows[0];
        assert_eq!((row.text.as_str(), row.detail.as_str()), ("Player b2b2b2b2", "Shown"));
        let id = row.buttons[0].id;
        assert!(owns(id) && p.press(id, None).is_some_and(|m| m.contains("hidden, for you only")));
        assert!(hidden.hides(&B) && !hidden.hides(&A));
        assert_eq!(p.spec(&[A], None).sections[1].rows[0].buttons[0].label, "Show");
        p.press(id, None);
        assert!(!hidden.hides(&B));
        p.set_media(Some((hidden, Vec::new())));
        assert_eq!(p.spec(&[A], None).sections.len(), 1, "no one's: no section");
    }

    /// A player keeps their slot when the list changes, so a press names who the player saw; without voice the rows
    /// show with no buttons; with no one else here the section says so.
    #[test]
    fn slots_hold_across_list_changes_and_the_page_says_when_voice_or_people_are_missing() {
        let s = Settings::in_memory();
        let mut p = PeoplePage::default();
        let b_mute = ids(&p.spec(&[A, B], Some(&s)), 1)[2].0;
        p.spec(&[B], Some(&s)); // A left: B's row is now the first, its ids the same
        assert_eq!(ids(&p.spec(&[B], Some(&s)), 0)[2].0, b_mute);
        p.press(b_mute, Some(&s));
        assert_eq!(player(&s, &B), (100, true));

        let spec = p.spec(&[A], None);
        assert!(spec.sections[0].rows[0].buttons.is_empty());
        assert_eq!(spec.sections[0].rows[0].detail, "Voice isn't running");
        assert_eq!(p.press(b_mute, None), None);
        assert!(p.spec(&[], Some(&s)).sections[0].rows.is_empty());
        assert_eq!(p.spec(&[], Some(&s)).sections[0].empty, "No one else is here");
    }

    /// While worlds are split, a section above the voice rows lists who with, and Take their world only where the
    /// choice is open; its id names the player and is a hold, not a press; the fill shows on it.
    #[test]
    fn a_split_shows_above_the_voice_rows_with_take_where_open() {
        use crate::desync_choice::Row as Split;
        let s = Settings::in_memory();
        let mut p = PeoplePage::default();
        p.set_split(vec![
            Split { who: A, detail: "Worlds split".into(), take: true },
            Split { who: B, detail: "Player b2b2b2b2 is taking your world".into(), take: false },
        ]);
        let spec = p.spec(&[A, B], Some(&s));
        assert_eq!(spec.sections.len(), 2);
        assert_eq!(spec.sections[0].heading, "Worlds split");
        let take = &spec.sections[0].rows[0].buttons;
        assert_eq!(take.len(), 1);
        assert_eq!(take[0].label, "Take their world");
        assert!(is_take(take[0].id) && owns(take[0].id));
        assert_eq!(p.take_of(take[0].id), Some(A));
        assert!(spec.sections[0].rows[1].buttons.is_empty(), "no take while they take ours");
        assert_eq!(spec.sections[1].rows.len(), 2, "the voice rows stay");
        assert!(!is_take(spec.sections[1].rows[0].buttons[0].id));
        assert!(spec.lines[0].starts_with("Hold Take their world until it fills"));
        assert_eq!(p.press(take[0].id, Some(&s)), None, "a press alone takes nothing");
        p.set_fill(Some((take[0].id, 40)));
        assert_eq!(p.spec(&[A, B], Some(&s)).fill, Some((take[0].id, 40)));
        p.set_split(Vec::new());
        assert_eq!(p.spec(&[A, B], Some(&s)).sections.len(), 1);
    }
}
