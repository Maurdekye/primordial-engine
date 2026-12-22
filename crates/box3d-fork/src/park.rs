//! The step mask (re-solve step 4, L4 form (ii)): park every body outside a kept set, so a step moves only the kept
//! bodies, then put the parked ones back exactly as they were.
//!
//! A parked awake island leaves the step as a sleeping island does (its bodies, contacts and joints move to a set of
//! their own), but what sleep discards is kept: each body's state (velocities) and sleep time. An awake body with no
//! island (a kinematic) stays in the awake set, held still: its state is zeroed and its sim and state are restored
//! later. Sleeping sets are parked where they are. Every parked body's shapes are hidden from queries (category bits
//! 0) and from new pairs (`is_parked` in the pair gauntlet), so a kept body passing where a parked one sits makes no
//! contact with it, wakes nothing and is seen by no query. A parked proxy's moved mark is kept and set again at unpark,
//! so the pairs it was due to make are made by the next step.
//!
//! Exact only if no kept body pairs with a parked one in the stepped span (the reach's closure), and only under the
//! canonical rules, which make unpark's new slots and colours invisible to the results. Nothing here is in an image:
//! a parked world must be unparked before it is saved, hashed or restored.
//!
//! **A sleeping set the caller names as resting is parked without hiding it** (selective re-stepping's cheap setup): its
//! bodies slept, unwritten and with no moved mark, over the whole span, so their boxes in the broad-phase trees are where
//! the unmasked step has them, and each serves as its own ghost. The checks below find them there. The pair gauntlet
//! refuses them, the swept search and the world queries pass over them ([`is_parked`]), and nothing is copied, so
//! parking such a set costs the same whatever it holds.
//!
//! So a keep set must be closed (`closed`: no contact, joint, island or sleeping set crosses it), and whatever the
//! unmasked world would pair across it in the span is reported, not made: each parked shape has a ghost (its fat box
//! and saved category bits) in a tree of its own, and every kept proxy that moved, every ghost moved by
//! [`set_parked_bounds`], every swept search and every mover read queries across, through the pair gauntlet's other
//! checks. The caller ([`take_would_links`]) takes each as a joiner (pe-physics mask.rs has the contract).

use crate::body::{BodySim, BodyState, IDENTITY_BODY_STATE};
use crate::math_functions::Aabb;
use crate::broad_phase::{passes_pair_gauntlet, proxy_id, proxy_type};
use crate::dynamic_tree::DynamicTree;
use crate::types::BodyType;
use crate::core::NULL_INDEX;
use crate::solver_set::{park_island, unpark_solver_set, AWAKE_SET, FIRST_SLEEPING_SET, STATIC_SET};
use crate::world::World;

/// What a parked world holds to put its parked bodies back.
#[derive(Debug)]
pub struct Park {
    /// Sets made by parking awake islands, which unpark wakes, each with its touching contacts' and joints' colours.
    moved_sets: Vec<(i32, (Vec<(i32, i32)>, Vec<(i32, i32)>))>,
    /// By solver set index: its bodies are parked (the moved sets and the sleeping sets left in place).
    parked_set: Vec<bool>,
    /// By body id: an awake body with no island, held in place.
    held_body: Vec<bool>,
    /// Held bodies: id, sim, state and sleep time.
    held: Vec<(i32, BodySim, BodyState, f32)>,
    /// Bodies of parked awake islands: id, state, sleep time.
    states: Vec<(i32, BodyState, f32)>,
    /// Sleeping bodies parked without hiding them, and those hidden, by id.
    resting: usize,
    hidden: Vec<i32>,
    /// Hidden proxies: key, category bits, moved mark.
    proxies: Vec<(i32, u64, bool)>,
    split_island_id: i32,
    /// Parked bodies, all told.
    count: usize,
    /// The ghost tree: one proxy per hidden parked shape, its fat box and saved category bits, user data the shape id.
    ghost: DynamicTree,
    /// By shape id: its ghost proxy (NULL_INDEX: none).
    ghost_of: Vec<i32>,
    /// Ghost proxies moved by [`set_parked_bounds`] since the last check.
    ghost_moved: Vec<i32>,
    /// The would-links found since the last [`take_would_links`].
    would: Vec<WouldLink>,
    /// Scratch for the ghost check's moved proxies, kept so a masked step allocates nothing for it.
    moved_buf: Vec<i32>,
}

