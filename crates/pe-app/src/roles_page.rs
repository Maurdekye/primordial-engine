//! The menu's pages on roles (guest rights, piece 7; design: @gnosarium-ux's guest-design): what one player may do here
//! ([`RolesPage::person`], under Kin), who joins as what, and the domain's roles ([`RolesPage::matrix`], under Domains,
//! Access). They read the agreed table ([`GovTable`]) and give back the change an admin asked for ([`Change`]), which the
//! session's desk signs (crate::gov_desk). Nothing here decides: the table refuses what may not be.
//!
//! - **Who isn't an admin** sees the pages with every change greyed, and why.
//! - **A press names what was shown:** the roles by their place on the page when it was last drawn, so a role that another
//!   admin moved meanwhile is never taken for its neighbour.
//! - **A new role** starts with a guest's rights and a name of its own ("Role 2"), at the end of the order.

use pe_render::menu::Button;
use pe_render::page_list::{ListSpec, Row as Line, Section};
use pe_seams::MemberKey;
use pe_seams::table::{
    ADMIN_ROLE, GUEST_RIGHTS, GUEST_ROLE, GovTable, Held, MAX_ROLES, Role, RoleId, Row, SetMatrix, SetStanding,
    Verdict, Why,
};
use pe_world::perm;

use crate::asking::Mine;
use crate::gov_desk::{Answer, Change};

/// The pages' first button id, above the Scripts page's and below People's.
pub const BASE: u32 = 0x2_A000;
const BACK: u32 = BASE;
pub(crate) const ROLES: u32 = BASE + 1;
const NEW: u32 = BASE + 2;
const RESET: u32 = BASE + 3;
const DROP: u32 = BASE + 4;
/// Kept only until the domain closes (+ 0), or for good (+ 1).
const SAVED: u32 = BASE + 6;
/// How long the domain stays open without an admin, one id for each of [`STAYS`]. The row is on Access itself.
const STAYS_OPEN: u32 = BASE + 8;
/// A right off (+ 0) or on (+ 1), two ids for each of [`RIGHTS`].
const RIGHT: u32 = BASE + 0x10;
/// Asks the admins for a right, one id for each of [`RIGHTS`].
const ASK: u32 = BASE + 0x20;
/// From here on, [`STEP`] ids for each kind, one for each role shown.
const STEP: u32 = 0x20;
const PERSON: u32 = BASE + 0x40;
pub(crate) const OPEN: u32 = PERSON + STEP;
const UP: u32 = OPEN + STEP;
const DOWN: u32 = UP + STEP;
/// The role a line names from the page that lists them all.
const PICK: u32 = DOWN + STEP;
/// By [`Row`].
const CELL: u32 = PICK + STEP;
const CHANGE: u32 = CELL + 4 * STEP;
const END: u32 = CHANGE + STEP;
const _: () = assert!(MAX_ROLES <= STEP as usize && END <= crate::people_page::BASE);

/// The rights a role can have, as the pages name them.
pub const RIGHTS: [(u32, &str); 5] = [
    (perm::EDIT, "Bring and build things"),
    (perm::SCRIPT, "Add scripts"),
    (perm::OTHERS, "Change what others made"),
    (perm::ADMIT, "Let their friends in"),
    (perm::AGENT, "Build with assistants"),
];

/// The choices for how long a domain stays open without an admin, in seconds. The console and assistants can set others.
const STAYS: [u16; 4] = [30, 120, 600, 3_600];

/// Why a change is greyed for somebody who isn't an admin.
pub const ADMINS_ONLY: &str = "Only admins can change this.";
/// Under what a guest may do: how asking for more goes, and after a No.
const ASK_SAYS: &str = "Ask sends it to the admins who are here now. One at a time.";
const SAID_NO: &str = "An admin said no. You can ask again once this domain reopens.";
/// Beside the matrix's third line while it gives Admin (@coordinator-opus).
const ANYONE_CAN: &str = "Then anyone here can make anyone an admin.";
/// As many roles as fit beside a line; with more, the line has one button that opens the list.
const BESIDE: usize = 3;

pub fn owns(id: u32) -> bool {
    (BASE..END).contains(&id)
}

/// Whose role a list of all roles is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum For {
    Person,
    Cell(Row),
}

