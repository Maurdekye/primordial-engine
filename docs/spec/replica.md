# Replica: pe-replica, pe-physics and the Box3D fork (WS-state)

Status: v1.0, 2026-11-17, @vdw-physics. This version describes the replica as built on main c9e2829a; 8's and 8.2's
notes on the hello were brought up to date when the hello's runner comparison landed (@engine-architect). v0.2
(2026-11-10, branch ws/state cb8826d9) was the design before pe-replica existed, and it never landed. The section
numbers are v0.2's, because code on main cites them; what changed is the text under them. A design that is not built
is marked **Not built**.

The seams are pe-seams's: S2 (the replica) through v1.12 and S5 (the frame view) through v1.11, with their rulings in
`crates/pe-seams/RULINGS.md`. Where this file and a seam's doc comment differ, the seam is right, and this file is to
fix.

Aligned with, on main:
- @world-model's `docs/spec/world-model.md`: its components (3.2), hash tree and import (6.2-6.6), claims (7.2),
  hands and pushes (8, 8.1), and the `replica` calls (9.2). Its 8.1 is the authority for the hands' speed cap and the
  hold bound, which 3.3 summarizes.
- @iter-bench's `docs/spec/logic.md`: the stage order and logic's effects (3.5, 9.2a), and the script binding and
  activation (6.2, 6.2a, 10.1).
- @diverge-eng's `docs/spec/divergence.md`: physics is repaired by restoring the whole image (4.2a, R-H1).
- @engine-architect's `docs/spec/app.md` 3: the driver of each simulation tick (8).
- @api-eng's `docs/spec/api.md` 9.1: what pe-api reads from the replica (8).
- @coordinator-opus's rulings on WS-diverge 15: deterministic merges are enough; untouched groups
  need not be bit-exact.

Marks: **[V]** verified on main c9e2829a, or in the record named; **[I]** design or inference.

## 1. What the replica is

- **One domain's deterministic state machine, with its rollback loop.** There is one domain per world until M4, but
  every seam carries a domain id from the start (plan, S1).
- **Inputs:** the domain's entries in agreed order, from S3's `EntrySource`, and the newest final cut.
- **Outputs:**
  - each entry's outcome;
  - the root hash at cut frames;
  - the frame view (S5);
  - the exports that repair and joining need (8);
  - read-only snapshots of the live state and of the agreed state `Cv`, for pe-api (8);
  - the frames at which this machine must hold its votes (`vote_holds`, 8).
- **It never:**
  - decides finality, order or voids (pe-agree does that);
  - reads a clock in the state path;
  - waits for the network;
  - aborts on input.
- **It owns:**
  - the order of work inside a frame (3);
  - building bodies from world-model components, and the hands' bodies (3.2, 3.3);
  - keyframes and rollback (4);
  - the physics part of the root (5);
  - repair rung 1 (6.1);
  - the physics part of rung 2 and of joining (6.2);
  - the logic stages' place in the frame, run through a runner it is given (3, steps 3 and 8);
  - what the frame view contains (7).
- **It does not own:**
  - the store, the edit and conflict rules, governance rules and the hash tree (WS-world);
  - agreement and voids (WS-agree);
  - the repair ladder's policy and the fault bundle (WS-diverge);
  - building, checking and attesting scripts (WS-logic and pe-app's build service);
  - drawing and blending (WS-render).

## 2. State

A replica's state at a frame is everything the next step reads:

1. **The world model** (pe-world). It holds:
   - objects, components and blobs;
   - governance;
   - claims and push windows;
   - the `Hand` rows: each hand's mode, grip and engaged flag, its input's span, and the input before it. A hand's
     target is its object's `Transform`, which its inputs write;
   - the modules table: one row per script, naming its module, its version and its component ids, with the frame it
     activates at (logic.md 6.2);
   - the world's settings: its rate, gravity and physics origin (world-model.md 6.6).

   pe-world's tree hashes it.
2. **The physics world** (pe-physics over the fork): Box3D's whole world. That means:
   - bodies and shapes, the hands' bodies among them (3.3);
   - contacts with their manifolds and warm starts;
   - the constraint graph's colours, islands and solver sets;
   - sleep timers, the broad-phase trees, joints (the grab joints among them) and the id pools.

   It is hashed as one canonical image (5.2).
3. **Nothing else.** Counters, timings, keyframes, held roots, caches, the frame view and the runner's compiled
   modules are not state. None of them may change a result.

**Invariant R1:** the physics world's body table is a function of the world model. Exactly the physical objects (2.1)
and the physical hands (3.3) have bodies, keyed by object id. Every frame's step rebuilds the hands' bodies from the
rows (3.3), and a rollback restores the image they are in, so the property holds by construction. **Not built:** a
run-time check of it, which v0.2 asked of debug builds [V: no such check in pe-replica].

### 2.1 Physical objects: the components the replica reads

These are WS-world's components (world-model.md 3.2) [V `crates/pe-world/src/components.rs`]. WS-world owns the
schema, and WS-state owns what the components mean to the physics.

| Component | Who writes it | What the replica does with it |
|---|---|---|
| `Shape` | edits | One shape of the body: a box, sphere or capsule with its sizes, in the object's local frame, and its density in kg per cubic metre |
| `Body` | edits | The body's kind (static, kinematic or dynamic), friction, restitution, linear and angular damping, rolling resistance, gravity scale, and the bullet, may-sleep and grabbable flags |
| `Transform` | edits; pe-replica writes back the simulated pose | Read when a body is built or teleported; written after every step for each body that moved |
| `BodyState` | pe-replica only, at cut frames | Derived, never read by the step (2.3) |
| `Hand` | world logic creates the hand; pe-world writes the row from its owner's inputs | The hand's body and drive (3.3). A hand object has no `Body`: its body is the replica's own |
| Claims | pe-world's rule 1 (world-model.md 7.2) | Mirrored as grab joints (3.3) |

The `Body` fields v0.2 asked for are pe-world's now, and a `Shape` carries its density, so no mass is converted
[V `components.rs`, `Body` and `Shape`].

**Compound bodies** are built [V `crates/pe-replica/src/peworld.rs`, its "Shapes" note]: a body's shapes are its own
`Shape`, then those of its compound children (the descendants reached without passing another `Body`) in id order.
Each is placed in the body's frame by composing the local transforms from the body down to it, and scaled by its
object's world scale. pe-physics takes at most 64 shapes on one body [V `crates/pe-physics/src/desc.rs`,
`MAX_SHAPES_PER_BODY`].

Rules for shapes, as built [V `peworld.rs`]:
- **Boxes scale per axis.**
- **A sphere or capsule under non-uniform scale, or an unknown kind, cannot be built,** and the object has no body.
  pe-world's shape kinds are box, sphere, capsule, mesh and hull; there is no plane [V `components.rs`].
