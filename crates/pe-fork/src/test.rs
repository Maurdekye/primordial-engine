//! `code.test` (logic.md 10.4.2): a candidate build in three forks, stepped side by side, compared at every cut.
//!
//! - **Run A, straight:** the scenario from the fork's start.
//! - **Run B, random rollbacks:** the same, with rollbacks drawn from the seed, each back by 1-30 frames and replayed.
//!   Its roots must equal A's; a difference is [`Divergence::Rollback`], which with per-frame instance resets is an
//!   engine or host fault, never the script's.
//! - **Run C, reset per call:** the same, with a runner that resets every instance before every call. Its roots must
//!   equal A's; a difference is [`Divergence::HiddenState`]: the script carries memory from one call to the next.
//!
//! The candidate reaches the forks as a transaction (its `CommitScript`), applied at the start, so each fork re-keys
//! and activates it as the world would; attaching it to objects is a scenario step after its activation. pe-fork runs no wasm itself: the caller's
//! [`RunnerFactory`] makes each fork's runner, holding the candidate's module, with the reset mode asked for.

use pe_core::{LineId, MemberKey, ObjectId};
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl, ScriptRunner};
use pe_seams::{EntryRef, EntrySource, Frame, Hash, Outcome};
use pe_sim::{ComponentId, FieldKind, SimStore};
use pe_world::edit::{Actor, Op::AttestBuild, Transaction};

use crate::Fork;

/// The most frames a scenario runs (logic.md 10.4.2).
pub const MAX_FRAMES: u64 = 1_800;
/// The farthest back one of run B's rollbacks reaches.
pub const MAX_BACK: u64 = 30;
/// The most differing rows a divergence names.
pub const MAX_ROWS: usize = 32;

/// Makes one fork's script runner. `per_call`: reset every instance before every call (run C); otherwise every
/// frame, as live.
pub type RunnerFactory<'a> = dyn Fn(bool) -> Box<dyn ScriptRunner> + 'a;

/// One step of a scenario, at a frame counted from the fork's start.
#[derive(Clone, Debug)]
pub enum Step {
    /// An edit, applied at that frame.
    Edit(Transaction),
    /// An input of the local member.
    Input(pe_world::Input),
    /// A check on one field of one row, in run A's world at the start of that frame.
    Assert(Assertion),
}

/// A field check: `object`'s `component` row, its field `field` (element 0), compared with `value`.
#[derive(Clone, Debug, PartialEq)]
pub struct Assertion {
    pub object: ObjectId,
    pub component: ComponentId,
    pub field: String,
    pub op: Cmp,
    pub value: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

/// What `code.test` runs.
#[derive(Clone, Debug)]
pub struct Scenario {
    /// The steps, by frame from the start (stable within one frame).
    pub steps: Vec<(u64, Step)>,
    /// How many frames to run, at most [`MAX_FRAMES`].
    pub frames: u64,
    /// Run B's rollbacks, at most one per cut interval.
    pub rollbacks: u32,
    /// Draws run B's rollbacks; the report names it, so a run can be repeated.
    pub seed: u64,
}

/// Why `code.test` refused to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No settled state to fork: the live replica's first state is above h (M2 F6 E).
    NoAgreedState,
    TooManyFrames {
        asked: u64,
        max: u64,
    },
    /// The candidate's own transaction was refused, with the world's outcome.
    CandidateRefused(String),
    /// The candidate was committed but didn't activate in the forks by `by`: why, as the world recorded it.
    NotActivated {
        by: Frame,
        why: String,
    },
}

/// How a run differed from run A.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Divergence {
    /// Run B (random rollbacks): the engine's or the host's fault.
    Rollback { frame: Frame, rows: Vec<(ObjectId, ComponentId)> },
    /// Run C (reset per call): the script keeps memory from one call to the next.
    HiddenState { frame: Frame, rows: Vec<(ObjectId, ComponentId)> },
}

