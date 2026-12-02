//! Every input within a profile's bounds: main's final log, main's entries past `F_M`, the returner's entries, which
//! main entries the returner received, which returning entries carry a witness statement, the contact frame, and
//! the tie rank at each stamp the returner and main share (both ways). Lists are generated in non-decreasing order,
//! so each multiset of entries comes once.

use crate::merge::{A, Entry, F_M, FB, Input, Landing, Verdict};
use crate::world::{Edit, MAIN, Obj, Op, RETURNER};

/// The bounds of one enumeration.
#[derive(Clone, Debug)]
pub struct Profile {
    pub name: &'static str,
    pub ops: Vec<Op>,
    pub max_o: usize,
    pub max_r: usize,
    pub max_o2: usize,
    /// The most entries in one input, all lists together.
    pub max_total: usize,
    /// Whether contact is enumerated (else never on).
    pub contact: bool,
    /// Whether main's entries may come from both main members (else member 0 only).
    pub two_main: bool,
    /// Whether each input also comes with main re-issuing the returner's first entry, linked to it (the Admit case).
    pub reissue: bool,
    /// Whether each input also comes with an earlier merge's landing inside the gap, of one edit, at each frame.
    pub landing: bool,
    /// Whether each input also comes with a `Branch` main took at each frame of the gap (r8), and the landings use
    /// the branch record's edits.
    pub branch: bool,
    /// The world's depth limit.
    pub limit: u8,
    /// The landing's edits are the deleted-parent and nesting ones (the landing profiles), not [`EDITS`].
    pub settle: bool,
    /// Whether each input with two or more of the returner's own entries also comes with its last one on a restart
    /// chain (r14: the witness closure is per author, across chains).
    pub restart: bool,
}

/// The landings' edits: each kind of change merge 1 can leave, on each object kind and row.
pub const EDITS: [Edit; 8] = [
    Edit::Field(Obj::P),
    Edit::Field(Obj::X),
    Edit::Gone(Obj::P, None),
    Edit::Gone(Obj::X, None),
    Edit::Raise(Obj::X),
    Edit::G,
    Edit::DropAdmin(RETURNER),
    Edit::DropAdmin(0),
];

/// The branch profile's landing edits: merge 1 used up a sealed original, merge 1 carried a branch (a real key-1
/// mismatch), and an ordinary row change for contrast.
pub const BRANCH_EDITS: [Edit; 3] = [Edit::UseSealed(0), Edit::Branch, Edit::Field(Obj::P)];

/// Calls `f` on `i`, and, under a landing profile, on `i` with each landing (every frame above the base, every edit).
/// Under a branch profile, also on `i` with main's `Branch` at each frame of the gap, each with every landing.
fn emit(p: &Profile, i: &Input, f: &mut impl FnMut(&Input)) {
    let mut inputs = vec![i.clone()];
    if p.restart
        && i.e_t.iter().filter(|e| e.author == RETURNER).count() >= 2
        && let Some(last) = i.e_t.iter().filter(|e| e.author == RETURNER).map(|e| e.seq).max()
    {
        // The returner's last own entry on a restart chain (seqs from 16), its witness bit kept.
        let mut r = i.clone();
        for e in r.e_t.iter_mut().filter(|e| e.author == RETURNER && e.seq == last) {
            e.seq += 16;
        }
        for w in r.witnessed.iter_mut().filter(|w| **w == (RETURNER, last)) {
            w.1 += 16;
        }
        inputs.push(r);
    }
    if p.branch {
        for frame in FB..A {
            let mut b = i.clone();
            let e = Entry { stamp: frame, author: 0, seq: 20, op: Op::Branch };
            if frame < F_M {
                b.e_o.push((e, Verdict::Valid));
            } else {
                b.e_o2.push(e);
            }
            inputs.push(b);
        }
    }
    for i in &inputs {
        f(i);
        if p.landing {
            for frame in FB + 1..A {
                for edit in edits_at(p, frame) {
                    let mut l = i.clone();
                    l.landing = Some(Landing { frame, edits: vec![edit], expired: false });
                    // Merge 1's own result is well formed (its merge holds P-M11), so a landing that would leave
                    // main's state ill formed (merge 1 nesting X under P past the limit over main's own child of X)
                    // is no landing a merge makes.
                    if crate::props::landing_states(&l)
                        .is_some_and(|(_, s_a1)| !crate::props::ill_formed(&s_a1).is_empty())
                    {
                        continue;
                    }
                    f(&l);
                    // r15's T1 row: the same landing with every tombstone expired, where a frame was recorded.
                    if matches!(edit, Edit::Gone(_, Some(_)) | Edit::GoneTree(_, Some(_)) | Edit::Nest(_, Some(_))) {
                        l.landing.as_mut().expect("the landing").expired = true;
                        f(&l);
                    }
                }
            }
        }
    }
}

