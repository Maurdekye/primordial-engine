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
/// How long it is tried to compare with somebody, and how long nothing that they say counts against what is right here: nobody's word is passed over for good. And how often they are asked.
const WITHIN: Duration = Duration::from_secs(180);
const EVERY: Duration = Duration::from_secs(5);
const EVERY_FIRST: Duration = Duration::from_secs(1);
/// For how long whoever asked and heard "not yet" is taken to be still waiting: they ask again sooner than that ([`EVERY`]).
const WAITS: Duration = Duration::from_secs(12);
/// So long they are asked more often.
const FIRST: Duration = Duration::from_secs(60);
/// How many cells are named.
const NAMED: usize = 4;

/// What was worked out: by the frame it is as of, the cells with the hash of what lies in each.
type Worked = BTreeMap<CellKey, Short>;

/// Somebody who is asked whether their own is in.
#[derive(Clone, Copy, Debug)]
struct Asked {
    /// From when on they are asked again; `None` while the answer is under way.
    next: Option<HostTime>,
    until: HostTime,
    /// They may have worked out the same, and it is compared with theirs. Anybody else is only asked whether theirs is in ([`Alike::may_be_out`]).
    compares: bool,
}

#[derive(Clone, Default)]
pub(super) struct Alike {
    mine: BTreeMap<Frame, Worked>,
    /// Who is still asked for each, whether theirs is in.
    to_ask: BTreeMap<(Frame, MemberKey), Asked>,
    /// Who asked whether this machine's is in and heard "not yet", and until when they are taken to wait for it.
    waiting: BTreeMap<MemberKey, HostTime>,
    /// What of the last one came out otherwise, and at whom. For the log.
    otherwise: BTreeMap<CellKey, BTreeSet<MemberKey>>,
}

impl Alike {
    /// This machine's is in, as of `at`. `others`: whoever may have worked out the same. `all`: whoever else may have one of their own ahead: a return is planned once enough of the others' notes are here, so somebody
    /// whose notes weren't isn't named in it, and in 155 of 522 theirs went in after everybody's who was (@chunks-reviewer).
    pub(super) fn is_in(
        &mut self,
        at: Frame,
        worked: BTreeMap<CellKey, Hash>,
        others: BTreeSet<MemberKey>,
        all: impl IntoIterator<Item = MemberKey>,
        now: HostTime,
    ) {
        let asks = |m, compares| ((at, m), Asked { next: Some(now), until: now.plus(WITHIN), compares });
        self.to_ask.extend(all.into_iter().map(|m| asks(m, false)));
        // Of what wasn't worked out here there is nothing to compare.
        if !worked.is_empty() {
            self.to_ask.extend(others.into_iter().map(|m| asks(m, true)));
        }
        self.otherwise.clear();
        self.mine.insert(at, worked.into_iter().map(|(c, h)| (c, Short::from(h))).collect());
        while self.mine.len() > KEPT {
            self.mine.pop_first();
        }
    }

    /// Whom to ask now, and for which frame's. Whoever has gone or let the time pass isn't waited for: how many of them it was to be compared with.
    pub(super) fn ask(
        &mut self,
        linked: &[MemberKey],
        now: HostTime,
        mut ask: impl FnMut(MemberKey, Frame) -> bool,
    ) -> usize {
        let mut left = 0;
        self.to_ask.retain(|(_, m), a| {
            let stays = linked.contains(m) && now < a.until;
            left += usize::from(!stays && a.compares);
            stays
        });
        for ((at, m), a) in &mut self.to_ask {
            if a.next.is_some_and(|t| now >= t) && ask(*m, *at) {
                a.next = None;
            }
        }
        left
    }

    /// `asker` was told whether this machine's is in: `not_yet`, or that they needn't ask any more.
    pub(super) fn is_told(&mut self, asker: MemberKey, not_yet: bool, now: HostTime) {
        if not_yet {
            self.waiting.insert(asker, now.plus(WAITS));
        } else {
            self.waiting.remove(&asker);
        }
    }

