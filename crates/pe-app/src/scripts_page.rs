//! The Scripts page under Domains (@ticket:primordial-engine/a-saved-domain-and-a-saved-object-keep-their-scr; places and
//! words by @gnosarium-ux): the scripts of the domain the player is in, those that aren't running first, and a page for
//! each with why it isn't, Try again, and Remove. The list has "Start the scripts" on top while they are held back
//! ([`crate::held`]).
//!
//! - **Remove asks first.** The question takes the page's place: "Keep it" stands where "Remove" was, and "Remove" where
//!   "Back" was, so a double press removes nothing. It says what goes with the script, kept up to date ([`script_list`]);
//!   if that changed just before the press, it asks again.
//! - **Ids** are [`BASE`] and up. A row keeps its script's slot for the page's life, so a press names the script the player
//!   saw, wherever its row is by then.

use std::sync::Arc;
use std::time::{Duration, Instant};

use pe_render::menu::Button;
use pe_render::page_list::{ListSpec, Row, Section};
use pe_seams::world_api::ScriptRemoval;
use pe_world::script::AssetId;

use crate::held::Held;
use crate::script_list::{Removed, Scripts, View, objects};
use crate::sessions_page::wrapped;

/// The page's first button id, between the Domains page's own and People's.
pub const BASE: u32 = 0x2_8000;
const BACK: u32 = BASE;
const START: u32 = BASE + 1;
const AGAIN: u32 = BASE + 2;
const ASK: u32 = BASE + 3;
const KEEP: u32 = BASE + 4;
const REMOVE: u32 = BASE + 5;
const OPEN: u32 = BASE + 0x100;
const SLOTS: u32 = 0x1000;
const _: () = assert!(OPEN + SLOTS <= crate::people_page::BASE);

/// How long a line of what a press did stays.
const SAID: Duration = Duration::from_secs(10);
/// How long the list says that the scripts are starting.
const STARTING: Duration = Duration::from_secs(6);
/// The most characters in a line under the rows.
const LINE: usize = 100;

pub fn owns(id: u32) -> bool {
    (BASE..OPEN + SLOTS).contains(&id)
}

/// The page (module doc).
#[derive(Default)]
pub struct ScriptsPage {
    open: Option<AssetId>,
    asking: bool,
    slots: Vec<AssetId>,
    /// What the question showed last, which is what a press agrees to.
    shown: Option<ScriptRemoval>,
    said: Option<(String, Instant)>,
}

impl ScriptsPage {
    /// The page's content over `scripts` at `now`.
    pub fn spec(&mut self, scripts: &Arc<Scripts>, now: Instant) -> ListSpec {
        match scripts.removed() {
            Some(Removed::Done(name)) => {
                (self.open, self.asking) = (None, false);
                self.say(format!("{name} was removed from this domain."), now, SAID);
            }
            Some(Removed::Changed) => self.say("What it takes changed just now. Look again.".into(), now, SAID),
            Some(Removed::Refused(why)) => {
                self.asking = false;
                self.say(why, now, SAID);
            }
            None => {}
        }
        let view = scripts.view(self.open, now);
        self.shown = view.removal.as_ref().filter(|(a, _)| self.open == Some(*a)).map(|(_, r)| r.clone());
        self.of(&view, scripts.removing(), now)
    }

    fn say(&mut self, line: String, now: Instant, long: Duration) {
        self.said = Some((line, now + long));
    }

    /// Back to the list, as when the menu is opened anew.
    pub fn close(&mut self) {
        (self.open, self.asking) = (None, false);
    }

    fn slot(&mut self, a: &AssetId) -> u32 {
        if let Some(i) = self.slots.iter().position(|x| x == a) {
            return i as u32;
        }
        if self.slots.len() == SLOTS as usize {
            self.slots.clear();
        }
        self.slots.push(*a);
        self.slots.len() as u32 - 1
    }

