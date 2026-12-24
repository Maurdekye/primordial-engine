//! What a player reads about their own role in the domain they are in (guest rights, piece 7; words: @gnosarium-ux): once on
//! coming in, unless they are an admin, and again when it changes. The session manager looks every pass, from the agreed
//! table ([`crate::gov_desk`]); nothing is kept but what was seen last.

use std::time::{Duration, Instant};

use pe_render::notices::StatusLine;
use pe_seams::MemberKey;
use pe_seams::table::{ADMIN_ROLE, GovTable, Held};

use crate::roles_page::{RIGHTS, rights, role_of};

/// The line's name among the status line's warnings, which a headset shows too.
const NAME: &str = "role";
const IN: Duration = Duration::from_secs(12);
const ASKS: &str = "asks";
const CHANGED: Duration = Duration::from_secs(8);

/// The role seen last, and how long its line stays (module doc).
#[derive(Default)]
pub struct RoleNews {
    /// The session, by its ordinal, and what the player held there with what it allowed.
    seen: Option<(u32, Held, u32)>,
    until: Option<Instant>,
    /// What guests asked when last seen, and how long the newest one's line stays.
    asks: Vec<(MemberKey, u32)>,
    asks_until: Option<Instant>,
}

impl RoleNews {
    /// Looks at `me`'s role in the present domain, called `label`, and says what is new at `at`. `None` where no session has a
    /// table, or none yet.
    pub fn look(&mut self, status: &StatusLine, now: Option<(u32, &str, &GovTable, MemberKey)>, at: Instant) {
        // Another domain, or none: the line was about the one before.
        if self.seen.is_some_and(|s| now.is_none_or(|(n, ..)| s.0 != n)) {
            (self.seen, self.until) = (None, None);
            status.set_warning(NAME, None);
        }
        let held = now.and_then(|(n, label, t, me)| Some((n, label, t, me, t.members().get(&me)?.held)));
        if let Some((ordinal, label, t, me, held)) = held {
            let may = rights(t, held);
            let before = self.seen.replace((ordinal, held, may));
            let line = match before {
                None if held.role == ADMIN_ROLE => None,
                None => Some((welcome(label, t, me), IN)),
                Some((_, was, could)) => changed(t, me, (was, could), (held, may)).map(|l| (l, CHANGED)),
            };
            if let Some((line, long)) = line {
                status.set_warning(NAME, Some(&line));
                self.until = Some(at + long);
            }
        }
        if self.until.is_some_and(|t| at >= t) {
            self.until = None;
            status.set_warning(NAME, None);
        }
    }

    /// Tells an admin what a guest asks of them (crate::asking), once for each request.
    pub fn look_asks(&mut self, status: &StatusLine, asks: Vec<(MemberKey, u32)>, at: Instant) {
        if let Some((who, right)) = asks.iter().rfind(|a| !self.asks.contains(a)) {
            let line = format!("{} {}. Answer in Kin.", name(*who), crate::roles_page::asks_to(*right));
            status.set_warning(ASKS, Some(&line));
            self.asks_until = Some(at + IN);
        }
        if self.asks_until.is_some_and(|t| at >= t || asks.is_empty()) {
            self.asks_until = None;
            status.set_warning(ASKS, None);
        }
        self.asks = asks;
    }
}

/// "You're a guest in Water Court. Ana and Lee are admins."
fn welcome(label: &str, t: &GovTable, me: MemberKey) -> String {
    let role = role_of(t, &me).unwrap_or_default();
    let admins: Vec<String> = t.members().keys().filter(|k| t.is_admin(k)).map(|k| name(*k)).collect();
    let who = match admins.as_slice() {
        [] => return format!("Your role in {label}: {role}."),
        [one] => format!("{one} is an admin"),
        [first @ .., last] => format!("{} and {last} are admins", first.join(", ")),
    };
    format!("Your role in {label}: {role}. {who}.")
}

