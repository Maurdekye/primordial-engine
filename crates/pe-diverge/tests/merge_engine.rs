//! Merge engine v1 (pe-diverge merge.rs) against model v2's merge (models/merge, plan 4.1 rule 2): the engine's two
//! halves step a toy [`Line`] built from the model's own world, its rules, read sets and put-back, and must give the
//! model's merge result exactly: every returning entry's outcome, the put-backs and what they detached, the landing's
//! report, `W` at `F_M` and at `A`, and the two refusals. The inputs are random draws from each of the model's
//! profiles, shaped as its enumerator shapes them. The model's files are included by path, so its unit tests run
//! here too.

#[allow(dead_code, unused_imports, clippy::all, clippy::pedantic)]
#[path = "../../../models/merge/src/world.rs"]
mod world;

#[allow(dead_code, unused_imports, clippy::all, clippy::pedantic)]
#[path = "../../../models/merge/src/merge.rs"]
mod merge;

#[allow(dead_code, unused_imports, clippy::all, clippy::pedantic)]
#[path = "../../../models/merge/src/props.rs"]
mod props;

#[allow(dead_code, unused_imports, clippy::all, clippy::pedantic)]
#[path = "../../../models/merge/src/enumerate.rs"]
mod enumerate;

use std::collections::{BTreeMap, BTreeSet};

use enumerate::{BRANCH_EDITS, EDITS, Profile};
use merge as m;
use merge::{A, Detach, F_M, FB, Landing, Read};
use pe_diverge::merge::{
    Carry, DeleteRecord, Diff, Input, Item, LandingOutcome, Line, MergeError, MergeReport, NO_ENTRY, OHalf, OrderKey,
    PriorMerge, PutBackSummary, Returning, Sealed, Stop, Verdict, WHalf, ready_digest,
};
use pe_seams::{EntryRef, Frame, Hash, MemberKey, Note, ObjectId, Outcome, Reason};
use world::{Edit, MAIN, OBJS, Obj, Op, RETURNER, World};

fn eref(id: m::Id) -> EntryRef {
    let mut b = [0u8; 32];
    b[0] = id.0 + 1;
    b[1] = id.1;
    EntryRef(Hash(b))
}

fn oid(o: Obj) -> ObjectId {
    ObjectId::from_u128(o as u128 + 1)
}

fn obj(id: ObjectId) -> Obj {
    OBJS[(id.to_u128() - 1) as usize]
}

fn objs(v: &[Obj]) -> Vec<ObjectId> {
    v.iter().copied().map(oid).collect()
}

fn read_objs(reads: &[Read]) -> Vec<ObjectId> {
    reads.iter().filter_map(|r| if let Read::Obj(o) = r { Some(oid(*o)) } else { None }).collect()
}

/// The model's outcome as a seams outcome, one to one.
fn out(o: world::Outcome) -> Outcome {
    let applied = |op: u32| Outcome::Applied {
        created: vec![],
        overwrote: vec![],
        notes: if op == 0 { vec![] } else { vec![Note::NoEffect { op }] },
        inverse: None,
    };
    match o {
        world::Outcome::Applied => applied(0),
        world::Outcome::Granted => applied(1),
        world::Outcome::Orphaned => applied(2),
        world::Outcome::AlreadyDeleted => applied(3),
        world::Outcome::Refused(r) => Outcome::Refused { op: None, reason: reason(r) },
    }
}

fn reason(r: world::Reason) -> Reason {
    Reason::TooLarge { limit: r as u32 }
}

/// [`out`] for an entry: a create that took effect names the slot it created, as pe-world's outcome does.
fn out_for(e: &m::Entry, o: world::Outcome) -> Outcome {
    let mut x = out(o);
    if let (Op::Create(_), Outcome::Applied { created, .. }) = (e.op, &mut x) {
        created.push(oid(world::slot(e.author)));
    }
    x
}

/// [`out`]'s inverse, for the re-apply under `O`'s verdict.
fn back(o: &Outcome) -> world::Outcome {
    use world::Reason as R;
    match o {
        Outcome::Refused { reason: Reason::TooLarge { limit }, .. } => world::Outcome::Refused(
            [R::Gone, R::Held, R::NotHolder, R::Precondition, R::Exists, R::NotAdmin, R::TooDeep, R::Moving]
                .into_iter()
                .find(|r| *r as u32 == *limit)
                .expect("a toy reason"),
        ),
        Outcome::Applied { notes, .. } => match notes.first() {
            None => world::Outcome::Applied,
            Some(Note::NoEffect { op: 1 }) => world::Outcome::Granted,
            Some(Note::NoEffect { op: 2 }) => world::Outcome::Orphaned,
            Some(Note::NoEffect { op: 3 }) => world::Outcome::AlreadyDeleted,
            n => panic!("not a toy outcome: {n:?}"),
        },
        o => panic!("not a toy outcome: {o:?}"),
    }
}

fn order_key(e: &m::Entry, tie: u8) -> OrderKey {
    let (stamp, rank, author, seq) = e.key(tie);
    OrderKey {
        stamp: Frame(u64::from(stamp)),
        rank: Hash([rank; 32]),
        author: MemberKey([author; 32]),
        chain: vec![author],
        seq: u64::from(seq),
    }
}

/// The toy line: the model's world and its per-frame body motion, with what the engine's interface asks a world to
/// keep (its own deletes' frames, which pe-world keeps as tombstones; the objects moved since the last call).
#[derive(Clone)]
struct Toy {
    w: World,
    moved: [bool; 2],
    f: u8,
    contact: Option<u8>,
    /// The objects destroyed since the last [`Line::take_deleted`].
    gone: Vec<Obj>,
    moves: Vec<Obj>,
    /// `W` just after a landing, for the model's `S_1` when the landing is at `F_M`.
    landed: Option<World>,
    /// A toy script stage, run in [`Line::end_frame`] before physics: at its frame, it creates or deletes an object
    /// (the coordinator's ruling: a script's tree changes are recorded like an entry's).
    script: Option<(u8, Script)>,
}

/// What [`Toy::script`] does.
#[derive(Clone, Copy, Debug)]
enum Script {
    /// `D` created under `X`.
    SpawnUnderX,
    /// `P` deleted.
    DeleteP,
    /// `P` deleted if its field is still 0 (so a copy that wrote it keeps it).
    DeletePUnwritten,
}