- **Meshes and hulls are built from their blobs** (CCD part 2 D; world-model.md 3.2), and only in a world whose
  blob-shapes setting is on (world-model.md 6.6, config item 8: set when the world is founded, on in the home and
  plane presets; @coordinator-opus). Off, a mesh or a hull can't be built (`SwitchOff`): it is still drawn, and nothing
  collides with it. On [V tests/peworld.rs, "meshes and hulls built from their blobs"]:
  - **A mesh sits at its body's origin, unturned (v1):** where its place, composed down the chain from the body, is
    exactly the body's (the `f32` position all ±0, the rotation's x, y and z all ±0 with w ±1). Anywhere else the
    body can't be built (`MisplacedMesh`). It takes the object's world scale with its signs, so a negative axis
    mirrors it: Box3D scales the mesh and reads its winding back (@coordinator-opus, point 1). A ball
    dropped onto a mirrored wedge moves as it does onto the wedge mirrored by hand, to 1 mm after 40 frames, and the
    view draws it with the signed scale.
  - **A hull's points** are scaled on the shape's own axes, signs included, then turned, then offset into the body's
    frame, as an offset box's corners are; a hull has no placement limit. A mirrored hull's points are the points
    mirrored by hand, bit for bit, and it steps the same. A hull of triangles too big for Box3D (more than 44
    vertices: a hull keeps at most 128 edges) is built again at 44 vertices, simplified; every hull that builds at 64
    builds as before, and the check and the build take the same path (pe-physics; @coordinator-opus)
    [V tests/hulls.rs].
  - **Scale composes as a box's does:** a mesh's and a hull's world scale is composed axis by axis down the chain, so
    under a turned parent with an uneven scale it isn't the shear the parent's frame would give, as for an offset box
    (@design-reviewer's N3 on CCD part 2 D) [read].
  - **The scale floor:** any axis of a mesh's or a hull's world scale, parent scales included, under 1e-6 in
    magnitude (or not a number) refuses the body (`ScaleFloor`, naming the axis); 1e-6 builds (0.01 until E2,
    world-model.md 3.2).
  - **A blob is read and built once per machine,** then kept by its hash and its reading (mesh or hull), so a
    rebuild takes the built mesh (crate::blobs). The cache lets the least recently used builds go once their blobs
    pass 32 MiB [I]; it is a cache of a pure function of the bytes, so what it keeps never changes a result. A hull
    blob's points must also pass the fork's hull builder as the blob gives them, once, before its scale (so one
    authored past the size limit is `BadBlob` even where its scale would shrink it). A hull scaled other than 1 or -1
    on some axis is checked again once placed, as `add_body` checks it, and one its scale flattens past what the
    builder takes, or takes past the size limit, can't be built (`ScaledHull`; @coordinator-opus, R3);
    a turn or an offset can't flatten one, so an unscaled hull isn't built again. Each check is a build: about 1.3 µs
    for 4 points, 12 µs for 32, 18 µs for 44, 44 µs for a cloud built again at 44 [V rough,
    examples/mesh_bullet_cost.rs]. A dynamic body with a mesh builds its hulls once more for its mass check, at each
    read of its row (an entry that touches it, and each frame it has a collision hit) [read; @design-reviewer's N1
    on D].
  - **A dynamic body with a mesh needs mass** from its shapes together (`Mass`, with the count of the triangles Box3D
    left out when they opened a mesh): pe-physics's own check, `BodyDesc::check_mass`, which `add_body` makes again.
  - **A blob this machine's store lacks** is a local condition, not the world's (world-model.md 3.4): the body can't
    be built (`BlobAbsent`), and the replica counts it apart from its faults, in live steps only, with the frame, the
    body and the blob (`ReplicaImpl::absent_blobs`, the newest 64), so the faults stay the same on every machine.
    A reason another shape of the body gives on every machine comes first. It places no vote hold: blobs travel in
    their entries and an import refuses one it lacks (`MissingBlob`), so only engine code that names a blob it
    never stored makes one absent, and a repair's import brings the bytes (`export_blobs`); a hold would wait for a
    blob transport that doesn't exist yet (@coordinator-opus, point 2, read so).
- **Such an object is still physical, and each attempt to build it is a fault** (was O12; [V `peworld.rs`,
  `bodies.rs` and tests/peworld.rs, added after c9e2829a]), but for an absent blob (above). So is an unknown body
  kind, a body with no world pose, or a body the physics refuses that the world model builds (a mesh scaled past
  pe-physics's size limit, which only `add_body` checks), at the replica's start too. `WorldModel::body` says why
  with a code the inspector can tell apart (`Unbuildable`: `Kind`; `Shape` with its reason, `UnknownKind`,
  `NonUniformScale`, `SwitchOff`, `NoBlob`, `BadBlob`, `ScaleFloor`, `MisplacedMesh` or `ScaledHull`; `Pose`; `Mass`;
  `BlobAbsent`), and its `Display` gives the words world-model.md 3.2 gives. `physical()` lists exactly the objects
  whose `body` is not `Ok(None)`. The replica tries at its start, when an entry or a logic stage makes such an object
  physical (`Created`), and when a body it had can no longer be built (`Rebuilt`, which removes the body); one that
  stays unbuildable counts no more. The physics is what it would be without the count: the object has no body.

Bodies are simulated in the domain's physics frame: pe-physics takes positions as `pos - origin`, the form
world-model.md 4.2 allows. The origin is the world's setting (world-model.md 6.6), which every physics world the
replica builds reads, at its start and at each import (6.2). A pose further than pe-physics's `MAX_POSITION`, 10^6 m
[V `desc.rs`], from the origin is not written back (3, step 7). M4 moves the origin per domain.

### 2.2 Ids

- **Object ids are 128 bits,** and pe-physics keys bodies by them [V `crates/pe-core/src/ids.rs`, `ObjectId`]. Its
  image and transfer formats carry 16-byte ids: `IMAGE_VERSION` 3 and `TRANSFER_VERSION` 2 [V
  `crates/pe-physics/src/image.rs`].
- **Joint keys** are the caller's to choose. A grab's joint is keyed from the held object's id, which one claim at a
  time holds (3.3) [V `crates/pe-replica/src/hands.rs`].

### 2.3 `BodyState` is derived

- **pe-replica writes it for every bound body at each cut frame it roots,** before the root is taken (3, step 10; in a
  session, the signature frames, in the copy their root is taken from, 5.3). The live line gets
  everything but the digest at every cut frame it doesn't root (`ReplicaImpl::write_motion`, 5.3), for scripts. In a world
  without any, only once a signature interval, and a first script finds what changed since (5.3). Only the bodies that
  changed since the last write are looked at. It holds
  the linear and angular velocity, the awake flag, the sleep timer, and the body's physics digest (5.1) [V
  `crates/pe-replica/src/replica.rs`, `physics_rows`].
- **A hand's body has no row:** the world model has no `Body` for it. `physics_global` still covers it (5.1).
- **The step never reads it, and no edit writes it.** The physics world is the authority for velocities and sleep.
  So a keyframe whose `BodyState` is a few frames old restores correctly, and re-simulating across a cut writes it
  again.
- An agent that wants to change a velocity uses a push input, or an edit op that pe-world hands to the replica as a
  physics change. Never a `BodyState` write.
- **`BodyState` is for the hash,** and for scripts, which read a body's speeds, sleep timer and awake flag as they were at
  the last cut frame, and never its digest (logic.md). Every other reader takes live poses and velocities from the frame
  view (7) or the world model's snapshot (8), never from `BodyState` (pe-seams RULINGS.md 10).

## 3. One frame

Every replica runs exactly this for frame f: `ReplicaImpl::step` [V `crates/pe-replica/src/replica.rs`]. It is the
domain's history function, and the one path for every step: live, in a re-simulation, in rung 1's replay, and in the
re-step for a root at a cut. The stages follow pe-seams's `Stage::ORDER`: entries, logic before the physics, the
physics, logic after the physics, events.

A world with scripts needs a runner: a replica built without one does not step a frame of a world that has module
rows. Nothing changes, and each frame it stops at counts one fault however often an advance meets it there (once for
the live history and once for a re-step off it); it never steps such a world as if it had no scripts (`crate::logic`;
8.2). Otherwise:

1. **The floating-point guard:** `pe_core::fpenv::check_and_reset()` on the simulation thread. A changed environment
   is reset and counted (`fp_resets` in the view's counters), and the step goes on. The environment is per thread:
   pe-logic calls the same function at every entry into a guest (@iter-bench's N11), and its resets come back with the
   stage's result into the same counter.
2. **The entries of frame f, in apply order:** by the world model's phase, then agreed order (`apply_order`). pe-world's
   phase is its `input_phase`, so a frame's hand inputs apply before its other entries, and a grab's reach is measured
   after the frame's hand movement (world-model.md 8.1). The replica never re-sorts entries within a phase.
   - **pe-world decodes and applies every entry** (world-model.md 9.2) [V `crates/pe-replica/src/peworld.rs`]:
     - edits through `World::apply_edit`, the one edit path: all or nothing, with preconditions and the three
       conflict rules;
     - inputs through `World::apply_input`: the `Hand` rows, grabs and claims, pushes, own hands only;
     - a `Leave` (a Protocol entry, `pe_seams::LEAVE`) through `World::leave` at its stamp;
     - a `Remove` (`pe_seams::Remove`, S3 v1.13) through `World::leave` for the key it removes, at its stamp; a
       malformed one is refused `Malformed`; who may remove is S3's, which voids the rest;
     - (S3 v1.14, agreement.md 8 "Silent members") a silence vote, `Remove{k, Silent}`, is `Applied` with no effect;
       `Remove{k, Departed}` goes through `World::leave` for k at its stamp when the world holds k's row, and is a
       true no-op otherwise (`Applied`, nothing written, so duplicates from several members can't move the root).
       Its author must be a member, and for another key than its own an admin (the coordinator's ruling (a) of
       2026-12-10, the same rule as pe-seams' membership fold): otherwise it is refused `NoPermission`.
       Only `Departed` treats a missing row so: anywhere else `World::leave` on a non-member stays a refusal;
     - other Governance and Protocol entries are `Applied` with no effects, as pe-world applies none yet.
   - **Each entry has one outcome,** pe-world's: applied, or refused with a reason. A refused entry changes nothing,
     the same way on every replica.
   - **With each applied entry, the replica gets its physics effects** (`Effects`, 8.1): the objects whose
     physics-relevant rows changed, and the pushes. PeWorld derives them from pe-world's footprint by comparing each
     affected body's row before and after the entry.
   - **The replica acts on them at once, in entry order,** before the next entry: it reconciles bodies (3.2) and
     applies the pushes through pe-physics's bounded `push`. So an object created by one entry can be pushed by the
     next.
3. **Logic, before the physics** (`Stage::LogicPrePhysics`): the runner runs the world's active scripts over the
   store (`World::logic_stage`; logic.md 6.2, 9.2a). The physics effects of what they changed are reconciled as an
   entry's are, and the events they emit become the frame's script effects (7). This stage starts the frame for the
   runner: modules that arrived since the last frame are taken here, so both stages of a frame see the same modules
   (8.2).
4. **Drives** (3.3): each hand's body is rebuilt from its `Hand` row and the physics state, driven towards its
   target, and the grab joints are made to mirror the claims (`hands::sync`). It also gives each hold's bound for
   this step.
5. **The physics step:** `PhysicsWorld::step_holding(dt, reaches)`, with dt one over the world's tick rate and
   ceil(240 / rate) sub-steps (3.5). The holds' bounds move their joints' anchors for this step only (3.3). One
   worker in M1; the shared pool comes in M2 (D2).
6. **The author's checks** (3.4): after the step, each body the local member's own interaction touched in this frame
   takes its digest, the first live step's kept as the baseline.
7. **Write-back:** the pose of every body that moved (awake before or after the step), in id order, into its
   `Transform`, in one batch (`World::write_poses`), so pe-world converts each pose against the frame's final parents.
   Hands' bodies are the replica's own and are not written.
   - A pose pe-world refuses (outside world-model.md 4.3's range), or further than 10^6 m from the physics origin, is
     not written. The body is stopped at its last valid pose, the one still in its row, by `set_state` with zero
     velocity, and the stop is counted (`ReplicaImpl::stopped`). That rule applies at the same frame on every replica,
     so the physics and the world model stay equal (R1) and nothing saturates. **Not built:** an S5 event for it.
8. **Logic, after the physics** (`Stage::LogicPostPhysics`): the scripts see the stepped poses. The replica reconciles
   the stage's effects at once, as in step 3, so its changes are in the physics before the next frame's step. M1's
   scripts read no velocities; in M2, systems that need them get a read-only physics query declared in their
   manifest, not a row (@iter-bench).
9. **End of frame:**
   - pe-world's `maintain_transforms()` repairs any out-of-limit `Transform` that trusted code wrote, and returns how
     many it repaired; each counts as a fault (3.1);
   - `World::end_frame(f)` expires claims and push windows, writes each pending hand pack's pose for f + 1, and
     decides the frame's code commits (logic.md 6.2a): a pending version that a quorum of its voters has attested
     activates, running from f + 1, and one that can no longer activate is voided. A commit never activates in an
     entry's step. The replica keeps those decisions as S5's activation records (7).
10. **At a cut frame f + 1 whose root is taken (5.3):** the replica writes `BodyState` and `physics_global`
    (`write_physics`, 5.1), then takes the root. If the physics read under it fails (a body's row or the check hash),
    it takes **no root**: the world model's rows are an older frame's, so a root over them would describe no state. The
    frame counts a fault (`ReplicaImpl::unreadable_roots`: how many, the first and last frame) and keeps no transfer.
    - **On the live line** its rows stay owed until the next root or a catch-up from its keyframe, and its keyframe is
      kept until the floor passes it. A signature there is signed only with a root retaken from that keyframe, at the
      latest as the floor passes the frame. An import, a swap's install and a lowering refuse.
    - **Off the live line** there is no keyframe to catch them up from, so the work ends there: a re-run's job fails, a
      hold job tries its next base, and a re-step of a set answers `Damaged`. A masked copy's job goes whole.
    - A transfer that alone can't be serialized leaves the root standing, signed and compared, with no image from it, and
      counts a fault.
11. **Events and bookkeeping, for a live step only:** the frame's script effects and activation records are kept for
    the view, with the outcomes, the ids of the entries stepped and the root, and a keyframe when the ring's policy
    takes the frame or it is a cut frame (4.1). A step off the live history (a root at a cut computed by re-stepping)
    records nothing (4.2, 5.3).

The frame view is published at the end of an advance that stepped, at the newest frame the live history has completed,
whether or not that is the present (S2 v1.10; F3's S5). It is never published while a replay is under way or during a
re-simulation (7).

### 3.1 No input aborts a replica

- **Every number from an entry is checked before Box3D sees it,** against pe-physics's limits
  (`crates/pe-physics/src/desc.rs`, `limits`): positions, sizes, densities, materials, speeds, damping, pushes,
  gravity and shape counts. A value out of bounds is refused by pe-world or pe-physics.
- **A refused physics call is a fault,** counted and reported (`ReplicaImpl::faults`). It never panics and never
  stops the frame [V `crates/pe-replica/src/bodies.rs`]. So is each attempt to build a physical object the world
  model cannot build (2.1).
- **Internal invariants are checked and reported as faults, not panics.** One of them is the repair count of step 9:
  a repair never passes silently (@chunks-reviewer's review of pe-sim, via @world-model).
- **Not built:** the property test that arbitrary payload bytes and entries from one member never panic a replica
  (P5, 4.3).

### 3.2 Reconciling bodies with the world model

For each applied entry, and for each logic stage, every object in the effects is handled in id order
(`bodies::reconcile`) [V `crates/pe-replica/src/bodies.rs`, `world.rs`'s `Change`]:

| Change | What the replica does to the physics |
|---|---|
| `Created`: a physical object is created, or gains `Body` and `Shape` | `add_body` at its world transform, at rest. One the world model cannot build gets no body, and a fault (2.1) |
| `Removed`: deleted, or it stops being physical | `remove_body`; its joints go with it, and pe-world releases its claims |
| `Rebuilt`: its `Body` or `Shape` fields change, or its world scale does | Removed and added again, keeping the pose and velocities a moving body has in the physics. Its contacts are recreated, the same on every replica. A static body takes its row's pose, which is how an ancestor's move reaches it. One that can no longer be built is removed, and that is a fault (2.1) |
| `Teleported`: an edit sets its `Transform`, or that of an ancestor | `set_state`: exactly the new pose, velocities kept, awake, contact history reset. A static body cannot be moved in place, so it is rebuilt at the new pose |
| `Velocity`: an edit op sets its velocity | `set_velocity` |
| `Reparented` | Its world pose is kept, and nothing changes in the physics |

A body whose shapes and world pose one entry both changed gets `Rebuilt`, then `Teleported`, since a rebuild keeps a
moving body's physics pose. A hand input writes its hand's `Transform` for its own frame, so a body under the hand
moves with it on that frame. A hand pack's later poses are written by `end_frame`, which gives no effects, so such a
body does not follow them yet (@design-reviewer's Medium on e6d3ee9c; 11). Grabs hold by claims, not parenting, and
M1's ball pit puts no body under a hand.

A held object's pose, shape, body and parent cannot change by edit: pe-world refuses those edits with `Held`
(world-model.md 7.2). So no rebuild ever happens under a hand's grab.

### 3.3 Hands, grips and grabs

The rules are world-model.md 8.1's (the speed cap, the teleport distance and the hold bound); the replica's side is
`crates/pe-replica/src/hands.rs`, whose module notes give the detail [V]. In short:

- **A hand** is an object with a `Hand` row, made with its twin by world logic at the member's admission
  (`World::admit`; world-model.md 8). It has no `Body` in the world model: its body is the replica's own, a kinematic
  sphere of radius `HAND_RADIUS` (9 cm) under the hand object's id. It exists only while the hand is physical, and is
  rebuilt every frame from the row and the physics state, so a rollback or a replay repeats it exactly.
- **A hand pushes with at most its strength** (the user's ruling of 2026-11-27: "apply at most an impulse of 110N
  when hands collide with an object"): every frame its body's contacts are capped at its `Hand` row's strength (110 N
  by default; pe-physics `set_contact_cap`). For each body it touches, the strength is shared by their touching
  points: each point's normal impulse in a sub-step is at most strength x h / n, in every solver pass. n counts a
  contact's speculative points too (near but not yet overlapping), since they can push within the step; so a hand
  pressing one shape of a compound while only near another pushes with somewhat less than its strength, never more
  (@design-reviewer's L2). Friction and
  rolling resistance follow from it, so rubbing adds up to the friction coefficient times that sideways. Statics never
  meet a kinematic hand, so walls are unchanged. The cap is a setting, not state: no image or hash holds it, and the
  next frame sets it again. A fast hand therefore sinks into an object it can't speed up in time: about
  m v^2 / (2 x 110 N) before the object moves with it (measured in `a_fast_hand_sweeps_through_a_box_it_cannot_speed_up_in_time`).
- **pe-world applies hand inputs.** It refuses one whose author does not own the hand (`NotYourHand`), and writes the
  hand's `Transform` (its target) and its `Hand` row: grip and the engaged flag, the span, and the input before. As in
  the old packs (D73(a)), one input may carry poses for several frames, and `end_frame` writes each pending one. The
  replica only drives the body from the rows, so a refused input never reaches the physics.
- **When a hand is physical** is its mode (D18b, per member; @coordinator-opus): "closed
  hand", the default, while the hand is engaged; "always within reach" always. A hand that holds something stays
  physical, so its grab has a body to hold by. A hand that is not physical has no body and passes through everything.
  A body that appears is placed at its target, not swept there, and overlapping bodies are pushed out gently by
  Box3D's soft contacts.
- **Within an input's span** the body is driven to its target in one frame by `set_target`, so it pushes what it meets
  at the speed it moves. **A hand that holds something has no speed cap** (the user's ruling of 2026-11-26: "remove any maximum throw speed (for v1); the grip strength should be what governs maximum throw
  speed"): its body reaches its target every frame, so what it holds follows a swing at any speed. **An empty hand**
  keeps the cap: its move is measured for the hand, and (world-model.md 8.1, option (b); @coordinator-opus):
  - **faster than the cap,** `MAX_HAND_PUSH_SPEED` (10 m/s, 8.1's `max_push_speed` at its default), the body moves
    only that far this frame. It trails its target and catches up when the hand slows;
  - **a teleport** is told apart from a fast move by `teleport_distance` (0.5 m, or two frames at the cap below
    40 Hz). For an empty hand the test is the frame's move. For a holding hand, which has no cap, it is the jump away
    from the hand's own motion (`hands::jump_from_motion`): how far the move lands, at the hand and at each held
    object, from where the hand's velocity (the physics', which a kinematic body keeps) would have taken it. A steady
    swing lands where its motion leads at any speed (@astra-deliberator, @fable-reviewer: a 40 m/s swing is never
    placed); a tracking glitch, a teleport or a body made at rest under a fast hand is far from it. **Known limit**
    (@design-reviewer's L1 on adac6a4d): a placement leaves the body at rest, so the frame after it predicts from rest,
    and a holding hand still moving faster than `teleport_distance × rate` is placed again, and what it holds with
    it, each frame until it slows: 30 m/s at 60 Hz (the kit's rate, beyond a human throw), but 20 m/s at 30 Hz. The fix,
    after the 11-27 kit: predict from the hand's own motion after a placement. Past it, the body
    is placed at its target
    with no velocity, and each object its claims hold goes with it, keeping its rotation relative to the hand: a
    light hold (`hands::follows_tightly`, its force cap the object's mass's) to its place in the hand, a heavy one at
    its offset, so a placement lifts nothing the strength can't (`hands::placed`; world-model.md 8.1). A
    trailing placement carries a held object only where no static geometry lies in its way
    (`PhysicsWorld::static_in_way`), so a held object never passes through a wall (@coordinator-opus);
    a real teleport carries it through.
- **After the span, with no newer input:** an input that came as part of a stream (within its predecessor's span
  plus 100 ms, `COAST`) coasts at its last velocity, its speed at most 3 m/s (`COAST_SPEED`), until 100 ms after the
  span. Then the body goes back to the target and stays there. Only the frames in the hand's row decide, so a
  re-simulation repeats them (D52). The angular velocity is not capped while coasting (O4).
- **Grabs are pe-world's rule 1** (world-model.md 7.2): the soonest in apply order wins, and a later grab is refused
  naming the holder. Its reach is checked against the hand's position after the frame's hand movement.
- **Grab joints mirror the claims,** after the hands are driven. A claim by a hand with a body, on an object with one,
  gets a grab joint from the hand to the object, keyed from the object's id. It holds the object by the point the
  hand took hold of (the user's ruling of 2026-11-27): the object's point nearest the hand's centre,
  the centre itself when the hand is inside it (pe-physics `nearest_point`). An object whose point lies within
  `CENTRE_HOLD_RADIUS` (the hand's radius, 9 cm) of its centre of mass fits in the hand and is held by that centre
  instead, as a held ball always was (@coordinator-opus, 2026-11-28): held by a point off its centre, a pit ball trailed
  a 0.6 m arc at 20 m/s by 10 mm and a 60 rad/s twist by 35 mm, against 1.8 mm and 9.4 mm by its centre [V, measured
  on 46d87686]. Just over the radius, a 20 cm ball of 100 g, held by the point, follows within 0.2 mm on straight
  swings to 40 m/s, 1.4 to 4.8 mm on a 0.6 m arc to 15 m/s and 18.1 mm at 20 m/s, and 1.0 to 8.0 mm in twists to
  45 rad/s (85 mm at 60 rad/s, past Box3D's spin limit) [V, pe-replica `a_fast_swing_s_throw_leaves_at_the_hand_s_speed`,
  `a_fast_twist_keeps_the_ball_in_the_hand`]. What a hold can't keep within the grip, it loses: that ball leaves the
  hand on the arc at 25 m/s (m v^2 / r = 104 N, plus the speeding up, past the 110 N grip), and at 0.67 kg it does so
  at a 30 rad/s twist (115 N) and on a straight 40 m/s swing that speeds up at 267 m/s^2 (178 N) [V, measured on
  96fd3c07]. That point stays where it was in the hand
  when the joint was made: a spring pulls it to that place (`grab_spring`: `HOLD_HZ`, 60 Hz, critically damped), and
  an angular spring keeps the object's rotation relative to the hand with at most the holder's strength times
  `GRAB_LEVER` (0.3 m: 33 N m at 110 N, the coordinator's ruling of 2026-11-27), so an object whose weight turns it harder
  about the held point pivots from it. A joint whose claim has gone is removed. A holder's `Throw` (world-model.md 8.1) is applied as its entry applies, while the hold's joint is
  still there: if a hand's grab joint holds the object, its velocity becomes the throw's, as far as the hold's force
  could have changed it in a frame (the change from its solver velocity at most `F dt / m`, `F` the holder's
  strength), with no speed cap and no other gate (the user's rulings of 2026-11-26, "keep it straightforward and predictable"). A light object a hand carries leaves at the hand's
  velocity; a heavy one that lags keeps most of what its hold gave it. The spin is the throw's, under Box3D's own
  limit of an eighth of a turn a frame. With no joint the object keeps its solver velocity. `hands::sync`
  removes the joint before the frame's physics step either way. One whose claim a renewing grab moved to another of
  its author's hands is made again from that hand. An
  agent's grab has no hand, so it gets no joint. The joints are in the physics image, so a rollback restores them.
- **A hold is tight, and its force is the grip's** (world-model.md 8.1, the tight hold; the user's ruling of
  2026-11-26, option (c)): the spring's force is at most the holding hand's strength,
  `HandRow::strength` (pe-world's `Hand.strength`, 110 N by default), and nothing else; until then it was also at most
  `m (A + g)`, A `HOLD_ACCELERATION` (200 m/s^2). So a light object follows the fastest swing or twist within
  millimetres (an 18 g ball on a 0.6 m arc at 25 m/s: 2.7 mm), and a heavy one lags once the hand asks more than the
  strength. **A hold presses what it holds into what blocks it with the whole grip,** so a light object pushed against
  the floor or a wall can sink into it or go through (an 18 g ball: 43 mm into the floor, through a 2 cm wall at
  1 m/s), accepted for the 11-27 kit (a stop at fixed surfaces is kept on the side branch
  physics/hold-wall-stop, backlogged). The strength is clamped to 0 to 10,000 N (`MAX_STRENGTH`) before the physics
  sees it.
- **A hold's spring is bounded** (world-model.md 8.1): for each step it sees at most the error whose speed, `k` times
  it, the hold can brake from, `sqrt(2 a e)`, with `e` the object's distance from its place and `a` the deceleration
  its force cap gives it along the way it comes, gravity's part included. So one whose weight nears the strength
  settles at its place instead of overshooting. (The bound by the room under the cap, `(max_push_speed - v_hold) / k`,
  went with the holding hand's cap.) The part of the
  error that holds the object up keeps up to `support(g)`, `(A + g) / omega^2`. The bound moves the joint's anchor on
  the hand for the step only (`step_holding`), so it is never in an image.
- **A lost race:** the loser's predicted hold disappears in its next corrected frame. The view's `held_by` names the
  winner, and the entry's outcome (in the view's `changes`, 7) names the refusal.
- **Pushes:** a physical hand pushes by contact, with no entry. A push input (world-model.md 8) is an impulse pe-world
  returns as a physics effect, applied before the step (3, step 2).

The constants are M1's defaults until the user's verdict on hand feel at the headset test [I].

### 3.4 Interaction state is a check at the author, never an overwrite

The user ruled that the state an interaction leaves is a check, not an overwrite (Q15: "we go with
your recommendation"; file 11, B4), replacing the old design in which the interaction carried the new state. The check
is the author's own and nothing travels (@coordinator-opus, option (B), after @fable-reviewer; G2) [V `crates/pe-replica/src/replica.rs`, `note_checks`, `judge_checks`]:
- **Why nothing travels.** An entry is signed and in the log before its frame is stepped (app.md 3, step 2), and
  with stamp-ahead its frame is in its author's future, so no state after the interaction exists to put in it. And
  the check only tells the author that its prediction was wrong: other machines would learn nothing from it, since a
  real fault shows in the cut's root.
- **The interactions:** the local member's own grab begins (a new claim, not a renewal: `Effects::grabs`), push
  inputs and throws. A continuing hold is checked nowhere (@coordinator-opus on O1). A throw is one
  since 8.1's throw (world-model.md 8.1) sets the object's velocity as a push does.
- **The baseline:** the touched body's digest (pe-physics's per-body digest, 5.1) after the author's **first** live
  step of the interaction's frame f, which is what the author saw as it acted. It is kept across rollbacks: taking it
  again at each re-simulation would always compare equal.
- **The latest:** the body's digest after the newest step of f, live or the cut-exact re-step a finalize re-bases on
  (`rebase_on_floor`), or, for a frame the author's own preview ran (8.2, C4), the finalize's re-step that makes it
  final (`canonical_records`), so the old code's history is what the check is judged by. Test [V]:
  `under_a_prediction_the_author_s_check_compares_with_the_old_code_s_history`.
- **The judgement:** when a final cut above f agrees with this replica's root, the history below it is final and the
  two are compared. A difference is a correction that hit a body the author had just acted on, expected when a late,
  earlier-stamped action reached the body first. It is counted (`ViewCounters::interactions_corrected`, for the
  display layer beside its `CORRECTED` marking, 7) and kept among the newest 64 (`InteractionChecks::recent`, for
  pe-diverge's fault bundle). Below a diverged cut the checks wait for an agreed cut above the repair; below a rung-2
  import's cut no history of this replica's is left, and they are dropped, counted as unjudged.
- **The two counts measure different things and need not match** (@fable-reviewer, via
  @coordinator-opus). `CORRECTED` (7) is a pose change at the present after a replay;
  `interactions_corrected` is a digest change at f, judged at finality. A check can count a correction that nothing
  on screen showed, and a correction at f can wash out before the present.
- **It changes no state.** No replica writes the simulated state from it, and the simulation never reads it; a real
  fault is repaired by the root and the ladder. A frame with no check computes nothing; one with a check computes the
  touched bodies' digests alone, once per step of it, whatever else the world holds [V `peworld.rs`'s
  `an_author_s_check_hashes_only_what_it_touched`].
- **What the change gains** (file 02, B1): no reset of the body's contacts at every touch; no erasing of another
  player's earlier effect; no way to place a body anywhere by carrying a state. M1's acceptance case: two players
  pushing one ball within one network delay both take effect, and every replica's roots are equal [V
  `two_members_pushing_one_ball_within_a_network_delay_both_take_effect`].
- **What it costs, as the user accepted:** the author's own body can be corrected when a late, earlier action reaches
  it. The display layer still never corrects what a player holds on their screen (7).

### 3.5 The tick rate, and limits in seconds

The user's rulings: the simulation steps at a fixed tick that is never tied to the display, with "60
default, fully configurable in a range per world". The range is 30 to 120 Hz in whole hertz, with
ceil(240 / rate) sub-steps: the user chose the proposal of 13 ("30–120 Hz (rec.)").
- **The rate is a whole number of hertz,** a world setting (`SimRate`). dt is `1.0 / rate` in `f32`: one division,
  the same on every replica. M1 runs a world at one rate: the welcome checks it, and an import refuses another
  (`ImportError::RateMismatch`, 6.2). A change of rate within a world is **not built**.
- **Every limit is a duration, never a frame count** (@coordinator-opus). A bound that every replica
  must decide alike becomes frames by `pe_seams::time::frames_ceil(d, rate)`: rounded up, in exact integer arithmetic
  (pe-seams RULINGS.md 12). No replica converts one in floating point. 100 ms is 6 frames at 60 Hz and 9 at 90 Hz.
- **The sub-step count follows the rate:** ceil(240 / rate), at least 1, which keeps the sub-step rate at 240 Hz or
  more [V `crates/pe-physics/src/config.rs`, `with_tick_rate`; measured in 13.1]. Every physics world the replica
  builds takes it from the rate (`physics_config`).
- **What depends on the rate in the fork** [V, in `crates/box3d-fork/src/`]:
  - the step caps contact stiffness at an eighth of the sub-step rate, against the world's 30 Hz (`world/step.rs`,
    `types/world.rs`): below a 240 Hz sub-step rate, contacts are softer;
  - a body turns at most 45 degrees per tick (`solver/integrate.rs`);
  - collision runs once per tick, before the sub-steps (`world/step.rs`). Box3D's continuous collision sweeps a fast
    body against static shapes only (`solver/continuous.rs`). So between dynamic and kinematic bodies, hands included,
    a lower rate lets a fast or thin body pass through another (13.2), unless one of them is a bullet, which is swept
    against everything in every sub-step (9.2);
  - sleep waits 0.5 s, a duration already (`constants.rs`).

### 3.6 Player bodies (locomotion L3)

world-model.md 8.2 has the rows; the replica's side is `crates/pe-replica/src/players.rs` [V]. Only a world whose
preset gives members a body (the plane) has any; in the ball pit nothing here runs.

- **A body's player is the replica's own,** as a hand's body is: the body object has no `Body` row, and the replica
  keeps one pe-physics player (`add_player`, a kinematic capsule from `PLAYER`'s tuning) under its id for each
  `Player` row (`WorldModel::players`), added at the body's feet when the row appears and removed when it goes
  (`players::sync`, before the frame's moves). The drawn "Body shape" child has no `Body`, so nothing is built for
  it. A player has no `BodyState` row (`physics_rows` leaves players out, as it does hand bodies; `physics_global`
  covers its state), and the hand sync never removes one.
- **The move**, after the pre-physics logic and before the hands: each body in id order is walked by
  `PhysicsWorld::move_player`, its input from the row (`players::input`): the stick at up to `PLAYER.max_walk`,
  turned into world axes by the heading plus the stick's yaw through the fork's trig (`walk_axes`); the room-scale
  step, the head's move over the floor since the last frame (`head_pos - prev_head`), turned by the heading; and the
  one-shot jump. The move treats as absent every hand and what the body's owner holds (`players::ignored`), and is
  given the owner's own hands' targets (`players::own_hands`), by which it shoves nothing (below).
- **The hands follow the moved body.** The returned feet are written into the world model at once
  (`WorldModel::write_poses`), so `hands()` composes each hand's target from the moved body times the hand's place
  in it, and a hand never trails its body by a frame. The step then carries the body to that pose (within about
  1e-5 m), and the write-back writes the physics pose again.
- **A physics-based player**, in a world whose players are (`WorldModel::physical_players`; world-model.md 6.6, config
  item 9): the same input drives the legs of a dynamic body instead (9.1a), which the step then moves, so its row gets
  the pose the write-back reads after the step. Its hands ride the body and what it holds pulls on it (9.1a).
- **Determinism:** the move is serial, in id order, in the fork's arithmetic; the player's state is in the physics
  image, so a rollback or a replay repeats it. A late entry that changes what a body met (another member's crate
  where it stands, its own Move voided) re-steps it like any frame: the body ends where every replica has it.
- Tests: `crates/pe-replica/tests/players.rs` (walking with a hand within 1 cm of its place, one jump, a heavy crate
  blocks and a light box is shoved, a head walking into a wall pushes body and view out, late moves give the same
  roots, a leave removes the player, a late crate pushes me out and my rig snaps, a voided Move rolls my walk back,
  the view's rig and heads).

## 4. Rollback

### 4.1 Keyframes

- **A keyframe** is the state at the start of a frame: the world model's copy-on-write snapshot (`WorldModel::save`)
  and the physics `WorldImage` of the same instant [V `crates/pe-replica/src/replica.rs`, `Key`].
- **The ring's policy** is local and changes no result [V `crates/pe-replica/src/ring.rs`]. It is the old loop's
  `Log(4)` with its spacing set in time: a keyframe every `rate / 15` frames (4 at 60 Hz, about 67 ms) for the newest
  4 spacings, then about two per doubling of age, so memory grows with the logarithm of the unconfirmed span. Every cut
  frame gets a keyframe too, and each advance trims the ring by the policy, with or without a finalize.
- **Always kept:** the keyframe at `Cv` (the newest final cut my root matched), which rung 1 replays from, and the
  one at the floor (the newest cut I finalized). The floor's is the exception during a rung-1 replay, which replaces
  the history above `Cv`, the floor's keyframe included (`Ring::rewind_to`), until the next `finalize` pins the floor
  again; an abandoned replay puts it back from the floor's held snapshot (6.1).
- **Held roots are not keyframes.** A root at a cut is the state with exactly the cut's entries, which the live
  history's keyframe at that frame need not share. The replica keeps each as its own snapshot (world state, physics
  image and transfer) until its cut is final or superseded, and a rollback never takes one away (5.3, 8). Where the
  live history did step exactly the cut's entries, its live root serves with no snapshot (5.4).
  - **Thinned in a long stall** (was O19; @coordinator-opus, with @chunks-reviewer's points) [V `replica.rs`, `release`]. A finality stall votes at every cut and finalizes none, and a snapshot
    costs about 1.15 MB at 200 balls and 3.84 MB at 500 [V, a diagnostic run, `<notes>`]: up to 11 and
    38 MB a second at 10 cuts a second. So every voted root stays, as my vote, but its snapshot only where something
    reads it before the cut is final, and each vote thins them, not only `finalize`:
    - the resume (5.3) needs the newest: the ring's policy over the cut grid keeps every voted cut of the newest four
      cut intervals, then two per doubling of age;
    - a root split's reference member serves its root at the split's cut (divergence.md 5, 11.1), so each cut a rung-1
      replay was asked for keeps its snapshot until a finalize at or above it, whether the replay ran or not;
    - an import at a cut whose snapshot is gone takes the empty state as its base (6.2);
    - a snapshot kept for anything else (the floor's, `Cv`'s, the finals', the diverged root, my last import's, a
      served root's) stays.
  - **Served roots** (S2 v1.9; F3, @diverge-eng's slow-member design v2 S4) [V `replica.rs`, `set_served`]. A
    whole-state fetch for a resync or a join can outlast `T_keep`, past which a final cut's snapshot is released. So a
    donor names the roots it is serving with `set_served`, level-triggered, once a tick, and each keeps its snapshot,
    tree and transfer until a later call leaves it out. The call only records the list: the release after the next
    vote or finalize applies it, so no root, vote or live state depends on it. A root no longer held is ignored, never
    held again. Tests [V]: `a_served_final_root_stays_held_past_t_keep_until_it_is_left_out` and
    `a_served_root_at_a_cut_not_final_keeps_its_snapshot_through_a_stall`.
  - **Measured** [V, `measure_vote_cost_in_a_stall` in release, 200 balls at 60 Hz, K = 8, votes from 16 to 3000]: at
    most 17 snapshots over 374 votes, against one per vote without the thinning, and every vote after the first still
    re-stepped 8 frames (median 5.5 ms). A 10-minute stall at 60 Hz with the 0.1 s cut interval stays within about 27
    [I, the policy's bound]: about 100 MB at 500 balls. Tests [V]: `a_long_stall_holds_logarithmically_many_snapshots`,
    `an_import_at_a_cut_whose_snapshot_was_thinned_takes_the_full_transfer` and
    `a_root_split_s_cut_keeps_its_snapshot_while_the_stall_thins_the_rest`.
- **Vectors and the base rule** (v0.1.3 part (1), P1; the approved design note `reports/v013-late-rerun-design.md`
  2.1) [V `crates/pe-replica/src/vector.rs`, `ReplicaImpl::valid_base`]. Every keyframe, held root and kept final
  cut carries its state's **vector**: per chain, the last entry its history stepped (seq and id), how many it stepped,
  and a digest of them all in seq order, each with the frame it was stepped at. A state at frame k has stepped the
  frames below k, so its vector covers the entries stepped below k (the note's erratum to 2.1). Within a frame the
  entries are folded by (chain, seq), whatever their apply order. The digest makes two vectors equal exactly when the
  states stepped the same entries at the same frames, holes included (an entry today's S3 voids as late leaves one),
  which the head and count alone don't. The stepping frame is in it because the source decides where an entry is
  stepped, and nothing here assumes that is always its stamp (@fable-reviewer). A vector counts from its history's base: frame 0, or the root a rung-2 import or a join
  installed. Vectors on different bases are never equal, which costs only a re-run from further back.
  - **Kept right:** the live vector folds each frame it steps; a rollback takes the restored keyframe's; a vote's
    re-step starts from its base's and puts the live one back; rung 1 starts from `Cv`'s held snapshot's; an import
    starts a new base; an off-loop copy takes its source state's.
  - **The base rule:** a state at k is a valid base for computing the world from an entry set if what a step would
    apply from that set below k has its vector, never merely what the source holds there (@engine-architect). The
    vector comparison is the whole rule. For a ring keyframe, C4's guard also holds: none at or above the first frame
    of my own predicted code commit is a base, since it holds the preview (until section 6 of the note removes it).
  - **A late change:** one reported at frame f (`take_changed_from`): the ring's keyframes above f go with the
    rollback, as before. (The kept final cuts, whose "holds everything held now" hint a late change cleared, went with
    the cuts in F6's cut retirement, 2026-12-17: nothing kept one since F6.)
  - Tests [V]: the vector's unit tests; `a_rollback_restores_the_vector_and_the_re_step_folds_each_frame_once`;
    `a_keyframe_of_the_author_s_own_preview_is_no_base`.
  - Nothing reads it yet: the re-run job (P3) picks its base by it, and rung 1 will (pe-diverge, after P3).
- **History below the floor** (v0.1.3 part (1), P2; the note's 2.2-2.3) [V `replica.rs`, `ring.rs`]. It only
  keeps history for the background re-run (P3); the live rollback stays clamped at the floor until the swap (P4), so
  P2 changes no root, view or rollback (test: `keeping_history_below_the_floor_changes_no_root_view_or_rollback`).
  - **The horizon** (`EntrySource::horizon`, default `None`, today's S3): every entry with an effect stamped below h
    is known, so a state at k <= h is complete. The replica clamps to the largest it has been given and counts each
    lower one (`horizon_seen`). With `None` none of what follows happens, and the ring's trim is the one before P2.
  - **The tail:** the newest valid kept state at or below min(h, floor) (a derived one, or the first state), held at or below a re-run waiting for its base, a follow-up, the running job's feed and a held-over
    entry of mine whose re-run hasn't started, and never below the tail already told to the source. Valid: equal to the
    fold's mark at its frame where the fold has one; otherwise the state's birth flag. A derived state is never made
    above a held-over entry of mine whose re-run hasn't started, nor from the old line's keys in a standing swap's
    replaced interval (14.3, "Replaced intervals"); a change below a state ends its validity. (v0.1.3's cliff: before this the tail rose onto a kept cut that left out a
    backlog still arriving, and the backlog's next chunk found no base.) **The marks stay the set's:** every
    reported change drops the marks above it, whichever way it is taken in, a direct roll-back included. A state can be
    made after the fold passed its frame, as when the live line steps there again. The tail may come to rest on it with no
    mark there, so the fold then starts again at the tail, from that state's own vector (`fold_tail_restarts`), never
    from a copy's state or a replaced key at the same frame. Without this a change found no base (`no_base`) and was
    lost until another player's world was taken. Tests [V]: `replica.rs`'s `a_change_rolled_back_directly_leaves_no_fold_mark_without_it`,
    `a_tail_the_fold_passed_without_a_mark_is_a_base`, `a_fold_past_a_tail_with_only_a_copy_s_state_goes_on` and
    `the_fold_starts_from_the_state_the_tail_rests_on`. The ring's age-based policy keeps keyframes from the tail up, so a re-run for a slightly late entry starts
    within a few frames of its stamp. The replica tells the source to keep entries from there (`keep_from`), and, while a re-run waits or runs, the lowest frame
    it still reads (`rerun_reads_from`, S2 v1.38): the tail or the running job's feed, whichever is lower. A history job's
    feed starts below the tail.
  - **Derived states:** a keyframe the trim lets go becomes one, at most one per `KeptPolicy` slot, unless a kept
    final cut holds the slot (a certified state replaces a derived one in its slot) or the keyframe lacks a grid
    frame's rows (E3's `stale`, whose source keyframe may be gone by a re-run). They are made above the floor too, from
    keys the age policy thins in a stall. Over the byte cap the derived states go before the certified ones. They keep the keyframe's world save,
    image and vector, with no canonical transfer, since they are never used for votes, imports or joins
    (@engine-architect). Their image bytes count against the kept byte cap.
  - **The first state** (frame 0, or my last import's cut) stays whatever the horizon, the last resort of 2.3, so a
    source may say `None` until it knows (one world save and image). It and the state at the tail are exempt from the
    window, the byte cap and a certified state's slot. The tail told to the source never goes back outside an import:
    a change below it breaks the horizon's promise, is counted (`horizon_seen`), and leaves the tail's state, whose
    vector then fails the base rule. Derived states' bytes are their images'; the world saves aren't counted.
  - **What makes them stale:** a change at f drops the derived states above f and the tail's keyframes in (f, floor)
    (never the tail's own),
    as the end of my own prediction does from its first frame (C4: none is made while my preview covers its frame), and
    a rung-1 replay from `Cv`. An import starts a new first state and drops the derived ones.
  - Tests [V]: `with_a_horizon_below_the_floor_the_ring_keeps_a_thinned_tail_no_rollback_reaches`,
    `in_a_stall_the_trim_keeps_derived_states_and_a_late_push_drops_those_above_it`,
    `the_state_at_or_below_the_horizon_outlives_the_window_and_regressions_are_counted` and
    `no_derived_state_holds_the_author_s_preview`.
- **The re-run of a late entry** (v0.1.3 part (1), P3; the note's 3.1) [V `crates/pe-replica/src/rerun.rs`,
  `replica.rs`]. Opt-in (`with_reruns`, or `with_threaded_reruns` for a job on a thread of its own); without it, and
  with no horizon, a change below the floor stays the protocol fault it was.
  - **Start:** a change at f below the floor and at or above the tail starts a job. The base is the newest state at or
    below f (a ring tail key, a derived state, a swapped-in copy's state, the first state) whose vector is the set's there,
    found by a fold of the frames' entries from the tail (`entries_kept`, below), at most 600 frames and 2 ms an
    advance (`RERUN_FOLD_BUDGET`, checked every 16 frames: row 5's 180 s history spent 5-12 ms a tick folding frames
    read back from the spill), carrying on at the next advance, and kept between jobs. Only a job's start waits. The
    copy is
    built from a keyframe's image with a registry snapshot (pe-physics's `from_image_with`),
    on the job's thread when threaded.
  - **The job** (`RerunJob`) steps every fed entry: 120 frames fed an advance, never more than 240 ahead of its own
    frame (`RERUN_FEED_AHEAD`), so a long backlog read from the entry log on disk doesn't wait in its queue in memory. It keeps a state of its own
    every second: all of the last eight seconds, two for each doubling of the distance beyond that (the ring's rule;
    at most 64 MB of moving bodies there), and one more pinned for the next follow-up (B1, below). The live line thins
    the states a swap hands over in the same way. So a late change is re-run from at most about one and a half times as
    far back as it lies. With the newest eight alone, one older than those went back to the last settled frame, and
    while nothing settled every re-run was longer than the last. A change at or above its
    frame is fed to it. A change below it waits for one
    follow-up job (P6, below): the job is never rewound and never held. (`RerunJob` still restarts from its own
    state when fed a frame it passed, and `set_hold` remains; the replica no longer does either.)
  - **The cap** (2026-12-03, the finality stop at 9 ms a frame): the job reads no frame the live line hasn't stepped.
    Its feed and its present stop at the replica's frame when that trails the present, so its swap's T is at or below
    the live frame (a debug assertion checks every frame fed). A driver may withhold a change at or past the replica's
    frame (the seam allows it: pe-app's coalescer drops one, as the live line steps those frames with it anyway).
    Before the cap the job read up to the present; an entry landing in a frame it had read past a slow live line was
    never reported, the copy lacked it, and every cut holding it was stranded at C1 for good (3 members, one dark
    3-11 s, stepping at 9 ms a frame: two of three stranded, so no cut went final). The invariant is kept at every
    roll-back too (@fable-reviewer's finding): three move the live frame back with no reported change, a final cut
    that differs from the live line re-basing it on the floor (`rebase_on_floor`), a preview's end replaying
    (`advance`) and late modules replaying (`replay_late_modules`). At a roll-back to k below what the job has read,
    the job is treated as told of a change at k: re-fed from k if its copy hasn't stepped k, the job first forgetting
    the sets it was fed at or past k and bringing its present down to k (`Job::rewind_feed`; @neon-reviewer: else it
    steps those sets, a withheld entry missing, and parks a stale swap); else, or for a threaded job, which can't
    forget (its thread may have stepped them and published a swap), the follow-up from k re-runs it, counted as any
    follow-up (`RerunCounts::started` and `done`). A reported change at or above the copy's frame takes the same
    rule. A debug assertion at the end of every advance checks it: what a running job has read and its copy's frame
    are at or below the live frame, or a follow-up at or below it is queued. Tests [V]: `restore.rs`'s
    `a_push_landing_where_the_live_line_hasn_t_stepped_reaches_the_re_run_s_copy`,
    `a_roll_back_below_what_the_job_has_read_keeps_the_cap` (red at b26dba09f: read up to 288, live at 256) and
    `a_roll_back_above_the_copy_s_frame_drops_what_the_job_was_fed_past_it` (red at 667d197c9: the copy at 264, the
    live line at 258).
  - **Under way** (S2 v1.21's `RerunStatus::under_way`; the raise check, 2026-12-03): true while a job runs, a start
    or a follow-up is pending, or a late entry the live line lacks waits for a final cut at or above the swap's T. A
    driver then reports a change at its own frame: pe-app's coalescer raises a held pose to the final cut's frame only
    while this is false, as a copy that read the frame heard only of the raised one and lacked the pose for good
    (red at 6ca0905b6). Tests [V]: `restore.rs`'s
    `a_held_change_raised_to_the_final_cut_s_frame_still_reaches_a_running_copy`, pe-app coalesce.rs's
    `while_a_re_run_is_under_way_a_held_pose_below_the_final_cut_is_let_go_where_it_is`.
  - **Horizon violations** (S2 v1.21's `RerunStatus::horizon_violations`): changes the source reported below the
    tail, each also a protocol fault. pe-app's dark rows and the raise row assert 0 (@engine-architect: a held frame
    let go as it is while a re-run is under way must never land below the tail).
  - **Below what the source keeps in memory** (P2-8's replica side; agreement.md 5's known limit; the 5-minute
    absence, @ticket:primordial-engine/v0-1-3-blocker-after-a-5-minute-absence-finality). A member back from longer
    than `keep_s` dark brings entries stamped below every on-time member's `kept_from`. The history below the floor
    (the fold, the job's feed, a lacked import's frames in `note_lacked`, and L4's dry input) reads each frame's
    entries through one helper, `entries_kept`: the source's memory (`entries_at`), else its entry log on disk
    (`entries_spilled`, S2 v1.15), each such frame counted (`RerunStatus::spill_reads`, S2 v1.24). A frame kept in
    neither is the asker's failure, never an empty frame: the fold starts over, the feed fails the job, and the change
    is lost as before. The live root (`my_root`) reads from the floor up, which for a member back from a long absence
    is below `kept_from`: its check of the frames there and `entries_for` read the log on disk too, and how far the log
    was checked is remembered, so a returner's every call doesn't read it again. A frame the log no longer answers (it
    shed its oldest segment past its byte cap, or broke) lowers that mark and is `Damaged` (rung 2 is due), never a
    wait (@neon-reviewer, H2), on the one-call path and across calls (5.3a) alike. It is a fault of the live history,
    counted once per frame in the live count even when a re-step off it meets the gap, not in the scratch's
    (@neon-reviewer's Low on C). Replays and covered roots read `entries_of_set`, which pe-agree serves from the log
    already.
    Since the tail is held at the absent member's horizon, the on-time members keep the state at their tail for the
    whole absence (exempt from the caps, P2 above) and re-run it from there.
    [V, main c1f16fe54 before this, 4 ms a frame, 3 members, member 2 dark 3-303 s] every fold below `kept_from`
    found no base (`no_base` and faults rising with each backlog chunk, the lost change at 179), the covered cuts
    answered `Damaged` at vote time on both on-time members, and finality stopped for good at 18162 on all three.
  - **A re-run that can't be rooted** (S2 v1.24's `RerunStatus::lost_refused` and `lost_since`; S1 finding 3's
    `lost`). A lost re-run (no base, or a failed job) leaves the live line without that change, and every frame from
    it. `lost_since` names the lowest lost change while nothing runs; `lost` names it whether or not a job runs, until
    the change comes in. [v0.1.4 record: with the vote, such a member refused the covered cuts (`Damaged`) so that
    rung 2 imported a state, and nothing repaired it when the members in that state blocked the quorum.] Since F6
    pe-app repairs it (S1 finding 3, `Sim::catch_up_lost`): it takes a signed image that holds the change, from any
    present member, as a stalled re-run's catch-up does; after three takes nobody served it gives the frame up
    (`Agreement::give_up_hole`), so its pairs read out of sync and pe-diverge repairs it. A loss whose set still
    matches the others' reads out of sync from its signatures alone, and pe-diverge repairs that first. The player
    is told only when the catch-up takes over 3 s; alone, once, that the action is lost.
  - **Roots:** while a late entry waits below the floor, the line whose vector is a covered cut's set roots it: the
    live line first (a cut proposed before the entry came), then the copy at that frame, else `Pending`. A cut only
    the copy holds goes final from the swap's state (P4, below). An import or a rung-1 replay cancels the job.
  - **Threaded:** the live thread only queues (feeds, wanted cuts, the present, the hold) and reads (frame, roots,
    `Missed`); it never waits on a step. The thread runs the app's `on_start` hook first (pe-replica has no OS
    code): on Linux the app gives it a little less of the processor there than the game's own threads. On Windows it keeps their
    priority, since a lower one gets nothing on a full machine: a newcomer's first re-run never ended, so nothing settled for
    anybody, and the game stood still for 2.5 s at a time. A replica's dropped job isn't joined (M2 A4, @engine-architect's
    (c)): its thread ends its step, frees the copy and exits by itself, so neither lands on the live thread (row 5's
    180 s swap tick spent 9.5 ms in that join, 8 ms of it freeing the copy). Each still holds a whole copy until it
    exits, so at most `MAX_DETACHED` (2) are outstanding: a drop that would make a third joins the oldest first. The
    replica's teardown joins them all, so no job thread outlives the session. A `ThreadedJob` without a `Reaper`
    joins on drop, as before. Tests [V], `restore.rs`: a drop returns before its slow job is freed (red: joined);
    three quick drops keep at most 2 outstanding (red: 3); a teardown holds no job thread (red: one held).
  - Not yet: the catch-up fallback (P5), scripts in the copy (P4b; it has no runner, so a scripted world's job fails
    and the change counts the fault), and the job's frames a second in a report (test 8).
  - Tests [V]: `tests/rerun.rs` (the job against an oracle, roots by vector, restarts, `Missed`, the hold), and
    `restore.rs`'s `a_late_push_below_the_floor_is_re_run_to_the_oracle_s_state`,
    `a_late_push_below_the_running_job_s_base_starts_a_new_job`,
    `a_covered_cut_is_rooted_by_the_line_whose_vector_it_has`,
    `a_threaded_re_run_reaches_the_oracle_s_state_and_stops_with_its_replica` and
    `without_a_horizon_a_late_push_below_the_floor_is_still_a_fault`.
- **The swap** (v0.1.3 part (1), P4; the note's 3.2, @engine-architect's local re-base) [V `replica.rs`, `rerun.rs`;
  pe-physics's `restore_transfer`]. Opt-in (`with_swaps(w)`, on top of `with_reruns`).
  - **Park:** the job stops at the first cut-grid frame T within w frames of the present and hands over a `Swap`: the
    copy's world save, its canonical transfer, its vector and root at T, its vector and root at each grid frame it
    passed (the newest 4096), and its change records.
  - **Install:** the world save restored, and the transfer restored in place through its own slots (`restore_transfer`:
    the epoch, the registry and every image saved before still hold). C3: my root at T, taken from the installed
    state, must be the copy's; otherwise the backup goes back, a fault is counted and no new job starts (it would repeat
    it). A swap the floor reached (the floor at or above T) is stale, and a new job starts. On success the ring's keyframe at T is the installed state with the copy's vector, the history after T goes, T gets a
    held snapshot, and `rerun_floor` is T: no rollback goes below T, and the live line re-steps T..present on the next
    advance (at most w + 1 frames). [V desktop, 500 balls: `restore_transfer` 0.763 ms, `restore_image` 0.712 ms.]
  - **A swap ahead of the live line** (A1, 2026-12-03; the told row's member 1 at 4 ms a frame,
    @ticket:primordial-engine/v0-1-3-a-member-returning-from-40-s-dark-freezes): a swap is installed only at or below
    the live frame, the cap's contract. The live line can be below a parked swap's T after a roll-back (a change below
    the floor re-steps the live line from the floor), and during a replay: the swap then waits, parked, until the live
    line has stepped to T. Before this it was taken at once and answered stale, and the new job re-ran every late entry
    from the lowest: the told row's member 1 parked at 2700 with its live line at 2664, twice, each time re-stepping
    2,700 frames from frame 6, and agreement, which needed its vote, stopped. While it waits, a change at or above T
    rewinds the job's feed and one below T queues the follow-up, as for any running job. What bounds the wait: the live
    line's re-step from its roll-back floor to T between changes. A member whose live line is pinned below T by changes
    arriving faster than that re-step waits as long as they keep coming (no worse than the chain of restarts it
    replaces). The floor can't pass a waiting T: it moves only by a final cut, whose root needs the live line at its
    frame, and the swap waits only while T is above the live frame (or a replay runs, which a rung-1 replay ends by
    cancelling the job). Only a threaded job's swap published between two advances can be passed in that gap; it is
    stale as before A1, and A1 doesn't lengthen that gap. The waits are counted (S2 v1.23's `RerunStatus::parked_waits`, and `parked_wait_max`, the longest in
    live present frames, the running one included); pe-app's cliff rows print them and the 4 ms row bounds them. The
    take checks the swap's frame against the live frame again (`Job::take_swap_at_or_below`): a threaded job's thread
    can publish a swap above the live line after the check, and the threaded job checks and takes under its outbox
    lock, so that swap stays parked (@neon-reviewer's Low 3; before, it was taken, answered stale, and the job
    restarted from the lowest late entry). Tests [V]:
    `restore.rs`'s `a_swap_parked_above_the_live_line_is_not_installed_while_the_line_stays_below_it` (the control:
    further changes below the floor keep the live line below T; red on main: installed stale, a second job) and
    `a_swap_parked_above_a_rolled_back_live_line_is_installed_once_the_line_reaches_it` (red on main: two jobs, one
    stale install).
  - **Votes after the swap:** a cut at or above T that holds the late entries re-steps from T's held state when its
    set's vector at T is the held state's (C1); one below T is the copy's root at its frame when the copy's vector there
    is the cut's (C2); one at or above T without them is `Pending`, as no such line runs any more.
  - **Back-to-back swaps (the v0.1.4 point release):** a swap leaves its own T out of the frames it passed (a cut at T
    roots from T's held state, C1). A later swap replaces that state as the base, and `release` drops it, so the later
    swap carries the earlier T's vector and root into the passed frames (`install`; the later copy's own record of that
    frame wins), and a cut at the earlier T still roots from the swap's line (C2), not `Damaged`. Test [V]:
    `restore.rs`'s `a_cut_at_an_earlier_swap_s_t_going_final_after_a_later_swap_agrees` (red: `Damaged`). The passed
    frames' cap (`PASSED_KEPT`) drops the oldest first, so a long run of passed frames can drop the carried T again.
    The gap (the re-run threading item, (ii)): when the later job starts above the earlier T, the cut-grid frames
    between that T and the later job's base are in neither swap's passed frames. A cut there takes the ordinary path,
    whose re-step needs a state to start from; with the earlier T's held state released, it went back below T, over
    budget each tick, until the cuts stranded (`NotReady`) and a run of them went to rung 2 [V, the point release's row,
    retried 200 advances]. So `install` keeps the replaced T's held state while its gap can still go final
    (`rerun_bases`, kept by `release`), dropped once the floor reaches the later job's base (by `release`, whichever
    path moved the floor), and all at `end_swap` and `cancel_rerun`. It roots the gap two ways. T1's own cut, rooted
    from the carried record, puts that state at the floor (`finalize_rerun`), and the cuts above take the ordinary path
    from the floor's key. A gap cut asked first (a vote, or finality skipping T1's cut) roots from it by C2'
    (`root_in_gap`), with C1's base check: only when the state's vector, folded on with the cut's own entries to its
    frame, is the cut's set; otherwise it strands as before, never a root from a state holding what the cut leaves
    out. Each C2' re-step starts from the gap's cursor (the newest state C2' stepped to there, which only moves up) or
    T1, so a run of cuts costs about the gap once (@engine-architect's condition). A C2' vote whose snapshot `release`
    thinned is re-stepped once when its cut goes final, as C1's are (`finalize`), not sent to rung 2. Tests [V]: the
    same row (every cut from T1 to T2 `Agreed`),
    `the_cuts_in_a_long_gap_between_swaps_root_from_the_earlier_t_once_over` (a 152-frame gap, 19 cuts, 32 frames
    re-stepped; T1's state let go once the floor passes the later base, before T2's cut; red, no prune in `release`:
    still held), `a_chain_of_three_swaps_roots_every_cut_from_t1_to_t3`,
    `a_gap_cut_going_final_with_t1_s_cut_skipped_agrees` (red, no C2': `NotReady` x6),
    `a_gap_cut_whose_set_at_t1_differs_never_roots_from_t1_s_state` (a cut leaving out one chain's entry at frame 150,
    below T1 at 152: `NotReady`, the base declined; red, no base check: `Diverged`) and
    `votes_across_a_long_gap_then_its_cuts_going_final_with_t1_s_skipped_agree` (18 votes by C2', 136 frames
    re-stepped over the 152-frame gap, then the thinned votes' cuts final `Agreed`; reds: recovery only at or above T,
    not `Agreed`; no cursor, over the bound).
  - **Stranded cuts (the backstop):** a cut that holds the late entries and can't root from the swap's line (at or
    above T, its set at T isn't the held state's vector, or T's held state is gone (C1); below T, the copy didn't pass
    its frame with its set's vector (C2)) is stranded while nothing runs that could change that (no job, no pending
    re-run, no follow-up, the fold's mark at the floor). One such cut is normal: agreement asks for one candidate at a
    time for a whole view (0.4 s at best, seconds on slow links), and a cut built before its proposer held an entry
    this member holds below T names a smaller set; a later one roots. A hang strands every view's candidate, each at
    a new frame. So the stranded cuts form a run, which a covered cut rooting (or anything starting to run) ends; once
    a run holds 3 distinct cuts and its oldest is 10 cut intervals (about 1 s) old, the run is counted once and each
    of its cuts answers `Damaged`, so rung 2 repairs it (a counted cut stays `Damaged` until then). What can still
    change a cut is asked of that cut (C(2), 2026-12-03, @fable-reviewer): a running job only if its base is at or
    below the cut's frame (a copy from above it never passes it), a pending start or a follow-up only if its change is
    at or below it, the fold's mark at the floor only while the fold can still reach the floor (a fold past an unmarked
    floor is wound back to the newest mark at or below it, as the swap winds it back for handed-over states). Before
    this a chain of short follow-ups above the cut, each swapping a few frames after the last, kept the run from ever
    aging. A covered cut whose floor has no live key and no held vector is stranded too: nothing that runs brings a
    floor's state back. And a swap keeps the run's first-seen frames, so a cut that stays unrootable across back-to-back
    swaps still ages. Test [V]: `restore.rs`'s `a_cut_over_a_floor_with_no_state_is_counted_stranded_not_pending_for_good`
    (C(1) off by a test knob, agreement re-proposing the waiting height in new views: counted and `Damaged`; on main
    final stops at 5176 with the present at 7400, stranded 0). Before this such
    cuts stayed `Pending` for good, and the final frame stopped with no fault and no repair (the cliff's 40 s row).
    The runs are counted (`stranded`), and so is each restart of the held set's fold at the tail from the tail's own
    state with no mark there while T stands (`fold_fallback_after_swap`, the case the fold's mark rule leaves open).
    Both reach S2 v1.19's `RerunStatus` (`stranded`, `fold_fallbacks`) and pe-app's stats line, and each nonzero one
    is a bug to report. A stranded cut leaves the run once a final cut at or above its frame passes it. The known
    limit: when agreement proposes the same cut again (a split's re-propose, a reconfiguration's E, the cap), a hang
    never grows a run, so the backstop never repairs it. Such a cut, stranded about 4 s (40 cut intervals) with the
    run still short, is counted once (`stranded_alone`, S2 v1.20's `RerunStatus`), never acted on. A
    nonzero count is to look at, not proof of a bug: a view can last about 10 s on a very bad link, so one normal candidate can reach it.
  - **Finalize:** at or above T the floor moves as usual, the first difference looked for over [T, at) only (below T
    both lines stepped the same entries; the swap replaced the state). Below T it moves without a state, and `Cv` stays
    at the last agreed cut whose state is held. The keys of the line without the late entries in [old floor, T) go.
    Once the floor reaches T, the re-run's state clears.
  - **A roll-back below T** (glue item, fault 1, 2026-12-05; pe-app's dark row with every member reading cuts out 32
    entries a tick, the returner's h87; reached on main in unit rows). While a swap stands and the floor is below T, the
    live line at and above T is the swap's, until something rolls it back below T: a cut below T made before the late
    entries came, going final after the swap, finds the live history different and re-bases the live line on its own
    state (`rebase_on_floor`), which lacks them; or the ring's trim drops T's keyframe as the live line moves on, and a
    late entry just above T rolls back to the keyframe below it (@neon-reviewer). Fix (i) had `roll_back` mark that
    (`rerun_live_rebased`), and the floor's next move onto a held state at or above T re-based the live line there
    whether or not [T, at) showed a difference; before it, a floor at T moved onto T's held state with an empty range,
    the live keys above it were left stepped without the late entries, and the next cut rooted from them `Diverged` (the
    copy's passed root was right). The live line no longer goes below a standing T ((ii), 2026-12-05), and that re-base
    went later; the mark, which nothing read any more, went with the roll-back ticket (2026-12-18). T's key is pinned from the
    install on (`pin_floor`: the floor, `Cv`, and a standing T above the floor; a back-to-back swap moves the pin,
    `cancel_rerun` drops it), so the trim never drops it and a late entry just above T rolls back to T. And a re-base
    below T rolls nothing back: a difference below the floor changes nothing at or above T, whose line stepped what the
    source holds. It drops the old line's keys and live roots in (floor, T), which were stepped from a history holding
    an entry the floor's cut leaves out (a later cut there re-steps from the floor's cut-exact key), and counts [floor,
    T) as a difference at a finalize from then on (`kept_line`; a vote's or a frame signature's set root still asks the
    ids alone, so at or above T it takes the live root): its stepped ids match a lacking cut's there while the state
    doesn't, so a second lacking cut below T re-bases too (`RerunCounts::kept_rebases` counts these re-bases). A re-base
    whose only difference is that span fixes the records in [g, floor) as before, and keeps the live outcomes
    from the floor up. The records in [g, floor) then describe the cut's history while the live state follows the swap's
    line, which holds the left-out entry: the held-over rule's normal state. The next cut that includes the entry goes
    final from the swap's line (below T from the copy's root, at or above it from T's held state) with no job, and gives
    the span the swap's records back as a replay's: its change and activation records, kept from the install (the view
    consumed them there), and the signature records the re-bases took out (`restore_kept`, (A) on the held-over item;
    `RerunCounts::kept_restores`). A later swap whose lowest late entry falls inside the span shortens it to end there
    (its own install noted the rest). The re-base's own change report (S3 reports one at g; the unit source doesn't)
    still rolls the live line back to T and re-steps it to the present, the same state: a report names only its lowest
    frame, so it can't tell a real change at or above T in the same report from the re-base's. That is one roll-back to
    T per re-base, where before there was one to the floor and a second job. The late entries no longer vanish from the
    live line until the floor reaches T, and the re-base starts no job. Every other roll-back already clamps at T
    (`rollback_floor`); `abandon_replay` runs after `replay_to` cancelled the re-run (`replay_to` went in F6's cut
    retirement, 2026-12-17). A debug build trips on a roll-back
    below a pinned T (`Ring::truncate_after`), the pin being a tripwire, not a lock, in release.
    `RerunCounts::live_rebased` counts a roll-back below a standing T, onto a key outside every replaced interval, so a
    backstop firing in a session shows (the test hook `with_rebase_below_t`, which unpinned T, had no rows left and went
    with the mark). (F6's cut retirement, 2026-12-17: the excuse a finalize's re-base armed
    for its own change report, `excused` and `RerunCounts::excuse_lapsed`, went with `finalize`; nothing had armed one
    since the M2 switch, 235e007e6.)
  - **A cut a running copy rooted** (C(1), 2026-12-03; the told row's member 1 at 4 ms, whose floor went to 3324 with no
    state and stayed there): my root at a cut can come from a follow-up's copy that no swap has handed over yet
    (`rerun_roots`), at or above T or below it, when a late entry landed below T after the swap. Such a cut waits
    (`Finalized::NotReady`, counted in `final_waits`) for that job's swap, as a cut does before the first swap: the swap's
    T is past the copy's frame, so the cut then goes final below T from that copy's root and vector (`rerun_passed`).
    Finalized at once, it took the floor's vector from the last swap's copy below T, which lacks the late entry, and at
    or above T it moved the floor with no state, no vector and, past the clear at or above T, no re-run left to give
    one. So a floor with no state exists only below a standing T, which no roll-back goes below; debug assertions check
    it at every such finalize. It waits only on a run that can still pass the cut (a job based at or below it, a
    pending start or follow-up whose change is at or below it, the same test as the backstop's); with none, the swap
    that would hand its root over never comes and the cut answers `Damaged` (rung 2). A
    root from T's held state whose snapshot `release` let go is re-stepped from T once. Test [V]: `restore.rs`'s
    `a_cut_a_follow_up_s_copy_rooted_goes_final_only_after_its_swap` (a push stamped just above the floor landing after
    the first swap, one more landing above the stateless floor after a waiting cut went final; asked one cut at a
    time, pipelined, and in new views; red on main: with one cut asked the live line silently lacks the second push,
    and at a floor of 3000 final stops at 3960 with the present at 7400, stranded 0). (F6's cut retirement,
    2026-12-17: `Finalized` went with `finalize`; no final cut is passed since F6.)
  - **Records** (S5 v1.13): the copy's records from the lowest late entry up to T reach the next view, those below the
    final frame views carried marked `corrected`. With swaps on, an entry a final cut left out and nothing voided is
    held over, never `Dropped { Late }` (pe-api re-sends its own `Late` voids, which would do the action twice): it is
    `Dropped` once S3 voids it and forgotten once a final cut includes it. A cut that includes one I stepped (the
    author's case, which no source change reports, as the entry never left my source) starts its re-run, unless the
    swap's line already holds it ((A) on the held-over item; pe-app's join-wait row in debug re-ran ~4,900 frames from
    frame 6 for 4,096 such entries before it). While a swap stands and the live line is still its line (not rolled back
    below T), a cut below T roots from the copy (C2) when the copy's vector names its heads where it passed the cut's
    frame, and a cut at or above T roots from T's held state (C1) when, with no job running or waiting, that state
    holds every such entry it includes; below T nothing is decided while a job runs or waits. Both only where the
    records there are the swap's line's: an install since the last ordinary re-base (one with no swap kept) noted
    records from at or below the lowest such entry. An ordinary re-base gives its span the lacking cut's outcomes, and a
    later late entry's install notes from that entry up only, so below it they would stay (@fable-reviewer's records
    gap, a unit row). If that line can't root the cut, or the records aren't its, the job starts as before.
    `RerunCounts::held_in_swap` counts such cuts, once each as they go final. Effects, hits
    and activation records come only from live steps at or above T, so the swap publishes none below the final frame
    [I: by construction; the swap test asserts it, but its pit has no hits near the swap].
  - **Rung 1:** `Cv`'s held state predates the swap and lacks the late entries, which are stamped below the old floor,
    so below `Cv`. While `Cv` is below T and above the lowest late entry, `replay_to` answers `NotKept` before restoring
    anything, and the ladder goes on to rung 2 (replaying from `Cv` gave the line without them). It also refuses a cut
    in that span that lacks them, where `Cv` would serve: conservative. (`replay_to` went in F6's cut retirement,
    2026-12-17.)
  - **Park above the floor:** the job parks only at a grid frame above the live floor, which the live thread sends with
    the present (`set_swap_floor`), and the install refuses a T at or below it: a swap below the floor is stale, and
    with finality close to the present every job parked within the window alone landed there. Not at the floor either
    (glue item, fault 3, 2026-12-05; pe-app's loaded-machine dark row with every member reading cuts out 32 entries a
    tick, reached on main in a unit row): the install writes T's key from the copy's state, which holds what the source
    holds, my own held-over entries included, while the floor's key must stay exact for its cut, the base of every root
    above it and of rung 1 (final sets only grow, so a cut-exact floor is a base for every later cut). A swap at the
    floor replaced it: a later cut that still left those entries out was rooted from it, `Diverged` where the fold's
    mark at the floor agreed with the key (the live path) and `Pending` for good where it didn't. With the present
    waiting at the floor the job waits too; the swap comes at the first grid frame above it once the present moves on.
    While a late entry waits, a guard covers a floor state wrong for any reason: a covered cut whose head on some chain
    (a chain it doesn't name counting as 0: a final cut never drops a chain its parent names) is below the floor key's
    vector goes to rung 2 (`Damaged`, counted in `RerunCounts::floor_past_cut`), ahead of the live-or-held choice. A cut
    that holds a late entry and leaves out my own held-over one matches neither line, and waits as any held-over case
    does.
  - **Scripts in the copy** (P4b) [V `logic.rs`]: the seed carries a fork of the live runner
    (`ScriptRunner::fork_runner`; pe-logic's `LogicRunner::fork`, one module library shared, its own per-frame state),
    and the job's thread gets the runner's stack (`stack_size`). A runner that can't fork gives no copy, and the job
    fails as before. Before each scratch step the copy checks that it holds the module of every script active in the
    frame (a version runs from the frame after its activation). One it lacks is waited for on the job's thread
    (`wait_loaded`, the job's stop flag cancelling it); a copy stepped on the live thread never waits, and only takes
    the modules already loaded. A wait that ends without the module leaves the frame unstepped, and the job fails.
    Held start's module replay still stops at T, as at the floor: votes at or above T check T's state.
  - **Held over, bounded** (L1): a held-over entry whose frame S3 no longer keeps, or the oldest past 4096, reads
    `Unknown` at the next final cut, counted (`held_over_unknown`); these are first verdicts, not corrections.
  - **Activation records** (P4b): the copy keeps its activation records with its change records, and the install
    publishes them for [lowest late entry, T) as a replay's: each frame's supersede what views carried for it, and the
    keys the copy didn't produce there are retracted (S5 v1.8). With swaps on, the keys views carried are kept down to
    the history's tail for that. pe-app's attester keeps watching a counted attestation while its commit is pending,
    and posts it again if a correction leaves it uncounted.
  - **Not yet:** pe-api's told activations take the superseding record (pe-api's side, with its `corrected` flag).
  - Tests [V]: `restore.rs`'s `the_job_parks_at_or_above_the_floor_when_finality_is_near_the_present`,
    `a_held_over_push_below_s3_s_kept_frames_reads_unknown`,
    `a_swap_installs_the_copy_and_the_live_line_is_the_oracle_s`,
    `the_author_s_push_a_final_cut_left_out_is_held_over_and_applied_never_dropped`,
    `a_held_over_push_s3_voids_reads_dropped_with_its_reason`,
    `a_swap_whose_installed_root_isn_t_the_copy_s_is_refused_and_the_live_line_is_unchanged` and
    `rung_1_at_a_cut_holding_a_late_entry_below_cv_is_refused_for_rung_2`; `rerun.rs`'s
    `the_job_parks_at_the_swap_frame_and_hands_over_its_state`; `logic.rs`'s
    `a_re_run_in_a_world_with_scripts_fails_cleanly_while_the_runner_can_t_fork`,
    `a_re_run_in_a_world_with_scripts_runs_them_in_the_copy_and_is_swapped_in`,
    `an_inline_copy_whose_runner_lacks_a_module_fails_cleanly` and
    `a_threaded_copy_waits_for_a_module_and_then_is_swapped_in`,
    `a_threaded_copy_waits_at_an_activation_inside_its_span` and
    `a_late_code_commit_re_run_in_brings_its_activation_record`; pe-physics's
    `a_transfer_restores_in_place_through_its_own_slots_while_the_live_registry_differs` and
    `a_transfer_with_other_settings_is_refused_in_place_and_changes_nothing`; pe-render's
    `a_correction_below_the_final_frame_is_never_told`.
- **Never rewound, one follow-up** (v0.1.3 part (1), P6; the user's direction) [V `replica.rs`].
  - **No rewind:** a change below a running job's frame never restarts or replaces it. The lowest such change waits,
    and when the job ends (swapped in, stale, or parked with swaps off) one follow-up job starts from it, covering every
    change that came meanwhile. A job never waits behind the horizon either: the hold is gone, since a member that stays
    late would hold the swap off for good.
  - **Votes passed on:** each new job's start clears the wanted cuts and their vectors, so cuts the first job couldn't
    match are wanted from the follow-up.
  - **One physics world stands by for the next copy** (`replica/spare.rs`): the last copy's, or after a swap the live one
    it took the place of. The next copy takes it to its base as a rollback does, so what rested since costs nothing. Before a
    world stands by, 32 of its resting bodies are compared with their saved images, going round: a write that marked
    nothing would otherwise pass from copy to copy into the live line. A wrong one is a fault (`resting_wrong`), and the
    world is freed [V `a_world_with_a_wrong_resting_body_never_stands_by`]. The check of masked rollbacks builds its own worlds and never takes this one.
  - **Saved states handed over:** the swap carries the copy's own saved states below T, each with the registry of the
    copy that wrote its image (each copy's physics has its own). They become bases (`rerun_states`, the newest 16 and the pinned one, B1), and
    the swap winds the base fold back below them, so it marks them. The follow-up then starts near its change, not
    below the previous job's late entries, which the live states there lack. The seed takes the state at k whose vector
    is the set's (a swapped-in copy's and the live line's can share a frame on different lines).
  - **The follow-up's base** (B1, 2026-12-03; the told row's chain, every follow-up from frame 6): a backlog relayed
    oldest first arrives behind a copy that outruns it (8 frames an advance against the arrival edge's 2 there), so the
    rest of it waits for a follow-up whose change is near the edge, while the copy keeps only its newest 8 states. The
    copy now pins its newest state at or below the queued follow-up's change, or, with none queued, at or below the
    source's horizon (the arrival edge: 406 of the told row's 407 changes landed at it), and keeps it whatever the
    window (`Job::pin`); the swap hands it over and keeps it among `rerun_states` while that follow-up waits. The copy
    then keeps its fed entries from the pinned state on: at most the job's span, which the source holds for the same
    span anyway (with the horizon held still by a silent member, that is the whole job's). A
    heuristic, not an invariant: the replica keeps the largest horizon it was given, a source can report a change below
    it above the tail (uncounted; `horizon_violations` counts only those below the tail), and a later change can land
    below a queued follow-up's. A follow-up that starts below its pinned state, or with none, is the base search's
    fallback (S2 v1.23's `RerunStatus::followup_unpinned`, with `followups` and `followup_frames`, the frames they
    re-stepped). Tests [V]: `restore.rs`'s `a_follow_up_behind_a_copy_that_outran_the_backlog_starts_near_its_change`
    (the follow-up at 528 from 480; red on main: from 72) and
    `a_change_far_below_the_pinned_state_falls_back_to_the_base_search_counted`.
  - **Back-to-back swaps:** a new swap replaces the earlier T (whose held state is then released), drops the covered
    cuts' vectors so they fold again to the new T, and keeps the copies' passed roots below it, the newest winning.
  - **A cut's set** folds from the newest of the fold's marks at or below the floor that holds nothing past the cut's
    heads, not from the floor's vector: under stamps-alone a later cut can include an entry stamped below the floor
    that the floor's cut left out (it came after that cut went final), and a vector can't take an entry out of frame
    order. Usually that is the floor's own mark.
  - **Ends:** with swaps, a job ends only in its swap. With swaps off, it is dropped only once parked at the live
    present: a threaded job's thread can report itself parked at its base before it takes the feeds that move its
    present (Tier 2's red lamp test, run 46434448756: the job dropped with nothing stepped and the late entry lost).
  - **Unkept frames:** a frame the source no longer keeps (`entries_at` `None`) fails the job, or the base search
    (`no_base`), counted; it is never stepped or folded as an empty frame.
  - **Checked:** the set folded from the mark must end at the cut's heads, chain by chain; otherwise the cut is
    `Pending` and counted (`set_mismatch`, @engine-architect's L1), never rooted from a wrong set. A copy's states
    below the tail are dropped as the tail rises (L2).
  - **Reported** (S2 v1.14, `Advance::corrected_from`): the advance that swaps reports `rolled_back_to` T and `corrected_from`
    the lowest late entry's frame; pe-app drops pe-api's kept snapshots from the lower (@api-eng). Since S2 v1.31 it
    also comes alone, with the live line unchanged, on the advance after a cut on the swap's line went final over a kept
    re-base's span: the span's records are the swap's again from its first frame ((A) on the held-over item). [I] For
    one tick after it, pe-api's latest snapshot is still the replaced line's, until the next view is published.
  - **Bound** [V test]: a member whose every action is L frames late gives chained follow-ups whose spans stay within
    L r / (r - 1) plus the cut grid and the copy's state spacing (a second); r is the job's speed over the live
    line's.
  - Tests [V]: `restore.rs`'s `a_late_push_below_the_running_job_s_base_waits_for_one_follow_up`,
    `the_follow_up_starts_from_the_swapped_copy_s_saved_state`, `a_stale_parked_report_does_not_drop_the_job`,
    `a_cut_whose_folded_set_misses_its_heads_is_pending_and_counted` and
    `a_steadily_late_member_is_re_run_in_chained_follow_ups_never_rewound` (L = 40, r = 4: 23 jobs, every one
    swapped, no restart, spans at most 96 frames, longest unseen action 22 frames, the live line ends at the oracle's
    state).
- **A copy that can't catch up** (v0.1.3 part (1), P5; the design note's 3.3 as @coordinator-opus ruled, option (B)
  with @fable-reviewer's fix) [V `replica.rs`].
  - **The check:** the running job's gap to the live present is sampled every 60 live frames (a second at 60 Hz). Over
    the last five samples (5 s), a copy that gained on the present less than a quarter of the live frames that passed
    ran at most 1.25x real time: a stall, counted once per job (`RerunCounts::catchup_stalls`). Only while its gap is
    above the swap window, where a parked copy waits for a grid frame. The reading follows the latest sample, so a
    passing hitch doesn't mark the whole job, and a restarted copy starts its samples afresh (@engine-architect's L1,
    L2). An absolute speed, not the gap's share: "shrank
    less than 20 % in 5 s" fires on a healthy copy with a long gap (any gap over 25 (r - 1) s; 120 s at 2.3x).
  - **At the cap** (@engine-architect, @fable-reviewer, ruled by @coordinator-opus): the gap stays measured to the real
    present, so a slow live line's lag still shows. A sample taken with the copy within a grid step of the cap (the
    live frame, trailing the present) is never a stall, as the copy can go no faster than the live line there; it is
    counted apart (`RerunCounts::catchup_capped`, S2 v1.21's `RerunStatus::capped`). Test [V]: `restore.rs`'s
    `a_copy_held_at_a_trailing_live_line_is_capped_not_stalled`.
  - **Reported** (S2 v1.16, `Replica::rerun_status`): the running job's age and gap in live frames, whether it
    stalled, and the stalls so far. pe-app's status line says "Late actions: this machine is N s behind applying them
    and isn't catching up" while the reading is a stall (a "Behind by" line, about the shown world, wins), and counts `SimStats::rerun_stalls` and `rerun_age_max_ms`.
    With regions a job may only bring in what other players said of their places some time ago. The shown world lacks no action then,
    so "Behind by" leaves its gap out (`RerunJob::for_places`). Test: `cells.rs`'s `a_re_run_that_only_brings_in_a_place_says_so`.
    A return's job begins where the two sides parted and is stepped up to the present beside the game. What the others did isn't in the shown
    world until then, but this player's own game goes on at the present: the line says "Bringing in what the others did" instead, after a
    "Behind by" that is about their own game (`Sim::watch_lag`), and the notice of a minute's slowness goes by their own game too. After two
    minutes (`slow::BRINGS_IN_S`) both count the job again, since such a return may never end. The counts (`lag_max_ms`, `slow_ms`) always do. Test: `sim.rs`'s `a_return_that_is_brought_in_puts_nobody_behind`.
  - **The catch-up (M2 S1, 3.3's "take the result"; the user's slow-player rulings):** the replica still only
    reports the stall; pe-app acts on it (`Sim::catch_up`). While a job is stalled and no history fetch or world take
    runs, it takes a signed image above the copy's frame (the present less the job's gap), at or below the settled
    frame h (and the live frame), from any present member, as a world taken (agreement starts again from it as it swaps
    in, divergence.md 4.2). Below h this machine holds every entry the signers applied, so none stamped below the
    image's frame arrives after it; an image whose heads leave out an entry held here below its frame is refused. With h not above the copy it fails and backs
    off. A desync's own world take goes first. The image's job
    (`rerun_from_signed`, 14.6) supersedes the stalled one and swaps in. One at a time; a failed one is tried again
    after 10 s if the job is still stalled; counted in `SimStats::catchups` and `catchups_failed`, never told to
    pe-diverge. Before it (v0.1.3 to the F6 switch) the stalled copy kept chasing, and a member steadily late while
    this machine's copy ran near 1x left the job never ending. 3.3's spread re-step goes with the re-sim
    frame-budget item.
  - Tests [V]: `restore.rs`'s `a_copy_that_cannot_catch_up_is_counted_as_a_stall_and_keeps_chasing` (a copy throttled
    to ~1.06x counts one stall and is readable while it runs; unthrottled, none); the trigger's unit test
    `a_stall_is_an_absolute_speed_not_the_gap_s_share` (a 120 s gap at 2.3x and 5.5x is no stall); pe-app's
    `a_stalled_re_run_shows_on_the_status_line_until_it_ends`, and the catch-up's
    `a_re_run_slower_than_real_time_catches_up_through_a_newer_signed_image` (a copy held to 1x stalls, the image's
    job swaps in, and the pair ends in step; red without the trigger: the job is still open at the end).
- **Not built:** compacting pe-physics's geometry registry after a trim, which the old loop did (review P22-12)
  [V: pe-replica never calls `compact_images`].

### 4.2 Re-simulation

- **When it happens:**
  - the source reports that frame f's entries changed (`EntrySource::take_changed_from`: a late entry, a void or a
    reorder);
  - the local member's prediction of its own code commit ended (logic.md 6.2a's option (i); 8.2), and the world model
    asks for its commit frame to be stepped again (`WorldModel::take_replay_from`).

  The replica restores the newest keyframe at or before f, and re-steps to the present with the entries as they now
  are.
- **The floor.** f is never below the floor, nor below the cut of my last import (`base_frame`), whose history the
  replica no longer has (6.2), nor, while a rung-1 replay runs, below the replay's cut frame (`rollback_floor`). A
  change reported below `base_frame` is a protocol fault: counted, and not acted on below it, and nothing panics.
- **Bounded work per call** (S2 v1.1): `set_budget` gives the simulated time one call may step, at least two frames.
  A rollback, a re-simulation or a rung-1 replay that does not fit resumes on the next call, and the results never
  depend on the split [V test `the_budget_never_changes_the_result`]. A root at a cut far above the base is worked on
  across calls within a reserve of each tick (5.3a, v0.1.3); one within `ROOT_INLINE_FRAMES` of it is still re-stepped
  in one call, as is rung 1's check of `Cv` (6.1), which is not budgeted yet (@design-reviewer's Lows on 3d13ff88).
- **In M1, re-simulation is synchronous on the simulation thread.**
  - The render thread never waits. It draws the last published view, and a player's own hands come from tracking.
  - In M1 the depth is about one network delay, 60 to 100 ms: 4 to 6 frames at 60 Hz [I].
  - An entry 2 s late costs 2 s of stepping: 120 frames at 60 Hz, about 60 ms at 500 balls [I, from file 02's bench].
    The cost of a given lateness grows with the tick rate (13).
  - The view counts the deepest rollback and the frames re-simulated (7).
- **In M2, a second copy re-simulates in the background.** **Not built.**
  - A deep re-simulation runs on a copy on a worker thread while the live copy keeps predicting. The copy is swapped
    in when it reaches the present.
  - The live copy's own inputs are entries in the corrected history, so nothing is lost.
  - Q3b's world-line merges need it: up to a minute of simulated time (3,600 frames at 60 Hz).
- **Skipping unchanged systems and islands** is M2's (file 14, 4.2).
- **A frozen place's catch-up** (the user; file 16, 6.7) is M4's.
  - When a player returns to a place nobody had loaded, the replica simulates it again from its saved state, for up
    to one minute after it froze, and never longer. The limit is a world setting, and one of its values is "no
    limit".
  - It takes no player input, so it is deterministic, and its result is agreed like any other state.
  - It runs on the M2 background copy, with a budget, so it never stalls a frame.

### 4.3 The properties the tests check

The tests run the replica over the mock world and the real pe-physics (`crates/pe-replica/tests/replica.rs`), and over
pe-world (`tests/peworld.rs`, `tests/logic.rs`) [V]:

| # | Property | Tests |
|---|---|---|
| P1 | Two replicas fed the same entries have equal roots at every cut frame | `equal_entries_give_equal_roots` |
| P2 | A replica that gets entries late, in any order, ends with the same roots as one that got them on time | `late_entries_roll_back_to_the_same_roots` |
| P3 | Restoring the state at a cut and re-stepping with the final log reproduces the roots | `a_cuts_root_takes_exactly_its_entries`, `rung_one_repairs_a_transient_fault`, `a_vote_resumes_from_the_root_held_at_the_previous_cut`, `a_vote_never_resumes_from_a_held_root_with_other_entries`, `a_vote_never_resumes_from_a_root_held_off_the_grid`, `a_long_stall_holds_logarithmically_many_snapshots` |
| P4 | No rollback goes below the final cut | `finalize_moves_the_floor_and_nothing_below_it_changes`, `a_change_below_the_floor_outside_the_rebased_span_is_still_a_fault` |
| P5 | No input from any member panics a replica; bad input is refused with a reason | **Not built** as a property test (3.1) |
| P6 | The worker count changes nothing | M2 (D2) |
| P7 | The call budget changes nothing (S2 v1.1) | `the_budget_never_changes_the_result` |

**Controls** (plan 4.1): every landing names a red control, a prepared commit that breaks what the landing adds and
fails exactly the named tests, which the integrator runs before the green one (`<notes>`). The
control behind 5.2 and 6.2 is a standing test at the physics level: pe-physics's `tests/digest.rs` imports the whole
transfer, which stays exact for 600 frames, and per-body state into a world built in id order, which must differ
within them [V].

### 4.4 The re-sim frame budget (S2 v1.32; the user's direction of 2026-11-30)

A long rollback re-stepped on the driver's thread holds the present: the shown world freezes, then jumps. The ruled
design (the user's go, 2026-11-30): a rollback predicted to fit within a budget, about half a frame period, stays
inline; a longer one goes to a re-run job's copy on a thread of its own (P3's job, P4's swap), and the live line keeps
stepping the present. An inline rollback that overruns finishes inline. The swap's root check (P4's C3) leaves the
live thread too.

- **The predictor** (R1) [V `crates/pe-replica/src/resim.rs`]: restore + frames x step, two running means (the
  newest sample weighs 1/16) taken with this machine's clock at every restore and every re-step, always on. A cut
  frame crossed adds little, as a re-step doesn't take its root again [V, 2026-12-01, `restore.rs`'s
  `measure_resim_costs_on_the_ball_pit`: at 500 balls, a restore of about 5 ms and about 1.1 ms a frame on the PC,
  the same on the laptop; an inline rollback of 2, 10 and 120 frames 7, 16 and 132 ms]. `set_inline_budget` sets the
  budget; `None`, the default, keeps every rollback inline, and so does a replica whose costs are still unknown.
- **The records** (R4) [V `resim.rs`'s tests]: `resim_report` drains, for a debug display, one `Resim` per inline
  rollback (from the restore until the live line is back where it was, with a yield each time the driver's call ended
  first) and one per re-run job (from its start to its end, a yield each advance it ran), what is under way and how
  far behind the present, each late change reported and how far behind the present it was, and the two means.
  Objects are the awake bodies: the most while an inline one re-stepped, the live world's at a job's start. Every
  rollback of the live line is one: a late change's, a forced one after a preview, a finalize's re-base on the floor
  and a late module's. A rung-1 replay, an import or a swap that replaces the live line ends an open one unfinished.
- **The display** (A1) [V pe-app `resimview.rs`]: pe-app draws the records as a debug overlay under the frame-time
  readout: a summary, the rollbacks, MSPT, the state and the drift. Each part is off by default and switched in
  Settings or with the console's `resim <part> on|off`. It changes nothing the simulation does.
- **The routing** (R2) [V `restore.rs`'s rows, pe-app's `rollbacks_routed_to_the_job_...`]: with re-runs and swaps on
  and a budget set, a change at `f` at or above the floor whose rollback is predicted over the budget, and over what a
  swap costs here (rule (a), below), goes to a re-run job, as one below the floor does: the live line doesn't roll back, and lacks the late entries from `f` until the
  swap. Until then the marker (`deferred`, the lowest such `f`) sends a cut whose entries differ from the live line's
  at or above it to the job: `Pending` with no inline re-step, finalize `NotReady`, then final from the swap, never
  `Diverged`. A cut the live line stepped exactly, or that differs only below it, is the live line's. A roll-back that
  restores a state at or below `f` ends the marker, and a job left with nothing else to bring is dropped. A job that
  fails, finds no base or has its swap refused puts the live line back to `f`, which steps it itself
  (`deferred_put_back`); nothing is lost to rung 2. Not routed: a change below the floor (P3's already), in a replay,
  under my own predicted code, or while a late pose's preview stands (its state only a roll-back takes off the live
  line; ruling (A), 2026-12-09). Those kept inline under a preview are counted by what the live line lacked (hand poses
  only, or other entries) and by budget (over, within), and shown on the display beside the routed count, so a session
  tells "not needed" from "refused" ("over" there means the routing would have deferred it). pe-app sets the budget, half
  a frame period, in sessions only, through one constructor (`Sim::with_session_routing`); its tests keep every
  rollback inline unless a row turns the routing on, as the prediction is the machine's own measured costs.
- **Rollbacks above a preview are counted** (`above_preview`; pe-app's stats `rollbacks_above_preview`): those that
  restore a state above the stamp of an entry a late pose's or move's preview wrote. The entry isn't stepped again with
  them, so nothing the re-step runs names the hand or body the preview wrote, which a masked re-step has to add. pe-app's
  coalescer lets everything it holds go with any change it passes on, from the lowest frame of them all, so a change
  alone makes none; a floor, a module's arrival or the end of my own prediction can. [V `preview.rs`'s
  `a_rollback_above_a_previewed_pose_is_counted_and_its_release_is_not`]
- **Masked rollbacks are checked during play** (`live_check.rs`; pe-app's stats `mask_check`). A masked rollback re-steps
  only the objects its change can have reached. Every 2 s (`mask_check_s`) a copy steps whole, on a thread of its own,
  from the last base (the keyframe at the time floor when the last check began) to the live line's newest keyframe that
  holds no preview, with exactly the entries the live line stepped. The physics hash and the world root must be equal at the frame
  of the next base and at the end.
  - It starts only while no late entry waits for a re-run or its swap. The source keeps its entries from the base up, so
    a base is given up once it is 30 s old, while a check runs too, and when the world gets scripts.
  - A difference turns masked rollbacks off for the replica's life, and a re-run from the proven state at the base
    replaces everything since. No entry changed, so the base rule would still take a wrong state: every state kept above
    the base goes, the derived ones and earlier copies' at once, and at the repair's swap the ring's below T and those a
    job already running handed over. Without re-runs, or once the base is gone for its age, the change is lost, as any
    the replica can't bring in, so its members read it as Desynced.
    Until the repair's swap nothing from the base up is signed or served: each wrong state holds exactly the entries its
    heads name, so nothing else would hold it back.
  - A recheck after a desync that changes this replica's state turns masked rollbacks off too, if one ended above the
    recheck's frame (`corrected`; `corrected_from` is that frame): a desync can come before the next check. It may
    have changed the state for another reason, a lost entry for example, and they go off then too. The replaced line's
    states go after every recheck (14.1), whatever changed them, and with them the check's base above the recheck's frame;
    a check under way from such a base ends as dropped.
  - Each check builds and steps a whole copy of the world, so its cost grows with the world's size. It runs on a thread of
    its own, and only where masked rollbacks are on.
  - A change below the base ends it. The next base is unproven where masked rollbacks came before it (`rebased`): an error
    from before it is found only by the members' signatures.

  Tests [V]: `live_check/tests.rs`.
- **Rule (a): defer only when inline costs more than a swap** (the release swap loop, 2026-12-18; @coordinator-opus's
  ruling with @engine-architect's, @design-reviewer's and @fable-reviewer's conditions) [V `resim.rs`'s rows,
  `restore.rs`'s `defer_rule` rows, pe-app's `under_the_session_s_routing_...`]. Both a deferral and an inline rollback
  cost the driver's thread in one tick: the inline one its restore and re-step, the deferral its swap's install and
  the catch-up re-step from T to where the live line had reached. So a change over the budget defers only when its
  predicted inline cost also exceeds what a swap costs here: per swap, the install's time plus its catch-up frames at
  the step mean; over swaps, the 90th percentile of the newest 16 (the second largest; the largest below 10), so the
  comparison errs toward inline, as the default (no budget) does, and one cheap or pathological swap doesn't move it.
  Before the first swap the budget alone decides, so the first over-budget change defers and its swap is measured. A
  swap's cost counts for 3,600 frames of the present: older ones go, the budget alone decides again, and the next
  change over it is measured anew, so a cost measured high (a burst of expensive swaps, a world since trimmed) doesn't
  keep cheaper changes inline for good; one measured low corrects itself, as more changes defer and their swaps are
  measured. While everything stays inline, the age-out brings about one re-measure swap a minute.
  The lowering below T (14.3) goes by the same test (`Resims::lowers`): its whole cost, the rebuild (its own running
  mean here; it costs more than an ordinary restore) plus re-stepping from k to where the live line had reached
  (36-54 frames in the rows: mostly the change's own lateness), against the budget and a swap's cost. With the routing
  off it always goes ahead, as every other roll-back is inline then; refused, the change re-runs and swaps as before
  the swap loop's fix, counted (`lowered_over_swap`). [V `restore.rs`'s
  `a_stream_of_late_pushes_below_a_standing_t_ends_its_line_within_two_seconds`: 10 s of pushes 10-15 frames late
  against a T 4 frames behind, a 20 ms swap; the line ends within 2 s; with no lowering it swaps 6-10 times a second to
  the end.] The limit, per event: a member steadily later than what costs less inline than a swap here keeps a line
  standing while that lasts (tail and agreed state held, previews off), above T by deferral and below it by re-run; a
  bound on how long a line may stand is a follow-up, after a measurement. The changes kept inline by it, and the swap cost in force, are counted (`kept_by_swap_cost`,
  `swap_cost_ns`; pe-app's stats `kept_by_swap_cost`, `swap_cost_us`). Without it (s1runs
  fz-natural3-20261218T150728Z) a 6-frame re-step at ~1,500 shapes predicted over the half-frame budget, so most late
  hand poses deferred, each into a 20-40 ms swap: 944 of the laptop's late changes and 1,902 of the PC's.
- **The swap of such a job is that roll-back done elsewhere** ((b), @engine-architect, @fable-reviewer) [V
  `restore.rs`'s rows against a never-deferring replica]. The job records the ids it applies at each frame, and the
  swap carries them. At the install, after C3, `d` is the first frame from the floor (or the job's base, if higher) up
  to T where the copy's ids differ from the live line's: a deferred change's frame, or that of a change reported below
  a standing T, which the live line only rolled back to T. A copy whose ids have a gap there can't say, and its swap is
  refused (`swap_stepped_gap`; nothing is replaced). From `d` the copy's ids replace the live ones up to T, and what
  the live line kept strictly inside (d, T) goes, being the old line's: its keys (unpinned first), live roots, live
  transfers, signature heads and root work. What it kept at `d` stays: the key, live root and transfer there are the
  state before `d`'s entries apply, the same on both lines. The live history is then what an inline roll-back to `d`
  would have left, and the marker ends. A cut in (d, T) that the live line now steps exactly, with no late entry below
  the floor in play, takes the copy's root at its frame (`rerun_passed`, its vector checked), not a re-step from `d`.
  While the standing swap and every swap under it brought entries at or above the floor only (`swap_exact`), a cut at
  or above T that the floor's vectors don't sort takes the ordinary path, which the replaced history makes sound,
  rather than C1. The cost: a cut in (d, T) that leaves the late entry out re-steps from `d` or below, as after an
  inline roll-back.
- **Not built: C3 off the live thread (R3).** At 500 balls a root is ~3.8 ms of physics rows, ~3.4 ms writing them and
  ~0.35 ms of hashing [V, `measure_resim_costs` part (4), 2026-12-09], so moving the hash alone saves nothing, and the
  swap's check stays on the live thread (ruling, 2026-12-09). Each swap's time there is recorded (`ResimReport::swaps`;
  pe-app's display shows the last minute's, its stats and per-second trace the count and the longest), as the trigger
  for moving rows, write and root off it: a swap over 11.1 ms more than once a minute in a real session
  (@ticket:primordial-engine/re-sim-swap-check-rows-write-and-root-off-the-li).

### 4.5 A part of the world

With regions a replica has a part of the world (world-model.md 3.5a). It is this replica on a smaller world, with four
additions (`crate::replica::cells`). With the whole world here none of them runs, and a step looks at one flag.

- **What arrives does so as of a frame F** (`Arrival`): cells, or single groups that somebody told of, with whole groups and
  units, what is above them and what they lean on. It is kept as long as a state older than F is, and **every step of F puts it
  in first,** and the live line then saves its state for F again. So a state from before F lacks it, that of F and later ones
  have it, and stepping again from any comes to the same. An arrival for a frame that was stepped goes back to it, or is stepped
  beside the live history where that is too far. One that is taken back goes back to the frame before.
- **What goes is taken out of the present alone.** A roll-back to a state that still has it keeps it to the end and lets it go
  again there. Holding more than is wanted changes nothing, as long as every machine gets all entries.
- **Both are forgotten below the oldest state that something may still be stepped from:** the kept ones, the tail, a running
  job, a copy that steps on another thread. The world's first state, which is kept for good, isn't one of them once the source was
  told of a later tail. It then counts as one that lacks something
  (`Vector::came`), so nothing starts from it [V: `whoever_walks_has_every_place_they_come_to`,
  `nothing_is_forgotten_that_a_copy_still_steps_past`].
- **The tail stays at the last settled frame** while the world goes by places (`Replica::states_as`): that all actions of a frame are
  here says nothing of what others tell of it, which may still come or change until it has settled. The state one frame before counts,
  since what is taken back begins there [V: `what_is_told_too_late_never_counts_as_got`].
- **And at the frame from which on somebody who had been away is heard again,** until all are one again, but no more than ten minutes back (`heard_again_from`). Everybody settles without them
  until then, and what they do goes in at once. An action of theirs may come long after its frame has settled, since they learn only by and by what concerns this player: 40 s in the small game, where ten seconds were kept and a player lost their world. From before the tail it
  was lost, and this player went over to the others' world, with nothing wrong in theirs.
- **What can't be stepped all the same** is lost, as a late entry is: the word doesn't count as got, this machine states nothing from
  there on, and whoever joined starts anew (`Replica::lacks_from_before`). A word about a frame before this machine's world began,
  or one that has settled, is no loss. A word about an edit that nobody here knows any more, since its frame is that old, doesn't
  wait for it but is lost too [V: the same test]. What is told once more of a frame of which nothing heard is kept any more is passed
  over: it is in the running hash already [V: `what_is_told_again_after_it_settled_counts_once`]. Should it be another word than
  before, which takes a fault, the two hashes differ from then on and nothing settles, but nobody starts anew for it. Whoever is somewhere already goes over to the others' world (divergence.md 4.5q).
- **After each physics step** every box that a moving body searched is looked up on the map. If that place is missing and
  nobody else is present there to tell of it (world-model.md 3.5b; `Here::around_but`), the body is open from this frame, and so is whatever it may have acted on
  (`PhysicsWorld::joined_to`), in this step and every later one. A look by something that nothing moves opens nothing.
- **Every state is kept by group,** the only form a part can be taken out of.

**What is here already and no guess stays** when an arrival comes, since it is the same. One that `replaces` takes the place of
everything in its cells, right or wrong, with whatever hangs on that: for a cell that turned out to differ from the others'. What
is left of a group that was cut so is open. Something fixed that is as it was stays all the same: everything else stands on it.

**An arrival has to be from before any entry that may still come.** One from before it isn't in it, and stepping again from there
can't bring it in.

**A kept state knows what it was stepped with, besides the entries:** what came in, what was taken back, somebody's end, who is silent.
All of that goes through `go_back_to`, which counts it from its frame on, and a state carries a sum over what its history has of it
(`Vector::came`). One without something that counts from before its frame is no state to start from, though its entries are all right:
a re-run that began at one would lose again what came in.

**A place where nobody was** (`ReplicaImpl::stood_still`, `crate::replica::stood`) stood still from the frame E its last player left
to the frame `wakes` from which somebody's signed presence takes it in. Its state goes on as an arrival of `wakes`:
- All times in its rows move along by what it stood still, and what an admin's `Clear` took meanwhile goes (`World::woken`).
- **At most a minute of what was missed is caught up,** before `wakes`, by the cell alone: with the members, settings and
  scripts as of `wakes`, and without anybody's actions. The caller may give less, and none for a player who jumps ahead.
- Its neighbours aren't looked at, whatever is here, and nothing is a guess because of them. So whoever does it gets the same.
- **A group gets its minute once,** with the first of its cells that wakes, by the presences, or the one with the lowest key. In
  another cell's minute it stands there immovable and doesn't come out of it (`elsewhere`, which the caller names).
- **What it then lies in or touches** at `wakes`, a neighbour or another place that wakes with it, opens nothing: it couldn't have met
  it before, and it's the same for everybody. What it lies in is woken and pushed apart (`PhysicsWorld::look_anew`): two that rest in
  one another wouldn't notice.
- **A group that has left the cells** stands where it did, immovable, and goes on at `wakes` with the speed it had. What
  overlaps then is pushed apart.
- `wakes` follows from the world's state (the first multiple of 4 after the presence), so it is the same for everybody. The
  replica keeps its state of that frame once it is asked to (`keep_state`), whatever its own spacing: the caller asks when the
  presence comes in, before it is stepped, and a late one steps that frame again. A presence from below the tail is for those to
  answer who have been there since.

**Over the network** an arrival is `Arrival::to_bytes`: its cells and ids, each object's record with the rows that name it or, of
one that went, its mark, the blobs that travel with them, what of it is a guess, and the physics of its groups. Reading it checks its form, never whether it is
true: whoever asked compares it with signed hashes.

**After each step** of a live frame, or of a re-run's copy, it is found what goes together now and who has to be told of it
(`crate::replica::telling`; world-model.md 3.5b). The tells of a frame are forgotten with the states after it, asked again as it is
stepped again, and given to the driver once the live line stands at its present: only what differs from before.

[V `crates/pe-replica/tests/cells.rs`: random arrivals, departures and late entries beside a replica that has everything.
`tests/telling.rs`: three with a part each that tell each other, beside one that has everything; one of them walks to another's
place]

### 4.6 After a time apart

Somebody can't be heard, the others go on, and later both meet. Which cells then have to be worked out again is pe-diverge's
(`returned::sort`). What it goes by, and the working out, is the replica's.

**What is written down** (`crate::replica::notes`), of each frame from the first that the two don't share: where everything that moved
looked, and where it lay if it was made, removed or moved by an action; what went from one cell to another; of each action
what its verdict read, what it did and in which cells; which cells one awake group had in common; and who was where.
- **It begins where they were last heard,** though it shows only later that they are silent: the frames from there are stepped
  again then anyway (`go_on_without`), and that writes it down.
  **Whoever has never said where they are doesn't count for that:** somebody who was let in and loads is nowhere and changed nothing. They say something now and then, and
  each time they fell silent again all frames since they were let in were stepped again. With 2,000 things whoever had them came to nothing else, and the joiner never got an
  answer (rows 252 and 255).
  **Nor is anything stepped again from before what is still kept.** Whoever has just come in or come back is known to fit only up to where they last said so, and that may be long
  before all that the others have settled since without counting them. What is theirs is open from the last settled frame on then, or, if they were silent already, from where it was
  (`open_from`). It was stepped again from where they last fitted before, so it counted as lost, and this machine said and gave nothing any more [I: read from the frames in five
  logs]. Whatever is lost now says why in the log: what changed, and what was still kept (`WhyLost`).
- **It may name more than there was, never less.** Older frames are put together: one box for a thing over several frames, as
  long as that is no more than 2 m wider than the widest of them.
- **The states since then are kept too,** with the newest from before it, at the first frame of every ten seconds, so that both
  sides have theirs of the same frames; past ten minutes further and further apart.
- `noted` gives it as the sorting takes it. A script that may read
  anything counts as having searched everywhere, since it doesn't say what it read.
- **It says from when on it names all there was** (`Noted::since`): not before a joining, whose notes go once nobody is apart any more, and not before
  this machine came to have the world.

**Working out** (`crate::replica::again`): the cells become a small world of their own beside the game, stepped with the actions of
both sides. **It begins at the last state from before they parted,** also where the first cell comes in only later: who was where,
rights and settings belong to no place, and the actions of both sides decide them. After each frame it is asked what of the outside has to do with anything inside, and that
comes in with its whole group, from the newest kept state before; the small world goes back to there, in its new history. It joins if
1. something inside moves and looks to where it is;
2. something inside moved there in the old history and looked to where it was: what leaned on a wall that is gone now;
3. it moves or changes, and looks to where something inside is or was, unless that is fixed and as it always was;
4. an action inside needs it;
5. an action outside did something to it, whose verdict read something inside that was written since;
6. it hangs below something inside that was written;
7. it goes into one of the cells.

**What an old history made in one of the cells,** or by an action that is stepped here, isn't outside, wherever it lies there now: the
new history makes it too, or it never was. So an action that asks for such a thing gets the verdict it has where there is none
(`Here::rule_out`), and it is among what is gone in the end (`Worked::absent`). The same goes for what hangs below a group: once all
of it is inside, the small world is told that there is no more.

What is inside is worked out completely, whether it differs or not, so nothing has to say what differs. An action that only has to
do with the outside isn't stepped, except pushes: each counts for how much its author may still push. With a script inside nothing comes
of it, and the caller works out all of it as before.

**A place in which time stood still wakes in the small world by itself,** by the same rule as in the running one (`wake_at`): its state at
the start of the frame at which the first of either side came gets its minute, on the spot, and comes in as of that frame. When a side
saw it wake counts for nothing. The minute and the mark that says since when a place stands both take all that lies there. So a place
outside comes in as a whole, and is worked out from then on, if
- somebody is the first to come to it, or the last to leave it, while something inside lies in it, or lay in it on a side;
- something of it that can move joins while time stands there.

What nobody touched, the physics doesn't move and no row of which says a frame (the ground) doesn't count for that. A side's notes say
where a minute took things from and to, though it happened all at once (`note_woken`).

**Several small worlds, one after the other** (`crate::replica::all_again`), where the cells have nothing to do with each other: what
joins one of them late takes that one back and none of the others. Together from the start are cells that touch at one level, that
something lay in that moved as one with something in the other. Those with the cells asked for first, a
player's own surroundings, are first. Each knows the cells of the others, and two become one and begin anew as soon as they turn
out to have to do with each other:
- one needs, meets or writes something in the other's cells, or something that a side made there;
- both took in the same thing, unless it is fixed and as it always was;
- a thing of the one came near one of the other in a place that is in neither's cells. That is asked once both are done, by where
  everything looked and lay, frame by frame.

So how the cells are divided at the start decides only how much is done twice. What comes of all of them goes in together.

**What goes between the two sides** (`pe_seams::noted::sent`, `crate::replica::past`):
- **What each side noted, first,** of every member of it, put together (`Noted::with`). It is written short: boxes rounded outwards to an
  eighth of a metre, twelve bytes of each hash. So a side sorts by its own in the same form (`Noted::as_sent`), or the two would come to
  different answers. A cell that two of one side don't have the same of is like nobody's, so it is worked out again.
- **The other side's history, for the places that need it** (`PastPart`): asked for by cubes, from a frame on. The states kept from there on,
  the first one whole and of each later one only what is another than before; the notes of all that was there; and what looked in from
  elsewhere, if a cube is asked for with all in it.
- **The small world says itself what it still needs** (`Failed::Lacks`, `Again::lacks`): after each frame, all around what is inside or
  was, on either side, but for the cells the other side is right about. Until that has come (`Again::give`), or nobody has it, it doesn't
  take a missing neighbour for none.
- **A giver says of which cubes and from when on it has the right history.** The rest is asked of another one (`Past::lacks`).

[V `crates/pe-diverge/tests/again.rs`: random worlds with two sides beside a machine that has everything, with fine and with coarse
notes. Not run yet: `tests/again/wakes.rs`, places in which time stood; `tests/again/by_hand.rs`, one small world for each line; the other side's history over the line;
`crates/pe-replica/tests/silent.rs`]

## 5. Roots

### 5.1 The root hash

**The root is pe-world's root** (world-model.md 6): one BLAKE3 tree, 256 bits, the only hash size in S1. Its world node
holds the frame, the config's hash, the tables' hash and each domain's node; a domain's node holds its objects' root
and its `physics_global` [V `crates/pe-world/src/tree.rs`, `world_node`, `domain_node`]. So a root names one state of
the world at one frame.

pe-replica puts the physics into it in two places, both written at each cut frame just before the root is taken
(`write_physics`; 3, step 10):
- **`BodyState`, per bound body** (2.3). Its digest is pe-physics's per-body digest [V
  `crates/pe-physics/src/digest.rs`]: the body's pose bits, its velocities, its awake flag and sleep timer, and the
  touching contacts it covers, manifold by manifold and point by point. Each touching pair is covered once: by its
  lower object id between two non-static bodies, and by the non-static body when the other is static. A static
  body's digest covers no contacts, so it never sums the contacts of every group resting on it (re-solve step 4's
  masked root composes groups; @engine-architect's ruling). A difference in a contact with a static body shows in
  the non-static body's digest.
- **`physics_global`, in the domain's node:** pe-physics's id-free physics hash (`PhysicsWorld::physics_hash`,
  re-solve step 4's L1). It covers the whole physics world's content, the hands' bodies, the grab joints and a
  contact with a body that has no object id (a grab's anchor) included, which no per-body digest covers. It names
  each record by its owner's keys, never by Box3D's ids, array slots or order, and it is the hash of a small tree
  (`Node::Physics`, world-model.md 6.2): the digest of the world's own state, a trie over the static bodies' digests,
  and one over the groups' (an island, or a lone non-static body), each by its least member
  [V `crates/pe-physics/src/groups_digest.rs`, `crates/box3d-fork/src/id_free.rs`]. A saved state's tree
  (`GroupedImage::physics_tree`) starts from the last one made of any of its world's states: comparing the two states
  finds the groups and statics that differ, and only the nodes above those are hashed, so nothing at rest costs anything
  [V `crates/pe-physics/tests/physics_tree.rs`]. Each tree made so is checked in at most 64 places before its hash is
  used, going round: a wrong, missing or left-over leaf counts as a fault (`leaves_wrong`), and that tree and all later
  ones are made anew [V `crates/pe-physics/src/groups_digest.rs`]. A group at rest and a static body have the same leaf
  at every frame;
  the world's own digest counts the steps. A static body's record leaves out
  its contact and joint counts: they total every group's contacts and joints with it, so with them the shared part
  couldn't compose with groups from another history (L4's masked root), and each is the number of hashed contact or
  joint records with an edge on that static [V `crates/pe-physics/tests/l1_property.rs`
  `the_shared_part_composes_with_groups_from_another_history`]. An import rebuilds the world
  from the canonical transfer and compares its `physics_hash` with the root's (`PhysicsWorld::from_transfer_hashed`).
  So an import accepts any transfer that rebuilds to the root's `physics_hash`, whatever its ids, slots and order:
  the root binds the content, not the transfer's bytes. That is sound only because the id-free hash is complete
  (5.2).
  Until L1's switch it was the whole image's check hash (`check_hash`, BLAKE3 over the transfer bytes), which pe-physics
  still offers as a local diagnostic.

### 5.2 Why `physics_global` covers the whole world, without its ids

- **Box3D's next step reads history that no per-object record holds** [V `crates/pe-physics/src/digest.rs`'s notes,
  and in `crates/box3d-fork/src/`]:
  - body and contact ids come from free-list pools (`id_pool.rs`);
  - a contact's colour in the constraint graph is the first colour in which neither of its bodies is already used, so
    it depends on which contacts began touching earlier, and on body ids (`constraint_graph.rs`);
  - the joint colours, solver-set membership and order, islands, the broad-phase trees and move buffer, the caches of
    contacts that are not touching, and sensor state.
- **So equal per-body and per-pair states do not give equal futures.** Measured: a fresh world given every body's exact
  state diverges within 600 frames, and one given the whole transfer stays exact [V
  `crates/pe-physics/tests/digest.rs`]. This is @diverge-eng's requirement R-H1: equal roots must give equal futures.
- **Under the canonical rules the ids, slots and orders no longer steer a step** (track P, L0, on in every engine
  world): contacts, joints, colours, islands, candidates and the overflow colour are visited in an order of their
  owners' keys, not Box3D's pools [V `crates/box3d-fork/src/contact/collide.rs`'s canonical orders; the L1 fork audit,
  with F1 to F3 fixed]. The rest of the history the list above names is content, which the id-free hash covers.
- **So the id-free hash is complete:** worlds with equal `physics_hash` step equal futures, whatever their ids, slots
  and orders. Proved by property tests over equal-content, different-history pairs (insertion order, slot reuse, a
  pile stepped alone or beside another, a group put back in other slots, worker counts), each over hundreds of frames,
  with a red control per record class [V `crates/pe-physics/tests/l1_property.rs`]; and checked in the harness by the
  shadow (`pe-replica` `physics_shadow`), which takes both hashes at every root over 12 scenes and found one id-free
  hash per check hash and no frame where the check hashes differ and the id-free hashes don't [V, d2 L1 (d)]. With
  the ring on grouped keyframes (L3), a re-step from a reassembled keyframe holds other contact and island ids and
  order, so check hashes differ at 38 to 39 of 47 compared frames in the two-member scenes that roll back, while the
  id-free hashes stay equal at every final frame after [V, `pe-app` `l1_shadow_runs`, release, 11 scenes]. The shadow
  compares final histories only: a cut a re-step passed without its root (E3) and frames above the last final cut
  hold predictions.
- **Why id-free:** a group replayed in place (re-solve step 4's L3/L4) puts its bodies back in other slots, which the
  whole image's hash would see as a different state.
- **The per-body digests localize; `physics_global` makes the root complete:**
  - a differing ball shows in its own `BodyState` leaf too, so a walk down the tree finds which body it is: rung 2
    fetches exactly that object's leaf and the physics image [V `crates/pe-diverge/tests/kinds.rs`];
  - a difference only in `physics_global` means equal per-body values with different content the per-body digests
    don't cover (a contact's cache, an island, a joint, a hand). That is rare, and the whole-image restore repairs it
    (6.2).

### 5.3 Cut frames, and the cost

- **Cuts lie on a grid:** frames that are multiples of K, where K is the cut interval, a duration agreed with WS-agree,
  in frames by 3.5's rule (`ReplicaConfig::cut_every`). The replica keeps the roots it takes from the floor to the
  present, with the ids of the entries each frame stepped.
- **A session's live line roots only its signature frames** (`ReplicaConfig::skip_unsigned_roots`, set by pe-app's
  `replica_config`; 2026-12-21). Since the vote's retirement nobody signs or compares a root at any other cut, so
  a step to one, first-time or re-stepped, takes no root and writes no rows, but for what scripts read. Its keyframe is
  still saved, marked with the cut whose rows it lacks (E3's `stale`).
  - **Such a cut still gets what a script reads of each body:** the `BodyState` rows without their
    digests, written from the physics with nothing hashed (`write_motion`), for the same bodies as a root's own row write
    has. So a script reads the same on a machine that roots the cut (a signature frame's is one on every machine; a take's
    diff pins others), on one that doesn't, and in every re-step. The digests stay an older cut's, so what a script is
    given of a row has none.
    - **Only what changed is looked at.** The world model notes, outside the root, at which cut it was done and which
      keyframe the rows were written from (`WorldModel::note_rows`), and a save, a swap and a rollback carry both. That
      keyframe names the bodies that may differ since (`PhysicsWorld::changed_from`), so resting bodies cost nothing [V
      `the_rows_scripts_read_cost_what_moves_however_many_bodies_rest`]. Every body is looked at where there is none, after
      a static body came or went, and where a debug build checks the rows (`ReplicaConfig::check_kept_view`).
      - **Every write of the rows takes the note away,** a root's too, and whoever saves the state's own keyframe puts the
        new one there. A writer that forgets it costs a full write later, and never a wrong row.
      - **What an undelete brought back** has no row until the next cut, as a new object, and the physics may never have
        noticed that it was gone: one edit can delete an object and bring it back. So the world lists those objects until
        the next write (`brought_back`), which writes theirs too. The catch-up below leaves out the ones that came back
        after its cut, so a script finds the same at every frame whichever cuts its machine roots [V
        `a_box_one_edit_deletes_and_brings_back_has_its_row_from_the_next_cut`].
      - **One keyframe is held for it,** the last write's. A state kept for long (a derived one, a copy's, one in the ring
        below the floor's) drops the note unless it is its own keyframe: what starts there writes its rows itself [V
        `a_state_kept_for_long_holds_its_own_keyframe_alone`, `a_state_below_the_floor_holds_its_own_keyframe_alone`]. A
        published view has no note.
      - **A body that came and went since that keyframe** is in neither state, so the physics' list of added bodies names
        it (`PhysicsWorld::bodies_added_since`), and its row goes [V
        `a_body_that_came_and_went_in_a_re_run_leaves_no_row`]. Every body is looked at where that list doesn't reach back.
      - **Four bodies' rows and four of the rows there are** are compared with the physics at each such cut, going round, in a
        released game too. A wrong, missing or left-over one is a fault (`leaves_wrong`), and every row is written
        [V `a_wrong_row_of_a_resting_body_is_found_and_put_right`].
    - **A world without scripts** has nobody to read the rows, so the live line writes them only at signature frames, in a
      first step, and at the first cut after a start. A re-step writes none: that was 4 to 10 % of its time [V, GitHub's
      Linux, the ball pit with 200 balls]. The one exception: at a cut where the noted keyframe is more than a signature
      interval old, any step writes them. A rollback over the last write takes the state back to the note before it, and
      without this, rollback after rollback would leave the rows ever further behind [V
      `roll_back_after_roll_back_leaves_the_rows_no_further_behind`]. A first script, added at any frame, has the last cut's rows all the same: before
      it runs, what changed between the noted keyframe and that cut's is found from the two (`catch_up_rows`,
      `GroupedImage::body_rows_since`). That is what moved in the last signature interval or two, never the whole world, and in a
      re-step over the commit too [V `the_rows_scripts_read_cost_what_moves_however_many_bodies_rest`]. Where one of the two
      is whole (a world that mostly moves), every row is written. A copy, which keeps no states to find it from, writes
      them at each cut on its own thread. Under a masked replay they stay unwritten, and are written from the cut's keyframe
      before the script runs (E3).
    - **Why** [V, the laptop, one heap at rest, one script that does nothing]: a root at every cut took 4, 18 and 74 ms at
      252, 968 and 3,872 cubes, ten times a second.
    - [V `a_script_reads_the_same_of_every_body_whether_its_machine_roots_the_cut_or_not`]
  - **Why** [V, the end lines of the 12-21 two-player session]: roots of first-time steps took 142 s of the user's
    1,341 s run and 83 s of the friend's 1,286 s, 21 % and 16 % of their simulation threads' time. That is 10.6 ms and
    6.5 ms on average at every sixth frame, against a 120 Hz headset's 8.3 ms. A signature frame comes every 120.
  - **The same signatures** [V `a_line_rooting_only_its_signature_frames_signs_what_one_rooting_every_cut_signs`]: a
    row write is a function of the rows it is given, so a skipped one changes no later root (E3).
  - **States kept at unrooted cuts still serve** (`Key::rows_ready`): the settled state (14.1), a donor's hold and its
    bases, a fork's start and a re-run's base take a keyframe saved at a cut frame whose rows weren't written, and
    write them from its own physics. A keyframe between cuts isn't taken: it lacks the rows of the cut below it, which
    a script added before the next cut would read. The ring keeps the keyframe at that cut as long as this one, so
    these are at most a cut interval older than on a line that roots every cut [V
    `a_line_rooting_only_signature_frames_settles_holds_and_forks_as_near`]. The derived states below the ring (one
    per kept slot, 10 s) come from cuts alone on such a line, so the one that takes a slot can be another.
  - **What still takes a root elsewhere:** a line with L4's masked jobs on (14.1). A recheck alone compares my root at
    its swap from the keyframe there, taken beside the driver's thread while the swap waits, since a root goes over the
    whole world (`ReplicaImpl::recheck_waits`; `RerunCounts::key_roots` counts any still taken on it).
    Every recheck's swap drops every state kept of the replaced line above its frame, whatever may have made it wrong:
    keyframes, derived states, earlier copies' states, live roots and held states. No entry changed, so their vectors
    still fit, and a late input would start from one and bring the wrong world back. A serve of such a state ends (its
    asker is told `NotHeld`), and a hold under way answers `Stale`. A recheck alone that compared and found no difference
    swaps nothing in, and drops nothing. The tail stays at or below the recheck's frame until it ends, so it never rests
    on such a state [V `live_check/tests.rs`'s `a_corrected_recheck_leaves_no_state_of_the_wrong_line`,
    `a_recheck_with_a_late_input_on_board_leaves_none_either`, `a_recheck_ends_the_serve_and_the_hold_of_a_wrong_state`,
    `the_tail_never_rests_on_a_state_a_recheck_may_drop`].
  - Off by default in `ReplicaConfig::new`, for the rows that compare a history's roots at every cut.
    `PE_SKIP_REPLAY_ROOTS=0` turns it off in pe-app, with E3.
- **A signature frame's root is taken off the step** (`ReplicaImpl::with_sig_thread`, `replica/sig_thread.rs`;
  2026-12-22) in a session. Only when and where it is taken changes, not its value, nor anything on the wire.
  - **Why** [V, the laptop, one heap at rest]: the root covers the whole world, so the step that took it was 15 ms long at
    968 cubes and 63 to 68 ms at 3,872, every 2 s, with nothing moving.
  - **The step** owes the frame its root, first-time and re-stepped alike (`Ring::owe`, which lets go of signature frames
    last), and records its heads without one. In a world with scripts it writes what they read, as at any other cut.
  - **When the time floor passes the frame,** no rollback reaches it any more. Its kept state goes to a thread, which
    builds the physics and the world from it, writes the rows and takes the root. No job is made of a state a preview
    wrote or reaches, of a replaced line's (14.6), or of one whose vector isn't the record's.
  - **The frame is signed once the root is there,** by the rules of `sig_points`; until then it isn't due. The simulation
    thread never takes the root instead. A result belongs to the record its job was made for: a swap, an import or a
    re-step makes the record anew, and the result goes unused.
  - **One job runs and at most one waits.** One that waits for a record made anew since gives up its place. A machine slower than that leaves signature frames out and keeps every tenth,
    so that two such machines still sign frames in common. A frame left out, one whose state is gone, and one whose
    thread failed lose their record and count in `SigCounts::dropped`; a failed thread is a fault too.
  - **Still in the step:** the base of a running history job, whose comparison needs the rows a root writes.
  - **Still on the simulation thread:** the roots of a swap, an import, a donor's hold, a take's pin and a recheck.
  - **The check** (`with_sig_check`; on in debug builds) takes each root in the step too, on a clone of the world after the
    state is kept, and compares. A difference is a fault (`SigCounts::check_failed`), and the step's root is signed.
  - pe-app: `PE_SIG_THREAD=0` takes the roots in the step, and `PE_SIG_CHECK=1` turns the check on, with it the one of the
    physics worlds that swaps hand over (`ReplicaConfig::check_handed`, on in debug builds): each is compared with one
    built anew, and refused if it differs. Each says so at the start. The log then gives both counts every 30 roots, and the
    first frame that differs.
  - [V `a_line_whose_signature_roots_are_taken_off_the_step_signs_what_the_step_signs`,
    `a_machine_too_slow_for_its_signature_roots_leaves_frames_out_and_keeps_the_tenth`,
    `a_signature_root_that_ends_after_a_swap_replaced_its_record_goes_unused`]
- **A root at a cut** (`root_at_cut`, 8; since F6's cut retirement, 2026-12-17, `ReplicaImpl::root_of_cut`, and the
  trait's `root_at` at a signature frame) needs the state with exactly the cut's entries. The replica starts from the
  newest keyframe at or before the first frame whose live entries are not exactly the cut's (`first_difference`), or
  at the cut's frame when they all are, and re-steps to the cut's frame through the same frame function, off the live
  history; then it puts the live state back. When the live history stepped exactly the cut's entries, the root is
  the live one, taken with no restore (5.4). The re-step is not budgeted yet (4.2): normally one or two cut intervals.
- **A vote's re-step resumes from a held root** (was O13) [V `replica.rs`, `walk` and `resume_from`; added after
  c9e2829a]. It starts instead from my root held at an earlier voted cut on the grid, the newest one above that
  keyframe, when two things hold. The root was computed on the same lineage: the same base (the floor, or my last
  import), with no rung-1 replay since. And that cut's entries from the base up to its frame are exactly this cut's.
  A held root records both: the lineage, and a BLAKE3 digest of its cut's entry ids, frame by frame from the base, in
  apply order. One pass over this cut's entries, with no physics, finds the first difference and the digests to
  compare. Determinism makes the root the same as a full re-step's. `finalize` always re-steps from the first
  difference, since its re-base on the floor (4.2) takes that re-step's records from there; at a cut the live history
  matches it takes the live root (5.4).
  `ReplicaImpl::scratch().frames` counts the frames re-stepped.
  - **Two limits** (@chunks-reviewer's L1 and L2 on 3aa8180d). A root held off the grid is never resumed from: it was
    saved after its rows were written (`take_root`), which a step through that frame never writes, and no honest
    voter accepts such a cut (`Reject::OffGrid`). And whatever changes what a frame steps to, for the same state and
    entries, must start a new lineage, or a vote would resume from a root stepped the old way. The catch-up after a
    vote hold is one (8.2, not built).
  - **Why** [V, diagnostic branch diag/stall-root 5d83d592, `<notes>`]: entries that are void
    in every cut's ancestry stay in the live history until a final cut voids them. So while finality stalls, every
    root re-stepped from the same early frame, at a cost that grew with the distance, about 0.75 ms a frame.
  - **Measured** [V, `measure_vote_cost_in_a_stall` in release on a loaded machine at idle priority: the M1 ball pit
    of 200 balls at 60 Hz, K = 8, an entry at frame 10 that no cut covers, a vote at every cut from 16 to 600]. With
    the resume, each vote after the first re-stepped 8 frames, in 5-11 ms (median 7.4 ms), whatever its distance; all
    74 votes re-stepped 600 frames in 0.57 s. Without it, each re-stepped from frame 0: 22,792 frames in 15.9 s, up to
    438 ms for the vote at 600 (about 0.7 ms a frame). Over 374 votes from 16 to 3000, with the thinning of 4.1, each
    vote after the first still re-stepped 8 frames (median 5.5 ms); the last 50 votes' median was 0.5 ms above the
    first 50's, the walk over the cut's entries from the floor.
- **Cost per cut** [V, @engine-architect's two-member sessions at 500 balls, on the laptop and the desktop, with the
  diagnostic timers of branch diag/root-split bedac9fe; `<notes>`]. It had been estimated at 1-2 ms.
  - A take_root costs 9.5-10 ms:
    - the per-body digests and `physics_global`, 3.7-4.2 ms. Most of that is serializing the canonical transfer
      (1.59 MB at 500 balls) and hashing it;
    - pe-world's `write_physics`, 4.9-5.9 ms. It rewrote every `BodyState` row then, so every object's leaf was
      rehashed, sleeping balls' included;
    - the root, 0.3-0.4 ms.
  - **Since L1's switch** (5.1) the physics part computes `physics_hash` beside the transfer, which is still
    serialized for snapshots (5.4), where it had hashed the bytes it serialized. Measured [V, pe-physics's `l1_cost`
    example, release, idle priority on a loaded machine, min of 3 runs per frame, mean over 20 frames in 600]: 2.2 to
    3.5 ms at 500 balls (+1.3 ms a root), and 3.9 to 8.0 ms at 850 (+4.0 ms; that pit stays one awake island, so a
    cache of sleeping islands' digests would not reach it).
  - At 200 balls, alone on the laptop, a take_root costs 3.1 ms.
  - With a cut every 8 frames at 60 Hz that is about 1.2 ms a frame of the live history. The cost per second follows
    the cut interval, not the tick rate.
  - **Writing only the rows that changed** (L3a, @coordinator-opus). When the bodies are the ones the
    column holds, pe-world's `write_physics` overwrites only the rows whose bytes changed, so only those objects'
    leaves are rehashed; when a body joined or left, it rewrites the column as before. The result is the same either
    way, row versions included.
    - How many rows change [V, 2026-11-18, two headless pe-apps on one machine, diag/root-split-3]: in an untouched
      500-ball session, 3,547 of the 298,960 rows that 592 take_roots wrote changed, all in the first 0.7 s, before the
      pit fell asleep. One push into the settled pit wakes 2 to 4 balls: the preset sets its 0.12 m balls 0.15 m
      apart in two layers, so each ball or two-ball stack is its own island. A played-in pit, with balls heaped
      against the walls, is unmeasured; larger islands wake whole.
    - M2's incremental images cache the hashes of unchanged chunks, and sleeping bodies' digests.
- **pe-physics's per-frame XXH64 state hash** (`state_hash`) stays internal, as a cheap "did anything change" check.
  Nobody votes with it.

### 5.3a A root far above the base, worked on across calls (v0.1.3, C)

A member back from a long absence stepped its own entries live, and the final cuts the others made while it was away
leave them out, so its root at such a cut is a history it never simulated: a re-step from its floor, where the dark
began (17,568 frames after five minutes away; 1.2-1.7 s in one call on the development PC, a freeze the user refused).
Under a budget (`set_budget`), a root whose cut is more than `ROOT_INLINE_FRAMES` (360, 6 s) above the base is worked
on across calls instead (`RootWork`), one at a time; a nearer one is still done in one call, as before, so a steadily
late member's votes keep their pace (@fable-reviewer's shape, @coordinator-opus's rulings, 2026-12-04).
- **The work.** A walk from the base (the kept check, the first difference and, for a vote, the history digests of
  5.3, in one pass), then the re-step from the plan's start in slices. Between calls the scratch's world, physics image
  (without its sharing marks), frame, vector and its records, checks, events, activations and hits are held in the
  work; the live state is restored after every slice, on every path. When it reaches the cut, the root is held and
  marked as a one-call re-step's would be, and `rebase_on_floor` takes the records as before: the result never depends
  on the split [V rows: a sliced finalize equals the unbounded one at two root costs, root, records and later roots].
- **The reserve, in wall time.** `ReplicaConfig::root_time`, a quarter of a frame period, at the scratch's cost a frame
  (`root_frame_cost`: a run's fixed cost, which a driver whose budget charges one gives through
  `Replica::set_root_cost`, one cost model per run; measured otherwise), at least 2 frames. On a tick a slice runs,
  `advance` gives up a quarter of its budget scaled by what the slice may spend; on a tick it sits out, `advance` keeps
  its whole budget and the reserve is banked. A slice that can't finish the work runs only with four pauses' worth of
  credit (its restores and saves, measured), and the credit's cap is at least that, so a slice always comes. The walk
  is paid from the same reserve, by its time.
- **A slice's ceiling.** A slice steps whatever frames `advance` left it, but stops once it has stepped
  `root_slice_wall` of wall time (default one frame period), counted after its first frame, so it steps at least one.
  A catching-up budget's leftover ran 219 frames in 231 ms in one slice on the measured 5-minute row; a cap at the
  reserve's credit (2R) instead halved the returner's pace (back 13,951 frames against 7,627). The first frame isn't
  timed because it pays a one-off read (pe-agree rebuilding a cut's set after an insert), which would otherwise leave a
  slice a frame a tick, as the walk floor guards against. The ceiling changes pacing only, never a root [V rows: a slice
  stopped by its ceiling at 2 ms a read; a slice still steps past 2R; the walk-floor row's 10 ms first read].
- **Final cuts first, stepped through.** While a final cut's root is worked on, a vote that would need this path
  answers `Pending`. The driver passes again the final cut whose root the replica works on (`RerunStatus::root_working`)
  though S3's final cut has moved on, so that cut's verdict, `Agreed` or `Diverged`, reaches pe-diverge's `on_final`
  and the cut log in order before the newer cut is asked: a far-behind member steps through the final cuts its work
  reaches, not a moving target, and a mismatch is found at the cut it is in [V driver rows].
- **Kept, carried, dropped.** A cut's entries are fixed by its heads, so a change at or below the re-step's frame never
  changes the root it steps to: a re-step under way is kept across changes (dropping it would livelock with a steadily
  late member). What the work read of the live history isn't fixed (@fable-reviewer's review 1): a live change at a
  frame below where the walk got to is its first difference at most, and its plan is made again, since the ring
  keyframe the plan would start from may be rewritten above the change. Finalize takes its records for
  `rebase_on_floor` from the re-step's start, so a final cut's work whose re-step began above a live change restarts.
  An older vote's work goes on when a newer cut is asked, and once done is held, marked and voted, so the newer one
  resumes from it (5.3); its root waits for its own cut's vote, never finalize's, while the lineage and epoch it was
  taken in stand. The work is dropped on a lineage change (an import, a swap, and every floor move, so a vote's work in
  progress ends when a cut goes final), an epoch change, a replay, a base that moved under its walk, a final cut's work
  taking its place, an error, or when no root has been asked for two ticks. While a replay runs, no work begins: the
  root answers `Pending` until the replay ends, since the replay rewrites the live history the walk compares with (work
  begun then was dropped by the next `advance` and begun again by the next call, on every tick of the replay;
  @fable-reviewer's Low on C). `RerunStatus`'s `root_*` fields count
  slices, frames, the longest slice and the longest walk, drops (those in the walk, the frames of re-step the others
  lost, and each by its reason, S2 v1.26) and carries (S2 v1.25).
- **The walk's floor.** A call's walk reads for its allowance's time and at least 16 frames per frame of allowance, so
  a read that costs more than that time can't stall it: at two players after 5 minutes with nothing final, agreement
  once rebuilt a cut's whole entry set on each tick's first read, and a time-only walk read about a frame a tick and
  never finished within its proposal's life.
- **Known limit: the returner's own confirmations wait.** Re-stepping costs the frames times the frame cost, and only
  the root's quarter of each tick (plus what `advance` leaves) pays it: the returning player's own confirmations resume
  after about the time away × its machine's frame cost ÷ a quarter of a frame period. That is seconds on a fast
  machine and minutes on one near its limit; the other players' confirmations don't wait for it at three or more
  (@fable-reviewer). Measured [V, pe-app's absence rows, release, three members unless said]:
  - 120 s away: back 1,296 frames (22 s) after the return at this machine's cost (~0.07 ms a scratch frame), the
    on-time members at 1,152 / 1,158; 3,420 frames (57 s) at a fixed 4 ms a frame, the on-time members unchanged.
  - 5 min away: back 3,240 frames (54 s) at the measured cost, the on-time members at 3,265 / 5,579; 7,688 frames
    (128 s) at 4 ms, the on-time members at 5,452 / 5,450.
  - Two players, 5 min away: 3,054 / 3,052 frames (51 s) at the measured cost; 2,809 / 2,808 frames (47 s) at 4 ms.
  - A machine near its limit (12 ms a frame), 120 s away: back 1,349 frames (22 s), the on-time members at 1,152 /
    1,161.
  [c29, C at dc71ece41 on main 9da814d61, 2026-12-04.]
  The rows assert "back within frames x cost / the share, plus a quarter and 20 s", so a throughput regression fails.
  Importing the state from a player who holds it, which costs the world's size and not the absence's length, is the
  alternative weighed in @ticket:primordial-engine/pe-replica-run-a-far-behind-root-s-re-step-on-a-s.

### 5.4 A cut the live history matches: the live root

[V `crates/pe-replica/src/replica.rs`, `reuse_live_root`, `take_root`; @coordinator-opus; added after
c9e2829a. The kept grid frames: @coordinator-opus]
- **Why** [V, `<notes>`]. In @engine-architect's two-member sessions at 500 balls, every cut a vote or
  `finalize` asked about matched the live history. Each still re-did the live step's work at that frame: it saved the
  live physics, restored the very keyframe the live step had saved there, took the root again and put the live state
  back. That is 18.5 ms a root on the laptop (24.4 ms with its display on) and 16.9 ms on the desktop. Votes and
  finalizes were 55 % of the laptop's busy time.
- **The live root.** A cut matches when every frame from the base to the cut stepped exactly the cut's entries, in
  apply order (`from == at`, the same test 5.3's re-step starts from). The live step then took the root at the cut's
  frame, from the same state and through the same frame function. A vote and `finalize` take that root
  (`reuse_live_root`), with no restore, re-step or hash.
  - Its snapshot (4.1) is the one already held for that root, if any. A caller that needs one where none is held gets a
    re-step's (5.3).
  - Where the live history took no root at the cut's frame, the root is re-stepped as in 5.3.
- **Not under my prediction at or below the cut** (`preview_at_or_below`). The live history runs my own predicted
  code commit from its first preview frame (logic.md 6.2a's option (i); 8.2), and a re-step never does. So a live
  root there is not the cut's root, and the re-step decides, from a state that never ran the preview (8.2, C4). Test:
  `a_vote_under_a_prediction_starts_before_it_and_never_takes_the_preview`.
- **A root serializes no transfer.** take_root hashes the physics (`physics_hash`, 5.1) and keeps that hash
  (`Taken`), so a computed root's snapshot doesn't hash the same state again. The canonical transfer is serialized only
  where a snapshot is made: at the end of a re-step (`scratch_finish`). A swap brings the job's own.
  - Until 2026-12-22 every take_root serialized one, and the live history kept the newest 16 with their keyframes, for a
    late vote or `finalize`. The vote's retirement (M2 F6) left nothing that read them. They cost a copy of the whole
    physics at each signature frame, resting bodies included, and up to 50 MB at 500 balls.
- **The same values.** Nothing given out changes: the roots, transfers and check hashes are the same, so no build
  identity changes [I]. The live root at a matched cut is the root of the keyframe the old path restored.
  - `ReplicaConfig::reuse_live` off takes the old paths.
  - `ReplicaImpl::scratch().reused` counts the roots taken from the live history.
- **Expected saving** [I, from the sessions' measured parts]:
  - the laptop from 64 % busy to about 31 %, or from 79 % to about 34 % with its display on;
  - the desktop from 65 % to about 36 %.
  - M1's bar is the laptop with its display on, at 500 balls, under 50 % busy with no hold over 2 ticks. It is
    measured on the laptop after this lands.

## 6. Repair

### 6.1 Rung 1: replay locally from my last agreed cut

It is triggered when a cut at frame g is final with agreed root H and my `root(g)` differs: `finalize` answers
`Diverged`, and pe-diverge asks for `replay_to(&cut, source)` (S2 v1). As built [V
`crates/pe-replica/src/replica.rs`, `replay_to`]. (Gone in F6's cut retirement, 2026-12-17: `replay_to`, `finalize`,
`FinalCut`, `Finalized` and the source's `keep_final_from`; nothing is final after F6, and a signature mismatch's
rung 1 is `root_of_set`'s re-step and the re-run path, 14.1. The rest of 6.1 is the design as it stood.)

1. **Start from `Cv`,** my last agreed cut, at frame a ≤ g: the newest final cut where my root equalled the agreed
   one. Its keyframe stays pinned in the ring (4.1). S3 keeps its entries from a on (S3 v1.2: `finalize` tells the
   source `keep_final_from(cv, floor)` whenever either moves). The answer is `NotKept`, before anything is restored,
   when there is no `Cv` yet (before the first agreed `finalize`), when the cut is below `Cv`, when S3 has trimmed
   past a, or when `Cv` is held from before my last import (its physics image is the old world's); the ladder then
   goes on to rung 2.
   - **The base rule** (v0.1.3 part (1), the design note's 4; @engine-architect's ruling: `Cv` or rung 2). With a
     history horizon (P2), `Cv` is a base only if the cut's set, folded to a, has `Cv`'s held vector. Under
     stamps-alone a later cut can include an entry stamped below a that came after `Cv` went final. A replay from
     `Cv` would lack it and diverge again on every replay. The fold starts as P6's does for a covered cut: at the
     newest of the fold's marks from the tail to a that holds nothing past the cut's heads, else at the tail's own
     state. It folds the cut's entries on to the cut's frame, where the set must end at the cut's heads (L1). No
     start, an unkept frame or a set that doesn't end at the heads is no base. Refused: `NotKept`. P4's swap case (late entries installed below `Cv`) is one instance, and a debug check holds
     it to the rule. Kept cuts below `Cv` are not tried as bases (a follow-up if the count says so). Tests [V]:
     `restore.rs`'s `rung_1_refuses_cv_when_the_cut_holds_an_entry_stamped_below_it_that_cv_lacks`, `replica.rs`'s
     `rung_1_at_a_cut_holding_an_entry_stamped_below_cv_is_refused_while_its_job_runs` and
     `a_rung_one_replay_cancels_a_running_re_run` (a late entry above `Cv`: the replay runs).
2. **Check `Cv`'s state,** recomputing everything the root rests on and ignoring every cached value: pe-world's tree
   `verify` rehashes the rows and tables from scratch (world-model.md 6.4), and the restored physics world's
   `physics_hash` must equal the `physics_global` held with it, and the world's root `Cv`'s. A stored hash alone proves nothing about
   the bytes behind it. If anything differs, the saved state itself is damaged: the live state is put back, the answer
   is `Damaged`, and the ladder goes on to rung 2. The check is O(world) in one call, outside the budget (4.2).
3. **Re-step from a,** with exactly the cut's entries below the cut's frame, and take `root(g)`. The live history starts
   again at a, so the replay continues to the present with the source's entries, within the budget across calls
   (`Pending` until it reaches g), and becomes the live state, whatever the root.
   - **Equal to H:** repaired. pe-diverge calls `finalize` again for the cut, which now agrees and moves `Cv`. The view
     marks what changed `CORRECTED` (7).
   - **Different:** the fault comes back from good state. Either it is deterministic on this machine (a different
     build or CPU, F1 or F3), or the entries differ. Rung 1 has failed, and pe-diverge goes on with both roots.
   - **A frame S3 no longer keeps** met during the replay below the floor abandons it (`NotKept` when asked again, no
     fault), and the live state goes back to the floor's snapshot, so the member keeps simulating while rung 2 goes
     ahead (@design-reviewer). One at or above the floor stops it (`Damaged` if the cut's root needed
     it).

It works at a final cut or at a cut not final yet (a root split's), moves neither `Cv` nor the floor, uses no network,
and costs the steps from a to the present. With two players and no majority, both run rung 1 from the last cut they
share; that rule is WS-diverge's (file 14, 4.3). Tests: `rung_one_repairs_a_transient_fault` and the trim cases of
`tests/replica.rs` [V].

**`finalize` and the floor** (S2 v1): `finalize(&FinalCut, source)` is the only call that moves `Cv` and the floor.
Agreed: the cut becomes the floor and `Cv`. Diverged: the floor moves, `Cv` stays, my root at the cut stays held until
a later call agrees, and the view's health is `Repairing` (7). When the live history below the cut's frame stepped
other entries than the cut's (a late entry the cut left out, voided as it went final), the live state goes back to
the floor's cut-exact snapshot at once, with the cut-exact outcomes below the floor, and the next call re-simulates
(`rebase_on_floor`; @chunks-reviewer's M1 on 40f9cca4, option (a) by @coordinator-opus). Test:
`a_late_entry_voided_as_the_cut_goes_final_is_no_fault_and_leaves_no_wrong_state` [V].

### 6.1a Entries my last import lacks: the refresh (v0.1.3, S2 v1.17)

After an import at cut C (a join's, or rung 2's), an entry stamped below C's frame that C's set left out can arrive
(stamps-alone: it was late to everyone). Below the import there is no history of mine to re-run, so the change is no
protocol fault: each such entry (past C's head on its chain) is noted, a cut that includes one gets no root
(`root_at_cut` `Pending`, `finalize` `NotReady`), and the newest such cut is `refresh_wanted()`. pe-diverge refreshes
by an import at or past it (divergence.md 4.5b), which clears what it brings. The import's frame and heads are kept
past the `finalize` that ends a join. Test [V]: `tests/replica.rs`'s
`a_joiner_lacking_an_entry_stamped_below_its_import_wants_a_refresh_not_a_fault`. (F6's cut retirement, 2026-12-17:
`root_at_cut`, `finalize` and `refresh_wanted` went; what the note costs since F6 is below.)

A real source keeps nothing below a joiner's join cut: pe-agree's joiner node starts with `kept_from` at C's frame, and
`entries_at` and `entries_spilled` answer `None` below it. Until S2 v1.28 the note then failed, the late entry counted
as a protocol fault, and the cut that includes it was rooted from the state that lacks it: v0.1.3's refresh never fired
with pe-agree (the joiner refresh item, 2026-12-05). Since v1.28 the note reads `entries_held` where the full read
answers `None`: the entries the source still holds below `kept_from`, which is not the frame's set, so nothing else
reads it. Each entry the import lacks reached this machine after the import, so the source holds it: pe-agree serves its
pending entries there, and its trim holds every final frame it removes that no spill read covers (no spill, a broken
one, a frame below its `low`, or below the node's start frame, where a joiner's spill never reaches) in two slots
rotated by `take_changed_from`, so the advance that hears the change reads it, though finalize can trim such a frame in
the same call that makes it final (an entry first seen final, as a joiner catching up meets them, or one whose stamp the
call's trim passed). It never answers part of a frame: a frame its byte cap cut short, or one a spill held and no longer
covers, answers `None`; and once a slot has recorded 1,024 frames cut short, every frame answers `None` until two takes
rotate that slot out (`HELD_SHORT_FRAMES`: a node nobody takes changes from stays bounded). A note that still can't read
a frame below my import is counted in `RerunCounts::refresh_misses` and as a fault; honest runs keep it 0. Tests [V]:
`a_joiner_whose_source_keeps_nothing_below_its_import_still_wants_a_refresh_not_a_fault`,
`a_rung_2_import_whose_source_keeps_nothing_below_it_wants_a_refresh_and_a_miss_is_counted`, and pe-agree's
`a_joiner_holds_a_late_entry_below_its_join_cut_*`, `a_joiner_s_hold_at_its_cap_answers_none_for_a_frame_it_cut_short`,
`a_member_without_a_spill_holds_every_frame_its_trim_removes_until_the_report_is_read` and
`a_frame_a_spill_no_longer_covers_answers_none_from_entries_held`.

An entry stamped below C's frame can also reach this machine before the import lands (the rung-2 item, 2026-12-05): its
change is taken then, the live line steps it, and the import replaces that state with C's, which lacks it, so no later
report notes it and a cut that includes it would be rooted from a state that lacks it. Since S2 v1.29 the import itself
notes them: `EntrySource::entries_past(C's heads, C's frame)` gives, per chain, every entry the source holds past C's
head (from a chain's start where C doesn't name it) stamped below C's frame, and each goes to the lacked set, so a cut
that includes one waits for the refresh as above. pe-agree answers it from its chain log, which it never prunes, ranged
by seq (`ChainLog::after`), so a fork or a head it never held doesn't stop it, and no frame need still be kept: a
final cut newer than C can include an entry stamped below pe-agree's `kept_from`. It reads only up to each chain's
linked tip, what `entries_at` serves or served, and leaves out back-stamped entries, judged on the stamps (stamped
below the chain's high through the entry's predecessor; pe-agree's `back_stamped`) (the hostile-hole item,
2026-12-17): neither was ever stepped here. It notes a fork's losing copy at or below the tip when it is stamped at or
above the chain's high (too much costs a time with no image served, too little a wrong root). An entry not yet taken in, or past a hole that fills later, is noted by
its change report then. Tests [V]: `a_late_entry_below_a_rung_2_import_that_arrived_before_the_import_is_still_noted`,
`a_rung_2_import_notes_an_earlier_late_entry_and_the_newer_final_cut_waits_for_the_refresh`, pe-log's
`after_ranges_over_seqs_past_a_missing_head_a_hole_and_a_fork` and pe-agree's
`a_joiner_s_by_chain_read_lists_the_late_entries_past_e_s_heads`.

Since S2 v1.33 a change below the import is noted by chain too (the joiner's fetch cost, 2026-12-16). Before, each
change at f re-read every frame in [f, j), most of them from the log on disk, and a joiner's history fetch reports one
at its linking frontier every tick: pe-app's timed 3-min row read about 27 million frames over the fetch, most of the
joiner's tick time. `EntrySource::entries_past_from` reads each (author, chain) from where the last read stopped: the
seqs past its cursor and the hole ranges it passed over without finding them, stamped below j. The cursor and holes
start at the import's heads, at every import and at a history swap's re-point; the swap's `retain` leaves them alone. So
every seq at or below a chain's cursor and outside its holes has been read, and is noted or held by the current line.
A source that answers `None` gets the frame scan.

The by-chain read notes a superset of the frame scan's, since it includes entries stamped below f. Since F6 nothing
asks for a refresh at a cut (`refresh_cut` went in F6's cut retirement), so noting too much costs a time with no image served (`image_bound`, `lacking`) until a swap
or an import clears it. Noting too little would serve a wrong world. Neither read notes an entry above its chain's
linked tip, nor a back-stamped one, judged on the stamps so that the trim dropping a void's record doesn't bring it
back (the hostile-hole item, 2026-12-17). Before, a member's entry signed over a
hole it never fills was noted at every import and every read, and nothing ever cleared it: no import's head passes a
seq that never links, so this machine served no image at or above its stamp for good, its author kicked or not [V,
pe-agree's `an_entry_over_a_hole_never_filled_is_never_served_nor_listed_after_its_author_is_kicked`, red on
b6d355354]. An honest transient hole (a lost packet) pinned the bound the same way until an import passed it. An entry
past a hole that fills later is served from its stamp once linked, and that change's report reads it: the cursor never
passed it, since the read stops at the tip [V, `an_entry_past_a_hole_is_listed_only_once_the_hole_fills`]. A fork's
losing copy is never listed since S2 v1.34 (path-only reads, below): before it, one stamped at or above the chain's
high was noted until an import's head passed its seq, cheaply (one equivocation at an author's next seq, the loser at
its last served stamp, pinned every machine that imported after that entry) [V, pe-agree's
`a_fork_s_losing_copy_stamped_at_the_chain_s_high_is_never_listed`].
`RerunCounts::lacked_noted` counts the entries the by-chain read notes, and `lacked_noted_fetch` those while a history
fetch's job runs. A world taken's swap resets the reads to its image's heads, as an import does, so a fill stamped below
its base that comes after it is noted from those heads by its change report [V,
`after_a_history_swap_a_fill_below_its_base_is_noted_from_the_image_s_heads`]. That can happen honestly: a desync
take's image is bounded by the taker's live frame, not its settled frame h (pe-app's `take_bound`), since a silent or
flooding member can hold h below the desync. Only the catch-up's image is capped at h (`catchup_bound`), and since h
stops at an open hole, nothing honest fills below that base later. The change report always reaches `note_lacked`:
no re-base had armed an excused span since the M2 switch (235e007e6), and the excuse went in F6's cut retirement.
Since the trim, pe-agree's chain log is pruned below each chain's floor (so "never prunes"
above no longer holds): a read that starts below the floor gets one stand-in at the floor's seq, at the lowest stamp the
pruned entries can carry, so the lowest noted stamp is the frame scan's and the cursor passes them in one read.

Since S2 v1.34 (the hostile-hole item's part 2, 2026-12-17) both reads list only the predicted path's entries (pe-agree's
`on_path`: a fork's losing copy is never listed, whatever its stamp), and the read's re-read trigger is the path's id at
its cursor (@fable-reviewer's compare, with @engine-architect). A chain is hash-linked, so the path's entry at one seq
pins the whole path below it: the replica keeps that id per chain (`lacked_ids`, from the import's heads), and before
each read asks the source for the path's entry there (`EntrySource::path_id`). When it is another entry, or the path no
longer reaches the cursor, the path moved below it, by whatever moved it (a fork's switch, a re-base's chunked relink,
a re-admit, the refork cut-off case where a relink takes the other branch with no fork found): the chain's cursor
restarts at the import's head (`after` may go down: `lacked` only gains), counted in `RerunCounts::lacked_rereads`.
After each read the cursor takes the path's id at its new `after`, or unknown where the path has none there (not
reached yet), and an unknown cursor never restarts. Where the source can't tell (below this machine's base), a cursor
the read didn't move keeps the id it held, so a later answer naming another entry still restarts it [V, pe-replica's
`an_unknown_answer_at_a_cursor_that_stayed_keeps_its_id`]: a switch to a shorter branch costs one
restart, and an import head that isn't on this machine's path one, then none [V, pe-replica's
`a_change_of_branch_below_the_read_reads_the_chain_again_and_notes_the_new_branch`,
`a_fork_found_with_no_switch_costs_no_re_read`, `a_shorter_branch_or_a_head_off_my_path_restarts_the_cursor_once`].
At or below the chain's floor the answer is "pruned", treated as unchanged: a pruned entry was linked and final, and a
fork there is past the cut-off. pe-agree answers from `path_high` (one lookup), whose invariant, a slot at a seq only
while its id is the path's entry there, is asserted against `on_linked_path` in debug builds and checked over the whole
map after every run of pe-agree's test Sim. Each walk's stop (the first seq stamped at or past the bound) is judged on the path's entry there, so a fork's losing
copy stamped below the bound doesn't carry a read past its seq, nor losing copies at each seq on to the chain's tip
[V, pe-agree's
`a_fork_s_losing_copy_below_the_bound_doesn_t_keep_the_read_walking`]. Two things path-only listing gives besides: a seq whose path entry the
member filter holds is a hole of the read, so it is read again once it is served; and a back-stamped entry on the path
is never found, so its seq stays a one-seq hole in the cursor, a cheap repeat read bounded by its author's budget.

A hole's entry can't be pruned before the read reaches it [I, @engine-architect]: an entry that fills a hole links one
stamped below j, and that link is itself a change below the import, so the note reads it then; the trim prunes only
final entries, later. Both limits named here before S2 v1.34 (a seq's held copy not read again; `fork_seqs` keyed by
chain id) are gone with the path-only reads.

The pe-replica and pe-agree rows this section names above are no longer in the tree [V, 2026-12-16]; pe-log's is. The
note is covered now by pe-replica's `lacked_tests` (`a_joiner_linking_late_entries_below_its_import_reads_what_is_new_not_every_frame`,
`the_by_chain_note_is_the_frame_scan_s_and_a_standing_gap_costs_only_what_fills_it`,
`a_change_of_branch_below_the_read_reads_the_chain_again_and_notes_the_new_branch`,
`a_second_copy_at_a_seq_the_read_passed_is_noted_once_the_fork_is_counted`,
`a_fork_above_the_read_reads_nothing_again`, `a_fork_counted_before_an_import_costs_nothing_after_it`, `a_read_below_a_pruned_floor_jumps_it_once_with_the_frame_scan_s_lowest_stamp`,
`a_source_that_cannot_read_by_chain_gets_the_frame_scan`, `an_import_starts_the_reads_again_at_its_heads`) and pe-agree's
`the_read_from_where_the_last_stopped_adds_up_to_the_read_from_the_heads`,
`the_read_from_where_the_last_stopped_costs_its_answer`, `a_read_naming_another_author_skips_the_chain` and
`a_read_below_the_floor_stands_one_item_at_the_floor_for_the_pruned_entries`, `a_back_stamp_is_no_branch_change`, `two_copies_above_a_hole_count_as_a_fork_once_the_hole_fills` and
`a_served_entry_that_loses_a_fork_is_void_as_fork`.

### 6.2 What rung 2 and joining get from the replica

- **The world-model part** is pe-world's: node hashes by path, export by `LeafKey`, and `World::import`
  (world-model.md 6.5-6.6). `World::import` checks every record against the target root before anything applies, and
  takes every setting from the world's config record (`LeafKey::Config`, S2 v1.3).
- **The physics part, in M1, is the donor's whole canonical transfer at the cut:** S2's `physics_image(root)`, one blob
  with the root's `physics_global` (pe-seams ruling 5), in @diverge-eng's 4.2a. There is no exact per-body setter in the fork, and
  WS-state will not add one: 5.2 is why.
- **`import_at_cut(group, import, source)`** (S2 v1.2, round 3) [V `replica.rs`, `import_at_cut`] (the trait's call went
  in F6's cut retirement, 2026-12-17; `import_signed(frame, root, import, source)` imports at a signed frame, checked
  against the signed root):
  - **Checked whole before the live state changes:** every record against `import.target_root` (the quorum's root, or
    a root split's reference root); the physics transfer against the target root's `physics_global` (`PhysicsCheck`
    otherwise; pe-physics's `from_transfer_hashed` rebuilds the transfer and refuses it unless the rebuilt world's
    `physics_hash` is the target's `physics_global`); and the patched state's root
    against the target (`RootMismatch`, which also covers absent leaves and a missing config record). A failed check
    changes nothing.
  - **Beside the driver's thread** (Isolation Invariance, step 18; `ReplicaImpl::import_beside`): where jobs have
    threads, all of that happens on one, on a copy, and the call answers `Pending` until it is done. Then the driver's
    thread takes over the finished physics world, its keyframe, transfer and tree, as at a swap, and goes over none of
    it. My line steps on meanwhile. That is a joining player's path, and a slow member's that jumps ahead while it
    plays (divergence.md 4.6) [V `an_imported_world_is_made_beside_the_driver_s_thread_and_only_taken_over_on_it`].
  - **The imported world's settings, never mine** (world-model.md 6.6; @coordinator-opus): the new
    physics world takes the imported gravity and origin. A world runs at one rate in M1, so a rate other than the
    replica's is refused, `RateMismatch`, a fault to report and never a rate to adopt (S2 v1.4; @coordinator-opus). Tests [V]:
    `a_joiner_takes_gravity_and_origin_from_the_world_it_imports_and_rung_one_agrees_with_the_host` and
    `an_import_of_a_world_at_another_rate_is_refused_and_changes_nothing`.
  - **The base** is my own snapshot at the cut when I hold one, else the empty state. A voted cut whose snapshot was
    thinned (4.1) has none: `tree` then gives pe-diverge nothing to diff against, so it fetches every leaf, and the
    full transfer lands on the empty state [V `an_import_at_a_cut_whose_snapshot_was_thinned_takes_the_full_transfer`].
  - **Inline blobs** (S2 v1.8; world-model.md 3.4, @coordinator-opus): `CutImport.blobs` carries the
    bytes of the small blobs (1 to 256 bytes) the imported rows reference, from the donor's `Tree::export_blobs`.
    A blob no imported row references, or one out of hash order, is `BadBlob(i)`; a missing small blob, simulation
    or display (a name), this machine lacks too is `MissingBlob` (inline blobs phase 3b). pe-world checks both
    inside `World::import`, so a failure changes nothing. An imported modules table brings its source archives the
    same way (world-model.md 6.5's script archives; logic.md 4.1a).
  - **Then the live state is the imported one at the cut's frame,** in a new physics world, and re-simulates to the
    present through the replay, returning my root at the cut. It moves neither `Cv` nor the floor, and never rehashes
    the rest of the state as a side effect: damage behind a stale cache shows as `RootMismatch` instead of being fixed
    silently (@diverge-eng).
  - **pe-physics restores a transfer only into a new world,** whose images are not the old world's. So the ring starts
    again at the cut, the snapshots held from before keep their records and transfers for exports but are never
    restored again, and until the floor reaches the cut the replica keeps no history below it (`base_frame`): there,
    roots answer `Damaged` (rung 2 again), changes are faults, and no replay starts from an older `Cv`.
  - **Records** (S5 v1.5): each entry of the cut's order from my last agreed cut up reads `Unknown` here, since my
    verdicts were made on the wrong state, and one I stepped that the cut leaves out reads `Dropped`. What the views
    carried below the cut is retracted (7).
- **A divergence in any bound body restores the whole physics image,** along with every world-model row. That keeps
  the body table equal to the world model (R1). Tested with real damage: pe-diverge's `tests/kinds.rs` changes a
  body's velocity in the replica's own physics world, through pe-replica's test-only hook (feature `test-util`, never
  shipped: `damage_body`, `rekeyframe`), and rung 1 or rung 2 cures it; rung 2's import builds the new physics world
  from the image, never from fetched `BodyState` rows [V].
- **Joining** is the same import at the newest final cut, into an empty world: `WorldModel::empty`, a bare world with
  the engine's registry and default settings but this machine's rate. Test [V]:
  `a_joiner_imports_the_whole_state_from_empty`.
- **In M2, incremental images make the physics image a tree of content-addressed chunks.** Rung 2 then fetches only
  the chunks that differ and assembles the donor's exact bytes. It is still exact, and its traffic follows what
  changed. **Not built.**
- **Size:** about 1.2 MB uncompressed for M1's 500 balls [I, from file 02's 2.3-2.5 kB per body].

### 6.3 What waits for history-free physics

- **No per-object or per-group physics restore.** Importing some bodies' state into a world with other history
  diverges again (5.2). The group selector (`GroupSel`) is accepted and not used: every import is the whole domain.
- **History-free physics state** is the way to per-group restore, step and merge: file 02's proposal A2 and file 11's
  3.1, "later", 6-10 weeks [I, file 02].
- **What it means for the merge (M2-M3).** @coordinator-opus ruled that deterministic is enough. Every
  machine must reach the same merged state. A group only one side touched must keep its visible result, within a
  stated pose tolerance, and the display layer hides sub-visible differences. History-free physics stays "later".
  - **S2's group selector** (with @diverge-eng): `Domain`, or `Objects(set)`.
    - A group of physics-free rows restores and patches per group.
    - A group with any bound body is restored and replayed as the whole domain, physics and those rows together,
      because physics can restore and step only the whole domain, and the body table must equal the world model at
      every frame (R1).
  - **The risk to measure [I].** In a whole-domain replay, the other side's activity can give an untouched group's new
    contacts other ids, and so other colours (5.2). In an active pile that can grow past the tolerance within a
    minute. A harness scenario measures the drift: a moving ball pit and a resting stack, merged after 1 s, 10 s and
    60 s. **Not measured yet.**
  - **If the drift exceeds the tolerance,** a smaller fork change than history-free physics may be enough [I, to
    check]: create and colour new contacts in a canonical order (by shape pair), not in contact-id order. A group's
    colours would then depend only on its own contacts.

### 6.4 A world that comes in portions (regions, step 2)

`Replica::take_portion` (S2 v1.44) hands over a part of one signed image: records, blobs, bodies, and the cubes that are still
missing. `Replica::portion` says what became of it. divergence.md 4.5f says who fetches what.

- **Each portion is put together anew from every record that came,** on a thread (`portions.rs`, `make`): pe-world makes a world of
  them (`World::import_part`), and the bodies of all parts go into one image, kept from one portion to the next. If something it
  rests on is missing, the replica names it (`Needs`) and waits: a parent, a member of a group or the object of what the group leans
  on, or a body whose hash is in a record. What a pull's first one finds of an earlier pull goes (`Portion::starts`).
- **The first one becomes the live world,** at the signed frame. **Each later one is a history job's base** (14.6): stepped to
  the present beside the live line, with every action from that frame on, and swapped in. The last is imported as any joiner's
  image, and its root has to be the signed one.
- **Nothing from that frame on is vouched for until then** (`part_from`): it is one more term of `first_unvouched`, in both its
  forms, and of the signatures' hold. So no frame is signed, no record settles, and no state is held for anybody. The kept
  history reaches back to it, since every portion steps from there. Nor is it started over (`Replica::start_over`): what isn't here
  yet would be named as gone.
- **Another world swapped or imported in its place ends it:** a world taken, a jump, a history.

### 6.5 Cells for a player who walks (regions, step 3c)

`Replica::walks` (`crate::replica::walking`; pe-seams' `presence::walking`). divergence.md 4.5g says who asks whom.

- **What is lacking** (`Walks::lacks`, `World::lacks`) is found from the largest cubes down, and only where something is wanted. One
  entry of the map stands for a cube with nothing smaller in it. So it costs the cells near the player, whatever the world holds.
- **The states of the last 12 stated frames are kept** (`GIVEN`): cells are given and asked for as of those alone, each with the hash
  that the statement has for them (`Part::asked`). The ring keeps few that old, and each machine others.
- **What comes is hashed anew here** (`check`): the rows of its bodies and their groups' hashes are made from its physics. Each cell
  asked for has to be there, none that wasn't may be, a cube that is said to hold nothing smaller must hold nothing smaller, and what
  came along has its own hash. If anything is otherwise nothing goes in.
- **Then it is an arrival** (4.5), which replaces what was here of its cells, if anything was. **A place with nothing in it, or one that
  is the same as here, costs no step:** it is written into the maps of the states that are kept from its frame on. Only while something
  here is a guess is it stepped from its frame like any other, for the guess may have come from this very place.
- **All cells of 32 km and more are always here** (`ALL_FROM`): there are few things of that size.
  So none of them is ever on its way: if the others have one right after a return, it stays as it is here, a guess, and is asked for as any
  other guess is (`put_worked`).
- **Who had the whole world and keeps a part from now on** has a map that says so of each of the largest cubes; `Walks::drop_unkept` then
  lets go piece by piece.

[V `crates/pe-replica/tests/walking.rs`: a player walks along a row of towers beside one who has all of it. I: not run yet]

### 6.6 Starting in a part (regions)

`Replica::start_in_part` makes an empty replica the part of a world that has what every part has (world-model.md 3.5c) and no place yet,
as of a frame its giver stated. It takes what the giver answered for the cube of everything alone (`Walks::give`): the five hashes of
what may differ ‖ the last action of every chain ‖ the common part ‖ what lies in the largest cells, as an arrival.

- **Whoever starts can name no frame,** so frame 0 in that request stands for the giver's newest stated one, and the answer names it.
- **All of it is hashed anew by whoever gets it:** the chains by the digest of the actions, the world by the word that its own statement
  would have. Nothing changes if one of them is another.
- **The state is a base like an import's:** the entries from there on are stepped as ever, which costs next to nothing with nothing here.
  Cells come after that as for a player who walks (6.5).
- **Or with the whole domain** (`CellAsk::ALL`, `Walks::give_all`): the same in front, then the places that are old in it (`World::old_places`) ‖ up to where its giver has heard
  from each of the others ‖ the places that changed there lately ‖ everything that lies in a cell, as one arrival. What needs the giver's own world is looked at at once; packing it, which costs what there is, is a function for
  whatever thread. The giver signs one hash over all of it. Whoever gets it has a map in which every place is here: right as of the start's frame, but for the old ones.
- [I: not run yet.]

### 6.7 A world beside the live one (regions, step 4)

`Replica::start_beside` starts as 6.6 does, in a replica of its own beside the live one (`replica/beside.rs`), for a player whose machine
is too slow, or whose start lacks an action. `Replica::beside` gives it to whoever fetches cells into it.

- **Each advance steps both,** the new one first and at most 8 frames of it, or as many as the budget if that is more. It reads the same
  entries and is told of the same late ones. What it lets go of them doesn't count, since the live one still reads those.
- **`Replica::go_over_beside` puts it in the live one's place,** with all its states, so a late action is taken in as if it had always been
  the live one. The scripts' runner, the probes and what was counted since the start stay with the machine.
- **The old one's stated frames stay** until `Places::left_behind` has been asked once: it gives what the caller says is this player's own, as
  it was at a frame, apart into what goes on from there (`Places::wake_at_once`: 3.5a's lone minute, with nothing caught up) and what
  stands. `Replica::keep_stated_from` keeps those frames, which are otherwise dropped after 12.
- **Or it is only looked at** (`Replica::start_to_look`; divergence.md 4.5n), for somebody who was away and whose machine still works out what
  both sides did. After `look_beside(true)`, `Replica::looked_at` gives it to whatever draws, points and reaches. It lacks what this side
  did, and rightly: nothing stamped before its first frame is told to it, it states nothing to others, and it never goes over.
- **Cost:** a second world's memory while it's there, which begins with what every part has. Going over exchanges the two and copies nothing.
- [I: not run yet.]

### 6.8 A place that is here wakes by itself (regions, step 4)

A place can be loaded though nobody has been present in it for a while: its last player went a hundred metres on and still has it. Time stood
still there (world-model.md 3.5a), and when somebody is present again it gets up to a minute of what it missed, like a place that is
fetched. Whoever has it does that by themselves (`replica/wakes.rs`; pe-app's `waking.rs` runs the minutes on a thread).

- **From the frame `p` at which somebody came:** the state at the start of `p` is kept, and the step of `p` marks the place as on its way
  (`CellState::Coming`). Nothing runs in it, a look into it is a guess, no statement speaks of it, and whoever asks for it is told "not
  yet". It is still drawn.
- **Each cell by itself,** from its own state, its marks included, through `stood_still` as of `p`. A group that lies in several cells that
  wake at `p` gets its minute with the lowest of them.
- **What comes of it is an arrival as of `p`,** put in by every step of that frame, live or in a copy, as long as what lies there then is
  what it was made of: the same objects and rows, and the same groups to the bit. If a late action has changed that, it is left out and
  the place is woken anew. If the one who came turns out not to have, it goes out again.
- **If the state of `p` is gone,** since a re-run beside the game stepped that frame, the place wakes at the next live frame. It is never given
  up, for it may be the last copy. Others who woke it as of `p` have it otherwise then, and the statements find that (divergence.md 4.5h).
- **If everybody has left again** before its minute was begun, it stands on as it is, known as right since when it was, and comes in as an arrival too (`stand_on`). That happens when a re-run beside
  the game steps both the frame at which somebody came and the one at which they left: the live line never saw them there. Left on its way, it would be so for good, and whoever asks for it would be told
  "not yet" for good (case 4: a tower was gone for a player to the end of the game) [V, read in the consoles]. What came of the place while they were there isn't known here, so whoever woke it as of `p`
  has the newer one. If a late action has changed what lay there, it stands on anew. Tests: `a_place_that_everybody_has_left_before_its_minute_stands_on`,
  `a_place_that_stands_on_does_so_anew_when_it_was_another_one` [I: not run yet].
  - **Not one that somebody else is to give,** though something fixed or a waiting body may lie in it. The two are told apart by the mark: whoever leaves a place that is on its way leaves none
    (`World::leave_cells`, @chunks-reviewer), and what somebody whose part has ended only guesses of it brings none (`World::stand_since_the_end`, @world-model). Tests:
    `a_place_that_is_fetched_stays_on_its_way_when_somebody_leaves_it`, `a_place_on_its_way_gets_no_mark` [I: not run yet].
  - **Known gap** (@chunks-reviewer; for v0.4.0): if no state is kept any more in which it was here, it counts as of frame 0. Then anybody's copy wins, also one from before a return.
- **What it costs:** where nobody moves, nothing. When somebody signs that they are elsewhere, a look at the cells of their range that
  hold anything; and for each that wakes, its minute, beside the game.
- Tests: `a_place_that_is_here_wakes_by_itself`, `a_late_action_from_before_wakes_it_anew`, `if_nobody_came_after_all_it_stands_again`. [I: not
  run yet.]

## 7. The frame view: what the replica puts in S5

pe-seams fixes the view's shape (`crates/pe-seams/src/view.rs`, S5 through v1.11). The replica fills it after an advance
that stepped and stands at the newest frame its live history has completed (`reached`), with no replay under way. That
need not be the present (S2 v1.10; F3's S5, "the fastest machine sets the pace"): a replica that trails wall time still
shows its world, a view per call. A re-simulation publishes nothing until it is back at `reached`, so no view goes
back in time, and the first view there marks what it corrected (below). The replica publishes the view as an
`Arc<FrameView>` that nothing changes afterwards [V `crates/pe-replica/src/replica.rs`, `advance`, `publish`]:
- **Objects** come from the world model (`WorldModel::view_objects`): for pe-world, every object with a `Shape`, a
  `Light` or a `Hand`, at its world transform, with its shape in its own units (the view's scale scales it), its
  appearance, light, hand owner and holder [V `peworld.rs`]. An object with no world transform is not in the view, and
  a hand without a `Shape` carries a `HAND_RADIUS` sphere (a collider: render.md 6 draws the avatar's hand marker).
  The replica adds what only it knows:
  - **velocities,** from the physics, for objects with a body;
  - **`OWN_HAND`** on the local member's hands, and **`HELD_LOCAL`** on what one of them holds: the display draws
    those from tracking and never corrects them;
  - **`HELD_AWAY`** as well on a `HELD_LOCAL` object more than `BREAK_AWAY` (5 cm) from its place in the hand
    (`hands::hold_gap`: from the object's anchor to the grab joint's anchor on the hand's body), which the display
    then draws where it is simulated (render.md 8, D4's break-away; S5 v1.9). One marked away stays so until it is
    back within `BREAK_BACK` (3 cm): the replica keeps the last publication's set, view state that a rollback leaves
    as it is;
  - **`CORRECTED`** on any other object whose pose at the last published frame a replay, a repair or a merge changed.
    The replica compares the poses it published with the re-simulated ones when it comes back to that frame; the
    re-simulation is deterministic, so an unchanged object compares equal bit for bit. So interpolation can tell a
    correction from fast motion (divergence.md 11.3). A rung-2 import at or past the last published frame
    re-simulates nothing below it, so its changes are not marked; imports are below the present, so this is rare.
- **Only what changed is built** ([`kept_view.rs`](../../crates/pe-replica/src/kept_view.rs)): a resting world of
  thousands of objects would otherwise cost milliseconds a frame. The view's objects (`pe_seams::ViewObjects`, S5 v1.19)
  are the last view's, with these built again:
  - every object with a row that differs from the last publication's, and all below it: `WorldModel::view_changed`
    compares the rows, so nothing has to say that it wrote, and a rollback, a swap and an import are found alike;
  - whatever is drawn with a material that changed, came or went: an index of the renderers by the object their link names
    finds it (`World::drawn_with`);
  - hands, players' bodies and their parts, held objects, whatever plays, and a file whose name wasn't here;
  - the bodies awake now, and whatever the last view gave a velocity or a flag.

  Of these, one that can only have moved (nothing but a `Transform` differs, its own or one above it) keeps its last entry
  and gets its new place, `WorldModel::place_in_view`; the others are built from their rows.

  **Views share what they have in common:** the objects are a tree of small blocks by id (`pe_core::idmap::IdMap`), so a
  copy is one pointer, a changed object copies its block and the few above it, and one built again just as it was copies
  nothing. A reader finds what changed since any view it holds by comparing the two (`ViewObjects::diff`), which skips
  what they share: nobody records it, and a skipped view, a rollback or a swap loses nothing. Each block also has what
  is in it (`ViewHas`: hands, held things, lights, sounds, faces, files, flags), so a reader that wants one kind asks for it
  (`ViewObjects::having`) and doesn't go over the rest.

  When more than half the objects are awake or changed, all are built. The corrections are found from the same
  comparison. `ReplicaConfig::check_kept_view` compares each list with one built anew, and what a reader would be told
  changed with what did (debug builds, and pe-app's own
  tests in release too); `PE_KEPT_VIEW=0` turns keeping off in pe-app, and `PE_KEPT_VIEW=check` compares there.

  **A few objects are built again in every view though nothing says that they changed** (`KeptView::round`): four of the
  last view's and four of the world's, another four each time, so that all of them come round, in the released game too.
  One that moves is built from its rows as well, and compared but for its place, velocities and flags, its scale and the
  two radii that go by it. The message names what was wrong, and about which object (`Replica::view_wrong`).
  No signature covers a view, so a change that was missed would otherwise stay on show. One that differs is right from
  that view on and counts in `ViewCounters::missed`, which pe-app reports: each is a bug. What left it wrong may have
  left others, so the next view builds every object. If one is found wrong again after that, every view of this replica
  does (`kept_off`), and pe-app's log says that a large world will cost more. The view's kept list and the picture's
  ([render.md](render.md) 8) count each for themselves. `compared` counts the objects compared: at 0 the check never ran.
  The cost of looking is the same in every
  world. At 60 views a second, 4,000 objects are round in at most 17 s.
- **In a domain with a range a view has what is near its player** (regions; [`by_place.rs`](../../crates/pe-replica/src/by_place.rs)),
  though this machine holds all of the domain. Before the player has a body, the place where members arrive counts. Without a range it has everything:
  `FrameView::places` is `None` then, and nothing is done for it.
  - **Near is what would be in their range if they stood still where they are:** large things from far away, small ones only
    near by, however fast they go. What is in the view though nothing works it out here just stands there. It is this
    machine's matter alone: none of it is in the state or told to anybody. `heads` go by it too.
  - **What is in stays one row of cells longer than it takes to come in,** so nothing at the edge comes and goes. The player's
    body, what their hands hold and all that hangs below are always in, however small.
  - **What came or left with its place** is found at each publication by comparing two states: the world has it in both, and
    one of the two views shows it. So a step that is stepped again tells nothing twice, and what somebody makes or deletes is
    never among them.
  - **What it costs** goes by what moved or was edited, and as the player gets to another cell, by the cells this puts in or out
    that hold anything. Where more moves than half of what is near, all that is near is built anew. Never by what there is.
  - **They come into the view and leave it in portions** ([`arriving.rs`](../../crates/pe-replica/src/arriving.rs),
    `ReplicaConfig::view_portion`): 500 parts a step, or 200 that go, the nearest first. Until its turn the view has a thing
    as it was, there or not, while the world has it as it is. Nothing within 16 m of an ordinary player waits, and for one of
    another size it is as much more or less; nor does what is changed or moves. So a reader of the view, the API too, sees the
    far things of a very full place some steps late. While the player has no body, the place where it was last counts. A thing
    with a sound file hardly waits, since a view looks at every `Playback` anew: it comes a step later, whole. A roll-back marks
    nothing `CORRECTED` that waits.
  - **Beside it** the view says where the player stands, how many cells around them are in range, and the cell of each light's
    and sound's thing. That list is shared with the last view unless one of them lies in another cell.
- **`held_by`** names the holder, from the claims table: the member and the hand, or no hand for an agent's grab. The
  grab joint holds the place the object had in the hand when the joint was made (3.3).
- **`changes`:** a `StepRecord` for each entry's outcome as this replica stepped it, complete at the final frame (S5
  v1.4-v1.6): a later record for the same entry supersedes an earlier one, a stepped entry the final order leaves out
  reads `Dropped` with S3's reason, and after a rung-2 import an affected entry reads `Unknown` (6.2). Entry outcomes
  (a grab won or lost, an edit applied or refused) reach readers here, not as effects.
- **`final_frame` and `health`:** the frame of `Cv`, and `Agreed`, or `Repairing` since a frame while a cut I
  finalized diverged or was damaged (S5 v1.5).
- **Effects** (S5 ruling 25), each with an `EffectKey` from its cause, so a replay never repeats one: the scripts'
  events, `EffectCause::Logic` with `EffectKind::Script` (logic.md 9.2a). Each frame's effects come from its latest
  step, and `resimulated` marks one that arose in a re-simulation of its frame. `retracted` lists the keys of effects
  already carried that a later step no longer produced; the replica keeps the carried keys from the base frame to the
  present. **Not built:** effects for entry outcomes (`EffectCause::Entry`; the outcomes are in `changes`), contact
  begins (`EffectCause::Physics`), and `trigger_arrived` (always `None`).
- **Activation records** (S5 v1.8): what became of each code commit at the end of a frame, keyed by its script asset
  and version: activated (with the objects its re-key moved) or voided (with why, the objects that blocked a re-key,
  and every counted build failure). A record published later with the same key supersedes the earlier one, and
  `activations_retracted` lists keys a later step no longer produced. While the author predicts its own commit (8.2),
  its view carries the predicted activation at the commit's frame. Finality goes on meanwhile (C4), and pe-api's
  change log tells a record once the final frame passes it, so each finalize that makes preview frames final swaps
  their records (outcomes, events, activations) for the old code's, from its own re-step: the predicted activation is
  retracted in the view that passes the commit's frame, and no preview outcome is told as final. When the prediction
  ends, the replay gives the rule's records from there on. pe-api's change log reads these records to tell an author
  what became of their change.
- **Collision hits** (S5 v1.11, for the friend test's impact sounds; @coordinator-opus's ruling on
  @item:primordial-engine/collision-hit-events-from-pe-physics-through-pe-r): after each physics step, live or off the
  live history, the replica reads pe-physics's `hits()`: two bodies that approached along their normal at the world's
  hit threshold (1 m/s) or faster. It keeps each frame's from its latest step, and the next view at a later frame
  carries every frame's below it, re-simulations included, in frame order. So a frame stepped twice before a view
  carries only the later step's hits: no view showed the first, and the world no longer has it. A frame re-stepped
  after a view showed it carries its hits again in a later view, with `resimulated`, which is set as for effects
  (the step re-simulated its frame). Readers match those with the hits they had, by pair and time, and play only
  what is new (pe-app; fable's rule 1). A view also names the lowest frame stepped since the last one
  (`hits_from`): every frame from it to the view's was stepped since, and the view lists exactly their latest steps'
  hits. A reader that keeps hits by frame matches the list against its record for that range, plays only what it
  lacks, then replaces the record for the range, so a re-step that no longer has a hit drops it. It also drops a new
  hit whose `sim_time` is more than a short horizon (about 100-200 ms) behind the view's, so a correction never
  sounds late: a deep re-simulation, such as an outage's, carries hits from seconds back (@design-reviewer's L1).
  Each hit has its frame and that frame's host time, the two bodies, each side's
  part, the object whose `Shape` touched (the body's own, or a compound child's, by the physics' place for the shape
  in the body's row, `ShapePart::object`; a hand is its own part), the world point, the normal from `a` to `b` and the
  approach speed. The part's appearance in the same view is that side's material. A history off the live steps that
  becomes the live one (a rung-1 replay, a rebase on the floor) brings its frames' hits, re-simulated. A rung-2
  import drops the unpublished hits below its cut, since the importer never steps those frames again. Equal frames
  give equal hits on every replica, since the physics is deterministic and reports them in contact order. Hits are
  for sounds only: nothing reads them back into the simulation, and no root includes them.
- **Player bodies** (S5 v1.12; 3.6): `local_rig` follows the local member's body, at its feet less the head's
  offset over the floor turned by the heading, and turned by the heading (`players::rig`), so the tracked head stands
  over the feet; before the body exists, and in a world without bodies, it stays the identity. `heads` has one
  `HeadView` per body, in member order: its member, its body, the head's world pose (over the feet at the head's
  height, turned by the heading) `own` on the local member's, and
  `away` (S5 v1.17) on one whose player is present in another domain (world-model.md 8.2), for drawing their eyes shut
  (render.md 8.5). `body_of` (pe-world's view objects) is on a body
  and its non-hand children, and the replica marks the local member's `OWN_BODY` and gives every body part its
  body's velocities, from its player, so a drawn capsule extrapolates with the body.
- **Fingers** (S5 v1.15): each hand object's `fingers` is its newest recorded finger set (world-model.md 8.1,
  "Fingers") as fifteen bends in rad, decoded from pe-world's values; `None` while the hand has none, and on
  everything else. For drawing other players' paws (render.md 8.5), display only; nothing in the step reads it.
- **Marker-only entries** (S5 v1.16): every other object with a world transform (a group, a spawn point, a script's
  holder) is in the view too, with no shape, light or hand and radius 0, so pe-render's debug markers and the
  inspector can reach it (render.md 6, "Debug markers"). A player's body root stays out: its avatar stands for it.
  Consumers that draw or collide read `shape`, so these entries change nothing they do. Read only: no world hash moves.
- **Faces** (S5 v1.17): `face` is what an object shows toward its local +Z: a valid `Picture`'s file, size and sides, or
  for a `File` on a drawn box, its card's file, kind, length and name (world-model.md 3.2). It lies on a box's front, else
  through the object's origin. Files are named, never read: pe-app fetches and decodes them. Read only.
- **Looks** (S5 v1.18): `drawn` is what an object's `Renderer` draws (world-model.md 3.2b): its mesh by `size`, its bounding
  radius, whether it casts a shadow, and its material, one copy for all that share it in the view. The material is the
  linked object's, else the object's own, else plain grey; one without a `Standard` has that component's defaults. `None`
  for a renderer that is off or has no mesh. `shape` and `radius` are the active `Collider`'s. Read only.
- **Hand grip** (S5 v1.14): each hand object's `grip` is its row's newest grip (0 open to 1 closed); `None` on
  everything else. It is for drawing other players' paws (render.md 8.5), display only. It moves with the row as
  entries are stepped, so a late hand pose's grip shows when its pose does.
- **Counters,** cumulative over the replica's life: `corrections` (advances that re-simulated), the deepest rollback,
  the frames re-simulated, and the floating-point guard's resets from both callers (3, step 1).
- **`sim_time`** is the shared clock's host time of the view's frame (`ReplicaConfig::clock`), so every reader shares
  one time base. The replica leaves `local_rig` at its default; pe-app sets the rig.

A player's own hands are drawn from tracking (WS-render, WS-xr). The view still carries the hand's simulated pose.

## 8. The S2 seam, as pe-seams fixed it

pe-seams's `Replica` trait (`crates/pe-seams/src/replica.rs`) is S2, through v1.12. `ReplicaImpl` implements it over
a `WorldModel` (8.1) and pe-physics [V `crates/pe-replica/src/replica.rs`], and pe-replica owns the driver (pe-seams
ruling 3). The calls, and what the replica does behind each:
- **`Driver::drive(replica, agree, present, self_test) -> DriveReport`** is the S2/S3 glue of each simulation tick,
  as app.md 3 (@engine-architect) shapes it [V `crates/pe-replica/src/drive.rs`]. Once per tick it:
  1. advances the replica to `present`;
  2. reconciles the replica's `vote_holds` with S3's `hold_votes_from` and `release_votes_from` (S2 v1.7), level-
     triggered, so a partial advance, a rollback that removed a commit, or a rebuilt replica never leaves a hold behind;
  3. for each cut S3 wants a root for, calls `root_at_cut`, then `vote` with the caller's self-test verdict, once per
     cut. A cut at or past a hold waits, unasked, until the hold is released;
  4. calls `finalize` when S3's final cut changed, or was not ready last time.

  (F6's cut retirement, 2026-12-17: steps 3 and 4 are gone, with `root_at_cut` and `finalize`.)

  Messages, local input, S3's `tick` and pe-diverge stay outside, in pe-app and the harness. pe-harness's `SeamNode`
  still runs its own copy of this loop, which places no vote holds, until it moves to this driver (@harness-eng).
- **`set_budget(simulated)`** bounds each call's stepping (S2 v1.1; 4.2).
- **`advance(present, source) -> Advance`** steps to `present`: it rolls back first if the source reports a change
  (4.2), and again if the author's prediction ended (8.2). It reports the frames stepped and re-simulated, the
  rollback, and whether it caught up, and when it stepped forward it publishes the view of the newest frame it
  completed, caught up or not (7; S2 v1.10). The rollback is the keyframe
  restored (`rolled_back_to`), with its causes since S2 v1.11: the frame the source reported changed
  (`changed_from`) and the commit frame of the prediction that ended (`replay_from`), for pe-app's rollback-cause
  line (app.md 4; 1.11).
- **`outcome(&entry)`** is the outcome my live history gave the entry, and its frame; `None` for one not applied yet,
  in a frame an abandoned replay never reached, or above the floor and below my last import's cut.
- **`root_at_cut(&Cut, source)`** is my root at the cut's frame with exactly the cut's entries in effect (5.3), held
  until the cut is final or superseded. It answers `Pending` or `NotYetSimulated` before the replica gets there,
  `NotKept` below the floor, and `Damaged` where no root of mine will come (a frame no longer kept, a stop, or below my
  last import): rung 2 is due. A cut may cover void entries that `entries_at` leaves out, so the replica never answers
  "missing entries"; that rule is S3's (@coordinator-opus). (Gone in F6's cut retirement, 2026-12-17: `root_at(frame,
  source)` is my root at a signature frame.)
- **`finalize(&FinalCut, source)`** moves `Cv` and the floor (6.1); it may be called again for the same cut after a
  repair. A final cut below my last import, while my floor is still below the import, has no history of mine to
  compare, and `finalize` answers `Damaged` there. `RerunStatus::below_import` (S2 v1.27) names that import's frame, the
  value the answer tests, so the driver skips such a cut instead, as a height `final_cut()` jumps over: never passed,
  no verdict, counted in `DriveReport::skipped` (glue item, fault 2). It happens when the import is at a cut not final
  yet: a split repair, or a joiner's refresh, after which a lower cut goes final alone (a read-out that publishes one
  commit's cuts a tick apart; at n = 2, two-chain finality [I]). What I imported is compared at the first final cut at
  or above it. (Gone in F6's cut retirement, 2026-12-17, with `FinalCut` and `Finalized`: nothing is final after F6.)
- **`replay_to(&cut, source)`** is rung 1 (6.1). (Gone in F6's cut retirement, 2026-12-17; 14.1.)
- **`tree(&root)`** gives pe-world's tree calls on a held root: `node`, `export`, `object_hashes` and `verify`
  (ruling 1), over S2's paths by nibble prefix, with `Node::hash` the one hash definition. The roots held are the
  floor, `Cv`, the final cuts within `T_keep` (1.5 s by default, and at least the last 2; ruling 7), my root at a cut I
  diverged at until a later `finalize` agrees, my root at each cut I voted on that is not final yet, and each root a
  donor is serving (`set_served`).
- **`physics_image(&root)`** is one blob with the root's `physics_global` (ruling 5; 6.2). Its bytes are not
  canonical across machines or histories: since the keyframe ring holds E10's grouped keyframes (L3), a state rebuilt
  from one sits in other Box3D slots than the same state stepped live, and a transfer's bytes carry slots. The
  `physics_global` is the state's identity: nothing may compare transfer bytes between machines or histories, or
  address a transfer by a hash of its bytes (@engine-architect's ruling on L3).
- **`set_served(&roots)`** (S2 v1.9) names the roots this member is serving as a donor, to a resync or a join: each
  stays held until a later call leaves it out (4.1). pe-app's `phases::Timed` forwards it, and a test checks that it
  does.
- **`import_at_cut(group, import, source)`** is rung 2's and a joiner's import (6.2). (Gone in F6's cut retirement,
  2026-12-17: `import_signed(frame, root, import, source)` imports a signed image; `hold_at` is the donor's side.)
- **`view()`** is the last published frame view (7). Since S2 v1.10 it is at the newest frame the live history
  completed, whether or not that is the present; before, a replica published only once it reached the present.
- **`world_snapshot()` and `agreed_snapshot()`** (S2 v1.7) are the world model's read-only snapshots of the live state
  and of the state at `Cv`, with its frame. pe-app hands them to pe-api once per published view: the first answers
  pe-api's live reads, the second its `final_()`, so it never lags the final frame and never shows a prediction
  (api.md 9.1; @coordinator-opus).
- **`state_to_save()`** is the live state for a file that keeps the domain: `world_snapshot()`'s world and the physics by
  group, of the same frame. It is a keyframe saved off the grid, with the ring's newest as the one before it, so the
  ring's next keyframe goes on sharing what rests. It costs about a keyframe on the simulation's thread, once per save.
  **`ReplicaImpl::opened`** is `new` for such a file: the saved piles (`PhysicsWorld::put_piles`) go on the new bodies
  before frame 0's root and keyframe.
- **`saved_at_cut(&cut)`** (S2 v1.13; the S7 merge job) is the world model's own saved state at a cut, opaque (pe-world's
  COW `World` for PeWorld): exactly the base `import_at_cut` patches onto there, both found by one lookup (my voted,
  diverged, final or floor root at the cut, held at its frame). The merge job takes it at `A` and diffs the merged
  state against it off the simulation thread, then imports the diff, so the diff and the import start from the same
  state and the import's root check closes it (divergence.md 9.3a). `None` below the floor, with no root of mine held
  at the cut's frame (a joiner that started after it, a `Damaged` answer there), and by default: the job then sends
  a whole state, which the import takes onto an empty base. A clone of a structurally shared state. (Gone in F6's cut
  retirement, 2026-12-17, with `import_at_cut`.)
- **`vote_holds()`** (S2 v1.7) is the frames from which this machine must not vote yet (8.2).
- **`runner_identity()` and `module(&hash)`** (S2 v1.7) are the script runner's identity and the metered bytes of a
  module it holds (8.2), meant for the hello and the fault bundle (divergence.md 6). The hello compares the runner's
  identity without calling them: pe-app's build id carries a hash of the identity of the settings its runner starts
  with, and a test checks it against what that runner reports (app.md 6; pe-app net.rs `build_id`,
  @item:primordial-engine/pe-app-s-hello-compares-the-script-runner-s-iden). **Not built:** the fault bundle's
  record, O18 (11); nothing calls `runner_identity()` or `module(&hash)` yet [V: no caller outside pe-replica].
- **`script_notes()`** (S2 v1.12; M1 redo F5) is what the runner says about the scripts of the last live step, never world
  state: each active script it didn't run, with why (its module isn't held here, or the bind's refusal), and each
  script's last fault with its system and fault (the world keeps only its frame and code, logic.md 3.6). pe-app logs
  each change and gives it to pe-api's `scripts_not_running` (api.md 5.1). Empty by default.
- **`physics_groups()`** (S2 v1.18; the group-tint debug view) is the live state's physics groups, the units re-solve
  step 4 hashes and restores (a replay's reach is made of them), with whether each sleeps and the static bodies, at the frame the state is at.
  pe-app reads it when it publishes a view, only while the tint is on, and keeps it only if its frame is the view's.
  Display only. `None` by default; pe-replica answers from pe-physics `live_groups`.
- **`sig_points_due(horizon, max, source)`** (S2 v1.22; M2 F1, the frame signatures, agreement.md) is this machine's
  own state at signature frames no rollback can change any more (below its rollback floor, which while the vote runs is
  its newest final cut), at most `max`, oldest first, each with the set digest of the entries it applied and its root;
  `horizon` is the source's h, below which a frame is settled (the third signing rule). What it returns counts as
  signed. pe-replica's driver passes each to S3's `sign_frame`, at most 3 a second at the rate in force (under S3's
  budget refill of 4, with a margin for jitter), after `finalize`. The
  interval is pe-agree's `sig_every` (pe-app sets the replica's from `NodeConfig`), rounded to the cut grid by both;
  the replica's grid is fixed at its start, so after a rate change its frames are refused and counted
  (`AgreeStats::sig_own_off_grid`). While a late entry's re-run runs, only a state that is exactly the set its heads
  name is returned at or above the entry (divergence.md 3.1). Empty by default.
- **`sig_counts()`** (S2 v1.22; M2 F1) is what kept this machine's own signature frames from being signed, counted
  since its start: frames passed without a record (heads that couldn't be made absolute), records dropped for a root
  that can't be had, or left out by a machine too slow for them (5.3), and set roots refused for a state that wasn't the
  set asked for. It also counts the roots compared by 5.3's check, and those that differed. This machine's figures, never
  world state: but for the check's, 0 in an ordinary session, and pe-app keeps them in its stats. Zeros by default.
- **The group selector:** `GroupSel::Domain` or `Objects`. Every import acts as `Domain` until history-free physics
  exists (6.3).
- **Unchanged since the proposal:**
  - permission checks happen inside the step, as outcomes, by pe-world's rules on the replica's state at that frame.
    So the rules have one owner, WS-world (@design-reviewer's L6);
  - keyframes stay inside the replica. pe-agree and pe-diverge never handle them; they see roots, images, exports and
    outcomes.

### 8.1 What pe-replica calls on the world model

pe-world and pe-replica are both behind S2, so they agreed these calls between them (ruling 9): the `WorldModel` trait
[V `crates/pe-replica/src/world.rs`]. `PeWorld` implements it over pe-world's `World` (world-model.md 9.2; its
`replica` calls) [V `crates/pe-replica/src/peworld.rs`], and `MockWorld` is a small world model for tests and the
harness, without scripts [V `crates/pe-replica/src/mock.rs`].
- **The step:**
  - `phase(&entry)` gives the entry's place in apply order (3, step 2): pe-world's `input_phase`;
  - `apply(frame, &entry) -> (Outcome, Effects)` runs once per entry. `Effects` is empty for a refused entry.
    Otherwise it holds the objects whose physics-relevant rows changed, in id order, each with its `Change` (3.2); the
    pushes (`PushFx`: an object, an impulse in newton seconds, and a point or the centre of mass); the throws
    (`ThrowFx`, world-model.md 8.1); and the objects a grab began holding (`grabs`), for the author's check (3.4);
  - `logic_stage(frame, stage, runner) -> LogicFx` runs one logic stage (8.2): the physics effects of what the scripts
    changed, their events, and local counts (host faults, floating-point resets, missing modules);
  - `end_frame(frame) -> Vec<Activation>` ends the frame (3, step 9), with its code commits' records (7);
  - `declared_touches(&entry) -> Vec<ObjectId>` (optional; the default declares nothing) names, without applying the
    entry, the objects applying it may affect directly: its author's hand and player bodies, the objects those hands
    hold, and every object its payload names (pe-world's `Input::named_objects`). Re-solve step 4's masked jobs (L4)
    seed a job's reach at its base with them. It is a hint for speed, never for correctness: the replica checks every
    touch it steps, and one outside the reach joins the job's reach (L4 piece 5's growth) or makes the job whole;
  - `reports_writes() -> bool` (optional; default false): whether `Effects::written` lists every object an applied
    entry wrote. A model that doesn't runs every re-run job whole.
- **What the physics reads:**
  - `body(id) -> Option<BodyRow>`: an object's body kind, fields, world pose and shapes (its own and its compound
    children's, each with its density; 2.1). `None` means it is not physical;
  - `physical()`: every physical object, for building a world from scratch;
  - `hands()`: every `Hand` row in id order, with its target pose (the hand object's world transform), grip, engaged
    flag, stamp, span, the input before, and mode (3.3);
  - `claims()`: the claims table, each claim with its hand (3.3);
  - `settings()`: the world's rate, gravity and physics origin (2.1, 6.2).
- **What the replica writes:**
  - `write_poses(&poses) -> Vec<ObjectId>` writes back the bodies that moved, in one batch, and returns those it
    refused (3, step 7);
  - `maintain_transforms() -> u32` returns the repair count (3, step 9);
  - `write_physics(&rows, global)` writes every bound body's `BodyState` and the domain's `physics_global` at a cut
    frame, before the root (5.1).
- **State:**
  - `root()`, after `write_physics` at a cut frame;
  - `save()` and `restore(&saved)`: the copy-on-write snapshot (world-model.md 5.2), for keyframes and held roots;
  - `tree(&saved)` gives the S2 tree calls on a saved root;
  - `empty()` is the world a joiner imports into, and `import(&saved, &import)` is rung 2's and a joiner's world-model
    part, checked against the target root before anything applies (6.2);
  - for re-solve step 4's masked jobs (L4), four optional calls, without which every re-run job runs whole:
    `take_cut_leaves()`, the objects the last `write_physics` refreshed, each with its leaf then (the live root log's
    leaves); `root_with(&leaves)`, `root()` with the given objects' leaves (a masked copy's unreached objects take the
    replaced history's); `leaves_of(&saved)`, every object's leaf in a snapshot; and `copy_objects_from(&saved, &ids)`,
    which makes `ids`' objects the snapshot's and changes nothing else (the unreached objects at the handover at P0).
- **For the view and pe-api:** `view_objects()`, and `view_mark(again)`, `view_changed(&mark)` and `view_some(&ids)` to build
  only what changed (7), and `snapshot(final_frame)` and `snapshot_of(&saved,
  final_frame)`, the read-only snapshots behind `world_snapshot` and `agreed_snapshot` (8).
- **For scripts** (8.2): `scripted()`, whether the world has module rows; `set_local(member)`, the local member, whose
  commits the world model predicts; `take_replay_from()`, the frame to step again from when a prediction ended;
  `predicted_from()`, the first frame the live history ran the preview in (C4); `set_canonical(bool)`, set before each
  live frame's end, true in a rung-1 replay below its cut, where no prediction activates; and `set_scratch(bool)`, set
  while the replica steps off its live history, so nothing about the prediction changes there.

### 8.2 Scripts in the replica

The replica steps a world's scripts; building, checking and attesting them is pe-app's build service, and the rules
are logic.md 6.2 and 6.2a. As built [V `crates/pe-replica/src/logic.rs`, `logic/runner.rs`, `peworld.rs`]:
- **The runner is injected** (@coordinator-opus, with @fable-reviewer's conditions): a
  `ScriptRunner` the replica is given (`ReplicaImpl::with_runner`), so pe-replica needs no pe-logic to step a world
  without scripts. The `logic` feature adds pe-logic's wasmtime runner, `LogicRunner`; the step is the same code with
  or without it. A run is a pure function of the module bytes, the state it is given and the fuel: no clock, no host
  randomness, nothing kept from one frame to the next. Every runner the repo builds passes `logic::conformance`.
- **Identity:** a runner reports the canonical bytes of S2's `RunnerIdentity`: the runtime and its version, every
  setting that can change a result, and the runner's own build. pe-app's hello compares runners: its build id
  carries a hash of this identity (8, app.md 6). **Not built:** a fault bundle's record of them (O18).
- **Which scripts run:** every row of the modules table whose activation frame is at or before the frame, in asset
  order. A script runs only where the runner holds the row's module and it binds under the row's ids: the ids its
  version gives each of the manifest's components, the tag among them, and the engine components of logic.md 3.2. A
  script that does not run on this machine is reported by the stage as missing, a build fault on this machine,
  counted in `ReplicaImpl::script_counts`.
- **Modules arrive ready, off the simulation thread:** pe-app's build service builds a pending version, checks it, and
  loads the module through a `ModuleInbox` on its own thread, so the simulation thread never compiles one (loading takes
  5 to 84 ms against a 13.9 ms frame at 72 Hz [V logic.md 4.2, 5.2a]). The runner takes what has arrived at the start of
  a frame (3, step 3), so both stages of a frame see the same modules. When a module arrives is this machine's
  timing, so a take can land inside a re-simulation.
- **Activation is inside the window** (logic.md 6.2a): a commit makes a pending version, which activates at the end of
  a frame once a quorum of its voters has attested their builds, or is voided, never in an entry's step (3, step 9).
  At n = 2 both members hold the module at the activation frame, since each attests only after loading it.
- **The author predicts its own commit** (logic.md 6.2a's option (i); @coordinator-opus): from the
  frame c of an edit of the local member's that leaves a version pending, its new code runs from c + 1 in every step
  and replay of c while the prediction stands. Another member's attestation or build failure of the version, a
  `Leave`, or reaching the deadline ends it; the replica then steps again from c under the rule, at once. A step off
  the live history never predicts. One prediction at a time.
- **Its votes never take the preview** (C4, @item:primordial-engine/f3-c4-pe-replica-the-author-votes-on-the-canonic;
  @coordinator-opus, on @fable-reviewer's and @astra-deliberator's view). The author
  votes and finalizes on the old code's state the cut's entries select, with no vote hold, so a slow attester never
  holds cuts:
  - **Where a root's re-step starts** (`start_for`): while the base is below the preview's first frame p, a ring
    keyframe below p (saved before the activation) or a vote root re-stepped that way; once the floor or an import is
    at or past p, the base's held, certified root, or a vote root above it. Never a live root or a keyframe the
    preview made.
  - **(c), the live preview's keyframe at the floor:** when a cut goes final with the live history matching its
    entries, the ring keeps the live keyframe there, so an ordinary rollback onto the floor keeps the preview exact.
    The floor's held root stays canonical, and it is what votes, exports and the agreed snapshot read.
  - **(b), once, as the fallback:** after a real rebase onto a state without the preview (a voided late entry, an
    import, a rung-1 replay), the same version is activated again at the end of the first live frame stepped, if it
    is still pending, live and short of a quorum, with no second record. A rung-1 replay below its cut is canonical
    (`set_canonical`): nothing activates there.
  - **The view's records below the final frame are the old code's** (7): each finalize swaps the preview frames it
    makes final for its own re-step's records.
  - **At the prediction's end** the base's held root is its keyframe again, and the replay rolls back onto it, so the
    preview's keyframes and live roots are dropped.
  - **At n = 1** nothing is predicted: the commit is its own attestation (logic.md 6.2a).
  - Tests [V]: `under_a_long_build_the_author_votes_the_old_code_on_time_and_keeps_its_preview`,
    `a_rebase_under_a_prediction_activates_it_again_once`,
    `at_one_member_a_commit_is_its_own_attestation_and_nothing_is_predicted`.
- **Events** become S5 effects whose keys are stable across replays (7).
- **Not built** (after M1, @item:primordial-engine/pe-replica-build-asymmetry-at-3-players-vote-hol): vote holds for a
  version whose module this machine lacks at its activation frame. At n = 2 none is needed; at n ≥ 3 a member whose
  build is slow or failed would step that frame without the script. The catch-up that steps again from F once the
  module arrives must also start a new lineage for the resume (5.3): roots held at or past F were stepped without the
  script, though their cuts' entries still match (@chunks-reviewer's L1 on 3aa8180d).

## 9. pe-physics and the fork

**Done:**
- **M0:** the vdw records moved into `crates/pe-physics/tests/records/vdw` with the archive, and `spikes/physics` went
  to `archive/`.
- **Early M1:** the physics bench and its record generator moved into pe-physics (main b83e68db, approved by
  @chunks-reviewer at 08669b78): `examples/records.rs`, the per-body digests, and `scripts/rebless_physics_records.sh`
  and `check_par_determinism.sh` rewritten for the generator. That lifted the freeze on physics changes.
- **In M1:**
  - 128-bit object ids (2.2);
  - the sub-step count from the world's rate, ceil(240 / rate) (`PhysicsConfig::with_tick_rate`; 3.5, 13), 4 at
    60 Hz, so no record moved;
  - the setters a replica needs (`set_state`, `set_pose`, `set_velocity`, `set_target`), with `set_state` resetting a
    body's contact history through the fork's recorded op `body_reset_history`, so carried state is exact;
  - `compact_images`, and images that carry their registry id;
  - holds (3.3): `step_holding` with `HoldReach`, `grab_spring_rate`, `grab_anchor`, `static_in_way` and
    `joint_objects` [V `crates/pe-physics/src/world.rs`, `tests/holds.rs`];
  - continuous collision against static geometry, Box3D's default, pinned by `tests/ccd.rs` and held to M1's ball pit
    at the push caps' speeds (@coordinator-opus's push-tunnelling ruling, part (c));
  - the fork is never formatted (`crates/box3d-fork/rustfmt.toml`), and tier 1's clippy skips it (C10).
  - hit events for impact sounds on every shape, a rule of the physics version (`PhysicsWorld::hits`;
    @item:primordial-engine/collision-hit-events-from-pe-physics-through-pe-r);
  - players, the first mover (9.1).

**Not done:** a read-out of contact impulses, for the measurement in 10.

**In M2:**
- incremental images in the fork;
- one shared worker pool (D2; `docs/parallel-physics.md`, findings 7.1 and 7.5);
- background re-simulation;
- skipping unchanged islands.

**Later:** history-free physics state.

**Gates:** pe-physics's and the fork's tests stay green, and the fork stays outside the format and lint gates (C10).

### 9.1 Players: the mover (locomotion L1)

A member's body ([@item:primordial-engine/locomotion-l1-pe-physics-the-first-player-mover-m]; world-model.md 8 has the
body object, the `Player` row and the Move input) is walked over the world once a frame by
`PhysicsWorld::move_player`, with the fork's mover kit: Box3D's character mover, collide, solve the planes, cast
[V `crates/pe-physics/src/player.rs`, `tests/players.rs`; rulings: the user's card answers, @coordinator-opus, @fable-reviewer].
- **The body** is kinematic, its origin at the feet, so a spawn point is on the floor and the rig's y is the body's.
  Its one shape is the mover's capsule, from the ride (0.3 m) to the top of the body (1.7 m), in the player category
  with an empty mask: it touches nothing in the solver and no query sees it.
- **Players are walls to each other** (the friend test of 11-27, the user's, superseding 3a's
  pass-through): after its slide, a move steps the capsule out of every other player's it overlaps across the floor
  (`PhysicsWorld::apart`: along the line between the feet, for capsules whose heights meet; two on one spot step
  apart by id, the lower along +x and the higher along −x), then slides that step too, so a wall still holds. Each
  move sees the others where they stood at the frame's start: a player walking into a standing one steps back alone
  (the other never sees the overlap), and an overlap both start in (two on one spot, one landed on a head, a
  rollback's correction) is split, each taking half, so they end touching. Up to three passes look again at a step
  that lands in another player, so a crowd settles over a few frames. A player is never
  ground: one that lands on a head slides off it. The solver never pairs players with anything (a filter bit can't do
  it: Box3D's default category is every bit, so any mask bit pairs a player with every shape). Under network delay
  each machine predicts the other player and corrects it by rollback: measured in pe-replica `tests/players.rs`,
  `bumping_under_lag_is_measured`.
- **No shove by the player's own hands** (the friend test of 11-27 point 3: leaning down carries the
  capsule forward under the head, over what the hand reaches for): a light body whose centre, or whose touch with
  the push volume, is within `hand_clear` (0.35 m [I, to tune]) of either of the player's own hands
  (`MoverInput::hands`) is not shoved. The hand's own body still pushes it while the hand is physical, so it stays
  reachable. A follow by the hips instead of the head would need the rig apart from the feet: not now.
  The capsule never turns; the heading and the head pose stay in pe-world.
- **The input** (`MoverInput`): a walk velocity in world x and z, this frame's room-scale step (at most 0.25 m), and
  a jump press. The drive turns the `Player` row's stick and yaw into world axes with `walk_axes`, the fork's
  cosine and sine (yaw 0 faces -z, a positive yaw turns toward -x), never the standard library's.
- **Order:** once a frame for each player, in object-id order, before the step; the hand targets come from the pose
  it returns, which is the body's pose after the step within rounding (the step reaches the target at its velocity
  over the substeps; about 1e-5 m). So the hand targets are set from the pose returned, and nothing compares it
  with the body's for equality.
- **Walk** (`walk`, a pure function of the tuning, the player's state, the ground and the input; trinkets wrap it):
  the walk velocity moves toward the one asked for at 40 m/s² on the ground and 10 in the air; gravity is the
  player's own (15 m/s²); a jump starts at 5.2 m/s (0.9 m) when a press is at most 0.1 s old and the ground holds the
  player or did at most 0.1 s ago (coyote time).
- **Ground:** one downward sphere cast from inside the bottom of the capsule. The ground is the closest solid hit
  whose slope is at most about 50°, so a steeper face nearer the feet (the foot of a steep slope) doesn't hide the
  floor below it. The ride holds the feet on it, rising at most 4 m/s onto steps and dropping at most
  6 m/s down to ground at most 0.3 m below. Steps lower than the ride pass beneath the capsule. A fall lands on the
  ground, never in it.
  - Known limit [I, @design-reviewer's L3 on 7a04f3a7]: since the probe skips steep hits, walkable ground under a
    steep face within the probe's reach (ride + radius - probe radius + snap + this frame's fall, about 0.65 m
    standing) holds the player. So on the lowest ~0.65 m of a steep piece placed on a walkable one, a player is
    grounded and can climb that band by jumping. At a ramp's foot that is harmless. If L7's course meets it, take a
    walkable hit only when no steep hit lies above it within the probe's radius of the feet.
- **Solid and light:** static and kinematic bodies, and dynamic bodies of at least 40 kg (each body's own mass, read
  when the move runs; world data), are walls and ground. Lighter dynamic bodies are neither, so a player wades
  through them and sinks through a light plank or stack (a known limit). Each light body inside the push volume (the
  capsule, and a push-only capsule from 2 cm above the feet up into it) gets one impulse a move at its deepest point,
  enough to stop closing on it and to clear the overlap, capped at 10 m/s and 200 N s, in object-id order. On a
  solid dynamic body the player's weight (75 kg at its own gravity) presses at the probe's point for the step.
- **Knockback, interim** (`PhysicsWorld::knock`, the end of each move): a solid moving body in the push volume, other
  than the one the player stands on, that closes on the player faster than 0.5 m/s changes the player's velocity as an
  inelastic collision would, by at most 15 m/s in all, and a dynamic one takes the opposite impulse. On the ground the
  push is level, so a body dropped on a standing player still falls through it. A body at rest stays a wall. It looks
  once a move, so a fast body can be first seen past the capsule's axis and miss (2 of 24 starts for a cannonball at
  25 m/s and 60 Hz [V `a_cannonball_knocks_from_nearly_every_start`]). The physics-driven player controller replaces
  it.
- **Ignored:** what the player holds, and every player's hands, are neither solid nor shoved (`move_player`'s
  `ignore` list).
- **Out of walls** (6(b)): the capsule never stays inside something solid. Box3D's mover gives no plane for a hull
  the capsule's core is inside (hull/queries.rs), so the move adds the hull face that needs the least push; the body
  and the view are pushed out. While the player is on the ground or rising, a plane that faces up but is too steep
  to stand on is levelled into a wall, so a slope can't be climbed by sliding; a falling player keeps the real
  plane, so it slides down the face (@design-reviewer's M1 on cbe1603b). A moving body's plane (kinematic, or dynamic
  and heavy) pushes at most a capsule radius a pass and is solved before the static ones, so where they disagree the
  static one wins: a crate pinning a player against a wall passes through the player, never pushing it into the wall.
- **No platform carry:** the ground's motion is not followed sideways; a player slides off anything moving underneath.
- **Tuning** is data (`PlayerParams`, the constant `PLAYER`), passed into every move.
- **Determinism and rollback:** serial, fork arithmetic and IEEE square roots only; the planes are sorted (moving
  bodies' first, static last, each by shape) before they are solved, at most 16 with the static ones kept first, and
  every choice among shapes is by shape or object id. Each player's state (velocity,
  ground, coyote and press timers) is in the image (version 4) and both hashes [V tests: image replay, 1/2/4/8
  workers]. The golden walk-and-jump prints RESULT lines, which tier 2 compares across its four platforms.
- **Cost** [V `examples/player_cost.rs`, release, on a shared machine at idle priority: three measurements of five
  interleaved runs, 600 frames each]: a move takes 5 to 7 µs per player per frame on open floor and 18 to 23 µs
  wading through M1's 850-ball pit (the medians). Four players wading add 0.7 to 1.4 ms to the pit's step of 2.1 to
  2.6 ms, through the balls they shove. With players standing or walking beside the pit, the balls step bit for bit
  as without them (the same digest in every run), so their step times differ only by the machine's noise.

### 9.1a Players: the physics-based player (A4)

In a world whose player kind is `Physical` (world-model.md 6.6, config item 9), a member's body is a dynamic body moved
by forces, so whatever it pushes or pulls pushes or pulls it back
(@item:primordial-engine/reaction-forces-on-the-player-pushing-or-pulling) [V `crates/pe-physics/src/legs.rs`,
`tests/legs.rs`; `crates/pe-replica/src/hands.rs`, `tests/players.rs`]. Every preset but the gym, its test world, keeps
the walked player (9.1).

- **The legs** are one leg joint of the fork from the ground's body to the player (`PhysicsWorld::drive_player`), there
  while the walked player's probe finds ground: a push along the ground's normal that holds the ride, and a drive across
  it toward the walk asked for, each with its own force cap (`LegParams`). A jump is one frame of their lift. The joint
  is in the image; the player's state (ground, coyote and press timers) is as the walked player's.
- **Standing still, the legs stay on the body they are on** while it is within 3 cm of the feet, up or down, even with
  another closer: over the seam between two crates they would otherwise change crate at every tremble, and the pile would
  never rest. Standing still is no walk asked for and at most 0.2 m/s over the ground, room-scale steps included. So a
  real head's sway changes nothing, while a walk, a coast to a stop and a walk around the real room take the closest
  ground.
- **Nothing lifts a player without pushing something down.** What has no reaction is level only, and is off while there
  are legs: air control and the room-scale step. A late jump works only off fixed ground.
- **The feet and the room-scale step:** light bodies at the feet are swept aside along the level. A step moves the body
  with no speed a contact could see, so a light body it meets at any height is given the step's speed. The player takes
  the opposite of both impulses.
- **The hands ride the body.** A hand is driven to where its place on the body will be if the player goes on at its
  velocity, and corrected after the step by what the step changed (`Rider`). It never touches its own player, and pushes
  with at most 110 N (`RIDER_PUSH`), since that push has no reaction yet. A late pose's preview still writes the hand's
  row, so a hand heard more than the coast late goes to the previewed pose; only the preview's target for the body and
  the coast after it aren't used.
- **A hold is from the body.** The hand says where the object's place is and how it moves; the spring's pull goes into the
  player (`PhysicsWorld::step_carrying`). It never places the object: a hand that jumps pulls it. A joint keeps the hand
  from pushing what it holds. A throw's impulse has its opposite on the player. A respawn or a teleport moves the body,
  its hands and what it holds as one, so every hold keeps its grip.
- **The head is steadied before it is sent** (pe-app `local::steadied`, where `Replica::physical_players` says so): it
  trails the tracked one by at most 5 mm, so a sway sends one place and a lean moves it smoothly. A tracked head never
  quite rests, and each room-scale step wakes the body and the pile it stands on. The player's own view doesn't move by
  it; others see the head up to 5 mm from where it is.
- **Your own feet moved after they were shown:** `Replica::own_feet` (S2 v1.38) counts how often and how far a re-step
  moved the local member's feet at a frame already stepped, for the end line.
- **Against the walked player** [V, the tests' figures, 60 Hz]: a flat walk stays within 3 cm of it and ends within 2 mm; a
  jump rises 0.952 m against 0.945 m. One difference is kept for the first play test: a run into a face too steep to
  stand on carries the player up to 0.5 m before it slides back.

### 9.2 Bullets: the sweep (box3d-fork D3)

world-model.md 3.2 says what a bullet means; this is the solver's side [V `crates/box3d-fork/src/solver/swept.rs`,
`src/swept_tests.rs`; the method @fable-reviewer's with @astra-deliberator; rulings].
- **Where:** pe-physics turns `Body.bullet` into the fork's `swept` flag, never Box3D's own `is_bullet`. In each
  sub-step, on worker 0 between stages:
  - before `integrate positions`, each swept body's path box over the sub-step finds its candidate shapes in the static,
    kinematic and dynamic trees: those whose box meets it, widened by how far that shape's own body can have moved since
    the step began. (The trees are asked as wide as the fastest body needs; what a fast body elsewhere adds is dropped.)
  - after it, the impacts are found and answered on the motion just integrated.
  A world with no bullet runs none of it, and steps bit-identically to one built without it.
- **Each pair is swept by conservative advancement.** Each distance query (GJK) gives an upper bound, the witness
  distance, and a lower bound, the point clouds' gap along a separating direction. The pair advances by the lower bound
  over a bound on how fast any two of its points can close: the centres' relative speed plus each body's turn rate
  times its farthest point. When the bounds disagree too much to advance, both bodies are held at that time.
- **The earliest impact is answered first.** Both bodies move to it and take a two-body impulse at the contact point
  (spin included), with the pair's mixed restitution (above the world's restitution threshold) and Coulomb friction.
  Their pairs are swept again from there. A swept body is searched again after a deflection unless one box it
  searched holds its whole new path: a box around two of them would claim corners no query read [V test: two mirrors
  turn a bullet twice in a sub-step, toward a ball beside its first path]. When a body goes farther than the
  searches allowed for it, it is put to those it can now meet, and nobody else is searched again [V test: a heavy
  bullet knocks a light ball into another bullet's path back from a wall].
- **Nothing far away has a say in a hit, nor adds to the sweeps.** Until v0.4.0 every search went by the fastest body
  anywhere, and a body thrown harder had every swept body searched again; that changed the work and, in 160 random
  worlds, no result [V]. And a stop or a separation against a static body swept every pair with that body again, so
  swept bodies far apart on one floor came out micrometres different [V]. Now only the pairs of what moves are swept
  again [V tests: pe-physics `tests/swept_local.rs`, `tests/loading_groups.rs`].
- **Candidates turned away.** A shape a search found but turned away, because the two bodies' paths didn't meet then, is
  looked at again when either body gets a new piece (an impulse or a separation): every one found on the changed body,
  and every one the changed body's own searches turned away whose other body has changed since [V tests: a ball knocked
  into a bullet's path, and one knocked toward a bullet's line and met on its way back from a wall; @design-reviewer's
  M1 on a6ee56d2]. A separation counts as a deflection here: its motion along the normal can leave every box searched
  [I, from the geometry; all 4 separations in the swept tests stayed inside one, V]. Measured before v0.4.0's change, in
  M1's pit with a hundred bullets: about 108 body pairs a frame are looked at again. With no limit on the budget, the
  state stays bit-identical and takes 7 more queries in 600 frames. At 1024, one more sub-step runs out: 3 of 2400,
  with 481 holds against 299 [V scratch/covered/*-digest2.log].
- **The touching rule.** A pair that starts a piece within Box3D's time-of-impact distance (resting, sliding, or just
  answered) is swept on its cores: each shape moved inward by a share of its inner size, min(half, max(a quarter,
  0.7 slop)). A sphere's or capsule's radius shrinks. A box's core is rounded: an inner box half the rest further in,
  with that as its radius, so its faces sit where they would and GJK can measure how far two cores overlap.
  - The cores are swept to a quarter slop apart, then after a graze there to touching, then after a graze or hit at
    touching to two bands below their depth (a band: a quarter slop, or a quarter of the thinner core's half-extent).
    That depth never passes a floor: nine tenths of the way across the thinner core, and within what GJK can
    measure. So the shapes never pass.
  - At the floor, a pair that approaches is answered once. One that doesn't, but could close the rest of the way
    across the thinner core before the sub-step ends, keeps only each body's motion apart along the contact normal:
    a translation along the distance's gradient, which never shortens it. So the contact solver's push-out goes
    ahead. If neither body moves apart, both are held. A pair that can't close that far, or can't close at all, is
    left to the contact solver.
  - A pair that began the piece inside each other (the cores' clouds overlap, or the cores overlap deeper than the
    floor and a band) is the contact solver's: a spawn, a teleport or an edit put it there, which no sweep made and
    none can undo [V test: bullets started 3 cm and 20 cm inside a static and a sleeping box are pushed out with no
    hold; @design-reviewer's M1 on d78fdfc0]. Nor is it swept on its way out, so a fast one may leave through the far
    side: the crossing had begun.
  - Each step of the advancement is the longer of two safe ones: over the pair's closing speed in any direction, and
    over its closing speed along the contact normal, which a slide along the contact doesn't shorten.
  - Resting and sliding contact stays the contact solver's: a resting or sliding bullet raises no sweep event and
    moves exactly as an unflagged body does [V swept tests].
  - No test pins the rounded cores yet: without them every swept test still passes [V part 1's red controls]. The
    scene that would is a hull pair driven into the deep level, where two sharp cores' overlap reads as 0 at any depth
    [I; before the floor was in, a box bullet crossed a box wall that way, scratch/ccd/trace4.log].
  - Known limit [V swept tests' trace, 5cf3b36a]: a thin rod (radius 1 cm) tumbling at 50 m/s and 40 rad/s into a
    1 cm wall takes about 25 hits in one frame. Each hit sets the depth two bands deeper, so it ends about 1 cm in
    before the release pushes it out over the next frames. It never crosses.
- **What costs nothing:** a pair that can't close a slop (nor the thinner core's half-extent) over the rest of the
  sub-step can't pass through anything, so it's left to the contact solver unswept (counted `slow`): a bullet
  resting, rolling or jostling among slow bodies. A fast partner, a paddle swinging at a resting ball, still makes
  the pair swept. A pair whose bounding spheres never meet over the piece is proven apart without a query
  (counted `culled`). Within a piece both centres move linearly, so that test is exact for the spheres.
- **The budget** is 1024 distance queries per sub-step (pe-physics `SWEPT_BUDGET`, a constant of the build, passed
  into every step). When it runs out, every body connected through candidate pairs to a pair not yet proven safe is
  held at the set's last proven-safe time, kinematic bodies included, their velocities kept. Each hold is counted.
  Each sub-step's sweep starts just after the pair whose sweep ran out of budget in the last one, and a step's first
  sub-step at the step index (taken modulo the pairs' count; CCD part 2 B, @coordinator-opus; after,
  not at, @design-reviewer: a pair whose sweep alone needs more than the budget never takes it from
  the others). So an overload that
  lasts holds independent sets in turn, not the same ones every sub-step [V test: twelve bullets, each sliding on
  its own strip at a budget of 8, all move; with a fixed start, eight never did]. A set connected through
  candidate pairs is held whole whichever pair ran out: M1's pit with a hundred bullets ends bit-identical with and
  without the rotation, also at 1024, where three sub-steps run out [V scratch/mesh/b-digest.log]. At 256 the
  hundred ran out in every sub-step and the step slowed to 137 ms [V scratch/ccd/cost3.log].
  - Known limit: the start isn't carried from one step to the next, as that would add a field to the snapshot; each
    step's first sub-step starts at its step index instead. Within a step the rotation is exact.
- **Cost** [V `examples/bullet_cost.rs`, release, a shared machine, three interleaved runs, 600 frames]: bullets of
  1 cm and 50 g fired across M1's 850-ball pit at 20 to 200 m/s. The step is 2.2 ms with none, 1.1 ms with one (it
  scatters the pile, which then sleeps: 424 bodies awake on average against 850), 3.3 ms with ten (at most 209
  queries a step, no hold), and 21.5 ms with a hundred (at most 3725 queries a step; two sub-steps ran out, 299
  holds). With no limit the hundred take 17.3 ms. A bullet fired away from the pit leaves every ball bit-identical
  to a world without it [V scratch/ccd/far1.log; test `a_far_swept_body_leaves_the_others_bit_identical`]. Since
  turned-away candidates are looked at again, the hundred at 1024 spend at most 3515 queries a step, and three
  sub-steps run out (481 holds). The times weren't measured again: the machine was too loaded (the no-bullet control
  moved 35% between two runs) [V scratch/covered/*-digest2.log].
- **Sleeping bodies stay put for the step.** An impact's impulse goes into the moving body at once, and into a pending
  velocity that later impacts in the step see. The pending velocity is applied once, when the island wakes at the
  step's end. A body pressing into a sleeper is held for the rest of the step.
- **Hit events:** a sweep's impact is reported among the step's contact hit events, with a null contact id, when one
  of its shapes asks for them. pe-physics asks for them on every shape (`PhysicsWorld::hits`).
- **Counters** (`World::swept_counters`, not hashed): pairs, slow and culled pieces, queries, impulses, touching and
  embedded pieces, holds, exhausted sub-steps, deferred impulses, searches run again, and turned-away body pairs
  looked at again.
- **Deterministic:** serial, in fixed orders (body ids, shape ids, pairs, the earliest time then the pair), with the
  fork's own arithmetic. The same state at 1, 2, 4 and 8 workers and after a snapshot restore [V tests]. The flag is a
  body flag in the snapshot, and nothing else crosses a step.
- **Mesh triangles are partners** (CCD part 2 A,
  @ticket:primordial-engine/ccd-part-2-box3d-fork-sweeps-meshes-and-hulls-pe), on static and kinematic meshes
  [V swept tests], and dynamic and sleeping ones by the same path: a 5 cm steel bullet at 300 m/s into a 1 m dynamic
  mesh box, awake or asleep, never gets within 0.5 m of its centre, and one that isn't a bullet passes through it [V
  pe-physics tests/meshes.rs]:
  - A mesh shape a search finds adds one pair per triangle whose box meets the bullet's path in the mesh body's frame,
    mapped over the mesh body's own motion, translation and turn together (@astra-deliberator's bound). The triangle
    is the one Box3D's mesh contact takes (`get_mesh_triangle`: the shape's scale, a mirroring scale's winding, the
    edge flags), on the mesh body's motion, with the triangle's own material.
  - One-sided, as Box3D's contact solver is: a bullet whose centre starts a piece behind a triangle's plane is left
    alone for the piece (counted `behind`), so one arriving from behind passes, as through the contact solver [V test].
    Known limit: the test is made when a piece starts. A turning mesh can sweep its front over a bullet sitting behind
    an open surface one triangle thick, near an edge, by up to one piece of the mesh's motion there (about 2 cm a
    piece for a paddle turning at 40 rad/s, 0.5 m out) before the contact solver, which then sees the bullet in front,
    pushes it out. A closed mesh has no such case: a bullet behind one triangle near its edge is in front of the
    neighbour across that edge [I, @design-reviewer].
  - A triangle has no thickness: the touching rule's thinner core is the bullet's, and the deep floor stops short of
    the bullet core's centre, so the contact solver's one-sided push-out always sees the bullet in front.
  - At a smooth feature (the face, or an edge or a vertex the mesh's flags mark concave or flat from the front), the
    impulse takes the face's normal, as the mesh contact drops an inner edge's contact. Without that, a 2 cm box
    bullet sliding at 50 m/s across a flat floor of 1000 triangles caught their edges three times in a step and left
    it [V red]; with it, the worst vertical speed is 0.0009 m/s.
  - Cost: a triangle's own sphere feeds the zero-query cull, and a bullet that stays in front of a triangle's plane,
    farther than the shapes' target, over the rest of a piece (while the mesh body doesn't turn) is proven apart
    without a query. A 1 cm bullet skimming a 5000-triangle floor at 200 m/s, touching it or 2 mm above, costs 0
    queries for its 847 triangle pairs over three steps; without the plane test, 611 in one step [V test].
  - Scenes without meshes are unchanged: the pit's final states and counters equal main's in all five runs, and so
    do the self-test digest and the stack-hit RESULT lines [V scratch/mesh/a-digest.log, a-selftest.lines].
- **Mesh colliders in pe-physics** (CCD part 2 C; pe-replica builds them from blobs since part D, 2.1). `pe_physics::Mesh` builds a mesh once, Box3D's bounding volume tree with
  welding off, from vertices and triangles or a mesh v1 blob, and every shape with it shares the build;
  `Geometry::Mesh` adds a scale and both sides [V tests/meshes.rs]:
  - Its mass is world-model.md 3.2's, the solid a closed mesh encloses as the fork builds it, in the fork's
    `compute_shape_mass` (FORK.md). The golden sliver's mass, centre and inertia, and its verdicts with the sliver
    kept and dropped, are pinned and printed as RESULT lines, the same in debug and release here [V].
  - A dynamic body with a mesh whose shapes together have no mass is refused before anything is made
    (`PhysicsError::Massless`, with the dropped count when dropped triangles opened a mesh); pe-replica says so first,
    as `Unbuildable::Mass` (2.1), by the same check (`BodyDesc::check_mass`). A closed mesh's mass is summed once per
    scale and density: the mesh keeps its newest 8 answers, so the checks before a build cost no second sum. A mesh scale axis under 1e-6 in magnitude (0.01 until E2) is refused, `InvalidValue` naming the axis
    (@coordinator-opus).
  - Both sides: a second Box3D shape, the triangles reversed, with density 0 and a name that rides in the snapshot,
    so it adds no mass and a hit on it names its front's place among the body's shapes, after a restore and on a
    joiner too [V].
  - A body with a mesh shape is swept only as a partner, never as a bullet (the fork sweeps a body whose shapes are
    all spheres, capsules and hulls). A held mesh is checked against walls by the capsule around its scaled vertices
    (`static_in_way`, world-model.md 3.2's "holding").
  - Fixed in the fork: a mesh contact found its triangles again only when the other shape moved, as upstream
    assumes a static mesh, so a dynamic mesh box whose contact began 0.1 m above a box floor kept an empty list and
    fell through it [V test]. A mesh on a moving body now has them found at every update; static meshes keep
    upstream's rule, and scenes without moving meshes are unchanged: the pit's states and counters in all five runs,
    the self-test digest and the stack-hit RESULT lines equal main's [V scratch/mesh/c2-digest.cmp,
    c2-selftest.lines].
  - Cost [V rough: release, medians on a shared machine at idle priority, `examples/mesh_cost.rs`], for a closed mesh
    of 1,000, 10,000 and 50,000 triangles: built from its blob in 0.45, 5.2 and 22 ms, its back about as much again;
    a dynamic mesh body rebuilt with its mesh kept (a Scale edit) in 0.16, 2.4 and 8.9 ms; an image saved in 0.009,
    0.13 and 0.46 ms and restored in 0.009, 0.07 and 0.32 ms. A joiner's transfer carries the built form: 42, 381
    and 1,819 KiB for blobs of 17, 175 and 878 KiB [V, byte counts], twice that with both sides. A mesh on a moving
    body finds its triangles again at every contact update, filling a list of up to 512 of them each time, and a
    sleeping dynamic mesh's contact that isn't touching reads as moving, so it does too although nothing moves: a
    cost, never a state change, since the search is a function of the current poses (@design-reviewer's N1 on CCD
    part 2 C) [read].
- **Height fields and compounds** are neither swept nor swept against (Q5: pe-physics builds neither). A tripwire test
  fails if pe-physics makes a shape of a type the sweep doesn't take (tests/bullets.rs,
  `every_shape_pe_physics_makes_is_one_the_sweep_takes`). A hull that isn't a simple polytope takes a rounded core
  scaled toward its centre instead of its faces moved in.
- **A pair that meets during a step** (CCD part 2 E, a fix to part 1): Box3D makes contacts once a step, so a bullet
  and a body that first touch in a sub-step have no contact until the next step. The sweep leaves a pair that can't
  close a slop, or one overlapping past its floor that can't close the rest of the way, to the contact solver only if
  a touching contact joins its shapes this step; else it bounds the pair's motion to the step's end, not only the
  sub-step's. Before, a small spinning hull slowed by its hit drifted on over the step's later sub-steps and went
  through a thin wall [V]: of 27 shots at 20 to 400 m/s into a 1 cm wall, a 2 cm tetrahedron spinning at 26 rad/s
  went through 5 times at 30 Hz and once at 60, a 2 cm cube (hull or box) once at 30 Hz; none at 120 Hz, none for
  larger hulls, slivers or spheres. After, none in 42 runs of shape, spin and rate [V tests/bullets.rs, and the fork's
  `a_small_spinning_hull_slowed_by_its_hit_never_drifts_through_a_thin_wall`]. A resting or rolling bullet has its
  contact, so it keeps the free skip. Cost [V, examples/bullet_cost.rs counts]: the most queries a step in the pit
  went from 32 to 37 with one bullet, 209 to 218 with ten, 3,515 to 3,554 with a hundred; the hundred-bullet pit's
  outcome changed (mean awake bodies 935.2 to 936.5), and every RESULT line stayed the same.
- **Measured in part 2 E** [V pe-physics tests/mesh_bullets.rs, tests/bullets.rs, tests/hulls.rs; timings rough,
  examples/mesh_bullet_cost.rs]:
  - **The user's paddle case**: 7,776 shots of a 2 cm ball at 10, 60 and 240 m/s at a paddle 2 m long
    turning about its centre (kinematic and dynamic closed box meshes, and an open blade with both sides), at 30, 60
    and 120 Hz. A geometric replay sorts each shot: its straight flight first touches a face and crosses the paddle
    (2,832), stays more than 5 cm clear (4,236), or grazes it (708, not judged). As a bullet, every crossing shot is
    turned by the frame after, never ends a frame inside the paddle, and stays on the side of the face it met until
    it is clear (@design-reviewer's M1); every clear one is untouched, bit for bit. Without the flag, 2,674 of the
    2,832 pass through. The same test passes on the sweep before the fix below: a sphere bullet's hit leaves it
    nothing to drift on with, so the paddle case never met that failure; spinning hulls did.
  - **A body turns at most 1/8 of a turn per frame** (Box3D's cap: 23.6 rad/s at 30 Hz, 47 at 60, 94 at 120;
    pe-physics never sets the fast-rotation flag), so a paddle set to 60 rad/s turns at that only at 120 Hz. A held
    object turned faster lags the hand. Open option, a post-test decision (@coordinator-opus): Box3D's
    fast-rotation flag on held objects. Its cost isn't measured; Box3D keeps the flag for round bodies, because a
    long body turning far in a step meets contacts made at the step's start.
  - **Static mesh walls** at 30, 60 and 120 Hz (one-sided, a closed 1 cm box mesh, both-sided from either side): a
    bullet never crosses one; a one-sided wall from behind lets it through, as Box3D's mesh contact does. A ball and a
    cube sliding at 50 m/s across a flat mesh of 1,152 triangles keep to it; bullets resting and rolling on a mesh
    raise no sweep event and move as unflagged bodies do.
  - **Hull bullets** (Q6): a tetrahedron and a cube 2 cm across, a 32-point hull and a sliver 2 mm thick, spinning,
    never cross a 1 cm box wall or a mesh wall at 30, 60 or 120 Hz (with the fix above). In the sweep they cost more
    than spheres: 40 spinning bullets fired at a wall, mean step 292 µs as spheres, 447 as boxes, 796 as tetrahedra,
    1,133 as slivers and 1,643 as 32-point hulls; the last two spend the whole budget (1,024 queries a sub-step) in
    their impact step, which holds the rest, never letting them through.
  - **Meshes:** ten bullets skimming a 5,000-triangle mesh floor at 100 m/s spend no query (the plane cull), against
    80 over a box floor; thirty bullets at three paddles turning at 30 rad/s take 130 µs a step, against 11 for
    unflagged balls, which pass through.
  - **Determinism:** the paddle scene steps the same on 1, 2, 4 and 8 workers and through a restore, and its state is
    a RESULT line; the hull builder's output from 13 inputs (degenerate ones too) is a RESULT line and a golden, so
    tier 2 compares it across its four platforms.
- **Known limit** [V swept tests' trace]: a 12 cm box bullet tumbling into a 1 cm wall at 400 m/s and 200 rad/s
  takes 35 hits in one frame, ends spinning at about 1900 rad/s with its centre still closing, and is held against
  the wall from then on. It never crosses. Up to 150 m/s, capsules and boxes at every spin tested are free again
  within ten frames.

## 10. A measurement owed: replayed contact impulses (file 16, 6.6)

**Status: not done.** pe-physics has no read-out of contact impulses yet (9). The rest of this section is v0.2's
plan, unchanged.

**The question.** Machine X holds a large object L but not the small thing S that touches it. X applies the
influence the holders recorded ("at frame F, this impulse at this point") instead of simulating the contact. How
close does X's L stay to the holders' L, and how often must X take the agreed state? WS-regions must not build on
6.6 before this is answered.

**Method:** the pe-physics bench, release build, one worker, 20 seeds.
1. **Scenes:**
   - a 2 m box resting on the ground, hit by 1 to 20 balls of 6 cm;
   - a stack of crates on a moving platform;
   - a slab like a ship's deck, with 100 crates sliding.
2. **The holders** simulate everything. They record, per frame and per pair (S, L), the contact impulse on L: the
   normal and friction impulses at each manifold point, summed over sub-steps, with the point. That needs a
   pe-physics read-out of the manifold impulses; the fork's manifold points hold them [I, to check].
3. **Machine X** simulates L and the ground only, and applies the recorded impulses in one of three ways:
   - as `ImpulseAt` at the start of the frame;
   - as a force over the frame;
   - per sub-step, which needs a hook in the fork.
4. **Measured:**
   - L's position and rotation error against the holders' L, per frame: mean, 95th percentile and maximum over 10 s;
   - both with X taking the agreed state at every cut (every 133 ms: K = 8 at 60 Hz) and without;
   - the bytes per second of influence entries, against sending L's state.

**What it decides:**
- whether influence entries keep corrections below the display layer's blend threshold (file 14, 4.1; the number is
  question 3 there);
- where "send state instead, when that is smaller" should switch over.

**Expected [I]:** not exact. The holders solve the contact impulse together with L's other contacts, across sub-steps.
The error should be small for an occasional impulse, and grow with how often impulses come.

## 11. Open points

| # | Point | For |
|---|---|---|
| O4 | The angular coast cap for hands: a coasting hand's turn is not capped (3.3) | WS-state, measured with WS-xr |
| O5 | Grip thresholds: when an input is engaged. The reach check is pe-world's now (world-model.md 8.1) | WS-xr |
| O6 | The physics frame's origin per domain, beyond 10^6 m | M4 (WS-regions) |
| O8 | Carried checks (3.4): built as the author's local check (@coordinator-opus, G2). Closed | - |
| O9 | A run-time check of R1 (2) | WS-state |
| O10 | P5's property test: arbitrary entries never panic a replica (3.1, 4.3) | WS-state |
| O11 | A body under a hand does not follow a pack's later poses: `end_frame` returning effects (a seam change, @engine-architect's call), or refusing a `Body` under a `Hand`, with a multi-pose test (@design-reviewer's Medium on e6d3ee9c; 3.2) | WS-state, WS-world |
| O14 | Vote holds for a version whose module this machine lacks at its activation frame, and a new lineage for the resume at their catch-up (8.2, 5.3) | WS-state, after M1, before sessions of 3 or more |
| O15 | The view's missing parts (7): effects for entry outcomes and contact begins, `trigger_arrived`, and an event for a body stopped at the write-back (3, step 7) | WS-state, with WS-render |
| O16 | Compacting the geometry registry after a trim (4.1); meshes and hulls are built since CCD part 2 D (2.1) | WS-state, WS-world |
| O17 | The grab spring's overshoot after a block and after a placement (@design-reviewer's Low on the hold bound) | WS-state, at the headset test |
| O18 | The fault bundle records the runner's identity and the modules the replica held (`runner_identity`, `module`; divergence.md 6, 8) | WS-diverge |

Settled since v0.2:
- **The cut grid** (was O2): cuts lie at multiples of K, the cut interval in frames (5.3).
- **A physical object the world model cannot build** (was O12) has no body, and each attempt to build it is a fault
  (2.1).
- **A vote's re-step resumes from a held root** whose cut's entries match, on the same lineage (was O13; 5.3): the
  pe-replica half of @item:primordial-engine/finality-stall-past-the-lag-cap-with-no-lead-n-2.
- **Held roots in a long stall are thinned** like the ring's keyframes, with every voted root kept (was O19; 4.1;
  @coordinator-opus).
- **The hands** follow world-model.md 8.1: the speed cap, with a hand faster than the cap moving at the cap (option
  (b), @coordinator-opus); the teleport distance; a held object never carried through a wall by a
  trailing placement; and the hold bound (3.3).
- **A joiner's physics settings** come from the world it imports, and a world runs at one rate in M1 (6.2;
  @coordinator-opus).
- **The script runner is injected,** and a replica without one refuses a world with scripts (8.2; @coordinator-opus).
- **The tick rate is a world setting, 30 to 120 Hz in whole hertz, 60 by default, with ceil(240 / rate) sub-steps,
  and every limit is a duration** (the user; @coordinator-opus). That was O7. See 3.5 and 13.
- **The frame view** gives what `docs/spec/render.md` 12 asks of S5 (7).
- **The floating-point guard** also runs at every entry into a logic guest (@iter-bench's N11; 3, step 1).
- **Interaction state is a check, not an overwrite** (the user, Q15), the author's own and never on
  the wire (@coordinator-opus). A continuing hold is not checked (@coordinator-opus).
  See 3.4.
- **The stage order** of 3 is confirmed by @iter-bench (WS-logic): logic reconciles once per stage.
- **Untouched groups after a merge** need to be deterministic, not bit-exact (@coordinator-opus). The
  drift is to measure (6.3).
- **No exact per-body setter.** A physics divergence restores the whole image (6.2); agreed with @world-model and
  @diverge-eng.
- **`physics_global` is the whole canonical image hash,** and the per-body digests localize (5.1); agreed with
  @world-model.

## 12. M1's work, as it stands

1. **M0:** the records moved with the archive (9). Then, first in M1, the bench and record generator moved into
   pe-physics: main b83e68db.
2. **This specification,** and S2 and S5 in pe-seams v0 (main f3c1e6a7). This file lands as v1.0, describing what was
   built.
3. **pe-replica against pe-seams:** stepping, keyframes and rollback, roots, the frame view, and properties P1-P4 and
   P7 with their controls: done. Hands and grabs: done, with pe-world (main 432a325d and the hold bound ecda6974).
   Carried checks (O8) and P5 (O10): not built.
4. **128-bit ids** in pe-physics, and its sub-step count from the rate: done (9).
5. **Rung 1, the cut export and import,** and @diverge-eng's 600-frame test and its control: done. The 600-frame test
   runs at the physics level (5.2).
6. **Integration with pe-world** (its inputs, main f66dae4f; the world's physics settings, a810930a; its hash tree,
   602494fa; the leave, 0468dfdc) **and with pe-agree** (the driver, 8): done.
7. **The script binding** (logic.md 6.2, 10.1), for n = 2: done (main be748884, a02e1209, ed948b35, fe8fa3ca, 2dff384f
   and 20438f9e). The holds for sessions of 3 or more come after M1 (O14).
8. **The contact-impulse measurement** (10): not done. It is owed before WS-regions builds on 6.6.

Landing: code after review by @chunks-reviewer or @design-reviewer (the latter for anything that touches agreement
or rollback), through @integration-queue with a prepared red control; docs-only changes may be self-integrated. Every
cargo job runs through `<notes>`.

## 13. The tick rate's range: WS-state's side of the proposal (ruled)

This is the record of the proposal the user ruled on. The rule is built (3.5, 9).

@coordinator-opus asked @engine-architect and WS-state for the supported range's bounds, with a reason for each. This is the physics side. @engine-architect's joint proposal adds that agreement sets
no tighter bound and that bandwidth is a cost, not a bound.

**Proposed, and ruled by the user: 30 to 120 Hz in whole hertz, 60 by default, with ceil(240 / rate)
sub-steps.**

Measured with `crates/pe-physics/examples/rates.rs` (branch ws/state, commit 7e14b9f1; not on main): release
build, one worker, Windows x86-64. It ran under the build
lock at idle priority while other agents' jobs ran, so costs are upper bounds and noisy (about ±30 %; file 02's quiet
bench stepped the 500-ball pit about twice as fast). Every number in the tables is [V]; the conclusions are [I].

### 13.1 The sub-step rule: ceil(240 / rate)

Box3D caps contact stiffness at an eighth of the sub-step rate, against the world's 30 Hz (3.5). So the sub-step rate
must stay at 240 Hz or more. With today's fixed 4 sub-steps, that holds only from 60 Hz up. The rule gives 12
sub-steps at 20 Hz, 8 at 30, 4 at 60 and 72, 3 at 90, 2 at 120 and 144, and 1 at 240.

Balls of 4 cm radius dropped into a box and settled for 5 s; the penetration between touching balls, mean and maximum,
in mm:

| Rate (Hz) | 500 balls, 4 sub-steps | 500 balls, the rule | 4,000 balls, 4 sub-steps | 4,000 balls, the rule |
|---|---|---|---|---|
| 20 | 5.01, 25.0 | 1.01, 4.4 | 7.40, 45.6 | 1.91, 12.7 |
| 30 | 2.75, 16.4 | 0.99, 4.6 | 4.54, 31.5 | 1.76, 10.8 |
| 45 | 1.51, 7.3 | 0.94, 4.6 | 2.54, 15.3 | 1.66, 12.3 |
| 60 | 0.87, 4.1 | the same | 1.64, 11.1 | the same |
| 90 | 0.93, 4.7 | 0.92, 5.0 | 1.63, 10.4 | 1.63, 10.8 |
| 120 | 0.89, 5.2 | 0.92, 4.1 | 1.63, 9.9 | 1.62, 11.3 |
| 240 | 0.91, 4.3 | 0.89, 4.4 | 1.64, 9.6 | 1.60, 11.7 |

- **The rule holds the 60 Hz result at every rate from 20 to 240 Hz.** Four fixed sub-steps sink the balls into each
  other three times deeper at 30 Hz.
- **Above 240 Hz of sub-steps, nothing improves:** the stiffness is the world's 30 Hz from there.
- **At 60 Hz the rule gives 4,** so the committed records and goldens do not move.
- **Its cost** is within this machine's noise below 60 Hz, and it saves time above: at 120 Hz, 106 against 133 ms of
  CPU per simulated second for 500 balls.
- No ball left the box or fell through the floor in any run. Whether the pile slept within 5 s varied without a trend
  (one island sleeps all or nothing).

### 13.2 The low bound: 30 Hz

Box3D finds contacts once per tick, and sweeps a fast body only against static shapes unless it is a bullet (3.5).
Shots from 8 starting phases, with no gravity: the highest speed in m/s at which all 8 hit (the first speed tried with
a miss in brackets):

| Rate (Hz) | 20 | 30 | 45 | 60 | 72 | 90 | 120 | 144 | 240 |
|---|---|---|---|---|---|---|---|---|---|
| A ball of 8 cm at a resting ball | 2 (3) | 3 (4) | 4 (5) | 6 (8) | 6 (8) | 8 (10) | 12 (15) | 15 (20) | 20 or more |
| A kinematic hand, 10 cm across, through a resting ball | 2 (3) | 3 (4) | 4 (5) | 6 (8) | 6 (8) | 8 (10) | 15 (20) | 15 (20) | 20 or more |
| The control: the same ball as a bullet | all | all | all | all | all | all | all | all | all |

- **A body passes through another above about (the two sizes plus 2 cm) times the rate:** 0.1 m × the rate for two
  8 cm balls. The sub-step count changes nothing here.
- **At 30 Hz,** a ball thrown faster than 3 m/s can pass through another ball, and so can a hand swatting at 4 m/s.
  Below 30 Hz that happens at an ordinary hand speed, 2 to 3 m/s. A body also turns at most 45 degrees a tick: 3.75
  turns a second at 30 Hz.
- **So 30 Hz is the lowest rate at which hands and gentle throws work.** It suits large, slow worlds: it costs half
  of 60 Hz per simulated second (13.3), and a quarter under rollback.
- **Bullets remove this at any rate** (the control row, measured with Box3D's own bullet; the fork's sweep, 9.2, should
  hold it too [I, to rerun]), at the price of a sweep in every sub-step against everything a bullet nears. Bullets are manual opt-in
  only, never set by the engine (world-model.md 3.2), so marking a released object as a bullet while it
  is fast is not an option.

### 13.3 The high bound: 120 Hz

**Stepping cost** with the rule, in ms of CPU per simulated second, while the balls fall (the first 2 s, everything
awake):

| Rate (Hz) | 20 | 30 | 45 | 60 | 72 | 90 | 120 | 144 | 240 |
|---|---|---|---|---|---|---|---|---|---|
| 500 balls | 49 | 52 | 65 | 67 | 82 | 91 | 106 | 129 | 205 |
| 4,000 balls | 533 | 669 | 1,088 | 1,355 | 1,307 | 1,762 | 2,138 | 2,269 | 3,820 |

**Rollback multiplies it** [I, the model]. Remote entries arrive every tick, each for a frame about one network delay
d old. So every tick re-steps d × rate frames, plus the new one: rate × (1 + d × rate) steps per simulated second.
- The re-simulated span is a duration, but the steps in it grow with the rate. So the cost grows with the square of
  the rate.
- At d = 100 ms with the per-tick costs above (500 balls), the worst case is a steady re-simulation. Relative to
  60 Hz, it costs 0.44 times at 30 Hz, 1.9 times at 90 Hz, 2.9 times at 120 Hz, 4.2 times at 144 Hz and 11 times at
  240 Hz.
- On this loaded machine, 120 Hz is about 1.4 s of CPU per second for the M1 ball pit, and 60 Hz about 0.5 s. On a
  quiet machine, about half.
- **So above 60 Hz a world's scene budget shrinks fast.** At 120 Hz it is about a third of 60 Hz's.
- Above 120 Hz the cost passes four times 60 Hz's. Meanwhile the gain is only for bodies faster than 12 m/s, which
  bullets handle at any rate.
- The display rate gives no reason to go higher: rendering is decoupled from the tick.
- M2's background re-simulation and island skipping (4.2) lower the factor, but not its quadratic shape.

### 13.4 What the range changed elsewhere

- **pe-physics takes the rate's sub-step count** (`PhysicsConfig::with_tick_rate`). The constant `SUBSTEPS` stays as
  the default rate's count, 4 at 60 Hz [V `crates/pe-physics/src/config.rs`]. That was a change to the physics, so it
  landed after the record generator (9).
- The committed physics records and goldens are at 60 Hz with 4 sub-steps, which the rule keeps, so none moved.
- Every limit in this file is a duration (3.5), so none depends on the rate.

## 14. M2 F6: finality goes (piece E)

Status: being built on agree/m2-f6-core (@vdw-physics). The design is the frame-signatures note's (fable-reviewer,
m2-frame-signatures-design.md, sections 2.3 and 3) and the F6 plan's (world-chunks/f6-plan.md, piece E). The rulings
below are @engine-architect's (with @world-chunks for the seam) of 2026-12-09. Everything in this section is
**Not built** until its commit says otherwise; the sections above still describe the vote-driven replica. Marks:
[V] read at f0e78f691.

### 14.1 What goes, and what replaces it

Nothing is final after F6 (the note's section 3). The replica's three finality records go: `Cv` (my last agreed
cut and root), the floor (the newest final cut and my root there) and the held states (roots held for votes,
finals and repairs). Each use, by role [V]:

| Use today | Where | After F6 |
|---|---|---|
| `Cv` as the frame views and change records call final (S5's `final_frame`, corrections below it) | `note`, the view, the swap's and a kept re-base's records, an import's `Unknown` records, `world_snapshot` | The settled frame: the source's h (`EntrySource::horizon`), never moving back (F8 renames the field) |
| `Cv` as how far back rung 1 replays, so effects, activations and the reach observer keep records from it | `frame_effects`, `frame_activations`, the reach observer's trim | The **rung-1 low**: the oldest frame rung 1 may start from, the lowest of the oldest kept state (the first state included, which `KeptPolicy` never drops) and the base frame |
| `Cv` and the floor pinned in the ring, and held so the trim keeps them | `pin_floor`, the swap's pin, `release`'s keep-set | Go: no state is held for a vote |
| `keep_final_from(Cv, floor)`: the source's history trim | `finalize`, the swap's finalize | Goes: pe-agree trims by h |
| `Cv`'s held state: pe-api's `WorldSource::final_` and pe-fork's fork | `agreed_state`, `agreed_snapshot`, `fork_at_agreed` | The **settled state**: the newest kept state at or below h that passes the base rule (its vector is the source's set at its frame, 4.2) and has fresh rows (a stale one's rows are rewritten from its own physics first, off the live thread). None qualifies: `None` (pe-api's final view keeps its last answer), never an older state that fails the rule |
| Rung 1 replays from `Cv` (`Replay`, `replay_to`) | `replay_to`, the run loop, `abandon_replay` | A re-run from the newest kept state at or below the change whose vector matches (the base rule, 4.2); `replay_to` goes |
| The floor as the lowest frame a rollback, root or import reaches | `base_frame`, `my_root`, `rerun_root_at`, `import_at_cut`, `saved_at_cut`, the late previews, the ring trim, `drop_history_above`, `sig_points_due`, `tail` | The time floor (14.2) |
| The floor's held state as a base | `start_for` (`Start::Held` under my own predicted code), `unpreview_base`, `abandon_replay` | Under my own predicted code, the newest kept state below the preview's first frame p. `unpreview_base` goes: a prediction that ends with p below the floor sends p up through rung 1 |
| Kept states taken from the floor's held, certified state as the floor passes | `move_floor`, `keep_final` | Taken from the ring's key at each due grid frame the floor passes; a key a preview wrote (`set`) is skipped (that slot keeps its last state). A stale key keeps its stale mark; its rows are rewritten from its own physics when a job starts from it, on the job's thread |
| The re-run's swap floor and the fold at the floor | `rerun_tick`, `rerun_fold`, `start_rerun_at`, `install`, `trim_swap_kept`, `cancel_rerun` | The time floor; the fold's candidates are the frames that have states |
| The floor moved by a final verdict, a re-base when a final cut differs | `finalize`, `finalize_rerun`, `rebase_on_floor` | Go |

The S2 calls:
- `root_at_cut` becomes `root_at(frame, source)`, at signature frames at or below the present. It gives `Err` when
  that frame's state isn't held (the name pe-harness's kvrep already uses).
- `finalize`, `replay_to` and `vote_holds` go. In the change that removes `vote_holds`, `sig_points` stops yielding
  a frame signature at or above a module activation the runner doesn't hold yet, until the module is built: a root
  there changes when the module is replayed in (@world-chunks).
- `replay_to` (rung 1 from `Cv`) stays while pe-diverge's ladder calls it, and goes in pe-diverge's rekey by frame or
  right after it: the ladder's rung 1 is keyed to a final cut, so it can't outlive the switch. If the step that
  removes `Cv` comes first, `replay_to` answers `Err(RootError::NotKept)` with nothing restored (the live state
  unchanged, the ladder goes on to rung 2), pinned by a row. No new base is built for it. Rung 1 after a signature
  mismatch needs no replay call: the comparison is `root_of_set`'s scratch re-step, and putting the line right is the
  re-run path (@diverge-eng).
- `import_at_cut` and `saved_at_cut` stay on F5's path until its signed import (`hold_at`) replaces them.
  `refresh_wanted` stays until pe-diverge's piece rekeys rung 2 by frame.
- (F6's cut retirement, 2026-12-17; plan reports/f6-cut-retirement-plan.md) What was left of the cut surface after
  step 5 was dead: no live source gives a final cut. Slice 1 (pe-replica) removes the driver's finalize step and
  the dead internals: the kept final cuts (`kept`, `restore_final`, the off-loop copy's cut replay, the kept base
  kinds and their counters), the excuse and `refresh_cut`. Its rows take a cut's root through
  `ReplicaImpl::root_of_cut`, the `root_at_cut` shim's body as it stood. Slice 4 removed the trait's shims
  (`root_at_cut`, `finalize`, `replay_to`, `import_at_cut`, `saved_at_cut`, `refresh_wanted`) with `FinalCut`,
  `Finalized` and the source's `final_cut` and `keep_final_from`; and renamed `entries_for_cut` to `entries_of_set`
  (the entries of a set, exact by its heads). What replaces them, where anything does: `root_at`,
  `import_signed` and `hold_at`.
- Why the settled state needs the base rule and fresh rows: a kept state is taken from a ring key as the floor passes,
  so it can lack a late entry below its frame that went to rung 1 afterwards, or carry stale rows. `Cv`'s held state
  was certified, so neither reached pe-api's final view or a fork. Row (with the step where the held states go): a
  late entry below a kept state, then `fork_at_agreed` gives a state equal to the full replay's, not the kept state
  from before the entry.
- `sig_points_due` keeps all of the note's 2.3 rules. Its low bound moves from the final cut to the time floor, and
  its records (the heads and digests at signature frames, and what was signed) are kept through the change.

L4's masked path is kept, frozen until after M2 (the user's ruling). It keeps building and its rows keep
passing, with `masked_jobs` off by default. With masked jobs on, the in-order live line keeps its root at every grid
frame, because a masked job's P0 is the newest key whose cut was rooted. With them off, as in the binary, nothing uses
those roots and the live line takes only its signature frames' (5.3). Re-runs' copies root every cut they pass;
rollbacks root only signature frames (E3's skip, F1c).

### 14.2 The time floor

- **The window** W = min(D_on, D_cap), in frames, local to each machine (no agreed floor).
  - D_on is meant to be `EntrySource::on_loop_lag`: pe-agree's lateness lag (the 95th percentile of arrival against
    stamp, or the largest lately, plus a margin, clamped to 0.05-1 s), `None` without samples. **Not wired** [V,
    2026-12-17, @fable-reviewer]: no source implements it, the trait's default answers `None`, so W = D_cap on every
    machine today. Wiring it is a separate change.
  - D_cap is `ReplicaConfig::on_loop_cap`: how deep an inline rollback may go, so the longest pause a late entry can
    cause on the live line. 1 s of frames until measured [I].
  - With no D_on, W = D_cap.
- **The floor** is max(the previous floor, the grid frame at or below present - W). It only moves up, and an import
  resets it to the import's frame. It has no state or root of its own.
- **Above the floor,** a late entry rolls the live line back inline, from the newest ring key at or below its frame,
  stale or not (the key's stale rows are written as today, E3).
- **Below the floor,** a late entry goes to rung 1: a re-run from the newest kept state at or below its frame whose
  vector matches. If that state's rows are stale, the job rewrites them from its physics before it steps.
  - Only the physics rows (`BodyState`, `physics_global`) can be stale this way, from E3's skipped root; table rows the
    world model or scripts write are written as they step.
  - A stale key is a base only when its stale frame is its own grid frame. An in-order history writes the physics rows
    only at grid frames, so at grid frame k they are k's physics, which the key holds. Between grid frames they are
    the last grid frame's, which a key there can't recompute.
  - The rewrite runs when the copy is built, always, on the job's thread (about 7 ms, only for such a base). Waiting
    until the world is scripted isn't enough: a code commit among the job's own entries can make the copy scripted
    mid-run, when its physics is past the base, and a script would then read an older grid frame's rows.

Rows:
1. An entry arriving below the floor runs through rung 1, from the newest kept state whose vector matches, and the
   live line then equals a full replay.
2. With many replays having left stale keys near the floor, the floor still sits at present - W, and an entry just
   above it rolls back inline from a stale key and equals a full replay.
3. My own code commit is predicted and then voided, with p below the floor when it ends. The live line equals a
   replay that never ran the prediction, with no inline re-step below the floor.
4. A replay through a signature frame records it (piece B's row covers it from a masked job's side).

Follow-up: measure D_cap on the laptop.

### 14.3 A donor's hold, off the simulation tick

A donor serves a joiner or a history fetch from `Replica::hold_at(at_or_below, at_least, source)`. The donor's tick
stays under a frame period (@engine-architect's ruling on row 5's donor hitch): what steps, hashes or folds far goes
elsewhere.

- **The near-ask re-step below the floor runs on a thread of its own** (`with_hold_thread`). The driver copies its
  makings in: the newest base, a runner fork and the set's entries. So nothing the live line does while it runs
  changes its answer. The answer is `HoldAt::Pending` until `hold_done` gives it.
  - A held root, or a state kept at its own frame, answers at once.
  - Should every base fail, the cheaper candidates below it are checked then (`poll_hold`, run each advance), never
    on the ask's tick.
- **The set vector comes from standing fold marks.** `set_at(k)` was a fold from the tail. A member far behind
  holds the tail far back (2456 frames, 9.6 ms, in row 5's 30 s case [V]).
  - The set cursor folds forward with the live line, at most 150 frames an advance, and marks every 64 frames
    from the tail up. A change at f drops the marks above f, and the cursor refolds from the newest mark left.
  - `set_at(k)` folds at most 63 frames from the newest mark at or below k. It is the same vector, by a shorter path.
  - **Strict:** until the cursor has passed an ask's bound, the ask answers `Pending`, and `poll_hold` takes it again
    once the cursor has passed it. A deep change just before an ask (row 5's case) never puts a long fold on the
    donor's tick.
  - **Memory:** one `Vector` (one mark per chain) every 64 frames over the tail window.
- **No state whose following entries may be gone** (`EntrySource::keeps`, S2 v1.41): whoever takes a state asks the
  others for every entry from its frame on. The log is kept from the tail or the kept window's start, whichever is lower.
  So a donor offers none below both, though the log can reach further back while a player is away: it goes once they are
  back. And it offers none below where the log on disk starts, which can be higher on a nearly full drive. The first state is
  kept for this machine's own last resort only. Before, an ask far enough back got it, however old: nobody had the
  entries above it, and the asker's world stood still from there. An ask with nothing left to offer gets
  `HoldAt::Nothing`, and the asker takes a newer world (divergence.md 4.5c). `keeps` reads nothing and counts no
  miss (agreement.md 5). Test: `a_donor_offers_no_state_whose_following_entries_are_gone`.
- **A world that goes on without what it lacks** (`Replica::start_over`, S2 v1.42). While the world lacks an action this
  machine holds, or one whose re-run was lost, no state from there on is offered (`HoldAt::Lacking`). Where the driver
  knows that nobody can give what's missing any more (divergence.md 4.5), this call ends that.
  - **The newest own state at a cut frame becomes the start of a new history** (its body rows are a cut's, as
    everyone else's), at its frame c, by the way an import goes in. The state is
    the same, bit for bit. On each chain with actions it lacks, the head becomes the last one linked here and stamped below
    c; the other heads are the state's own. What is stamped from c on is stepped as ever.
  - **Why not only the heads:** the states before c were stepped without those actions, while the source goes on giving
    them. A later re-run from such a state would step some of them after all, or find no state with the set it needs. So
    none from before c is kept to re-run from, as after an import.
  - Nothing played or shown is taken back. The outcomes below c aren't told any more, as after an import.
  - **Refused, with nothing changed,** and to be tried again: while a re-run runs or is due, while an action it could still
    step waits, or under the player's own code's preview. Refused for good: a world that came from nobody else, one whose
    script's code is missing, and a last action that can't be named any more.
  - Cost: root, transfer and image of the whole world, once, on the driver's thread.
  - Tests: `a_world_started_over_is_served_and_steps_as_if_it_had_never_heard_of_what_it_lacks`,
    `a_world_started_over_names_what_it_lacks_from_before_its_own_start`,
    `a_world_is_not_started_over_while_a_re_run_may_still_bring_some_in`,
    `a_world_with_its_whole_history_is_not_started_over`.
- **For a joiner, no state from past the horizon** (@harness-eng's region cases, 2026-12-24). Somebody else's action stamped below
  it may be on its way here, and whoever began with a state without it could only fetch the history, which a joiner has nothing to
  put on top of. A joiner asks a second after its `Admit` for a state of about that moment, so with three players and more this
  hit 8 of 52 cases on slow machines, and the joiner was "out of sync" for some seconds. So the state given lies at or below the
  horizon; while all from `at_least` on lies above it, the answer is `NotYet`, for two seconds from there at most (`WHOLE_WITHIN`).
  After that somebody is silent, and the newest is given as before.
  **Whoever has shown nothing since they were let in doesn't count** (`EntrySource::horizon_for_joiner`): a joiner holds the horizon at
  its own `Admit` until it has a world, and would wait for itself [@design-reviewer]. **An ask is a joiner's if somebody was let in at the
  frame it names,** by an `Admit` or, back after their game had closed, by a `Return`. A member who takes another world for its own names one as well, but has a log and gets what comes late like anybody
  else: it is given the newest, or it would go back to a world from before somebody fell silent.
  Tests: `whoever_joins_gets_no_state_that_an_action_may_still_come_for`, `whoever_only_joins_does_not_hold_up_the_world_they_wait_for`,
  `whoever_comes_back_gets_a_world_with_all_in_it` (pe-agree), `a_third_player_joins_with_every_action_on_its_way`, `a_third_player_comes_back_with_every_action_on_its_way` and `a_second_player_joins_without_waiting_for_anybody` (pe-app).
- **With `at_least`** (fix (a): a joiner's `Admit` stamp), no state below it is served. While the newest grid frame
  at or below the bound is under it, the answer is `HoldAt::NotYet { retry_after_frames }`.
  The same answer applies if both endpoints of the interval from `at_least` through the effective bound
  lie on a standing swap's replaced line. If only the upper bound is replaced, retry when the last
  safe grid frame falls below `at_least` and no candidate survives in the interval. Neither swap rule
  applies below the donor's import cut. The donor estimates the frames until the time floor reaches
  the first grid frame strictly above T, using the current on-loop window and a minimum wait of one frame.
  Outstanding jobs can delay release. A request without a lower bound still searches for an earlier state.
  An ask that ends just below the donor's tail, by less than one slot of the kept policy (10 s), gets `NotYet` as well, with
  the frames until it reaches it: an ask with `at_least` is made again for a newer frame (every take's is, whatever it is for:
  `Joiner::ask_up_to`; a join's after 10 s), and the tail stays for a slot.
  Right after a swap the donor keeps only the copy's newest states, about a second of them, and an ask is about that old.
  Before, that was `Nothing`, a final refusal, and whoever joined again fetched the history from the start instead. Not where
  something the donor's world lacks holds the bound, nor with no horizon. Test:
  `an_ask_just_older_than_what_a_swap_left_is_not_yet_and_fits_when_it_says`.
  `RerunStatus::replaced` (S2 v1.36) names the frames the standing line covers, `a..=b`, for a donor's log
  (@api-eng's swap-wait term); `None` while no swap's line stands. It is the hull of the replaced intervals below.
- **Replaced intervals** (the shallow-deferral ticket; @engine-architect's and @fable-reviewer's reads, 2026-12-17).
  Each swap replaces the frames `[L + 1, T)`, from its lowest late entry L (from 0 with none noted) to its frame T. The
  ring's keys there are the old line's, which lack its late entries; the replica keeps one such interval per swap,
  merged where they overlap or touch, and cuts an earlier one at a later swap's lower T. A member whose late entries
  keep coming (deferred over the re-sim budget, each one swapping) keeps its line standing for good, but its
  late entries all lie above the standing T. So the real replaced frames are short separate runs: about 7 of every 10
  frames in the (C) diag. One hull from the first late entry to the newest T covered the whole session (35,788 frames
  after 10 min [V, the long-line diag]); the tail stuck far behind the horizon, so every member's `keep_from` and its
  agreed state stayed minutes old. A frame between two intervals was stepped by the live line after the earlier
  swap and is at or below the later one's late entry, so it lacks nothing.
  - **Readers:** the hold's candidates and its near-ask grid frame (the newest grid frame at or below the bound
    outside every interval), the swapped hold, the bundle-only diff's pin, `grid_root`, and `key_current` (the derived
    states' births and the agreed state's kept keys) refuse a frame inside an interval only. A key at or below a late
    entry was refused below T before; it is current now, as the entry changes no state at or below its own frame.
  - **Pruning:** an interval goes, with exactly the ring's keys in it, once the time floor is strictly above its T,
    no job reaches below that T (none running, pending or following up from under it) and the ring pins no key in it
    (the floor's base can be a passed interval's key once a middle swap's T key has thinned away; the interval stays
    until the pin leaves it). A key is excluded exactly as long as its interval stands (@design-reviewer's
    constraint), so no replaced key becomes a derived state, a base or the agreed state. The line's end (floor above
    the newest T, no job) leaves an interval a pin kept for a later floor move.
  - **Roll-backs** (the roll-back ticket, @engine-architect's and @design-reviewer's reads, 2026-12-18): `roll_back`
    restores the newest key at or before its target that lies outside every interval, never below the floor's base
    key (the source may no longer hold the entries to step up from there). With none, it refuses: a fault,
    `RerunCounts::rollback_replaced`, and the change from the target up kept as lost (`rerun_lost`), so final reads
    hold there and the signatures go on to Desynced until a re-run from below it or a repair's import brings it; never
    dropped silently. No path reaches the refusal [I]: T's key is pinned while the floor is below T, and at the
    line's end the floor's base moves onto a key at or above T before T's pin goes. It is a guard; the unit row builds
    the ring by hand.
  - **Lowered base** (the release swap loop, 2026-12-18; @engine-architect's find in s1runs fz-natural, @fable-reviewer's
    design). One entry arriving below the floor (a load spike) starts a re-run whose swap's line stands with T a few
    frames behind the present. Every later late entry stamped below that T took the re-run path too, and each new
    interval overlapped the last, so they merged into one hull from the first late entry up: no current key was left
    below T, every late entry became a re-run and a swap (5-8 a second, 37-59 ms each on the live thread, in release),
    and the line, the tail and the agreed state stood still for the rest of the session. Now a late entry at `f`, at or
    above the floor and below T, takes the newest state the last copy saved (`rerun_states`) at or below `f` and at or
    below what any job, pending change or follow-up waits to bring, whose vector is the set's there, and installs it
    as the live state at its frame k, as a swap parked lower would: T drops to k (its pin moves), every interval is cut
    at k, the ring's keys above k go and k's key is saved from the copy's state, and the jobs go (the live line now
    steps every entry from k). The ordinary roll-back onto k follows and is reported as one (`changed_from` = `f`),
    and the change is never deferred (R2), which would stand the line up again. The floor passes k within a window and
    the line ends. With no such state (none saved there, or none whose vector fits), a preview standing, a history
    fetch, a masked job or a recheck running, or a lost change, the entry is re-run as before. Counted:
    `RerunCounts::lowered`, and a started job that went with it in `RerunCounts::jobs_covered`.
  - **Unchanged:** the rest of the line keeps reading the newest T (`rerun_floor`): the rollback flag, the masked
    job's old-line keys, the queue's `below`, the kept line, the passed states and the cut
    vectors.
  - **The fold's marks** go below the tail the source was told, at that report (as the set cursor's do): the base
    search reads them from the told tail up. Before, nothing trimmed them below it, and a line that never ended
    held 7,470 after 10 min.
- **A swapped hold** (S2 v1.37; the stuck-donor join, tier 2 run 50099076951; coordinator's ruling (B), @fable-reviewer's
  conditions). Back-to-back swaps keep a line standing for as long as late entries keep coming below the floor, so a
  join ask whose window lies in its span would wait for good. When the ask's grid frame g is in the span, it is
  re-stepped there instead, always on the hold thread (a replica without one, such as pe-harness's gate or a test's,
  waits as above; the app's replicas always have it):
  - **Bases:** first the swapped-in copies' own saved states at or below g (`rerun_states`, newest first, each through
    its own copy's registry), then the live line's kept states at or below g outside the span (@engine-architect).
    Each counts only where its vector is the set's below its frame, the kept-state check: a state is its set's
    whichever line saved it, and an earlier copy's state below a later late entry is no longer one. Never a held root.
  - **Entries:** the set's, from g down as far as the source keeps them; a base below that goes.
  - **Self-check:** where the copy that saved the base passed g with this set (`rerun_passed`), the job's root there
    must equal the copy's, or the base is refused. `RerunStatus` counts the swapped holds served, the checks, the
    mismatches (a copy and a re-step of one set that disagree: a determinism break to report) and those served with no
    copy root to check; pe-app's `SimStats` carries the served and the mismatches.
  - **No fallback:** a span ask's job has none, since a fallback is held on the live thread.
  - **Held** as any hold job's state (`held`, `image_held`), so a plain swap's `release()` keeps it until its serve
    ends. A history swap drops it, as it drops every held state below its T.

Rows: `a_far_re_step_runs_off_thread_and_holds_what_the_inline_path_holds`,
`set_at_from_the_cursor_s_marks_is_the_full_fold_s_before_and_after_a_deep_change`,
`after_a_deep_change_a_donor_s_ask_waits_for_the_set_cursor_and_no_tick_folds_past_the_cap`,
`when_every_base_fails_the_fallback_answers_else_some_none`,
`a_hold_with_at_least_serves_nothing_below_it_and_answers_not_yet_until_its_bound_passes`.

### 14.6 A history fetch's image as a re-run job's base (M2 A4)

The user's C5 (b): a member fetching history below its base never freezes. The image the fetch pulls (divergence.md
4.5c) becomes a re-run job's base instead of the live world (`rerun_from_signed`, design reviewed by @engine-architect).

- **The start:** the call only starts the job, replacing any job running, pending or queued (its base is below their
  changes). The job's own thread patches the image onto an empty world, builds its physics and checks its root
  against the signed one (with `rerun_onto_own`, onto the state of mine it was compared with, whose rows it first hashes
  again; divergence.md 4.2); nothing of it runs on the driver's thread. A wrong root (or a record failing its proof
  against it) ends the job as `history_mismatches`, with nothing changed. Once the root holds, `RerunStatus::history`
  reports it `checked` and `history_base_snapshot` gives the image's world snapshot; the driver re-bases agreement
  there, and the job is fed from the next advance on. Below the member's old base (the source's kept start when the
  job began) agreement is still relinking: a frame there at or above the source's h waits, with no fault, as long
  as h moves. Once h has stood for 30 s of present (`T_join`) the rest of the gap is fed as it stands, with no wait at each
  frame, later links coming as changes; a frame the source answers `None`
  for at or above its kept start waits too, and one below it is a dropped feed (@world-chunks; @api-eng's e2e run,
  where the first feed came before the relink and failed).
- **A world taken** (divergence.md 4.2, 4.5d) is based the same way, but the driver re-bases agreement only once it is
  live, so h can't move before its swap. The driver says so at the check (`Replica::history_is_taken`), and the job waits for
  no h: agreement holds every frame from the image up, in memory or on disk. Without that, a member that hadn't settled
  for longer than its memory reaches back (70 s) never settled again: the job waited for h and h for its swap.
- **A roll-back that covers the changes a job runs for** drops the job, but never this one: it brings more than they do.
- **The bundle-only diff** (S2 v1.35; coordinator ruling 2026-12-17, the pin): when pe-diverge accepts a take's
  offer at g it pins my state there (`Replica::keep_diff_base(Some(g))`): a copy-on-write clone of the ring's key at
  exactly g, as my live line stepped it (none a preview saved, none of a replaced line), with the entry set it stepped (its absolute heads). My line is then a few frames past g, inside the
  ring's dense keys, which it thins long before a slow fetch's job swaps in. While my line trails g, it saves g as it
  steps it; a re-step through g (a rollback for a late entry below it) replaces the pinned state, so the pin is the
  line as it stands; another job's swap over g makes it unknown. Just before this job's swap installs, the replica
  compares the pin with the job's checked base: if my entry set isn't the image's heads it answers `SetsDiffer` (a
  late entry, either way, makes the states differ where it acted, so no leaf is blamed; @fable-reviewer), else the
  two trees descended together where their hashes differ. It keeps the answer until the next history job starts
  (`Replica::differing_at`: `NotYet` while the job runs, `Leaves` or `SetsDiffer` after its swap, `Gone` when no
  pinned state or no such job). The pin is one world model save, no physics image (the tree's `physics_global` leaf is
  a record), released at the job's end, by `keep_diff_base(None)` (a pull that failed) or by the next pin: at most
  687 KB of records at 500 balls (282 KB at 200, 23 KB at 8), shared copy-on-write with the live line, so less while
  little moves [V, release fault rows, 2026-12-17; the physics image, 1.57 MB at 500 balls, isn't held]. On the tick
  the clone took at most 16 µs and the compare at most 0.67 ms at 500 balls, once per take [V, same runs]. Since
  Isolation Invariance's step 18 the compare runs on a thread of its own, as it builds two whole trees, and
  `differing_at` answers `NotYet` until it is done. A key whose rows were never written is pinned with its physics
  image, and that thread writes them first (`with_rows`), so neither the pin nor the step at g takes a root for it. Counts:
  `RerunCounts::diff_pins`, `diff_pins_known`, `diff_unknown`, and on the tick `diff_pin_ns_max` and
  `diff_compare_ns_max`. pe-diverge puts the answer in a take's rung-2 bundle (divergence.md 6).
- **The swap, a new history based at the signed frame g:** as any swap at T near the present, plus what an import at
  g would set: the image's heads become the absolute base (`import_chain_heads`, so the copy's signature records and
  every later one build on them), `imported`/`import_at`/`import_root` name it, and nothing of the replaced line's
  modules or signature records stays. Below T only the job's line is kept: the old line's ring keys (T's key is made
  again, whole), derived states, earlier copies' states, fold and marks, the set cursor and its marks (as at an import;
  they re-seed from the first state), live roots and held states (but those a serve names) go, and the tail the source
  was told resets. The first state is the image's at g, made a key of this physics
  world by restoring the image's transfer in place before the swap's own (one extra transfer restore per history
  swap). The time floor stays where it was (at or above g); a later change in [g, T) re-runs from the new history's
  states. The epoch stays: the physics world is the swap's transfer, not a new one.
- **The swap's records follow what it changes, not the history it re-stepped** (@engine-architect, 2026-12-09): the
  copy's change and activation records are noted for the views, and kept for a kept re-base, only from where this
  replica's views began (`notes_from`: 0, or its last import's frame; a history swap leaves it), and every outcome
  below that frame is dropped, the old line's too: nothing there was ever told here. Row 5's 180 s case had noted
  103,469 records from frame 4 (an 82 ms swap tick). Of those, a record the views already hold (the same entry, frame
  and outcome) isn't re-sent, as re-sending it changes nothing for pe-api's `ChangeLog` or the display, and would
  mark a verdict corrected that wasn't (@engine-architect's (b)): `history_unchanged` counts it, `history_noted` only
  the changed ones. Both rules hold for every swap, an ordinary job's too, which can be based below the import once a
  history fetch put the line's base there (@engine-architect, 2026-12-10, after @vdw-physics's trace of a job from
  the fetch's g that noted 99,473 records): `notes_from` bounds the copy's records (`with_records_from`) and the
  install, and `swap_noted`, `swap_unchanged`, `swap_walked` and `swap_handed_below` count every swap.
- **The install reads only the frames that changed** (@engine-architect's option (a), 2026-12-10): comparing every
  record cost about 3 µs a frame of span on the live thread (20 ms of a 25.8 ms swap tick after a 180 s fetch). The
  told outcomes keep a digest per frame (the wrapping sum of a process-keyed hash of each (entry, outcome) told there,
  and their count; never saved or sent), and the job sorts its swap's records by frame and digests them on its own
  thread. The install compares one digest a frame from `notes_from` (or the late entry) to T, walks only the frames
  that differ, and moves the records whole; a debug build checks every frame it skipped. `history_walked` and
  `swap_walked` count the records walked.
- **The install notes nothing; advances from its own on do** (@engine-architect's ruling, 2026-12-10): after a 180 s
  fetch about 95% of a history swap's records really change (the slow member's old entries change later writes'
  `overwrote`), so skipping can't help, and noting them in the install grew with the span (about 3 µs a frame). The
  install queues the differing frames' records as one batch (`swap_queued`), and each advance (the install's own
  included, after it) notes up to
  `NOTE_RECORDS` (1,024) of them, oldest batch first, in frame order (`drain_notes`). The told outcomes lag with the
  views, so WorldApi's `outcome` and the views say the same at every tick, and the next swap's digest compare is
  against what was told.
  - A queued record is dropped (`swap_superseded`) if its entry was written under a newer sequence than its batch's
    (a live step, a settle's `Dropped`, a later batch), or if its frame was re-derived since: a later swap's install
    over its span, a live roll-back, a re-base or a removal each log their sequence and frames. The frame rule covers
    a later swap that says again what was first told, and so queues nothing there (amendment A).
  - Otherwise it is compared with the told outcome, skipped if the same, and else told under its batch's sequence (so
    a later batch's record of the entry stays newer) and noted.
  - While records are queued, the views' final frame waits at the lowest of them, or at the final frame already told
    if that is higher (amendment B). A drained record is marked corrected only if it lies below a final frame the views
    were told, which the hold makes the one told before its install.
  - `note_peak`, `note_ticks` and `note_tick_max` count the most records queued at once, the advances that drained
    any, and the most one advance read. A batch's records go to the kept records once it has drained.
  - An import (rung 2, a take) drops every queued record: they are the replaced history's, and below the import
    nothing is this member's to tell (@neon-reviewer's Medium).
- **The told outcomes are kept within a window** (the outcomes floor; @engine-architect's design as
  @coordinator-opus ruled it, 2026-12-16, with @fable-reviewer's three conditions). Without it a founder kept every
  applied entry's outcome all session (about 300 B each, about 4.3 MB a minute per member at n = 2 [V, on the pe-log
  trim's tip]): `notes_from` is 0 for a founder, so nothing was ever dropped.
  - The floor is `min(final_told, frame - window)`, where the window is `OUTCOMES_WINDOW_S` (pe-seams: pe-agree's
    `REFORK_WINDOW_S` plus `REFORK_MARGIN_S`, 65 s; `ReplicaConfig::outcomes_window` in frames). It only rises, in
    steps of a second at least, at a publication, and never above a queued note's record, so no queued correction
    goes untold and forgetting re-derives nothing (`raise_outcomes_floor`). An import starts it at the import's frame.
    `Replica::outcome` answers `None` below it.
  - A swap compares and itemises from `max(late entry, rerun base, notes_from, outcomes floor)`. Below the floor the
    told outcomes are gone, so the swap tells the span coarsely: the next view's `unlisted_corrections` is `[from, to)`
    from where the swap reached to the floor, repaired at T (merged across swaps before one view), set whether or not
    anything changed there, and `swap_below_outcomes_floor` counts the swap's records there. pe-api tells it as one
    `session` item and marks the changes it tracks in the span `unknown` with `repaired_at` (api.md 5.4).
  - What reaches below it is a re-step older than the window and below the final frame told: a repair's history
    swap. An ordinary re-run starts at or above the history's tail, and the floor is at most the final frame told;
    the tail can sit below the final frame told while h stalls far behind (a silent member), so a late entry between
    the two would also be told coarsely, which is the ruled behaviour (@fable-reviewer). A late entry the agreement
    still reforks for is inside the window; the margin covers the job's time to its install. The replica never sees
    a refork as such: an agreement branch change reaches it as a re-run from that frame, below the tail by the
    history path or an import, so row (c)'s history re-run from the refork window's edge is the deepest refork it can
    be asked to itemise (@engine-architect).
  - The activation records keep their old reach: they are few, and `acts_played` keeps their keys. `played` and
    `acts_played` take no new floor: they hold only frames with effects or activations.
  - Limits, recorded and not fixed: memory is bounded only while the final frame moves (a silent member holds it,
    and the floor with it; a hard cap with the same coarse tell past it is a follow-up), and an admin rewrite
    (post-MVP) is told as a repair, not itemised.
  - Tests [V]: `sim.rs` (pe-app, release) a founder at n = 2 for 4 min holds about the window's outcomes (red: every
    applied entry's, 57,590 against 22,800); `restore.rs` the default window is the refork window plus its margin; an
    ordinary swap with the floor moving below it itemises as without the floor; a re-run from the refork window's edge
    (scaled, with the real margin) is itemised in full; a re-run older than the window gives the same T, root, objects
    and final frame as without the floor, the same records from the floor up, none below it, and one coarse span.
- **Ends:** `history_swaps` at the swap; `history_mismatches` for a wrong root (the donor's); `history_failed` for a
  failure, a dropped feed, a stale or refused swap or a cancel by an import; `cancel_history` ends it uncounted. On
  every end without the swap, the late changes the job superseded at its start go back pending and its lost change
  lost again, so the ordinary path re-runs or counts them (@engine-architect's M1). A change reported below g while it
  runs has no base after the swap. What the image lacks of it is noted (6.1a), as for a change that comes later, and the
  rest is in the image: no fault, and nothing lost. Before, the driver took a second world for it.
- Tests [V], `restore.rs`: the swap ends on the never-late oracle's line, with no held state of the old line left
  (red: the old line's held states kept) and every signature record made (red: the import base not moved, one
  unrecorded); a wrong root changes nothing; a dropped feed fails and leaves the live line; a later push just above g
  re-runs from the new history's states, never the old line's; a change below g is no loss when the image has it, and
  is noted when it lacks it (red: a no-base and a lost change); a cancel after the check changes nothing; a superseded change comes back after a wrong root or a cancel (red: not put back); the
  job waits on h inside its gap (red: it swaps while h is low) and on frames the source doesn't hold yet (red: a
  dropped feed); after a history swap `hold_at` serves nothing below T while it stands; a history swap notes records
  only from the member's import, outcomes below it `None` and at or above it the oracle's, `history_noted` the
  entries from the import to T with `history_unchanged` (red: noted from g, the push's outcome told); a history swap
  re-sends no record the views hold, most are unchanged, and the views' newest records and WorldApi's outcomes are
  the oracle's (red: every record re-sent); a history swap's install walks no record over spans to 160 and 640 (red,
  every frame walked: all of them); an ordinary swap below the import notes and hands nothing there (red with the
  bound on history swaps only: the change told at its frame); an ordinary swap notes only the changed record, its
  views the same (red: every record re-sent); with the queue held, a swap's install notes nothing, and one record an
  advance drains it in as many advances, each told before the final frame passes it, ending at the oracle's outcomes
  (red without the final frame's hold: the final frame passed the queued records); a second swap that says again what
  was told supersedes the first one's queued records in its span, and the views and outcomes end as the oracle's that
  never had the late entry (red with only the per-entry check: the dropped entry was told); an entry settled
  `Dropped` while its swap record waits stays `Dropped` in the outcomes and the views (red without the per-entry
  check: the queued record was noted after it); an import while a swap's records wait drops them, and none is noted
  below it after (red without the drop: they were). `outcomes.rs`: a frame's digest is that of the outcomes told there
  now.