/// What is new since `before`: another role, else the rights that came and went.
fn changed(t: &GovTable, me: MemberKey, before: (Held, u32), now: (Held, u32)) -> Option<String> {
    if before.0.role != now.0.role {
        return Some(format!("Your role here is now: {}.", role_of(t, &me)?));
    }
    let of = |bits: u32| {
        let l: Vec<String> = RIGHTS.iter().filter(|(b, _)| bits & b != 0).map(|(_, w)| w.to_lowercase()).collect();
        (!l.is_empty()).then(|| l.join(", "))
    };
    let (came, went) = (of(now.1 & !before.1), of(before.1 & !now.1));
    let parts = [came.map(|c| format!("You may now {c}.")), went.map(|w| format!("You may no longer {w}."))];
    let line = parts.into_iter().flatten().collect::<Vec<_>>().join(" ");
    (!line.is_empty()).then(|| line.replace("their friends", "your friends"))
}

fn name(k: MemberKey) -> String {
    crate::player_name::dress(&crate::people_page::name(&k))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::{ADMIN_RIGHTS, Frame, GUEST_RIGHTS, ROLE_ADMIT};

    #[test]
    fn an_admin_reads_each_request_once() {
        let sam = MemberKey([0x63; 32]);
        let (status, mut news, t0) = (StatusLine::default(), RoleNews::default(), Instant::now());
        let mut says = |asks: &[(MemberKey, u32)], s: u64| {
            news.look_asks(&status, asks.to_vec(), t0 + Duration::from_secs(s));
            status.warnings().first().map(|w| w.to_string())
        };
        let line = says(&[(sam, ROLE_ADMIT)], 0).expect("a request");
        assert!(line.ends_with(" asks to let their friends in. Answer in Kin."), "{line}");
        assert!(says(&[(sam, ROLE_ADMIT)], 11).is_some());
        assert_eq!(says(&[(sam, ROLE_ADMIT)], 12), None, "it still stands in Kin");
        assert_eq!(says(&[(sam, ROLE_ADMIT)], 13), None, "once");
        assert!(says(&[(sam, pe_world::perm::OTHERS)], 14).is_some(), "another");
        assert_eq!(says(&[], 15), None, "answered");
    }

    /// A guest reads their role once on coming in, then only what changes, each for its time; an admin reads nothing. Red
    /// with the line said at every look.
    #[test]
    fn a_player_reads_their_role_once_and_what_changes() {
        let (ana, me) = (MemberKey([0x61; 32]), MemberKey([0x62; 32]));
        let table = |mine| GovTable::of_rights(Frame(0), [(ana, ADMIN_RIGHTS), (me, mine)]);
        let (status, mut news, t0) = (StatusLine::default(), RoleNews::default(), Instant::now());
        let mut says = |now: Option<(u32, &GovTable)>, s: u64| {
            let now = now.map(|(n, t)| (n, "Water Court", t, me));
            news.look(&status, now, t0 + Duration::from_secs(s));
            status.warnings().first().map(|w| w.to_string())
        };
        let guest = table(GUEST_RIGHTS);
        let line = says(Some((1, &guest)), 0).expect("on coming in");
        assert!(line.starts_with("Your role in Water Court: Guest. ") && line.ends_with(" is an admin."), "{line}");
        assert!(says(Some((1, &guest)), 11).is_some());
        assert_eq!(says(Some((1, &guest)), 12), None);
        assert_eq!(says(Some((1, &guest)), 13), None, "once");
        let more = table(GUEST_RIGHTS | ROLE_ADMIT);
        assert_eq!(says(Some((1, &more)), 20).as_deref(), Some("You may now let your friends in."));
        assert_eq!(says(Some((1, &guest)), 21).as_deref(), Some("You may no longer let your friends in."));
        let admin = table(ADMIN_RIGHTS);
        assert_eq!(says(Some((1, &admin)), 22).as_deref(), Some("Your role here is now: Admin."));
        assert_eq!(says(None, 23), None, "gone with the domain");
        assert_eq!(says(Some((2, &admin)), 24), None, "an admin has nothing to read");
        assert!(says(Some((3, &guest)), 30).is_some());
        assert_eq!(says(Some((4, &admin)), 31), None, "straight on into another: that line was about the last one");
    }
}
