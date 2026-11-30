//! Where an accepted merge lands (S3 v1.19; agreement.md 8a.3, divergence.md 9.2; S7 row 4a-2).
//!
//! `Ready{M, X, root}` entries, the frozen electorate, the landing frame `A` and the two failures, decided per final
//! cut from the final log alone, so every member reaches the same verdict at the same cut. The rules follow the
//! models/cuts `ready` row (the reference for the verdicts):
//! - **Grid cuts.** A final cut is a grid cut when it is the first final cut at or above a multiple of `R_ready`
//!   frames. They are numbered `g` = 1, 2, ... in final order. A `Ready` names one by its height and frame.
//! - **The landing queue.** Accepted merges wait in final order; only the head is open. Its electorate is the voters
//!   of the epoch in which its `M` became final, and `q_E` is `quorum` of their count.
//! - **Counting.** A `Ready` counts once a final cut includes it within the age limit (`g(cut) - g(X) <= N`), and
//!   then keeps counting. Signers count per key, never per chain.
//! - **The verdict at each final cut:** the landing, at the highest `X` inside the age limit among the `(X, root)`
//!   with `q_E` electorate signers whose current-voter signers reach the current quorum (inside the age limit at the
//!   landing cut too: world-chunks's proposal of 2026-11-29, as models/cuts P-A7 found a landing on an aged `X`
//!   through a later leave, from which a catch-up would need history past `keep_s`); else `ElectorateGone`, when the present electorate
//!   is below `q_E` and no live `X` can reach `q_E` from its signers plus the present electorate; else, at a grid cut,
//!   the grid cut that just aged out is "differing" when its leading root plus the present electorate members that
//!   signed nothing on it is below `q_E` (absentees never count against it), and `RootsDiffer` after 3 in a row.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use pe_seams::agree::{AgreeEvent, CutRef, VoidReason, quorum};
use pe_seams::ids::{Frame, Hash, MemberKey};
use pe_seams::package::{LandingView, MergeFailure, PackageId, ReadyPayload};

/// The differing grid cuts in a row that fail a merge as `RootsDiffer` (the coordinator's ruling of 2026-11-28: a
/// repaired member can sign one wrong root and then right ones).
pub const DIFFER_RUN: usize = 3;

/// One grid cut: its number in final order and the cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridCut {
    pub g: u64,
    pub cut: CutRef,
}

/// An accepted merge waiting to land.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub package: PackageId,
    /// The final cut that included `M`.
    pub m_cut: CutRef,
    /// The voters of `M`'s epoch, sorted.
    pub electorate: Vec<MemberKey>,
    /// `(g(X), root)` -> the keys whose counted `Ready` names it (electorate members and current voters alike).
    pub sigs: BTreeMap<(u64, Hash), BTreeSet<MemberKey>>,
    /// Per key, the root it signed at each `g(X)`: a second root for one `X` is an equivocation.
    pub by_key: BTreeMap<MemberKey, BTreeMap<u64, Hash>>,
    /// The grid cut each `g(X)` in `sigs` names (kept with the signatures, so a landing can name it whatever the
    /// grid has dropped).
    pub cuts: BTreeMap<u64, CutRef>,
    /// Keys that signed two roots for one `X`: their `Ready` for this merge no longer count.
    pub equivocators: BTreeSet<MemberKey>,
    /// The differing grid cuts in a row so far.
    pub run: Vec<CutRef>,
}

impl Pending {
    fn q(&self) -> usize {
        quorum(self.electorate.len())
    }

    fn in_e(&self, k: &MemberKey) -> bool {
        self.electorate.binary_search(k).is_ok()
    }

    fn e_count(&self, keys: &BTreeSet<MemberKey>) -> usize {
        keys.iter().filter(|k| self.in_e(k)).count()
    }
}

/// The landing rules' state: the grid, the queue, and this member's own signing for the open merge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Landings {
    /// The age limit `N`, in grid steps.
    pub age: u64,
    /// Grid cuts so far.
    pub g: u64,
    /// The newest grid cuts, at most `age + 2`, oldest first.
    pub grid: VecDeque<GridCut>,
    pub queue: VecDeque<Pending>,
    /// The height of the previous merge's landing or failure cut: a `Ready` names an `X` above it (merges land one
    /// after the other).
    pub last_verdict: u64,
    /// This member's pair digests for the open merge, by `g(X)` (local, never in a start record).
    digests: BTreeMap<u64, (CutRef, Hash)>,
    /// The `g(X)` of this member's own `Ready` entries for the open merge in its chain (local).
    signed: BTreeSet<u64>,
    /// When this member last offered a `Ready` on each `g(X)` that isn't in its chain yet, host ns (local): a refused
    /// submit is offered again after [`OFFER_RETRY_NS`].
    offered: BTreeMap<u64, i64>,
    /// The grid number current when this member started from a start record (local; 0 from genesis): it signs only
    /// grid cuts above it. A restarted process doesn't know which `Ready` entries its old chain still carries in
    /// flight, and signing one of those `X` again with another root would make its key an equivocator
    /// (@chunks-reviewer's Low 2).
    floor: u64,
}

