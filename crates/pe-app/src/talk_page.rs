//! The page of the messages with one person, in Kin (crate::messages; words and layout: @gnosarium-ux): the newest
//! [`ROOMY_ROWS`] at the bottom, over the field they are written in. It opens from that person's page and closes with it.

use pe_render::menu::{Button, Typed};
use pe_render::page_list::{Field, ListSpec, ROOMY_ROWS, Row, Section};
use pe_seams::MemberKey;

use crate::friends::Person;
use crate::messages::{MOST_CHARS, Mail, Message, Shown};
use crate::textfield::TextField;

/// The ids of its buttons, from the first (crate::people_page).
const BACK: u32 = 0;
const OLDER: u32 = 1;
const NEWER: u32 = 2;
const TAKE_BACK: u32 = 3;
const DELETE: u32 = 4;
const FIELD: u32 = 5;
const SEND: u32 = 6;
pub const IDS: u32 = 7;

/// The most of what is being written that its box shows, around the caret: more would be too small to read.
const IN_BOX: usize = 34;
/// From here on the field says how many characters are left.
const LEFT: usize = 20;

#[derive(Default)]
pub struct TalkPage {
    who: Option<MemberKey>,
    draft: TextField,
    focused: bool,
    /// How many messages newer than those shown there are, and how many there were in all.
    back: usize,
    seen: usize,
    /// The message Take back is about, as drawn.
    held: Option<u64>,
    /// Delete waits for its second press until then (unix s).
    asked: Option<u64>,
    message: Option<String>,
}

impl TalkPage {
    pub fn who(&self) -> Option<MemberKey> {
        self.who
    }

    pub fn open(&mut self, who: MemberKey) {
        *self = TalkPage { who: Some(who), draft: TextField::new(MOST_CHARS), ..Default::default() };
    }

    pub fn close(&mut self) {
        *self = Default::default();
    }

    /// Whether the field has the keyboard.
    pub fn focused(&self) -> bool {
        self.focused
    }

    pub fn unfocus(&mut self) {
        self.focused = false;
    }

    /// What is being written, for the in-game keyboard's own line.
    pub fn shown(&self) -> pe_render::keyboard::Shown {
        pe_render::keyboard::Shown { name: "Message".into(), text: self.draft.text().into(), caret: self.draft.caret() }
    }

    /// The page with `p`; `base`: its first id, `find_me`: whether this player lets others find them.
    pub fn spec(&mut self, p: &Person, shown: &Shown, base: u32, find_me: bool, now_unix: u64) -> ListSpec {
        let len = shown.list.len();
        // Someone reading older messages keeps them when a new one comes.
        if self.back > 0 {
            self.back += len.saturating_sub(self.seen);
        }
        (self.seen, self.back) = (len, self.back.min(len.saturating_sub(ROOMY_ROWS)));
        let end = len - self.back;
        let start = end.saturating_sub(ROOMY_ROWS);
        let name = &p.shown;
        let rows = shown.list[start..end].iter().map(|m| row(m, p, now_unix)).collect();
        self.held = shown.list.iter().rfind(|m| m.held()).map(Message::number);

        let mut buttons = vec![Button::new(base + BACK, "Back")];
        if len > ROOMY_ROWS {
            buttons.push(Button { id: base + OLDER, label: "Older".into(), enabled: start > 0 });
            buttons.push(Button { id: base + NEWER, label: "Newer".into(), enabled: end < len });
        }
        if self.held.is_some() {
            buttons.push(Button::new(base + TAKE_BACK, "Take back"));
        }
        if len > 0 {
            let again = self.asked.is_some_and(|t| now_unix <= t);
            buttons.push(Button::new(base + DELETE, if again { "Press again" } else { "Delete" }));
        }
        let text = if len > ROOMY_ROWS { format!("{}-{end} of {len}", start + 1) } else { String::new() };
        let nav = Section { rows: vec![Row { text, buttons, ..Default::default() }], ..Default::default() };

        let writes = p.added_me && shown.trouble.is_none();
        self.focused &= writes;
        let left = MOST_CHARS - self.draft.text().chars().count();
        let (text, caret) = in_box(self.draft.text(), self.draft.caret());
        let field = writes.then(|| Field {
            label: if left <= LEFT { format!("Write to {name} · {left} left") } else { format!("Write to {name}") },
            text: if self.focused { text } else { self.draft.text().chars().take(IN_BOX).collect() },
            placeholder: "Press here to write".into(),
            buttons: vec![Button {
                id: base + SEND,
                label: "Send".into(),
                enabled: !self.draft.text().trim().is_empty(),
            }],
            id: Some(base + FIELD),
            focused: self.focused,
            caret,
        });
        let line = match &shown.trouble {
            _ if self.message.is_some() => self.message.clone(),
            Some(why) => Some(format!("The messages {why}")),
            None if !p.added_me => Some(format!("You can write once {name} has added you.")),
            None if !p.friend => Some(format!("{name} can't answer until you add them.")),
            None if !find_me => Some("Nothing goes out while others can't find you.".into()),
            None => None,
        };
        ListSpec {
            title: name.clone(),
            sections: vec![nav, Section { rows, empty: "No messages yet".into(), ..Default::default() }],
            field,
            lines: line.into_iter().collect(),
            roomy: true,
            ..Default::default()
        }
    }