    /// With whom no place is compared yet: whose own may not be in, for as long as they are asked ([`WITHIN`]), and those who are in and wait for this machine's. One question makes both of it, so the two hold back alike. Of
    /// two worlds one of which lacks what the other side did, neither place counts against the other: whoever took one of them would have it from before the return ([`crate::walking::Walking::isnt_one_with`]).
    pub(super) fn not_one_yet(&self, now: HostTime) -> BTreeSet<MemberKey> {
        self.behind(now)
            .into_iter()
            .chain(self.waiting.iter().filter(|(_, until)| now < **until).map(|(m, _)| *m))
            .collect()
    }

    /// Whose own may not be in while this machine's is, whether or not it is compared with theirs: they still have the world of before. For [`WITHIN`] at most.
    pub(super) fn behind(&self, now: HostTime) -> BTreeSet<MemberKey> {
        self.to_ask.iter().filter(|(_, a)| now < a.until).map(|((_, m), _)| *m).collect()
    }

    /// Whether anybody's own may not be in yet, for as long as they are asked at all ([`WITHIN`]).
    pub(super) fn may_be_out(&self) -> bool {
        !self.to_ask.is_empty()
    }

    /// `who` hasn't got it; `later`: they may still. Whether it can't be compared with theirs any more.
    pub(super) fn didnt_come(&mut self, who: MemberKey, at: Frame, later: bool, now: HostTime) -> bool {
        match self.to_ask.get_mut(&(at, who)) {
            Some(a) if later => {
                a.next = Some(now.plus(if now.plus(WITHIN - FIRST) < a.until { EVERY_FIRST } else { EVERY }));
            }
            _ => return self.to_ask.remove(&(at, who)).is_some_and(|a| a.compares),
        }
        false
    }

    /// Theirs is in too, and there is nothing to compare: whether it is so. To be asked before [`Self::came`].
    pub(super) fn is_only_in(&mut self, who: MemberKey, at: Frame) -> bool {
        let is = self.to_ask.get(&(at, who)).is_some_and(|a| !a.compares);
        if is {
            self.to_ask.remove(&(at, who));
        }
        is
    }

    /// What `who` worked out came: the cells that came out otherwise there. `None` if it isn't an answer.
    pub(super) fn came(&mut self, who: MemberKey, at: Frame, bytes: &[u8]) -> Option<Vec<CellKey>> {
        self.to_ask.remove(&(at, who))?;
        let theirs = decode(bytes)?;
        let mine = self.mine.get(&at)?;
        let unlike = mine.iter().filter(|(c, h)| theirs.get(c).is_some_and(|t| t != *h));
        let unlike: Vec<CellKey> = unlike.map(|(c, _)| *c).collect();
        for c in &unlike {
            self.otherwise.entry(*c).or_default().insert(who);
        }
        Some(unlike)
    }

