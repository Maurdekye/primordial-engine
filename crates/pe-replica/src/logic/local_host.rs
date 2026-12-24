//! This machine's local scripts over one world (docs/spec/logic.md 7.5): [`LocalHost`] binds the modules table's local
//! rows whose modules this machine holds, and runs their passes for its own player.
//!
//! - **State** comes in as the world's published snapshots ([`LocalHost::state`]): the newest predicted state, never one
//!   a replay is stepping through. The host never touches the replica, so it can run on a thread of its own.
//! - **Per-frame passes** follow the display ([`LocalHost::display_frame`]). With no display frame asked for in the last
//!   [`NO_DISPLAY`], each new step drives one instead.
//! - **Step passes** run once per step this machine steps for the first time, whatever a rollback steps again.
//! - **Values** go to the caller's [`SharedValues`], shared with the publisher and the renderer, all of a pass at once.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::{Frame, Hash, MemberKey, ObjectId};
use pe_logic::run::RunSettings;
use pe_logic::run::local::{FieldAt, LocalLogic, OwnValues, Pass, PassCtx, PassReport, Placed};
use pe_seams::HostTime;
use pe_sim::{SimStore, Transform};
use pe_world::WorldSnapshot;
use pe_world::script::AssetId;

use super::super::{Modules, ScriptRow};
use super::{Binding, LogicRunner, ModuleInbox, View, table_with};
use crate::local_values::{Field, SharedValues, lock};

/// How long without a display frame before steps drive the per-frame passes, in ns.
pub const NO_DISPLAY: i64 = 250_000_000;

/// The most new steps one state runs passes for. A machine that was stopped for longer runs them for the last ones; a
/// pass's elapsed time is capped anyway.
pub const STEPS_AT_ONCE: u64 = 30;

/// A pass's view of the shared values: its writes wait for its end, so no reader sees half a pass.
struct Pending<'a> {
    values: &'a SharedValues,
    writes: Vec<(FieldAt, Vec<u8>)>,
}

impl OwnValues for Pending<'_> {
    fn get(&self, (object, component, field): FieldAt) -> Option<Vec<u8>> {
        lock(self.values).get(&Field { object, component, field }).map(<[u8]>::to_vec)
    }

    fn set(&mut self, at: FieldAt, value: &[u8]) {
        self.writes.push((at, value.to_vec()));
    }
}

/// What each local script does here, for the player and the author's tools: never world state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalNotes {
    /// Local rows that run here. One in neither list hasn't been looked at yet.
    pub running: BTreeSet<AssetId>,
    /// Local rows that don't run here, and why: not built yet, not bound, or stopped by a fault.
    pub not_running: BTreeMap<AssetId, String>,
}

/// The most objects one script's placements may move in a pass [I], what is under them included.
pub const MAX_MOVED: usize = 1024;

/// The most objects all scripts' placements may move in a pass [I]: past it the scripts
/// that move the most lose theirs, until the rest fit.
pub const MAX_MOVED_BY_ALL: usize = 4096;

/// What a pass's placements move ([`LocalHost::moved`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Moved {
    /// The objects placed, each with its script.
    pub placed: BTreeMap<ObjectId, (Hash, Placed)>,
    /// Every object under a placed one that has a place itself, with the nearest object above it that has one: its
    /// parent, but for a group with no `Transform`, which the world's own poses pass over too.
    pub under: BTreeMap<ObjectId, ObjectId>,
    /// The scripts that moved too many, whose placements were dropped.
    pub over: Vec<Hash>,
}

