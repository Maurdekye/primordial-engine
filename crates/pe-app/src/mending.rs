//! (Regions, step 3c, repair by cell; divergence.md 4.5h) Two players computed the same actions and state other hashes for the places
//! both have: which cells it is, and whose are right.
//!
//! - **From the largest cubes down.** The other is asked for the hashes of the cubes around this player ([`Mend`]). Where theirs is as
//!   it is here, nothing below is looked at; where it isn't, the cell itself and the eight cubes in it are next, down to the cells
//!   that differ. So it costs a few questions, however much lies around, and the rest of the world notices nothing.
//! - **A place that one of the two has by a link alone** (for a script) lies far from them: nobody would come to it that way, as neither is sure of the
//!   cubes around it. So those that both have are asked for one by one ([`linked`]). Whoever is there counts there, and not whoever only has a link to it;
//!   where nobody is, those who are linked do (case 46, `l46-968a`: nothing ever put such a place right).
//! - **Whose counts** goes by today's rule (4.3), but for each cell and among those who are present there: the more of a kind. Where as many
//!   stand against each other nobody outranks the other, and a fixed rule decides ([`pe_seams::tie`]): no player is ever asked. But whoever goes on after a time in which they were too slow, with a version of their own, has no word
//!   against somebody who had the cell all along ([`later`]): who was where is signed, so nobody has to be asked. Else an old state
//!   could win over a newer one. That is so for [`NO_WORD`] after they went on, and not for anything that differs later: nobody
//!   outranks another for good (@chunks-reviewer).
//!
//! It holds no world and sends nothing: `crate::walking` does.

use std::collections::{BTreeMap, BTreeSet};

use pe_seams::presence::Presences;
use pe_seams::presence::walking::{CellAsk, Says, Zone};
use pe_seams::{CellKey, Frame, Hash, MemberKey};

/// The most cubes asked for at once. A world that differs everywhere isn't looked through to its last grain.
const MOST: usize = 256;
/// The most cells that are found.
const FOUND: usize = 512;
/// How long whoever went on with a version of their own has no word, in seconds: long enough for that version to be found and compared.
const NO_WORD: u64 = 120;
/// How many levels higher it begins: at most 27 cubes of eight cells on a side hold the widest zone there is.
const UP: i32 = 3;

/// A search for the cells in which two differ.
#[derive(Clone, Debug)]
pub struct Mend {
    pub other: MemberKey,
    pub zone: Zone,
    /// The places both have, one of them by a link alone.
    linked: Vec<CellKey>,
    /// What is asked for now.
    open: Vec<CellAsk>,
    /// Cells that differ, each alone, with the other's hash.
    found: BTreeMap<CellKey, Hash>,
    /// Some cubes weren't looked at any more, or the other couldn't say.
    pub partly: bool,
    /// Where nothing differs in what is looked at now, all there is comes next: the other may have something where this machine has nothing.
    then_all: bool,
    /// With what it began, for two who are both everywhere.
    all: Option<BTreeSet<CellKey>>,
}

/// The eight cubes in `c`.
fn eight(c: &CellKey) -> impl Iterator<Item = CellKey> + use<> {
    let c = *c;
    (0..8).filter_map(move |n| pe_seams::cubes::cube_at(&c, n))
}

impl Mend {
    /// Looks for them in all of the zone's cells up to `level`, and in those that are [`linked`]. It begins with the few larger cubes that hold the first.
    pub fn new(other: MemberKey, zone: Zone, level: i32, linked: Vec<CellKey>) -> Mend {
        let up = |c: CellKey| CellKey { level: c.level + UP, c: c.c.map(|v| v >> UP) };
        let tops: BTreeSet<CellKey> = zone.on(level).into_iter().map(up).collect();
        let alone = linked.iter().map(|&cell| CellAsk { cell, within: false, have: None });
        let open = tops.into_iter().map(|cell| CellAsk { cell, within: true, have: None }).chain(alone).collect();
        Mend { other, zone, linked, open, found: BTreeMap::new(), partly: false, all: None, then_all: false }
    }

