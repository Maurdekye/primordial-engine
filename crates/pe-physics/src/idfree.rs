//! An id-free digest of the world's solver state, for comparing two worlds that hold the same bodies under different
//! Box3D ids and slots: a world after a group's write-back against a full replay's (re-solve step 4, L4's graft check).
//!
//! Moved from the step-4 groundwork's test (tests/resolve_groups.rs, `digest_parts`), keyed by object ids instead of
//! the test's numbering. **Diagnostic only**: it reads floats through `Debug` (exact round-trip bits) and isn't a
//! canonical encoding. L1's id-free per-group hash (track Q) replaces it for roots; until then it serves checks.

use crate::world::PhysicsWorld;
use box3d_rust::solver_set::AWAKE_SET;
use box3d_rust::types::BodyType;

impl PhysicsWorld {
    /// The id-free digest's parts, sorted by key, for showing where two worlds differ: every piece of state keyed by
    /// object ids and a shape's place on its body, never by Box3D's pool ids or array slots.
    ///
    /// - Per non-static body: awake or not, sleep time and threshold, its sim (pose, centre, previous pose, flags) and
    ///   its awake state (velocities, deltas); per shape, its fat box in the tree and the tree's moved mark.
    /// - Per contact with a non-static body, touching or not: its key, which shape is first, colour, flags, manifolds
    ///   and caches.
    /// - Per joint with a non-static body: colour, set and sim (with the awake set's solver slots zeroed).
    /// - Islands as sets of their non-static bodies, with their pending removals.
    pub fn id_free_parts(&self) -> Vec<(Vec<u8>, String)> {
        let w = &self.world;
        let by_index = |b: i32| self.objects.get(&(b + 1)).map_or(0, |o| o.to_u128());
        let dynamic = |b: i32| w.bodies[b as usize].type_ != BodyType::Static;
        let shape_key = |s: i32| {
            let sh = &w.shapes[s as usize];
            let mut n = 0;
            let mut x = w.bodies[sh.body_id as usize].head_shape_id;
            while x != s {
                x = w.shapes[x as usize].next_shape_id;
                n += 1;
            }
            (by_index(sh.body_id), n)
        };
        let mut parts: Vec<(Vec<u8>, String)> = Vec::new();
        for (b, body) in w.bodies.iter().enumerate() {
            let b = b as i32;
            if body.id == -1 || !dynamic(b) {
                continue;
            }
            let o = by_index(b);
            let set = &w.solver_sets[body.set_index as usize];
            let sim = set.body_sims.get(body.local_index as usize).copied();
            let state = (body.set_index == AWAKE_SET).then(|| set.body_states[body.local_index as usize]);
            parts.push((
                format!("b{o:040}").into_bytes(),
                format!(
                    "{:?}",
                    (
                        body.set_index == AWAKE_SET,
                        body.sleep_time,
                        body.sleep_threshold,
                        sim.map(|s| (s.transform, s.center, s.center0, s.rotation0, s.flags)),
                        state.map(|s| (s.linear_velocity, s.angular_velocity, s.delta_position, s.delta_rotation))
                    )
                ),
            ));
            let mut shape = body.head_shape_id;
            while shape != -1 {
                let sh = &w.shapes[shape as usize];
                let tree = &w.broad_phase.trees[box3d_rust::broad_phase::proxy_type(sh.proxy_key) as usize];
                let id = box3d_rust::broad_phase::proxy_id(sh.proxy_key);
                parts.push((
                    format!("s{:?}", shape_key(shape)).into_bytes(),
                    format!("{:?}", (sh.aabb, tree.aabb(id), tree.is_proxy_moved(id))),
                ));
                shape = sh.next_shape_id;
            }
        }
        for c in w.contacts.iter().filter(|c| c.contact_id != -1) {
            let (ba, bb) = (w.shapes[c.shape_id_a as usize].body_id, w.shapes[c.shape_id_b as usize].body_id);
            if !dynamic(ba) && !dynamic(bb) {
                continue;
            }
            let (ka, kb) = (shape_key(c.shape_id_a), shape_key(c.shape_id_b));
            let first = ka <= kb;
            let key = if first { (ka, kb) } else { (kb, ka) };
            parts.push((
                format!("c{key:?}{}", c.child_index).into_bytes(),
                format!(
                    "{:?}",
                    (
                        first,
                        c.color_index,
                        c.flags,
                        &c.manifolds,
                        c.cached_rotation_a,
                        c.cached_rotation_b,
                        c.cached_relative_pose
                    )
                ),
            ));
        }
        for j in w.joints.iter().filter(|j| j.joint_id != -1) {
            let (ba, bb) = (j.edges[0].body_id, j.edges[1].body_id);
            if !dynamic(ba) && !dynamic(bb) {
                continue;
            }
            let sim = if j.set_index == AWAKE_SET {
                w.constraint_graph.colors[j.color_index as usize].joint_sims.get(j.local_index as usize)
            } else {
                w.solver_sets[j.set_index as usize].joint_sims.get(j.local_index as usize)
            };
            // A joint's solver indices into the awake set (index_a, index_b) are slots, rebuilt at each prepare, in every
            // joint type (a grab is a motor joint: the graft check of a hand that joined by growth saw them swapped).
            let sim = sim.map(|s| {
                let mut u = s.union_;
                use box3d_rust::joint::JointUnion as U;
                match &mut u {
                    U::Distance(j) => (j.index_a, j.index_b) = (0, 0),
                    U::Motor(j) => (j.index_a, j.index_b) = (0, 0),
                    U::Parallel(j) => (j.index_a, j.index_b) = (0, 0),
                    U::Revolute(j) => (j.index_a, j.index_b) = (0, 0),
                    U::Spherical(j) => (j.index_a, j.index_b) = (0, 0),
                    U::Prismatic(j) => (j.index_a, j.index_b) = (0, 0),
                    U::Weld(j) => (j.index_a, j.index_b) = (0, 0),
                    U::Wheel(j) => (j.index_a, j.index_b) = (0, 0),
                    U::Filter => {}
                }
                format!("{:?}", (s.local_frame_a, s.local_frame_b, u))
            });
            parts.push((
                format!("j{:040}{:040}", by_index(ba), by_index(bb)).into_bytes(),
                format!("{:?}", (j.color_index, j.set_index == AWAKE_SET, sim)),
            ));
        }
        for island in w.islands.iter().filter(|i| i.island_id != -1) {
            let mut members: Vec<u128> = island.bodies.iter().filter(|&&b| dynamic(b)).map(|&b| by_index(b)).collect();
            if members.is_empty() {
                continue;
            }
            members.sort();
            parts.push((
                format!("i{:040}", members[0]).into_bytes(),
                format!("{:?}", (members, island.constraint_remove_count, island.set_index == AWAKE_SET)),
            ));
        }
        parts.sort();
        parts
    }

    /// The id-free digest of [`Self::id_free_parts`] (FNV-1a over the keys and values in order).
    pub fn id_free_digest(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for (k, v) in self.id_free_parts() {
            for &x in k.iter().chain(v.as_bytes()) {
                h = (h ^ u64::from(x)).wrapping_mul(0x100_0000_01b3);
            }
        }
        h
    }
}

/// The keys at which two worlds' [`PhysicsWorld::id_free_parts`] differ (missing on either side, or another value),
/// at most `limit` of them, as text.
pub fn id_free_differences(a: &[(Vec<u8>, String)], b: &[(Vec<u8>, String)], limit: usize) -> Vec<String> {
    let am: std::collections::BTreeMap<&[u8], &str> = a.iter().map(|(k, v)| (k.as_slice(), v.as_str())).collect();
    let bm: std::collections::BTreeMap<&[u8], &str> = b.iter().map(|(k, v)| (k.as_slice(), v.as_str())).collect();
    let mut out = Vec::new();
    for k in am.keys().chain(bm.keys()).collect::<std::collections::BTreeSet<_>>() {
        if am.get(k) != bm.get(k) {
            out.push(String::from_utf8_lossy(k).into_owned());
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}