struct Snap {
    w: World,
    moved: [bool; 2],
}

struct Rows {
    w: World,
    landing: Option<Landing>,
}

struct ToyPutBack {
    objects: Vec<ObjectId>,
    detached: Vec<ObjectId>,
}

impl Toy {
    fn base(limit: u8, contact: Option<u8>) -> Toy {
        Toy {
            w: World::base_at(limit),
            moved: [false; 2],
            f: FB,
            contact,
            gone: Vec::new(),
            moves: Vec::new(),
            landed: None,
            script: None,
        }
    }

    /// The model's note_moves and note_gone, over one entry.
    fn note(&mut self, before: &World) {
        for o in OBJS {
            let (b, a) = (before.obj(o), self.w.obj(o));
            if a.exists && (!b.exists || b.parent != a.parent) {
                self.moves.push(o);
            }
            if b.exists && !a.exists {
                self.gone.push(o);
            }
        }
    }

    fn bits(sealed: u8) -> Vec<Sealed> {
        (0..8).filter(|b| sealed & (1 << b) != 0).map(|b| Sealed { chain: vec![], seq: b }).collect()
    }
}

impl Line for Toy {
    type Entry = m::Entry;
    type Reads = Vec<Read>;
    type PutBack = ToyPutBack;
    type Snapshot = Snap;
    type Trial = Snap;
    type Live = World;
    type Rows = Rows;
    type Branch = m::Entry;

    fn phase(_: &m::Entry) -> u8 {
        0
    }

    fn writes(e: &m::Entry) -> BTreeSet<ObjectId> {
        m::footprint(e).into_iter().filter_map(|c| if let m::Cell::Meta(o) = c { Some(oid(o)) } else { None }).collect()
    }

    fn frame(&self) -> Frame {
        Frame(u64::from(self.f))
    }

    fn fork(&self) -> Result<Self, Stop> {
        Ok(self.clone())
    }

    fn snapshot(&self) -> Result<Snap, Stop> {
        Ok(Snap { w: self.w, moved: self.moved })
    }

    fn summary(p: &ToyPutBack) -> PutBackSummary {
        PutBackSummary { objects: p.objects.clone(), detached: p.detached.clone(), released: vec![] }
    }

    fn take_moved(&mut self) -> Vec<ObjectId> {
        std::mem::take(&mut self.moves).into_iter().map(oid).collect()
    }

    fn take_deleted(&mut self) -> Vec<ObjectId> {
        std::mem::take(&mut self.gone).into_iter().map(oid).collect()
    }

    fn apply(&mut self, e: &m::Entry) -> Result<Outcome, Stop> {
        let before = self.w;
        let o = world::apply(&mut self.w, e.author, e.op, &mut self.moved);
        self.note(&before);
        Ok(out_for(e, o))
    }

    fn apply_recorded(&mut self, e: &m::Entry) -> Result<(Outcome, Vec<Read>, Snap), Stop> {
        let snap = Snap { w: self.w, moved: self.moved };
        let o = world::apply(&mut self.w, e.author, e.op, &mut self.moved);
        self.note(&snap.w);
        Ok((out_for(e, o), m::read_set_in(e, &[&snap.w]), snap))
    }

    fn try_apply(&self, e: &m::Entry, _o: &Outcome) -> Result<(Outcome, Vec<Read>, Snap), Stop> {
        let mut t = Snap { w: self.w, moved: self.moved };
        let o = world::apply(&mut t.w, e.author, e.op, &mut t.moved);
        Ok((out_for(e, o), m::read_set_in(e, &[&self.w]), t))
    }

    fn keep(&mut self, t: Snap) {
        let before = self.w;
        (self.w, self.moved) = (t.w, t.moved);
        self.note(&before);
    }

    fn put_back_and_reapply(
        &mut self,
        from: &Snap,
        r_o: &Vec<Read>,
        r_w: &Vec<Read>,
        e: &m::Entry,
        o: &Outcome,
        w_only: &BTreeSet<ObjectId>,
    ) -> Result<(ToyPutBack, Outcome), Stop> {
        let before = self.w;
        let mut reads: Vec<Read> = r_o.iter().chain(r_w).copied().collect();
        reads.sort();
        reads.dedup();
        let (detached, _, _) = m::put_back_into(
            &mut self.w,
            &mut self.moved,
            (&from.w, &from.moved),
            &reads,
            &m::read_set(e),
            true,
            Detach::On,
            m::creates(e),
            &w_only.iter().map(|x| obj(*x)).collect(),
        );
        let mid = self.w;
        let o = m::apply_under(&mut self.w, e.author, e.op, &mut self.moved, back(o));
        self.note(&before);
        // An object the put-back brought back and the re-apply deleted again is destroyed by this entry, as pe-world's
        // footprint reports it (model e24e95eae).
        for x in OBJS {
            if !before.obj(x).exists && mid.obj(x).exists && !self.w.obj(x).exists {
                self.gone.push(x);
            }
        }
        Ok((ToyPutBack { objects: read_objs(&reads), detached: objs(&detached) }, out_for(e, o)))
    }

    fn land_prior(
        &mut self,
        prior: &Diff<Self>,
        _prior_joined: &BTreeMap<ObjectId, Frame>,
        _prior_deleted: &BTreeMap<ObjectId, DeleteRecord>,
        joined: &BTreeMap<ObjectId, Frame>,
        deleted: &BTreeMap<ObjectId, DeleteRecord>,
        o: &Snap,
    ) -> Result<(ToyPutBack, LandingOutcome), Stop> {
        let (pre, s_a1) = (prior.theirs.w, prior.ours.w);
        let l = prior.ours.landing.as_ref().ok_or_else(|| Stop::Engine("no landing in the toy's rows".into()))?;
        let clobbered: Vec<Read> = prior.changed.iter().filter(|r| !m::same_at(&self.w, &pre, **r)).copied().collect();
        let before = self.w;
        for r in &prior.changed {
            m::land_read(&mut self.w, &s_a1, *r);
        }
        let joined: BTreeMap<Obj, u8> = joined.iter().map(|(o, f)| (obj(*o), f.0 as u8)).collect();
        // This copy's delete records (the engine's, r15); `S_A1`'s come in the landing's edits, merge 1's record.
        let gone: BTreeMap<Obj, u8> = deleted.iter().map(|(o, d)| (obj(*o), d.frame.0 as u8)).collect();
        let witnessed = |g: Obj| deleted.get(&oid(g)).map_or(!o.w.obj(g).exists, |d| d.witnessed);
        let st = m::settle(&mut self.w, &before, l, &pre, &joined, &gone, &witnessed, m::Mutation::None);
        self.landed = Some(self.w);
        let outcome = LandingOutcome {
            clobbered: read_objs(&clobbered),
            orphaned: objs(&st.orphaned),
            destroyed: objs(&st.destroyed),
            detached: objs(&st.detached),
            components_dropped: objs(&st.comps_dropped),
            restored: objs(&st.restored),
            script_refused: vec![],
        };
        Ok((ToyPutBack { objects: read_objs(&prior.changed), detached: vec![] }, outcome))
    }

