//! (Every player holds the whole domain; `regions/95`, piece 7) Two members compare what they have of the places in which nobody has been for a while.
//!
//! Such places change by signed edits alone, so everybody has the same there, and nobody ever looks: no statement speaks of them, and nobody is there to tell. If one is other
//! than somebody else's, a machine or the game has made a mistake, and it stays until somebody walks in.
//!
//! - **One hash for all of it** ([`Part::quiet`]), of a common state that is some seconds old, so that the other one has it too. In a domain where all is well that is one
//!   question and one answer for two members every [`EVERY`], however large it is.
//! - **If it isn't the same, they go down the tree** where the hashes differ, up to [`AT_ONCE`] cubes a question. It costs what differs. Whoever asks checks each node by the hash
//!   that the one above named.
//! - **What somebody knows to be only a copy or a guess says nothing,** nor what isn't quiet for both: somebody may be heard by one of them only. Both name those of the cells that were found.
//! - **Nor does what has changed since a minute before.** What hangs together moves together, however far that reaches from the player who moves it: a cup falls off a crate far beyond where a cup by
//!   itself would. The others are told that it moves, not where it has got to. Whoever worked it out has another state of the place than a minute ago.
//!
//! - **Whose counts** ([`Versions`]): what most have; if as many have another, one with something in it before an empty one, and else the smaller hash. Nobody's word is worth more
//!   than another's, and all who have heard from the same ones come to the same.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use pe_seams::cubes::{EVERYTHING, cube_at, octant_of};
use pe_seams::{CellIs, CellKey, CubeNode, Cubes, Frame, Hash, HostTime, LineId, MemberKey, Part, Quiet};

use crate::cells::SILENT;
use crate::msg::{Key, Msg};

/// How often a member is asked, and how soon after no answer.
pub const EVERY: Duration = Duration::from_secs(30);
const AGAIN: Duration = Duration::from_secs(5);
/// For how many seconds nobody may have been in a place. By then everybody has been told what happened there: they ask at least twice as often.
pub const QUIET_SECS: u64 = 60;
/// So many cubes are asked for at once: about 10 kB, if each has all its eight.
pub const AT_ONCE: usize = 32;
/// So many places are named. If there are more, the others are found once these are the same.
pub const MOST: usize = 256;
/// So many questions for one comparison: more than any tree is deep.
const ROUNDS: u32 = 256;

/// What came of comparing with somebody, as of a common state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compared {
    pub from: MemberKey,
    pub at: Frame,
    /// The places that aren't the same, each with its hash here and at theirs, [`Hash::ZERO`] for nothing. Neither of the two takes it for a copy or a guess.
    pub other: BTreeMap<CellKey, (Hash, Hash)>,
    /// Those of which one of the two can't say.
    pub unsure: BTreeSet<CellKey>,
    /// There may be more of them.
    pub more: bool,
}

/// A question: these cubes of the state of a frame, or which of these cells the one who is asked can't vouch for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Asks {
    pub at: Frame,
    pub root: Hash,
    pub re: u32,
    pub cubes: Vec<CellKey>,
    pub cells: Vec<CellKey>,
}

/// Its answer. `root` is [`Hash::ZERO`] if there is nothing to compare with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Says {
    pub at: Frame,
    pub root: Hash,
    pub re: u32,
    pub nodes: Vec<(CellKey, CubeNode)>,
    pub unsure: Vec<CellKey>,
}

/// A comparison under way: this member asks.
#[derive(Clone, Debug)]
struct Walk {
    at: Frame,
    re: u32,
    until: HostTime,
    rounds: u32,
    mine: Arc<dyn Quiet>,
    state: Arc<dyn Part>,
    /// This member's own from before the quiet time.
    before: Option<Arc<dyn Part>>,
    /// Theirs, once they have said it.
    root: Option<Hash>,
    /// The cubes that were asked for, with the hash that each node is to have, and those that are next.
    asked: BTreeMap<CellKey, Hash>,
    next: BTreeMap<CellKey, Hash>,
    found: BTreeMap<CellKey, (Hash, Hash)>,
    /// All is found, and they were asked which of it they can't vouch for.
    last: bool,
}

/// What a step of it came to.
enum Went {
    On,
    Done(Compared),
    /// They haven't got that state.
    NotThere,
    /// It isn't what they said before.
    Wrong,
}

/// Whether `inner` is `outer` or lies in it.
fn is_in(outer: &CellKey, inner: &CellKey) -> bool {
    outer == inner || octant_of(outer, inner).is_some()
}