/// How the unmasked world would have joined a kept body to a parked one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WouldKind {
    /// A broad-phase pair: the fat boxes overlap and the pair passes the gauntlet's every other check.
    Pair,
    /// A swept (CCD) candidate: a fast kept body's path box meets the parked shape.
    Swept,
    /// A mover's queries (a player's move) reach the parked shape.
    Mover,
}

/// A link the unmasked world would make between a kept body and a parked one, at `step` (the world's step counter
/// when found). The masked world makes none of them: a parked shape is hidden. Each is a joiner for L4.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WouldLink {
    pub step: u64,
    pub kept: i32,
    pub parked: i32,
    pub kind: WouldKind,
}

impl Park {
    /// How many bodies are parked.
    pub fn count(&self) -> usize {
        self.count
    }

    /// How many of them are resting ones left in sight of the checks (module doc).
    pub fn resting(&self) -> usize {
        self.resting
    }

    /// The other parked bodies, by id: each shape has a ghost.
    pub fn hidden(&self) -> &[i32] {
        &self.hidden
    }

    /// Whether solver set `set` is parked.
    pub fn is_parked_set(&self, set: i32) -> bool {
        set >= 0 && self.parked_set.get(set as usize).copied().unwrap_or(false)
    }
}

/// Whether `body_id` is parked.
#[inline]
pub fn is_parked(world: &World, body_id: i32) -> bool {
    let Some(park) = world.park.as_deref() else { return false };
    let body = &world.bodies[body_id as usize];
    park.parked_set.get(body.set_index as usize).copied().unwrap_or(false)
        || park.held_body.get(body_id as usize).copied().unwrap_or(false)
}

fn hide_shapes(world: &mut World, park: &mut Park, body_id: i32) {
    park.hidden.push(body_id);
    let mut s = world.bodies[body_id as usize].head_shape_id;
    while s != NULL_INDEX {
        let key = world.shapes[s as usize].proxy_key;
        if key != NULL_INDEX {
            let tree = &mut world.broad_phase.trees[proxy_type(key) as usize];
            let id = proxy_id(key);
            let bits = tree.category_bits(id);
            park.proxies.push((key, bits, tree.is_proxy_moved(id)));
            let g = park.ghost.create_proxy(tree.aabb(id), bits, s as u64);
            if park.ghost_of.len() <= s as usize {
                park.ghost_of.resize(s as usize + 1, NULL_INDEX);
            }
            park.ghost_of[s as usize] = g;
            tree.set_category_bits(id, 0);
        }
        s = world.shapes[s as usize].next_shape_id;
    }
}

fn mark_set(park: &mut Park, set: i32) {
    let i = set as usize;
    if park.parked_set.len() <= i {
        park.parked_set.resize(i + 1, false);
    }
    park.parked_set[i] = true;
}

/// Whether the keep set is closed, as a reach closed over groups is: every awake island and every sleeping set is kept
/// whole or not at all, and no contact (touching or not) or joint joins a kept body to an unkept non-static one. A
/// contact between a kept and a parked body would be stepped by the narrow phase and, on touching, wake the parked set
/// mid-step (@vdw-physics's probe), so only a new pair can ever join the two, and the ghost check reports it.
fn closed(world: &World, kept: &impl Fn(i32) -> bool, keep: &[i32]) -> bool {
    let whole = |bodies: &mut dyn Iterator<Item = i32>| {
        let (mut n, mut k) = (0usize, 0usize);
        for b in bodies {
            n += 1;
            k += usize::from(kept(b));
        }
        k == 0 || k == n
    };
    for sim in &world.solver_sets[AWAKE_SET as usize].island_sims {
        if !whole(&mut world.islands[sim.island_id as usize].bodies.iter().copied()) {
            return false;
        }
    }
    // Only a set holding a kept body can be split.
    let mut last = NULL_INDEX;
    for &b in keep {
        let set = world.bodies[b as usize].set_index;
        if set >= FIRST_SLEEPING_SET && set != last {
            if !whole(&mut world.solver_sets[set as usize].body_sims.iter().map(|b| b.body_id)) {
                return false;
            }
            last = set;
        }
    }
    let loose = |o: i32| world.bodies[o as usize].set_index != STATIC_SET && !kept(o);
    for &b in keep {
        let mut key = world.bodies[b as usize].head_contact_key;
        while key != NULL_INDEX {
            let c = &world.contacts[(key >> 1) as usize];
            if loose(c.edges[(1 - (key & 1)) as usize].body_id) {
                return false;
            }
            key = c.edges[(key & 1) as usize].next_key;
        }
        let mut key = world.bodies[b as usize].head_joint_key;
        while key != NULL_INDEX {
            let j = &world.joints[(key >> 1) as usize];
            if loose(j.edges[(1 - (key & 1)) as usize].body_id) {
                return false;
            }
            key = j.edges[(key & 1) as usize].next_key;
        }
    }
    true
}