    fn apply_branch(&mut self, b: &m::Entry) -> Result<(), Stop> {
        let before = self.w;
        world::apply(&mut self.w, b.author, b.op, &mut self.moved);
        self.note(&before);
        Ok(())
    }

    fn branch_row(&self) -> Result<Option<Vec<u8>>, Stop> {
        Ok(Some(vec![self.w.branch]))
    }

    fn remove_sealed(&mut self, s: &Sealed) -> Result<bool, Stop> {
        let bit = 1u8 << s.seq;
        let had = self.w.sealed & bit != 0;
        self.w.sealed &= !bit;
        Ok(had)
    }

    fn sealed(&self) -> Result<Vec<Sealed>, Stop> {
        Ok(Toy::bits(self.w.sealed))
    }

    fn end_frame(&mut self) -> Result<(), Stop> {
        if let Some((at, s)) = self.script
            && at == self.f
        {
            let before = self.w;
            match s {
                Script::SpawnUnderX if self.w.obj(Obj::X).exists && !self.w.obj(Obj::D).exists => {
                    let d = self.w.obj_mut(Obj::D);
                    d.exists = true;
                    d.parent = Some(Obj::X);
                }
                Script::DeleteP if self.w.obj(Obj::P).exists => *self.w.obj_mut(Obj::P) = world::ObjState::GONE,
                Script::DeletePUnwritten if self.w.obj(Obj::P).exists && self.w.obj(Obj::P).field == 0 => {
                    *self.w.obj_mut(Obj::P) = world::ObjState::GONE;
                }
                _ => {}
            }
            self.note(&before);
        }
        world::step(&mut self.w, self.contact == Some(self.f), self.moved);
        self.moved = [false; 2];
        self.f += 1;
        Ok(())
    }

    fn root(&self) -> Hash {
        let mut b = [0u8; 32];
        let h = format!("{:?}", self.w)
            .bytes()
            .fold(0xcbf2_9ce4_8422_2325u64, |h, x| (h ^ u64::from(x)).wrapping_mul(0x0000_0100_0000_01b3));
        b[..8].copy_from_slice(&h.to_le_bytes());
        Hash(b)
    }

    fn diff(&self, live: &World) -> Result<Diff<Self>, Stop> {
        Ok(Diff {
            changed: m::diff(live, &self.w),
            ours: Rows { w: self.w, landing: None },
            theirs: Rows { w: *live, landing: None },
            branch_pre: Some(vec![live.branch]),
            branch_ours: Some(vec![self.w.branch]),
            used_up: Toy::bits(live.sealed & !self.w.sealed),
            sealed_pre: Toy::bits(live.sealed),
        })
    }
}

/// What a run gives, in the model's terms where it has them.
struct Run {
    report: MergeReport<Toy>,
    s1: World,
    sa: World,
}

/// The engine's input for a model input. `route` sends main's `Branch` entries through the branch lists instead of
/// as entries (both must give the model's result: a `Branch` opens its frame either way).
/// Main's entries from `F_M` on, by frame: those handed to each step, and its `Branch`es when routed.
type Later = BTreeMap<u8, (Vec<(Item<m::Entry>, Verdict)>, Vec<m::Entry>)>;

fn engine_input(mi: &m::Input, route: bool) -> (Input<Toy>, Later) {
    let tie = mi.tie;
    let item = |e: &m::Entry| Item { id: eref(e.id()), key: order_key(e, tie), body: *e };
    let routed = |e: &m::Entry| route && e.op == Op::Branch;
    let verdict = |v: m::Verdict| match v {
        m::Verdict::Valid => Verdict::Valid,
        m::Verdict::Late => Verdict::Late,
    };
    let prior = mi.landing.as_ref().map(|l| {
        let finals: Vec<m::Entry> = mi
            .e_o
            .iter()
            .filter(|(_, v)| *v == m::Verdict::Valid)
            .map(|(e, _)| *e)
            .chain(mi.e_o2.iter().copied())
            .collect();
        let (_, landed) = m::main_line(mi, &finals, false);
        let (pre, s_a1) = landed.expect("a landing's states");
        PriorMerge {
            a1: Frame(u64::from(l.frame)),
            diff: Diff {
                changed: m::diff(&pre, &s_a1),
                ours: Rows { w: s_a1, landing: Some(l.clone()) },
                theirs: Rows { w: pre, landing: None },
                branch_pre: Some(vec![pre.branch]),
                branch_ours: Some(vec![s_a1.branch]),
                used_up: Toy::bits(pre.sealed & !s_a1.sealed),
                sealed_pre: Toy::bits(pre.sealed),
            },
            joined: BTreeMap::new(),
            // The toy's rows carry merge 1's records in the landing's edits (its nest and delete frames).
            deleted: BTreeMap::new(),
        }
    });
    let input = Input {
        fb: Frame(u64::from(FB)),
        f_m: Frame(u64::from(F_M)),
        e_o: mi.e_o.iter().filter(|(e, _)| !routed(e)).map(|(e, v)| (item(e), verdict(*v))).collect(),
        e_t: mi.e_t.iter().map(item).collect(),
        t_outcomes: BTreeMap::new(),
        witnessed: mi.witnessed.iter().map(|id| eref(*id)).collect(),
        reissues: mi.reissues.iter().map(|(r, o)| (eref(*r), eref(*o))).collect(),
        branches: mi
            .e_o
            .iter()
            .filter(|(e, v)| routed(e) && *v == m::Verdict::Valid)
            .map(|(e, _)| (Frame(u64::from(e.stamp)), *e))
            .collect(),
        prior,
    };
    let mut later = Later::new();
    for e in &mi.e_o2 {
        let slot = later.entry(e.stamp).or_default();
        if routed(e) { slot.1.push(*e) } else { slot.0.push((item(e), Verdict::Valid)) }
    }
    (input, later)
}