/// A landing's edits at `frame`: each delete with every tombstone frame below the landing (merge 1's delete came at
/// one of them) and an expired one.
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
            // Every nest frame below the landing, and none found (the mirror case).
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

impl Profile {
    /// The tier-1 profile: a small op alphabet, at most three entries, contact off or on at one frame. Gravity and a
    /// precondition are in it, a create under each body and a reparent (P-M5's), and admin changes of the returner,
    /// of main's member 0 (an admin who then acts) and of member 3 (an add against a remove, 9.6).
    pub fn tier1() -> Profile {
        Profile {
            name: "tier1",
            ops: vec![
                Op::Grab(Obj::P),
                Op::Write(Obj::P, 1),
                Op::WriteIf(Obj::P, 0, 1),
                Op::Write(Obj::X, 1),
                Op::WriteG(1),
                Op::Delete(Obj::P),
                Op::Create(Obj::P),
                Op::Create(Obj::X),
                Op::Reparent(Obj::P),
                Op::NestX(Obj::P),
                Op::Attach(Obj::P),
                Op::RemoveAdmin(RETURNER),
                Op::RemoveAdmin(0),
                Op::RemoveAdmin(3),
                Op::AddAdmin(3),
            ],
            max_o: 2,
            max_r: 2,
            max_o2: 1,
            max_total: 3,
            contact: true,
            two_main: false,
            reissue: false,
            landing: false,
            branch: false,
            limit: 1,
            settle: false,
            restart: false,
        }
    }

    /// The chains profile: four entries over a small alphabet, contact off, so that two returning chains and main's
    /// meet: several put-backs in one gap, and a returner's later work past one.
    pub fn chains() -> Profile {
        Profile {
            name: "chains",
            ops: vec![Op::Grab(Obj::P), Op::Write(Obj::P, 1), Op::Delete(Obj::P), Op::Write(Obj::X, 1)],
            max_o: 2,
            max_r: 2,
            max_o2: 0,
            max_total: 4,
            contact: false,
            two_main: false,
            reissue: true,
            landing: false,
            branch: false,
            limit: 1,
            settle: false,
            restart: false,
        }
    }

    /// The two-merge profile: an earlier merge's landing in the gap (the coordinator's ruling), over a
    /// small alphabet with no contact, each input under every landing of one edit.
    pub fn two_merge() -> Profile {
        Profile {
            name: "two_merge",
            ops: vec![
                Op::Grab(Obj::P),
                Op::Write(Obj::P, 1),
                Op::Write(Obj::X, 1),
                Op::WriteG(1),
                Op::Delete(Obj::P),
                Op::Create(Obj::P),
                Op::RemoveAdmin(0),
            ],
            max_o: 2,
            max_r: 2,
            max_o2: 1,
            max_total: 3,
            contact: false,
            two_main: false,
            reissue: false,
            landing: true,
            branch: false,
            limit: 1,
            settle: false,
            restart: false,
        }
    }