    /// Looks for them everywhere, for two who are both everywhere. It begins with the large cubes around those in which this machine has anything, `tops`, and not with the one that
    /// holds everything: that is far above them, and each level is a question of its own.
    pub fn everywhere(other: MemberKey, tops: impl IntoIterator<Item = CellKey>) -> Mend {
        let up = |c: CellKey| CellKey { level: c.level + UP, c: c.c.map(|v| v >> UP) };
        Mend::through(other, tops.into_iter().map(up).collect())
    }

    fn through(other: MemberKey, tops: BTreeSet<CellKey>) -> Mend {
        let open = tops.iter().map(|&cell| CellAsk { cell, within: true, have: None }).collect();
        let (zone, all) = (Zone::all(), Some(tops));
        Mend { other, zone, linked: Vec::new(), open, found: BTreeMap::new(), partly: false, all, then_all: true }
    }

    /// The same from its beginning.
    pub fn anew(&self, level: i32) -> Mend {
        match &self.all {
            Some(tops) => Mend::through(self.other, tops.clone()),
            None => Mend::new(self.other, self.zone.clone(), level, self.linked.clone()),
        }
    }

    /// What to ask the other for, all of one frame; empty once the search is over.
    pub fn asks(&self) -> &[CellAsk] {
        &self.open
    }

    /// The other's answer to [`Self::asks`]. `mine`: this machine's own hash of the same, as of the same frame. An answer without any
    /// hash (the frame is too old by now) changes nothing: the same is asked for again as of a later one.
    pub fn heard(&mut self, said: &[Says], mine: &dyn Fn(&CellAsk) -> Hash) {
        let none = said.iter().all(|s| matches!(s, Says::NotKept | Says::NotYet));
        if said.len() != self.open.len() || none {
            return;
        }
        let mut next: Vec<CellAsk> = Vec::new();
        for (ask, says) in std::mem::take(&mut self.open).into_iter().zip(said) {
            let differs = match says {
                Says::Here(theirs) => *theirs != mine(&ask),
                Says::Same => false,
                // Something in it is missing there. The rest of it can be compared.
                Says::NotWhole | Says::Older(_) | Says::Guess(_) => true,
                Says::NotKept | Says::NotYet | Says::NoRoom | Says::TooMuch => {
                    next.push(ask);
                    continue;
                }
            };
            if !differs {
                continue;
            }
            if !ask.within {
                match says {
                    Says::Here(theirs) => drop(self.found.insert(ask.cell, *theirs)),
                    _ => self.partly = true,
                }
                continue;
            }
            next.push(CellAsk { within: false, ..ask });
            let smaller = eight(&ask.cell).filter(|c| self.zone.meets(c));
            next.extend(smaller.map(|cell| CellAsk { cell, within: true, have: None }));
        }
        // One with a link that had no answer yet, and that the search has come to from above meanwhile. The other refuses a message that names a place twice.
        let mut named = BTreeSet::new();
        next.retain(|a| named.insert((a.cell, a.within)));
        if next.len() > MOST || self.found.len() > FOUND {
            // The largest first: a small one may differ only because of them. But before all those with a link, which nothing else leads to.
            let by_link = |a: &CellAsk| !a.within && self.linked.contains(&a.cell);
            next.sort_by_key(|a| (!by_link(a), std::cmp::Reverse(a.cell.level), a.cell, a.within));
            next.truncate(if self.found.len() > FOUND { 0 } else { MOST });
            self.partly = true;
        }
        if next.is_empty() && self.found.is_empty() && std::mem::take(&mut self.then_all) {
            // Not as the one cube that holds everything: that is how somebody asks for the whole domain.
            let largest = eight(&pe_seams::cubes::EVERYTHING);
            next.extend(largest.map(|cell| CellAsk { cell, within: true, have: None }));
        }
        self.open = next;
    }

    /// The cells that differ, each with the other's hash.
    pub fn found(&self) -> &BTreeMap<CellKey, Hash> {
        &self.found
    }