    pub(super) fn otherwise(&self) -> &BTreeMap<CellKey, BTreeSet<MemberKey>> {
        &self.otherwise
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

    /// Whether one is in, as of any frame.
    pub(super) fn has_any(&self) -> bool {
        !self.mine.is_empty()
    }

    /// Whether one of a later frame is in: then none comes as of `at` any more.
    pub(super) fn is_past(&self, at: Frame) -> bool {
        self.mine.last_key_value().is_some_and(|(last, _)| *last > at)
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
        a.is_in(Frame(90), worked(&[(1, 5), (2, 6), (3, 0), (4, 7), (-9, 8)]), [B].into(), [], at(0.0));
        b.is_in(Frame(90), worked(&[(1, 5), (2, 9), (3, 4), (5, 7), (-9, 8)]), [A].into(), [], at(0.0));
        assert_eq!(asked(&mut a, &[B], 0.0), [(B, Frame(90))]);
        assert_eq!(asked(&mut a, &[B], 1.0), [], "it is under way");
        let theirs = b.give(Frame(90)).expect("it is in");
        assert_eq!(b.give(Frame(91)), None, "another frame's");
        let other: Vec<i128> = a.came(B, Frame(90), &theirs).expect("an answer").iter().map(|c| c.c[0]).collect();
        assert_eq!(other, [2, 3]);
        assert_eq!(a.came(B, Frame(90), &theirs), None, "once");
        assert_eq!(asked(&mut a, &[B], 20.0), []);
    }

    /// Whose own isn't in yet isn't one with whoever's is, and both know it by the same question. It ends for both once it is in, or after three minutes, and nobody else is concerned. Red with only the one who asks holding back.
    #[test]
    fn two_are_one_once_both_are_in() {
        let (mut a, mut b) = (Alike::default(), Alike::default());
        let c = MemberKey([3; 32]);
        a.is_in(Frame(90), worked(&[(1, 5)]), [B].into(), [c], at(0.0));
        assert!(!a.didnt_come(c, Frame(90), false, at(0.5)), "they have none");
        assert_eq!((a.not_one_yet(at(1.0)), b.not_one_yet(at(1.0))), ([B].into(), [].into()));
        for now in [1.0, 6.0, 11.0, 40.0] {
            b.is_told(A, true, at(now));
            a.didnt_come(B, Frame(90), true, at(now));
            let still = at(now + 4.0);
            assert_eq!((a.not_one_yet(still), b.not_one_yet(still)), ([B].into(), [A].into()), "{now}");
        }
        let (mut late, waits) = (a.clone(), b.clone());
        // In at both.
        b.is_in(Frame(90), worked(&[(1, 5)]), [A].into(), [], at(41.0));
        b.is_told(A, false, at(42.0));
        a.came(B, Frame(90), &b.give(Frame(90)).expect("it is in")).expect("an answer");
        b.came(A, Frame(90), &a.give(Frame(90)).expect("it is in")).expect("an answer");
        assert_eq!((a.not_one_yet(at(42.0)), b.not_one_yet(at(42.0))), ([].into(), [].into()));
        // Never in.
        assert_eq!(late.not_one_yet(at(179.0)), [B].into());
        late.ask(&[B], at(181.0), |_, _| true);
        assert_eq!((late.not_one_yet(at(180.0)), waits.not_one_yet(at(53.0))), ([].into(), [].into()));
    }

    /// Whoever isn't there yet is asked again, each second in the first minute, for three minutes at most; whoever hasn't got it or is gone isn't.
    #[test]
    fn whoever_isn_t_there_yet_is_asked_again() {
        let mut a = Alike::default();
        a.is_in(Frame(90), worked(&[(1, 5)]), [A, B].into(), [], at(0.0));
        assert_eq!(asked(&mut a, &[A, B], 0.0).len(), 2);
        assert!(a.didnt_come(A, Frame(90), false, at(1.0)) && !a.didnt_come(B, Frame(90), true, at(1.0)));
        assert_eq!(asked(&mut a, &[A, B], 1.9), []);
        assert_eq!(asked(&mut a, &[A, B], 2.1), [(B, Frame(90))]);
        a.didnt_come(B, Frame(90), true, at(100.0));
        assert_eq!(asked(&mut a, &[A, B], 104.9), []);
        assert_eq!(asked(&mut a, &[A, B], 105.1), [(B, Frame(90))]);
        a.didnt_come(B, Frame(90), true, at(170.0));
        assert_eq!(a.ask(&[A, B], at(181.0), |_, _| unreachable!()), 1, "it was never compared with theirs");
        a.is_in(Frame(95), worked(&[(1, 5)]), [B].into(), [], at(200.0));
        assert_eq!(asked(&mut a, &[A], 200.0), []);
        // Nothing was worked out: nothing to compare. But others learn that it is so.
        a.is_in(Frame(99), worked(&[]), [B].into(), [], at(200.0));
        assert_eq!((asked(&mut a, &[B], 201.0), a.give(Frame(99))), (vec![], Some(vec![])));
    }

    /// (Case 46, `l46-1107a`, @engine-architect) What somebody says doesn't count until theirs is in, or they said that they have none or are gone, but for three minutes at most.
    #[test]
    fn whose_own_isn_t_in_yet_is_known_for_three_minutes() {
        let mut a = Alike::default();
        assert!(a.behind(at(0.0)).is_empty());
        let comes = |frame: u64, now: f64| {
            let mut a = Alike::default();
            a.is_in(Frame(frame), worked(&[(1, 5)]), [A, B].into(), [], at(now));
            a
        };
        a = comes(90, 10.0);
        assert_eq!(a.behind(at(10.0)), [A, B].into());
        a.didnt_come(A, Frame(90), true, at(11.0));
        assert_eq!(a.behind(at(69.0)), [A, B].into(), "not yet");
        assert_eq!(a.behind(at(189.0)), [A, B].into());
        assert!(a.behind(at(190.0)).is_empty(), "it ends by itself");
        a.didnt_come(A, Frame(90), false, at(12.0));
        assert_eq!(a.behind(at(12.0)), [B].into(), "they have none");
        let theirs = a.give(Frame(90)).expect("it is in");
        a.came(B, Frame(90), &theirs).expect("an answer");
        assert!(a.behind(at(12.0)).is_empty(), "theirs is in");
        a = comes(95, 20.0);
        asked(&mut a, &[A], 21.0);
        assert_eq!(a.behind(at(21.0)), [A].into(), "the other one is gone");
        // A guess of theirs takes the place of nothing right for as long as they are asked, and no more once theirs is in or they are gone.
        asked(&mut a, &[A], 120.0);
        assert!(a.behind(at(120.0)) == [A].into() && a.may_be_out());
        asked(&mut a, &[A], 201.0);
        assert!(!a.may_be_out(), "it ends");
        a = comes(99, 20.0);
        asked(&mut a, &[A], 21.0);
        let theirs = a.give(Frame(99)).expect("it is in");
        a.came(A, Frame(99), &theirs).expect("an answer");
        assert!(!a.may_be_out(), "theirs is in");
    }

    /// (Case 46, `l46-1157d`, @chunks-reviewer) Somebody whom the own return doesn't name has theirs still ahead, and says "not yet": it may be out, also once all who are named have been compared, and if nothing was
    /// worked out here at all. Whoever has none says so, and is asked no more. Nobody is told that it couldn't be compared with theirs. Red with only those asked who are named,
    /// and only if something was worked out.
    #[test]
    fn whoever_isn_t_named_in_it_may_still_be_out() {
        for what in [&[(1, 5)][..], &[]] {
            let mut a = Alike::default();
            a.is_in(Frame(90), worked(what), [A].into(), [A, B], at(10.0));
            let theirs = a.give(Frame(90)).expect("it is in");
            assert_eq!(asked(&mut a, &[A, B], 10.0).len(), 2, "{what:?}");
            assert_eq!(a.behind(at(11.0)), [A, B].into(), "{what:?}");
            if a.is_only_in(A, Frame(90)) {
                assert!(what.is_empty());
            } else {
                a.came(A, Frame(90), &theirs).expect("an answer");
            }
            assert!(!a.didnt_come(B, Frame(90), true, at(11.0)));
            assert!(a.may_be_out() && a.behind(at(11.0)) == [B].into(), "{what:?}: B's isn't in");
            assert_eq!(asked(&mut a, &[A, B], 100.0), [(B, Frame(90))], "{what:?}: they are asked again");
            assert!(!a.didnt_come(B, Frame(90), false, at(101.0)), "{what:?}: nothing was to be compared");
            assert!(!a.may_be_out(), "{what:?}: they have none");
        }
        // Whoever never answers is waited for no longer than the others.
        let mut a = Alike::default();
        a.is_in(Frame(90), worked(&[]), [].into(), [B], at(10.0));
        assert_eq!(a.ask(&[B], at(189.0), |_, _| true), 0);
        assert!(a.may_be_out());
        assert_eq!((a.ask(&[B], at(191.0), |_, _| true), a.may_be_out()), (0, false), "it ends");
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