    fn of(&mut self, view: &View, removing: bool, now: Instant) -> ListSpec {
        // Whoever removed the open one, its page goes with it.
        let line = self.open.and_then(|a| view.scripts.iter().find(|l| l.asset == a)).cloned();
        if line.is_none() {
            self.close();
        }
        let mut spec = ListSpec { title: "Scripts".into(), ..Default::default() };
        let row = |text: String, detail: String, button: Option<Button>| Row {
            text,
            detail,
            buttons: button.into_iter().collect(),
            ..Default::default()
        };
        let rows = match line {
            None => {
                let mut rows = Vec::new();
                if let Held::Yes { may_start, .. } = view.held {
                    let why =
                        if may_start { "This domain was opened without them." } else { "Only an admin can do this." };
                    let start = Button { id: START, label: "Start".into(), enabled: may_start };
                    rows.push(row("Start the scripts".into(), why.into(), Some(start)));
                }
                for l in &view.scripts {
                    let state = match &l.not_running {
                        Some(why) => format!("Not running: {why}"),
                        None => "Running".into(),
                    };
                    let detail = if l.newest { format!("{state} · changed last") } else { state };
                    let open = Button::new(OPEN + self.slot(&l.asset), "Open");
                    rows.push(Row { dim: l.not_running.is_some(), ..row(l.name.clone(), detail, Some(open)) });
                }
                rows
            }
            Some(l) => {
                spec.title = l.name.clone();
                let state = match (&l.not_running, view.held) {
                    (None, _) => row("Running".into(), String::new(), None),
                    (Some(why), held) => {
                        let again = l.idle && held == Held::No;
                        let button =
                            again.then(|| Button { id: AGAIN, label: "Try again".into(), enabled: l.may_change });
                        row("Not running".into(), sentence(why), button)
                    }
                };
                if self.asking {
                    let (lines, refused) = self.shown.as_ref().map_or_else(
                        || (vec!["Looking at what goes with it…".to_string()], None),
                        |r| (takes(r, view.admin), stops(r, view)),
                    );
                    spec.lines.extend(refused.clone().into_iter().chain(lines).flat_map(|l| wrapped(&l, LINE)));
                    let ready = self.shown.is_some() && refused.is_none() && !removing;
                    let remove = Button { id: REMOVE, label: "Remove".into(), enabled: ready };
                    vec![
                        row(format!("Remove {} from this domain?", l.name), String::new(), Some(remove)),
                        state,
                        row(String::new(), String::new(), Some(Button::new(KEEP, "Keep it"))),
                    ]
                } else {
                    let refused = match (l.may_change, view.may_add) {
                        (true, _) => self.shown.as_ref().and_then(|r| stops(r, view)),
                        (_, true) => Some("Only admins can change this.".into()),
                        _ => Some("You can't change scripts in this domain.".into()),
                    };
                    let ask = Button { id: ASK, label: "Remove".into(), enabled: refused.is_none() };
                    vec![
                        row(String::new(), String::new(), Some(Button::new(BACK, "Back"))),
                        state,
                        row("Remove from this domain".into(), refused.unwrap_or_default(), Some(ask)),
                    ]
                }
            }
        };
        spec.sections = vec![Section { rows, empty: "No scripts in this domain.".into(), ..Default::default() }];
        self.said = self.said.take().filter(|(_, until)| now < *until);
        spec.lines.extend(self.said.iter().flat_map(|(l, _)| wrapped(l, LINE)));
        spec
    }

    /// A press of `id` ([`owns`]). `true` if it opened another page, which starts at its top.
    pub fn press(&mut self, id: u32, scripts: &Arc<Scripts>, now: Instant) -> bool {
        match id {
            BACK => {
                self.close();
                return true;
            }
            START => {
                scripts.switch.start();
                self.say("The scripts are starting.".into(), now, STARTING);
            }
            AGAIN => {
                if let Some(a) = self.open {
                    scripts.again(a);
                    self.say("Trying again.".into(), now, SAID);
                }
            }
            ASK | KEEP => (self.asking, self.said) = (id == ASK, None),
            REMOVE => {
                if let (true, Some(a), Some(shown)) = (self.asking, self.open, self.shown.clone()) {
                    scripts.remove(a, shown);
                }
            }
            i if (OPEN..OPEN + SLOTS).contains(&i) => {
                self.open = self.slots.get((i - OPEN) as usize).copied();
                (self.asking, self.shown, self.said) = (false, None, None);
                return self.open.is_some();
            }
            _ => {}
        }
        false
    }
}

/// `why` as a sentence of its own.
fn sentence(why: &str) -> String {
    let mut c = why.chars();
    let first = c.next().map(|f| f.to_uppercase().collect::<String>()).unwrap_or_default();
    format!("{first}{}.", c.as_str().trim_end_matches('.'))
}

