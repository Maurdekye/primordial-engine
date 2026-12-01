//! The console's `cycles` and `cut` (logic.md 3.5; the user's rule of 2026-11-29: where a cycle of script reads breaks
//! is "determinsitic and controllable by the player"; @coordinator-opus's ruling of 2026-12-01 asked for one path a
//! player can reach).
//!
//! - **`cycles`** lists every read that lies on a cycle in this machine's last order, numbered: who reads what from
//!   whom, and whether it reads this step's value or last step's (cut there by the default rule, oldest first, or by
//!   the world's pin). Then each pin that cuts nothing (its read is on no cycle, or its script isn't running) or couldn't
//!   cut all of its read.
//! - **`cut <n>`** pins read `n` as where its cycle breaks: one `SetCycleBreak` edit, through the log like any edit, so
//!   every member orders the same frame the same way. **`cut <n> default`** removes the pin, and the default rule
//!   decides again.
//!
//! The list is the simulation thread's, refreshed each publication from the replica's script notes; the numbers name
//! its lines as they were when `cycles` last printed them.

use std::sync::{Arc, Mutex};

use pe_api::queue::{EditQueue, Submission};
use pe_seams::replica::{CycleHow, CycleNote};
use pe_world::WorldSnapshot;
use pe_world::cycle_pins::PinRow;
use pe_world::edit::{Actor, Op, Transaction};

/// One line of the list, and the read `cut` pins for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub said: String,
    /// The reading script's asset, its system's name and the component: `None` for a line no pin can name (the physics
    /// step reading).
    pub read: Option<([u8; 32], String, u128)>,
}

static LIST: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static SHOWN: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static QUEUE: Mutex<Option<Arc<EditQueue>>> = Mutex::new(None);

/// The session's edit queue, for `cut`.
pub fn install(queue: Arc<EditQueue>) {
    *QUEUE.lock().unwrap_or_else(|e| e.into_inner()) = Some(queue);
}

pub fn uninstall() {
    *QUEUE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    LIST.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// The simulation thread's refresh, from the replica's notes and the snapshot's names.
pub fn refresh(snap: &WorldSnapshot, notes: &[CycleNote]) {
    let list = entries(snap, notes);
    *LIST.lock().unwrap_or_else(|e| e.into_inner()) = list;
}

/// A system as the console names it: `name (script abcd1234)`, or the physics step.
fn system(s: &Option<([u8; 32], String)>) -> String {
    match s {
        Some((asset, name)) => {
            let id: String = asset.iter().take(4).map(|b| format!("{b:02x}")).collect();
            format!("{name} (script {id})")
        }
        None => "the physics step".into(),
    }
}

/// The notes as lines, with the components' names from `snap`.
pub fn entries(snap: &WorldSnapshot, notes: &[CycleNote]) -> Vec<Entry> {
    let component = |c: u128| {
        snap.registry().get(pe_sim::ComponentId(c)).map_or_else(|| format!("component {c}"), |d| d.name().to_string())
    };
    notes
        .iter()
        .map(|n| {
            let (who, what) = (system(&n.reader), component(n.component));
            let said = match n.how {
                CycleHow::OnTime => format!("{who} reads {what} from {}, this step", system(&n.writer)),
                CycleHow::Late => {
                    format!("{who} reads {what} from {} one step late (default: oldest first)", system(&n.writer))
                }
                CycleHow::Pinned => format!("{who} reads {what} from {} one step late (pinned)", system(&n.writer)),
                CycleHow::PinUnused => format!("pin: {who}'s read of {what} cuts nothing (on no cycle now)"),
                CycleHow::PinNotHonoured => format!(
                    "pin: {who}'s read of {what} is cut only partly: a declared stage or another pin keeps {who} after                      at least one writer, whose value it reads this step (the lines above say which)"
                ),
            };
            let read = n.reader.as_ref().map(|(a, s)| (*a, s.clone(), n.component));
            Entry { said, read }
        })
        .collect()
}

/// What `cut` was asked: line `n` (1-based), and whether to pin it or clear its pin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    pub n: usize,
    pub pin: bool,
}

