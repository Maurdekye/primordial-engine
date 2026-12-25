//! Resolving a transaction against its base snapshot (api.md 5.3, 9.2 step 2): what the author's machine does before
//! anything is signed, so the entry carries only explicit, deterministic edits.
//!
//! - Ids and paths resolve to one object (`not_found`, `ambiguous`); `$ref`s to the transaction's new objects, in
//!   pe-world's `New(k)` numbering (world-model.md 7.1: a `Copy` of an n-object subtree reserves n indices).
//! - A `where` selector expands into one op per object, with a required `max`; such ops are plain writes.
//! - Every op that changes an existing object gets an `ObjectVersion` precondition on it: its explicit `if_version`,
//!   else the version this connection last saw, else its version at the base (api.md 4.2); `"any"` gives none. An
//!   explicit version replaces a default; two different explicit versions for one object are refused. A parent an
//!   op attaches to (`create`, `reparent`, `duplicate`) gets none: pe-world's own rules decide (world-model.md 7.5
//!   orphaning, the cycle check, protections; coordinator).
//! - Limits: at most 4,096 input ops and 4,096 ops once expanded (api.md 9.3), 65,536 new objects, and a budget of
//!   objects examined by `where` selectors, each refused as `too_large`. The op count here is of these resolved ops;
//!   pe-world counts its own ops (a `set` of k fields is k of them) and its check at apply is the authoritative one.
//!
//! Field values pass through as JSON: pe-app's adapter parses them against the schema and converts positions with
//! pe-world's own transform calls, so query and apply share one definition. It must convert each op against the
//! state as it stands at that op (pe-world's pure apply, op by op), not against the base: a frame may be a `$ref`
//! the base lacks, and an earlier reparent in the same change moves a parent frame. The same holds for the
//! root-position check after an in-change reparent.
//!
//! Not yet: `code` on an existing script. api.md 7 names a script by its asset id, with the script's source
//! version (`CommitScript.base`) as its precondition; the snapshot port has no script lookup yet, so such an `id`
//! is `not_found` today. That comes with the logic increment.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use pe_seams::world_api::{
    ComponentValues, Json, Keep, ObjRef, ObjectBrief, ObjectId, Op, Partial, Refusal, RefusalCode, Target, Transaction,
    Version,
};
use serde_json::json;

use crate::ports::{LinkOn, Snapshot};
use crate::query::{Budget, EXAMINE_MAX, Named, resolve_in, select_told};
use crate::reach::Is;

/// pe-world's per-transaction op limit (world-model.md 7.1).
pub const OPS_MAX: usize = pe_world::edit::MAX_OPS;
/// The most objects one change may create, counting every object a copy or a template brings (@chunks-reviewer's
/// M1). Checked before anything is reserved. pe-world owns this bound (coordinator); this is its
/// constant.
pub const NEW_MAX: u32 = pe_world::edit::MAX_NEW_OBJECTS as u32;
/// pe-world's label limit, in bytes.
pub const LABEL_MAX: usize = 200;
/// A `duplicate`'s most copies of each source (api.md 5.3); the change's own limits (new objects, edits) still apply.
pub const DUPLICATE_COUNT_MAX: u32 = 1000;

/// An object an op acts on: one that exists, or the transaction's k-th new object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Obj {
    Existing(ObjectId),
    New(u32),
}

/// One explicit edit, one-to-one with pe-world's ops (the adapter maps them; a `Create` from a template becomes a
/// `Copy` plus its sets).
#[derive(Clone, Debug, PartialEq)]
pub enum ROp {
    Create {
        new: u32,
        /// The objects it makes: 1, or a template's subtree (pe-world's `Copy.size`).
        size: u32,
        parent: Obj,
        name: String,
        template: Option<ObjectId>,
        components: ComponentValues,
    },
    /// New objects from content (api.md 5.3.1a): one pe-world `Create` per item, the first under `parent`, the rest
    /// under their own parents among the new objects `new..new + size`.
    Insert {
        new: u32,
        size: u32,
        /// `None`: the top is a new root.
        parent: Option<Obj>,
        content: std::sync::Arc<pe_world::content::Content>,
        components: ComponentValues,
    },
    /// `Component.field` -> value.
    Set {
        target: Obj,
        fields: BTreeMap<String, Json>,
    },
    Add {
        target: Obj,
        component: String,
        fields: BTreeMap<String, Json>,
        /// Replace the component if the object already has it (api.md 5.3).
        replace: bool,
    },
    Remove {
        target: Obj,
        component: String,
    },
    Reparent {
        target: Obj,
        parent: Obj,
        index: Option<u32>,
        keep_world: bool,
    },
    Copy {
        source: Obj,
        new: u32,
        parent: Obj,
        /// How many objects it makes ([`Snapshot::copied_with`]) as resolved (pe-world refuses a mismatch as `Stale` with
        /// `OWN_CHECK`).
        size: u32,
        /// Which they are, in their order ([`pe_world::edit::copied_mark`]), so that a number names the object that was meant.
        /// 0 for a source that the change makes itself.
        of: u128,
    },
    /// Points a link of an object that this change copied at another one that it copied with it.
    Link {
        target: Obj,
        link: LinkOn,
        to: Obj,
    },
    Delete {
        target: Obj,
    },
    /// A commit of a script's source (api.md 7); its `attach` follows as [`ROp::Tag`]s.
    Code {
        script: Script,
        /// The caller's precondition on the script's current version, else the current one.
        if_version: Option<Version>,
        source: String,
        /// The caller agreed that the commit may turn a shared script local (logic.md 7.1 point 5).
        confirm_local: bool,
    },
    /// A commit of a player's shader (api.md 7).
    Shader {
        script: Script,
        if_version: Option<Version>,
        name: Option<String>,
        source: String,
    },
    /// Add (`on`) or remove a script's tag on one object (api.md 7's attach and detach).
    Tag {
        script: Script,
        target: Obj,
        on: bool,
    },
    /// Take a script and all its data out of the domain (api.md 7), alone in its change. Only a dry run leaves out
    /// `if_version`.
    RemoveScript {
        script: [u8; 32],
        if_version: Option<Version>,
    },
}

/// A script named by an op: one this change commits first (`New(k)`, k its index among the change's new scripts,
/// apart from new objects'), or an existing asset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Script {
    New(u32),
    Existing([u8; 32]),
}