/// The page over the one its section opened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Over {
    #[default]
    Nothing,
    Roles,
    Role(RoleId),
    Pick(For),
}

/// The pages (module doc). One for Kin, one for Domains.
#[derive(Default)]
pub struct RolesPage {
    over: Over,
    /// The roles in the order last drawn: an id's offset names one of these.
    shown: Vec<RoleId>,
}

impl RolesPage {
    /// Whether `id` leaves these pages: Back, on the one their section opened.
    pub fn leaves(&self, id: u32) -> bool {
        id == BACK && self.over == Over::Nothing
    }

    /// Whether another page lies over the one the section opened.
    pub fn over(&self) -> bool {
        self.over != Over::Nothing
    }

    /// Back to the section's own page, as when the menu is opened anew.
    pub fn close(&mut self) {
        self.over = Over::Nothing;
    }

    /// What `who`, called `name`, may do here, for `me`. `keeps`: the domain is saved, so a choice can last.
    pub fn person(&mut self, t: &GovTable, me: MemberKey, who: MemberKey, name: &str, keeps: bool) -> ListSpec {
        let may = t.is_admin(&me);
        self.note(t);
        if self.over == Over::Pick(For::Person) {
            let now = t.members().get(&who).map(|m| m.held.role);
            return self.pick(t, format!("{name}'s role"), now, may);
        }
        let mut spec = page(name.into(), may);
        let Some(held) = t.members().get(&who).map(|m| m.held) else {
            spec.sections[0].empty = format!("{name} isn't here.");
            return spec;
        };
        let standing = t.standing(&who);
        let last = t.is_admin(&who) && !t.members().keys().any(|k| *k != who && t.is_admin(k));
        let rows = &mut spec.sections[0].rows;
        rows.push(back());
        let why = match (last, standing.chosen.is_some()) {
            (true, _) => "The only admin",
            (_, true) => "An admin chose it",
            _ => "By who joins as what",
        };
        rows.push(self.choice(t, "Role", why, held.role, For::Person, may && !last));
        if held.role != ADMIN_ROLE {
            rows.extend(switches(rights(t, held), may));
            if held.own.is_some() {
                let reset = Button { id: RESET, label: "Reset".into(), enabled: may };
                rows.push(line("Not as the role has it", "Some of these are switched for this player alone", [reset]));
            }
        }
        if keeps {
            let detail = if standing.saved { "Kept with the domain" } else { "Until the domain closes" };
            rows.push(line("Always here", detail, off_on(SAVED, standing.saved, may)));
        }
        spec
    }

    /// What `me`, who is no admin, may do here, and how a request for more stands ([`crate::asking`]).
    pub fn own(&mut self, t: &GovTable, me: MemberKey, mine: Mine) -> ListSpec {
        self.over = Over::Nothing;
        let mut spec = page("What you may do here".into(), true);
        let have = t.rights(&me).unwrap_or(0);
        let rows = &mut spec.sections[0].rows;
        rows.push(back());
        for (i, (bit, text)) in RIGHTS.iter().enumerate() {
            let text = text.replace("their friends", "your friends");
            let ask = |label: &str, on| Button { id: ASK + i as u32, label: label.into(), enabled: on };
            let row = match mine {
                _ if needs_first(have, *bit) => line(&text, NEEDS_FIRST, [ask("Ask", false)]),
                _ if have & (perm::ADMIN | bit) != 0 => line(&text, "Yes", []),
                Mine::Asked(b) if b == *bit => line(&text, "The admins here were asked", [ask("Asked", false)]),
                Mine::Refused => line(&text, "No", [ask("Ask", false)]),
                _ => line(&text, "No", [ask("Ask", true)]),
            };
            rows.push(row);
        }
        spec.lines.push(if mine == Mine::Refused { SAID_NO } else { ASK_SAYS }.into());
        spec
    }

    /// The right a press of `id` on [`RolesPage::own`] asks for.
    pub fn asked(id: u32) -> Option<u32> {
        RIGHTS.get(id.checked_sub(ASK)? as usize).map(|(bit, _)| *bit)
    }

