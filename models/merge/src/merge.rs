//! The single-pass merge (@fable-reviewer's rule, approved by the user on 2026-11-28; its design is the
//! coordinator's merge-b/single-pass.md until @diverge-eng's rewrite of divergence.md 9.2-9.3a replaces it), as merge
//! engine v1 will compute it, with its controls as mutations.
//!
//! - Frames: `fb = 0`, `F_M = 4`, `A = 6` (9.5's toy values). `ours` (`E_o`) and `theirs` (`E_t`) are stamped in
//!   `[fb, F_M)`; main's entries in `[F_M, A)` are `E_o2`.
//! - The agreed order is (stamp, tie rank, author, seq): the author stands for the chain, one chain per member here.
//!   The tie rank is one free bit per frame (the input's `tie`): whether the returner's entries at that stamp come
//!   before main's or after them.
//! - `E_r = E_t \ E_o` by id, where `E_o` counts only main's applied entries; a returning entry stamped at or above
//!   `F_M` is refused `AfterMergePoint`. An entry and its re-issue count once, through the re-issue's link to its
//!   original, as main's (the coordinator's ruling on property 5's Admit case, 2026-11-28): a returning original whose
//!   re-issue main applied is reported `Reissued`, and so is a returning re-issue of an entry main applied.
//! - **Two worlds step side by side from the base, once.** `O` is the line as it happened: main's final entries
//!   (`E_o`'s applied ones, then `E_o2`), plus the witnessed returning entries, which 9.3 lets change final outcomes
//!   (the model's pick on how witnessed entries meet a put-back; @diverge-eng's to confirm). `W` is `O` with the
//!   unwitnessed returning entries woven in at their stamps.
//! - **A final entry** applies in `O`, then in `W`. If its outcome in `W` differs (the strict comparison), its read
//!   set ([`read_set`]) is copied from `O`'s state just before it into `W` (a put-back), and it is applied again, so
//!   it comes out as it did. **A returning entry**, witnessed or not, applies in `W` by the ordinary rules and is
//!   never put back: the returner keeps every action, and is told about each put-back.
//! - The pair runs on to `A`, so main's entries in `[F_M, A)` are protected the same way. `S_1` is `W` at `F_M` and
//!   `S_A` is `W` at `A`; below `A` the line is main's own (P-M3). Cost: two simulations of the gap, no search.

use std::collections::{BTreeMap, BTreeSet};

use crate::world::{
    Edit, Member, OBJS, Obj, Op, Outcome, RETURNER, Reason, World, ancestors, apply, copy_admin, copy_obj, descendants,
    edit_state, slot, step,
};

pub const FB: u8 = 0;
pub const F_M: u8 = 4;
pub const A: u8 = 6;

/// An entry: its stamp, its author (and chain), its sequence in that chain, and its op.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Entry {
    pub stamp: u8,
    pub author: Member,
    pub seq: u8,
    pub op: Op,
}

pub type Id = (Member, u8);

impl Entry {
    pub fn id(&self) -> Id {
        (self.author, self.seq)
    }

    /// The agreed order's key under the input's tie bits: stamp, tie rank, author, seq.
    pub fn key(&self, tie: u8) -> (u8, u8, Member, u8) {
        let returner_first = tie & (1 << self.stamp) != 0;
        // A Branch opens its frame (r8: the switch and the record, then the frame's entries).
        let rank = if self.op == Op::Branch { 0 } else { 1 + u8::from((self.author == RETURNER) != returner_first) };
        (self.stamp, rank, self.author, self.seq)
    }
}

/// Main's final verdict on one of its entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Verdict {
    Valid,
    /// Voided as late: left out of `O`, applied at its stamp if it returns.
    Late,
}

/// One merge's inputs (9.2), as the agreed data gives them.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Input {
    /// `E_o`, main's final log in `[fb, F_M)`, with its verdicts.
    pub e_o: Vec<(Entry, Verdict)>,
    /// `E_o2`, main's entries in `[F_M, A)`.
    pub e_o2: Vec<Entry>,
    /// `E_t`: the returner's own entries and the main entries it received and applied.
    pub e_t: Vec<Entry>,
    /// The returning entries `M` carries a witness statement for.
    pub witnessed: Vec<Id>,
    /// The one frame with contact on, if any.
    pub contact: Option<u8>,
    /// The tie rank: bit `f` set puts the returner's entries stamped `f` before main's.
    pub tie: u8,
    /// Re-issue links: (a re-issued entry, its original). In the design these come from Branch's list of re-issued
    /// ids, paired by position with A's first entries on L' (diverge-eng); the model's input is abstract either way.
    pub reissues: Vec<(Id, Id)>,
    /// An earlier merge's landing inside this merge's gap, if any (the two-merge case).
    pub landing: Option<Landing>,
    /// The world's depth limit.
    pub limit: u8,
}

/// An earlier merge's landing at `A1 = frame`, inside this merge's gap (the coordinator's two-merge ruling,
/// 2026-11-28): on main's line the state at the start of `frame` became `S_A1`, main's state just
/// before it with `edits` applied. It counts as one final entry, ahead of the frame's entries. What merge 1 changed is
/// the hash tree's diff between main's own state just before `A1` and `S_A1`; `O` and `W` each get a put-back of
/// exactly that from `S_A1`. Where the returner had changed one of those too (its `W` differs there from main's
/// state), merge 1's version stands and the returner is told.
///
/// The ruling's text diffs against `O` just before `A1` instead (`LandingVsO`, a control here). The two differ only
/// where a witnessed returning entry before `A1` changed something: `O` holds it but main's line doesn't, so that
/// diff names objects merge 1 never touched and puts main's version back over the returner's witnessed work.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Landing {
    pub frame: u8,
    pub edits: Vec<Edit>,
    /// Every tombstone older than the landing has expired (r15, the coordinator's T1 ruling): the delete frames come
    /// from the passes' records (the edits' frames for `S_A1`'s deletes, the pass's own for the returner's), which
    /// don't expire; only `TombstoneOnly` reads the tombstones, and finds none.
    pub expired: bool,
}

/// `S_A1`: `pre`, main's state at the start of the landing's frame, with its edits.
pub fn land(pre: &World, l: &Landing) -> World {
    let mut w = *pre;
    for e in &l.edits {
        edit_state(&mut w, *e);
    }
    w
}

/// Whether `a` and `b` agree on what `r` names.
pub fn same_at(a: &World, b: &World, r: Read) -> bool {
    match r {
        Read::Obj(o) => a.obj(o) == b.obj(o) && o.body().is_none_or(|i| a.pos[i] == b.pos[i]),
        Read::Admin(m) => a.admins & (1 << m) == b.admins & (1 << m),
        Read::G => a.g == b.g,
    }
}

/// Every object and row `a` and `b` differ on, in id order: the hash tree's diff.
pub fn diff(a: &World, b: &World) -> Vec<Read> {
    every_read().into_iter().filter(|r| !same_at(a, b, *r)).collect()
}

/// Every object and row of the toy world, in id order.
pub fn every_read() -> Vec<Read> {
    let mut v: Vec<Read> = OBJS.iter().map(|o| Read::Obj(*o)).collect();
    v.extend((0..4).map(Read::Admin));
    v.push(Read::G);
    v.sort();
    v
}

