//! What a test reads of the cells this machine has (api.md 5.1, "What tests read"; regions).
//!
//! **The list is put together by whoever asks,** on their thread, from the newest snapshot ([`told`]). What only the
//! simulation knows ([`Held`]) it hands over about once a second, and only once somebody has asked: in a game nobody tests,
//! none of this costs anything.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_api::part::cell_name as name;
use pe_seams::cubes::EVERYTHING;
use pe_seams::presence::Range;
use pe_seams::world_api::{CellHash, CellIs, CellPart, Holds, PresentIn, StartedFrom};
use pe_seams::{CellKey, Frame, MemberKey, Part, SettledParts};
use pe_world::WorldSnapshot;
use pe_world::here::CellState;

/// How many of the last signed frames a cell's hashes are told of: a minute, at one each two seconds.
pub const FRAMES: usize = 30;

/// What the simulation hands over.
#[derive(Clone, Debug, Default)]
pub struct Held {
    /// This machine's part at the last signed frames, as it is now: after a re-run, the new one.
    parts: BTreeMap<Frame, Arc<dyn Part>>,
    settled: Option<SettledParts>,
    /// Whom settling waits for, wherever that is.
    waits: Vec<MemberKey>,
}

impl Held {
    /// Takes what the replica keeps now. A frame it no longer keeps stays as it was, until newer ones take its place.
    pub fn take(
        &mut self,
        kept: impl Iterator<Item = (Frame, Arc<dyn Part>)>,
        settled: Option<SettledParts>,
        waits: Vec<MemberKey>,
    ) {
        self.parts.extend(kept);
        while self.parts.len() > FRAMES {
            self.parts.pop_first();
        }
        (self.settled, self.waits) = (settled, waits);
    }
}

/// The cells of a box of `size` cells from `lowest` on.
fn in_box(lowest: CellKey, size: [u32; 3]) -> impl Iterator<Item = CellKey> {
    let [x, y, z] = size.map(i128::from);
    let all = (0..x).flat_map(move |x| (0..y).flat_map(move |y| (0..z).map(move |z| [x, y, z])));
    all.map(move |by| CellKey { level: lowest.level, c: std::array::from_fn(|a| lowest.c[a] + by[a]) })
}

/// Whether `cell` isn't in `range` but touches a cell of its size that is.
fn borders(range: Option<&Range>, cell: &CellKey) -> bool {
    range
        .and_then(|r| r.span(cell.level))
        .is_some_and(|(lo, hi)| (0..3).all(|a| (lo[a] - 1..=hi[a] + 1).contains(&cell.c[a])))
}