    /// Who joins as what, for `me`; from there the roles and each one's rights.
    pub fn matrix(&mut self, t: &GovTable, me: MemberKey) -> ListSpec {
        let may = t.is_admin(&me);
        self.note(t);
        if let Over::Role(r) = self.over
            && t.place(r).is_none()
        {
            self.over = Over::Roles;
        }
        match self.over {
            Over::Pick(For::Cell(row)) => self.pick(t, words(row).0.into(), Some(t.cell(row)), may),
            Over::Roles => self.roles(t, may),
            Over::Role(r) => role_page(t, r, may),
            Over::Nothing | Over::Pick(For::Person) => {
                let mut spec = page("Who joins as what".into(), may);
                let rows = &mut spec.sections[0].rows;
                rows.push(back());
                for row in Row::ALL {
                    let (text, of) = words(row);
                    let warn = row == Row::FriendOfPlayer && t.cell(row) == ADMIN_ROLE;
                    let of = if warn { format!("{of}. {ANYONE_CAN}") } else { of.into() };
                    rows.push(self.choice(t, text, &of, t.cell(row), For::Cell(row), may));
                }
                rows.push(line("Roles", "What each one may do", [Button::new(ROLES, "Open")]));
                spec.lines.push("The highest role that fits counts, for whoever comes in from now on.".into());
                spec
            }
        }
    }

    fn note(&mut self, t: &GovTable) {
        self.shown = t.roles().iter().map(|r| r.id).collect();
    }

    /// A line with the role it has now: each role a button, or one that opens the list.
    fn choice(&self, t: &GovTable, text: &str, detail: &str, now: RoleId, whose: For, may: bool) -> Line {
        let (base, change) = match whose {
            For::Person => (PERSON, CHANGE + 4),
            For::Cell(row) => (CELL + row as u32 * STEP, CHANGE + row as u32),
        };
        if t.roles().len() > BESIDE {
            let label = t.roles().iter().find(|r| r.id == now).map(name).unwrap_or_default();
            return line(text, detail, [Button { id: change, label, enabled: may }]);
        }
        let buttons = t.roles().iter().enumerate().map(|(i, r)| picked(base + i as u32, &name(r), r.id == now, may));
        line(text, detail, buttons)
    }

    /// Every role, one to a line, to choose from.
    fn pick(&self, t: &GovTable, title: String, now: Option<RoleId>, may: bool) -> ListSpec {
        let mut spec = page(title, may);
        let rows = &mut spec.sections[0].rows;
        rows.push(back());
        for (i, r) in t.roles().iter().enumerate() {
            let on = Some(r.id) == now;
            let label = if on { "• Chosen" } else { "Choose" };
            let button = Button { id: PICK + i as u32, label: label.into(), enabled: may && !on };
            rows.push(line(&name(r), &says(r.rights), [button]));
        }
        spec
    }

    fn roles(&self, t: &GovTable, may: bool) -> ListSpec {
        let mut spec = page("Roles".into(), may);
        let rows = &mut spec.sections[0].rows;
        rows.push(back());
        let last = t.roles().len() - 1;
        for (i, r) in t.roles().iter().enumerate() {
            let at = i as u32;
            // Admin is always the highest, with every right.
            let buttons = (i > 0).then(|| {
                [
                    Button::new(OPEN + at, "Open"),
                    Button { id: UP + at, label: "Up".into(), enabled: may && i > 1 },
                    Button { id: DOWN + at, label: "Down".into(), enabled: may && i < last },
                ]
            });
            rows.push(line(&name(r), &says(r.rights), buttons.into_iter().flatten()));
        }
        let room = t.roles().len() < MAX_ROLES;
        let detail = if room { "Starts with what a guest may do" } else { "There is no room for another" };
        rows.push(line("New role", detail, [Button { id: NEW, label: "Add".into(), enabled: may && room }]));
        spec.lines.push("The higher role counts where several fit.".into());
        spec
    }