/// What this member has in `cube`, up to [`MOST`] in all: they have nothing there.
fn all_mine(mine: &dyn Quiet, cube: &CellKey, found: &mut BTreeMap<CellKey, (Hash, Hash)>) {
    let left = MOST.saturating_sub(found.len());
    found.extend(mine.cells_in(cube, left).into_iter().map(|(c, h)| (c, (h, Hash::ZERO))));
}

/// The same, but for what lies in `but`.
fn mine_beside(mine: &dyn Quiet, cube: &CellKey, but: &CellKey, found: &mut BTreeMap<CellKey, (Hash, Hash)>) {
    let Some(node) = mine.node(cube).filter(|n| !is_in(but, &n.cube)) else { return };
    if let Some(h) = node.cell {
        found.insert(node.cube, (h, Hash::ZERO));
    }
    for (n, _) in &node.children {
        let Some(child) = cube_at(&node.cube, *n) else { continue };
        match is_in(&child, but) {
            true => mine_beside(mine, &child, but, found),
            false => all_mine(mine, &child, found),
        }
    }
}

impl Walk {
    /// They have `node` in `cube`: what of it is other here, and where to go on.
    fn compare(&mut self, cube: &CellKey, node: &CubeNode) {
        let mine = Arc::clone(&self.mine);
        let (had, has) = (mine.cell(&node.cube), node.cell);
        if had != has {
            self.found.insert(node.cube, (had.unwrap_or(Hash::ZERO), has.unwrap_or(Hash::ZERO)));
        }
        mine_beside(&*mine, cube, &node.cube, &mut self.found);
        for n in 0..8 {
            let Some(child) = cube_at(&node.cube, n) else { continue };
            let theirs = node.children.iter().find(|(c, _)| *c == n).map(|(_, h)| *h);
            let here = mine.node(&child).and_then(|n| n.hash());
            match theirs {
                Some(h) if here != Some(h) => _ = self.next.insert(child, h),
                None if here.is_some() => all_mine(&*mine, &child, &mut self.found),
                _ => {}
            }
        }
    }

    fn hear(&mut self, from: MemberKey, says: Says) -> Went {
        if says.root == Hash::ZERO {
            return Went::NotThere;
        }
        if self.root.is_some_and(|r| r != says.root) {
            return Went::Wrong;
        }
        let first = self.root.replace(says.root).is_none();
        if self.last || first && says.root == self.mine.root() {
            return Went::Done(self.ends(from, &says.unsure));
        }
        if first {
            self.asked = BTreeMap::from([(EVERYTHING, says.root)]);
        }
        for (cube, hash) in std::mem::take(&mut self.asked) {
            let Some((_, node)) = says.nodes.iter().find(|(c, _)| *c == cube) else {
                // They have nothing at all.
                if cube == EVERYTHING && hash == Cubes::<Hash>::root_hash(None) {
                    all_mine(&*self.mine, &cube, &mut self.found);
                    continue;
                }
                return Went::Wrong;
            };
            if !is_in(&cube, &node.cube) || node.hash() != Some(hash) {
                return Went::Wrong;
            }
            self.compare(&cube, node);
        }
        Went::On
    }

    /// The next question, `None` if it has gone on for too long.
    fn asks(&mut self, re: u32, now: HostTime) -> Option<Asks> {
        (self.re, self.until, self.rounds) = (re, now.plus(SILENT), self.rounds + 1);
        if self.rounds > ROUNDS {
            return None;
        }
        let root = self.mine.root();
        if self.root.is_none() {
            return Some(Asks { at: self.at, root, re, cubes: vec![EVERYTHING], cells: Vec::new() });
        }
        while self.asked.len() < AT_ONCE && self.found.len() < MOST {
            let Some((c, h)) = self.next.pop_first() else { break };
            self.asked.insert(c, h);
        }
        self.last = self.asked.is_empty();
        let cells = if self.last { self.found.keys().copied().take(MOST).collect() } else { Vec::new() };
        Some(Asks { at: self.at, root, re, cubes: self.asked.keys().copied().collect(), cells })
    }

    fn ends(&mut self, from: MemberKey, theirs: &[CellKey]) -> Compared {
        let more = !self.next.is_empty() || self.found.len() >= MOST;
        let mut other: BTreeMap<_, _> = std::mem::take(&mut self.found).into_iter().take(MOST).collect();
        let mut unsure = unsure_of(&*self.state, &*self.mine, self.before.as_deref(), &other.keys().copied().collect());
        unsure.extend(theirs.iter().filter(|c| other.contains_key(c)));
        other.retain(|c, _| !unsure.contains(c));
        Compared { from, at: self.at, other, unsure, more }
    }
}

