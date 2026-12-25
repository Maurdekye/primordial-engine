//! `query` over one snapshot (api.md 5.2): references and paths, selectors, paging, field projection and inlined
//! children. Selector resolution here is also what `apply` uses to expand a `where` into explicit ids (api.md 5.3).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashSet};

use pe_seams::world_api::{
    ApiError, At, AtName, Bounds, Cursor, ErrorCode, Json, ObjRef, ObjectBrief, ObjectId, ObjectView, Query,
    QueryResult, QuerySummary, Selector, Version,
};

use crate::ports::{ObjInfo, Snapshot, SnapshotSource};
use crate::reach::{Is, not_here, partial};

pub const LIMIT_DEFAULT: u32 = 50;
pub const LIMIT_MAX: u32 = 256;
/// A summary's page of ids and names: at most this many (api.md 5.2).
pub const SUMMARY_LIMIT_MAX: u32 = 1000;
/// A page's size cap, in bytes of JSON (api.md 5.2): under Claude Code's default limit for one tool result (25,000
/// tokens), so an agent never gets a result its harness saves to a file instead (F6 and the agent-tooling item of
/// the M1 recordings: 312 KB and 619 KB pages).
pub const PAGE_BYTES: usize = 48_000;
/// The most objects one result may inline as children, all levels together.
pub const INLINE_MAX: usize = 2_000;

/// What a reference names in one snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Named {
    One(ObjectId),
    /// A path that matches several objects (names need not be unique).
    Many(Vec<ObjectId>),
    None,
    /// `"me"`: the player the caller acts for, not an object of the world.
    Me,
}

/// How many objects one call (a query) or one change (an apply's resolution) may visit: every node a path walk,
/// a subtree walk or a selector's candidate scan touches is charged (design-reviewer M3). Walks stop early once it is
/// spent, and the caller refuses with `too_large`; a partial result is never used.
///
/// In a part of the world it also keeps what the call named and didn't find, for [`crate::reach::not_here`].
pub struct Budget {
    used: Cell<usize>,
    limit: usize,
    missed: RefCell<Vec<ObjRef>>,
}

/// The objects one query or one change may visit (provisional [I]; about 0.15 s in release at 150 ns an object).
pub const EXAMINE_MAX: usize = 1_000_000;

impl Budget {
    pub fn new(limit: usize) -> Budget {
        Budget { used: Cell::new(0), limit, missed: RefCell::default() }
    }
    pub fn unlimited() -> Budget {
        Budget::new(usize::MAX)
    }
    /// Charges `n` visits; false once the budget is spent.
    pub fn charge(&self, n: usize) -> bool {
        self.used.set(self.used.get().saturating_add(n));
        !self.over()
    }
    pub fn over(&self) -> bool {
        self.used.get() > self.limit
    }
    fn miss(&self, r: &ObjRef) {
        let mut missed = self.missed.borrow_mut();
        if !missed.contains(r) {
            missed.push(r.clone());
        }
    }
    /// The ids and paths the call named that aren't here, each once.
    pub fn missed(&self) -> Vec<ObjRef> {
        self.missed.borrow().clone()
    }
    pub fn used(&self) -> usize {
        self.used.get()
    }
    pub fn limit(&self) -> usize {
        self.limit
    }
}

impl Default for Budget {
    fn default() -> Self {
        Budget::new(EXAMINE_MAX)
    }
}

fn kids(snap: &dyn Snapshot, p: Option<ObjectId>, b: &Budget) -> Vec<ObjectId> {
    let k = match p {
        None => snap.roots(),
        Some(id) => snap.children(id),
    };
    b.charge(k.len());
    k
}

/// Appends `id`'s descendants in pre-order. Iterative with an explicit stack, so a deep hierarchy can't overflow the
/// worker's stack (a stack overflow aborts the process; it is not a panic). `expanded` skips subtrees already walked,
/// so overlapping walks stay linear. Charges each node visited, and stops once the budget is spent.
fn descendants(
    snap: &dyn Snapshot,
    id: ObjectId,
    expanded: &mut BTreeSet<ObjectId>,
    out: &mut Vec<ObjectId>,
    b: &Budget,
) {
    let mut stack: Vec<ObjectId> = kids(snap, Some(id), b).into_iter().rev().collect();
    while let Some(c) = stack.pop() {
        if b.over() {
            return;
        }
        if !expanded.insert(c) {
            continue;
        }
        out.push(c);
        stack.extend(kids(snap, Some(c), b).into_iter().rev());
    }
}

/// Every object a path names: `/A/B` by names from the roots; `*` is any one level, `**` any depth (zero or more).
pub fn walk_path(snap: &dyn Snapshot, path: &str) -> Vec<ObjectId> {
    walk_path_in(snap, path, &Budget::unlimited())
}

/// `walk_path`, charging every node it visits to `b`.
pub fn walk_path_in(snap: &dyn Snapshot, path: &str, b: &Budget) -> Vec<ObjectId> {
    let segs: Vec<&str> = path.trim_start_matches('/').split('/').filter(|s| !s.is_empty()).collect();
    // The current set holds "parents to look under"; None stands for the virtual root above the roots.
    let mut level: Vec<Option<ObjectId>> = vec![None];
    for seg in segs {
        let mut next: Vec<Option<ObjectId>> = vec![];
        let mut seen = BTreeSet::new();
        let mut expanded = BTreeSet::new();
        let mut push = |id: ObjectId, next: &mut Vec<Option<ObjectId>>| {
            if seen.insert(id) {
                next.push(Some(id));
            }
        };
        for p in &level {
            if b.over() {
                return vec![];
            }
            match seg {
                "*" => kids(snap, *p, b).into_iter().for_each(|c| push(c, &mut next)),
                "**" => {
                    // Zero levels: the parents themselves stay candidates for the next segment. Each subtree is
                    // walked once per segment (`expanded`), so `/**/**` stays linear.
                    let mut all = vec![];
                    match p {
                        Some(id) => {
                            all.push(*id);
                            if expanded.insert(*id) {
                                descendants(snap, *id, &mut expanded, &mut all, b);
                            }
                        }
                        None => {
                            next.push(None); // zero levels: the virtual root stays, so `/**/X` finds a root X
                            for c in kids(snap, None, b) {
                                if expanded.insert(c) {
                                    all.push(c);
                                    descendants(snap, c, &mut expanded, &mut all, b);
                                }
                            }
                        }
                    }
                    all.into_iter().for_each(|c| push(c, &mut next));
                }
                name => kids(snap, *p, b)
                    .into_iter()
                    .filter(|id| snap.info(*id).is_some_and(|i| i.name == name))
                    .for_each(|c| push(c, &mut next)),
            }
        }
        level = next;
    }
    if b.over() {
        return vec![];
    }
    level.into_iter().flatten().collect()
}

/// Resolves an id, a path or `"me"`. `$ref`s belong to a transaction and resolve there.
pub fn resolve(snap: &dyn Snapshot, r: &ObjRef) -> Named {
    resolve_in(snap, r, &Budget::unlimited())
}

/// `resolve`, charging a path's walk to `b`. When `b` is spent the answer is meaningless; the caller refuses.
pub fn resolve_in(snap: &dyn Snapshot, r: &ObjRef, b: &Budget) -> Named {
    let named = resolve_here(snap, r, b);
    if named == Named::None && snap.reach().is_some() && (r.0.starts_with('/') || ObjectId::parse(&r.0).is_some()) {
        b.miss(r);
    }
    named
}

fn resolve_here(snap: &dyn Snapshot, r: &ObjRef, b: &Budget) -> Named {
    let s = r.0.as_str();
    if s == "me" {
        return Named::Me;
    }
    if let Some(id) = ObjectId::parse(s) {
        b.charge(1);
        return if snap.info(id).is_some() { Named::One(id) } else { Named::None };
    }
    if s.starts_with('/') {
        let hits = walk_path_in(snap, s, b);
        return match hits.len() {
            0 => Named::None,
            1 => Named::One(hits[0]),
            _ => Named::Many(hits),
        };
    }
    Named::None
}

