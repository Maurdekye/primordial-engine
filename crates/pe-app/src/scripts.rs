//! What each active script is doing on this machine, said where a person or an agent looks (M1 redo F5).
//!
//! In the M1 recording the agent's lamp script built on both machines and never ran: it bound the engine's `Light`
//! without listing it, the runner refused the bind, and the refusal reached nothing but a count. Now the simulation
//! thread compares, after each publication, the world's active scripts with what its replica's runner says
//! ([`pe_seams::replica::ScriptNotes`]), and logs each change:
//!
//! - **Runs:** `scripts: script <id> runs on this machine (active from frame F)`, an info line on stdout.
//! - **Doesn't run:** `pe-app: script <id> doesn't run on this machine (active since frame F): <why>` on stderr, why
//!   being the runner's: it won't bind and why. A module that isn't built here yet is the attester's to log as a
//!   build (builds.rs); here it is an info line, `scripts: script <id> waits for its module here (active from frame
//!   F)`, so a joiner's console shows when its runner lacked a module its world runs (@engine-architect, F5 row 1).
//! - **Faulted:** `pe-app: script <id> faulted at frame F and stopped: <system and fault>` on stderr. The fault is
//!   world state (logic.md 3.6): it stops the script on every machine.
//!
//! - **Refused more objects** (logic.md 4.4): `pe-app: script <id> can't make more objects: <why>` on stderr, once for
//!   each version of the script. It still runs.
//!
//! A local script (logic.md 7.5) runs or doesn't on each machine alone, and its fault stops it on that machine only, so
//! it reads as one that doesn't run here.
//!
//! The same states go to pe-api's `scripts_not_running` (session_info, and the objects a query returns), with the
//! attester's list.

use std::collections::BTreeMap;

use pe_replica::logic::local_host::LocalNotes;
use pe_seams::Frame;
use pe_seams::replica::ScriptNotes;
use pe_world::WorldSnapshot;
use pe_world::script::AssetId;

/// The runner's reason for a module it doesn't hold: the attester's case, which builds.rs logs.
const NOT_HELD: &str = pe_replica::logic::MODULE_NOT_HELD;

/// One active script's state here.
#[derive(Clone, Debug, PartialEq, Eq)]
enum State {
    Runs,
    /// Not run here, with the runner's reason. `held` is false for a module this machine doesn't hold.
    NotRun {
        why: String,
        held: bool,
    },
    Faulted {
        frame: Frame,
        what: String,
    },
}

/// A line for the console: stdout's info or stderr's warning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    Out(String),
    Err(String),
}

/// The scripts' states as last logged (module doc).
#[derive(Default)]
pub struct ScriptWatch {
    /// Each active script's frame (its row's `activate_at`) and state, as the last call found them.
    seen: BTreeMap<AssetId, (Frame, State)>,
    /// What was last said of each script: its version V and state. Kept when a script stops being active, so a version
    /// that leaves and comes back in the same state (the author's prediction dropped by a rollback and resumed, with a
    /// new `activate_at`: F3's C4) says nothing again.
    said: BTreeMap<AssetId, (pe_seams::Hash, State)>,
    /// The version of each script last said to have no room for more objects.
    no_room: BTreeMap<AssetId, pe_seams::Hash>,
}