    /// A press of `id` ([`owns`]): the change to sign, if it asks for one. `who`: whose page it is, under Kin. `fresh`: any
    /// number, for the id of a new role.
    pub fn press(&mut self, id: u32, t: &GovTable, who: Option<MemberKey>, fresh: u32) -> Option<Change> {
        let shown = |base: u32| self.shown.get(id.checked_sub(base)? as usize).copied();
        let of = |r: RoleId| t.roles().iter().find(|x| x.id == r);
        let here = who.and_then(|k| Some((k, t.members().get(&k)?.held)));
        let choose = |k: MemberKey, held: Held| {
            let gives = rights(t, held) & (perm::ADMIN | perm::ADMIT) != 0;
            Some(Change::Standing(SetStanding { chosen: Some(held), gives, ..SetStanding::about(k) }))
        };
        let set = |whose: For, role: RoleId| match whose {
            For::Person => choose(who?, Held { role, own: None }),
            For::Cell(row) => Some(Change::Rules(SetMatrix::Cell { row, role })),
        };
        match id {
            BACK => {
                self.over = if matches!(self.over, Over::Role(_)) { Over::Roles } else { Over::Nothing };
                None
            }
            ROLES => {
                self.over = Over::Roles;
                None
            }
            NEW => {
                // Neither Admin's nor Guest's, nor one that is there.
                let role = (0..).map(|i| fresh.wrapping_add(i)).find(|r| *r > GUEST_ROLE && of(*r).is_none())?;
                let name = (2..).map(|n| format!("Role {n}")).find(|n| t.roles().iter().all(|r| r.name != *n))?;
                Some(Change::Rules(SetMatrix::New { role, name, rights: GUEST_RIGHTS }))
            }
            RESET => here.and_then(|(k, h)| choose(k, Held { own: None, ..h })),
            DROP => match self.over {
                Over::Role(role) => Some(Change::Rules(SetMatrix::Drop { role })),
                _ => None,
            },
            i if i == SAVED || i == SAVED + 1 => {
                let (key, held) = here?;
                // What the table gave them by itself is kept as chosen.
                let chosen = t.standing(&key).chosen.is_none().then_some(held);
                let gives = chosen.is_some_and(|h| rights(t, h) & (perm::ADMIN | perm::ADMIT) != 0);
                Some(Change::Standing(SetStanding {
                    chosen,
                    gives,
                    saved: Some(i == SAVED + 1),
                    ..SetStanding::about(key)
                }))
            }
            i if (RIGHT..RIGHT + 2 * RIGHTS.len() as u32).contains(&i) => {
                let (bit, on) = (RIGHTS[((i - RIGHT) / 2) as usize].0, (i - RIGHT) % 2 == 1);
                let to = |now: u32| if on { now | bit } else { now & !bit };
                if let (Over::Role(role), None) = (self.over, who) {
                    return Some(Change::Rules(SetMatrix::Rights { role, rights: to(of(role)?.rights) }));
                }
                let (k, held) = here?;
                let own = to(rights(t, held));
                let as_role = of(held.role).is_some_and(|r| r.rights == own);
                choose(k, Held { role: held.role, own: (!as_role).then_some(own) })
            }
            i if (PERSON..PERSON + STEP).contains(&i) => set(For::Person, shown(PERSON)?),
            i if (OPEN..OPEN + STEP).contains(&i) => {
                self.over = Over::Role(shown(OPEN)?);
                None
            }
            i if (UP..PICK).contains(&i) => {
                let up = i < DOWN;
                let role = shown(if up { UP } else { DOWN })?;
                let place = t.place(role)?;
                let place = if up { place.checked_sub(1)? } else { place + 1 };
                (1..t.roles().len()).contains(&place).then_some(())?;
                Some(Change::Rules(SetMatrix::Place { role, place: place as u8 }))
            }
            i if (PICK..PICK + STEP).contains(&i) => {
                let Over::Pick(whose) = self.over else { return None };
                let role = shown(PICK)?;
                self.over = Over::Nothing;
                set(whose, role)
            }
            i if (CELL..CHANGE).contains(&i) => {
                let row = Row::from_byte(((i - CELL) / STEP) as u8)?;
                set(For::Cell(row), shown(CELL + row as u32 * STEP)?)
            }
            i if (CHANGE..END).contains(&i) => {
                self.over = Over::Pick(match Row::from_byte((i - CHANGE) as u8) {
                    Some(row) => For::Cell(row),
                    None => For::Person,
                });
                None
            }
            _ => None,
        }
    }
}