/// The put-back of what `r` names from `src` into `w`.
pub fn copy_read(w: &mut World, moved: &mut [bool; 2], src: &World, src_moved: &[bool; 2], r: Read, with_body: bool) {
    match r {
        Read::Obj(x) => copy_obj(w, moved, src, src_moved, x, with_body),
        Read::Admin(a) => copy_admin(w, src, a),
        Read::G => w.g = src.g,
    }
}

/// The other end of `id`'s re-issue link, if it has one.
pub fn linked(input: &Input, id: Id) -> Option<Id> {
    input.reissues.iter().find_map(|&(r, o)| {
        if r == id {
            Some(o)
        } else if o == id {
            Some(r)
        } else {
            None
        }
    })
}

/// A mutation of the merge: the controls, each of which some property must catch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mutation {
    None,
    /// Order the replay by arrival (the inputs' order) instead of the agreed order.
    MergeByArrival,
    /// Apply the returning entries at their stamps on main's line, rewriting final frames.
    ApplyAtStamp,
    /// Treat every returning entry as witnessed (so it goes into `O`).
    NoWitnessCheck,
    /// Refuse every returning entry stamped before a final entry it conflicts with (the old rule's general form).
    RefuseAllEarlier,
    /// Drop returning work that conflicts with nothing.
    MergeDropsSide,
    /// Leave out returning entries main voided.
    VoidSplitEntries,
    /// Count an entry in both lines twice.
    NoDedupe,
    /// Ignore re-issue links, so an entry and its re-issue both take effect (@diverge-eng's control).
    NoReissueLink,
    /// Take the union of both sides' admin lists.
    UnionAdminsAlways,
    /// A final entry whose outcome differs in `W` keeps the differing outcome: no put-back.
    NoPutBack,
    /// The read set is copied, but the final entry is not applied again.
    NoReapply,
    /// The put-back copies an object's rows but not its body (height and motion).
    NarrowReadSet,
    /// The put-back copies the whole of `O` into `W`, the returner's work with it.
    PutBackWorld,
    /// The put-back leaves out the first object of a read set of two (@diverge-eng's control).
    ReadSetMissesOne,
    /// A witnessed returning entry goes into `W` only, not `O`, so it meets a put-back (@diverge-eng's control).
    WitnessedInWOnly,
    /// A put-back leaves a `W`-only object it reached through structure where it was (r8's `NoDetach`): the re-apply
    /// still differs, a merge fault on an honest case.
    NoDetach,
    /// A put-back copies a `W`-only object it reached through structure from `O`, so removes the returner's object.
    RemoveReached,
    /// Main's entries in `[F_M, A)` are not protected.
    Stage2Unprotected,
    /// The landing is not put back into `W`: the returner's world never sees merge 1.
    NoLandingPutBack,
    /// `W` takes `S_A1` whole at the landing, the returner's work with it.
    LandingWhole,
    /// Where the returner changed an object merge 1 changed too, the returner's version stands.
    LandingB2Wins,
    /// The landing's put-back is the diff against `O` just before it (the ruling's text), not against main's own
    /// state: it undoes a witnessed returning entry's work merge 1 never touched.
    LandingVsO,
    /// The pass leaves main's `Branch`es in the gap out of `O` and `W` (r8 applies them in both).
    NoBranchReplay,
    /// The landing keeps the sealed originals merge 1 used up.
    KeepUsedUp,
    /// The landing puts back and stops: an object `W` holds under a now-gone parent stays there.
    LandingNoSettle,
    /// The landing never destroys: every hanging object is kept, whatever the frames say.
    SettleAlwaysOrphan,
    /// The landing reads an object's own joined frame, not the latest along its chain (an object created under `D`
    /// before the delete, with `D` moved under the deleted object after it, is destroyed and `D`'s part split).
    SettleOwnFrame,
    /// The mirror case skipped: `X` nested under an object the returner deleted is always rooted (P-M12).
    NoMirror,
    /// A put-back's past-the-limit leftovers (edge 3) go unreported (P-M11).
    DropTooDeep,
    /// The delete frames come from tombstones, not the passes' records (r15's T1): past a tombstone's life every
    /// order rule falls to "a root" (P-M12).
    TombstoneOnly,
    /// The depth variant detaches the moved object itself (merge 1's nested `X`, or the `X` a put-back's copied link
    /// moved) instead of the topmost object below it (P-M13, @world-chunks' M2).
    DetachMoved,
    /// The landing's settle step changes a kept object's version besides rooting it (P-M9, @world-chunks' M1).
    SettleBumpsKept,
    /// The witnessed set is taken as `M` carries it, not closed per author (r14's `UnclosedWitness`): a witnessed entry
    /// after its own author's unwitnessed one is pinned to an `O` that lacks that one, so it undoes it (P-M6).
    UnclosedWitness,
    /// The closure runs per chain, not per author: a restart's witnessed entry after the old chain's unwitnessed one
    /// undoes it (P-M6).
    ClosurePerChain,
    /// A put-back copies `O`'s absence of a `W`-only object the entry read (r14's `RemoveWOnly`): a delete with no
    /// delete (P-M15).
    RemoveWOnly,
    /// Not a control: the loose outcome comparison (the variant alone, not the reason), against the strict one the
    /// coordinator ruled for merge v1. Run on its own (`merge-model loose`), its P-M1 count is how many inputs the
    /// two disagree on, the data for loosening later (the ruling's condition 5).
    LooseOutcomes,
}

/// How a returning entry came out (9.3, step 6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Returning {
    MergedIn(Outcome),
    /// Applied, and refused by the ordinary rules in the merged order.
    Refused(Reason),
    /// Not applied: main applied its re-issue (or the original it re-issues), named here.
    Reissued(Id),
    /// Left out: only a control yields it.
    Dropped,
    AfterMergePoint,
}

/// What an entry's outcome reads, as the put-back copies it: an object whole (its fields, hold, version, parent and
/// existence, and its body's height and motion), or one member's admin bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Read {
    Obj(Obj),
    Admin(Member),
    /// The settings row (only a landing's diff names it: no entry's verdict reads it).
    G,
}

/// An entry's read set: exactly what its rule consults (@diverge-eng, 2026-11-28: exact, as apply records it; never
/// contacts), in id order, the order a put-back copies in. In the toy: the object (or, for an add-on, the author's
/// slot and the object it goes under) whole, a grab's body height included, and for a seat change the author's admin
/// bit. A `WriteG` reads nothing. The rules read nothing else, so the re-applied verdict equals `O`'s (P-M4 checks).
pub fn read_set(e: &Entry) -> Vec<Read> {
    let mut reads: Vec<Read> = match e.op {
        Op::Grab(o) | Op::Release(o) | Op::Write(o, _) | Op::WriteIf(o, _, _) | Op::Delete(o) | Op::Attach(o) => {
            vec![Read::Obj(o)]
        }
        Op::Create(under) | Op::Reparent(under) => vec![Read::Obj(slot(e.author)), Read::Obj(under)],
        Op::NestX(under) => vec![Read::Obj(Obj::X), Read::Obj(under)],
        Op::WriteG(_) | Op::Branch => vec![],
        Op::AddAdmin(_) | Op::RemoveAdmin(_) => vec![Read::Admin(e.author)],
    };
    reads.sort();
    reads.dedup();
    reads
}

