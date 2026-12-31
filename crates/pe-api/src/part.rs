//! The part of a world that one player has in a snapshot ([`crate::reach`]), by the cells they have signed to be in range of
//! (world-model.md 3.5b) and the map of what is here (3.5a).
//!
//! **What a machine holds beyond its player's range isn't in it:** cells next to the range, rows fetched for scripts, places
//! it only stores. So whoever stands at the same spot is told the same, also at a machine that stores the whole domain.
//!
//! **An object that others hang below is here with them,** though it lies elsewhere itself: a group whose things are near, a
//! ship whose crate is. Its name and place are known, and what else hangs below it isn't.
//!
//! It is of one snapshot and one call. In a world that is whole there is none ([`Part::of`]).

use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};

use pe_core::coords::{CellKey, MAX_LEVEL, Offset, cell_size};
use pe_core::{MemberKey, ObjectId as CoreId};
use pe_seams::presence::{MARGIN, Range};
use pe_seams::world_api::{Frame, ObjectId, Within};
use pe_world::WorldSnapshot;
use pe_world::here::{Found, Place};
use pe_world::places::Places;

use crate::reach::{Is, Reach};
use crate::seen::Seen;

/// The largest thing of a level, as a part of its cells' width (world-model.md 3.5). A thing's parts lie in its cell however
/// far they reach out of it, so a place is here only with what lies that far around it.
const LARGEST: f64 = 1.0 / 32.0;

/// Past this, how far everything is here is no longer told by size: whoever asks is near.
const TOLD_TO_M: f64 = 10_000.0;

/// A cell's name (`CellPart::cell`), the same on every machine.
pub fn cell_name(c: &CellKey) -> String {
    format!("{}:{},{},{}", c.level, c.c[0], c.c[1], c.c[2])
}

pub struct Part {
    snap: Arc<WorldSnapshot>,
    places: Places,
    /// `None` for somebody who has nothing: they have yet to sign where they are.
    range: Option<Range>,
    /// What lies elsewhere and has something below it that is here.
    above: OnceLock<BTreeSet<CoreId>>,
    complete: OnceLock<(Vec<Within>, bool)>,
    /// What was here before, if whoever asks goes by it.
    pub(crate) seen: Option<Arc<Seen>>,
}

impl Part {
    /// What `who` has of the world in `snap`, or this machine with `None`; `None` for all of it. Where every player holds the whole domain
    /// ([`pe_world::here::SOME_LACK_PARTS`]) that is all of it, however far away and whatever the map of cells says is right by now: so what is far, or
    /// too small to be near anybody, is found and changed from a list.
    pub fn of(snap: &Arc<WorldSnapshot>, who: Option<MemberKey>) -> Option<Part> {
        if pe_world::here::SOME_LACK_PARTS { Part::within(snap, who) } else { None }
    }

    /// The same where somebody may lack a part of the domain. It costs nothing in a world that is whole.
    pub(crate) fn within(snap: &Arc<WorldSnapshot>, who: Option<MemberKey>) -> Option<Part> {
        let all = Some(Range::everywhere(pe_core::Frame(0)));
        let range = match (snap.ranges(), who) {
            (Some(ranges), Some(who)) => ranges.range(&who).cloned(),
            _ => all,
        };
        if snap.here().is_all() && range.as_ref().is_some_and(Range::is_everywhere) {
            return None;
        }
        let places = snap.places();
        Some(Part { snap: snap.clone(), places, range, above: OnceLock::new(), complete: OnceLock::new(), seen: None })
    }

    /// The cell that `x`'s thing lies in, by the world's own reckoning; `None` for what has no place.
    pub fn cell_of(&self, x: ObjectId) -> Option<CellKey> {
        self.places.cell(x.into())
    }

    fn has(&self, cell: &CellKey) -> bool {
        self.in_range(cell) && self.snap.here().has(cell)
    }

    fn in_range(&self, cell: &CellKey) -> bool {
        self.range.as_ref().is_some_and(|r| r.holds(cell))
    }

    /// Whether `x`, which this machine has, belongs to the player's part. What has no place, such as a template, everybody has.
    pub fn shows(&self, x: ObjectId) -> bool {
        self.shows_here(x.into())
    }