/// How long everybody is waited for before those who have said something decide: a round, and time for the answers.
const ALL_SAY: Duration = Duration::from_secs(45);
/// How soon somebody is asked again for a place that they were to give.
const GIVES: Duration = Duration::from_secs(20);

/// A place of which not all have the same.
#[derive(Clone, Debug)]
struct Disputed {
    mine: Hash,
    since: HostTime,
    says: BTreeMap<MemberKey, Hash>,
    asked: Option<HostTime>,
}

/// What each has of the places that aren't the same, as they said last.
#[derive(Clone, Debug, Default)]
pub struct Versions(BTreeMap<CellKey, Disputed>);

impl Versions {
    /// The places in dispute.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn heard(&mut self, c: &Compared, now: HostTime) {
        for (cell, (mine, theirs)) in &c.other {
            let new = Disputed { mine: *mine, since: now, says: BTreeMap::new(), asked: None };
            let d = self.0.entry(*cell).or_insert_with(|| new.clone());
            if d.mine != *mine {
                // An edit, or it has been put right: what the others said was of something else.
                *d = new;
            }
            d.says.insert(c.from, *theirs);
        }
        self.0.retain(|cell, d| {
            if c.unsure.contains(cell) {
                d.says.remove(&c.from);
            } else if !c.more && !c.other.contains_key(cell) {
                d.says.insert(c.from, d.mine);
            }
            d.says.values().any(|h| *h != d.mine) || c.unsure.contains(cell)
        });
    }

    /// The places where another version than this member's counts, each with the hash here and that one, and with one of `linked` who has it: they are to be asked for it now. Each counts once, this member too.
    /// Whatever they send that isn't that very version was never voted on (@design-reviewer).
    pub fn wrong_here(
        &mut self,
        linked: &[MemberKey],
        now: HostTime,
    ) -> BTreeMap<MemberKey, BTreeMap<CellKey, (Hash, Hash)>> {
        let mut out: BTreeMap<MemberKey, BTreeMap<CellKey, (Hash, Hash)>> = BTreeMap::new();
        for (cell, d) in &mut self.0 {
            let said = |m: &&MemberKey| d.says.contains_key(*m);
            let all_said = linked.iter().all(|m| said(&m)) || now >= d.since.plus(ALL_SAY);
            if !all_said || d.asked.is_some_and(|t| now < t.plus(GIVES)) {
                continue;
            }
            let mut have: BTreeMap<Hash, usize> = BTreeMap::from([(d.mine, 1)]);
            linked.iter().filter_map(|m| d.says.get(m)).for_each(|h| *have.entry(*h).or_default() += 1);
            let best = have.into_iter().max_by_key(|(h, n)| (*n, *h != Hash::ZERO, std::cmp::Reverse(*h)));
            let Some((best, _)) = best.filter(|(h, _)| *h != d.mine) else { continue };
            if let Some(m) = linked.iter().filter(|m| d.says.get(*m) == Some(&best)).min() {
                d.asked = Some(now);
                out.entry(*m).or_default().insert(*cell, (d.mine, best));
            }
        }
        out
    }

    /// It has been put right here, or is to be compared anew.
    pub fn is_right(&mut self, cell: &CellKey) {
        self.0.remove(cell);
    }
}

/// Those of `cells` of which `state` says nothing that counts: only a copy, or a guess, or somebody was there by what this member knows. Not everybody hears of all at the same time, and what
/// the other one takes for quiet isn't in `quiet` then, though something lies there (@chunks-reviewer).
///
/// Nor what isn't as it was in `before`, this member's state from before the quiet time, or everything if there is none (@design-reviewer).
fn unsure_of(
    state: &dyn Part,
    quiet: &dyn Quiet,
    before: Option<&dyn Part>,
    cells: &BTreeSet<CellKey>,
) -> BTreeSet<CellKey> {
    if cells.is_empty() {
        return BTreeSet::new();
    }
    let Some(before) = before else { return cells.clone() };
    let was: BTreeMap<CellKey, Hash> = before.cells_as_they_are(cells).into_iter().map(|c| (c.cell, c.hash)).collect();
    let is = state.cells_as_they_are(cells).into_iter();
    let is_busy = |c: &CellIs| c.hash != Hash::ZERO && quiet.cell(&c.cell).is_none();
    let has_changed = |c: &CellIs| was.get(&c.cell) != Some(&c.hash);
    is.filter(|c| !c.sure || is_busy(c) || has_changed(c) || state.is_old(&c.cell)).map(|c| c.cell).collect()
}

