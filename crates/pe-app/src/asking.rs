//! A guest asks the admins for a right, and an admin allows it or says no (guest rights, piece 7; design: @gnosarium-ux's
//! guest-design). A request is a message between the games, no entry: it changes nothing in the world, and what an admin
//! allows is a change of roles like any other ([`crate::gov_desk`]).
//!
//! - **One at a time for each player:** a newer request takes the place of theirs before it.
//! - **An answer names the right the admin read:** if they ask for another by then, nothing is given.
//! - **After a minute without an answer** the player may ask again: the admins may have left, or another may have come.
//! - **A No lasts until the domain closes.** Every game hears an admin's No and drops what that player asks from then on, so
//!   nobody is asked again by a game changed to do so.
//! - **Whom it is from** is the link's: a game takes a request for the player it came from alone, and a No from an admin.
//! - **Part of the session's desk,** so it goes with the session.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use pe_seams::{GovTable, MemberKey};
use pe_world::perm;

use crate::roles_page::RIGHTS;

/// Before each of these messages on the Protocol lane.
const TAG: &[u8] = b"pe.ask/";
const ASK: u8 = 1;
const NO: u8 = 2;

/// How long a request stands unanswered before its player may send it again.
const PATIENCE: Duration = Duration::from_secs(60);

/// This player's own request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mine {
    #[default]
    None,
    /// The admins here were asked for this right.
    Asked(u32),
    /// An admin said no.
    Refused,
}

#[derive(Default)]
struct Inner {
    mine: Mine,
    /// When this player asked last.
    since: Option<Instant>,
    asks: BTreeMap<MemberKey, u32>,
    refused: BTreeSet<MemberKey>,
    /// To every other member, at the simulation's next frame.
    out: Vec<Vec<u8>>,
}

#[derive(Default)]
pub struct Asking(Mutex<Inner>);

fn has(t: &GovTable, k: &MemberKey, right: u32) -> bool {
    t.rights(k).is_some_and(|r| r & (perm::ADMIN | right) != 0)
}

impl Asking {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Asks the admins for `right`, unless one said no.
    pub fn ask(&self, right: u32) {
        let mut a = self.lock();
        if a.mine != Mine::Refused {
            (a.mine, a.since) = (Mine::Asked(right), Some(Instant::now()));
            a.out.push([TAG, &[ASK], &right.to_le_bytes()].concat());
        }
    }

    /// An admin's No to what `who` asks.
    pub fn refuse(&self, who: MemberKey) {
        let mut a = self.lock();
        a.no(who);
        a.out.push([TAG, &[NO], &who.0].concat());
    }

    /// How this player's request stands, by the table as it is now.
    pub fn mine(&self, t: &GovTable, me: &MemberKey) -> Mine {
        self.mine_at(t, me, Instant::now())
    }

    fn mine_at(&self, t: &GovTable, me: &MemberKey, now: Instant) -> Mine {
        let a = self.lock();
        let over = a.since.is_none_or(|s| now.saturating_duration_since(s) >= PATIENCE);
        match a.mine {
            Mine::Asked(right) if over || has(t, me, right) => Mine::None,
            m => m,
        }
    }

    /// Whether `who` still asks for `right`, as an admin read it.
    pub fn still(&self, t: &GovTable, who: MemberKey, right: u32) -> bool {
        self.asks(t).contains(&(who, right))
    }

    /// Who asks for what: only players who are here and still lack it.
    pub fn asks(&self, t: &GovTable) -> Vec<(MemberKey, u32)> {
        let a = self.lock();
        a.asks.iter().filter(|(k, r)| t.contains(k) && !has(t, k, **r)).map(|(k, r)| (*k, *r)).collect()
    }

    /// Whether `bytes` are one of these messages, which [`Asking::heard`] then takes.
    pub fn is_one(bytes: &[u8]) -> bool {
        bytes.starts_with(TAG)
    }