/// A script's id as the API writes it, `"a:<64 hex>"` (api.md 7).
pub fn asset_text(a: &[u8; 32]) -> String {
    let mut s = String::with_capacity(66);
    s.push_str("a:");
    for b in a {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// The inverse of [`asset_text`].
pub fn parse_asset(s: &str) -> Option<[u8; 32]> {
    let h = s.strip_prefix("a:")?;
    if h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
        return None;
    }
    let mut a = [0u8; 32];
    for (i, x) in a.iter_mut().enumerate() {
        *x = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(a)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    pub label: String,
    pub ops: Vec<ROp>,
    /// `ObjectVersion` preconditions, one per object, in first-use order.
    pub preconditions: Vec<(ObjectId, Version)>,
    /// The objects a `delete` names, but for plain writes: each goes only with the children its author knows of, whose mark
    /// is filled in from what this connection saw ([`crate::children`]).
    pub deletes: Vec<(ObjectId, u128)>,
    /// `$ref` -> its new index.
    pub refs: BTreeMap<String, u32>,
    /// A new script's `$ref` -> its index among the change's new scripts (pe-world's `AssetTarget::New`).
    pub script_refs: BTreeMap<String, u32>,
    /// How many new indices the transaction uses.
    pub new_count: u32,
    /// Objects written (api.md's `count`).
    pub count: u64,
    /// For each op in `ops`, the index of the transaction's op it came from (a `where` expands one into many).
    pub op_of: Vec<u32>,
    /// Set when what it names may be more than what is here ([`crate::reach`]).
    pub partial: Option<Partial>,
}

fn refusal(code: RefusalCode, op: usize, message: impl Into<String>) -> Box<Refusal> {
    let mut f = whole(code, message);
    f.op = Some(op as u32);
    f
}

/// A refusal of the whole change, naming no op.
fn whole(code: RefusalCode, message: impl Into<String>) -> Box<Refusal> {
    Box::new(Refusal {
        code,
        message: message.into(),
        op: None,
        object: None,
        field: None,
        read: None,
        now: None,
        winner: None,
        next: None,
        details: None,
    })
}

/// An existing script's id, `"a:<64 hex>"`.
pub(crate) fn script_id(op: usize, r: &str) -> Result<[u8; 32], Box<Refusal>> {
    parse_asset(r).ok_or_else(|| {
        refusal(
            RefusalCode::Invalid,
            op,
            format!("{r:?} isn't a script id: a script is named \"a:<64 hex>\", or a $name this change creates."),
        )
    })
}

fn too_much_examined(op: usize) -> Box<Refusal> {
    let mut f = refusal(
        RefusalCode::TooLarge,
        op,
        format!("The change's paths and selectors visit more than {EXAMINE_MAX} objects; narrow them (an id, under)."),
    );
    f.details = Some(json!({ "limit": EXAMINE_MAX }));
    f
}

fn too_many_new(op: usize) -> Box<Refusal> {
    let mut f = refusal(RefusalCode::TooLarge, op, format!("The change creates more than {NEW_MAX} objects."));
    f.details = Some(json!({ "limit": NEW_MAX }));
    f
}

/// One `Copy` of what a duplicate takes.
struct Piece {
    source: Obj,
    size: u32,
    of: u128,
    /// What it goes below: a piece before it, and which of that one's objects, by the order of the copies. The first one goes
    /// where the duplicate does.
    under: Option<(usize, u32)>,
}

/// What a duplicate of one object takes: the object with its parts, and each loose thing on it by itself
/// ([`Ctx::pieces_of`]).
#[derive(Default)]
struct Pieces {
    all: Vec<Piece>,
    /// The links from one piece to another, each end by its piece and which of that one's objects. The world points those
    /// within a piece at the copies.
    #[allow(clippy::type_complexity)]
    links: Vec<((usize, u32), LinkOn, (usize, u32))>,
    /// Each object that is copied: its piece, and which one of that it is. Empty for a source that the change makes itself.
    at: BTreeMap<ObjectId, (usize, u32)>,
    said: Vec<String>,
}

struct Ctx<'a> {
    snap: &'a dyn Snapshot,
    seen: &'a dyn Fn(ObjectId) -> Option<Version>,
    refs: BTreeMap<String, u32>,
    /// The parent of each new object, for sizing a `Copy` of a new object's subtree.
    new_parent: Vec<Obj>,
    next_new: u32,
    /// Preconditions in first-use order, each marked explicit or default (M1).
    pre: Vec<(ObjectId, Version, bool)>,
    ops: Vec<ROp>,
    op_of: Vec<u32>,
    count: u64,
    /// New scripts' `$ref`s, apart from new objects' (Low 7).
    scripts: BTreeMap<String, u32>,
    /// `where` results by selector, within this change (M3).
    selected: BTreeMap<String, Vec<ObjectId>>,
    /// Every object any walk of this change visits: selectors, paths in ids, parents, attachments, templates (M3).
    budget: Budget,
    /// How what the change names by `where`, or as a group's members, stands.
    is: Is,
    /// What a delete of a group did, for the outcome.
    said: Vec<String>,
    /// Objects whose children an earlier op grew (create, copy into them).
    grown: BTreeSet<Obj>,
    /// Objects whose children an earlier op moved or removed (reparent in or out, delete). Moving or deleting the
    /// source itself doesn't change its size (a deleted source is refused by pe-world as gone).
    moved: BTreeSet<Obj>,
    /// Objects on which an earlier op wrote a link.
    relinked: BTreeSet<Obj>,
    /// Objects on which an earlier op changed something that decides what comes along with what ([`decides_parts`]).
    reshaped: BTreeSet<Obj>,
    /// An earlier op commits a script, whose components the domain renames with that.
    coded: bool,
    /// Parents changed by an earlier reparent of an existing object.
    reparented: BTreeMap<ObjectId, Obj>,
}

impl Ctx<'_> {
    /// The script or shader that op `i` commits to. One commit per change: pe-world takes one per entry (world-model.md
    /// 7.9).
    fn commits(&mut self, i: usize, id: &pe_seams::world_api::ScriptRef) -> Result<Script, Box<Refusal>> {
        if self.ops.iter().any(|o| matches!(o, ROp::Code { .. } | ROp::Shader { .. })) {
            return Err(refusal(RefusalCode::Invalid, i, "A change commits at most one script or shader; split it."));
        }
        if !id.0.starts_with('$') {
            return Ok(Script::Existing(script_id(i, &id.0)?));
        }
        // A new one: a $ref this op introduces; its id is derived from the entry (api.md 7).
        if id.0.len() < 2 || self.refs.contains_key(&id.0) || self.scripts.contains_key(&id.0) {
            return Err(refusal(RefusalCode::InChange, i, format!("{} is already used in this change.", id.0)));
        }
        let k = self.scripts.len() as u32;
        self.scripts.insert(id.0.clone(), k);
        Ok(Script::New(k))
    }

    fn obj(&self, i: usize, r: &ObjRef) -> Result<Obj, Box<Refusal>> {
        if let Some(name) = r.0.strip_prefix('$') {
            if self.scripts.contains_key(&r.0) {
                return Err(refusal(
                    RefusalCode::Invalid,
                    i,
                    format!("${name} is a script this change creates, not an object."),
                ));
            }
            let k = *self.refs.get(&r.0).ok_or_else(|| {
                refusal(
                    RefusalCode::InChange,
                    i,
                    format!("Op {i} refers to ${name}, which this change doesn't create before it."),
                )
            })?;
            return Ok(Obj::New(k));
        }
        let named = resolve_in(self.snap, r, &self.budget);
        if self.budget.over() {
            return Err(too_much_examined(i));
        }
        match named {
            Named::One(id) => Ok(Obj::Existing(id)),
            Named::None => Err(match self.snap.reach().filter(|_| !self.budget.missed().is_empty()) {
                None => refusal(RefusalCode::NotFound, i, format!("{:?} names no object.", r.0)),
                Some(reach) => {
                    let (code, message, next) = crate::reach::refused(reach, r);
                    let mut f = refusal(code, i, message);
                    f.object = ObjectId::parse(&r.0).map(|id| ObjectBrief { id, name: String::new() });
                    f.next = next;
                    f
                }
            }),
            Named::Me => {
                Err(refusal(RefusalCode::Invalid, i, "\"me\" is a frame for positions, not an object you can edit."))
            }
            Named::Many(ids) => {
                let mut f =
                    refusal(RefusalCode::Ambiguous, i, format!("{:?} names {} objects; use an id.", r.0, ids.len()));
                f.details =
                    Some(json!({ "matches": ids.iter().take(10).map(|id| id.to_string()).collect::<Vec<_>>() }));
                Err(f)
            }
        }
    }

    /// Records the precondition for an existing object op `i` changes, named by id. An explicit version replaces a
    /// default one; a second, different explicit version for the same object is refused (design-reviewer M1).
    fn precondition(&mut self, i: usize, id: ObjectId, explicit: Option<&Version>) -> Result<(), Box<Refusal>> {
        let at = self.pre.iter().position(|(x, _, _)| *x == id);
        match explicit {
            Some(v) if v.is_any() => {}
            Some(v) => match at {
                Some(j) if self.pre[j].2 && self.pre[j].1 != *v => {
                    let mut f = refusal(
                        RefusalCode::Invalid,
                        i,
                        format!(
                            "Op {i} expects version {:?} of this object, but an earlier op expects {:?}.",
                            v.0, self.pre[j].1.0
                        ),
                    );
                    f.object = self.snap.info(id).map(|o| ObjectBrief { id, name: o.name });
                    return Err(f);
                }
                Some(j) => self.pre[j] = (id, v.clone(), true),
                None => self.pre.push((id, v.clone(), true)),
            },
            None => {
                if at.is_none()
                    && let Some(v) = (self.seen)(id).or_else(|| self.snap.info(id).map(|o| o.version))
                {
                    self.pre.push((id, v, false));
                }
            }
        }
        Ok(())
    }

    /// `where` results, memoised per selector within the change, against a budget of objects examined (M3).
    fn select(
        &mut self,
        i: usize,
        s: &pe_seams::world_api::Selector,
        disabled: bool,
    ) -> Result<Vec<ObjectId>, Box<Refusal>> {
        // A selector always serialises; if one ever didn't, it is simply not memoised.
        let key = serde_json::to_string(&(s, disabled)).ok();
        if let Some(ids) = key.as_ref().and_then(|k| self.selected.get(k)) {
            return Ok(ids.clone());
        }
        let (ids, is) = select_told(self.snap, s, disabled, &self.budget);
        self.is = self.is.max(is);
        if self.budget.over() {
            return Err(too_much_examined(i));
        }
        if let Some(k) = key {
            self.selected.insert(k, ids.clone());
        }
        Ok(ids)
    }

    /// Whether `o` would go off or come on with an `Active` that has this `on` (`None`: the default). One that only lists other
    /// components reaches nothing below it.
    fn switches(&self, o: Obj, on: Option<&Json>) -> bool {
        let Obj::Existing(id) = o else { return false };
        let is = self.snap.fields(id, "Active", &ObjRef("world_origin".into()));
        let is = is.and_then(|a| a.get("on")?.as_bool()).unwrap_or(true);
        is != on.and_then(Json::as_bool).unwrap_or(true)
    }

    /// Whether `o` has objects below it of which some may not be here.
    fn is_group(&self, o: Obj) -> bool {
        matches!((o, self.snap.reach()), (Obj::Existing(id), Some(r)) if !r.whole(id))
    }

    /// Refuses what would reach all members of a group, some of which may not be here: nobody could say what it does.
    fn needs_all_of(&self, i: usize, o: Obj, cant: &str) -> Result<(), Box<Refusal>> {
        let Obj::Existing(id) = o else { return Ok(()) };
        if !self.is_group(o) {
            return Ok(());
        }
        let name = self.snap.info(id).map(|x| x.name).unwrap_or_default();
        let mut f = refusal(RefusalCode::NotHere, i, format!("Some of {name:?} may be far away, so {cant}."));
        f.object = Some(ObjectBrief { id, name });
        f.next = Some("Name the things you mean, each by its id.".into());
        Err(f)
    }

    /// What is here of the things that hang on `group` and come by themselves, through all that is below it: a delete lets go
    /// of those, so whoever means them too names them. Those on another one come before it. And the names of those that are here
    /// and stay.
    fn loose_on(&self, i: usize, group: Obj) -> Result<(Vec<Obj>, Vec<String>), Box<Refusal>> {
        let (Obj::Existing(id), Some(r)) = (group, self.snap.reach()) else { return Ok((vec![], vec![])) };
        let (mut out, mut stay, mut stack) = (vec![], vec![], vec![id]);
        while let Some(x) = stack.pop() {
            let children = self.snap.children(x);
            if !self.budget.charge(children.len()) {
                return Err(too_much_examined(i));
            }
            for c in children {
                // Not a car of which something is out of range: it would go with all of it or not at all.
                if r.by_itself(c) && r.lies_in_range(c) {
                    if r.whole(c) || r.lets_go(c) {
                        out.push(Obj::Existing(c));
                    } else {
                        stay.push(self.snap.info(c).map(|x| x.name).unwrap_or_default());
                    }
                }
                // Something whole takes along all there is on it.
                if !r.whole(c) {
                    stack.push(c);
                }
            }
        }
        out.reverse();
        Ok((out, stay))
    }

    /// What a copy of `src` takes. Most things are one piece with all there is below them. Of what others may have put things on
    /// that aren't here, only its parts are sure to come along; so each loose thing on it that is here is a piece of its own, below
    /// the copy of what it hangs on, and so on through all that hangs on those.
    fn pieces_of(&self, i: usize, src: Obj) -> Result<Pieces, Box<Refusal>> {
        let mut out = Pieces::default();
        let Obj::Existing(id) = src else {
            // Whatever a change puts below something it makes itself is copied along with that.
            out.all.push(Piece { source: src, size: self.subtree_size(i, src)?, of: 0, under: None });
            return Ok(out);
        };
        let reach = self.snap.reach();
        // A car whose crate is out of range is copied with all of it or not at all, and a house out of range isn't known here.
        if reach.is_some_and(|r| !r.lets_go(id) || !r.lies_in_range(id)) {
            self.needs_all_of(i, src, "it can't be copied as a whole")?;
        }
        let room = (NEW_MAX - self.next_new) as usize;
        let mut at: BTreeMap<ObjectId, (usize, u32)> = BTreeMap::new();
        let (mut stay, mut next) = (vec![], VecDeque::from([(id, None)]));
        while let Some((x, under)) = next.pop_front() {
            let left = room.saturating_sub(at.len());
            let taken = self.snap.copied_with(x, left + 1);
            if taken.len() > left {
                return Err(too_many_new(i));
            }
            let piece = out.all.len();
            let ids: Vec<pe_core::ObjectId> = taken.iter().map(|a| (*a).into()).collect();
            let of = pe_world::edit::copied_mark(&ids);
            out.all.push(Piece { source: Obj::Existing(x), size: taken.len() as u32, of, under });
            at.extend(taken.iter().zip(0..).map(|(a, n)| (*a, (piece, n))));
            for (a, n) in taken.iter().zip(0..) {
                let children = self.snap.children(*a);
                if !self.budget.charge(children.len()) {
                    return Err(too_much_examined(i));
                }
                for c in children.into_iter().filter(|c| !at.contains_key(c)) {
                    match reach {
                        Some(r) if !r.lies_in_range(c) => {}
                        Some(r) if !r.whole(c) && !r.lets_go(c) => stay.push(self.name_of(c)),
                        _ => next.push_back((c, Some((piece, n)))),
                    }
                }
            }
        }
        if out.all.len() == 1 && !self.is_group(src) {
            out.at = at;
            return Ok(out);
        }
        let mut outside = BTreeSet::new();
        for (a, from) in &at {
            for l in self.snap.links(*a) {
                match at.get(&l.to) {
                    Some(to) if to.0 != from.0 => out.links.push((*from, l.on, *to)),
                    Some(_) => {}
                    // Things share their material on purpose.
                    None if l.shared => {}
                    None => {
                        outside.insert(l.to);
                    }
                }
            }
        }
        out.said.push(crate::reach::says::copied_of(out.all.len() - 1, &self.name_of(id)));
        out.said.extend(crate::reach::says::not_copied(&stay));
        out.said.extend(crate::reach::says::linked_outside(outside.len()));
        out.at = at;
        Ok(out)
    }

    fn name_of(&self, id: ObjectId) -> String {
        self.snap.info(id).map(|x| x.name).unwrap_or_default()
    }

    /// The objects an op targets: one by `id` (with its precondition), or many by `where` (plain writes).
    fn targets(&mut self, i: usize, t: &Target, allow_where: bool) -> Result<Vec<Obj>, Box<Refusal>> {
        match (&t.id, &t.select) {
            (Some(_), Some(_)) => {
                Err(refusal(RefusalCode::Invalid, i, "An op names objects by `id` or by `where`, not both."))
            }
            (None, None) => Err(refusal(RefusalCode::Invalid, i, "The op names no object: give `id` or `where`.")),
            (Some(r), None) => {
                let o = self.obj(i, r)?;
                if let Obj::Existing(id) = o {
                    self.precondition(i, id, t.if_version.as_ref())?;
                }
                Ok(vec![o])
            }
            (None, Some(s)) => {
                if !allow_where {
                    return Err(refusal(RefusalCode::Invalid, i, "This op takes one object by `id`, not a `where`."));
                }
                let Some(max) = t.max else {
                    return Err(refusal(RefusalCode::Invalid, i, "`max` is required with `where`."));
                };
                let ids = self.select(i, s, t.include_disabled)?;
                if ids.len() > max as usize {
                    let mut f = refusal(
                        RefusalCode::TooMany,
                        i,
                        format!("The selector matched {} objects; `max` is {max}.", ids.len()),
                    );
                    f.details = Some(json!({ "count": ids.len(), "max": max }));
                    return Err(f);
                }
                Ok(ids.into_iter().map(Obj::Existing).collect())
            }
        }
    }

    fn new_ref(&mut self, i: usize, as_ref: Option<&String>, parent: Obj, size: u32) -> Result<u32, Box<Refusal>> {
        if size > NEW_MAX - self.next_new {
            return Err(too_many_new(i));
        }
        let k = self.next_new;
        if let Some(name) = as_ref {
            if !name.starts_with('$') || name.len() < 2 {
                return Err(refusal(
                    RefusalCode::Invalid,
                    i,
                    format!("`as` must be a name starting with $, not {name:?}."),
                ));
            }
            if self.refs.insert(name.clone(), k).is_some() {
                return Err(refusal(RefusalCode::InChange, i, format!("{name} is created twice in this change.")));
            }
        }
        self.new_parent.push(parent);
        for _ in 1..size {
            self.new_parent.push(Obj::New(k)); // the copied subtree's other members; parents within it are not tracked
        }
        self.next_new += size;
        Ok(k)
    }

    /// Objects in a subtree, for the indices a `Copy` reserves. Refuses `too_large` as soon as the count passes
    /// what is left of `NEW_MAX`, so a huge subtree is never walked in full.
    fn subtree_size(&self, i: usize, o: Obj) -> Result<u32, Box<Refusal>> {
        let room = NEW_MAX - self.next_new;
        let mut n: u32 = 1;
        match o {
            Obj::Existing(id) => {
                let mut stack = vec![id];
                while let Some(x) = stack.pop() {
                    let c = self.snap.children(x);
                    n = n.saturating_add(u32::try_from(c.len()).unwrap_or(u32::MAX));
                    if n > room {
                        return Err(too_many_new(i));
                    }
                    stack.extend(c);
                }
            }
            Obj::New(k) => {
                // A new object and the new objects created under it so far. A new object's parent always has a
                // lower index (it existed first), so one forward pass finds the subtree.
                let mut inside = vec![false; self.new_parent.len()];
                if let Some(x) = inside.get_mut(k as usize) {
                    *x = true;
                }
                for j in (k as usize + 1)..self.new_parent.len() {
                    if let Obj::New(p) = self.new_parent[j]
                        && (p as usize) < j
                        && inside[p as usize]
                    {
                        inside[j] = true;
                        n += 1;
                    }
                }
                if n > room {
                    return Err(too_many_new(i));
                }
            }
        }
        Ok(n)
    }

    /// An object's parent as it stands after the ops so far: a reparent's, else a new object's, else the base's.
    fn parent_of(&self, o: Obj) -> Option<Obj> {
        match o {
            Obj::Existing(id) => match self.reparented.get(&id) {
                Some(p) => Some(*p),
                None => self.snap.info(id).and_then(|i| i.parent).map(Obj::Existing),
            },
            Obj::New(k) => self.new_parent.get(k as usize).copied().filter(|p| *p != Obj::New(u32::MAX)),
        }
    }

    /// Whether `o` is `root` or under it, after the ops so far. Charged to the budget; a cycle stops the walk.
    fn inside(&self, o: Obj, root: Obj) -> bool {
        let mut seen = BTreeSet::new();
        let mut at = Some(o);
        while let Some(x) = at {
            if x == root {
                return true;
            }
            if !seen.insert(x) || !self.budget.charge(1) {
                return false;
            }
            at = self.parent_of(x);
        }
        false
    }

    /// A copy's size is counted from the base (an existing source) or from the new objects created under it (a new
    /// source). pe-world checks the size it gets (`Copy.size`) and refuses a mismatch as stale, which re-reading can't
    /// cure, so a duplicate whose source subtree an earlier op of this change grew, moved or emptied is refused here
    /// instead (design-reviewer). Creating or copying under a new source is counted, so only moves
    /// and deletes refuse one.
    fn check_copy_source(&self, i: usize, src: Obj) -> Result<(), Box<Refusal>> {
        let hit = match src {
            Obj::Existing(_) => self.grown.iter().chain(&self.moved).any(|t| self.inside(*t, src)),
            Obj::New(_) => self.moved.iter().any(|t| self.inside(*t, src)),
        };
        if self.budget.over() {
            return Err(too_much_examined(i));
        }
        if hit {
            let mut f = refusal(
                RefusalCode::Invalid,
                i,
                format!(
                    "Op {i} copies a subtree that an earlier op in this change adds to, moves or deletes from; copy it \
                     first, or in a change of its own."
                ),
            );
            if let Obj::Existing(id) = src {
                f.object = self.snap.info(id).map(|o| ObjectBrief { id, name: o.name });
            }
            return Err(f);
        }
        Ok(())
    }

    /// In a part of a world, what a copy takes and where its links lead is read from the base ([`Self::pieces_of`]), but copied as
    /// the ops before left it. So a duplicate is refused, as in [`Self::check_copy_source`], if one of those changed that.
    fn check_pieces(&self, i: usize, src: Obj, pieces: usize) -> Result<(), Box<Refusal>> {
        let (Obj::Existing(id), Some(_)) = (src, self.snap.reach()) else { return Ok(()) };
        let in_it = |of: &BTreeSet<Obj>| of.iter().any(|t| self.inside(*t, src));
        // What comes along with something goes by all that is above it, too.
        let above = || self.reshaped.iter().any(|t| self.inside(src, *t));
        let hit = in_it(&self.reshaped)
            || !self.reshaped.is_empty() && above()
            || pieces > 1 && (self.coded || in_it(&self.relinked));
        if self.budget.over() {
            return Err(too_much_examined(i));
        }
        if !hit {
            return Ok(());
        }
        let mut f = refusal(
            RefusalCode::Invalid,
            i,
            format!(
                "Op {i} copies something whose parts or links an earlier op in this change alters; copy it first, or in a \
                 change of its own."
            ),
        );
        f.object = self.snap.info(id).map(|o| ObjectBrief { id, name: o.name });
        Err(f)
    }

    /// Notes for [`Self::check_pieces`] that an op writes `field` (`Component.field`) of `o`.
    fn wrote(&mut self, o: Obj, field: &str) {
        if decides_parts(field) {
            self.reshaped.insert(o);
        }
        if self.snap.is_link(field) {
            self.relinked.insert(o);
        }
    }

    fn push(&mut self, i: usize, op: ROp) -> Result<(), Box<Refusal>> {
        self.ops.push(op);
        self.op_of.push(i as u32);
        if self.ops.len() > OPS_MAX {
            let mut f =
                refusal(RefusalCode::TooLarge, i, format!("The change has more than {OPS_MAX} edits once expanded."));
            f.details = Some(json!({ "limit": OPS_MAX }));
            return Err(f);
        }
        Ok(())
    }
}