fn refs_to_ids(snap: &dyn Snapshot, r: &ObjRef, b: &Budget) -> Vec<ObjectId> {
    match resolve_in(snap, r, b) {
        Named::One(id) => vec![id],
        Named::Many(v) => v,
        Named::None | Named::Me => vec![],
    }
}

/// A selector with its references, paths and subtrees resolved once against one snapshot, so testing a candidate
/// is a set lookup or a field compare, never a path walk per candidate. Sets keep their walk order too, so the
/// candidates need no second walk.
enum Compiled<'a> {
    /// Id, Ids and Path: exactly these objects, in the order named.
    Set(BTreeSet<ObjectId>, Vec<ObjectId>),
    Name(&'a str),
    /// Lower-cased once.
    NameLike(String),
    Has(&'a str),
    /// `of` resolved to an id when it was a path (the port still resolves `"me"` and ids).
    Near(ObjRef, f64),
    /// The parents, in the order named.
    ChildOf(BTreeSet<ObjectId>, Vec<ObjectId>),
    /// Every object strictly under the named ones, in walk order.
    Under(BTreeSet<ObjectId>, Vec<ObjectId>),
    All(Vec<Compiled<'a>>),
}

fn subtree_below(snap: &dyn Snapshot, roots: &[ObjectId], b: &Budget) -> Vec<ObjectId> {
    let mut expanded = BTreeSet::new();
    let mut out = vec![];
    for r in roots {
        descendants(snap, *r, &mut expanded, &mut out, b);
    }
    out
}

fn ordered(v: Vec<ObjectId>) -> (BTreeSet<ObjectId>, Vec<ObjectId>) {
    let mut set = BTreeSet::new();
    let v: Vec<ObjectId> = v.into_iter().filter(|id| set.insert(*id)).collect();
    (set, v)
}

/// Whether a path is a search: with `*` in it, it lists what is there rather than naming one thing.
fn searches(path: &str) -> bool {
    path.starts_with('/') && path.split('/').any(|s| s == "*" || s == "**")
}

/// How the objects `refs` name stand: a path with `*` in it can name some that aren't here. An id, or a path without, is
/// for one object, and that one is told of ([`Budget::missed`]).
fn named_by(snap: &dyn Snapshot, refs: &[ObjRef]) -> Is {
    if snap.reach().is_some() && refs.iter().any(|r| searches(&r.0)) { Is::Elsewhere } else { Is::Here }
}

/// How the children of `parents` stand: all here, unless one of them only groups things that may lie anywhere.
fn below(snap: &dyn Snapshot, parents: &[ObjectId]) -> Is {
    let whole = snap.reach().is_none_or(|r| parents.iter().all(|p| r.whole(*p)));
    if whole { Is::Here } else { Is::Elsewhere }
}

/// The selector, and how what it selects stands: [`Is::Here`] if nothing that isn't here can match, but for what it names
/// itself and isn't here either ([`Budget::missed`]). `named` gets the objects it names directly, by an id or a path that doesn't
/// search: those are there whether they are switched off or not (api.md 5.2).
fn compile<'a>(snap: &dyn Snapshot, s: &'a Selector, b: &Budget, named: &mut BTreeSet<ObjectId>) -> (Compiled<'a>, Is) {
    let anywhere = if snap.reach().is_some() { Is::Elsewhere } else { Is::Here };
    let mut is = Is::Here;
    let c = match s {
        Selector::Id(r) => {
            is = named_by(snap, std::slice::from_ref(r));
            let (s, v) = ordered(refs_to_ids(snap, r, b));
            if !searches(&r.0) {
                named.extend(&s);
            }
            Compiled::Set(s, v)
        }
        Selector::Ids(rs) => {
            is = named_by(snap, rs);
            let mut all = vec![];
            for r in rs {
                if b.over() {
                    break;
                }
                let ids = refs_to_ids(snap, r, b);
                if !searches(&r.0) {
                    named.extend(&ids);
                }
                all.extend(ids);
            }
            let (s, v) = ordered(all);
            Compiled::Set(s, v)
        }
        Selector::Path(p) => {
            is = anywhere;
            let (s, v) = ordered(walk_path_in(snap, p, b));
            if !searches(p) {
                named.extend(&s);
            }
            Compiled::Set(s, v)
        }
        Selector::Name(n) => {
            is = anywhere;
            Compiled::Name(n)
        }
        Selector::NameLike(n) => {
            is = anywhere;
            Compiled::NameLike(n.to_lowercase())
        }
        Selector::Has(t) => {
            is = anywhere;
            Compiled::Has(t)
        }
        Selector::Near(n) => {
            let named = resolve_in(snap, &n.of, b);
            let center = match &named {
                Named::One(id) => Some(*id),
                Named::Me => snap.me(),
                _ => None,
            };
            if let (Some(r), Some(center)) = (snap.reach(), center) {
                is = r.around(center, n.within_m);
            }
            let of = match named {
                Named::One(id) if n.of.0.starts_with('/') => ObjRef(id.to_string()),
                _ => n.of.clone(),
            };
            Compiled::Near(of, n.within_m)
        }
        Selector::ChildOf(r) => {
            let (s, v) = ordered(refs_to_ids(snap, r, b));
            is = below(snap, &v).max(named_by(snap, std::slice::from_ref(r)));
            Compiled::ChildOf(s, v)
        }
        Selector::Under(r) => {
            let tops = refs_to_ids(snap, r, b);
            is = below(snap, &tops).max(named_by(snap, std::slice::from_ref(r)));
            let (s, v) = ordered(subtree_below(snap, &tops, b));
            Compiled::Under(s, v)
        }
        Selector::All(v) => {
            // What matches has to match every part, so one part that is all here is enough.
            let (parts, stand): (Vec<_>, Vec<_>) = v.iter().map(|s| compile(snap, s, b, named)).unzip();
            is = stand.into_iter().min().unwrap_or(anywhere);
            Compiled::All(parts)
        }
    };
    (c, is)
}

impl Compiled<'_> {
    fn matches(&self, snap: &dyn Snapshot, id: ObjectId, info: &ObjInfo, disabled: bool) -> bool {
        match self {
            Compiled::Set(ids, _) | Compiled::Under(ids, _) => ids.contains(&id),
            Compiled::Name(n) => info.name == *n,
            Compiled::NameLike(n) => info.name.to_lowercase().contains(n.as_str()),
            Compiled::Has(t) => snap.has(info, t, disabled),
            Compiled::Near(of, within) => snap.distance(id, of).is_some_and(|d| d <= *within),
            Compiled::ChildOf(parents, _) => info.parent.is_some_and(|p| parents.contains(&p)),
            Compiled::All(v) => v.iter().all(|c| c.matches(snap, id, info, disabled)),
        }
    }

    /// A narrow candidate set, in a stable order, where this selector gives one.
    /// Charged by the caller, once, by its length.
    fn candidates(&self, snap: &dyn Snapshot) -> Option<Vec<ObjectId>> {
        match self {
            Compiled::Set(_, v) | Compiled::Under(_, v) => Some(v.clone()),
            Compiled::ChildOf(_, ps) => Some(ps.iter().flat_map(|p| snap.children(*p)).collect()),
            // The narrowest member of an `all` that has one.
            Compiled::All(cs) => cs.iter().filter_map(|c| c.candidates(snap)).min_by_key(|v| v.len()),
            _ => None,
        }
    }
}

/// Whether `id` satisfies the selector. Resolves the selector's references for this one call, so an `under` costs
/// its whole subtree each time; to test many objects use `select`, and a caller testing objects one by one (a watch
/// filter per changed object) should keep one compiled selector instead.
pub fn matches(snap: &dyn Snapshot, id: ObjectId, s: &Selector) -> bool {
    let (b, mut named) = (Budget::unlimited(), BTreeSet::new());
    let (c, _) = compile(snap, s, &b, &mut named);
    (named.contains(&id) || !snap.off(id)) && snap.info(id).is_some_and(|info| c.matches(snap, id, &info, false))
}

