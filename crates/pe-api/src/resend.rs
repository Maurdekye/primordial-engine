//! The re-send backstop's work on one transaction (api.md 9.4): where its `ObjectRef`s and fields sit, what it
//! names, rewriting it to the entries now carrying earlier changes, the later-word rule, the precondition move and
//! the re-point follow-up. Pure functions over pe-world's payload; the state machine is in [`crate::changes`].
//!
//! - **Slots** are read from the schema when `apply` submits the change, so preparing a re-send on the simulation
//!   thread needs no schema. So are the objects each `Copy` takes, from the world it was resolved in: it carries only their mark.
//! - **The map** takes every object an earlier change created, and every version it wrote, from the entry that
//!   carried it before to the entry carrying it now: ids derive from the chain, the seq and the index k (api.md 4.3),
//!   versions from the entry and the op.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use pe_core::{ChainId, EntryRef, LineId, MemberKey, ObjectId};
use pe_seams::Version;
use pe_sim::{ComponentDesc, ComponentId, FieldKind};
use pe_world::edit::{Op, Precondition, Row, Target, Transaction, copied_mark};

/// The one-minute bound: automatic re-sends stop this long after the change's first submission (api.md 9.4;
/// coordinator (a)).
pub const BOUND: Duration = Duration::from_secs(60);

/// The wait before re-send number `n` (1 is the first, at once): 0.5 s, doubling to 16 s, then every 16 s [I].
pub fn backoff(n: u32) -> Duration {
    if n <= 1 { Duration::ZERO } else { Duration::from_millis(500u64 << (n - 2).min(5)) }
}

/// `RefSlot::row` for a `SetField`'s value.
pub const VALUE: u32 = u32::MAX;

/// Where one `ObjectRef` element sits: op `op`, its `row`-th row (or [`VALUE`]), at byte `at`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefSlot {
    pub op: u32,
    pub row: u32,
    pub at: u32,
    /// The field holding it, and which of the field's elements it is: a follow-up writes only that element
    /// (@design-reviewer's Low 1).
    pub field: u16,
    pub element: u32,
}

/// The bytes of one `ObjectRef` element.
const REF: usize = 16;

/// What pe-api reads of a transaction from the schema and the world at submission.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Slots {
    pub refs: Vec<RefSlot>,
    /// Per op: a `SetField`'s or `SetLink`'s field's place in its row (offset, length), to patch a later value into a
    /// whole row.
    pub field_at: Vec<Option<(u32, u32)>>,
    /// The objects a `Copy` takes, by its op: those its mark (`Copy.of`) was made of, in their order.
    pub copied: Vec<(u32, Vec<ObjectId>)>,
}

impl Slots {
    /// A rough size of what is copied, for the memory cap on kept transactions.
    pub fn bytes(&self) -> usize {
        self.copied.iter().map(|(_, ids)| ids.len() * size_of::<ObjectId>() + 32).sum()
    }
}

/// The slots of `tx` under `schema`. A component the schema doesn't know has none. `copied_with`: what a copy of an object takes
/// in the world `tx` was resolved in, at most so many (`WorldSnapshot::copied_with`).
pub fn slots<'a>(
    tx: &Transaction,
    schema: impl Iterator<Item = &'a ComponentDesc>,
    copied_with: impl Fn(ObjectId, usize) -> Vec<ObjectId>,
) -> Slots {
    let descs: HashMap<ComponentId, &ComponentDesc> = schema.map(|d| (d.id(), d)).collect();
    let mut s = Slots { refs: vec![], field_at: vec![None; tx.ops.len()], copied: vec![] };
    let row_refs = |s: &mut Slots, op: u32, ri: u32, row: &Row| {
        if let Some(d) = descs.get(&row.component) {
            for (fi, f) in d.fields().iter().enumerate().filter(|(_, f)| f.kind == FieldKind::ObjectRef) {
                for e in 0..f.count {
                    s.refs.push(RefSlot { op, row: ri, at: f.offset + 16 * e, field: fi as u16, element: e });
                }
            }
        }
    };
    for (i, op) in tx.ops.iter().enumerate() {
        let i = i as u32;
        match op {
            Op::Create { rows, .. } | Op::Bring { rows, .. } => {
                for (ri, r) in rows.iter().enumerate() {
                    row_refs(&mut s, i, ri as u32, r);
                }
            }
            Op::SetRow { row, .. } => row_refs(&mut s, i, 0, row),
            Op::SetField { component, field, .. } => {
                if let Some(f) = descs.get(component).and_then(|d| d.fields().get(usize::from(*field))) {
                    s.field_at[i as usize] = Some((f.offset, f.kind.size() * f.count));
                    if f.kind == FieldKind::ObjectRef {
                        for e in 0..f.count {
                            s.refs.push(RefSlot { op: i, row: VALUE, at: 16 * e, field: *field, element: e });
                        }
                    }
                }
            }
            // Its target is an operand of its own, read and rewritten with the op: no slot.
            Op::SetLink { component, field, .. } => {
                if let Some(f) = descs.get(component).and_then(|d| d.fields().get(usize::from(*field))) {
                    s.field_at[i as usize] = Some((f.offset, f.kind.size() * f.count));
                }
            }
            Op::Copy { source: Target::Existing(x), size, of, .. } => {
                let ids = copied_with(*x, *size as usize + 1);
                if copied_mark(&ids) == *of {
                    s.copied.push((i, ids));
                }
            }
            _ => {}
        }
    }
    s
}