/// How long an offered `Ready` that didn't reach this member's chain waits before it is offered again.
pub const OFFER_RETRY_NS: i64 = 1_000_000_000;

impl Landings {
    pub fn new(age: u64) -> Landings {
        Landings {
            age,
            g: 0,
            grid: VecDeque::new(),
            queue: VecDeque::new(),
            last_verdict: 0,
            digests: BTreeMap::new(),
            signed: BTreeSet::new(),
            offered: BTreeMap::new(),
            floor: 0,
        }
    }

    /// The state a joiner takes from its start record: no own digests, and it signs only grid cuts after `g`.
    pub fn restore(age: u64, g: u64, grid: VecDeque<GridCut>, queue: VecDeque<Pending>, last_verdict: u64) -> Landings {
        Landings {
            age,
            g,
            grid,
            queue,
            last_verdict,
            digests: BTreeMap::new(),
            signed: BTreeSet::new(),
            offered: BTreeMap::new(),
            floor: g,
        }
    }

    /// The shared state for a start record: without this member's own digests and offers.
    pub fn for_start(&self) -> Landings {
        Landings::restore(self.age, self.g, self.grid.clone(), self.queue.clone(), self.last_verdict)
    }

    /// The grid number of `x` if it is a kept grid cut.
    fn grid_of(&self, x: &CutRef) -> Option<u64> {
        self.grid.iter().find(|c| c.cut == *x).map(|c| c.g)
    }

    /// A final cut `cut` follows one at frame `prev`: whether it is a grid cut (`every` frames a grid step).
    pub fn on_cut(&mut self, cut: &CutRef, prev: Frame, every: u64) -> bool {
        let every = every.max(1);
        if cut.frame.0 / every <= prev.0 / every {
            return false;
        }
        self.g += 1;
        self.grid.push_back(GridCut { g: self.g, cut: *cut });
        while self.grid.len() as u64 > self.age + 2 {
            self.grid.pop_front();
        }
        true
    }

    /// An `M` of `package` was accepted at `m_cut`, with `electorate` the voters of its epoch.
    pub fn accept(&mut self, package: PackageId, m_cut: CutRef, mut electorate: Vec<MemberKey>) {
        electorate.sort();
        electorate.dedup();
        self.queue.push_back(Pending {
            package,
            m_cut,
            electorate,
            sigs: BTreeMap::new(),
            by_key: BTreeMap::new(),
            cuts: BTreeMap::new(),
            equivocators: BTreeSet::new(),
            run: Vec::new(),
        });
    }

    /// A well-formed `Ready` by `author`, effective at the final cut `cut`, in the final log's order: `Ok` if it
    /// counts, else its void's reason. `voters` are the current epoch's.
    /// - `NoChange`: its package isn't the open merge; its `X` is at or below the previous verdict, or past the age
    ///   limit; a duplicate.
    /// - `NotAuthorized`: its `X` isn't a grid cut of this line at or above `M`'s cut and below `cut`; its author is
    ///   neither in the electorate nor a current voter, or equivocated earlier; or it equivocates now (a second root
    ///   for one `X`), and then none of its author's `Ready` for this merge count.
    pub fn ready(
        &mut self,
        author: MemberKey,
        r: &ReadyPayload,
        cut: &CutRef,
        voters: &[MemberKey],
    ) -> Result<(), VoidReason> {
        let age = self.age;
        let g_cut = self.g;
        let oldest = self.grid.front().map(|c| c.cut.height);
        let gx = self.grid_of(&r.x);
        let last = self.last_verdict;
        let Some(p) = self.queue.front_mut() else { return Err(VoidReason::NoChange) };
        if p.package != r.package {
            return Err(VoidReason::NoChange);
        }
        if r.x.line != cut.line || r.x.height < p.m_cut.height || r.x.height >= cut.height {
            return Err(VoidReason::NotAuthorized);
        }
        if r.x.height <= last {
            return Err(VoidReason::NoChange);
        }
        let Some(gx) = gx else {
            // Below the kept grid it is past the age limit (the grid keeps `age + 2`); within it, not a grid cut.
            return Err(if oldest.is_some_and(|o| r.x.height < o) {
                VoidReason::NoChange
            } else {
                VoidReason::NotAuthorized
            });
        };
        if (!p.in_e(&author) && !voters.contains(&author)) || p.equivocators.contains(&author) {
            return Err(VoidReason::NotAuthorized);
        }
        if g_cut - gx > age {
            return Err(VoidReason::NoChange);
        }
        match p.by_key.get(&author).and_then(|m| m.get(&gx)) {
            Some(root) if *root == r.root => return Err(VoidReason::NoChange),
            Some(_) => {
                p.equivocators.insert(author);
                p.by_key.remove(&author);
                for s in p.sigs.values_mut() {
                    s.remove(&author);
                }
                p.sigs.retain(|_, s| !s.is_empty());
                return Err(VoidReason::NotAuthorized);
            }
            None => {}
        }
        p.by_key.entry(author).or_default().insert(gx, r.root);
        p.sigs.entry((gx, r.root)).or_default().insert(author);
        p.cuts.insert(gx, r.x);
        Ok(())
    }

