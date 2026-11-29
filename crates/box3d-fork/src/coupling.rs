//! Re-solve step 4, track P: which bodies' futures are coupled, for the replica's reach (track R). Opt-in through
//! [`enable_couplings`], not in any image or hash, and read-only for the physics: it never changes a result.
//!
//! A coupling is a pair of non-static bodies (kinematic ones included) joined by a **link**:
//! - a contact, touching or not, from its creation to its destruction (the broad-phase pair: the fat boxes overlap);
//! - a joint, from its creation to its destruction;
//! - a **pending link**, which keeps a gone contact or joint while its two bodies still share an island.
//!
//! The pending links exist because Box3D splits islands lazily. An island can keep bodies that no link joins any more,
//! and it sleeps and splits only as a whole, so those bodies' futures stay coupled until a split puts them in
//! different islands [V, spike w2: a write-back of the contact-closed group diverged]. So a link that goes while its
//! bodies share an island ends at the split that separates them, or when one of them is destroyed. A late end only
//! makes the reach bigger, never wrong.
//!
//! Pairs are counted, so a pair begins with its first link and ends with its last. Static bodies are left out: they
//! never couple two groups. Pairs are `(lower body id, higher body id)`.

use std::collections::BTreeMap;

use crate::types::BodyType;
use crate::core::NULL_INDEX;
use crate::world::World;

/// The coupling log of a world (see the module docs).
#[derive(Clone, Debug, Default)]
pub struct CouplingLog {
    /// Each coupled pair and its number of links (contacts, joints and pending links).
    links: BTreeMap<(i32, i32), u32>,
    /// The pending links, one per gone contact or joint whose bodies still shared an island.
    pending: Vec<(i32, i32)>,
    /// Pairs whose first link came, since the last [`take_couplings`], in order.
    began: Vec<(i32, i32)>,
    /// Pairs whose last link went, since the last [`take_couplings`], in order.
    ended: Vec<(i32, i32)>,
    /// Cross-island swept candidates, which share query spend in the frame they are admitted.
    sweep_reads: Vec<(i32, i32)>,
}

/// Takes the transient swept-pair dependencies since the last call. Empty when coupling logging is off.
pub fn take_sweep_reads(world: &mut World) -> Vec<(i32, i32)> {
    world.couplings.as_mut().map_or_else(Vec::new, |log| std::mem::take(&mut log.sweep_reads))
}

pub(crate) fn note_sweep_reads(world: &mut World, reads: &[(i32, i32)]) {
    if let Some(log) = &mut world.couplings {
        log.sweep_reads.extend_from_slice(reads);
    }
}

/// Starts logging couplings, from the world as it is: every contact and joint between two non-static bodies, and for
/// each island a pending link from its first body to each other one (what joined them before is unknown here, so the
/// whole island counts as coupled until it splits). Then [`active_couplings`] is the world's couplings, and
/// [`take_couplings`] starts empty. Already on: starts over.
pub fn enable_couplings(world: &mut World) {
    world.couplings = Some(Box::default());
    let bodies: Vec<i32> = (0..world.bodies.len() as i32).filter(|&b| world.bodies[b as usize].id != NULL_INDEX).collect();
    seed_couplings(world, &bodies);
    if let Some(log) = world.couplings.as_mut() {
        log.began.clear();
    }
}

/// Stops logging couplings and forgets them.
pub fn disable_couplings(world: &mut World) {
    world.couplings = None;
}

/// Coupled body pairs, as body indices `(a, b)` with `a < b`.
pub type Pairs = Vec<(i32, i32)>;

/// The pairs that began and the pairs that ended since the last call (or since [`enable_couplings`]), each in the
/// order it happened. A pair can be in both when it began and ended in between, or the other way round: it was coupled
/// for part of the time. Empty when off.
pub fn take_couplings(world: &mut World) -> (Pairs, Pairs) {
    match world.couplings.as_mut() {
        Some(log) => (std::mem::take(&mut log.began), std::mem::take(&mut log.ended)),
        None => (Vec::new(), Vec::new()),
    }
}

/// The pairs coupled right now, in pair order. Empty when off.
pub fn active_couplings(world: &World) -> Vec<(i32, i32)> {
    world.couplings.as_ref().map_or_else(Vec::new, |log| log.links.keys().copied().collect())
}