impl ScriptWatch {
    /// Compares `snap`'s active scripts (a row whose `activate_at` is at or before its frame) with `notes`, and returns
    /// a line for each script whose version or state differs from what was last said of it. A script that stops being
    /// active (removed, or a rollback before its activation) is left out of the API's list without a line.
    ///
    /// A local script's state is its own runner's to say (logic.md 7.5): `local`, and nothing before that has looked at
    /// the script.
    pub fn update(&mut self, snap: &WorldSnapshot, notes: &ScriptNotes, local: &LocalNotes) -> Vec<Line> {
        let now = snap.frame();
        let mut next = BTreeMap::new();
        for (asset, row) in snap.modules() {
            if row.activate_at > now {
                continue;
            }
            let not_run = if row.local { &local.not_running } else { &notes.not_run };
            if row.local && !local.running.contains(asset) && !not_run.contains_key(asset) {
                continue;
            }
            let state = match (row.faulted, not_run.get(asset)) {
                (Some((frame, code)), _) => {
                    let what = notes.faults.get(asset).cloned().unwrap_or_else(|| format!("fault code {code}"));
                    State::Faulted { frame, what }
                }
                (None, Some(why)) => State::NotRun { why: why.clone(), held: why != NOT_HELD },
                (None, None) => State::Runs,
            };
            next.insert(*asset, (row.activate_at, row.v(), state));
        }
        let mut lines = Vec::new();
        for (asset, (since, v, state)) in &next {
            let now_said = (*v, state.clone());
            if self.said.get(asset) == Some(&now_said) {
                continue;
            }
            self.said.insert(*asset, now_said);
            let id = short(asset);
            match state {
                State::Runs => {
                    lines.push(Line::Out(format!(
                        "scripts: script {id} runs on this machine (active from frame {})",
                        since.0
                    )));
                }
                State::NotRun { held: false, .. } => lines.push(Line::Out(format!(
                    "scripts: script {id} waits for its module here (active from frame {})",
                    since.0
                ))),
                State::NotRun { why, held: true } => lines.push(Line::Err(format!(
                    "pe-app: script {id} doesn't run on this machine (active since frame {}): {why}",
                    since.0
                ))),
                State::Faulted { frame, what } => lines
                    .push(Line::Err(format!("pe-app: script {id} faulted at frame {} and stopped: {what}", frame.0))),
            }
        }
        for (asset, why) in &notes.no_room {
            let Some((_, v, _)) = next.get(asset) else { continue };
            if self.no_room.insert(*asset, *v) != Some(*v) {
                lines.push(Line::Err(format!("pe-app: script {} can't make more objects: {why}", short(asset))));
            }
        }
        self.seen = next.into_iter().map(|(a, (since, _, state))| (a, (since, state))).collect();
        lines
    }

    /// The scripts not running here as pe-api lists them (S6's `scripts_not_running`): (asset, since, why). A module
    /// not held here is listed too, with the runner's reason: the attester's list names it only once its build failed,
    /// and while it builds the script must still read as not running here (@engine-architect, F5 row 1). pe-app's
    /// `ApiShared` lists the attester's entry first when both have one.
    pub fn not_running(&self) -> Vec<(AssetId, Frame, String)> {
        (self.seen.iter())
            .filter_map(|(asset, (since, state))| match state {
                State::Runs => None,
                State::NotRun { why, .. } => Some((*asset, *since, why.clone())),
                State::Faulted { frame, what } => Some((*asset, *frame, format!("it faulted and stopped: {what}"))),
            })
            .collect()
    }
}