/// An entry's read set as recorded in the given worlds (r8, `R_O ∪ R_W`: `O` just before the entry, and `W`'s first
/// attempt): [`read_set`], plus the structure the rules walk there, the ancestors of the object an add-on or a move
/// goes under (its depth), and for `NestX` the descendants of `X` (their `Node` rows, for `TooDeep`).
pub fn read_set_in(e: &Entry, worlds: &[&World]) -> Vec<Read> {
    let mut reads = read_set(e);
    for w in worlds {
        match e.op {
            Op::Create(under) | Op::Reparent(under) => {
                reads.extend(ancestors(w, under).into_iter().map(Read::Obj));
            }
            Op::NestX(under) => {
                reads.extend(ancestors(w, under).into_iter().map(Read::Obj));
                reads.extend(descendants(w, Obj::X).into_iter().map(Read::Obj));
            }
            _ => {}
        }
    }
    reads.sort();
    reads.dedup();
    reads
}

/// An entry's chain: a restart (agreement.md 2) starts a new chain under the same author; the model numbers a restart
/// chain's seqs from 16.
pub fn chain_of(e: &Entry) -> u8 {
    e.seq >> 4
}

/// The witnessed set closed per author (r14; the coordinator's ruling): a returning entry counts as
/// witnessed only if every returning entry of its author before it in the agreed order, on any of its chains, does
/// too. Demote, never promote, never across authors.
pub fn closed_witnessed(e_r: &[Entry], witnessed: &[Id], tie: u8, m: Mutation) -> BTreeSet<Id> {
    let mut sorted = e_r.to_vec();
    sorted.sort_by_key(|e| e.key(tie));
    let mut broken: BTreeSet<(Member, u8)> = BTreeSet::new();
    let mut out = BTreeSet::new();
    for e in sorted {
        let w = witnessed.contains(&e.id());
        if m == Mutation::UnclosedWitness {
            if w {
                out.insert(e.id());
            }
            continue;
        }
        let k = (e.author, if m == Mutation::ClosurePerChain { chain_of(&e) } else { 0 });
        if w && !broken.contains(&k) {
            out.insert(e.id());
        } else {
            broken.insert(k);
        }
    }
    out
}

/// The object an entry creates: its author's slot, for a `Create` (the `Exists` collision's id).
pub fn creates(e: &Entry) -> Option<Obj> {
    matches!(e.op, Op::Create(_)).then(|| slot(e.author))
}

/// The re-apply after a put-back, under `O`'s verdict `o` (r14): where `O` refused the entry, it changes nothing.
pub fn apply_under(w: &mut World, author: Member, op: Op, moved: &mut [bool; 2], o: Outcome) -> Outcome {
    if matches!(o, Outcome::Refused(_)) { o } else { apply(w, author, op, moved) }
}

/// The put-back of `reads` from `src` (`O` just before the entry) into `w` (r8, 9.3). The records both copies have
/// go back first. Then each object only `w` has that the attempt reached through structure, as a descendant of an
/// object both copies have, is detached: its topmost `w`-only ancestor becomes a root, kept, and is returned (the
/// returner is told). A `w`-only object read directly is copied, so removed. `detach` off (`NoDetach`) leaves reached
/// objects as they are; `remove` (`RemoveReached`) copies them from `src` like the rest, so removes them. `direct` is
/// the entry's own [`read_set`]: an object it names is read directly, so copied, even under a both-copies parent (a
/// final add-on's slot the returner's merged-in Late entry filled is removed, not detached).
#[allow(clippy::too_many_arguments)]
pub fn put_back_into(
    w: &mut World,
    moved: &mut [bool; 2],
    src: (&World, &[bool; 2]),
    reads: &[Read],
    direct: &[Read],
    with_body: bool,
    detach: Detach,
    creates: Option<Obj>,
    w_only_kept: &BTreeSet<Obj>,
) -> (Vec<Obj>, Vec<DetachFact>, Vec<Obj>) {
    let (src, src_moved) = src;
    let w_was = *w;
    let w_only = |w: &World, x: Obj| w.obj(x).exists && !src.obj(x).exists;
    let read_obj = |x: Obj| reads.contains(&Read::Obj(x));
    let reached: Vec<Obj> = reads
        .iter()
        .filter_map(|r| if let Read::Obj(x) = r { Some(*x) } else { None })
        .filter(|x| !direct.contains(&Read::Obj(*x)))
        .filter(|x| w_only(w, *x) && ancestors(w, *x).iter().any(|a| !w_only(w, *a) && read_obj(*a)))
        .collect();
    // r14's kept objects: a `W`-only object the entry names (created by an unwitnessed returning entry), except in
    // the `Exists` collision. Its own records are never touched, its parent link included (r14 reading (i), the
    // coordinator's ruling); a `W`-only ancestor reached through structure is still detached, carrying
    // it.
    let kept: BTreeSet<Obj> = reads
        .iter()
        .filter_map(|r| if let Read::Obj(x) = r { Some(*x) } else { None })
        .filter(|x| {
            direct.contains(&Read::Obj(*x))
                && w_only(w, *x)
                && w_only_kept.contains(x)
                && creates != Some(*x)
                && !(detach == Detach::Remove && reached.contains(x))
        })
        .collect();
    // Ruling A's top: the topmost `W`-only ancestor, unless that top is a kept object itself (reading (i)): a kept
    // object lower on the climb is carried along, its records intact.
    let top: Vec<Obj> = reached
        .iter()
        .filter_map(|x| {
            let mut t = *x;
            for a in ancestors(w, *x) {
                if !w_only(w, a) {
                    break;
                }
                t = a;
            }
            (!kept.contains(&t)).then_some(t)
        })
        .collect();
    for r in reads {
        if detach != Detach::Remove && matches!(r, Read::Obj(x) if reached.contains(x)) {
            continue;
        }
        // Existence from `O` (r14, 77ff0a9e): a `W`-only object the entry read (created by an unwitnessed returning
        // entry: `O` never held it, `w_only_kept`) keeps all its records, B's work, its claim included, except in the
        // `Exists` collision (the entry creates that id), whose removal is copied. An object `O` removed (`S_b` had it,
        // or an entry in both copies created it) is copied as a removal.
        if let Read::Obj(x) = r
            && kept.contains(x)
        {
            continue;
        }
        copy_read(w, moved, src, src_moved, *r, with_body);
    }
    let copied = *w;
    let mut detached = Vec::new();
    // A copied removal (9.3's `Exists` rule generalized, not the detach rule: the `NoDetach` and `RemoveReached`
    // controls leave it on) (`O` lacks an object `W` has, as when the landing's settle step destroyed it in `O` only):
    // its children in `W` are orphaned, made roots and kept, as 9.3's `Exists` removal does.
    for o in OBJS {
        if w.obj(o).exists && w.obj(o).parent.is_some_and(|p| !w.obj(p).exists) {
            w.obj_mut(o).parent = None;
            detached.push(o);
        }
    }
    if matches!(detach, Detach::On | Detach::Moved) {
        for t in top {
            if !detached.contains(&t) {
                w.objs[OBJS.iter().position(|o| *o == t).expect("an object")].parent = None;
                detached.push(t);
            }
        }
        // A copied parent link can carry a `w`-only subtree past the depth limit without the attempt reading it (a
        // final add-on under X, after `O` nested X): the depth variant detaches the top of it.
        for t in detach_too_deep(w, &w_was, Some(src), detach == Detach::Moved, &kept) {
            if !detached.contains(&t) {
                detached.push(t);
            }
        }
    }
    detached.sort();
    let facts = detached
        .iter()
        .map(|t| (*t, copied.obj(*t).parent, src.obj(*t).exists.then_some(src.obj(*t).parent)))
        .collect();
    // Edge 3 (the coordinator's ruling): the objects the depth rule had to leave past the limit, because
    // only kept objects would qualify, are reported (pe-world's `PutBack::too_deep`).
    let deep = |w: &World, o: Obj| w.obj(o).exists && ancestors(w, o).len() > usize::from(w.limit);
    let too_deep = OBJS
        .into_iter()
        .filter(|o| deep(w, *o) && !deep(&w_was, *o))
        .filter(|o| std::iter::once(*o).chain(ancestors(w, *o)).any(|a| kept.contains(&a)))
        .collect();
    (detached, facts, too_deep)
}