/// The objects a selector selects, in a stable order: a narrow candidate set where the selector gives one, else
/// every object, then the full predicate. `None` selects the roots (api.md 5.2). The selector's references, paths
/// and subtrees are resolved once per call. Unbounded; callers serving a request use `select_in`.
pub fn select(snap: &dyn Snapshot, s: Option<&Selector>) -> Vec<ObjectId> {
    match s {
        None => roots(snap, false),
        Some(s) => select_in(snap, s, false, &Budget::unlimited()),
    }
}

/// The root objects a query lists: those that are on, or all with `disabled`.
fn roots(snap: &dyn Snapshot, disabled: bool) -> Vec<ObjectId> {
    snap.roots().into_iter().filter(|r| disabled || !snap.off(*r)).collect()
}

/// `select`, charging every walk and every candidate examined to `b`. When `b` is spent the result is meaningless
/// (empty or partial); the caller refuses with `too_large`.
///
/// What is switched off is left out, objects and components, unless `disabled` asks for it too (api.md 5.2; the user,
/// 2026-12-24) or the selector names the object directly.
pub fn select_in(snap: &dyn Snapshot, s: &Selector, disabled: bool, b: &Budget) -> Vec<ObjectId> {
    select_told(snap, s, disabled, b).0
}

/// [`select_in`], with how what it selects stands: anything but [`Is::Here`], and there may be more that isn't here.
pub fn select_told(snap: &dyn Snapshot, s: &Selector, disabled: bool, b: &Budget) -> (Vec<ObjectId>, Is) {
    let mut named = BTreeSet::new();
    let (c, is) = compile(snap, s, b, &mut named);
    if b.over() {
        return (vec![], is);
    }
    let candidates = c.candidates(snap).unwrap_or_else(|| snap.all());
    if !b.charge(candidates.len()) {
        return (vec![], is);
    }
    let hit = |id: &ObjectId| {
        snap.info(*id).is_some_and(|info| c.matches(snap, *id, &info, disabled))
            && (disabled || named.contains(id) || !snap.off(*id))
    };
    (candidates.into_iter().filter(hit).collect(), is)
}

/// What a `where` of `watch` or `history` selects: [`select_in`] of the newest snapshot, and every object it names by its
/// id. Those tell of changes, and one of them may be that the object is gone (api.md 5.4).
pub fn select_named(snap: &dyn Snapshot, s: &Selector, disabled: bool, b: &Budget) -> HashSet<ObjectId> {
    let named: &[ObjRef] = match s {
        Selector::Id(r) => std::slice::from_ref(r),
        Selector::Ids(rs) => rs,
        _ => &[],
    };
    select_in(snap, s, disabled, b).into_iter().chain(named.iter().filter_map(|r| ObjectId::parse(&r.0))).collect()
}

fn page_cursor(frame: u64, offset: usize) -> Cursor {
    Cursor(format!("q:{frame}.{offset}"))
}

fn parse_page(c: &Cursor) -> Option<(u64, usize)> {
    let (f, o) = c.0.strip_prefix("q:")?.split_once('.')?;
    Some((f.parse().ok()?, o.parse().ok()?))
}

/// The cursor `more` of list `key` ([`crate::pages`]).
pub fn cursor_of(more: &Cursor, key: u64) -> Cursor {
    Cursor(format!("{}@{key}", more.0))
}

/// The inverse of [`cursor_of`]: the plain cursor and the list's key.
pub fn list_of(c: &Cursor) -> Option<(Cursor, u64)> {
    let (more, key) = c.0.rsplit_once('@')?;
    Some((Cursor(more.into()), key.parse().ok()?))
}

/// Picks the snapshot a query reads: the cursor's frame when paging (so pages are consistent), else `at`.
pub fn pick<S: SnapshotSource>(src: &S, at: At, cursor: Option<&Cursor>) -> Result<(S::World, usize), ApiError> {
    let gone = |f: u64| {
        let (field, why) = match cursor {
            Some(_) => {
                let (s, n) = (crate::pages::KEEP.as_secs(), crate::pages::LISTS);
                ("cursor", format!(" (a list is kept for {s} s after its last page, and {n} lists per connection)"))
            }
            None => ("at", String::new()),
        };
        let mut e =
            ApiError::new(ErrorCode::SnapshotGone, format!("frame {f} is no longer retained{why}; query again"));
        e.field = Some(field.into());
        e
    };
    if let Some(c) = cursor {
        let (frame, offset) = parse_page(c).ok_or_else(|| ApiError::arg("cursor", "not a cursor from world_query"))?;
        return Ok((src.at(frame).ok_or_else(|| gone(frame))?, offset));
    }
    let snap = match at {
        At::Named(AtName::Latest) => src.latest(),
        At::Named(AtName::Settled) => src.final_(),
        At::Frame(f) => src.at(f).ok_or_else(|| gone(f))?,
    };
    Ok((snap, 0))
}

/// Which components and fields to return, from `fields`.
enum Projection {
    TypesOnly,
    All,
    Some(BTreeMap<String, Option<BTreeSet<String>>>),
}

/// What `fields` names to get [`ObjectView::cell`]: no component, whose names begin with a capital.
const CELL: &str = "cell";

fn projection(fields: Option<&Vec<String>>) -> Projection {
    let Some(f) = fields else { return Projection::TypesOnly };
    if f.iter().any(|x| x == "*") {
        return Projection::All;
    }
    let mut m: BTreeMap<String, Option<BTreeSet<String>>> = BTreeMap::new();
    for x in f.iter().filter(|x| *x != CELL) {
        match x.split_once('.') {
            None => {
                m.insert(x.clone(), None);
            }
            Some((c, field)) => {
                let e = m.entry(c.to_string()).or_insert_with(|| Some(BTreeSet::new()));
                if let Some(set) = e {
                    set.insert(field.to_string());
                }
            }
        }
    }
    Projection::Some(m)
}

struct Builder<'a> {
    snap: &'a dyn Snapshot,
    proj: Projection,
    cell: bool,
    frame: ObjRef,
    /// Lists what is switched off too: children, and the components of an object.
    disabled: bool,
    inlined: usize,
    seen: Vec<(ObjectId, Version)>,
    /// How the children it inlined stand.
    below: Is,
}

impl Builder<'_> {
    fn view(&mut self, id: ObjectId, depth: u32) -> Result<Option<ObjectView>, ApiError> {
        let Some(info) = self.snap.info(id) else { return Ok(None) };
        self.seen.push((id, info.version.clone()));
        let mut components = BTreeMap::new();
        let mut types = vec![];
        let listed: Vec<String> = listed(&info, self.disabled).cloned().collect();
        match &self.proj {
            Projection::TypesOnly => types = listed,
            Projection::All => {
                for t in &listed {
                    if let Some(f) = self.snap.fields(id, t, &self.frame) {
                        components.insert(t.clone(), f);
                    }
                }
            }
            Projection::Some(m) => {
                // The object's types too, so a reader naming some fields still sees every component the object has
                // (F6 of the M1 redo: an agent that asked for Name, Shape and Appearance never saw the Lamp's Light,
                // and its `add Light` replaced it). `*` names them all as keys already.
                types = listed;
                for (c, want) in m {
                    // The snapshot resolves `c` on this object (a script's component by its attached scripts); an
                    // ambiguous bare name reads every match, keyed by full form (api.md 4.3).
                    for (key, mut f) in self.snap.projected(id, c, &self.frame) {
                        if let Some(want) = want {
                            f.retain(|k, _| want.contains(k));
                        }
                        // Two requests may meet at one full form (`Spin` ambiguous here, and `Spin@a:<prefix>`):
                        // the object answers once, with both field lists.
                        components.entry(key).or_default().extend(f);
                    }
                }
            }
        }
        let mut children = vec![];
        if depth > 0 {
            self.below = self.below.max(below(self.snap, &[id]));
            for c in self.snap.children(id) {
                if !self.disabled && self.snap.off(c) {
                    continue;
                }
                self.inlined += 1;
                if self.inlined > INLINE_MAX {
                    return Err(ApiError::arg(
                        "children",
                        format!("more than {INLINE_MAX} objects to inline; page with child_of"),
                    ));
                }
                if let Some(v) = self.view(c, depth - 1)? {
                    children.push(v);
                }
            }
        }
        Ok(Some(ObjectView {
            id,
            off: self.snap.off(id),
            // Also those left out above: an agent that saw no light would add one.
            off_components: info.off_types,
            name: info.name,
            parent: info.parent,
            version: info.version,
            creator: info.creator,
            held_by: info.held_by,
            protected_by: info.protected_by,
            types,
            components,
            children,
            scripts_not_running: vec![],
            driven: vec![],
            cell: self.cell.then(|| self.snap.cell(id)).flatten(),
            shader_not_drawn: None,
        }))
    }
}

