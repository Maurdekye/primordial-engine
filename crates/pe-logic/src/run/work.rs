//! All scripts' work in one step (docs/spec/logic.md 4.5): one budget, in fuel, over both stages.
//!
//! What a call costs is what its script ran plus the host's work for it, priced from the call's objects, rows and
//! commands. It is never what this machine did: a column it didn't copy again costs the same as on a machine that had to.
//! So every machine runs out at the same call. Nor is it how much else the world holds: the same calls cost the same
//! among thousands of objects they don't touch, though today's columns, one sorted table each, take longer then.

use super::*;

/// How many units of fuel all of a world's scripts together may use in one step ([`RunSettings::fuel_per_step`]).
pub const STEP_FUEL: u64 = 60_000_000;

/// A script that used more than this part of the budget may be the one that is stopped when it runs out.
pub const SMALL_SHARE: u64 = 256;

/// What failed work may use of a step besides the budget: three quarters as much again ([`Work::blame`]). That is room for
/// a call that never ends (a quarter), once more for the object to blame, and for the search among the others.
pub(super) fn failures(budget: u64) -> u64 {
    budget / 4 * 3
}

// The prices, in fuel [V `tests/work.rs`, `time_of_a_unit_of_work`, and `tests/acts.rs`: what each kind of work takes
// against what it costs]. Part of [`crate::identity`] through [`PRICES`].

/// A system with a place in the order, whether or not it has objects.
const SYSTEM: u64 = 5_000;
/// Looking for one object in one column, to find a system's objects: for each in the shortest column it needs, which is
/// never longer than its script's own list of objects.
const STEP: u64 = 4;
/// One batch: its services, and a copy of the store for each.
const BATCH: u64 = 8_000;
/// One bound object in a call.
const ROW: u64 = 300;
/// An ancestor an object's pose is composed with.
pub(super) const ANCESTOR: u64 = 256;
/// Bytes the host copies or compares for a unit.
const BYTES: u64 = 16;
/// A row a call changed: checked, and written.
const CHANGED: u64 = 1_000;
/// A command.
const COMMAND: u64 = 2_000;
/// An object a command walks: a copy's source or a destroyed object, and what is beneath it.
const WALKED: u64 = 1_000;
/// An object a command makes.
const OBJECT: u64 = 13_000;
/// An object a command removes: a script must be able to remove all it may have made ([`MAX_SCRIPT_OBJECTS`]) in one step.
const REMOVED: u64 = 8_000;
/// A script's first run in a frame, besides the bytes of its memory.
const WAKE: u64 = 4_000;
/// Bytes of it for a unit: with hundreds of scripts none of it is in the processor's cache.
const WAKE_BYTES: u64 = 4;
/// A link's run on one object, besides the bytes of its memory, what it ran, and what it wrote ([`Turns`]).
const LINK_RUN: u64 = 3_000;
/// Bytes of it for a unit: it is only compared, one run after another.
const LINK_BYTES: u64 = 32;
/// A search near an object, and in it each object in the cells it looks in and each one found.
pub(super) const NEAR: u64 = 4_000;
pub(super) const NEAR_LOOKED: u64 = 48;
pub(super) const NEAR_FOUND: u64 = 32;

/// Every price, for [`crate::identity`]: a machine with others would run out at another call.
pub(crate) const PRICES: [u64; 18] = [
    SYSTEM,
    STEP,
    BATCH,
    ROW,
    ANCESTOR,
    BYTES,
    CHANGED,
    COMMAND,
    WALKED,
    OBJECT,
    REMOVED,
    WAKE,
    WAKE_BYTES,
    LINK_RUN,
    LINK_BYTES,
    NEAR,
    NEAR_LOOKED,
    NEAR_FOUND,
];

/// What the scripts have used of the frame under way.
#[derive(Clone, Debug, Default)]
pub(super) struct Work {
    budget: u64,
    spent: u64,
    by_script: BTreeMap<ScriptKey, u64>,
    /// The budget ran out: no script runs until the next frame.
    pub(super) over: bool,
    /// The scripts whose memory was made ready this frame.
    pub(super) woken: BTreeSet<ScriptKey>,
    /// What failed calls and the search for the objects they failed on have used, of [`failures`].
    failed: u64,
    failed_by: BTreeMap<ScriptKey, Failures>,
    /// Whose failure is being looked into: the work goes to its account meanwhile.
    search: Option<ScriptKey>,
}

