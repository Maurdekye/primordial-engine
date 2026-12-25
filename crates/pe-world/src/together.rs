//! What belongs together, and what comes by itself (world-model.md 3.5, 3.5a; @engine-architect, 2026-12-24): the one place
//! that says so, for the cells ([`crate::places`]), for what a part of a world has ([`crate::part`]) and for what a machine
//! may say of it ([`crate::here`]).
//!
//! - **A mere group** has nothing of its own but what [`PLAIN`] lists. Anything else, and an object takes everything below it
//!   along: what is drawn, heard, shines, can be touched, has a script or a file. So a lamp can be deleted wherever it is.
//!   A row counts whether it is on or off, or nobody could delete a lamp whose light is off.
//! - **What moves freely** is a thing of its own wherever it hangs. Below something that can move it comes with that, since its
//!   place is kept relative to it; below what stands still it comes by itself, or one box on a floor would bring all the
//!   others.
//! - **What is said to be separate** ([`Separate`]): below such an object each comes by itself, and nobody looks past it to see what
//!   takes them along. Not where all comes along whatever it is: with what can move, and in a folder.
//! - **A sun by itself** takes nothing along: it is on every machine, and so would be whatever hangs below it.
//! - **The mark** ([`Node::apart`](pe_sim::Node::apart)) is on every object below which something comes by itself, or ever did. Without it, all
//!   there is below an object is here, on any machine that has the object. It is state, and set where a change is complete
//!   ([`World::settle_apart`]), so whoever takes part in the change sets it alike.

use std::collections::{BTreeMap, BTreeSet};

use pe_core::ObjectId;
use pe_sim::{Component, ComponentId, SimStore};

use crate::components::{Folder, Name, Player, RigidBody, Separate, body_kind, ids};
use crate::follow::Touched;
use crate::places::is_sun;
use crate::savelog::State;
use crate::switch::has_own;
use crate::world::{DEPTH_LIMIT_MAX, World};

/// The rows a mere group may have, each with why it is nothing of the object's own. Whatever isn't here makes an object
/// take along what is below it, so a component that is forgotten costs a larger thing, never one nobody can delete.
pub const PLAIN: [(ComponentId, &str); 14] = [
    (ComponentId::NODE, "where it hangs"),
    (ComponentId::TRANSFORM, "where it is"),
    (ids::BODY_STATE, "written by the engine beside a body, which counts itself"),
    (ids::NAME, "what it is called"),
    (ids::SIM_SIZE, "every object has one"),
    (ids::ACTIVE, "whether it is on"),
    (ids::PROTECTION, "who may edit it"),
    (ids::STARTER, "where it was copied from"),
    (ids::MADE, "which guest made it"),
    (ids::ACCESS, "a setting of the domain"),
    (ids::INVITED, "a setting of the domain"),
    (ids::LIMITS, "a setting of the domain"),
    (ids::SCRIPTS_HELD, "a setting of the domain"),
    (ids::SIM_RANGE, "a setting of the domain"),
];

fn is_plain(c: ComponentId) -> bool {
    PLAIN.iter().any(|p| p.0 == c)
}

/// What the rule asks of the objects it is asked about. A running world has them, and so has a home's file ([`State`]), which has
/// to say the same of them as the world it was saved from.
pub(crate) trait Objects {
    type Id: Copy + Ord;

    /// What `x` hangs below, if that is here.
    fn parent(&self, x: Self::Id) -> Option<Self::Id>;

    /// What `f` makes of `x`'s row of `T`, if it has one, whether that is on or off.
    fn row<T: Component, R>(&self, x: Self::Id, f: impl FnOnce(&T) -> R) -> Option<R>;

    /// Whether `x` has a row of any component that `which` holds for.
    fn has_row_of(&self, x: Self::Id, which: impl Fn(ComponentId) -> bool) -> bool;

    /// Whether `x` has the mark ([`Node::apart`](pe_sim::Node::apart)).
    fn marked(&self, x: Self::Id) -> bool;

    /// Whether nothing here is switched off, where that is known at once.
    fn none_off(&self) -> bool {
        false
    }
}

/// [`Objects`] that also know what hangs below each.
pub(crate) trait Tree: Objects {
    fn below(&self, x: Self::Id) -> impl Iterator<Item = Self::Id>;
}

impl Objects for SimStore {
    type Id = ObjectId;