/// Park every non-static body whose id `keep` doesn't hold. `keep` must be closed (see `closed`): whole islands and
/// sleeping sets, and no contact or joint to an unkept body (a reach closed over groups). Returns how many bodies were
/// parked. Refused (None) while the world is stepping or already parked, without the canonical rules (unpark's new
/// slots and colours would then steer the next steps), or if `keep` isn't closed; nothing changes then.
///
/// `rest` names, by solver set index, the sleeping sets that rest over the whole span (module doc): one with no kept body
/// is parked where it lies, in sight of the checks. The caller vouches for it; a set holding a moved mark, whose pairs
/// the next step would make, is hidden all the same. An empty `rest` hides every parked body.
pub fn park_except(world: &mut World, keep: &[bool], rest: &[bool]) -> Option<usize> {
    if world.locked || world.park.is_some() || !world.canonical_contact_order {
        return None;
    }
    let kept = |b: i32| keep.get(b as usize).copied().unwrap_or(false);
    let keep: Vec<i32> =
        (0..world.bodies.len() as i32).filter(|&b| kept(b) && world.bodies[b as usize].id != NULL_INDEX).collect();
    if !closed(world, &kept, &keep) {
        return None;
    }
    let mut kept_set = vec![false; world.solver_sets.len()];
    for &b in &keep {
        kept_set[world.bodies[b as usize].set_index as usize] = true;
    }
    let mut rest = rest.to_vec();
    rest.resize(world.solver_sets.len(), false);
    for type_ in [BodyType::Dynamic, BodyType::Kinematic] {
        let tree = &world.broad_phase.trees[type_ as usize];
        if tree.has_tree_moved() {
            let mut moved = vec![0; tree.proxy_capacity().max(1) as usize];
            let n = tree.gather_moved_proxies(&mut moved) as usize;
            for &proxy in &moved[..n] {
                let body = world.shapes[tree.user_data(proxy) as usize].body_id;
                rest[world.bodies[body as usize].set_index as usize] = false;
            }
        }
    }
    let mut park = Park {
        moved_sets: Vec::new(),
        parked_set: Vec::new(),
        held_body: vec![false; world.bodies.len()],
        held: Vec::new(),
        states: Vec::new(),
        resting: 0,
        hidden: Vec::new(),
        proxies: Vec::new(),
        split_island_id: world.split_island_id,
        count: 0,
        ghost: DynamicTree::new(16),
        ghost_of: Vec::new(),
        ghost_moved: Vec::new(),
        would: Vec::new(),
        moved_buf: Vec::new(),
    };

    // Awake islands outside `keep`.
    let islands: Vec<i32> = world.solver_sets[AWAKE_SET as usize].island_sims.iter().map(|s| s.island_id).collect();
    for island_id in islands {
        let bodies = world.islands[island_id as usize].bodies.clone();
        if bodies.iter().any(|&b| kept(b)) {
            continue;
        }
        for &b in &bodies {
            let body = &world.bodies[b as usize];
            let state = world.solver_sets[AWAKE_SET as usize].body_states[body.local_index as usize];
            park.states.push((b, state, body.sleep_time));
            hide_shapes(world, &mut park, b);
        }
        park.count += bodies.len();
        let island = &world.islands[island_id as usize];
        let contacts = island.contacts.iter().map(|c| (c.contact_id, world.contacts[c.contact_id as usize].color_index));
        let joints = island.joints.iter().map(|j| (j.joint_id, world.joints[j.joint_id as usize].color_index));
        let colors = (contacts.collect(), joints.collect());
        let set = park_island(world, island_id);
        mark_set(&mut park, set);
        park.moved_sets.push((set, colors));
    }

    // Awake bodies with no island (kinematic) outside `keep`: held still.
    let loose: Vec<i32> = world.solver_sets[AWAKE_SET as usize]
        .body_sims
        .iter()
        .map(|s| s.body_id)
        .filter(|&b| world.bodies[b as usize].island_id == NULL_INDEX && !kept(b))
        .collect();
    for b in loose {
        let local = world.bodies[b as usize].local_index as usize;
        let awake = &mut world.solver_sets[AWAKE_SET as usize];
        let (sim, state) = (awake.body_sims[local], awake.body_states[local]);
        let mut still = IDENTITY_BODY_STATE;
        still.flags = state.flags;
        awake.body_states[local] = still;
        park.held.push((b, sim, state, world.bodies[b as usize].sleep_time));
        park.held_body[b as usize] = true;
        hide_shapes(world, &mut park, b);
        park.count += 1;
    }

    // Sleeping sets with no kept body, where they are.
    for set in FIRST_SLEEPING_SET as usize..world.solver_sets.len() {
        let s = &world.solver_sets[set];
        if s.set_index == NULL_INDEX || park.parked_set.get(set).copied().unwrap_or(false) {
            continue;
        }
        // A set made by the parking above is marked parked already; one holding a kept body is kept whole (`closed`).
        if kept_set.get(set).copied().unwrap_or(false) {
            continue;
        }
        park.count += s.body_sims.len();
        if rest.get(set).copied().unwrap_or(false) {
            park.resting += s.body_sims.len();
        } else {
            let bodies: Vec<i32> = s.body_sims.iter().map(|b| b.body_id).collect();
            for &b in &bodies {
                hide_shapes(world, &mut park, b);
            }
        }
        mark_set(&mut park, set as i32);
    }

    let n = park.count;
    world.park = Some(Box::new(park));
    Some(n)
}