/// Each cell this machine has or is getting, but for empty ones, and how much it holds; nothing where the whole world is here
/// for everybody. It costs what this machine has.
pub fn told(snap: &WorldSnapshot, me: MemberKey, held: &Held) -> (Vec<CellPart>, Option<Holds>) {
    let here = snap.here();
    let Some(ranges) = snap.ranges() else { return (Vec::new(), None) };
    // `None` for one who has yet to sign where they are: nothing is in range then.
    let range = ranges.range(&me);
    let (places, open) = (snap.places(), snap.open());
    let mut things: BTreeMap<CellKey, u64> = BTreeMap::new();
    let mut open_since: BTreeMap<CellKey, Frame> = open.cells.clone();
    for x in snap.all() {
        let Some(cell) = places.cell(x) else { continue };
        if places.home(x).is_some_and(|h| h.thing == Some(x)) {
            *things.entry(cell).or_default() += 1;
        }
        if let Some(&since) = open.things.get(&x) {
            open_since.entry(cell).and_modify(|f| *f = since.min(*f)).or_insert(since);
        }
    }
    let coming = here.entries().filter(|(_, k)| !matches!(k.state, CellState::Whole { .. })).map(|(c, _)| c);
    let cells: BTreeSet<CellKey> = things.keys().copied().chain(coming).chain(open_since.keys().copied()).collect();

    // Asking for each cell would go over all starts each time.
    let begun: BTreeSet<CellKey> = snap.starts().flat_map(|(lowest, size)| in_box(lowest, size)).collect();

    let mut hashes: BTreeMap<CellKey, Vec<CellHash>> = BTreeMap::new();
    for (frame, part) in held.parts.iter().rev() {
        for s in part.cells(&me, &me, &[]).into_iter().filter(|s| s.cell != EVERYTHING) {
            let hash = CellHash { frame: frame.0, hash: crate::recent::hex32(&s.hash.0) };
            hashes.entry(s.cell).or_default().push(hash);
        }
    }

    let (mut out, mut holds) = (Vec::new(), Holds::default());
    for cell in cells {
        let (has, near) = (here.has(&cell), range.and_then(|r| r.since(&cell)));
        let state = match (has, near) {
            (true, Some(_)) => CellIs::Here,
            (false, Some(_)) => CellIs::Arriving,
            (true, None) if borders(range, &cell) => CellIs::Strip,
            (true, None) => CellIs::Stored,
            // Something that came along with what hangs below it: its place isn't here.
            (false, None) => continue,
        };
        let whole_from = match here.cell(&cell) {
            Some(CellState::Whole { since } | CellState::Started { since }) => Some(since.0),
            // A level of which everything is always here.
            _ => has.then_some(0),
        };
        if has {
            let n = things.get(&cell).copied().unwrap_or(0);
            holds.cells += 1;
            holds.things += n;
            if near.is_none() {
                holds.cells_outside += 1;
                holds.things_outside += n;
            }
        }
        let settled = held.settled.as_ref();
        let silent = settled.and_then(|s| s.open.as_ref()).into_iter().flat_map(|o| &o.silent);
        let waits: BTreeSet<MemberKey> =
            silent.filter(|s| s.may_change(&cell)).map(|s| s.silent.who).chain(held.waits.iter().copied()).collect();
        let began = begun.contains(&cell).then(|| snap.began(&cell)).flatten();
        let started = began.map(|b| StartedFrom { at: b.from.0, copy_step: b.copy.map(|c| c.step) });
        out.push(CellPart {
            cell: name(&cell),
            state,
            since: near.map_or(0, |f| f.0).max(whole_from.unwrap_or(0)),
            whole_from,
            started,
            open_since: open_since.get(&cell).map(|f| f.0),
            settled_frame: settled.filter(|_| has).map(|s| s.of(&cell).0),
            present: ranges.in_cell(&cell).map(|(m, f)| PresentIn { member: m.into(), since: f.0 }).collect(),
            waits_for: waits.into_iter().map(Into::into).collect(),
            hashes: hashes.remove(&cell).unwrap_or_default(),
        });
    }
    (out, Some(holds))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::presence::ORDINARY;
    use pe_seams::{EntryRef, Hash, ObjectId, Offset, Pos};
    use pe_sim::Transform;
    use pe_world::here::{Here, Known};
    use pe_world::{BlobStore, World};

    const ALICE: MemberKey = MemberKey([1; 32]);
    const BOB: MemberKey = MemberKey([2; 32]);

    fn pos(x: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, 1.0, 1.0])).unwrap()
    }
    fn cell(x: i128) -> CellKey {
        CellKey { level: ORDINARY, c: [x, 0, 0] }
    }

    /// Each cell with something in it is told once, as what it is to this player: in range, on its way, next to the range, or
    /// only kept; with who is present in it.
    #[test]
    fn each_cell_is_told_as_what_it_is() {
        let mut w = World::new(1, BlobStore::default());
        // In cells 0 (two of them), 1, 2, 3 and 10. Alice has -2 to 2, and Bob 0 to 4.
        for (n, x) in [(1u128, 5.0), (2, 6.0), (3, 40.0), (4, 70.0), (5, 100.0), (6, 330.0)] {
            let v = pe_seams::Version { entry: EntryRef(Hash([n as u8; 32])), op: 0 };
            w.create(ObjectId::from_u128(n), None, ALICE, v).unwrap();
            w.insert(ObjectId::from_u128(n), Transform::at(pos(x))).unwrap();
        }
        let at = [(ALICE, pos(1.0)), (BOB, pos(65.0))];
        pe_world::test_util::stand_at(&mut w, 2, &at, Frame(3));
        // Everything of an ordinary size is here since frame 1, but for cell 1.
        let mut here = Here::only_from(ORDINARY + 1);
        let whole = Known { state: CellState::Whole { since: Frame(1) }, within: false };
        for (x, y, z) in (-4..=12).flat_map(|x| (-3..=3).flat_map(move |y| (-3..=3).map(move |z| (x, y, z)))) {
            here.set(CellKey { level: ORDINARY, c: [x, y, z] }, whole);
        }
        here.set(cell(1), Known { state: CellState::Coming, within: false });
        w.set_here(here);
        let snap = w.snapshot(Frame(4));

        let (cells, holds) = told(&snap, ALICE, &Held::default());
        let short: Vec<_> = cells.iter().map(|c| (c.cell.clone(), c.state, c.whole_from, c.present.len())).collect();
        let named = |x: i128| name(&cell(x));
        assert_eq!(
            short,
            [
                (named(0), CellIs::Here, Some(1), 2),
                (named(1), CellIs::Arriving, None, 2),
                (named(2), CellIs::Here, Some(1), 2),
                (named(3), CellIs::Strip, Some(1), 1),
                (named(10), CellIs::Stored, Some(1), 0),
            ]
        );
        let holds = holds.unwrap();
        assert_eq!((holds.cells, holds.things, holds.cells_outside, holds.things_outside), (4, 5, 2, 2));
        assert_eq!(cells[0].cell, "-5:0,0,0");
        // In a world that everybody has whole there is no list.
        let w = World::new(1, BlobStore::default());
        assert_eq!(told(&w.snapshot(Frame(0)), ALICE, &Held::default()), (vec![], None));
    }
}