    /// The open merge's verdict at the final cut `cut` (after the cut's `Ready` entries), with `members` and `voters`
    /// the current epoch's: an event, and then the next merge opens. `None` while it waits.
    pub fn verdict(
        &mut self,
        cut: &CutRef,
        is_grid: bool,
        members: &[MemberKey],
        voters: &[MemberKey],
    ) -> Option<AgreeEvent> {
        let age = self.age;
        let g_cut = self.g;
        let last = self.last_verdict;
        let grid: Vec<GridCut> = self.grid.iter().copied().collect();
        let p = self.queue.front_mut()?;
        let q = p.q();
        let qv = quorum(voters.len());
        // 1. The landing: the highest live (X, root) at q_E with the holder quorum. Only inside the age limit at this
        // cut, so a member catching up from X finds the final log from X still kept (proposed; see the module doc).
        let landed = p
            .sigs
            .iter()
            .rev()
            .filter(|((gx, _), _)| g_cut - gx <= age)
            .find(|(_, s)| p.e_count(s) >= q && s.iter().filter(|k| voters.contains(k)).count() >= qv)
            .map(|((gx, root), _)| (*gx, *root));
        let event = if let Some((gx, root)) = landed {
            let x = p.cuts[&gx];
            Some(AgreeEvent::Landed { package: p.package, x, root, cut: *cut })
        } else {
            let present: BTreeSet<MemberKey> =
                p.electorate.iter().filter(|k| members.contains(k) && !p.equivocators.contains(k)).copied().collect();
            let live = |gx: u64| g_cut - gx <= age;
            // 2. ElectorateGone: below q_E present, and no live X reaches q_E with them.
            let gone = present.len() < q
                && !p.sigs.iter().any(|((gx, _), s)| {
                    live(*gx)
                        && s.iter().filter(|k| p.in_e(k)).chain(present.iter()).collect::<BTreeSet<_>>().len() >= q
                });
            if gone {
                Some(AgreeEvent::MergeFailed { package: p.package, cut: *cut, reason: MergeFailure::ElectorateGone })
            } else if is_grid && g_cut > age + 1 {
                // 3. The grid cut that aged out at this grid cut (its last chance was the cuts before this one).
                let ga = g_cut - age - 1;
                match grid.iter().find(|c| c.g == ga).map(|c| c.cut) {
                    Some(xa) if xa.height >= p.m_cut.height && xa.height > last => {
                        let at_x: Vec<(&Hash, &BTreeSet<MemberKey>)> =
                            p.sigs.iter().filter(|((gx, _), _)| *gx == ga).map(|((_, r), s)| (r, s)).collect();
                        let leading = at_x.iter().map(|(_, s)| p.e_count(s)).max().unwrap_or(0);
                        let signed: BTreeSet<MemberKey> = at_x.iter().flat_map(|(_, s)| s.iter().copied()).collect();
                        let unsigned = present.iter().filter(|k| !signed.contains(k)).count();
                        if leading + unsigned < q {
                            p.run.push(xa);
                        } else {
                            p.run.clear();
                        }
                        if p.run.len() >= DIFFER_RUN {
                            let roots = at_x
                                .iter()
                                .map(|(r, s)| (**r, s.iter().filter(|k| p.in_e(k)).copied().collect::<Vec<_>>()))
                                .filter(|(_, s)| !s.is_empty())
                                .collect();
                            let cuts = p.run.clone();
                            Some(AgreeEvent::MergeFailed {
                                package: p.package,
                                cut: *cut,
                                reason: MergeFailure::RootsDiffer { cuts, roots },
                            })
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            } else {
                None
            }
        };
        if event.is_some() {
            self.queue.pop_front();
            self.last_verdict = cut.height;
            self.digests.clear();
            self.signed.clear();
            self.offered.clear();
        } else {
            self.prune();
        }
        event
    }

    /// Drops what can never count again: everything on grid cuts past the age limit.
    fn prune(&mut self) {
        let (age, g_cut) = (self.age, self.g);
        let Some(p) = self.queue.front_mut() else { return };
        let aged = |gx: u64| g_cut - gx > age;
        p.sigs.retain(|k, _| !aged(k.0));
        for m in p.by_key.values_mut() {
            m.retain(|gx, _| !aged(*gx));
        }
        p.by_key.retain(|_, m| !m.is_empty());
        let sigs = &p.sigs;
        p.cuts.retain(|gx, _| sigs.keys().any(|k| k.0 == *gx));
        self.digests.retain(|gx, _| !aged(*gx));
        self.offered.retain(|gx, _| !aged(*gx));
    }

    /// The open merge as a [`LandingView`], with `members` and `voters` the current epoch's.
    pub fn view(&self, members: &[MemberKey], voters: &[MemberKey]) -> Option<LandingView> {
        let p = self.queue.front()?;
        let present: Vec<MemberKey> =
            p.electorate.iter().filter(|k| members.contains(k) && !p.equivocators.contains(k)).copied().collect();
        let holders = |s: &BTreeSet<MemberKey>| s.iter().filter(|k| voters.contains(k)).count();
        let leading = p
            .sigs
            .iter()
            .filter(|((gx, _), _)| self.g - gx <= self.age)
            .max_by_key(|((gx, _), s)| (p.e_count(s), holders(s), *gx))
            .map(|(_, s)| s);
        let waiting = match leading {
            None => present.clone(),
            Some(s) if p.e_count(s) < p.q() => present.iter().filter(|k| !s.contains(k)).copied().collect(),
            Some(s) => voters.iter().filter(|k| !s.contains(k)).copied().collect(),
        };
        let grid = self
            .grid
            .iter()
            .filter(|c| self.g - c.g <= self.age && c.cut.height >= p.m_cut.height && c.cut.height > self.last_verdict)
            .map(|c| {
                let roots = p
                    .sigs
                    .iter()
                    .filter(|((gx, _), _)| *gx == c.g)
                    .map(|((_, r), s)| (*r, s.iter().copied().collect()))
                    .collect();
                (c.cut, roots)
            })
            .collect();
        Some(LandingView {
            package: p.package,
            m_cut: p.m_cut,
            electorate: p.electorate.clone(),
            q: p.q(),
            grid,
            waiting,
        })
    }

    /// The driver's digest at the grid cut `x` for `package`: kept if `package` is open and `x` a live grid cut that a
    /// `Ready` may name.
    pub fn digest(&mut self, package: PackageId, x: CutRef, root: Hash) {
        let Some(p) = self.queue.front() else { return };
        let Some(gx) = self.grid_of(&x) else { return };
        if p.package != package || x.height < p.m_cut.height || x.height <= self.last_verdict || self.g - gx > self.age
        {
            return;
        }
        self.digests.insert(gx, (x, root));
    }

    /// The driver restarted its pair for `package`: forget its digests.
    pub fn reset(&mut self, package: &PackageId) {
        if self.queue.front().is_some_and(|p| p.package == *package) {
            self.digests.clear();
        }
    }

    /// This member's own `Ready` `r` is in its chain (or went void as late, `in_chain` false): not offered again while
    /// it is pending; again if it went late.
    pub fn own(&mut self, r: &ReadyPayload, in_chain: bool) {
        if self.queue.front().is_none_or(|p| p.package != r.package) {
            return;
        }
        let Some(gx) = self.grid_of(&r.x) else { return };
        self.offered.remove(&gx);
        if in_chain {
            self.signed.insert(gx);
        } else {
            self.signed.remove(&gx);
        }
    }

    /// The `Ready` this member should sign next, if any (the model's honest member): the newest grid cut it has a
    /// digest for, and each older one that another electorate member's counted `Ready` names. Each once it is in
    /// this member's chain; one offered but not in the chain (a refused submit) again after [`OFFER_RETRY_NS`].
    pub fn due(&mut self, me: MemberKey, now: i64) -> Option<ReadyPayload> {
        let p = self.queue.front()?;
        let (&newest, _) = self.digests.iter().next_back()?;
        let named = |gx: u64| p.sigs.iter().any(|((g, _), s)| *g == gx && s.iter().any(|k| *k != me && p.in_e(k)));
        let mine = |gx: u64| p.by_key.get(&me).is_some_and(|m| m.contains_key(&gx));
        let offered = &self.offered;
        let gx = self.digests.keys().rev().copied().find(|gx| {
            *gx > self.floor
                && !self.signed.contains(gx)
                && !mine(*gx)
                && offered.get(gx).is_none_or(|t| now.saturating_sub(*t) >= OFFER_RETRY_NS)
                && (*gx == newest || named(*gx))
        })?;
        let (x, root) = self.digests[&gx];
        self.offered.insert(gx, now);
        Some(ReadyPayload { package: p.package, x, root })
    }
}

#[cfg(test)]
#[path = "ready_tests.rs"]
mod tests;