/// A template by name: a direct child of the root `Templates` folder with exactly that name (no paths or globs).
fn template_named(snap: &dyn Snapshot, i: usize, t: &str, b: &Budget) -> Result<ObjectId, Box<Refusal>> {
    let roots = snap.roots();
    if !b.charge(roots.len()) {
        return Err(too_much_examined(i));
    }
    let folders: Vec<ObjectId> = roots
        .into_iter()
        .filter(|r| snap.info(*r).is_some_and(|o| pe_world::templates::is_folder_name(&o.name)))
        .collect();
    if folders.len() > 1 {
        return Err(refusal(
            RefusalCode::Ambiguous,
            i,
            format!("{} root objects are named \"Templates\".", folders.len()),
        ));
    }
    let folder = folders.first().copied();
    let children = folder.map(|f| snap.children(f)).unwrap_or_default();
    if !b.charge(children.len()) {
        return Err(too_much_examined(i));
    }
    let hits: Vec<ObjectId> = children.into_iter().filter(|c| snap.info(*c).is_some_and(|o| o.name == t)).collect();
    match hits.as_slice() {
        [one] => Ok(*one),
        [] => Err(refusal(RefusalCode::NotFound, i, format!("No template named {t:?}; world_schema lists them."))),
        many => Err(refusal(RefusalCode::Ambiguous, i, format!("{} templates are named {t:?}.", many.len()))),
    }
}

/// A root has no parent frame: a position written relative to `"parent"` on one is refused (api.md 4.4).
fn check_root_position(snap: &dyn Snapshot, i: usize, o: Obj, field: &str, v: &Json) -> Result<(), Box<Refusal>> {
    if field == "Transform.position"
        && v.get("relative_to").and_then(|r| r.as_str()) == Some("parent")
        && let Obj::Existing(id) = o
        && let Some(info) = snap.info(id)
        && info.parent.is_none()
    {
        let mut f = refusal(RefusalCode::Invalid, i, format!("\"{}\" has no parent; name a frame.", info.name));
        f.object = Some(ObjectBrief { id, name: info.name });
        f.field = Some(field.into());
        return Err(f);
    }
    Ok(())
}

/// Whether a component, or a `Component.field`, reaches everything below its object: where it is, and whether it is a folder,
/// in which nothing moves. So does whether it is on ([`Ctx::switches`]). A protection does too, but whoever comes to have more of
/// it finds it protected, so nobody needs all of it for that.
fn reaches_members(name: &str) -> bool {
    ["Transform", "Folder"].contains(&component_of(name))
}

fn component_of(name: &str) -> &str {
    let name = name.split(['.', '#']).next().unwrap_or(name);
    name.strip_suffix("@engine").unwrap_or(name)
}

/// Whether a field of the component `name` names decides what is a part of what, and so comes along with it (pe-world's
/// `together`): whether something moves, is a folder, is the sun, or is switched off. That a component is there at all does
/// too, whichever it is. Left out is `Name`: that of a templates' folder decides as well, but nobody renames that one and copies
/// something in it in one change. The copy is then refused as stale.
fn decides_parts(name: &str) -> bool {
    ["Active", "Body", "Folder", "Light", "Player"].contains(&component_of(name))
}