/// Why this player may not remove the script, if so.
fn stops(r: &ScriptRemoval, view: &View) -> Option<String> {
    let who = if r.protected.count == 1 { "that someone else protects" } else { "that others protect" };
    (r.protected.count > 0 && !view.admin)
        .then(|| format!("Only an admin can remove this: {} {who} would lose data.", objects(&r.protected)))
}

/// What goes with the script, one line each. A line whose number is zero is left out.
fn takes(r: &ScriptRemoval, admin: bool) -> Vec<String> {
    let mut lines = Vec::new();
    let data = pe_seams::world_api::ObjectList { count: r.loses_data.count + r.deleted.count, objects: vec![] };
    if data.count == 0 {
        lines.push("No object has any data of it.".into());
    } else {
        lines.push(format!("Its data on {} goes too.", objects(&data)));
    }
    if admin && r.protected.count > 0 {
        lines.push(match r.protected.count {
            1 => "1 of them is protected by someone else.".into(),
            n => format!("{n} of them are protected by others."),
        });
    }
    match r.deleted.count {
        0 => {}
        _ if data.count == 1 => lines.push("It has nothing else and is deleted.".into()),
        1 => lines.push("1 of them has nothing else and is deleted.".into()),
        n => lines.push(format!("{n} of them have nothing else and are deleted.")),
    }
    let names: Vec<&str> = r.used_by.iter().map(|u| u.name.as_str()).collect();
    match names.as_slice() {
        [] => {}
        [one] => lines.push(format!("{one} uses it and may stop working.")),
        [one, two] => lines.push(format!("{one} and {two} use it and may stop working.")),
        [one, two, more @ ..] => {
            let others = if more.len() == 1 { "1 other".into() } else { format!("{} others", more.len()) };
            lines.push(format!("{one}, {two} and {others} use it and may stop working."));
        }
    }
    lines.push("You can't undo this yet.".into());
    lines
}

#[cfg(test)]
mod tests {
    use pe_seams::world_api::{ObjectList, ScriptUse, Version};

    use super::*;
    use crate::script_list::Line;

    fn count(count: u64) -> ObjectList {
        ObjectList { count, objects: vec![] }
    }

    fn removal(data: u64, deleted: u64, protected: u64, users: &[&str]) -> ScriptRemoval {
        let used_by = users.iter().map(|n| ScriptUse { name: n.to_string(), ..Default::default() }).collect();
        ScriptRemoval {
            version: Version("v:1".into()),
            loses_data: count(data),
            loses_mark: count(5),
            deleted: count(deleted),
            protected: count(protected),
            used_by,
            unknown: 0,
        }
    }

    fn view(admin: bool) -> View {
        let line = |n: u8, name: &str, why: Option<&str>, idle, newest| Line {
            asset: [n; 32],
            name: name.into(),
            not_running: why.map(Into::into),
            idle,
            newest,
            may_change: true,
        };
        let scripts =
            vec![line(1, "Door", Some("its build here failed: no"), true, false), line(2, "Blink", None, false, true)];
        View { held: Held::No, scripts, may_add: true, admin, removal: None }
    }

    /// (each row as "text | detail [button]", greyed ones in brackets twice; then the lines)
    fn shown(p: &mut ScriptsPage, v: &View) -> Vec<String> {
        let s = p.of(v, false, Instant::now());
        let button = |b: &Button| if b.enabled { format!(" [{}]", b.label) } else { format!(" [[{}]]", b.label) };
        let row = |r: &Row| format!("{} | {}{}", r.text, r.detail, r.buttons.iter().map(button).collect::<String>());
        let rows = s.sections[0].rows.iter().map(row);
        [s.title.clone()].into_iter().chain(rows).chain(s.lines.clone()).collect()
    }

