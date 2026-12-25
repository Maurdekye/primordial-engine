//! (Regions, step 4; divergence.md 4.5k) What a return came to is compared once with whoever else worked it out, cell by cell, as of the frame
//! it went in at. Afterwards two members compare only the places that both have (agreement.md 3b): if something had rolled from one's place
//! into the other's while they were apart, nobody would ever notice two small worlds that disagree about it.
//!
//! - **Each asks the others,** and they say "not yet" until theirs is in. Whoever put it in as of another frame has nothing to compare.
//! - **Nothing is changed here.** Where both have the place their statements don't fit either, and that repairs it. Where only one has it, theirs
//!   counts from then on, for everybody. That it isn't what this machine worked out is said, with the cells, since one of the two
//!   computes wrongly.

use std::collections::{BTreeMap, BTreeSet};

use pe_seams::presence::{read_varint, write_varint};
use pe_seams::statement::Short;

use super::*;

/// How many results are kept for the others to compare with.
const KEPT: usize = 8;
/// How long it is tried to compare with somebody, and how often they are asked.
const WITHIN: Duration = Duration::from_secs(180);
const EVERY: Duration = Duration::from_secs(5);
/// How many cells are named.
const NAMED: usize = 4;

/// What was worked out: by the frame it is as of, the cells with the hash of what lies in each.
type Worked = BTreeMap<CellKey, Short>;

#[derive(Default)]
pub(super) struct Alike {
    mine: BTreeMap<Frame, Worked>,
    /// With whom each is still to be compared: from when on they are asked again, `None` while the answer is under way, and until when.
    to_ask: BTreeMap<(Frame, MemberKey), (Option<HostTime>, HostTime)>,
}

impl Alike {
    /// This machine's is in, as of `at`. `others`: whoever may have worked out the same.
    pub(super) fn is_in(
        &mut self,
        at: Frame,
        worked: BTreeMap<CellKey, Hash>,
        others: BTreeSet<MemberKey>,
        now: HostTime,
    ) {
        if !worked.is_empty() {
            self.to_ask.extend(others.into_iter().map(|m| ((at, m), (Some(now), now.plus(WITHIN)))));
        }
        self.mine.insert(at, worked.into_iter().map(|(c, h)| (c, Short::from(h))).collect());
        while self.mine.len() > KEPT {
            self.mine.pop_first();
        }
    }

    /// Whom to ask now, and for which frame's. Whoever has gone or let the time pass isn't waited for: how many.
    pub(super) fn ask(
        &mut self,
        linked: &[MemberKey],
        now: HostTime,
        mut ask: impl FnMut(MemberKey, Frame) -> bool,
    ) -> usize {
        let before = self.to_ask.len();
        self.to_ask.retain(|(_, m), (_, until)| linked.contains(m) && now < *until);
        let left = before - self.to_ask.len();
        for ((at, m), (next, _)) in &mut self.to_ask {
            if next.is_some_and(|t| now >= t) && ask(*m, *at) {
                *next = None;
            }
        }
        left
    }

    /// `who` hasn't got it; `later`: they may still. Whether it can't be compared with theirs any more.
    pub(super) fn didnt_come(&mut self, who: MemberKey, at: Frame, later: bool, now: HostTime) -> bool {
        match self.to_ask.get_mut(&(at, who)) {
            Some((next, _)) if later => *next = Some(now.plus(EVERY)),
            _ => return self.to_ask.remove(&(at, who)).is_some(),
        }
        false
    }

    /// What `who` worked out came: the cells that came out otherwise there. `None` if it isn't an answer.
    pub(super) fn came(&mut self, who: MemberKey, at: Frame, bytes: &[u8]) -> Option<Vec<CellKey>> {
        self.to_ask.remove(&(at, who))?;
        let theirs = decode(bytes)?;
        let mine = self.mine.get(&at)?;
        Some(mine.iter().filter(|(c, h)| theirs.get(c).is_some_and(|t| t != *h)).map(|(c, _)| *c).collect())
    }

    /// Something is in, and none of it was worked out here: all of it came from somebody who had it in already.
    #[cfg(test)]
    pub(super) fn has_only_fetched(&self) -> bool {
        !self.mine.is_empty() && self.mine.values().all(BTreeMap::is_empty)
    }

    /// What this machine worked out as of `at`, for somebody who asks.
    pub(super) fn give(&self, at: Frame) -> Option<Vec<u8>> {
        self.mine.get(&at).map(encode)
    }
}

pub(super) fn short(who: &MemberKey) -> String {
    who.0[..4].iter().map(|b| format!("{b:02x}")).collect()
}

/// The line about somebody who has no result as of this frame.
pub(super) fn not_compared(who: &MemberKey, at: Frame) -> String {
    format!("regions: what a return came to as of step {} couldn't be compared with {}'s", at.0, short(who))
}

/// The line about cells that came out otherwise.
pub(super) fn line(who: &MemberKey, at: Frame, cells: &[CellKey]) -> String {
    let named: Vec<String> =
        cells.iter().take(NAMED).map(|c| format!("{}:{},{},{}", c.level, c.c[0], c.c[1], c.c[2])).collect();
    let more = if cells.len() > NAMED { " and more" } else { "" };
    format!(
        "regions: a return came out otherwise at {} in {} places as of step {}: {}{more}",
        short(who),
        cells.len(),
        at.0,
        named.join(" ")
    )
}

