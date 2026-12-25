//! All scripts' work in one step (docs/spec/logic.md 4.5): one budget, in fuel, over both stages, for each cell of the world
//! or for all of it.
//!
//! **What an object costs** is what its script ran for it plus the host's work, priced from its rows and commands. It is
//! never what this machine did: a column it didn't copy again costs the same as on a machine that had to. Nor is it who else
//! is there: a call covers objects of many cells, and which ones depends on what this machine has. So a cell pays for what
//! finding and calling would cost if it were alone ([`Call`]). Every machine that has a cell runs out in it at the same call.
//!
//! **Cells are looked up only when it matters.** A cell alone never costs more than everything together. So as long as that
//! stays within the limits of one, no cell is over any, and only a record is kept ([`Entry`]). When it doesn't, the accounts
//! of the cells are made from the record, and from then on each object's work goes to its own.

use std::collections::{HashMap, VecDeque};

use pe_core::coords::CellKey;

use super::*;

/// How many units of fuel all of a world's scripts together may use in one step ([`RunSettings::fuel_per_step`]).
pub const STEP_FUEL: u64 = 60_000_000;

/// A script that used more than this part of the budget may be the one that is stopped when it runs out.
pub const SMALL_SHARE: u64 = 256;

/// What failed work may use of a step besides the budget: three quarters as much again ([`Work::fail`]). That is room for a
/// run that never ends (a quarter) on two objects, but not on three.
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
/// A script's first run in a frame, besides the bytes of its memory. Whoever calls a method may need its script too, and
/// pays for all it can reach beforehand: when the first call comes depends on which other objects are there.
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

/// What a run in every step pays that asked for something outside its cell and did nothing, however much less it cost, by whether its
/// script can search: whoever can't do it isn't told of such a run, so all have to count the same for it ([`Plan::quiet`]).
pub(super) const QUIET: u64 = 2_000;
pub(super) const QUIET_NEAR: u64 = 16_000;

/// Every price, for [`crate::identity`]: a machine with others would run out at another call.
pub(crate) const PRICES: [u64; 20] = [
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
    QUIET,
    QUIET_NEAR,
];

// What others are told of a run's cost ends where the budget does.
const _: () = assert!(STEP_FUEL == pe_world::ran::MOST_COST);

/// Which cell of the world an object lies in as the step begins, or that it has no place in it. All objects of a cell count
/// together, and those without a place too.
pub type CellOf = Arc<dyn Fn(ObjectId) -> Option<CellKey> + Send + Sync>;

/// One system's call as each cell pays for it, besides what its objects do.
#[derive(Clone, Debug)]
pub(super) struct Call {
    pub(super) script: ScriptKey,
    /// Finding its objects goes over all that have the script,
    pub(super) tag: ComponentId,
    /// once for each of so many components.
    pub(super) join: usize,
    /// How many objects fit one batch.
    pub(super) batch: usize,
    /// What each object costs before it does anything.
    pub(super) each: u64,
    /// The scripts it needs, itself and all whose methods it can reach, with what making their memory ready costs, once in a
    /// frame.
    pub(super) wakes: Arc<[(ScriptKey, u64)]>,
    pub(super) objects: Arc<[ObjectId]>,
}

impl Call {
    /// For a cell with `tagged` objects that have the script.
    fn finding(&self, tagged: u64) -> u64 {
        SYSTEM + STEP * tagged * self.join as u64
    }

    /// For one with `n` objects that the system runs on.
    fn calling(&self, n: usize) -> u64 {
        BATCH * n.div_ceil(self.batch) as u64 + self.each * n as u64
    }
}

/// What each object of a call costs, for `plan`'s rows in and out.
pub(super) fn each(plan: &Plan) -> u64 {
    let twice = |b: &Bound| b.size as u64 * if b.access == Access::Write { 2 } else { 1 };
    ROW + plan.bound.iter().map(twice).sum::<u64>() / BYTES
}

/// What was used, in order, as long as nobody needs to know by whom.
#[derive(Clone, Debug)]
enum Entry {
    Call(Call),
    /// What a call for a script used on each of these objects.
    Ran(ScriptKey, Vec<ObjectId>, Vec<u64>),
    /// As [`Work::fail`].
    Failed(ScriptKey, ObjectId, Failed, u64, u64),
    Turn(ObjectId, u64, Arc<[(ScriptKey, u64)]>),
    PassOver(ScriptKey),
}