/// `cut <n>` or `cut <n> default`; `args` follows the word.
pub fn parse_cut(args: &str) -> Result<Cut, String> {
    let words: Vec<&str> = args.split_whitespace().collect();
    let n = |w: &str| w.parse::<usize>().ok().filter(|&n| n >= 1);
    match words[..] {
        [w] => n(w).map(|n| Cut { n, pin: true }),
        [w, "default"] => n(w).map(|n| Cut { n, pin: false }),
        _ => None,
    }
    .ok_or_else(|| "say `cut <n>` to cut a cycle at line n of `cycles`, or `cut <n> default` to clear its pin".into())
}

/// The edit for `cut` on `e`.
pub fn cut_tx(e: &Entry, pin: bool) -> Option<Transaction> {
    let (script, system, component) = e.read.clone()?;
    let op = Op::SetCycleBreak {
        script,
        system,
        component: pe_sim::ComponentId(component),
        pin: pin.then_some(PinRow::Cut),
    };
    Some(Transaction {
        inline: vec![],
        actor: Actor::Person,
        label: Some(if pin { "Cut a cycle here".into() } else { "Clear a cycle pin".into() }),
        preconditions: Vec::new(),
        ops: vec![op],
        blobs: Vec::new(),
    })
}

/// The console's `cycles`.
pub fn on_cycles() -> String {
    let list = LIST.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let said = if list.is_empty() {
        "cycles: no script reads are on a cycle here, and no pin is set".to_string()
    } else {
        let mut s = String::from("cycles (`cut <n>` cuts a cycle at line n, `cut <n> default` clears its pin):");
        for (i, e) in list.iter().enumerate() {
            s.push_str(&format!("\n  {}. {}", i + 1, e.said));
        }
        s
    };
    *SHOWN.lock().unwrap_or_else(|e| e.into_inner()) = list;
    said
}

/// The console's `cut <n>` and `cut <n> default`, on the lines `cycles` last printed.
pub fn on_cut(args: &str) -> Result<String, String> {
    let c = parse_cut(args)?;
    let shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let e = shown.get(c.n - 1).ok_or_else(|| format!("`cut {}`: `cycles` printed {} lines", c.n, shown.len()))?;
    let tx = cut_tx(e, c.pin).ok_or_else(|| format!("`cut {}`: the physics step's reads can't be pinned", c.n))?;
    let queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let queue = queue.ok_or("`cut` needs a session with a member")?;
    queue.submit(Submission { tx, base: 0 }).map_err(|_| "the edit queue is full; try again")?;
    Ok(format!("cut {}: queued ({})", c.n, if c.pin { "pinned" } else { "pin cleared" }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_parses_a_line_and_default() {
        assert_eq!(parse_cut(" 3"), Ok(Cut { n: 3, pin: true }));
        assert_eq!(parse_cut("2 default"), Ok(Cut { n: 2, pin: false }));
        assert!(parse_cut("0").is_err());
        assert!(parse_cut("").is_err());
        assert!(parse_cut("x").is_err());
        assert!(parse_cut("1 2").is_err());
    }

    #[test]
    fn a_cut_is_one_cycle_break_edit_and_the_physics_step_has_none() {
        let e = Entry { said: String::new(), read: Some(([7; 32], "regen".into(), 1025)) };
        let tx = cut_tx(&e, true).unwrap();
        assert_eq!(
            tx.ops,
            vec![Op::SetCycleBreak {
                script: [7; 32],
                system: "regen".into(),
                component: pe_sim::ComponentId(1025),
                pin: Some(PinRow::Cut)
            }]
        );
        assert_eq!(Transaction::decode(&tx.encode()), Some(tx));
        let Op::SetCycleBreak { pin, .. } = &cut_tx(&e, false).unwrap().ops[0] else { panic!() };
        assert_eq!(*pin, None);
        assert_eq!(cut_tx(&Entry { said: String::new(), read: None }, true), None);
    }
}
