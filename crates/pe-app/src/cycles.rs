//! The console's `cycles`, `cut` and `keep` (logic.md 3.5; the user's rule of 2026-11-29: where a cycle of script reads
//! breaks is "determinsitic and controllable by the player"; @coordinator-opus's ruling of 2026-12-01 asked for one path
//! a player can reach).
//!
//! - **`cycles`** lists, one line per field, every read that lies on a cycle in this machine's last order, numbered:
//!   who reads what from whom, whether it reads this step's value or last step's, and what holds it there (the default
//!   rule, oldest first, or the world's pin row, named). Then each read a script marked `prev` (read one step late by
//!   the script's own choice, or read this step after all where a cycle through the mark broke), and each pin that
//!   does nothing, couldn't do all it says, or names no field.
//! - **`cut <n>`** pins line `n`'s field (its component, for a read of all of it) as where its cycle breaks; **`cut <n>
//!   all`** pins every field of the component; **`keep <n>`** keeps the field this step: against the script's `prev`
//!   mark, or against a later pin's cut. **`cut <n> default`** removes the row that holds the line, and the default
//!   rule (or the script's mark) decides again. Each is one `SetCycleBreak` edit, through the log like any edit, so
//!   every member orders the same frame the same way.
//!
//! The list is the simulation thread's, refreshed each publication from the replica's script notes; the numbers name
//! its lines as they were when `cycles` last printed them.

use std::sync::{Arc, Mutex};

use pe_api::queue::{EditQueue, Submission};
use pe_seams::replica::{CycleHow, CycleNote, NoteField};
use pe_world::WorldSnapshot;
use pe_world::cycle_pins::PinRow;
use pe_world::edit::{Actor, Op, Transaction};

/// The read a line is about, as a pin row names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Read {
    /// The reading script's asset and its system's name.
    pub script: [u8; 32],
    pub system: String,
    pub component: u128,
    /// The line's field by name; `None` for all of the component.
    pub field: Option<String>,
    /// The row that holds the line, by its field (`Some(None)`: the component's row); `None` if no row does.
    pub row: Option<Option<String>>,
}

/// One line of the list, and the read `cut` and `keep` name for it: `None` for a line no pin can name (the physics
/// step reading).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub said: String,
    pub read: Option<Read>,
}

static LIST: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static SHOWN: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static QUEUE: Mutex<Option<Arc<EditQueue>>> = Mutex::new(None);

/// The session's edit queue, for `cut` and `keep`.
pub fn install(queue: Arc<EditQueue>) {
    *QUEUE.lock().unwrap_or_else(|e| e.into_inner()) = Some(queue);
}