/// The first four bytes in hex, as builds.rs's lines name a script.
pub(crate) fn short(asset: &AssetId) -> String {
    asset.iter().take(4).map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use pe_world::script::LogicReport;
    use pe_world::test_util::{ASSET, five_kinds};

    use super::*;

    fn notes(not_run: &[(AssetId, &str)], faults: &[(AssetId, &str)]) -> ScriptNotes {
        ScriptNotes {
            not_run: not_run.iter().map(|(a, w)| (*a, w.to_string())).collect(),
            faults: faults.iter().map(|(a, w)| (*a, w.to_string())).collect(),
            no_room: Default::default(),
            cycles: Vec::new(),
            order: Default::default(),
        }
    }

    /// Each change of an active script's state is one line, said once; the API's list has the scripts that don't run.
    #[test]
    fn each_change_of_a_script_s_state_is_said_once() {
        // five_kinds' script is active from frame 1.
        let mut w = five_kinds();
        w.set_frame(Frame(10));
        let snap = w.snapshot(Frame(10));
        let id = short(&ASSET);
        let mut watch = ScriptWatch::default();

        let why = "it won't bind: system blink uses pe.Light, which the script doesn't declare";
        let lines = watch.update(&snap, &notes(&[(ASSET, why)], &[]), &LocalNotes::default());
        let err = format!("pe-app: script {id} doesn't run on this machine (active since frame 1): {why}");
        assert_eq!(lines, [Line::Err(err)]);
        assert_eq!(watch.not_running(), [(ASSET, Frame(1), why.to_string())]);
        assert!(watch.update(&snap, &notes(&[(ASSET, why)], &[]), &LocalNotes::default()).is_empty(), "said once");

        // It binds: it runs.
        let lines = watch.update(&snap, &notes(&[], &[]), &LocalNotes::default());
        assert_eq!(lines, [Line::Out(format!("scripts: script {id} runs on this machine (active from frame 1)"))]);
        assert!(watch.not_running().is_empty());
        // A rollback before its activation and back (as when the author's prediction drops and resumes): said once.
        let mut before = five_kinds();
        before.set_frame(Frame(0));
        assert!(watch.update(&before.snapshot(Frame(0)), &notes(&[], &[]), &LocalNotes::default()).is_empty());
        assert!(
            watch.update(&snap, &notes(&[], &[]), &LocalNotes::default()).is_empty(),
            "the same version, running, isn't said again"
        );

        // A module not held here: an info line, and listed (the attester names it only once its build failed).
        let lines = watch.update(&snap, &notes(&[(ASSET, NOT_HELD)], &[]), &LocalNotes::default());
        let waits = format!("scripts: script {id} waits for its module here (active from frame 1)");
        assert_eq!(lines, [Line::Out(waits)]);
        assert_eq!(watch.not_running(), [(ASSET, Frame(1), NOT_HELD.to_string())]);
        assert!(watch.update(&snap, &notes(&[(ASSET, NOT_HELD)], &[]), &LocalNotes::default()).is_empty(), "said once");

        // It faults: world state, with the runner's detail.
        w.logic_stage(|_, _, _, _, _| ());
        w.after_logic(Frame(10), &LogicReport { faults: vec![(ASSET, 5)], ..LogicReport::default() });
        let snap = w.snapshot(Frame(10));
        let what = "system blink faulted at frame 10: DivideByZero";
        let lines = watch.update(&snap, &notes(&[], &[(ASSET, what)]), &LocalNotes::default());
        assert_eq!(lines, [Line::Err(format!("pe-app: script {id} faulted at frame 10 and stopped: {what}"))]);
        assert_eq!(watch.not_running(), [(ASSET, Frame(10), format!("it faulted and stopped: {what}"))]);
    }

    /// A script that asked for more objects than it may make still runs, and its author is told once.
    #[test]
    fn a_script_without_room_is_said_once_and_still_runs() {
        let mut w = five_kinds();
        w.set_frame(Frame(10));
        let snap = w.snapshot(Frame(10));
        let mut watch = ScriptWatch::default();
        let full = ScriptNotes { no_room: [(ASSET, "it is full".to_string())].into(), ..notes(&[], &[]) };
        let lines = watch.update(&snap, &full, &LocalNotes::default());
        assert_eq!(
            lines[1..],
            [Line::Err(format!("pe-app: script {} can't make more objects: it is full", short(&ASSET)))]
        );
        assert!(watch.not_running().is_empty(), "it runs");
        assert!(watch.update(&snap, &full, &LocalNotes::default()).is_empty(), "said once");
        assert!(watch.update(&snap, &notes(&[], &[]), &LocalNotes::default()).is_empty());
        assert!(watch.update(&snap, &full, &LocalNotes::default()).is_empty(), "not again after a rollback");
    }

    /// A script not yet active has no state, and says nothing.
    #[test]
    fn a_script_not_yet_active_says_nothing() {
        let mut w = five_kinds();
        w.set_frame(Frame(0));
        let snap = w.snapshot(Frame(0));
        let mut watch = ScriptWatch::default();
        assert!(watch.update(&snap, &notes(&[], &[]), &LocalNotes::default()).is_empty());
        assert!(watch.not_running().is_empty());
    }

    /// A local script's state is its own runner's: nothing until that has looked, then what it says, whatever the
    /// shared step's runner says of it.
    #[test]
    fn a_local_script_s_state_is_its_own_runner_s() {
        let mut w = five_kinds();
        w.set_frame(Frame(10));
        pe_world::test_util::make_local(&mut w, ASSET);
        let snap = w.snapshot(Frame(10));
        let id = short(&ASSET);
        let mut watch = ScriptWatch::default();
        let shared = notes(&[(ASSET, "the shared step doesn't run it")], &[]);
        assert!(watch.update(&snap, &shared, &LocalNotes::default()).is_empty());
        let runs = LocalNotes { running: [ASSET].into(), ..LocalNotes::default() };
        let lines = watch.update(&snap, &shared, &runs);
        assert_eq!(lines, [Line::Out(format!("scripts: script {id} runs on this machine (active from frame 1)"))]);
        assert!(watch.not_running().is_empty());
        let why = "system draw faulted: DivideByZero";
        let stopped = LocalNotes { not_running: [(ASSET, why.to_string())].into(), ..LocalNotes::default() };
        let err = format!("pe-app: script {id} doesn't run on this machine (active since frame 1): {why}");
        assert_eq!(watch.update(&snap, &shared, &stopped), [Line::Err(err)]);
        assert_eq!(watch.not_running(), [(ASSET, Frame(1), why.to_string())]);
    }
}
