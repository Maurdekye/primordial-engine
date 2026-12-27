//! Which actions a history holds, as places of chains.

use std::collections::{BTreeMap, BTreeSet};

use pe_seams::agree::ChainHead;
use pe_seams::holding::{Holds, HoldsBack};
use pe_seams::{ChainId, Frame};

/// By chain, runs of places from the first to the last, in order and none next to another.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Acts(BTreeMap<ChainId, Vec<(u64, u64)>>);

impl Acts {
    /// What a history holds that is stamped from `from` on and below `below`. `None` while something it names isn't here: nobody knows its
    /// stamp then. What is older everybody has, also whoever doesn't name the chain of somebody who left long ago.
    pub fn of(holds: &Holds, (from, below): (Frame, Frame), log: &dyn HoldsBack) -> Option<Acts> {
        let shared = from;
        let mut but: BTreeMap<ChainId, Vec<(u64, u64)>> = BTreeMap::new();
        holds.but.iter().for_each(|b| but.entry(b.chain).or_default().push((b.from, b.to)));
        let mut out = Acts::default();
        for h in &holds.heads {
            let mut but = but.remove(&h.chain).unwrap_or_default();
            but.sort_unstable();
            // The last one that is in it: two histories that hold the same have to come out the same, whatever follows.
            let mut to = log.last_place(&h.chain, h.seq, below)?;
            while let Some((from, _)) = but.iter().find(|(from, last)| (*from..=*last).contains(&to)) {
                to = log.last_place(&h.chain, from.saturating_sub(1), below)?.min(from.saturating_sub(1));
            }
            // What comes last of it was for others only: by this machine's own log it goes as far as it does for whoever did it. As far as it is here: nobody waits for what no one lacks.
            if let Some((_, end)) = holds.passed.iter().find(|(chain, _)| *chain == h.chain) {
                let here = log.chains_of(&h.author).into_iter().find(|(chain, _)| *chain == h.chain);
                let last = here.and_then(|(_, here)| log.last_place(&h.chain, here.min(*end), below)).unwrap_or(0);
                if last > to && !but.iter().any(|(from, until)| *from <= last && *until > to) {
                    to = last;
                }
            }
            let first = log.last_place(&h.chain, to, shared)?.saturating_add(1);
            let mut runs = vec![(first, to)];
            but.into_iter().for_each(|cut| runs = without(&runs, cut));
            out.put(h.chain, runs);
        }
        Some(out)
    }

    /// Why [`Self::of`] says nothing, for the console: the first chain that it fails for. For what goes on there every so often.
    pub fn not_here(holds: &Holds, (from, below): (Frame, Frame), log: &dyn HoldsBack) -> Option<String> {
        let whole = |h: &&ChainHead| {
            let one = Holds { heads: vec![**h], but: Vec::new(), passed: Vec::new(), ..holds.clone() };
            Self::of(&one, (from, below), log).is_some()
        };
        // Or one that only its held back places need.
        let h = holds.heads.iter().find(|h| !whole(h)).or_else(|| {
            let of = |h: &&ChainHead| holds.but.iter().any(|b| b.chain == h.chain);
            holds.heads.iter().filter(of).find(|h| {
                let but = holds.but.iter().filter(|b| b.chain == h.chain).copied().collect();
                let one = Holds { heads: vec![**h], but, passed: Vec::new(), ..holds.clone() };
                Self::of(&one, (from, below), log).is_none()
            })
        })?;
        let short = |b: &[u8]| b[..4].iter().map(|b| format!("{b:02x}")).collect::<String>();
        let here = log.chains_of(&h.author).into_iter().find(|(c, _)| *c == h.chain).map(|(_, last)| last);
        let why = match here {
            None => "nothing of that chain is here".to_owned(),
            Some(last) if last < h.seq => format!("only those up to number {last} are here"),
            // [`HoldsBack::last_place`] and [`Self::of`] ask for no more than these two frames.
            Some(_) => {
                let at =
                    |f: Frame| log.last_place(&h.chain, h.seq, f).map_or("not known".to_owned(), |n| n.to_string());
                format!(
                    "it is here, but not from when it is: the last one before step {} is {}, and before step {} it is {}",
                    from.0,
                    at(from),
                    below.0,
                    at(below)
                )
            }
        };
        Some(format!(
            "number {} of player {}'s chain {}, of steps {} to {}; {why}",
            h.seq,
            short(&h.author.0),
            short(&h.chain.0.0),
            from.0,
            below.0
        ))
    }

