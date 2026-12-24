//! Primordial Engine fork (regions, step 3a): where a step looked and what it joined, for a machine that holds only a part of
//! the world. Opt-in through [`set_step_log`], in no image or hash, and no step reads it: every result is the same with it on
//! or off.
//!
//! **Looks:** every box a step searched for something to touch, with the body it searched for. A body's outcome can depend
//! on a body it had no contact with only by finding it in one of these, so if every place they reach into is held whole, the
//! step of what is held was exact, but for what comes in from elsewhere. The searches of a step:
//! - the pair update: each dynamic or kinematic shape's box in the tree, once it changed;
//! - the swept pass: each piece of a swept body's way, again after a hit. Its own way, not widened by how far others may
//!   come to meet it: they look for themselves where they are held;
//! - the continuous pass: a fast body's whole way.
//!
//! **What is checked:** the searches of the swept and the continuous pass, by box or ray, go through three functions of the
//! tree. In debug builds these tell a [`Watch`], and [`World::step`] checks that each one is among the looks. It sees its own
//! thread only. It doesn't see the pair update, which walks the trees by itself: that one is noted by the marks it goes by.
//! Left out are sensors, which push nothing (pe-physics makes none), and what is asked about parked bodies.
//!
//! **Joins** that may be gone from the world after the step: the islands it split, whose bodies slept and woke together until
//! then; the pairs its swept pass put to each other across islands; the static bodies in a fast one's way; and touches of a
//! static body that ended. (Two that move, a kinematic one too, still share their island after theirs.)
//!
//! **Touches that began** are kept too, for whoever has to tell others of them: neither body need have looked in that step.

use crate::broad_phase::proxy_type;
use crate::core::NULL_INDEX;
use crate::dynamic_tree::DEFAULT_MASK_BITS;
use crate::math_functions::Aabb;
use crate::types::BodyType;
use crate::world::World;

/// What the steps did since its reader last emptied it ([module docs](self)). By body index.
#[derive(Clone, Debug, Default)]
pub struct StepLog {
    pub looks: Vec<(i32, Aabb)>,
    /// Each island split, as it was.
    pub split: Vec<Vec<i32>>,
    /// Pairs that may share nothing now ([module docs](self)).
    pub met: Vec<(i32, i32)>,
    /// Pairs whose touch began.
    pub touched: Vec<(i32, i32)>,
    /// Scratch for a tree's moved proxies.
    buf: Vec<i32>,
}

/// Switches the log on (starting over) or off.
pub fn set_step_log(world: &mut World, on: bool) {
    world.step_log = on.then(Box::default);
}

/// Notes what the pair update is about to search: the moved proxies, before it clears their marks.
pub(crate) fn note_pair_looks(world: &mut World) {
    let Some(mut log) = world.step_log.take() else { return };
    for type_ in [BodyType::Dynamic, BodyType::Kinematic] {
        let tree = &world.broad_phase.trees[type_ as usize];
        // Grown only: filling it anew would go over every proxy at every step.
        let capacity = tree.proxy_capacity().max(1) as usize;
        if log.buf.len() < capacity {
            log.buf.resize(capacity, 0);
        }
        let n = tree.gather_moved_proxies(&mut log.buf) as usize;
        for &proxy in &log.buf[..n] {
            let shape = &world.shapes[tree.user_data(proxy) as usize];
            debug_assert!(proxy_type(shape.proxy_key) == type_);
            log.looks.push((shape.body_id, tree.aabb(proxy)));
        }
    }
    world.step_log = Some(log);
}

/// Notes a box searched for `body`.
pub(crate) fn note_look(world: &mut World, body: i32, looked: Aabb) {
    if let Some(log) = &mut world.step_log {
        log.looks.push((body, looked));
    }
}

/// Notes what the swept pass searched, and the pairs it put to each other.
pub(crate) fn note_swept(world: &mut World, looks: &[(i32, Aabb)], pairs: &[(i32, i32)]) {
    if let Some(log) = &mut world.step_log {
        log.looks.extend_from_slice(looks);
        log.met.extend_from_slice(pairs);
    }
}

/// Notes that `body` was swept past the static `shapes`.
pub(crate) fn note_ways(world: &mut World, body: i32, shapes: &[i32]) {
    if let Some(log) = &mut world.step_log {
        log.met.extend(shapes.iter().map(|&s| (body, world.shapes[s as usize].body_id)));
    }
}

/// Notes that a touching contact of `a` and `b` ends, if one of them is static.
pub(crate) fn note_parted(world: &mut World, a: i32, b: i32) {
    let fixed = |x: i32| world.bodies[x as usize].type_ == BodyType::Static;
    if world.step_log.is_none() || !(fixed(a) || fixed(b)) {
        return;
    }
    if let Some(log) = &mut world.step_log {
        log.met.push((a, b));
    }
}

/// Notes that `a` and `b` touch from here on.
pub(crate) fn note_touched(world: &mut World, a: i32, b: i32) {
    if let Some(log) = &mut world.step_log {
        log.touched.push((a, b));
    }
}

/// Notes that `island` is about to be split.
pub(crate) fn note_split(world: &mut World, island: i32) {
    if let Some(log) = &mut world.step_log {
        log.split.push(world.islands[island as usize].bodies.clone());
    }
}