    fn shows_here(&self, x: CoreId) -> bool {
        self.places.cell(x).is_none_or(|c| self.has(&c)) || self.above().contains(&x)
    }

    /// [`Self::shows`] for a few objects: it costs what hangs below `x`, not what this machine has.
    pub fn shows_alone(&self, x: CoreId) -> bool {
        let mut below = vec![x];
        while let Some(at) = below.pop() {
            match self.places.cell(at) {
                Some(c) if self.has(&c) => return true,
                None if at == x => return true,
                _ => below.extend(self.snap.children(at)),
            }
        }
        false
    }

    /// Whether something in the player's range is still on its way.
    pub fn is_loading(&self) -> bool {
        self.completes().1
    }

    /// The nearest cell in range whose latest state nobody online has, and at least how far it is from the player in metres. It
    /// costs the places that began so in the whole domain, however much is in them.
    pub fn latest_missing(&self) -> Option<(CellKey, f64)> {
        let near = self.snap.starts().filter_map(|(lowest, size)| self.nearest(lowest, size));
        near.reduce(|a, b| if b.1 < a.1 { b } else { a })
    }

    /// The cell nearest to the player among those in range of a box of `size` cells from `lowest` on, and at least how far it is.
    pub fn nearest(&self, lowest: CellKey, size: [u32; 3]) -> Option<(CellKey, f64)> {
        let range = self.range.as_ref()?;
        if range.is_everywhere() {
            return Some((lowest, 0.0));
        }
        let (centre, (lo, hi)) = (range.centre(lowest.level)?, range.span(lowest.level)?);
        let (mut cell, mut by) = (lowest, 0);
        for a in 0..3 {
            let last = lowest.c[a].saturating_add(i128::from(size[a]) - 1);
            let (from, to) = (lowest.c[a].max(lo[a]), last.min(hi[a]));
            if from > to {
                return None;
            }
            cell.c[a] = centre.c[a].clamp(from, to);
            by = by.max((cell.c[a] - centre.c[a]).abs());
        }
        // They may stand at the edge of their cell.
        Some((cell, (by - 1).max(0) as f64 * cell_size(cell.level)?))
    }

    /// It costs what this machine has, once, and only if somebody asks for an object outside the range.
    fn above(&self) -> &BTreeSet<CoreId> {
        self.above.get_or_init(|| {
            let mut above = BTreeSet::new();
            for &x in &self.snap.all() {
                let Some(up) = self.snap.parent(x) else { continue };
                if !self.places.cell(x).is_some_and(|c| self.has(&c)) {
                    continue;
                }
                for a in std::iter::successors(Some(up), |a| self.snap.parent(*a)) {
                    match self.places.cell(a) {
                        // What is above that one, it brings itself.
                        Some(c) if self.has(&c) => break,
                        Some(_) if !above.insert(a) => break,
                        _ => {}
                    }
                }
            }
            above
        })
    }

    /// For each level of cells from the player's smallest on, how far everything of it is here; and whether something in
    /// range isn't.
    fn completes(&self) -> &(Vec<Within>, bool) {
        self.complete.get_or_init(|| {
            let (mut told, mut loading) = (vec![], self.range.is_none());
            let Some(range) = &self.range else { return (told, loading) };
            let here = self.snap.here();
            for level in range.floor()..=MAX_LEVEL {
                let (Some(centre), Some((lo, hi)), Some(edge)) =
                    (range.centre(level), range.span(level), cell_size(level))
                else {
                    break;
                };
                // By how many cells the nearest one that isn't here is away from the player's.
                let mut near = (hi[0] - lo[0]) / 2 + 1;
                if here.all_from().is_some_and(|from| level < from) {
                    for cell in range.cells(level).filter(|c| !here.has(c)) {
                        loading = true;
                        let by = (0..3).map(|a| (cell.c[a] - centre.c[a]).abs()).max().unwrap_or(0);
                        near = near.min(by);
                    }
                }
                // They may stand at the edge of their cell, or a little past it.
                let complete_to_m = ((near - 1) as f64 - MARGIN - LARGEST).max(0.0) * edge;
                if told.last().is_none_or(|w: &Within| w.complete_to_m < TOLD_TO_M) {
                    told.push(Within { things_of_m: edge * LARGEST, complete_to_m });
                } else if here.all_from().is_none_or(|from| level >= from) {
                    break;
                }
            }
            (told, loading)
        })
    }
}

