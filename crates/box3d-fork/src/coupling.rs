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
//! bodies share an island ends at the split that separates them, or when one of them leaves the island (destroyed,
//! disabled or turned static). A body that leaves may have been all that joined its neighbours, which still share the
//! island: they get pending links of their own (`join_neighbours`). A late end only makes the reach bigger, never
//! wrong.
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
    /// Which state `links` and `pending` are in: a process-wide number taken at each change, so two logs with the
    /// same generation hold the same links (one put back from the other's [`CouplingLinks`], or the same log
    /// unchanged). Lets a keyframe share the last one's saved links when nothing changed between them.
    generation: u64,
}

/// The process-wide source of [`CouplingLog`] generations.
static GENERATIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn changed(log: &mut CouplingLog) {
    changed_generation(&mut log.generation);
}

fn changed_generation(generation: &mut u64) {
    *generation = GENERATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// A coupling log's lasting state (re-solve step 4, L4's (a)): its links with their counts and its pending links, in
/// the log's own order, without what began or ended since the last [`take_couplings`]. Saved with a keyframe and put
/// back after a restore of it, so the log is never seeded again from the whole world (a seed can't know which gone
/// links joined an island, so it links each island as a star; this keeps the real ones).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CouplingLinks {
    pub links: Vec<((i32, i32), u32)>,
    pub pending: Vec<(i32, i32)>,
    pub generation: u64,
}

/// The log's lasting state now; `None` when off.
pub fn coupling_links(world: &World) -> Option<CouplingLinks> {
    let log = world.couplings.as_ref()?;
    Some(CouplingLinks {
        links: log.links.iter().map(|(&p, &n)| (p, n)).collect(),
        pending: log.pending.clone(),
        generation: log.generation,
    })
}

/// The log's generation now; `None` when off.
pub fn coupling_generation(world: &World) -> Option<u64> {
    world.couplings.as_ref().map(|log| log.generation)
}

/// Takes the log out of the world (`None` when off), for a restore that must not touch it or a scratch step that
/// must not write it; [`put_coupling_log`] puts it back as it was.
pub fn take_coupling_log(world: &mut World) -> Option<Box<CouplingLog>> {
    world.couplings.take()
}

/// Puts back a log [`take_coupling_log`] took, or `None` to leave the log off.
pub fn put_coupling_log(world: &mut World, log: Option<Box<CouplingLog>>) {
    world.couplings = log;
}

/// Switches the log on with exactly these links and pending links (as [`coupling_links`] gave them, on this world's
/// bodies; `links` in pair order) and that generation: nothing began or ended. The caller restored the state they were
/// saved with.
pub fn set_coupling_links(world: &mut World, links: &[((i32, i32), u32)], pending: &[(i32, i32)], generation: u64) {
    world.couplings = Some(Box::new(CouplingLog {
        links: links.iter().copied().collect(),
        pending: pending.to_vec(),
        generation,
        ..CouplingLog::default()
    }));
}

