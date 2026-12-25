//! (Regions, step 5; divergence.md 4.5g) A place came in as of one frame, and this player is present there from a later one on. What
//! others did there in between went to those who were there, so it is asked for ([`pe_replica::drive::Driver::cells_came_in`]). This
//! says for which cells, and from when to when.
//!
//! It takes nothing from the rule that such a cell is asked for once more by its hash: something else may have come to it too.
//! With the actions here, it mostly is as the others have it, and nothing has to come twice.

use std::collections::BTreeMap;

use pe_seams::presence::{Range, Trail};
use pe_seams::statement::Lack;
use pe_seams::{Frame, MemberKey};

/// For how many seconds after the frame a cell is known up to it matters what was done there: after that it is fetched anew, if anybody
/// was there.
const FOR_S: u64 = 60;
/// The most cubes kept: more than any look asks for.
const MOST: usize = 1 << 12;

/// What was done in these cells from `from` on and before `to` is to be asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Before {
    /// Who gave them.
    pub giver: MemberKey,
    pub cells: Vec<Lack>,
    pub from: Frame,
    pub to: Frame,
}

/// The cubes that came in lately: who gave each, and up to which frame what was done there is here, or asked for.
#[derive(Clone, Debug, Default)]
pub struct CameIn(BTreeMap<Lack, (MemberKey, Frame)>);

impl CameIn {
    /// `giver` gave these cubes as of `at`, or said that they are there as they are here.
    pub fn add(&mut self, giver: MemberKey, at: Frame, cubes: impl IntoIterator<Item = Lack>) {
        for cube in cubes {
            // One that came again as of an earlier frame than what was asked for already.
            let known = self.0.get(&cube).is_some_and(|(_, upto)| *upto >= at);
            if !known && (self.0.len() < MOST || self.0.contains_key(&cube)) {
                self.0.insert(cube, (giver, at));
            }
        }
    }

    /// What is to be asked for now, each once. `range`: where `me` is present. Where nobody else was, nobody did anything.
    pub fn due(
        &mut self,
        me: &MemberKey,
        range: Option<&Range>,
        trail: &Trail,
        present: Frame,
        hz: u32,
    ) -> Vec<Before> {
        self.0.retain(|_, (_, upto)| upto.0.saturating_add(FOR_S * u64::from(hz)) >= present.0);
        let Some(range) = range else { return Vec::new() };
        let mut out: BTreeMap<(MemberKey, Frame, Frame), Vec<Lack>> = BTreeMap::new();
        for (cube, (giver, upto)) in &mut self.0 {
            // Of a large one, more and more comes into range: each time what was done until then.
            let Some(to) = range.newest_in(&cube.cell, cube.within).filter(|to| *to > *upto) else { continue };
            let from = std::mem::replace(upto, to);
            if trail.others_came(&cube.cell, cube.within, me, (from, to)) {
                out.entry((*giver, from, to)).or_default().push(*cube);
            }
        }
        // With the frame itself: whoever was gone before they learned of this player didn't send them what they did in it.
        out.into_iter().map(|((giver, from, to), cells)| Before { giver, cells, from, to: to.next() }).collect()
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::presence::{Centres, Event, ORDINARY, Presences, Reach};
    use pe_seams::{CellKey, Offset, Pos};

    use super::*;

    const ME: MemberKey = MemberKey([1; 32]);
    const A: MemberKey = MemberKey([2; 32]);
    const B: MemberKey = MemberKey([3; 32]);
    const HZ: u32 = 60;

    fn cell(x: i128) -> Lack {
        Lack { cell: CellKey { level: ORDINARY, c: [x, 0, 0] }, within: false }
    }

    /// Everybody is present in the ordinary cell `x`, and in those beside it, from a frame on.
    fn trail(of: &[(MemberKey, u64, i128)]) -> Trail {
        let mut t = Trail::new(HZ, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
        for (i, &(who, f, x)) in of.iter().enumerate() {
            let at = Pos::ORIGIN.checked_add(Offset([(x as f64 + 0.5) * 32.0, 1.0, 1.0])).expect("in range");
            let centres = Centres::of(at, ORDINARY).expect("a place");
            t.add(Frame(f), i as u64 + 1, Event::Signed { who, centres, jumps: true });
        }
        t
    }

    fn due(c: &mut CameIn, t: &Trail, now: u64) -> Vec<Before> {
        let all = t.at(Frame(now));
        c.due(&ME, all.range(&ME), t, Frame(now), HZ)
    }

    fn before(giver: MemberKey, cells: &[Lack], from: u64, to: u64) -> Before {
        Before { giver, cells: cells.to_vec(), from: Frame(from), to: Frame(to) }
    }

    /// A stands in cell 5 all the time. Cells came as of frame 400, and this player goes there at 500: after that they are sent what
    /// is done there, and what was done up to then is asked for once. Nothing before they are there, nothing of a cell that came
    /// afterwards, and nothing where nobody was. Red with the frame left out from which they are there, and with the
    /// others' trail left out.
    #[test]
    fn what_was_done_between_a_cell_s_frame_and_the_player_s_coming_is_asked_for() {
        let t = trail(&[(ME, 10, 0), (A, 10, 5), (B, 10, 5), (ME, 500, 5)]);
        let mut c = CameIn::default();
        c.add(A, Frame(400), [cell(4), cell(5)]);
        c.add(B, Frame(400), [cell(6)]);
        assert_eq!(due(&mut c, &t, 450), [], "not there yet");
        assert_eq!(due(&mut c, &t, 510), [before(A, &[cell(4), cell(5)], 400, 501), before(B, &[cell(6)], 400, 501)]);
        assert_eq!(due(&mut c, &t, 525), [], "once");
        // As of an earlier frame than what was asked for: it is here or on its way. As of a later one: nothing is missing.
        c.add(B, Frame(450), [cell(5)]);
        c.add(B, Frame(520), [cell(5)]);
        assert_eq!(due(&mut c, &t, 540), []);
        // Alone in the world.
        let t = trail(&[(ME, 10, 0), (ME, 500, 5)]);
        let mut c = CameIn::default();
        c.add(A, Frame(400), [cell(4), cell(5)]);
        assert_eq!(due(&mut c, &t, 510), []);
    }

    /// A cube came with all that is in it, and the player walks into it, cell by cell: each time what was done until then. After a minute
    /// nothing is asked any more, since nobody keeps it that long.
    #[test]
    fn of_a_large_cube_what_was_done_is_asked_for_as_the_player_goes_on() {
        // It has the ordinary cells 0 to 7.
        let cube = Lack { cell: CellKey { level: ORDINARY + 3, c: [0; 3] }, within: true };
        let t = trail(&[(ME, 10, -20), (A, 10, 5), (ME, 500, 3), (ME, 800, 5), (ME, 900, 40), (ME, 9_000, 5)]);
        let mut c = CameIn::default();
        c.add(A, Frame(400), [cube]);
        assert_eq!(due(&mut c, &t, 510), [before(A, &[cube], 400, 501)]);
        assert_eq!(due(&mut c, &t, 810), [before(A, &[cube], 500, 801)]);
        assert_eq!(due(&mut c, &t, 910), []);
        assert_eq!(due(&mut c, &t, 9_010), []);
        assert!(c.0.is_empty());
    }
}
