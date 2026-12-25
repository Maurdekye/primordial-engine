//! What a saved domain remembers of its piles: which things touch, and all that the physics knows of their contacts, so
//! that a pile opens as it was saved and doesn't settle, lean or wake (@vdw-physics' measurements, 2026-12-23).
//!
//! The physics' own part ([`Pile::bytes`]) is closed here: pe-physics writes it, and checks it as the domain opens. It
//! names a thing only by its place in the pile's two lists, so a pile can be told in any numbers.

use std::collections::{BTreeMap, BTreeSet};

use pe_core::ObjectId;

use crate::content::Rd;

/// Things that touch, directly or through each other, without what doesn't move.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pile {
    /// The things in it, in the physics' order: their numbers in a home's file, their places among a content's items.
    pub members: Vec<u64>,
    /// What doesn't move and touches them, in the physics' order.
    pub on: Vec<On>,
    /// The contacts, the joints and whether it sleeps, as pe-physics wrote them.
    pub bytes: Vec<u8>,
}

/// Something a pile stands on or leans against.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum On {
    Thing(u64),
    /// One of the domain's scenery, which no save holds, by its place in [`crate::preset::home::scenery_ids`].
    Scenery(u8),
}

/// A pile in a running domain, by its things' ids there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rows {
    pub members: Vec<ObjectId>,
    pub on: Vec<ObjectId>,
    pub bytes: Vec<u8>,
}

/// What became of a running domain's piles since its last save.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Since {
    /// `rows` are all the piles there are, whatever the file has.
    pub all: bool,
    /// Things whose pile, as last saved, is so no more.
    pub gone: Vec<ObjectId>,
    /// The piles that are new or changed.
    pub rows: Vec<Rows>,
}

/// How the bytes tell a scenery's place from a thing's number.
const SCENERY: u64 = 1 << 63;

impl Pile {
    /// The least of its members, by which it is known: two piles never share one.
    pub fn least(&self) -> Option<u64> {
        self.members.iter().min().copied()
    }

    /// The same pile with each thing under the number `to` gives; `None` if one has none.
    pub fn renumbered(&self, to: impl Fn(u64) -> Option<u64>) -> Option<Pile> {
        let members = self.members.iter().map(|&n| to(n)).collect::<Option<_>>()?;
        let on = self.on.iter().map(|o| match *o {
            On::Thing(n) => to(n).map(On::Thing),
            scenery => Some(scenery),
        });
        Some(Pile { members, on: on.collect::<Option<_>>()?, bytes: self.bytes.clone() })
    }

    /// How long [`Pile::encode_into`] makes it.
    pub(crate) fn size(&self) -> usize {
        24 + 8 * (self.members.len() + self.on.len()) + self.bytes.len()
    }

    pub(crate) fn encode_into(&self, w: &mut Vec<u8>) {
        w.extend_from_slice(&(self.members.len() as u64).to_le_bytes());
        self.members.iter().for_each(|n| w.extend_from_slice(&n.to_le_bytes()));
        w.extend_from_slice(&(self.on.len() as u64).to_le_bytes());
        for o in &self.on {
            let n = match *o {
                On::Thing(n) => n,
                On::Scenery(k) => SCENERY | u64::from(k),
            };
            w.extend_from_slice(&n.to_le_bytes());
        }
        w.extend_from_slice(&(self.bytes.len() as u64).to_le_bytes());
        w.extend_from_slice(&self.bytes);
    }

    /// Reads one; `None` for bytes that are none. One without a member is none.
    pub(crate) fn decode_from(r: &mut Rd) -> Option<Pile> {
        let mut numbers = || -> Option<Vec<u64>> {
            let n = r.count(r.0.len() / 8)?;
            (0..n).map(|_| Some(u64::from_le_bytes(r.take(8)?.try_into().ok()?))).collect()
        };
        let members = numbers()?;
        let on = numbers()?.into_iter().map(|n| match n & SCENERY {
            0 => Some(On::Thing(n)),
            _ => u8::try_from(n & !SCENERY).ok().map(On::Scenery),
        });
        let on = on.collect::<Option<_>>()?;
        let n = r.count(r.0.len())?;
        let bytes = r.take(n)?.to_vec();
        (!members.is_empty()).then_some(Pile { members, on, bytes })
    }
}

/// `piles` with only those that can be: a damaged or made-up file can have a thing in two of them, or twice in one, and
/// then none of those counts.
pub(crate) fn apart(piles: Vec<Pile>) -> Vec<Pile> {
    let mut seen: BTreeMap<u64, usize> = BTreeMap::new();
    let mut bad = BTreeSet::new();
    for (k, p) in piles.iter().enumerate() {
        for &m in &p.members {
            if let Some(other) = seen.insert(m, k) {
                bad.extend([other, k]);
            }
        }
    }
    piles.into_iter().enumerate().filter(|(k, _)| !bad.contains(k)).map(|(_, p)| p).collect()
}

/// Some piles in a row, as a content's section holds them.
pub(crate) fn encode(piles: &[Pile]) -> Vec<u8> {
    let mut w = (piles.len() as u64).to_le_bytes().to_vec();
    piles.iter().for_each(|p| p.encode_into(&mut w));
    w
}

/// Reads [`encode`]'s bytes; `None` unless they are all of it.
pub(crate) fn decode(bytes: &[u8]) -> Option<Vec<Pile>> {
    let mut r = Rd(bytes);
    let n = r.count(bytes.len())?;
    let piles = (0..n).map(|_| Pile::decode_from(&mut r)).collect::<Option<_>>()?;
    r.0.is_empty().then_some(piles)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pile(members: &[u64], on: &[On]) -> Pile {
        Pile { members: members.to_vec(), on: on.to_vec(), bytes: vec![9; 5] }
    }

    #[test]
    fn piles_read_back_and_cut_ones_don_t() {
        let all = vec![pile(&[4, 2], &[On::Scenery(0), On::Thing(7)]), pile(&[3], &[])];
        let b = encode(&all);
        assert_eq!(b.len(), 8 + all.iter().map(Pile::size).sum::<usize>());
        assert_eq!(decode(&b), Some(all.clone()));
        assert!((0..b.len()).all(|n| decode(&b[..n]).is_none()));
        assert!(decode(&[&b[..], &[0]].concat()).is_none());
        assert!(decode(&encode(&[pile(&[], &[On::Scenery(0)])])).is_none(), "nothing in it");
        assert_eq!(all[0].least(), Some(2));
        let up = all[0].renumbered(|n| (n < 7).then_some(n + 1));
        assert_eq!(up, None, "what it stands on is gone");
        assert_eq!(all[1].renumbered(|n| Some(n + 1)).unwrap().members, [4]);
    }

    #[test]
    fn a_thing_in_two_piles_costs_both() {
        let ok = pile(&[5, 6], &[On::Thing(1)]);
        assert_eq!(apart(vec![pile(&[1, 2], &[]), ok.clone(), pile(&[2, 3], &[]), pile(&[8, 8], &[])]), [ok]);
    }
}