/// How a put-back treats the `W`-only objects it reached through structure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detach {
    /// r8's rule: detached.
    On,
    /// The `NoDetach` control: left where they are.
    Off,
    /// The `RemoveReached` control: copied from `O`, so removed.
    Remove,
    /// The `DetachMoved` control: as `On`, but the depth variant detaches the moved object itself.
    Moved,
}

/// One put-back, as the returner is told of it: the final entry, its frame, what was copied, and a likely cause, the
/// latest unwitnessed returning entry before it whose footprint it shares (a hint, not a proof: a cause through
/// contact names no entry).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PutBack {
    pub entry: Id,
    pub frame: u8,
    pub reads: Vec<Read>,
    pub cause: Option<Id>,
    /// The returner's objects the put-back detached (r8): each now a root, kept.
    pub detached: Vec<Obj>,
    /// For each detached object, the facts P-M13 judges it by: its parent in `W` just after the copies, and its
    /// parent in `O` (`None` if `O` lacks it).
    pub detach_facts: Vec<DetachFact>,
    /// The objects `W` held just before and lacks after the copies: only the `Exists` collision's (P-M15).
    pub removed: Vec<Obj>,
    /// The entry is a witnessed returning one (r14: its put-back gets its own report line).
    pub by_witnessed: bool,
    /// The objects the put-back left past the depth limit because only kept objects would qualify (edge 3).
    pub too_deep: Vec<Obj>,
}

/// A detached object, its parent in `W` just after the copies, and its parent in `O` (`None`: `O` lacks it).
pub type DetachFact = (Obj, Option<Obj>, Option<Option<Obj>>);

/// The merge's result, with what the properties read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Merged {
    /// `S_1`, `W` at `F_M`.
    pub s1: World,
    /// The returning entries applied in `W`: every one of `E_r`, but for a control's drops.
    pub adm: BTreeSet<Id>,
    pub returning: BTreeMap<Id, Returning>,
    pub put_backs: Vec<PutBack>,
    /// Main's final entries' outcomes in `W` (below `A`).
    pub finals_w: BTreeMap<Id, Outcome>,
    /// Main's final entries whose outcome in `O` differs from main's own line: the witnessed overrides.
    pub overridden: BTreeSet<Id>,
    /// The merged line's state at each frame `0..=A`: main's below `A`, then `S_A`.
    pub line: Vec<World>,
    /// How many times each id took effect in `W`.
    pub applied: BTreeMap<Id, u8>,
    /// The earlier merge's landing, as the returner is told of it.
    pub landing: Option<LandingReport>,
    /// The two-merge case refused: the branch record's key-1 row differs among main's pre-`A1` state, `S_A1`, `O`
    /// and `W` (the coordinator's rule 2).
    pub refused_branch: bool,
    /// The landing's check failed: `O`'s branch record differs from `S_A1`'s after the used-up rows went.
    pub engine_error: bool,
}

/// A landing's put-back into `W` (the two-merge case): what was copied from `S_A1`, which of those the returner had
/// changed too (it is told: merge 1's version stands), and `W` just before and after.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LandingReport {
    pub frame: u8,
    pub reads: Vec<Read>,
    pub clobbered: Vec<Read>,
    pub w_before: World,
    pub w_after: World,
    /// What the landing then did to the objects `W` held under a now-gone parent, and to the depth limit.
    pub settled: Settled,
}

/// What a landing did to `W`'s objects besides the put-back (the coordinator's rulings; r8 9.2): the returner is
/// told each.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Settled {
    /// Kept (the delete came first, or no proof it came second), the top of a kept part: now a root.
    pub orphaned: Vec<Obj>,
    /// Joined before the delete: gone.
    pub destroyed: Vec<Obj>,
    /// Bodies out of a destroyed part, and objects detached for the depth limit: now roots.
    pub detached: Vec<Obj>,
    /// Objects merge 1 deleted that carried a component the returner attached: it went with them (a notice).
    pub comps_dropped: Vec<Obj>,
    /// The mirror case: objects the returner deleted (unwitnessed, the delete first) that merge 1 nested an object
    /// under, put back as `S_A1` has them; the returner is told its delete was undone.
    pub restored: Vec<Obj>,
}

/// The tombstone `S_A1` holds for `o`, from the landing's edits: `Some(Some(frame))`, `Some(None)` for an expired
/// one, `None` if merge 1's landing did not delete it.
pub fn tombstone(l: &Landing, pre: &World, o: Obj) -> Option<Option<u8>> {
    l.edits.iter().find_map(|e| match *e {
        Edit::Gone(x, s) if x == o => Some(s),
        Edit::GoneTree(x, s) if x == o || descendants(pre, x).contains(&o) => Some(s),
        _ => None,
    })
}

/// The nest frame the landing carries for `X` (`Some(None)`: not found), `None` if the landing doesn't nest it.
pub fn nest_frame(l: &Landing) -> Option<Option<u8>> {
    l.edits.iter().find_map(|e| match *e {
        Edit::Nest(_, n) => Some(n),
        _ => None,
    })
}

/// Records at frame `f` every object `after` lacks that `before` held: the frames this copy's own deletes left their
/// tombstones at (the mirror case reads the returner's).
pub fn note_gone(before: &World, after: &World, f: u8, gone: &mut BTreeMap<Obj, u8>) {
    for o in OBJS {
        if before.obj(o).exists && !after.obj(o).exists {
            gone.insert(o, f);
        }
    }
}