/// The page of one role's rights.
fn role_page(t: &GovTable, role: RoleId, may: bool) -> ListSpec {
    let r = t.roles().iter().find(|r| r.id == role);
    let mut spec = page(r.map(name).unwrap_or_default(), may);
    let rows = &mut spec.sections[0].rows;
    rows.push(back());
    rows.extend(switches(r.map_or(0, |r| r.rights), may && role != ADMIN_ROLE));
    if role > GUEST_ROLE {
        let used = t.members().values().any(|m| m.held.role == role)
            || t.standings().values().any(|s| s.chosen.is_some_and(|h| h.role == role))
            || Row::ALL.iter().any(|row| t.cell(*row) == role);
        let detail = if used { "A player or a line of who joins as what has it" } else { "Nobody has it" };
        rows.push(line(
            "Delete this role",
            detail,
            [Button { id: DROP, label: "Delete".into(), enabled: may && !used }],
        ));
    }
    spec.lines.push("A change counts at once for everyone who has this role,".into());
    spec.lines.push("except where an admin switched something for one player alone.".into());
    spec
}

/// A page that says why nothing can be pressed, if so.
fn page(title: String, may: bool) -> ListSpec {
    let lines = if may { Vec::new() } else { vec![ADMINS_ONLY.into()] };
    ListSpec { title, lines, sections: vec![Section::default()], ..Default::default() }
}

fn line(text: &str, detail: &str, buttons: impl IntoIterator<Item = Button>) -> Line {
    Line { text: text.into(), detail: detail.into(), buttons: buttons.into_iter().collect(), ..Default::default() }
}

fn back() -> Line {
    line("", "", [Button::new(BACK, "Back")])
}

/// One of several: marked and not to be pressed while it is the one.
fn picked(id: u32, label: &str, on: bool, may: bool) -> Button {
    Button { id, label: if on { format!("• {label}") } else { label.into() }, enabled: may && !on }
}

fn off_on(id: u32, on: bool, may: bool) -> [Button; 2] {
    [picked(id, "Off", !on, may), picked(id + 1, "On", on, may)]
}

/// The rights, each with Off and On. Without building, the scripts and others' things can't be changed either.
const NEEDS_FIRST: &str = "Needs the first one";

/// Whether `bit` does nothing for somebody with the rights `have`: without building there are no scripts to add, and
/// nothing of others' to change.
fn needs_first(have: u32, bit: u32) -> bool {
    matches!(bit, perm::SCRIPT | perm::OTHERS) && have & (perm::ADMIN | perm::EDIT) == 0
}

fn switches(have: u32, may: bool) -> impl Iterator<Item = Line> {
    RIGHTS.iter().enumerate().map(move |(i, (bit, text))| {
        let needs = needs_first(have, *bit);
        let detail = if needs { NEEDS_FIRST } else { "" };
        line(text, detail, off_on(RIGHT + 2 * i as u32, have & bit != 0, may && !needs))
    })
}

/// The role `k` has here, as players read it, while they are a member.
pub fn role_of(t: &GovTable, k: &MemberKey) -> Option<String> {
    let held = t.members().get(k)?.held;
    t.roles().iter().find(|r| r.id == held.role).map(name)
}

/// What a player asks for, after their name.
pub(crate) fn asks_to(right: u32) -> String {
    let what = RIGHTS.iter().find(|(b, _)| *b == right).map_or_else(String::new, |(_, t)| t.to_lowercase());
    format!("asks to {what}")
}

/// Gives `who` one more right, for them alone; `None` once they have left.
pub(crate) fn allow(t: &GovTable, who: MemberKey, right: u32) -> Option<Change> {
    let held = t.members().get(&who)?.held;
    let own = rights(t, held) | right;
    let chosen = Some(Held { role: held.role, own: Some(own) });
    Some(Change::Standing(SetStanding { chosen, gives: own & perm::ADMIT != 0, ..SetStanding::about(who) }))
}

pub(crate) fn rights(t: &GovTable, held: Held) -> u32 {
    let role = || t.roles().iter().find(|r| r.id == held.role).map_or(0, |r| r.rights);
    held.own.unwrap_or_else(role)
}

/// What a change says once its answer is there; `None` where the page shows already how it is.
pub fn told(a: &Answer) -> Option<&'static str> {
    match a {
        Answer::Took(Verdict::ClosesNotKept { .. }) => {
            Some("They are removed, but the list is full, so they can come back.")
        }
        Answer::Took(_) => None,
        Answer::Nothing(w) => why_not(*w),
        Answer::NotWritten => Some("Your game couldn't change it just now. Press it again."),
    }
}