    fn parent(&self, x: ObjectId) -> Option<ObjectId> {
        SimStore::parent(self, x)
    }

    fn row<T: Component, R>(&self, x: ObjectId, f: impl FnOnce(&T) -> R) -> Option<R> {
        self.get::<T>(x).map(f)
    }

    fn has_row_of(&self, x: ObjectId, which: impl Fn(ComponentId) -> bool) -> bool {
        SimStore::has_row_of(self, x, which)
    }

    fn marked(&self, x: ObjectId) -> bool {
        self.node(x).apart != 0
    }

    fn none_off(&self) -> bool {
        crate::switch::unused(self)
    }
}

impl Tree for SimStore {
    fn below(&self, x: ObjectId) -> impl Iterator<Item = ObjectId> {
        self.children(x)
    }
}

/// By their numbers. Of a home that was read in part, all that is above an object has to be here before anything is asked of it.
impl Objects for State {
    type Id = u64;

    fn parent(&self, x: u64) -> Option<u64> {
        self.objects.get(&x)?.parent.filter(|p| self.objects.contains_key(p))
    }

    fn row<T: Component, R>(&self, x: u64, f: impl FnOnce(&T) -> R) -> Option<R> {
        let row = self.objects.get(&x)?.rows.iter().find(|r| r.0 == T::ID)?;
        bytemuck::try_pod_read_unaligned::<T>(&row.1).ok().map(|t| f(&t))
    }

    fn has_row_of(&self, x: u64, which: impl Fn(ComponentId) -> bool) -> bool {
        self.objects.get(&x).is_some_and(|e| e.rows.iter().any(|r| which(r.0)))
    }

    fn marked(&self, x: u64) -> bool {
        self.objects.get(&x).is_some_and(|e| e.apart)
    }
}

/// A [`State`] with what hangs below each of its objects.
struct WithBelow<'a>(&'a State, BTreeMap<u64, Vec<u64>>);

impl Objects for WithBelow<'_> {
    type Id = u64;

    fn parent(&self, x: u64) -> Option<u64> {
        self.0.parent(x)
    }

    fn row<T: Component, R>(&self, x: u64, f: impl FnOnce(&T) -> R) -> Option<R> {
        self.0.row(x, f)
    }

    fn has_row_of(&self, x: u64, which: impl Fn(ComponentId) -> bool) -> bool {
        self.0.has_row_of(x, which)
    }

    fn marked(&self, x: u64) -> bool {
        self.0.marked(x)
    }
}

impl Tree for WithBelow<'_> {
    fn below(&self, x: u64) -> impl Iterator<Item = u64> {
        self.1.get(&x).into_iter().flatten().copied()
    }
}

/// The objects of `s` that lack the mark, by what is in `s`: for a home that gets something without being open. It costs what
/// `s` holds.
pub(crate) fn unmarked_in(s: &State) -> BTreeSet<u64> {
    let mut below: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for &x in s.objects.keys() {
        if let Some(p) = s.parent(x) {
            below.entry(p).or_default().push(x);
        }
    }
    unmarked(&WithBelow(s, below), s.objects.keys().copied().collect())
}

/// Whether `x` only groups others.
pub(crate) fn mere_group<S: Objects>(s: &S, x: S::Id) -> bool {
    !s.has_row_of(x, |c| !is_plain(c))
}

/// Whether everything below `x` that doesn't move freely is one thing with it.
pub(crate) fn holds_all_below<S: Objects>(s: &S, x: S::Id) -> bool {
    !mere_group(s, x) && !is_sun(s, x) && !separates(s, x)
}

/// Whether what hangs right below `x` is no part of it nor of anything above it ([`Separate`], on or off, as any row counts here).
pub(crate) fn separates<S: Objects>(s: &S, x: S::Id) -> bool {
    s.row::<Separate, _>(x, |_| ()).is_some() && !brings_all(s, x)
}

/// Whether `x` has a body that is on by itself and of a kind that `which` holds for.
fn has_body<S: Objects>(s: &S, x: S::Id, which: impl Fn(u32) -> bool) -> bool {
    has_own::<RigidBody, S>(s, x) && s.row::<RigidBody, _>(x, |b| which(b.kind)) == Some(true)
}

fn is_player<S: Objects>(s: &S, x: S::Id) -> bool {
    s.row::<Player, _>(x, |_| ()).is_some()
}