/// The landing's put-back of `r` from `S_A1`: as [`copy_read`], except that an object keeps `S_A1`'s parent even where
/// this copy has deleted it, so the settle step decides it (the mirror case), not the copy's rooting.
pub fn land_read(w: &mut World, s_a1: &World, r: Read) {
    copy_read(w, &mut [false; 2], s_a1, &[false; 2], r, true);
    if let Read::Obj(x) = r
        && s_a1.obj(x).exists
    {
        w.obj_mut(x).parent = s_a1.obj(x).parent;
    }
}

/// Records at frame `f` every object `after` holds that it created or reparented since `before`: the frames the
/// landing's joined-frame rule reads (`Carry::joined` in pe-diverge).
pub fn note_moves(before: &World, after: &World, f: u8, joined: &mut BTreeMap<Obj, u8>) {
    for o in OBJS {
        let (b, a) = (before.obj(o), after.obj(o));
        if a.exists && (!b.exists || b.parent != a.parent) {
            joined.insert(o, f);
        }
    }
}

/// The nearest gone ancestor of an existing `o` in `w`, and the chain from `o` up to just below it.
fn hanging(w: &World, o: Obj) -> Option<(Obj, Vec<Obj>)> {
    let mut chain = vec![o];
    let mut at = o;
    while let Some(p) = w.obj(at).parent {
        if !w.obj(p).exists {
            return Some((p, chain));
        }
        if chain.contains(&p) {
            return None;
        }
        chain.push(p);
        at = p;
    }
    None
}

/// Whether the rule destroys `o`, hanging in `w` below the gone `g` through `chain`: only with a tombstone frame and a
/// joined frame (the latest along the chain), the join before the delete. A body never is (it is detached).
pub fn joined_before_delete(
    l: &Landing,
    pre: &World,
    g: Obj,
    chain: &[Obj],
    joined: &BTreeMap<Obj, u8>,
    own_only: bool,
    stones: &BTreeMap<Obj, u8>,
) -> bool {
    let frames: Vec<u8> = if own_only {
        joined.get(&chain[0]).copied().into_iter().collect()
    } else {
        chain.iter().filter_map(|x| joined.get(x).copied()).collect()
    };
    match (tombstone(l, pre, g).flatten().or_else(|| stones.get(&g).copied()), frames.into_iter().max()) {
        (Some(s), Some(j)) => j < s,
        _ => false,
    }
}

/// Steps 2 and 3 of the landing, after the put-back (`w`): each object `w` holds under a now-gone parent is settled
/// by its joined frame against that ancestor's tombstone (destroyed, or kept with each kept part's top made a root;
/// bodies are detached, never destroyed), then each object past the depth limit has its topmost object under one the
/// landing moved detached. `w_before` is `W` just before the landing, `pre` main's state just before it.
#[allow(clippy::too_many_arguments)]
pub fn settle(
    w: &mut World,
    w_before: &World,
    l: &Landing,
    pre: &World,
    joined: &BTreeMap<Obj, u8>,
    gone: &BTreeMap<Obj, u8>,
    witnessed: &dyn Fn(Obj) -> bool,
    m: Mutation,
) -> Settled {
    let mut out = Settled::default();
    let s_a1 = land(pre, l);
    // r15: the delete frames are the passes' records; `TombstoneOnly` reads tombstones, which have expired.
    let no_stones = m == Mutation::TombstoneOnly && l.expired;
    let stale;
    let (l, gone) = if no_stones {
        let edits = l
            .edits
            .iter()
            .map(|e| match *e {
                Edit::Gone(o, _) => Edit::Gone(o, None),
                Edit::GoneTree(o, _) => Edit::GoneTree(o, None),
                e => e,
            })
            .collect();
        stale = (Landing { frame: l.frame, edits, expired: true }, BTreeMap::new());
        (&stale.0, &stale.1)
    } else {
        (l, gone)
    };
    // The mirror case (the coordinator's ruling): merge 1 nested `X` under an object this copy deleted (the returner's
    // delete; `S_A1` has it). Its order rule, by the returner's tombstone frame against the nest frame: the delete
    // second destroys `X` (the general step below, with `X`'s frame the nest frame); the delete first roots it if
    // witnessed (the delete record's witnessed-ness, r15: `O` has the delete too), and if unwitnessed puts the object
    // back as `S_A1` has it; no nest frame or delete frame roots it.
    let mut joined = joined.clone();
    let mut stones: BTreeMap<Obj, u8> = BTreeMap::new();
    if m != Mutation::NoMirror
        && let Some(n) = nest_frame(l)
        && let Some((g, _)) = hanging(w, Obj::X)
        && s_a1.obj(g).exists
    {
        match (n, gone.get(&g).copied()) {
            (Some(n), Some(s)) if s <= n && !witnessed(g) => {
                land_read(w, &s_a1, Read::Obj(g));
                out.restored.push(g);
            }
            (Some(n), Some(s)) => {
                joined.insert(Obj::X, n);
                stones.insert(g, s);
            }
            _ => {
                joined.remove(&Obj::X);
            }
        }
    }
    let joined = &joined;
    for o in OBJS {
        if !s_a1.obj(o).exists && w_before.obj(o).comp && !pre.obj(o).comp && diff(pre, &s_a1).contains(&Read::Obj(o)) {
            out.comps_dropped.push(o);
        }
    }
    let mut destroy: BTreeSet<Obj> = BTreeSet::new();
    let mut bodies: Vec<Obj> = Vec::new();
    for o in OBJS.into_iter().filter(|o| w.obj(*o).exists) {
        if let Some((g, chain)) = hanging(w, o) {
            let gone = m != Mutation::SettleAlwaysOrphan
                && joined_before_delete(l, pre, g, &chain, joined, m == Mutation::SettleOwnFrame, &stones);
            if gone && o.placed_by_logic() {
                bodies.push(o);
            } else if gone {
                destroy.insert(o);
            }
        }
    }
    let snapshot = *w;
    for o in OBJS.into_iter().filter(|o| snapshot.obj(*o).exists && !destroy.contains(o)) {
        let Some(p) = snapshot.obj(o).parent else { continue };
        if !snapshot.obj(p).exists || destroy.contains(&p) || bodies.contains(&o) {
            w.obj_mut(o).parent = None;
            if bodies.contains(&o) { out.detached.push(o) } else { out.orphaned.push(o) }
        }
    }
    for &o in &destroy {
        *w.obj_mut(o) = crate::world::ObjState::GONE;
    }
    out.destroyed = destroy.into_iter().collect();
    // The depth limit: the topmost object below one the landing moved.
    if m == Mutation::SettleBumpsKept {
        for &o in &out.orphaned {
            w.obj_mut(o).version = w.obj(o).version.wrapping_add(1);
        }
    }
    // Nothing below qualifying (unreachable here: only X moves, and its children are slots), the detach goes upward
    // against S_A1, as a put-back's does against O (merge.rs's "as a put-back does"; pe-world's landing).
    out.detached.extend(detach_too_deep(w, w_before, Some(&s_a1), m == Mutation::DetachMoved, &BTreeSet::new()));
    out
}