/// An `ObjectRef` in row bytes: `hi`, then `lo`, each little-endian (world-model.md 3.2).
fn id_at(bytes: &[u8], at: usize) -> Option<ObjectId> {
    let b = bytes.get(at..at.checked_add(16)?)?;
    let hi = u64::from_le_bytes(b[..8].try_into().ok()?);
    let lo = u64::from_le_bytes(b[8..].try_into().ok()?);
    Some(ObjectId::from_u128((u128::from(hi) << 64) | u128::from(lo)))
}

fn put_id(bytes: &mut [u8], at: usize, id: ObjectId) {
    let v = id.to_u128();
    bytes[at..at + 8].copy_from_slice(&((v >> 64) as u64).to_le_bytes());
    bytes[at + 8..at + 16].copy_from_slice(&(v as u64).to_le_bytes());
}

/// The bytes a slot names, read-only.
fn slot_ref<'a>(ops: &'a [Op], s: &RefSlot) -> Option<&'a [u8]> {
    match (ops.get(s.op as usize)?, s.row) {
        (Op::SetField { value, .. }, VALUE) => Some(value),
        (Op::Create { rows, .. } | Op::Bring { rows, .. }, r) => rows.get(r as usize).map(|r| &r.bytes[..]),
        (Op::SetRow { row, .. }, 0) => Some(&row.bytes),
        _ => None,
    }
}

/// The bytes a slot names, if the op has them.
fn slot_bytes<'a>(ops: &'a mut [Op], s: &RefSlot) -> Option<&'a mut Vec<u8>> {
    match (ops.get_mut(s.op as usize)?, s.row) {
        (Op::SetField { value, .. }, VALUE) => Some(value),
        (Op::Create { rows, .. } | Op::Bring { rows, .. }, r) => rows.get_mut(r as usize).map(|r| &mut r.bytes),
        (Op::SetRow { row, .. }, 0) => Some(&mut row.bytes),
        _ => None,
    }
}

/// The `New` indices a transaction creates: each `Create`'s, and a `Copy`'s block.
pub fn new_indices(tx: &Transaction) -> impl Iterator<Item = u32> + '_ {
    tx.ops.iter().flat_map(|op| match op {
        Op::Create { new, .. } => *new..new.saturating_add(1),
        Op::Copy { new, size, .. } => *new..new.saturating_add(*size),
        _ => 0..0,
    })
}

/// A script commit, a registration, a removal or an attestation: never re-sent in M1 (api.md 9.4).
pub fn is_code(tx: &Transaction) -> bool {
    tx.ops.iter().any(|op| {
        matches!(
            op,
            Op::Register { .. }
                | Op::CommitScript { .. }
                | Op::CommitShader { .. }
                | Op::RemoveScript { .. }
                | Op::AttestBuild { .. }
                | Op::BuildFailed { .. }
        )
    })
}

/// A rough size, for the memory cap on kept transactions.
pub fn bytes(tx: &Transaction) -> usize {
    let op = |op: &Op| match op {
        Op::Create { rows, .. } | Op::Bring { rows, .. } => rows.iter().map(|r| r.bytes.len() + 24).sum(),
        Op::SetRow { row, .. } => row.bytes.len(),
        Op::SetField { value, .. } => value.len(),
        Op::CommitScript { archive, .. } | Op::CommitShader { archive, .. } => archive.len(),
        Op::Register { components, .. } => components.len() * 256,
        _ => 0,
    } + 48;
    tx.ops.iter().map(op).sum::<usize>() + tx.preconditions.len() * 80 + 128
}

/// One entry that carried a change: the original, or a re-send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Carrier {
    pub entry: EntryRef,
    pub chain: ChainId,
    pub seq: u64,
}

/// Objects and versions, from the entries that carried earlier changes to the entries carrying them now.
#[derive(Clone, Debug, Default)]
pub struct Map {
    pub ids: HashMap<ObjectId, ObjectId>,
    pub entries: HashMap<EntryRef, EntryRef>,
    /// For an entry whose ops sit at other places in the entry now carrying it (a re-send dropped some): each op's
    /// place there, `None` if it was dropped. Absent: the same places.
    pub ops: HashMap<EntryRef, Arc<[Option<u32>]>>,
}

impl Map {
    /// What `tx` created and wrote when `from` carried it is now `to`'s. `from_back`/`to_back`: each of that
    /// carrier's ops' place in `tx`, the original (`None` for the original itself); a version moves to the op's
    /// place in `to`, and one of an op `to` dropped stays as it was, never to exist (@design-reviewer's M1).
    pub fn carry(
        &mut self,
        (line, author, tx): (LineId, MemberKey, &Transaction),
        from: &Carrier,
        from_back: Option<&[u32]>,
        to: &Carrier,
        to_back: Option<&[u32]>,
    ) {
        if from.entry == to.entry {
            return;
        }
        self.entries.insert(from.entry, to.entry);
        let n = from_back.map_or(tx.ops.len(), |b| b.len());
        let place: Vec<Option<u32>> = (0..n)
            .map(|i| {
                let orig = from_back.map_or(i as u32, |b| b[i]);
                to_back.map_or(Some(orig), |b| b.iter().position(|&o| o == orig).map(|j| j as u32))
            })
            .collect();
        if place.iter().enumerate().any(|(i, j)| *j != Some(i as u32)) {
            self.ops.insert(from.entry, place.into());
        }
        for k in new_indices(tx) {
            self.ids.insert(
                ObjectId::created(line, author, from.chain, from.seq, k),
                ObjectId::created(line, author, to.chain, to.seq, k),
            );
        }
    }