/// What was quiet in a state, worked out once. `None` if nobody can say.
type Known = (Arc<dyn Part>, Option<Arc<dyn Quiet>>);

/// This member's comparisons, and what others ask for theirs.
#[derive(Clone, Debug, Default)]
pub(crate) struct Comparing {
    last_re: u32,
    walks: BTreeMap<MemberKey, Walk>,
    /// When each is asked next.
    next: BTreeMap<MemberKey, HostTime>,
    asked: BTreeMap<MemberKey, Asks>,
    quiet: BTreeMap<Frame, Known>,
    /// Answers that weren't what they were to be.
    pub wrong: u64,
}

impl Comparing {
    fn quiet_of(&mut self, at: Frame, state: &Arc<dyn Part>, frames: u64) -> Option<Arc<dyn Quiet>> {
        if let Some((of, q)) = self.quiet.get(&at)
            && Arc::ptr_eq(of, state)
        {
            return q.clone();
        }
        let q = state.quiet(frames);
        self.quiet.insert(at, (Arc::clone(state), q.clone()));
        q
    }

    /// One tick: answers who has asked, and asks each of `of` who is due, as of `at`, one of the states that `kept` gives. Nobody may have been in a place for `frames` steps;
    /// `kept` also gives, with `true`, the newest state from at least so long before a frame.
    pub fn step(
        &mut self,
        line: LineId,
        of: &[MemberKey],
        (at, frames): (Option<Frame>, u64),
        kept: &dyn Fn(Frame, bool) -> Option<Arc<dyn Part>>,
        now: HostTime,
    ) -> Vec<(MemberKey, Msg)> {
        let mut out = Vec::new();
        let before = |f: Frame| kept(f, true);
        let kept = |f: Frame| kept(f, false);
        for (asker, a) in std::mem::take(&mut self.asked) {
            let state = kept(a.at);
            let quiet = state.as_ref().and_then(|s| self.quiet_of(a.at, s, frames));
            let (mut root, mut nodes, mut unsure) = (Hash::ZERO, Vec::new(), Vec::new());
            if let Some((state, q)) = state.zip(quiet) {
                root = q.root();
                // Whoever has the same needs none of it.
                let cubes = a.cubes.iter().filter(|_| a.root != root).take(AT_ONCE);
                nodes = cubes.filter_map(|c| Some((*c, q.node(c)?))).collect();
                unsure =
                    unsure_of(&*state, &*q, before(a.at).as_deref(), &a.cells.iter().take(MOST).copied().collect())
                        .into_iter()
                        .collect();
            }
            out.push((asker, Msg::QuietSays { at: Key::new(line, a.at), root, re: a.re, nodes, unsure }));
        }
        self.quiet.retain(|f, _| kept(*f).is_some());
        for (of, _) in self.walks.extract_if(.., |_, w| now > w.until) {
            self.next.insert(of, now.plus(AGAIN));
        }
        self.next.retain(|m, _| of.contains(m));
        self.walks.retain(|m, _| of.contains(m));
        let Some((at, state)) = at.and_then(|f| Some((f, kept(f)?))) else { return out };
        for m in of {
            // Not all at once.
            let first = now.plus(Duration::from_millis(20 * u64::from(m.0[0])));
            let next = *self.next.entry(*m).or_insert(first);
            if now < next || self.walks.contains_key(m) {
                continue;
            }
            self.next.insert(*m, now.plus(EVERY));
            let Some(mine) = self.quiet_of(at, &state, frames) else { continue };
            let walk = Walk {
                at,
                re: 0,
                until: now,
                rounds: 0,
                mine,
                state: Arc::clone(&state),
                before: before(at),
                root: None,
                asked: BTreeMap::new(),
                next: BTreeMap::new(),
                found: BTreeMap::new(),
                last: false,
            };
            self.walks.insert(*m, walk);
            out.extend(self.goes_on(line, m, now));
        }
        out
    }

    fn goes_on(&mut self, line: LineId, of: &MemberKey, now: HostTime) -> Option<(MemberKey, Msg)> {
        self.last_re = self.last_re.wrapping_add(1);
        let Some(Asks { at, root, re, cubes, cells }) = self.walks.get_mut(of)?.asks(self.last_re, now) else {
            self.walks.remove(of);
            return None;
        };
        Some((*of, Msg::QuietAsk { at: Key::new(line, at), root, re, cubes, cells }))
    }