/// The component types of an object that a list of them shows.
fn listed(info: &ObjInfo, disabled: bool) -> impl Iterator<Item = &String> {
    info.types.iter().filter(move |t| disabled || !info.off_types.contains(t))
}

/// Runs a query over a snapshot already picked (`pick`), from `offset`. Returns the result and every
/// (object, version) it reported, for the connection's table of versions seen (api.md 4.2).
pub fn run(snap: &dyn Snapshot, q: &Query, offset: usize) -> Result<(QueryResult, Vec<(ObjectId, Version)>), ApiError> {
    let budget = Budget::default();
    let (mut res, seen, is) = matching(snap, q, offset, &budget)?;
    if let Some(r) = snap.reach() {
        if let Some(frame) = q.frame.as_ref().filter(|f| !["parent", "world_origin"].contains(&f.0.as_str())) {
            resolve_in(snap, frame, &budget);
        }
        res.not_here = budget.missed().iter().map(|m| not_here(r, m)).collect();
        res.partial = partial(r, is);
    }
    Ok((res, seen))
}

type Matching = (QueryResult, Vec<(ObjectId, Version)>, Is);

/// [`run`], with how what matches stands instead of the words for it.
fn matching(snap: &dyn Snapshot, q: &Query, offset: usize, budget: &Budget) -> Result<Matching, ApiError> {
    let max = if q.summary { SUMMARY_LIMIT_MAX } else { LIMIT_MAX };
    let limit = q.limit.unwrap_or(if q.summary { SUMMARY_LIMIT_MAX } else { LIMIT_DEFAULT });
    if limit == 0 || limit > max {
        return Err(ApiError::arg("limit", format!("between 1 and {max}")));
    }
    let (ids, is) = match q.select.as_ref() {
        None => (roots(snap, q.include_disabled), if snap.reach().is_some() { Is::Elsewhere } else { Is::Here }),
        Some(s) => select_told(snap, s, q.include_disabled, budget),
    };
    if budget.over() {
        return Err(ApiError::arg(
            "select",
            format!("The selector examines more than {EXAMINE_MAX} objects; narrow it (an id, a path, under)."),
        ));
    }
    if q.count_only {
        return Ok((
            QueryResult {
                frame: snap.frame(),
                settled_frame: snap.final_frame(),
                count: Some(ids.len() as u64),
                objects: vec![],
                more: None,
                cut: None,
                summary: None,
                not_here: vec![],
                partial: None,
            },
            vec![],
            is,
        ));
    }
    if q.summary {
        return Ok((summary(snap, q, &ids, offset, limit as usize), vec![], is));
    }
    let mut b = Builder {
        snap,
        proj: projection(q.fields.as_ref()),
        cell: q.fields.iter().flatten().any(|f| f == CELL),
        frame: q.frame.clone().unwrap_or_else(|| ObjRef("parent".into())),
        disabled: q.include_disabled,
        inlined: 0,
        seen: vec![],
        below: Is::Here,
    };
    // Up to `limit` objects, and no more than PAGE_BYTES of them: a page cut by size ends early with `cut` saying so.
    let mut objects = vec![];
    let (mut end, mut bytes, mut cut) = (offset, 0usize, None);
    for id in ids.iter().skip(offset).take(limit as usize) {
        if let Some(v) = b.view(*id, q.children)? {
            let n = serde_json::to_string(&v).map_or(0, |s| s.len());
            if bytes + n > PAGE_BYTES {
                if objects.is_empty() {
                    return Err(ApiError::arg(
                        "fields",
                        format!(
                            "one object here is {} KB as asked, over a page's {} KB; ask for fewer fields or children",
                            n.div_ceil(1000),
                            PAGE_BYTES / 1000
                        ),
                    ));
                }
                cut = Some(format!(
                    "This page stopped at {} KB after {} objects; {} more match. Page on with `cursor`, ask for fewer \
                     `fields`, or use `summary: true` for counts, bounds, ids and names.",
                    PAGE_BYTES / 1000,
                    objects.len(),
                    ids.len() - end
                ));
                break;
            }
            bytes += n;
            objects.push(v);
        }
        end += 1;
    }
    let more = (end < ids.len()).then(|| page_cursor(snap.frame(), end));
    let r = QueryResult {
        frame: snap.frame(),
        settled_frame: snap.final_frame(),
        count: None,
        objects,
        more,
        cut,
        summary: None,
        not_here: vec![],
        partial: None,
    };
    Ok((r, b.seen, is.max(b.below)))
}

/// A summary query's answer (api.md 5.2): every match's count, types and bounds, and a page of ids and names.
fn summary(snap: &dyn Snapshot, q: &Query, ids: &[ObjectId], offset: usize, limit: usize) -> QueryResult {
    let frame = q.frame.clone().unwrap_or_else(|| ObjRef("world_origin".into()));
    let mut types: BTreeMap<String, u64> = BTreeMap::new();
    let (mut min, mut max) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    for id in ids {
        let Some(info) = snap.info(*id) else { continue };
        for t in listed(&info, q.include_disabled) {
            *types.entry(t.clone()).or_default() += 1;
        }
        let at = snap.fields(*id, "Transform", &frame).and_then(|t| offset_of(t.get("position")?));
        if let Some(p) = at {
            for k in 0..3 {
                min[k] = min[k].min(p[k]);
                max[k] = max[k].max(p[k]);
            }
        }
    }
    let bounds = min[0].is_finite().then_some(Bounds { relative_to: frame, min, max });
    let mut objects = vec![];
    let (mut end, mut bytes, mut cut) = (offset, 0usize, None);
    for id in ids.iter().skip(offset).take(limit) {
        let name = snap.info(*id).map(|i| i.name).unwrap_or_default();
        let b = ObjectBrief { id: *id, name };
        let n = serde_json::to_string(&b).map_or(0, |s| s.len());
        if bytes + n > PAGE_BYTES {
            cut = Some(format!(
                "This page of ids stopped at {} KB after {} objects; page on with `cursor`.",
                PAGE_BYTES / 1000,
                objects.len()
            ));
            break;
        }
        bytes += n;
        objects.push(b);
        end += 1;
    }
    let more = (end < ids.len()).then(|| page_cursor(snap.frame(), end));
    QueryResult {
        frame: snap.frame(),
        settled_frame: snap.final_frame(),
        count: Some(ids.len() as u64),
        objects: vec![],
        more,
        cut,
        summary: Some(QuerySummary { count: ids.len() as u64, types, bounds, objects }),
        not_here: vec![],
        partial: None,
    }
}

/// `[x, y, z]` from a position as a query shows it (`{"relative_to", "offset"}`); `None` for an exact `pos`.
fn offset_of(p: &Json) -> Option<[f64; 3]> {
    let a = p.get("offset")?.as_array()?;
    let v: Vec<f64> = a.iter().map(Json::as_f64).collect::<Option<_>>()?;
    v.try_into().ok()
}

#[cfg(test)]
pub(crate) mod mem {
    //! An in-memory snapshot for tests.
    use super::*;
    use pe_seams::world_api::{Json, MemberId};
    use serde_json::json;
    use std::sync::Arc;

