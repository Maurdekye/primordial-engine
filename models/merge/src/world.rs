//! The toy world the merge is checked on (docs/spec/divergence.md 9.5, "A sketch of a model that suffices"), and its
//! ordinary rules: one `apply` per entry, one `step` per frame. Everything here is the engine's ordinary semantics
//! in miniature; nothing in it knows about merging.
//!
//! - **Objects:** a parent `P` and a free object `X`, both with bodies in one physics domain, and two creation slots:
//!   `C` for the object a main member's entry creates, `D` for the returner's (created ids are per author and
//!   segment, so a returning create and a final create never collide). A created object is a child, or an orphan
//!   once its parent is gone. Each object has one field (0 or 1), a hold slot, a component slot and a version
//!   counter.
//! - **Rows:** the settings row `g` (gravity, 0 or 1), which every physics step reads, and the admin list (9.6).
//! - **The step** reads every body and `g`, and writes the bodies that move. It is truthful, with no domain rule built
//!   in: under gravity a raised body falls one unit a frame; a body written this frame moves; and when the frame's
//!   contact choice is on, a body that moved this frame moves the other one to its place. Contact is an input to the
//!   whole run, as the sketch asks: a nondeterministic choice the checker enumerates.

use std::fmt;

/// A member. 0 and 1 are on main; 2 is the returner; 3, when present, is a Byzantine member (n = 4).
pub type Member = u8;

/// The members that may hold seats in a run.
pub const MAIN: [Member; 2] = [0, 1];
pub const RETURNER: Member = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Obj {
    P,
    C,
    X,
    D,
}

pub const OBJS: [Obj; 4] = [Obj::P, Obj::C, Obj::X, Obj::D];

/// The creation slot an author's `Create` fills, and its `Reparent` moves.
pub fn slot(author: Member) -> Obj {
    if author == RETURNER { Obj::D } else { Obj::C }
}

/// Whether the object is a creation slot.
pub fn created(o: Obj) -> bool {
    matches!(o, Obj::C | Obj::D)
}

impl Obj {
    fn i(self) -> usize {
        self as usize
    }

    /// Whether the object is a hand or a player's body, which a landing detaches instead of destroying (the
    /// coordinator's deleted-parent ruling). The toy has none: its bodies are physics bodies (P's and X's heights), so
    /// a landing destroys them like any object. pe-world's `settle_landing` tests the logic-placed case.
    pub fn placed_by_logic(self) -> bool {
        false
    }