/// The non-static bodies with a shape whose box in the trees meets `bounds`, in any order, some perhaps twice.
pub fn bodies_reaching(world: &World, bounds: Aabb) -> Vec<i32> {
    let mut out = Vec::new();
    for type_ in [BodyType::Dynamic, BodyType::Kinematic] {
        world.broad_phase.trees[type_ as usize].query(bounds, DEFAULT_MASK_BITS, false, |_, shape| {
            out.push(world.shapes[shape as usize].body_id);
            true
        });
    }
    out
}

/// The static bodies with a shape whose box in the tree meets `bounds`, in any order, some perhaps twice.
pub fn statics_reaching(world: &World, bounds: Aabb) -> Vec<i32> {
    let mut out = Vec::new();
    world.broad_phase.trees[BodyType::Static as usize].query(bounds, DEFAULT_MASK_BITS, false, |_, shape| {
        out.push(world.shapes[shape as usize].body_id);
        true
    });
    out
}

/// The non-static bodies with a shape that carries the moved mark: what the next step's pair update searches for. In any order,
/// some perhaps twice.
pub fn bodies_moved(world: &World) -> Vec<i32> {
    let mut out = Vec::new();
    for type_ in [BodyType::Dynamic, BodyType::Kinematic] {
        let tree = &world.broad_phase.trees[type_ as usize];
        out.extend(tree.moved_proxies().into_iter().map(|p| world.shapes[tree.user_data(p) as usize].body_id));
    }
    out
}

/// The bodies outside `bodies` that a shape of one of them should have a contact with and hasn't, though the next pair
/// update won't look: their boxes meet, and neither carries the moved mark. The pair update leaves none, so these are bodies
/// put in beside each other that passed or met while they were stepped apart. In any order, some perhaps twice.
pub fn missed_pairs(world: &World, bodies: &[i32]) -> Vec<(i32, i32)> {
    let own: std::collections::BTreeSet<i32> = bodies.iter().copied().collect();
    let moved = |s: i32| {
        let key = world.shapes[s as usize].proxy_key;
        world.broad_phase.trees[proxy_type(key) as usize].is_proxy_moved(crate::broad_phase::proxy_id(key))
    };
    let mut out = Vec::new();
    for &b in bodies {
        let mut s = world.bodies[b as usize].head_shape_id;
        while s != NULL_INDEX {
            let shape = &world.shapes[s as usize];
            let tree = &world.broad_phase.trees[proxy_type(shape.proxy_key) as usize];
            let bounds = tree.aabb(crate::broad_phase::proxy_id(shape.proxy_key));
            let mut met = Vec::new();
            if !moved(s) {
                for type_ in [BodyType::Static, BodyType::Kinematic, BodyType::Dynamic] {
                    world.broad_phase.trees[type_ as usize].query(
                        bounds,
                        DEFAULT_MASK_BITS,
                        false,
                        |_, other| {
                            met.push(other as i32);
                            true
                        },
                    );
                }
            }
            for other in met {
                let c = world.shapes[other as usize].body_id;
                let dynamic = [b, c].iter().any(|&x| world.bodies[x as usize].type_ == BodyType::Dynamic);
                let key = crate::table::shape_pair_key(s, other, 0);
                if dynamic
                    && !own.contains(&c)
                    && !moved(other)
                    && !world.broad_phase.pair_set.contains_key(key)
                    && crate::broad_phase::passes_pair_gauntlet(world, s, other)
                {
                    out.push((b, c));
                }
            }
            s = shape.next_shape_id;
        }
    }
    out
}

thread_local! {
    /// The searches on this thread since a [`Watch`] began; `None` without one.
    static ASKED: std::cell::RefCell<Option<Vec<Aabb>>> = const { std::cell::RefCell::new(None) };
}

/// Debug builds: a tree is searched by the box `looked`.
#[cfg(debug_assertions)]
pub(crate) fn asked(looked: Aabb) {
    ASKED.with_borrow_mut(|a| a.iter_mut().for_each(|a| a.push(looked)));
}

/// Debug builds: a tree is searched along the way of `start`.
#[cfg(debug_assertions)]
pub(crate) fn asked_along(start: Aabb, way: crate::math_functions::Vec3, fraction: f32) {
    use crate::math_functions::{aabb_union, add, mul_sv};
    let by = mul_sv(fraction, way);
    let end = Aabb { lower_bound: add(start.lower_bound, by), upper_bound: add(start.upper_bound, by) };
    asked(aabb_union(start, end));
}

/// `f`, its searches not told to a [`Watch`]: the caller logs what of them counts.
pub(crate) fn unwatched<T>(f: impl FnOnce() -> T) -> T {
    #[cfg(debug_assertions)]
    let held = ASKED.take();
    let out = f();
    #[cfg(debug_assertions)]
    ASKED.set(held);
    out
}

/// Debug builds: every search of the trees on this thread, from its making to its end. Release builds have the type
/// too, and it sees nothing: rustdoc builds a caller with debug checks on beside a release build of this crate.
pub struct Watch(());

impl Watch {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Watch {
        ASKED.set(Some(Vec::new()));
        Watch(())
    }

    /// The searches so far that no box of `looks` holds, up to a millimetre.
    pub fn missed(&self, looks: &[Aabb]) -> Vec<Aabb> {
        use crate::math_functions::{aabb_contains, aabb_inflate};
        let held = |a: &Aabb| looks.iter().any(|l| aabb_contains(aabb_inflate(*l, 1.0e-3), *a));
        ASKED.with_borrow(|a| a.iter().flatten().filter(|a| !held(a)).copied().collect())
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        ASKED.set(None);
    }
}
