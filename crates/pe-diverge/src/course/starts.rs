//! (Regions, step 4; @engine-architect) From which states the places of the last return began that somebody had used without their real one. That
//! follows from the signed actions of all ([`super::how_new`]), so every machine finds the same, once it has them. If a word of where
//! somebody was comes only after the return went in, another state may turn out to be the newest. Then this machine took the wrong one, and
//! works the return out once more ([`super::Course`]). So nobody has to name what they began from, and nobody can name a wrong one.
//!
//! What is compared with is always what is really in: if working it out once more comes to nothing, it is tried again, and what never went in is
//! counted in the end (@chunks-reviewer).

use pe_seams::noted::{HowNew, Noted};
use pe_seams::presence::KnownBefore;
use pe_seams::{CellKey, Frame, MemberKey};

use super::*;
use crate::returned::begins_from;

/// Up to when a player had a cell last before a frame ([`super::Here::had`]).
pub type Had<'a> = dyn Fn(&MemberKey, &CellKey, Frame) -> Option<Frame> + 'a;

pub(super) type Began = BTreeMap<CellKey, (Base, Option<Side>)>;

/// ([Module docs](self))
#[derive(Clone, Debug)]
pub struct Starts {
    /// As of which frame the return went in.
    r: Frame,
    steps_before: u64,
    /// Of each side, only what it began without its real state and how new what it had of the others' is.
    noted: [Noted; 2],
    who: [Vec<(MemberKey, Option<Frame>)>; 2],
    /// By which the return was worked out that is in, and by which it would be as of the last look.
    began: Began,
    now: Began,
    /// What was known of the time before `r` at the last look.
    known: Option<KnownBefore>,
}

fn began(noted: &[Noted; 2]) -> Began {
    let [a, b] = noted;
    let cells = a.started.keys().chain(b.started.keys());
    cells.map(|c| (*c, begins_from(c, [a, b]))).collect()
}

impl Starts {
    /// `None` if both had every place with its real state.
    pub(super) fn of(sides: [&Group; 2], r: Frame, steps_before: u64) -> Option<Starts> {
        let noted =
            sides.map(|g| Noted { started: g.noted.started.clone(), real: g.noted.real.clone(), ..Noted::default() });
        let who = sides.map(|g| g.of_now().collect());
        let began = began(&noted);
        let now = began.clone();
        (!began.is_empty()).then_some(Starts { r, steps_before, noted, who, began, now, known: None })
    }

    pub fn as_of(&self) -> Frame {
        self.r
    }

    /// Whether they should have begun from others than what is in. By now everybody's actions are here, so the log alone says who was where.
    /// `known`: it costs nothing while that is what it was at the last look (@chunks-reviewer).
    pub fn look(&mut self, known: KnownBefore, had: &Had<'_>) -> bool {
        if self.known.as_ref() != Some(&known) {
            self.known = Some(known);
            for (side, who) in self.noted.iter_mut().zip(&self.who) {
                for c in self.began.keys().filter(|c| !side.started.contains_key(c)) {
                    // What isn't found any more says nothing: it was there once.
                    if let Some(f) = had_last(who, c, self.r, had) {
                        side.real.insert(*c, HowNew::kept(self.steps_before.saturating_add(f.0)));
                    }
                }
            }
            self.now = began(&self.noted);
        }
        self.now != self.began
    }

    /// By which it would be worked out as of the last look.
    pub(super) fn now(&self) -> &Began {
        &self.now
    }

    /// It is in as worked out by `began`.
    pub(super) fn are_in(&mut self, began: Began) {
        self.began = began;
    }

    /// Nothing is done any more about how it differs as of the last look: from here on that counts as right.
    pub fn is_counted(&mut self) {
        self.began = self.now.clone();
    }

    /// How new what each side has is, as of the last look.
    pub(super) fn real(&self) -> [&BTreeMap<CellKey, HowNew>; 2] {
        [&self.noted[0].real, &self.noted[1].real]
    }
}

/// When one of `who` had `c` last before `r`. Whoever left by the time the return was sorted had nothing before that any more.
pub(super) fn had_last(who: &[(MemberKey, Option<Frame>)], c: &CellKey, r: Frame, had: &Had<'_>) -> Option<Frame> {
    who.iter().filter_map(|(m, left)| had(m, c, r).filter(|f| left.is_none_or(|l| *f >= l))).max()
}