/// One assertion's result.
#[derive(Clone, Debug, PartialEq)]
pub struct Checked {
    pub frame: Frame,
    pub assertion: Assertion,
    /// The field's value, or why it couldn't be read.
    pub got: Result<f64, String>,
    pub passed: bool,
}

/// What `code.test` found. All of it is the author's machine's data, never world state.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    /// The frame the forks started at (the live replica's settled state's), the first frame the candidate ran (the scenario's frame 0), and the
    /// frame they ended at.
    pub start: Frame,
    pub runs_from: Frame,
    pub end: Frame,
    pub seed: u64,
    /// The first divergence of run B and of run C, if any.
    pub divergences: Vec<Divergence>,
    /// Scenario edits the world refused, by frame, with the world's outcome.
    pub refused: Vec<(Frame, String)>,
    pub assertions: Vec<Checked>,
    /// Faults the forks' replicas counted (A, B, C).
    pub faults: [u64; 3],
    /// Run B's rollbacks, as (from, to) frames.
    pub rollbacks: Vec<(Frame, Frame)>,
    /// Run A's roots at its cut frames.
    pub roots: Vec<(Frame, Hash)>,
}

impl Report {
    /// Every run agreed, every assertion passed, the world took every scenario edit, and nothing faulted.
    pub fn passed(&self) -> bool {
        self.divergences.is_empty()
            && self.assertions.iter().all(|c| c.passed)
            && self.refused.is_empty()
            && self.faults == [0; 3]
    }
}

/// Runs `scenario` in three forks of `live` at its settled state, checked against `source`'s set (logic.md 10.4.2).
/// `candidate` gives the candidate's transaction (its
/// commit) for the forks' start frame, which the commit must name as `activate_at`.
#[allow(clippy::too_many_arguments)]
pub fn code_test(
    live: &ReplicaImpl<PeWorld>,
    source: &dyn EntrySource,
    config: impl Fn() -> ReplicaConfig,
    line: LineId,
    author: MemberKey,
    runner: &RunnerFactory<'_>,
    candidate: &dyn Fn(Frame) -> Transaction,
    scenario: &Scenario,
) -> Result<Report, Refusal> {
    if scenario.frames > MAX_FRAMES {
        return Err(Refusal::TooManyFrames { asked: scenario.frames, max: MAX_FRAMES });
    }
    let cut_every = config().cut_every.max(1);
    let fork = |per_call| Fork::at_agreed(live, source, config(), line, author, Some(runner(per_call)));
    let (Some(mut a), Some(mut b), Some(mut c)) = (fork(false), fork(false), fork(true)) else {
        return Err(Refusal::NoAgreedState);
    };
    let start = a.start();
    let mut report = Report {
        start,
        runs_from: start,
        end: start,
        seed: scenario.seed,
        divergences: Vec::new(),
        refused: Vec::new(),
        assertions: Vec::new(),
        faults: [0; 3],
        rollbacks: Vec::new(),
        roots: Vec::new(),
    };
    let candidate = candidate(start);
    let first = [&mut a, &mut b, &mut c].map(|f| f.apply(&candidate));
    let run0 = activate(&mut [&mut a, &mut b, &mut c], first[0])?;
    report.runs_from = run0;
    let mut rng = scenario.seed | 1;
    let mut steps: Vec<&(u64, Step)> = scenario.steps.iter().collect();
    steps.sort_by_key(|(at, _)| *at);
    let mut next = 0;
    let mut pending: Vec<(Frame, EntryRef)> = Vec::new();
    let (mut b_off, mut c_off) = (false, false);
    let end = run0.0 + scenario.frames;
    let rollback_every = (scenario.frames / u64::from(scenario.rollbacks.max(1))).max(cut_every);
    let mut next_rollback = run0.0 + rollback_every;
    let mut f = run0.0;
    while f < end {
        // This frame's steps, before stepping it.
        while let Some((at, step)) = steps.get(next).map(|s| (run0.0 + s.0, &s.1)) {
            if at != f {
                break;
            }
            match step {
                Step::Edit(tx) => {
                    let e = a.apply(tx);
                    b.apply(tx);
                    c.apply(tx);
                    pending.push((Frame(f), e));
                }
                Step::Input(i) => {
                    a.input(i);
                    b.input(i);
                    c.input(i);
                }
                Step::Assert(x) => {
                    let got = read_field(a.world().store(), x);
                    let passed = got.as_ref().is_ok_and(|v| compare(*v, x.op, x.value));
                    report.assertions.push(Checked { frame: Frame(f), assertion: x.clone(), got, passed });
                }
            }
            next += 1;
        }
        // To the next cut frame, or the next step's frame if it comes first.
        let step_at = steps.get(next).map_or(u64::MAX, |s| run0.0 + s.0);
        let to = (f + 1).next_multiple_of(cut_every).min(end).min(step_at.max(f + 1));
        for fork in [&mut a, &mut b, &mut c] {
            fork.step(to - f).expect("within MAX_STEP");
        }
        f = to;
        // Run B rewinds now and then, by up to MAX_BACK frames, never below its start.
        if scenario.rollbacks > 0 && f >= next_rollback && f > run0.0 + 1 {
            next_rollback += rollback_every;
            rng = xorshift(rng);
            let back = 1 + rng % MAX_BACK.min(f - run0.0 - 1).max(1);
            let back_to = Frame(f - back).max(b.lowest_rollback());
            if back_to.0 < f && b.rollback(back_to).is_ok() {
                report.rollbacks.push((Frame(f), back_to));
            }
        }
        if f.is_multiple_of(cut_every) {
            let ra = a.root_at(Frame(f));
            if let Some(ra) = ra {
                report.roots.push((Frame(f), ra));
            }
            if !b_off && b.root_at(Frame(f)) != ra {
                b_off = true;
                let rows = differing_rows(a.world().store(), b.world().store());
                report.divergences.push(Divergence::Rollback { frame: Frame(f), rows });
            }
            if !c_off && c.root_at(Frame(f)) != ra {
                c_off = true;
                let rows = differing_rows(a.world().store(), c.world().store());
                report.divergences.push(Divergence::HiddenState { frame: Frame(f), rows });
            }
        }
    }
    for (at, e) in pending {
        if let Some((_, o)) = a.outcome(&e)
            && !matches!(o, Outcome::Applied { .. })
        {
            report.refused.push((at, format!("{o:?}")));
        }
    }
    report.end = a.frame();
    report.faults = [a.replica().faults(), b.replica().faults(), c.replica().faults()];
    Ok(report)
}