    pub fn is_over(&self) -> bool {
        self.open.is_empty()
    }
}

/// The places that `me` and `other` both have, and one of them only by a link, the largest first. They are few: nobody has more than [`pe_seams::presence::MOST_LINKS`].
pub fn linked(all: &Presences, me: &MemberKey, other: &MemberKey) -> Vec<CellKey> {
    let far = |c: &CellKey| [me, other].iter().any(|m| all.present(m, c).is_none());
    let both = |c: &CellKey| [me, other].iter().all(|m| all.has(m, c));
    let cells: BTreeSet<CellKey> =
        all.links(me).chain(all.links(other)).map(|(c, _)| c).filter(|c| both(c) && far(c)).collect();
    cells.into_iter().rev().collect()
}

/// Whose word on `cell` doesn't count among `who`: whoever has it only by a link, if anybody is there.
pub fn only_linked<'a>(
    all: &Presences,
    cell: &CellKey,
    who: impl Iterator<Item = &'a MemberKey>,
) -> BTreeSet<MemberKey> {
    let (there, linked): (BTreeSet<MemberKey>, _) = who.partition(|m| all.present(m, cell).is_some());
    if there.is_empty() { BTreeSet::new() } else { linked }
}

/// Whose version of a cell counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Whose {
    /// It is as this machine has it.
    Mine,
    /// It is as this one has it, and so it is to be taken from them.
    Theirs(MemberKey),
}

/// What became of a cell that two have differently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub whose: Whose,
    /// As many had it one way as another, so the rule for that decided.
    pub tied: bool,
}

/// Of those who have a cell, each with since when without a break: whose word doesn't count, since they `went_on` there after a gap and
/// somebody else had it before that (@engine-architect). `at`: the frame their words are about.
pub fn later(
    since: &[(MemberKey, Frame)],
    (at, hz): (Frame, u32),
    went_on: impl Fn(&MemberKey, Frame) -> bool,
) -> BTreeSet<MemberKey> {
    let lately = |f: Frame| at.0 <= f.0.saturating_add(NO_WORD * u64::from(hz));
    let first = since.iter().map(|(_, f)| *f).min();
    since.iter().filter(|(m, f)| Some(*f) > first && lately(*f) && went_on(m, *f)).map(|(m, _)| *m).collect()
}

/// What everybody present in a cell has said of it, all as of one frame: whose version counts. `mine` is this machine's hash, if its word
/// counts. `None` if nobody's does.
pub fn verdict(mine: Option<Hash>, others: &BTreeMap<MemberKey, Hash>) -> Option<Verdict> {
    let mut sides: BTreeMap<Hash, Vec<MemberKey>> = BTreeMap::new();
    others.iter().for_each(|(m, h)| sides.entry(*h).or_default().push(*m));
    mine.into_iter().for_each(|h| _ = sides.entry(h).or_default());
    let many = |h: &Hash, m: &[MemberKey]| m.len() + usize::from(mine == Some(*h));
    let most = sides.iter().map(|(h, m)| many(h, m)).max()?;
    let leading: Vec<Hash> = sides.iter().filter(|(h, m)| many(h, m) == most).map(|(h, _)| *h).collect();
    let counts = pe_seams::tie::counts(leading.iter().copied())?;
    let whose = match sides[&counts].first() {
        _ if mine == Some(counts) => Whose::Mine,
        Some(m) => Whose::Theirs(*m),
        None => return None,
    };
    Some(Verdict { whose, tied: leading.len() > 1 })
}

#[cfg(test)]
mod tests {
    use pe_seams::Pos;
    use pe_seams::presence::{Centres, ORDINARY};

    use super::*;

    fn cell(level: i32, x: i128) -> CellKey {
        CellKey { level, c: [x, 0, 0] }
    }

    fn zone() -> Zone {
        Zone { centres: Centres::of(Pos::ORIGIN, ORDINARY - 6).expect("a place"), cells: 3 }
    }