    #[test]
    fn the_list_and_a_scripts_page() {
        let (mut p, mut v) = (ScriptsPage::default(), view(false));
        let list = [
            "Scripts",
            "Door | Not running: its build here failed: no [Open]",
            "Blink | Running · changed last [Open]",
        ];
        assert_eq!(shown(&mut p, &v), list);
        p.open = Some([1; 32]);
        let page = [
            "Door",
            " |  [Back]",
            "Not running | Its build here failed: no. [Try again]",
            "Remove from this domain |  [Remove]",
        ];
        assert_eq!(shown(&mut p, &v), page);
        v.scripts[0].may_change = false;
        let page = shown(&mut p, &v);
        assert_eq!(page[3], "Remove from this domain | Only admins can change this. [[Remove]]", "a guest's view");
        v.may_add = false;
        let page = shown(&mut p, &v);
        assert_eq!(page[2], "Not running | Its build here failed: no. [[Try again]]");
        assert_eq!(page[3], "Remove from this domain | You can't change scripts in this domain. [[Remove]]");
        // Held back, the list starts them all, and a script's own page doesn't.
        (v.scripts[0].may_change, v.may_add) = (true, true);
        v.held = Held::Yes { after_crash: false, may_start: false };
        assert_eq!(shown(&mut p, &v)[2], "Not running | Its build here failed: no.");
        p.close();
        assert_eq!(shown(&mut p, &v)[1], "Start the scripts | Only an admin can do this. [[Start]]");
        v.held = Held::Yes { after_crash: false, may_start: true };
        assert_eq!(shown(&mut p, &v)[1], "Start the scripts | This domain was opened without them. [Start]");
        v.scripts.clear();
        v.held = Held::No;
        let s = p.of(&v, false, Instant::now());
        assert_eq!((s.sections[0].rows.len(), s.sections[0].empty.as_str()), (0, "No scripts in this domain."));
    }

    /// The question: what goes, in the agreed words, with Keep it where Remove was and nothing to press until it is read.
    #[test]
    fn removing_asks_first_and_says_what_goes() {
        let (mut p, v) = (ScriptsPage { open: Some([2; 32]), asking: true, ..Default::default() }, view(true));
        let page = shown(&mut p, &v);
        assert_eq!(page[1], "Remove Blink from this domain? |  [[Remove]]");
        assert_eq!((page[3].as_str(), page[4].as_str()), (" |  [Keep it]", "Looking at what goes with it…"));
        p.shown = Some(removal(202, 12, 3, &["Door", "Button"]));
        let page = shown(&mut p, &v);
        assert_eq!(page[1], "Remove Blink from this domain? |  [Remove]");
        let lines = [
            "Its data on 214 objects goes too.",
            "3 of them are protected by others.",
            "12 of them have nothing else and are deleted.",
            "Door and Button use it and may stop working.",
            "You can't undo this yet.",
        ];
        assert_eq!(page[4..], lines);
        p.shown = Some(removal(0, 1, 0, &["A", "B", "C", "D", "E"]));
        let lines = [
            "Its data on 1 object goes too.",
            "It has nothing else and is deleted.",
            "A, B and 3 others use it and may stop working.",
            "You can't undo this yet.",
        ];
        assert_eq!(shown(&mut p, &v)[4..], lines);
        p.shown = Some(removal(0, 0, 0, &[]));
        assert_eq!(shown(&mut p, &v)[4..], ["No object has any data of it.", "You can't undo this yet."]);
    }

    /// Someone who isn't an admin can't take what others protect, and is told before the question.
    #[test]
    fn only_an_admin_takes_what_others_protect() {
        let (mut p, v) = (ScriptsPage { open: Some([2; 32]), ..Default::default() }, view(false));
        p.shown = Some(removal(3, 0, 1, &[]));
        let why = "Only an admin can remove this: 1 object that someone else protects would lose data.";
        assert_eq!(shown(&mut p, &v)[3], format!("Remove from this domain | {why} [[Remove]]"));
        assert_eq!(shown(&mut p, &view(true))[3], "Remove from this domain |  [Remove]");
    }

    /// The page of a script that someone else removed goes back to the list, and a press names the script its row showed.
    #[test]
    fn a_press_names_the_script_its_row_showed() {
        let (mut p, mut v) = (ScriptsPage::default(), view(true));
        let ids = |s: &ListSpec| [0, 1].map(|i| s.sections[0].rows[i].buttons[0].id);
        let drawn = ids(&p.of(&v, false, Instant::now()));
        // The list changes between the drawing and the press.
        v.scripts.reverse();
        let now = ids(&p.of(&v, false, Instant::now()));
        let named = |p: &ScriptsPage, ids: [u32; 2]| ids.map(|id| p.slots[(id - OPEN) as usize][0]);
        assert_eq!((named(&p, drawn), named(&p, now)), ([1, 2], [2, 1]));
        p.open = Some([2; 32]);
        v.scripts.retain(|l| l.asset[0] != 2);
        assert_eq!(shown(&mut p, &v)[0], "Scripts");
        assert_eq!(p.open, None);
    }
}