/// What one script's failures used in a step, and what the first of them was.
#[derive(Clone, Debug)]
struct Failures {
    used: u64,
    first: Failed,
}

impl Work {
    pub(super) fn at_start(budget: u64) -> Work {
        Work { budget, ..Work::default() }
    }

    /// Takes `n` from the budget for script `payer`, or what is left if that is less, which ends the step.
    fn pay(&mut self, payer: ScriptKey, n: u64) -> Result<(), Fault> {
        let left = self.left();
        let took = n.min(left);
        match self.search {
            Some(by) => {
                self.failed += took;
                self.failed_by.get_mut(&by).expect("a search follows a failure").used += took;
            }
            None => {
                self.spent += took;
                *self.by_script.entry(payer).or_insert(0) += took;
            }
        }
        if n > left { Err(Fault::StepFuel { budget: self.budget }) } else { Ok(()) }
    }

    /// What is left for the work under way.
    fn left(&self) -> u64 {
        if self.search.is_some() { failures(self.budget) - self.failed } else { self.budget - self.spent }
    }

    /// `f` failed in a call for script `payer` that began when `before` was used of the budget. What the call used goes to
    /// the failing script's account and takes no room from anyone, as far as failures may go in one step.
    pub(super) fn blame(&mut self, f: &Failed, payer: ScriptKey, before: u64) {
        let took = (self.spent - before).min(failures(self.budget) - self.failed);
        self.spent -= took;
        if let Some(n) = self.by_script.get_mut(&payer) {
            *n -= took;
        }
        self.failed += took;
        self.account(f).used += took;
    }

    fn account(&mut self, f: &Failed) -> &mut Failures {
        self.failed_by.entry(f.script).or_insert_with(|| Failures { used: 0, first: f.clone() })
    }

    /// From here until [`Work::end_search`] all work is for finding out what `f` failed on.
    pub(super) fn search(&mut self, f: &Failed) {
        self.account(f);
        self.search = Some(f.script);
    }

    pub(super) fn searching(&self) -> bool {
        self.search.is_some()
    }

    pub(super) fn end_search(&mut self) {
        self.search = None;
    }

    /// The first failure of the script whose failures used the most, once they have used up what failures may.
    pub(super) fn worst(&self) -> Option<Failed> {
        let most = self.failed_by.iter().max_by_key(|(k, f)| (f.used, **k));
        most.filter(|_| self.failed == failures(self.budget)).map(|(_, f)| f.first.clone())
    }

    /// Whether more than half the budget is used: from here on, what one script did can decide what another gets to do
    /// (3.5a). The same goes for what failures may use.
    pub(super) fn past_half(&self) -> bool {
        self.spent > self.budget / 2 || self.failed > failures(self.budget) / 2
    }

    /// What is used of the budget.
    pub(super) fn spent(&self) -> u64 {
        self.spent
    }

    /// All that the step's scripts have used, failed work too.
    pub(super) fn total(&self) -> u64 {
        self.spent + self.failed
    }

    /// Who is stopped when the budget runs out (4.5): of those that used more than their small share, or of all that ran
    /// if none did, the newest that a guest committed, or the newest if none of them is a guest's. `by` says it of a script
    /// ([`Loaded::stops_by`]). Of two that activated together, the one with the later key.
    pub(super) fn heaviest_newcomer(&self, by: impl Fn(&ScriptKey) -> Option<(bool, Frame)>) -> Option<ScriptKey> {
        let small = self.budget / SMALL_SHARE;
        let newest = |over: u64| {
            let ran = self.by_script.iter().filter(|&(_, &n)| n > over).map(|(k, _)| *k);
            ran.max_by_key(|k| (by(k).unwrap_or((false, Frame(0))), *k))
        };
        newest(small).or_else(|| newest(0))
    }
}

/// The budget as one call spends it: everything goes to the script whose call it is, a method's work too.
pub(super) struct Purse<'a> {
    pub(super) work: &'a mut Work,
    pub(super) payer: ScriptKey,
    /// Where a run that takes turns ([`Turns`]) adds up what it costs, instead of taking it from the budget.
    pub(super) turn: Option<&'a mut u64>,
}