/// Whether `x` moves by itself, wherever it hangs: a player's body, or a body that isn't fixed or driven. One that is off by
/// itself doesn't (3.2c).
pub(crate) fn moves_freely<S: Objects>(s: &S, x: S::Id) -> bool {
    is_player(s, x) || has_body(s, x, |k| k == body_kind::DYNAMIC)
}

/// Whether `x` can move, freely or driven.
fn can_move<S: Objects>(s: &S, x: S::Id) -> bool {
    is_player(s, x) || has_body(s, x, |k| k != body_kind::STATIC)
}

/// Whether what hangs on `on` and moves freely comes along with what that is one thing with: something from there up can move.
pub(crate) fn is_carried<S: Objects>(s: &S, on: S::Id) -> bool {
    up(s, Some(on)).any(|a| can_move(s, a))
}

/// `from` and all above it. In a damaged file they can go round in a circle; no world has more of them than this.
fn up<S: Objects>(s: &S, from: Option<S::Id>) -> impl Iterator<Item = S::Id> + '_ {
    std::iter::successors(from, |&a| s.parent(a)).take(DEPTH_LIMIT_MAX as usize + 1)
}

/// The object that `x` is one thing with, itself if there is none. What lies in a folder goes where the folder goes, the
/// outermost one. Then the first at or above it that moves freely, else the outermost that takes along what is below it, up to the first
/// above it that separates what it has below.
pub(crate) fn owner<S: Objects>(s: &S, x: S::Id) -> S::Id {
    let x = up(s, s.parent(x)).filter(|&a| has_own::<Folder, S>(s, a)).last().unwrap_or(x);
    up(s, Some(x))
        .find(|&a| moves_freely(s, a))
        .or_else(|| {
            let above = up(s, s.parent(x)).take_while(|&a| !separates(s, a));
            std::iter::once(x).chain(above).filter(|&a| holds_all_below(s, a)).last()
        })
        .unwrap_or(x)
}

/// The topmost object of what comes and goes together with `x`: its [`owner`], and if that moves freely below something that
/// can move, what that one comes with.
pub(crate) fn unit_of<S: Objects>(s: &S, x: S::Id) -> S::Id {
    let mut at = owner(s, x);
    // Each time it goes further up.
    for _ in 0..=DEPTH_LIMIT_MAX {
        if !moves_freely(s, at) {
            break;
        }
        match up(s, s.parent(at)).find(|&a| can_move(s, a)) {
            Some(mover) => at = owner(s, mover),
            None => break,
        }
    }
    at
}

/// Whether all there is below `x` comes along with it, whatever that is: it can move, or something it is a part of can, or it
/// lies in a folder or is one. Then the mark on it says nothing: it has it from before.
pub(crate) fn brings_all<S: Objects>(s: &S, x: S::Id) -> bool {
    up(s, Some(x)).any(|a| can_move(s, a) || has_own::<Folder, S>(s, a))
}

/// What an object brings along of what hangs right below it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Brings {
    /// Nothing: each of them comes by itself.
    Nothing,
    /// All but what moves freely.
    Parts,
    /// All of it, whatever it is, and so on down: what can move does, and a folder.
    All,
}

/// What `top`, which is a [`unit_of`] something, brings along.
pub(crate) fn brings<S: Objects>(s: &S, top: S::Id) -> Brings {
    if can_move(s, top) || has_own::<Folder, S>(s, top) {
        Brings::All
    } else if holds_all_below(s, top) {
        Brings::Parts
    } else {
        Brings::Nothing
    }
}

/// Whether `x` comes along with the object right above it, which came along or is the topmost and brings `above`; and what
/// `x` brings in turn. `None`: it comes by itself.
pub(crate) fn brought<S: Objects>(s: &S, above: Brings, x: S::Id) -> Option<Brings> {
    match above {
        Brings::Nothing => None,
        Brings::Parts if moves_freely(s, x) => None,
        Brings::Parts if separates(s, x) => Some(Brings::Nothing),
        Brings::Parts => Some(brings(s, x).max(Brings::Parts)),
        Brings::All => Some(Brings::All),
    }
}

/// What comes and goes with `top`, which is a [`unit_of`] something: itself and all below it but what comes by itself.
pub(crate) fn members<S: Tree>(s: &S, top: S::Id) -> Vec<S::Id> {
    let (mut out, mut stack) = (Vec::new(), vec![(top, brings(s, top))]);
    while let Some((x, along)) = stack.pop() {
        out.push(x);
        if along != Brings::Nothing {
            stack.extend(s.below(x).filter_map(|c| Some((c, brought(s, along, c)?))));
        }
    }
    out
}