/// The depth limit after a copy moved objects (a landing, or a put-back that copied a parent link from `O`): for each
/// object past the limit, the topmost object below one whose parent changed since `before` becomes a root, kept, and
/// is returned (r8 9.3's depth variant, "as a put-back does").
/// The spec takes the topmost object below the changed link whose parent in `W` isn't its parent in `O`. Here that is
/// always the object directly below it: only `X` and `P` have children and `X`'s are slots, so a slot past the limit
/// is one `O` doesn't share. When the changed link is the object's own (a put-back brought it in past the limit, so
/// nothing lies below it), a put-back (`src`, `O` just before the entry) detaches its nearest ancestor whose parent in
/// `W` isn't its parent in `O` instead (r12, the coordinator's ruling); one always exists, or the object
/// would sit at `O`'s depth.
/// A kept object (`keep`, r14 reading (i)) is never the one detached: going down, the highest unkept object below it on
/// the chain is; going up, the climb passes over it. With none, an object stays past the limit (P-M11 flags it, so the
/// run shows whether that is reachable).
pub fn detach_too_deep(
    w: &mut World,
    before: &World,
    src: Option<&World>,
    moved_instead: bool,
    keep: &BTreeSet<Obj>,
) -> Vec<Obj> {
    let mut out = Vec::new();
    let mut stuck: BTreeSet<Obj> = BTreeSet::new();
    for _ in 0..OBJS.len() {
        let Some(o) = OBJS
            .into_iter()
            .find(|o| w.obj(*o).exists && !stuck.contains(o) && ancestors(w, *o).len() > usize::from(w.limit))
        else {
            break;
        };
        let mut chain = vec![o];
        chain.extend(ancestors(w, o));
        let moved = |q: Obj| before.obj(q).parent != w.obj(q).parent;
        let upward = |w: &World| {
            src.and_then(|s| {
                // A kept ancestor is passed over (reading (i)): the climb goes on above it, carrying it along.
                chain[1..]
                    .iter()
                    .copied()
                    .find(|a| !keep.contains(a) && (!s.obj(*a).exists || s.obj(*a).parent != w.obj(*a).parent))
            })
        };
        let top = match chain.windows(2).find(|p| moved(p[1])) {
            Some(p) => {
                if moved_instead {
                    p[1]
                } else {
                    p[0]
                }
            }
            None => upward(w).unwrap_or(o),
        };
        // A kept top gives way to the highest unkept object below it on the chain (towards `o`); with none, it stays.
        let top = if keep.contains(&top) {
            // The highest unkept object below it (@world-model: a kept child gives way too).
            let below = chain.iter().position(|c| *c == top).map_or(&[][..], |i| &chain[..i]);
            match below.iter().rev().find(|c| !keep.contains(c)) {
                Some(c) => *c,
                None => {
                    stuck.insert(o);
                    continue;
                }
            }
        } else {
            top
        };
        w.obj_mut(top).parent = None;
        out.push(top);
    }
    out
}

/// Main's own line to `A` with the landing, if any: the replay to the landing's frame, `S_A1`, the replay on.
/// Returns the run and `(main's state just before the landing, S_A1)`.
pub fn main_line(input: &Input, finals: &[Entry], arrival: bool) -> (Replay, Option<(World, World)>) {
    let base = World::base_at(input.limit);
    let Some(l) = &input.landing else {
        return (replay(base, FB, A, finals, input.contact, input.tie, arrival), None);
    };
    let first = replay(base, FB, l.frame, finals, input.contact, input.tie, arrival);
    let s_a1 = land(&first.end, l);
    let second = replay(s_a1, l.frame, A, finals, input.contact, input.tie, arrival);
    let mut states = first.states[..usize::from(l.frame)].to_vec();
    states.extend(second.states);
    let mut outcomes = first.outcomes;
    outcomes.extend(second.outcomes);
    (Replay { end: second.end, states, outcomes }, Some((first.end, s_a1)))
}

/// A replay's result: the state at its end, each frame's state from its start, and each entry's outcome.
pub struct Replay {
    pub end: World,
    pub states: Vec<World>,
    pub outcomes: BTreeMap<Id, Outcome>,
}

/// A plain replay of `entries` from frame `from` to `to`, in the agreed order, or in the given order when
/// `by_arrival`.
pub fn replay(
    start: World,
    from: u8,
    to: u8,
    entries: &[Entry],
    contact: Option<u8>,
    tie: u8,
    by_arrival: bool,
) -> Replay {
    let mut list: Vec<(usize, Entry)> = entries.iter().copied().enumerate().collect();
    if by_arrival {
        list.sort_by_key(|(i, e)| (e.stamp, *i));
    } else {
        list.sort_by_key(|(i, e)| (e.key(tie), *i));
    }
    let mut w = start;
    let mut states = vec![w];
    let mut outcomes = BTreeMap::new();
    for f in from..to {
        let mut moved = [false; 2];
        for (_, e) in list.iter().filter(|(_, e)| e.stamp == f) {
            outcomes.insert(e.id(), apply(&mut w, e.author, e.op, &mut moved));
        }
        step(&mut w, contact == Some(f), moved);
        states.push(w);
    }
    Replay { end: w, states, outcomes }
}

/// The cells an op touches, for the footprint-based checks (P-M6's fast-forward, `RefuseAllEarlier`'s conflicts,
/// a put-back's cause hint): an object's metadata, the physics domain (both bodies and `g`), and the admin list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Cell {
    Meta(Obj),
    Domain,
    Admins,
}

pub fn footprint(e: &Entry) -> Vec<Cell> {
    let body = |o: Obj| matches!(o, Obj::P | Obj::X);
    match e.op {
        // A grab of a body reads its height (the reach rule).
        Op::Grab(o) if body(o) => vec![Cell::Meta(o), Cell::Domain],
        Op::Grab(o) | Op::Release(o) | Op::Attach(o) => vec![Cell::Meta(o)],
        Op::Write(o, _) | Op::WriteIf(o, _, _) => {
            let mut v = vec![Cell::Meta(o)];
            if body(o) {
                v.push(Cell::Domain);
            }
            v
        }
        Op::Delete(o) => {
            // Its subtree: either created object may be its child.
            let mut v = vec![Cell::Meta(o), Cell::Meta(Obj::C), Cell::Meta(Obj::D)];
            if body(o) {
                v.push(Cell::Domain);
            }
            v
        }
        Op::Create(under) | Op::Reparent(under) => vec![Cell::Meta(slot(e.author)), Cell::Meta(under)],
        Op::NestX(under) => vec![Cell::Meta(Obj::C), Cell::Meta(Obj::X), Cell::Meta(Obj::D), Cell::Meta(under)],
        Op::WriteG(_) => vec![Cell::Domain],
        Op::Branch => vec![],
        Op::AddAdmin(_) | Op::RemoveAdmin(_) => vec![Cell::Admins],
    }
}

pub fn overlaps(a: &Entry, b: &Entry) -> bool {
    let fb = footprint(b);
    footprint(a).iter().any(|c| fb.contains(c))
}

/// Which world an entry of the lockstep applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    /// Main's final entry: `O`, then `W`, protected.
    Final,
    /// A witnessed returning entry: both, unprotected.
    Witnessed,
    /// An unwitnessed returning entry: `W` alone.
    Unwitnessed,
}