/// Put every parked body back as it was when parked. False if nothing was parked or the world is stepping.
pub fn unpark(world: &mut World) -> bool {
    if world.locked {
        return false;
    }
    let Some(park) = world.park.take() else { return false };
    // Each parked set is still live with the bodies it parked: nothing woke or freed it while parked.
    #[cfg(debug_assertions)]
    for (set, flag) in park.parked_set.iter().enumerate() {
        if *flag {
            let s = &world.solver_sets[set];
            debug_assert!(s.set_index != NULL_INDEX, "parked set {set} was freed while parked");
            debug_assert!(
                s.body_sims.iter().all(|b| world.bodies[b.body_id as usize].set_index == set as i32),
                "parked set {set} lost a body while parked"
            );
        }
    }
    for (set, colors) in &park.moved_sets {
        unpark_solver_set(world, *set, colors);
    }
    for &(b, state, sleep_time) in &park.states {
        let body = &mut world.bodies[b as usize];
        body.sleep_time = sleep_time;
        let local = body.local_index as usize;
        world.solver_sets[AWAKE_SET as usize].body_states[local] = state;
    }
    for &(b, sim, state, sleep_time) in &park.held {
        world.bodies[b as usize].sleep_time = sleep_time;
        let local = world.bodies[b as usize].local_index as usize;
        let awake = &mut world.solver_sets[AWAKE_SET as usize];
        awake.body_sims[local] = sim;
        awake.body_states[local] = state;
    }
    for &(key, bits, moved) in &park.proxies {
        let tree = &mut world.broad_phase.trees[proxy_type(key) as usize];
        tree.set_category_bits(proxy_id(key), bits);
        if moved {
            tree.mark_proxy_moved_serial(proxy_id(key));
        }
    }
    world.split_island_id = park.split_island_id;
    true
}