    /// An object, its components' fields, and its world position.
    pub type MemObj = (ObjInfo, BTreeMap<String, BTreeMap<String, Json>>, [f64; 3]);

    #[derive(Clone, Default)]
    pub struct Mem {
        pub frame: u64,
        pub objs: Vec<MemObj>,
        /// What part of a world it is, if it is one.
        pub part: Option<Part>,
        pub cells: BTreeMap<ObjectId, &'static str>,
        /// What each is linked to.
        pub links: Vec<(ObjectId, crate::ports::Link)>,
    }

    /// The map of a machine that sees 64 m far, with what lies up to 90 m away on its way.
    #[derive(Clone, Default)]
    pub struct Part {
        /// What isn't here, as far as this machine knows.
        pub away: BTreeMap<ObjectId, Is>,
        /// Things and their parts, each with all there is below it. Of every other object there may be more.
        pub things: BTreeSet<ObjectId>,
        /// What comes along with what it hangs on.
        pub along: BTreeSet<ObjectId>,
        /// What brings along all there is below it, wherever that is.
        pub cars: BTreeSet<ObjectId>,
        /// What is here only for something below it.
        pub far: BTreeSet<ObjectId>,
        pub seen: BTreeMap<ObjectId, (u64, f64)>,
    }

    impl crate::reach::Reach for Part {
        fn object(&self, id: ObjectId) -> Is {
            self.away.get(&id).copied().unwrap_or(Is::Elsewhere)
        }
        fn around(&self, _: ObjectId, within_m: f64) -> Is {
            match within_m {
                m if m <= 64.0 => Is::Here,
                m if m <= 90.0 => Is::Arriving,
                _ => Is::Elsewhere,
            }
        }
        fn whole(&self, id: ObjectId) -> bool {
            self.things.contains(&id)
        }
        fn by_itself(&self, id: ObjectId) -> bool {
            !self.along.contains(&id)
        }
        fn lets_go(&self, id: ObjectId) -> bool {
            !self.cars.contains(&id) && !self.things.contains(&id)
        }
        fn lies_in_range(&self, id: ObjectId) -> bool {
            !self.far.contains(&id)
        }
        fn complete(&self) -> Vec<pe_seams::world_api::Within> {
            let to = |things_of_m, complete_to_m| pe_seams::world_api::Within { things_of_m, complete_to_m };
            vec![to(16.0, 90.0), to(1.0, 64.0)]
        }
        fn loading(&self) -> bool {
            true
        }
        fn latest_missing(&self) -> bool {
            false
        }
        fn last_seen(&self, id: ObjectId) -> Option<(u64, f64)> {
            self.seen.get(&id).copied()
        }
    }

    pub fn oid(n: u8) -> ObjectId {
        let mut b = [0u8; 16];
        b[15] = n;
        ObjectId(b)
    }

    impl Mem {
        pub fn add(&mut self, n: u8, name: &str, parent: Option<u8>, types: &[&str], at: [f64; 3]) {
            let info = ObjInfo {
                id: oid(n),
                name: name.into(),
                parent: parent.map(oid),
                version: Version(format!("v:{n:016x}")),
                creator: MemberId([1; 32]),
                held_by: None,
                protected_by: None,
                types: types.iter().map(|s| s.to_string()).collect(),
                off_types: vec![],
            };
            let comps = types
                .iter()
                .map(|t| (t.to_string(), BTreeMap::from([("a".to_string(), json!(n)), ("b".to_string(), json!(t))])))
                .collect();
            self.objs.push((info, comps, at));
        }
        /// The ball pit's shape: a table with two lamps, and balls at the root.
        pub fn pit(balls: u8) -> Mem {
            let mut m = Mem { frame: 100, ..Mem::default() };
            m.add(1, "Table", None, &["Transform", "Shape"], [0.0, 0.0, 0.0]);
            m.add(2, "Lamp", Some(1), &["Transform", "Light"], [-0.5, 1.0, 0.0]);
            m.add(3, "Lamp", Some(1), &["Transform", "Light"], [0.5, 1.0, 0.0]);
            m.add(4, "Shade", Some(2), &["Transform"], [-0.5, 1.2, 0.0]);
            for i in 0..balls {
                m.add(10 + i, &format!("Ball {i}"), None, &["Transform", "Ball"], [i as f64, 0.0, 3.0]);
            }
            m
        }
        /// The pit as a machine has it that holds only a part of the world: the table is a thing with its lamps, `Town`
        /// (7) groups things of which a lamp (8) is here and others may be elsewhere. 90 is far away and was here once,
        /// 91 is on its way, 92 was deleted.
        pub fn part_of_a_town() -> Mem {
            let mut m = Mem::pit(2);
            m.add(7, "Town", None, &["Transform"], [0.0, 0.0, 40.0]);
            m.add(8, "Lamp", Some(7), &["Transform", "Light"], [0.0, 0.0, 41.0]);
            m.part = Some(Part {
                away: BTreeMap::from([(oid(90), Is::Elsewhere), (oid(91), Is::Arriving), (oid(92), Is::Gone)]),
                things: [1, 2, 3, 4, 8, 10, 11].map(oid).into(),
                along: [2, 3, 4].map(oid).into(),
                cars: BTreeSet::new(),
                far: BTreeSet::new(),
                seen: BTreeMap::from([(oid(90), (60, 85.5))]),
            });
            m
        }
        fn get(&self, id: ObjectId) -> Option<&MemObj> {
            self.objs.iter().find(|o| o.0.id == id)
        }
    }

    impl Snapshot for Mem {
        fn frame(&self) -> u64 {
            self.frame
        }
        fn reach(&self) -> Option<&dyn crate::reach::Reach> {
            self.part.as_ref().map(|p| p as &dyn crate::reach::Reach)
        }
        fn me(&self) -> Option<ObjectId> {
            Some(oid(1))
        }
        fn cell(&self, id: ObjectId) -> Option<String> {
            self.cells.get(&id).map(|c| c.to_string())
        }
        fn final_frame(&self) -> u64 {
            self.frame.saturating_sub(8)
        }
        fn roots(&self) -> Vec<ObjectId> {
            self.objs.iter().filter(|o| o.0.parent.is_none()).map(|o| o.0.id).collect()
        }
        fn all(&self) -> Vec<ObjectId> {
            self.objs.iter().map(|o| o.0.id).collect()
        }
        fn info(&self, id: ObjectId) -> Option<ObjInfo> {
            self.get(id).map(|o| o.0.clone())
        }
        fn children(&self, id: ObjectId) -> Vec<ObjectId> {
            self.objs.iter().filter(|o| o.0.parent == Some(id)).map(|o| o.0.id).collect()
        }
        fn copied_with(&self, id: ObjectId, most: usize) -> Vec<ObjectId> {
            use crate::reach::Reach as _;
            let along = self.part.as_ref().filter(|p| p.lets_go(id)).map(|p| &p.along);
            let (mut out, mut stack) = (vec![], vec![id]);
            while let Some(x) = stack.pop().filter(|_| out.len() < most) {
                out.push(x);
                stack.extend(self.children(x).into_iter().rev().filter(|c| along.is_none_or(|a| a.contains(c))));
            }
            out
        }
        fn links(&self, id: ObjectId) -> Vec<crate::ports::Link> {
            use crate::reach::Reach as _;
            let gone = |x: ObjectId| self.part.as_ref().is_some_and(|p| p.object(x) == crate::reach::Is::Gone);
            self.links.iter().filter(|(x, l)| *x == id && !gone(l.to)).map(|(_, l)| *l).collect()
        }
        fn is_link(&self, field: &str) -> bool {
            field.ends_with(".target")
        }
        fn fields(&self, id: ObjectId, c: &str, _frame: &ObjRef) -> Option<BTreeMap<String, Json>> {
            self.get(id)?.1.get(c).cloned()
        }
        fn distance(&self, a: ObjectId, b: &ObjRef) -> Option<f64> {
            let pa = self.get(a)?.2;
            let pb = if b.0 == "me" {
                [0.0, 1.6, 0.0]
            } else {
                match resolve(self, b) {
                    Named::One(id) => self.get(id)?.2,
                    _ => return None,
                }
            };
            Some(((pa[0] - pb[0]).powi(2) + (pa[1] - pb[1]).powi(2) + (pa[2] - pb[2]).powi(2)).sqrt())
        }
    }