    pub fn on_ask(&mut self, asker: MemberKey, asks: Asks) {
        self.asked.insert(asker, asks);
    }

    /// Whether it was asked for and is an answer, and what it came to: the next question, or the end of it.
    pub fn on_says(
        &mut self,
        line: LineId,
        from: MemberKey,
        says: Says,
        now: HostTime,
    ) -> (bool, Option<(MemberKey, Msg)>, Option<Compared>) {
        let Some(w) = self.walks.get_mut(&from).filter(|w| w.re == says.re && w.at == says.at) else {
            return (false, None, None);
        };
        let went = w.hear(from, says);
        if matches!(went, Went::On) {
            return (true, self.goes_on(line, &from, now), None);
        }
        self.walks.remove(&from);
        match went {
            Went::Done(c) => {
                // Something is left to be found, or somebody is putting it right.
                if c.more || !c.other.is_empty() {
                    self.next.insert(from, now.plus(EVERY / 2));
                }
                (true, None, Some(c))
            }
            Went::Wrong => {
                self.wrong += 1;
                (false, None, None)
            }
            _ => {
                self.next.insert(from, now.plus(AGAIN));
                (true, None, None)
            }
        }
    }

    pub fn only_with(&mut self, members: &[MemberKey]) {
        self.asked.retain(|m, _| members.contains(m));
        self.walks.retain(|m, _| members.contains(m));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::{Lack, ObjectId, QuietTree, SharedCell};

    const LINE: LineId = LineId(Hash([7; 32]));
    const A: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);
    const AT: Frame = Frame(360);

    /// Cells, each with a number for what lies in it; those that somebody was in; and those that are only copies.
    #[derive(Clone, Debug, Default)]
    struct Has {
        cells: BTreeMap<CellKey, u8>,
        busy: BTreeSet<CellKey>,
        old: BTreeSet<CellKey>,
    }

    impl Part for Has {
        fn common(&self) -> Hash {
            Hash::ZERO
        }
        fn lacks(&self, _: &MemberKey) -> Vec<Lack> {
            Vec::new()
        }
        fn open(&self) -> Vec<(ObjectId, Option<CellKey>)> {
            Vec::new()
        }
        fn knows(&self, _: &MemberKey, _: ObjectId) -> bool {
            false
        }
        fn cells(&self, _: &MemberKey, _: &MemberKey, _: &[Lack]) -> Vec<SharedCell> {
            Vec::new()
        }
        fn shares(&self, _: &MemberKey, _: &MemberKey, _: &CellKey, _: &[Lack]) -> bool {
            false
        }
        fn thing(&self, _: ObjectId) -> Option<(CellKey, Hash)> {
            None
        }
        fn alone(&self, _: &MemberKey, _: &CellKey) -> bool {
            false
        }
        fn has_all(&self, _: &MemberKey, _: &MemberKey, _: &Lack) -> bool {
            false
        }
        fn cells_as_they_are(&self, cells: &BTreeSet<CellKey>) -> Vec<CellIs> {
            let hash = |c: &CellKey| self.cells.get(c).map_or(Hash::ZERO, |n| Hash([*n; 32]));
            cells.iter().map(|c| CellIs { cell: *c, hash: hash(c), sure: true }).collect()
        }
        fn is_old(&self, cell: &CellKey) -> bool {
            self.old.contains(cell)
        }
        fn quiet(&self, _: u64) -> Option<Arc<dyn Quiet>> {
            let all = self.cells.iter().filter(|(c, _)| !self.busy.contains(c));
            Some(Arc::new(QuietTree(Cubes::new(all.map(|(c, n)| (*c, Hash([*n; 32])))))))
        }
    }

    fn cell(level: i32, x: i128, y: i128) -> CellKey {
        CellKey { level, c: [x, y, 0] }
    }

    /// 1,600 places in which something lies, some of them within others.
    fn domain() -> Has {
        let small = (0..40).flat_map(|x| (0..38).map(move |y| (cell(-5, 3 * x, 5 * y), 1)));
        let large = (0..10).flat_map(|x| (0..8).map(move |y| (cell(0, x - 5, y), 2)));
        Has { cells: small.chain(large).collect(), ..Has::default() }
    }

    fn s(secs: f64) -> HostTime {
        HostTime((secs * 1e9) as i64)
    }

    fn asks_b(of: &mut Comparing, state: &Arc<dyn Part>, now: f64) -> Vec<(MemberKey, Msg)> {
        of.step(LINE, &[B], (Some(AT), 9), &|_, _| Some(state.clone()), s(now))
    }

