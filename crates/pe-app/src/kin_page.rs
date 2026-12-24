//! What Kin shows of one person besides their voice (crate::people_page): whether they are online and what they have open,
//! the friendship, and the confidant mark (crate::friends; words: @gnosarium-ux). It reads one [`Person`] and gives back
//! what was asked for ([`Act`]); the menu does it off the frame's thread, since the friends list waits for the disk.

use pe_render::menu::Button;
use pe_render::page_list::Row;
use pe_seams::MemberKey;

use crate::address::Target;
use crate::friends::Person;
use crate::standing::OpenDomain;

/// The ids of one person's buttons here, from their first ([`rows`]' `base`).
pub const FRIEND: u32 = 0;
pub const HIDE: u32 = 1;
/// Held until it fills, as Take their world is.
pub const CONFIDE: u32 = 2;
/// Two for each open domain shown: Connect (+ 0) and Join (+ 1).
const GO: u32 = 3;
/// The most of their open domains shown: three is the most one machine is in at once.
const OPEN_SHOWN: usize = 3;
/// The messages with them (crate::talk_page).
pub const MESSAGES: u32 = GO + 2 * OPEN_SHOWN as u32;
/// How many ids that takes.
pub const IDS: u32 = MESSAGES + 1;

/// What the player asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Act {
    Add(MemberKey),
    Remove(MemberKey),
    /// Hide the line that says they added this player.
    HideAdded(MemberKey),
    Confide(MemberKey, bool),
    /// To one of the domains they have open: in the background, or at once in place of the present one.
    Connect(Target, MemberKey),
    Join(Target, MemberKey),
}

/// The rows about `p`; `asked` is the button that waits for its second press.
pub fn rows(p: &Person, base: u32, asked: Option<u32>) -> Vec<Row> {
    let row = |text: String, detail: String, buttons: Vec<Button>| Row { text, detail, buttons, ..Default::default() };
    let again =
        |id: u32, label: &str| Button::new(base + id, if asked == Some(base + id) { "Press again" } else { label });
    let mut out = vec![row(online(p).into(), also(p), Vec::new())];
    for (i, d) in open(p).iter().enumerate() {
        let at = GO + 2 * i as u32;
        let mut buttons = vec![Button::new(base + at, "Connect"), again(at + 1, "Join")];
        buttons.iter_mut().for_each(|b| b.enabled = d.not_joinable.is_none());
        out.push(row(d.label.clone(), players(d), buttons));
    }
    let (text, detail, label) = match (p.friend, p.added_me) {
        (true, true) => ("Your friend", "You added each other", "Remove friend"),
        (true, false) => ("Your friend", "They haven't added you", "Remove friend"),
        (false, true) => ("Added you", "They see you only once you add them back", "Add back"),
        (false, false) => {
            ("Not your friend", "A friend sees when you're online and what's open to friends", "Add friend")
        }
    };
    let mut buttons = vec![if p.friend { again(FRIEND, label) } else { Button::new(base + FRIEND, label) }];
    if p.says_added {
        buttons.push(Button::new(base + HIDE, "Hide"));
    }
    out.push(row(text.into(), detail.into(), buttons));
    if p.friend {
        let (text, detail, label) = if p.confidant {
            ("Your confidant", "An admin wherever you are one", "No longer a confidant")
        } else {
            ("Not a confidant", "Read below before you do this", "Make confidant")
        };
        out.push(row(text.into(), format!("{detail}. Hold until it fills"), vec![Button::new(base + CONFIDE, label)]));
    }
    out
}

/// What making `p` a confidant means, under the page of a friend who isn't one yet.
pub fn lines(p: &Person) -> Vec<String> {
    if !p.friend || p.confidant {
        return Vec::new();
    }
    // Each fits its line at full size.
    [
        "A confidant comes in as an admin wherever you are one,",
        "unless a domain's settings say otherwise.",
        "Later they can use your assistants too, and with them",
        "read files and run programs on your PC.",
        "It's no secret: in a domain together, their game can tell.",
    ]
    .map(String::from)
    .to_vec()
}

/// What a press of `id`, counted from their first, asks for: `Err` if it asks to be pressed again first, with what to say.
pub fn press(p: &Person, id: u32, asked: bool) -> Option<Result<Act, String>> {
    let n = &p.shown;
    Some(match id {
        FRIEND if !p.friend => Ok(Act::Add(p.key)),
        FRIEND if asked => Ok(Act::Remove(p.key)),
        FRIEND => Err(format!("Press again: {n} can't see you or visit your domains for friends any more")),
        HIDE if p.says_added => Ok(Act::HideAdded(p.key)),
        i if (GO..MESSAGES).contains(&i) => {
            let d = open(p).get(((i - GO) / 2) as usize).filter(|d| d.not_joinable.is_none())?;
            let to = Target::session(d.at, Some(d.tag));
            match ((i - GO) % 2, asked) {
                (0, _) => Ok(Act::Connect(to, p.key)),
                (_, true) => Ok(Act::Join(to, p.key)),
                _ => Err(format!("Press again to join {}: you leave this domain", d.label)),
            }
        }
        _ => return None,
    })
}

/// Whether `id`, counted as in [`press`], is a Join, which leaves the present domain.
pub fn is_join(id: u32) -> bool {
    (GO..IDS).contains(&id) && (id - GO) % 2 == 1
}