    /// A machine's world: what lies in some cells. A cube's hash is over those in it that are in the zone.
    fn hash(world: &BTreeMap<CellKey, u8>, ask: &CellAsk) -> Hash {
        let z = zone();
        let lies_in = |c: &CellKey| {
            let up = ask.cell.level - c.level;
            up >= 0 && (0..3).all(|a| c.c[a] >> up == ask.cell.c[a])
        };
        let mut h = pe_seams::Hasher::new("mending.test");
        for (c, v) in world.iter().filter(|(c, _)| **c == ask.cell || ask.within && lies_in(c) && z.holds(c)) {
            h.write(&c.level.to_le_bytes()).write(&c.c[0].to_le_bytes()).write_u8(*v);
        }
        h.finish()
    }

    /// A place far away that one of the two is only linked to is found though the other can say nothing of the cubes here. Red if it isn't asked for by itself.
    #[test]
    fn a_place_with_a_link_is_asked_for_by_itself() {
        let far = [cell(ORDINARY - 6, 5_000), cell(ORDINARY - 6, 5_001)];
        let mine: BTreeMap<CellKey, u8> = [(far[0], 1), (far[1], 1), (cell(ORDINARY, 1), 1)].into();
        let mut theirs = mine.clone();
        theirs.insert(far[0], 2);
        let mut m = Mend::new(MemberKey([2; 32]), zone(), ORDINARY, far.to_vec());
        for _ in 0..20 {
            let says = |a: &CellAsk| if a.within { Says::NotWhole } else { Says::Here(hash(&theirs, a)) };
            let said: Vec<Says> = m.asks().iter().map(says).collect();
            assert!(said.len() <= MOST);
            m.heard(&said, &|a| hash(&mine, a));
        }
        assert_eq!(m.found().keys().copied().collect::<Vec<_>>(), [far[0]]);
        assert!(m.anew(ORDINARY).asks().iter().any(|a| a.cell == far[0]));
    }

    /// A place with a link that has no answer for some rounds, while the search comes to it from above: it is asked for once in each. Red without that, and the other refuses the whole message.
    #[test]
    fn a_place_is_asked_for_once_in_a_round() {
        let near = cell(ORDINARY, 1);
        let mine: BTreeMap<CellKey, u8> = [(near, 1)].into();
        let theirs: BTreeMap<CellKey, u8> = [(near, 2)].into();
        let mut m = Mend::new(MemberKey([2; 32]), zone(), ORDINARY, vec![near]);
        let mut both = false;
        for round in 0..20 {
            let asks: Vec<CellAsk> = m.asks().to_vec();
            let once: BTreeSet<(CellKey, bool)> = asks.iter().map(|a| (a.cell, a.within)).collect();
            assert_eq!(once.len(), asks.len(), "round {round}: {asks:?}");
            let waits = round < 10;
            both |= waits && once.contains(&(near, true));
            let says = |a: &CellAsk| match waits && !a.within && a.cell == near {
                true => Says::NotYet,
                false => Says::Here(hash(&theirs, a)),
            };
            let said: Vec<Says> = asks.iter().map(says).collect();
            m.heard(&said, &|a| hash(&mine, a));
        }
        assert!(both, "it came to it from above while it had no answer");
        assert_eq!(m.found().keys().copied().collect::<Vec<_>>(), [near]);
    }