/// What the scripts have used of the frame under way, in one cell or in all of the world.
#[derive(Clone, Debug, Default)]
struct Account {
    spent: u64,
    by_script: BTreeMap<ScriptKey, u64>,
    /// The budget ran out: no script runs here until the next frame.
    over: bool,
    /// The scripts whose memory was made ready.
    woken: BTreeSet<ScriptKey>,
    /// What failed runs have used, of [`failures`].
    failed: u64,
    failed_by: BTreeMap<ScriptKey, Failures>,
    /// The script that is stopped here because failures have used up what they may.
    out: Option<ScriptKey>,
    /// What links and waiting systems used of theirs (3.7), and in the pass under way.
    turns: Turns,
    pass: u64,
    /// The components a link drives that has objects waiting here in this frame.
    late: BTreeSet<ComponentId>,
}

/// What one script's failures used in a step, and what the first of them was.
#[derive(Clone, Debug)]
struct Failures {
    used: u64,
    first: Failed,
}

impl Account {
    /// Takes `n` from `budget` for script `by`, or what is left if that is less. Whether that is when it ran out.
    fn spend(&mut self, budget: u64, by: ScriptKey, n: u64) -> bool {
        let took = n.min(budget.saturating_sub(self.spent));
        self.spent += took;
        *self.by_script.entry(by).or_insert(0) += took;
        let now = n > took && !self.over;
        self.over |= now;
        now
    }

    /// What of `wakes` hasn't been made ready yet costs.
    fn wake(&mut self, wakes: &[(ScriptKey, u64)]) -> u64 {
        wakes.iter().filter(|w| self.woken.insert(w.0)).map(|w| w.1).sum()
    }

    /// The script whose failures used the most.
    fn worst(&self) -> Option<&Failed> {
        self.failed_by.iter().max_by_key(|(k, f)| (f.used, **k)).map(|(_, f)| &f.first)
    }
}

/// The cells' side of it.
struct Cells {
    of: CellOf,
    /// The step's start: where everything that was there then is counted.
    start: SimStore,
    /// Who made what was made since: it counts for its maker's cell.
    makers: HashMap<ObjectId, ObjectId>,
    log: Vec<Entry>,
    /// Once everything together was too much for one cell: each cell's account, by its place in [`Work::accounts`],
    split: Option<BTreeMap<Option<CellKey>, usize>>,
    /// each object's, as far as it was asked for,
    at: HashMap<ObjectId, usize>,
    /// and how many objects have a script, by its tag.
    tagged: BTreeMap<ComponentId, Vec<(usize, u64)>>,
}

/// Something ran out, in the account at this place in [`Work::accounts`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RanOut {
    /// The budget: no script runs there for the rest of the step, and one is stopped.
    Budget(usize),
    /// What failures may use: the script whose failures used the most is stopped.
    Failures(usize),
}

/// What unknown runs may have used: of the budget or of what failures may use, and those that take turns, of the turns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct More {
    fuel: u64,
    turns: u64,
}

impl More {
    fn add(&mut self, o: More) {
        self.fuel = self.fuel.saturating_add(o.fuel);
        self.turns = self.turns.saturating_add(o.turns);
    }
}

/// What the scripts have used of the frame under way.
pub(super) struct Work {
    budget: u64,
    links: usize,
    /// First that of everything together. The others are the cells', once it is split.
    accounts: Vec<Account>,
    cells: Option<Cells>,
    ran_out: VecDeque<RanOut>,
    /// The runs of which it isn't known here what they cost, or only by the word of somebody who could have made it up, and how much
    /// more than is counted for them it may be: for how many that was asked, all of it together, whose it still has to
    /// be put to a cell, and by the place of the account once that matters ([`Work::in_doubt`]).
    asked: BTreeSet<(ScriptKey, u32, ObjectId)>,
    more: More,
    unknown: Vec<(ObjectId, More)>,
    doubt: BTreeMap<usize, More>,
    /// Something was in doubt.
    doubted: bool,
}