/// Registers the links of `bodies` as if just made: their contacts and joints (each once), and for each island one of
/// them is in, a pending link from its first body to each other one. For [`enable_couplings`] and for a group inserted
/// whole ([`crate::group::insert_group`]), whose links are made without Box3D's create calls.
pub(crate) fn seed_couplings(world: &mut World, bodies: &[i32]) {
    if world.couplings.is_none() {
        return;
    }
    let mut contacts = std::collections::BTreeSet::new();
    let mut joints = std::collections::BTreeSet::new();
    let mut islands = std::collections::BTreeSet::new();
    for &b in bodies {
        let body = &world.bodies[b as usize];
        let mut key = body.head_contact_key;
        while key != NULL_INDEX {
            contacts.insert(key >> 1);
            key = world.contacts[(key >> 1) as usize].edges[(key & 1) as usize].next_key;
        }
        let mut key = body.head_joint_key;
        while key != NULL_INDEX {
            joints.insert(key >> 1);
            key = world.joints[(key >> 1) as usize].edges[(key & 1) as usize].next_key;
        }
        if body.island_id != NULL_INDEX {
            islands.insert(body.island_id);
        }
    }
    for c in contacts {
        let e = &world.contacts[c as usize].edges;
        let (a, b) = (e[0].body_id, e[1].body_id);
        coupling_begin(world, a, b);
    }
    for j in joints {
        let e = &world.joints[j as usize].edges;
        let (a, b) = (e[0].body_id, e[1].body_id);
        coupling_begin(world, a, b);
    }
    for i in islands {
        let members = world.islands[i as usize].bodies.clone();
        for &m in members.iter().skip(1) {
            if let Some(pair) = pair(world, members[0], m) {
                coupling_begin(world, pair.0, pair.1);
                if let Some(log) = world.couplings.as_mut() {
                    log.pending.push(pair);
                }
            }
        }
    }
}

/// The pair of `a` and `b`, lower id first, or `None` when either is static or they are the same body.
fn pair(world: &World, a: i32, b: i32) -> Option<(i32, i32)> {
    let fixed = |x: i32| world.bodies[x as usize].type_ == BodyType::Static;
    (a != b && !fixed(a) && !fixed(b)).then(|| (a.min(b), a.max(b)))
}

/// A link between `a` and `b` came (a contact or joint was made).
pub(crate) fn coupling_begin(world: &mut World, a: i32, b: i32) {
    if world.couplings.is_none() {
        return;
    }
    let Some(p) = pair(world, a, b) else { return };
    let log = world.couplings.as_mut().unwrap();
    let n = log.links.entry(p).or_insert(0);
    *n += 1;
    if *n == 1 {
        log.began.push(p);
    }
}

/// A link between `a` and `b` went (a contact or joint was destroyed). While both bodies share an island it stays as
/// a pending link.
pub(crate) fn coupling_end(world: &mut World, a: i32, b: i32) {
    if world.couplings.is_none() {
        return;
    }
    let Some(p) = pair(world, a, b) else { return };
    let (ia, ib) = (world.bodies[a as usize].island_id, world.bodies[b as usize].island_id);
    let log = world.couplings.as_mut().unwrap();
    if ia != NULL_INDEX && ia == ib {
        log.pending.push(p);
    } else {
        unlink(log, p);
    }
}

/// After an island split (or any change of island membership): the pending links whose bodies no longer share an
/// island go.
pub(crate) fn coupling_islands_changed(world: &mut World) {
    let Some(mut log) = world.couplings.take() else { return };
    let island = |b: i32| world.bodies[b as usize].island_id;
    let mut kept = Vec::with_capacity(log.pending.len());
    for p in std::mem::take(&mut log.pending) {
        if island(p.0) != NULL_INDEX && island(p.0) == island(p.1) {
            kept.push(p);
        } else {
            unlink(&mut log, p);
        }
    }
    log.pending = kept;
    world.couplings = Some(log);
}

/// A body was destroyed (after its contacts, joints and island membership went): its pending links go.
pub(crate) fn coupling_body_destroyed(world: &mut World, body: i32) {
    let Some(log) = world.couplings.as_mut() else { return };
    let mut kept = Vec::with_capacity(log.pending.len());
    for p in std::mem::take(&mut log.pending) {
        if p.0 == body || p.1 == body {
            unlink(log, p);
        } else {
            kept.push(p);
        }
    }
    log.pending = kept;
    debug_assert!(!log.links.keys().any(|&(a, b)| a == body || b == body), "a destroyed body kept a coupling");
}

/// After a body's type changed (static or not): every pair of it ends, and its links are registered again under the
/// new type. Box3D's set-type destroys and remakes its links meanwhile, under either type, so the counts are redone.
pub(crate) fn coupling_type_changed(world: &mut World, body: i32) {
    let Some(log) = world.couplings.as_mut() else { return };
    log.pending.retain(|&(a, b)| a != body && b != body);
    let gone: Vec<(i32, i32)> = log.links.keys().copied().filter(|&(a, b)| a == body || b == body).collect();
    for p in gone {
        log.links.remove(&p);
        log.ended.push(p);
    }
    seed_couplings(world, &[body]);
}

/// One link of `p` went. A link that never began (a body's type changed meanwhile) is ignored.
fn unlink(log: &mut CouplingLog, p: (i32, i32)) {
    let Some(n) = log.links.get_mut(&p) else { return };
    *n -= 1;
    if *n == 0 {
        log.links.remove(&p);
        log.ended.push(p);
    }
}