/// Activates the candidate in every fork (@shader-reviewer's High on a5604652). A commit activates once a quorum of
/// the voters at its frame has attested it (world-model.md 7.9), and a fork holds every live member as a voter but
/// only the author's attestation, the commit's own. So in the frame after the commit each fork stamps an
/// `AttestBuild` from every other voter, unsigned on its private chain: the stand-in for their builds, which a fork
/// never waits for. The commit then activates at the end of that frame, and the scenario runs from the next. If it
/// still hasn't, the world's record says why, and `code.test` stops there.
fn activate(forks: &mut [&mut Fork; 3], commit: EntryRef) -> Result<Frame, Refusal> {
    for f in forks.iter_mut() {
        f.step(1).expect("one frame");
    }
    let a = &forks[0];
    match a.outcome(&commit) {
        Some((_, Outcome::Applied { .. })) => {}
        other => return Err(Refusal::CandidateRefused(format!("{other:?}"))),
    }
    // One voter (the author) is its own quorum: active at the end of its frame already.
    if a.world().modules().values().any(|m| m.version.entry == commit) {
        return Ok(a.frame());
    }
    let Some((&asset, p)) = a.world().pending().iter().find(|(_, p)| p.version.entry == commit) else {
        return Err(Refusal::NotActivated { by: a.frame(), why: "no pending commit".into() });
    };
    let (version, attest) =
        (p.version, AttestBuild { script: asset, version: Hash(p.source.hash), module: p.author_module });
    let others: Vec<MemberKey> =
        p.voters.iter().filter(|v| !p.attested.iter().any(|(k, _)| k == *v)).copied().collect();
    let tx = Transaction {
        inline: vec![],
        actor: Actor::Person,
        label: None,
        preconditions: vec![],
        ops: vec![attest],
        blobs: vec![],
    };
    for f in forks.iter_mut() {
        for &v in &others {
            f.apply_as(v, &tx);
        }
        f.step(1).expect("one frame");
    }
    let a = &forks[0];
    if a.world().modules().get(&asset).is_some_and(|m| m.version == version) {
        return Ok(a.frame());
    }
    let why = a.world().pending().get(&asset).map_or("gone".to_string(), |p| format!("{:?}", p.void));
    Err(Refusal::NotActivated { by: a.frame(), why })
}