impl Default for Work {
    fn default() -> Work {
        Work::at_start(0, 0, None)
    }
}

impl Work {
    /// For a frame with `links` links and waiting systems in scripts that may run. With `cells`, the limits are each cell's;
    /// `start` is the store as the step begins.
    pub(super) fn at_start(budget: u64, links: usize, cells: Option<(CellOf, SimStore)>) -> Work {
        let cells = cells.map(|(of, start)| Cells {
            of,
            start,
            makers: HashMap::new(),
            log: Vec::new(),
            split: None,
            at: HashMap::new(),
            tagged: BTreeMap::new(),
        });
        let all = Account { turns: Turns::at_start(budget, links), ..Account::default() };
        Work {
            budget,
            links,
            accounts: vec![all],
            cells,
            ran_out: VecDeque::new(),
            asked: BTreeSet::new(),
            more: More::default(),
            unknown: Vec::new(),
            doubt: BTreeMap::new(),
            doubted: false,
        }
    }

    fn split(&self) -> bool {
        self.cells.as_ref().is_some_and(|c| c.split.is_some())
    }

    /// The most everything together may use before somebody has to be stopped: no limit if it is the cells' to have one.
    fn whole(&self) -> u64 {
        if self.cells.is_some() { u64::MAX } else { self.budget }
    }

    /// The place of `object`'s account.
    pub(super) fn at(&mut self, object: ObjectId) -> usize {
        let Some(cells) = self.cells.as_mut() else { return 0 };
        let Some(split) = cells.split.as_mut() else { return 0 };
        if let Some(&at) = cells.at.get(&object) {
            return at;
        }
        let maker = std::iter::successors(Some(object), |o| cells.makers.get(o).copied()).last().expect("itself");
        let (budget, links, accounts) = (self.budget, self.links, &mut self.accounts);
        let at = *split.entry((cells.of)(maker)).or_insert_with(|| {
            accounts.push(Account { turns: Turns::at_start(budget, links), ..Account::default() });
            accounts.len() - 1
        });
        cells.at.insert(object, at);
        at
    }

    /// As [`Work::at`], but if the limits go by cell, the cell's.
    pub(super) fn at_its_cell(&mut self, object: ObjectId) -> usize {
        self.split_now();
        self.at(object)
    }

    /// Gives the cells their accounts if the limits go by cell and they have none yet. Whether that was so.
    pub(super) fn split_now(&mut self) -> bool {
        let now = self.cells.is_some() && !self.split();
        if now {
            self.divide();
        }
        now
    }

    /// `by` made `object`.
    pub(super) fn made(&mut self, object: ObjectId, by: ObjectId) {
        if let Some(cells) = self.cells.as_mut() {
            cells.makers.insert(object, by);
        }
    }

    /// Keeps `e` for the cells, or gives it to them if they have accounts already. If everything together is now more than
    /// one may use, they get them.
    fn keep(&mut self, e: Entry) {
        if self.split() {
            return self.book(&e);
        }
        let Some(cells) = self.cells.as_mut() else { return };
        cells.log.push(e);
        let all = &self.accounts[0];
        if all.spent > self.budget || all.failed >= failures(self.budget) {
            self.divide();
        }
    }

    /// Makes the cells' accounts from what was kept.
    fn divide(&mut self) {
        let cells = self.cells.as_mut().expect("there are cells");
        cells.split = Some(BTreeMap::new());
        for e in std::mem::take(&mut cells.log) {
            self.book(&e);
        }
    }

    /// Takes `n` from the budget at `at`, for script `by`.
    fn spend(&mut self, at: usize, by: ScriptKey, n: u64) {
        let budget = if at == 0 { self.whole() } else { self.budget };
        if self.accounts[at].spend(budget, by, n) {
            self.ran_out.push_back(RanOut::Budget(at));
        }
    }