    /// A asks B, over the wire. What came of it, and how many messages and bytes it took.
    fn compares(a: &Has, b: &Has) -> (Compared, usize, usize) {
        compares_since([a, b], [Some(a), Some(b)])
    }

    /// The same, with what each had a minute before.
    fn compares_since([a, b]: [&Has; 2], was: [Option<&Has>; 2]) -> (Compared, usize, usize) {
        let of = |h: &Has| -> Arc<dyn Part> { Arc::new(h.clone()) };
        let ([of_a, of_b], [was_a, was_b]) = ([of(a), of(b)], was.map(|h| h.map(of)));
        let has_a = |_: Frame, then: bool| if then { was_a.clone() } else { Some(of_a.clone()) };
        let has_b = |_: Frame, then: bool| if then { was_b.clone() } else { Some(of_b.clone()) };
        let (mut asks, mut says) = (Comparing::default(), Comparing::default());
        let (mut messages, mut bytes) = (0, 0);
        let mut over = |m: Msg| {
            let b = m.encode().expect("small enough");
            (messages, bytes) = (messages + 1, bytes + b.len());
            Msg::decode(&b).expect("it is one")
        };
        let first = asks.step(LINE, &[B], (Some(AT), 9), &has_a, s(0.0));
        assert!(first.is_empty(), "nobody is asked before their first turn");
        let mut out = asks.step(LINE, &[B], (Some(AT), 9), &has_a, s(10.0));
        let mut done = None;
        while let Some((to, m)) = out.pop() {
            assert_eq!(to, B);
            let Msg::QuietAsk { at, root, re, cubes, cells } = over(m) else { panic!("a question") };
            says.on_ask(A, Asks { at: at.frame, root, re, cubes, cells });
            for (to, m) in says.step(LINE, &[], (None, 9), &has_b, s(10.0)) {
                assert_eq!(to, A);
                let Msg::QuietSays { at, root, re, nodes, unsure } = over(m) else { panic!("an answer") };
                let is = Says { at: at.frame, root, re, nodes, unsure };
                let (was_asked, next, came) = asks.on_says(LINE, B, is, s(10.0));
                assert!(was_asked);
                out.extend(next);
                done = came.or(done);
            }
        }
        (done.expect("it ends"), messages, bytes)
    }

    fn named(c: &Compared) -> Vec<(CellKey, u8, u8)> {
        c.other.iter().map(|(c, (a, b))| (*c, a.0[0], b.0[0])).collect()
    }

    /// Red with a comparison that goes down the tree though the first hash is the same.
    #[test]
    fn the_same_takes_one_question() {
        let (c, messages, bytes) = compares(&domain(), &domain());
        assert!(c.other.is_empty() && c.unsure.is_empty() && !c.more, "{c:?}");
        assert!(messages == 2 && bytes < 500, "{messages} messages, {bytes} bytes");
        assert!(compares(&Has::default(), &Has::default()).0.other.is_empty());
    }

    /// What is other here, only here or only there is found, all of it and nothing else. Red without looking for what only this member has.
    #[test]
    fn every_place_that_differs_is_named() {
        let (mut a, b) = (domain(), domain());
        a.cells.insert(cell(-5, 60, 100), 9);
        a.cells.remove(&cell(-5, 30, 50));
        a.cells.insert(cell(-9, 77, -300), 8);
        a.cells.insert(cell(3, 1, 1), 7);
        let mut differ = vec![
            (cell(-9, 77, -300), 8, 0),
            (cell(-5, 30, 50), 0, 1),
            (cell(-5, 60, 100), 9, 1),
            (cell(3, 1, 1), 7, 0),
        ];
        differ.sort_unstable();
        let (c, messages, bytes) = compares(&a, &b);
        assert_eq!(named(&c), differ);
        assert!(messages <= 40 && bytes < 60_000, "{messages} messages, {bytes} bytes");
        let back: Vec<_> = differ.iter().map(|(c, a, b)| (*c, *b, *a)).collect();
        assert_eq!(named(&compares(&b, &a).0), back);
        // One of the two has nothing at all.
        let few = Has { cells: BTreeMap::from([(cell(-5, 1, 1), 4), (cell(-5, 9, 1), 5)]), ..Has::default() };
        let of = |a: &Has, b: &Has| named(&compares(a, b).0);
        assert_eq!(of(&few, &Has::default()), [(cell(-5, 1, 1), 4, 0), (cell(-5, 9, 1), 5, 0)]);
        assert_eq!(of(&Has::default(), &few), [(cell(-5, 1, 1), 0, 4), (cell(-5, 9, 1), 0, 5)]);
    }