/// A role as players read it.
pub fn name(r: &Role) -> String {
    match (r.name.as_str(), r.id) {
        ("", ADMIN_ROLE) => "Admin".into(),
        ("", GUEST_ROLE) => "Guest".into(),
        ("", id) => format!("Role {id:x}"),
        (n, _) => n.into(),
    }
}

/// What a role may do, in a line.
fn says(have: u32) -> String {
    if have & perm::ADMIN != 0 {
        return "Everything".into();
    }
    let on: Vec<String> = RIGHTS.iter().filter(|(b, _)| have & b != 0).map(|(_, t)| t.to_lowercase()).collect();
    let mut c = on.join(", ");
    if c.is_empty() {
        return "Look around, carry things and play".into();
    }
    c[..1].make_ascii_uppercase();
    c
}

/// What a change that came to nothing says; `None` where the page shows already how it is.
fn why_not(w: Why) -> Option<&'static str> {
    match w {
        Why::NotAllowed | Why::NoRight => Some("You aren't an admin here any more, so this did nothing."),
        Why::LastAdmin => Some("Nobody here would be an admin then."),
        Why::ListFull => Some("The list is full. Delete something first."),
        Why::InUse => Some("Somebody has this role now, so it can't be deleted."),
        Why::NoRole => Some("Another admin deleted this role just now."),
        Why::NoMember | Why::GoneAlready => Some("They have left."),
        Why::KeptOut => Some("An admin keeps them out."),
        Why::Full => Some("This domain is full."),
        Why::Stale | Why::Chosen | Why::NoChange => None,
    }
}

/// The matrix in a line, for the page that leads to it.
pub fn joins_as(t: &GovTable) -> String {
    let of = |row| t.roles().iter().find(|r| r.id == t.cell(row)).map(name).unwrap_or_default();
    format!("Friends of an admin: {}. Anyone else: {}", of(Row::FriendOfAdmin), of(Row::Stranger))
}

/// How long the domain stays open without an admin: the row on Access. `may`: whether this player can change it now.
pub fn stays_open(t: &GovTable, may: bool) -> Line {
    let now = t.stays_open();
    let buttons = (STAYS_OPEN..).zip(STAYS).map(|(id, s)| picked(id, &span(s), s == now, may));
    let text = format!("Stays open without an admin: {}", span(now));
    line(&text, "If the last admin leaves, it closes at once", buttons)
}

/// What a press of `id` on that row changes; `None` for any other.
pub fn stays_open_pressed(id: u32) -> Option<Change> {
    let secs = *STAYS.get(id.checked_sub(STAYS_OPEN)? as usize)?;
    Some(Change::Rules(SetMatrix::StaysOpen { secs }))
}

fn span(secs: u16) -> String {
    match secs {
        3_600 => "1 hour".into(),
        s if s >= 60 && s % 60 == 0 => format!("{} min", s / 60),
        s => format!("{s} s"),
    }
}