/// Fills [`Moved::under`], or names the scripts whose placements to drop, never none: each past [`MAX_MOVED`]; with none
/// of those, the ones that move the most, as many as it takes for the rest to fit [`MAX_MOVED_BY_ALL`].
fn links(
    store: &SimStore,
    placed: &BTreeMap<ObjectId, (Hash, Placed)>,
    under: &mut BTreeMap<ObjectId, ObjectId>,
) -> Result<(), Vec<Hash>> {
    under.clear();
    let mut moves: BTreeMap<Hash, usize> = BTreeMap::new();
    let has_place = |o: ObjectId| store.has::<Transform>(o);
    for (&root, (script, _)) in placed.iter().filter(|(o, _)| has_place(**o)) {
        let n = moves.entry(*script).or_default();
        *n += 1;
        // Each object whose children are next, with the one that carries them. A script past its cap is counted no
        // further.
        let mut next = vec![(root, root)];
        while let Some((above, carrier)) = next.pop().filter(|_| *n <= MAX_MOVED) {
            for o in store.children(above) {
                let here = has_place(o);
                // One placed itself carries what is under it, and is counted once, as its own script's.
                if here && placed.contains_key(&o) {
                    under.insert(o, carrier);
                    continue;
                }
                *n += 1;
                if *n > MAX_MOVED {
                    break;
                }
                if here {
                    under.insert(o, carrier);
                }
                next.push((o, if here { o } else { carrier }));
            }
        }
    }
    let mut over: Vec<Hash> = moves.iter().filter(|(_, n)| **n > MAX_MOVED).map(|(s, _)| *s).collect();
    if over.is_empty() {
        let mut all: usize = moves.values().sum();
        let mut most: Vec<(usize, Hash)> = moves.into_iter().map(|(s, n)| (n, s)).collect();
        most.sort_unstable();
        while all > MAX_MOVED_BY_ALL
            && let Some((n, script)) = most.pop()
        {
            all -= n;
            over.push(script);
        }
    }
    if over.is_empty() { Ok(()) } else { Err(over) }
}

/// What `placed` moves in `store`, without the placements of the scripts that move too many.
fn moved(store: &SimStore, placed: &BTreeMap<ObjectId, (Hash, Placed)>) -> Moved {
    let mut out = Moved { placed: placed.clone(), ..Moved::default() };
    // Again without those scripts', as what they placed no longer carries what is under it.
    while let Err(over) = links(store, &out.placed, &mut out.under) {
        out.placed.retain(|_, (s, _)| !over.contains(s));
        out.over.extend(over);
    }
    out
}

pub struct LocalHost {
    me: MemberKey,
    rate_hz: u32,
    values: SharedValues,
    /// The module set's modules, taken as they load. It steps nothing.
    modules: LogicRunner,
    logic: LocalLogic,
    bound: BTreeMap<AssetId, Binding>,
    /// Rows that failed to bind for a reason of the module's own, with the reason: not tried again.
    refused: BTreeMap<AssetId, (Binding, String)>,
    waiting: BTreeMap<AssetId, String>,
    /// The bound scripts a fault stopped, with the system and the fault.
    stopped: BTreeMap<AssetId, String>,
    world: Option<Arc<WorldSnapshot>>,
    /// The newest frame passes ran for.
    stepped: Option<Frame>,
    /// When the last display frame was asked for.
    displayed: Option<HostTime>,
}

impl LocalHost {
    /// A host for player `me`, over `inbox`'s module set. The thread that runs it needs
    /// [`ModuleInbox::thread_stack`] of native stack.
    pub fn new(inbox: &ModuleInbox, me: MemberKey, rate_hz: u32, values: SharedValues) -> LocalHost {
        LocalHost {
            me,
            rate_hz,
            values,
            modules: inbox.runner(),
            logic: LocalLogic::new(RunSettings::default()),
            bound: BTreeMap::new(),
            refused: BTreeMap::new(),
            waiting: BTreeMap::new(),
            stopped: BTreeMap::new(),
            world: None,
            stepped: None,
            displayed: None,
        }
    }

    /// The newest predicted state. Runs the passes of each frame it is the first to reach: the step systems, and the
    /// per-frame ones too while nothing displays. `now` is the present, and `time_of` a frame's own time.
    pub fn state(
        &mut self,
        world: Arc<WorldSnapshot>,
        now: HostTime,
        time_of: impl Fn(Frame) -> HostTime,
    ) -> Vec<PassReport> {
        let at = world.frame();
        self.world = Some(world);
        self.rebind();
        let first = match self.stepped {
            Some(f) if at <= f => return Vec::new(),
            Some(f) => (f.0 + 1).max(at.0.saturating_sub(STEPS_AT_ONCE - 1)),
            // The state it starts from: one pass, not one for each frame of the world's past.
            None => at.0,
        };
        self.stepped = Some(at);
        let no_display = self.displayed.is_none_or(|d| now.0 - d.0 >= NO_DISPLAY);
        let mut out = Vec::new();
        for f in first..=at.0 {
            let t = time_of(Frame(f));
            out.push(self.pass(Pass::Step, t));
            if no_display {
                out.push(self.pass(Pass::Frame, t));
            }
        }
        out
    }