    /// A press of `id`, counted from the page's first.
    pub fn press(&mut self, id: u32, mail: &Mail, now_unix: u64) {
        let Some(who) = self.who else { return };
        let asked = self.asked.take().is_some_and(|t| now_unix <= t);
        self.message = None;
        // The field keeps the keyboard while messages are sent and looked at.
        self.focused &= matches!(id, FIELD | SEND | OLDER | NEWER);
        match id {
            BACK => self.close(),
            OLDER => self.back = (self.back + ROOMY_ROWS).min(self.seen.saturating_sub(ROOMY_ROWS)),
            NEWER => self.back = self.back.saturating_sub(ROOMY_ROWS),
            TAKE_BACK => {
                let gone = self.held.take().is_some_and(|n| mail.take_back(who, n));
                self.message = Some(if gone { "Taken back" } else { "Too late: it went out just now" }.into());
            }
            DELETE if asked => {
                mail.delete(who);
                (self.back, self.message) = (0, Some("Deleted on this PC".into()));
            }
            DELETE => {
                self.asked = Some(now_unix + 10);
                let waiting = mail.shown(&who).list.iter().filter(|m| m.waiting).count();
                let too = match waiting {
                    0 => String::new(),
                    1 => ". One that still waits won't be sent any more".into(),
                    n => format!(". {n} that still wait won't be sent any more"),
                };
                self.message = Some(format!("Press again: these messages go from this PC only{too}"));
            }
            FIELD => self.focused = true,
            SEND => self.send(who, mail, now_unix),
            _ => {}
        }
    }

    fn send(&mut self, who: MemberKey, mail: &Mail, now_unix: u64) {
        match mail.send(who, self.draft.text(), now_unix) {
            Ok(()) => {
                self.draft.set("");
                self.back = 0;
            }
            Err(why) => self.message = Some(format!("Not sent: {why}")),
        }
    }

    /// Keys typed while the field has the keyboard; `pasted`: what the clipboard holds, for Paste.
    pub fn type_keys(&mut self, keys: &[Typed], mail: &Mail, pasted: impl Fn() -> Option<String>, now_unix: u64) {
        for k in keys {
            if !self.focused {
                return;
            }
            match k {
                Typed::Enter if self.draft.text().trim().is_empty() => {}
                Typed::Enter => self.press(SEND, mail, now_unix),
                Typed::Escape => self.focused = false,
                Typed::Paste => {
                    for c in
                        crate::player_name::tidy(&pasted().unwrap_or_default(), MOST_CHARS).unwrap_or_default().chars()
                    {
                        self.draft.key(&Typed::Char(c));
                    }
                }
                edit => {
                    self.draft.key(edit);
                }
            }
        }
    }
}