/// A line of the matrix.
fn words(row: Row) -> (&'static str, &'static str) {
    match row {
        Row::ConfidantOfAdmin => ("Confidants", "Of an admin here"),
        Row::FriendOfAdmin => ("Friends", "Of an admin here, or invited by one"),
        Row::FriendOfPlayer => ("Friends of others", "Of any other player here"),
        Row::Stranger => ("Anyone else", "Nobody here knows them"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::Frame;

    const ANA: MemberKey = MemberKey([1; 32]);
    const SAM: MemberKey = MemberKey([2; 32]);

    /// Ana is an admin, Sam a guest.
    fn table() -> GovTable {
        GovTable::of_rights(Frame(0), [(ANA, pe_seams::ADMIN_RIGHTS), (SAM, GUEST_RIGHTS)])
    }

    /// `id`'s button, by its label.
    fn button(s: &ListSpec, line: &str, label: &str) -> Button {
        let l = s.sections[0].rows.iter().find(|r| r.text == line).unwrap_or_else(|| panic!("no line {line}: {s:?}"));
        l.buttons.iter().find(|b| b.label == label).unwrap_or_else(|| panic!("no {label}: {l:?}")).clone()
    }

    /// A guest asks for one right at a time; what an admin allows keeps their role and what they had.
    #[test]
    fn a_guest_asks_for_what_they_lack() {
        let t = table();
        let mut p = RolesPage::default();
        let s = p.own(&t, SAM, Mine::None);
        let yes =
            |text: &str| s.sections[0].rows.iter().any(|r| r.text == text && r.detail == "Yes" && r.buttons.is_empty());
        assert!(yes("Bring and build things") && yes("Add scripts"));
        let ask = button(&s, "Let your friends in", "Ask");
        assert_eq!((ask.enabled, RolesPage::asked(ask.id)), (true, Some(perm::ADMIT)));
        assert!(owns(ask.id) && p.leaves(BACK));
        let s = p.own(&t, SAM, Mine::Asked(perm::ADMIT));
        assert!(!button(&s, "Let your friends in", "Asked").enabled);
        assert!(button(&s, "Change what others made", "Ask").enabled, "another in its place");
        let s = p.own(&t, SAM, Mine::Refused);
        assert!(!button(&s, "Change what others made", "Ask").enabled && s.lines == [SAID_NO]);
        // Without building, a script or somebody else's thing is out of reach whatever the table says.
        let looks = GovTable::of_rights(pe_seams::Frame(0), [(ANA, perm::ADMIN), (SAM, perm::SCRIPT)]);
        let s = p.own(&looks, SAM, Mine::None);
        let row = |t: &str| s.sections[0].rows.iter().find(|r| r.text == t).unwrap();
        for text in ["Add scripts", "Change what others made"] {
            assert!(row(text).detail == NEEDS_FIRST && !row(text).buttons[0].enabled, "{text}");
        }
        assert!(row("Bring and build things").buttons[0].enabled);
        let Some(Change::Standing(c)) = allow(&t, SAM, perm::ADMIT) else { panic!("a change") };
        assert_eq!((c.key, c.gives), (SAM, true));
        assert_eq!(c.chosen, Some(Held { role: GUEST_ROLE, own: Some(GUEST_RIGHTS | perm::ADMIT) }));
        assert_eq!(asks_to(perm::OTHERS), "asks to change what others made");
    }

    /// The switches a player has come from their role until an admin moves one; back at the role's, they have none of
    /// their own. Red with the role's rights written as their own.
    #[test]
    fn a_player_s_rights_are_the_role_s_until_one_is_switched() {
        let t = table();
        let held = t.members()[&SAM].held;
        assert_eq!(rights(&t, held), GUEST_RIGHTS);
        let mut p = RolesPage::default();
        let s = p.person(&t, ANA, SAM, "Sam", true);
        let on = button(&s, "Change what others made", "On");
        let Some(Change::Standing(c)) = p.press(on.id, &t, Some(SAM), 0) else { panic!("a change") };
        assert_eq!((c.key, c.chosen), (SAM, Some(Held { role: GUEST_ROLE, own: Some(GUEST_RIGHTS | perm::OTHERS) })));
        assert!(!c.gives, "nothing that lets them claim something");
        // Switched off again: as the role has it.
        let mut own =
            GovTable::of_rights(Frame(0), [(ANA, pe_seams::ADMIN_RIGHTS), (SAM, GUEST_RIGHTS | perm::OTHERS)]);
        let s = p.person(&own, ANA, SAM, "Sam", true);
        let off = button(&s, "Change what others made", "Off");
        let Some(Change::Standing(c)) = p.press(off.id, &own, Some(SAM), 0) else { panic!("a change") };
        assert_eq!(c.chosen, Some(Held::GUEST));
        assert_eq!(button(&s, "Not as the role has it", "Reset").id, RESET);
        own.set_rights(SAM, 0, Frame(0));
        assert_eq!(p.person(&own, ANA, SAM, "Sam", true).sections[0].empty, "Sam isn't here.");
    }

    /// Only an admin changes anything, and the only admin stays one.
    #[test]
    fn a_guest_sees_it_greyed_and_the_only_admin_stays() {
        let t = table();
        let mut p = RolesPage::default();
        for s in [p.person(&t, SAM, SAM, "Sam", true), p.matrix(&t, SAM)] {
            assert_eq!(s.lines[0], ADMINS_ONLY);
            let on = s.sections[0].rows.iter().flat_map(|r| &r.buttons).filter(|b| b.enabled);
            assert!(on.map(|b| b.id).all(|id| id == BACK || id == ROLES), "{s:?}");
        }
        let s = p.person(&t, ANA, ANA, "Ana", true);
        assert_eq!(s.sections[0].rows[1].detail, "The only admin");
        assert!(!button(&s, "Role", "Guest").enabled);
        let two = GovTable::of_rights(Frame(0), [(ANA, pe_seams::ADMIN_RIGHTS), (SAM, pe_seams::ADMIN_RIGHTS)]);
        assert!(button(&p.person(&two, ANA, ANA, "Ana", true), "Role", "Guest").enabled);
    }

    /// Kept with the domain, a role the table gave by itself becomes a chosen one: else nothing would be kept.
    #[test]
    fn always_here_chooses_the_role_they_have() {
        let t = table();
        let mut p = RolesPage::default();
        let s = p.person(&t, ANA, SAM, "Sam", true);
        let on = button(&s, "Always here", "On");
        let Some(Change::Standing(c)) = p.press(on.id, &t, Some(SAM), 0) else { panic!("a change") };
        assert_eq!((c.chosen, c.saved), (Some(t.members()[&SAM].held), Some(true)));
        assert!(!p.person(&t, ANA, SAM, "Sam", false).sections[0].rows.iter().any(|r| r.text == "Always here"));
    }

    /// The matrix: a line's role is a press, and the third line says what it means to give Admin there.
    #[test]
    fn a_line_of_the_matrix_is_one_press() {
        let t = table();
        let mut p = RolesPage::default();
        let s = p.matrix(&t, ANA);
        let guest = button(&s, "Friends of others", "Guest");
        let cell = SetMatrix::Cell { row: Row::FriendOfPlayer, role: GUEST_ROLE };
        assert_eq!(p.press(guest.id, &t, None, 0), Some(Change::Rules(cell)));
        // Every line gives Admin in a table that nobody changed.
        assert!(s.sections[0].rows.iter().any(|r| r.text == "Friends of others" && r.detail.ends_with(ANYONE_CAN)));
        assert_eq!(s.sections[0].rows.iter().filter(|r| r.detail.contains(ANYONE_CAN)).count(), 1);
    }

    /// A press names the role that was shown, also when the order has changed since. Red with the place read from the table.
    #[test]
    fn a_press_names_the_role_that_was_shown() {
        let role = |id, name: &str| Role { id, name: name.into(), rights: GUEST_RIGHTS };
        let of = |order: [u32; 2]| with(&[role(order[0], "Builder"), role(order[1], "Visitor")]);
        let mut p = RolesPage::default();
        let t = of([7, 8]);
        p.press(ROLES, &t, None, 0);
        let s = p.matrix(&t, ANA);
        let open = button(&s, "Builder", "Open");
        let mut moved = of([7, 8]);
        step(&mut moved, SetMatrix::Place { role: 8, place: 1 });
        assert_ne!(moved.roles()[1].id, t.roles()[1].id, "another admin moved it");
        p.press(open.id, &moved, None, 0);
        assert_eq!(p.over, Over::Role(7));
    }

    /// A new role has an id and a name that nobody has.
    #[test]
    fn a_new_role_is_nobody_else_s() {
        let role = |id, name: &str| Role { id, name: name.into(), rights: 0 };
        let t = with(&[role(7, "Role 2"), role(8, "Role 4")]);
        let mut p = RolesPage::default();
        let Some(Change::Rules(SetMatrix::New { role, name, rights })) = p.press(NEW, &t, None, 7) else {
            panic!("a new role")
        };
        assert_eq!((role, name.as_str(), rights), (9, "Role 3", GUEST_RIGHTS));
        let Some(Change::Rules(SetMatrix::New { role, .. })) = p.press(NEW, &t, None, 0) else { panic!("one") };
        assert!(role > GUEST_ROLE);
    }

    /// Ana's table with `more` roles after Guest.
    fn with(more: &[Role]) -> GovTable {
        let mut t = table();
        for r in more {
            step(&mut t, SetMatrix::New { role: r.id, name: r.name.clone(), rights: r.rights });
        }
        t
    }

    /// Ana's change of the rules.
    fn step(t: &mut GovTable, m: SetMatrix) {
        let op = pe_seams::membership::GovOp::Matrix(m);
        let act = pe_seams::membership::Act { by: ANA, at: Frame(1), op, proof: Vec::new() };
        assert!(t.step(&act).has_effect(), "it counts");
    }
}