impl Purse<'_> {
    pub(super) fn pay(&mut self, n: u64) -> Result<(), Fault> {
        if let Some(used) = &mut self.turn {
            **used += n;
            return Ok(());
        }
        self.work.pay(self.payer, n)
    }

    /// What is left for a call.
    pub(super) fn left(&self) -> u64 {
        if self.turn.is_some() { u64::MAX } else { self.work.left() }
    }

    /// A system's call on `objects`, those with a row of every component in `join` ([`Loaded::join`]).
    pub(super) fn system(
        &mut self,
        plan: &Plan,
        join: &[ComponentId],
        objects: &[ObjectId],
        store: &SimStore,
    ) -> Result<(), Fault> {
        let shortest = join.iter().map(|&c| store.count(c)).min().unwrap_or(0);
        let mut n = SYSTEM + STEP * (shortest * join.len()) as u64 + ROW * objects.len() as u64;
        if plan.bound.iter().any(|b| b.id == pose::ID && b.through.is_none()) {
            n += objects.iter().map(|&o| ancestors(store, o) * ANCESTOR).sum::<u64>();
        }
        self.pay(n)
    }

    /// Making the memory of script `key` ready, `bytes` of it, at its first run in the frame.
    pub(super) fn wake(&mut self, key: ScriptKey, bytes: usize) -> Result<(), Fault> {
        if self.work.woken.insert(key) { self.pay(wake(bytes)) } else { Ok(()) }
    }

    /// One batch of `rows` objects over `bound`: each column in, and what may have changed compared.
    pub(super) fn batch(&mut self, bound: &[Bound], rows: usize) -> Result<(), Fault> {
        let bytes: u64 = bound.iter().map(|b| b.size as u64 * if b.access == Access::Write { 2 } else { 1 }).sum();
        self.pay(BATCH + bytes * rows as u64 / BYTES)
    }

    /// Writing `rows`.
    pub(super) fn rows(&mut self, rows: &Rows) -> Result<(), Fault> {
        self.pay(written(rows))
    }

    /// Reading `bytes` of command records.
    pub(super) fn records(&mut self, bytes: usize) -> Result<(), Fault> {
        self.pay(bytes as u64 / BYTES)
    }

    /// A command that walks `walked` objects and makes `made`.
    pub(super) fn command(&mut self, walked: usize, made: usize) -> Result<(), Fault> {
        self.pay(COMMAND + WALKED * walked as u64 + OBJECT * made as u64)
    }

    /// Removing `n` objects, besides the command.
    pub(super) fn removed(&mut self, n: usize) -> Result<(), Fault> {
        self.pay(REMOVED * n as u64)
    }
}

pub(super) fn written(rows: &[(ComponentId, ObjectId, Vec<u8>)]) -> u64 {
    let bytes: usize = rows.iter().map(|r| r.2.len()).sum();
    CHANGED * rows.len() as u64 + bytes as u64 / BYTES
}

/// What the links (3.7) and the systems that wait for a change (3.5b) may use of a frame, in fuel, where they are due,
/// apart from the budget of the systems that run in every step: half as much again. So neither keeps the other from
/// running, and no script is stopped because much of it is due at once.
///
/// Half of it is split into an equal share for each such system of every script, so that one that is always due
/// doesn't keep another from running; the other half goes to whoever comes first in the order. Below, "link" is either.
#[derive(Clone, Debug, Default)]
pub(super) struct Turns {
    each: u64,
    free: u64,
    /// What was used of the two, never more than both.
    spent: u64,
    /// What the last pass used beyond them.
    over: u64,
    /// While less than this is spent, twice as much would keep no link waiting.
    calm: u64,
}

impl Turns {
    /// For a frame with `links` links in scripts that may run, beside a budget of `fuel` for the systems.
    pub(super) fn at_start(fuel: u64, links: usize) -> Turns {
        let half = fuel / 4;
        Turns { each: (half / links.max(1) as u64).max(1), free: half, spent: 0, over: 0, calm: half / 2 }
    }

    /// The most fuel one run may use.
    pub(super) fn one(fuel: u64) -> u64 {
        fuel / 4
    }

    /// Whether a link that has used `used` in its pass may run on one more object. **This alone decides that a link
    /// waits** (3.7): always true, and every link that is due runs in the same step whatever it costs.
    pub(super) fn another(&self, used: u64) -> bool {
        used < self.each + self.free
    }

    /// A link's pass is over. What it used beyond its share and what was left of the free half is paid for by
    /// [`Turns::settle`].
    pub(super) fn end(&mut self, used: u64) {
        let beyond = used.saturating_sub(self.each);
        let free = beyond.min(self.free);
        self.free -= free;
        self.over = beyond - free;
        self.spent += used - self.over;
    }