    /// What `tx` created and wrote when `from` carried it, with nowhere to go yet (it waits to be re-sent): for
    /// finding what depends on it.
    pub fn name(&mut self, line: LineId, author: MemberKey, tx: &Transaction, from: &Carrier) {
        self.entries.insert(from.entry, from.entry);
        for k in new_indices(tx) {
            let id = ObjectId::created(line, author, from.chain, from.seq, k);
            self.ids.insert(id, id);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty() && self.entries.is_empty()
    }

    fn id(&self, o: ObjectId) -> ObjectId {
        self.ids.get(&o).copied().unwrap_or(o)
    }

    fn version(&self, v: Version) -> Version {
        let Some(&entry) = self.entries.get(&v.entry) else { return v };
        match self.ops.get(&v.entry).map(|p| p.get(v.op as usize).copied().flatten()) {
            None => Version { entry, op: v.op },
            Some(Some(op)) => Version { entry, op },
            // Its op was dropped: the author's own later change wrote there instead, so the version stays as it
            // was, and what names it is refused as stale (api.md 9.4).
            Some(None) => v,
        }
    }

    fn target(&self, t: Target) -> Target {
        match t {
            Target::Existing(o) => Target::Existing(self.id(o)),
            t => t,
        }
    }
}

/// How `tx` names what `m` maps: `Some(true)` in a target, a precondition, an `Undelete`, a script's base or what it copies;
/// `Some(false)` only in `ObjectRef` fields and as a `SetLink`'s target (a linked object isn't an edited one); `None`
/// not at all.
pub fn names(tx: &Transaction, slots: &Slots, m: &Map) -> Option<bool> {
    let id = |o: &ObjectId| m.ids.contains_key(o);
    let tgt = |t: &Target| matches!(t, Target::Existing(o) if id(o));
    let pre = tx.preconditions.iter().any(|p| match p {
        Precondition::Version { id: o, is, .. } | Precondition::ObjectVersion { id: o, is } => {
            id(o) || m.entries.contains_key(&is.entry)
        }
        Precondition::Exists(o)
        | Precondition::Absent(o)
        | Precondition::Content { id: o, .. }
        | Precondition::Children { id: o, .. } => id(o),
    });
    let op = tx.ops.iter().any(|op| match op {
        Op::Create { parent, .. } => tgt(parent),
        Op::Delete { id: t }
        | Op::SetRow { id: t, .. }
        | Op::SetField { id: t, .. }
        | Op::SetLink { id: t, .. }
        | Op::SetAsset { id: t, .. }
        | Op::RemoveRow { id: t, .. }
        | Op::SetFieldIn { id: t, .. }
        | Op::SetFieldMode { id: t, .. } => tgt(t),
        Op::RestoreFeed { id: o, .. } => id(o),
        Op::Reparent { id: t, parent, .. } => tgt(t) || tgt(parent),
        Op::Copy { source, parent, .. } => tgt(source) || tgt(parent),
        Op::Undelete { id: o } => id(o),
        Op::Bring { id: o, parent, .. } => id(o) || tgt(parent),
        Op::CommitScript { base, .. } | Op::CommitShader { base, .. } => {
            base.is_some_and(|b| m.entries.contains_key(&b.entry))
        }
        Op::RemoveScript { base, .. } => m.entries.contains_key(&base.entry),
        Op::Register { .. } | Op::AttestBuild { .. } | Op::BuildFailed { .. } | Op::SetCycleBreak { .. } => false,
    });
    if pre || op || slots.copied.iter().any(|(_, ids)| ids.iter().any(id)) {
        return Some(true);
    }
    let linked = tx.ops.iter().any(|op| matches!(op, Op::SetLink { to, .. } if tgt(to)));
    let held = || {
        slots.refs.iter().any(|s| slot_ref(&tx.ops, s).and_then(|b| id_at(b, s.at as usize)).is_some_and(|o| id(&o)))
    };
    (linked || held()).then_some(false)
}

/// `tx` rewritten through `m`: targets, preconditions, `Undelete`s, a script's base, `ObjectRef` fields and links, and the mark of
/// what it copies.
pub fn rewrite(tx: &Transaction, slots: &Slots, m: &Map) -> Transaction {
    let mut out = tx.clone();
    if m.is_empty() {
        return out;
    }
    for p in &mut out.preconditions {
        match p {
            Precondition::Version { id, is, .. } | Precondition::ObjectVersion { id, is } => {
                *id = m.id(*id);
                *is = m.version(*is);
            }
            Precondition::Exists(id)
            | Precondition::Absent(id)
            | Precondition::Content { id, .. }
            | Precondition::Children { id, .. } => *id = m.id(*id),
        }
    }
    for op in &mut out.ops {
        match op {
            Op::Create { parent, .. } => *parent = m.target(*parent),
            Op::Delete { id }
            | Op::SetRow { id, .. }
            | Op::SetField { id, .. }
            | Op::SetAsset { id, .. }
            | Op::RemoveRow { id, .. }
            | Op::SetFieldIn { id, .. }
            | Op::SetFieldMode { id, .. } => *id = m.target(*id),
            Op::SetLink { id, to, .. } => {
                *id = m.target(*id);
                *to = m.target(*to);
            }
            Op::RestoreFeed { .. } => {}
            Op::Reparent { id, parent, .. } => {
                *id = m.target(*id);
                *parent = m.target(*parent);
            }
            Op::Copy { source, parent, .. } => {
                *source = m.target(*source);
                *parent = m.target(*parent);
            }
            Op::Undelete { id } => *id = m.id(*id),
            Op::Bring { id, parent, .. } => {
                *id = m.id(*id);
                *parent = m.target(*parent);
            }
            Op::CommitScript { base, .. } | Op::CommitShader { base, .. } => *base = base.map(|b| m.version(b)),
            Op::RemoveScript { base, .. } => *base = m.version(*base),
            Op::Register { .. } | Op::AttestBuild { .. } | Op::BuildFailed { .. } | Op::SetCycleBreak { .. } => {}
        }
    }
    for s in &slots.refs {
        if let Some(b) = slot_bytes(&mut out.ops, s)
            && let Some(o) = id_at(b, s.at as usize)
            && let Some(n) = m.ids.get(&o)
        {
            put_id(b, s.at as usize, *n);
        }
    }
    for (i, ids) in &slots.copied {
        if ids.iter().any(|o| m.ids.contains_key(o))
            && let Some(Op::Copy { of, .. }) = out.ops.get_mut(*i as usize)
        {
            *of = copied_mark(&ids.iter().map(|o| m.id(*o)).collect::<Vec<_>>());
        }
    }
    out
}

/// A row: its object, component and instance.
type RowKey = (ObjectId, ComponentId, u16);
/// A field's newest later value, and its place (offset, length) in the row if the schema gave one.
type LaterField = Option<(Vec<u8>, (u32, u32))>;
/// A row's elements linked later, by field and element: what each links to, and its place in the row if the schema gave one.
type LaterLinks = BTreeMap<(u16, u32), (ObjectId, Option<usize>)>;

/// What this machine's later accepted API changes wrote, for the later-word rule (api.md 9.4; @design-reviewer's
/// M1). Added oldest first, so a field's newest value wins; a link set on its own (`SetLink`) counts for its element.
#[derive(Clone, Debug, Default)]
pub struct Later {
    /// Per row, each field set later: its newest value and its place in the row, if the schema gave one.
    fields: HashMap<RowKey, BTreeMap<u16, LaterField>>,
    /// Per row, each element of a field linked later, but not the whole field after it: what it links to, and the
    /// element's place in the row, if the schema gave one.
    links: HashMap<RowKey, LaterLinks>,
    rows: HashSet<(ObjectId, ComponentId, u16)>,
    removed: HashSet<(ObjectId, ComponentId, u16)>,
    gone: HashSet<ObjectId>,
    moved: HashSet<ObjectId>,
}

impl Later {
    /// `created(k)`: the id of `tx`'s own `New(k)`, in the entry carrying it now.
    pub fn add(&mut self, tx: &Transaction, slots: &Slots, created: impl Fn(u32) -> ObjectId) {
        for (i, op) in tx.ops.iter().enumerate() {
            match op {
                Op::SetField { id: Target::Existing(o), component, instance, field, value } => {
                    let at = slots.field_at.get(i).copied().flatten();
                    self.fields
                        .entry((*o, *component, *instance))
                        .or_default()
                        .insert(*field, at.map(|at| (value.clone(), at)));
                    if let Some(l) = self.links.get_mut(&(*o, *component, *instance)) {
                        l.retain(|(f, _), _| f != field);
                    }
                }
                Op::SetLink { id: Target::Existing(o), component, instance, field, element, to } => {
                    let k = (*o, *component, *instance);
                    let to = match to {
                        Target::Root => ObjectId::NONE,
                        Target::Existing(o) => *o,
                        Target::New(k) => created(*k),
                    };
                    let at = *element as usize * REF;
                    match self.fields.get_mut(&k).and_then(|f| f.get_mut(field)) {
                        // The whole field was set later too: its newest value has this link.
                        Some(Some((value, _))) if at + REF <= value.len() => put_id(value, at, to),
                        Some(_) => {}
                        None => {
                            let place = slots.field_at.get(i).copied().flatten().map(|(off, _)| off as usize + at);
                            self.links.entry(k).or_default().insert((*field, *element), (to, place));
                        }
                    }
                }
                Op::SetRow { id: Target::Existing(o), row } => {
                    self.rows.insert((*o, row.component, row.instance));
                }
                Op::RemoveRow { id: Target::Existing(o), component, instance, .. } => {
                    self.removed.insert((*o, *component, *instance));
                }
                Op::Delete { id: Target::Existing(o) } => {
                    self.gone.insert(*o);
                }
                Op::Reparent { id: Target::Existing(o), .. } => {
                    self.moved.insert(*o);
                }
                _ => {}
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
            && self.links.is_empty()
            && self.rows.is_empty()
            && self.removed.is_empty()
            && self.gone.is_empty()
            && self.moved.is_empty()
    }

    fn row_taken(&self, k: &(ObjectId, ComponentId, u16)) -> bool {
        self.rows.contains(k) || self.removed.contains(k) || self.gone.contains(&k.0)
    }

    /// `value` of field `field` of row `k` with the links set later in it; `None` if every element was.
    fn relinked(&self, k: &RowKey, field: u16, value: &[u8]) -> Option<Vec<u8>> {
        let mut value = value.to_vec();
        let mut set = 0;
        for (&(f, e), (to, _)) in self.links.get(k).into_iter().flatten() {
            let at = e as usize * REF;
            if f == field && at + REF <= value.len() {
                put_id(&mut value, at, *to);
                set += 1;
            }
        }
        (set == 0 || set * REF < value.len()).then_some(value)
    }
}

/// `tx` without the ops `later` overwrote, and each kept op's index in `tx`; a row written whole keeps the later
/// field values patched in. `None` if no op is left. Creates and copies are never dropped, so `New` targets still
/// resolve.
pub fn supersede(tx: &Transaction, later: &Later) -> Option<(Transaction, Vec<u32>)> {
    if later.is_empty() {
        return Some((tx.clone(), (0..tx.ops.len() as u32).collect()));
    }
    let mut ops = Vec::with_capacity(tx.ops.len());
    let mut back = Vec::with_capacity(tx.ops.len());
    for (i, op) in tx.ops.iter().enumerate() {
        let keep = match op {
            Op::SetField { id: Target::Existing(o), component, instance, field, value } => {
                let k = (*o, *component, *instance);
                let over = later.row_taken(&k) || later.fields.get(&k).is_some_and(|f| f.contains_key(field));
                let value = if over { None } else { later.relinked(&k, *field, value) };
                let (id, component, instance, field) = (Target::Existing(*o), *component, *instance, *field);
                value.map(|value| Op::SetField { id, component, instance, field, value })
            }
            Op::SetLink { id: Target::Existing(o), component, instance, field, element, .. } => {
                let k = (*o, *component, *instance);
                let over = later.row_taken(&k)
                    || later.fields.get(&k).is_some_and(|f| f.contains_key(field))
                    || later.links.get(&k).is_some_and(|l| l.contains_key(&(*field, *element)));
                (!over).then(|| op.clone())
            }
            Op::SetRow { id: Target::Existing(o), row } => {
                let k = (*o, row.component, row.instance);
                if later.row_taken(&k) {
                    None
                } else {
                    let mut row = row.clone();
                    for (at, len, v) in later
                        .fields
                        .get(&k)
                        .into_iter()
                        .flatten()
                        .filter_map(|(_, f)| f.as_ref().map(|(v, (at, len))| (*at as usize, *len as usize, v)))
                    {
                        if v.len() == len && at + len <= row.bytes.len() {
                            row.bytes[at..at + len].copy_from_slice(v);
                        }
                    }
                    for (to, at) in later.links.get(&k).into_iter().flat_map(|l| l.values()) {
                        if let Some(at) = at.filter(|at| at + REF <= row.bytes.len()) {
                            put_id(&mut row.bytes, at, *to);
                        }
                    }
                    Some(Op::SetRow { id: Target::Existing(*o), row })
                }
            }
            Op::RemoveRow { id: Target::Existing(o), component, instance, .. } => {
                let k = (*o, *component, *instance);
                let written = later.rows.contains(&k) || later.fields.contains_key(&k) || later.links.contains_key(&k);
                (!(written || later.gone.contains(o))).then(|| op.clone())
            }
            Op::Reparent { id: Target::Existing(o), .. } => {
                (!(later.moved.contains(o) || later.gone.contains(o))).then(|| op.clone())
            }
            Op::Delete { id: Target::Existing(o) } => (!later.gone.contains(o)).then(|| op.clone()),
            op => Some(op.clone()),
        };
        if let Some(op) = keep {
            ops.push(op);
            back.push(i as u32);
        }
    }
    if ops.is_empty() {
        return None;
    }
    // Only the inline bytes a kept op still refers to (world-model.md 3.4): pe-world refuses one no op introduces.
    let inline = tx.inline.iter().filter(|b| refers(&ops, b)).cloned().collect();
    Some((Transaction { ops, inline, ..tx.clone() }, back))
}

/// Whether any of `ops` writes a reference to `blob`: its 40 encoded bytes (hash, then length) inside a row or a
/// field value. Read without the registry: a byte run that only looks like the reference would need the blob's
/// 32-byte hash.
fn refers(ops: &[Op], blob: &[u8]) -> bool {
    let r = pe_world::BlobRef::of(blob);
    // The reference as a row holds it: the same Pod layout rows are read with.
    let needle = bytemuck::bytes_of(&r);
    let has = |bytes: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
    ops.iter().any(|op| match op {
        Op::Create { rows, .. } => rows.iter().any(|r| has(&r.bytes)),
        Op::SetRow { row, .. } => has(&row.bytes),
        Op::SetField { value, .. } => has(value),
        _ => false,
    })
}

/// Moves each object precondition whose object's newest version (`current`) was written by one of `mine` (this
/// machine's later accepted API changes) to that version (api.md 9.4; @design-reviewer's M1′). Row preconditions
/// (a plain `add`'s guard, api.md 5.3) stay as read: moving one would let a re-sent add overwrite a row added since.
pub fn move_preconditions(
    tx: &mut Transaction,
    current: impl Fn(ObjectId) -> Option<Version>,
    mine: &HashSet<EntryRef>,
) {
    for p in &mut tx.preconditions {
        if let Precondition::ObjectVersion { id, is } = p
            && let Some(v) = current(*id)
            && mine.contains(&v.entry)
        {
            *is = v;
        }
    }
}

/// The re-point follow-up for an accepted dependent (api.md 9.4): one `SetLink` for each link it stored that `m` maps,
/// in a row, a field or a `SetLink` of its own, on the objects as they now are (`created(k)`: the dependent's own `New`
/// ids), under its producer, through the later-word rule. `None` if nothing is left to re-point.
pub fn follow_up(
    tx: &Transaction,
    slots: &Slots,
    m: &Map,
    created: impl Fn(u32) -> ObjectId,
    later: &Later,
) -> Option<Transaction> {
    let at = |t: Target| match t {
        Target::Existing(o) => Some(Target::Existing(m.id(o))),
        Target::New(k) => Some(Target::Existing(created(k))),
        Target::Root => None,
    };
    let moved = |o: ObjectId| m.ids.get(&o).map(|n| Target::Existing(*n));
    let mut held = slots.refs.iter().peekable();
    let mut ops = vec![];
    for (i, op) in tx.ops.iter().enumerate() {
        // The links in this op's rows or value. Only an element that moved is written, so the follow-up overwrites
        // nothing else of the row, or of the field, that another member set since.
        while let Some(s) = held.next_if(|s| s.op as usize <= i) {
            let Some(to) = slot_ref(&tx.ops, s).and_then(|b| id_at(b, s.at as usize)).and_then(moved) else { continue };
            let row = match op {
                Op::SetField { id, component, instance, .. } => Some((*id, *component, *instance)),
                Op::SetRow { id, row } => Some((*id, row.component, row.instance)),
                Op::Create { new, rows, .. } => {
                    rows.get(s.row as usize).map(|r| (Target::New(*new), r.component, r.instance))
                }
                _ => None,
            };
            if let Some((id, component, instance)) = row
                && let Some(id) = at(id)
            {
                ops.push(Op::SetLink { id, component, instance, field: s.field, element: s.element, to });
            }
        }
        if let Op::SetLink { id, component, instance, field, element, to: Target::Existing(o) } = op
            && let (Some(id), Some(to)) = (at(*id), moved(*o))
        {
            let (component, instance, field, element) = (*component, *instance, *field, *element);
            ops.push(Op::SetLink { id, component, instance, field, element, to });
        }
    }
    if ops.is_empty() {
        return None;
    }
    let label = format!("Re-point after a re-send: {}", tx.label.as_deref().unwrap_or("a change"));
    let t = Transaction {
        inline: vec![],
        actor: tx.actor.clone(),
        label: Some(label),
        preconditions: vec![],
        ops,
        blobs: vec![],
    };
    supersede(&t, later).map(|(t, _)| t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_core::Hash;
    use pe_world::edit::Actor;

    const LINE: LineId = LineId(Hash([7; 32]));
    const ME: MemberKey = MemberKey([1; 32]);
    const C: ComponentId = ComponentId(5);

    fn tx(ops: Vec<Op>, preconditions: Vec<Precondition>) -> Transaction {
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions, ops, blobs: vec![] }
    }
    fn carrier(e: u8, seq: u64) -> Carrier {
        Carrier { entry: EntryRef(Hash([e; 32])), chain: ChainId(Hash([3; 32])), seq }
    }
    /// For a change that makes nothing.
    fn none(k: u32) -> ObjectId {
        panic!("New({k}) of a change that makes nothing")
    }
    fn bytes_of(id: ObjectId) -> Vec<u8> {
        let mut b = vec![0; 16];
        put_id(&mut b, 0, id);
        b
    }

    #[test]
    fn rewrite_moves_ids_versions_and_object_refs_to_the_new_carrier() {
        let (old, new) = (carrier(1, 4), carrier(2, 9));
        let a = tx(
            vec![Op::Copy { source: Target::Root, new: 0, parent: Target::Root, index: None, size: 2, of: 0 }],
            vec![],
        );
        let mut m = Map::default();
        m.carry((LINE, ME, &a), &old, None, &new, None);
        let x = |c: &Carrier, k| ObjectId::created(LINE, ME, c.chain, c.seq, k);
        let mut row = vec![0u8; 24];
        row[8..24].copy_from_slice(&bytes_of(x(&old, 1)));
        let b = tx(
            vec![
                Op::SetRow { id: Target::Existing(x(&old, 0)), row: Row { component: C, instance: 0, bytes: row } },
                Op::Reparent {
                    id: Target::Existing(x(&old, 1)),
                    parent: Target::New(0),
                    index: None,
                    keep_world: true,
                },
            ],
            vec![Precondition::ObjectVersion { id: x(&old, 0), is: Version { entry: old.entry, op: 0 } }],
        );
        let slots = Slots { refs: vec![RefSlot { op: 0, row: 0, at: 8, field: 1, element: 0 }], ..Default::default() };
        assert_eq!(names(&b, &slots, &m), Some(true));
        let r = rewrite(&b, &slots, &m);
        let Op::SetRow { id, row } = &r.ops[0] else { panic!() };
        assert_eq!((*id, id_at(&row.bytes, 8)), (Target::Existing(x(&new, 0)), Some(x(&new, 1))));
        assert!(
            matches!(r.ops[1], Op::Reparent { id: Target::Existing(i), parent: Target::New(0), .. } if i == x(&new, 1))
        );
        assert_eq!(
            r.preconditions,
            vec![Precondition::ObjectVersion { id: x(&new, 0), is: Version { entry: new.entry, op: 0 } }]
        );
        // Only an ObjectRef names it: a weak dependency.
        let only_ref = tx(
            vec![Op::SetRow {
                id: Target::Root,
                row: Row {
                    component: C,
                    instance: 0,
                    bytes: {
                        let mut b = vec![0u8; 24];
                        b[8..24].copy_from_slice(&bytes_of(x(&old, 0)));
                        b
                    },
                },
            }],
            vec![],
        );
        assert_eq!(names(&only_ref, &slots, &m), Some(false));
        assert_eq!(names(&tx(vec![], vec![]), &slots, &m), None);
    }

    /// A box made by a change that is sent again gets another id, and so does a cup it put on a table that was there before. A
    /// change after it that copies the box, or the table with the cup, names what it copies by a mark: that is made anew from
    /// the ids they have now, in the same order. The second one names the cup nowhere else, and still waits for it. Red with the
    /// mark left as it was, and with only a copy's source looked at.
    #[test]
    fn a_copy_of_what_was_sent_again_means_the_same_things() {
        let (old, new) = (carrier(1, 4), carrier(2, 9));
        let a = tx(vec![Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![] }], vec![]);
        let mut m = Map::default();
        m.carry((LINE, ME, &a), &old, None, &new, None);
        let x = |c: &Carrier| ObjectId::created(LINE, ME, c.chain, c.seq, 0);
        let [table, plate, chair] = [11, 12, 13].map(ObjectId::from_u128);
        let copy = |ids: &[ObjectId]| {
            let (source, size) = (Target::Existing(ids[0]), ids.len() as u32);
            Op::Copy { source, new: 0, parent: Target::Root, index: None, size, of: copied_mark(ids) }
        };
        let again = |ids: &[ObjectId], now: &[ObjectId], how: Option<bool>| {
            let b = tx(vec![link(chair, 1, 0, Target::Root), copy(ids)], vec![]);
            let slots = slots(&b, [].into_iter(), |top, most| {
                assert_eq!(top, ids[0]);
                ids.iter().copied().take(most).collect()
            });
            assert_eq!(slots.copied, [(1, ids.to_vec())]);
            assert_eq!(names(&b, &slots, &m), how);
            assert_eq!(rewrite(&b, &slots, &m).ops, [b.ops[0].clone(), copy(now)]);
        };
        again(&[x(&old)], &[x(&new)], Some(true));
        again(&[table, x(&old), plate], &[table, x(&new), plate], Some(true));
        again(&[table, plate], &[table, plate], None);
        // What is there has changed since the copy was made out: it is refused as it is.
        let b = tx(vec![copy(&[table, plate])], vec![]);
        assert_eq!(slots(&b, [].into_iter(), |_, _| vec![table, plate, chair]).copied, []);
    }

    #[test]
    fn a_later_field_is_patched_into_a_whole_row_and_preconditions_move_only_to_the_authors_version() {
        let o = ObjectId::from_u128(42);
        let later_tx = tx(
            vec![Op::SetField { id: Target::Existing(o), component: C, instance: 0, field: 1, value: vec![7; 4] }],
            vec![],
        );
        let mut later = Later::default();
        later.add(&later_tx, &Slots { field_at: vec![Some((4, 4))], ..Default::default() }, none);
        let row = Row { component: C, instance: 0, bytes: vec![1; 12] };
        let a = tx(
            vec![Op::SetRow { id: Target::Existing(o), row }],
            vec![Precondition::ObjectVersion { id: o, is: Version { entry: EntryRef(Hash([1; 32])), op: 0 } }],
        );
        let (mut t, back) = supersede(&a, &later).unwrap();
        let Op::SetRow { row, .. } = &t.ops[0] else { panic!() };
        assert_eq!((row.bytes.clone(), back), ([vec![1; 4], vec![7; 4], vec![1; 4]].concat(), vec![0]));
        let mine_v = Version { entry: EntryRef(Hash([9; 32])), op: 0 };
        let theirs = Version { entry: EntryRef(Hash([8; 32])), op: 0 };
        let mine: HashSet<EntryRef> = [mine_v.entry].into();
        let mut u = t.clone();
        move_preconditions(&mut u, |_| Some(theirs), &mine);
        assert_eq!(u.preconditions, a.preconditions, "another member's write still refuses it");
        move_preconditions(&mut t, |_| Some(mine_v), &mine);
        assert_eq!(t.preconditions, vec![Precondition::ObjectVersion { id: o, is: mine_v }]);
    }

    /// A superseded re-send keeps exactly the inline bytes its kept ops refer to (world-model.md 3.4; @design-reviewer's
    /// Low on 0b974117): a dropped op's name goes, a kept op's and a create's stay, in pe-world's one encoding.
    #[test]
    fn a_superseded_re_send_keeps_only_the_names_its_kept_ops_write() {
        let name_row = |text: &[u8]| Row {
            component: C,
            instance: 0,
            bytes: [vec![0; 8], bytemuck::bytes_of(&pe_world::BlobRef::of(text)).to_vec()].concat(),
        };
        let (o1, o2) = (ObjectId::from_u128(41), ObjectId::from_u128(42));
        let mut a = tx(
            vec![
                Op::SetRow { id: Target::Existing(o1), row: name_row(b"Alpha") },
                Op::SetRow { id: Target::Existing(o2), row: name_row(b"Beta") },
                Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![name_row(b"Gamma")] },
            ],
            vec![],
        );
        a.inline = crate::edit::inline_of(&[b"Alpha".to_vec(), b"Beta".to_vec(), b"Gamma".to_vec()]);
        let mut later = Later::default();
        later.add(&tx(vec![Op::Delete { id: Target::Existing(o1) }], vec![]), &Slots::default(), none);
        let (t, back) = supersede(&a, &later).unwrap();
        assert_eq!(back, vec![1, 2]);
        assert_eq!(t.inline, crate::edit::inline_of(&[b"Beta".to_vec(), b"Gamma".to_vec()]));
        assert!(pe_world::inline::canonical(&t.inline));
        // Nothing dropped: every name stays.
        assert_eq!(supersede(&a, &Later::default()).unwrap().0.inline, a.inline);
    }