    /// All that is here of these chains and stamped from `from` on and below `below`, whether it has an effect or not.
    pub fn all_of(
        chains: impl IntoIterator<Item = (ChainId, u64)>,
        (from, below): (Frame, Frame),
        log: &dyn HoldsBack,
    ) -> Acts {
        let mut out = Acts::default();
        for (chain, last) in chains {
            let first = log.last_place(&chain, last, from).unwrap_or(0).saturating_add(1);
            out.put(chain, vec![(first, log.last_place(&chain, last, below).unwrap_or(last))]);
        }
        out
    }

    fn put(&mut self, chain: ChainId, mut runs: Vec<(u64, u64)>) {
        runs.retain(|(from, to)| from <= to);
        runs.sort_unstable();
        let mut all: Vec<(u64, u64)> = Vec::with_capacity(runs.len());
        for (from, to) in runs {
            match all.last_mut() {
                Some(last) if from <= last.1.saturating_add(1) => last.1 = last.1.max(to),
                _ => all.push((from, to)),
            }
        }
        if !all.is_empty() {
            self.0.insert(chain, all);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Those that aren't in `other`.
    pub fn without(&self, other: &Acts) -> Acts {
        let mut out = Acts::default();
        for (chain, runs) in &self.0 {
            let cuts = other.0.get(chain).into_iter().flatten();
            out.put(*chain, cuts.fold(runs.clone(), |runs, cut| without(&runs, *cut)));
        }
        out
    }

    /// Those of these chains.
    pub fn only(&self, chains: &BTreeSet<ChainId>) -> Acts {
        Acts(self.0.iter().filter(|(c, _)| chains.contains(c)).map(|(c, runs)| (*c, runs.clone())).collect())
    }

    pub fn is_in(&self, other: &Acts) -> bool {
        self.without(other).is_empty()
    }

    /// Those that are in one of the two.
    pub fn with(&self, other: &Acts) -> Acts {
        let mut out = self.clone();
        for (chain, runs) in &other.0 {
            let all = self.0.get(chain).into_iter().flatten().chain(runs).copied().collect();
            out.put(*chain, all);
        }
        out
    }

    /// The first frame at which one of them is stamped.
    pub fn first(&self, log: &dyn HoldsBack) -> Option<Frame> {
        self.runs().filter_map(|(chain, from, _)| log.stamp_from(&chain, from)).min()
    }

    /// The last frame at which one of them is stamped.
    pub fn last(&self, log: &dyn HoldsBack) -> Option<Frame> {
        self.runs().filter_map(|(chain, _, to)| log.stamp_from(&chain, to)).max()
    }

    pub fn runs(&self) -> impl Iterator<Item = (ChainId, u64, u64)> {
        self.0.iter().flat_map(|(chain, runs)| runs.iter().map(|(from, to)| (*chain, *from, *to)))
    }
}

fn without(runs: &[(u64, u64)], cut: (u64, u64)) -> Vec<(u64, u64)> {
    let mut out = Vec::with_capacity(runs.len() + 1);
    for &(from, to) in runs {
        if cut.1 < from || to < cut.0 {
            out.push((from, to));
            continue;
        }
        if from < cut.0 {
            out.push((from, cut.0 - 1));
        }
        if cut.1 < to {
            out.push((cut.1 + 1, to));
        }
    }
    out
}