    /// A large snapshot with O(1) lookups, for cost and depth tests (Mem is linear per lookup).
    pub struct Big {
        parent: Vec<Option<u32>>,
        kids: Vec<Vec<u32>>,
    }

    pub fn bid(i: u32) -> ObjectId {
        let mut b = [0u8; 16];
        b[12..].copy_from_slice(&(i + 1).to_be_bytes());
        ObjectId(b)
    }
    pub fn bix(id: ObjectId) -> Option<usize> {
        let i = u32::from_be_bytes(id.0[12..].try_into().unwrap()) as usize;
        (id.0[..12] == [0; 12] && i >= 1).then(|| i - 1)
    }

    impl Big {
        pub fn new(parent: Vec<Option<u32>>) -> Big {
            let mut kids = vec![vec![]; parent.len()];
            for (i, p) in parent.iter().enumerate() {
                if let Some(p) = p {
                    kids[*p as usize].push(i as u32);
                }
            }
            Big { parent, kids }
        }
        /// `roots` roots with `per` children each.
        pub fn wide(roots: u32, per: u32) -> Big {
            let mut parent = vec![];
            for r in 0..roots {
                let at = parent.len() as u32;
                assert_eq!(at, r * (per + 1));
                parent.push(None);
                parent.extend((0..per).map(|_| Some(at)));
            }
            Big::new(parent)
        }
        /// One chain `n` deep.
        pub fn chain(n: u32) -> Big {
            Big::new((0..n).map(|i| i.checked_sub(1)).collect())
        }
    }

    impl Snapshot for Big {
        fn frame(&self) -> u64 {
            1
        }
        fn final_frame(&self) -> u64 {
            1
        }
        fn roots(&self) -> Vec<ObjectId> {
            (0..self.parent.len() as u32).filter(|i| self.parent[*i as usize].is_none()).map(bid).collect()
        }
        fn all(&self) -> Vec<ObjectId> {
            (0..self.parent.len() as u32).map(bid).collect()
        }
        fn info(&self, id: ObjectId) -> Option<ObjInfo> {
            let i = bix(id).filter(|i| *i < self.parent.len())?;
            Some(ObjInfo {
                id,
                name: if self.parent[i].is_none() { "Root".into() } else { "Ball".into() },
                parent: self.parent[i].map(bid),
                version: Version(format!("v:{i}")),
                creator: MemberId([1; 32]),
                held_by: None,
                protected_by: None,
                types: vec!["Transform".into()],
                off_types: vec![],
            })
        }
        fn children(&self, id: ObjectId) -> Vec<ObjectId> {
            bix(id).and_then(|i| self.kids.get(i)).map(|k| k.iter().copied().map(bid).collect()).unwrap_or_default()
        }
        fn fields(&self, _: ObjectId, _: &str, _: &ObjRef) -> Option<BTreeMap<String, Json>> {
            None
        }
        fn distance(&self, _: ObjectId, _: &ObjRef) -> Option<f64> {
            None
        }
    }

    pub struct Src(pub Vec<Arc<Mem>>);

    impl SnapshotSource for Src {
        type World = Arc<Mem>;
        fn latest(&self) -> Arc<Mem> {
            self.0.last().unwrap().clone()
        }
        fn final_(&self) -> Arc<Mem> {
            self.0.first().unwrap().clone()
        }
        fn at(&self, frame: u64) -> Option<Arc<Mem>> {
            self.0.iter().find(|m| m.frame == frame).cloned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mem::*;
    use super::*;
    use pe_seams::world_api::Near;
    use std::sync::Arc;

    fn r(s: &str) -> ObjRef {
        ObjRef(s.into())
    }

    fn names(m: &Mem, ids: &[ObjectId]) -> Vec<String> {
        ids.iter().map(|id| m.info(*id).unwrap().name).collect()
    }

    #[test]
    fn paths_resolve_by_name_with_globs() {
        let m = Mem::pit(2);
        assert_eq!(resolve(&m, &r("/Table")), Named::One(oid(1)));
        assert_eq!(resolve(&m, &r("/Table/Lamp")), Named::Many(vec![oid(2), oid(3)]));
        assert_eq!(resolve(&m, &r("/Nope")), Named::None);
        assert_eq!(resolve(&m, &r("me")), Named::Me);
        assert_eq!(names(&m, &walk_path(&m, "/Table/*")), ["Lamp", "Lamp"]);
        assert_eq!(names(&m, &walk_path(&m, "/**/Shade")), ["Shade"]);
        assert_eq!(walk_path(&m, "/Table/**").len(), 4); // the table itself (zero levels), two lamps and the shade
        assert_eq!(resolve(&m, &r(&oid(4).to_string())), Named::One(oid(4)));
        assert_eq!(resolve(&m, &r(&oid(99).to_string())), Named::None);
    }

    #[test]
    fn selectors() {
        let m = Mem::pit(3);
        let sel = |s: Selector| names(&m, &select(&m, Some(&s)));
        assert_eq!(sel(Selector::Has("Ball".into())).len(), 3);
        assert_eq!(sel(Selector::NameLike("LAMP".into())), ["Lamp", "Lamp"]);
        assert_eq!(sel(Selector::ChildOf(r("/Table"))), ["Lamp", "Lamp"]);
        assert_eq!(sel(Selector::Under(r("/Table"))), ["Lamp", "Shade", "Lamp"]);
        assert_eq!(sel(Selector::All(vec![Selector::Has("Ball".into()), Selector::Name("Ball 1".into())])), ["Ball 1"]);
        assert_eq!(sel(Selector::Near(Near { of: r("/Table"), within_m: 1.2 })), ["Table", "Lamp", "Lamp"]);
        assert_eq!(sel(Selector::Near(Near { of: r("me"), within_m: 1.0 })), ["Lamp", "Lamp", "Shade"]);
        assert_eq!(names(&m, &select(&m, None)), ["Table", "Ball 0", "Ball 1", "Ball 2"]);
    }

    /// The agent-tooling item: a summary is counts, types, bounds and a page of ids and names; never objects.
    #[test]
    fn a_summary_gives_counts_types_bounds_and_names() {
        let mut m = Mem::pit(5);
        // Positions as WorldView gives them, for the bounds.
        for o in &mut m.objs {
            let at = o.2;
            if let Some(t) = o.1.get_mut("Transform") {
                t.insert("position".into(), serde_json::json!({"relative_to": "world_origin", "offset": at}));
            }
        }
        let src = Src(vec![Arc::new(m)]);
        let q =
            Query { select: Some(Selector::Has("Ball".into())), summary: true, limit: Some(3), ..Default::default() };
        let (snap, off) = pick(&src, At::default(), None).unwrap();
        let (r, _) = run(&*snap, &q, off).unwrap();
        assert!(r.objects.is_empty());
        let s = r.summary.expect("a summary");
        assert_eq!((s.count, r.count), (5, Some(5)));
        assert_eq!(s.types, BTreeMap::from([("Ball".to_string(), 5), ("Transform".to_string(), 5)]));
        let b = s.bounds.expect("bounds");
        assert_eq!((b.relative_to.0.as_str(), b.min, b.max), ("world_origin", [0.0, 0.0, 3.0], [4.0, 0.0, 3.0]));
        let names: Vec<_> = s.objects.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(names, ["Ball 0", "Ball 1", "Ball 2"]);
        assert!(r.more.is_some(), "the page of names continues");
        // A summary page may be 1000 long; an object page still at most 256.
        assert!(run(&*snap, &Query { summary: true, limit: Some(1000), ..Default::default() }, 0).is_ok());
        assert!(run(&*snap, &Query { limit: Some(1000), ..Default::default() }, 0).is_err());
    }

    /// The M1 recordings' `fields: ["*"]` pages (312 and 619 KB) went over Claude Code's limit for one tool result:
    /// a page now stops at PAGE_BYTES, says so in `cut` and continues with `more`.
    #[test]
    fn a_page_stops_at_the_size_cap_and_says_how_to_narrow() {
        let mut m = Mem::pit(200);
        let big = "x".repeat(400);
        for o in &mut m.objs {
            for f in o.1.values_mut() {
                f.insert("big".into(), serde_json::json!(big));
            }
        }
        let src = Src(vec![Arc::new(m)]);
        let q = Query { fields: Some(vec!["*".into()]), limit: Some(256), ..Default::default() };
        let (snap, off) = pick(&src, At::default(), None).unwrap();
        let (r, _) = run(&*snap, &q, off).unwrap();
        let n = r.objects.len();
        assert!(n > 0 && n < 201, "{n}");
        let bytes: usize = r.objects.iter().map(|o| serde_json::to_string(o).unwrap().len()).sum();
        assert!(bytes <= PAGE_BYTES, "{bytes}");
        let cut = r.cut.expect("cut by size");
        assert!(cut.contains("summary: true") && cut.contains("more match"), "{cut}");
        // Paging on reaches every object, each page under the cap.
        let (mut seen, mut cursor) = (n, r.more.clone());
        while let Some(c) = cursor {
            let (snap, off) = pick(&src, At::default(), Some(&c)).unwrap();
            let (r, _) = run(&*snap, &q, off).unwrap();
            seen += r.objects.len();
            cursor = r.more;
        }
        assert_eq!(seen, 201, "the 200 balls and the table, roots only");
        // One object over the cap by itself: narrow the fields.
        let mut m = Mem::pit(0);
        m.objs[0].1.get_mut("Shape").unwrap().insert("huge".into(), serde_json::json!("y".repeat(PAGE_BYTES)));
        let src = Src(vec![Arc::new(m)]);
        let (snap, off) = pick(&src, At::default(), None).unwrap();
        let e = run(&*snap, &q, off).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("fields"), "{e:?}");
    }

