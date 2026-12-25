//! (Regions; world-model.md 3.5c, divergence.md 4.5k) An edit whose frame has settled here with what it did is refused for everybody after
//! all, since nobody has what it took from far away. What the places are without it is worked out in a small world, from the frame of the
//! edit on ([`super::again::About::without`]), and goes into the running world as what two sides worked out does ([`super::joined`]).
//!
//! **Begins at** the cells the edit did something in, before its frame or after it, and at every cell that something went to that is there
//! only by the edit, from that frame on: it has to go wherever it is, also where nothing of the small world ever comes near. What was only
//! moved, and what that came to, joins by itself: that is part of the old history, and in the new one it is where it was.
//!
//! **What guests have made is one sum for the whole domain,** which a small world can't see. So of what was noted, that is taken out
//! which came of the edit: what it made, what was done to that later, and what came of an action that went by it. A later action that went by
//! something the edit only moved, and that has no effect now, keeps its count, as in a return: that is put right by who has the place
//! (4.5p).

use pe_seams::noted::Made;
use pe_seams::returning::Left;
use pe_world::guests::Change;

use super::notes::{FrameNotes, Notes};
use super::*;

/// [`pe_seams::returning::Returns::left_by`], with all cells among those it is worked out in.
pub(super) fn left_by(notes: &Notes, edits: &BTreeSet<EntryRef>, from: Frame) -> Option<Left> {
    if notes.whole_from() > from {
        return None;
    }
    let mut made: BTreeMap<Frame, Vec<Made>> = BTreeMap::new();
    notes.made_from(from).for_each(|m| made.entry(m.at).or_default().push(m));
    let mut out = Left::default();
    let all = || notes.frames(from, Frame(u64::MAX));
    let did = |n: &FrameNotes| n.acts.iter().any(|a| edits.contains(&a.entry) && !a.did.is_empty());
    let Some((begins, _)) = all().find(|(_, n)| did(n)) else {
        // All of it is right as it is, and counts if something the edits set going elsewhere has to be worked out here (@chunks-reviewer).
        out.made = made;
        return Some(out);
    };
    // What is there only by these edits.
    let mut theirs: BTreeSet<ObjectId> = BTreeSet::new();
    let mut undone: BTreeMap<Frame, Vec<Change>> = BTreeMap::new();
    for (f, n) in all().filter(|(f, _)| *f >= begins) {
        let mut did: BTreeSet<ObjectId> = BTreeSet::new();
        for a in &n.acts {
            let left_out = edits.contains(&a.entry);
            if left_out && !a.did.is_empty() {
                a.cells.iter().for_each(|c| _ = out.cells.entry(*c).or_insert(f));
            }
            if left_out || a.names.iter().chain(&a.reads).any(|x| theirs.contains(x)) {
                did.extend(&a.did);
                // Something without a place goes nowhere, and shows by its count.
                let counted = notes.counted_at(f);
                let new = |x: &ObjectId| {
                    n.went.iter().any(|w| w.id == *x && w.was.is_none()) || counted.iter().any(|c| c.what == *x && c.up)
                };
                theirs.extend(a.did.iter().filter(|x| !a.names.contains(x) && new(x)));
            }
        }
        for w in n.went.iter().filter(|w| theirs.contains(&w.id)) {
            w.is.iter().for_each(|c| _ = out.cells.entry(*c).or_insert(f));
        }
        let of = notes.counted_at(f).iter().filter(|c| did.contains(&c.what) || theirs.contains(&c.what)).copied();
        let less = Change::of(of);
        if !less.is_empty() {
            undone.insert(f, less);
        }
    }
    for (f, less) in undone {
        let of = made.entry(f).or_default();
        for c in less {
            match of.iter_mut().find(|m| (m.maker, m.cube) == (c.maker, c.cube)) {
                Some(m) => (m.things, m.parts) = (m.things - c.things, m.parts - c.parts),
                None => of.push(Made { at: f, maker: c.maker, cube: c.cube, things: -c.things, parts: -c.parts }),
            }
        }
        of.retain(|m| (m.things, m.parts) != (0, 0));
        of.sort();
    }
    made.retain(|_, of| !of.is_empty());
    out.made = made;
    Some(out)
}