impl Reach for Part {
    fn object(&self, id: ObjectId) -> Is {
        let x = id.into();
        match self.snap.find(x) {
            Found::Here if self.shows_here(x) => Is::Here,
            // It came along with something, or it is kept for others.
            Found::Here if self.places.cell(x).is_some_and(|c| self.in_range(&c)) => Is::Arriving,
            Found::Gone { .. } => Is::Gone,
            Found::Here | Found::Never | Found::NotHere => Is::Elsewhere,
        }
    }

    fn around(&self, of: ObjectId, within_m: f64) -> Is {
        let (Some(range), Some(at)) = (&self.range, self.snap.world_transform(of.into())) else { return Is::Elsewhere };
        let corners = |more: f64| {
            let by = Offset([within_m + more; 3]);
            Some((at.pos.checked_sub(by).ok()?, at.pos.checked_add(by).ok()?))
        };
        let here = self.snap.here();
        if range.is_everywhere() {
            let Some((lo, hi)) = corners(0.0) else { return Is::Elsewhere };
            return match here.around(lo, hi) {
                Place::Here => Is::Here,
                Place::Coming(_) => Is::Arriving,
                Place::Missing(_) => Is::Elsewhere,
            };
        }
        let mut is = Is::Here;
        // Of what is smaller than their smallest level, a player has nothing anywhere.
        for level in range.floor()..=MAX_LEVEL {
            let Some((from, to)) = range.span(level) else { return Is::Elsewhere };
            let box_at = cell_size(level).and_then(|edge| corners(edge * LARGEST));
            let Some((lo, hi)) = box_at.and_then(|(lo, hi)| Some((lo.cell(level)?.c, hi.cell(level)?.c))) else {
                // Past the end of the space there is nothing: only the largest levels get there.
                break;
            };
            if (0..3).any(|a| lo[a] < from[a] || hi[a] > to[a]) {
                return Is::Elsewhere;
            }
            if is == Is::Here && here.all_from().is_some_and(|from| level < from) {
                let mut cells = (lo[0]..=hi[0])
                    .flat_map(|x| (lo[1]..=hi[1]).flat_map(move |y| (lo[2]..=hi[2]).map(move |z| [x, y, z])));
                if cells.any(|c| !here.has(&CellKey { level, c })) {
                    is = Is::Arriving;
                }
            }
        }
        is
    }

    fn whole(&self, id: ObjectId) -> bool {
        // A machine that stores the whole domain knows more, and says the same.
        let x = id.into();
        // Whoever has a car has every crate on it. But a crate is a thing in a cell of its own, and may be out of range.
        if !self.snap.goes_along(x) {
            return false;
        }
        let mut below = vec![x];
        while let Some(at) = below.pop() {
            if !self.places.cell(at).is_none_or(|c| self.has(&c)) {
                return false;
            }
            below.extend(self.snap.children(at));
        }
        true
    }

    fn by_itself(&self, id: ObjectId) -> bool {
        self.snap.comes_by_itself(id.into())
    }

    fn lets_go(&self, id: ObjectId) -> bool {
        !self.snap.goes_along(id.into())
    }

    fn lies_in_range(&self, id: ObjectId) -> bool {
        self.places.cell(id.into()).is_none_or(|c| self.has(&c))
    }

    fn complete(&self) -> Vec<Within> {
        self.completes().0.clone()
    }

    fn loading(&self) -> bool {
        self.is_loading()
    }

    fn latest_missing(&self) -> bool {
        Part::latest_missing(self).is_some()
    }