/// Steps both halves from `S_b` to `A`, as the driver does (O's records handed to W frame by frame).
fn run(mi: &m::Input, route: bool) -> Result<Run, MergeError> {
    let (input, mut later) = engine_input(mi, route);
    let mut o = OHalf::new(Toy::base(mi.limit, mi.contact));
    let mut w = WHalf::new(Toy::base(mi.limit, mi.contact));
    let mut s1 = w.line.w;
    for f in FB..A {
        let (e_o2, branches) = later.remove(&f).unwrap_or_default();
        let step = o.step(&input, Frame(u64::from(f)), &branches, &e_o2)?;
        if f == F_M {
            s1 = w.line.w;
        }
        w.step(&input, Frame(u64::from(f)), &branches, &e_o2, step)?;
        if f == F_M
            && let Some(l) = &mi.landing
            && l.frame == F_M
        {
            s1 = w.line.landed.expect("W landed");
        }
    }
    let sa = w.line.w;
    let report = w.finish(Frame(u64::from(A)), None)?;
    Ok(Run { report, s1, sa })
}

fn expected(r: &m::Returning, e: Option<&m::Entry>) -> Returning {
    match r {
        m::Returning::MergedIn(o) => Returning::MergedIn(e.map_or_else(|| out(*o), |e| out_for(e, *o))),
        m::Returning::Refused(x) => Returning::Refused(reason(*x)),
        m::Returning::Reissued(id) => Returning::Reissued(eref(*id)),
        m::Returning::AfterMergePoint => Returning::AfterMergePoint,
        m::Returning::Dropped => unreachable!("only a control drops"),
    }
}

/// Where the engine's run differs from the model's merge, if it does.
fn compare(mi: &m::Input, route: bool) -> Option<String> {
    let want = m::merge(mi, m::Mutation::None);
    let got = run(mi, route);
    if want.refused_branch || want.engine_error {
        return match got {
            Err(MergeError::BranchSeenByOneSide) if want.refused_branch => None,
            Err(MergeError::Engine(_)) if want.engine_error && !want.refused_branch => None,
            Err(e) => Some(format!("refused as {e:?}; the model: refused_branch {}", want.refused_branch)),
            Ok(_) => Some(format!("not refused; the model: refused_branch {}", want.refused_branch)),
        };
    }
    let got = match got {
        Ok(g) => g,
        Err(e) => return Some(format!("the engine failed: {e:?}")),
    };
    let returning: BTreeMap<EntryRef, Returning> =
        want.returning.iter().map(|(id, r)| (eref(*id), expected(r, mi.e_t.iter().find(|e| e.id() == *id)))).collect();
    if got.report.returning != returning {
        return Some(format!("returning: engine {:?}, model {returning:?}", got.report.returning));
    }
    let pb: Vec<(EntryRef, Frame, Vec<ObjectId>, bool)> = want
        .put_backs
        .iter()
        .map(|p| (eref(p.entry), Frame(u64::from(p.frame)), objs(&p.detached), p.by_witnessed))
        .collect();
    let got_pb: Vec<(EntryRef, Frame, Vec<ObjectId>, bool)> =
        got.report.put_backs.iter().map(|p| (p.entry, p.frame, p.detached.clone(), p.witnessed)).collect();
    if got_pb != pb {
        return Some(format!("put-backs: engine {got_pb:?}, model {pb:?}"));
    }
    if got.s1 != want.s1 {
        return Some(format!("S_1: engine {:?}, model {:?}", got.s1, want.s1));
    }
    let sa = *want.line.last().expect("S_A");
    if got.sa != sa {
        return Some(format!("S_A: engine {:?}, model {sa:?}", got.sa));
    }
    match (&got.report.landing, &want.landing) {
        (None, None) => {}
        (Some(g), Some(l)) => {
            let s = &l.settled;
            let want_out = LandingOutcome {
                clobbered: read_objs(&l.clobbered),
                orphaned: objs(&s.orphaned),
                destroyed: objs(&s.destroyed),
                detached: objs(&s.detached),
                components_dropped: objs(&s.comps_dropped),
                restored: objs(&s.restored),
                script_refused: vec![],
            };
            if g.outcome != want_out || g.a1 != Frame(u64::from(l.frame)) {
                return Some(format!("landing: engine {:?}, model {want_out:?}", g.outcome));
            }
        }
        (g, l) => return Some(format!("landing: engine {}, model {}", g.is_some(), l.is_some())),
    }
    None
}

/// xorshift64*: the draws are fixed per profile.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) as usize % n
    }

    fn coin(&mut self) -> bool {
        self.below(2) == 1
    }
}

/// enumerate.rs's `edits_at` (private there): each delete and nesting with every frame below the landing, or none.
fn edits_at(p: &Profile, frame: u8) -> Vec<Edit> {
    let stones = || std::iter::once(None).chain((FB..frame).map(Some));
    let base: Vec<Edit> = if p.branch {
        BRANCH_EDITS.to_vec()
    } else if p.settle {
        [Edit::Nest(Obj::P, None), Edit::Field(Obj::P)].to_vec()
    } else {
        EDITS.to_vec()
    };
    let mut out = Vec::new();
    for e in base {
        match e {
            Edit::Gone(o, _) => out.extend(stones().map(|s| Edit::Gone(o, s))),
            Edit::Nest(o, _) => out.extend(stones().map(|n| Edit::Nest(o, n))),
            e => out.push(e),
        }
    }
    if p.settle {
        out.extend(stones().map(|s| Edit::Gone(Obj::P, s)));
        out.extend(stones().map(|s| Edit::GoneTree(Obj::P, s)));
    }
    out
}