    /// Charges the failure `f`, which used `n`, at `at`. What goes beyond the failures' allowance comes out of the budget:
    /// one script is stopped once the allowance is used up, and those of all others would have no end.
    fn charge(&mut self, at: usize, f: &Failed, n: u64) {
        let most = failures(self.budget);
        let limited = at != 0 || self.cells.is_none();
        let a = &mut self.accounts[at];
        let within = if limited { n.min(most.saturating_sub(a.failed)) } else { n };
        a.failed = a.failed.saturating_add(within);
        let its = a.failed_by.entry(f.script).or_insert_with(|| Failures { used: 0, first: f.clone() });
        its.used = its.used.saturating_add(n);
        if limited && a.failed >= most && a.out.is_none() {
            a.out = a.worst().map(|f| f.script);
            self.ran_out.push_back(RanOut::Failures(at));
        }
        if n > within {
            self.spend(at, f.script, n - within);
        }
    }

    /// Gives `e` to the cells' accounts.
    fn book(&mut self, e: &Entry) {
        match e {
            Entry::Call(call) => {
                for (at, tagged) in self.tagged(call.tag) {
                    self.spend(at, call.script, call.finding(tagged));
                }
                let mut runs: BTreeMap<usize, usize> = BTreeMap::new();
                for &o in &*call.objects {
                    *runs.entry(self.at(o)).or_insert(0) += 1;
                }
                for (at, n) in runs {
                    let n = self.accounts[at].wake(&call.wakes) + call.calling(n);
                    self.spend(at, call.script, n);
                }
            }
            Entry::Ran(by, objects, used) => {
                // What comes behind the end of a cell's budget doesn't happen there.
                for (&o, &n) in objects.iter().zip(used) {
                    if !self.out(*by, o) {
                        let at = self.at(o);
                        self.spend(at, *by, n);
                    }
                }
            }
            Entry::Failed(by, object, f, back, n) => {
                let at = self.at(*object);
                self.accounts[at].give_back(*by, *back);
                self.charge(at, f, *n);
            }
            Entry::Turn(object, n, wakes) => {
                let at = self.at(*object);
                let a = &mut self.accounts[at];
                a.pass += n + a.wake(wakes);
            }
            Entry::PassOver(by) => {
                for at in 1..self.accounts.len() {
                    self.settle(at, *by);
                }
            }
        }
    }

    /// How many objects had the script with `tag` as the step began, at each account.
    fn tagged(&mut self, tag: ComponentId) -> Vec<(usize, u64)> {
        let cells = self.cells.as_ref().expect("only for cells");
        if let Some(t) = cells.tagged.get(&tag) {
            return t.clone();
        }
        let objects: Vec<ObjectId> = cells.start.rows(tag).map(|r| r.0).collect();
        let mut n: BTreeMap<usize, u64> = BTreeMap::new();
        for o in objects {
            *n.entry(self.at(o)).or_insert(0) += 1;
        }
        let n = Vec::from_iter(n);
        self.cells.as_mut().expect("as above").tagged.insert(tag, n.clone());
        n
    }

    /// A call begins, which finds its objects in `store`.
    pub(super) fn begin(&mut self, call: Call, store: &SimStore) {
        let tagged = self.cells.as_ref().map_or(store, |c| &c.start).count(call.tag);
        let mut n = call.finding(tagged as u64);
        if !call.objects.is_empty() {
            n += self.accounts[0].wake(&call.wakes) + call.calling(call.objects.len());
        }
        self.spend(0, call.script, n);
        self.keep(Entry::Call(call));
    }

    /// In a call for script `by`, `objects` used `used`.
    pub(super) fn ran(&mut self, by: ScriptKey, objects: Vec<ObjectId>, used: Vec<u64>) {
        self.spend(0, by, used.iter().sum());
        if self.cells.is_some() {
            self.keep(Entry::Ran(by, objects, used));
        }
    }

    /// As [`Work::ran`] where nobody needs to know on which objects: unless the limits go by cell.
    pub(super) fn ran_all(&mut self, by: ScriptKey, used: u64) {
        debug_assert!(!self.by_cell());
        self.spend(0, by, used);
    }

    /// If the limits go by cell: where each object counts, and the store as the step began.
    pub(super) fn cells(&self) -> Option<(CellOf, SimStore)> {
        self.cells.as_ref().map(|c| (Arc::clone(&c.of), c.start.clone()))
    }

    pub(super) fn by_cell(&self) -> bool {
        self.cells.is_some()
    }