    /// A display frame, to be shown at `shown`: one pass of the per-frame systems. `None` before any state came.
    pub fn display_frame(&mut self, now: HostTime, shown: HostTime) -> Option<PassReport> {
        self.displayed = Some(now);
        self.world.is_some().then(|| self.pass(Pass::Frame, shown))
    }

    /// What a pass's placements move in the picture. A script that moves too many objects ([`MAX_MOVED`],
    /// [`MAX_MOVED_BY_ALL`]) loses its placements of this pass (DR6: each viewer's renderer pays for them, and no fuel
    /// does).
    pub fn moved(&self, report: &PassReport) -> Moved {
        self.world.as_ref().map(|w| moved(w.store(), &report.placed)).unwrap_or_default()
    }

    /// The local scripts that run here, and those that don't, with why.
    pub fn notes(&self) -> LocalNotes {
        let mut not_running = self.waiting.clone();
        not_running.extend(self.refused.iter().map(|(a, (_, why))| (*a, why.clone())));
        not_running.extend(self.stopped.clone());
        let running = self.bound.keys().filter(|a| !not_running.contains_key(*a)).copied().collect();
        LocalNotes { running, not_running }
    }

    fn pass(&mut self, pass: Pass, at: HostTime) -> PassReport {
        let Some(world) = self.world.clone().filter(|_| !self.logic.is_empty()) else { return PassReport::default() };
        let check = world.script_row_checker();
        let per_player = world.per_player_view().map(|v| Arc::new(View(v)) as Arc<dyn pe_logic::feed::PerPlayer>);
        let members = world.member_list().present;
        let (me, rate_hz) = (self.me, self.rate_hz);
        let steps_before = world.steps_before();
        let ctx = PassCtx { me, rate_hz, steps_before, at_ns: at.0, per_player, members, validate: Some(&check) };
        let mut own = Pending { values: &self.values, writes: Vec::new() };
        let report = self.logic.run(pass, world.store(), &ctx, &mut own);
        for (script, system, fault) in &report.faults {
            let why = fault.of_all().unwrap_or_else(|| format!("system {system} faulted: {fault:?}"));
            self.stopped.insert(script.0, why);
        }
        let mut values = lock(&self.values);
        for ((object, component, field), v) in &own.writes {
            values.set(Field { object: *object, component: *component, field: *field }, v);
        }
        report
    }