/// Put back only the parked bodies of `ids`, as [`unpark`] would, and leave the rest parked: L4's joiner (re-solve
/// step 4), whose live bodies must be unparked before its group is restored at an earlier step. Each parked awake
/// island (a moved set) and each parked sleeping set holding one of `ids` must be held whole by `ids`, or nothing changes
/// and the call is refused (None). A held body (a parked kinematic) goes back alone. An id that isn't parked is
/// skipped. Nor may a body put back have a contact (touching or not) or joint to a body that stays parked. Returns how
/// many bodies were put back. Refused (None), with nothing changed, while stepping, with nothing parked, or if `ids`
/// isn't closed so.
///
/// The bodies put back leave the park's records, so a later [`unpark`] doesn't touch them (they may be removed and
/// their slots and proxies reused in between).
pub fn unpark_bodies(world: &mut World, ids: &[i32]) -> Option<usize> {
    if world.locked || world.park.is_none() {
        return None;
    }
    let mut asked = vec![false; world.bodies.len()];
    for &b in ids {
        if let Some(a) = asked.get_mut(b as usize) {
            *a = true;
        }
    }
    let park = world.park.as_deref().expect("checked above");
    // The parked sets touched, each held whole; the held bodies asked for.
    let mut sets: Vec<i32> = Vec::new();
    let mut held: Vec<i32> = Vec::new();
    for &b in ids {
        if b < 0 || b as usize >= world.bodies.len() {
            continue;
        }
        if park.held_body.get(b as usize).copied().unwrap_or(false) {
            held.push(b);
            continue;
        }
        let set = world.bodies[b as usize].set_index;
        if set >= FIRST_SLEEPING_SET && park.parked_set.get(set as usize).copied().unwrap_or(false) && !sets.contains(&set)
        {
            if world.solver_sets[set as usize].body_sims.iter().any(|s| !asked[s.body_id as usize]) {
                return None;
            }
            sets.push(set);
        }
    }
    sets.sort_unstable();
    held.sort_unstable();
    held.dedup();
    // Closed against what stays parked: no contact (touching or not) or joint joins a body put back to one that stays
    // parked, or the put-back body would step with a live pair into a parked set (L4 puts back the joiner's whole
    // group, `group_of`, not only its island).
    let mut back = vec![false; world.bodies.len()];
    for &b in &held {
        back[b as usize] = true;
    }
    for &set in &sets {
        for sim in &world.solver_sets[set as usize].body_sims {
            back[sim.body_id as usize] = true;
        }
    }
    let stays = |o: i32| !back[o as usize] && is_parked(world, o);
    for b in (0..world.bodies.len() as i32).filter(|&b| back[b as usize]) {
        let mut key = world.bodies[b as usize].head_contact_key;
        while key != NULL_INDEX {
            let c = &world.contacts[(key >> 1) as usize];
            if stays(c.edges[(1 - (key & 1)) as usize].body_id) {
                return None;
            }
            key = c.edges[(key & 1) as usize].next_key;
        }
        let mut key = world.bodies[b as usize].head_joint_key;
        while key != NULL_INDEX {
            let j = &world.joints[(key >> 1) as usize];
            if stays(j.edges[(1 - (key & 1)) as usize].body_id) {
                return None;
            }
            key = j.edges[(key & 1) as usize].next_key;
        }
    }

    let mut park = world.park.take().expect("checked above");
    let mut bodies: Vec<i32> = held.clone();
    let mut n = held.len();
    let hidden = park.hidden.len();
    for &set in &sets {
        let members: Vec<i32> = world.solver_sets[set as usize].body_sims.iter().map(|s| s.body_id).collect();
        n += members.len();
        bodies.extend(members);
        park.parked_set[set as usize] = false;
        if let Some(i) = park.moved_sets.iter().position(|(s, _)| *s == set) {
            let (_, colors) = park.moved_sets.remove(i);
            unpark_solver_set(world, set, &colors);
        }
    }
    bodies.sort_unstable();
    let mine = |b: i32| bodies.binary_search(&b).is_ok();
    park.hidden.retain(|&b| !mine(b));
    park.resting -= n - (hidden - park.hidden.len());
    park.states.retain(|&(b, state, sleep_time)| {
        if !mine(b) {
            return true;
        }
        let body = &mut world.bodies[b as usize];
        body.sleep_time = sleep_time;
        let local = body.local_index as usize;
        world.solver_sets[AWAKE_SET as usize].body_states[local] = state;
        false
    });
    park.held.retain(|&(b, sim, state, sleep_time)| {
        if !mine(b) {
            return true;
        }
        world.bodies[b as usize].sleep_time = sleep_time;
        let local = world.bodies[b as usize].local_index as usize;
        let awake = &mut world.solver_sets[AWAKE_SET as usize];
        awake.body_sims[local] = sim;
        awake.body_states[local] = state;
        false
    });
    for &b in &held {
        park.held_body[b as usize] = false;
    }
    // Their shapes' proxies, in the order they were hidden.
    let mut keys: Vec<i32> = Vec::new();
    for &b in &bodies {
        let mut s = world.bodies[b as usize].head_shape_id;
        while s != NULL_INDEX {
            let key = world.shapes[s as usize].proxy_key;
            if key != NULL_INDEX {
                keys.push(key);
            }
            s = world.shapes[s as usize].next_shape_id;
        }
    }
    keys.sort_unstable();
    park.proxies.retain(|&(key, bits, moved)| {
        if keys.binary_search(&key).is_err() {
            return true;
        }
        let tree = &mut world.broad_phase.trees[proxy_type(key) as usize];
        tree.set_category_bits(proxy_id(key), bits);
        if moved {
            tree.mark_proxy_moved_serial(proxy_id(key));
        }
        false
    });
    // Their ghosts go: the ghost check covers only what stays parked.
    for &b in &bodies {
        let mut s = world.bodies[b as usize].head_shape_id;
        while s != NULL_INDEX {
            if let Some(g) = park.ghost_of.get_mut(s as usize) {
                if *g != NULL_INDEX {
                    park.ghost.destroy_proxy(*g);
                    let gone = *g;
                    park.ghost_moved.retain(|&m| m != gone);
                    *g = NULL_INDEX;
                }
            }
            s = world.shapes[s as usize].next_shape_id;
        }
    }
    park.count -= n;
    world.park = Some(park);
    Some(n)
}