/// Resolves `tx` against `snap`. `seen` gives this connection's last-seen version of an object (api.md 4.2).
pub fn resolve_tx(
    snap: &dyn Snapshot,
    tx: &Transaction,
    seen: &dyn Fn(ObjectId) -> Option<Version>,
) -> Result<Resolved, Box<Refusal>> {
    if tx.label.len() > LABEL_MAX {
        return Err(whole(RefusalCode::Invalid, format!("The label is longer than {LABEL_MAX} bytes.")));
    }
    if tx.ops.len() > OPS_MAX {
        let mut f = whole(RefusalCode::TooLarge, format!("The change has more than {OPS_MAX} ops."));
        f.details = Some(json!({ "limit": OPS_MAX }));
        return Err(f);
    }
    let mut c = Ctx {
        snap,
        seen,
        refs: BTreeMap::new(),
        new_parent: vec![],
        next_new: 0,
        pre: vec![],
        ops: vec![],
        op_of: vec![],
        count: 0,
        scripts: BTreeMap::new(),
        selected: BTreeMap::new(),
        budget: Budget::default(),
        is: Is::Here,
        said: vec![],
        grown: BTreeSet::new(),
        moved: BTreeSet::new(),
        relinked: BTreeSet::new(),
        reshaped: BTreeSet::new(),
        coded: false,
        reparented: BTreeMap::new(),
    };
    let mut deletes = vec![];
    for (i, op) in tx.ops.iter().enumerate() {
        match op {
            Op::Create { as_ref, parent, name, template, components } => {
                // No precondition on the parent (M2 (a)): pe-world's rules decide.
                let parent = c.obj(i, parent)?;
                let template = match template {
                    None => None,
                    Some(t) => Some(template_named(snap, i, t, &c.budget)?),
                };
                let size = match template {
                    Some(t) => c.subtree_size(i, Obj::Existing(t))?,
                    None => 1,
                };
                let new = c.new_ref(i, as_ref.as_ref(), parent, size)?;
                c.grown.insert(parent);
                c.count += size as u64; // every object it makes, as for a duplicate
                c.push(
                    i,
                    ROp::Create { new, size, parent, name: name.clone(), template, components: components.clone() },
                )?;
            }
            Op::Insert { as_ref, parent, root, content, components } => {
                // Where the top goes is always named (as a create's parent is): an object, or a new root on purpose.
                if parent.is_some() == *root {
                    return Err(refusal(
                        RefusalCode::Invalid,
                        i,
                        "An insert names its `parent`, or gives `\"root\": true` to make its top a new root (one of \
                         the two).",
                    ));
                }
                let parent = parent.as_ref().map(|r| c.obj(i, r)).transpose()?;
                let content = pe_world::content::Content::from_text(content).map_err(|e| {
                    let why = match e {
                        pe_world::content::ContentError::Malformed("text prefix") => "it doesn't start with `pe2c:`",
                        pe_world::content::ContentError::Malformed("hex") => "it isn't lower-case hex after its prefix",
                        pe_world::content::ContentError::Malformed(_) => "its bytes are damaged",
                        pe_world::content::ContentError::Newer(_) => "a newer build wrote it",
                        e if e.other_build() => "another build wrote it, with components this one can't read",
                        _ => "its bytes don't hold content",
                    };
                    refusal(RefusalCode::Invalid, i, format!("`content` isn't content this build reads: {why}."))
                })?;
                if content.tops().count() != 1 {
                    return Err(refusal(
                        RefusalCode::Invalid,
                        i,
                        format!(
                            "`content` holds {} top-level objects; an insert takes exactly one (one insert each).",
                            content.tops().count()
                        ),
                    ));
                }
                let size = u32::try_from(content.items.len()).unwrap_or(u32::MAX);
                // Each object is one pe-world create, and its placement a few more edits: refused here, naming the op,
                // before the dry run. One insert can't be split (it takes exactly one top), so the message says so.
                let links: usize = (0..content.items.len() as u32).map(|k| content.links_of(k).len()).sum();
                let edits = c.ops.len()
                    + content.items.len()
                    + links
                    + components.values().map(|f| f.as_ref().map_or(0, BTreeMap::len)).sum::<usize>()
                    + 2;
                if edits > OPS_MAX {
                    let mut f = refusal(
                        RefusalCode::TooLarge,
                        i,
                        format!(
                            "This object has too many parts to move at once ({} objects). Move it in smaller parts.",
                            content.items.len()
                        ),
                    );
                    f.details = Some(json!({ "limit": OPS_MAX, "objects": content.items.len() }));
                    return Err(f);
                }
                // A root's top has no parent to track (`Obj::New(u32::MAX)`, as `parent_of` reads it).
                let new = c.new_ref(i, as_ref.as_ref(), parent.unwrap_or(Obj::New(u32::MAX)), size)?;
                if let Some(p) = parent {
                    c.grown.insert(p);
                }
                c.count += u64::from(size);
                let content = std::sync::Arc::new(content);
                c.push(i, ROp::Insert { new, size, parent, content, components: components.clone() })?;
            }
            Op::Set { target, field, value, fields } => {
                let mut fs: BTreeMap<String, Json> = fields.clone().unwrap_or_default();
                match (field, value) {
                    (Some(f), v) => {
                        fs.insert(f.clone(), v.clone().unwrap_or(Json::Null));
                    }
                    (None, Some(_)) => return Err(refusal(RefusalCode::Invalid, i, "`value` needs a `field`.")),
                    (None, None) => {}
                }
                if fs.is_empty() {
                    return Err(refusal(RefusalCode::Invalid, i, "`set` needs `field` and `value`, or `fields`."));
                }
                for o in c.targets(i, target, true)? {
                    for (f, v) in &fs {
                        check_root_position(snap, i, o, f, v)?;
                        if reaches_members(f) || f == "Active.on" && c.switches(o, Some(v)) {
                            c.needs_all_of(i, o, "it can't be changed as a whole")?;
                        }
                    }
                    fs.keys().for_each(|f| c.wrote(o, f));
                    c.count += 1;
                    c.push(i, ROp::Set { target: o, fields: fs.clone() })?;
                }
            }
            Op::Add { target, component, fields, replace } => {
                for o in c.targets(i, target, true)? {
                    let on = fields.get("on");
                    if reaches_members(component) || component_of(component) == "Active" && c.switches(o, on) {
                        c.needs_all_of(i, o, "it can't be changed as a whole")?;
                    }
                    c.reshaped.insert(o);
                    c.count += 1;
                    let (component, fields) = (component.clone(), fields.clone());
                    c.push(i, ROp::Add { target: o, component, fields, replace: *replace })?;
                }
            }
            Op::Remove { target, component } => {
                for o in c.targets(i, target, true)? {
                    if reaches_members(component) || component_of(component) == "Active" && c.switches(o, None) {
                        c.needs_all_of(i, o, "it can't be changed as a whole")?;
                    }
                    c.reshaped.insert(o);
                    c.count += 1;
                    c.push(i, ROp::Remove { target: o, component: component.clone() })?;
                }
            }
            Op::Reparent { target, parent, index, keep } => {
                let t = c.targets(i, target, false)?[0];
                // The reparented object keeps its precondition (from `targets`); the new parent gets none (M2 (a)).
                let p = c.obj(i, parent)?;
                c.needs_all_of(i, t, "it can't be moved as a whole")?;
                if index.is_some() {
                    c.needs_all_of(i, p, "nothing can be put at a place among its things").map_err(|mut f| {
                        f.next = Some("Leave out `index`.".into());
                        f
                    })?;
                }
                if let Some(old) = c.parent_of(t) {
                    // Out of a folder, or off something that moves, it no longer brings along what is loose on it.
                    if let (Obj::Existing(id), Some(r)) = (old, c.snap.reach())
                        && !r.lets_go(id)
                    {
                        c.reshaped.insert(t);
                    }
                    c.moved.insert(old);
                }
                c.moved.insert(p);
                match t {
                    Obj::Existing(id) => {
                        c.reparented.insert(id, p);
                    }
                    Obj::New(k) => c.new_parent[k as usize] = p,
                }
                c.count += 1;
                c.push(i, ROp::Reparent { target: t, parent: p, index: *index, keep_world: *keep == Keep::WorldPose })?;
            }
            Op::Duplicate { target, as_ref, parent: to, count, step } => {
                // Many sources by `where`, and `count` copies of each, laid out by `step` (api.md 5.3: one op and one
                // change for "double the balls").
                let srcs = c.targets(i, target, true)?;
                let count = count.unwrap_or(1);
                if count == 0 || count > DUPLICATE_COUNT_MAX {
                    return Err(refusal(
                        RefusalCode::Invalid,
                        i,
                        format!("`count` is between 1 and {DUPLICATE_COUNT_MAX}."),
                    ));
                }
                if as_ref.is_some() && (srcs.len() > 1 || count > 1) {
                    return Err(refusal(
                        RefusalCode::Invalid,
                        i,
                        "`as` names one copy: leave it out when the op makes several.",
                    ));
                }
                for src in srcs {
                    let parent = match to {
                        Some(p) => c.obj(i, p)?,
                        None => match src {
                            Obj::Existing(id) => match snap.info(id).and_then(|x| x.parent) {
                                Some(p) => Obj::Existing(p),
                                None => {
                                    return Err(refusal(
                                        RefusalCode::Invalid,
                                        i,
                                        "A root's duplicate needs a `parent`.",
                                    ));
                                }
                            },
                            Obj::New(k) => c.new_parent[k as usize],
                        },
                    };
                    // Where copy k goes: the source's place in its parent's frame, plus k steps.
                    let place = match (step, src) {
                        (None, _) => None,
                        (Some(s), Obj::Existing(id)) => {
                            let frame = match snap.info(id).and_then(|x| x.parent) {
                                Some(p) => ObjRef(p.to_string()),
                                None => ObjRef("world_origin".into()),
                            };
                            let at = snap
                                .fields(id, "Transform", &frame)
                                .and_then(|t| t.get("position")?.get("offset")?.as_array().cloned())
                                .and_then(|a| a.iter().map(Json::as_f64).collect::<Option<Vec<f64>>>())
                                .and_then(|v| <[f64; 3]>::try_from(v).ok());
                            let Some(at) = at else {
                                return Err(refusal(
                                    RefusalCode::Invalid,
                                    i,
                                    "A `step` needs a source with a position (a Transform).",
                                ));
                            };
                            Some((frame, at, *s))
                        }
                        (Some(_), Obj::New(_)) => {
                            return Err(refusal(
                                RefusalCode::Invalid,
                                i,
                                "A `step` needs a source that exists before this change; place the copy with `set`.",
                            ));
                        }
                    };
                    c.check_copy_source(i, src)?;
                    let pieces = c.pieces_of(i, src)?;
                    c.check_pieces(i, src, pieces.all.len())?;
                    // The first copy would make larger what is still to be copied, and no longer of the size counted here.
                    let into = match parent {
                        Obj::Existing(p) => pieces.at.get(&p).map(|(piece, _)| *piece),
                        Obj::New(_) => c.inside(parent, src).then_some(0),
                    };
                    if into.is_some_and(|piece| piece > 0 || count > 1) {
                        return Err(refusal(
                            RefusalCode::Invalid,
                            i,
                            format!(
                                "Op {i} puts a copy into something that it has yet to copy; put the copies elsewhere, and \
                                 move them there in a change of its own."
                            ),
                        ));
                    }
                    if c.is_group(src) {
                        c.is = c.is.max(Is::Elsewhere);
                        c.said.extend(pieces.said);
                    }
                    for k in 1..=count {
                        let mut tops: Vec<u32> = Vec::with_capacity(pieces.all.len());
                        for p in &pieces.all {
                            let (parent, as_ref) = match p.under {
                                None => (parent, as_ref.as_ref()),
                                Some((on, n)) => (Obj::New(tops[on] + n), None),
                            };
                            let new = c.new_ref(i, as_ref, parent, p.size)?;
                            c.count += u64::from(p.size);
                            c.push(i, ROp::Copy { source: p.source, new, parent, size: p.size, of: p.of })?;
                            tops.push(new);
                        }
                        c.grown.insert(parent);
                        let copy = |(piece, n): (usize, u32)| Obj::New(tops[piece] + n);
                        for (from, link, to) in &pieces.links {
                            c.push(i, ROp::Link { target: copy(*from), link: *link, to: copy(*to) })?;
                        }
                        let new = tops[0];
                        if let Some((frame, at, s)) = &place {
                            let f = f64::from(k);
                            let offset = [at[0] + f * s[0], at[1] + f * s[1], at[2] + f * s[2]];
                            let v = serde_json::json!({ "relative_to": frame.0, "offset": offset });
                            let fields = BTreeMap::from([("Transform.position".to_string(), v)]);
                            c.push(i, ROp::Set { target: Obj::New(new), fields })?;
                        }
                    }
                }
            }
            Op::Delete { target } => {
                let plain = target.id.is_none() || target.if_version.as_ref().is_some_and(|v| v.is_any());
                for group in c.targets(i, target, true)? {
                    let mut each = vec![group];
                    if c.is_group(group) {
                        c.is = c.is.max(Is::Elsewhere);
                        let stay;
                        (each, stay) = c.loose_on(i, group)?;
                        let (name, itself, lets_go) = match (group, snap.reach()) {
                            (Obj::Existing(id), Some(r)) => {
                                let name = snap.info(id).map(|x| x.name).unwrap_or_default();
                                (name, r.lies_in_range(id), r.lets_go(id))
                            }
                            _ => (String::new(), true, true),
                        };
                        if !lets_go || !itself && each.is_empty() {
                            c.needs_all_of(i, group, "it can't be deleted as a whole")?;
                        }
                        c.said.push(crate::reach::says::deleted_of(each.len(), &name, itself));
                        c.said.extend(crate::reach::says::stays(&stay));
                        if itself {
                            each.push(group);
                        }
                    }
                    for o in each {
                        if let (Obj::Existing(id), true) = (o, o != group) {
                            c.precondition(i, id, None)?;
                        }
                        if let Some(old) = c.parent_of(o) {
                            c.moved.insert(old);
                        }
                        // Not of what may have more below it than is here: it lets go of that, and nobody knows all of it.
                        if let (Obj::Existing(id), false) = (o, plain)
                            && snap.reach().is_none_or(|r| r.whole(id))
                        {
                            deletes.push((id, snap.children_mark(id)));
                        }
                        c.count += 1;
                        c.push(i, ROp::Delete { target: o })?;
                    }
                }
            }
            Op::Code { id, if_version, source, attach, confirm_local } => {
                let script = c.commits(i, id)?;
                let if_version = if_version.clone().filter(|v| !v.is_any());
                c.count += 1;
                c.push(i, ROp::Code { script, if_version, source: source.clone(), confirm_local: *confirm_local })?;
                c.coded = true;
                for r in attach {
                    let target = c.obj(i, r)?;
                    c.count += 1;
                    c.reshaped.insert(target);
                    c.push(i, ROp::Tag { script, target, on: true })?;
                }
            }
            Op::Shader { id, if_version, name, source } => {
                let script = c.commits(i, id)?;
                if matches!(script, Script::New(_)) && name.is_none() {
                    return Err(refusal(
                        RefusalCode::Invalid,
                        i,
                        "Give a new shader a name: its inputs are set by it.",
                    ));
                }
                let if_version = if_version.clone().filter(|v| !v.is_any());
                c.count += 1;
                c.push(i, ROp::Shader { script, if_version, name: name.clone(), source: source.clone() })?;
            }
            Op::Attach { script, to, mode: _ } | Op::Detach { script, from: to } => {
                let on = matches!(op, Op::Attach { .. });
                let script = match c.scripts.get(&script.0) {
                    Some(&k) => Script::New(k),
                    None => Script::Existing(script_id(i, &script.0)?),
                };
                if to.is_empty() {
                    return Err(refusal(RefusalCode::Invalid, i, "Name at least one object."));
                }
                for r in to {
                    let target = c.obj(i, r)?;
                    c.count += 1;
                    c.reshaped.insert(target);
                    c.push(i, ROp::Tag { script, target, on })?;
                }
            }
            Op::RemoveScript { script, if_version } => {
                if tx.ops.len() != 1 {
                    return Err(refusal(
                        RefusalCode::Invalid,
                        i,
                        "A script is removed in a change of its own; split it.",
                    ));
                }
                if if_version.as_ref().is_some_and(|v| v.is_any()) {
                    return Err(refusal(
                        RefusalCode::Invalid,
                        i,
                        "Name the version of the script you read in if_version: a removal takes all its data, so \"any\" \
                         isn't accepted.",
                    ));
                }
                c.count += 1;
                let script = script_id(i, &script.0)?;
                c.push(i, ROp::RemoveScript { script, if_version: if_version.clone() })?;
            }
        }
    }
    // What a `where` named and isn't here: anything else that isn't refused the change.
    let is = if c.budget.missed().is_empty() { c.is } else { c.is.max(Is::Elsewhere) };
    Ok(Resolved {
        partial: snap.reach().and_then(|r| crate::reach::partial(r, is)).map(|mut p| {
            if !c.said.is_empty() {
                p.message = c.said.join(" ");
            }
            p
        }),
        label: tx.label.clone(),
        ops: c.ops,
        preconditions: c.pre.into_iter().map(|(id, v, _)| (id, v)).collect(),
        deletes,
        refs: c.refs,
        script_refs: c.scripts,
        new_count: c.next_new,
        count: c.count,
        op_of: c.op_of,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::Link;
    use crate::query::mem::*;
    use pe_seams::world_api::{At, Selector};
    use serde_json::json;

    fn tx(ops: Json) -> Transaction {
        serde_json::from_value(json!({ "label": "t", "ops": ops })).unwrap()
    }

    fn none(_: ObjectId) -> Option<Version> {
        None
    }

    fn with_templates() -> Mem {
        let mut m = Mem::pit(3);
        m.add(50, "Templates", None, &[], [0.0; 3]);
        m.add(51, "box", Some(50), &["Transform", "Shape"], [0.0; 3]);
        m.add(52, "lamp", Some(50), &["Transform"], [0.0; 3]);
        m.add(53, "bulb", Some(52), &["Light"], [0.0; 3]);
        m
    }

    /// (api.md 5.3, "A part of the world") A change to something that isn't here is refused as that, and never as something
    /// that doesn't exist; one that needs all members of a group is refused too. Red with the refusals of a whole world.
    #[test]
    fn what_isnt_here_cant_be_changed() {
        let mut m = Mem::part_of_a_town();
        m.add(20, "Dark", None, &["Transform", "Active"], [0.0; 3]);
        m.objs.last_mut().unwrap().1.insert("Active".into(), BTreeMap::from([("on".into(), json!(false))]));
        let id = |n: u8| oid(n).to_string();
        for (ops, code, says) in [
            (json!({"op": "delete", "id": id(90)}), RefusalCode::NotHere, "That isn't here"),
            (json!({"op": "delete", "id": id(99)}), RefusalCode::NotHere, "That isn't here"),
            (json!({"op": "delete", "id": id(91)}), RefusalCode::NotHere, "still arriving"),
            (json!({"op": "delete", "id": id(92)}), RefusalCode::NotFound, "was deleted"),
            (json!({"op": "delete", "id": "/Port/Crane"}), RefusalCode::NotHere, "has that path"),
            (json!({"op": "create", "parent": id(90), "name": "x"}), RefusalCode::NotHere, "That isn't here"),
            (json!({"op": "reparent", "id": "/Table", "parent": id(90)}), RefusalCode::NotHere, "That isn't here"),
            (json!({"op": "reparent", "id": "/Town", "parent": "/Table"}), RefusalCode::NotHere, "moved as a whole"),
            (
                json!({"op": "reparent", "id": "/Table", "parent": "/Town", "index": 0}),
                RefusalCode::NotHere,
                "at a place among",
            ),
            (
                json!({"op": "set", "id": "/Town", "field": "Transform.scale", "value": 2}),
                RefusalCode::NotHere,
                "changed as a whole",
            ),
            (
                json!({"op": "add", "id": "/Town", "component": "Active", "fields": {"on": false}}),
                RefusalCode::NotHere,
                "changed as a whole",
            ),
            (
                json!({"op": "set", "id": "/Town", "field": "Active.on", "value": false}),
                RefusalCode::NotHere,
                "changed as a whole",
            ),
            (json!({"op": "remove", "id": "/Dark", "component": "Active"}), RefusalCode::NotHere, "changed as a whole"),
            (
                json!({"op": "add", "id": "/Dark", "component": "Active", "replace": true}),
                RefusalCode::NotHere,
                "changed as a whole",
            ),
            (json!({"op": "add", "id": "/Town", "component": "Folder"}), RefusalCode::NotHere, "changed as a whole"),
        ] {
            let f = resolve_tx(&m, &tx(json!([ops])), &none).expect_err(&ops.to_string());
            assert_eq!((f.code, f.op), (code, Some(0)), "{ops}: {}", f.message);
            assert!(f.message.contains(says), "{ops}: {}", f.message);
        }
        // What needs none of the others goes on: a name, a new member, a member of its own, a protection,
        // one of its components switched off.
        for ops in [
            json!({"op": "set", "id": "/Town", "field": "Name.text", "value": "City"}),
            json!({"op": "create", "parent": "/Town", "name": "x"}),
            json!({"op": "add", "id": "/Town", "component": "Protection"}),
            json!({"op": "remove", "id": "/Town", "component": "Protection"}),
            json!({"op": "add", "id": "/Town", "component": "Active", "fields": {"off": ["Light"]}}),
            json!({"op": "set", "id": "/Dark", "field": "Active.on", "value": false}),
            json!({"op": "set", "id": "/Town/Lamp", "field": "Active.on", "value": false}),
            json!({"op": "reparent", "id": "/Table", "parent": "/Town"}),
            json!({"op": "duplicate", "id": "/Town/Lamp"}),
            json!({"op": "set", "id": "/Table", "field": "Transform.scale", "value": 2}),
        ] {
            let r = resolve_tx(&m, &tx(json!([ops])), &none).unwrap_or_else(|f| panic!("{ops}: {}", f.message));
            assert_eq!(r.partial, None, "{ops}");
        }
    }

    /// Deleting a group takes it and the loose things of it that are here, each named in the change; the outcome says that there
    /// may be more, and so does that of a change by a `where` that something elsewhere could match. A group that lies far away
    /// stays, and a car with a crate far away is left as it is. Red with the walls named too, and with the group left out.
    #[test]
    fn a_change_of_many_takes_what_is_here_and_says_so() {
        let mut m = Mem::part_of_a_town();
        m.add(20, "Street", Some(7), &["Transform"], [0.0; 3]);
        m.add(21, "Bench", Some(20), &["Transform", "Shape"], [0.0; 3]);
        m.add(22, "Seat", Some(21), &["Transform", "Shape"], [0.0; 3]);
        m.add(23, "Bin", Some(7), &["Transform", "Shape"], [0.0; 3]);
        m.add(30, "House", Some(7), &["Transform", "Shape"], [0.0; 3]);
        m.add(31, "Wall", Some(30), &["Transform", "Shape"], [0.0; 3]);
        m.add(32, "Shelf", Some(30), &["Transform", "Shape"], [0.0; 3]);
        m.add(33, "Cup", Some(32), &["Transform", "Shape"], [0.0; 3]);
        let part = m.part.as_mut().unwrap();
        part.things.extend([21, 22, 23, 31, 33].map(oid));
        part.along.extend([22, 31, 32].map(oid));
        // What a delete of `path` names, in order, and what is said of it.
        let gone = |m: &Mem, path: &str| {
            let r = resolve_tx(m, &tx(json!([{"op": "delete", "id": path}])), &none).unwrap();
            let named = |o: &ROp| if let ROp::Delete { target: Obj::Existing(x) } = o { *x } else { panic!() };
            let named: Vec<ObjectId> = r.ops.iter().map(named).collect();
            assert_eq!(r.count, named.len() as u64);
            assert!(named.iter().all(|x| r.preconditions.iter().any(|(id, _)| id == x)), "each as it was read");
            (named, r.partial.unwrap().message)
        };
        let after = |v: &[ObjectId], first: u8, then: u8| {
            let at = |n: u8| v.iter().position(|x| *x == oid(n)).unwrap();
            at(first) < at(then)
        };
        let (named, said) = gone(&m, "/Town/House");
        assert_eq!(named, [33, 30].map(oid), "the wall and the shelf go with it");
        assert_eq!(
            said,
            "Deleted \"House\" and the loose thing on it that is here. Anything farther away stays where it is."
        );
        let (named, said) = gone(&m, "/Town");
        assert!(after(&named, 33, 30) && after(&named, 21, 20) && after(&named, 20, 7) && after(&named, 30, 7));
        let mut each = named;
        each.sort();
        assert_eq!(each, [7, 8, 20, 21, 23, 30, 33].map(oid), "the seat goes with its bench");
        assert!(said.starts_with("Deleted \"Town\" and the 6 loose things on it that are here."), "{said}");
        // A car with a crate out of range.
        m.add(40, "Car", Some(7), &["Transform", "Shape"], [0.0; 3]);
        m.part.as_mut().unwrap().cars.insert(oid(40));
        let (named, said) = gone(&m, "/Town");
        assert!(!named.contains(&oid(40)));
        assert!(said.ends_with(" \"Car\" stays too, since a part of it is out of range."), "{said}");
        let f = resolve_tx(&m, &tx(json!([{"op": "delete", "id": "/Town/Car"}])), &none).unwrap_err();
        assert_eq!((f.code, f.message.contains("deleted as a whole")), (RefusalCode::NotHere, true));
        // Where the town itself lies nothing may be done, nor where the street does.
        m.part.as_mut().unwrap().far.extend([7, 20].map(oid));
        let (mut each, said) = gone(&m, "/Town");
        each.sort();
        assert_eq!(each, [8, 21, 23, 30, 33].map(oid));
        assert_eq!(
            said,
            "Deleted the 5 things of \"Town\" that are here. The rest stays, since more of it may be farther away. \
             \"Car\" stays too, since a part of it is out of range."
        );
        let wide = json!([{"op": "set", "where": {"has": "Shape"}, "max": 9, "field": "Shape.a", "value": 1}]);
        assert!(resolve_tx(&m, &tx(wide.clone()), &none).unwrap().partial.is_some());
        let named = json!([{"op": "delete", "where": {"ids": [oid(90).to_string(), "/Table"]}, "max": 9}]);
        assert!(resolve_tx(&m, &tx(named), &none).unwrap().partial.is_some(), "one of the two isn't here");
        let near = json!([{"op": "delete", "where": {"all": [{"has": "Ball"}, {"near": {"of": "me", "within_m": 9}}]}, "max": 9}]);
        assert_eq!(resolve_tx(&m, &tx(near), &none).unwrap().partial, None);
        // A group with nothing here in it goes all the same, and what may be in it elsewhere is let go.
        m.add(24, "Empty", None, &["Transform"], [0.0; 3]);
        let (named, said) = gone(&m, "/Empty");
        assert_eq!(
            (&named[..], &said[..]),
            (&[oid(24)][..], "Deleted \"Empty\". Anything loose on it farther away stays where it is.")
        );
        // In a whole world all of this is as ever.
        m.part = None;
        let r = resolve_tx(&m, &tx(json!([{"op": "delete", "id": "/Town"}])), &none).unwrap();
        assert_eq!((r.ops, r.partial), (vec![ROp::Delete { target: Obj::Existing(oid(7)) }], None));
        assert_eq!(resolve_tx(&m, &tx(wide), &none).unwrap().partial, None);
    }

    /// A copy of a house takes its walls along, and each loose thing on it that is here is copied by itself, below the copy of what
    /// it hangs on: a cup on the shelf that is a part of the house, a chair of which others may have hung something too, and
    /// the cup on that. A link from one copied thing to another leads to its copy in either direction, once for each copy; one to
    /// something else stays, and the answer says so. A car with a crate out of range is left out, and by itself refused. Red
    /// without the links, with every loose thing put on the house itself, and with the house alone copied.
    #[test]
    fn a_copy_of_a_house_brings_what_is_loose_in_it() {
        let mut m = Mem::part_of_a_town();
        for (n, name, on) in [
            (30, "House", 7),
            (31, "Button", 30),
            (32, "Shelf", 30),
            (33, "Cup", 32),
            (34, "Chair", 30),
            (35, "Seat", 34),
            (36, "Cat", 35),
        ] {
            m.add(n, name, Some(on), &["Transform", "Shape"], [0.0; 3]);
        }
        let part = m.part.as_mut().unwrap();
        part.things.extend([31, 33, 36].map(oid));
        part.along.extend([31, 32, 35].map(oid));
        let on = |field| LinkOn { component: pe_sim::ComponentId(9), field, element: 0 };
        let link = |from, field, to| (oid(from), Link { on: on(field), to: oid(to), shared: field == 3 });
        m.links = vec![
            link(31, 0, 34), // the button works the chair,
            link(36, 0, 32), // the cat watches the shelf,
            link(31, 1, 32), // which the button is a part of the same house as,
            link(31, 2, 8),  // and a lamp in town,
            link(33, 3, 10), // in a material somebody else has too,
            link(34, 1, 92), // and one that is gone.
        ];
        let copies = |m: &Mem, op: Json| {
            let r = resolve_tx(m, &tx(json!([op])), &none).unwrap_or_else(|f| panic!("{}", f.message));
            let (mut made, mut links) = (vec![], vec![]);
            for o in &r.ops {
                match o {
                    ROp::Copy { source: Obj::Existing(x), new, parent, size, of } => {
                        let ids: Vec<_> =
                            m.copied_with(*x, usize::MAX).into_iter().map(pe_core::ObjectId::from).collect();
                        assert_eq!(*of, pe_world::edit::copied_mark(&ids), "what was counted is what is meant");
                        made.push((x.0[15], *new, *parent, *size))
                    }
                    ROp::Link { target: Obj::New(a), link, to: Obj::New(b) } => links.push((*a, link.field, *b)),
                    o => panic!("{o:?}"),
                }
            }
            assert_eq!((r.new_count, r.count), (made.iter().map(|c| c.3).sum(), u64::from(r.new_count)));
            links.sort();
            (made, links, r.partial.map(|p| p.message))
        };
        let table = Obj::Existing(oid(1));
        let twice = json!({"op": "duplicate", "id": "/Town/House", "parent": "/Table", "count": 2});
        let (made, links, said) = copies(&m, twice);
        // The house, button and shelf are 0, 1 and 2, the chair 3 and its seat 4, the cup 5 and the cat 6.
        let of = |k: u32| {
            [
                (30, k, table, 3),
                (34, k + 3, Obj::New(k), 2),
                (33, k + 5, Obj::New(k + 2), 1),
                (36, k + 6, Obj::New(k + 4), 1),
            ]
        };
        assert_eq!(made, [of(0), of(7)].concat());
        assert_eq!(links, [(1, 0, 3), (6, 0, 2), (8, 0, 10), (13, 0, 9)]);
        assert_eq!(
            said.unwrap(),
            "Copied \"House\" and the 3 loose things on it that are here. Anything farther away isn't copied. The copy \
             is still linked to one thing that wasn't copied."
        );
        // Into a part of itself it goes once; into the chair, which is copied after it, or twice, it would change its own source.
        let into = |to: &str, count: u32| json!({"op": "duplicate", "id": "/Town/House", "parent": to, "count": count});
        assert_eq!(copies(&m, into("/Town/House/Shelf", 1)).0[0], (30, 0, Obj::Existing(oid(32)), 3));
        for op in [into("/Town/House/Chair", 1), into("/Town/House/Shelf", 2)] {
            let f = resolve_tx(&m, &tx(json!([op])), &none).unwrap_err();
            assert_eq!(f.code, RefusalCode::Invalid, "{}", f.message);
            assert!(f.message.contains("yet to copy"), "{}", f.message);
        }
        // Farther away than the range, and with it what is on it; and a car that isn't all here.
        m.add(37, "Car", Some(30), &["Transform", "Shape"], [0.0; 3]);
        let part = m.part.as_mut().unwrap();
        part.cars.insert(oid(37));
        part.far.insert(oid(34));
        m.links.clear();
        let one = |id: &str| json!({"op": "duplicate", "id": id, "parent": "/Table"});
        let (made, _, said) = copies(&m, one("/Town/House"));
        assert_eq!(made, [(30, 0, table, 3), (33, 3, Obj::New(2), 1)]);
        assert_eq!(
            said.unwrap(),
            "Copied \"House\" and the loose thing on it that is here. Anything farther away isn't copied. \"Car\" isn't \
             copied, since a part of it is out of range."
        );
        for id in ["/Town/House/Car", "/Town/House/Chair"] {
            let f = resolve_tx(&m, &tx(json!([one(id)])), &none).unwrap_err();
            assert_eq!(f.code, RefusalCode::NotHere, "{id}");
            assert!(f.message.contains("copied as a whole"), "{id}: {}", f.message);
        }
        for (n, name, on) in [(40, "Cart", None), (41, "Hutch", Some(40)), (42, "Rabbit", Some(41))] {
            m.add(n, name, on, &["Transform", "Shape"], [0.0; 3]);
            m.part.as_mut().unwrap().things.insert(oid(n));
        }
        // An op before it that alters its parts or links: what is copied would be another thing than what was read here.
        let house = |id: &str| json!({"op": "duplicate", "id": id, "parent": "/Table"});
        let after = |op: Json, id: &str| resolve_tx(&m, &tx(json!([op, house(id)])), &none);
        let set = |id: &str, field: &str| json!({"op": "set", "id": id, "field": field, "value": null});
        for op in [
            set("/Town/House/Button", "Button.target"),
            set("/Town/House/Shelf/Cup", "Body.kind"),
            set("/Town/House/Button", "Light@engine.kind"),
            set("/Town", "Body.kind"),
            json!({"op": "add", "id": "/Town/House/Shelf", "component": "Light"}),
            json!({"op": "remove", "id": "/Town/House/Shelf", "component": "Shape"}),
        ] {
            let f = after(op.clone(), "/Town/House").expect_err(&op.to_string());
            assert_eq!((f.code, f.op), (RefusalCode::Invalid, Some(1)), "{op}: {}", f.message);
            assert!(f.message.contains("copy it first"), "{op}: {}", f.message);
        }
        for op in [set("/Town/House/Button", "Shape.color"), set("/Table", "Body.kind"), set("/Table", "Button.target")]
        {
            assert!(after(op.clone(), "/Town/House").is_ok(), "{op}");
        }
        // Of one piece, a link is copied as it is by then.
        assert!(after(set("/Town/House/Shelf/Cup", "Button.target"), "/Town/House/Shelf/Cup").is_ok());
        assert!(after(set("/Town/House/Shelf/Cup", "Body.kind"), "/Town/House/Shelf/Cup").is_err());
        // Taken off something that brings along all that is on it, a thing doesn't bring its own along any more.
        let off = |id: &str| json!({"op": "reparent", "id": id, "parent": "/Table"});
        for id in ["/Cart/Hutch", "/Cart/Hutch/Rabbit"] {
            let f = after(off("/Cart/Hutch"), id).expect_err(id);
            assert_eq!((f.code, f.op), (RefusalCode::Invalid, Some(1)), "{id}: {}", f.message);
            assert!(f.message.contains("copy it first"), "{id}: {}", f.message);
        }
        assert!(after(off("/Cart/Hutch"), "/Cart").is_err() && after(off("/Cart/Hutch"), "/Town/House").is_ok());
        assert!(
            after(off("/Town/House/Shelf/Cup"), "/Town/House/Shelf/Cup").is_ok(),
            "the house brings no loose thing"
        );
        // Nothing of the copy is a group yet, so a copy of it in the same change takes all of it.
        let again = json!([
            {"op": "duplicate", "id": "/Town/House", "parent": "/Table", "as": "$h"},
            {"op": "duplicate", "id": "$h", "as": "$h2"},
        ]);
        let r = resolve_tx(&m, &tx(again), &none).unwrap();
        assert_eq!(r.ops[2], ROp::Copy { source: Obj::New(0), new: 4, parent: table, size: 4, of: 0 });
        // In a whole world it's one copy with everything, as ever.
        m.part = None;
        let (made, _, said) = copies(&m, one("/Town/House"));
        assert_eq!((made, said), (vec![(30, 0, table, 8)], None));
    }

    #[test]
    fn the_demo_script_resolves() {
        let m = with_templates();
        let r = resolve_tx(
            &m,
            &tx(json!([
                {"op": "create", "as": "$cube", "parent": "/Table", "name": "Red cube", "template": "box",
                 "components": {"Appearance": {"base": "#d22b2b"}}},
                {"op": "set", "where": {"has": "Ball"}, "max": 1000, "field": "Appearance.base", "value": "#2b5bd2"},
                {"op": "duplicate", "id": "$cube", "as": "$copy"},
                {"op": "set", "id": "$copy", "field": "Transform.position", "value": {"relative_to": "$cube", "offset": [0.3, 0, 0]}},
                {"op": "delete", "id": oid(2).to_string()}
            ])),
            &none,
        )
        .unwrap();
        assert_eq!(r.refs, BTreeMap::from([("$cube".to_string(), 0), ("$copy".to_string(), 1)]));
        assert_eq!(r.new_count, 2);
        assert_eq!(r.ops.len(), 1 + 3 + 1 + 1 + 1);
        assert!(matches!(r.ops[0], ROp::Create { new: 0, template: Some(_), parent: Obj::Existing(_), .. }));
        assert!(matches!(
            r.ops[4],
            ROp::Copy { source: Obj::New(0), new: 1, parent: Obj::Existing(_), size: 1, of: 0 }
        ));
        // Preconditions: only the deleted lamp. The table is the create's parent (none, M2 (a)); the balls are plain
        // writes.
        assert_eq!(r.preconditions.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [oid(2)]);
        assert_eq!(r.count, 1 + 3 + 1 + 1 + 1);
    }

    #[test]
    fn default_versions_come_from_the_connection_then_the_base() {
        let m = Mem::pit(1);
        let seen = |id: ObjectId| (id == oid(1)).then(|| Version("v:seen".into()));
        let r = resolve_tx(
            &m,
            &tx(json!([
                {"op": "set", "id": "/Table", "field": "Shape.a", "value": 1},
                {"op": "set", "id": "/Ball 0", "field": "Ball.a", "value": 1},
                {"op": "delete", "id": "/Table/Lamp", "if_version": "any"}
            ])),
            &seen,
        );
        // "/Table/Lamp" is ambiguous: two lamps.
        let e = r.unwrap_err();
        assert_eq!((e.code, e.op), (RefusalCode::Ambiguous, Some(2)));
        assert_eq!(e.details.unwrap()["matches"].as_array().unwrap().len(), 2);
        let r = resolve_tx(
            &m,
            &tx(json!([
                {"op": "set", "id": "/Table", "field": "Shape.a", "value": 1},
                {"op": "set", "id": "/Ball 0", "field": "Ball.a", "value": 1},
                {"op": "delete", "id": oid(3).to_string(), "if_version": "any"},
                {"op": "delete", "id": oid(2).to_string(), "if_version": "v:explicit"}
            ])),
            &seen,
        )
        .unwrap();
        assert_eq!(
            r.preconditions,
            vec![
                (oid(1), Version("v:seen".into())),
                (oid(10), Version(format!("v:{:016x}", 10))),
                (oid(2), Version("v:explicit".into())),
            ]
        );
    }

    #[test]
    fn copies_reserve_their_subtree() {
        let m = with_templates();
        let r = resolve_tx(
            &m,
            &tx(json!([
                {"op": "create", "as": "$l", "parent": "/Table", "name": "Lamp 3", "template": "lamp"},
                {"op": "create", "as": "$after", "parent": "/Table", "name": "x"}
            ])),
            &none,
        )
        .unwrap();
        // The lamp template has two objects (lamp, bulb): indices 0 and 1; the next create is 2.
        assert_eq!(r.refs["$after"], 2);
        let r = resolve_tx(
            &m,
            &tx(json!([{"op": "duplicate", "id": "/Table", "as": "$t2", "parent": "/Templates"}, {"op": "create", "as": "$n", "parent": "$t2", "name": "y"}])),
            &none,
        )
        .unwrap();
        assert_eq!(r.refs["$n"], 4); // table + two lamps + shade = 4 indices
    }

    #[test]
    fn refusals_name_their_op() {
        let m = Mem::pit(5);
        let cases: Vec<(Json, RefusalCode, u32)> = vec![
            (json!([{"op": "set", "id": "$nope", "field": "A.b", "value": 1}]), RefusalCode::InChange, 0),
            (json!([{"op": "set", "id": "/Missing", "field": "A.b", "value": 1}]), RefusalCode::NotFound, 0),
            (json!([{"op": "set", "where": {"has": "Ball"}, "field": "A.b", "value": 1}]), RefusalCode::Invalid, 0),
            (
                json!([{"op": "set", "where": {"has": "Ball"}, "max": 4, "field": "A.b", "value": 1}]),
                RefusalCode::TooMany,
                0,
            ),
            (
                json!([{"op": "create", "as": "$a", "parent": "/Table", "name": "a"}, {"op": "create", "as": "$a", "parent": "/Table", "name": "b"}]),
                RefusalCode::InChange,
                1,
            ),
            (
                json!([{"op": "set", "id": "/Table", "field": "Transform.position", "value": {"relative_to": "parent", "offset": [0, 0, 0]}}]),
                RefusalCode::Invalid,
                0,
            ),
            (
                json!([{"op": "reparent", "where": {"has": "Ball"}, "max": 9, "parent": "/Table"}]),
                RefusalCode::Invalid,
                0,
            ),
            (json!([{"op": "set", "id": "me", "field": "A.b", "value": 1}]), RefusalCode::Invalid, 0),
            (json!([{"op": "create", "parent": "/Table", "name": "c", "template": "nope"}]), RefusalCode::NotFound, 0),
        ];
        for (ops, code, op) in cases {
            let e = resolve_tx(&m, &tx(ops.clone()), &none).unwrap_err();
            assert_eq!((e.code, e.op), (code, Some(op)), "{ops}: {}", e.message);
        }
        let e = resolve_tx(&m, &tx(json!([{"op": "set", "id": "/Table", "field": "Transform.position", "value": {"relative_to": "parent", "offset": [0, 0, 0]}}])), &none).unwrap_err();
        assert_eq!(e.message, "\"Table\" has no parent; name a frame.");
    }

    #[test]
    fn the_op_limit_counts_expanded_ops() {
        let mut m = Mem { frame: 1, ..Mem::default() };
        for i in 0..200u8 {
            m.add(i, &format!("b{i}"), None, &["Ball"], [0.0; 3]);
        }
        let one = json!({"op": "set", "where": {"has": "Ball"}, "max": 1000, "field": "Ball.a", "value": 1});
        let ops: Vec<Json> = std::iter::repeat_n(one, 21).collect(); // 21 x 200 = 4,200 > 4,096
        let e = resolve_tx(&m, &tx(Json::Array(ops)), &none).unwrap_err();
        assert_eq!(e.code, RefusalCode::TooLarge);
        let _ = (At::default(), Selector::Has(String::new())); // types used by neighbours' tests
    }

    // Review M1: a copy reserves an index per object it brings, so the objects one change creates are capped and
    // checked before anything is reserved. Before the fix, these 4,096 copies of a 1,000-object subtree reserved
    // about 4 M indices and were accepted.
    #[test]
    fn copies_are_capped_by_the_objects_they_create() {
        let b = Big::wide(2, 999); // two roots of 1,000 objects each
        let src = bid(0).to_string();
        let to = bid(1_000).to_string();
        let one = json!({"op": "duplicate", "id": src, "parent": to});
        let t = std::time::Instant::now();
        let e = resolve_tx(&b, &tx(Json::Array(std::iter::repeat_n(one.clone(), 4_096).collect())), &none).unwrap_err();
        assert_eq!((e.code, e.op), (RefusalCode::TooLarge, Some(65)), "{}", e.message); // the 66th copy passes 65,536
        assert_eq!(e.details, Some(json!({ "limit": 65_536 })));
        assert!(t.elapsed().as_secs() < 10, "took {:?}", t.elapsed());
        // Within the cap it resolves, and a copy of a new copy counts the new subtree.
        let ok = resolve_tx(&b, &tx(Json::Array(std::iter::repeat_n(one, 65).collect())), &none).unwrap();
        assert_eq!((ok.new_count, ok.count), (65_000, 65_000));
        let chain = json!([
            {"op": "duplicate", "id": bid(0).to_string(), "parent": bid(1_000).to_string(), "as": "$a"},
            {"op": "duplicate", "id": "$a", "parent": bid(1_000).to_string()},
        ]);
        assert_eq!(resolve_tx(&b, &tx(chain), &none).unwrap().new_count, 2_000);
    }

    // design-reviewer M1: an explicit if_version wins over a default, and two different explicit ones are refused.
    #[test]
    fn explicit_versions_win_and_must_agree() {
        let m = Mem::pit(0);
        let t = oid(1).to_string();
        let seen = |_: ObjectId| Some(Version("v:seen".into()));
        let ops = json!([
            {"op": "set", "id": t, "field": "Shape.a", "value": 1},
            {"op": "delete", "id": t, "if_version": "v:explicit"},
        ]);
        let r = resolve_tx(&m, &tx(ops), &seen).unwrap();
        assert_eq!(r.preconditions, [(oid(1), Version("v:explicit".into()))]);
        let ops = json!([
            {"op": "set", "id": t, "field": "Shape.a", "value": 1, "if_version": "v:one"},
            {"op": "set", "id": t, "field": "Shape.a", "value": 2, "if_version": "v:two"},
        ]);
        let e = resolve_tx(&m, &tx(ops), &seen).unwrap_err();
        assert_eq!((e.code, e.op), (RefusalCode::Invalid, Some(1)), "{}", e.message);
        assert_eq!(e.object.map(|o| o.name).as_deref(), Some("Table"));
        let ops = json!([
            {"op": "set", "id": t, "field": "Shape.a", "value": 1, "if_version": "v:one"},
            {"op": "set", "id": t, "field": "Shape.a", "value": 2, "if_version": "any"},
            {"op": "set", "id": t, "field": "Shape.a", "value": 3, "if_version": "v:one"},
        ]);
        assert_eq!(resolve_tx(&m, &tx(ops), &seen).unwrap().preconditions, [(oid(1), Version("v:one".into()))]);
    }

    // M2 (a), coordinator: a parent an op attaches to gets no precondition; the reparented object keeps
    // its own.
    #[test]
    fn a_parent_gets_no_precondition() {
        let m = Mem::pit(1);
        let ops = json!([
            {"op": "create", "parent": "/Table", "name": "Cup"},
            {"op": "reparent", "id": "/Ball 0", "parent": "/Table"},
            {"op": "duplicate", "id": "/Ball 0", "parent": "/Table"},
        ]);
        let r = resolve_tx(&m, &tx(ops), &none).unwrap();
        assert_eq!(r.preconditions, [(oid(10), Version(format!("v:{:016x}", 10)))]);
    }

    // design-reviewer M3: resolution cost is bounded: input ops up front, `where` results memoised per selector,
    // and a budget of objects examined.
    #[test]
    fn resolution_cost_is_bounded() {
        let b = Big::wide(1, 99_999);
        let t = std::time::Instant::now();
        let none_match = |n: u32| json!({"op": "delete", "where": {"has": format!("Nothing{n}")}, "max": 1});
        // 500 distinct selectors matching nothing: refused once the examined objects pass the budget.
        let e = resolve_tx(&b, &tx(Json::Array((0..500).map(none_match).collect())), &none).unwrap_err();
        assert_eq!((e.code, e.op), (RefusalCode::TooLarge, Some(10)), "{}", e.message);
        assert_eq!(e.details, Some(json!({ "limit": EXAMINE_MAX })));
        // The same selector repeated is examined once.
        let r = resolve_tx(&b, &tx(Json::Array((0..500).map(|_| none_match(0)).collect())), &none).unwrap();
        assert!(r.ops.is_empty());
        // More input ops than pe-world allows are refused before any work, naming no op.
        let many = Json::Array((0..4_097).map(|_| json!({"op": "delete", "id": bid(1).to_string()})).collect());
        let e = resolve_tx(&b, &tx(many), &none).unwrap_err();
        assert_eq!((e.code, e.op), (RefusalCode::TooLarge, None));
        assert!(t.elapsed().as_secs() < 10, "took {:?}", t.elapsed());
    }

    // design-reviewer M3 gap: paths in plain ids, parents and attach lists, and inside a selector, are charged to
    // the same budget.
    #[test]
    fn path_walks_in_a_change_are_charged() {
        let b = Big::wide(1, 99_999);
        let t = std::time::Instant::now();
        let globs: Vec<Json> = (0..200).map(|_| json!("/**/zzz")).collect();
        let e = resolve_tx(&b, &tx(json!([{"op": "delete", "where": {"ids": globs}, "max": 10}])), &none).unwrap_err();
        assert_eq!((e.code, e.op), (RefusalCode::TooLarge, Some(0)), "{}", e.message);
        // Plain ids by a glob that resolves to one object each: refused once the visits pass the budget.
        // About 200,000 visits each, so the sixth passes 1,000,000.
        let ops: Vec<Json> = (0..100).map(|_| json!({"op": "delete", "id": "/**/Root", "if_version": "any"})).collect();
        let e = resolve_tx(&b, &tx(Json::Array(ops)), &none).unwrap_err();
        assert_eq!((e.code, e.op), (RefusalCode::TooLarge, Some(5)), "{}", e.message);
        assert!(t.elapsed().as_secs() < 10, "took {:?}", t.elapsed());
    }

    // design-reviewer: a duplicate whose source subtree an earlier op changed is refused up front,
    // since pe-world's size check would refuse it as stale on every retry.
    #[test]
    fn a_copy_of_a_subtree_changed_earlier_is_refused() {
        let m = Mem::pit(2);
        let refused = |ops: Json| {
            let e = resolve_tx(&m, &tx(ops.clone()), &none).unwrap_err();
            assert_eq!(
                (e.code, e.op),
                (RefusalCode::Invalid, Some(ops.as_array().unwrap().len() as u32 - 1)),
                "{ops}: {}",
                e.message
            );
        };
        // Existing source: something created, copied, deleted or moved inside it, or moved out of it.
        refused(
            json!([{"op": "create", "parent": "/Table", "name": "Cup"}, {"op": "duplicate", "id": "/Table", "parent": "/Ball 0"}]),
        );
        refused(
            json!([{"op": "create", "parent": oid(2).to_string(), "name": "x"}, {"op": "duplicate", "id": "/Table", "parent": "/Ball 0"}]),
        );
        refused(
            json!([{"op": "duplicate", "id": "/Ball 1", "parent": "/Table"}, {"op": "duplicate", "id": "/Table", "parent": "/Ball 0"}]),
        );
        refused(
            json!([{"op": "delete", "id": oid(4).to_string()}, {"op": "duplicate", "id": "/Table", "parent": "/Ball 0"}]),
        );
        refused(
            json!([{"op": "reparent", "id": "/Ball 1", "parent": oid(2).to_string()}, {"op": "duplicate", "id": "/Table", "parent": "/Ball 0"}]),
        );
        refused(
            json!([{"op": "reparent", "id": oid(4).to_string(), "parent": "/Ball 1"}, {"op": "duplicate", "id": "/Table", "parent": "/Ball 0"}]),
        );
        // New source: an object moved under it, or out of it.
        refused(
            json!([{"op": "create", "as": "$box", "parent": "/Table", "name": "Box"}, {"op": "reparent", "id": "/Ball 0", "parent": "$box"}, {"op": "duplicate", "id": "$box"}]),
        );
        refused(json!([
            {"op": "create", "as": "$box", "parent": "/Table", "name": "Box"},
            {"op": "create", "as": "$lid", "parent": "$box", "name": "Lid"},
            {"op": "reparent", "id": "$lid", "parent": "/Table"},
            {"op": "duplicate", "id": "$box"}
        ]));
        // Fine: changes elsewhere, a copy first, and objects created under a new source (counted).
        let ok = |ops: Json| resolve_tx(&m, &tx(ops), &none).unwrap();
        ok(
            json!([{"op": "create", "parent": "/Ball 0", "name": "x"}, {"op": "duplicate", "id": "/Table", "parent": "/Ball 1"}]),
        );
        ok(
            json!([{"op": "duplicate", "id": "/Table", "parent": "/Ball 1"}, {"op": "create", "parent": "/Table", "name": "Cup"}]),
        );
        ok(
            json!([{"op": "set", "id": oid(4).to_string(), "field": "Transform.a", "value": 1}, {"op": "duplicate", "id": "/Table", "parent": "/Ball 1"}]),
        );
        let r = ok(json!([
            {"op": "create", "as": "$box", "parent": "/Table", "name": "Box"},
            {"op": "create", "parent": "$box", "name": "Lid"},
            {"op": "duplicate", "id": "$box"}
        ]));
        assert!(matches!(r.ops[2], ROp::Copy { source: Obj::New(0), new: 2, size: 2, .. }));
        assert_eq!(r.new_count, 4);
    }

    // Low 7 and chunks-reviewer L2: a new script's $ref is not an object.
    #[test]
    fn a_script_ref_is_not_an_object() {
        let m = Mem::pit(1);
        let code = json!({"op": "code", "id": "$spin", "source": "pub fn spin() {}"});
        for (op, field) in [
            (json!({"op": "duplicate", "id": "$spin"}), "duplicate"),
            (json!({"op": "set", "id": "$spin", "field": "Transform.a", "value": 1}), "set"),
            (json!({"op": "create", "parent": "$spin", "name": "x"}), "create"),
            (json!({"op": "code", "id": "$other", "source": "", "attach": ["$spin"]}), "attach"),
        ] {
            let e = resolve_tx(&m, &tx(json!([code, op])), &none).unwrap_err();
            assert_eq!((e.code, e.op), (RefusalCode::Invalid, Some(1)), "{field}: {}", e.message);
        }
    }

    // chunks-reviewer L1: a template is a direct child of /Templates by exact name; Low 6: a create counts the
    // objects it makes; Low 5: a label refusal names no op.
    #[test]
    fn templates_by_name_only() {
        let m = with_templates();
        for t in ["", "*", "**", "lamp/bulb", "bulb", "/lamp"] {
            let e =
                resolve_tx(&m, &tx(json!([{"op": "create", "parent": "/Table", "name": "x", "template": t}])), &none)
                    .unwrap_err();
            assert_eq!(e.code, RefusalCode::NotFound, "{t:?}");
        }
        let r =
            resolve_tx(&m, &tx(json!([{"op": "create", "parent": "/Table", "name": "x", "template": "lamp"}])), &none)
                .unwrap();
        assert_eq!((r.new_count, r.count), (2, 2));
        let mut two = with_templates();
        two.add(60, "Templates", None, &[], [0.0; 3]);
        let e =
            resolve_tx(&two, &tx(json!([{"op": "create", "parent": "/Table", "name": "x", "template": "box"}])), &none)
                .unwrap_err();
        assert_eq!(e.code, RefusalCode::Ambiguous);
        let long: Transaction = serde_json::from_value(json!({ "label": "x".repeat(201), "ops": [] })).unwrap();
        assert_eq!(resolve_tx(&m, &long, &none).unwrap_err().op, None);
    }

    #[test]
    fn a_new_script_and_its_attachments() {
        let m = Mem::pit(1);
        let r = resolve_tx(
            &m,
            &tx(json!([{"op": "code", "id": "$spin", "source": "pub fn spin() {}", "attach": ["/Ball 0"]}])),
            &none,
        )
        .unwrap();
        assert!(matches!(&r.ops[0], ROp::Code { script: Script::New(0), if_version: None, .. }));
        assert_eq!(r.ops[1], ROp::Tag { script: Script::New(0), target: Obj::Existing(oid(10)), on: true });
        // Its own index space: a new object after it is still new object 0.
        assert_eq!((r.script_refs.get("$spin"), r.new_count), (Some(&0), 0));
    }

    #[test]
    fn scripts_are_named_by_asset_id_and_one_commit_per_change() {
        let m = Mem::pit(1);
        let a = format!("a:{}", "ab".repeat(32));
        assert_eq!(parse_asset(&a), Some([0xab; 32]));
        assert_eq!(asset_text(&[0xab; 32]), a);
        for bad in ["a:AB", "o:00000000000000000000000000000001", "/Ball 0"] {
            assert_eq!(parse_asset(bad), None);
            let e = resolve_tx(&m, &tx(json!([{"op": "code", "id": bad, "source": ""}])), &none).unwrap_err();
            assert_eq!((e.code, e.op), (RefusalCode::Invalid, Some(0)), "{bad}");
        }
        let r = resolve_tx(
            &m,
            &tx(json!([
                {"op": "code", "id": a, "source": "", "if_version": "v:1"},
                {"op": "detach", "script": a, "from": ["/Ball 0"]},
                {"op": "attach", "script": a, "to": ["/Ball 0"], "mode": "linked"},
            ])),
            &none,
        )
        .unwrap();
        assert!(matches!(&r.ops[0], ROp::Code { script: Script::Existing(_), if_version: Some(_), .. }));
        let s = Script::Existing([0xab; 32]);
        assert_eq!(
            r.ops[1..],
            [
                ROp::Tag { script: s, target: Obj::Existing(oid(10)), on: false },
                ROp::Tag { script: s, target: Obj::Existing(oid(10)), on: true },
            ]
        );
        let code = |id: &str| json!({"op": "code", "id": id, "source": ""});
        let shader = |id: &str| json!({"op": "shader", "id": id, "name": "Water", "source": ""});
        for two in [[code("$a"), code("$b")], [code("$a"), shader("$b")], [shader("$a"), shader("$b")]] {
            assert_eq!(resolve_tx(&m, &tx(json!(two)), &none).unwrap_err().op, Some(1));
        }
        let unnamed = json!([{"op": "shader", "id": "$a", "source": ""}]);
        assert_eq!(resolve_tx(&m, &tx(unnamed), &none).unwrap_err().code, RefusalCode::Invalid);
        let later = resolve_tx(&m, &tx(json!([{"op": "shader", "id": a, "source": ""}])), &none).unwrap();
        assert!(matches!(&later.ops[0], ROp::Shader { script: Script::Existing(_), name: None, .. }));
        // A mode is required.
        assert!(
            serde_json::from_value::<Transaction>(
                json!({"label": "x", "ops": [{"op": "attach", "script": a, "to": ["/Ball 0"]}]})
            )
            .is_err()
        );
        // A new script's $name is not an object.
        let e =
            resolve_tx(&m, &tx(json!([{"op": "code", "id": "$s", "source": ""}, {"op": "delete", "id": "$s"}])), &none)
                .unwrap_err();
        assert_eq!((e.code, e.op), (RefusalCode::Invalid, Some(1)));
    }
}