    #[test]
    fn paging_follows_one_frame_and_projection_trims_fields() {
        let m = Arc::new(Mem::pit(5));
        let src = Src(vec![m.clone()]);
        let q = Query {
            select: Some(Selector::Has("Ball".into())),
            fields: Some(vec!["Ball.a".into()]),
            limit: Some(2),
            ..Default::default()
        };
        let (snap, off) = pick(&src, At::default(), None).unwrap();
        let (r1, seen) = run(&*snap, &q, off).unwrap();
        assert_eq!(r1.objects.len(), 2);
        assert_eq!(seen.len(), 2);
        assert_eq!(r1.objects[0].components["Ball"].keys().collect::<Vec<_>>(), ["a"]);
        // Named fields still list the object's types.
        assert_eq!(r1.objects[0].types, ["Transform", "Ball"]);
        let c = r1.more.clone().unwrap();
        let (snap, off) = pick(&src, At::default(), Some(&c)).unwrap();
        let (r2, _) = run(&*snap, &q, off).unwrap();
        let (snap, off) = pick(&src, At::default(), r2.more.as_ref()).unwrap();
        let (r3, _) = run(&*snap, &q, off).unwrap();
        assert_eq!(r3.objects.len(), 1);
        assert!(r3.more.is_none());
        // A page's frame that has left retention is snapshot_gone.
        let gone = pick(&Src(vec![Arc::new(Mem::pit(1))]), At::default(), Some(&Cursor("q:7.2".into())));
        assert_eq!(gone.err().unwrap().code, ErrorCode::SnapshotGone);
        assert_eq!(
            pick(&src, At::default(), Some(&Cursor("zz".into()))).err().unwrap().code,
            ErrorCode::InvalidArgument
        );
    }

    /// An object's cell comes when it is asked for by name, and never with everything: no agent needs it.
    #[test]
    fn a_cell_is_told_only_where_it_is_named() {
        let mut m = Mem::pit(0);
        m.cells.insert(oid(1), "-5:0,0,0");
        let told = |fields: Option<&[&str]>| {
            let fields = fields.map(|f| f.iter().map(|x| x.to_string()).collect());
            let q = Query { select: Some(Selector::Id(r("/Table"))), fields, ..Default::default() };
            run(&m, &q, 0).unwrap().0.objects.remove(0)
        };
        let cell = Some("-5:0,0,0".to_string());
        assert_eq!(told(Some(&["cell"])).cell, cell);
        let with_all = told(Some(&["*", "cell"]));
        assert_eq!((with_all.cell, with_all.components.len()), (cell, 2));
        for without in [None, Some(&["*"][..]), Some(&["Shape.a"])] {
            assert_eq!(told(without).cell, None, "{without:?}");
        }
    }

    #[test]
    fn default_projection_lists_types_and_children_inline() {
        let m = Mem::pit(0);
        let q = Query { select: Some(Selector::Id(r("/Table"))), children: 2, ..Default::default() };
        let (res, seen) = run(&m, &q, 0).unwrap();
        let t = &res.objects[0];
        assert_eq!(t.types, ["Transform", "Shape"]);
        assert!(t.components.is_empty());
        assert_eq!(t.children.len(), 2);
        assert_eq!(t.children[0].children[0].name, "Shade");
        assert_eq!(seen.len(), 4);
        let all =
            Query { select: Some(Selector::Id(r("/Table"))), fields: Some(vec!["*".into()]), ..Default::default() };
        assert_eq!(run(&m, &all, 0).unwrap().0.objects[0].components.len(), 2);
    }

    // Review Q1: a selector's paths and refs are resolved once per query, not per candidate. Before the fix, `/**`
    // over 100,000 objects walked the whole tree once per candidate (about 10^10 steps).
    #[test]
    fn selectors_over_a_large_world_resolve_once() {
        let b = Big::wide(100, 999);
        let t = std::time::Instant::now();
        assert_eq!(select(&b, Some(&Selector::Path("/**".into()))).len(), 100_000);
        assert_eq!(select(&b, Some(&Selector::Path("/**/**".into()))).len(), 100_000);
        assert_eq!(select(&b, Some(&Selector::Path("/*/Ball".into()))).len(), 99_900);
        let inside = Selector::All(vec![Selector::Has("Transform".into()), Selector::Path("/**/Ball".into())]);
        assert_eq!(select(&b, Some(&inside)).len(), 99_900);
        let many_parents = Selector::ChildOf(ObjRef("/Root".into())); // the path names all 100 roots
        assert_eq!(select(&b, Some(&many_parents)).len(), 99_900);
        let under = Selector::All(vec![Selector::Name("Ball".into()), Selector::Under(ObjRef("/Root".into()))]);
        assert_eq!(select(&b, Some(&under)).len(), 99_900);
        let ids = Selector::Ids((0..5_000).map(|i| ObjRef(bid(i * 20).to_string())).collect());
        assert_eq!(select(&b, Some(&ids)).len(), 5_000);
        let el = t.elapsed();
        assert!(el.as_secs() < 20, "selectors over 100,000 objects took {el:?}");
    }

    // design-reviewer M3 gap: path walks are charged too. 200 `/**` globs in one `ids` list over 100,000 objects
    // took 15.7 s in release before; now the query is refused once 1,000,000 visits are spent.
    #[test]
    fn path_walks_are_charged_to_the_budget() {
        let b = Big::wide(1, 99_999);
        let t = std::time::Instant::now();
        let ids = Selector::Ids((0..200).map(|_| ObjRef("/**/zzz".into())).collect());
        let q = Query { select: Some(ids), ..Default::default() };
        let e = run(&b, &q, 0).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("select"));
        assert!(t.elapsed().as_secs() < 10, "took {:?}", t.elapsed());
        // Within the budget it runs: four globs of about 200,000 visits each.
        let four = Selector::Ids((0..4).map(|_| ObjRef("/**/zzz".into())).collect());
        assert_eq!(run(&b, &Query { select: Some(four), ..Default::default() }, 0).unwrap().0.objects.len(), 0);
        // `/**/X` includes zero levels below the virtual root, so it finds a root named X.
        assert_eq!(walk_path(&b, "/**/Root"), [bid(0)]);
    }