/// What a person's page says of the messages: the newest one's age and beginning, or that there are none.
pub fn teaser(shown: &Shown, now_unix: u64) -> String {
    const BEGINNING: usize = 24;
    if shown.trouble.is_some() {
        return "They couldn't be read or saved".into();
    }
    let Some(m) = shown.list.last() else { return "None yet".into() };
    let mut text: String = m.text.chars().take(BEGINNING).collect();
    if m.text.chars().count() > BEGINNING {
        text.push('…');
    }
    let who = if m.mine { "You: " } else { "" };
    format!("{who}{text} · {}", crate::sessions_page::ago(now_unix, m.at_unix))
}

fn row(m: &Message, p: &Person, now_unix: u64) -> Row {
    let who = if m.mine { "You" } else { &p.shown };
    let mut text = format!("{who} · {}", crate::sessions_page::ago(now_unix, m.at_unix));
    if m.waiting {
        text += if p.added_me { " · waiting" } else { " · not sent" };
    }
    Row { text, detail: m.text.clone(), ..Default::default() }
}

/// The part of `text` its box shows around the caret, and the caret in it.
fn in_box(text: &str, caret: usize) -> (String, usize) {
    let long = text.chars().count();
    let start = (caret + IN_BOX / 4).min(long).saturating_sub(IN_BOX);
    (text.chars().skip(start).take(IN_BOX).collect(), caret - start)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 10_000;

    fn sam(friend: bool, added_me: bool) -> Person {
        Person {
            key: MemberKey([7; 32]),
            shown: "Sam".into(),
            name: Some("Sam".into()),
            own_name: None,
            friend,
            confidant: false,
            added_me,
            says_added: false,
            online: None,
        }
    }

    fn list(n: u64) -> Shown {
        Shown {
            list: (1..=n).map(|i| Message::test(false, i, NOW - 60, &format!("m{i}"), false)).collect(),
            trouble: None,
        }
    }

    fn details(s: &ListSpec) -> Vec<&str> {
        s.sections[1].rows.iter().map(|r| r.detail.as_str()).collect()
    }

    fn typed(s: &str) -> Vec<Typed> {
        s.chars().map(Typed::Char).collect()
    }

    /// It opens at the newest, turns to the older ones, and stays there while new ones come.
    #[test]
    fn it_opens_at_the_newest_and_keeps_its_place() {
        let (mut t, mail) = (TalkPage::default(), Mail::default());
        t.open(sam(true, true).key);
        let spec = |t: &mut TalkPage, n| t.spec(&sam(true, true), &list(n), 100, true, NOW);
        assert_eq!(details(&spec(&mut t, 0)), [""; 0]);
        assert_eq!(details(&spec(&mut t, 8)), ["m6", "m7", "m8"]);
        assert_eq!(details(&spec(&mut t, 9)), ["m7", "m8", "m9"], "a new one shows at once");
        t.press(OLDER, &mail, NOW);
        assert_eq!(details(&spec(&mut t, 9)), ["m4", "m5", "m6"]);
        let s = spec(&mut t, 11);
        assert_eq!((details(&s), s.sections[0].rows[0].text.as_str()), (vec!["m4", "m5", "m6"], "4-6 of 11"));
        t.press(OLDER, &mail, NOW);
        t.press(OLDER, &mail, NOW);
        let s = spec(&mut t, 11);
        assert_eq!(details(&s), ["m1", "m2", "m3"]);
        assert!(!s.sections[0].rows[0].buttons[1].enabled && s.sections[0].rows[0].buttons[2].enabled);
    }

    /// Only somebody who added this player can be written to, and the page says why not, or that they can't answer.
    #[test]
    fn it_says_who_can_write() {
        let mut t = TalkPage::default();
        t.open(sam(true, true).key);
        let mut page = |p: &Person| {
            let s = t.spec(p, &list(1), 100, true, NOW);
            (s.field.is_some(), s.lines.concat())
        };
        assert_eq!(page(&sam(true, true)), (true, String::new()));
        assert_eq!(page(&sam(false, true)), (true, "Sam can't answer until you add them.".into()));
        assert_eq!(page(&sam(true, false)), (false, "You can write once Sam has added you.".into()));
        let waits = Shown { list: vec![Message::test(true, 1, NOW, "hi", true)], trouble: None };
        let mut says = |p: &Person| t.spec(p, &waits, 100, true, NOW).sections[1].rows[0].text.clone();
        assert_eq!(says(&sam(true, true)), "You · just now · waiting");
        assert_eq!(says(&sam(true, false)), "You · just now · not sent");
    }

    /// Enter sends and leaves the field ready for the next one; an empty field sends nothing. What was sent can be taken back
    /// while it waits, and deleting asks first.
    #[test]
    fn writing_taking_back_and_deleting() {
        let dir = std::env::temp_dir().join(format!("pe-talk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (mut t, mail, p) = (TalkPage::default(), Mail::default(), sam(true, true));
        mail.load(&dir);
        t.open(p.key);
        let none = || None;
        t.type_keys(&typed("lost"), &mail, none, NOW);
        t.press(FIELD, &mail, NOW);
        t.type_keys(&[typed("hello there"), vec![Typed::Enter, Typed::Enter]].concat(), &mail, none, NOW);
        t.type_keys(&[Typed::Paste], &mail, || Some("see\n you".into()), NOW);
        assert!(t.focused());
        t.press(SEND, &mail, NOW);
        let texts = || mail.shown(&p.key).list.into_iter().map(|m| m.text).collect::<Vec<_>>();
        assert_eq!(texts(), ["hello there", "see you"]);
        assert_eq!(teaser(&mail.shown(&p.key), NOW + 120), "You: see you · 2 min ago");
        let spec = t.spec(&p, &mail.shown(&p.key), 100, true, NOW);
        assert!(spec.sections[0].rows[0].buttons.iter().any(|b| b.id == 100 + TAKE_BACK));
        t.press(TAKE_BACK, &mail, NOW);
        assert_eq!(texts(), ["hello there"]);
        t.press(DELETE, &mail, NOW);
        assert_eq!(texts().len(), 1, "asks first");
        assert!(t.message.as_ref().is_some_and(|m| m.ends_with("One that still waits won't be sent any more")));
        t.press(DELETE, &mail, NOW + 11);
        assert_eq!(texts().len(), 1, "too late, asks again");
        t.press(DELETE, &mail, NOW + 12);
        assert!(texts().is_empty());
        t.press(BACK, &mail, NOW);
        assert!(t.who().is_none() && !t.focused());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A long draft shows around its caret, and how much still fits.
    #[test]
    fn a_long_draft_shows_around_the_caret() {
        let text: String = (0..100).map(|i| char::from(b'a' + (i % 26) as u8)).collect();
        assert_eq!(in_box(&text[..10], 4), (text[..10].into(), 4));
        for caret in 0..=100 {
            let (shown, at) = in_box(&text, caret);
            assert_eq!(shown.chars().count(), IN_BOX);
            assert!(at <= IN_BOX && text[caret - at..].starts_with(&shown));
        }
        let (mut t, mail, p) = (TalkPage::default(), Mail::default(), sam(true, true));
        t.open(p.key);
        t.press(FIELD, &mail, NOW);
        t.type_keys(&typed(&"x".repeat(MOST_CHARS + 5)), &mail, || None, NOW);
        let f = t.spec(&p, &list(0), 100, true, NOW).field.unwrap();
        assert_eq!((f.label.as_str(), f.focused), ("Write to Sam · 0 left", true));
    }
}