pub(crate) fn is_template<S: Objects>(s: &S, x: S::Id) -> bool {
    up(s, Some(x)).last().is_some_and(|top| crate::templates::has_folder_name(s, top))
}

/// Whether `x`, a thing, says how the domain is ([`ids::OF_THE_DOMAIN`]): then everybody has it, wherever they are. An edit gives
/// such rows only to an object without a parent and without a body ([`World::keeps_settings_apart`]).
pub(crate) fn is_of_the_domain<S: Objects>(s: &S, x: S::Id) -> bool {
    s.parent(x).is_none()
        && s.has_row_of(x, |c| ids::OF_THE_DOMAIN.contains(&c))
        && !s.has_row_of(x, |c| ids::NOT_OF_THE_DOMAIN.contains(&c))
}

/// Whether `x` has the mark: something below it comes by itself, or did.
pub(crate) fn has_apart(s: &SimStore, x: ObjectId) -> bool {
    s.marked(x) && !is_template(s, x)
}

/// The objects whose part in all this is another in `now` than in `before`, or that hang elsewhere: for all below them it can
/// be, too. It costs what changed between the two.
fn turned(before: &SimStore, now: &SimStore) -> Vec<ObjectId> {
    let kept = before.keep_rows(&[ids::BODY_STATE]);
    let mut t = Touched::new(now, &kept);
    let mut out = t.rehung();
    let part = |s: &SimStore, x: ObjectId| {
        let folder = has_own::<Folder, _>(s, x);
        (holds_all_below(s, x), moves_freely(s, x), can_move(s, x), folder, separates(s, x))
    };
    let other = |x: &ObjectId| part(before, *x) != part(now, *x);
    for c in now.registry().iter().map(|d| d.id()).filter(|&c| !is_plain(c)) {
        // Only of these the row itself counts, not just whether there is one: scripts write thousands of others in a frame.
        let counts = [ids::RIGID_BODY, ids::LIGHT].contains(&c);
        let came_or_went = |x: ObjectId| kept.has(c, x) != now.get_raw(c, x).is_some();
        out.extend(t.rows(c).into_iter().filter(|&x| counts || came_or_went(x)).filter(other));
    }
    out.extend(t.rows(ids::ACTIVE).into_iter().filter(other));
    let folder = |n: Option<&Name>| n.is_some_and(|n| crate::templates::is_folder_name_ref(&n.text));
    out.extend(t.rows(ids::NAME).into_iter().filter(|&x| folder(kept.get(x)) != folder(now.get(x))));
    out.retain(|&x| now.exists(x));
    out
}

/// What is above each of `tops`, and of all below them, that comes by itself or has the mark, and doesn't have it yet.
fn unmarked<S: Tree>(s: &S, tops: Vec<S::Id>) -> BTreeSet<S::Id> {
    let (mut stack, mut seen, mut marks) = (tops, BTreeSet::new(), BTreeSet::new());
    while let Some(x) = stack.pop() {
        if !seen.insert(x) || is_template(s, x) {
            continue;
        }
        stack.extend(s.below(x));
        // Above one that has it, all have it.
        let lacks = |a: S::Id, marks: &BTreeSet<S::Id>| !s.marked(a) && !marks.contains(&a);
        if s.parent(x).is_some_and(|p| lacks(p, &marks)) && (s.marked(x) || unit_of(s, x) == x) {
            let above: Vec<S::Id> = up(s, s.parent(x)).take_while(|&a| lacks(a, &marks)).collect();
            marks.extend(above);
        }
    }
    marks
}

impl World {
    /// Whether something below `x` comes by itself or ever did, so that there may be more below it than what is here.
    pub fn may_have_more(&self, x: ObjectId) -> bool {
        has_apart(&self.store, x)
    }

    /// Sets the mark wherever this state calls for one since `before`, at the end of a change, and gives the objects that got
    /// it.
    ///
    /// Only what something was one thing with can lack the mark above it, so whoever has any of it has all that gets one.
    ///
    /// None of it is a read of the change's: a merge works the marks out anew, and one that is set stays. Else it would take
    /// away what others have hung there meanwhile.
    pub(crate) fn settle_apart(&mut self, before: &SimStore) -> Vec<ObjectId> {
        if !self.goes_by_cell() {
            return Vec::new();
        }
        let s = &self.store;
        let marks = s.unrecorded(|| unmarked(s, turned(before, s)));
        for &x in &marks {
            self.store.set_apart(x, true);
        }
        marks.into_iter().collect()
    }