    /// Takes what the last pass used beyond the turns from the budget of all scripts, for its script `payer`. Every pass
    /// may run once, whatever that takes, so without this nothing would limit what they use together.
    pub(super) fn settle(&mut self, work: &mut Work, payer: ScriptKey) -> Result<(), Fault> {
        match std::mem::take(&mut self.over) {
            0 => Ok(()),
            over => work.pay(payer, over),
        }
    }

    pub(super) fn spent(&self) -> u64 {
        self.spent
    }

    /// Whether enough is spent that what a partial replay adds could make a link wait (3.5a).
    pub(super) fn crowded(&self) -> bool {
        self.spent > self.calm
    }
}

/// What a link's run on one object costs: its memory is `bytes` long, it used `used`, it wrote `rows`, and it read the
/// poses of objects with `above` ancestors in all.
pub(super) fn link_run(bytes: usize, used: u64, rows: &[(ComponentId, ObjectId, Vec<u8>)], above: u64) -> u64 {
    LINK_RUN + bytes as u64 / LINK_BYTES + used + written(rows) + ANCESTOR * above
}

fn wake(bytes: usize) -> u64 {
    WAKE + bytes as u64 / WAKE_BYTES
}

/// [`Purse::wake`] for a method's script, on its caller's fuel.
pub(super) fn wake_on(
    fuel: &mut i64,
    woken: &mut BTreeSet<ScriptKey>,
    key: ScriptKey,
    bytes: usize,
) -> Result<(), Fault> {
    if woken.insert(key) { charge(fuel, wake(bytes), "waking a script") } else { Ok(()) }
}

pub(super) fn ancestors(store: &SimStore, object: ObjectId) -> u64 {
    std::iter::successors(store.parent(object), |&p| store.parent(p)).count() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// However many links are due and whatever one run of each takes, a frame ends within the turns and the budget: what
    /// goes beyond the turns is the budget's, and its payer can be stopped for it.
    #[test]
    fn what_links_use_beyond_their_turns_comes_out_of_the_budget() {
        const FUEL: u64 = 1_000;
        let (small, large) = (Hash([1; 32]), Hash([2; 32]));
        let (mut turns, mut work) = (Turns::at_start(FUEL, 10), Work::at_start(FUEL));
        let mut pass = |script, used| {
            assert!(turns.another(0), "each may run once");
            turns.end(used);
            (turns.settle(&mut work, script).is_ok(), turns.spent(), work.spent())
        };
        // A share is 25, and 250 are free.
        assert_eq!(pass(small, 25), (true, 25, 0));
        assert_eq!(pass(large, 225), (true, 250, 0));
        assert_eq!(pass(large, 225), (true, 325, 150), "what is left of the free half first");
        for k in 1..=4 {
            assert_eq!(pass(large, 225), (true, 325 + 25 * k, 150 + 200 * k));
        }
        assert_eq!(pass(small, 25), (true, 450, 950), "one within its share still pays nothing");
        assert_eq!(pass(large, 225), (false, 475, 1_000));
        assert_eq!(work.heaviest_newcomer(|_| None), Some(large));
    }

    /// (4.5, world-model.md 7.8a) Of those that used more than their small share, a guest's goes first, however old it is,
    /// and then the newest. One that used less is no one's trouble, whoever committed it.
    #[test]
    fn of_the_heavy_ones_a_guests_goes_first_then_the_newest() {
        let budget = 10 * SMALL_SHARE;
        let (light, old, new) = (Hash([1; 32]), Hash([2; 32]), Hash([3; 32]));
        let mut work = Work::at_start(budget);
        assert!(work.pay(light, budget / SMALL_SHARE).is_ok());
        assert!(work.pay(old, budget / 2).is_ok());
        assert!(work.pay(new, budget).is_err());
        let at = |k: &ScriptKey| Frame(if *k == old { 1 } else { 2 });
        let of = |guest: ScriptKey| work.heaviest_newcomer(|k| Some((*k == guest, at(k))));
        assert_eq!(of(old), Some(old), "a guest's old one before anyone's new one");
        assert_eq!(of(new), Some(new));
        assert_eq!(of(light), Some(new), "a guest's light one stays, and the newest of the others goes");
    }
}