    // Review Q2: walks of the hierarchy are iterative. Before the fix, a chain this deep overflowed the test
    // thread's stack in `descendants`, which aborts the process.
    #[test]
    fn a_very_deep_hierarchy_does_not_overflow_the_stack() {
        let b = Big::chain(300_000);
        assert_eq!(select(&b, Some(&Selector::Path("/**".into()))).len(), 300_000);
        assert_eq!(select(&b, Some(&Selector::Under(ObjRef(bid(0).to_string())))).len(), 299_999);
        let deep = Selector::All(vec![Selector::Under(ObjRef(bid(1_000).to_string())), Selector::Name("Ball".into())]);
        assert_eq!(select(&b, Some(&deep)).len(), 300_000 - 1_001);
        assert!(matches(&b, bid(299_999), &Selector::Under(ObjRef(bid(0).to_string()))));
    }

    /// (api.md 5.2, "A part of the world") What is asked for and isn't here is told, each with what this machine knows of
    /// it. Red with the resolver's `None` left untold: the four are silently missing, as if they had never been.
    #[test]
    fn what_isnt_here_is_told_as_not_here() {
        use pe_seams::world_api::Away;
        let m = Mem::part_of_a_town();
        let far = [oid(90), oid(91), oid(92), oid(99)].map(|o| r(&o.to_string()));
        let asked = [&far[..], &[r("/Table"), r("/Town/Lamp"), r("/Port/Crane")]].concat();
        let q = Query { select: Some(Selector::Ids([&asked[..], &far[..1]].concat())), ..Default::default() };
        let (res, _) = run(&m, &q, 0).unwrap();
        assert_eq!(res.objects.iter().map(|o| o.id).collect::<Vec<_>>(), [oid(1), oid(8)], "the rest comes as usual");
        let told: Vec<_> = res.not_here.iter().map(|n| (n.id.0.as_str(), n.why)).collect();
        let why = [Away::Elsewhere, Away::Arriving, Away::Gone, Away::Elsewhere];
        let mut expected: Vec<_> = far.iter().map(|f| f.0.as_str()).zip(why).collect();
        expected.push(("/Port/Crane", Away::Elsewhere));
        assert_eq!(told, expected, "each once");
        let seen: Vec<_> = res.not_here.iter().map(|n| n.last_seen.map(|s| (s.frame, s.away_m))).collect();
        assert_eq!(seen, [Some((60, 85.5)), None, None, None, None]);
        for n in &res.not_here {
            let deleted = n.message.contains("deleted");
            assert_eq!(deleted, n.why == Away::Gone, "{}", n.message);
            assert!(n.why != Away::Elsewhere || n.message.contains("too far away from you"), "{}", n.message);
        }
        assert_eq!(res.partial, None, "all it asked for is accounted for");
        // A place to look around, or a frame, that isn't here.
        let near = Selector::Near(Near { of: far[0].clone(), within_m: 5.0 });
        let q = Query { select: Some(near), frame: Some(far[1].clone()), ..Default::default() };
        let (res, _) = run(&m, &q, 0).unwrap();
        assert_eq!(res.not_here.iter().map(|n| &n.id).collect::<Vec<_>>(), [&far[0], &far[1]]);
    }

    /// An answer that something elsewhere could belong to says so, and no other does.
    #[test]
    fn an_answer_that_may_lack_something_says_so() {
        use pe_seams::world_api::Away;
        let m = Mem::part_of_a_town();
        let ask = |select: Option<Selector>, children: u32| {
            let every = [
                Query { select: select.clone(), children, ..Default::default() },
                Query { select: select.clone(), count_only: true, ..Default::default() },
                Query { select, summary: true, ..Default::default() },
            ];
            let [objects, count, summary] = every.map(|q| run(&m, &q, 0).unwrap().0.partial);
            assert_eq!(count, summary);
            (objects.map(|p| p.why), count.map(|p| p.why))
        };
        let all = |v: &[Selector]| Selector::All(v.to_vec());
        let near = |within_m| Selector::Near(Near { of: r("me"), within_m });
        let (light, lamps) = (Selector::Has("Light".into()), Selector::NameLike("lamp".into()));
        for (what, select, expected) in [
            ("the roots", None, Some(Away::Elsewhere)),
            ("a component", Some(light.clone()), Some(Away::Elsewhere)),
            ("a name", Some(Selector::Name("Lamp".into())), Some(Away::Elsewhere)),
            ("part of a name", Some(lamps.clone()), Some(Away::Elsewhere)),
            ("a path", Some(Selector::Path("/Town/*".into())), Some(Away::Elsewhere)),
            ("a group's members", Some(Selector::ChildOf(r("/Town"))), Some(Away::Elsewhere)),
            ("all below a group", Some(Selector::Under(r("/Town"))), Some(Away::Elsewhere)),
            ("things' and a group's", Some(Selector::ChildOf(r("/*"))), Some(Away::Elsewhere)),
            ("an open path as an id", Some(Selector::Id(r("/Table/*"))), Some(Away::Elsewhere)),
            ("a thing's parts", Some(Selector::ChildOf(r("/Table"))), None),
            ("all below a thing", Some(Selector::Under(r("/Table"))), None),
            ("a place that is here", Some(near(64.0)), None),
            ("a place on its way", Some(near(70.0)), Some(Away::Arriving)),
            ("a place too far", Some(near(200.0)), Some(Away::Elsewhere)),
            ("lights in a place that is here", Some(all(&[light.clone(), near(5.0)])), None),
            ("lights in one on its way", Some(all(&[light.clone(), near(70.0)])), Some(Away::Arriving)),
            ("two that can be anywhere", Some(all(&[light, lamps])), Some(Away::Elsewhere)),
            ("anything", Some(all(&[])), Some(Away::Elsewhere)),
            ("one object", Some(Selector::Id(r("/Table"))), None),
        ] {
            assert_eq!(ask(select, 0), (expected, expected), "{what}");
        }
        // Children shown with their object: a group may have more than these, a thing doesn't.
        assert_eq!(ask(Some(Selector::Id(r("/Town"))), 1), (Some(Away::Elsewhere), None));
        assert_eq!(ask(Some(Selector::Id(r("/Table"))), 3), (None, None));
        // How far the answer is complete: for the smallest things too.
        let told = run(&m, &Query::default(), 0).unwrap().0.partial.unwrap();
        assert_eq!(told.complete_to_m, Some(64.0));
        assert_eq!(told.message, "Complete within 64 m. More may be farther away.");
    }

    /// With the whole world here nothing is said of it: not one field more than before.
    #[test]
    fn a_whole_world_answers_as_ever() {
        let m = Mem { part: None, ..Mem::part_of_a_town() };
        let ids = Selector::Ids(vec![r(&oid(90).to_string()), r("/Port/Crane"), r("/Table")]);
        for select in [None, Some(ids), Some(Selector::Has("Light".into())), Some(Selector::ChildOf(r("/Town")))] {
            let (res, _) = run(&m, &Query { select, children: 1, ..Default::default() }, 0).unwrap();
            let said = serde_json::to_string(&res).unwrap();
            assert!(!said.contains("not_here") && !said.contains("partial"), "{said}");
        }
    }

    #[test]
    fn limits_and_count() {
        let m = Mem::pit(4);
        let bad = Query { limit: Some(257), ..Default::default() };
        assert_eq!(run(&m, &bad, 0).err().unwrap().field.as_deref(), Some("limit"));
        let c = Query { select: Some(Selector::Has("Ball".into())), count_only: true, ..Default::default() };
        let (res, seen) = run(&m, &c, 0).unwrap();
        assert_eq!((res.count, res.objects.len(), seen.len()), (Some(4), 0, 0));
    }
}