    /// The branch profile (the coordinator's branch-in-gap row): main's `Branch` at each frame of the gap, under each
    /// landing of the branch record's edits, over a tiny alphabet. It shows rule 2 (refuse on a key-1 mismatch) fires
    /// only on a real mismatch, and rule 1 removes exactly what merge 1 used up.
    pub fn branch() -> Profile {
        Profile {
            name: "branch",
            ops: vec![Op::Grab(Obj::P), Op::Write(Obj::P, 1), Op::Delete(Obj::P)],
            max_o: 1,
            max_r: 2,
            max_o2: 1,
            max_total: 3,
            contact: false,
            two_main: false,
            reissue: false,
            landing: true,
            branch: true,
            limit: 1,
            settle: false,
            restart: false,
        }
    }

    /// The restart profile (r14): the per-author witness closure across a restart's two chains, and existence from `O`
    /// (writes that name a slot directly: the returner's of main's `C`, main's of the returner's `D`).
    pub fn restart() -> Profile {
        Profile {
            name: "restart",
            ops: vec![
                Op::Grab(Obj::P),
                Op::Write(Obj::P, 1),
                Op::WriteIf(Obj::P, 0, 1),
                Op::Delete(Obj::P),
                Op::Create(Obj::P),
                Op::Write(Obj::C, 1),
                Op::Write(Obj::D, 1),
            ],
            max_o: 2,
            max_r: 2,
            max_o2: 1,
            max_total: 3,
            contact: false,
            two_main: false,
            reissue: false,
            landing: false,
            branch: false,
            limit: 1,
            settle: false,
            restart: true,
        }
    }

    /// The landing profiles (the coordinator's deleted-parent rulings): the returner creates its slot under `P` or
    /// `X`, nests `X` under `P` or attaches to `P`; main nests `X` under `P`; merge 1's landing deletes `P` (alone or with
    /// its subtree, each tombstone frame, or expired) or nests `X` under `P`. Under a depth limit of 2 the returner's
    /// slot can sit two below the deleted object; `landing_depth` keeps the limit at 1 for merge 1's nesting.
    pub fn landing(limit: u8) -> Profile {
        Profile {
            name: if limit == 2 { "landing" } else { "landing_depth" },
            ops: vec![
                Op::Create(Obj::P),
                Op::Create(Obj::X),
                Op::NestX(Obj::P),
                Op::Attach(Obj::P),
                Op::Delete(Obj::P),
            ],
            max_o: 1,
            max_r: 2,
            max_o2: 0,
            max_total: 3,
            contact: false,
            two_main: false,
            reissue: false,
            landing: true,
            branch: false,
            limit,
            settle: true,
            restart: false,
        }
    }

    /// The full profile: every op of the sketch on every object, two main members.
    pub fn full() -> Profile {
        let mut ops = Vec::new();
        for o in [Obj::P, Obj::C, Obj::X] {
            ops.extend([
                Op::Grab(o),
                Op::Release(o),
                Op::Write(o, 1),
                Op::WriteIf(o, 0, 1),
                Op::Delete(o),
                Op::Attach(o),
            ]);
        }
        ops.extend([
            Op::Create(Obj::P),
            Op::Create(Obj::X),
            Op::Reparent(Obj::P),
            Op::Reparent(Obj::X),
            Op::WriteG(1),
            Op::RemoveAdmin(RETURNER),
            Op::RemoveAdmin(0),
            Op::RemoveAdmin(3),
            Op::AddAdmin(3),
        ]);
        // Three entries in all: at four the space passes 10^11 inputs.
        Profile {
            name: "full",
            ops,
            max_o: 2,
            max_r: 2,
            max_o2: 1,
            max_total: 3,
            contact: true,
            two_main: true,
            reissue: false,
            landing: false,
            branch: false,
            limit: 1,
            settle: false,
            restart: false,
        }
    }
}