/// Checks the log against the world (L4's (a), in debug after each put-back; agreed with @engine-architect): (i) each
/// pair's count is its contacts (touching or not) and joints between two non-static bodies plus its pending links;
/// (ii) the log's pairs join the non-static bodies into the same components as those contacts and joints together
/// with each island's members; (iii) each pending link's bodies share an island. A freshly seeded log passes too, with
/// other pending links: what both agree on is (i)'s contacts and joints and (ii)'s components, which the reach reads.
pub fn check_coupling_log(world: &World) -> Result<(), String> {
    let Some(log) = world.couplings.as_ref() else { return Ok(()) };
    let n = world.bodies.len();
    let movable = |b: usize| world.bodies[b].id != NULL_INDEX && world.bodies[b].type_ != BodyType::Static;
    let mut contacts = std::collections::BTreeSet::new();
    let mut joints = std::collections::BTreeSet::new();
    for b in (0..n).filter(|&b| world.bodies[b].id != NULL_INDEX) {
        let body = &world.bodies[b];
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
    }
    fn root(p: &mut [usize], mut x: usize) -> usize {
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    fn join(p: &mut [usize], a: usize, b: usize) {
        let (ra, rb) = (root(p, a), root(p, b));
        if ra != rb {
            p[ra.max(rb)] = ra.min(rb);
        }
    }
    let mut expect: BTreeMap<(i32, i32), u32> = BTreeMap::new();
    let mut world_parts: Vec<usize> = (0..n).collect();
    let contact_ends = contacts.iter().map(|&c| &world.contacts[c as usize].edges).map(|e| (e[0].body_id, e[1].body_id));
    let joint_ends = joints.iter().map(|&j| &world.joints[j as usize].edges).map(|e| (e[0].body_id, e[1].body_id));
    for (a, b) in contact_ends.chain(joint_ends) {
        if let Some(p) = pair(world, a, b) {
            *expect.entry(p).or_insert(0) += 1;
            join(&mut world_parts, p.0 as usize, p.1 as usize);
        }
    }
    let island = |b: i32| world.bodies[b as usize].island_id;
    for &p in &log.pending {
        if island(p.0) == NULL_INDEX || island(p.0) != island(p.1) {
            return Err(format!("(iii) pending link {p:?} spans islands {} and {}", island(p.0), island(p.1)));
        }
        *expect.entry(p).or_insert(0) += 1;
    }
    if log.links != expect {
        let first = (log.links.iter().find(|(p, c)| expect.get(*p) != Some(*c)))
            .map(|(p, c)| format!("{p:?}: log {c}, world {:?}", expect.get(p)))
            .or_else(|| {
                (expect.iter().find(|(p, _)| !log.links.contains_key(*p))).map(|(p, c)| format!("{p:?}: log none, world {c}"))
            });
        return Err(format!("(i) the log's counts aren't its contacts, joints and pending links: {}", first.unwrap_or_default()));
    }
    for isl in &world.islands {
        let members: Vec<i32> = isl.bodies.iter().copied().filter(|&m| movable(m as usize)).collect();
        for w in members.windows(2) {
            join(&mut world_parts, w[0] as usize, w[1] as usize);
        }
    }
    let mut log_parts: Vec<usize> = (0..n).collect();
    for &(a, b) in log.links.keys() {
        join(&mut log_parts, a as usize, b as usize);
    }
    for b in (0..n).filter(|&b| movable(b)) {
        if root(&mut world_parts, b) != root(&mut log_parts, b) {
            return Err(format!(
                "(ii) body {b}'s component: least member {} in the world, {} in the log",
                root(&mut world_parts, b),
                root(&mut log_parts, b)
            ));
        }
    }
    Ok(())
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

/// The proxy-move log (re-solve step 4, L4's ghost boxes): each time a dynamic or kinematic proxy's fat box moves in
/// the broad phase, its shape and new fat box. Opt-in through [`enable_moves`], not in any image or hash, and read-only
/// for the physics: it never changes a result. A replay that parks a body keeps a ghost of its proxy at the replaced
/// history's boxes, and this log is where those boxes come from, frame by frame.
#[derive(Clone, Debug, Default)]
pub struct MoveLog {
    /// Moves since the last [`take_moves`], in the order the broad phase found them: (shape index, fat box).
    moves: Vec<(i32, crate::math_functions::Aabb)>,
    /// Scratch for the tree's moved proxies.
    buf: Vec<i32>,
}

/// Starts logging proxy moves. Already on: starts over.
pub fn enable_moves(world: &mut World) {
    world.moves = Some(Box::default());
}

/// Stops logging proxy moves and forgets them.
pub fn disable_moves(world: &mut World) {
    world.moves = None;
}

/// The proxy moves since the last call (or since [`enable_moves`]): (shape index, its new fat box), in the order the
/// broad phase found them, a shape once per pair update. Empty when off.
pub fn take_moves(world: &mut World) -> Vec<(i32, crate::math_functions::Aabb)> {
    world.moves.as_mut().map_or_else(Vec::new, |log| std::mem::take(&mut log.moves))
}

/// Notes the dynamic and kinematic trees' moved proxies, at the start of the pair update (before it clears their
/// marks). Nothing when off.
pub(crate) fn note_moves(world: &mut World) {
    let Some(mut log) = world.moves.take() else { return };
    for type_ in [BodyType::Dynamic, BodyType::Kinematic] {
        let tree = &world.broad_phase.trees[type_ as usize];
        // Grown only: filling it anew would go over every proxy at every step.
        let capacity = tree.proxy_capacity().max(1) as usize;
        if log.buf.len() < capacity {
            log.buf.resize(capacity, 0);
        }
        let n = tree.gather_moved_proxies(&mut log.buf) as usize;
        for i in 0..n {
            let proxy = log.buf[i];
            log.moves.push((tree.user_data(proxy) as i32, tree.aabb(proxy)));
        }
    }
    world.moves = Some(log);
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
    changed(log);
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
        changed(log);
    } else {
        unlink(log, p);
    }
}

/// After an island split: the pending links whose bodies no longer share an island go.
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

/// A body was destroyed or disabled (after its contacts, joints and island membership went): its pending links go,
/// and what they joined stays joined ([`join_neighbours`]).
pub(crate) fn coupling_body_left(world: &mut World, body: i32) {
    let Some(log) = world.couplings.as_mut() else { return };
    let mut kept = Vec::with_capacity(log.pending.len());
    let mut neighbours = Vec::new();
    for p in std::mem::take(&mut log.pending) {
        if p.0 == body || p.1 == body {
            unlink(log, p);
            neighbours.push(if p.0 == body { p.1 } else { p.0 });
        } else {
            kept.push(p);
        }
    }
    log.pending = kept;
    debug_assert!(!log.links.keys().any(|&(a, b)| a == body || b == body), "a body that left kept a coupling");
    join_neighbours(world, neighbours);
}

/// The bodies a body that left was linked to: those that still share an island get pending links in a chain, since the
/// links that joined them may all have gone through it. Without these the log took them for uncoupled, and a reach
/// over one missed the other until a split. (A chain, not a star: a body gains at most two links from each that
/// leaves, so clearing a whole pile body by body doesn't gather the pile's links on one of them.)
fn join_neighbours(world: &mut World, mut neighbours: Vec<i32>) {
    neighbours.sort_unstable();
    neighbours.dedup();
    let mut last: BTreeMap<i32, i32> = BTreeMap::new();
    for b in neighbours {
        let island = world.bodies[b as usize].island_id;
        if island == NULL_INDEX {
            continue;
        }
        let Some(a) = last.insert(island, b) else { continue };
        if let Some(p) = pair(world, a, b) {
            coupling_begin(world, a, b);
            if let Some(log) = world.couplings.as_mut() {
                log.pending.push(p);
            }
        }
    }
}

/// After a body's type changed (static or not): every pair of it ends, and its links are registered again under the
/// new type. Box3D's set-type destroys and remakes its links meanwhile, under either type, so the counts are redone.
/// What its old links joined stays joined ([`join_neighbours`]).
pub(crate) fn coupling_type_changed(world: &mut World, body: i32) {
    let Some(log) = world.couplings.as_mut() else { return };
    changed(log);
    log.pending.retain(|&(a, b)| a != body && b != body);
    let gone: Vec<(i32, i32)> = log.links.keys().copied().filter(|&(a, b)| a == body || b == body).collect();
    let mut neighbours = Vec::with_capacity(gone.len());
    for p in gone {
        log.links.remove(&p);
        log.ended.push(p);
        neighbours.push(if p.0 == body { p.1 } else { p.0 });
    }
    join_neighbours(world, neighbours);
    seed_couplings(world, &[body]);
}

/// One link of `p` went. A link that never began (a body's type changed meanwhile) is ignored.
fn unlink(log: &mut CouplingLog, p: (i32, i32)) {
    let Some(n) = log.links.get_mut(&p) else { return };
    *n -= 1;
    changed_generation(&mut log.generation);
    if *n == 0 {
        log.links.remove(&p);
        log.ended.push(p);
    }
}