    /// In a call for script `by`, `f` failed on `object`, and that used `n`. It goes to the failing script's account and
    /// takes no room from anyone: `back` of it were taken from the budget already.
    pub(super) fn fail(&mut self, by: ScriptKey, object: ObjectId, f: &Failed, back: u64, n: u64) {
        self.accounts[0].give_back(by, back);
        self.charge(0, f, n);
        self.keep(Entry::Failed(by, object, f.clone(), back, n));
    }

    /// Whether script `key` may not run on `object` any more in this frame: too much was done there, or it failed too much.
    pub(super) fn out(&mut self, key: ScriptKey, object: ObjectId) -> bool {
        let at = self.at(object);
        let a = &self.accounts[at];
        a.over || a.out == Some(key)
    }

    /// Whether some script may not run on some object any more in this frame. It costs the accounts, not the objects.
    pub(super) fn any_out(&self) -> bool {
        self.accounts.iter().any(|a| a.over || a.out.is_some())
    }

    /// Whether no script may run anywhere any more.
    pub(super) fn over(&self) -> bool {
        self.accounts[0].over
    }

    /// Whether something ran out that nobody has looked at yet.
    pub(super) fn has_run_out(&self) -> bool {
        !self.ran_out.is_empty()
    }

    pub(super) fn next_ran_out(&mut self) -> Option<RanOut> {
        self.ran_out.pop_front()
    }

    /// The first failure of the script whose failures used the most, at `at`.
    pub(super) fn worst(&self, at: usize) -> Option<Failed> {
        self.accounts[at].worst().cloned()
    }

    /// What is left of the budget at `at`. For everything together, of what one cell has.
    pub(super) fn left(&self, at: usize) -> u64 {
        self.budget.saturating_sub(self.accounts[at].spent)
    }

    /// Whether one that takes turns may run on `object`. **This alone decides that a link waits** (3.7).
    pub(super) fn turn(&mut self, object: ObjectId) -> bool {
        let free = |a: &Account| a.turns.another(a.pass);
        let at = self.at(object);
        if free(&self.accounts[at]) {
            return true;
        }
        if self.cells.is_none() || self.split() {
            return false;
        }
        self.divide();
        let at = self.at(object);
        free(&self.accounts[at])
    }

    /// It ran on `object`, which took `n`, and needed `wakes` ready.
    pub(super) fn turned(&mut self, object: ObjectId, n: u64, wakes: &Arc<[(ScriptKey, u64)]>) {
        let all = &mut self.accounts[0];
        all.pass += n + all.wake(wakes);
        if self.cells.is_some() {
            self.keep(Entry::Turn(object, n, Arc::clone(wakes)));
        }
    }

    /// Its pass is over. What it used beyond the turns comes out of the budget, for its script `by`.
    pub(super) fn pass_over(&mut self, by: ScriptKey) {
        self.settle(0, by);
        if self.cells.is_some() {
            self.keep(Entry::PassOver(by));
        }
    }

    fn settle(&mut self, at: usize, by: ScriptKey) {
        let a = &mut self.accounts[at];
        if a.pass > 0 {
            let beyond = a.turns.end(std::mem::take(&mut a.pass));
            self.spend(at, by, beyond);
        }
    }

    /// A link that drives `drives` has `object` waiting.
    pub(super) fn wait(&mut self, object: ObjectId, drives: impl Iterator<Item = ComponentId>) {
        let at = self.at(object);
        self.accounts[at].late.extend(drives);
    }

    /// `objects`, those together that see the same links behind ([`Account::late`]).
    pub(super) fn by_late(&mut self, objects: &[ObjectId]) -> BTreeMap<BTreeSet<ComponentId>, Vec<ObjectId>> {
        if self.accounts.iter().all(|a| a.late.is_empty()) || !self.split() {
            return BTreeMap::from([(self.accounts[0].late.clone(), objects.to_vec())]);
        }
        let mut parts: BTreeMap<BTreeSet<ComponentId>, Vec<ObjectId>> = BTreeMap::new();
        for &o in objects {
            let at = self.at(o);
            match parts.get_mut(&self.accounts[at].late) {
                Some(part) => part.push(o),
                None => drop(parts.insert(self.accounts[at].late.clone(), vec![o])),
            }
        }
        parts
    }