    /// The objects of `before` whose part in the rule is another here, or that hang elsewhere. An edit that does that rests on all
    /// that is below them ([`SimStore::note_list`]).
    pub(crate) fn turned_since(&self, before: &SimStore) -> Vec<ObjectId> {
        if !self.goes_by_cell() {
            return Vec::new();
        }
        let s = &self.store;
        s.unrecorded(|| turned(before, s).into_iter().filter(|&x| before.exists(x)).collect())
    }

    /// The marks of a world that was put together by hand, as they are for what there is now: for whoever makes one without
    /// entries, once it is done.
    pub fn settle_apart_anew(&mut self) {
        // In a part: never called for one, whose marks come with it.
        let all: Vec<ObjectId> = self.store.objects().collect();
        for &x in &all {
            self.store.set_apart(x, false);
        }
        if self.goes_by_cell() {
            for x in unmarked(&self.store, all) {
                self.store.set_apart(x, true);
            }
        }
    }

    /// Sets the marks of objects that were just put in as `ids`, each with all its rows: `marked` had one when they were saved, and
    /// keep it, since in a part of a domain what they had it for needn't be here. And whatever calls for one among them.
    pub(crate) fn settle_placed(&mut self, marked: Vec<ObjectId>, ids: &[ObjectId]) {
        if !self.goes_by_cell() {
            return;
        }
        // Of an object that was left out this sets nothing.
        marked.into_iter().for_each(|x| self.store.set_apart(x, true));
        let here = ids.iter().copied().filter(|&x| self.store.exists(x)).collect();
        for x in unmarked(&self.store, here) {
            self.store.set_apart(x, true);
        }
    }