    #[test]
    fn a_follow_up_writes_only_the_links_that_moved() {
        let (old, new) = (carrier(1, 4), carrier(2, 9));
        let a = tx(vec![Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![] }], vec![]);
        let mut m = Map::default();
        m.carry((LINE, ME, &a), &old, None, &new, None);
        let x = |c: &Carrier| ObjectId::created(LINE, ME, c.chain, c.seq, 0);
        let lamp = ObjectId::from_u128(11);
        // A row: field 0 (8 bytes, not a reference), field 1 two references, the first to the re-sent object.
        let mut bytes = vec![7u8; 40];
        bytes[8..24].copy_from_slice(&bytes_of(x(&old)));
        bytes[24..40].copy_from_slice(&bytes_of(lamp));
        let d =
            tx(vec![Op::SetRow { id: Target::Existing(lamp), row: Row { component: C, instance: 2, bytes } }], vec![]);
        let slots = Slots {
            refs: vec![
                RefSlot { op: 0, row: 0, at: 8, field: 1, element: 0 },
                RefSlot { op: 0, row: 0, at: 24, field: 1, element: 1 },
            ],
            ..Default::default()
        };
        let f = follow_up(&d, &slots, &m, |_| lamp, &Later::default()).expect("a follow-up");
        assert_eq!(
            f.ops,
            vec![Op::SetLink {
                id: Target::Existing(lamp),
                component: C,
                instance: 2,
                field: 1,
                element: 0,
                to: Target::Existing(x(&new))
            }]
        );
    }