    fn last_seen(&self, id: ObjectId) -> Option<(Frame, f64)> {
        self.seen.as_ref()?.last(id.into())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::ports::Snapshot;
    use crate::query::run;
    use crate::world::WorldView;
    use pe_core::{Hash, Pos};
    use pe_seams::presence::ORDINARY;
    use pe_seams::world_api::{Away, ObjRef, Query, Selector};
    use pe_sim::Transform;
    use pe_world::components::{Collider, Name, body_kind};
    use pe_world::here::{CellState, Here, Known};
    use pe_world::{BlobStore, World};

    pub(crate) const ALICE: MemberKey = MemberKey([1; 32]);
    const BOB: MemberKey = MemberKey([2; 32]);

    pub(crate) fn id(n: u128) -> CoreId {
        CoreId::from_u128(n)
    }
    fn pos(x: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, 1.0, 1.0])).unwrap()
    }
    fn cell(x: i128) -> CellKey {
        CellKey { level: ORDINARY, c: [x, 0, 0] }
    }

    /// Object `n`, `x` metres along from its parent, or in the world without one; solid if it has a `body`.
    fn make(w: &mut World, n: u128, name: &str, parent: Option<u128>, x: f64, body: Option<u32>) {
        let v = pe_seams::Version { entry: pe_core::EntryRef(Hash([n as u8; 32])), op: 0 };
        w.create(id(n), parent.map(id), ALICE, v).unwrap();
        let at = if parent.is_some() { Transform::local([x, 0.0, 0.0]) } else { Transform::at(pos(x)) };
        w.insert(id(n), at).unwrap();
        let text = w.blobs().put(name.as_bytes());
        w.insert(id(n), Name { text }).unwrap();
        if let Some(kind) = body {
            w.insert(id(n), Collider::default()).unwrap();
            w.insert(id(n), pe_world::components::RigidBody { kind, ..Default::default() }).unwrap();
        }
    }

    /// Cells are 32 m wide, and Alice has two on every side of hers: a box beside her (10), one 80 m away in the last of them
    /// (11), and one 100 m away (12), past it. A town (20) stands 1 km away and groups a lamp near her (21) and one far away
    /// (22). Bob is near the town.
    pub(crate) fn town() -> World {
        let mut w = World::new(1, BlobStore::default());
        let loose = Some(body_kind::DYNAMIC);
        make(&mut w, 10, "Near box", None, 5.0, loose);
        make(&mut w, 11, "Edge box", None, 80.0, loose);
        make(&mut w, 12, "Past box", None, 100.0, loose);
        make(&mut w, 20, "Town", None, 1_000.0, None);
        make(&mut w, 21, "Near lamp", Some(20), -990.0, loose);
        make(&mut w, 22, "Far lamp", Some(20), 3.0, loose);
        w.settle_apart_anew();
        pe_world::test_util::stand_at(&mut w, 2, &[(ALICE, pos(1.0)), (BOB, pos(1_000.0))], pe_core::Frame(3));
        w.set_frame(pe_core::Frame(4));
        w
    }

    /// Alice's body (30), where she signed to be.
    pub(crate) fn with_body(w: &mut World) {
        pe_world::test_util::register_player(w);
        make(w, 30, "Alice", None, 1.0, None);
        w.insert(id(30), pe_world::components::Player { owner: ALICE, ..Default::default() }).unwrap();
    }

    /// A map with every cell of an ordinary thing's size and the larger ones, but for those named.
    pub(crate) fn without(missing: &[i128], coming: &[i128]) -> Here {
        let mut here = Here::only_from(ORDINARY + 4);
        let whole = Known { state: CellState::Whole { since: pe_core::Frame(1) }, within: true };
        for (x, y, z) in (-8..8).flat_map(|x| (-8..8).flat_map(move |y| (-8..8).map(move |z| (x, y, z)))) {
            here.set(CellKey { level: ORDINARY + 3, c: [x, y, z] }, whole);
        }
        missing.iter().for_each(|x| here.forget(cell(*x), true));
        coming.iter().for_each(|x| here.set(cell(*x), Known { state: CellState::Coming, within: true }));
        here
    }

    fn view(w: &World, who: MemberKey) -> WorldView {
        WorldView::within(w.snapshot(pe_core::Frame(4)), None, who.into())
    }

    fn named(v: &WorldView, ids: &[ObjectId]) -> Vec<String> {
        ids.iter().map(|x| v.info(*x).unwrap().name).collect()
    }

    /// Two players at one place read the same, whatever their machines have besides: the box past Alice's range isn't shown,
    /// though it is here. A group is there by its name, with the lamp near her and never the far one. Red with all that the
    /// machine has.
    #[test]
    fn a_player_reads_what_is_in_their_range() {
        let w = town();
        let v = view(&w, ALICE);
        assert_eq!(named(&v, &v.all()), ["Near box", "Edge box", "Town", "Near lamp"]);
        assert_eq!(named(&v, &v.roots()), ["Near box", "Edge box", "Town"]);
        assert_eq!(named(&v, &v.children(id(20).into())), ["Near lamp"]);
        let bobs = view(&w, BOB);
        assert_eq!(named(&bobs, &bobs.all()), ["Town", "Far lamp"]);
        assert!(!bobs.reach().unwrap().whole(id(20).into()), "another lamp hangs there, and he isn't shown it");
        // Somebody who has yet to sign where they are has nothing.
        assert!(view(&w, MemberKey([3; 32])).all().is_empty());
        // The cell of each, as the world counts it: 32 m wide. Only if asked for.
        let cells = |fields: Option<Vec<String>>| {
            let ids = [10, 11, 21].map(|n| ObjRef(ObjectId::from(id(n)).to_string()));
            let q = Query { select: Some(Selector::Ids(ids.to_vec())), fields, ..Default::default() };
            run(&v, &q, 0).unwrap().0.objects.into_iter().map(|o| o.cell).collect::<Vec<_>>()
        };
        let asked = cells(Some(vec!["cell".into()]));
        assert_eq!(asked, ["-5:0,0,0", "-5:2,0,0", "-5:0,0,0"].map(|c| Some(c.to_string())));
        assert_eq!(cells(None), vec![None; 3]);

        let ids = [10, 12, 22, 99].map(|n| ObjRef(ObjectId::from(id(n)).to_string()));
        let q = Query { select: Some(Selector::Ids(ids.to_vec())), ..Default::default() };
        let (res, _) = run(&v, &q, 0).unwrap();
        assert_eq!(res.objects.len(), 1);
        assert_eq!(res.not_here.iter().map(|n| n.why).collect::<Vec<_>>(), [Away::Elsewhere; 3]);
        let r = v.reach().unwrap();
        assert!(r.whole(id(10).into()) && !r.whole(id(20).into()));
        assert!(!r.loading());
        assert_eq!(r.complete()[0], Within { things_of_m: 1.0, complete_to_m: (2.0 - MARGIN - LARGEST) * 32.0 });
        let is = |m: f64| r.around(id(10).into(), m);
        assert_eq!((is(50.0), is(200.0)), (Is::Here, Is::Elsewhere));
    }

    /// The world refuses what takes along things nobody can know of, and doesn't say which op that was. For the words it's worked
    /// out here: the town that is switched off, not the house that is painted before it. Red with the first one that comes.
    #[test]
    fn what_may_have_more_below_it_is_named() {
        use pe_sim::Component as _;
        use pe_world::components::{Active, Light};
        use pe_world::edit::{Actor, Op, Row, Target, Transaction};
        let mut w = town();
        make(&mut w, 40, "House", None, 5.0, Some(body_kind::STATIC));
        make(&mut w, 42, "Chair", Some(40), 10.0, Some(body_kind::DYNAMIC));
        w.settle_apart_anew();
        let lit = Row { component: Light::ID, instance: 0, bytes: bytemuck::bytes_of(&Light::default()).to_vec() };
        let off = Active { on: 0, ..Active::default() };
        let off = Row { component: Active::ID, instance: 0, bytes: bytemuck::bytes_of(&off).to_vec() };
        let set = |n, row| Op::SetRow { id: Target::Existing(id(n)), row };
        let said = |ops: Vec<Op>| {
            let tx = Transaction {
                actor: Actor::Person,
                label: None,
                preconditions: vec![],
                ops,
                blobs: vec![],
                inline: vec![],
            };
            let op_of = vec![3, 4, 5];
            let e = crate::edit::WorldEdit { tx, blobs: vec![], op_of, undo: false, replaced: vec![], notes: vec![] };
            let f = crate::outcome::map_refusal(&w.snapshot(pe_core::Frame(4)), &e, None, &pe_seams::Reason::MoreBelow);
            (f.op, f.object.map(|o| o.name))
        };
        assert_eq!(
            said(vec![set(10, lit.clone()), set(40, lit.clone()), set(20, off)]),
            (Some(5), Some("Town".to_string()))
        );
        assert_eq!(said(vec![set(10, lit.clone()), set(20, lit)]), (Some(4), Some("Town".to_string())));
        assert_eq!(said(vec![]), (None, None));
    }

    /// A house is whole with every wall, wherever that is asked, and so is a group that never had anything in it. Once a loose
    /// chair stands in the house, nobody knows how many more there are. A car brings its crates along, but one that lies out of
    /// range isn't hers to move. Red without looking at what hangs below, and with the mark alone asked.
    #[test]
    fn what_comes_along_is_whole_where_it_is_in_range() {
        let mut w = town();
        let [loose, fixed] = [body_kind::DYNAMIC, body_kind::STATIC].map(Some);
        make(&mut w, 40, "House", None, 5.0, fixed);
        make(&mut w, 41, "Wall", Some(40), 2.0, fixed);
        make(&mut w, 50, "Never used", None, 5.0, None);
        make(&mut w, 60, "Car", None, 5.0, loose);
        make(&mut w, 61, "Seat", Some(60), 1.0, None);
        make(&mut w, 62, "Near crate", Some(61), 10.0, loose);
        w.settle_apart_anew();
        let whole = |w: &World, n: u128| view(w, ALICE).reach().unwrap().whole(id(n).into());
        for n in [40, 41, 50, 60, 61, 62] {
            assert!(whole(&w, n), "{n}");
        }
        let mut used = w.clone();
        make(&mut w, 42, "Chair", Some(40), 10.0, loose);
        make(&mut w, 63, "Far crate", Some(61), 100.0, loose);
        w.settle_apart_anew();
        assert_eq!([40, 41, 42].map(|n| whole(&w, n)), [false, true, true]);
        assert_eq!([60, 61, 62].map(|n| whole(&w, n)), [false, false, true]);
        let v = view(&w, ALICE);
        let r = v.reach().unwrap();
        // What goes when the house is deleted, or the car, and what stays where it is.
        assert_eq!(
            [40, 41, 42, 50, 61, 62].map(|n| r.by_itself(id(n).into())),
            [true, false, true, true, false, false]
        );
        assert_eq!([20, 21, 40, 42, 63].map(|n| r.lies_in_range(id(n).into())), [false, true, true, true, false]);
        assert_eq!([20, 40, 41, 50, 60].map(|n| r.lets_go(id(n).into())), [true, true, false, false, false]);
        assert_eq!(named(&v, &v.children(id(61).into())), ["Near crate"]);
        // It stood on fixed wheels for a while, and has the mark from then.
        let body = |kind| pe_world::components::RigidBody { kind, ..Default::default() };
        used.insert(id(60), body(body_kind::STATIC)).unwrap();
        used.settle_apart_anew();
        assert!(!whole(&used, 60) && !whole(&used, 61));
        used.insert(id(60), body(body_kind::DYNAMIC)).unwrap();
        assert!(whole(&used, 60) && whole(&used, 61));
    }

    /// A house is copied with all that hangs on it, in a real world, however far away and out of range: the button on its wall works
    /// the copied door, and the crate on a crate on its shelf has the copied shelf in view. Undone, nothing of it is left, and the
    /// house is as it was. A change to what is copied, earlier in the same change, is in the copy. Red with the links left as they
    /// were.
    #[test]
    fn a_copied_house_works_like_the_first_one() {
        use pe_world::edit::{Actor, Transaction};
        use serde_json::{Value as Json, json};
        let mut w = town();
        w.set_member(ALICE, pe_world::perm::EDITOR);
        pe_world::test_util::register_links(&mut w);
        w.register_folders();
        let [loose, fixed] = [body_kind::DYNAMIC, body_kind::STATIC].map(Some);
        make(&mut w, 35, "Yard", None, 3.0, fixed);
        make(&mut w, 40, "House", None, 5.0, fixed);
        make(&mut w, 41, "Button", Some(40), 1.0, None);
        make(&mut w, 42, "Shelf", Some(40), 2.0, None);
        for n in [41, 42] {
            w.insert(id(n), Collider::default()).unwrap();
        }
        make(&mut w, 43, "Door", Some(40), 4.0, loose);
        make(&mut w, 44, "Crate", Some(42), 1.0, loose);
        make(&mut w, 45, "Small crate", Some(44), 1.0, loose);
        make(&mut w, 46, "Far crate", Some(40), 200.0, loose);
        make(&mut w, 47, "Rack", None, 6.0, None);
        w.insert(id(47), pe_world::components::Folder::default()).unwrap();
        make(&mut w, 48, "Hutch", Some(47), 6.0, fixed);
        make(&mut w, 49, "Rabbit", Some(48), 1.0, loose);
        w.settle_apart_anew();
        let draft = |seq| pe_world::Draft {
            author: ALICE,
            line: pe_core::LineId(Hash([7; 32])),
            chain: pe_core::ChainId(Hash([8; 32])),
            seq,
        };
        let see = |s: &Arc<WorldSnapshot>| WorldView::of(s.clone(), None, ALICE.into());
        let done = |s: &Arc<WorldSnapshot>, seq, ops: Json| {
            let tx = serde_json::from_value(json!({ "label": "t", "ops": ops })).unwrap();
            let r = crate::resolve::resolve_tx(&see(s), &tx, &|_| None).unwrap_or_else(|f| panic!("{}", f.message));
            let who = (None, Some(ALICE.into()));
            let e = crate::edit::to_world_built(&r, Actor::Person, s, who, Default::default())
                .unwrap_or_else(|e| panic!("{e:?}"));
            let (o, after) = s.dry_run_state(s.frame(), &draft(seq), &e.tx);
            let pe_seams::Outcome::Applied { created, inverse, .. } = o else { panic!("{o:?}") };
            (created, inverse, r.partial.map(|p| p.message), after)
        };
        let text = |n: u128| ObjectId::from(id(n)).to_string();
        let linked = |n: u128, two: [u128; 2]| json!({"op": "add", "id": text(n), "component": "Links", "fields": {"two": two.map(text)}});
        let ops = json!([linked(41, [43, 10]), linked(45, [42, 44]), linked(43, [41, 43])]);
        let (_, _, _, before) = done(&w.snapshot(pe_core::Frame(4)), 1, ops);

        let copy = |n| json!({"op": "duplicate", "id": text(n), "parent": text(35)});
        let (made, undo, said, after) = done(&before, 2, json!([copy(40)]));
        let names = |s: &WorldSnapshot, made: &[CoreId]| -> Vec<String> {
            made.iter().map(|x| s.info(*x).unwrap().name.unwrap()).collect()
        };
        let whole = ["House", "Button", "Shelf", "Crate", "Small crate", "Door", "Far crate"];
        assert_eq!(names(&after, &made), whole);
        let above: Vec<_> = made.iter().map(|x| after.parent(*x).unwrap()).collect();
        assert_eq!(above, [id(35), made[0], made[0], made[2], made[3], made[0], made[0]]);
        let read = |s: &Arc<WorldSnapshot>, x: CoreId, of: &str, field: &str| {
            see(s).fields(x.into(), of, &ObjRef("parent".into())).unwrap()[field].clone()
        };
        let two = |x| read(&after, x, "Links", "two");
        let ids = |of: [CoreId; 2]| json!(of.map(|x| ObjectId::from(x).to_string()));
        assert_eq!(two(made[1]), ids([made[5], id(10)]), "it works its own door, and the box they share");
        assert_eq!(two(made[4]), ids([made[2], made[3]]));
        assert_eq!(two(made[5]), ids([made[1], made[5]]));
        assert_eq!(two(id(41)), ids([id(43), id(10)]), "the first one is as it was");
        assert_eq!(said, None, "all of it was copied");

        let undo = Transaction::decode(&undo.unwrap()).unwrap();
        let (o, back) = after.dry_run_state(after.frame(), &draft(3), &undo);
        assert!(matches!(o, pe_seams::Outcome::Applied { .. }), "{o:?}");
        assert!(made.iter().all(|x| back.info(*x).is_none()));
        assert_eq!(back.all(), before.all());

        // After a change to what it is linked to or made of, in the same change, and after it was taken out of a folder.
        let set = |n, field, value| json!({"op": "set", "id": text(n), "field": field, "value": value});
        let shelf = set(41, "Links.two", json!([text(42), text(10)]));
        let (made, _, _, after) = done(&before, 4, json!([shelf, copy(40)]));
        assert_eq!(names(&after, &made), whole);
        assert_eq!(read(&after, made[1], "Links", "two"), ids([made[2], id(10)]), "the new link, to its own shelf");
        assert_eq!(read(&after, id(41), "Links", "two"), ids([id(42), id(10)]));
        let (made, _, _, after) = done(&before, 5, json!([set(43, "Body.kind", json!(body_kind::STATIC)), copy(40)]));
        assert_eq!(names(&after, &made), whole);
        assert_eq!(
            [made[5], id(43)].map(|x| read(&after, x, "Body", "kind")),
            [json!(body_kind::STATIC), json!(body_kind::STATIC)]
        );
        let out = json!({"op": "reparent", "id": text(48), "parent": text(35)});
        let (made, _, _, after) = done(&before, 6, json!([out, copy(48)]));
        assert_eq!(names(&after, &made), ["Hutch", "Rabbit"]);
        assert_eq!(
            [made[0], made[1], id(48), id(49)].map(|x| after.parent(x).unwrap()),
            [id(35), made[0], id(35), id(48)]
        );
    }

    /// Which fields hold links, and which links an edit can point elsewhere: not those of a script's earlier version, and none to
    /// something that is gone. Red with every registered component read.
    #[test]
    fn links_of_an_outdated_script_are_left_out() {
        let mut w = town();
        pe_world::test_util::register_links(&mut w);
        pe_world::test_util::outdated_link(&mut w, id(21), id(10));
        let v = WorldView::new(w.snapshot(pe_core::Frame(4)), None);
        assert_eq!(v.links(id(21).into()), []);
        assert!(["Links.two", "Links@engine.to"].iter().all(|f| v.is_link(f)));
        assert!(!["Links.other", "Body.kind", "Name", "None.to"].iter().any(|f| v.is_link(f)));
    }

    /// What is on its way is told as that, and nothing in it is shown before all of it is here.
    #[test]
    fn a_cell_on_its_way_is_told() {
        let mut w = town();
        w.set_here(without(&[-2], &[2]));
        let v = view(&w, ALICE);
        assert_eq!(named(&v, &v.all()), ["Near box", "Town", "Near lamp"]);
        let r = v.reach().unwrap();
        assert_eq!(r.object(id(11).into()), Is::Arriving);
        assert_eq!(r.object(id(12).into()), Is::Elsewhere, "past the range");
        assert!(r.loading());
        assert_eq!(r.complete()[0].complete_to_m, (1.0 - MARGIN - LARGEST) * 32.0, "one cell on every side of hers");
        let is = |m: f64| r.around(id(10).into(), m);
        assert_eq!((is(20.0), is(64.0)), (Is::Here, Is::Arriving));
    }

    /// Every player holds the whole domain: an agent and a panel are shown all of it, also what is out of range, and while the map of cells doesn't have
    /// everything as right. Red with what is in range alone, and with the map asked whether all is here: it isn't said so where there is a range.
    #[test]
    fn everybody_is_shown_the_whole_domain() {
        let mut w = town();
        for here in [w.here().clone(), without(&[-2], &[2])] {
            w.set_here(here);
            let v = WorldView::of(w.snapshot(pe_core::Frame(4)), None, ALICE.into());
            assert!(v.reach().is_none());
            assert_eq!(named(&v, &v.all()), ["Near box", "Edge box", "Past box", "Town", "Near lamp", "Far lamp"]);
            assert_eq!(named(&v, &v.children(id(20).into())), ["Near lamp", "Far lamp"]);
        }
    }

    /// With the whole world here and in everybody's range there is no part, and nothing is worked out.
    #[test]
    fn a_whole_world_has_no_part() {
        let mut w = World::new(1, BlobStore::default());
        w.set_member(ALICE, 0);
        assert!(Part::within(&w.snapshot(pe_core::Frame(0)), Some(ALICE)).is_none());
        w.set_here(Here::only_from(ORDINARY));
        assert!(Part::within(&w.snapshot(pe_core::Frame(0)), Some(ALICE)).is_some(), "not all is here");
    }
}