    /// Two who are everywhere differ far from each other, and one has something where the other has nothing: both are found, the second only once nothing else differs. Red without the last look at
    /// all there is.
    #[test]
    fn what_differs_anywhere_is_found_between_two_who_are_everywhere() {
        let hash = |world: &BTreeMap<CellKey, u8>, ask: &CellAsk| {
            let lies_in = |c: &CellKey| ask.within && pe_seams::cubes::octant_of(&ask.cell, c).is_some();
            let mut h = pe_seams::Hasher::new("mending.test");
            for (c, v) in world.iter().filter(|(c, _)| **c == ask.cell || lies_in(c)) {
                h.write(&c.level.to_le_bytes()).write(&c.c[0].to_le_bytes()).write_u8(*v);
            }
            h.finish()
        };
        let mine: BTreeMap<CellKey, u8> = [-90_000, 3, 70_000].map(|x| (cell(ORDINARY, x), 1)).into();
        let top = pe_world::walk::ALL_FROM - 1;
        let tops = || mine.keys().map(|c| CellKey { level: top, c: c.c.map(|v| v >> (top - c.level)) });
        for (x, v, most) in [(70_000, 2, 20), (-5_000_000_000, 1, 90)] {
            let mut theirs = mine.clone();
            theirs.insert(cell(ORDINARY, x), v);
            let mut m = Mend::everywhere(MemberKey([2; 32]), tops());
            let mut rounds = 0;
            while !m.is_over() {
                rounds += 1;
                assert!(rounds < most && m.asks() != [CellAsk::ALL], "{x}: {:?}", m.asks());
                let said: Vec<Says> = m.asks().iter().map(|a| Says::Here(hash(&theirs, a))).collect();
                m.heard(&said, &|a| hash(&mine, a));
            }
            assert_eq!(m.found().keys().copied().collect::<Vec<_>>(), [cell(ORDINARY, x)]);
        }
    }

    /// Two cells differ among many, one of them in the other's cube: both are found, and nothing else, with a few dozen hashes asked
    /// for instead of all. A question whose frame is gone by then is asked again.
    #[test]
    fn the_cells_that_differ_are_found_from_the_largest_down() {
        let mut mine: BTreeMap<CellKey, u8> = BTreeMap::new();
        for level in ORDINARY - 6..=ORDINARY {
            mine.extend((-3..=3).map(|x| (cell(level, x), 1)));
        }
        let mut theirs = mine.clone();
        let (large, small) = (cell(ORDINARY, 1), cell(ORDINARY - 6, 2));
        theirs.insert(large, 2);
        theirs.remove(&small);
        let mut m = Mend::new(MemberKey([2; 32]), zone(), ORDINARY, Vec::new());
        assert!(m.asks().len() <= 27);
        let (mut asked, mut rounds) = (0, 0);
        while !m.is_over() {
            rounds += 1;
            assert!(rounds < 20);
            if rounds == 3 {
                let before = m.asks().to_vec();
                m.heard(&vec![Says::NotKept; before.len()], &|_| panic!("nothing to compare"));
                assert_eq!(m.asks(), before);
            }
            asked += m.asks().len();
            let said: Vec<Says> = m.asks().iter().map(|a| Says::Here(hash(&theirs, a))).collect();
            m.heard(&said, &|a| hash(&mine, a));
        }
        assert_eq!(
            m.found().keys().copied().collect::<Vec<_>>(),
            BTreeSet::from([small, large]).into_iter().collect::<Vec<_>>()
        );
        assert!(!m.partly);
        println!("{asked} hashes in {rounds} rounds");
        assert!(asked < 300, "{asked}");
        // Where they lack something, the rest is compared all the same.
        let mut some = mine.clone();
        some.insert(cell(ORDINARY - 1, 2), 2);
        let mut m = Mend::new(MemberKey([2; 32]), zone(), ORDINARY, Vec::new());
        while !m.is_over() {
            let lacks =
                |a: &CellAsk| if a.cell == cell(ORDINARY, 1) { Says::NotWhole } else { Says::Here(hash(&some, a)) };
            let said: Vec<Says> = m.asks().iter().map(lacks).collect();
            m.heard(&said, &|a| hash(&mine, a));
        }
        assert_eq!(m.found().keys().copied().collect::<Vec<_>>(), [cell(ORDINARY - 1, 2)]);
        assert!(m.partly);
    }