/// By cell: `level i8 ‖ x, y, z`, each a zigzag LEB128 varint, and the hash's first 16 bytes.
fn encode(all: &Worked) -> Vec<u8> {
    let mut out = Vec::new();
    for (c, h) in all {
        out.push(c.level as i8 as u8);
        c.c.iter().for_each(|v| write_varint(&mut out, *v));
        out.extend_from_slice(&h.0);
    }
    out
}

fn decode(mut b: &[u8]) -> Option<Worked> {
    let mut out = Worked::new();
    while let Some((&level, rest)) = b.split_first() {
        b = rest;
        let c = CellKey {
            level: i32::from(level as i8),
            c: [read_varint(&mut b)?, read_varint(&mut b)?, read_varint(&mut b)?],
        };
        let (hash, rest) = b.split_first_chunk::<16>()?;
        b = rest;
        // In order, and each once.
        if out.last_key_value().is_some_and(|(last, _)| *last >= c) {
            return None;
        }
        out.insert(c, Short(*hash));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);

    fn at(secs: f64) -> HostTime {
        HostTime((secs * 1e9) as i64)
    }

    fn worked(all: &[(i128, u8)]) -> BTreeMap<CellKey, Hash> {
        all.iter().map(|(x, h)| (CellKey { level: -3, c: [*x, -*x, 1 << 90] }, Hash([*h; 32]))).collect()
    }

    fn asked(a: &mut Alike, linked: &[MemberKey], now: f64) -> Vec<(MemberKey, Frame)> {
        let mut out = Vec::new();
        a.ask(linked, at(now), |m, f| {
            out.push((m, f));
            true
        });
        out
    }

    /// Of the cells that both worked out those come out that differ, also where only one of the two has anything; what only one of them worked out
    /// says nothing. Red with only what both found something in compared, or with a cell that one lacks taken for another result.
    #[test]
    fn cells_that_came_out_otherwise_are_found() {
        let (mut a, mut b) = (Alike::default(), Alike::default());
        a.is_in(Frame(90), worked(&[(1, 5), (2, 6), (3, 0), (4, 7), (-9, 8)]), [B].into(), at(0.0));
        b.is_in(Frame(90), worked(&[(1, 5), (2, 9), (3, 4), (5, 7), (-9, 8)]), [A].into(), at(0.0));
        assert_eq!(asked(&mut a, &[B], 0.0), [(B, Frame(90))]);
        assert_eq!(asked(&mut a, &[B], 1.0), [], "it is under way");
        let theirs = b.give(Frame(90)).expect("it is in");
        assert_eq!(b.give(Frame(91)), None, "another frame's");
        let other: Vec<i128> = a.came(B, Frame(90), &theirs).expect("an answer").iter().map(|c| c.c[0]).collect();
        assert_eq!(other, [2, 3]);
        assert_eq!(a.came(B, Frame(90), &theirs), None, "once");
        assert_eq!(asked(&mut a, &[B], 20.0), []);
    }

    /// Whoever isn't there yet is asked again, for three minutes at most; whoever hasn't got it or is gone isn't.
    #[test]
    fn whoever_isn_t_there_yet_is_asked_again() {
        let mut a = Alike::default();
        a.is_in(Frame(90), worked(&[(1, 5)]), [A, B].into(), at(0.0));
        assert_eq!(asked(&mut a, &[A, B], 0.0).len(), 2);
        assert!(a.didnt_come(A, Frame(90), false, at(1.0)) && !a.didnt_come(B, Frame(90), true, at(1.0)));
        assert_eq!(asked(&mut a, &[A, B], 5.9), []);
        assert_eq!(asked(&mut a, &[A, B], 6.1), [(B, Frame(90))]);
        a.didnt_come(B, Frame(90), true, at(170.0));
        assert_eq!(a.ask(&[A, B], at(181.0), |_, _| unreachable!()), 1, "it was never compared with theirs");
        a.is_in(Frame(95), worked(&[(1, 5)]), [B].into(), at(200.0));
        assert_eq!(asked(&mut a, &[A], 200.0), []);
        // Nothing was worked out: nothing to compare. But others learn that it is so.
        a.is_in(Frame(99), worked(&[]), [B].into(), at(200.0));
        assert_eq!((asked(&mut a, &[B], 201.0), a.give(Frame(99))), (vec![], Some(vec![])));
    }

    /// Bytes that aren't in order, or end too early, are no answer.
    #[test]
    fn a_list_goes_over_the_line_and_back() {
        let all: Worked = worked(&[(1, 5), (2, 6), (-9, 8)]).into_iter().map(|(c, h)| (c, Short::from(h))).collect();
        let bytes = encode(&all);
        assert_eq!(decode(&bytes), Some(all));
        assert_eq!(decode(&bytes[..bytes.len() - 1]), None);
        assert_eq!(decode(&[&bytes[..], &bytes[..]].concat()), None);
        assert_eq!(decode(&[]), Some(Worked::new()));
    }
}
