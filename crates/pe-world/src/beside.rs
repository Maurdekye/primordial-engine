//! What lies beside a player's own places, in a place where somebody else is. What moves there they are told of as it comes near ([`pe_seams::who_needs`]), but not what
//! rests there: whoever tells it goes by their having had it for as long as they have been near. So its newest state is asked for as soon as somebody
//! comes near ([`World::cells_beside`]), and from the frame of the answer on it is right: whatever happens to it then they are told.

use pe_core::Frame;
use pe_core::MemberKey;
use pe_core::coords::{CellKey, Offset, Pos, cell_size};
use pe_seams::who_needs::Cells;

use crate::here::REACHES_OUT;
use crate::world::World;

impl World {
    /// The cells with something in them for which `holds`, in order. It costs the cubes that `meets` lets through.
    pub fn cells_held(&self, meets: &dyn Fn(&CellKey) -> bool, holds: &dyn Fn(&CellKey) -> bool) -> Vec<CellKey> {
        self.cells_that_hold(meets, holds).into_iter().map(|(c, _)| c).collect()
    }

    /// The cells with something in them where somebody else is and `me` isn't, at most `strip` metres from a place of `me`'s, with the state of which is older than
    /// that. `right`: the frame as of which a cell is right here. It costs what lies that near, not what there is.
    pub fn cells_beside(&self, me: &MemberKey, strip: f64, right: &dyn Fn(&CellKey) -> Frame) -> Vec<CellKey> {
        let now = self.presences();
        let Some(range) = now.range(me).filter(|r| !r.is_everywhere()) else { return Vec::new() };
        // Everything that lies in a cube, and the strip around it. What lies in a cell may reach a little out of it.
        let around = |c: &CellKey| -> Option<(Pos, Pos)> {
            let edge = cell_size(c.level)?;
            let far = strip + edge * REACHES_OUT;
            let corner = c.min_corner()?;
            Some((corner.checked_sub(Offset([far; 3])).ok()?, corner.checked_add(Offset([edge + far; 3])).ok()?))
        };
        let meets = |c: &CellKey| {
            // One at the end of everything has no strip around it.
            let Some((lo, hi)) = around(c) else { return true };
            let small = || Cells::around(range.floor(), lo, hi).is_some_and(|all| all.in_range(range));
            c.level < range.floor() && small() || (range.floor()..=c.level).any(|level| range.in_box(level, lo, hi))
        };
        let beside = |c: &CellKey| {
            let others = || now.in_cell(c).any(|(who, _)| who != *me);
            if range.holds(c) || !others() {
                return false;
            }
            let Some((lo, hi)) = around(c) else { return false };
            // Beside what is small one is while one walks, too.
            Cells::around(c.level, lo, hi)
                .is_some_and(|all| all.are_beside(range) && !all.have_been_beside(range, right(c)))
        };
        self.cells_that_hold(&meets, &beside).into_iter().map(|(c, _)| c).collect()
    }
}

#[cfg(test)]
mod tests {
    use pe_core::ObjectId;
    use pe_seams::presence::{Centres, ORDINARY, Reach};
    use pe_sim::Transform;

    use super::*;
    use crate::{BlobStore, GENESIS};

    /// A crate lies in each cell along x. One player stands in cell 0 and has -1 to 1, the other one in cell 4 and has 3 to 5: nothing of the other one's lies within
    /// 13.5 m. Then the first one comes a cell nearer, and cell 3 is beside theirs. Once it is right as of a frame since then it isn't asked for any more. Red without
    /// the strip, with places where nobody is, and with the frame left out.
    #[test]
    fn what_rests_beside_ones_places_is_asked_for_once() {
        let [me, other] = [1, 2].map(|k| MemberKey([k; 32]));
        let at = |x: f64| Pos::ORIGIN.checked_add(Offset([32.0 * x + 16.0, 1.0, 1.0])).expect("in range");
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        w.present.at.set_reach(Reach::Cells(1), [], Frame(0));
        for n in 0..8u8 {
            let id = ObjectId::from_u128(u128::from(n) + 1);
            w.create(id, None, me, GENESIS).expect("made");
            w.insert(id, Transform::at(at(f64::from(n)))).expect("placed");
        }
        let cell = |x: i128| CellKey { level: ORDINARY, c: [x, 0, 0] };
        assert_eq!(w.places().cell(ObjectId::from_u128(4)), Some(cell(3)), "a thing of ordinary size");
        let stands = |w: &mut World, who, x: f64, f: u64| {
            let centres = Centres::of(at(x), ORDINARY).expect("a place");
            w.present.at.sign(who, centres, true, Frame(f), 60).expect("signed");
        };
        stands(&mut w, me, 0.0, 10);
        stands(&mut w, other, 4.0, 10);
        let asks = |w: &World, right: u64| w.cells_beside(&me, 13.5, &|_| Frame(right));
        assert_eq!(asks(&w, 0), []);
        stands(&mut w, me, 1.0, 100);
        assert_eq!((asks(&w, 0), asks(&w, 99), asks(&w, 100)), (vec![cell(3)], vec![cell(3)], vec![]));
        // Whoever was there goes: everybody is told what comes there now, and what they did last they say as they go.
        stands(&mut w, other, 40.0, 200);
        assert_eq!(asks(&w, 0), []);
    }
}