    fn link(o: ObjectId, field: u16, element: u32, to: Target) -> Op {
        Op::SetLink { id: Target::Existing(o), component: C, instance: 0, field, element, to }
    }

    /// A `SetLink`'s target is a weak dependency, its object a strong one; both are rewritten, and a target this change
    /// makes stays "this change's number k". Its follow-up points only what moved.
    #[test]
    fn a_link_to_a_re_sent_object_moves_with_it() {
        let (old, new) = (carrier(1, 4), carrier(2, 9));
        let a = tx(vec![Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![] }], vec![]);
        let mut m = Map::default();
        m.carry((LINE, ME, &a), &old, None, &new, None);
        let x = |c: &Carrier| ObjectId::created(LINE, ME, c.chain, c.seq, 0);
        let (lamp, cup, made) = (ObjectId::from_u128(11), ObjectId::from_u128(12), ObjectId::from_u128(13));
        let at = |o| Target::Existing(o);
        let s = Slots::default();
        assert_eq!(names(&tx(vec![link(lamp, 1, 0, at(x(&old)))], vec![]), &s, &m), Some(false), "linked, not edited");
        assert_eq!(names(&tx(vec![link(x(&old), 1, 0, at(lamp))], vec![]), &s, &m), Some(true));
        assert_eq!(names(&tx(vec![link(lamp, 1, 0, Target::New(0))], vec![]), &s, &m), None);
        let d = tx(
            vec![
                link(lamp, 1, 0, at(x(&old))),
                link(lamp, 1, 1, at(cup)),
                link(lamp, 2, 0, Target::New(0)),
                Op::SetLink { id: Target::New(0), component: C, instance: 0, field: 3, element: 0, to: at(x(&old)) },
            ],
            vec![],
        );
        let r = rewrite(&d, &s, &m);
        assert_eq!(r.ops[..3], [link(lamp, 1, 0, at(x(&new))), d.ops[1].clone(), d.ops[2].clone()]);
        let f = follow_up(&d, &s, &m, |_| made, &Later::default()).expect("a follow-up");
        assert_eq!(f.ops, vec![link(lamp, 1, 0, at(x(&new))), link(made, 3, 0, at(x(&new)))]);
        // The author linked the lamp elsewhere since: only the new object's link is left to move.
        let mut later = Later::default();
        later.add(&tx(vec![link(lamp, 1, 0, Target::Root)], vec![]), &s, none);
        let f = follow_up(&d, &s, &m, |_| made, &later).expect("a follow-up");
        assert_eq!(f.ops, vec![link(made, 3, 0, at(x(&new)))]);
    }

    /// The later-word rule for links: one element set later keeps the others of an earlier write, of the field or of
    /// the row; a later whole field, row or removal takes an earlier link with it.
    #[test]
    fn a_later_link_wins_for_its_element_only() {
        let o = ObjectId::from_u128(42);
        let [p, q, r, made] = [1u128, 2, 3, 4].map(ObjectId::from_u128);
        let pair = |a, b| [bytes_of(a), bytes_of(b)].concat();
        let set = |value| Op::SetField { id: Target::Existing(o), component: C, instance: 0, field: 1, value };
        let after = |ops: Vec<Op>| {
            let mut l = Later::default();
            let field_at = vec![Some((8, 32)); ops.len()];
            l.add(&tx(ops, vec![]), &Slots { field_at, ..Default::default() }, |_| made);
            l
        };
        let left = |op: Op, l: &Later| supersede(&tx(vec![op], vec![]), l).map(|(t, _)| t.ops);
        let one = after(vec![link(o, 1, 1, Target::New(0))]);
        assert_eq!(left(set(pair(p, q)), &one), Some(vec![set(pair(p, made))]));
        assert_eq!(left(link(o, 1, 1, Target::Existing(r)), &one), None);
        let other = link(o, 1, 0, Target::Existing(r));
        assert_eq!(left(other.clone(), &one), Some(vec![other.clone()]));
        let row = |bytes| Op::SetRow { id: Target::Existing(o), row: Row { component: C, instance: 0, bytes } };
        assert_eq!(
            left(row([vec![7; 8], pair(p, q)].concat()), &one),
            Some(vec![row([vec![7; 8], pair(p, made)].concat())])
        );
        let remove = Op::RemoveRow { id: Target::Existing(o), component: C, instance: 0, tag: 0 };
        assert_eq!(left(remove.clone(), &one), None, "the row was written later");
        // Both elements: nothing of the field is left. A whole field set later holds the links set in it after that.
        let both = after(vec![link(o, 1, 1, Target::Root), link(o, 1, 0, Target::Existing(r))]);
        assert_eq!(left(set(pair(p, q)), &both), None);
        let whole = after(vec![link(o, 1, 0, Target::Existing(r)), set(pair(p, q)), link(o, 1, 1, Target::Root)]);
        assert_eq!(left(other.clone(), &whole), None);
        assert_eq!(left(row(vec![7; 40]), &whole), Some(vec![row([vec![7; 8], pair(p, ObjectId::NONE)].concat())]));
        assert_eq!(left(other, &after(vec![remove])), None);
    }

    #[test]
    fn backoff_starts_at_once_and_settles_at_sixteen_seconds() {
        let ms: Vec<u128> = (1..=9).map(|n| backoff(n).as_millis()).collect();
        assert_eq!(ms, vec![0, 500, 1_000, 2_000, 4_000, 8_000, 16_000, 16_000, 16_000]);
    }
}