fn xorshift(mut x: u64) -> u64 {
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    x
}

fn compare(got: f64, op: Cmp, want: f64) -> bool {
    match op {
        Cmp::Eq => got == want,
        Cmp::Ne => got != want,
        Cmp::Lt => got < want,
        Cmp::Le => got <= want,
        Cmp::Gt => got > want,
        Cmp::Ge => got >= want,
    }
}

/// One numeric field's element 0, as f64.
fn read_field(store: &SimStore, x: &Assertion) -> Result<f64, String> {
    let desc = store.registry().get(x.component).ok_or_else(|| format!("no component {:?}", x.component))?;
    let field = desc.fields().iter().find(|f| f.name == x.field).ok_or_else(|| format!("no field {}", x.field))?;
    let row = store.get_raw(x.component, x.object).ok_or_else(|| format!("no row on {:?}", x.object))?;
    let at = field.offset as usize;
    let b = |n: usize| row.get(at..at + n).ok_or_else(|| "row too short".to_string());
    Ok(match field.kind {
        FieldKind::U8 | FieldKind::Bool => f64::from(b(1)?[0]),
        FieldKind::I8 => f64::from(b(1)?[0] as i8),
        FieldKind::U16 => f64::from(u16::from_le_bytes(b(2)?.try_into().unwrap())),
        FieldKind::I16 => f64::from(i16::from_le_bytes(b(2)?.try_into().unwrap())),
        FieldKind::U32 => f64::from(u32::from_le_bytes(b(4)?.try_into().unwrap())),
        FieldKind::I32 => f64::from(i32::from_le_bytes(b(4)?.try_into().unwrap())),
        FieldKind::U64 => u64::from_le_bytes(b(8)?.try_into().unwrap()) as f64,
        FieldKind::I64 => i64::from_le_bytes(b(8)?.try_into().unwrap()) as f64,
        FieldKind::F32 => f64::from(f32::from_le_bytes(b(4)?.try_into().unwrap())),
        FieldKind::F64 => f64::from_le_bytes(b(8)?.try_into().unwrap()),
        other => return Err(format!("field {} is {other:?}, not a number", x.field)),
    })
}

/// The rows that differ between two stores, at most [`MAX_ROWS`]: by component in id order, then object.
fn differing_rows(a: &SimStore, b: &SimStore) -> Vec<(ObjectId, ComponentId)> {
    let mut out = Vec::new();
    for desc in a.registry().iter() {
        let c = desc.id();
        let ((ia, ra), (ib, rb)) = (a.column_raw(c), b.column_raw(c));
        let size = desc.size();
        let row = |ids: &[ObjectId], rows: &'_ [u8], id: ObjectId| {
            ids.binary_search(&id).ok().map(|i| rows[i * size..(i + 1) * size].to_vec())
        };
        let mut ids: Vec<ObjectId> = ia.iter().chain(ib).copied().collect();
        ids.sort();
        ids.dedup();
        for id in ids {
            if row(ia, ra, id) != row(ib, rb, id) {
                out.push((id, c));
                if out.len() == MAX_ROWS {
                    return out;
                }
            }
        }
    }
    out
}