    /// Whether so much is used that from here on what one script did can decide what another gets to do (3.5a): more than
    /// half the budget, or of what failures or turns may use.
    pub(super) fn shared(&self) -> bool {
        let all = &self.accounts[0];
        self.split() || all.spent > self.budget / 2 || all.failed > failures(self.budget) / 2 || all.turns.crowded()
    }

    /// The run of `plan` of `script` on `object` may have cost `more` than is counted here.
    pub(super) fn unknown(&mut self, script: ScriptKey, plan: &Plan, object: ObjectId, more: u64) {
        if self.cells.is_some() && more > 0 && self.asked.insert((script, plan.index, object)) {
            let more = match plan.on_change() {
                true => More { fuel: 0, turns: more },
                false => More { fuel: more, turns: 0 },
            };
            self.more.add(more);
            self.unknown.push((object, more));
        }
    }

    /// Whether what goes on at `at` could be otherwise if `more` had been used there: the budget or what failures may use would have
    /// run out, or somebody would have had to wait for their turn.
    fn may_run_out(&self, at: usize, more: More) -> bool {
        let a = &self.accounts[at];
        let fuel = a.spent.saturating_add(more.fuel) > self.budget
            || a.failed.saturating_add(more.fuel) >= failures(self.budget);
        more.fuel > 0 && fuel || more.turns > 0 && a.turns.spent.saturating_add(more.turns) > a.turns.calm
    }

    /// How much more could have been used in any one cell so far, of the budget and of the turns, without anything there going
    /// otherwise; `None` if the limits don't go by cell. What failures may use isn't in it. Nothing if some cell was in doubt: what is
    /// known later can end that.
    pub(super) fn room(&self) -> Option<u64> {
        self.cells.as_ref()?;
        if self.doubted {
            return Some(0);
        }
        let accounts = if self.split() { &self.accounts[1..] } else { &self.accounts[..] };
        let of = |a: &Account| self.budget.saturating_sub(a.spent).min(a.turns.calm.saturating_sub(a.turns.spent));
        Some(accounts.iter().map(of).min().unwrap_or(self.budget))
    }

    /// Whether a run on `object` might not have taken place if all were known: with all that the unknown runs in its cell may have
    /// cost, that would have run out.
    pub(super) fn in_doubt(&mut self, object: ObjectId) -> bool {
        if !self.may_run_out(0, self.more) {
            return false;
        }
        self.split_now();
        let at = self.at(object);
        self.at_in_doubt(at)
    }

    /// The same of the account at `at`.
    pub(super) fn at_in_doubt(&mut self, at: usize) -> bool {
        if self.cells.is_none() || !self.split() {
            return false;
        }
        for (o, more) in std::mem::take(&mut self.unknown) {
            let at = self.at(o);
            self.doubt.entry(at).or_default().add(more);
        }
        let doubt = self.doubt.get(&at).is_some_and(|&more| self.may_run_out(at, more));
        self.doubted |= doubt;
        doubt
    }

    /// All that the step's scripts have used, failed work too.
    pub(super) fn total(&self) -> u64 {
        self.accounts[0].spent.saturating_add(self.accounts[0].failed)
    }

    /// What was used of the turns.
    pub(super) fn turns_spent(&self) -> u64 {
        self.accounts[0].turns.spent()
    }

    /// Who is stopped when the budget runs out at `at` (4.5): of those that used more than their small share, or of all that
    /// ran if none did, the newest that a guest committed, or the newest if none of them is a guest's. `by` says it of a
    /// script ([`Loaded::stops_by`]). Of two that activated together, the one with the later key.
    pub(super) fn heaviest_newcomer(
        &self,
        at: usize,
        by: impl Fn(&ScriptKey) -> Option<(bool, Frame)>,
    ) -> Option<ScriptKey> {
        let small = self.budget / SMALL_SHARE;
        let newest = |over: u64| {
            let ran = self.accounts[at].by_script.iter().filter(|&(_, &n)| n > over).map(|(k, _)| *k);
            ran.max_by_key(|k| (by(k).unwrap_or((false, Frame(0))), *k))
        };
        newest(small).or_else(|| newest(0))
    }
}