/// One input of `p`, drawn as the enumerator builds them: main's entries and the returner's in kind order (so each
/// chain's seqs follow its stamps), the received subset, the witness bits, contact, the tie bits, then one of the
/// re-issue, branch and landing variants the profile has.
fn draw(p: &Profile, rng: &mut Rng) -> m::Input {
    let authors: Vec<u8> = if p.two_main { MAIN.to_vec() } else { vec![MAIN[0]] };
    let (n_o, n_r, n_o2) = loop {
        let (a, b, c) = (rng.below(p.max_o + 1), rng.below(p.max_r + 1), rng.below(p.max_o2 + 1));
        if a + b + c <= p.max_total && a + b > 0 {
            break (a, b, c);
        }
    };
    let ops = p.ops.len();
    let mut main: Vec<(u8, usize, usize, usize)> = (0..n_o)
        .map(|_| (rng.below(usize::from(F_M)) as u8, rng.below(authors.len()), rng.below(ops), rng.below(2)))
        .collect();
    main.sort();
    let mut seqs = [0u8; 4];
    let e_o: Vec<(m::Entry, m::Verdict)> = main
        .iter()
        .map(|&(stamp, a, op, v)| {
            let author = authors[a];
            seqs[usize::from(author)] += 1;
            let e = m::Entry { stamp, author, seq: seqs[usize::from(author)], op: p.ops[op] };
            (e, if v == 0 { m::Verdict::Valid } else { m::Verdict::Late })
        })
        .collect();
    let mut own: Vec<(u8, usize)> = (0..n_r).map(|_| (rng.below(usize::from(F_M)) as u8, rng.below(ops))).collect();
    own.sort();
    let own: Vec<m::Entry> = own
        .iter()
        .enumerate()
        .map(|(i, &(stamp, op))| m::Entry { stamp, author: RETURNER, seq: i as u8 + 1, op: p.ops[op] })
        .collect();
    let mut later: Vec<(u8, usize, usize)> = (0..n_o2)
        .map(|_| (F_M + rng.below(usize::from(A - F_M)) as u8, rng.below(authors.len()), rng.below(ops)))
        .collect();
    later.sort();
    let e_o2: Vec<m::Entry> = later
        .iter()
        .map(|&(stamp, a, op)| {
            let author = authors[a];
            seqs[usize::from(author)] += 1;
            m::Entry { stamp, author, seq: seqs[usize::from(author)], op: p.ops[op] }
        })
        .collect();
    let mut e_t = own.clone();
    for (e, _) in &e_o {
        if rng.coin() {
            e_t.push(*e);
        }
    }
    let witnessed: Vec<m::Id> = e_t
        .iter()
        .filter(|e| e.author == RETURNER || e_o.iter().any(|(x, v)| x.id() == e.id() && *v == m::Verdict::Late))
        .map(m::Entry::id)
        .filter(|_| rng.coin())
        .collect();
    let contact = if p.contact && rng.coin() { Some(rng.below(usize::from(A)) as u8) } else { None };
    let shared: Vec<u8> =
        (0..F_M).filter(|&s| own.iter().any(|e| e.stamp == s) && e_o.iter().any(|(e, _)| e.stamp == s)).collect();
    let tie = shared.iter().filter(|_| rng.coin()).fold(0u8, |t, s| t | (1 << s));
    let mut input =
        m::Input { e_o, e_o2, e_t, witnessed, contact, tie, reissues: vec![], landing: None, limit: p.limit };
    if p.reissue
        && let Some(x) = input.e_t.iter().find(|x| x.author == RETURNER).copied()
    {
        match rng.below(3) {
            1 => {
                let r = m::Entry { seq: x.seq + 8, ..x };
                input.e_o.push((r, m::Verdict::Valid));
                input.reissues = vec![(r.id(), x.id())];
            }
            2 => {
                let stamps: Vec<u8> = (x.stamp..F_M).take(2).collect();
                let stamp = stamps[rng.below(stamps.len())];
                let r = m::Entry { stamp, seq: x.seq + 8, ..x };
                input.e_o.push((x, if rng.coin() { m::Verdict::Valid } else { m::Verdict::Late }));
                input.e_t.retain(|e| e.id() != x.id());
                input.e_t.push(r);
                input.witnessed.retain(|w| *w != x.id());
                if rng.coin() {
                    input.witnessed.push(r.id());
                }
                if !shared.contains(&stamp) && rng.coin() {
                    input.tie ^= 1 << stamp;
                }
                input.reissues = vec![(r.id(), x.id())];
            }
            _ => {}
        }
    }
    if p.restart && rng.coin() {
        // The returner's last own entry on a restart chain (seqs from 16), as the enumerator's restart variant.
        let own: Vec<u8> = input.e_t.iter().filter(|e| e.author == RETURNER).map(|e| e.seq).collect();
        if own.len() >= 2 {
            let last = *own.iter().max().expect("own entries");
            for e in input.e_t.iter_mut().filter(|e| e.author == RETURNER && e.seq == last) {
                e.seq += 16;
            }
            for w in input.witnessed.iter_mut().filter(|w| **w == (RETURNER, last)) {
                w.1 += 16;
            }
        }
    }
    if p.branch && rng.coin() {
        let frame = FB + rng.below(usize::from(A - FB)) as u8;
        let e = m::Entry { stamp: frame, author: 0, seq: 20, op: Op::Branch };
        if frame < F_M { input.e_o.push((e, m::Verdict::Valid)) } else { input.e_o2.push(e) }
    }
    if p.landing && rng.below(3) != 0 {
        let frame = FB + 1 + rng.below(usize::from(A - FB - 1)) as u8;
        let edits = edits_at(p, frame);
        let mut l = input.clone();
        l.landing = Some(Landing { frame, edits: vec![edits[rng.below(edits.len())]], expired: rng.coin() });
        // As the enumerator: a landing that leaves main's state ill formed is no landing a merge makes.
        if !props::landing_states(&l).is_some_and(|(_, s_a1)| !props::ill_formed(&s_a1).is_empty()) {
            input = l;
        }
    }
    input
}

fn check_profile(p: Profile, seed: u64, n: usize) {
    let mut rng = Rng(seed);
    let mut bad = Vec::new();
    let (mut put_backs, mut landings, mut refusals) = (0usize, 0usize, 0usize);
    for _ in 0..n {
        let mi = draw(&p, &mut rng);
        let want = m::merge(&mi, m::Mutation::None);
        put_backs += usize::from(!want.put_backs.is_empty());
        landings += usize::from(mi.landing.is_some());
        refusals += usize::from(want.refused_branch || want.engine_error);
        for route in [false, true] {
            if let Some(why) = compare(&mi, route) {
                bad.push(format!("{mi:?} (branches routed: {route}): {why}"));
            }
        }
    }
    assert!(bad.is_empty(), "{}: {} of {n} inputs differ from the model; first: {}", p.name, bad.len(), bad[0]);
    // The draws must reach the cases the profile exists for.
    assert!(put_backs > 0, "{}: no draw had a put-back", p.name);
    if p.landing {
        assert!(landings > 0, "{}: no draw had a landing", p.name);
    }
    if p.branch {
        assert!(refusals > 0, "{}: no draw was refused", p.name);
    }
}