    /// Places that somebody is in aren't compared. What one of the two has only as a copy says nothing, whichever it is. Red with only the asker's own copies left out.
    #[test]
    fn what_somebody_is_in_or_has_only_as_a_copy_is_no_mistake() {
        let (mut a, mut b) = (domain(), domain());
        for (x, n) in [(0, 20), (3, 21), (6, 22), (9, 23)] {
            a.cells.insert(cell(-5, x, 0), n);
        }
        for w in [&mut a, &mut b] {
            w.busy.insert(cell(-5, 0, 0));
        }
        a.old.insert(cell(-5, 3, 0));
        b.old.insert(cell(-5, 6, 0));
        let c = compares(&a, &b).0;
        assert_eq!(named(&c), [(cell(-5, 9, 0), 23, 1)]);
        assert_eq!(c.unsure, BTreeSet::from([cell(-5, 3, 0), cell(-5, 6, 0)]));
    }

    /// (@chunks-reviewer) Somebody is heard by one of the two only, so a place is busy for that one and quiet for the other. It is the same at both. Red with a place that isn't quiet taken
    /// for one in which nothing lies.
    #[test]
    fn a_place_that_is_busy_for_one_of_them_is_no_mistake() {
        let (a, mut b) = (domain(), domain());
        let at = [cell(-5, 3, 0), cell(-5, 60, 100)];
        b.busy.extend(at);
        for (a, b) in [(&a, &b), (&b, &a)] {
            let c = compares(a, b).0;
            assert!(c.other.is_empty(), "{c:?}");
            assert_eq!(c.unsure, BTreeSet::from(at));
        }
    }

    /// (@design-reviewer) What moved along with something larger lies where nobody was, and only whoever moved it has it there. They have another state of that place than a minute ago, so it is no
    /// mistake, whoever of the two asks. Nor is anything as long as somebody has no state that old. Red with only their present state looked at.
    #[test]
    fn what_has_changed_within_the_minute_is_no_mistake() {
        let (was, mut now) = (domain(), domain());
        let (left, came, wrong) = (cell(-9, 77, -300), cell(-9, 79, -300), cell(-5, 60, 100));
        let mut had = was.clone();
        had.cells.insert(left, 8);
        now.cells.insert(came, 8);
        // This one was wrong before that, and is found all the same.
        let [mut had_a, mut now_a] = [had.clone(), now];
        had_a.cells.insert(wrong, 9);
        now_a.cells.insert(wrong, 9);
        let c = compares_since([&now_a, &had], [Some(&had_a), Some(&had)]).0;
        assert_eq!((named(&c), &c.unsure), (vec![(wrong, 9, 1)], &BTreeSet::from([left, came])));
        let c = compares_since([&had, &now_a], [Some(&had), Some(&had_a)]).0;
        assert_eq!((named(&c), &c.unsure), (vec![(wrong, 1, 9)], &BTreeSet::from([left, came])));
        for was in [[None, Some(&had)], [Some(&had_a), None]] {
            let c = compares_since([&now_a, &had], was).0;
            assert!(c.other.is_empty() && c.unsure.len() == 3, "{c:?}");
        }
    }

    /// Everything differs: it names as many as it may, and says that there are more.
    #[test]
    fn a_whole_other_domain_costs_no_more_than_what_is_named() {
        let mut a = domain();
        a.cells.values_mut().for_each(|n| *n += 100);
        let (c, _, bytes) = compares(&a, &domain());
        assert!(c.more && c.other.len() == MOST, "{}", c.other.len());
        assert!(bytes < 300_000, "{bytes} bytes");
    }

    /// What three members, of whom each compares with both others, come to: which of them are to change it, and to whose.
    fn who_changes(of: [u8; 3]) -> Vec<Option<u8>> {
        let key = |n: usize| MemberKey([n as u8 + 1; 32]);
        let hash = |n: u8| Hash([n; 32]);
        let place = cell(-5, 1, 1);
        let each = |me: usize| {
            let mut v = Versions::default();
            let others: Vec<usize> = (0..3).filter(|n| *n != me).collect();
            for (i, n) in others.iter().enumerate() {
                let differs = (of[me] != of[*n]).then_some((place, (hash(of[me]), hash(of[*n]))));
                let c = Compared {
                    from: key(*n),
                    at: AT,
                    other: differs.into_iter().collect(),
                    unsure: BTreeSet::new(),
                    more: false,
                };
                assert!(v.wrong_here(&[key(others[0]), key(others[1])], s(0.0)).is_empty(), "not all have said it");
                v.heard(&c, s(i as f64));
                // Whoever said the same before it was known that somebody has another has to say it again.
                if i == 1 && !v.is_empty() && of[me] == of[others[0]] {
                    let same = Compared { from: key(others[0]), other: BTreeMap::new(), ..c };
                    v.heard(&same, s(2.0));
                }
            }
            let linked: Vec<MemberKey> = others.iter().map(|n| key(*n)).collect();
            let wrong = v.wrong_here(&linked, s(3.0));
            assert!(v.wrong_here(&linked, s(4.0)).is_empty(), "it is on its way");
            wrong.iter().next().map(|(m, cells)| {
                let theirs = of[usize::from(m.0[0]) - 1];
                assert_eq!(cells[&place], (hash(of[me]), hash(theirs)));
                theirs
            })
        };
        (0..3).map(each).collect()
    }