/// The merge function, `merge(S_b, E_o, E_t, W) -> Merged`, under `m`.
pub fn merge(input: &Input, m: Mutation) -> Merged {
    let arrival = m == Mutation::MergeByArrival;
    // One comparison of outcomes for the put-back and the overrides (the ruling's condition 1): strict, or loose.
    let same = |x: Outcome, y: Outcome| -> bool {
        if m == Mutation::LooseOutcomes { std::mem::discriminant(&x) == std::mem::discriminant(&y) } else { x == y }
    };
    let tie = input.tie;
    let base = World::base_at(input.limit);
    let main_applied: BTreeSet<Id> =
        input.e_o.iter().filter(|(_, v)| *v == Verdict::Valid).map(|(e, _)| e.id()).collect();
    let voided: BTreeSet<Id> = input.e_o.iter().filter(|(_, v)| *v == Verdict::Late).map(|(e, _)| e.id()).collect();
    let mut returning: BTreeMap<Id, Returning> = BTreeMap::new();
    // E_r = E_t \ E_o, by id.
    let mut e_r: Vec<Entry> = Vec::new();
    for e in &input.e_t {
        if m != Mutation::NoDedupe && main_applied.contains(&e.id()) {
            continue;
        }
        if let Some(l) = linked(input, e.id())
            && m != Mutation::NoReissueLink
            && main_applied.contains(&l)
        {
            returning.insert(e.id(), Returning::Reissued(l));
            continue;
        }
        if m == Mutation::VoidSplitEntries && voided.contains(&e.id()) {
            continue;
        }
        if e.stamp >= F_M {
            returning.insert(e.id(), Returning::AfterMergePoint);
            continue;
        }
        if !e_r.iter().any(|x| x.id() == e.id()) || m == Mutation::NoDedupe {
            e_r.push(*e);
        }
    }
    let closed = closed_witnessed(&e_r, &input.witnessed, tie, m);
    let witnessed = |e: &Entry| m == Mutation::NoWitnessCheck || closed.contains(&e.id());
    let finals: Vec<Entry> = input
        .e_o
        .iter()
        .filter(|(_, v)| *v == Verdict::Valid)
        .map(|(e, _)| *e)
        .chain(input.e_o2.iter().copied())
        .collect();
    let mut candidates: Vec<Entry> = e_r.clone();
    // The old rule's general form, as a control: refuse a returning entry stamped before a final entry it conflicts
    // with.
    if m == Mutation::RefuseAllEarlier {
        candidates.retain(|e| {
            let lost = finals.iter().any(|f| e.key(tie) < f.key(tie) && overlaps(e, f));
            if lost {
                returning.insert(e.id(), Returning::Dropped);
            }
            !lost
        });
    }
    // The drop-a-side control: returning work that conflicts with nothing is dropped.
    if m == Mutation::MergeDropsSide {
        candidates.retain(|e| {
            let alone = !finals.iter().any(|f| overlaps(e, f));
            if alone {
                returning.insert(e.id(), Returning::Dropped);
            }
            !alone
        });
    }

    // The lockstep's entries, in the agreed order (or by arrival, under the control).
    let mut list: Vec<(usize, Entry, Role)> = finals
        .iter()
        .map(|e| (*e, Role::Final))
        .collect::<Vec<_>>()
        .into_iter()
        .chain(candidates.iter().map(|e| {
            let w = witnessed(e) && m != Mutation::WitnessedInWOnly;
            (*e, if w { Role::Witnessed } else { Role::Unwitnessed })
        }))
        .enumerate()
        .map(|(i, (e, r))| (i, e, r))
        .collect();
    if arrival {
        list.sort_by_key(|(i, e, _)| (e.stamp, *i));
    } else {
        list.sort_by_key(|(i, e, _)| (e.key(tie), *i));
    }
    // The union-of-admins control's other side: theirs alone.
    let theirs_admins = replay(base, FB, F_M, &input.e_t, input.contact, tie, arrival).end.admins;

    // Main's own line, for the overrides, for every frame below A, and for S_A1.
    let (main_run, landed) = main_line(input, &finals, arrival);
    let mut landing: Option<LandingReport> = None;
    let (mut refused_branch, mut engine_error) = (false, false);

    let (mut o, mut w) = (base, base);
    // Every object `O` has held in the pass: those `W` holds and `O` never did are `W`-only (r14), created by an
    // unwitnessed returning entry.
    let mut o_ever: BTreeSet<Obj> = BTreeSet::new();
    let (mut joined_o, mut joined_w): (BTreeMap<Obj, u8>, BTreeMap<Obj, u8>) = (BTreeMap::new(), BTreeMap::new());
    let (mut gone_o, mut gone_w): (BTreeMap<Obj, u8>, BTreeMap<Obj, u8>) = (BTreeMap::new(), BTreeMap::new());
    // r15's delete records' witnessed-ness for `W`'s: a delete by an entry `O` applies too (final or witnessed).
    let mut gone_w_witnessed: BTreeSet<Obj> = BTreeSet::new();
    let mut w_states = vec![w];
    let mut finals_w: BTreeMap<Id, Outcome> = BTreeMap::new();
    let mut finals_o: BTreeMap<Id, Outcome> = BTreeMap::new();
    let mut outcomes_r: BTreeMap<Id, Outcome> = BTreeMap::new();
    let mut applied: BTreeMap<Id, u8> = BTreeMap::new();
    let mut put_backs: Vec<PutBack> = Vec::new();
    let mut applied_r: Vec<Entry> = Vec::new();
    for f in FB..A {
        o_ever.extend(OBJS.into_iter().filter(|x| o.obj(*x).exists));
        if f == F_M && m == Mutation::UnionAdminsAlways {
            w.admins = o.admins | theirs_admins;
            *w_states.last_mut().expect("the state at F_M") = w;
        }
        // An earlier merge's landing: one final entry ahead of the frame's entries.
        if let (Some(l), Some((main_pre, s_a1))) = (&input.landing, &landed)
            && l.frame == f
        {
            // The branch record (rule 1-3): equal key-1 rows everywhere, so the sealed rows merge 1 used up go from
            // both copies and O's record must then equal S_A1's; otherwise merge 2 is refused.
            if [main_pre.branch, o.branch, w.branch].iter().all(|b| *b == s_a1.branch) {
                if m != Mutation::KeepUsedUp {
                    let used_up = main_pre.sealed & !s_a1.sealed;
                    o.sealed &= !used_up;
                    w.sealed &= !used_up;
                }
                engine_error = o.sealed != s_a1.sealed;
            } else {
                refused_branch = true;
            }
            let against = if m == Mutation::LandingVsO { o } else { *main_pre };
            let reads = diff(&against, s_a1);
            let clobbered: Vec<Read> = reads.iter().filter(|r| !same_at(&w, main_pre, **r)).copied().collect();
            let w_before = w;
            match m {
                Mutation::NoLandingPutBack => {}
                Mutation::LandingWhole => w = *s_a1,
                _ => {
                    for r in &reads {
                        if m == Mutation::LandingB2Wins && clobbered.contains(r) {
                            continue;
                        }
                        land_read(&mut w, s_a1, *r);
                    }
                }
            }
            let o_before = o;
            for r in &reads {
                land_read(&mut o, s_a1, *r);
            }
            let mut settled = Settled::default();
            if m != Mutation::LandingNoSettle && !matches!(m, Mutation::NoLandingPutBack | Mutation::LandingWhole) {
                // A delete is witnessed when `O` has it too: its deleting entry in `W` was witnessed or final, or `O`'s pass
                // deleted the object by another entry (`W` deleted it first, by an unwitnessed one; the landing run's
                // counterexample on d4899bc42). `O`'s own record is the fact, as r15 N1 means it.
                let witnessed_del = |g: Obj| gone_w_witnessed.contains(&g) || gone_o.contains_key(&g);
                settled = settle(&mut w, &w_before, l, main_pre, &joined_w, &gone_w, &|g| witnessed_del(g), m);
                // Every delete in `O` is one `O` applied.
                settle(&mut o, &o_before, l, main_pre, &joined_o, &gone_o, &|_| true, m);
            }
            *w_states.last_mut().expect("the state at the landing") = w;
            landing = Some(LandingReport { frame: f, reads, clobbered, w_before, w_after: w, settled });
        }
        let (mut mo, mut mw) = ([false; 2], [false; 2]);
        for (_, e, role) in list.iter().filter(|(_, e, _)| e.stamp == f) {
            o_ever.extend(OBJS.into_iter().filter(|x| o.obj(*x).exists));
            let w_only_kept: BTreeSet<Obj> = if m == Mutation::RemoveWOnly {
                BTreeSet::new()
            } else {
                OBJS.into_iter().filter(|x| !o_ever.contains(x)).collect()
            };
            if m == Mutation::NoBranchReplay && e.op == Op::Branch {
                continue;
            }
            let (o_was, w_was) = (o, w);
            // `W` just after a put-back, before its re-apply: an object the put-back brought back and the re-apply then
            // deleted is a delete of this entry's (the pinned delete, after an earlier unwitnessed one in `W`; the
            // landing run's counterexample on 43d645ce9).
            let mut w_mid: Option<World> = None;
            let mut note = |o: &World, w: &World, mid: Option<&World>| {
                note_moves(&o_was, o, f, &mut joined_o);
                note_moves(&w_was, w, f, &mut joined_w);
                note_gone(&o_was, o, f, &mut gone_o);
                let had = |x: Obj| w_was.obj(x).exists || mid.is_some_and(|m| m.obj(x).exists);
                for x in OBJS.into_iter().filter(|x| had(*x) && !w.obj(*x).exists) {
                    if *role == Role::Unwitnessed {
                        gone_w_witnessed.remove(&x);
                    } else {
                        gone_w_witnessed.insert(x);
                    }
                    gone_w.insert(x, f);
                }
            };
            match role {
                Role::Unwitnessed => {
                    outcomes_r.insert(e.id(), apply(&mut w, e.author, e.op, &mut mw));
                    applied_r.push(*e);
                }
                // A witnessed returning entry is pinned to O's outcome like a final one (9.3, the coordinator's
                // ruling): the trial, and the put-back where W's attempt differs.
                Role::Final | Role::Witnessed => {
                    let (o_before, mo_before) = (o, mo);
                    let oo = apply(&mut o, e.author, e.op, &mut mo);
                    finals_o.insert(e.id(), oo);
                    let (mut w2, mut mw2) = (w, mw);
                    let ow = apply(&mut w2, e.author, e.op, &mut mw2);
                    let protected = !(m == Mutation::Stage2Unprotected && e.stamp >= F_M);
                    if same(oo, ow) || m == Mutation::NoPutBack || !protected {
                        (w, mw) = (w2, mw2);
                        finals_w.insert(e.id(), ow);
                    } else {
                        let mut reads = read_set_in(e, &[&o_before, &w]);
                        if m == Mutation::ReadSetMissesOne && reads.len() > 1 {
                            reads.remove(0);
                        }
                        let mut detached = Vec::new();
                        let mut detach_facts = Vec::new();
                        let mut too_deep = Vec::new();
                        if m == Mutation::PutBackWorld {
                            (w, mw) = (o_before, mo_before);
                        } else {
                            let how = match m {
                                Mutation::NoDetach => Detach::Off,
                                Mutation::RemoveReached => Detach::Remove,
                                Mutation::DetachMoved => Detach::Moved,
                                _ => Detach::On,
                            };
                            (detached, detach_facts, too_deep) = put_back_into(
                                &mut w,
                                &mut mw,
                                (&o_before, &mo_before),
                                &reads,
                                &read_set(e),
                                m != Mutation::NarrowReadSet,
                                how,
                                creates(e),
                                &w_only_kept,
                            );
                        }
                        let removed: Vec<Obj> =
                            OBJS.into_iter().filter(|x| w_was.obj(*x).exists && !w.obj(*x).exists).collect();
                        w_mid = Some(w);
                        if m == Mutation::NoReapply {
                            finals_w.insert(e.id(), ow);
                        } else {
                            finals_w.insert(e.id(), apply_under(&mut w, e.author, e.op, &mut mw, oo));
                        }
                        let cause = applied_r.iter().rev().find(|r| overlaps(r, e)).map(Entry::id);
                        let by_witnessed = *role == Role::Witnessed;
                        put_backs.push(PutBack {
                            entry: e.id(),
                            frame: f,
                            reads,
                            cause,
                            detached,
                            detach_facts,
                            removed,
                            by_witnessed,
                            too_deep: if m == Mutation::DropTooDeep { vec![] } else { too_deep },
                        });
                    }
                    if m == Mutation::NoReapply && !same(oo, ow) && protected {
                        note(&o, &w, w_mid.as_ref());
                        continue;
                    }
                }
            }
            if *role == Role::Witnessed {
                finals_o.remove(&e.id());
                if let Some(x) = finals_w.remove(&e.id()) {
                    outcomes_r.insert(e.id(), x);
                }
            }
            note(&o, &w, w_mid.as_ref());
            *applied.entry(e.id()).or_default() += 1;
        }
        step(&mut o, input.contact == Some(f), mo);
        step(&mut w, input.contact == Some(f), mw);
        w_states.push(w);
    }
    for e in &candidates {
        let o = outcomes_r.get(&e.id()).copied().unwrap_or(Outcome::Applied);
        returning.insert(
            e.id(),
            match o {
                Outcome::Refused(r) => Returning::Refused(r),
                o => Returning::MergedIn(o),
            },
        );
    }
    let overridden =
        finals_o.iter().filter(|(id, oo)| main_run.outcomes.get(id) != Some(oo)).map(|(id, _)| *id).collect();
    let mut line: Vec<World> = main_run.states.clone();
    if m == Mutation::ApplyAtStamp {
        line = w_states.clone();
    }
    let last = line.len() - 1;
    line[last] = w;
    Merged {
        s1: w_states[usize::from(F_M)],
        adm: candidates.iter().map(Entry::id).collect(),
        returning,
        put_backs,
        finals_w,
        overridden,
        line,
        applied,
        landing,
        refused_branch,
        engine_error,
    }
}