#[test]
fn engine_equals_the_model_on_tier1() {
    check_profile(Profile::tier1(), 0x7131_0001, 4000);
}

#[test]
fn engine_equals_the_model_on_chains() {
    check_profile(Profile::chains(), 0x7131_0002, 3000);
}

#[test]
fn engine_equals_the_model_on_two_merge() {
    check_profile(Profile::two_merge(), 0x7131_0003, 4000);
}

#[test]
fn engine_equals_the_model_on_branch() {
    check_profile(Profile::branch(), 0x7131_0004, 3000);
}

#[test]
fn engine_equals_the_model_on_restart() {
    check_profile(Profile::restart(), 0x7131_0007, 4000);
}

#[test]
fn engine_equals_the_model_on_landing() {
    check_profile(Profile::landing(2), 0x7131_0005, 4000);
    check_profile(Profile::landing(1), 0x7131_0006, 4000);
}

/// A plain input for the engine-only tests below: main's entries `e_o`, the returner's `own`, in the model's toy.
fn plain(e_o: Vec<(m::Entry, m::Verdict)>, e_t: Vec<m::Entry>, tie: u8) -> m::Input {
    m::Input {
        e_o,
        e_o2: vec![],
        e_t,
        witnessed: vec![],
        contact: None,
        tie,
        reissues: vec![],
        landing: None,
        limit: 1,
    }
}

fn entry(stamp: u8, author: u8, seq: u8, op: Op) -> m::Entry {
    m::Entry { stamp, author, seq, op }
}

#[test]
fn the_report_names_reordered_pairs_whose_writes_overlap_and_changed_outcomes() {
    // At stamp 1, the returner wrote P, then applied main's Late write of P; the merged order (tie bit off) puts
    // main's first, so the returner's write now wins: the pair is named, in merged order.
    let mine = entry(1, RETURNER, 1, Op::Write(Obj::P, 1));
    let theirs = entry(1, 0, 1, Op::Write(Obj::P, 0));
    let other = entry(1, 0, 2, Op::Write(Obj::X, 1));
    let mi = plain(vec![(theirs, m::Verdict::Late), (other, m::Verdict::Late)], vec![mine, theirs, other], 0);
    let (mut input, _) = engine_input(&mi, false);
    // On the returner's line its write was refused: the merge changed that.
    let refused = Outcome::Refused { op: None, reason: reason(world::Reason::Held) };
    input.t_outcomes.insert(eref(mine.id()), refused.clone());
    let mut o = OHalf::new(Toy::base(1, None));
    let mut w = WHalf::new(Toy::base(1, None));
    for f in FB..A {
        let step = o.step(&input, Frame(u64::from(f)), &[], &[]).unwrap();
        w.step(&input, Frame(u64::from(f)), &[], &[], step).unwrap();
    }
    let report = w.finish(Frame(u64::from(A)), None).unwrap();
    // `other` writes X only: its order against `mine` flipped too, but nothing overlaps.
    assert_eq!(report.reordered, vec![(eref(theirs.id()), eref(mine.id()))]);
    assert_eq!(report.changed.len(), 1);
    assert_eq!(report.changed[0].0, eref(mine.id()));
    assert_eq!(report.changed[0].1, refused);
    assert!(matches!(report.changed[0].2, Returning::MergedIn(_)));
    assert_eq!(report.stats.frames, u64::from(A - FB));
}

/// The returner committed a new version of a script, and in the merged world it moved data on main's objects as well: that
/// isn't another outcome. Any other note is.
#[test]
fn which_objects_a_version_moved_changes_no_outcome() {
    let mine = entry(1, RETURNER, 1, Op::Write(Obj::P, 1));
    let other = entry(1, 0, 1, Op::Write(Obj::X, 1));
    let mi = plain(vec![(other, m::Verdict::Late)], vec![mine, other], 0);
    let version = pe_seams::Version { entry: eref(other.id()), op: 0 };
    let moved = Note::Rekeyed(std::sync::Arc::new(vec![(oid(Obj::P), version)]));
    for (note, changed) in [(moved, 0), (Note::NoEffect { op: 1 }, 1)] {
        let (mut input, _) = engine_input(&mi, false);
        let alone = Outcome::Applied { created: vec![], overwrote: vec![], notes: vec![note], inverse: None };
        input.t_outcomes.insert(eref(mine.id()), alone);
        let mut o = OHalf::new(Toy::base(1, None));
        let mut w = WHalf::new(Toy::base(1, None));
        for f in FB..A {
            let step = o.step(&input, Frame(u64::from(f)), &[], &[]).unwrap();
            w.step(&input, Frame(u64::from(f)), &[], &[], step).unwrap();
        }
        let report = w.finish(Frame(u64::from(A)), None).unwrap();
        assert!(matches!(report.returning[&eref(mine.id())], Returning::MergedIn(_)));
        assert_eq!(report.changed.len(), changed, "{:?}", report.changed);
    }
}

#[test]
fn entries_the_pass_never_applies_are_reported() {
    // fb = 1: the toy starts there. The returner's entry stamped 0 is below the base, one at F_M after the merge
    // point, and one whose chain main voided is ChainVoid.
    let below = entry(0, RETURNER, 1, Op::Write(Obj::P, 1));
    let voided = entry(1, RETURNER, 2, Op::Write(Obj::X, 1));
    let after = entry(F_M, RETURNER, 3, Op::Write(Obj::P, 0));
    let mi = plain(vec![], vec![below, voided, after], 0);
    let (mut input, _) = engine_input(&mi, false);
    input.fb = Frame(1);
    input.e_o.push((Item { id: eref(voided.id()), key: order_key(&voided, 0), body: voided }, Verdict::ChainVoid));
    let mut base = Toy::base(1, None);
    base.f = 1;
    let mut o = OHalf::new(base.clone());
    let mut w = WHalf::new(base);
    for f in 1..A {
        let step = o.step(&input, Frame(u64::from(f)), &[], &[]).unwrap();
        w.step(&input, Frame(u64::from(f)), &[], &[], step).unwrap();
    }
    let report = w.finish(Frame(u64::from(A)), None).unwrap();
    assert_eq!(report.returning[&eref(below.id())], Returning::BelowBase);
    assert_eq!(report.returning[&eref(voided.id())], Returning::ChainVoid);
    assert_eq!(report.returning[&eref(after.id())], Returning::AfterMergePoint);
    assert!(report.put_backs.is_empty());
    assert_eq!(report.stats.entries_w, 0, "nothing applied");
}