/// Non-decreasing sequences of length `n` over `0..items`.
fn sequences(items: usize, n: usize, out: &mut Vec<Vec<usize>>) {
    fn go(items: usize, n: usize, from: usize, cur: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
        if cur.len() == n {
            out.push(cur.clone());
            return;
        }
        for i in from..items {
            cur.push(i);
            go(items, n, i, cur, out);
            cur.pop();
        }
    }
    go(items, n, 0, &mut Vec::new(), out);
}

/// Calls `f` on every input of `p`, in a fixed order; `shard` of `shards` takes every `shards`-th input.
pub fn for_each(p: &Profile, shard: usize, shards: usize, mut f: impl FnMut(&Input)) {
    for_each_n(p, shard, shards, |_, i| f(i));
}

/// As `for_each`, with each input's base index in the whole profile's enumeration (the same for every shard count),
/// so a run can keep the first counterexample in that order whatever its thread count.
pub fn for_each_n(p: &Profile, shard: usize, shards: usize, mut f: impl FnMut(usize, &Input)) {
    let authors: Vec<u8> = if p.two_main { MAIN.to_vec() } else { vec![MAIN[0]] };
    let mut main_kinds = Vec::new();
    for stamp in 0..F_M {
        for &author in &authors {
            for &op in &p.ops {
                for verdict in [Verdict::Valid, Verdict::Late] {
                    main_kinds.push((stamp, author, op, verdict));
                }
            }
        }
    }
    let mut main2_kinds = Vec::new();
    for stamp in F_M..A {
        for &author in &authors {
            for &op in &p.ops {
                main2_kinds.push((stamp, author, op));
            }
        }
    }
    let mut ret_kinds = Vec::new();
    for stamp in 0..F_M {
        for &op in &p.ops {
            ret_kinds.push((stamp, op));
        }
    }
    let contacts: Vec<Option<u8>> =
        if p.contact { std::iter::once(None).chain((0..A).map(Some)).collect() } else { vec![None] };
    let mut n = 0usize;
    for n_o in 0..=p.max_o {
        for n_r in 0..=p.max_r {
            for n_o2 in 0..=p.max_o2 {
                if n_o + n_r + n_o2 > p.max_total || n_o + n_r == 0 {
                    continue;
                }
                let (mut so, mut sr, mut so2) = (Vec::new(), Vec::new(), Vec::new());
                sequences(main_kinds.len(), n_o, &mut so);
                sequences(ret_kinds.len(), n_r, &mut sr);
                sequences(main2_kinds.len(), n_o2, &mut so2);
                for o in &so {
                    let mut seqs = [0u8; 4];
                    let e_o: Vec<(Entry, Verdict)> = o
                        .iter()
                        .map(|&k| {
                            let (stamp, author, op, verdict) = main_kinds[k];
                            seqs[author as usize] += 1;
                            (Entry { stamp, author, seq: seqs[author as usize], op }, verdict)
                        })
                        .collect();
                    for r in &sr {
                        let own: Vec<Entry> = r
                            .iter()
                            .enumerate()
                            .map(|(i, &k)| {
                                let (stamp, op) = ret_kinds[k];
                                Entry { stamp, author: RETURNER, seq: i as u8 + 1, op }
                            })
                            .collect();
                        for o2 in &so2 {
                            let mut seqs2 = seqs;
                            let e_o2: Vec<Entry> = o2
                                .iter()
                                .map(|&k| {
                                    let (stamp, author, op) = main2_kinds[k];
                                    seqs2[author as usize] += 1;
                                    Entry { stamp, author, seq: seqs2[author as usize], op }
                                })
                                .collect();
                            // The stamps where a returner's entry and a main entry meet: the tie rank there is
                            // enumerated both ways (each subset of them); elsewhere it orders nothing. Main's
                            // entries past F_M never meet the returner's, which are stamped below it.
                            let shared: Vec<u8> = (0..F_M)
                                .filter(|&s| own.iter().any(|e| e.stamp == s) && e_o.iter().any(|(e, _)| e.stamp == s))
                                .collect();
                            let ties: Vec<u8> = (0u32..(1 << shared.len()))
                                .map(|bits| {
                                    shared
                                        .iter()
                                        .enumerate()
                                        .filter(|(i, _)| bits & (1 << i) != 0)
                                        .fold(0u8, |t, (_, s)| t | (1 << s))
                                })
                                .collect();
                            for received in 0u32..(1 << e_o.len()) {
                                let mut e_t = own.clone();
                                for (i, (e, _)) in e_o.iter().enumerate() {
                                    if received & (1 << i) != 0 {
                                        e_t.push(*e);
                                    }
                                }
                                // Witness bits over the returning candidates: its own entries, and received main
                                // entries main voided.
                                let cands: Vec<_> = e_t
                                    .iter()
                                    .filter(|e| {
                                        e.author == RETURNER
                                            || e_o.iter().any(|(x, v)| x.id() == e.id() && *v == Verdict::Late)
                                    })
                                    .map(Entry::id)
                                    .collect();
                                for wbits in 0u32..(1 << cands.len()) {
                                    let witnessed: Vec<_> = cands
                                        .iter()
                                        .enumerate()
                                        .filter(|(i, _)| wbits & (1 << i) != 0)
                                        .map(|(_, id)| *id)
                                        .collect();
                                    for &contact in &contacts {
                                        for &tie in &ties {
                                            if n % shards == shard {
                                                let input = Input {
                                                    e_o: e_o.clone(),
                                                    e_o2: e_o2.clone(),
                                                    e_t: e_t.clone(),
                                                    witnessed: witnessed.clone(),
                                                    contact,
                                                    tie,
                                                    reissues: vec![],
                                                    landing: None,
                                                    limit: p.limit,
                                                };
                                                emit(p, &input, &mut |i: &Input| f(n, i));
                                                if p.reissue
                                                    && let Some(x) = e_t.iter().find(|x| x.author == RETURNER)
                                                {
                                                    // Main re-issues it at the same stamp, under a fresh seq.
                                                    let r = Entry { seq: x.seq + 8, ..*x };
                                                    let mut again = input.clone();
                                                    again.e_o.push((r, Verdict::Valid));
                                                    again.reissues = vec![(r.id(), x.id())];
                                                    emit(p, &again, &mut |i: &Input| f(n, i));
                                                }
                                                if p.reissue
                                                    && let Some(x) = e_t.iter().find(|x| x.author == RETURNER).copied()
                                                {
                                                    // The ruled Admit case (property 5), the mirror of the above:
                                                    // main holds the returner's original x, applied or voided Late,
                                                    // and E_t brings back its re-issue, signed after the fence at a
                                                    // stamp at or above x's, under a fresh seq, witnessed or not.
                                                    for verdict in [Verdict::Valid, Verdict::Late] {
                                                        for stamp in (x.stamp..F_M).take(2) {
                                                            let r = Entry { stamp, seq: x.seq + 8, ..x };
                                                            let flips: &[u8] =
                                                                if shared.contains(&stamp) { &[0] } else { &[0, 1] };
                                                            for &flip in flips {
                                                                for wr in [false, true] {
                                                                    let mut again = input.clone();
                                                                    again.e_o.push((x, verdict));
                                                                    again.e_t.retain(|e| e.id() != x.id());
                                                                    again.e_t.push(r);
                                                                    again.witnessed.retain(|w| *w != x.id());
                                                                    if wr {
                                                                        again.witnessed.push(r.id());
                                                                    }
                                                                    again.tie ^= flip << stamp;
                                                                    again.reissues = vec![(r.id(), x.id())];
                                                                    emit(p, &again, &mut |i: &Input| f(n, i));
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            n += 1;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
