//! Between the menu and the simulation for the agreed table of roles (guest rights; pe-seams table.rs): the menu reads the
//! table and presses changes, the simulation thread signs them as this player's own entries and says what became of each.
//!
//! - **One desk for each session** ([`crate::api::Ports::gov`]); [`desk`] is the present one's, as `address::access` is.
//! - **A change is judged as every member judges it,** at its place, by this machine's own fold. The answer is what this
//!   machine knows then: an entry that arrives late from somebody else can still change it. So a page shows the table, never
//!   an answer it remembers.
//! - **The table is read by the simulation only while somebody reads it here,** so a closed menu costs nothing.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use pe_seams::{GovTable, SetMatrix, SetStanding, Verdict, Why};

/// How many changes may wait, and how many answers are kept for whoever pressed.
const KEPT: usize = 32;

/// A change an admin presses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Standing(SetStanding),
    Rules(SetMatrix),
}

impl Change {
    pub(crate) fn encode(&self) -> Vec<u8> {
        match self {
            Change::Standing(s) => s.encode().to_vec(),
            Change::Rules(m) => m.encode().to_vec(),
        }
    }
}

/// What became of a change (module doc).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// It counts. [`Verdict::ClosesNotKept`]: the player is out, but the list is full, so they can be let in again.
    Took(Verdict),
    /// It has no effect.
    Nothing(Why),
    /// This machine didn't sign it: it is joining or leaving, or too many wait. Pressing it again later can do.
    NotWritten,
}

#[derive(Default)]
struct Inner {
    table: Option<Arc<GovTable>>,
    /// Somebody read the table since the simulation last showed it.
    read: bool,
    asked: VecDeque<(u64, Change)>,
    answers: VecDeque<(u64, Answer)>,
    last: u64,
}

#[derive(Default)]
pub struct GovDesk(Mutex<Inner>, crate::asking::Asking);

impl GovDesk {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What guests ask of the admins here.
    pub fn asking(&self) -> &crate::asking::Asking {
        &self.1
    }

    /// Asks for `change`, and returns at once with its number for [`GovDesk::answer`].
    pub fn press(&self, change: Change) -> u64 {
        let mut d = self.lock();
        d.last += 1;
        let n = d.last;
        if d.asked.len() < KEPT {
            d.asked.push_back((n, change));
        } else {
            d.answered(n, Answer::NotWritten);
        }
        n
    }

    /// What became of the change numbered `n`: `None` while it is under way, and once it was read.
    pub fn answer(&self, n: u64) -> Option<Answer> {
        let mut d = self.lock();
        let i = d.answers.iter().position(|(m, _)| *m == n)?;
        d.answers.remove(i).map(|(_, a)| a)
    }

    /// The newest table, as this machine knows it: `None` before the first, a frame or two after the first call.
    pub fn table(&self) -> Option<Arc<GovTable>> {
        let mut d = self.lock();
        d.read = true;
        d.table.clone()
    }

    /// The simulation's: whether to [`GovDesk::show`] the table.
    pub(crate) fn wanted(&self) -> bool {
        std::mem::take(&mut self.lock().read)
    }

    pub(crate) fn show(&self, table: GovTable) {
        let mut d = self.lock();
        if d.table.as_deref() != Some(&table) {
            d.table = Some(Arc::new(table));
        }
    }

    pub(crate) fn take_asked(&self) -> VecDeque<(u64, Change)> {
        std::mem::take(&mut self.lock().asked)
    }

    pub(crate) fn tell(&self, n: u64, answer: Answer) {
        self.lock().answered(n, answer);
    }
}

impl Inner {
    fn answered(&mut self, n: u64, answer: Answer) {
        if self.answers.len() >= KEPT {
            self.answers.pop_front();
        }
        self.answers.push_back((n, answer));
    }
}

static DESK: Mutex<Option<Arc<GovDesk>>> = Mutex::new(None);

/// The present session's desk, if there is one.
pub fn desk() -> Option<Arc<GovDesk>> {
    DESK.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub(crate) fn install(d: Arc<GovDesk>) {
    *DESK.lock().unwrap_or_else(|e| e.into_inner()) = Some(d);
}

/// Takes the installed desk out only if it is `mine` (as `address::uninstall_access_if`).
pub(crate) fn uninstall_if(mine: &Arc<GovDesk>) {
    let mut slot = DESK.lock().unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_some_and(|d| Arc::ptr_eq(d, mine)) {
        *slot = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::{Held, MemberKey};

    fn change(k: u8) -> Change {
        let about = SetStanding::about(MemberKey([k; 32]));
        Change::Standing(SetStanding { chosen: Some(Held::GUEST), ..about })
    }

    /// Each change has a number and one answer, read once; past the limit it is told at once that nobody signs it, and the
    /// oldest answers nobody read go.
    #[test]
    fn a_press_has_one_answer() {
        let d = GovDesk::default();
        let n: Vec<u64> = (0..KEPT as u8).map(|k| d.press(change(k))).collect();
        assert_eq!(d.answer(d.press(change(99))), Some(Answer::NotWritten), "no room for another");
        let asked = d.take_asked();
        assert_eq!(asked.iter().map(|(m, _)| *m).collect::<Vec<_>>(), n);
        assert_eq!(asked[3].1, change(3));
        assert!(d.take_asked().is_empty());
        assert_eq!(d.answer(n[0]), None, "under way");
        d.tell(n[0], Answer::Nothing(Why::LastAdmin));
        assert_eq!(d.answer(n[0]), Some(Answer::Nothing(Why::LastAdmin)));
        assert_eq!(d.answer(n[0]), None, "read once");
        n.iter().for_each(|m| d.tell(*m, Answer::Took(Verdict::Rules)));
        d.tell(1_000, Answer::NotWritten);
        assert_eq!((d.answer(n[0]), d.answer(1_000)), (None, Some(Answer::NotWritten)));
    }

    /// The simulation is asked for the table only while somebody reads it.
    #[test]
    fn the_table_is_wanted_only_while_it_is_read() {
        let d = GovDesk::default();
        assert!(!d.wanted());
        assert_eq!(d.table(), None);
        assert!(d.wanted() && !d.wanted());
        d.show(GovTable::default());
        let first = d.table().expect("shown");
        d.show(GovTable::default());
        assert!(Arc::ptr_eq(&first, &d.table().expect("shown")), "the same table isn't copied anew");
    }
}