    /// Red with the asker's own version left out of the count: two would swap.
    #[test]
    fn everybody_ends_with_the_version_that_most_have() {
        assert_eq!(who_changes([5, 9, 9]), [Some(9), None, None]);
        assert_eq!(who_changes([9, 5, 9]), [None, Some(9), None]);
        assert_eq!(who_changes([0, 0, 9]), [None, None, Some(0)], "most say that nothing lies there");
        assert_eq!(who_changes([7, 5, 9]), [Some(5), None, Some(5)], "a lot decides");
        assert_eq!(who_changes([0, 5, 9]), [Some(5), None, Some(5)], "rather something than nothing");
        assert_eq!(who_changes([4, 4, 4]), [None, None, None]);
    }

    /// Somebody who says nothing isn't waited for forever, and what an edit has changed since is no dispute any more. Red with a vote kept that was about something else.
    #[test]
    fn a_dispute_ends_with_an_edit_and_does_not_wait_for_ever() {
        let place = cell(-5, 1, 1);
        let says = |from, mine: u8, theirs: u8| Compared {
            from,
            at: AT,
            other: BTreeMap::from([(place, (Hash([mine; 32]), Hash([theirs; 32])))]),
            unsure: BTreeSet::new(),
            more: false,
        };
        let c = MemberKey([3; 32]);
        let mut v = Versions::default();
        v.heard(&says(B, 9, 5), s(0.0));
        assert!(v.wrong_here(&[B, c], s(44.0)).is_empty());
        assert_eq!(
            v.wrong_here(&[B, c], s(46.0)),
            BTreeMap::from([(B, BTreeMap::from([(place, (Hash([9; 32]), Hash([5; 32])))]))])
        );
        v.heard(&says(c, 1, 2), s(47.0));
        assert!(v.wrong_here(&[B, c], s(70.0)).is_empty(), "nobody has said anything of the new one but C");
        let unsure = Compared { other: BTreeMap::new(), unsure: BTreeSet::from([place]), ..says(c, 1, 2) };
        v.heard(&unsure, s(71.0));
        assert!(v.wrong_here(&[B, c], s(200.0)).is_empty(), "C can't say any more");
        v.is_right(&place);
        assert!(v.is_empty());
    }

    /// Somebody sends a node that isn't the one they named: that is no comparison. Whoever hasn't got the state is asked again soon. Red with a node taken as it comes.
    #[test]
    fn a_node_that_was_not_named_ends_it() {
        let a: Arc<dyn Part> = Arc::new(domain());
        let begins = || {
            let mut asks = Comparing::default();
            assert!(asks_b(&mut asks, &a, 0.0).is_empty());
            let out = asks_b(&mut asks, &a, 10.0);
            let [(_, Msg::QuietAsk { re, .. })] = &out[..] else { panic!("{out:?}") };
            let re = *re;
            (asks, re)
        };
        let node = CubeNode { cube: cell(-5, 0, 0), cell: Some(Hash([1; 32])), children: Vec::new() };
        let says = |re, root| Says { at: AT, root, re, nodes: vec![(EVERYTHING, node.clone())], unsure: vec![] };
        let (mut asks, re) = begins();
        assert_eq!(asks.on_says(LINE, B, says(re, Hash([9; 32])), s(10.0)), (false, None, None));
        assert_eq!(asks.wrong, 1);
        let (mut asks, re) = begins();
        assert_eq!(asks.on_says(LINE, B, says(re, Hash::ZERO), s(10.0)), (true, None, None));
        assert_eq!(asks_b(&mut asks, &a, 12.0).len(), 0);
        assert_eq!(asks_b(&mut asks, &a, 16.0).len(), 1);
    }
}