/// The would-links found since the last call, sorted (step, kept, parked, kind) and without repeats; empty when
/// nothing is parked. L4 reads them after each masked step: each parked body named is a joiner at that step.
pub fn take_would_links(world: &mut World) -> Vec<WouldLink> {
    let Some(park) = world.park.as_deref_mut() else { return Vec::new() };
    let mut links = std::mem::take(&mut park.would);
    links.sort_unstable();
    links.dedup();
    links
}

/// Moves parked shape `shape_id`'s ghost to `aabb`: where the replaced history had its fat box at this step (L4 feeds
/// the ghosts from that history; the default is the fat box at park time, exact for a body that rested over the
/// window). The next check tests it against the kept bodies' boxes. False if the shape has no ghost.
pub fn set_parked_bounds(world: &mut World, shape_id: i32, aabb: Aabb) -> bool {
    let Some(park) = world.park.as_deref_mut() else { return false };
    let Some(&g) = park.ghost_of.get(shape_id as usize) else { return false };
    if g == NULL_INDEX {
        return false;
    }
    park.ghost.move_proxy(g, aabb);
    park.ghost_moved.push(g);
    true
}

/// The resting parked shapes (module doc) whose own box in the trees meets `aabb`, passed to `found`.
fn resting_shapes(world: &World, park: &Park, aabb: Aabb, mask_bits: u64, mut found: impl FnMut(i32)) {
    if park.resting == 0 {
        return;
    }
    for type_ in [BodyType::Dynamic, BodyType::Kinematic] {
        // Hidden proxies have category bits 0, so the query skips them: their ghosts answer.
        world.broad_phase.trees[type_ as usize].query(aabb, mask_bits, false, |_, user_data| {
            let shape = user_data as i32;
            if is_parked(world, world.shapes[shape as usize].body_id) {
                found(shape);
            }
            true
        });
    }
}

/// The parked bodies whose ghosts `aabb` meets, for a kept body's query outside the step (a mover's): each shape that
/// `mask_bits` accepts, reported as a would-link of `kind` from `kept`.
pub fn note_ghost_reads(world: &mut World, kept: i32, aabb: Aabb, mask_bits: u64, kind: WouldKind) {
    let Some(park) = world.park.as_deref() else { return };
    let mut hits: Vec<i32> = Vec::new();
    park.ghost.query(aabb, mask_bits, false, |_, user_data| {
        hits.push(world.shapes[user_data as usize].body_id);
        true
    });
    resting_shapes(world, park, aabb, mask_bits, |shape| hits.push(world.shapes[shape as usize].body_id));
    let step = world.step_index;
    let park = world.park.as_deref_mut().expect("checked above");
    park.would.extend(hits.into_iter().filter(|&p| p != kept).map(|parked| WouldLink { step, kept, parked, kind }));
}