    /// Whether everything has the mark that something comes by itself below, and all above it.
    #[cfg(any(test, feature = "test-util"))]
    pub fn apart_holds(&self) -> bool {
        // In a part: of what is here.
        let all = self.store.objects().collect();
        unmarked(&self.store, all).is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::Light;
    use crate::{BlobStore, GENESIS};
    use pe_core::MemberKey;
    use pe_sim::Transform;

    /// What the marks cost at the end of a step in which scripts wrote 1,000 rows and hung nothing anywhere: the same in a
    /// world of 1,000 objects and of 4,000 (Isolation Invariance; @engine-architect). Measured, not gated.
    #[test]
    #[ignore = "a measurement: cargo test --release -p pe-world --lib what_settling_costs -- --ignored --nocapture"]
    fn what_settling_costs() {
        for n in [1_000u128, 4_000, 16_000] {
            let mut w = World::new(1, BlobStore::default());
            let floor = ObjectId::from_u128(1);
            w.create(floor, None, MemberKey::LOGIC, GENESIS).expect("made");
            w.insert(floor, Transform::IDENTITY).expect("placed");
            for x in (2..n + 2).map(ObjectId::from_u128) {
                w.create(x, Some(floor), MemberKey::LOGIC, GENESIS).expect("made");
                w.insert(x, Transform::IDENTITY).expect("placed");
                w.insert(x, Light::default()).expect("a lamp");
            }
            w.settle_apart_anew();
            let mut took = Vec::new();
            for step in 0..50u16 {
                let before = w.store.clone();
                for x in (2..1_002).map(ObjectId::from_u128) {
                    w.store.insert(x, Transform::local([f64::from(step), 0.0, 0.0])).expect("moved");
                    let range = 1.0 + f32::from(step);
                    w.store.insert(x, Light { range, ..Light::default() }).expect("dimmed");
                }
                let at = std::time::Instant::now();
                assert!(w.settle_apart(&before).is_empty());
                took.push(at.elapsed());
            }
            took.sort_unstable();
            println!("{n} objects, 1,000 of them written: {:?} (median), {:?} (longest)", took[25], took[49]);
        }
    }

    /// A saved home says the same of every object as the world it was saved from: what it comes with, what it brings, and
    /// whether it has the mark. Of everything there is, hung below everything else, three deep.
    #[test]
    fn a_saved_home_says_the_same_as_its_world() {
        use crate::components::{Active, OneThing, Separate, light_kind};
        use crate::savelog::{Entry, at_number};
        use pe_sim::Place;

        let sun = Light { kind: light_kind::DIRECTIONAL, ..Light::default() };
        let driven = RigidBody { kind: body_kind::KINEMATIC, ..RigidBody::STATIC_DEFAULT };
        let ball = RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::STATIC_DEFAULT };
        let folder_off = Active { on: 1, ..Active::default() }.listing([ids::FOLDER]).expect("can be off");
        let dress = |w: &mut World, x: ObjectId, kind: u64| {
            let s = &mut w.store;
            match kind {
                0 => s.insert(x, Transform::IDENTITY),
                1 => s.insert(x, Light::default()),
                2 => s.insert(x, sun),
                3 => s.insert(x, RigidBody::STATIC_DEFAULT),
                4 => s.insert(x, driven),
                5 => s.insert(x, ball),
                6 => s.insert(x, RigidBody { active: 0, ..ball }),
                7 => s.insert(x, Folder::default()),
                8 => s.insert(x, Folder::default()).and_then(|()| s.insert(x, folder_off)),
                9 => s.insert(x, OneThing::default()),
                10 => s.insert(x, Separate::default()),
                _ => s.insert(x, OneThing::default()).and_then(|()| s.insert(x, Separate::default())),
            }
            .expect("a row");
        };
        const KINDS: u64 = 12;
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        let (mut parents, mut next) = (vec![None], 0);
        for _ in 0..3 {
            let mut made = Vec::new();
            for p in parents {
                for kind in 0..KINDS {
                    let x = at_number(next);
                    next += 1;
                    w.create(x, p, MemberKey::LOGIC, GENESIS).expect("made");
                    dress(&mut w, x, kind);
                    made.push(Some(x));
                }
            }
            parents = made;
        }
        let number = |x: ObjectId| (0..next).find(|&n| at_number(n) == x);
        let mut saved = State::default();
        for n in 0..next {
            let x = at_number(n);
            let rows = w.store.registry().iter().map(|d| d.id());
            let rows = rows.filter(|c| ![ComponentId::NODE, ids::BODY_STATE].contains(c));
            let rows = rows.filter_map(|c| Some((c, w.store.get_raw(c, x)?.to_vec()))).collect();
            let parent = w.store.parent(x).and_then(number);
            let (made, apart, modes) = (0, false, Vec::new());
            let only_place = false;
            saved.objects.insert(
                n,
                Entry { id: x, parent, place: Place::NONE, made, apart, only_place, rows, modes, maker: None },
            );
        }
        let mut tops = BTreeSet::new();
        for n in 0..next {
            let x = at_number(n);
            let top = unit_of(&w.store, x);
            assert_eq!(at_number(unit_of(&saved, n)), top, "{n}");
            assert_eq!(brings(&saved, n), brings(&w.store, x), "{n}");
            assert_eq!(unit_of(&w.store, top), top, "{n}");
            tops.insert(top);
        }
        // Everything is in one unit, the one it says.
        let of: Vec<(ObjectId, ObjectId)> =
            tops.iter().flat_map(|&t| members(&w.store, t).into_iter().map(move |x| (x, t))).collect();
        assert_eq!(of.len() as u64, next);
        assert!(of.iter().all(|&(x, t)| unit_of(&w.store, x) == t));
        let all = w.store.objects().collect();
        let marks: BTreeSet<ObjectId> = unmarked_in(&saved).into_iter().map(at_number).collect();
        assert!(!marks.is_empty() && marks == unmarked(&w.store, all));
    }

    /// Whatever is on the list has a reason beside it, once, and is a component of the engine.
    #[test]
    fn the_list_of_plain_rows_says_why() {
        for (n, (c, why)) in PLAIN.iter().enumerate() {
            assert!(!why.is_empty() && PLAIN[..n].iter().all(|p| p.0 != *c), "{c:?}");
            assert!(c.0 <= ids::LAST.0, "{c:?}");
        }
        // Whoever adds one says here what it is: with it, an object that has nothing else can't be deleted in a part of a
        // world once something hung below it.
        assert_eq!(PLAIN.len(), 14);
        assert!(!is_plain(Light::ID) && !is_plain(ids::MATERIAL) && !is_plain(ids::FILE));
    }
}