    /// The more of a kind count, and of as many the lower hash. Red with whoever comes first by key.
    #[test]
    fn the_more_of_a_kind_are_right() {
        let h = |n: u8| Hash([n; 32]);
        let k = |n: u8| MemberKey([n; 32]);
        let of = |v: &[(u8, u8)]| v.iter().map(|(m, x)| (k(*m), h(*x))).collect::<BTreeMap<_, _>>();
        let mine = |tied| Some(Verdict { whose: Whose::Mine, tied });
        let theirs = |n, tied| Some(Verdict { whose: Whose::Theirs(k(n)), tied });
        assert_eq!(verdict(Some(h(5)), &of(&[(2, 2), (3, 5)])), mine(false));
        assert_eq!(verdict(Some(h(1)), &of(&[(2, 2), (3, 2)])), theirs(2, false));
        assert_eq!(verdict(Some(h(1)), &of(&[(2, 2), (3, 3), (4, 3)])), theirs(3, false));
        // One against one, three ways, and two against two beside one alone, who had the lowest.
        assert_eq!(verdict(Some(h(1)), &of(&[(2, 2)])), mine(true));
        assert_eq!(verdict(Some(h(3)), &of(&[(2, 2)])), theirs(2, true));
        assert_eq!(verdict(Some(h(3)), &of(&[(2, 4), (4, 2)])), theirs(4, true));
        assert_eq!(verdict(Some(h(1)), &of(&[(2, 3), (3, 3), (4, 2), (5, 2)])), theirs(4, true));
        // Where this machine's word doesn't count, one is enough.
        assert_eq!(verdict(None, &of(&[(2, 2)])), theirs(2, false));
        assert_eq!(verdict(None, &of(&[(2, 3), (3, 2)])), theirs(3, true));
        assert_eq!((verdict(None, &of(&[])), verdict(Some(h(1)), &of(&[]))), (None, mine(false)));
    }

    /// Everybody who hears the same words comes to the same version, whoever they are: one against one, and two against two.
    /// Red with each one's own counting in a tie, or the other's.
    #[test]
    fn all_sides_of_a_tie_come_to_the_same() {
        let k = |n: u8| MemberKey([n; 32]);
        for has in [vec![7u8, 4], vec![4, 7], vec![7, 4, 4, 7], vec![4, 7, 4, 7], vec![9, 7, 7, 4, 4]] {
            let all: Vec<(MemberKey, Hash)> = (1..).zip(&has).map(|(n, h)| (k(n), Hash([*h; 32]))).collect();
            for (me, mine) in &all {
                let others = all.iter().filter(|(m, _)| m != me).copied().collect::<BTreeMap<_, _>>();
                let v = verdict(Some(*mine), &others).expect("somebody's counts");
                let then = match v.whose {
                    Whose::Mine => *mine,
                    Whose::Theirs(m) => others[&m],
                };
                assert_eq!((then, v.tied), (Hash([4; 32]), true), "{has:?}");
            }
        }
    }

    /// Whoever went on with their own version has no word against somebody who had the cell before that, whoever else did the same.
    /// Among those who only came there one after the other, everybody has.
    #[test]
    fn whoever_went_on_has_no_word_against_whoever_was_there() {
        let k = |n: u8| MemberKey([n; 32]);
        let went = |m: &MemberKey, f: Frame| *m == k(1) && f == Frame(500) || *m == k(3) && f == Frame(300);
        let at = |at: u64, v: &[(u8, u64)]| {
            later(&v.iter().map(|(m, f)| (k(*m), Frame(*f))).collect::<Vec<_>>(), (Frame(at), 60), went)
        };
        let of = |v: &[(u8, u64)]| at(700, v);
        assert_eq!(of(&[(1, 500), (2, 100)]), [k(1)].into());
        assert_eq!(of(&[(1, 500), (2, 100), (3, 300)]), [k(1), k(3)].into());
        assert_eq!(of(&[(1, 500), (3, 300)]), [k(1)].into(), "the one who went on earlier has had it since");
        assert_eq!(of(&[(1, 500), (2, 600)]), BTreeSet::new(), "somebody who came later had it from them");
        assert_eq!(of(&[(2, 100), (4, 400)]), BTreeSet::new());
        // Two minutes later what differs is something else.
        let v = [(1, 500), (2, 100)];
        assert_eq!((at(500 + 120 * 60, &v), at(501 + 120 * 60, &v)), ([k(1)].into(), BTreeSet::new()));
    }
}