pub fn uninstall() {
    *QUEUE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    LIST.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// [`uninstall`], only if `mine` is the installed queue: a domain connected in the background that stops, or one
/// travelled away from, leaves the present domain's in place (B2).
pub fn uninstall_if(mine: &Arc<EditQueue>) {
    let installed = QUEUE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|q| Arc::ptr_eq(q, mine));
    if installed {
        uninstall();
    }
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

/// The notes as lines, with the components' and fields' names from `snap`.
pub fn entries(snap: &WorldSnapshot, notes: &[CycleNote]) -> Vec<Entry> {
    entries_in(snap.registry(), notes)
}

/// The notes as lines, with the components' and fields' names from `registry`.
pub fn entries_in(registry: &pe_sim::Registry, notes: &[CycleNote]) -> Vec<Entry> {
    let component = |c: u128| {
        registry.get(pe_sim::ComponentId(c)).map_or_else(|| format!("component {c}"), |d| d.name().to_string())
    };
    // A field's name, as a pin row names it: `None` for all of the component.
    let field_name = |c: u128, f: &NoteField| match f {
        NoteField::All => None,
        NoteField::Field(i) => Some(
            (registry.get(pe_sim::ComponentId(c)).and_then(|d| d.fields().get(*i as usize)))
                .map_or_else(|| format!("field {i}"), |d| d.name.clone()),
        ),
        NoteField::NoSuch(name) => Some(name.clone()),
    };
    let named = |c: u128, f: &NoteField| match field_name(c, f) {
        Some(f) => format!("{}.{f}", component(c)),
        None => component(c),
    };
    notes
        .iter()
        .map(|n| {
            let (who, what) = (system(&n.reader), named(n.component, &n.field));
            let row = || n.row.as_ref().map_or_else(|| component(n.component), |r| named(n.component, r));
            let said = match n.how {
                CycleHow::OnTime => format!("{who} reads {what} from {}, this step", system(&n.writer)),
                CycleHow::Late => {
                    format!("{who} reads {what} from {} one step late (default: oldest first)", system(&n.writer))
                }
                CycleHow::Pinned => {
                    format!("{who} reads {what} from {} one step late (the pin on {})", system(&n.writer), row())
                }
                CycleHow::WithWriter => format!(
                    "{who} reads {what} from {} one step late, with the pin on {}: the same writer",
                    system(&n.writer),
                    row()
                ),
                CycleHow::Kept => {
                    format!("{who} reads {what} from {}, this step (kept by the pin on {})", system(&n.writer), row())
                }
                CycleHow::Marked => format!("{who} reads {what} one step late (the script's prev mark)"),
                CycleHow::MarkedOnTime => format!(
                    "{who} reads {what} this step from at least one writer, though the script marks it prev: a cycle \
                     through the mark broke there"
                ),
                CycleHow::PinUnused => {
                    format!("pin on {who}'s read of {what}: does nothing now (on no cycle, and no prev mark to keep)")
                }
                CycleHow::PinNotHonoured => format!(
                    "pin on {who}'s read of {what}: cut only partly; a declared stage or another pin keeps {who} after \
                     at least one writer, whose value it reads this step (the lines above say which)"
                ),
                CycleHow::PinKeptLate => format!(
                    "pin on {who}'s read of {what}: kept, but still one step late, as the default rule breaks its cycle \
                     there; cut another read on this cycle to keep this one"
                ),
                CycleHow::PinShadowed => {
                    format!("pin on {who}'s read of {what}: an earlier pin decides the same writer, so this one doesn't")
                }
                CycleHow::PinNoSuchField => {
                    format!("pin on {who}'s read of {what}: {} has no such field", component(n.component))
                }
            };
            let pin_note = matches!(
                n.how,
                CycleHow::PinUnused
                    | CycleHow::PinNotHonoured
                    | CycleHow::PinKeptLate
                    | CycleHow::PinShadowed
                    | CycleHow::PinNoSuchField
            );
            let field = field_name(n.component, &n.field);
            let read = n.reader.as_ref().map(|(a, s)| Read {
                script: *a,
                system: s.clone(),
                component: n.component,
                field: field.clone(),
                // A pin's own line is held by that pin.
                row: if pin_note { Some(field.clone()) } else { n.row.as_ref().map(|r| field_name(n.component, r)) },
            });
            Entry { said, read }
        })
        .collect()
}

/// What `cut` or `keep` was asked: line `n` (1-based), and what to do there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    pub n: usize,
    pub what: Do,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Do {
    /// `cut <n>`: a cut row on the line's field.
    Cut,
    /// `cut <n> all`: a cut row on the line's component.
    CutAll,
    /// `keep <n>`: a kept row on the line's field.
    Keep,
    /// `cut <n> default`: no row where the line's holder is.
    Clear,
}

const SAY_CUT: &str = "say `cut <n>` to cut a cycle at line n of `cycles` (that field), `cut <n> all` to cut all of its \
                       component, or `cut <n> default` to clear the pin that holds it";

/// `cut <n>`, `cut <n> all` or `cut <n> default`; `args` follows the word.
pub fn parse_cut(args: &str) -> Result<Cut, String> {
    let words: Vec<&str> = args.split_whitespace().collect();
    let n = |w: &str| w.parse::<usize>().ok().filter(|&n| n >= 1);
    let Some((first, rest)) = words.split_first() else { return Err(SAY_CUT.into()) };
    let what = match rest {
        [] => Some(Do::Cut),
        ["all"] => Some(Do::CutAll),
        ["default"] => Some(Do::Clear),
        _ => None,
    };
    n(first).zip(what).map(|(n, what)| Cut { n, what }).ok_or_else(|| SAY_CUT.into())
}

/// `keep <n>`; `args` follows the word.
pub fn parse_keep(args: &str) -> Result<Cut, String> {
    match args.split_whitespace().collect::<Vec<_>>()[..] {
        [w] => w.parse::<usize>().ok().filter(|&n| n >= 1).map(|n| Cut { n, what: Do::Keep }),
        _ => None,
    }
    .ok_or_else(|| "say `keep <n>` to keep line n of `cycles` this step".into())
}

/// The edit for `what` on `e`.
pub fn cut_tx(e: &Entry, what: Do) -> Option<Transaction> {
    let r = e.read.clone()?;
    let (field, pin, label) = match what {
        Do::Cut => (r.field, Some(PinRow::Cut), "Cut a cycle here"),
        Do::CutAll => (None, Some(PinRow::Cut), "Cut a cycle here"),
        Do::Keep => (r.field, Some(PinRow::Kept), "Keep a read this step"),
        Do::Clear => (r.row.unwrap_or(r.field), None, "Clear a cycle pin"),
    };
    let op = Op::SetCycleBreak {
        script: r.script,
        system: r.system,
        component: pe_sim::ComponentId(r.component),
        field,
        pin,
    };
    Some(Transaction {
        inline: vec![],
        actor: Actor::Person,
        label: Some(label.into()),
        preconditions: Vec::new(),
        ops: vec![op],
        blobs: Vec::new(),
    })
}

/// The console's `cycles`.
pub fn on_cycles() -> String {
    let list = LIST.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let said = if list.is_empty() {
        "cycles: no script reads are on a cycle or marked prev here, and no pin is set".to_string()
    } else {
        let mut s = String::from(
            "cycles (`cut <n>` cuts a cycle at line n, `cut <n> all` at all of its component, `keep <n>` keeps it \
             this step, `cut <n> default` clears its pin):",
        );
        for (i, e) in list.iter().enumerate() {
            s.push_str(&format!("\n  {}. {}", i + 1, e.said));
        }
        s
    };
    *SHOWN.lock().unwrap_or_else(|e| e.into_inner()) = list;
    said
}

/// The console's `cut <n> [all | default]`, on the lines `cycles` last printed.
pub fn on_cut(args: &str) -> Result<String, String> {
    submit("cut", parse_cut(args)?)
}

/// The console's `keep <n>`, on the lines `cycles` last printed.
pub fn on_keep(args: &str) -> Result<String, String> {
    submit("keep", parse_keep(args)?)
}

fn submit(word: &str, c: Cut) -> Result<String, String> {
    let shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let e = shown.get(c.n - 1).ok_or_else(|| format!("`{word} {}`: `cycles` printed {} lines", c.n, shown.len()))?;
    let tx = cut_tx(e, c.what).ok_or_else(|| format!("`{word} {}`: the physics step's reads can't be pinned", c.n))?;
    let queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let queue = queue.ok_or_else(|| format!("`{word}` needs a session with a member"))?;
    queue.submit(Submission { tx, base: 0 }).map_err(|_| "the edit queue is full; try again")?;
    let done = match c.what {
        Do::Cut => "pinned",
        Do::CutAll => "pinned, all of the component",
        Do::Keep => "kept",
        Do::Clear => "pin cleared",
    };
    Ok(format!("{word} {}: queued ({done})", c.n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_and_keep_parse_a_line_and_their_words() {
        assert_eq!(parse_cut(" 3"), Ok(Cut { n: 3, what: Do::Cut }));
        assert_eq!(parse_cut("3 all"), Ok(Cut { n: 3, what: Do::CutAll }));
        assert_eq!(parse_cut("2 default"), Ok(Cut { n: 2, what: Do::Clear }));
        assert!(parse_cut("0").is_err());
        assert!(parse_cut("").is_err());
        assert!(parse_cut("x").is_err());
        assert!(parse_cut("1 2").is_err());
        assert!(parse_cut("all").is_err());
        assert_eq!(parse_keep("4"), Ok(Cut { n: 4, what: Do::Keep }));
        assert!(parse_keep("4 all").is_err());
        assert!(parse_keep("").is_err());
    }

    fn line(field: Option<&str>, row: Option<Option<&str>>) -> Entry {
        let read = Read {
            script: [7; 32],
            system: "regen".into(),
            component: 1025,
            field: field.map(Into::into),
            row: row.map(|r| r.map(Into::into)),
        };
        Entry { said: String::new(), read: Some(read) }
    }

    fn op(e: &Entry, what: Do) -> (Option<String>, Option<PinRow>) {
        let tx = cut_tx(e, what).unwrap();
        assert_eq!(Transaction::decode(&tx.encode()).as_ref(), Some(&tx));
        let [Op::SetCycleBreak { script, system, component, field, pin }] = &tx.ops[..] else { panic!("{tx:?}") };
        assert_eq!((*script, system.as_str(), *component), ([7; 32], "regen", pe_sim::ComponentId(1025)));
        (field.clone(), *pin)
    }

    /// @fable-reviewer's row, printed: the hp line names its pin, the max line says it goes late with that pin (the
    /// same writer), and a marked read says the mark; each line's read names its field and the row that holds it.
    #[test]
    fn the_lines_name_the_field_and_the_row_that_holds_it() {
        use pe_sim::{ComponentDesc, ComponentId, FieldDesc, FieldKind, Registry};
        let c = ComponentId(ComponentId::FIRST_USER + 1);
        let mut registry = Registry::new();
        let fields = vec![FieldDesc::new("hp", FieldKind::F32, 0, 1), FieldDesc::new("max", FieldKind::F32, 4, 1)];
        registry.register(ComponentDesc::new(c, "Health", fields).unwrap()).unwrap();
        let (r, w, m) =
            (Some(([2; 32], "r".to_string())), Some(([1; 32], "w".to_string())), Some(([4; 32], "m".to_string())));
        let note = |reader: &Option<([u8; 32], String)>, writer, field, how, row| CycleNote {
            reader: reader.clone(),
            writer,
            component: c.0,
            field: NoteField::Field(field),
            how,
            row,
        };
        let notes = [
            note(&r, w.clone(), 0, CycleHow::Pinned, Some(NoteField::Field(0))),
            note(&r, w.clone(), 1, CycleHow::WithWriter, Some(NoteField::Field(0))),
            note(&m, None, 0, CycleHow::Marked, None),
        ];
        let lines = entries_in(&registry, &notes);
        let said: Vec<&str> = lines.iter().map(|e| e.said.as_str()).collect();
        assert_eq!(
            said,
            [
                "r (script 02020202) reads Health.hp from w (script 01010101) one step late (the pin on Health.hp)",
                "r (script 02020202) reads Health.max from w (script 01010101) one step late, with the pin on \
                 Health.hp: the same writer",
                "m (script 04040404) reads Health.hp one step late (the script's prev mark)",
            ]
        );
        let read = lines[1].read.as_ref().unwrap();
        assert_eq!((read.field.as_deref(), &read.row), (Some("max"), &Some(Some("hp".to_string()))));
        assert_eq!(lines[2].read.as_ref().unwrap().row, None);
    }

    /// One `SetCycleBreak` edit each: `cut` pins the line's field, `all` the component, `keep` keeps the field, and
    /// `default` clears the row that holds the line (here the component's), else the field's own.
    #[test]
    fn each_word_is_one_cycle_break_edit_and_the_physics_step_has_none() {
        let hp = line(Some("hp"), Some(None));
        assert_eq!(op(&hp, Do::Cut), (Some("hp".into()), Some(PinRow::Cut)));
        assert_eq!(op(&hp, Do::CutAll), (None, Some(PinRow::Cut)));
        assert_eq!(op(&hp, Do::Keep), (Some("hp".into()), Some(PinRow::Kept)));
        assert_eq!(op(&hp, Do::Clear), (None, None));
        assert_eq!(op(&line(Some("hp"), None), Do::Clear), (Some("hp".into()), None));
        assert_eq!(op(&line(None, None), Do::Cut), (None, Some(PinRow::Cut)));
        assert_eq!(cut_tx(&Entry { said: String::new(), read: None }, Do::Cut), None);
    }
}