    /// Takes a message from the member `from`, for `me`.
    pub(crate) fn heard(&self, t: &GovTable, me: Option<MemberKey>, from: MemberKey, bytes: &[u8]) {
        let mut a = self.lock();
        match bytes.strip_prefix(TAG).and_then(|b| b.split_first()) {
            Some((&ASK, right)) => {
                let Ok(right) = <[u8; 4]>::try_from(right).map(u32::from_le_bytes) else { return };
                let known = RIGHTS.iter().any(|(b, _)| *b == right);
                if known && t.contains(&from) && !has(t, &from, right) && !a.refused.contains(&from) {
                    a.asks.insert(from, right);
                }
            }
            Some((&NO, who)) => {
                let Ok(who) = <[u8; 32]>::try_from(who).map(MemberKey) else { return };
                if t.is_admin(&from) && t.contains(&who) {
                    a.no(who);
                    if me == Some(who) {
                        a.mine = Mine::Refused;
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn take_out(&self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.lock().out)
    }
}

impl Inner {
    fn no(&mut self, who: MemberKey) {
        self.asks.remove(&who);
        self.refused.insert(who);
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::{ADMIN_RIGHTS, Frame, GUEST_RIGHTS};

    use super::*;

    const ANA: MemberKey = MemberKey([1; 32]);
    const LEE: MemberKey = MemberKey([2; 32]);
    const SAM: MemberKey = MemberKey([3; 32]);
    const KIM: MemberKey = MemberKey([4; 32]);

    /// Ana and Lee are admins, Sam and Kim guests.
    fn table(sam: u32) -> GovTable {
        GovTable::of_rights(Frame(0), [(ANA, ADMIN_RIGHTS), (LEE, ADMIN_RIGHTS), (SAM, sam), (KIM, GUEST_RIGHTS)])
    }

    /// What `from` sent reaches the others.
    fn send(t: &GovTable, from: (MemberKey, &Asking), to: &[(MemberKey, &Asking)]) {
        for bytes in from.1.take_out() {
            assert!(Asking::is_one(&bytes));
            to.iter().for_each(|(k, a)| a.heard(t, Some(*k), from.0, &bytes));
        }
    }

    #[test]
    fn both_admins_read_a_request_until_it_is_allowed() {
        let (t, [ana, lee, sam]) = (table(GUEST_RIGHTS), std::array::from_fn(|_| Asking::default()));
        sam.ask(perm::ADMIT);
        sam.ask(perm::OTHERS);
        send(&t, (SAM, &sam), &[(ANA, &ana), (LEE, &lee)]);
        assert_eq!((ana.asks(&t), lee.asks(&t)), (vec![(SAM, perm::OTHERS)], vec![(SAM, perm::OTHERS)]));
        assert_eq!(sam.mine(&t, &SAM), Mine::Asked(perm::OTHERS));
        let allowed = table(GUEST_RIGHTS | perm::OTHERS);
        assert_eq!((ana.asks(&allowed), sam.mine(&allowed, &SAM)), (vec![], Mine::None));
        let gone = GovTable::of_rights(Frame(0), [(ANA, ADMIN_RIGHTS)]);
        assert_eq!(ana.asks(&gone), vec![], "they left");
    }

    /// Red where an answer goes to whatever they ask for by then.
    #[test]
    fn an_answer_is_for_the_right_the_admin_read() {
        let (t, [ana, sam]) = (table(GUEST_RIGHTS), std::array::from_fn(|_| Asking::default()));
        sam.ask(perm::ADMIT);
        send(&t, (SAM, &sam), &[(ANA, &ana)]);
        let read = ana.asks(&t)[0];
        assert!(ana.still(&t, read.0, read.1));
        sam.ask(perm::OTHERS);
        send(&t, (SAM, &sam), &[(ANA, &ana)]);
        assert!(!ana.still(&t, read.0, read.1) && ana.still(&t, SAM, perm::OTHERS));
    }

    /// Nobody may have been there to read it.
    #[test]
    fn a_request_without_an_answer_may_be_sent_again() {
        let (t, sam) = (table(GUEST_RIGHTS), Asking::default());
        sam.ask(perm::ADMIT);
        let asked = sam.lock().since.unwrap();
        assert_eq!(sam.mine_at(&t, &SAM, asked + PATIENCE - Duration::from_secs(1)), Mine::Asked(perm::ADMIT));
        assert_eq!(sam.mine_at(&t, &SAM, asked + PATIENCE), Mine::None);
        sam.lock().mine = Mine::Refused;
        assert_eq!(sam.mine_at(&t, &SAM, asked + PATIENCE), Mine::Refused, "a No stays");
    }

    /// Red where only the game that said no remembers it.
    #[test]
    fn a_no_counts_in_every_game_until_the_domain_closes() {
        let (t, [ana, lee, sam]) = (table(GUEST_RIGHTS), std::array::from_fn(|_| Asking::default()));
        sam.ask(perm::OTHERS);
        send(&t, (SAM, &sam), &[(ANA, &ana), (LEE, &lee)]);
        ana.refuse(SAM);
        send(&t, (ANA, &ana), &[(LEE, &lee), (SAM, &sam)]);
        assert_eq!((ana.asks(&t), lee.asks(&t), sam.mine(&t, &SAM)), (vec![], vec![], Mine::Refused));
        sam.ask(perm::ADMIT);
        assert!(sam.take_out().is_empty());
        // A game changed to ask all the same.
        let changed = Asking::default();
        changed.ask(perm::ADMIT);
        send(&t, (SAM, &changed), &[(ANA, &ana), (LEE, &lee)]);
        assert_eq!((ana.asks(&t), lee.asks(&t)), (vec![], vec![]));
    }

    #[test]
    fn nobody_answers_for_an_admin_or_asks_for_somebody_else() {
        let (t, [ana, sam, kim]) = (table(GUEST_RIGHTS), std::array::from_fn(|_| Asking::default()));
        sam.ask(perm::OTHERS);
        send(&t, (SAM, &sam), &[(ANA, &ana)]);
        kim.refuse(SAM);
        send(&t, (KIM, &kim), &[(ANA, &ana), (SAM, &sam)]);
        assert_eq!((ana.asks(&t).len(), sam.mine(&t, &SAM)), (1, Mine::Asked(perm::OTHERS)));
        for right in [perm::ADMIN, perm::EDIT, 0, perm::OTHERS | perm::ADMIT] {
            ana.heard(&t, Some(ANA), KIM, &[TAG, &[ASK], &right.to_le_bytes()].concat());
        }
        ana.heard(&t, Some(ANA), KIM, &[TAG, &[ASK, 1]].concat());
        ana.heard(&t, Some(ANA), MemberKey([9; 32]), &[TAG, &[ASK], &perm::OTHERS.to_le_bytes()].concat());
        assert_eq!(ana.asks(&t).len(), 1, "no such right, one they have, two at once, half a message, a stranger");
    }
}