/// What a finished [`Act`] says, with how it went.
pub fn done(act: &Act, name: &str, how: Result<(), String>) -> String {
    let said = match act {
        Act::Add(_) => format!("{name} is your friend now"),
        Act::Remove(_) => format!("{name} isn't your friend any more"),
        Act::HideAdded(_) => format!("Hidden: {name} added you"),
        Act::Confide(_, true) => format!("{name} is your confidant now"),
        Act::Confide(_, false) => format!("{name} isn't your confidant any more"),
        Act::Connect(..) | Act::Join(..) => String::new(),
    };
    match how {
        Ok(()) => said,
        Err(why) => format!("Couldn't change it: {why}"),
    }
}

/// A person's entry on the left, if they aren't in this domain.
pub fn entry(p: &Person) -> String {
    match (&p.online, p.says_added) {
        (_, true) => format!("{} · added you", p.shown),
        (Some(_), _) => format!("{} · online", p.shown),
        _ => p.shown.clone(),
    }
}

fn open(p: &Person) -> &[OpenDomain] {
    let all = p.online.as_ref().map_or(&[][..], |o| &o.domains);
    &all[..all.len().min(OPEN_SHOWN)]
}

fn online(p: &Person) -> &'static str {
    match (&p.online, p.added_me) {
        (Some(_), _) => "Online",
        (None, true) => "Not online",
        // Their game tells only whom its player added.
        (None, false) => "Online or not: only they can let you see it",
    }
}

fn also(p: &Person) -> String {
    let nothing = p.online.as_ref().is_some_and(|o| o.domains.is_empty()).then(|| "Nothing open to you".to_string());
    let name = p.name.as_ref().filter(|n| p.own_name.is_some() && **n != p.shown).map(|n| format!("Goes by {n}"));
    nothing.into_iter().chain(name).collect::<Vec<_>>().join(" · ")
}

fn players(d: &OpenDomain) -> String {
    let n = if d.max_players > 0 {
        format!("{} of {} players", d.players, d.max_players)
    } else {
        format!("{} players", d.players)
    };
    d.not_joinable.as_ref().map_or(n.clone(), |why| format!("{n} · {why}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::standing::Online;

    fn person(friend: bool, added_me: bool) -> Person {
        Person {
            key: MemberKey([7; 32]),
            shown: "Sam".into(),
            name: Some("Sam".into()),
            own_name: None,
            friend,
            confidant: false,
            added_me,
            says_added: added_me && !friend,
            online: None,
        }
    }

    fn labels(p: &Person, asked: Option<u32>) -> Vec<String> {
        rows(p, 100, asked).into_iter().flat_map(|r| r.buttons).map(|b| b.label).collect()
    }

    /// Adding counts at once; taking a friend off the list asks first. Only a friend can be a confidant, and what that
    /// means stands under the page until they are one.
    #[test]
    fn adding_is_one_press_and_removing_two() {
        let k = MemberKey([7; 32]);
        let (new, back, friend) = (person(false, false), person(false, true), person(true, false));
        assert_eq!(labels(&new, None), ["Add friend"]);
        assert_eq!(labels(&back, None), ["Add back", "Hide"]);
        assert_eq!(labels(&friend, None), ["Remove friend", "Make confidant"]);
        assert_eq!(press(&new, FRIEND, false), Some(Ok(Act::Add(k))));
        assert_eq!(press(&back, HIDE, false), Some(Ok(Act::HideAdded(k))));
        assert_eq!(press(&new, HIDE, false), None);
        assert!(matches!(press(&friend, FRIEND, false), Some(Err(_))));
        assert_eq!(labels(&friend, Some(100 + FRIEND))[0], "Press again");
        assert_eq!(press(&friend, FRIEND, true), Some(Ok(Act::Remove(k))));
        assert!(lines(&new).is_empty() && lines(&friend).len() == 5);
        assert!(lines(&Person { confidant: true, ..friend }).is_empty());
    }

    /// The domains somebody has open can be entered from their page: in the background at once, in place of this one after a
    /// second press, and not at all while they can't be joined.
    #[test]
    fn an_open_domain_is_two_buttons_away() {
        let domain = |label: &str, not_joinable: Option<&str>| OpenDomain {
            label: label.into(),
            players: 2,
            max_players: 8,
            not_joinable: not_joinable.map(Into::into),
            browsable: false,
            line: None,
            domain: None,
            at: "192.0.2.7:24642".parse().unwrap(),
            tag: [1, 2, 3, 4],
        };
        let domains = vec![domain("Water Court", None), domain("Full House", Some("it's full"))];
        let p = Person { online: Some(Online { domains }), ..person(true, true) };
        let r = rows(&p, 100, None);
        assert_eq!((r[1].text.as_str(), r[1].detail.as_str()), ("Water Court", "2 of 8 players"));
        assert!(r[1].buttons.iter().all(|b| b.enabled) && r[2].buttons.iter().all(|b| !b.enabled));
        let to = Target::session("192.0.2.7:24642".parse().unwrap(), Some([1, 2, 3, 4]));
        assert_eq!(press(&p, GO, false), Some(Ok(Act::Connect(to.clone(), p.key))));
        assert!(matches!(press(&p, GO + 1, false), Some(Err(_))));
        assert_eq!(press(&p, GO + 1, true), Some(Ok(Act::Join(to, p.key))));
        assert_eq!(press(&p, GO + 2, false), None, "it's full");
        assert_eq!(entry(&p), "Sam · online");
        assert_eq!(entry(&person(false, true)), "Sam · added you");
    }
}