/// The coordinator's script ruling (11-29): a script stage's tree changes reach the carry like an entry's, stamped with
/// the frame being stepped. A scripted spawn of `D` under `X` is in `joined_w` and `joined_o` at its frame, and a
/// scripted delete of `P` is a delete record with no entry, witnessed because `O` runs the same script.
#[test]
fn a_script_stages_tree_changes_are_in_the_carry() {
    let mine = entry(0, RETURNER, 1, Op::Write(Obj::X, 1));
    let mi = plain(vec![], vec![mine], 0);
    let (input, _) = engine_input(&mi, false);
    for script in [Script::SpawnUnderX, Script::DeleteP] {
        let with = |mut t: Toy| {
            t.script = Some((1, script));
            t
        };
        let mut o = OHalf::new(with(Toy::base(1, None)));
        let mut w = WHalf::new(with(Toy::base(1, None)));
        for f in FB..A {
            let step = o.step(&input, Frame(u64::from(f)), &[], &[]).unwrap();
            w.step(&input, Frame(u64::from(f)), &[], &[], step).unwrap();
        }
        let carry = w.carry();
        match script {
            Script::SpawnUnderX => {
                assert_eq!(carry.joined_w.get(&oid(Obj::D)), Some(&Frame(1)), "{script:?}");
                assert_eq!(carry.joined_o.get(&oid(Obj::D)), Some(&Frame(1)), "{script:?}");
            }
            Script::DeleteP => {
                let rec = DeleteRecord { frame: Frame(1), entry: NO_ENTRY, witnessed: true };
                assert_eq!(carry.deleted_w.get(&oid(Obj::P)), Some(&rec), "{script:?}");
                assert_eq!(carry.deleted_o.get(&oid(Obj::P)), Some(&rec), "{script:?}");
            }
            Script::DeletePUnwritten => unreachable!("not in this test's list"),
        }
    }
    // A spawn under an object merge 1 deleted later: D joined X at frame 1 by the script, merge 1's delete of X came at
    // frame 2, so the landing at frame 3 destroys D (joined before the delete) instead of rooting it for want of a frame.
    let mut mi = plain(vec![], vec![mine], 0);
    mi.landing = Some(Landing { frame: 3, edits: vec![Edit::Gone(Obj::X, Some(2))], expired: true });
    let (input, _) = engine_input(&mi, false);
    let with = |mut t: Toy| {
        t.script = Some((1, Script::SpawnUnderX));
        t
    };
    let mut o = OHalf::new(with(Toy::base(1, None)));
    let mut w = WHalf::new(with(Toy::base(1, None)));
    for f in FB..A {
        let step = o.step(&input, Frame(u64::from(f)), &[], &[]).unwrap();
        w.step(&input, Frame(u64::from(f)), &[], &[], step).unwrap();
    }
    let report = w.finish(Frame(u64::from(A)), None).unwrap();
    let landing = report.landing.expect("the landing at frame 3");
    assert_eq!(landing.outcome.destroyed, vec![oid(Obj::D)]);
}

/// @design-reviewer's L1: `O`'s script deletes P at frame 1 (W's doesn't: the returner's unwitnessed write kept P's
/// field off 0 there), then the returner's unwitnessed delete of P at frame 2 deletes it in W. `O`'s pass has the
/// delete, so W's record is witnessed (r17), though its own deleting entry wasn't.
#[test]
fn a_delete_o_made_earlier_marks_w_s_later_delete_witnessed() {
    let write = entry(0, RETURNER, 1, Op::Write(Obj::P, 1));
    let delete = entry(2, RETURNER, 2, Op::Delete(Obj::P));
    let mi = plain(vec![], vec![write, delete], 0);
    let (input, _) = engine_input(&mi, false);
    let with = |mut t: Toy| {
        t.script = Some((1, Script::DeletePUnwritten));
        t
    };
    let mut o = OHalf::new(with(Toy::base(1, None)));
    let mut w = WHalf::new(with(Toy::base(1, None)));
    for f in FB..A {
        let step = o.step(&input, Frame(u64::from(f)), &[], &[]).unwrap();
        w.step(&input, Frame(u64::from(f)), &[], &[], step).unwrap();
    }
    let carry = w.carry();
    assert_eq!(carry.deleted_o.get(&oid(Obj::P)).map(|r| (r.frame, r.entry)), Some((Frame(1), NO_ENTRY)));
    let rec = carry.deleted_w.get(&oid(Obj::P)).expect("W's delete of P");
    assert_eq!((rec.frame, rec.entry, rec.witnessed), (Frame(2), eref(delete.id()), true));
}

/// @vdw-physics' P3 point: at `A1` an earlier merge's landing, a `Branch` main took and that frame's entries all meet,
/// in that order (install, branch, entries). The engine equals the model there, with the branch routed through the
/// `branches` list or carried as an entry.
#[test]
fn a_landing_a_branch_and_entries_at_one_frame_go_in_that_order() {
    let branch = entry(1, 0, 1, Op::Branch);
    let write = entry(1, 0, 2, Op::Write(Obj::P, 1));
    let mine = entry(0, RETURNER, 1, Op::Write(Obj::P, 1));
    for edit in BRANCH_EDITS {
        let mut mi = plain(vec![(branch, m::Verdict::Valid), (write, m::Verdict::Valid)], vec![mine], 0);
        mi.landing = Some(Landing { frame: 1, edits: vec![edit], expired: false });
        for route in [false, true] {
            assert_eq!(compare(&mi, route), None, "{edit:?}, routed {route}");
        }
    }
}