    /// Makes the bound scripts the state's local rows whose modules are held and bind.
    fn rebind(&mut self) {
        let Some(world) = self.world.clone() else { return };
        let had = self.modules.taken;
        self.modules.take_arrived();
        if self.modules.taken != had {
            self.refused.clear();
        }
        let rows: Vec<ScriptRow> = (world.modules().iter().filter(|(_, m)| m.local))
            .map(|(&asset, m)| ScriptRow {
                asset,
                module: m.author_module,
                version: m.v(),
                components: m.components.clone(),
                born: Frame(m.born),
                activated: Frame(m.changed),
                guest: m.by.guest,
            })
            .collect();
        let listed = |a: &AssetId| rows.iter().any(|r| r.asset == *a);
        let gone: Vec<AssetId> = self.bound.keys().filter(|a| !listed(a)).copied().collect();
        for a in gone {
            self.bound.remove(&a);
            self.stopped.remove(&a);
            self.logic.remove(Hash(a));
        }
        self.refused.retain(|a, _| listed(a));
        self.waiting.clear();
        for row in &rows {
            let want = self.modules.binding(row, Some(Modules::new(world.modules(), world.idle_scripts())));
            if self.bound.get(&row.asset) == Some(&want)
                || self.refused.get(&row.asset).is_some_and(|(was, _)| *was == want)
            {
                continue;
            }
            if self.bound.remove(&row.asset).is_some() {
                self.stopped.remove(&row.asset);
                self.logic.remove(Hash(row.asset));
            }
            let registry = world.store().registry();
            let bound = self
                .modules
                .parts(row, Some(Modules::new(world.modules(), world.idle_scripts())), registry)
                .and_then(|p| {
                    let key = Hash(row.asset);
                    (self.logic.bind(key, p.script, p.manifest, &p.own, p.tag, &table_with(&p.others), registry))
                        .map_err(|e| (e.0, true))
                });
            match bound {
                Ok(()) => {
                    self.logic.set_activated(Hash(row.asset), row.activated, row.guest);
                    self.bound.insert(row.asset, want);
                    self.refused.remove(&row.asset);
                }
                Err((why, true)) => {
                    self.refused.insert(row.asset, (want, why));
                }
                Err((why, false)) => {
                    self.waiting.insert(row.asset, why);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use pe_logic::run::local::Space;

    use super::*;

    /// All scripts together keep to [`MAX_MOVED_BY_ALL`]: the ones that move the most lose their placements, no more of
    /// them than it takes, and the others keep theirs. (One script's own cap: tests/local_host.rs.)
    #[test]
    fn past_the_cap_for_all_the_scripts_that_move_the_most_lose_their_placements() {
        // Script k places one root, of `sizes[k]` objects with what is under it: who loses, and what is still moved.
        let run = |sizes: &[usize]| {
            let mut store = SimStore::new(Arc::new(pe_sim::Registry::new()), 0);
            let mut placed = BTreeMap::new();
            for (k, &size) in sizes.iter().enumerate() {
                let id = |n: usize| ObjectId::from_u128((k * 10_000 + n + 1) as u128);
                for n in 0..size {
                    store.create(id(n)).unwrap();
                    store.insert(id(n), Transform::local([0.0; 3])).unwrap();
                    if n > 0 {
                        store.set_parent(id(n), Some(id(0)), None).unwrap();
                    }
                }
                let at =
                    Placed { space: Space::Own, offset: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], scale: [1.0; 3] };
                placed.insert(id(0), (Hash([k as u8; 32]), at));
            }
            let m = moved(&store, &placed);
            let kept: Vec<u8> = m.placed.values().map(|(s, _)| s.0[0]).collect();
            assert_eq!(m.placed.len() + m.under.len(), kept.iter().map(|&k| sizes[k as usize]).sum::<usize>());
            (m.over.iter().map(|s| s.0[0]).collect::<Vec<_>>(), kept)
        };
        assert_eq!(run(&[MAX_MOVED; 4]), (vec![], vec![0, 1, 2, 3]), "at the cap");
        assert_eq!(run(&[900, 1000, 900, 900, 900]), (vec![1], vec![0, 2, 3, 4]));
        // One fewer leaves 4,100.
        assert_eq!(run(&[1000, 1000, 100, 1000, 1000, 1000]), (vec![5, 4], vec![0, 1, 2, 3]));
    }

    /// An object placed under another placed one is counted once, for the script that placed it, whoever placed the one
    /// above; it is still listed under it.
    #[test]
    fn a_placed_object_under_a_placed_one_is_counted_once() {
        let id = |n: usize| ObjectId::from_u128(n as u128 + 1);
        let run = |size: usize, script: &dyn Fn(usize) -> u8| {
            // A chain, each object placed.
            let mut store = SimStore::new(Arc::new(pe_sim::Registry::new()), 0);
            let mut placed = BTreeMap::new();
            for n in 0..size {
                store.create(id(n)).unwrap();
                store.insert(id(n), Transform::local([0.0; 3])).unwrap();
                if n > 0 && n % 64 != 0 {
                    store.set_parent(id(n), Some(id(n - 1)), None).unwrap();
                }
                let at =
                    Placed { space: Space::Own, offset: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], scale: [1.0; 3] };
                placed.insert(id(n), (Hash([script(n); 32]), at));
            }
            moved(&store, &placed)
        };
        let m = run(MAX_MOVED, &|_| 1);
        assert_eq!((m.placed.len(), m.over.len(), m.under[&id(1)]), (MAX_MOVED, 0, id(0)));
        assert_eq!(run(MAX_MOVED + 1, &|_| 1).over.len(), 1);
        // Two scripts' objects by turns: each at its own cap.
        assert!(run(2 * MAX_MOVED, &|n| (n % 2) as u8).over.is_empty());
        // Four at the cap for all.
        assert!(run(MAX_MOVED_BY_ALL, &|n| (n % 4) as u8).over.is_empty());
    }
}