/// The ghost check, at the start of each step's pair update (before the moved marks are cleared): every kept proxy
/// that moved queries the ghost tree, and every ghost [`set_parked_bounds`] moved queries the kept proxies; each pair
/// whose boxes overlap and that passes the gauntlet's every other check is a would-link ([`WouldKind::Pair`]). The
/// gauntlet's `should_bodies_collide` refuses two non-dynamic bodies, so two kinematics (hands) report nothing, as the
/// unmasked pair update never pairs them.
/// Pair creation in the unmasked world tests the same boxes after the same marks, so a would-link is reported no
/// later than the pair would have begun.
pub(crate) fn check_ghosts(world: &mut World) {
    let Some(mut moved) = world.park.as_deref_mut().map(|p| std::mem::take(&mut p.moved_buf)) else { return };
    let park = world.park.as_deref().expect("checked above");
    let step = world.step_index;
    let mut found: Vec<WouldLink> = Vec::new();
    let body_of = |s: i32| world.shapes[s as usize].body_id;

    for type_ in [BodyType::Dynamic, BodyType::Kinematic] {
        let tree = &world.broad_phase.trees[type_ as usize];
        moved.clear();
        moved.resize(tree.proxy_capacity().max(1) as usize, 0);
        let n = tree.gather_moved_proxies(&mut moved) as usize;
        for &proxy in &moved[..n] {
            let shape = tree.user_data(proxy) as i32;
            let kept = body_of(shape);
            if is_parked(world, kept) {
                continue;
            }
            park.ghost.query(tree.aabb(proxy), u64::MAX, false, |_, user_data| {
                let other = user_data as i32;
                if passes_pair_gauntlet(world, shape, other) {
                    found.push(WouldLink { step, kept, parked: body_of(other), kind: WouldKind::Pair });
                }
                true
            });
            resting_shapes(world, park, tree.aabb(proxy), u64::MAX, |other| {
                if passes_pair_gauntlet(world, shape, other) {
                    found.push(WouldLink { step, kept, parked: body_of(other), kind: WouldKind::Pair });
                }
            });
        }
    }
    let mut ghosts = park.ghost_moved.clone();
    ghosts.sort_unstable();
    ghosts.dedup();
    for g in ghosts {
        let other = park.ghost.user_data(g) as i32;
        let aabb = park.ghost.aabb(g);
        for type_ in [BodyType::Dynamic, BodyType::Kinematic] {
            // Hidden parked proxies have category bits 0, so the query skips them.
            world.broad_phase.trees[type_ as usize].query(aabb, u64::MAX, false, |_, user_data| {
                let shape = user_data as i32;
                let kept = body_of(shape);
                if !is_parked(world, kept) && passes_pair_gauntlet(world, shape, other) {
                    found.push(WouldLink { step, kept, parked: body_of(other), kind: WouldKind::Pair });
                }
                true
            });
        }
    }
    let park = world.park.as_deref_mut().expect("checked above");
    park.ghost_moved.clear();
    park.would.extend(found);
    park.moved_buf = moved;
}

/// Swept (CCD) candidates a kept mover's path box `path` would find among the parked shapes: queued by the swept pass
/// and reported here as would-links ([`WouldKind::Swept`]).
pub(crate) fn note_swept_ghosts(world: &mut World, reads: &[(i32, i32)]) {
    let step = world.step_index;
    if let Some(park) = world.park.as_deref_mut() {
        park.would.extend(reads.iter().map(|&(kept, parked)| WouldLink { step, kept, parked, kind: WouldKind::Swept }));
    }
}

/// The parked shapes a swept mover's `query` box meets, ghosts and resting ones (`mask_bits` as the swept query's), for
/// the swept pass to filter as it filters its candidates.
pub(crate) fn ghost_shapes(world: &World, query: Aabb, mask_bits: u64) -> Vec<i32> {
    let Some(park) = world.park.as_deref() else { return Vec::new() };
    let mut out = Vec::new();
    park.ghost.query(query, mask_bits, false, |_, user_data| {
        out.push(user_data as i32);
        true
    });
    resting_shapes(world, park, query, mask_bits, |shape| out.push(shape));
    out.sort_unstable();
    out
}