impl Account {
    fn give_back(&mut self, by: ScriptKey, n: u64) {
        self.spent = self.spent.saturating_sub(n);
        if let Some(used) = self.by_script.get_mut(&by) {
            *used = used.saturating_sub(n);
        }
    }
}

/// What a command costs that walks `walked` objects and makes `made`.
pub(super) fn command(walked: usize) -> u64 {
    COMMAND + WALKED * walked as u64
}

/// Making `n` objects, besides the command.
pub(super) fn makes(n: usize) -> u64 {
    OBJECT * n as u64
}

/// Removing `n` objects, besides the command.
pub(super) fn removed(n: usize) -> u64 {
    REMOVED * n as u64
}

/// Reading `bytes` of command records.
pub(super) fn records(bytes: usize) -> u64 {
    bytes as u64 / BYTES
}

/// Writing a row of `bytes`.
pub(super) fn row(bytes: usize) -> u64 {
    CHANGED + bytes as u64 / BYTES
}

/// What one that waits for a change costs for each run, besides what it does there.
pub(super) fn one_call(plan: &Plan) -> u64 {
    BATCH + each(plan)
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
    /// While less than this is spent, twice as much would keep no link waiting.
    calm: u64,
}

impl Turns {
    /// For a frame with `links` links in scripts that may run, beside a budget of `fuel` for the systems.
    pub(super) fn at_start(fuel: u64, links: usize) -> Turns {
        let half = fuel / 4;
        Turns { each: (half / links.max(1) as u64).max(1), free: half, spent: 0, calm: half / 2 }
    }

    /// The most fuel one run may use.
    pub(super) fn one(fuel: u64) -> u64 {
        fuel / 4
    }

    /// Whether a link that has used `used` in its pass may run on one more object. Always true, and every link that is due
    /// runs in the same step whatever it costs.
    pub(super) fn another(&self, used: u64) -> bool {
        used < self.each + self.free
    }

    /// A link's pass is over. Returns what it used beyond its share and what was left of the free half. The budget of all
    /// scripts pays for that: every pass may run once, whatever that takes, so without it nothing would limit what they use
    /// together.
    pub(super) fn end(&mut self, used: u64) -> u64 {
        let beyond = used.saturating_sub(self.each);
        let free = beyond.min(self.free);
        self.free -= free;
        self.spent += used - (beyond - free);
        beyond - free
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

/// Making a script's memory ready, `bytes` of it, at its first run in the frame.
pub(super) fn wake(bytes: usize) -> u64 {
    WAKE + bytes as u64 / WAKE_BYTES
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
        let mut work = Work::at_start(FUEL, 10, None);
        let (one, none) = (ObjectId::from_u128(1), Arc::from([]));
        let mut pass = |script, used| {
            assert!(work.turn(one), "each may run once");
            work.turned(one, used, &none);
            work.pass_over(script);
            (!work.over(), work.turns_spent(), work.accounts[0].spent)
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
        assert_eq!(work.heaviest_newcomer(0, |_| None), Some(large));
    }

    /// (4.5, world-model.md 7.8a) Of those that used more than their small share, a guest's goes first, however old it is,
    /// and then the newest. One that used less is no one's trouble, whoever committed it.
    #[test]
    fn of_the_heavy_ones_a_guests_goes_first_then_the_newest() {
        let budget = 10 * SMALL_SHARE;
        let (light, old, new) = (Hash([1; 32]), Hash([2; 32]), Hash([3; 32]));
        let mut work = Work::at_start(budget, 0, None);
        work.spend(0, light, budget / SMALL_SHARE);
        work.spend(0, old, budget / 2);
        assert!(!work.over());
        work.spend(0, new, budget);
        assert!(work.over());
        let at = |k: &ScriptKey| Frame(if *k == old { 1 } else { 2 });
        let of = |guest: ScriptKey| work.heaviest_newcomer(0, |k| Some((*k == guest, at(k))));
        assert_eq!(of(old), Some(old), "a guest's old one before anyone's new one");
        assert_eq!(of(new), Some(new));
        assert_eq!(of(light), Some(new), "a guest's light one stays, and the newest of the others goes");
    }
}