/// @design-reviewer's catch-up check: `O` resumed from the carry taken mid-pass (its `joined_o` and `deleted_o`, not
/// `O`'s own maps) gives the same Ready digest at `A` as the uninterrupted pass. Before OStep handed `W` O's frame
/// moves and deletes, the carry's maps were empty and this failed.
#[test]
fn a_catch_up_from_the_carry_gives_the_same_ready_digest() {
    // Main's final delete of P and create (O moves and deletes before X = 2), and the returner's write of X.
    let del = entry(0, 0, 1, Op::Delete(Obj::P));
    let make = entry(1, 0, 2, Op::Create(Obj::X));
    let mine = entry(1, RETURNER, 1, Op::Write(Obj::X, 1));
    let mi = plain(vec![(del, m::Verdict::Valid), (make, m::Verdict::Valid)], vec![mine], 0);
    let (input, _) = engine_input(&mi, false);
    let pass = |resume_at: Option<u8>| {
        let mut o = OHalf::new(Toy::base(1, None));
        let mut w = WHalf::new(Toy::base(1, None));
        for f in FB..A {
            if resume_at == Some(f) {
                let carry = w.carry().clone();
                assert!(!carry.deleted_o.is_empty(), "O's deletes before X are in the carry");
                o = OHalf::resume(o.line.fork().unwrap(), carry.joined_o.clone(), carry.deleted_o.clone());
                w = WHalf::resume(w.line.fork().unwrap(), carry);
            }
            let step = o.step(&input, Frame(u64::from(f)), &[], &[]).unwrap();
            w.step(&input, Frame(u64::from(f)), &[], &[], step).unwrap();
        }
        (ready_digest(&w.line.root(), &o.line.root(), w.carry()), o.deleted.clone(), o.joined.clone())
    };
    let (full, full_deleted, full_joined) = pass(None);
    let (resumed, deleted, joined) = pass(Some(2));
    assert_eq!(resumed, full);
    assert_eq!((deleted, joined), (full_deleted, full_joined));
}

#[test]
fn a_member_resuming_at_x_ends_at_the_same_state_with_a_partial_report() {
    // Main's write of P on version 0, after the returner's write of P: a put-back at frame 2.
    let mine = entry(1, RETURNER, 1, Op::Write(Obj::P, 1));
    let grab = entry(2, 0, 1, Op::WriteIf(Obj::P, 0, 1));
    let mi = plain(vec![(grab, m::Verdict::Valid)], vec![mine], 0);
    let (input, _) = engine_input(&mi, false);
    let full = run(&mi, false).unwrap();
    assert_eq!(full.report.put_backs.len(), 1, "the setup has a put-back");
    // Step to X = 2, then hand both worlds and the carry to a new member, which finishes.
    let mut o = OHalf::new(Toy::base(1, None));
    let mut w = WHalf::new(Toy::base(1, None));
    for f in FB..2 {
        let step = o.step(&input, Frame(u64::from(f)), &[], &[]).unwrap();
        w.step(&input, Frame(u64::from(f)), &[], &[], step).unwrap();
    }
    let carry: Carry = w.carry().clone();
    assert!(carry.applied.contains(&eref(mine.id())));
    let mut o2 = OHalf::resume(o.line.fork().unwrap(), o.joined.clone(), o.deleted.clone());
    let mut w2 = WHalf::resume(w.line.fork().unwrap(), carry);
    for f in 2..A {
        let step = o2.step(&input, Frame(u64::from(f)), &[], &[]).unwrap();
        w2.step(&input, Frame(u64::from(f)), &[], &[], step).unwrap();
    }
    let part = w2.finish(Frame(u64::from(A)), None).unwrap();
    assert_eq!(part.root, full.report.root);
    assert_eq!(part.from, Frame(2));
    // The put-back is at frame 2, inside the partial report. Its cause hint names an entry below X, which the
    // resumed member never saw, so it has none.
    let at =
        |r: &MergeReport<Toy>| r.put_backs.iter().map(|p| (p.entry, p.frame, p.objects.clone())).collect::<Vec<_>>();
    assert_eq!(at(&part), at(&full.report));
    assert_eq!(full.report.put_backs[0].cause, Some(eref(mine.id())));
    assert_eq!(part.put_backs[0].cause, None);
    assert!(!part.returning.contains_key(&eref(mine.id())), "the returning entry is below X");
}

#[test]
fn finish_with_a_live_view_gives_the_diff_and_w_out_of_step_is_an_engine_error() {
    let mine = entry(1, RETURNER, 1, Op::Write(Obj::P, 1));
    let mi = plain(vec![], vec![mine], 0);
    let (input, _) = engine_input(&mi, false);
    let mut o = OHalf::new(Toy::base(1, None));
    let mut w = WHalf::new(Toy::base(1, None));
    // W is told of a frame it is not at, and O of one it has passed.
    let step = o.step(&input, Frame(0), &[], &[]).unwrap();
    assert!(matches!(w.step(&input, Frame(1), &[], &[], step), Err(MergeError::Engine(_))));
    assert!(matches!(o.step(&input, Frame(0), &[], &[]), Err(MergeError::Engine(_))));
    // An O step whose records W's order lacks.
    let mut o = OHalf::new(Toy::base(1, None));
    let mut odd = o.step(&input, Frame(0), &[], &[]).unwrap();
    odd.records.push(o.step(&input, Frame(1), &[], &[]).unwrap().records.pop().unwrap_or_else(|| {
        let mut t = Toy::base(1, None);
        let (outcome, reads, before) = t.apply_recorded(&mine).unwrap();
        pe_diverge::merge::ORecord { id: eref(mine.id()), outcome, reads, before }
    }));
    let mut w2 = WHalf::new(Toy::base(1, None));
    assert!(matches!(w2.step(&input, Frame(0), &[], &[], odd), Err(MergeError::Engine(_))));
    let mut o = OHalf::new(Toy::base(1, None));
    for f in FB..A {
        let step = o.step(&input, Frame(u64::from(f)), &[], &[]).unwrap();
        w.step(&input, Frame(u64::from(f)), &[], &[], step).unwrap();
    }
    let live = World::base();
    let report = w.finish(Frame(u64::from(A)), Some(&live)).unwrap();
    let diff = report.diff.expect("a diff with a live view");
    assert_eq!(read_objs(&diff.changed), vec![oid(Obj::P)]);
    assert!(diff.used_up.is_empty());
}