    /// The body index of a body object (`P` and `X` have bodies; `C` has none).
    pub fn body(self) -> Option<usize> {
        match self {
            Obj::P => Some(0),
            Obj::X => Some(1),
            Obj::C | Obj::D => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ObjState {
    pub exists: bool,
    pub field: u8,
    pub hold: Option<Member>,
    pub comp: bool,
    pub version: u8,
    pub parent: Option<Obj>,
}

impl ObjState {
    pub const GONE: ObjState = ObjState { exists: false, field: 0, hold: None, comp: false, version: 0, parent: None };
    const NEW: ObjState = ObjState { exists: true, field: 0, hold: None, comp: false, version: 0, parent: None };
}

/// The world's state at a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct World {
    pub objs: [ObjState; 4],
    /// The settings row.
    pub g: u8,
    /// The admin list, as a member bit set.
    pub admins: u8,
    /// Each body's height (0 = resting), `P`'s then `X`'s.
    pub pos: [u8; 2],
    /// The branch record's key-1 row (divergence.md 4.7), as a counter: which branch the world is on. Put-backs never
    /// copy the record; a two-merge landing applies the coordinator's rule to it (merge.rs).
    pub branch: u8,
    /// The branch record's sealed originals not yet re-issued, as a bit set.
    pub sealed: u8,
    /// The depth limit: an object may have at most this many ancestors ([`MAX_DEPTH`] unless a profile says).
    pub limit: u8,
}

/// The heights a body can take.
pub const MAX_POS: u8 = 2;

impl World {
    /// The base state `S_b`: `P` and `X` exist and rest, `C` and `D` do not exist yet, gravity is off, and the three
    /// seated members are admins.
    pub fn base() -> World {
        World::base_at(MAX_DEPTH)
    }

    /// The base state under a depth limit (the landing profile takes 2, so a returner's slot can sit two below a
    /// deleted object).
    pub fn base_at(limit: u8) -> World {
        World {
            objs: [ObjState::NEW, ObjState::GONE, ObjState::NEW, ObjState::GONE],
            g: 0,
            admins: 0b111,
            pos: [0, 0],
            branch: 1,
            sealed: 0b11,
            limit,
        }
    }

    pub fn obj(&self, o: Obj) -> &ObjState {
        &self.objs[o.i()]
    }

    pub fn obj_mut(&mut self, o: Obj) -> &mut ObjState {
        &mut self.objs[o.i()]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Op {
    Grab(Obj),
    Release(Obj),
    Write(Obj, u8),
    /// A write with a precondition: the object's version is the one given.
    WriteIf(Obj, u8, u8),
    /// Deletes the object and its children.
    Delete(Obj),
    /// Creates the author's slot (`C`, or `D` for the returner) as a child of the object (an object add-on).
    Create(Obj),
    /// Moves the author's slot under the object (an object add-on too).
    Reparent(Obj),
    /// Moves `X`, with its subtree, under the object: a structural edit of an object both lines have (r8's "a final
    /// reparent of X"). It reads `X`'s descendants, for the depth limit.
    NestX(Obj),
    /// Attaches a component to the object (a component add-on).
    Attach(Obj),
    WriteG(u8),
    AddAdmin(Member),
    RemoveAdmin(Member),
    /// A `Branch` main took inside the gap (r8): the line switch and a new branch record. Not an entry in the design;
    /// the toy carries it as main's op that applies first in its frame, reads nothing and is never refused, so main's
    /// line, `O`, `W` and the definitions all take it at the top of its frame.
    Branch,
}

/// Why the ordinary rules refused an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Reason {
    /// The object does not exist (deleted first, or never created).
    Gone,
    /// Another member holds it.
    Held,
    /// A release by a member that does not hold it.
    NotHolder,
    /// A precondition's version did not match.
    Precondition,
    /// The author's creation slot exists already.
    Exists,
    /// A seat or admin change by a member that is not an admin.
    NotAdmin,
    /// An add or a move that would put an object below the depth limit ([`MAX_DEPTH`]).
    TooDeep,
    /// A grab of a body in motion (raised above its rest): out of the hand's reach, as pe-world's reach rule refuses
    /// a grab of a ball that has moved away. It makes a final grab's outcome depend on the physics, so a returning
    /// push that moves a body by contact can change it (9.5's example: a push that hits a resting ball a final grab
    /// holds).
    Moving,
}

/// An applied entry's state-dependent outcome under the ordinary rules (9.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Outcome {
    Applied,
    /// A grab the rules granted.
    Granted,
    /// An object add-on (created under, or reparented to, an object) whose parent was deleted first: kept, with no
    /// parent (9.2, the delete rule).
    Orphaned,
    /// A delete of an object already gone.
    AlreadyDeleted,
    Refused(Reason),
}

/// The depth limit: an object may have at most this many ancestors (one level of children below a root).
pub const MAX_DEPTH: u8 = 1;

/// An existing object's ancestors in `w`, nearest first.
pub fn ancestors(w: &World, o: Obj) -> Vec<Obj> {
    let mut v = Vec::new();
    let mut at = o;
    while let Some(p) = w.obj(at).parent.filter(|p| w.obj(*p).exists && !v.contains(p) && *p != o) {
        v.push(p);
        at = p;
    }
    v
}

/// An object's existing descendants in `w`, in id order.
pub fn descendants(w: &World, o: Obj) -> Vec<Obj> {
    OBJS.iter().copied().filter(|c| *c != o && w.obj(*c).exists && ancestors(w, *c).contains(&o)).collect()
}

fn depth(w: &World, o: Obj) -> u8 {
    ancestors(w, o).len() as u8
}

/// The ordinary rules: `op` by `author` on `w`, in place, with its outcome.
pub fn apply(w: &mut World, author: Member, op: Op, moved: &mut [bool; 2]) -> Outcome {
    let held_by_other = |s: &ObjState| s.hold.is_some_and(|h| h != author);
    match op {
        Op::Branch => {
            w.branch = w.branch.wrapping_add(1);
            w.sealed = 0b11;
            Outcome::Applied
        }
        Op::Grab(o) => {
            if o.body().is_some_and(|b| w.pos[b] > 0) && w.obj(o).exists {
                return Outcome::Refused(Reason::Moving);
            }
            let s = w.obj_mut(o);
            if !s.exists {
                return Outcome::Refused(Reason::Gone);
            }
            if held_by_other(s) {
                return Outcome::Refused(Reason::Held);
            }
            s.hold = Some(author);
            Outcome::Granted
        }
        Op::Release(o) => {
            let s = w.obj_mut(o);
            if !s.exists {
                return Outcome::Refused(Reason::Gone);
            }
            if s.hold != Some(author) {
                return Outcome::Refused(Reason::NotHolder);
            }
            s.hold = None;
            Outcome::Applied
        }
        Op::Write(o, v) | Op::WriteIf(o, _, v) => {
            let s = *w.obj(o);
            if !s.exists {
                return Outcome::Refused(Reason::Gone);
            }
            if held_by_other(&s) {
                return Outcome::Refused(Reason::Held);
            }
            if let Op::WriteIf(_, version, _) = op
                && s.version != version
            {
                return Outcome::Refused(Reason::Precondition);
            }
            let s = w.obj_mut(o);
            s.field = v;
            s.version = (s.version + 1) % 3;
            if let Some(b) = o.body() {
                // A write to a body places it: field 1 raises it to the top.
                w.pos[b] = if v == 1 { MAX_POS } else { 0 };
                moved[b] = true;
            }
            Outcome::Applied
        }
        Op::Delete(o) => {
            let s = *w.obj(o);
            if !s.exists {
                return Outcome::AlreadyDeleted;
            }
            if held_by_other(&s) {
                return Outcome::Refused(Reason::Held);
            }
            *w.obj_mut(o) = ObjState::GONE;
            if let Some(b) = o.body() {
                w.pos[b] = 0;
            }
            // The subtree: each created object that is this object's child.
            for c in [Obj::C, Obj::D] {
                if c != o && w.obj(c).exists && w.obj(c).parent == Some(o) {
                    *w.obj_mut(c) = ObjState::GONE;
                }
            }
            // A nested X is not an add-on: it is orphaned, not deleted.
            if o != Obj::X && w.obj(Obj::X).parent == Some(o) {
                w.obj_mut(Obj::X).parent = None;
            }
            Outcome::Applied
        }
        Op::Create(under) => {
            let c = slot(author);
            if w.obj(c).exists {
                return Outcome::Refused(Reason::Exists);
            }
            if created(under) {
                return Outcome::Refused(Reason::Gone);
            }
            // The user's rule: if the delete came first, the add-on is orphaned.
            let parent_there = w.obj(under).exists;
            if parent_there && depth(w, under) + 1 > w.limit {
                return Outcome::Refused(Reason::TooDeep);
            }
            *w.obj_mut(c) = ObjState { parent: parent_there.then_some(under), ..ObjState::NEW };
            if parent_there { Outcome::Applied } else { Outcome::Orphaned }
        }
        Op::Reparent(under) => {
            let c = slot(author);
            let s = *w.obj(c);
            if !s.exists || created(under) {
                return Outcome::Refused(Reason::Gone);
            }
            if held_by_other(&s) {
                return Outcome::Refused(Reason::Held);
            }
            // Reparented to an object deleted first: orphaned (9.2's delete rule, world-model.md 7.5).
            if !w.obj(under).exists {
                w.obj_mut(c).parent = None;
                return Outcome::Orphaned;
            }
            if depth(w, under) + 1 > w.limit {
                return Outcome::Refused(Reason::TooDeep);
            }
            w.obj_mut(c).parent = Some(under);
            Outcome::Applied
        }
        Op::NestX(under) => {
            let s = *w.obj(Obj::X);
            if !s.exists || under == Obj::X || created(under) {
                return Outcome::Refused(Reason::Gone);
            }
            if held_by_other(&s) {
                return Outcome::Refused(Reason::Held);
            }
            if !w.obj(under).exists {
                w.obj_mut(Obj::X).parent = None;
                return Outcome::Orphaned;
            }
            // X goes one below `under`, and its subtree with it: the rule reads X's descendants.
            let below = u8::from(!descendants(w, Obj::X).is_empty());
            if depth(w, under) + 1 + below > w.limit {
                return Outcome::Refused(Reason::TooDeep);
            }
            w.obj_mut(Obj::X).parent = Some(under);
            Outcome::Applied
        }
        Op::Attach(o) => {
            // A component add-on on an object deleted first is refused, and its author is told (9.2, file 14 9.2).
            let s = w.obj_mut(o);
            if !s.exists {
                return Outcome::Refused(Reason::Gone);
            }
            s.comp = true;
            Outcome::Applied
        }
        Op::WriteG(v) => {
            w.g = v;
            Outcome::Applied
        }
        Op::AddAdmin(m) | Op::RemoveAdmin(m) => {
            if w.admins & (1 << author) == 0 {
                return Outcome::Refused(Reason::NotAdmin);
            }
            if let Op::AddAdmin(_) = op {
                w.admins |= 1 << m;
            } else {
                w.admins &= !(1 << m);
            }
            Outcome::Applied
        }
    }
}

/// The single-pass merge's put-back (@world-model's pe-world operation in miniature): copy object `o` from `src`
/// into `w` whole, existence included (a deleted object comes back), with its body's height and this frame's motion
/// (`moved`) when it has one and `with_body` is set. An object whose parent is gone in `w` comes back orphaned, the
/// user's delete rule (the delete came first); the parent itself returns only if the entry read it (the
/// coordinator's ruling B, 2026-11-28).
pub fn copy_obj(w: &mut World, moved: &mut [bool; 2], src: &World, src_moved: &[bool; 2], o: Obj, with_body: bool) {
    let mut s = *src.obj(o);
    if s.parent.is_some_and(|p| !w.obj(p).exists) {
        s.parent = None;
    }
    *w.obj_mut(o) = s;
    if let Some(b) = o.body()
        && with_body
    {
        w.pos[b] = src.pos[b];
        moved[b] = src_moved[b];
    }
}

/// One change an earlier merge made, as the toy states it: a merge can leave any state, and these cover an object's
/// field, its existence, its body's height, the settings row and an admin bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Edit {
    /// The object's field flipped, under a new version (if it exists).
    Field(Obj),
    /// The object gone, with the frame of its tombstone in `S_A1` (`None`: expired); a child of it on main's line is
    /// orphaned.
    Gone(Obj, Option<u8>),
    /// The object and its subtree on main's line gone (merge 1 applied a delete that came second), each with the
    /// tombstone's frame.
    GoneTree(Obj, Option<u8>),
    /// `X` moved under the object (merge 1 applied a nesting), if both exist, with its nest frame: the frame at which
    /// the create or reparent that took effect in merge 1's W pass brought `X` there, ancestors included (merge 1's
    /// joined frames, kept with `S_A1` in its carry); `None`: not found.
    Nest(Obj, Option<u8>),
    /// The body raised one unit (if it exists).
    Raise(Obj),
    /// The settings row flipped.
    G,
    /// The member's admin bit cleared.
    DropAdmin(Member),
    /// A sealed original used up (merge 1 applied its re-issue).
    UseSealed(u8),
    /// A new branch record: merge 1's landing carries a branch main's state before it lacks (a branch seen by one side).
    Branch,
}

/// Applies one edit to `w`.
pub fn edit_state(w: &mut World, e: Edit) {
    match e {
        Edit::Field(o) => {
            let s = w.obj_mut(o);
            if s.exists {
                s.field ^= 1;
                s.version = s.version.saturating_add(1);
            }
        }
        Edit::Gone(o, _) => {
            *w.obj_mut(o) = ObjState::GONE;
            if let Some(b) = o.body() {
                w.pos[b] = 0;
            }
            for c in OBJS {
                if w.obj(c).parent == Some(o) {
                    w.obj_mut(c).parent = None;
                }
            }
        }
        Edit::GoneTree(o, _) => {
            for d in descendants(w, o).into_iter().chain([o]) {
                *w.obj_mut(d) = ObjState::GONE;
                if let Some(b) = d.body() {
                    w.pos[b] = 0;
                }
            }
        }
        Edit::Nest(under, _) => {
            if under != Obj::X && w.obj(Obj::X).exists && w.obj(under).exists {
                w.obj_mut(Obj::X).parent = Some(under);
            }
        }
        Edit::Raise(o) => {
            if let Some(b) = o.body()
                && w.obj(o).exists
            {
                w.pos[b] = (w.pos[b] + 1).min(MAX_POS);
            }
        }
        Edit::G => w.g ^= 1,
        Edit::DropAdmin(a) => w.admins &= !(1 << a),
        Edit::UseSealed(b) => w.sealed &= !(1 << b),
        Edit::Branch => {
            w.branch = w.branch.wrapping_add(1);
            w.sealed = 0b11;
        }
    }
}

/// The put-back of member `a`'s admin bit from `src` into `w`.
pub fn copy_admin(w: &mut World, src: &World, a: Member) {
    w.admins = (w.admins & !(1 << a)) | (src.admins & (1 << a));
}

/// One physics step at the end of a frame, after its entries: reads every body and `g`, writes the bodies that move.
/// `contact` is the frame's contact choice; `moved` says which bodies an entry moved this frame.
pub fn step(w: &mut World, contact: bool, moved: [bool; 2]) {
    let exists = [w.obj(Obj::P).exists, w.obj(Obj::X).exists];
    let mut now = moved;
    for b in 0..2 {
        if exists[b] && w.g == 1 && w.pos[b] > 0 && !moved[b] {
            w.pos[b] -= 1;
            now[b] = true;
        }
    }
    if contact && exists[0] && exists[1] && now[0] != now[1] {
        let (from, to) = if now[0] { (0, 1) } else { (1, 0) };
        w.pos[to] = w.pos[from];
    }
}

impl fmt::Display for Obj {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}",
            match self {
                Obj::P => "p",
                Obj::C => "c",
                Obj::X => "x",
                Obj::D => "d",
            }
        )
    }
}
