# The world model (WS-world)

Status: **r12, 2026-11-11.** r11 is on world/core-v1 (with the first WS-world code), reviewed piecewise. r12 follows
pe-seams S2 v1 (c93fa631): the tree is addressed by nibble prefix, and `pe_seams::Node::hash` is the single definition
of every tree hash (6.2, 6.5); it adds a hierarchy depth limit (3.3, @chunks-reviewer's Q2 via @coordinator-opus); for review of those parts. Written by @world-model. Nothing in it is built.
Reviewers: @design-reviewer (section 6, the hash tree, and section 7, the edit entries and their conflict rules);
@chunks-reviewer (everything else). Seams S1, S2 and S5 are proposals to @engine-architect until pe-seams v0 is fixed.

Sources: the re-founding plan (`docs/refound-plan.md` on `docs/refound-plan`, b610464), sections 2.1, 3.1, 3.2 and 5;
@fable-reviewer's review files 04, 11, 14 and 17 (`<notes>`); the user's decisions of 2026-11-10 in
`<notes>`; the code of `crates/pe-core` and `crates/pe-sim` at main 926bc9d.

Marks: **[V]** verified in the code or record named; **[I]** my design judgement, open to review. **[U]** a user
ruling, cited by message id. Where this file and a user ruling disagree, the ruling wins and this file is wrong.

## 0. What this file fixes, on one page

- **The world is data.** A world is a tree of objects. Each object has a 128-bit id, a parent, ordered children and
  components. Variable-length data (names, meshes, textures, script sources) lives in content-addressed blobs,
  referenced by a 256-bit hash. The ball-pit template is a set of edits, not code.
- **Everything that matters is hashed** in one tree: objects, their components, edit versions and physics state, and
  the world tables (the component registry, script versions and their pending commits, governance, claims,
  cooldowns, tombstones, pending hand packs, push windows, field modes, the feed and the cycle pins). The root goes in
  every cut. A mismatch descends to the objects that differ, in a few rounds.
- **One edit entry, three conflict rules,** applied in the agreed order:
  1. *exclusive holds* (grabs): the first wins;
  2. *edits with a precondition* (the version the author read): refused if stale, naming the entry that won;
  3. *plain writes*: the latest in the agreed order wins, and the overwritten author is told.

  A transaction applies all or nothing. The user's rule for a delete against an add-on is the
  ordinary rule, live and in a merge, not a special case.
- **Ids are derived, never counted.** An object's id, and a new script asset's (7.9), is a hash of the entry that
  created it, so it is the same on every machine, before and after a rollback, and in a merge, whatever the arrival
  order.
- **Positions cannot become numbers by accident** (the user). `Pos` has no readable fields. The only
  way to raw numbers is `pos - Pos::ORIGIN`, which gives an `Offset`. The engine obeys the same wall as scripts. The
  chunk index never saturates: an out-of-range result is a refusal, and its encoding already reaches past 64 bits.
- **Field modes** (3.7, design only): a field is synchronized (the same for every player), decoupled (one value
  per player, and any player's value can be known by all) or desynchronized (one per player, private). Most fields
  are synchronized. As little as possible is published, and a value drawn per frame never reaches the shared world.
- **Kept, and evolved:** pe-core and pe-sim. Their existing tests stay green except where a test pins a format this
  file changes on purpose (section 10 lists each).

## 1. Scope and boundaries

**WS-world owns** `crates/pe-world`, `crates/pe-sim`, `crates/pe-core` and this file (plan 3.1).

**In M1:**
- the object tree, components and blobs (sections 3-5);
- the hash tree (section 6);
- edit and input payloads, their validity rules and the three conflict rules (sections 7-8);
- 128-bit ids (section 2);
- the coordinate format and the type wall (section 4);
- the world tables that the hash must cover in M1: governance (as storage, with a minimal permission check),
  claims, cooldowns, the registry, script versions (section 5.4);
- the world-model side of seams S1, S2 and S5 (section 9), and the data S6 (WorldApi) reads.

**Not mine,** with the owner who decides:
- the entry envelope, signatures, chains and order: WS-agree (pe-log); I define only the edit, input and governance
  *payloads*;
- what a frame steps, rollback, and binding bodies to physics: WS-state (pe-replica, pe-physics);
- governance *rules* (roles, kicks, guarded mode): WS-gov, M3. M1 stores the tables and checks one permission;
- the logic runtime: WS-logic. I store logic state as components and script sources as blobs, and hash both; compiled modules are each machine's own (3.4);
- `Pos` and `Offset` *for scripts* (typed spaces, `OffsetFrom<Parent>`): WS-logic's pe-sdk, on top of section 4;
- the repair ladder and the merge engine: WS-diverge. I supply the diff and the patch (section 6.5).

**Later in WS-world:** the world record keeping every entry from creation (M3, the user 19:09Z); saves as signed
named roots (M5); domains per contact group (the format is ready from M1, section 6.2).

**The world line tool** (the user; fable-review file 19;
@item:primordial-engine/world-line-visualization-tool-braided-glowing-li): any admin can take out a view of each
player's recorded actions as braided lines. So that long histories draw cheaply, each stored state of the world
record (M3) carries a **per-player summary** since the previous stored state [I, with @diverge-eng]:
- per member key: the count of entries by class, the count of edits applied and refused, and the count of objects
  touched, with a 256-bit digest of their sorted ids;
- the line id, and any branch or merge made in that interval.

pe-diverge computes it from the entries' footprints; the world record stores it beside the stored state, covered
by that state's signature. It is derived from the log, so it is not in the world root, and anyone can recompute
and check it.

## 2. Identity

### 2.1 Object ids

- `ObjectId(u128)`, world-scoped. `ObjectId::NONE` is 0 and never names an object.
- **Derived, never allocated** [I]. The id of the `k`-th object an edit entry creates is

  `ObjectId = first 16 bytes of BLAKE3("pe.object" ‖ line id ‖ author key ‖ chain id ‖ author's chain seq as u64
  LE ‖ k as u32 LE)`,

  agreed with @api-eng (its O2). The author knows its key, its chain id and the next sequence number of its own
  chain when it composes the entry, so the ids are known before ordering and before signing, and they do not depend
  on the envelope's hash format.
- **(chain id, seq) is unique for the world's whole life** (@chunks-reviewer's N1). A chain id is
  `BLAKE3("pe.chain" ‖ line id ‖ author key ‖ nonce)`, where the nonce is 32 random bytes the author picks when it
  starts a chain and puts in that chain's first entry. Two requirements on S1, for @engine-architect and WS-agree:
  - a member writes on one chain at a time. It starts another at a restart, a rejoin, and a return after a long gap
    (agreement.md 2);
  - a chain that starts has a new nonce, so a new chain id. Its sequence numbers then derive fresh ids and never take an earlier object's id,
    even after that object's tombstone has expired; and an honest restart is a new chain, not an equivocation. Two entries with one sequence number (equivocation) would derive the same ids; pe-agree
  drops both as proof against their author, and applied both, the second's object would take the place of the first's. A result of 0
  is replaced by 1 (probability 2^-128).
- **Why derived, not counted.** Today an id is `(creator, counter)` [V `crates/pe-core/src/ids.rs:50-58`], with a
  per-creator counter in the store [V `crates/pe-sim/src/store.rs:28`]. Under reordering (rollback, a merge, a
  world-line merge after a long compile) a counter hands out different ids depending on what applied first, and a
  later entry that names the object (an agent's "double the cube") then names the wrong one. A hash of the creating
  entry is fixed when the author writes the entry. The author knows the id at once, which keeps edits local-first.
- **Objects created by logic** get `BLAKE3("pe.spawn" ‖ line id ‖ spawner object id ‖ frame ‖ n)`, where `n` counts
  the spawner's *applied* spawns in that frame. Systems run in a fixed total order (script id, then system index)
  and each command names the bound object that issued it, so `n` is deterministic. A call that traps or returns a
  bad status has all its commands discarded, and its spawns do not advance `n`. Confirmed by @iter-bench (WS-logic).
  Per-player scripts (M2) never spawn as logic: their effects are their player's inputs, with ids by the edit rule.
- **The line id in every derivation** is that of the line the entry was authored on (2.3), which the signed
  envelope names. So two branches that each create objects never derive the same id, and after a merge every
  object keeps the id it was born with.
- **Objects of a preset** (the ball-pit template) are created by the edits on the preset's own line, so the first
  rule covers them, and two worlds branched from one preset share those objects by id.
- **A player's hands and body can be told by their ids alone** (`ObjectId::of_player`; @engine-architect, @chunks-reviewer, 2026-12-25). The lowest
  24 bits are a mark, `0x686e64` for a hand and `0x626f64` for a body and its drawn shape; the other 104 are the hash's. No other
  object made by an edit or by world logic has a mark: where the hash happens to end like one, its lowest bit is flipped. So whoever has only a part of a domain
  still knows from an edit alone that it names a hand or a body, wherever that is, and before that player has come: their ids
  follow from the frame, so somebody could work them out before. What names its object's id itself may not name one with a mark: `Bring` and `Calls` (7.8c), and a
  home's file, where it counts as none. To find two hands or bodies with the same id takes about 2^52 tries [I], and two members who are
  both let in; that is accepted.
- **Whoever really makes an id gets it** (@engine-architect, @chunks-reviewer, 2026-12-25). The ids an edit will make can be worked out before
  it, so somebody could put something with one of them into a far place, where not everybody sees it. So before the edit's first op, whatever is
  here with an id that it makes goes first, alone: what hung on it hangs nowhere then, where it is, and its tombstone and trace go too.
  Whoever hasn't got it says the same.
  - What the same edit makes twice is refused, as everybody sees from the edit alone. So is a precondition that something the edit makes or
    brings isn't there (`Absent`): whoever has it would say otherwise than who hasn't.
  - It is counted (`Footprint::pushed_out`, `Stats::ids_pushed_out`): no honest edit does it, so anything but 0 is somebody's trick or a
    fault of ours. Two derivations that give one id by chance aren't expected in the life of the project, at 128 bits.
  - What a script makes is still refused if its id is taken; that follows with pe-logic.
- **A refused create creates nothing.** A later entry naming the id it would have had finds no object and no
  tombstone, and is refused with `Unknown(id)`. Only a tombstone orphans (7.5).
- **Ground ids, and grinding.** Derived ids are uniform for honest authors. A member could grind entry bytes so its
  ids share a prefix of d nibbles, at about 16^d work per object; that only deepens a few trie paths, and the trie
  and its diff walk are sized for the full depth of 32 (6.2).
- **A transaction names its own new objects** by a local index (`New(k)`) until it is applied; the API resolves
  `New(k)` to the derived id. So an agent can create a cube and parent a light to it in one transaction.
- **Order.** Ids sort as `u128`. Iteration in id order is deterministic and has no meaning beyond that; children
  carry their own order.
- **Carrying between worlds** (copy then remove, Q7 [U]) creates a new object in the destination by an
  ordinary edit, so it gets an id derived on the destination's line. The source's `(world, id)` may be kept in a component for provenance;
  nothing depends on it.

### 2.2 World ids, entry ids and member ids

- **`WorldId` goes; a world is a line** (2.3). Today's `u32` [V `ids.rs:84`] is replaced by `LineId`, a 256-bit hash.
  The plan's "a world's id is the hash of its signed genesis" (plan 2.1) no longer distinguishes worlds once every
  world shares the origin's first entry, so the line id takes its place everywhere (@diverge-eng's R-W1).
- `EntryId` is pe-log's 256-bit entry hash. The world model stores it wherever it must name an edit (the versions of
  section 7.3, tombstones, refusal reasons).
- **Members.** The world model names a member by its 32-byte public key (`MemberKey`) wherever the name is stored in
  the world (hand ownership, claims, roles), because a session-local index changes when a member rejoins (file 04,
  defect 7). pe-log may keep a compact session index for the wire; it never enters world state.
- `pe_core::LOGIC` (member 0, world logic) stays as the author of logic-caused changes. In stored fields it is the
  all-zero key. Governance refuses the all-zero key as a member's key (it is a small-order point, which strict
  signature verification rejects anyway), so no member can act as world logic.

### 2.3 Lines, the origin and branching

The user: "i like the idea of there not being any real distinction between different worlds, and all
worlds can be descendant of one singular world "origin". all worlds can be merged with all other worlds, and if they
share history, that history is kept." And: "the origin is an empty world, and there are also other
preset worlds that sprout from it with some preset content". The design, agreed with @diverge-eng [I]:

- **One tree of versions.** Every world is a line in one tree whose root is the origin. Making a world, copying it,
  forking it and starting from a preset are one operation: a **branch**.
- **The origin** is a constant built into pe-core: an empty world. Its record is one entry whose bytes are fixed for
  ever: the format tag `"pe.origin.v1"` and nothing else (no key, no signature, no content, no registry).
  `LineId::ORIGIN = BLAKE3(those bytes)`. Every engine version must produce exactly these bytes, so a test pins
  them, and changing them is forbidden.
- **A branch entry** creates a line. It is a signed entry naming its parent line and the state it branches from,
  plus the new line's settings (5.1). The new line's id is the branch entry's hash. The state is either a final cut
  of the parent (its frame and root), or a stored state signed by the brancher (its frame and root): a removed
  admin's saved copy, "as it stood up to the moment they were removed", is a local stored state and not at a final
  cut, and the merge's search for a common base must find it (@design-reviewer's r9 Low 3).
- **Who signs a branch entry** (@chunks-reviewer's r9 L4): the member who branches, with their own key. The entry
  sits outside every chain, on the parent line and on the new one, since the new line's id is its hash. Who may
  branch is governance (WS-gov): by the user's rulings, any admin, and a former admin for the saved copy they keep.
  A merged line's head names both parents (WS-diverge's merge record).
- **Entries on a line** are signed over that line's id (S1), and object, chain, spawn and hand ids derive from it
  (2.1). A merged line accepts the entries of every line in its ancestry, so both parents' signatures and ids stay
  valid after a merge, but **only up to each parent's merge point** (@diverge-eng, after @design-reviewer's review of
  divergence.md): the merge record names, for every chain of each parent line, its last included (chain id, seq).
  An entry a parent line's chain makes after that point belongs to that line alone, so an admin who keeps playing on
  a parent after the merge does not leak entries into the merged line; bringing them in needs a new merge.
- **A chain belongs to one line.** A member that continues on a branch (a saved copy reopened alone, a rejoin that
  keeps a fork) starts a new chain there, with a new nonce, so (chain id, seq) never repeats across lines.
- **Presets** are ordinary lines one branch from the origin, shipped with the engine as records. A preset can be
  re-versioned by publishing a new line; worlds made from the old one keep it in their history. Only the origin
  never changes.
- **Engine components are registered by the first branch from the origin** (a preset, or an empty world), not by
  the origin, since the origin can never change while engine components may. A newer engine that changes an engine
  component gives it a new id (3.2), and a line keeps the descriptions it was made with. A later engine never upgrades
  a line in place: the line's entries ran under the older rules, and the newer engine can't step them again.
- **A save opened by a later engine** (release compatibility, A9: @provenance-eng, @engine-architect; design, not built)
  takes two steps, so no two openings ever sign entries on one line:
  - **The conversion** turns the saved state into this engine's form: a pure function of the save's bytes. Its record
    is unsigned, and its id is a hash of the parent line, the parent frame, the old root, the new root, the content
    version it converted to and the rules versions of the crates that compute outcomes. Anyone who holds the save can
    compute it again, so two admins who convert apart get the same record, and two engines that convert differently
    never do. It grants nothing: permissions come from the old state. It isn't a line, and no entry is signed on it.
  - **The opening** is a branch, like any other: a signed entry that names the conversion's record as its parent (the
    saved state itself when nothing was converted), and whose hash is the new line's id. **Opening a save is always a
    branch**, converted or not, or two people who open one save would sign different entries on one line. Two openings
    made apart are two lines with a common parent, which is what a merge needs; to play together, one opens and the
    other joins.
  - **The parent frame is the frame the old root is signed at.** A saved state with no signed root (one kept between
    final cuts and signed by nobody) has no root anyone vouched for: it gets no conversion record, and opens as unvouched
    content, on a line that names no parent state.
- **Old records stay readable for ever** (file 20, 5): every payload format carries a version tag, and a decoder
  keeps every version it ever accepted [I].
- **What a world is called** is a label on a line, which its admins set; labels need not be unique.

**Merging two worlds that share only the origin** (or a preset), the parts that touch the world model; the merge
itself is WS-diverge's (M5, "re-merging later, by choice"):

- **Placement** (the user's answer 1, accepted as recommended): the incoming line's objects are placed where the
  admins choose, by default beside the other world and clear of it. The world model makes that exact by requiring
  the shift to be a whole number of chunks per axis, and applying it to **every `Pos`-typed field** of the incoming
  objects (the schema marks them): root transforms, and also waypoints, spawn points and targets stored on any
  object (@design-reviewer's r9 Medium 2). An integer chunk shift changes no in-chunk offset, and so no bit of any
  relative position, physics frame or script result [I]. `Offset` fields and child-local transforms are relative,
  so they do not shift. `Pos` values held in the incoming side's world tables shift too: the last world transforms
  in its tombstones (7.5), so a later orphan lands where its parent really was (@chunks-reviewer's r9 L2).
- **The shift is checked first** (@chunks-reviewer's r9 L1): every shifted `Pos` is computed with `checked_add`, and
  if any would leave the range or land on the reserved `i64::MIN` (4.3), the placement is refused before anything
  applies, and the preview offers another. Objects the two sides share (a common preset's) are not shifted; they are already in the
  same place.
- **What cannot shift:** a number a script stored after `pos - Pos::ORIGIN` is a plain number, and the engine
  cannot know it was a position. That is the user's deliberate opt-in (4.2); after a placement shift it points at
  the old place. A note for WS-logic's documentation.
- **Settings** (answer 2): the line merged into keeps its settings unless the admins choose otherwise in the preview.
- **World-wide logic** (answer 4): it stays limited to the things it came with unless an admin widens it. For that,
  every incoming object gets a component that names the line it came from, by its place in a hashed list of lines (the
  `lines` table); an object without one was born here. The merge writes those objects anyway, and no other object pays for
  it. And each script row (5.4) holds the set of lines its world-wide
  queries cover, which only an admin's edit widens. The rule itself and its worked example are WS-logic's, before
  it is built (file 20, 7) [I].
- **Merging two `lines` tables** (@design-reviewer's r9 Low 1; @chunks-reviewer's r9 L3): the two sides may give one
  index to different lines. The line merged into keeps its indices unchanged; the incoming side's lines that it
  lacks are appended in `LineId` order; and the incoming objects' components are written for the merged
  indices. It is deterministic. The cost is one row write per incoming object (shared objects already carry the
  merged-into side's index), which the placement shift touches anyway.
- **History is kept, deleted things included** (file 20, 5): the world record of each side comes along, joined at
  the common ancestor. Dropping history on purpose ("share from now, without its past") is a branch from a cut with
  the history cut off, a later feature.

**For M1:** the origin constant, line ids in every derivation, and the reserved `lines`
table. (`Node` had a reserved `born_on` until 2026-12-24; `made` has its place, 3.3.) Merging unrelated worlds is M5's.

### 2.4 M1's ball pit: disposable genesis code

**Narrowed for M1** (@coordinator-opus, option (a), with @fable-reviewer's conditions).
This replaces "branch entries for one preset (the ball pit) and one world made from it" above and the
preset-as-a-line text of 2.1 and 2.3 for M1 only. Branch entries and preset lines come in a later slice (option (b)),
which fixes the origin's role deliberately.

- **Genesis code, not a preset line.** `pe_world::preset::ball_pit(seed, blobs, origin) -> World` builds the pit at
  frame 0. In M1 one machine creates the world and the other joins by importing state at a cut, so only one machine
  runs this code.
- **Built through the edit path.** The content is one ordinary edit transaction (`Create` ops with their rows),
  applied by the normal edit path (`dry_run_draft_state`, so encoded and decoded first). The author is world logic
  (`LOGIC`), which holds `EDIT` only while it applies. The coordinates are a reserved line,
  `m1_line() = BLAKE3("pe.m1.disposable" ‖ "ball-pit")`, a chain derived from the seed, and seq 0. The objects'
  versions name the draft's stand-in entry id (9.2's `Draft::entry`).
- **Nothing in it is the origin.** The M1 line is neither `LineId::origin()` nor a preset line, and nothing here is
  treated as one.
- **M1 worlds are disposable and marked.** A world made this way carries `m1_marker = Some(m1_line())`, which is in
  its root. The save format (6, import in slice C) must carry it, so a later build recognises an M1 world and
  refuses it or imports it as unrelated content. No M1 world is kept across the move to (b).
- **Content only.** The pit has a root named "Ball pit" with a static floor, four static walls, a point lamp and the
  balls (200 by default, at most 500: radius 0.06 m, **18 g each** (density 20 kg/m³, a real ball-pit ball;
  the old prototype's 0.2 kg/m³ made them 0.18 g, lighter than air: @design-reviewer's Medium), damping 0.1
  linear and 0.3 angular, rolling resistance 0.2, the old prototype's layout with a seed-dependent jitter). The world's physics origin is set to
  `origin`. It has no members and no hands. Since 2026-11-30 (pe-app's pit version 2) a second root, "World settings",
  carries the world's `Access` row at LAN and VPN, joinable, not browsable and not private (its reach, joinable,
  browsable and private; app.md 4.3), so a pit can be joined by address (app.md, "Join by address"). It
  is the transaction's last op, so the floor's, walls', lamp's and balls' ids don't move.
- **An interim session's line comes from its genesis record** (@engine-architect, @world-chunks; @coordinator-opus gives the call to world-model). Until join entries exist, an M1
  session starts from a genesis record both machines check (pe-app's `pe_app::genesis`). Its line is
  `preset::genesis_line(record) = Hasher::new("pe.m1.genesis.line").write_len_prefixed(record)`, over the record's
  bytes **without its root**, since the frame-0 root covers the line. The pit is built on it with
  `preset::ball_pit_on(line, seed, blobs, origin, balls)`, so the pit's object ids and, through `World::admit`, the
  hands' ids derive from it. Why: it is 2.3's rule in M1's form, a line is the hash of the record that makes the
  world, so two sessions never share a line, ids or signatures, where `m1_line()` would give every session with
  one seed the same ids. **The record carries a fresh 32-byte random nonce from the OS**, so two sessions with the
  same seed, members and settings still get different records and lines, and one session's signed entries never
  replay into another (@design-reviewer's and @chunks-reviewer's Low on 1c22bd90; the creation time alone is
  weaker). It is never the origin (`ball_pit_on` refuses `LineId::origin()`), the context is in M1's
  disposable `pe.m1.` namespace so it cannot collide with the branch-entry derivation of the later slice, and the
  world still carries the M1 marker, `Some(m1_line())`, whatever its line. `ball_pit` and `ball_pit_with` stay
  on `m1_line()` for tests and single-machine use.
- **Hands come from admission.** `World::admit(line, member, perms, frame, spawn)` is world logic applying a join
  (8): it records the member's permissions and creates the member's two hands (`ObjectId::hand`, owner the member,
  sides 0 and 1) as roots beside `spawn`. The ball pit's admin is admitted this way at frame 0, like anyone who
  joins, with the world creator's spawn (pe-app passes the pit's `origin`) and `ADMIN | EDIT`. For anyone after
  that, every machine must admit identically, so `perms`, `spawn` and the frame come from the agreed join record
  (8), never from local state. The hands' versions are `GENESIS`, since no edit made them; naming the join's entry
  instead is open until 9.2 gives the join an id (@design-reviewer's Low). A rejoin at a later frame gets two new hands (the ids
  include the admission frame, as 8 intends), once a leave has removed the old ones. The avatar root that should
  parent the hands (3.5) is not built yet; its id derivation is open.
- **A returning member** (F3's n = 2 branch; @diverge-eng's design v5, L3;
  @item:primordial-engine/f3-l3-pe-world-rules-for-the-n-2-branch-re-issue)
  [V `a_branch_keeps_every_object_and_a_returning_member_keeps_its_hands`]: an admission of a key that is already a
  member keeps its permissions (the admission's are ignored), its hands and what they hold, and creates only a hand
  side it lacks. A member with both hands is admitted with no change at all, and its existing hands are returned. A
  branch removes no member, hand, claim or permission, so B admitted on the new line finds its rows from the old one.
  Within one line S3 voids an `Admit` of a key already in the epoch (`NoChange`), so a replica that steps one before
  the void is known changes nothing. Whether a member votes is pe-agree's epoch, never a world rule. `m1_session`
  refuses a key listed twice itself (`WorldError::Duplicate`).
- **An admission from the agreed log records the member whatever its spawn does** (M2 F4b, @world-chunks' proposal;
  @item:primordial-engine/pe-world-an-admit-whose-spawn-fails-still-record): pe-seams' membership fold reads the
  member table from the governance entries alone, without a world, so the world can't let anything else decide it.
  `World::admission` is `admit` with the body and hands as the only all-or-nothing part: when they can't be made (an
  id already taken, a spawn whose hand leaves the position range, a refused write), the world gets none of them, the
  member row is written (a returning key keeps its own) and the report (`Admitted { hands, spawn_failed }`) says why;
  roots differ from `admit`'s only in those cases. Such a member is a member like any other: it governs and signs as
  its role allows, and its inputs that need a hand or a body are refused until a later admission makes the sides and
  body it lacks (the returning-member rule above) or it leaves (a leave of a key with no hands just drops its row).
  `admit` stays all or nothing as a whole, for setting a world up. Both refuse an admission of a non-member with no
  permission bits (`WorldError::NoRole`), before spawning anything, since it would make no member (@neon-reviewer's
  F4a finding) [V pe-world `an_admission_whose_spawn_fails_still_records_the_member`,
  `an_admission_with_no_role_of_a_non_member_is_refused_and_spawns_nothing`,
  `an_admission_whose_body_id_is_taken_records_the_member_without_a_body`].
- **The line switch** (`World::switch_line`, trusted; F3 L3): at a branch's frame the replica continues the world on
  the new line. Only the config record's line id changes, so the root moves through it (6.6, config item 2) and every
  object keeps the id it was made with on the old line.
- **The branch record** (`World::begin_branch(parent, tails, sealed)`, trusted; F3 L3, @diverge-eng)
  [V tests/branch.rs]: right after the line switch, before any entry of the new line, the replica records what the
  agreed `Branch` binds: the parent line, each chain's (member, head seq) at the branch's frame, and the sealed
  originals above those heads, each as (chain, seq, entry id, `payload_hash`). `payload_hash` is
  `BLAKE3("pe.branch.payload" ‖ payload bytes)` over the original's payload exactly as signed. The record is the
  `lines` table (6.6), so the root moves with it; a later branch replaces it. Refused, with the world unchanged, for a
  record no `Branch` can bind: the parent is the world's own line (the switch comes first), a chain listed twice, a
  sealed original not above its chain's head, or one listed twice. The founder gains no right from it: it changes
  no member, permission, hand or claim, and saved copies of either line stay out of world state
  (@coordinator-opus).
- **Re-issued edits keep their original's ids** [V tests/branch.rs, with a control: deriving from the entry's own
  coordinates fails the three id tests]. A member re-issues its suffix on its new chain. The payload is
  `0xF0 ‖ parent line ‖ chain ‖ seq u64 LE ‖ entry id ‖ the original payload bytes, unchanged` (105 bytes before
  the original). No transaction starts with 0xF0, since its first byte is the actor's tag, so the two never read
  alike. pe-world applies it only if the reference names the record's parent line, a chain whose member is the
  entry's author, a seq above that chain's head, and a sealed original with that entry id whose `payload_hash` is
  that of the bytes after the reference; otherwise it is refused as `Invalid`, with nothing changed. The
  transaction then applies as any edit, except that its new object ids, row tags (7.6) and new asset ids (7.9)
  derive from the original's line, chain and seq (the author is the same), so they are the ids the original made,
  and a later re-issued edit that names them by id finds them. Its versions (7.6, and a tombstone's `by`) name the
  original entry too (@diverge-eng's M1), so a later re-issued edit's `Version` and `ObjectVersion` preconditions,
  read on the parent line, hold on the new one
  [V `a_re_issued_edit_s_preconditions_read_on_the_parent_line_hold`; control: naming the applying entry gives
  `Stale`]. A version on the new line may therefore name an entry of the
  parent line's history, which a reader looking an entry up by version finds there. An applied re-issue takes its
  original out of the record, so each is re-issued once; a refused one changes nothing and its original stays
  sealed. The record's only other writer is a two-merge's lines-table rule (@coordinator-opus, after
  @fable-reviewer): it may remove a sealed original that merge 1 used up, with the same effect on the record as
  its re-issue (`World::remove_sealed`; `World::branch_rows` reads the branch row and the sealed rows). Both
  refuse a table that holds the line list (key 0), since its positions can't be copied by key
  [V `the_branch_rows_read_and_a_sealed_row_is_removed_as_a_re_issue_removes_it`].
  - **A second branch** nests: a re-issued edit that is itself re-issued keeps its inner reference in the bytes
    the new record seals, and its ids derive from the innermost original. The inner references are bound by the
    sealed hash and were checked when they first applied; they are not checked again (at most
    `MAX_REISSUE_DEPTH` = 8 deep, else `Malformed`). The record is single-generation (@diverge-eng's L2): a later
    branch replaces it, so an original of the first branch still sealed then can never be re-issued. Under design v5
    that can't happen, since B's re-issues apply before its promotion, and only then can a second branch occur; the
    caller (L5) founds a second branch only after the first's re-issues are done.
  - **Room for the prefixes** (@diverge-eng's L1): an edit's encoded bytes are at most `edit::MAX_EDIT_BYTES` =
    `MAX_PAYLOAD - 8 · 105` (longer is `Malformed`), so any edit can be re-issued across 8 branches within the
    entry's cap [V `an_edit_leaves_room_to_be_re_issued_across_every_branch`]. The cap is checked where an edit
    decodes, which pe-api's dry run does before it signs, so an author through pe-api hears of it before submitting
    (@diverge-eng's nit). No recorded edit is that large, so no line replays differently under it.
  - **Other readers** decode an edit with `branch::decode_edit(signed entry)`, which gives the transaction and its
    `Origin`: the coordinates its ids derive from and the entry its versions name, for a plain edit and a re-issued
    one alike. pe-app reconciles a re-issue with its original by `Origin.entry` (S5, @diverge-eng). pe-replica's
    prediction uses it; pe-api's and pe-app's own decoders read a re-issued payload as malformed and skip it, which is
    harmless until they need to show one (an item for @api-eng and @engine-architect when the branch is built end to
    end).
  - Only edits are re-issued with a reference. Input and protocol entries create no ids, so re-sending them needs no
    pe-world rule.
- **Where a joiner stands** (`World::join_spawn`; @engine-architect): a member admitted by an `Admit`
  entry at frame F stands at the feet of the lowest slot along genesis's row (slot i at `origin + (0.6 i, 0, 1.5)`,
  as `m1_session` admits) that no current member's hand takes. A hand takes a slot when it is horizontally (x, z)
  closer than 0.3 m, half the spacing, to the midpoint of where that slot's two hands start, and within 3 m of it in
  height, so that a machine with the place around the slots knows every hand that counts. It is a function of
  the world as the replica stands when it applies the `Admit`, after F's earlier entries in the final log's order
  (a hand entry in the same frame may come before or after it, and the two orders give different spots, each the
  same on every replica). The hands' poses are hashed state, so every replica admits at the same spot. It keeps no
  counter and changes no root. A leaver's slot comes free when its hands go, and a slot someone's tracked hands
  still crowd is skipped. A hand takes at most one slot, so of the first `n + 1` slots, with `n` hands, one is
  free [V `a_joiner_stands_at_the_lowest_slot_no_hand_takes`]. It is an M1 rule, for a
  handful of players (each `Admit` makes its hands at once, so those let in on consecutive frames stand apart): the row grows along +x without bound, so a slot is not always on the floor, and only hands
  are checked, not a player's body, so a slot may be where a player walked. A spawn point the world carries (an
  avatar spawn object, a home template's) replaces it when one exists (@design-reviewer's nits).
- **A leave** (`World::leave(member, entry)`; @coordinator-opus, after
  @fable-reviewer): the world side of the member's final `Leave` entry (pe-agree's epoch change,
  agreement.md 8), applied at its stamp on every replica, as a join is by `admit`. An admin's `Remove` of a member
  (S3 v1.13) applies the same for the removed key, at the `Remove`'s stamp (pe-replica). It is all or nothing, and refused
  with `WorldError::NotAMember` for a key that holds no permission bits. That is its only error, since every step
  below is infallible: a hand's child that can't keep its world pose under the hand's parent becomes a root. In
  order:
  1. **The hands are removed outright,** with no tombstone, so no edit can undelete one; their hand packs go with
     them, and so does any tombstone of a hand of the member's that an edit deleted. A hand's children first move to
     the hand's parent (M1's hands are roots, so they become roots), keeping their world pose and the hand's child
     order, versioned by the leave's entry.
  2. **Every claim by the member ends,** as a release does (7.2): the object keeps its velocity and no cooldown
     starts, so another member may grab it on the next frame.
  3. **The member's input rows go:** its cooldowns and its push window. A later readmission starts clean. A leave and
     rejoin can't be used to skip a cooldown or refill a push budget at will, since a rejoin needs an admin's
     `Admit`: two epoch changes and a person.
  4. **Its permission bits are dropped,** so any later entry of its is refused (`NoPermission` for an edit; an input
     names a hand that no longer exists). pe-agree also makes `Leave` the last entry of the leaver's chain.
  5. **Pending script commits are left to logic.md 6.2a:** the voters stay those at `c`, and an attestation given
     before the leave still counts. A commit whose quorum the leave makes unreachable is voided at that frame's end
     by 6.2a's shared void rule, as `QuorumUnreachable` (`VoidKind` 5), rather than at `D`. The leaver's own pending
     commit voids at activation as `AuthorRevokedAtActivation` if it reaches its quorum, at that frame's end as
     `QuorumUnreachable` if the leave leaves it unreachable, or else at `D` as `Unattested`; a readmission with
     `EDIT` before its `F` would let it activate, since `EDIT` is checked at `F`.

  Everything else the member made or set stays: a leave is not a delete. Its objects keep their rows, and the
  protections it set stay. Until agent powers (8.1) lets an admin clear a lock, nobody can lift those protections.
  By the user's rule a session always has an admin: the last admin can't give up the role without passing it on,
  and the session closes when the last admin leaves [U]. The last admin's `Leave` takes effect like any other, and each
  player's own game then ends the session for them (app.md 4.1h). The root after an admit and its leave equals the root before the admit, apart from what
  the member made and changed.
- **An interim session's world** (@engine-architect's `pe_app::genesis`; @coordinator-opus) is `preset::m1_session(&Session, blobs)`: the preset's world on the session's line (`Session.preset`:
  `Preset::BallPit { balls }`, the pit of `ball_pit_on`, or `Preset::Plane`, below), at the session's rate, with its
  gravity and pe-agree's settings record (config item 4; in M1 that is pe-agree's 32-byte `NodeConfig::consensus_hash`),
  and every member admitted at frame 0 through `World::admit` in key order, each with the permission bits its role in
  the genesis record gives (opener and joiner both `ADMIN | EDIT | AGENT`, by the user's session default [U]; @coordinator-opus, built in @engine-architect's join branch; until it lands, this
  interim genesis gives the joiner `EDIT | AGENT`), standing 0.6 m apart just outside the pit's near wall. A key listed
  twice is refused (`WorldError::Duplicate`). So the root covers each member's bits, and the record and the world cannot
  disagree on anything the root covers; the rest (the cut interval, the epoch, the nonce) is bound through the line
  (2.4, @design-reviewer's nit). The second machine rebuilds the world from the record and compares roots, then the
  replica's frame-0 root, before it starts. A test pins the frame-0 root and runs on Windows and Linux [V
  engine-architect, `crates/pe-world/tests/preset.rs`].
- **The Mercaz** (`preset::mercaz`; the user, 2026-12-22: "also add the mercaz to the built in domain list"): a low-poly
  city, 212 m across, of 472 pieces and 141,596 drawn triangles, with 109 lamps. `scripts/mercaz_export.py` made its
  data (`city.bin`) from the model once; the world only copies its bytes, so every machine has the same blobs. One
  top-level object a block (30 buildings, 5 open courts, the ground), a child a piece. A piece's drawn parts, one a
  material, never collide; its `Solid` child is a fixed mesh without a look, so the drawing can change apart from the
  collision. Members arrive at its `Arrival` marker. Nothing in it is protected, and each opening starts fresh.
- **The plane** (the friend-test prototype,
  @item:primordial-engine/friend-test-flat-plane-genesis-preset-with-templ; @coordinator-opus,
  interface with @xr-eng). `preset::plane_on(line, seed, blobs,
  origin)` builds, like the pit, one genesis transaction by world logic with the M1 marker, its ids on a chain from
  `pe.m1.plane.chain` and the seed. Its roots (`preset::plane_names`):
  - `Plane`, at `origin`, holding `Floor` (a static box 64 m square and 1 m thick, its top at `origin`), `Lamp`
    (a point light 3 m up) and `Course`.
  - `Course` (`preset::course`; the user's for the 11-27 friend test,
    @item:primordial-engine/friend-test-11-27-the-plane-preset-as-a-movement): a movement and physics test course of
    static pieces, one plain frame per station: `Slopes` (10, 20, 30, 40, 45, 55 and 70° up to a 1.5 m plateau; the
    mover holds a player up to about 50°), `Stairs` (steps of 0.1, 0.2, 0.3 and 0.4 m up to a 1.2 m landing; the
    mover steps 0.3 m), `Ledges` (0.5 to 1.5 m), `Halfpipe` (radius 2.5 m), `Basin` (a round bowl 16 m across),
    `Walls` (a corner, one at 45°, a doorway, a corridor half under a 2 m ceiling), `Beams and gaps` (beams 1, 0.5 and
    0.25 m wide, gaps of 1-3 m, a winding path) and `Rough ground` (half-buried spheres and tilted slabs). Every piece
    is a static box or sphere (the course is older than the plane's meshes and hulls, config item 8), so curves are
    arcs of overlapping box segments. The layout is a constant built from `+ - * /` and `sqrt` only, never from `sin` or
    `cos`, so every machine builds the same root. It keeps clear the ground at the spawn row (x ±7 m, z -10..4 m;
    `course::SPAWN_CLEAR`) and ahead of it for the spawn grid (x -4.5..7 m, z -30..-3 m; `course::GRID_CLEAR`)
    [V `crates/pe-world/tests/plane.rs`; walked on the mover, `crates/pe-replica/tests/players.rs`].
  - `Spawned`, at `origin` and empty: spawned objects go under it, and "clear" deletes its children.
  - `Templates`, a template folder (7.1) parked 50 m below the floor, holding `Box` (a 0.2 m cube), `Sphere`
    (radius 0.1 m), `Capsule` (radius 0.07 m, segment 0.2 m) and `Box stack` (a plain parent over `Box 1` ..
    `Box 5`, 0.15 m cubes stacked bottom up with 2 mm gaps). Each is a dynamic, grabbable, sleep-capable body at
    300 kg/m³.

  A spawn is pe-api's `create` with `template`, under `/Spawned` (api.md 5.3.1), so a `Copy` (7.1). The stack comes
  over whole, and `components` apply to the copy's root. The templates take 11 of the world's shapes (7.1; the 3 heavy ones, `preset::HEAVY`), the floor 1
  and the course `course::piece_count()` (141).
  Members are admitted at the pit's spots. pe-app's genesis record names the plane `"plane"` v4 (v2 the player
  bodies, v3 the `World settings` root, v4 the course and the 64 m floor), its ball count 0,
  beside `"m1-ball-pit"` v1, and pe-app opens a session on it from the menu (the Test course), or with `--headless --preset plane`. Its root is deterministic and
  differs from the pit's [V `crates/pe-world/tests/plane.rs`].
- **No dependence on the preset's ids.** Tests, the harness and API examples find the pit's objects by name
  (`preset::names`, `preset::plane_names`, `preset::find`), never by id.
- **Determinism:** the same arguments give the same state root, and admitting the same member at the same frame
  gives the same root again [V `crates/pe-world/tests/preset.rs`].

### 2.5 Domain content and the home domain (M2, design domain-eng d1)

Players call worlds **domains** (the user's ruling); the code keeps "world".

- **Content** (`pe_world::content`; @coordinator-opus, C2 "save content"): objects outside any world,
  each with its rows (no `Node`, no `BodyState`) and the bytes of every blob they reference. No ids, row versions,
  velocities, holds, members or history. A top-level object's `Transform` is stored relative to the content's
  origin. **Inserting content into a running world** is ordinary `Create` ops in one edit, its links set after them by
  `SetLink` (7.1; `Content::links_of`, `Content::unlinked`), so the objects get ids derived on the destination's line
  (2.1, "Carrying between worlds") and every row passes the edit path's checks. Its bytes are versioned (`pe.content`, v3) and decode checked, never
  panicking. **Format 2 starts with the BLAKE3 hash of everything after it,** checked before anything else is read, so
  damage is told apart from another build's content: a home damaged anywhere opens its newest older save, and one that is
  sound and names something unknown is refused and left alone. **It names its rows' layouts** (release compatibility, A9):
  a table of exactly the components the rows use, ascending, each with its schema hash, checked against every component a
  save may hold (`pe_world::saved`; not a world's registry, which has only what that world registered). An unknown
  component or another layout is refused by name, as another build's content, not as damage: a home saved by a build
  of an unlanded branch would otherwise be misread. Format 1 had no hash and
  no table and is read for good, as v0.2.0's layouts (`saved::FORMAT_1`). In either, a row that isn't its component's size
  is refused. A domain's settings rows, which no save holds, are carried unchecked: the edit path refuses them, and the
  home's loader takes them off before it writes anything. `Pos` fields inside rows are copied unchanged, as `Copy` does.
  - **Links between objects** are stored as places in the content (the item's index plus one, 0 for none), since a saved
    object has no id. One to an object that isn't in the content is empty, with one exception: a **material** outside what
    was copied comes along, as one more object under the copied one with its `Material` and `Standard` alone, so a table
    painted with a shared material keeps its look. One that someone else protects (7.8) stays behind, what used it is
    drawn plain grey, and the copy says so (`Content::kept_back`).
  - **An older save's components are converted as it is read** (3.2b), before anything else looks at it, to the same content
    on every machine. A value that no row may hold now is put right and counted (`Content::corrected`).
  - **Sections** (format 3) follow the rest: each a name and its bytes. One this build doesn't know or can't read is passed
    over and named (`Content::unread`), and everything else still opens. Content that needs none is written as format 2,
    which the versions before sections read.
  - **A domain saved whole keeps its scripts** (`Content::whole`, `saved_scripts`; logic.md): the section `scripts`
    has each script's id, its source by hash with the bytes among the blobs, whether it is local, its components'
    layouts, the modes it declares for their fields, and when it first ran and last changed in the domain's steps; its
    rows on the items, links as places; the per-player settings on the items, of the engine's components too; and the
    order's pins that name it. Every script is saved, also one that no object holds a row of. The version saved is the
    one that ran, or an idle entry's (logic.md 6.2c), and never one that waits to replace either. A component's id
    follows from the source (3.2), so opening adds each script as an idle entry under the same ids
    (`World::add_idle_script`) and puts the rows on the new objects before the script is built, and reading refuses a
    component whose id doesn't follow. **A script that can't be built** keeps its entry and its data, and the next
    save writes them as it read them, however often. A script that comes with content appended to other content has
    never run there, and joins the script there that has its source, if one does. That a fault stopped a script isn't
    saved: it starts again when the domain opens. No built module is saved, and no player's own values. The section `steps` is the domain's step
    count (6.6, config item 10), with or without scripts.
  - **A copy of single objects** leaves scripts out so far, and counts their rows (`skipped_rows`).
  - **Out of a domain of which only a part is here** (3.5a) an object is copied once all of it is (`World::taken_with`), however much
    of the rest is missing. It is one machine's reading, not a verdict, so nobody has to agree with it. [V to run:
    `tests/keep_in_range.rs`]

    | Of the object | |
    |---|---|
    | its own parts | all of them, or there is no copy: a house of which only the shelf with a box on it is here (`World::alone`) |
    | what stands loose on it | what is here of it, each with its parts. That more may stand there is said (`Content::loose_left`) |
    | a mere group | only if nothing in it can be elsewhere (`World::children_whole`). Each thing in it is copied alone |
    | a material outside it | one that isn't here stays behind, and the copy says so (`Content::materials_away`): nobody with a part can tell whether it's far away or was deleted long ago |
    | a guess (`World::open`) in any of these | no copy: it would be the truth where it goes |

    A whole domain is saved from a part only by its own file (`savelog`), which knows what isn't here.

  One object inside another is copied on its own too, with its subtree, standing where it stood: out of content
  (`Content::subtree_of`) or a world (`Content::object_from_world`), but never a part of a member's body or hand.
- **The home domain** (`preset::home`, the genesis record's preset `home` v1; the user's rulings, 11-27): the player's
  local "My Domain", an ordinary world built at frame 0 from its scenery (a static floor 32 m square, a lamp and the
  `World settings` root with its limits: one transaction by world logic, as the plane's; when the content brings its
  own ground, a static body, the floor's top lies 0.3 m under the court floor (`home::FLOOR_UNDER` below
  `courtyard::COURT_FLOOR_Y`), below the courtyard's lowest surface, where it catches whatever a removed piece no
  longer holds up, and the lamp hangs 3 m over the court) and then its content (further transactions on the same
  chain, built from this machine's own store and never sent, so they carry no inline bytes and the courtyard's one
  subtree is not held to an entry's 16 KiB inline cap). Blob shapes are on (config item 8). The save keeps the content
  only: every root except the scenery (`home::scenery_ids`, the same in every home), members' hands and
  bodies, and the domain's settings root, one holding a `Limits` or `Access` row (`World::content_roots`; in a home it
  is scenery anyway, in the plane it isn't, and no player carries it off: @coordinator-opus's ruling 12-17). A save and reopen keeps every object with its id and
  its rows, and its placement to within rounding [V `crates/pe-world/tests/content.rs`]. An object without an id (from a
  home saved before ids were, or put into a home that isn't open) gets one as the home opens, from the session's line, and
  the first save writes it down. A copy never has its original's. What a file says is checked: an id that another object
  or the scenery has counts as none.
  **A home always opens** (`Content::place`). Loading sends nothing, so no limit on an edit's size holds for it. An object
  the world refuses is left out with what is under it, and everything else keeps the id it would have had; a link to it
  is empty. pe-app then names what was left out on My Domain's page, scripts it couldn't read included, and first keeps the
  file whole as `home.bin.whole-<unix seconds>`, since the next save won't have those and the older saves are overwritten
  after a few more. If the file can't be kept, nothing is saved in that session.
- **The courtyard** (`preset::courtyard`, v0.2.0; the user's accepted model, m8): a new home's content. One top-level
  `Courtyard` object holds 100 pieces, one object per piece named as in the model, at its place and turn, with one
  child per material (a mesh `Collider` naming a `PEM1` blob, a `Renderer` of the same mesh, and a flat-colour `Material`); a piece whose parts all
  collide carries a static `Body`. The pond's water surface is drawn and never collides; its basin's wall and floor
  (0.27 m below the court, under the mover's 0.3 m step-up) carry their own bodies. Beside it an `Arrival` marker on
  the court floor, where members arrive, and the `Dawn ambience` (`courtyard::dawn_ambience`): one object at the
  court's centre on its floor with a `Sound` row, the dawn generator at its reference mix, enabled, unpositioned,
  over a 24 m radius that covers every ring (3.2's **Sound**). It draws nothing and is found through the inspector.
  The home's origin is the outer ground's top, straight above the pond's centre (m6 rebased 2026-12-03; the user's
  rulings that the origin be "at the level of the surrounding plane rather than the pool" and that the source model
  share the basis), with three terrace rings each 1.3 m above the one inside it (m8, 2026-12-04, `RING_RISE`): the
  court floor is at y -3.9 (`COURT_FLOOR_Y`), the first terrace at -2.6, the second at -1.3, the third and the outer
  ground, a 1 km octagon, at 0. `scripts/home_glb.py` converts the model offline (copying bytes
  only, so every machine has identical blobs; `--check` confirms they reproduce) into the blobs and a generated piece
  table [V `crates/pe-world/tests/courtyard.rs`; walked on the mover from the arrival through the pond onto the three
  terraces and the platform, `crates/pe-replica/tests/courtyard.rs`]. pe-app's home appends it once to a save from
  before it, first moving that save's objects off the court's clear ground (`on_the_court`; outside it the old floor's
  level is now inside a terrace's hollow shell) onto My Domain's kept rows, which lie on it, then lowering them all by
  the court's depth onto the court floor. Where the court floor is comes from the content itself (`courtyard::court_y`:
  each object shaped as a courtyard piece of one level, matched by its mesh's bytes, says the court lies where it
  stands, through its parents, less its level in the model; the height most agree on to the centimetre counts, the
  lower on a tie, so names, the order objects are found in, a stray copy or a few moved or removed pieces don't
  decide), not from the settings file, so a save and its settings can't disagree: a courtyard with its court floor at
  the origin was placed before the origin moved (v0.2.0: two rings, the platform 2.6 m up) and is lowered once as a
  whole by those two rings' height (`courtyard::V0_2_0_TOP`, a constant: removed ring pieces don't change it, and the
  court then lies far from the origin, so the step never repeats), so its platform comes to the origin as a new
  home's is and every object keeps its place on it. It keeps its two rings:
  no third ring is added to what a player built (the coordinator's ruling A, 2026-12-08, for verisimilitude), so its
  court lies 2.6 m below the origin, not 3.9; everything that needs the court reads it from the content or world.
  The same once-only step appends the dawn ambience at its court's centre, as a new courtyard has it, so no settings
  key marks it (the coordinator, 2026-12-03).
  That holds too for an older save restored by hand or fallen back to after damage. A home without
  the courtyard keeps the plain floor at the origin and is left as it is [V pe-app `home::tests`, pe-world
  `an_older_courtyard_reads_its_two_rings_and_a_new_one_its_three`, and the lowered objects resting on the court on
  the mover, `crates/pe-replica/tests/courtyard.rs`]. The home's ground
  (`home::ground_y`, or `World::court_y` on a running world) is that court floor, else the origin: My Domain moves an
  object to 0.3 m above it, keeps one resting on it, and takes one out onto it when no head pose is known yet; the
  floor under ground lies 0.3 m under it (under the origin when the ground is the owner's own static object and no
  courtyard piece is left). An older build opening a lowered
  home finds its floor above the court (it puts the floor under the old origin); the save from before the lowering
  stays in the home's file, or in the one before it, as the way back. Taking the whole
  `Courtyard` out of My Domain as one member edit exceeds the inline caps and is refused; single pieces are not [I,
  from the caps].
- **The built-ins** (`home::starter`): the objects that ship with the game, each top-level, dynamic and grabbable
  (physics on by default). They are the content of the built-ins domain (app.md 4.1a), and a new home starts with
  none of them, in the courtyard alone.
  Each carries a `Starter { key }` row (id 15). It is only a label: a copy keeps it, and nothing follows a built-in's
  later versions through it.
- **Swappable.** The home's files (pe-app's `home`) hold encoded content; @fable-reviewer's git layout (M3+) replaces
  them, one object per file then, with the same rows.

## 3. Objects and components

### 3.1 An object

| Part | What it is | Stored in |
|---|---|---|
| Id | `ObjectId` | the object table |
| Class | `World` (shared, hashed, saved); `Local` objects live elsewhere, below | the object table |
| Hierarchy | parent, ordered children | the built-in `Node` component, as today [V `crates/pe-sim/src/hierarchy.rs`] |
| Components | typed rows, zero or more instances of each type | one sorted column per type |

- **`Local` objects** are for things like a player's own UI and drawn-only helpers [I]. They are kept apart from
  the world, so shared state cannot depend on them by construction (@chunks-reviewer's F5):
  - they live in a separate per-machine store, outside every root and every snapshot. A rollback or a restore of
    the world never touches them, and nothing replays them;
  - their ids are a distinct type, `LocalId`, from a per-machine counter. An edit names objects only by `ObjectId`,
    so it cannot name a `Local` object at all;
  - a `Local` object may refer to a `World` object (a label that follows a ball); a `World` object can hold no
    `LocalId`, since no field kind stores one.
- The plan's "persistence class" also names `Session` (shared, hashed, not saved), which I add in M3 with the world
  record.
- **Several instances of one type** (plan 2.1). A row's key is `(ObjectId, instance: u16)`; instance 0 is the
  default. Columns sort by that key. M1 builds the key; most engine components allow only instance 0 [I].

### 3.2 Components

- **Kept from pe-sim:** a component is a fixed-size row of plain data with a runtime description (name, kind,
  offset, count) that covers it exactly, with no padding [V `crates/pe-sim/src/registry.rs:1-10`]. The description
  is also the schema WorldApi publishes.
- **Field kinds added** (to the twelve of `registry.rs:36-54` [V]):

  | Kind | Bytes | Meaning |
  |---|---|---|
  | `ObjectRef` | 16 | an `ObjectId`, stored as two `u64` words (`hi`, then `lo`, each little-endian), so rows stay 8-byte aligned (`u128` is 16-byte aligned on x86-64, and columns are `u64` buffers [V `column.rs:6-13`]); replaces the 8-byte `ObjectId` kind. A link to an object: one that names an object that is gone counts as empty, and works again if the object comes back. An edit sets it with `SetLink`, and a copy points it at the copy's own objects (7.1; `pe_world::links`) |
  | `BlobRef` | 40 | a display blob (3.4): a 32-byte blob hash and a `u64` length; all-zero is "none" |
  | `SimBlobRef` | 40 | a simulation blob (3.4), the same layout |
  | `Pos` | 48 | an exact position (section 4); only `Pos` operations read it |
  | `MemberKey` | 32 | a member's public key |
  | `EntryRef` | 32 | an `EntryId` |
  | `Hash` | 32 | any other 256-bit hash |

- **Bodies, as @vdw-physics proposed** (WS-state) [I]:
  - mass comes from each shape's density (mass over volume), computed by pe-physics in one fixed order everywhere.
    The schema shows a derived, read-only `mass_kg` per body, so people and agents still see a mass; setting it is
    done through density (@chunks-reviewer's r5 Low, a note for @api-eng's schema mapping);
  - a body's shapes are its own `Collider` plus those of its descendants that have no `Body` of their own, in id order,
    up to 64 (a compound body: a table is one body with five boxes);
  - **a mesh shape may be on any body, moving ones included** (the user answer 1; [I, draft for
    @fable-reviewer, built in the bullet work's part 2 after M1, with hulls, which can't be built today either
    (replica.md 2.1)]; @coordinator-opus's decisions, after @fable-reviewer):
    - **only in a world that builds them:** meshes and hulls are built only where the world's blob-shapes setting
      (6.6, config item 8) is on. It is set when the world is founded, and is on in the home and plane presets;
      off, a mesh or hull shape is `Unbuildable::Shape`, as before blobs (@coordinator-opus, after @vdw-physics and
      @fable-reviewer);
    - **it sits at its body's origin, unturned (v1):** Box3D's mesh shape has no local transform, only a per-axis
      scale in the body's frame, and baking a child's offset or turn into the vertices would change their bits
      (and baking its scale would judge the drop after scale, against (a) below). So a mesh is built only where its
      shape's transform, **composed down the chain** from the body to the shape, is exactly the body's: the
      position as the build uses it (the `f32` that pe-replica's `part()` casts from `f64`) all ±0, and the
      rotation's x, y and z all ±0 with w ±1 (the composed rotation's sign is not canonical, so (0, 0, 0, −1)
      passes). That is the body's own `Collider`, or a child at its origin, unturned. Anywhere else the body is
      `Unbuildable::Shape`, with the reason: "a mesh child must sit at its body's origin, unturned: snap it there,
      or make the mesh the body's own shape". The limit is wide: one misplaced mesh child makes the whole body
      unbuildable, and imported models usually carry their meshes on child nodes. Today's workarounds are the
      body's own shape, or one static body per mesh node. The lasting lift is at import, which bakes a node's
      offset and turn into a new blob in the body's frame, not baking at build;
    - **it never collides with another mesh.** It collides with spheres, capsules, boxes and hulls: Box3D has no
      mesh-against-mesh contact [V `box3d-fork/src/contact/lifecycle.rs`, `can_collide`]. So two moving meshes pass
      through each other, and a moving object made only of meshes falls through mesh scenery, a mesh floor included;
      it needs a primitive or a hull among its shapes. A bullet (below) doesn't change this, since a bullet's own
      shapes are primitives. Lifting the limit would take a new narrow phase in the fork (about 2-4 engineer-weeks
      [I, @fable-reviewer]); the usual answer for a concave object that rests on meshes is splitting it into hulls
      at import;
    - **its mass** is its density times the volume it encloses, with that solid's centre of mass and inertia, found
      by the divergence theorem over the mesh **as the fork builds it**: one signed tetrahedron per built triangle, in
      the fork's triangle order (its BVH order, the same on every machine), from the centre of the built mesh's
      bounding box (of the scaled positions), summed in `f64` and rounded to `f32` once (a sum from the shape's
      origin in `f32` loses precision for a mesh far from it), with the body's world scale applied first. It is
      computed in the fork's `compute_shape_mass`, in Box3D's own composition and shape order (a FORK.md
      deviation), once per mesh, and scaled at build, never in the step; a body without a mesh keeps a bit-identical
      mass (@coordinator-opus, Q4). The built mesh is judged, not the blob, because it is the surface
      the physics simulates (@coordinator-opus, after @vdw-physics and @fable-reviewer):
      - **the drop:** Box3D's `create_mesh` leaves out every triangle with an area under 0.01·slop² (2.5×10⁻⁷ m²,
        a triangle about 0.7 mm on a side, or a sliver 1 m long and 0.5 µm high) [V `box3d-fork/src/mesh/bvh.rs`,
        `collect_primitives`]. A dropped triangle is a hole in the collision surface too, so it is out of both the
        closedness test and the sum; a triangle with two equal vertex positions is one of them. The drop is judged in
        the blob's own units, before any scale. So (a) a `Scale` edit never changes which triangles are dropped or
        whether the mesh is closed (a mirroring scale reads its winding back); only the volume floor is judged after
        scale, so shrinking a small mesh below 10⁻⁹ m³ leaves it without mass (@vdw-physics); (b) a mesh authored
        tiny and scaled up loses triangles that are large in the world, an author-facing limit that the import
        warning (below) names;
      - **the scale floor:** any axis of a mesh's or a hull's world scale (parent scales included) under 1e-6 in
        magnitude is refused and the body isn't built. Through pe-replica, a mesh's and a hull's alike are caught
        first, as `Unbuildable::Shape(ShapeReason::ScaleFloor { axis })`; pe-physics's `InvalidValue`, "mesh scale x
        is under 1e-6 in magnitude, Box3D's floor on scale: rescale the mesh at import", stays as the backstop for
        a direct caller (@vdw-physics, CCD part 2 D).
        The reason names the axis and the floor (@coordinator-opus, after @vdw-physics and
        @fable-reviewer). The fork would otherwise raise such an axis to the floor, keeping its sign
        (−0 to +1e-6) [V `box3d-fork/src/math_functions/vector.rs`, `safe_scale`], so the mesh would collide and
        weigh larger than it is drawn. It is a floor on scale, not on size. Upstream Box3D's floor is 0.01, and it
        was the engine's until E2 lowered it (@coordinator-opus, after
        @physics-2's E2 spike). Box3D applies a mesh's scale exactly: the narrow phase gets each triangle as `scale × vertex`,
        in world units, and the triangle queries and rays use `1 / scale` on world-unit bounds. So 0.01 was no
        numeric limit: on a mesh flattened on one axis, contacts stay right to 1e-38, mirrored or not, and rays hit
        to 1e-38 from 1 m away and to 1e-35 from 1 km (1000 / scale overflows below), and a uniform scale to 1e-8
        neither falls through nor gives a NaN [V, E2 spike f1, f3, f7]. A scale of 0.01 or more steps bit for bit
        as before. 1e-6 keeps a wide margin and still lets a 10 km blob reach 1 cm; a millimetre blob at 0.001 and a
        1/200 miniature build. What limits a small mesh is its size in the world, against Box3D's tolerances, which
        are fixed in metres (next);
      - **small meshes, known limits** (E2 spike, @physics-2): they hold for a mesh authored small at scale 1 as much
        as for a scaled one:
        - everything rests 4.93 mm above a mesh (Box3D's `mesh_rest_offset`, the linear slop, 5 mm), whatever the
          sizes [V, E2 spike f3, f5; pe-physics `a_mesh_scaled_under_the_old_floor_collides_where_it_is_drawn`]: a
          1 cm ball floats half its size, and objects of 3 mm and under also slide. A hull floor holds a 1 cm ball
          to within 1% of its size and a 1 cm box to within 5%. Scaling this one offset per contact pair to the
          smaller shape (the user's ruling) was measured in E2 and does not hold: bodies sliding across a mesh then
          catch on its internal triangle edges, more so the faster they go, so the 5 mm stays for now while those edge
          contacts, and a mesh inset 5 mm instead, are studied;
        - a mesh contact gathers its triangles from the other shape's box widened by 7 cm in world units, so on a
          small dense mesh it gathers many. Upstream Box3D kept at most 512 (`MAX_MESH_CONTACT_TRIANGLES`), and a
          dense mesh dropped what landed on it: on a 4,608-triangle terrain 20 cm across, 7 of 9 balls fell through
          (E2 spike f6). A fall-through at an allowed scale is a bug (@coordinator-opus), so the fork
          keeps every triangle in the bounds, sorted by index as upstream sorts them [V
          `box3d-fork/src/contact/mesh_cache.rs`, `query_mesh_triangles`; pe-physics
          `a_dense_mesh_holds_what_lands_on_it`]. A contact then costs its triangles: on a dense mesh, much more than
          on a coarse one (costs in FORK.md);
        - the drop (above) is judged in the blob's units, so a mesh shrunk by its scale keeps triangles that the same
          surface authored at its world size would lose (E2 spike f2), and pe-import bakes units into the vertices,
          so a model imported in millimetres loses its triangles under 0.7 mm, below what the tolerances resolve;
      - **a `Scale` edit rebuilds the body** (pe-replica's `Rebuilt`: the body is removed and added again), never in
        the step. The rebuild sums the mass twice, once in pe-physics's refusal check and once in Box3D's
        composition. Each sum runs the closedness test's sort again, since the fork's mass sees only the built mesh,
        so a rebuild is O(n log n) in the triangles. With the built mesh kept by blob (part D keeps it), a rebuild
        measured 0.16 ms at 1,000 triangles, 2.4 ms at 10,000 and 8.9 ms at 50,000, near the blob cap. Without it,
        each rebuild also builds the mesh from its blob again: 0.45, 5.2 and 22 ms, and about as much again for its
        back with both sides [V @vdw-physics, rough: release build, medians on a shared machine at idle priority,
        `examples/mesh_cost.rs`]. So a scale animation on a large dynamic mesh pays that once per change. Caching
        the unscaled moments and transforming them would give other bits than the scaled sum; that is a later,
        measured change;
      - **holding:** a held mesh is checked against walls by a capsule around its scaled vertices, as a hull is
        (replica.md 3.3, `static_in_way`). So a held object made only of meshes never passes through a wall, but
        the capsule is coarser than the mesh: a held hoop can't be passed over a static post;
      - **the weld:** Box3D can weld vertices that lie within a tolerance of each other before the drop
        (`MeshDef::weld_vertices`, `weld_tolerance`) [V `box3d-fork/src/mesh/create.rs`]. pe-physics builds meshes
        with welding off, the `MeshDef` default (@vdw-physics, stated at the call), so the test reads the blob's
        positions bit for bit. Were welding turned on, the test would read the welded positions, and its tolerance
        would be stated here;
      - only a **closed** mesh encloses a volume. Closed means every edge of the built mesh is in exactly two
        triangles, once each way, edges compared by their vertices' **positions**, bit for bit with −0 read as +0,
        not by index: exporters split vertices at seams and hard edges, and a closed mesh would otherwise read as
        open. Two closed solids that share an edge or a face read as open, since that edge is in four triangles
        (@fable-reviewer), and the inspector names that reason;
      - a scale with an odd number of negative axes mirrors the mesh and so reverses its winding; the sum reads it
        reversed back, so a mirrored closed mesh keeps its positive volume;
      - the volume must be at least 10⁻⁹ m³ (a 1 mm cube) [I, a floor to tune]. Below it, or negative (wound
        inward), or open, the mesh has no mass, and still collides.

      A dynamic body whose shapes together have no mass can't be built (`Unbuildable::Mass`, a fault like replica.md
      2.1's other unbuildable bodies): Box3D would give it an inverse mass of 0, so it would answer no force [V
      `box3d-fork/src/body/mass.rs`], and a refusal shows the missing mass instead. The inspector and the import path
      say why and what to do: close the mesh, or add a primitive or a hull with a density. When dropped triangles
      are what opened the mesh (the blob's triangles, less those with two equal positions, are closed and the built
      mesh is not), the refusal says so with their count, the blob's triangles less the built mesh's, whatever the
      cause: "N of the mesh's triangles are under the minimum area and were left out; without them the mesh is
      open". Otherwise it is the ordinary open-mesh refusal. At import, pe-world neither welds nor repairs a mesh:
      where a mesh blob is imported, a cheap warning runs the same test as the build (how many triangles are dropped,
      and whether the mesh is still closed without them); mesh repair belongs in the import tool, later; one lossless
      step it could take is merging exactly equal positions into one index, since Box3D marks smooth edges by shared
      vertex index and a split seam collides as a sharp edge, which can catch a body sliding across it (it changes
      neither the verdict nor the mass). A golden test pins one blob with a sliver: its mass and its open or closed
      verdict are bit-equal on every tier-2 platform (@fable-reviewer). A static or kinematic body takes no mass, so
      any mesh suits it, open or closed. The mass is computed when the body is built or rebuilt, once per mesh, in
      O(n log n) of its triangles (the closedness test's sort; costs above).
      Considered and set aside: the convex hull's mass (any mesh has one, but a concave one weighs as if filled, a
      bowl as a solid dome) and the bounding box's (cruder still). This rule can
      be loosened later without changing any built world (an open mesh would go from unbuildable to buildable), where
      starting from the hull's mass and switching later would change masses in existing worlds (@fable-reviewer);
  - a hull is a convex `SimBlobRef`, on any body, its mass Box3D's. The mesh's scale floor (above) holds for it
    too, but there it is pe-replica's: pe-replica passes a hull's points already scaled into the body's frame and
    pe-physics never scales a hull, so the refusal is `Unbuildable::Shape` at pe-replica's build, with the same
    reason (@vdw-physics). A hull needs no floor of its own: Box3D's hull builder judges flatness relative to the
    hull's size [V `box3d-fork/src/hull/builder_init.rs`, `compute_tolerance`], and a scale that flattens a hull
    past it is `ScaledHull` (replica.md's shape reasons); the shared floor keeps one rule for both. A hull has no
    placement limit: a child hull's points are scaled on the shape's own axes, then turned, then offset into the
    body's frame, as an offset box is; the scale floor is judged on those axes of the world scale.
  - **The blob formats** (@coordinator-opus, Q2, after @vdw-physics's proposal and @fable-reviewer's
    points). `Collider.mesh` names a mesh or a hull blob by `Collider.kind`; both travel inside their entry (3.4, carried
    blobs). Common to both: little-endian; coordinates are `f32` metres in the shape's local frame, before the
    body's scale; the blob is exactly as long as its counts say, with nothing after; an unknown magic or version is
    a fault, the same on every machine, never a guess. pe-physics checks every blob when it builds the body: every
    value finite, every index in range, the fork's limits, the 960 KiB cap. A blob that fails is a deterministic
    fault, `Unbuildable::Shape`, never a panic. The fork's own built forms (a mesh's BVH, its version and hash) never
    travel in entries: each machine builds them from these bytes. A joiner's physics transfer (pe-physics's
    `save_transfer`, checked against the confirmed check hash) does carry them, at about twice the blob's size per
    mesh shape and twice that again with both sides (42, 381 and 1,819 KiB for blobs of 17, 175 and 878 KiB) [V
    @vdw-physics]; part D's join limits count it.
    - **mesh v1:** the magic `PEM1` (4 bytes), a `u32` vertex count, the vertices as `f32 x3`, a `u32` triangle
      count, then the triangles as `u32 x3` vertex indices. A triangle's front is the side its vertices run
      counter-clockwise when seen from the front. The triangle order is kept as written: the mass sum and the build
      read it in that order.
    - **hull v1:** the magic `PEH1` (4 bytes), a `u32` point count of 4 to 64, then the points as `f32 x3`. Each
      machine builds the hull with the fork's hull builder. Tier 2 checks that builder's output digest across
      platforms on degenerate inputs too: coplanar points, duplicates, slivers. A hull whose triangulated surface
      is too big for Box3D is simplified to 44 vertices: Box3D keeps at most 128 edges per hull, and a hull of
      triangles with V vertices has 3V − 6 edges. pe-physics builds every hull at 64 vertices first, and again at
      44 only if that build is refused, so every hull that built before builds unchanged, and the blob's 64-point
      limit is unchanged [V @vdw-physics: round clouds of 45 to 1,024 points, all refused before, build at 44; 8 to
      32 points as before] (@coordinator-opus, CCD part 2 E).
- **The bullet flag, `Body.bullet`** (the user's rulings answers 2 and
  4; the method @fable-reviewer's with @astra-deliberator; [I, draft for
  @fable-reviewer, built after M1 as @item:primordial-engine/pe-physics-and-box3d-fork-continuous-collision-a's parts
  1-3]):
  - **What it means.** If either body of a pair is a bullet, and the pair collides at all, it is swept: within each
    solver sub-step, before the sub-step's motion is accepted, the pair's earliest time of impact along both bodies'
    paths (turns included) is found, so its contact is never skipped, however fast either moves. At that time the
    two respond as any contact does, with the pair's ordinary restitution and friction, by an impulse at the contact
    point's velocity (spin included), and the rest of the sub-step is swept again. That holds whatever the partner:
    static, kinematic or dynamic, awake or asleep, a primitive, a hull, a mesh (still or moving; a moving mesh is
    swept in its own frame) or another bullet. A pair that doesn't collide today isn't swept either: one a filter or
    a sensor excludes, two bodies whose joint disables their collision, a kinematic or static body against a static
    or kinematic one, and a mesh against a mesh. A pair with no bullet is as today: Box3D's continuous collision
    against static shapes (8.1). replica.md will hold the solver's side.
  - **Which bodies.** It takes effect on a dynamic or kinematic body whose shapes are all spheres, capsules, boxes
    and hulls (a compound of them is swept shape by shape, with the body's motion). Hulls are beyond the user's list
    of spheres, capsules and boxes: the fork sweeps a hull bullet with no extra code, so the coordinator kept it swept (Q6), to be told to the user in the CCD parts 1+2 report. On any other body (one with a mesh, or
    a static body) the flag is kept, hashed and shown, has no effect, and the inspector says why. It isn't
    refused: whether it takes effect depends on the body's shapes, other rows a later edit may change, and an edit's
    validity never depends on rows it doesn't write. Triangle bullets are out for now (answer 2).
  - **Off unless someone turns it on.** The flag is 0 on every body until an edit sets it: no shape, preset,
    template, script default, avatar format or world logic turns it on. A bullet is expected to cost
    far more than an ordinary body and to be used on a few objects at a time, or on short-lived ones such as fired
    projectiles. Every member's machine pays for each bullet, and avatar hands are player-authored, so a per-member
    or per-world limit beside `max_claims` (8.1) is an open point for avatars (refound plan, piece 10).
  - **Its cost falls on bullets' pairs only.** A body in no pair with a bullet does no extra work, and a world with
    no bullet steps bit-identically to one built without the feature. A non-bullet partner's motion can change (it
    is bounced or held), and a sleeping bullet may still cost a search each step [I]. A bullet's cost is its pairs'
    sweeps, counted per step in the physics counters. Making or removing a bullet costs what any body's does: nothing
    is prepared for it beyond its shapes, so many short-lived bullets stay cheap.
  - **The budget is a count, the same everywhere.** A sub-step's sweeps are bounded by a fixed number of
    time-of-impact iterations, a world physics setting every member has the same, never a time; its value is part
    1's to measure. When it runs out, every body that could still cross something that sub-step is held at its last
    time proven safe: bullets and their partners, kinematic ones included. A held kinematic body lags its target for
    that sub-step and catches up after, as a capped hand does (8). Each hold is counted, and a bullet is never let
    through.
  - **Deterministic.** The flag is a `Body` field, in the object's leaf; the sweeps run inside the deterministic
    step in one fixed order, so rollback and replay give the same roots on every machine.
  - **Since CCD part 1** (main b476a3d2), pe-physics maps the flag to the fork's swept flag and no longer sets Box3D's
    own `is_bullet` [V by @vdw-physics, `pe-physics/src/world.rs`]. replica.md 9.2 holds the solver's side.
- **`BodyState` is derived** (@design-reviewer's r5 Low 2). The step never reads it and no edit writes
  it; pe-replica writes it at the cut frames it roots (a session's signature frames, replica.md 5.3) and on export, so
  between them it is stale, and a keyframe with an older `BodyState` restores correctly. At every other cut frame it writes
  all but the digests (`World::write_motion`, `write_motion_of`): a script that binds the row reads a body's speeds, sleep
  timer and awake flag as of the last cut, the same on every machine. No other reader treats it as physics truth:
  WorldApi's `query` and the inspector read poses and velocities from the replica's frame view (S5), never from `BodyState`.
- **Edit versions are not a component** (@chunks-reviewer's F6). Every column keeps, beside each row, that row's
  version (7.3): the `EntryRef` of the last edit that wrote it and the op's index, 36 bytes padded to 40, in a
  parallel array of the column's blocks. An object's version (7.3) is a field of
  its `Node` row. All are in the object's leaf hash (6.3).
- **No string kind, no list kind.** Variable-length data is a blob [I, from file 04 A1]. A name is a `BlobRef` to
  UTF-8 bytes. A list of objects is children, or a blob. That keeps rows fixed-size, which is what makes them cheap
  to copy, hash and roll back.
- **Engine components for M1** [I; each is one row, the exact fields are in the code and the schema:
  `crates/pe-world/src/components.rs`, reserved ids 3 to 11 after pe-sim's `Node` (1) and `Transform` (2), and
  `Sound` at 17, `Playback` at 20, `Playlist` at 24, `Renderer` to `Standard` at 26 to 30, `File` at 32 and `Active` at 33 (ids 12 to 16 and
  18 are the per-preset components; 22, 25 and 31 are reserved for ones that haven't landed; 4, 5, 7, 19 and 21 are the
  retired ones of 3.2b)]:

  | Component | Holds | Who writes it |
  |---|---|---|
  | `Node` | the hierarchy | the hierarchy API only |
  | `Transform` | position (section 4.4), rotation, scale | edits; physics writes back the simulated pose of a body |
  | `Name` | `BlobRef` to UTF-8 | edits |
  | `Renderer`, `Material`, `Standard` | how it is drawn: 3.2b | edits |
  | `Collider` | what is solid: a primitive (box, sphere, capsule) with its sizes, or a mesh or hull `SimBlobRef` (a mesh on any body; 3.2's mass rule); a density of its own; on or off (3.2b); a plane is a large thin box | edits |
  | `Body` | static, dynamic or kinematic; friction, restitution, linear and angular damping, rolling resistance, gravity scale, density, bullet, may sleep; grabbable; on or off (3.2b) | edits |
  | `BodyState` | derived: the simulated state of a bound body (linear and angular velocity, awake flag and sleep timer) and the physics digest of section 6.3 | pe-replica, at cut frames and on export |
  | `Light` | kind, colour, intensity, range, a spot light's inner and outer cone angles (radians from the local -z axis, 0 ≤ inner ≤ outer ≤ π/2; exactly 0 for other kinds, so unused angles never hash two ways; an edit outside these is refused `Invalid` naming the angle; a `SetRow` changes the kind and the angles together, while field by field a spot becomes a point light by zeroing inner, then outer, then setting the kind) | edits |
  | `Sound` | a sound source: its kind (a built-in generator, or a clip: a sound file; a script's generator is reserved and refused until it exists), the generator (the procedural dawn ambience), flags (enabled, spatial), a seed, a gain, a radius in metres, eight generator parameters and a clip's `BlobRef` (see **Sound** below) | edits |
  | `File` | a file in the world: its content (a manifest's `BlobRef`, blobs.md 2a), length, kind, and whether its card shows (see **File** below) | edits |
  | `Playback` | where a sound or a video is in its playing: position, anchor frame, duration, period, playing (see **Playback** below) | edits; the world anchors it at each write |
  | `Playlist` | sound files played in turn: up to eight (manifests) with their lengths, the gap after each, flags (see **Playlist** below) | edits |
  | `Hand` | the owning `MemberKey`, side, grip, engaged, mode, strength (8.1) | created by world logic at admission, with its strength; then inputs of its owner only (section 8), which never write the strength |
  | `SimSize` | the simulation size of 3.5 | set at creation; edits |
  | `OneThing` | everything below it is one thing (3.5) | edits |
  | `Separate` | what hangs right below it is as many things (3.5) | edits |
  | `Active` | whether the object is on, and which of its components are off (3.2c) | edits |
  | `Protection` | the owning `MemberKey` (7.8) | edits by its owner |
  | a script's **tag** (slice D) | nothing: zero size, one per script version, its id derived like the script's other components (7.9) | edits with the object's edit right (attach = add, detach = remove); a script's create gives the new object its tag; a commit re-keys it |

  **Which engine components scripts may write** (@coordinator-opus; slice D), only on objects
  carrying the script's tag (7.9), and each written row checked as an edit's would be:

  | Component | Scripts may write | Why |
  |---|---|---|
  | `Transform` | yes, never a hand's (a hand carries no tag, 7.9) | moving things is what logic is for; a written pose of a body is a physics effect (9.2a) |
  | `Light` | yes | the demo's lamp; checked like an edit (the cone-angle rule) |
  | `Material`, `Standard` | yes | display only |
  | `Renderer` | no | its links name blobs and objects, which a script can't yet be handed |
  | `Sound` | yes | display only (heard, never read by the step); checked like an edit (its field rules) |
  | `File`, `Playback`, `Playlist` | no, and not read either, in the first version | nothing needs it yet; a script's write of `Playback` would have to settle it as an edit's does |
  | `Node` | no | the hierarchy API only; scripts create, destroy and orphan through the runner's commands |
  | `Name` | no | a `BlobRef`, and a script has no way to bring a blob into the world |
  | `Collider`, `Body` | no, but they are read | pe-replica binds bodies from edits' footprints in M1; a later slice may report them as effects |
  | `BodyState` | no | physics state, written only by the step |
  | `Hand` | no | each member's own, through inputs (8.1) |
  | `SimSize` | no | it chooses the object's region level (3.5, M4); writes come with that work |
  | `Protection` | no | rewriting `owner` would be an ownership change through logic (@iter-bench's question) |
  | another script's components | those of a script it `uses` | on the objects it runs on (logic.md 7.5); never a tag |

- **Sound** (the home ambience item; registered in every world by the engine registry, so a sounding object can be
  carried into any world): a source on an object, world state like `Light`, written by edits and scripts, hashed and
  saved, and never read by the step. Each machine renders it locally from its own copy of the row, on its own
  playback clock from a random local offset at entry, so no host and no shared now are involved; nothing about it
  is sent beyond the edits. Its fields:
  - `kind`: 0, a built-in generator. 1, a clip: the sound file in `asset`, or without one the files of the object's
    `Playlist`, at the position its `Playback` gives, silent without a playback. 2 (a script's generator, its payload
    undesigned) is reserved, and an edit naming it is refused until it exists. A clip has `generator` 0, `seed` 0 and
    every `params` slot 0.
  - `generator`: 1, the procedural dawn ambience (breeze, distant birds, faint crickets), synthesized in realtime.
    0 is "none", for a clip.
  - `flags`: bit 0 enabled (clear: muted for everyone, the world's mute; a player's own volume is a local setting,
    not in the row), bit 1 spatial. Every other bit is 0.
  - `seed`: chooses the generator's variation, never its phase; 0 is the generator's reference output.
  - `gain`: linear, 0 to 4 (+12 dB); 1 is the generator's calibrated level. Every machine plays what the row says,
    so the shared rule caps it; a player's own volume is local.
  - `radius` (m), above 0. An ambient source (spatial clear) is an unpositioned bed at full level while the
    listener is within `radius` of the object, fading smoothly to silence by 1.5 times it. A spatial source is a
    point source from the object's position, with `radius` its reference distance.
  - `params`: eight, the generator's own. The dawn ambience uses three, its breeze, bird and cricket layers' linear
    gains, each 0 to 4 (1 is the reference mix). Every unused slot is exactly 0. -0 is refused here and in `gain`,
    so two equal sounds hash equal.
  - `asset`: a clip's file, by its manifest (blobs.md 2a); `BlobRef::NONE` for a playlist and for a generator.
  An edit outside these is refused `Invalid` naming the field (0 kind, 1 generator, 2 flags, 3 seed, 4 gain, 5 radius,
  6 params, 7 asset). The source draws nothing in the world (invisible by default); it is found through the
  inspector, and it can sit on a visible object.
- **File** (@ticket:primordial-engine/in-world-file-sharing-with-files-shown-as-icons-i): an object that carries a file,
  to look at and to take a copy of. Its name is the object's `Name`. `content` is the file's manifest, which names its
  chunks, so equal files are stored once whatever they are called. `len` (bytes) and `kind` (0 other, 1 picture, 2
  sound, 3 video) are what its icon shows before the bytes are here. Both are hints an edit may set to anything: a
  reader goes by the manifest and the bytes, never by them. `card` on draws the file's icon and name on the object's face.
  Playing a file is `Sound`'s work, and showing a picture a material's (3.2b), on the same object or another.
- **Playback** (the same item): where a sound or a video is in its playing. It is agreed world state, though the world
  has no host and its players share no "now", because it needs neither: the position is a function of the row and the
  frame. For a playing row, at frame `f` in a world of `hz` frames a second, in whole microseconds, multiplied before
  dividing:

  `p(f) = position + (f - anchor) * 1,000,000 / hz`

  Paused, it is `position`. With a `period` (0, or at least `duration`) it is taken modulo `period`, and past `duration`
  it is silent: a repeat with a pause between, from the frame count alone. Without one it ends at `duration`. Each
  machine hears or shows it at its own present, as it sees everything else.
  - **Every write settles the row.** At an entry's frame `f`, the position reached becomes `position` and `anchor`
    becomes `f`; then the written field applies. So pause and resume write `playing`, a skip writes `position`, and no
    edit carries a clock value. Two players' presses of pause are one pause, since each writes a value. A press that
    arrives late re-simulates from its frame, like any entry, and gives every machine the same row.
  - **`anchor` is the world's own.** An edit that sets the field is refused; a whole row (a `Create`, a `SetRow`) is
    anchored at its entry's frame, whatever anchor it names.
  - **Undo** records the settled row, so undoing a skip returns to where it was then. An `Undelete` goes on from the
    delete, without counting the time between; out of a deleted folder, from the position stored.
  - **In a saved content** (2.5) the row is settled at the save and anchored at frame 0, since a frame of one world
    means nothing in another; an insert anchors it again. A merge of two lines whose frame counts differ does the same:
    it settles each `Playback` at its own side's frame and anchors it at the merged one.
  - **An inert object's doesn't run.** Under a template or a folder it is stored, not played, so no time passes for it:
    a copy of it, by an edit or by a script, a save and an undo all take the position stored, anchored at their own
    frame. A copy of a live one goes on in step with it.
  - **Known limits:** a song moved out of a folder without a copy or a save jumps ahead by the time since its last
    write. One moved into a folder while it plays is stored at the position of its last write, not where it had got to,
    so a copy of it starts from that older place. An edit re-sent after a split carries the row as its author last wrote
    it, so a song started and then paused comes back paused where it was started.
  - Limits: `position`, `duration` and `period` at most 30 days; `playing` 0 or 1. None of its fields may be per-player,
    since a value beside the row would escape the settling.
- **Playlist** (the same item, for the home's music): up to eight sound files played in turn, each followed by `gap`,
  for a `Sound` of kind clip, instead of the sound's own `asset`. The object's `Playback` runs over the whole cycle,
  every clip and every gap, so one position says which clip plays and how far into it. **The lengths are the list's:**
  beside a `Playlist` the playback's own `duration` and `period` don't count, so the two rows can't disagree and
  changing the gap is one edit.
  - The clips fill the slots from the first, each with a length above 0; an unused slot is `BlobRef::NONE` and its
    length 0. A cycle is at most 30 days. An edit outside these is refused (field 0 clips, 1 lengths, 2 gap, 3 flags).
  - `flags` bit 0, random start: the genesis of a saved domain starts the list at a clip chosen from its line, so each
    opening begins with another one, the same for everyone. Only genesis reads it; it writes the `Playback`'s position.
  - **Known limits:** an edit of the list while it plays can move it to another place in the cycle, the same for
    everyone. The clips are one field, so of two people's edits of different clips at one moment, the later stands.
- **The registry is world state** [I]. Today it is configuration shared by every peer [V `registry.rs:216-218`]. With
  a logic edit in M1 [U, U1], a script that declares components changes the schema at a frame. So:
  - engine components are registered by a line's first branch from the origin, under their reserved ids (2.3);
  - a script's components are registered by the edit that commits the script, at that frame;
  - the registry is a world table (section 5.4), hashed, and rolled back with everything else;
  - a component id never changes its description. A changed schema gets a new id. For a script's component, the
    migration is an edit (7.9); for an engine component, it is the conversion of a save (2.3).
  - **An engine id's description is frozen when a component that a save may hold lands on main** (A9), not first at a
    release: test kits are built from main and save the player's own home. A new layout takes a new id and a converter
    from the old one. **So does a new meaning in the same bytes,** which no schema hash sees: another unit, another sense
    of a value or a default; or else the change leaves rows already saved meaning what they did. An enumerated value (a
    shape's, a body's or a sound's kind, a generator's number) is only ever added at the end, and a check on a saved
    field's value is only ever loosened (a tighter one would refuse an old home whole). **A component stays readable when
    its feature is dropped,** and its id is never given to anything else. A component no save holds may still
    change: `BodyState`, `Hand`, `Player` and the settings rows `Limits`, `Access`, `Invited` and `ScriptsHeld` live only as long as a
    session, whose members run one build. They are frozen too once whole worlds are saved. `Node` is pe-sim's own and
    content leaves it out (2.5).
  - **A commit that lets saves hold a new numbered value, a wider range or a new encoding raises the content format
    number.** The component table (2.5) doesn't show those, so an older build knows such a save by that number alone;
    without it, it decodes the save and then refuses it with an error that doesn't say why. A new component needs no new
    number, since the table names it. The bytes before the number never change.
- **Component ids are derived too** (@chunks-reviewer's F7). `ComponentId` widens to 128 bits. Engine components keep
  small fixed values below 2^32. A script's component gets `u128::from_le_bytes(BLAKE3("pe.component" ‖ V ‖ name ‖
  schema hash)[..16])` (the schema hash is 6.6's BLAKE3 hash of the description, here always without a default row (7.9c), which has no id in it, so the
  derivation is not circular: pe-sim's own XXH64 schema hash covers the id and is not used here; @iter-bench), where **V is the content hash of one script version**, the hash of its source archive (one blob,
  logic.md 4.1a; @coordinator-opus, @iter-bench), not the stable asset
  id: this supersedes r7's asset-keyed ids. Every version has its own ids, and a commit **re-keys** the old version's
  rows to the new ones in its own transaction (7.9); a future per-copy fork is the same operation on one copy's rows.
  An id below 2^32 is engine space and is refused at `Register` (a chance of 2^-96). Two commits on two branches can
  never give one id two meanings: the same id means the same description everywhere. `Register` of an id already
  registered with the same description is a no-op; with a different one (a collision) it refuses the transaction.

### 3.2b What an object looks like and what is solid

(@ticket:primordial-engine/every-object-property-is-a-component-field-you-c; the user's ruling that every property of an object is
a field of a component.) Five components replace `Shape`, `Appearance` and `Picture`, and the first `Body`. What is drawn and
what is solid are now separate things, so a mesh can be seen without being solid, and a wall can be solid without being seen.
A field not named here is padding, which is 0. **The default** is what a row starts from when its author gives only some
of its fields; `Material`'s is all zeros. A row of zeros is switched off, and a surface of zeros is black.

`Renderer` (26, 72 bytes): one mesh drawn with one material.

| Field | Type | Default | Meaning |
|---|---|---|---|
| `mesh` | blob | none | a stored mesh, or a built-in one; none draws nothing |
| `material` | object | none | an object with a `Material`; none is this object's own |
| `size` | 3 `f32`, m | 0.5 each | a built-in mesh's dimensions; for a stored one the half extents of its bounds, which stretch nothing |
| `active` | bool | on | off, it isn't drawn |
| `shadows` | bool | on | whether it casts one |

- **The built-in meshes** are named by the blob whose bytes are `pe.mesh.box`, `pe.mesh.sphere`, `pe.mesh.capsule` or
  `pe.mesh.flat`. These bytes are frozen and in every store from the start, so an edit that names one brings none. `size`
  holds the half extents of a box; a sphere's radius; a capsule's radius and the half length of its segment along y; half
  the width and height of a flat rectangle, which lies on XY and faces +Z.
- **An empty `material`** means the `Material` on the renderer's own object. If there's none there either, or if the object
  `material` names is gone or has none, the mesh is drawn plain grey.

`Collider` (27, 64 bytes): a solid shape at the object's own transform. It is a part of the nearest `Body` at or above it,
and stops nothing without one.

| Field | Type | Default | Meaning |
|---|---|---|---|
| `mesh` | simulation blob | none | the triangle mesh or hull, for those kinds |
| `kind` | `u32` | 1 | 1 box, 2 sphere, 3 capsule, 4 mesh, 5 hull; any other is refused |
| `size` | 3 `f32`, m | 0.5 each | as the built-in mesh of that kind; of a mesh or hull the half extents of its bounding box |
| `density` | `f32`, kg/m^3 | 300 | its own, which counts only with `own_density` |
| `own_density` | bool | off | off, it weighs by its body's `density` |
| `active` | bool | on | off, it isn't solid |

`Body` (28, 36 bytes): how the object moves.

| Field | Type | Default | Meaning |
|---|---|---|---|
| `kind` | `u32` | 2 | 0 static, 1 kinematic, 2 dynamic; any other is refused |
| `friction`, `restitution` | `f32` | 0.6, 0 | |
| `linear_damping`, `angular_damping` | `f32`, 1/s | 0.1, 0.3 | |
| `rolling_resistance`, `gravity_scale` | `f32` | 0.05, 1 | |
| `density` | `f32`, kg/m^3 | 300 | of every part without its own |
| `bullet` | bool | off | |
| `may_sleep`, `grabbable` | bool | on | |
| `active` | bool | on | off, it counts as absent |

`Material` (29, 40 bytes): how a surface is drawn. Any number of renderers may name one.

| Field | Type | Meaning |
|---|---|---|
| `shader` | hash | all zeros: the engine's own, whose inputs are the `Standard` on the same object; else the asset id of a player's shader (7.9c), whose inputs are its component there |
| `blend` | `u32` | 0 solid, 1 cutout (below the shader's cutoff nothing is drawn), 2 blended; any other is refused |
| `both_sides` | bool | draws the back of each triangle too |

`Standard` (30, 312 bytes): the engine's shader's inputs. A number multiplies its map, and an empty map counts as white.

| Field | Type | Default | Meaning |
|---|---|---|---|
| `color_map`, `emissive_map` | blob | none | |
| `normal_map` | blob | none | |
| `roughness_map`, `metalness_map`, `occlusion_map` | blob | none | read from its green, blue and red |
| `color` | 4 `f32`, linear | 1 each | its alpha counts only for a cutout or blended material |
| `emissive` | 3 `f32`, linear | 0 each | |
| `roughness`, `metalness` | `f32` | 0.5, 0 | |
| `normal_strength`, `occlusion_strength` | `f32` | 1 | 1 is as the map says |
| `cutoff` | `f32` | 0.5 | for a cutout material |
| `tile`, `offset` | 2 `f32` | 1 each, 0 each | how often every map repeats, and how far it is moved, in its own widths and heights |
| `flags` | `u32` | 0 | 1 the normal map's green points down, 2 pixels stay sharp up close, 4 a map repeats its last pixel past its edges; any other bit is refused |
| `unlit` | bool | off | shows the colour whatever light falls on it |

- **Many objects can share one material:** each names the object that has it, and an edit of it shows on all of them.
- **`Material` says how, the shader's component says with what.** `shader` empty is the engine's standard one, whose inputs
  are the `Standard` row beside it. A player's (7.9c) has its own component beside it, and without that row, or while it is
  off, its defaults. A `Standard` there too is what stands for the shader wherever it can't be drawn: it isn't ready here,
  it has a mistake, its maker is hidden, or it is far away. Without one that is plain grey. An id the world has no shader for
  counts as the engine's own. A map multiplies its number, so a map given without its
  number starts from 1 (`default_row`).
- **`Collider`** is a part of the nearest `Body` at or above it, without another `Body` between (3.2's compound rule). Without
  one it stops nothing. **Its weight** follows the body's `density`, unless `own_density` is on.
- **A part that leaves its body without a body of its own weighs what it did there:** copied out, saved or taken out by
  itself, its collider gets that density as its own, and so do the parts under it. A copy under a body of the same density
  stays as it is. The API does the same as it re-parents one (api.md).
- **`active`** turns a component off without losing its values. **One that is off behaves in every way as if it weren't there**
  (user, 2026-12-22); only the inspector, the API and scripts made to manage objects still see it. A `Renderer` that is off
  isn't drawn and a `Collider` that is off isn't solid. The parts of a `Body` that is off belong to the nearest `Body` above
  that is on, as if the row were removed; with none above they stop nothing (`RigidBody::on`). 3.2c has the rule for whole
  objects and for every other component.
- **The shape a list or a map gives an object** (`outline`) is its renderer's, or else its collider's.
- **Pictures** are textures: a flat `Renderer` with a cutout `Material` whose `color_map` is the file.

**Converting older saves** (`convert`, `components::old`). Ids 4, 5, 7, 19 and 21 are the old `Shape`, `Body`, `Appearance`, `File`
and `Picture`. They are registered in no world, and stay readable for good. Content that holds them is converted when it is
read (2.5), each object on its own:

| Old | New |
|---|---|
| `Shape` with `Appearance` | `Collider`, `Renderer` with the same mesh and size, `Material` (solid, one side) and `Standard` |
| `Shape` alone | `Collider`, still invisible |
| `Appearance` alone | `Material` and `Standard` |
| `Body` | `Body`, on, with the density of its own object's shape, or of the first part under it if it has none |
| a shape whose density differs from its body's, or without a body | its `Collider` keeps its own density, `own_density` on |
| `Picture` | a child with a flat `Renderer` and its own cutout material, 0.5 mm off a box's front, casting no shadow; one with no file or no size drew nothing and is left out |
| `File` | `File`, its `card` off if the object had a `Picture` that was drawn, on otherwise |

Looks, water and weight stay: everything drew solid and one-sided before, a shape without a body stopped nothing, and
densities are compared by their bits.

### 3.2c Switched off means it isn't there

(User, 2026-12-22: "for all intents and purposes, a switched off slot or component should behave exactly as though it doesnt
exist, outside of meta-manipulative scripts or inspection tools that list slots and components". And on 2026-12-24: "when
referencing objects directly, being switched off shouldnt prevent them from being read or manipulated. when listing the
children of an object, whether or not switched off objects appear depends on an optional "include disabled" parameter thats
off by default. for most operations like this, include such a parameter"; and "reading state from a switched off object
functions as normal, but the switched off object should not influence the world around it directly".)

- **`Active` (33)** is an object's switch: `on`, and `off`, a list of up to 16 of its components that are off while it is on.
  An object without one is on. **An object is off if it or anything above it is.** The list has one form: ids in ascending
  order, each as two `u64`, the low half first, then zeros. An edit writing another is refused.
- **`Renderer`, `Collider` and `Body` have a switch of their own** (`active`), so it can be changed and linked like any
  field, and can't be listed. Every other component an edit may take off an object can be: a script's too. `Transform`,
  a `Protection`, and what only the world's logic writes can't.
- **One question answers it** (`pe_world::switch`: `there`, `get_on`): is this component on this object, and are both on? What
  acts on a component asks it: physics, grabbing, drawing, sound. It costs one lookup in a world with
  no `Active`. What lists, counts, saves or copies reads the rows themselves.
- **So, off,** an object and all under it have no body, can't be grabbed or pushed, draw nothing and sound nothing; the contents of a folder whose `Folder` is off are in play.
- **A direct link still leads to it,** and whoever names an object reads and changes it as if it were on. So a renderer draws
  with the material it names though that is off, or its object, or a group above. What is only found beside
  something and not named itself, a renderer's own `Material` or a material's `Standard`, is left out while it is off by
  itself. A script copies a template that is off; the copy is off only if the template itself was.
- **Scripts** (logic.md 3.2a): none runs on what is off, and where one runs again it starts afresh. A search leaves out what is
  off unless it asks for it; whoever names it reads and changes it as if it were on (user, 2026-12-24). Scripts can't switch
  other objects yet, only their own object's `Renderer`.
- **The list names components by id,** so a new version of a script puts its own in the place of the old ones of their names,
  and one that is gone from the script drops out, as all do when the script is removed (7.9, 7.9a).
- **It differs from being removed** in this: what is under it goes and comes back with it; it stays protected (7.8); it counts
  for the world's limits; its files stay shared; and it is saved and copied, still off.
- **What can't be removed can't be switched off** (`Invalid`): hands, player bodies and the domain's settings, nor anything a
  hand or a body is under, nor by a move below something that is off. **What someone
  else holds** refuses it `Held`, as a delete (7.5), also when it is under what would go off. What the author holds
  leaves their hand. **What others made** refuses it `NotYours` to a guest, as a delete (7.8a).
- **It comes back** at rest where it is, with its values. A song keeps the place it had when it went off and goes on from
  there: the edit that switches it, or moves it into or out of something that is off, writes its `Playback` (3.2).
- **Physics:** the edit's footprint names each switched object (`Footprint::regrouped`), so every body under it is taken out
  or built again.
- It can't be per-player: the step reads it.

### 3.3 Hierarchy and transforms

- Kept: parents, ordered children, the frame rule (an object is placed relative to its nearest ancestor with a
  `Transform`), and deterministic composition [V `crates/pe-sim/src/transform.rs:1-37`].
- Kept: plain edits store what they are given; keep-world edits are explicit [V `transform.rs:11-21`]. A reparent
  edit says which it wants.
- **A child knows its parent and its own place, and nobody else knows about the child** (@physics-2's finding,
  @engine-architect's decision, 2026-12-24; code `pe-sim/order.rs`). An object's record holds its `parent` and its `place`
  among the parent's children, and no record names a sibling or a child. So making, moving or deleting an object changes
  no other object's record, and with regions a box spawned far away leaves the hash of a cell here as it is.
  - **The order:** children go by their places, and by their ids where two are equal. The lists are kept beside the rows,
    sorted; they follow from the rows and are never hashed, saved or sent.
  - **A place is one `u128`,** from the top: 40 bits of the domain's step at which it was given (`World::steps`), 8 of its
    giver's key, 8 of the giver's entry's number, 24 that count within the entry, and 48 of room.
  - **At the end** (`index: None`): every machine works the place out of the entry itself, so nobody needs the list. Several
    children from one entry keep their order. What a script copies goes behind the last child there, inside the copy.
  - **Between two others:** the author, who sees the list, takes the middle of the two places (`SimStore::place_at`), and
    the edit carries it. After 48 at the same spot there is no room left; then the author's edit moves as few of the
    siblings behind it as make some. A place of a later step than the entry's own would stay behind everything until
    then, and is refused as `Invalid`; so is 0, the place of an object without a parent.
  - **Undo, `Undelete` and a put-back** (9.3) bring the old place back.
  - **A domain that opens** counts its steps on: every save of a home with a change in it has how many it has made. A file that lost the count goes on from
    the highest saved place and `made` at least, so whatever is made then goes to the end and is no older.
  - **Is a list whole?** One question in one place (`SimStore::children_whole`): yes for now. In a world that holds only some
    cells, a plain group's list never counts as whole (@physics-2's part).
- **An object says when it was made** (`Node.made`, `u32`; @domain-eng, 2026-12-24): the domain's step at which its entry
  applied, by 64, so about in seconds, but never by the rate, which can differ from one session to the next. 0 is also what a
  preset has and what is from an older home: old. What was added to a closed home was made at the steps it had by then. A
  move, a save, an undelete and a put-back leave it; a copy is made when it was copied. Putting a place back to an older
  version goes by it. [V `an_object_says_when_it_was_made`, `what_a_script_makes_was_made_now`,
  `what_is_added_to_a_closed_home_was_made_then`, `what_is_made_in_a_reopened_home_goes_behind_what_was_there`]
- **A cycle** (reparenting an object under its own descendant) is refused.
- **A depth limit** (@chunks-reviewer's Q2 on pe-api, via @coordinator-opus): an object may be at
  most 256 levels below its root [I; a world setting, at most 4,096]. A `Create`, `Copy`, `Reparent` or `Undelete`
  that would put any object deeper is refused with `TooDeep`. Every tree walk in pe-world, pe-sim and the API is
  iterative, never recursive, so even a corrupt state cannot overflow a stack (5.3). Lowering the setting neither
  refuses nor moves objects already deeper; later edits that do not deepen them still apply. A merge can join two
  in-limit sides into a deeper chain; its replay refuses the deepening edit deterministically, like any edit
  (@chunks-reviewer's r12 note).

### 3.4 Blobs

- **Content-addressed:** a blob's name is `BLAKE3(bytes)`; it never changes. A world refers to a blob only through a
  `BlobRef` field, so the hash tree covers each blob by its hash, and the bytes are verified on arrival.
- **Where they live:** a per-machine store keyed by hash, shared by every world on the machine. A blob is kept while
  any kept root, world record or open edit refers to it. Nothing is deleted while the world record keeps an entry
  that names it (the user, 19:09Z).
- **How they travel:** an edit that introduces a blob names its hash and length. An inline-class blob's bytes travel
  inside the edit (below), and so do a carried simulation blob's (below, up to 960 KiB). Any other a member's world
  names (a display blob over 256 B, or bytes a joiner's import left out) is fetched by hash over the Bulk lane from a
  member that holds it (W7, blobs.md). A simulation blob over 960 KiB is still refused (@coordinator-opus,
  Q1).
- **Inline blobs** (@coordinator-opus's ruling, on @fable-reviewer's advice; @engine-architect's S1/S2
  shapes). The inline class is defined by size alone: a blob of 1 to 256 bytes (`MAX_INLINE_BLOB`),
  display and simulation alike, which covers every name (pe-api caps a name below 256 bytes). "None" and the empty
  blob are not of the class; every store answers the empty blob's reference with no bytes.
  - **In the entry:** `Transaction.inline` carries the bytes of the inline-class blobs its ops introduce, inside the
    signed, hashed payload (7.1), in ascending order of hash, none twice, at most 16 KiB in all (`MAX_INLINE_BYTES`).
    An op introduces a blob when a `Create` row, a `SetRow` or a `SetField` of a blob field writes its reference; a
    `Copy` introduces none (its rows' blobs are on every machine that has the source). There is no dedup against
    the store: the bytes are always carried, and the store dedups by hash.
  - **At apply:** over 16 KiB is `TooLarge { limit: 16384 }`, and a blob no op introduces is `Invalid`, on every
    machine alike. An applied edit puts the bytes into the machine's store; a refused one stores nothing.
  - **Two limits** (@coordinator-opus, amending the ruling's point 3, after @fable-reviewer): pe-api
    refuses any edit over 8 KiB, predicting a forward edit's inverse at the dry run too ("split this change; undoing
    it would be too large"); pe-world's hard cap is twice that, so an inverse whose old values grew through a race
    still fits. An undo still over 16 KiB is refused ("undo this in parts"); there is no split undo.
    Until v0.3.0 the two were 1 KiB and 2 KiB. A file's manifest is of this class up to 7 MiB (236 bytes, blobs.md 2a),
    so a folder of six 5 MB songs was refused.
  - **Undo:** an outcome's inverse carries the bytes of the blobs it restores, from the store. A delete's inverse is
    `Undelete`, which names objects, not blobs, and carries none: the tombstone keeps the rows, the tombstones are
    imported state (6.6), and the tombstone's expiry is the undo window.
  - **Every reference with its bytes** (phase 3, after @api-eng's hand-over, main aa9cfc9c; @api-eng
    found every pe-api and pe-app write path carrying them): an inline-class reference an op introduces without its
    bytes is `Invalid`, at apply and at the dry run alike, and changes nothing. A `Copy` introduces none (above). An
    undo on a machine that lacks a restored blob's bytes (it never received them) carries the reference without
    them and is refused the same way; pe-api reports it (@design-reviewer's Low). World logic's own drafts (genesis,
    author `MemberKey::LOGIC`) are exempt: every machine builds them from its own code and store, so their encoding,
    entry ids and pinned roots stay as they were [V `a_reference_without_its_bytes_is_refused_and_the_dry_run_agrees`].
    Two guards keep the exemption from reaching a received entry (@design-reviewer): genesis is the
    only author of LOGIC drafts, and pe-agree takes entries only from session members; and genesis sets LOGIC's
    permission bits to 0 once it is built [V `preset.rs` `ball_pit_on`], so a received entry claiming the all-zero
    author is refused `NoPermission` first. The second guard matters because the all-zero key is a small-order
    point, which a non-strict signature check doesn't reject.
  - **In an import** (6.5; S2 v1.8): `CutImport.blobs` carries the bytes of the inline-class blobs the imported rows
    reference, a tombstone's kept rows included when the tombstones table is imported, since `Undelete` restores
    them (`Tree::export_blobs` gives them). Each must be one an imported row references, in ascending order of hash
    (`BadBlob(i)` otherwise). A missing inline-class blob that this machine lacks too refuses it (`MissingBlob`): a
    *simulation* blob since without it the joiner could step differently, and a *display* blob (a name) since nothing
    fetches an inline blob later, so the name would stay blank for good (phase 3b; @design-reviewer's Low).
    pe-diverge's repair carries each donor's `export_blobs` with its records, and treats `MissingBlob` as the donor's
    fault, so the ladder asks the next donor (divergence.md 4.2 step 3)
  - **Script archives in an import** (logic.md 4.1a; joiner archives, piece 1): when the modules table is imported,
    `CutImport.blobs` also carries every source archive its rows name, active versions' and pending commits', since
    the importer builds each script itself (D11) and fetches nothing later. The rules are the inline ones: each must be
    one the import needs (`BadBlob(i)`), and an archive missing on both sides refuses the import (`MissingBlob`)
    [V pe-world `tests/archives.rs`]
    [V `a_joiner_gets_the_names_of_the_state_it_imports`]. If no donor holds a display blob, the repair can't
    complete, where before it converged with a blank name. That can't happen within builds from phase 3a on, since
    every machine that applied a reference received its bytes; it can with state from an earlier build
    (@design-reviewer).
  - **Kept:** the store deletes nothing today [V, `BlobStore`]. When pruning comes, an inline-class blob is kept
    while any live or tombstoned row references it, even after its entry has left the log's retention, since a joiner's
    import is then the only way it travels.
  - **Display blobs over 256 bytes** (meshes to draw, textures) travel by reference only in the entry, and each
    machine fetches their bytes (W7, @item:primordial-engine/blob-transport-the-bytes-of-names-and-meshes-ano,
    blobs.md). A simulation blob over 960 KiB stays refused in M2 (carried blobs, below; ruling Q1).
- **Carried simulation blobs** (@coordinator-opus Q1; the CCD part 2 dependency,
  @item:primordial-engine/simulation-blobs-travel-in-their-entry-mesh-and-h). A blob a `SimBlobRef` field references,
  of 257 bytes to 960 KiB (`MAX_CARRIED_BLOB`), travels inside the entry that introduces it, like the inline class.
  So a mesh or a hull collider reaches every member and every joiner, and no machine builds a body that another
  can't. `inline::is_carried(r, sim)` is the rule: an inline-class reference from any blob field, or a carried one
  from a `SimBlobRef` field.
  - **In the entry:** in `Transaction.inline`, the same list as the inline class and in the same order (ascending
    hash, none twice). Its class is its length: over 256 bytes is carried. An entry whose blobs are all 256 bytes or
    less encodes exactly as before, so no entry id or pinned root moves. An op introduces a carried blob as it
    does an inline one (a `Create` row, a `SetRow`, or a `SetField` of a `SimBlobRef` field); a `Copy` introduces
    none.
  - **At apply:** inline-class bytes over 16 KiB, or carried bytes over 960 KiB in all (`MAX_CARRIED_BYTES`), are
    `TooLarge` with that cap as the limit. A carried blob no op introduces is `Invalid`, and so is a carried reference
    an op introduces without its bytes. A display blob over 256 bytes in the list is one no op introduces, so it is
    `Invalid` too. A simulation reference an op writes that is over 960 KiB is `TooLarge { limit: MAX_CARRIED_BLOB }`:
    its bytes can't travel in an entry, and nothing fetches them yet, so a machine without them would build a
    different body (@chunks-reviewer's M1). Each verdict is the same on every machine, and the dry run gives the same
    one. An applied edit
    puts the bytes into the machine's store; a refused one stores nothing
    [V `tests/carried.rs`].
  - **Why 960 KiB, not 1 MiB** [V]: an entry's payload is at most `MAX_PAYLOAD`, 1 MiB + 4 KiB, and an edit at most
    that, less the room for 8 re-issues (`MAX_EDIT_BYTES`). A 1 MiB blob and its `Create` don't fit. 960 KiB leaves
    64 KiB for the rest of the edit, with no change to the payload cap or the transport (option (a)). That is about
    40,000 mesh triangles [I]; a 64-point hull is 776 bytes.
  - **Two limits:** pe-api refuses a forward edit whose carried bytes, or its predicted inverse's, exceed 768 KiB
    (@api-eng), so an undo whose old meshes grew through a race still fits under pe-world's 960 KiB. An undo still
    over it is refused ("undo this in parts").
  - **Undo:** an outcome's inverse carries the carried blobs it restores, from the store, as it does inline ones.
    So each kept outcome whose inverse restores a mesh holds a copy of up to 960 KiB for as long as it is kept
    (@chunks-reviewer's L1). An inverse that names bytes already in the store, instead of copying them, is the later
    fix if editing large meshes makes that cost show.
  - **In an import:** `Tree::export_blobs` gives the carried blobs the imported rows reference too, live rows and
    tombstones alike. A joiner that lacks one refuses the import with `MissingBlob`, since without it it could step
    differently; the repair then asks the next donor. pe-diverge sends one record's blobs across as many replies as
    they need (@diverge-eng): neither an object's carried blobs nor the tombstones table is bounded by the
    per-entry cap.
  - **Head-of-line cost** (the decision of 2026-11-17 09:10Z): a carried blob makes its entry long, and the entry
    lane is ordered, so every later entry waits behind it. A 960 KiB entry on a 1 Mbit/s link holds the lane about
    8 s [I]; on a 10 Mbit/s link, under 1 s. That is the price of agreement without a fetch. pe-api's lower limit
    bounds an agent's single edit, and a larger mesh waits for the blob transport item above.
- **Blobs are of two uses, with two rules** [I, after @chunks-reviewer's F1]. A component field declares which, by
  its kind: `BlobRef` for display, `SimBlobRef` for simulation. The enforcement point is the reader: pe-physics and
  pe-sdk read bytes only through `SimBlobRef` fields, and pe-sdk gives logic no way to read a display blob's bytes
  (@chunks-reviewer's N5; a note for WS-logic).
  - **Display blobs** (a mesh to draw, textures, names, materials) may be missing. The entry applies, the `BlobRef`
    is stored as given, and the hash stays exact. Only drawing waits: a mesh is drawn as its bounding box. Shared
    simulation never reads a display blob, so no two machines can compute differently because of one.
  - **Simulation blobs** (a collision hull, a script's source archive, anything shared logic or physics reads) are
    part of the entry for agreement. Small ones (up to 960 KiB, which covers hulls and most meshes) travel *inside* the edit entry, so
    any machine that has the entry has the bytes. A script's source always does: `CommitScript` carries the archive
    itself, at most `MAX_SOURCE_BYTES` (7.9), and applying the commit puts it into the machine's blob store, on every
    machine, so each can build the version; a refused commit stores nothing, and what a rollback leaves behind is
    store garbage, pruned with the store (@coordinator-opus). Meshes and hulls up to 960 KiB travel in
    their entry as carried blobs (above); larger ones are refused until the blob transport comes. With it, larger
    ones follow the rule of a late entry: a machine that lacks the bytes at the entry's frame simulates as if that change had not arrived yet, which
    is a prediction, and rewinds and replays from that frame when the bytes arrive. It does not vote for a cut that
    includes the entry until it holds the bytes. Nobody waits; only that machine's view lags.
    - **In v1, before the blob transport** (@coordinator-opus, R1, CCD part 2 D): a machine missing a
      mesh or hull blob holds no vote for it, since nothing fetches the bytes yet, so a hold could never be released
      and at n = 2 it would stall finality. It leaves the body unbuilt and counts it as absent
      (`Unbuildable::BlobAbsent`, `ReplicaImpl::absent_blobs`), not as a fault; a repair import brings the bytes.
      The vote hold above starts with the blob transport.
  - **A compiled module is never a blob** (@iter-bench, under Q3c [U]: no machine runs another's
    build). The script's source is the simulation blob; each machine builds its own module from it, a local
    product that is never stored in the world, sent or fetched. Activation after each machine's own compile is
    WS-logic's, on the same late-entry path.
- So D17's "a missing artifact pauses that peer" narrows to: nothing pauses; a machine lacking a simulation blob
  lags as if behind on entries, and a machine lacking a display blob draws a stand-in.
- **Limits:** a blob is at most 64 MiB in M1; a transaction introduces at most 256 MiB [I, a guard against
  flooding, to tune].

### 3.5 Simulation size

The user (via @coordinator-opus; file 16, 6.4): every object has a nonzero "size" used
purely for simulation distance, with no bearing on collision, and it gets a reasonable default at creation. The user
accepted the details below (via @coordinator-opus; file 16, 6.5):

- **Every `World` object has a `SimSize` row,** in metres: positive and finite. It never affects physics, drawing or
  collision; WS-regions reads it to choose the object's level (M4). Levels are the cross-scale design's size bands;
  file 16 calls them layers, a name that now belongs to the late post-MVP feature of file 22 (refound plan 5.3).
- **The default at creation** is 1 m times the scale of the member who made it: the world scale of that member's
  avatar root, a `World` object, at the edit's frame. So the default is a function of hashed state, the same on
  every machine (@chunks-reviewer's N4). An agent's edit takes the scale of the member it acts for. Objects made by
  world logic or at genesis take 1 m times the spawner's world scale [I]. In M1, before avatars, a member's
  avatar root is its hands' parent object, created at admission with scale 1.
- **Never below its reach.** The size used is `max(SimSize, reach)`, with the reach of the next paragraph, worked out
  from the rows. So an object that grows is never smaller than it reaches, and no rule needs to rewrite the stored
  value. The ratio the user took over goes by a radius (file 16, section 1), and so does this (@engine-architect).
- **What belongs together has one level and one cell** (`pe_world::together`, `pe_world::places`; @engine-architect,
  2026-12-24). An object with anything of its own takes everything below it along, as one thing with it: whatever is drawn,
  heard, shines, can be touched, has a script or a file. Only a **mere group** doesn't: an object with nothing but its place,
  its name, its switch, its size, its protection and its maker, or the domain's settings (`together::PLAIN`, each with its
  reason; a component that isn't on that list counts). If several above each other take things along, all of it is one thing
  with the outermost. **What moves freely by itself** is a thing of its own wherever it hangs, and so is a player's body with
  its hands. A folder goes with whatever is in it. So a lone lamp or picture is a thing, not a group of which nobody knows
  what else belongs to it. The price: a town below something with a picture or a script is one thing, with one very large
  cell. A thing's level is the highest among its parts' reaches and its own `SimSize`; a part's reach
  is its origin's distance from the thing's origin plus its own radius: the larger of what is solid (`Collider`) and what
  is drawn, by the size its `Renderer` says. What belongs to a player is measured from the
  topmost object of it below the body or the hand instead, and the body and the hands have no reach, so a stretched
  hand changes nothing. All of it comes from the rows alone, never from a mesh's bytes, and a reach is measured in the
  thing's own frame, so that moving or turning it changes no level. The cell is the smallest at least 32 times as wide
  as the thing is large that holds the thing's origin, and all its parts lie in it, wherever they reach. An object
  without the row, which only tests make, counts as 1 m large.
- **Said to be one thing:** an object with a `OneThing` row (36) makes everything below it its parts, but for what moves
  freely by itself; of several above each other the outermost counts. An imported house of walls, each with a fixed body,
  would be as many things otherwise, and in a world of which only a part is loaded nobody could move it. **An import gets
  the row by itself** if it is several things and the box around it, along the world's axes as it comes in, is at most 32 m
  along its longest side (`Content::make_one`; @coordinator-opus, 2026-12-24); a larger one stays a group. An import with
  one body is one thing at any size. Taking the row off takes it apart. It changes nothing for physics. What is taken out
  of a saved domain, or read from an object file, stays as it was kept.
- **Said to be separate** (the user, 2026-12-25; engine component 52): below an object with a `Separate` row the rules start afresh for each. What
  hangs there is no part of it nor of anything above it, unless a `OneThing` in between gathers some of it: the nearest of the two above
  something decides, and on one object that has both, `Separate`. The object itself goes by what is above it, so a bowl in a house that is one thing
  stays a part of the house, and only the fruit in it is separate. It says nothing on or below what can move, by the physics or driven, nor in a
  folder: all of that comes along (3.5a). A town with a sign on it is many things with it, each there from as far as it is large itself.
  [not run yet: `what_is_said_to_be_separate_is_many_things`, `separate_goes_on_and_off_as_often_as_one_likes`]
- **What is off** (3.2c) keeps its cell: neither a switched-off object, nor a `Collider` or `Renderer` that is off, changes
  what belongs together or how far it reaches: a row counts, on or off, or nobody could delete a lamp whose light is off
  (3.5a). Only whether something moves freely goes by its `Body`'s switch, as for the physics, and a `Folder` that is off by
  itself holds nothing that does.
- **A sun is everywhere.** An object with a directional light that is a thing of its own, with no body anywhere in it, lies in the
  largest cells there are, switched off or not, so it shines wherever a player is. It takes nothing below it along, or that
  would be everywhere too. As a part of something, or with a body,
  it counts by its size as anything does: or everybody would have to load the house it is in, or simulate the tower it
  stands in.
- **What has no cell:** an object without a `Transform` at or above it, everything under the root folder
  `Templates`, and the object with the domain's settings (`Limits`, `Access`, `Invited`, `ScriptsHeld`, `SimRange`), whatever
  its place. Every player has those, whatever part of the world they simulate. What comes by itself below the settings (3.5a) has
  its own cell. So that this holds, an edit is refused, naming the component, that would hang the settings below something, or put
  a body, a folder, a hand or a player on one object with them (@physics-2 and @world-chunks, 2026-12-24).
  [V: `a_world_starts_with_what_belongs_to_no_place`, `a_domain_s_settings_have_no_body_and_hang_nowhere`]
- **Settable above the reach, up to 64 m** (`SimSize::MOST`, the same in every domain). Otherwise a small ball could be made to be
  there for everybody, and one could never get away from it (the user). An edit that sets more is refused, and so is zero, a
  negative or a non-finite value. An object that is made with more, as a copy from elsewhere may be, counts as 64 m, and one from
  an old file with zero or less as 1 m.
- **A thing may have any size** (the user, 2026-12-25), and an admin may set a limit for their domain: `SimRange.largest`, metres from a
  thing's middle; 0, the default, for none. Where there is one and everybody has a part (3.5b), an edit is refused as `TooWide` if it leaves a thing
  it touched on a higher level than before and higher than that calls for. It counts as the next power of two, since only
  levels are known of what is partly here. Everybody has all cells from 32 km up, so what reaches farther than 512 m is simulated by everybody. A new thing above the limit is refused
  too, a copy as well, but not one that comes back. What is that large already stays as it is, in its true cell, and can be moved, deleted and
  made smaller. A script's write is refused if the scale alone would make something reach that far (`crate::too_large`).
  **Known gap:** a script that moves the parts of a thing far apart.
- **A floor of 2^-50 m** (`pe_core::coords::MIN_EXTENT`, about 1e-15 m; @chunks-reviewer's C2 on world/core-v1):
  a `SimSize` below it is refused, and a reach below it counts as the floor, so every size has a cell level within
  the supported range and no input can reach a level the engine cannot represent (5.3).
- **Saved objects keep their relative size**. A saved object (an inventory item, M5) records its
  `SimSize` divided by the saving player's scale; spawning it sets `SimSize` to that ratio times the spawning
  player's scale. So an object saved by a giant and spawned by a mouse is, for simulation distance, the same size
  relative to each.
- It is an ordinary component: hashed, versioned (7.3), and written by plain edits.

### 3.5a A part of a world

With regions a machine has only a part of the world (`docs/spec/replica.md` 4.5). It is a world as any other, `World` with
fewer objects, and three things beside its rows tell it apart. None of them is state: none is hashed, saved or sent, and a
world that is here whole has none and gives the same bits as before.

- **What is here** (`World::here`, `crate::here`): the cells this machine has, each with everything on its own level; whether
  one is on its way, or was started without its real state. A cube can stand for all in it. What isn't in it is *missing*,
  never empty. Each kept state has the map of its own time.
- **What is a guess** (`World::open`, `crate::open`): objects and cells, each with the frame it began at. The state at that
  frame's start is right. A guess is never signed, settled or taken for the truth: `World::cell_hash` answers `Open` and
  gives no hash. A mark ends only when the state it belongs to is replaced: by a roll-back to before it, or by the real one.
  But a cell that isn't here has one only while something open lies in it, or a tombstone that is here: there is nothing else of it that
  could be a guess.
  Whatever is here and differs from the truth is a guess by its own mark, and so is the cell it lies in. That something is
  *gone* can be a guess too: where it is marked open itself, or its tombstone lies in an open cell.
- **What comes and goes together** (`World::units`, `crate::part`): a thing, and with it what moves freely below something in
  it that can move, whose place is kept relative to that: a trailer below a car. And the objects above it, each alone. What
  moves freely below something fixed or below a mere group comes by itself, or one box on a floor would bring all the others.
  `World::part`, `put_in` and `unload` move units with every table row that names them, and cost what they move. The
  tombstones of what went in a cell come and go with it.
- **What goes in follows the scripts' versions.** What somebody gives may be from before a new version of a script started here, and no step makes that start again for it. So `put_in`
  moves its data to the version that runs, as the start did (7.9). Data of a version that still waits for its votes stays for its start. What somebody else than the script's author protects and would
  lose data stays under the old version, and its script rests. After two starts while an answer is on its way, a field that only the version in between lacked keeps its value here and is reset at the giver's.
- **A thing that is here alone** (`World::alone`; @physics-2, 2026-12-24): of a house whose shelf has a box on it, whoever has
  just the box has the house's topmost object and the shelf, and not the walls. How large it is can't be told from that, so the
  level of its real cell comes along from whoever had all of it, and `World::places` works out the cell from that and from
  where the house is now. It is no state: neither hashed nor saved, but given on with every part, or the house would count in a
  smaller cell than everybody else has it in. It ends when the rest comes, and begins when the rest is taken out and something on
  it stays. What an edit makes larger than all of it was is as large as all of it
  now, so its cell is known here too. If what was the largest here gets smaller or goes, only others can tell which level the rest
  calls for, and there is no verdict here. In a domain with a range there is one, since whoever has just the box may never meet
  somebody with the rest: every cell in which the house may lie now is a guess then, and neither the house's rows nor the box
  are. If a cell comes in whole and a thing should lie in it that is here alone and isn't in it, others made it another size
  meanwhile: it counts in a cell that isn't here from then on (`World::sizes_were_wrong`, @chunks-reviewer).
  That the size is a guess is kept with the marks (`Open::sizes`) and goes along with the part: where the house is moved to, the cells it
  may lie in are a guess, too. It ends when the rest comes, or when a part here becomes larger than all of it was.
  [I: `how_large_a_house_is_stays_a_guess`]
  [I: `a_house_that_isn_t_in_its_cell_has_another_size`]
  [V: `a_house_without_its_walls_lies_where_it_really_does`]
  [I: `a_house_that_lost_its_largest_part_is_a_guess_to_whoever_lacks_the_rest`]

**In every part** is what lies in no cell (3.5), the members, the scripts, and the object that marks where members arrive
(2.4), or nobody without that place could say that there is none.

**A place that wakes says only what is its own:** what lay there, what a script made in its minute, and what went. Whatever else was in the part in
which that minute was stepped is there as it was when the place woke, and an edit from before that may come only later: the object that marks where
members arrive, and what the fixed things around the place hang below. None of that goes in with the place, but for what its things stand on, and
what that hangs below. Else whoever joined just then had the arrival object where it had been, for good, and came in where nobody else saw them
(case 4, `l4-777b`). [V for the fault, read in the logs of six visits;
I: `a_place_that_wakes_leaves_the_arrival_spot_where_it_is`, `a_place_that_wakes_leaves_what_is_around_it_hanging_where_it_is`,
`a_place_says_what_was_its_own_or_made_there_and_nothing_else`, not run yet]

**The mark `apart`** on an object says that something below it comes by itself, or once did (@engine-architect and
@world-chunks, 2026-12-24). Without it, all there is below an object is here on any machine that has the object, so whoever is
near it may delete it. With it that holds all the same if the object or something above it can move, or is a folder: then all of
it comes along, and the mark is from before (`World::children_whole`). [V: `what_can_move_comes_whole_whatever_its_mark`]
It is on everything above whatever comes by itself, and it stays. It is state, in the `Node` record
(6.6), and is set at the end of whatever change calls for it (`World::settle_apart`): something is hung there, a part of a fixed
thing gets a body that moves, a car with a trailer loses its own, the last thing of its own is taken from an object. Only what
was one thing with it can lack the mark above it, so whoever has any of it has all that gets one, and learns of it by its cell.
A mere group without it has nothing below it, so it can be made something and deleted. What has it can't be, in a part. Like
the kinds of thing (3.5) it only counts in a world that goes by cell.
The home's file keeps it with each object (`savelog::Entry::apart`), since a home that opens in part can't find it out: opening puts it
back, also where nothing hangs any more. An opening sets marks only once all rows are there, the scripts' too.
[V: `a_group_that_may_have_more_is_saved_as_one`, `opening_a_home_marks_nothing_that_had_no_mark`]

**Three answers, not two** (`World::find`): an object is here; it's gone, and its tombstone is here; or it's neither, and then
only a machine with the whole world may say that it never was. In a part it is *not here*. The same for the children of an
object with the mark: nobody knows what else hangs there (`World::children_whole`). So such a one is switched off, made
something of, moved, turned, scaled, deleted or copied only where all of it is here, and an admin's `Clear` (7.8b) leaves it as a
guess. If a move of it counted, what hangs below it in a place nobody has loaded would belong elsewhere, and the file and every
state that has it would still have it in the old place (@engine-architect, 2026-12-24).

**Scripts write without a verdict,** so after their step whatever they did of this kind is a guess: a group with the mark that got
its first own row, a part moved within something that isn't all here, one that was scaled or grew by a level of cells, each with
all below it, the cell it lay in and every one it may lie in now (`World::guess_what_scripts_did`). A house that a
script only moves is none: the level of its cell came along. [V: `what_scripts_make_of_half_a_thing_is_a_guess`]

**In a domain with a range everybody refuses it** (`Reason::MoreBelow`; @engine-architect, 2026-12-24), whoever has all of it
too. There, nobody may have everything that hangs below a house, and nobody can prove that a list is whole, so an answer that
waits for one would leave the place open for good. The refusal goes only by what everybody has who has the object: its mark, and
whether it or something above it can move or is a folder. It holds for any edit that asks for the list of such an object,
whatever kind it is but a delete (7.5a), and for one that changes how large such an object is by a level of cells, since whoever has it alone
couldn't tell which cell its thing lies in then. Which lists an edit asks for is settled before anything else can refuse it, so
everybody gives the same reason. So it covers the first light or script on a plain group and a floor's body that
is made to move. Painting it, protecting it, or hanging something on it, goes through. In a domain that is there whole for everybody nothing is refused for this.
[V: `everybody_refuses_alike_what_may_have_more_below`, `where_everybody_has_a_part_no_edit_waits_for_a_whole_list`]

**An entry that asks for something missing has no verdict here** (`Outcome::NotHere`, with what it needs). It changes nothing,
and all that it may have changed is open: what it names, with everything below, and what is above that has no mark, since
something may have been hung there that comes by itself [V: `what_may_have_got_a_mark_is_a_guess`]. Every read by id goes through the store, which
notes the ones that found nothing, so no rule can forget to ask. It is judged for good once what it needs is here, when its
frame is stepped again. A read by going over all rows of a kind isn't noted: whoever writes one says why a part may use it, or
doesn't.

**An entry that rests on something open counts,** and what it changed is open too, with what it made or brought back. Its outcome
looks like any other, `Applied` or `Refused`, and may still turn into the opposite. So nobody tells a player that it is final
while what it names is open. Something open that somebody holds makes a guess only of what may take it out of their hand: an edit
that moves, switches or regroups something it hangs below, or a grab of that.
Where all of it is about one thing that is a guess only for a place that isn't here (`Open::away`), a push or a change of its rows gives it no
other reason: it's as right as the thing, and certain once the place is here. The same holds for scripts (logic.md 3.6a), and for letting go of it
without a throw, which only ends its author's own hold, and for what a player signs to move their own body and hands: they do so in every step, and else a body
that once looked into a missing place would be a guess for good, though the place came long ago. Making, deleting, hanging elsewhere, taking hold and throwing do give one, and so does an
edit of which it's a guess whether its author is near enough.
[not run yet: `what_is_done_to_a_thing_that_flew_off_is_no_other_reason`, `a_player_who_moves_stays_a_guess_for_the_missing_place_alone`; pe-diverge `what_both_threw_into_a_place_that_neither_has_waits_there`]

**Where nobody is, time stands still,** and a place goes on from the frame somebody comes (`World::woken`). Whatever its rows say
of a frame then means the one that much later: how long a tombstone, a hold or a cooldown lasts, where a song has got to, when a
value was published.
The state says since when: a mark in each cell that the last player left with something in it, and a row for each group that stopped
later, which it has from the end of the last frame that was made for it. Scripts stand still with it (logic.md 3.6a). A group that stops in a cell without a mark leaves one, else
nothing would wake the cell (`World::stops`).

**What belongs to no object** has to follow from the entries alone, or two parts would judge differently without noticing. That
decides two rules elsewhere: a push is spent whatever comes of it (8.1), and a member arrives only where the place is here
(`World::arrive`, 2.4). Without it they are recorded, and their body comes with its cell; one who falls into the void (8.2)
leaves the world of a machine that hasn't got that place.

**Known limits:**
- **What comes in from a place that is missing** has no mark here, nor has the place where an open thing lies in truth. Whoever
  computed it tells this machine (`docs/spec/divergence.md`). Until then such a cell has a hash that isn't everybody's.
- **The world's shape limit** (7.1) counts what is here, for edits and for a script's `copy`. A part would let something pass that
  the whole world refuses. It has to go by the cell before anybody has less than all of a world.
- **Scripts** still go by everything there is: what one holds when it is changed or removed, and what it finds. The same condition. And one on
  a floor that reaches in from a larger cell, or on what that hangs in, runs along in the minute of each place there: up to 60 s too often.

[V `crates/pe-world/tests/parts.rs`, `crate::here`'s tests against a list of every cell, `crates/pe-replica/tests/cells.rs`]

### 3.5b Presence: who is in range of what

**Every domain goes by ranges, and says how small something may look before it is gone** (`SimRange`, engine component 37, on the object with
`Access`): an angle across a thing's whole width, in thousandths of a degree, up to 15,000, and 0 for no limit. Only an admin changes it. It moves no thing to another cell. `finest` is the
smallest angle that a player who isn't an admin may choose for themselves, 0 for any; `largest`, how large a thing may be made there (3.5). Every machine has the whole domain whatever it says.

- **The one rule from angles to cells** (`Reach::of_angle`; part of the format, since all machines go by it, in whole numbers): a player's range is `ceil((114,591,559 / angle + 5,750) / 32,000)`
  cells on every side of the one they are in, on each level: 4 for 1°, 8 for 0.5°. The first number is what a thing 2 m across, the least that has cells of 32 m, has as its width, by a
  thousandth of a degree, in millimetres. The 5.75 m are how far they may be past a border before they sign that, and what they go until it counts. It is the same for every size, since
  the cells grow with the things in them. **For more than 8 cells, below about 0.46°, it is `Reach::All`: everybody is present everywhere.** What is looked at for a range is a block of
  cells, so it grows with the third power of the number. The angle is what is stored, so another rule needs no other file.
- **How wide something is** says `Places::width` alone: twice as far as any of its parts reaches from its middle, at least what it counts as (`SimSize`, 1 m by itself), and a player at least 1.8 m by
  their scale. So a box counts by its diagonal. Its cell goes by how far it reaches, as ever, which is at least as far.
- **What is drawn** (`pe_replica`'s `by_place`) looks at least as wide as the angle, AND lies in a cell that this machine works out for its player. So whatever is drawn moves. It comes in at 105 % of the
  angle and goes at the angle itself.
- **No limit** is the same `Reach::All`: each member's range is one entry, "everywhere since frame n" (`Range::everywhere`), never a list of places. Whoever comes in signs once that
  they are there. Nothing is to be exchanged, since nobody is elsewhere, but for what was done before somebody came.
- **A domain without the row** is one from before there was an angle. It is opened with 0, and no edit takes the row away. A world without
  ranges is there for tests only: nobody signs where they are, and the root is the one it always was.
- **A player may choose an angle for themselves,** and signs it with where they are; nothing chosen is a value by itself, and goes by the domain's, whatever that is by then. The table keeps the
  choice. By now nobody can choose any, and everybody's range is the domain's.
- **The row brings with it** what is registered elsewhere only once it is needed (`Made`, `PlayerName`, `Invited`): two parts of a domain
  can only be put together with the same registry (3.2), and the first thing a guest makes may be made on one side of a parting.
- **A new domain starts with 1°,** also a small one (the user's default): a home that is made now, and every other world a machine opens.
- **It can be changed while the domain runs,** to anything, by an edit that every member takes at its frame. A larger angle counts at once. **With a smaller one the range grows by one cell with each
  full second,** up to 8 and from there to all (`Reach::towards`): each place that somebody comes to is woken by itself, and a whole domain at once would be a stall. It follows from the
  frame and from the table, so whoever joins or comes back in between has the same. For each place it is as if they had walked there: nothing old counts as right.
- **A machine notes that all space around the domain is empty,** in one piece (`Here::of_whole`, `Here::with_beyond`): whoever has the whole domain knows it.
  Something can lie in one of those cubes later, where a player went and built: whoever goes through all that is here finds them by the tree (`World::known_cells`).
- **What two state who are both everywhere** (`Parts::cells`) is the tree of places in as few pieces as can be: one, if neither lacks or guesses anything, and else the largest cubes
  that hold nothing of what is left out (`Cubes::outside_of`). It costs what is left out, not what there is. Where the two differ they go down the tree from the cubes that hold anything.
- **What somebody who was everywhere notes of a time apart** (`Noted::everywhere`) is when that was, and by name only the places in which something went on for them, those that aren't certainly empty, and
  those beside what they changed. Any other place says: they were there, and nothing went on. Before the two sides are sorted each of them gets the places that either names (pe-diverge's `returned`).

- **A player signs where they are** (`Input::Present { centres, jumps }`, tag 15; phase 0, so before anything done in that frame):
  the cell they are in, for every level from the smallest they take part in. An entry names all of them, so the newest one is
  enough. Their range is those cells and as many on every side as the domain says.
- **It counts as signed,** whatever a late action shows about where their body was: not everybody has the body. It is stamped when
  a cell comes into range, whether the cell is here yet or not.
- **Refused** (`Invalid`): a place nobody gets to in the time since the last one at 10,000 m/s, unless it says that they jumped;
  a jump within a second of another; any of it in a domain that is all there. Nothing else may rest on that check: a jump goes
  anywhere.
- **The table** `PRESENCE` (15) has the cells on every side under the empty key, a varint, 0 for all there are; under a member's key what they signed, when, and
  since when they have had each cell without a break. A cell is in range as long as each of its three coordinates is, so each axis of a level has the coordinates in runs that came
  at the same frame, and a level where they are all alike has one frame. Whoever is everywhere has since when, and with it the range they had before, if they had one.
  After that the same for the cells they have had in range or in the *ring*, one cell further on every side
  (`Range::ring_since`): in a cell nobody is present in, whoever has it in their ring is told what comes into it, and that counts from there on.
- **All cells an entry names are about one place:** each is the one around every smaller one of them, or beside it. Any other list isn't
  an entry.
- **When the setting goes from no limit to less,** every member stays everywhere from that frame on, until they sign where they are. So
  nobody is missing anywhere in between. Within a frame it comes after all that is signed in it.
- **Somebody new** is nowhere until their first entry.

**When a player signs** (`pe_seams::presence::Going`, asked once a frame by pe-app's `own_presence`) is their own machine's to decide: when they are an eighth of a cell past its
border, at most four times a second, but at once when they are more than a cell from where they said. Cells they pass in less
than a second are left out, but never those of ordinary things, and come back below two thirds of that speed. So a thing of 1 m
is there to 60 m at least and 100 m at most, at two cells.
- **What is small stays with what is around it** [@engine-architect]: a cell below 8 m isn't let go of because a player got faster or stands a few metres off. It stays as
  long as the one of 8 m around it does (or of the player's own smallest level, if that is larger), and nobody else has the cell of 32 m around
  it in range or in their ring (`Loading::keeps`). That goes for the row beside the ring too, and none is loaded ahead. Then it goes: nobody signs it, so the others would never hear of it, and a crate that runs into something
  in it would lie elsewhere for them [@chunks-reviewer]. A walker is in the ring before anything of theirs can reach it; after a jump or a join there
  is a moment, up to the next look (0.25 s), in which the two can differ, and that is put right as any difference (divergence.md 4.5h). [I: not run. What is
  larger than 1 m lies in larger cells, which others further off have too: nothing small is let go of for those.]

**An end has two frames.** Whoever is gone was alone in some cells, and from some frame on nobody can tell what happened there.

- **Time** ran because of them only up to that frame. Each of the others says what they know (`Input::Gone`, tag 16): which end is
  meant, by the frame at which it began; the last frame at which their statements fit, the number of their last statement, up to
  where everything is settled, their last entry; whose time had ended in the world this is said of, each with the frame at which
  their newest end began; and of whom the author hears nothing. If the author's world was put together with others' after a time apart
  (agreement.md 3c) and whoever is gone had part in it, that counts as fitting at least up to the first stated frame after it, also if they
  stated nothing since: whoever put it together has no state from before, and an end that lies there would be one that nobody can step again. [I] The frame (`World::ends`) follows from these alone
  (agreement.md): the lowest that fits, never below what anybody has settled, and never later than another's end that not all
  who said it reckoned with. The state at that frame is the last
  that they have part in; no step from it on runs because of them, whatever the entries' stamps.
- **Who has to say it** is written down when an end begins: all who were members then and have been ever since. Whoever joins later
  never had anything of theirs, and nobody waits for one who goes as well. What is said counts if it names the newest last
  statement, and the newest last entry, that any of those has from before the end began (whoever is back acts and states in a new game already, and nothing of
  that is meant; also not if they had fallen silent before, or came back by a `Return` without anybody seeing them go): what only some have is still on its way to the others, who then
  say it anew. An entry of anybody else, or of another end than somebody's newest, is refused, and so is one that names a frame that
  isn't before its own stamp: nobody has a statement from there. The statements of somebody are passed on as soon as they are gone, count as silent, or are back
  by a `Return`: later, whoever has the last one may have settled beyond it and have it no more.
- **Nobody waits for what no longer comes:** 15 seconds after it began, the end is known as soon as everybody who has to has said something of it (but for those who are silent, below),
  also if they name different last ones. What each of them said counts then, but not what somebody said who is gone since: it is where the lowest of them fits, never below what anybody has settled.
- **Nor for somebody without a world of their own** (case 45): whoever has let go of their own part and hasn't gone on yet is waited for these 15 seconds, and no longer. They may have nothing left to
  compare with, so they'd say nothing, and as long as an end isn't known nobody gives them another world to start from: neither would ever come. That they have let go is signed and in this state, so all leave
  out the same ones. If everybody who is left has let go of theirs, one of them still has to say it. What only they have of the last statements doesn't count for the end then. The world loses nothing by it,
  since they take over the others' in any case, and what they have of that one's places they can still say afterwards.
- **No end lies below a frame that anybody who counts has settled:** nobody can step that again, and whoever has to loses their world (case 45). An end is never put below what is named as settled with a word on
  it, so two things keep that true. As long as an end isn't known on which a member has a say, it settles nothing more; nor does whoever came after somebody was taken out until that end is known. And whoever says something names not only what they have settled themselves, but also
  what the others have by their own newest statements (never a frame that is still to come), since one of them may never say anything; but for those who have let go of their own part, who take over another world in any case. If they have settled
  more since, it is said anew. If it ever happens all the same, the log says so ("that can't be"). For the same reason whoever's world was put together with others' names the frame at which it begins, if that is later than
  what has settled (`Node::gone_to_say`; case 45, 892): of these the highest counts, so nobody's end lies before anybody's world.
- **An end that only a wrong world named goes with that world.** Somebody's leaving may come late to a machine that has them there until their next one. Stepped again with it, they may have been nowhere by then, and
  the second leaving ended nothing. The machine keeps the ends that its world named, since the world forgets them after ten minutes; when a world that was stepped again beside it takes its place, those that it
  doesn't name go (`look_for_ends` in pe-replica's `cells.rs`), but for those that are over for longer than it remembers any: of these it says nothing either way. Else what that player tells is passed over for good there (case 45, `l45-1116b`) [V, read in the console]. [V, run:
  `an_end_that_only_the_world_before_a_late_leaving_had_is_gone_with_it`, `an_end_that_was_there_stays_when_something_before_it_is_stepped_again`]
- **A minute after it began the end is known by the word of whoever has spoken,** whoever else hasn't: somebody who has only just come and begins anew has no world to compare with for as long as they are
  there, and gets none before the end is known. Without anybody's word it still waits.
- **Nobody waits for a silent one:** of whom everybody else who has spoken hears nothing, whichever statement they name. The end is
  known once everybody who has to has said that, but for those. One who still hears them is enough to wait. If the silent one named something
  newer, that doesn't count as the newest while all others who spoke hear nothing of them: only they have it. Without the word of
  everybody who has to speak it is known five seconds after it began at the earliest, at the end of a frame: since a known end
  stays, whoever speaks first could else decide it alone.
- **Once an end is known, that is written down,** at the word, the leave or the frame that makes it so, and only the words that count stay.
  The highest frame that anybody who spoke had settled stays with it, also of those whose word goes: the end is never below that. From then on nothing said of it is taken, and nobody's going changes it, since others may have settled with it. What a silent one
  has beyond it goes the way of everything else they did apart. Another's end can still make it lower (below).
- **No part ends before it began:** nor is the end below the last frame before they became a member. The world notes that frame when they go. If nothing has settled since long before,
  what was stepped until they came would else be stepped again without them, though they had no part in it, and whoever joined after that couldn't do it and would have to begin anew.
- **What they did** counts until the entry that takes them out. So there are two questions: `present`, by which time runs, and
  `may_act`.

**A slow one goes on with the others' part.** Whoever's machine is too slow lets go of what it worked out by itself, and nobody is taken
out. It stays a member and acts on; only its time has a gap.

1. It signs `Input::Parts { until }` (tag 22): its part ends with its statement of that number. That begins an end like that of
   somebody who is gone, which the others say what they know of. It takes only what names that statement or an older one, and all have to name the same: if
   the one it named doesn't come within 3 s, the newest before it that any of them has. Whoever named an older one than another has is sent
   those they lack (`Stating::send_what_lacks`). So nobody can hold an end up with a number
   that never was. Their last entry isn't compared, since they act on.
   Somebody who gives up, as the others wait for them alone, signs the same with a mark (tag 28). Of them it is asked whether everybody has all
   that they did up to this very word: then their part goes as far as it, and nobody steps back to before they came (agreement.md).
2. Once that end is known, it signs `Input::GoesOn` (tag 23). From that entry's frame on time runs because of it again: it is
   present in all it has in range since then, and not in between. Before the end is known it is refused.

- **It may say the first again** with another statement as long as the end isn't known; what was said of the same statement stays.
  It is refused for somebody alone, who has nowhere to go on from, and within ten seconds after going on. If all others
  leave before one of them has said how far that part fits, it counts as never said.
- **Within a frame** both come before anything that is done there, as `Present` does.
- **An end that is known can still become lower,** by another's that not all reckoned with. So the entry writes down only from where
  on it goes on. How the end came out is always asked of `World::ends`.
- **Taken out before it went on:** an end that is known stays the end. Else that one is dropped, and the leave begins one.
- **Whoever is taken out before they were anywhere,** as somebody who quits while the world still loads for them, has an end at once,
  at the frame at which they were taken out: no time ran because of them, so nobody has to speak of it, nothing is stepped again, and
  no place was theirs last. If an earlier end of theirs isn't over yet, that one stays and there is no second one. Without it the
  others would wait for a statement of theirs.
- **Whoever comes back** after they were taken out goes on in the same way, with the frame of their first `Present`. That is refused until
  their end is known, or what they did last would settle with nobody having compared it; their machine signs it again four times a
  second. Where nobody is left who has anything to say of it, nobody waits, and the end is forgotten.
- **Whoever let go and is left alone** before anybody said how far it fits has their part still: the end goes.

**The table** has under whose end it is and the frame at which it began who has to speak, the last statement if they named it, and
from where on they go on, once it is known what was settled, and since when they were a member; and under the same and who speaks, what they say. An end is let go of 600 s after it began or they went
on, whichever is later, once it is known and no other's rests on it, at the next time one begins. But not that of a member who
never went on: they would count again.

**Linked to a place elsewhere** (`Input::Linked { cells }`, tag 19; phase 0). A script where a player is may ask something far away and
need the answer at once. Then they have that place too: they load it, are told what happens there, and it is compared with the
others' as what they are present in is. But they aren't there: no time runs because of them, and they may not act there.

- An entry names all the cells, at most 32, in order; the newest one counts. A cell that stays in the list has been linked without a
  break. Refused before their first `Present`, within a quarter of a second after the last one, and in a domain that is all there.
- They stand in the player's row, and go when the player does. While time doesn't run because of the player they don't count, and
  whoever goes on is linked anew.
- `Presences::holding` says who has a cell, and of each whether it is only by a link. Everything about time (`runs`, `present`,
  `in_cell`) and about acting (`may_act`) knows of no links.
- Whoever is linked to a place that nobody else has begins it (`Input::Started`), and it stands still until somebody is present.

**A place wakes at a multiple of four frames:** the first from its first presence on. It is a rule of the world, since all have to go
on there from the same frame. `World::began` gives that frame, and what is done there before counts at it. Its minute is worked out from the state in
which time stood, and takes no player along: all players' bodies, hands and what they hold stay as they are here, wherever they are by then [not run yet:
`everybody_s_body_stays_where_a_place_wakes`].

**Cells that began without their real state** (`Input::Started`, tag 17). Whoever comes into a cell that nobody in the session has
begins it from the newest copy anybody has, else empty, and signs that for everybody: boxes of empty cells, and single ones with
the hash and the frame of the copy. Of several, the first says since when and the newest copy what from. Whoever has the
real state after all, or a newer copy, says so with its hash and frame. The cell is taken out, and a row says which copy counts, whose it is,
since when the cell was used without it and when that was said (`World::real_states`): the newest copy, and of two from the same frame the
one with the lower hash. A better one takes the row's place and the time goes on counting from the first use; the very copy it began from
leaves no row. A copy older than the one the cell rests on counts for nobody, an admin included: what was done between the two would be
lost. That is the one it began from, which the row keeps (`Real::began`), or one that has gone in since, by itself or with a yes.
 The entry and the row also say up to which frame of the session the copy has what was done in the cell (`Real::shared`, 0 for
nothing): somebody who had put the real state in and left has that in their file. What is worked out begins at the later of the two frames
(`Real::since`), or it would be done twice; whether a yes is needed goes by the first use alone. They name the hash of the copy's bytes as well
(`Real::bytes`), which everybody hands on unchanged: its own hash doesn't cover what the physics remembers of contacts, nor what comes along
from other cells. Of two with the same state the first entry's bytes count, and an admin who says the same state after a guest only makes it
one that needs no yes. A copy's step doesn't say up to where it is shared, since its
owner may have played on in it by themselves. An entry is refused that claims more of the session than its copy is old. So no copy may be from a frame that isn't before the entry's own. After up to a minute of use the two become one history by themselves, beyond that an admin has to agree (3.5d). Somebody who is no admin always needs one's yes; but the newest copy goes first, whoever has it. One that is older than another which waits for a yes is refused, and
the game that has it keeps it: once that other one was declined, it stands in nobody's way, and the next best is offered (`World::counts_as_real`). Only what is at most a cell from what somebody has counts, whoever says it, since a machine with
the file brings places for others too; boxes that share cells are refused; and of what one member said the newest 512 rows stay.
Whether others are there already is no reason to refuse it: they may lack the cell as well, and whoever has it says so. The table `STARTED` (16)
is common to the session: whether a missing cell holds up settling has to come out alike also for whoever doesn't have it. It
stays when the setting goes to all.

**For frames past, and places everybody has left,** there is a trail of all of it beside the state (`Trail`): who was the last in a
cell and until when, and who has been next door since. It follows from the entries, is never hashed, and what comes late is
worked out again from there. A look goes by what was signed near that cell, not by how long the session has lasted.

**What a machine loads next** (`Loading`), a function without side effects: a cell more than the range is wanted and two more are
kept; whoever is fast wants what they reach in twice the time a cell takes to come. The ground within 16 m comes first, then what
moves, then everything by size over distance. A cell's state is asked of whoever has been there longest, else of the last who
was; what came in since, of everybody who was there or next door. Whoever hasn't been heard from for 2 s comes after the others, but for the one who is known to have it otherwise. What lies around a large thing that moves far from everybody
is loaded by whoever has the thing, but only where nobody is present to tell of it (`Presences::answering`), and no small
cell that is in nobody's ring (`Presences::counts_to`). What is here and may be old is only asked about, and mostly the answer is one word: it takes up next to nothing of what a
request may bring (`pe_diverge::cells`), so no missing place waits for it, and where both are something else, they go first by turns. What comes along with
an answer from elsewhere and is here just so as of the same frame isn't new: nothing is stepped again for it.

**Telling others what comes near them** (`pe_seams::who_needs`, `pe_replica::replica::telling`). Nobody works out what lies far from
them, so what comes from there they have to be told.

- **A bunch** is everything that can move and might act on each other in the coming step: what touches or is linked, and what one
  that is awake reaches on its way in that step, in a chain, whichever moves. It is needed as one, or a ship would sail on
  where a crate had stopped it.
- **Needed** by whoever is present in the cell of one of its members, each on its own level, and by whoever is present in a cell
  that comes within 13.5 m of a member's box. The first makes everybody's own part right. The second gives what is told time on
  its way: at twice the farthest anything moves in a frame, it is there before it can touch anything.
- **Where nobody is present in the cell of a member, everybody needs the bunch who has that cell in the ring around their range** (`Present::in_gap`). No
  time runs there, so a copy of such a cell stays right as long as they are told what comes into it, and any of them can give it. That is
  asked for each cell a member lies in, beside the 13.5 m. What two compare in their statements leaves it out (`Bunch::near`), since
  nobody says there that they lack a cell out of their range. If two copies of such a cell do differ, that shows once somebody goes in.
  What comes to lie where nobody has the cell even in their ring is told to nobody yet.
- **Fixed things** join no bunch, since nothing moves them. What a member touches, or comes near while it moves, goes with it.
- **Told** are those who need it now and didn't a frame ago, both by the presences of the present frame. So nobody is told what
  they walked up to: it comes with its cell. Whoever gives a cell gives what else its new owner needs at that frame
  (`cells_for`), of a frame at which the world has their range already; from there on they are told like everybody.
- **Asked anew** is what left its box in a step, by the physics, and what lies in another cell than a frame ago, or more than 0.1 m from
  where it was when it was asked last: something that an edit puts there right before the step isn't in the physics' list any more.
- **A place that just came into somebody's range they may not have yet.** So for a minute from then on it doesn't count as had: they
  are told each group in it that moves or is touched, once, with the fixed things near it. Else a ball could roll from a place
  that isn't there yet into one that is, and nobody would say so. What is there may come of different frames that way, each place
  of one after their range was signed. One that takes longer than the minute is asked for with all around it, as of one frame.
- **What is told never holds up the actions.** Its lane goes before theirs (transport.md 3.2). So it waits at whoever tells it while 128 KB or
  more are on the way on that lane to the same player, and goes by frame, the oldest first. Of one group at one frame only the last word goes, and
  a state asked for several times goes once. Whoever lacks something is told all again only from the last frame on up to which they state to have it
  all, by name: they ask for the states they lack. [`pe-replica/src/drive.rs`; not run yet]
- **What somebody only guesses because a place is missing** they get as it is with that place: they name it when they ask.
- **What is told** is the group as it is at the start of a frame, with all that comes with it, as for a cell (3.5a). It goes in
  at that frame, and the frames since are stepped again. **The kept state of a frame has all that was told for it.**
- **What of it is here already goes in again too,** rows and body, as it was told, also if nothing else comes with it. It was
  stepped here without something it met, for example where somebody still kept it without needing it. If those who told it don't
  know yet of a late action on it, they tell the group otherwise once they do.
- **Everybody who is present where the bunch is tells it,** by the hash of its state. One of them sends the state with it: who has
  been present in the cell of its least member longest, of two the lower key. Whoever has a hash and no state after 150 ms asks
  one of those who told it, and every half second another. So nothing hangs on one machine, and nobody's word counts more
  than another's: if two tell it differently, the frame doesn't settle. Meanwhile the lowest key's word goes in, but never a guess
  while somebody has it for real.
- **A word counts as got once its state is here,** or a frame would settle in which something is missing. A state larger than
  `told::MAX_STATE` can't be sent: the word says so, nobody asks for it, and the word alone counts. Whoever lacks the thing has to load
  the place.
- **Taken** only from somebody who is present where it is. What it stands on comes along, but doesn't say that they are: a floor may lie in
  a cell that everybody has. What makes no sense is passed over, and the next one's word is taken.
- **After a roll-back** the frames are asked again as they are stepped again. Only what differs goes out: told, told otherwise, or
  taken back. A re-run's copy asks too, and hands over what it found.
- **For each pair of players there is a running hash** over what the one told the other, frame by frame and by id
  (`statement::chained`), and one over what was got. They are in the statements (agreement.md 3b). A guess is told as one and
  shown, and is in neither. If somebody still states after a second that they got something else, they are told all of it again
  from the last settled frame on. Of what had settled
  for whoever tells it and came out otherwise since, that is two words: the one that counts in the hash, and what is so by now. They are taken together, so that what is told once more puts nothing in and out again
  (case 46; `what_is_told_once_more_and_isn_t_so_any_more_has_nothing_stepped_again` [I: not run yet]).
- **What two both work out though it lies in no cell they share** they also compare: the bunches that both need, with the fixed
  things near them. The list exists at the stated frames, since there everything awake is asked anew: so it follows from that
  state alone and is the same for both.
- **Let go** is what isn't needed any more, but an eighth of a cell further out than it was taken, or something that rocks at
  a border would be told again each time. Out there nobody keeps what comes near a fixed thing that they lack, since it may bounce off that and goes straight
  on at theirs; nor what an edit, a hand or a script does something to, since they don't hear of that. So they are told of it when they need it again
  [`a_box_that_bounced_off_another_where_nobody_said_so_comes_back_right`, `a_box_that_somebody_changed_out_there_comes_back_right`; the
  script by reading only]. Whoever goes elsewhere keeps nothing by this. What nobody needs stays with whoever
  had it last.
- **A look into a place that isn't here** (3.5a) opens nothing where others are present and this machine's player isn't: they
  tell what comes from there. Where nobody is, or its player as well, the place itself has to be here.
- **Whoever only guesses a thing and says so** (`Stated::open`) is told how it really is at that frame by those who say that they know
  it (`Stated::vouched`), however the guess came about. Else the frame would settle and they would go on with the guess, which may
  lie elsewhere and meet something of theirs [V, pe-physics' loading test: six bodies wrong in the first world].
- **Nor does a look into a place smaller than 8 m that is in nobody's ring** (`Presences::counts`; @chunks-reviewer, @engine-architect, 2026-12-25).
  Nobody asks for such a place or gives it, and one that begins or stands in on new ground is here without what is smaller in it, so whoever
  came there would stay a guess for good: a player's feet are further from their head than the ring of the smallest places reaches. In somebody
  else's ring it counts, also if they aren't present: they have what lies there and are sure of what runs into it. The same goes for
  what is asked for around a large thing far away, and for whether all around a guess is here for certain: there, a small place that somebody
  only still keeps is no reason for doubt. They keep it only while nobody can have changed it (`Loading::keeps`). From 8 m on every place counts: what
  reaches 12.5 cm or more from its middle, such as a crate of half a metre, stops what falls on it, however far from everybody.
  But whoever is faster than 8 m/s signs no places of 8 m, so to them only what is as large as the smallest they sign counts outside the rings (`Presences::counts_to`).
  Else a fall from a tower on new ground would leave them a guess for good. Until they are slower, something large may go through such a crate there [@engine-architect: known, for now]. What such a place holds takes part in the physics all the same, as long as it is here [not run yet:
  `what_is_small_and_in_nobody_s_ring_is_not_lacking`, `whoever_runs_onto_new_ground_is_no_guess_there`,
  `a_crate_that_meets_something_small_in_one_player_s_ring_lies_the_same_for_both`,
  `somebody_moves_a_cup_beside_another_s_ring_and_leaves`, `what_slides_far_away_meets_a_small_crate_there`,
  `whoever_falls_from_high_up_is_no_guess_below`].
- **What somebody only still keeps is a guess** once it looks into a place they don't have: it may meet something there that nobody
  tells them of (`Open::silent`). Nobody is asked about it, and no statement names it. If it comes back to where they need it
  without having been told, it is an ordinary guess from then on.
- **Its return becomes clear with the first word on it** (`Returns`, `Open::back`), asked for or not. Told just as it is here, it was
  right since the return: out there it met nothing they lack. Told otherwise, it never came back then, or they would have
  been told. So it is gone from the return on, up to the frame of the word. The frames since are stepped again. Without that,
  what it pushed in a place where its player is alone would stay a guess for good.
- **If nobody but its player, or only silent ones, is in any place it has been in since they only kept it,** nobody can say. Then it goes on
  as it is here and counts as right from the return on. Whoever is there and still loads the place counts as somebody.
- **If somebody has all those places for certain and nobody has the thing,** it isn't there (`Stating::not_known`): whoever has a place for certain
  and lacks a thing knew where it went, or never had it there. So it is let go of here, not deleted, and comes in again with any certain word
  on it. It goes from the return on, or if they had the places only later, from the frame on that they stated. Whoever says that they
  have it goes first. Each time shows in the log.
- **What is gone is told as well** to whoever guesses it.
- **A guess that is told takes the place of nothing certain.** Once whoever told it knows, they tell it otherwise.
- **If it is a guess for them only because they lack the place it came to** (`Open::away`), whoever has that place, and has it right, takes it for
  certain: nobody knows better how it got there. From then on they tell how it goes on, also whoever threw it. So
  a ball isn't lost that somebody throws to where nobody was, before that place is there for them, while somebody else begins it.
  [not run yet: `what_somebody_throws_to_a_place_they_lack_is_certain_for_whoever_has_it`]
  - **What lies in a place where whoever tells it is present** counts too, if it's a guess only through what it touched across the border.
    So it does if they only say so later, after somebody else did.
    [not run yet: `what_leans_on_something_across_the_border_is_certain_too`, `what_somebody_says_later_who_is_there_counts_too`]
  - **What of it is here for certain, or was deleted here, stays so,** and only the rest of the group comes in: nobody else would ever tell of
    that. Where the two touch, they do so from then on, and neither is a guess for it. If the two are joined, or the rest would still be a
    guess, nothing comes in. [not run yet: `a_second_one_thrown_against_the_first_comes_in_too`,
    `what_was_deleted_here_does_not_come_back_as_certain`]
- **An own place that was a guess only for what lay in it** (`Open::visited`) is right again once each of those things is known as it really is
  (`Open::been`), whatever is a guess elsewhere: then none is missing there. Nobody else could give a place that only its
  player is in. What an edit without a verdict may have made, taken or brought back there isn't of that kind: such a cell stays open until it is given.
  - **What left such a place as a guess is asked about wherever it is by then,** and isn't let go of: it may really be there still. If all
    the places it has been in since are here for certain, or nobody has them, not even beside theirs, nobody will ever say: then it counts as gone from there,
    also if it went with its place. [not run yet: `a_place_is_right_again_only_once_all_that_lay_there_as_a_guess_is_known`]
- **What only one player can judge counts as they have it:** a thing that is a guess only for a place that wasn't here, if all it has reached since is here by
  now, nobody else is near where it has been, and nothing is asked about that it can have met, by the cells the two have been in. So what was thrown comes first, and then what that hit. If a word for an
  earlier frame still comes in, it is stepped again from there. [not run yet: `what_only_one_player_can_judge_counts_as_they_have_it`]
- **What was told or heard of a frame after it was stated** makes that statement void, even where the world is as it was: it is
  stated again (`Tells::passed_anew`).
- **What it costs** goes by what moved, with what goes together with that. At rest nothing is asked. In a domain that is all there
  one flag is looked at in each step.

- **What gets to another cell without a body that moves** is told as well: a fixed thing or one without a body that an edit or a
  script took there, and a part that is a thing by itself now or hangs on something else. Whoever has only the new cell never
  had it.
- **What an edit takes** is told to everybody who is where it acts and lacks any of it (@engine-architect, 2026-12-24). They have no
  verdict without it, and the place would stay a guess for them. It is told whatever came of the edit, also if it was refused.
  - **Where it acts:** the cells it names, and wherever the things it changed or made were before the step or are after it. So an
    author who names too few leaves nobody out who has a changed thing.
  - **It names** (`World::edit_acts_in`) the cells of what it changes and copies, and by a trial on its author's machine where it puts or makes
    things. It names none, and so goes to everybody, if its author lacks one of these things, if it is about a mere group, or if it
    would name more cells than an entry may.
  - **Those who had all that it takes tell it,** who thus judged it as well, and all of them alike. For an edit of a single thing that stays in its cell,
    whoever came a moment ago counts as having it, since they ask for it with the place.
  - **One word for each edit,** by a name made from the edit. It has what it takes as of before the step if that is enough (below),
    else all that the edit did, even if that is nothing. With that the edit is answered (`ReplicaImpl::answered`): no more is to come, and its place needn't stay a guess.
- **What lands in one leap where nobody had it** is told by those who had it where it was, and only then by them. Nothing goes
  farther than the strip in a step by itself, so somebody signed what did it.
- **It is told as it was before the step** (`told::BEFORE`; @engine-architect, 2026-12-24), or whoever tells it would work out the first
  frame without knowing what it lands on. The message has all that the edit takes, each with its group and what is above it, as of the
  start of that step, and names every entry of the step that changed any of it, the one that moved it first.
  - **Whoever hears it** waits for the entries named that aren't here, puts the things in as of that frame, and steps it again: the
    edit then counts as for everybody, by its author's rights and range.
  - **What came along** and isn't needed is a guess from the end of that step on, so it is neither told nor stated and keeps nothing
    out that comes from there later. It is let go at the present, also where nobody else has it, unless it is told again since.
  - **It is taken** from somebody who was present where the things were, if the first entry named takes one of them. A guest's word
    alone isn't taken yet.
  - **What changes a part** of one of these things counts too, and what such an entry takes comes along as well. At most 64 entries
    are named.
  - **A state is kept before each step** with an edit that places, hangs up or copies something, in a domain with a range alone. It is
    the state at the start of that frame, from before anybody's time ends with it.
- **The state after the step is told** (`told::Leap`) where that isn't enough: a script or a hand did something to it in the same
  step; or it lies elsewhere though nothing placed it, as a part that gets a body; or it came loose where it is, as what it hung on
  was deleted, cleared or left. Then what is around it is there with
  whoever tells it, and nobody has to send a whole house. They name the cell it was in
  and that entry, with the thing that the entry names: what leapt, what that hung on, or what it was copied from.
  - **Whoever came into range of that cell less than a minute ago** may not have loaded it, so they don't count as having had it, unless
    nobody else did.
  - **It is taken** from somebody who has that cell, by whoever doesn't have it themselves or has no verdict on that edit, once the entry was stepped here and
    names that thing. Of all that an edit did, each thing it changed that is here now is checked in this way, unless whoever tells it is
    where all of that is. An entry that isn't here is asked for. The thing it names has to be among what came, unless the entry
    deletes it or copies from it; if the entry says where it is put, it has to be there. Its author may change it by their rights; nobody can
    tell any more who made what is deleted. Where the author was isn't asked, as of no other edit: a tool may change something far from
    its player.
  - **A `Clear`, a kick and a leave** name nothing of what they take out. For what comes loose by them the entry itself is enough:
    everybody has it.
  - **Whoever worked it out themselves** counts it as got if it is the same there, and nothing goes in: the others can't know that
    they had loaded the place already.
  - **What isn't taken doesn't count as got,** so the two don't fit and the frame doesn't settle.
  - **Not taken yet:** what only a guest vouches for, since they may not make everything they could claim, and what a script did.
    Both take a proof first: that the thing was there, and what the script may do (@engine-architect, 2026-12-24).
  - **What is left:** somebody who was alone there can lie about the state it was in, as about anything there. Whoever loads that
    place can work it out again.

**What scripts did** goes the same way (`pe_replica::replica::runs`; what a run's outcome is: logic.md 3.6b). The first byte of
what is told says what it is of: things (0), a run (1), or who speaks for an object (2).

- **Named by the frame after its step,** and by a hash of script, system and object in place of a thing's id. So a statement for a
  frame counts it or doesn't, whenever it is made.
- **Told** are those who need the object, or something the run did something to, unless they can run it themselves: they have the
  object and all that the run asked for, and what it searched around it on every level from their smallest up, for as long as a
  place may take to load. By the presences at the start of the step. If the run did something by `ctx.tell` to an object that isn't
  here, nobody here knows where that is, and everybody else is told. So is everybody of one that lies nowhere, and of one
  that is a guess here: its method may have ended for want of something, and nobody here knows what it goes on to. Whoever has
  neither the object nor anything the run did something to keeps what is told and steps nothing again for it.
- **Told by** everybody who has the object's cell, present or linked, and ran it with nothing that is a guess. It carries the object's cell, and is
  taken only from somebody who has that; where the object is here, its own cell counts.
- **What came of a push** (`ctx.tell`) is told apart from the run, by whoever has the object it was on: whoever pushed may not have that.
  It is named by the run and by where in it the call is (its first own call, of that the second, and so on), so everybody who has
  the object says the same by one name, and it counts once. It carries that object's cell, and is taken only from somebody who has
  that. Whoever is told puts it in at that place in the run, and what it pushes there is told on in the same way. Since the place
  counts from the run's system on, it ends as deep as calls do in one world (logic.md 3.8).
- **It is told as of the same frame as the run.** So a statement for that frame doesn't fit until it has arrived, and one made before is
  void: the frame doesn't settle before. If the push itself is taken back, so is what came of it, since the step is done again.
- **"I speak for this object"** goes first to whoever needs it and can't run all that runs there: from the step before that frame on
  they are told every run they can't do. So what isn't told did nothing, and the object is no guess. Told "no longer" as of a
  frame, it ends with that frame. Each one's word counts by itself, and only while they have that cell.
- **It is put in in the step it is of,** each time that is stepped, and the frames since are stepped again.
- **Whom somebody speaks for** is asked again for what ran, for what asks for something that is elsewhere now, and for all that asks
  for anything once somebody's range changes, or has lasted long enough. At rest nothing is asked.

- **What it cost is told with it,** and counts in its object's cell (logic.md 4.5). A run says so as well if nothing of it happened since
  its cell ran out. What a guest alone says of a cost doesn't count until somebody with `OTHERS` says the same; then the step is done
  again, unless every cell had room for that cost anyway. [V `a_cost_counts_once_somebody_vouches_for_it`]

**Not covered yet:** a method that runs here for a run elsewhere
and asks for something that isn't here leaves its object a guess; and links to far places (`Input::Linked`) count for nobody here.

### 3.5c What nobody has

**A thing that isn't here may be anywhere, or gone.** What a script asks of one has no answer until it is found (`World::find`). Until
then that script's run is a guess, with all that came of it, and its cell doesn't settle. If nobody in the session knows of it, that
would never end. So somebody who is present in the reader's cell signs that nobody has it: `Input::Looked { reader, cell, since, ids }`,
tag 18, at most 64 ids.

- **Who is near a script that may ask is linked beforehand** (`pe_replica::replica::linking`) to the cells of what its objects' rows
  name (3.5b, tag 19), as soon as they come near or the rows change. Not for a script that only tells: its module can't ask.
  A run from before the link can't be made up for, since nobody told that machine what happened there meanwhile: it ends as below.
  What was asked for in vain goes first, then what is linked already, then what is only named; at most 32 cells with 20,000 things.
- **A copy from before somebody else was in its cell or next door counts as not here,** for scripts, until it has come anew
  (`pe_replica::replica::as_it_was`). It goes by the signed presences as of the step.
- **Asking** (`pe_replica::replica::finding`, pe-agree's messages 32 and 33): every member that can be reached is asked where they
  last saw it. What they say is a hint, unsigned, and only says which place to load: that proves what lies there. If the thing
  isn't in it, whoever named it is asked again. For one that is gone it is the place it went from, since the mark lies there.
- **What is looked for:** what a script asked for, and with it all else that its object's rows refer to and that isn't here. It
  stands with the marks of what is a guess (`Open::wants`, 3.5a), for as long as its reader is one: a button that is pressed once
  asks once. Where somebody says what the script did (logic.md 3.6b), nothing is a guess and nothing is looked for.
- **When it is signed:** once everybody has said that they know nothing of it, and after three seconds at the earliest. Whoever hasn't
  answered after four seconds counts as knowing nothing. Eight seconds after the first step it is signed though a place that it may
  be in is still on its way. So a script on a slow line may be told for a while that something is gone which is there.
- **One signature is enough,** so whoever is present takes turns: who has been there longest at once, each next one half a second
  later. Whoever's own first step is earlier than the signed one signs theirs as well.
- **It counts from the step of `since`,** in which the script asked first: everybody who has the reader goes back there and steps on
  with the answer, as with a place that comes in late (3.5a). It goes in after that frame's entries and before its first script.
  Of several the earliest counts, in whatever order they come. More than ten seconds before the entry's own frame is refused (`Invalid`).
- **Only once all actions up to the entry are here** does it go in: a removal of its author from before it would take it away again.
- **Whether the entry counts** goes by its author's rights and presence in `cell` at its own frame, never by the reader or whether the
  thing is here. The answer may make the reader delete itself or go elsewhere, and then the entry would take itself back. If the reader
  doesn't lie in `cell` in the step of `since`, it has no effect.
- **It is as if the thing were gone,** for this reader, also on a machine that has it: `GONE` for a call, no row for a read, none for a
  link, and nothing for a command. It is never "gone" for the world: that takes the tombstone or its trace (7.5).
- **Whoever has the thing after all** signs that without `since`. From that entry's own frame on it is looked for again. What lies in
  the reader's own cell is there anyway, whatever was signed.
- **The table** `SOUGHT` (18) has a row for each thing not found, by reader and thing, with `since`. It is hashed with the reader and
  goes where that goes; at most 256 for one object, and the oldest go first. It is empty in a domain that is all there.
- **What was signed is kept beside the world for a minute** (`World::signed_answers`), no part of its state, for whoever goes back.

**Not covered yet (3.5b):** what a very fast body met on its way without having been near it a frame before; what a script made far
from whoever needs it; and a leap that nobody tells, because the only one who had it left in that moment.


### 3.5d An admin's yes to joining two histories (`Input::Agrees`, tag 25)

Somebody who left, crashed or was set aside comes back after more than about a minute and built meanwhile; or a place gets its real state
that was used without it for longer than that. Then what the two sides did is joined only once an admin agrees (`pe_world::agreed`). It is
free of the range, and everybody gets it.

- **It is signed only once both versions are saved** on that admin's machine. So it says both. "Later" is no entry.
- **The entry:** `the answer u8 ‖ how many u8 ‖ whose, in order`, at most 8. The answer is 0 to join them; or, if they can't be joined, 1
  for what those did who came back, or the real state, and 2 for what is here. *Whose* is `0 ‖ the player's key 32 ‖ the frame at which that end of
  theirs began u64` (3.5b); or `1 ‖ the cell ‖ the hash of its real state 32 ‖ the step of that copy u64`, over all sessions; or, for all
  cells of which one player said up to a frame that they have the real state and that wait for a yes, `2 ‖ the player's key 32 ‖ that frame
  u64 ‖ a hash 32` that says which cells and copies these are. Numbers are big-endian. For the last there is only the answer 0.
- **Only an admin's counts, and the first** for each history it names. A later one changes nothing and is no error. An answer which one stays
  counts over a yes to joining.
- **A yes to a return covers all that player did apart up to that end:** if an earlier leave of theirs turns up later, it still holds.
- **The table `AGREED` (21)** has a row for each history: `flags u8`, 1 with a yes to joining and 2 with one that stays, then for each `the answer u8 ‖ by 32 ‖
  frame u64 ‖ the entry's id 32`. It follows from the entries alone, and each two members compare it. At most 64 rows; the oldest go
  first. It isn't saved with the domain.
- **Until its frame is settled it may still fall away,** with a kick of that admin that comes late. So the result of a joining goes in only after that.

### 3.5c What every part has, for whoever starts with it

Nobody has the whole of a world of cells, so whoever joins starts with what every part has (`World::common_bytes`, `from_common`): the
settings, all rows of the tables that name no object, the objects that lie in no cell, and what marks where members arrive. In the
world that comes of it every place is "not here yet" (3.5a), for searches as well. What lies in the largest cells (from
`walk::ALL_FROM` on), which every machine has, comes along with its physics (replica.md 6.6).

- **One hash that everybody states:** `Part::common_word`, over what follows from the actions alone, what lies in no cell, and the
  largest cells. There is none where some of it is a guess.
- **Five tables have a hash of their own as well** (`stated::NAMED`, `World::apart_hashes`): components, versions of scripts, where
  their cycles are cut, an offline player's branch, what guests have made. They are in the one hash too, since every part has the
  same of them (7.8a). So the five only say where two members differ.
- **What marks where members arrive** isn't in the hash: its own cell has it.
- [I: not run yet.]

### 3.5e What two sides worked out goes into the running world

Two sides of a session were apart, and a small world has worked out what both did something in, up to a frame R (divergence.md 4.5k). Then the
running world begins anew at R (`pe_replica::replica::joined`):

- **This machine's own world of R** is stepped there from a kept state, with its own side's actions alone.
- **What belongs to no place** becomes the small world's (`World::with_common_of`): members, rights, settings, pushes of the last second,
  who was where, and what guests have made. The small world went through all of the time apart with both sides' actions, whatever lay in it.
  Refused, so that nothing goes in, if the two don't know the same component types (a script or shader came or changed), or if this world has
  data of one that has another version there (an earlier source was put back): far from everybody that data would stay as it was.
- **What guests have made** is the sum of what came and went on both sides, frame by frame (`noted::made_on_both`), as everybody notes it for the
  whole domain. What was refused or made only when it was worked out again isn't in it: the count may be off by that, and is the same on
  every machine.
- **What was worked out** takes the place of all that lies in its cells here, and of its things elsewhere. Only what lies in places that are here
  comes in.
- **Places that only the other side was in** are on their way from R on, until they are fetched. A player's body in one stays there
  meanwhile, a guess, as it came out, or as it was here if that wasn't worked out: nobody loses theirs by a joining.
- **What lies in a place that is here and stays, and wasn't worked out,** is no guess afterwards if it was none before, also where the group it
  hangs in is on its way. In a place that only one player has nobody else could say how it is, and nothing would settle any more. Only what leans on
  something that is on its way stays a guess. **Where the whole domain is here nothing is missing for good,** so such a guess leans on what may still come, and ends like any
  that went by an old copy (`leans.rs`). A place on its way is wanted from then on, also where this player isn't. Until it has come it is empty here, and no word on the rest makes it right:
  whoever has it names it only if something changed. Whatever comes for it counts, however old (`World::waits_for`), and until then the file keeps what it had [not run yet:
  `a_guess_for_a_missing_place_ends_where_everything_is_here`, `what_comes_for_a_place_on_its_way_is_there_whatever_was_said_before`,
  `what_stood_where_only_one_of_them_was_is_there_after_a_dropout`]. Where a place is replaced while everybody plays, what hangs in a group that lay there is no guess either, if the group comes back
  where it was.
- **It is stepped to the present beside the game** with everybody's actions and takes the running world's place, as a history fetch does (replica.md).
  From then on nothing before R is stepped again.
- **The hash over the actions that two were both to have** (agreement.md 3b) goes on from the parting with those of both sides, so one that is
  missing shows.
- **While somebody else is still away, the time before R becomes both sides' too:** they may come back and need it from their own parting on. So
  what was worked out goes into the states kept on the way as well, at the frames both sides kept, and the notes of the two sides and of the small
  world count as one side's (`Joins::keeping`). Only another small world ever begins at these states.
- **Where time stood on both sides and each threw something in,** the place is worked out as any other: each side has only its own, and the two
  may have come to the same spot. Time stands there in the small world as well, so all of it stops where it would have without the parting.
- **Not there yet:** a script that came or was changed meanwhile.
- [I: not run yet.]

### 3.5c Every player holds the whole domain

(The user, 2026-12-25: "every active participant gets to know the exact contents of the full domain at least in memory or on disk, and we only lazily
load or activate assets".) So nobody lacks a part of a domain with a range any more. What 3.5a says of missing places, of `MoreBelow` and of
objects that may have more below stays written for the code that is kept (`pe_world::here::SOME_LACK_PARTS`, false; the tag
`regions-parts/all`), and is reached by nobody. What it means for edits:

- **An edit counts from any distance,** in what it names, where it puts things and what goes along with it. Moving, turning, scaling, switching
  and hanging elsewhere take along all that hangs below, however far away it lies, and so does making it something that moves. 7.6, step 6 holds for
  hands alone: what somebody grabs, pushes and publishes to, and where they put a hand (8.1).
- **Deleting and copying take all below along too,** as in a domain without a range (7.5, 7.1), and are refused by the same rules: for something somebody
  else holds, or that the author may not take. 7.5a no longer happens; rows of `FREED` that a domain was saved with still count.
- **Everybody gets every edit:** it names no place it acts in (agreement.md 4.0), since where nobody is only edits change anything, and each
  works them out.
- **What is very small** is changed by whoever finds it in a list, also below the size of which anybody has cells in range.
- **A machine has a map of the cells all the same** (3.5a): it says what is right by now, not what is here. Whoever means the latter asks `World::has_everything`. So an edit
  and a script know all that hangs below something, and a script that changes how far a thing reaches makes it a guess only if some of what hangs there is old.
- **An agent and a panel see all of the domain** (api.md 5.2.1 speaks of parts), near and far alike.
- **What is only a copy here is asked for at once by whoever looks at it:** when a query answers with it (the inspector, the Domain Index, an agent), or
  a watch follows it by its id. Again about once a second for as long as they look, and never for what is right here already. If it isn't where it is here
  any more, everybody is asked where it went. What an edit rests on is asked for by everybody who has that guess (`World::wants_newest`).

[not run yet: `crates/pe-world/tests/from_afar.rs`; `pe_api::looked`; `pe_app::looked`; and in pe-app's `sim.rs` `who_opens_a_thing_from_afar_sees_it_as_it_is_there_soon`]

### 3.5f Nothing settles, and all begin anew (`Input::Stands`, tag 27)

Whatever an old frame waits for may never come. So that nobody waits for good, all who are there can sign that nothing settles any more, and then
begin anew from one frame F (`crate::stands`; the design is @engine-architect's, 2026-12-27).

- **`Still { lacks, guesses, without }`:** nothing settles for the author. `lacks`: the places that they are in and don't have, or only as an old copy, in order. `guesses`: those that they
  have, but only as a guess, in order; one that is in both lists is refused. `without`: those
  whose game hangs, each with the frame, the place and the id of their last action. The author's newest one counts, and it stands until they take it back, leave, or let
  go of their own part. **`TakenBack`:** something could settle after all. **`NotYet`:** the author can't say it yet.
  **`Busy { from, why }`:** the author isn't through with what was done from `from` on, no later than the entry, and is at it. `why` 0: their machine still has to build a script that runs from there on. It is said once a minute for as long as it takes, and there
  is no limit to that: a slow build has none (logic.md 6.2). Nobody signs `Still` while somebody's last such word is less than 150 s old, and it is a word like any other for whoever hangs.
- **A build that failed** is no such case. As soon as the script's start is certain, that machine tells the others which scripts it couldn't build (pe-diverge's `CantBuild`, every 5 s, no signed entry), and from then on nothing of the game goes out or comes in there.
  It plays on in a version of its own, and the others go on as if its line were cut. Its player can leave and join again, with that version saved first. Nobody can come in through it (`pe-app`'s `own_version`).
  In that version it goes on without the script and settles, also if nobody else is there. That ends once the script is out and nobody it said so to is there: a script that isn't built here after that is waited for again.
- **It counts at the end of the first frame at which everybody who is there has one that stands.** Whoever has let go of their own part and goes over to that of the others isn't waited for: there is nothing of theirs to wait for,
  and they may be stuck because nothing settles. Nor is whoever was let in over 60 s ago and hasn't signed yet where they are. **F is 5 s after that frame.** Mostly that frame is the last signature's; it may also be somebody's leaving. Then nobody's word is left, and up to F
  every new one is refused.
- **Somebody who hangs** may be named 600 s after the author's word began to stand and after the last word of the one who hangs; their "not yet" counts for 900 s at most, and anew if the one before is over 120 s old. The others go on without them if all name the same last action, and are more than half of those who are there. Their part
  ends with F, and they go on with that of the others (`GoesOn`).
- **Settling:** nothing before F is stated or compared, and what two tell each other counts from F (`Ends::since`). Whoever has signed settles
  nothing until F. Whoever took it back, or says "not yet" or that they are at it, settles only frames from 5 s after that entry on, since it may have been enough before that, unknown to them. Nobody's time stands still, and every action counts as before.
- **Whose version counts from F** (@world-chunks): of a place, that of whoever has been in it longest, of those who have it for certain; if everybody only guesses it, the same of those; of two who came in the
  same frame the lot names one. For them nothing in it is a guess any more, and it is an old copy for everybody else. Once their part ends, it goes by whoever is next. Where nobody is, the lot goes by what is in the place.
- **Then everybody compares all of their places again,** as if they had never been told anything, and nothing that is said of a frame before F goes in. Of a thing that lies in two places, the one of whoever has been
  there longer counts, of those who may move it: they put it there with an ordinary edit. What nobody has where it is supposed to be, whoever has been in the game longest brings back whole (`Op::Bring`, 7.8c); if they
  don't have it, whoever is next does it 10 s later. Both only for what comes out until everybody's word from after F is in for the first time, and each player tries it three times at most.
- **The state:** in the table of who is present, under `0 ‖ who 32` what somebody said (`since u64 ‖ at u64 ‖ the entry's bytes`), and under `1 ‖ F u64, big-endian` who said so, the
  places they lacked and those they guessed (each `how many u32 ‖ the places`), and those who hung. The two newest F are kept. Without a signature there is no row.

### 3.6 Field units

A field's description may name its unit (@coordinator-opus's ruling, on @fable-reviewer's advice). The
unit is part of the description, so it is in the registry's hashed bytes (6.6) and in pe-sim's schema hash, and
WorldApi's `x-unit` comes from it alone. Labels, ranges and widgets are not part of the description and stay out of
hashed bytes.

- **"No unit" has one form,** the empty string. A dimensionless product (`1`, `m/m`) is refused as a unit: such a
  field leaves it empty. A padding field (`_` name) has no unit.
- **Grammar** (`pe_sim::unit`): a product of the symbols `N Pa J W C V Hz kg m s A K mol cd rad sr`, each with an
  integer power, written `factor (op factor)*`, where `op` is `*` or `/` read left to right (`J/kg/K` is
  J·kg⁻¹·K⁻¹), and `factor` is `1` or `symbol` with an optional `^n` (n from -99 to 99, not 0). No spaces and no SI
  prefixes: a field stores the SI unit's magnitude, and a field in another scale has no unit.
- **One canonical spelling,** and registration refuses any other (the error names the canonical one), so `m` and
  `meter`, or `kg/m^3` and `m^-3*kg`, cannot hash two ways. Canonical: each symbol once, its powers summed and
  cancelled symbols gone; symbols with a positive power first, in the order listed above, joined by `*`; then each
  symbol with a negative power, in that order, as `/symbol`; `1/` when no power is positive; a power of 1 unwritten,
  any other as `^n`. Examples: `m/s`, `kg/m^3`, `1/s`, `N*m`, `J/kg/K`.
- **The grammar fixes spelling, not dimension:** `N` and `kg*m/s^2` are both canonical and differ; a field is
  labelled with the one it means. Quantities outside the grammar (colours, frame counts, light intensity whose meaning
  depends on the light's kind) have no unit. A symbol appended to the list later makes new strings valid without
  changing any existing spelling, but older builds refuse a description that uses it, so a newer world's component
  may not register on an older build (@chunks-reviewer's Low).
- **Spelling is not dimension for consumers either:** string equality of units is not dimensional equality (`Hz` is
  not `1/s`, `J` is not `N*m`). Anything that compares or converts units (WorldApi's `x-unit` readers among them)
  reduces them to base dimensions itself.
- **The engine's components** carry: `Transform.pos` m; `Collider.density` and `Body.density` kg/m^3, `Collider.size` and `Renderer.size` m; `Body.linear_damping`
  and `angular_damping` 1/s; `BodyState.linear` m/s, `angular` rad/s, `sleep_time` s; `Light.range` m, `inner_angle` and `outer_angle` rad;
  `Sound.radius` m;
  `SimSize.metres` m. Every other engine field has none.
- **Scripted components** (logic.md) declare units through the same description; pe-logic passes them into
  `FieldDesc`, and the same check applies.

**Colours** (@coordinator-opus's ruling, on @fable-reviewer's advice). A field that holds a
colour says so in its description: `FieldDesc.color`, a `pe_sim::ColorSpace`. The only space is `LinearSrgb`: linear
light, sRGB (Rec. 709) primaries, and straight (not premultiplied) alpha in a fourth element. The mark changes nothing
about the stored floats or the simulation. It tells a reader how they are meant, so WorldApi reads and writes the field
as a colour (api.md 4.4: hex or an explicit space, never a bare array).
- **Only on 3 or 4 `F32` elements,** never with a unit and never on padding; registration refuses it anywhere else.
- **Hashed:** it is part of the description, in the high bits of the field's kind byte (6.6) and in pe-sim's schema
  hash, so it is in a script component's id (7.9). A field without one has the byte it always had, so no unmarked
  description changes.
- **The engine's colours:** `Standard.color` and `Standard.emissive`, and `Light.color`. Marking them changed the
  engine registry's descriptions, so every world's root changed once with this mark (the pit's pinned frame-0 root in
  pe-world's tests/preset.rs was regenerated); nothing else pinned or saved held one.
- **Scripted components** mark a field the same way (main d7933dc1, @iter-bench) [V, read]: a field of pe-sdk's
  `LinearRgb` or `LinearRgba` is marked in the manifest's field byte, pe-logic gives the mark to the component's
  `FieldDesc`, and binding a script to an existing component compares colour spaces with the rest of the fields.

### 3.6a What a link takes

A link is an `ObjectRef`, `BlobRef` or `SimBlobRef` field. Its description may say what it takes: `FieldDesc.link`, a
`pe_sim::LinkType` (@ticket:primordial-engine/every-object-property-is-a-component-field-you-c; the user, 2026-12-22:
"textures have a texture2d type, materials have a material type, meshes have a mesh type").

| Type | Field kind | Takes |
|---|---|---|
| `Mesh` | `BlobRef` | a drawn mesh, or a `CollisionMesh` |
| `CollisionMesh` | `SimBlobRef` | a mesh physics builds; every machine needs its bytes, so a drawn mesh doesn't fit |
| `Texture2D`, `Sound`, `File` | `BlobRef` | a picture, a sound, any file |
| `Material` | `ObjectRef` | an object with a `Material`; one without it, or gone, counts as an empty link |
| `Shader` | `Hash` | a player's shader by its asset id (7.9c); one the world doesn't have counts as empty |

- **It is shared state.** The type is in the description's bytes (6.6), so it is in the registry's hash, in a script
  component's id (7.9) and in what a joiner imports. It sits where another field's unit does: a link has no unit.
  A field without a type has the bytes it always had.
- **It is not in pe-sim's schema hash,** which saved homes hold (2.5), so a saved component keeps its id when a field
  of it gets a type.
- **A new version of a script that changes a field's type empties the field** (7.9), as one that changes its kind.
- **The world doesn't judge the bytes behind a link.** Some machines don't have them when an edit applies, and all must
  decide alike. The author's own machine checks them before it sends the edit (api.md).
- **Names are frozen,** and a new type is only added. A description that names a type this build doesn't know is refused.

### 3.7 Field modes: synchronized, decoupled and desynchronized (design, not built)

The user's rulings of 2026-11-24, from @fable-reviewer's file 21 (`fable-reviewer/review/21-draw-systems.md`
v14, sections 2.1, 2.3, 2.7 and 2.8; the rulings verbatim on
@item:primordial-engine/draw-systems-define-the-exact-restrictions-of-pe and in `<notes>`
under the 2026-11-07 QR (b) entry). They extend the 2026-11-07 localization rulings (`user-design-decisions.md`
362-374). Nothing here is built; building needs its own go after the friend test. The local rule that decides
which code is local, and draw systems themselves, are logic.md's (section 7); how a drawn picture is made is
render.md's.

**Kinds of value** (file 21, 2.1). Every value a world holds is one of three; the third is new:

| Kind of value | Computed | Lasts | May affect the shared world |
|---|---|---|---|
| **Synchronized** (the default) | every machine, on the step | saved | it is the shared world |
| **Unsynchronized, local** (2026-11-07; per frame since 2026-11-28) | one machine, on the step or per display frame | the session, or remembered where marked | only as that player's detected and sent input |
| **Unsynchronized, drawn** (a *presentation override*) | one machine, per display frame | one frame | never |

- **A local value may be computed per display frame** (the user, 2026-11-28; logic.md 7.5). Each step samples the
  latest one, and a decoupled field's reaches the shared world as its player's input. The simulation never reads it
  directly, and a rollback doesn't reset it.
- **A presentation override** is the value the picture uses this frame in place of a field's own value. The field
  keeps its own value, and everything but the picture reads that. An override is never remembered, never a
  collider and never a source of input; it is not a row, so it is outside every root (5.2). It reuses the
  framework's per-player mark and its two ways of choosing a mode (a component on the field, or a script's schema).
- **`Local` objects (3.1)** are where personal UI lives, and UI is personal by default (the user).

**The three field modes** (file 21 v14, 2.3; ruled 2026-11-24). The user's definitions, verbatim (
the names):
"synchronized; field is the same for every player. decoupled: field is unique per player, but the value of any
particular player can still be known by all players. desynchronized; field is unique per player and totally
private from every other player, for performance / secrecy"

How often each is used, verbatim, which defaults and examples follow: "it shouldmbe noted that in
typical use, most fields should be synchronized, a small but notable minority can be decoupled for performance and
localdraw rendering related functionality, and a very tiny select few edge cases are fully desynchronized to
enforce performance or privacy constraints"

| Mode | Stored as | What is sent | A shared script reads | A private script reads |
|---|---|---|---|---|
| **Synchronized** | one value for everyone | nothing for a script's write; a player's write once, as input | the value | the value |
| **Decoupled** | one local value per player | nothing until a shared script reads it; then each player's changes, as their input | the published values: latest, or the selector (logic.md 7.1) | its own player's local value |
| **Desynchronized** | one local value per player | never anything | refused when the script is committed | its own player's local value |

A private script is a local one under logic.md 7.1's local rule.
- **They are the three of before**, verbatim: "so really there are three types of fields; shared,
  private unlocked (published) and private locked (private). so we have the same three from before". The names
  replace the field labels shared, published and private of. That ruling's positioning statement
  stands: Resonite has two states, published and private, and the engine's "main advancement is adding the third
  "shared" state: simulated locally, synchronized via signed contrqts on world state and corrected via rollback
  when invalidated" (file 21 v14, 2.3).
- **The mechanism underneath** (accepted by the user): a field is stored one of
  two ways, one value for everyone or one local value per player. A per-player field can have a
  **published feed**: its player's changes, sent as that player's input. The feed switches on automatically when a
  shared script reads the field. Input is the only crossing between the two ways of storing.
  - A decoupled field keeps its live local value apart from what was last published from it. A private slider can
    be at 0.8 on Alice's machine while the last published value is 0.6: her HUD reads 0.8, and a shared script
    reads 0.6 or the selector's result. If the reader goes away, publishing stops and the record keeps 0.6
    (@astra-deliberator).
  - "Synchronized" is one logical value; which machines hold it depends on what they have loaded.
- **The lock** makes a per-player field desynchronized: "never publish this field directly", off by default
  (ruled "2a"). It serves performance as well as secrecy, in the user's definition.
  - [I] It binds scripts already reading the field, not only new ones. Whoever may change the field's settings
    may unlock it.
  - [I] Values sent before locking stay in the record, and a script allowed to read the value has its own rules
    for what it outputs.
- **How a shared script reads a decoupled field** (the plain read, the selector, the explicit reads and the
  private read) is logic.md 7.1, point 2.
- **What a player can send is three things, and only one is a field** (@astra-deliberator):
  - a stream that is only watched, such as voice and the poses used for display. It never enters the record;
  - a recorded input: an ordered event such as a button press, a sample such as a gameplay hand pose, or a file
    recorded as a hash with its bytes pinned;
  - a retained value, which is a decoupled field's published value.

  Tracked hands, files, device readings, local web calls and locally computed data all cross as input, and there
  is no second path.
- [I] **A value every machine computes about a player,** such as a score, is a synchronized field filed under that
  player, not the player's local value. A player's local value is written on that player's machine, and only that
  machine publishes from it.
- **Values from a player's device, files or local web addresses** need that player's grant in every mode
  (logic.md 7.2).

The governing principle, verbatim: "we want to minimize the amount of published content to only
what is absolutely necessary, and keep asmmuch as possible shared or private."

**The rules of the earlier three-class model stand** (file 21, 2.3, with @astra-deliberator's five refinements).
In them, "published" means what a feed or a player's write puts in the record, and "private" a per-player field's
local value.
- **A published value is stored the same for everyone,** and its only writer is a player's input: Q10's "local
  data sent as input becomes shared".
- **The mode belongs to a field or an input channel,** not to an object. One controller can hold a pose only its
  player sees, a grip it publishes and a synchronized score; the object shows a summary.
- **Publish the cause, not the result.** A small cause (a pose, a button, a parameter) is published and every
  machine simulates the consequence as shared state. A result is published only when its cause can't be shared: a
  file's contents, a device reading, a private computation.
- **Watching has two strengths** (Q5): *seen only* is a lossy stream, not saved or replayed, which shared code
  can't read; *reacted to* is a value in the record, signed, ordered, saved and replayed.
- **Continuous samples merge to one per step; events don't.** A press and a release inside one step are two
  ordered events, each with an identity and recorded once.
- **Replay uses the record:** it never rereads a file, repeats a web request or publishes again.
- **A file is named by hash and length** (3.4), which doesn't make it available. If shared logic uses the bytes,
  they are pinned for replay and joiners, and the reference takes effect at an agreed step; a machine that
  downloads late catches up while the others go on.
- **A published value is a signed claim the world still validates:** type, range, size, rate and the player's
  permissions. It can fill only a field declared as fed by a player. Rate and size budgets are judged from the
  record, never from arrival time, so every machine drops the same inputs.
- **Owning a published pose gives no authority over a collision's outcome.** A published body drives shared
  contacts at its recorded poses, and shared physics decides the result, as it already does for hand inputs (8.1).
- **A late joiner** imports the last recorded value with the rest of the state, and nothing of the source's
  private state. When the source leaves, the field keeps its last value and its "live" flag goes off (Q1 (a)).

**Who may write a published value** (file 21, 2.7; the user):
- **Any permitted writer by default,** as often as they like; each write is recorded once and the last in the
  agreed order wins. That is rule 3 (7.4), and every machine checks permissions again at the ordered frame.
- **The engine's special feeds** (a player's pose, their voice source) accept only the player they are attached
  to and can't be handed over.
- **A field can be restricted to named players.** [I] Changing the list is a separate permission from writing the
  value, and each sample is tied to the list it was made under, so a late sample can't write after the list
  changes. An author's continuous feed is a field restricted to one player.
- **A write from the inspector is a published write:** that player's signed input in the record. The field stays
  synchronized. A write made by shared code is not published; every machine computes it.
- **Two writes in one step** follow the agreed in-frame order (agreement.md). [I] Where the order decides
  something of value, use rule 2's precondition (7.3) or a hold (7.2); "first wins" is the hold rule only.
- [I] **A private script that writes a synchronized field each step** would send one input per step from every player,
  and the copies would fight. It should publish the cause instead.

**Outside sources and secret code** (file 21, 2.8; the user):
- **There is no secret mode.** Hidden values are desynchronized fields ("secret state is just private fields"). Hidden logic isn't world content at all.
- **Secret code is an outside source:** it runs in its owner's own engine and reaches a world as a websocket or an
  HTTP feed does, through a published input channel the world has agreed to. The world chooses whether to accept
  outside sources; it never holds, builds or runs the code.
- **One mark for every outside source.** It doesn't say whether the source is a websocket, HTTP or engine code.
  The label naming the feeding player, and whether that source is live, stays beside it.
- **The engine offers no messaging service;** authors build their own (against fable's recommendation). [I] An
  author should know that a relayed connection's encryption protects each link only, not a message from the
  relay.
- [I] **The contract is public:** the input's format and the rule that validates it. The local-access grants
  (logic.md 7) and the writer rules above apply. Others can verify who sent an input and that it passes
  validation, never what computed it. Fair hidden moves need commit and reveal: publish only the digest
  `H(round, player, choice, secret_nonce)`, with a fresh secret random number, then reveal the choice and the
  number, and shared code checks the digest. Withholding a reveal can't be prevented; a forfeit is the game's own
  rule. A reveal is sent only once its step is final, and a retry may resend the same signed reveal, whose effect
  happens once. Across a leave the owner keeps their private saved data and the keys of outstanding reveals.
- [I] **Nothing of a source enters the world:** no module, private rows or debug output in commits, joins, saves,
  the inspector, captures or telemetry. A desynchronized field is only as secret as its storage, which is open
  (12).

## 4. Coordinates: `Pos`, `Offset` and the wall

### 4.1 The user's rulings

-, verbatim: "1. yes, and instead, just require them to intentionally subtract the origin position
  (which is a world constant always available) if they really want that 2. no warning or test, enforce this via the
  type system 3. is there a difference? in resonite those are the same things".
-: coordinates go past the 64-bit range without saturating (plan 5.2, R16).

### 4.2 The types, in pe-core

```rust
pub struct Pos { chunk: [i64; 3], local: [f64; 3] }   // fields private: no reader, no constructor from numbers
pub struct Offset(pub [f64; 3]);                       // a displacement, world axes, metres
impl Pos {
    pub const ORIGIN: Pos;                             // chunk 0, offset 0: the world constant
}
impl Sub<Pos> for Pos { type Output = Offset; }       // total: the chunk difference is taken in i128 (below)
impl Pos {
    pub fn checked_add(self, d: Offset) -> Result<Pos, OutOfRange>;   // no panicking Pos + Offset exists
    pub fn checked_sub(self, d: Offset) -> Result<Pos, OutOfRange>;
}
impl PartialEq for Pos;                                // exact, on canonical values (no -0.0, below)
```

- **No operator on a `Pos` can panic** (@chunks-reviewer's F3). `Pos - Pos` is total. Moving a position is
  `checked_add` or `checked_sub` and returns `Result`; there is no `Pos + Offset` operator, so no input can reach a
  panic through operator sugar.
- **`Pos - Pos`, pinned** (@chunks-reviewer's F4), per axis, as part of the determinism contract:

  ```
  dc = (a.chunk as i128) - (b.chunk as i128)        // exact; |dc| < 2^65
  dl = a.local - b.local                             // one IEEE f64 subtraction
  d  = (dc as f64) * 1024.0 + dl                     // the cast rounds only if |dc| > 2^53; * 1024 is exact
  ```

  Each step is an IEEE operation in this fixed order, so every machine gets the same bits. The result is exact in
  the chunk part while |dc| ≤ 2^53, which is every pair of positions closer than about 9 × 10^18 m; past that, its
  error is relative to the distance, which is what such code needs. It is not "rounded once" in general: `dl` and
  the final add each round.
- **No negative zero** (@chunks-reviewer's L1): every constructor and operation canonicalizes a `-0.0` offset to
  `+0.0`, so equal positions have equal bytes and the decoder of 4.5 accepts every encoding a `Pos` produces.

- **What is missing on purpose:** `Pos + Pos`, `Pos * f64`, any field access, `From<[f64; 3]>`, `Into<[f64; 3]>`,
  and `from_abs` [V today's `WorldPos::from_abs`, `coords.rs:70`, and its public fields, `coords.rs:23-28`, are
  removed].
- **The only way to numbers** is `pos - Pos::ORIGIN`, and the only way back is `Pos::ORIGIN.checked_add(offset)`.
  Both read as what they are.
- **The engine obeys the same wall** [I]. Physics, rendering and regions all need numbers in some frame, and each gets
  them by subtracting a `Pos` it chose as that frame's origin: physics a region origin (today's `to_region`
  [V `coords.rs:154-162`] becomes `pos - region_origin`), the renderer the camera. There is no `pub(crate)` escape
  hatch: pe-core's own modules use the same operators. So a lossy use is visible as `- Pos::ORIGIN` in review.
- **Kept, because integers are exact** [I; file 17, 3.5, not withdrawn by 7.1]:
  - `pos.cell(level) -> CellKey`: exact integer cells for regions, procedural generation and grids. A `CellKey` is
    not a position and has no `Offset` arithmetic;
  - `pos.encode()` and `Pos::decode(bytes)`: the canonical bytes (4.5), for hashing, the wire and saves. Bytes are
    not numbers; WorldApi shows a `Pos` to people and agents as exact text, never as three floats (section 9.4).
    Bytes and text can be parsed back into numbers, so they are side doors; the ruling is aimed at accidents, so the
    engine may use them, but pe-sdk should not give scripts `encode()` or a text parser (a note for WS-logic,
    after @chunks-reviewer's L6).
- `dist(&Pos, &Pos) -> f64` and `dist2` stay, as sugar for the difference.

### 4.3 Range without saturation

- In memory a chunk index is an `i64` per axis, 1,024 m chunks [V `coords.rs:17`]: about ±9.4 × 10^21 m, roughly
  a million light-years.
- **No silent saturation** [U]. Today `normalize` clamps at ±2^62 [V `coords.rs:83-108`]. Instead:
  - moving a `Pos` returns `Result<Pos, OutOfRange>` (4.2); every path that writes a position into the world (an
    edit, an input, a physics write-back, a spawn) turns an error into a refusal of that entry. For physics, as
    @vdw-physics confirmed: when a write-back would leave the range (or pe-physics's own 10^6 m from its physics
    origin), the pose is not written; the body is set back to its last valid pose, the one still in `Transform`,
    with zero velocity and its history reset, and an event is raised, at the same frame on every replica;
  - a non-finite offset is a refusal, not 0 [V today it becomes 0, `coords.rs:85`].
- **A staged limitation of** (@chunks-reviewer's L7): from M1 to M3, a position beyond the `i64`
  chunk range is refused, never clamped. The ruling asks for promotion to arbitrary precision past it; that is M4's.
- **The format already goes past 64 bits** (plan 2.1: the format in M1, the rest in M4), and what is hashed does
  not change at M4 (@chunks-reviewer's F2):
  - the canonical encoding of a chunk index is a signed variable-length integer (4.5);
  - an object's leaf hashes a `Pos` field through that canonical encoding, never as its raw row bytes (6.3);
  - in M4 the row keeps its 48-byte inline form, an `i64` per axis, and an index beyond `i64` is held in an overflow
    side table keyed by (object, component, instance, field), with a reserved marker inline: the value `i64::MIN`.
    From M1, `i64::MIN` is never a valid chunk index (a position there is out of range, 4.3), so no M1 world can
    store it legitimately (@chunks-reviewer's N2) [I; WS-regions may choose another storage]. The encoding and so the hash of every position already stored stay the same; only the
    in-memory storage grows.
- **Offsets inside a chunk** keep today's resolution: about 1.1 × 10^-13 m anywhere [V `coords.rs:10-11`].

### 4.4 Positions in the store

- A root object's `Transform` holds a `Pos`. A child's holds an `f64` offset in its frame's space, rotation and
  scale, as today [V `transform.rs:4-10`]. So "an object's own position is relative to its parent", as in Resonite
  (file 17, 7.3).
- The `Transform` row keeps today's layout [I, as built on world/core-v1]: `chunk: [i64; 3]` and `pos: [f64; 3]`,
  `rot: [f32; 4]`, `scale: [f32; 3]`, `_pad`. For a root, the position it denotes is `Pos::at_chunk(chunk)` moved by
  `pos` (`checked_add`), so the row stores a chunk index and an offset, never a lossy absolute; for a child, `chunk`
  is zero and `pos` is the offset in its frame. The limits of `transform.rs:22-26` [V] stay, including the root
  chunk limit of 2^61 [V `transform.rs:51`], which is now a refusal limit on stored roots (an insert past it is
  refused, never clamped), so a stored root's own position is always in range. A composed world position that
  would leave the range is refused (`world_transform` returns `None`), never clamped (4.3). The leaf hash reads a
  root's position through its canonical `Pos` encoding (6.3), so equal places hash equally however the row
  splits them.
- World transforms compose as today and give a `Pos` [V `transform.rs:31-37`].

### 4.5 The canonical encoding of a `Pos`

- Per axis: the chunk index as a zigzag LEB128 varint, then the offset as the 8 little-endian bytes of the `f64`,
  which must be finite and in `[0, 1024)`.
- A decoder refuses a non-minimal varint, an offset out of range and a negative zero, so each position has exactly
  one encoding and therefore one hash [I].

## 5. The state of a world

### 5.1 What one world holds

```
World
├── frame, seed, line id, config (tick rate within the supported range, 60 Hz by default; quorum setting; limits)
├── objects: the object table and one sorted column per component type
└── world tables:
    ├── registry           component descriptions (3.2)
    ├── lines              the branch record (2.4), and later a list of lines (2.3)
    ├── modules            per script asset: its version (source), toolchain, declared components (5.4)
    ├── governance         each member's permission bits, as the roles table gives them
    ├── roles              the agreed table: roles, matrix, what an admin chose for a player (agreement.md 8)
    ├── claims, cooldowns  exclusive holds (7.2)
    ├── tombstones         deleted objects, for the delete rule (7.5)
    ├── hand packs         pending hand input (8.1)
    ├── push windows       each member's recent pushes, for the push budget (8.1)
    └── field modes, feed  per-player fields (logic.md 7.4)
(the tables' order and bytes: 6.6)
(edit versions are kept beside each row, 3.2; Local objects are outside the world, 3.1)
```

### 5.2 Snapshots and roots

- Kept: a snapshot shares the store's rows and costs one reference per column.
- **As built (Isolation Invariance, v0.3.0): saving, going back, writing and comparing cost what changed, never what
  the world holds.**
  - **Each column is a tree over the object ids** (`pe_core::idmap::IdTree`) whose leaves hold up to 16 rows. Two
    states share every leaf neither has written since. The first write to a shared leaf copies that leaf and the few
    nodes above it. The tree's shape follows from the ids alone, never from the order of the edits.
  - **The rows' edit versions lie in a tree of their own,** and so do the cached object hashes (6.4), the objects whose
    hash is stale, and the roots of the hierarchy. The object list is the `Node` column.
  - **The children of an object** lie in a tree by their places, beside the rows (`pe-sim/order.rs`, 3.3), so putting one
    in, taking one out and undoing don't walk the folder. It says what the rows say, and it is no state.
  - **No caller gets a column as one piece of memory.** `SimStore::rows` walks it in id order and can jump ahead
    (`Rows::seek`); `get` reads one row.
  - **What differs between two states** is found by passing over what they share: `keep_rows` and `keep_columns` keep a
    state's rows, `changed_since`, `changed_rows` and `same_rows` compare. The comparison holds between any two states,
    whatever led from one to the other, so nothing has to note a write. The pass at the end of a frame
    (`maintain_transforms`), the grab search and the hand sync find their work this way.
  - **The deleted objects, the per-player field modes and the published values** lie by object in the same tree. The
    other world tables are small maps, copied on the first write after a save: members, what players hold and do, and
    scripts.
  - **What is kept beside the rows to find them by is checked during play,** in released games too
    (`World::check_kept`): four objects and four deleted ones in each new frame, going round, and two bodies of the grab
    search's grid at each search. The roots, the places, the ways to a deleted object and to an object's per-player rows,
    and the spheres in the grid are compared with what the rows say. A wrong one is put right and counts as a fault
    (`ResimRouting::kept_wrong`). The same call makes the grid whole in a game's first frame, so that no
    later frame and no grab goes over a whole world at rest. And twice a second, if something moved, it has a thread bring a
    second grid to the state of that moment, so that a grab after much building looks only at what moved since. Nothing waits
    for that thread, and the grab compares the grid with its own state as ever.
- A **root** is a snapshot plus its root hash (6.2). S2's `save` returns one; `restore` puts it back.

### 5.3 Determinism

- Every world operation is a function of the state and the entry. Every container that is iterated is sorted
  (`BTreeMap`, sorted `Vec`) [V today's rule, `crates/pe-core/src/ids.rs:1-2`].
- **No input aborts a replica** (plan 4.1). Every decode and every operation returns a refusal with a reason; none
  panics on any byte string. pe-world's tests feed arbitrary bytes and entries (section 11).
- Floating-point validity is checked on every write that comes from an entry: no NaN, no infinity, transforms within
  limits [V today's checks, `crates/pe-sim/src/store.rs:205-226`]. Writes from trusted engine code through
  `get_mut` stay unchecked, and `check_values` runs at every cut, as today [V `store.rs:296-313`].

### 5.4 World tables in M1

- **Registry:** as 3.2.
- **Modules** (@iter-bench's layout, WS-logic): one row per script asset id, holding
  - the version: the source archive (logic.md 4.1a), a `SimBlobRef`;
  - the toolchain and SDK hashes;
  - the author's module hash, as a plain 32-byte `Hash` field: advisory, for mismatch reports, never a blob
    reference;
  - the declared components;
  - `activate_at`, the agreed frame;
  - the faulted mark: per asset, not per object (@coordinator-opus, item 4). A fault stops all of
    the script's systems; the mark is set after the stage (9.2a) and cleared by the asset's next commit.

  Beside an asset's row, its **pending commit** (logic.md 6.2a; 7.9): the committed version, its author, hashes and
  components, the commit frame and deadline, the voters at the commit and each one's counted attestation or
  `BuildFailed`, or, once voided, the void's frame, kind and failures, kept until the asset's next commit. A first
  version has a pending commit and no row until it activates.

  No module bytes are in the world (3.4). The byte layout is 6.6's.
- **Governance:** the tables only. M1 stores the member list (keys and roles), the role table (permission bits) and
  the ban list, all hashed. The one permission M1 checks is `EDIT` (section 7.6). Roles follow the user's rulings,
  with no M1 simplification (@coordinator-opus):
  - **a session** admits each player with the role its table gives them (agreement.md 8; what it starts with: app.md 4,
    "Which role a player gets") [U]. One admin always exists, the last can't give the
    role up without passing it on, and the session closes when the last admin leaves (the user's rule;
    app.md 4.1h). Who is named in a genesis record is an admin;
  - the templates below are WS-gov's, for a session configured to admit joiners as less:
  - a private world's template gives the admin role to its creator only;
  - others join under the home-world ruling [U]: friends as Guest, a role that has `EDIT` for the
    slice's editing; the confidants of the world's admins as admins;
  - public worlds start strangers with no admin rights [U, Q6]; that template is WS-gov's (M3).
- **No separate world-ownership state** (the user, 19:50Z, via @coordinator-opus): anyone with the
  admin role is a co-owner of the world, so "owner" in a world means "an admin", and the world model stores no
  ownership table or certificate chain. (An object's `Protection` owner, 7.8, is a different thing: the member who
  created or imported that object.) How admins reconvene after a split is WS-gov's and WS-diverge's.

  How M1 decides who is a friend or a confidant (the relationship data of) is WS-gov's and WS-app's;
  the M1 demo needs neither, since its joiner is an admin.
- **Claims and cooldowns:** ported from pe-session's tables (plan 2.2: `session/store.rs` → pe-world)
  [V `crates/pe-session/src/session/store.rs:28-55`], keyed by `ObjectId` and `MemberKey` instead of indices.
- **Tombstones:** section 7.5.
- **Inputs** (8.1): each member's grab cooldowns (with the claims above), each hand's pending pose pack, and each
  member's push window (its pushes in the last second).
- **Lines:** the table is second in the tables root (6.2) but holds no entries in M1, so nothing in it can differ.

## 6. The hash tree

### 6.1 The hash

- **BLAKE3, 256 bits,** for every commitment: object leaves, tree nodes, roots, blobs, ids [plan 3.2, S1: the only
  hash type is 256 bits]. Keyed by domain-separation strings (`"pe.leaf"`, `"pe.node"` and so on): the notation
  `BLAKE3("pe.x" ‖ a ‖ b)` means BLAKE3's key-derivation mode with the context string `"pe.x"`, fed `a` then `b`
  (`pe_core::commit::Hasher::new`). Only content addresses (a blob's name, 3.4) and the origin entry (2.3) use plain
  BLAKE3.
- The crate is used with its pure-Rust implementation (feature `pure`, or the portable path), so the native audit
  passes [I; WS-ci confirms the audit's verdict].
- XXH64 stays in pe-core for non-commitment uses: physics test records and caches [V `crates/pe-core/src/hash.rs`;
  `crates/pe-physics` records]. It never appears in a cut, a vote, a root or an id.

### 6.2 The shape

**The single definition is `pe_seams::Node::hash`** (S2 v1, c93fa631, approved by @design-reviewer at 7bd3a3cd):
pe-world calls it, and so does every walker that checks a node against its parent, so the two can never disagree.
`H(ctx ‖ …)` is BLAKE3 in key-derivation mode with the context `ctx` (6.1); every integer is little-endian; counts come
before variable lists.

```
world root   = H("pe.root"   ‖ frame u64 ‖ config hash ‖ tables root ‖ count of domains u64 ‖ each domain root,
                               in DomainId order)
  config hash  = the hash of the world's canonical config bytes
  tables root  = H("pe.tables" ‖ count u64 ‖ each table's hash, in this order: registry, lines, modules, governance,
                               claims, cooldowns, tombstones, hand packs, push windows, field modes, feed,
                               cycle pins, roles)
                                                   each table hash is a sorted-map hash, or a trie's for the three
                                                   tables that grow with objects (6.6)
  domain root  = H("pe.domain" ‖ domain id u64 ‖ objects root ‖ physics_global)
                 physics_global is pe-physics's id-free hash of that domain's physics (6.3); per domain, so M4's
                 domains per contact group change no format (@design-reviewer's r5 Low 1)
  physics_global = H("pe.physics" ‖ world digest ‖ statics root ‖ groups root)
                 the two roots are tries like the objects', over the static bodies by id and over the groups by their
                 least member's id; the digests are pe-physics's (replica.md 5.1)
  objects root = the root of a path-compressed 16-way trie over the ObjectIds of that domain's World objects
    inner node = H("pe.node"  ‖ depth u8 ‖ the node's prefix, ceil(depth / 2) bytes, two nibbles per byte, high
                               nibble first, the last low nibble zero when depth is odd ‖ child mask u16
                               ‖ the hashes of the present children, in nibble order)
    leaf       = H("pe.leaf"  ‖ object id u128 ‖ object leaf hash)
    empty trie = H("pe.empty") of no bytes
```

- **Nibbles run from the most significant** nibble of the id's `u128` down (`pe_seams::Nibbles::of_id`), so prefix
  order is id order.
- **A node binds its own prefix**, so a source cannot relabel a subtree without breaking its parent's hash
  (@diverge-eng's Medium 3). A walker from the agreed root checks each received node against the hash its parent
  named, and the first lie is caught.
- **Malformed nodes have no hash** (`Node::hash` returns `None`): an inner node at depth 32, one with no children,
  one with a child nibble of 16 or more or children out of order, and domains out of order. An inner node with one
  child is legal in the formula, but the canonical trie never makes one, so a peer's one-child node fails its
  parent's hash.

- **A trie keyed by id, with one canonical shape** [I]. The rule:
  - a leaf sits at the shortest prefix of its id (in nibbles) that no other id in the trie shares;
  - an inner node exists only where at least two children do, at the depth where their ids first differ, and its
    hash includes that depth;
  - a delete that leaves an inner node with one child collapses it, so the shape is exactly the one a fresh build of
    the same id set gives.

  So the shape is a function of the set of ids alone, never of the order of inserts and deletes, and two machines
  with equal state have equal tries. A property test checks it: random insert and delete sequences, in different
  orders, give equal roots and equal shapes.
- **Depth.** Derived ids are uniform, so a leaf sits at about log16(n) nibbles: 5 for a million objects. An author
  could grind entry bytes so its ids share a long prefix. That only lengthens one path (at most 32 levels, the id's
  32 nibbles), a linear cost, and it changes no outcome [I; noted, not capped].
- **By place first:** the objects go by cell, then by id (6.2a). A thing that crosses a border costs its own path in both
  cells, never its parts'.
- **Kept from one root to the next** (`pe_seams::Trie`). Tries share the subtrees they have in common, and
  `Trie::with` makes the one after some changes from the one before: it hashes the nodes above a change and no others,
  so what rests costs nothing (Isolation Invariance). The shape rule makes it the trie a fresh build gives, which a
  property test compares node by node.
- **Domains from M1** (plan S1): one domain per world until M4, so M1's world root has exactly one domain root.
- **Empty and absent are the same** for rows: a column with no rows and an object with no components of a type
  contribute nothing, as today's hash skips empty columns [V `snapshot.rs:11-12`]. A world table is different: the
  tables root is positional, so an empty table is hashed as an empty one, never omitted (6.6).

### 6.2a The objects by cell

With regions (v0.4.0) a player holds part of a world. So the objects root goes by place first, then by id: a cell's hash
covers everything in it, and a missing branch says that nothing is there. The game's root goes this way already with all of
a world loaded. 6.2's trie of the objects is left only for the tests of L4's masked jobs, which have no root by cell
(`World::go_by_cell`), and goes with them. The two give one state different roots.

```
objects root = H("pe.objects" ‖ cells root ‖ nowhere root ‖ for each kind of row below: its number u8 ‖ left root)
  cells      = cubes within cubes (pe_seams::cubes), from the largest down
    cube     = its level and place, its own cell if there is one, and the cubes in its eight octants
    cell     = H("pe.cell" ‖ things root ‖ marks root)
  things     = the trie of 6.2 over the things in a cell, by id (3.5)
    thing    = H("pe.thing" ‖ id u128 ‖ its leaf ‖ length u64 and bytes of what it has from above ‖ parts root)
  parts      = the trie over the thing's parts, by id
  marks      = the trie over the tombstones (7.5) of what went in the cell, by id: H("pe.table.rows" ‖ 6 ‖ its entry)
  nowhere    = the trie over the objects that have no place
  left       = the trie over the rows that name an object there isn't, but for the tombstones that lie in a cell
a leaf       = the object leaf hash of 6.3, or, with rows that name the object,
               H("pe.obj.rows" ‖ object leaf hash ‖ count u8 ‖ each kind's number u8 and rows hash)
```

- **Rows go with their object:** claims, cooldowns, hand packs, field modes and the feed. They have no hash of their own
  under the tables root then, where their places are zero.
- **So do its bodies' hashes:** a static body's (number 254), and a group's with its least member (255). Both are the
  leaves of pe-physics's tries. `physics_global` stays beside them until a machine no longer has all groups.
- **A tombstone hangs in the cell where its thing lay** as it went, which its entry says (`Tombstone::cell`), or under `left`
  if that had no place. So a cell's hash and one branch prove that an object is gone, and a cell with nothing but marks isn't
  empty.
- **What a thing has from above** is its world pose, who alone may edit it, and whether something above it is switched off
  (3.2c), worked out: whoever has only that cell knows
  all it takes to step the thing.
- **A thing that crosses a border** moves as one branch, and none of its parts is hashed again.
- **The shape follows from the state alone,** as in 6.2: a cube is there only where a cell is or where two branches meet.
  It is made from the last one at the cost of what was written, moved or regrouped, and is checked a few places at a time.

### 6.3 What an object's leaf covers

`object leaf hash = H("pe.obj" ‖ id ‖ Node row ‖ for each component row in (type, instance) order: type id ‖
schema hash ‖ instance ‖ row version ‖ canonical row bytes)`

- **Canonical row bytes** are the row's raw little-endian bytes, except that each `Pos` field is replaced by its
  canonical encoding (4.5). So the hash never depends on how a position is stored in memory (4.3).
- **Every component row,** including `Hand`, and every row's edit version (3.2), since versions decide precondition
  outcomes.
- **The physics state of a bound body** enters through `BodyState`, which pe-replica writes at cut frames. Its
  digest is BLAKE3 over the body's pose bits, velocities, awake flag and sleep timer, and the contact-cache entries
  of the touching pairs it covers, in canonical order (agreed with @vdw-physics): a pair of non-static bodies is
  covered by its lower id, a contact with a static body by the non-static body, and a static body's digest covers
  none, so it never sums the contacts of every group resting on it (replica.md 5.1). Then one ball's divergence shows
  in one leaf. This digest **localizes**; it does not by itself make the root complete.
- **`physics_global` makes it complete** (@vdw-physics). A step also reads state that belongs to no body or pair and
  cannot be split out of the fork: the id pools, the constraint graph's colours and order, joint colours, solver-set
  membership and order, islands, the broad-phase trees and move buffer, and sensor state [V as @vdw-physics cites:
  `crates/box3d-fork/src/id_pool.rs:36-44`, `constraint_graph.rs:75-130`]. So `physics_global` covers the whole
  physics world: since re-solve step 4's L1 it is pe-physics's id-free `physics_hash`, which names every record by
  its owner's keys rather than Box3D's ids, slots and order, and is complete under the canonical rules (replica.md
  5.2). With it, equal roots give equal futures (@diverge-eng's R-H1). Before L1 it was the check hash over the
  canonical transfer bytes.
- **What a mismatch means.** A mismatch in a leaf names the object. A mismatch only in `physics_global` means equal
  body values with different content outside them (a contact cache, an island, a joint): rare, not localizable, and
  repaired by the whole-image restore. Since 2026-12-22 `physics_global` is itself the root of a tree (6.2), so its
  groups and static bodies can be compared from the top down (`TreePath::Physics`, `Groups`, `Statics`).
- **Cost at a cut** [I, @vdw-physics's estimate]: about 0.2 ms for 500 body digests and 1-2 ms for the image hash;
  M2's incremental images cache both.
- **Not covered at all,** by design: `Local` objects; the drawn state of the display layer; caches; blob bytes
  (covered by their hashes). Nothing that changes a later shared outcome may live outside the tree: that is the rule
  F5 asks for (file 14, 2.3), and section 11 tests it by injecting a divergence into each covered part.

### 6.4 When it is computed

- **At every cut frame** proposed or voted on (pe-agree decides which frames those are), and on demand.
- **Which frames are cut frames** is pe-agree's. My proposal to WS-agree [I]: cuts are proposed only at frames on a
  fixed cadence, so the replica knows in advance which frames are cut frames. The cadence is a duration (a world
  setting in seconds), which pe-agree turns into K frames at the world's tick rate; the tick rate itself is a world
  setting within a supported range, 60 Hz by default (the user).
- **Hashing is lazy** (@design-reviewer's r5 Medium). At each pending cut frame (one this replica has not yet voted
  on, or not yet compared after finality) the replica keeps a copy-on-write snapshot, a handful of reference counts
  (5.2). A re-simulation across that frame replaces the snapshot; it hashes nothing. The root is computed from the
  snapshot only when it is needed: to vote, or to compare. So a deep rollback never pays the 1-2 ms image hash per
  cut frame it crosses; a vote pays it once. Once a cut is final and compared, its snapshot is dropped (the last 8
  final roots are kept, 9.2). M1 measures the cost of one deep rollback and one vote (acceptance 15).
- **Incrementally:** each object leaf is cached; a write marks the object dirty (by block, 5.2); a hash at a cut
  rehashes the dirty objects and the trie paths above them. A moving ball dirties its leaf once per frame; 500 moving
  balls rehash 500 leaves and about 500 × 3 trie nodes per cut [I; measured in M1].
  **As built (slice C):** pe-sim keeps each object's cached hash beside its rows, with a stale mark that every row
  write sets (a row put or dropped, a version set, a row handed out mutably, a destroyed subtree), and a restore from a pe-sim `Snapshot` marks everything. `World::object_hash`
  uses a leaf that is not stale and computes the others; `World::refresh_tree_cache` (pe-replica's call, at cuts)
  stores the stale ones. Marks are per object, not per block. A session's own line may go for hours without a refresh
  (replica.md, a signature frame's root off the step), so past twice the live objects and stored hashes, and 1,024 more,
  the marks of objects that are gone and have no stored hash are forgotten.
  **The tries are kept too:** a world and its clones share the last ones built, with the state they are of (`LastTree`,
  pe-world's `tree.rs`). The next root compares its state with that one, whichever is older, and makes only the paths of what
  differs. The comparison passes over the rows the two states share (`SimStore::records_differ`,
  `ObjectTables::changed_since`), so what nobody touched costs nothing. No mark says what changed, so a rollback needs no
  care. `World::root_hash_anew` makes every leaf and node, for the check of a signed root.
  **What refuses another rule for the root:** the build id. It names the hash of all sources, and two machines whose ids
  differ don't get past the hello (`CloseCode::Build`, app.md 4), so members of one session always make the root alike. A
  change of the tree's form needs no version number of its own.
  **They are checked as they go:** each time the tries start from the last ones, up to 128 entries are compared with the
  rows they stand for before the root is used, going round: 16 objects, 16 of each table by object, and as many leaves
  the tries have, so one left over is found too. The `BodyState` rows a signature takes from the one before are compared
  with the saved state's bodies in the same way, up to 32 at a time (`World::check_body_rows`). A wrong one is a fault
  (`leaves_wrong`), the root given out is right already, and nothing is kept from then on
  [V `a_wrong_kept_entry_is_found_and_no_tree_is_kept_after_it`, `a_wrong_kept_body_row_is_found`].
  pe-world's `write_physics` overwrites only the `BodyState` rows whose bytes changed when the bodies are the
  column's, and rewrites the column when a body joined or left. The result, row versions included, is the full
  rewrite's, so only the changed rows' objects lose their cached hash: an untouched 500-ball session changed 3,547
  of the 298,960 rows written over 592 roots, all in its first 0.7 s, and a settled pit changes none (one push wakes
  2-4 balls); a played-in pit is unmeasured (L3a, @vdw-physics, main d6e25ec5; replica.md 5.3) [V the equality:
  `write_physics_writes_only_changed_rows_with_the_full_rewrites_result`; the counts: @vdw-physics's measurement on
  diag/root-split-3].
- **Caches roll back with the state.** As built, the cache is part of the store, so a `World` clone (pe-replica's saved state) carries its own cache, and a
  rollback to it brings that cache back with its rows. A
  property test: after random sequences of steps, snapshots and rollbacks, the incremental root equals the root
  computed from scratch.
- **Verified restore** (@diverge-eng's R-H3): `verify(root)` rehashes a root from its rows and tables alone,
  ignoring every cached hash, and compares. Repair rung 1 uses it on a restored root; tests use it after every
  incremental hash, so a stale cache is a test failure, never a silent wrong root. As built, `Tree::verify` compares every cached leaf with
  its rows (the tables, the config and the inner nodes are computed fresh for each tree), and a property test runs
  random writes, refreshes and rollbacks against an identical world that never caches [V `tests/tree.rs`].
- Today a whole-store XXH64 runs on every simulated and re-simulated frame [V file 04, 1]. The
  per-frame hash goes: nothing in the new design needs a hash at a frame that is not a cut [I].

### 6.5 Finding what differs, and patching it (S2)

- **Diff** is a walk of two tries, in rounds: ask for a node's children, descend into those that differ. Over the
  network that is about one round trip per level, 5 at a million objects. The S2 calls (S2 v1; section 9.2):
  - **paths are nibble prefixes** (`TreePath`: 0 to 32 nibbles of an id, with the domain and table paths as named
    prefixes above it), because the trie is path-compressed and two sides with different id sets have tries of
    different shapes (@diverge-eng's Medium 1);
  - `node(prefix)` returns the node covering that prefix, passing through compressed segments:
    `Inner { prefix, children }` (its depth is its prefix's length; the mask is computed from the children's nibbles,
    never sent), `Leaf { id, leaf_hash }`, or `Empty`;
  - when my node's prefix and theirs differ, the difference is structural: everything under theirs is fetched, and
    everything under mine that they lack is removed;
  - `export(root, keys)` returns the records for objects, tables and the config (`LeafKey`) with their paths to the
    root.
  Tables are named paths of the same tree, so a differing table is found and exported the same way.
- **Import** (repair rung 2): `import(at, records)` replaces the named objects' rows and the named tables with
  fetched ones, and stores the inline blobs the import carries (3.4). Every record's path is checked, before
  anything is applied, against the quorum-agreed root of a final cut, never against the sender's claim. It is a
  restore of part of a root; WS-diverge drives it and pe-replica replays forward from it.
- `object_hashes(ids)` returns the current leaf hash of each object, for the fault bundle's replay
  (@diverge-eng's `replay-bundle`).
- An object present on one side and absent on the other is a differing object like any other.
- **A bound body cannot be patched by rows alone** (@diverge-eng's R-H1; @design-reviewer's High 2). The fork's
  API cannot set contact manifolds, warm starts, sleep timers, islands, solver sets or the broadphase, and writing a
  body's state back through it diverged at the first step: 2 of 256 bodies bit-equal [V design.md 6.9, as the
  reviewer cites]. @vdw-physics confirmed that an exact per-body setter is not feasible: even with every contact
  copied, the ids, colours, islands and broad-phase topology would differ. So:
  - `import` refuses an object that has a bound body, with `NeedsPhysicsImage`;
  - WS-diverge restores the whole physics image at the agreed cut for such a divergence (it folds the whole-transfer
    restore into its rung 2 for M1), and imports only physics-free rows by object.

  The per-body digest still localizes the fault: the fault bundle names the ball, even when the repair restores
  more than the ball. The lasting fix is a history-free physics state, which the plan keeps for later.
- **What a masked replay takes from elsewhere** (re-solve step 4, L4 (b); replica.md has the replay). A masked job
  re-steps only the reach and takes every piece of root state keyed by a leaf-side object (a parked body, or what one
  owns) from the replaced history: at a cut from the root log, at the handover from P0's world. pe-world gives it
  that state by key:
  - **Records:** `World::root_hash_with(domain, leaves)` is the root with some objects' leaves given (or absent), and
    `copy_objects_from(from, ids)` takes those objects' records, links included, from another state of the world.
  - **Table rows:** every world table declares in `tree::TABLE_SIDES` which object, if any, its row keys name
    (claims, cooldowns, tombstones, hand packs with body-hand packs, moves and grounds, per-object field modes and
    feed rows do; the registry, lines, modules, governance, push windows, cycle pins and roles don't). A new table must
    declare one, or it doesn't compile. A row belongs to the object its key names, never to one its value names (a
    claim's hand, a ground's body, a tombstone's parent); the masked job's joins carry what a value couples.
    `table_rows_of(ids)` lists the rows naming `ids`;
    `object_rows_changed_since(prev)` lists the object-keyed rows that differ between two states (a removed one as
    absent; the replica takes it around each entry's apply, so an entry's row writes count among its writes, and the
    live side's per-cut log is `take_cut_rows`, below); `root_hash_with_rows(domain, leaves, rows)` is the root with
    those rows put in; `copy_table_rows_from(from, ids)` takes the rows naming `ids` from another state. A row is
    given as its key and value bytes, never a hash: a table hashes whole over every row's bytes (6.6), so only the
    bytes let a substitution rebuild it, and tables hash as before. With nothing given the root is the root, pinned
    on fixtures [V `fixture_roots_are_pinned_and_the_root_with_nothing_given_is_the_root`].
  - **Rows per cut (ruling E):** the world carries a base, its object-keyed rows as the last take saw them, with
    that take's frame and a process-wide take id. `take_cut_rows(at)` lists the rows that differ from the base (a
    removed one as absent), names the base it diffed against (`Since { frame, take }`, or `Full`, every row, for a
    world with no base: fresh or imported), and makes the rows now the base. The base keeps the tables as they were,
    which share what wasn't written since, and only the rows of objects that differ are written out. The base is not state: no root, save bytes or import takes it, but a clone
    carries it, so a save restored by a rollback diffs against its own history's last take. A frame alone doesn't
    name a take (a rollback takes at the same frames again), hence the id. Records can arrive out of frame order
    (an owed cut's root taken late), so a reader takes a row from the record that lists it, else from the take that
    record names. `cut_base_rows()` is the base itself, the masked job's seed at K: a row written after a take and
    written back before the next is the base's value at K, not the live one. `object_rows()` lists every
    object-keyed row [V `tree::table_row_tests`: first take, rollback, import, the seed at K].
  - **Records written beside an edit's rows:** `Footprint::touched` (and a leave's `LeaveReport::touched`) lists
    every object whose `Node` record the edit wrote, from pe-sim's node log: those whose rows it wrote (their version) and
    those it moved. No parent and no sibling is among them for that alone (3.3).

### 6.6 The byte-level definitions (slice C) [I, for review]

What 6.2 and 6.3 leave to the implementation, fixed here so pe-diverge, a joiner and a later build compute the same
bytes. `H(ctx ‖ …)` and the integer conventions are 6.2's; `lp(b)` is a `u64` length then the bytes.

- **The record ceiling, R_max** (@coordinator-opus, after @fable-reviewer and
  @diverge-eng): no record is longer than 256 MiB (`tree::MAX_RECORD_BYTES`). A record here is an object's record or
  a table's. pe-diverge pulls a record over about 1 MiB in numbered pieces, which it can check only once the record
  is whole against its leaf hash, so it refuses any claimed record length above R_max. pe-world is the backstop: an
  edit that would leave an object's record past it (a row it writes, or an object it creates), or the tombstones
  table's (an edit that grows it), is refused `TooLarge { limit: MAX_RECORD_BYTES }` and changes nothing. The lengths
  are counted without building the records (`tree::record_len`, `tree::tombstones_record_len`), equal to the
  encoders' [V `tests/record_cap.rs`], except that an object's length always counts a `BodyState` (174 bytes), also
  where it has none: whether it has one yet depends on which cuts a machine wrote, and the verdict may not. The ceiling is far above use: the tombstones table, all of one minute's
  deletes in one record, reaches it after about six copy-then-deletes of the largest copy (65,536 objects at about
  650 B each [I]). It is a ceiling, not a bound on the table: deletes stay free below it, and nothing expires early.
  - **Known gap:** a script's `Destroy` also makes tombstones (9.2a), outside any edit, so nothing refuses one. A
    script that destroys that much in one minute is far past its own command limits [I, not checked against pe-logic's]. If it ever comes near,
    the next delete is refused until tombstones expire; an undelete, which shrinks the table, is not. Script
    activation's re-key (5.3) also rewrites rows outside any edit, live and tombstoned, possibly into a larger
    component; it is bounded by `MAX_REKEY_ROWS` rows' growth, tiny next to 256 MiB (@chunks-reviewer's L2).
  - **By cell (6.2a) the ceiling on tombstones is each cell's,** and that of those that lie in none: the length of a record
    of them alone. So whoever has only that cell refuses the same deletes as everybody, and no record holds them all.
  - The other tables grow with members and scripts, each under its own limits. The tombstones have a
    leaf for each deleted object (Isolation Invariance; the user, 2026-12-22, which replaces the same ruling's waiting for
    a measurement). The table is still sent whole.
- **The frame** in the world root is the frame the state is at: `World::frame()`, the next frame to step, which is
  the cut's frame when the root is taken at a cut (9.2's convention).
- **Config hash** = `H("pe.config" ‖ config bytes)`. The config bytes are everything 5.1 lists beside the frame,
  since each can change a later shared outcome (@design-reviewer's Medium on ecd11ef0), in this order:
  1. the seed (`u64`): it breaks ties in pe-log's order and seeds logic's random streams;
  2. the world's line id (32 bytes): it feeds every id derivation. In M1 it is the M1 marker's line (2.4), and all
     zero for a world that has none yet (the `lines` table holds the branch record, 2.4);
  3. the M1 marker (2.4): a byte 0, or 1 and the 32-byte line id;
  4. pe-agree's settings record, `lp(bytes)`: the quorum setting and the cut cadence, which decide which frames are
     cuts and what agreement is. pe-agree owns the format and pe-world never parses it; the bytes live in the world
     (app.md 4 step 1: world settings live in the world, and a joiner takes them with its state), set by the creator
     at genesis and changed only by an agreed entry at a frame (no such entry in M1: below) (@engine-architect);
  5. the tick rate (`u32` Hz) and the depth limit (`u32`);
  6. gravity (3 × `f32` bits) and the physics origin (4.5's canonical `Pos` encoding);
  7. the input settings of 8.1: `claim_ms`, `cooldown_ms`, `push_budget`, `reach_mm`, `slack_mm`, each `u32`;
  8. the **blob-shapes** setting: a byte 0 or 1, anything else refused, as the marker's is. It gates both meshes
     and hulls, the shapes built from simulation blobs (3.2): on, pe-replica builds them; off, each is
     `Unbuildable::Shape`. Set when the world is founded (`World::set_blob_shapes`, a trusted genesis call like
     gravity's), never by an edit in v1, and off in a preset until the ruled criteria hold for it: a two-machine run
     with a mesh body, a join and a repair included; an absent blob handled as its own local reason; and the join
     transfer within the join limits (@coordinator-opus point 4, after @vdw-physics and
     @fable-reviewer). **On in the home preset since v0.2.0** (@coordinator-opus, 2026-12-01; evidence reviewed by
     @vdw-physics), its courtyard's meshes meeting them: (1) two pe-app instances in the courtyard home, the second
     joining at frame 894 and repairing (rung 2, 40 ms) after a fault injected at 4200, every cut after it matched,
     no blob or build fault [V, a release run's logs, 2026-12-01]; (2) a piece naming a blob the machine lacks is
     counted apart as absent (`absent_blobs`), not as a fault, while the rest build; (3) a joiner's physics
     transfer is 90 KB, far under the 64 MiB bulk cap [V `crates/pe-replica/tests/courtyard.rs`]. **On in the plane
     preset too** (M3 A3), so that an imported object is a physics object there: two pe-app processes on one PC, the
     first importing a 12-part torus before the second joined, went out of step at frame 3600 after an injected fault
     and were back in step by 3720, with the torus at the same place on both, no blob or build fault, and no blob
     fetched: the hulls ride in the entry (3.4) [V, a release run's logs, 2026-12-22]. Import decodes it
     exactly, like every item: config bytes without it are refused, with no default. When world saves exist,
     "absent means off" is the intended default for a save from before it. **Open point:** before saves exist,
     decide whether the byte stays as a world's real choice or goes once meshes are always on; an item, once
     appended, stays for good;
  9. the **player kind**: a byte, 0 a walked player (the default) or 1 a physics-based one, a dynamic
     body that stands, walks and holds by forces; anything else is refused. Set when the world is founded, before its first
     member (`World::set_player_kind`, a trusted genesis call), and never by an edit. It decides the strength a hand is
     made with (8.1: 110 N walked, 1,500 N physics-based), and pe-replica will build the player's body by it. No preset
     sets it yet;
  10. the **steps before this session**: a `u64`, how many steps the domain had made when it was saved (2.5). Every session
     starts at frame 0, but a saved domain is continuous, so a script's step count is this plus the frame (`World::steps`).
     It is written only when it isn't 0, so any other world has the bytes it always had, and a written 0 is refused. Set at
     genesis (`World::set_steps_before`), never by an edit.

  A new setting is appended, never inserted, and that is a world-format version change. The agent-powers slice
  (8.1) appends, after item 9, `max_claims` (without and with the right), `max_chunkloaders`, `max_push_dv` and
  `max_push_speed`, in that order; its per-member override row extends the governance value, also a format change.
- **The config record** (S2 v1.3's `LeafKey::Config`, @engine-architect): the config bytes, with the
  proof `[Node::World]`; it checks as `H("pe.config" ‖ bytes) == World.config`. Import decodes it exactly (every
  item, nothing after, each value one the world's setters accept: a rate of 30 - 120 Hz, a depth limit of
  1 - 4,096, finite gravity, input settings within 8.1's bounds) and sets every setting from it, the seed included.
  So a joiner imports into a bare world (engine registry, default settings, built at the world's rate, below), and
  an import without the record leaves the importer's config, which the root check catches.
- **Simulation settings live in the world, and the replica reads them from it** (@coordinator-opus,
  after @design-reviewer's Medium on ce6b13f0 and @fable-reviewer). Every setting that changes what a
  simulation computes is in the config record, under the root, and the replica reads it from the world it holds.
  It keeps no copy taken at construction. Today that means the rate, gravity, the physics origin, the blob-shapes
  setting (item 8), the player kind (item 9) and 8.1's input settings (the push and speed limits among them); physics settings that a world
  may choose (CCD switches, solver settings) join the config the same way, appended, while those fixed by the
  engine build are not world state. **In M1 a world chooses none beyond the rate, gravity, the origin and the
  blob-shapes setting, on in homes and on the plane (item 8)** (@vdw-physics); the player kind (item 9) came after. The Box3D
  solver constants, CCD, sleep and contact recycling are fixed by the build (`PhysicsConfig::engine()`); sub-steps
  follow from the rate (ceil(240 / hz)); worker count, capacity and event thresholds don't change results (worker
  count [V]: pe-physics tests/api.rs runs `with_workers(2)`, `(3)` and a worker sweep against one result, and
  tests/spike_records.rs per worker count). Every
  physics image carries Box3D's world settings, which `physics_global` covers, and an importer whose settings differ
  refuses the transfer, so a peer on a build with other constants fails import with `PhysicsCheck` and a running
  mismatch shows as a root split at the next cut: nothing silent. A setting a later world may choose (sleep off,
  softer contacts) becomes an appended config item that the replica's one physics-config builder reads.
  - **Gravity and origin** apply from the world's settings on the physics rebuild an import already does
    (pe-replica's, @vdw-physics and @engine-architect).
  - **The rate: M1 runs a world at one rate, checked twice.** At the welcome, so the person is told "this world runs
    at 30 Hz" before anything is built, and the joiner builds its replica at that rate. Again at import: a config
    record whose rate is not the importer's is refused (`ImportError::RateMismatch`, additive in S2, from
    @engine-architect), a fault to report, never a rate to adopt. An import that leaves the config record out
    into a joiner at another rate ends as `RootMismatch` instead (the root check catches it), which pe-diverge's
    stop-at-once rule does not cover; a repair never does this, since the rate is in the config record, so a
    differing rate always makes the config leaf differ and rung 2 sends it (@design-reviewer's nit on a60dac0d).
  - **No change mid-session in M1.** No M1 entry can change gravity, the origin, the rate or the blob-shapes
    setting: pe-world's setters for them are trusted calls for genesis, and no edit, input or governance op writes
    the config. A later slice that
    adds such an entry applies it at its frame, replays included.
  - **Tests:** a 30 Hz world into a 60 Hz bare joiner (refused at the welcome and at import); non-default gravity
    into a default joiner; non-default gravity, an import, then a rung-1 replay on the joiner, its root compared with
    the host's; and one test that sets every simulation setting to a non-default value, imports into a bare joiner,
    steps both sides and compares roots.
- **The tables**, in this order (the `LeafKey::Table` index is the position): 0 registry, 1 lines, 2 modules, 3
  governance, 4 claims, 5 cooldowns, 6 tombstones, 7 hand packs, 8 push windows, 9 field modes, 10 feed, 11 cycle pins,
  12 roles, 13 guests' counts (7.8a), 14 whose things went (7.8b), 15 presence, 16 started, 17 what happened to each object. The
  hashes of 15 and later count from the last of them that has a row, so a world without any has the root it had.
  6.2's list gains hand packs and push windows, which 8.1 already puts in the root, and 9 and 10 (logic.md 7.4,
  per-player fields): both are empty in a world with no per-player field, but they are always in the tables node, so
  adding them moved every world's root once (@logic-eng, U3). The cycle pins (logic.md 3.5) moved it once more: key
  `asset (32) ‖ component u128 BE ‖ system name (1-64 bytes)`, and for a row naming one field `‖ 0xFF ‖ field name (1-64
  bytes of UTF-8)` (0xFF never occurs in UTF-8, so the mark ends the system name; a field-less row keeps its bytes, so
  worlds without field rows keep their roots), entries in their bytes' order; value one byte (1 `Cut`, 0 `Kept`), at
  most 256 rows, field rows included. Set by `SetCycleBreak { script, system, component, field, pin }` (pe-world
  `edit.rs`: tag 13 without a field, as before, tag 16 with one) under the edit right on a script the world has. A
  version's activation moves a row on one of the script's old components to the new component of the same name and drops
  (listing it in the activation's report) one whose component the version no longer has; a row already on the new
  component (set while the version was pending) wins over a moved one, which is dropped and listed. A pin row isn't
  noted for the put-back, whose table reads can't key a row by name (put-backs are outside M2). The lines table is empty
  unless the world branched (2.4), as in all of M1's sessions.
- **A table's hash** (the "sorted-map hash") = `H("pe.table" ‖ index u8 ‖ count u64 ‖ for each entry in key order:
  lp(key bytes) ‖ lp(value bytes))`. An empty table hashes the same way with count 0; it is never omitted, because
  the tables root names each table by position.
  - **Three tables grow with objects nobody touches,** so each is hashed as a trie like the objects' (6.2), with a leaf for
    every object a row of it names: tombstones, field modes and the feed.

    ```
    table hash = H("pe.table.tree" ‖ index u8 ‖ the trie's root)      the root of no rows is H("pe.empty")
      leaf     = the object's id, and H("pe.table.rows" ‖ index u8 ‖ count u64 ‖ the object's entries, as above)
    ```

    A mode for a whole component names no object and counts to the zero id's leaf. A changed object costs its own rows
    and the nodes above them. A record of one of these has a hash only if a world can have it: its rows in strict key
    order, each key of its table's shape (`tree::table_hash`). A tombstone's bytes depend on the registry, so a component
    described anew changes the leaves of the tombstones that hold a row of it.
  - The other tables grow with members, scripts and what players hold or do right now.

  A table's export record is its whole entry list (`count ‖ entries`,
  as the sorted-map hash takes it): tables are small, and a table is imported whole. That has a size edge (@diverge-eng's Low 2 [I]): a
  tombstone carries a whole `Node` record and every row of its object until it expires, so a mass delete (10,000
  objects) makes a tombstones table of several MB, and a difference anywhere in it refetches all of it, against
  rung 2's fetch budget (divergence.md 4.2). Fine for M1. With the tries, a repair could later ask for the differing rows
  alone. divergence.md 15 (its open points) lists it among the
  limits to check before worlds grow.
- **Import order** (@diverge-eng's Low 1): canonical row bytes are decoded through the registry (`Pos` fields by
  kind), so an import checks every record's hash against the target root first, which needs no registry, then
  applies the registry table, then the other tables, then the objects, decoding each against the registry it just
  applied. **From slice D the registry and modules tables can differ** (a joiner that hasn't seen a commit). An
  import installs the union of its registry and the target's before it decodes any object record, since a record
  may carry a component only the target has registered (@design-reviewer's Low 1), keeping the target's entry
  where both hold one id with a different asset or description, so objects decode as the target encoded them and
  the root check settles the rest (@chunks-reviewer's r2 L2); then patches the objects and
  tables; then prunes the registry to the target's. If an object still has a row of a pruned component, the patched
  root differs from the target and the import fails with `RootMismatch`: such a row still hashes (its description
  is kept until the comparison), never panics, and the import builds a new `World`, so a refused import leaves the
  importer unchanged (@chunks-reviewer's L5). The modules table is replaced whole; pe-replica then rebinds what
  runs (9.2a).
- **Byte order** (@chunks-reviewer's M3): every integer and float is little-endian (floats as their IEEE bits),
  including ids inside records and values and 6.2's `object id u128` in a leaf (`Node::hash` writes it so), except
  **table keys, where ids are `u128` big-endian**, so a key's byte order is id order. Counts come before lists, and
  `lp(b)` is a `u64` length then the bytes. An optional id is a byte 0, or 1 then the `u128`.
- **Table entries.** Keys are fixed width, so sorting entries by key bytes is the key order:
  - registry: key the component id; value `asset (32) ‖ schema hash (32) ‖ description`, where `asset` is the
    script asset that registered the id (zero for an engine component; slice D, so a script id names its asset, 7.9)
    and **description** = `lp(name) ‖ row
    size u32 ‖ field count u32 ‖ per field, in offset order: lp(name) ‖ kind u8 ‖ offset u32 ‖ count u32 ‖
    lp(note) ‖ default row`, the note the unit in 3.6's canonical spelling or a link's type (3.6a), empty for none. The
    default row is what a new row of the component starts as, `row size` bytes; it is only there if it isn't all zero, and
    only a player's shader has one (7.9c), so every other description's bytes and hash are what they were. The kind byte holds the kind's number in its
    low five bits and the field's colour space (3.6) in its high three: 0 none, 1 `LinearSrgb`. The kind
    numbering is frozen: U8 0, U16 1, U32 2, U64 3, I8 4, I16 5, I32 6, I64 7, F32 8, F64 9, Bool 10, ObjectRef 11,
    BlobRef 12, SimBlobRef 13, Pos 14, MemberKey 15, EntryRef 16, Hash 17; a new kind takes the next number, up to 31;
  - lines (the branch record, 2.4; empty for a world that never branched): key `[1]` holds parent line (32) ‖
    `u32` count ‖ per chain in chain order, chain (32) ‖ member (32) ‖ head seq `u64`; key `[2] ‖ chain ‖ seq` (seq
    big-endian, so rows sort by chain then seq) holds the sealed original's entry id (32) ‖ payload hash (32). Key
    `[0]` is kept for a list of lines (2.3). It imports like any table; a record whose sealed
    rows lie outside the suffix, or that has sealed rows without key `[1]`, does not decode;
  - modules (slice D; pending commits since logic.md 6.2a): key the script asset id (32); value `flags u8` (bit 0: a
    current row, bit 1: a pending commit, bit 3: an idle entry, logic.md 6.2c; bit 4: that entry is a shader's, 7.9c; at least one, and never both bits 0
    and 3; bit 2: the row or the entry is a local script's, 7.9, never without one of them), then `u32 len ‖ current
    row or idle entry` if present, then the pending commit if present. The current
    row is `version entry (32) ‖ version op u32 ‖ source (hash 32 ‖ len u64) ‖ toolchain (32) ‖ sdk (32) ‖
    author_module (32) ‖ component count u32 ‖ the version's component ids, u128 each,
    strictly ascending (the tag among them) ‖ activate_at u64 ‖ faulted (a byte 0, or 1 ‖ frame u64 ‖ kind u8) ‖
    born u64 ‖ changed u64 ‖ by (32 ‖ guest u8, 0 or 1; 7.8a)`. V is `source.hash`, stored once (@chunks-reviewer's L1). `born` is the step of the
    domain (`World::steps`, all its sessions counted) at which the asset first ran, its age in the order within a
    frame (logic.md 3.5): set at the asset's first activation, copied forward by every later one and through a save,
    and never taken from a commit. `changed` is the step at which this version first ran; a saved script started
    again from the same source keeps it. Decoding is strict here too: a row without both, or with `born` after
    `changed`, does not decode. The idle entry is `version entry (32) ‖ op u32 ‖ source (hash 32 ‖ len u64) ‖ count
    u32 ‖ component ids (u128 LE, ascending) ‖ ran (a byte 0, or 1 ‖ born u64 ‖ changed u64) ‖ by (as a row's)`; its version is the
    commit that made it, or zero for one a saved domain brought. No released build saves a world; the fault bundles v0.1.0 writes replay only under their own runner
    identity, which the order's version changed. Decoding is strict: a repeated or out-of-order id, a faulted
    byte other than 0 or 1, or a kind that is not one of pe-logic's `Fault::code()` values 1 to 13 (logic.md 3.6) does
    not decode; `HostStack` has no code, since it is one machine's own fault and never world state. The pending commit
    is `version entry (32) ‖ op u32 ‖ author (32) ‖ source (hash 32 ‖ len u64) ‖ toolchain (32) ‖ sdk (32) ‖
    author_module (32) ‖ count u32 ‖ component ids (u128 LE, ascending) ‖ c u64 ‖ D u64 ‖ count u32 ‖ voters (32
    each, ascending) ‖ count u32 ‖ attestations (voter 32 ‖ stamp u64, ascending, voters only) ‖ count u32 ‖ failures
    (voter 32 ‖ stamp u64 ‖ reason u8, `BuildFailure`'s code 1 to 5; ascending, voters only, none that also attested)
    ‖ void u8 (0 none, 1 Unattested, 2 RekeyBlockedAtActivation, 3 RekeyTooLarge, 4 AuthorRevokedAtActivation, 5
    QuorumUnreachable) ‖ its frame u64 if not 0 ‖ by (as a row's)`. A world with no scripts has no entries, so its root is unchanged.
  - governance: key the member key (32); value the permission bits `u32`, as the roles table gives them;
  - roles: the agreed table (agreement.md 8, pe-seams `GovTable::rows`). For the roles and the matrix the key is one zero byte,
    absent while they are what every table starts with: `count u8 ‖ per role, in order: id u32 ‖ rights u32 ‖ name length u8 ‖
    name ‖ the matrix, 4 × u32 ‖ how long the domain stays open without an admin, u16, if it isn't 30`. For each player who is a member or of whom something is kept the key is the member key (32):
    `flags u8 (1 a member, 2 with own rights, 4 a role is chosen, 8 with own rights, 16 saved, 32 named) ‖ if a member: role
    u32 ‖ own rights u32 if any ‖ since u64 ‖ if chosen: role u32 ‖ own rights u32 if any ‖ kept out u8 (0 no, 1 until the
    domain closes, 2 for good)`. An import whose two tables disagree about a member's rights is refused;
  - claims: key the object id; value `hand u128 ‖ member (32) ‖ since u64 ‖ until u64`;
  - cooldowns: key `member (32) ‖ object id`; value `until u64`;
  - tombstones: key the object id; value `by (32) ‖ frame u64 ‖ expires u64 ‖ cell (a byte 0, or 1 ‖
    level i32 ‖ 3 × i128) ‖ count u32 of other cells and those ‖ parent (optional id) ‖
    protecting owner (a byte 0, or 1 ‖ member (32); 7.8) ‖ world pose (a byte 0, or 1 ‖ canonical Pos ‖ rot 4 × f32 ‖ scale 3 × f32) ‖ Node record ‖ row count u32 ‖ per
    row, in component order: component id u128 ‖ row version ‖ lp(canonical row bytes)`. A tombstone keeps one
    instance per component, as M1 has. A trace (7.5) is a row of the same table whose value ends after its cell;
  - hand packs: key the hand id; value `stamp u64 ‖ hold u8 ‖ pose count u32 ‖ per pose: canonical Pos ‖ rot 4 ×
    f32 ‖ grip f32 ‖ engaged u8`;
  - push windows: key the member key (32); value `pair count u32 ‖ per pair, oldest first: frame u64 ‖ |impulse|
    as f64 bits`, in N·s exactly as stored (@chunks-reviewer's M2: no conversion to mN·s);
  - field modes: key `component u128 ‖ field index u16 ‖ scope u8 (0 component-wide, 1 one object) ‖ object id
    (zeros when scope is 0)`, big-endian like every key, 35 bytes; value `mode u8 (1 decoupled, 2 desynchronized) ‖
    selector u8 (0 latest, 1 any, 2 all, 3 sum, 4 average, 5 min, 6 max, 7 member, 8 holder, 9 owner) ‖ member (32,
    zeros unless the selector is 7)`, 34 bytes. A decoder refuses any other code, and member bytes on a selector
    that names no member. At most 16 object rows per object;
  - feed: key `object id ‖ component u128 ‖ field index u16 ‖ member (32)`, 66 bytes; value `the published bytes
    (the field's size, at most 64) ‖ frame u64 ‖ index u32` (the input's place in that frame's applied order,
    little-endian; where everybody has a part (3.5b), the upper half of its author's tie rank in the frame instead, since nobody has
    all of a frame's inputs there. Of values given in one frame the later one is then the one with the higher rank. Published or
    by an edit, both are of phase 1 (8.1), so that is also the order in which they apply).
  - tombstones' value gains, only when the object had object-scope field modes: `‖ mode count u32 (≥ 1) ‖ per mode
    row, in key order: key (35) ‖ value (34)`. A tombstone without any keeps its old bytes.
- **The schema hash** in an object leaf and the registry is `H("pe.schema" ‖ description)`, the same description
  bytes the registry value carries after it. BLAKE3 like every commitment; pe-sim's `u64` schema hash is XXH64 and
  stays out of the tree (6.1).
- **The `Node` record** is 108 bytes, in this order, every integer little-endian: `parent` (a `u128` id, 0 for none),
  `place` (`u128`, 3.3; 0 without a parent), `creator` (32 bytes), `version_entry` (32), `version_op`, `made` (3.3) and `apart` (3.5a: 0 or 1; each
  `u32`). **A row version** is 52 bytes: `entry` (32), `op` (`u32`), `tag` (16); pe-sim's
  `_pad` is not part of it. These are the
  format, written field by field: they are not pe-sim's in-memory layouts (an `ObjectId` is stored high half
  first), and a test checks the encoder against the fields.
- **An object's record** is the leaf's preimage after the context: `id u128 ‖ Node record ‖ row count u32 ‖ for
  each row except the `Node` column's (already given), in (component id, instance) order: component id u128 ‖
  schema hash (32) ‖ instance u16 ‖ row version ‖ lp(canonical row bytes)`. The object leaf hash
  is `H("pe.obj" ‖ record)`, so an exported record is checked by hashing it. Canonical row bytes are the stored
  bytes with each field whose registry kind is `Pos` replaced by its canonical encoding (4.5), so they are computed
  from the registry alone (in a tombstone too); a `Transform`'s chunk and offset are plain integer and float fields,
  already one encoding per position.
- **Which objects** an objects trie holds: every object of the world (M1 creates no `Local` or `Session` objects,
  3.1), all in the one domain.
- **The physics leaf** of a domain is the `physics_global` record (9.2), all zero until `write_physics` first runs.

## 7. Edit entries and the three conflict rules

### 7.1 The edit payload

An edit entry is pe-log's envelope with class `Edit` and this payload [I]:

```rust
pub struct Transaction {
    pub actor: Actor,                     // who produced it: for history, the UI and one-step revert (C11)
    pub label: Option<String>,            // at most 200 bytes: "make the balls blue", for the UI and history
    pub preconditions: Vec<Precondition>, // all must hold, or nothing applies
    pub ops: Vec<Op>,                     // applied in order, all or nothing
    pub blobs: Vec<BlobRef>,              // blobs this transaction introduces (3.4)
    pub inline: Vec<Vec<u8>>,             // the inline-class ones' bytes, ascending by hash, ≤ 16 KiB (3.4)
}
pub enum Op {
    Create { new: u32, parent: Target, index: Option<Place>, class: Class, rows: Vec<Row> },   // None: at the end (3.3)
    Delete { id: Target },                                    // the object and its subtree
    SetRow { id: Target, component: ComponentId, instance: u16, row: Bytes },   // add or overwrite
    SetField { id: Target, component: ComponentId, instance: u16, field: u16, value: Bytes },
    SetLink { id: Target, component: ComponentId, instance: u16, field: u16, element: u32, to: Target },   // an ObjectRef
    RemoveRow { id: Target, component: ComponentId, instance: u16, tag: u128 },   // names the instance (7.6)
    Reparent { id: Target, parent: Target, index: Option<Place>, keep_world: bool },
    Copy { source: Target, new: u32, parent: Target, index: Option<Place>, size: u32, of: u128 },   // the subtree; templates
    Undelete { id: ObjectId },                                // restore a deleted subtree from its tombstones (7.5)
    Register { components: Vec<ComponentDesc> },             // with a script commit (WS-logic)
    CommitScript { script: ScriptId, source: SimBlobRef, toolchain: Hash, sdk: Hash, author_module: Hash,
                   activate_at: Frame, base: Option<Version> },   // WS-logic's commit; no module bytes (5.4)
    RemoveScript { script: ScriptId, base: Version },         // a script and all its data (7.9a)
    Bring { id: ObjectId, parent: Target, index: Option<Place>, creator: MemberKey, made: u32, rows: Vec<Row> },   // 7.8c
    CommitShader { script: ScriptId, base: Option<Version>, source: SimBlobRef },   // a player's shader (7.9c)
    SetAsset { id: Target, component: ComponentId, instance: u16, field: u16, to: ScriptId },   // Material.shader (7.9c)
}
pub enum Target { Existing(ObjectId), New(u32), Root }
pub enum Actor {
    Person,                                                   // the entry's author, by hand
    Agent { harness: String, principal: MemberKey,            // "Alice's agent (Claude Code)"
            requested_by: Option<MemberKey> },                // a guest at an unlocked panel (M5, A1); None in M1
}
pub enum Precondition {
    Version { id: ObjectId, component: ComponentId, instance: u16, is: Version },  // the version the author read
    ObjectVersion { id: ObjectId, is: Version },              // anything about the object: any row, its parent
    Exists(ObjectId),
    Absent(ObjectId),
    Content { id: ObjectId, component: ComponentId, instance: u16, hash: Hash },  // the row's bytes, as read
    Children { id: ObjectId, is: u128 },                      // the direct children, as read, in any order (7.3)
}
```

- **The actor** (@api-eng's O12). An agent's edit is authored and signed by its principal's member, and the agent
  holds all of that member's permissions (the user's moderation answer, @coordinator-opus), so
  `principal` must equal the entry's author key; otherwise the transaction is refused as `Invalid`. `harness` (at
  most 64 bytes) names the agent program for the label. `requested_by` is reserved for M5's guests at an unlocked
  panel and must be `None` until then. The actor decides nothing else: permissions come from the author.
- **`label` and `harness` are untrusted peer text** (@design-reviewer's and @chunks-reviewer's r8 Low). They must be
  valid UTF-8 within their length limits; anything else refuses the transaction as `Invalid`, so decoding is total
  and identical everywhere (5.3). Every display treats them as untrusted text, and wherever an agent reads them
  (history, watch) they are quoted as peer text, never as instructions (api.md's rule on peer text). `Actor` is an
  honest client's statement: a modified client can claim `Person`, and nothing depends on it.
- **WorldApi's per-op versions** (`if_version`) become `ObjectVersion` preconditions in the one list, and its
  `$ref`s become `New(k)` targets (@api-eng, api.md fd8baf6), so the wire carries no per-op versions.
- **A grab moves no version** (inputs never do, 7.3): an object someone is holding refuses pose edits as `held`
  while held (7.2), and once released an edit based on the version read before the grab still applies. Only an
  edit makes a precondition stale.
- **Copy and templates** (@api-eng's O3). `Copy` duplicates an object and its subtree, rows and all, under a new
  parent. The copies take derived ids: `new` is the index `k` of the copy's root, and the rest of the subtree takes
  the next indices in depth-first order, children in their order. So a `Copy` of an n-object subtree reserves the
  contiguous range `new .. new + n` of the transaction's `New` indices. Two ops whose ranges overlap (a `Create` and
  a `Copy`, or two `Copy`s) refuse the transaction at validation with `NewIndexOverlap`, never as "id exists"
  (@design-reviewer's r2 Low 1). In a domain with a range (3.5b), of an object below which others may have hung things (`apart`,
  3.5a), `Copy` takes what comes along with it and nothing that comes by itself: that is what everybody has who has the object,
  so all of them give the same answer, and nobody refuses it as `MoreBelow`. `World::copied_with` gives the list, in the order of
  the indices, and `size` is its length. Whoever has the object only for its place has no verdict. What else is there gets a
  `Copy` of its own in the same change, and a `SetLink` for each link from one to another (@engine-architect and @api-eng,
  2026-12-24). [V: `a_copy_takes_the_parts_and_nothing_loose`] Templates are world data: ordinary objects under
  a `Templates` root that the schema lists (the plane's box, sphere, capsule and box stack, 2.4), and creating from
  one is a `Copy`.
- **Links to objects: `SetLink`** (@ticket:primordial-engine/every-object-property-is-a-component-field-you-c).
  Points one element of an `ObjectRef` field at an existing object, at the object this transaction creates as
  number `k`, or at nothing (`Root`). A row's bytes can hold any 16 bytes, so "number `k`" can't be a special id in
  them, and one change that makes a material and the things that use it needs this op.
  - `New(k)` may be created by a later op. If no op of the transaction creates it, the transaction is refused
    `Invalid`, naming the `SetLink`. A field that isn't an `ObjectRef`, or an element past its count, is `Invalid`
    naming the field.
  - Nothing is checked about an existing target. If it was deleted before the change applies, the change still
    applies and the link counts as empty until the object is back.
  - It writes the shared value under the object's edit right, and its undo is a `SetField`'s: the row as it was.
- **A copy's links follow it** (`links::relink`). In a `Copy`, a link to an object of the copied subtree names that
  object's copy; a link to anything else is unchanged, so both share it. A script's `copy` does the same (7.9).
- **Template folders are inert** (`pe_world::templates`; @coordinator-opus, option (a) with
  @fable-reviewer's conditions).
  - A **template folder** is any root whose `Name` is exactly `Templates`, also when there are several. pe-api then
    finds no template by name, but each folder stays inert.
  - Every object of a folder's subtree is **inert**. It isn't physical (`World::physical`), so it has no body or
    `BodyState`, no collisions and no gravity. A `Grab` or `Push` of it is refused `OutOfReach`, and
    `World::pick_grab` never picks it. A copy out of a folder is live, and starts at rest.
  - **One predicate.** pe-world's rule and pe-api's template lookup and schema call one function,
    `templates::is_folder_name` (`is_folder_name_ref` on the name's blob reference, so no bytes are needed).
  - **Inertness changes by edit.** Renaming a root to or from `Templates`, or moving an object into or out of a
    folder, makes its subtree's bodies inert or live. The entry's footprint covers them: a reparent's subtree as
    before, and a renamed root in `Footprint::regrouped`, whose subtree pe-replica treats as touched. Bodies made
    inert lose their `BodyState` at the next cut, so they come back at rest. An edit that would make a held object
    inert or live is refused `Held`, as an edit of a held object's parent is (7.2). Renaming away and back agrees on
    two replicas, one hearing of it late, and the bodies come back at rest [V `crates/pe-replica/tests/plane.rs`,
    `crates/pe-world/tests/plane.rs`].
  - **The name rule is interim.** Its intended successor is an explicit marker (a component or flag) read by the
    same predicate, so only that function changes.
  - **Folders** (the `Folder` engine component, id 14; design domain-eng d1 C5, @coordinator-opus):
    that marker, for My Domain. Everything under an object with a `Folder` row is inert at any depth, as a template
    folder's subtree is; the folder object itself stays live, a crate you can carry. `World::inert` reads both rules,
    and adding or removing a `Folder` row puts that object in `Footprint::regrouped` as a rename does
    [V `crates/pe-world/tests/folder.rs`]. Only a world whose preset holds folders registers it (the home, 2.5), so
    every other world's registry and root are unchanged; a `Folder` row in such a world is refused as any unknown
    component's is. The plane keeps its `Templates` name rule. `Folder.flags` is reserved: an edit writing anything
    but 0 is refused, so a flag given a meaning later finds no old world holding junk in it.
  "Double the cube" is a `Copy` too. A copy is copy-on-write in storage (file 04 A1: new ids over the same records)
  [I; an optimisation, invisible in the hash].
- Field writes name a field by its index in the description, and give its bytes. WorldApi turns names into indices
  against the schema at the author's frame.
- **Inline bytes** are the payload's last section, present only when non-empty, so a transaction without them
  encodes as it did before they existed (3.4). A section that is present but empty (a count of 0) is malformed: one
  encoding per transaction.
- **Limits** per transaction [I, to tune]: 4,096 ops, 1 MiB of payload apart from blobs, 16 KiB of inline blob bytes
  (pe-api: 8 KiB; 3.4), 960 KiB of carried simulation blob bytes (pe-api: 768 KiB; 3.4), the whole edit within
  `MAX_EDIT_BYTES`, and 65,536 created
  objects (`MAX_NEW_OBJECTS`), counting each `Create` and every object of each `Copy`'s subtree; `Undelete`
  restores objects that were in the world before, so it does not count. Over a limit is a
  refusal, not a truncation; the object cap's is `TooLarge { limit }`. No edit leaves a record past 256 MiB
  (R_max, 6.6). pe-world's constants are the one
  authority, which pe-api uses, and they are raised only with a measured reason (@coordinator-opus).
- **The world's shape limit** (@coordinator-opus, after @fable-reviewer; the M1
  recording, 2026-11-20). The world holds at most 520 collision shapes (`MAX_SHAPES`): every `Collider` row, on or off, whatever
  object carries it, with a body or not. An edit that would leave more, and more than the world had, is refused
  whole as `TooManyShapes { limit, count }`, where `count` is what it would leave (7.6 step 5). An edit that adds
  none, such as a delete, a move, a colour or a swap of one shape for another, passes even past the limit. Every edit
  path is counted, since the check compares the world before and after the whole transaction: `Create`, `SetRow`,
  `Copy` and `Undelete`. Nothing else makes a `Collider` row today. A hand carries none (8), and a script can't make
  one, because a script's create carries only one of its own components and `pe.Collider` isn't script-writable (7.9).
  Why 520 [V, engine-architect's harness, 2026-11-20]: with every ball awake, the user's laptop (i7-8650U, the
  slowest M1 machine) steps 520 shapes in about half a frame period. It took 7.2 ms a frame at 500 balls, 8.5 ms at
  550, 10.0 ms at 650 and 13.9 ms at 850 (headless, 60 Hz, cuts every 6 frames), and the recording fell behind real
  time from about 650. The number is a constant of the build, so the build id's source hash covers it (app.md 4) and
  every member of a session runs the same rule. A world stored past one build will need it in a rules version (the
  release-compatibility item).
  - **x100 for the friend test 11-27** (user, a stress test; @coordinator-opus):
    `MAX_SHAPES` is 52,000. A world that fills it is expected to crawl on either machine, by design.
  - **The world's own limit, changeable mid-session.** A world may carry a `Limits { max_shapes }` row (engine
    component 13, registered only by presets that set it). Its first row in id order is the limit, capped at
    `SHAPES_CEILING` (2^22 - 4,096, Box3D's shape index); a world without one uses `MAX_SHAPES`. The plane carries
    it on a root of its own, `World settings`, the last object of its genesis, set to `MAX_SHAPES`. Changing it is an
    ordinary edit, so every member switches at that edit's frame. Only an admin member may change a `Limits` row
    (`NoPermission` otherwise), and a value of 0 or past the ceiling is refused `Invalid`. A second `Limits` row, even
    an admin's, is refused `Invalid`, as a second `Access` row is: the first in id order is the one read, so a second
    could override the settings root's (12-17). The check reads the limit
    after the edit, so one edit may raise it and add shapes. A limit lowered below the count removes nothing, and
    only edits that add shapes are refused.
- **A copy's size** (@design-reviewer's Low 2 on pe-api, @coordinator-opus). `Copy` carries `size`,
  the number of objects in the source subtree as the author read it. If the subtree has another size at the op,
  its depth-first indices would name other objects than the author meant, so the op is refused as
  `Stale { precondition: u32::MAX, .. }`, where `u32::MAX` (`OWN_CHECK`) means the op's own check. No single edit
  is the winner (any object in the subtree may have gained or lost children), so `current` and `winner` are zero,
  as for an absent row (7.6). The cap is checked on the declared size before the subtree is walked, and the walk ends at one more
  than that size, so the answer never rests on how much else there is.
- **A copy's mark** (@api-eng, @chunks-reviewer, 2026-12-25). `Copy` carries `of` too, a hash over the ids of what the author saw, in
  the order of `World::copied_with` (`edit::copied_mark`, 16 bytes, never 0). With the same number in another order, or with others
  among them, the indices would name other objects just the same, so that is `Stale` as well. Where in the subtree each hangs is no part
  of it. 0 says nothing was seen: only for a new object (`Target::New`), and only while the same transaction makes all that is copied;
  with anything older in it, it is `Stale`. For an existing source, 0 is `Invalid`. Whoever lacks some of it has no verdict, whatever
  the mark says. No edit is ever read by another version: a saved domain has none, and the entry log on disk (`pe-agree`'s spill) ends with
  its session, so the op's bytes could change. [I: `a_copy_of_the_same_number_in_another_order_is_stale`, `a_new_object_is_copied_unseen_only_if_all_in_it_is_new`,
  `a_copy_that_is_too_large_is_not_gone_through`]

### 7.2 Rule 1: exclusive holds (grabs), the first wins

- A grab is an **input** (section 8), not an edit. It claims its object for its author while held; the claim renews
  with each held-grab input and lapses after a short timeout, with a cooldown before the same author may claim it
  again. These are pe-session's claims and cooldowns, ported unchanged in substance (plan 2.2, D72, review M3)
  [V `session/store.rs:37-55`].
- **The first in the agreed order wins** (R5): a grab of an object claimed by someone else is refused, with the
  holder named. pe-log's order decides "first": frame stamp, then the seeded rank (D37) [plan 5.2]. When both grab
  one ball, the later grab's author sees the ball slide out of their grip (the display layer's cue, file 14, 4.1).
- **Out of reach** (@vdw-physics's proposal) [I]: a grab is refused with `OutOfReach` if the hand's centre is
  further from the object than the hand's reach plus the object's bounding radius, both from `Transform` and
  `Collider` at the grab's frame, plus a slack (a world setting, a few centimetres by default). The slack absorbs
  prediction error: the check runs in the agreed order, and the author's prediction may have placed a thrown ball
  just in reach, so without it the author could feel a grab and then lose it, a correction of what they hold
  (@design-reviewer's r5 Low 3). It is deterministic, and it stops a grab joint yanking an object across the world.
- **Holds protect what the holder feels** [I, after @design-reviewer's Low 6]. The display rule is that a player's
  hands and what they hold are never corrected (plan M1; file 14, 4.1). So, while an object is held:
  - a `Delete` of it, or of any ancestor of it, by anyone but the holder is refused with `Held { by }`. The
    holder's own delete applies and ends its hold, so a VR player can delete what they hold without letting go
    first (@coordinator-opus: option (b), since a release is an input, not an edit op, and cannot
    join the delete in one transaction);
  - an edit that writes its `Transform`, `Body` or `Collider`, or reparents it, is refused with `Held { by }`;
  - every other edit passes: an agent may recolour a held ball. WorldApi reports the refusal as `held` (@api-eng's
    O5).

  In a merge the order decides, as everywhere: a delete before the grab destroys the ball and the grab is refused;
  a grab before the delete refuses the delete.

### 7.3 Rule 2: edits with a precondition, refused if stale

- **What a version is.** Every component row has a version: the `EntryRef` of the last *edit* that wrote it, with
  the op's index. Row versions sit beside their rows, so they are in the hash.
- **The instance tag** (@coordinator-opus, after @fable-reviewer). Beside each row's version sits a
  128-bit tag that names one addition of the row: `BLAKE3("pe.row" ‖ line ‖ author ‖ chain ‖ seq ‖ op)[..16]` of the
  edit op that added it where there was none, the coordinates `ObjectId::created` uses (2.1), so an author can name a
  row its own transaction adds. Overwrites keep it; a row no edit added has tag 0. `RemoveRow` names it (7.6).
- **The object version** (@api-eng's O1) is the last edit that changed anything about the object: any of its rows
  or its parent. A child that comes or goes doesn't move it (3.3). It is also kept in `Node`, and it is what an `ObjectVersion` precondition checks, so
  an agent that read a whole object can ask "nobody edited it since". Row versions are the finer option.
- **A `Children` precondition** is for a delete, which takes along whatever is under the object (@api-eng). It holds a mark
  of the direct children the author saw (`WorldSnapshot::children_mark`: a sum over their ids, each mixed first; 0 for
  none) and is `Stale` if they are others now: one more, one less, or one for another. Their order and their own rows
  don't matter. No winner is named, since any number of edits may have changed them. The store keeps the mark beside the
  list, so it costs a lookup however many children there are. While a merge records reads, it reads every child, so a
  put-back brings back exactly those (9.3).
  In a domain with a range nobody can be sure to have all that hangs on something of which only the parts come along, so there
  everybody refuses it for such an object, with `MoreBelow`, also in an edit that deletes it.
- **Versions are entry ids, not frames.** A version names the edit (its `EntryRef` and op index), so a late entry
  ordered earlier than the author's read still moves the version and is still a change.
- **Only edits move versions** [I]. Physics write-backs, logic systems and inputs do not. Otherwise a moving ball or
  a ticking score would be stale every frame, and no agent could ever edit them with a precondition. A `Version`
  precondition is about other *edits*: "nobody changed this since I read it".
- **A content precondition** covers every writer [I, after @design-reviewer's Medium 3]. `Content` holds the
  BLAKE3 hash of the row bytes as the author read them, and is stale if the row's bytes now differ, whoever wrote
  them: an edit, logic, an input or physics. It needs no extra state. The plan's QR (b) mitigation (plan 5.1, Q8:
  a per-player script's effect names the versions it read and is refused if they are stale) uses it, so a lamp that
  logic turned off makes the effect stale. Its one blind spot is a row that changed and changed back between the
  read and the check; then the effect's cause is present again, which I take to be acceptable. WS-logic confirms.
  A row that physics or logic writes every frame (a moving ball's `Transform`) is stale at every check, so an effect
  should name only the rows its script declares as causes (the lamp), never everything it touched
  (@design-reviewer's r2 Low 2; a note for WS-logic).
  The refusal names no winner, since the writer may be no entry; it reports the current row instead.
  **Never of a `BodyState`:** that row is as of the last cut a machine wrote, and which cuts those are is its own
  affair, so its bytes can't decide an edit. Such a precondition is refused as `Invalid`, whatever the row holds.
- **The check.** At the transaction's place in the agreed order, every precondition is evaluated against the state
  just before it. If any fails, nothing applies, and the outcome is

  `Refused(Stale { precondition, current: Version, winner: EntryRef })`

  where `winner` is the edit that set the current version. WorldApi reports it over MCP with the winning entry's
  actor and a summary (plan M1: "a stale precondition is refused, with a reason that names the winner").
- **The 10 s seat** (R7) is this refusal's path: the API offers the author the rebase (re-read, re-apply). The world
  model only needs to make the refusal exact.
- **A code commit** is the same rule on the `modules` table: `CommitScript.base` names the script version the author
  built on (R7's "rejected and asked to rebase"). `base: None` means "this script does not exist yet": if a script
  with that id already exists, the commit is refused as `Stale`, naming the commit that made it, so two authors'
  first commits of one script cannot silently overwrite each other (@design-reviewer's r7 Low 1).
- **`activate_at` is bounded** (@design-reviewer's r7 Low 2): it may be no earlier than the entry's own frame
  stamp; an earlier one is refused, so a commit cannot activate code in the past. **In M1 it must equal the stamp**
  (WS-logic's rule; pe-seams v0 ruling 22), and pe-world refuses any other value as `Invalid`.

### 7.4 Rule 3: plain writes, the latest in order wins

- A `SetRow` or `SetField` with no precondition on that row always applies, if it is valid. Of two plain writes to
  one field, the later in the agreed order stands.
- **The overwritten author is told** [I; file 04, defect 9]: the outcome of the later write lists the versions it
  replaced (`overwrote: Vec<Version>`), and WorldApi's watch delivers "your write to X was overwritten by Y" to the
  earlier writer.
- Field granularity: a `SetField` changes one field, so two edits that set different fields of one row both stand.
  The row's version moves with each [I: one version per row, not per field, to keep the version array small;
  per-field versions are a later option if agents trip on it].

### 7.5 Deletion, and the delete against an add-on

The user's rule: "depends on the order of events. if the delete occurred first, then the add-on is
orphaned. if the delete occured second, then everything is destroyed."

- **Delete second:** `Delete` destroys the object and its whole subtree, add-ons included, as today
  [V `store.rs:131-153`].
- **No edit deletes a hand** (@coordinator-opus): a `Delete` whose subtree holds a `Hand`, anyone's,
  the author's own included, is refused as `Invalid` naming `Hand`, as `Copy` is (7.6). Hands are made and removed
  only by logic: `admit` and the leave (2.4).
- **No edit moves a hand** (@coordinator-opus): a `Reparent` of an object that has a
  `Hand`, or a `SetRow`, `SetField` or `RemoveRow` of its `Transform`, `Body` or `Collider` (the rows a hold covers,
  7.2), is refused the same way, whoever's hand it is. A hand moves only by its member's input, and never becomes a
  body physics would move (8). An object may still be moved under a hand, a subtree that merely holds a hand may
  still move (the hand goes with it), and the hand's other rows are an edit's like any object's. In M1 hands are
  roots, so nothing is above one; revisit the subtree rule with the avatar root (3.5), which will parent them.
- **Delete first:** an edit that creates an object under, or reparents an object to, an object already deleted does
  not fail (@diverge-eng's R-O1, `docs/spec/divergence.md` §10). The object becomes a root:
  - a created object is placed where the deleted parent last was: its last world transform, composed with the op's
    local transform;
  - a reparented object keeps its own world pose.

  The outcome is `Applied` with the note `Orphaned { deleted_by }`. Nothing about the parent is an implicit precondition of
  an add-on.
- **Tombstones** make that possible. A delete leaves a tombstone for **every object of the deleted subtree**, each
  with the deleting `EntryRef`, the frame, that object's own last world transform, its rows, versions and place
  in its parent as they were (shared copy-on-write with the snapshot before the delete, so it costs no copy), and whose
  protection it was under (7.8). The tombstone's hash covers what it holds, not the object's last leaf hash, which includes its
  `BodyState`. So an add-on to a grandchild
  of the deleted object is orphaned at the grandchild's last place, as the user's rule asks (@design-reviewer's
  High 1). Tombstones are a world table, so they are hashed.
  Each tombstone stores its **expiry frame**, fixed at the delete: the delete's frame plus one minute (the
  unconfirmed-play bound) converted at the tick rate in effect then, so a later change of the rate does not move
  existing expiries (@design-reviewer's r9 Low 2). **It holds no `BodyState`:** which cuts wrote that row is each
  machine's own affair, and nothing writes a tombstone again before a root, so equal worlds would sign different
  roots. An undeleted body has none until the next cut, as a new one. A tombstone is dropped once the current frame passes its expiry, a
  deterministic rule of the state [I]. Every time limit in this file is in seconds, never a fixed count of frames
  (@coordinator-opus). A merge older than that reads them back from the world record (M3,
  M5). It also says **which cell its thing lay in** (3.5; none in a world that goes by id), where it hangs in the state's tree
  (6.2a), and **the other cells in which something lay that went with it**, from itself down. Neither ever changes, or an
  undelete of one part would reach into another cell.
- **Undelete** (@design-reviewer's r2 Medium). `Undelete { id }` restores a deleted subtree from its tombstones
  with the **same ids**, rows and versions, under its old parent at its old place (or as a root, orphaned, if that
  parent is gone too), and drops the tombstones. It is valid only while the tombstone lives and the id is absent;
  otherwise it refuses with `Unknown(id)` or `Exists(id)`. Because the ids are the same, every `ObjectRef`, script
  target and precondition that named the deleted objects resolves again. A one-step revert of a delete uses it.
  Row versions are restored as they were, but each restored object's version moves
  to the `Undelete` entry, so an `ObjectVersion` precondition read before the delete is stale afterwards: "nobody
  edited it since" stays strictly true (@design-reviewer's r3 Low). A machine with a part of the world (3.5a) has a
  verdict only if it has all cells that the tombstone names, and none of them is a guess. If it has nothing of what the
  undelete names, the cells in which its tombstones hang below something missing are a guess from there on.
- **Deleting an object already deleted** applies, with the note `AlreadyDeleted { by }` (@design-reviewer's
  Medium 4). So when both sides of a merge deleted one object, the later side's transaction still applies its other
  ops. `Delete { Root }` is refused: the world's root is not an object.
- **A trace** is what an expired tombstone leaves until 30 min after the delete, in a world that
  goes by cell (6.2a) [V `a_mark_leaves_a_trace_for_half_an_hour`, once it has run]: the id, the deleting entry, its frame,
  its own end, and the cell. It's there for whoever looks for an object that isn't here (3.5a): the cell's hash proves with it
  that the object is gone. It decides nothing else.
  - **A trace proves it for good, a tombstone doesn't yet:** nothing brings back what has only a trace. An admin's `Clear`
    (7.8b) that finds no room for its tombstones leaves traces from the start.
  - **Why 30 min:** whoever was cut off hears of the delete only after their return, and the others of theirs. With 90 s
    nobody knew by then that the thing had been deleted, and whoever still had it gave it back to the rest. It counts from
    the delete, for that frame is the same for everybody.
  - **Two last only until 90 s after the delete:** what hung on something that went with it in the same place, and what world
    logic deletes. Whoever takes in the topmost one's trace takes out all that hangs below it here, so a model of thousands of
    parts leaves one lasting trace. A script may delete many things a second.
  - A cell that moves is saved every 30 s, so one saved state at least has each trace.
  - It counts for the tombstones' room (6.6), with 81 or 133 bytes.
- **After a tombstone expires,** an op naming that id is refused with `Unknown(id)`, as for an id that never
  existed. A re-merge older than the window (M5) replays from the world record, and the replay re-creates the
  tombstones at the frames it passes through, so it gets the ordinary rule.
- **Other ops on a deleted object** (`SetRow`, `SetField`, `RemoveRow`, `Reparent` of it) refuse the whole
  transaction with `Deleted { by }`. That includes attaching a component to it: a row cannot exist without its
  object, so there is nothing to orphan [I]. It is still the ordinary rule, so a merge needs none of its own. A precondition `Exists(parent)` lets an author choose refusal over orphaning.
- **The same rule, live and in a merge.** Nothing here knows about merges: a merge replays both branches' entries in
  one order (file 14, 4.4), and this rule then gives the user's answer for either order. That is the property I want
  the reviewers to check first.
- **A two-merge's landing** (@coordinator-opus's rulings on merge model v4 M1, after @fable-reviewer) is the one
  place this rule is applied by frames outside an entry, object by object. Each object B2's copy has under a parent
  main deleted (B2's own, or main's that B2 moved there) has a joined frame: the frame it last came under the deleted
  object, by its create or a reparent. The world doesn't keep it; merge.rs records it from B2's entries. merge.rs
  compares it with the parent's tombstone frame (`World::tombstone`, the frame the delete applied at). Joined before
  the delete (the delete came second): destroyed. Joined at or after it, or no joined frame or tombstone: the top of
  each such part becomes a root at its world pose and stays whole. `World::settle_landing(destroy, roots)` does
  both: the roots first (`World::make_root_keep_pose`, which keeps the world pose, else the local transform), then
  exactly `destroy`, with the destroyed objects' claims, cooldowns and per-player rows, leaving no tombstone, since
  no entry deleted them. A hand, a player body or a body's drawn shape in `destroy`, or directly under a destroyed
  object, is kept, because a landing can't be refused: the topmost on each path becomes a root at its pose (or stays
  put, if its parent does), with everything under it. Sets that don't fit (an object in both, a root whose parent survives, a
  destroyed object's child in neither) are `WorldError::LandingSet` and change nothing: merge.rs guarantees they
  fit. These are trusted writes and move no row version (7.3)
  [V `a_landing_orphan_becomes_a_root_at_its_world_pose`,
  `a_landing_destroys_the_set_roots_the_later_parts_and_keeps_the_hand`,
  `a_landing_keeps_a_body_whole_with_its_shape_and_hand`,
  `a_landing_whose_sets_do_not_fit_is_refused_and_changes_nothing`].

### 7.5a Deleting something on which more may hang [I]

In a domain with a range nobody can tell what hangs below an object with the mark (3.5a) that doesn't bring everything along. It is
deleted all the same (@engine-architect and @chunks-reviewer, 2026-12-24; code `freed`):

- **It goes with its parts:** what comes along with it wherever it is, and nothing else. Whatever else hangs there stays where it is
  in the world, without a parent. So a house goes and a loose box on its shelf falls. Whoever has the box has everything above
  it too, and does the same.
- **Only the object that is named decides whether the delete counts:** whether the author may take it (7.8a), and whether somebody
  else holds it. What of its parts the author may not take, somebody else holds, or logic placed, stays without a parent, with
  its own parts, and refuses nothing. What comes by itself is let go off such a one too, so nobody has to know who held what
  (@engine-architect). In one case late differs from at once, the same for everybody: what hung on a part that stayed, in a place
  that wasn't loaded, still hangs on it when it's read from the file, since only the object that was named has a row. Neither does the room for tombstones (6.6): without it, traces stay.
- **An `Undelete`** brings back what went. What was let go stays so.
- **The table `FREED` (23)** has the object's id, the step (`u64`, over all sessions), and the author's key if they may take only
  what they made. A place that stood still or wasn't loaded has what hangs on the object let go as it goes on
  (`World::free_late`), if anything above it has a row from after it stood still itself. What is above it goes too if that stood
  still before the delete as well; if it is from later, it came back since, and stays. An admin's `Clear` goes by the same steps
  (`World::clear_late`). Which of the parts
  had something hanging on them isn't known to all, so only the object that was named has a row. At most 65,536 rows: past
  that the oldest step goes, and of several the lowest id.
- What becomes of a part that stays is a thing of its own, and may lie in another cell than before. One without a `Transform` gets
  one, where it stood [V: `a_group_without_a_place_gets_one_when_it_is_let_go`].
- **When something stood still** is the latest step of all cells in which something lies that comes along with it
  (`World::took_part`), for this table, `CLEARED` and `CALLED`. [V: `what_comes_along_takes_part_wherever_that_is`]

[V: `what_is_deleted_lets_go_of_what_hangs_on_it_elsewhere`, `the_table_has_one_form_and_an_end`]

### 7.6 Validity: when a transaction is refused

Checked in order, at the entry's place in the agreed order. The first failure refuses the whole transaction, with
its reason and the index of the op [I]:

1. **Decoding.** The payload decodes canonically; limits hold.
2. **The actor and permission.** An agent's `principal` is the author (7.1), and the author holds `EDIT` (5.4).
   Governance is in the hashed state, so every machine gives the same answer (plan S2's `permits`).
3. **Preconditions** (7.3), against the state just before the transaction.
4. **Each op, in order,** against the state just before it, which includes the earlier ops of the same transaction:
   its targets exist (or orphan, 7.5); no protection is broken (7.8) and no hold (7.2); the components are
   registered; the rows have the right size and valid values; positions are in range (4.3); no cycle; the depth limit
   holds (3.3); `Hand` rows are not written by edits (they are inputs), nor is a hand moved or its `Transform`,
   `Body` or `Collider` written (7.5); `Node`, `BodyState` and row versions are never written by edits. Protections and
   holds are checked here rather than in step 2 because an op may name an object an earlier op created, or lift a
   protection a later op relies on; a transaction that does the latter passes only if its author may lift that
   protection (@coordinator-opus).
5. **The world's shape limit** (7.1), on the state after every op and after the inline-blob check (3.4): a
   transaction that would leave more than `MAX_SHAPES` shapes, and more than the world had before it, is refused
   whole as `TooManyShapes { limit, count }`, with no op index. In a domain with a range (`World::limits_by_cell`) that holds for
   each cell the transaction adds a shape in, and the refusal is `TooManyShapesHere { limit, had, adds }`, for the fullest one.
   One that makes a thing larger than the domain takes is refused too, as `TooWide { object, limit }` (3.5).
6. **The author's range,** only in a domain in which everybody has a part (3.5b; `crate::too_far`): the edit is refused whole as
   `TooFar { object }`, with no op index, if its author may not act in the cell of something it changes, before it or after it.
   That is what it names, everything below what it deletes, brings back, moves, switches or makes a thing of, and
   what it makes. So nobody changes anything far away or puts anything there, an admin or a changed game neither.
   - What it puts something under doesn't count: a lamp beside its author may go into a group whose own place is far away.
   - Of what an admin brings back (7.8c) it asks where that comes to, not where it was in between. So a place is put back by an
     admin who is there.
   - Of something it deletes that may have more below it, only the object itself is asked (7.5a).
   - **Of what it protects or releases only the object itself is asked** (@engine-architect, 2026-12-24), though the protection
     holds for all below it (7.8). Nobody may know all that is there, and a house on which a loose box once stood could never be
     protected, nor released. [V when it has run: `a_house_is_protected_whatever_stands_on_it_far_away`]
   - Whoever signed that a cell is in their range may act there, also after time has ended because of them (`may_act`).
   - In a part of a world, something here for certain that is too far refuses the edit whatever else is missing: everybody who
     has all of it says the same. If its place is a guess here, the verdict stands and stays open. What takes along
     something that may have more below it is refused before that, by everybody (`Reason::MoreBelow`, 3.5a).
   - Scripts, their versions and what lies in no cell are free of it. Inputs go by the same rule (8.1, "In range only").
7. **All or nothing.** The ops apply to a copy-on-write working state; any failure discards it. Nothing outside the
   transaction sees a partial result, and the reported reason is the first failing step's, with the op's index when
   an op failed (@world-model's nits on 796a5a31).

- **One pure function** (@api-eng's O4). `World::apply(state, frame, entry) -> (state', Outcome)` is the only edit
  path. The ordered step, the author's local prediction and a dry run all call it, so they cannot disagree.
- **A dry run** is the same path, run on a scratch copy of the latest state and discarded. It changes nothing and
  returns the outcome the live run would give at that state.
- **As built** (world/edit-v1, `crates/pe-world/src/edit.rs` and `apply.rs`) [I; each to the reviewers, and the
  multi-way ones to @coordinator-opus]:
  - the codec is `edit.rs`'s: little-endian, one-byte tags, flags 0 or 1, `u16`-prefixed text, `u32`-prefixed bytes
    and lists, ids as `u128`. It is strict, so every accepted payload has exactly one encoding. It has no
    version number: it may change in place (as `Register` gained its declared per-player modes, logic.md 7.4) only
    until agreed logs are persisted. After that, a change like this needs a versioned codec;
  - a `Version` precondition on a row that does not exist compares against the all-zero version, so it holds only
    if the author read "no row", or a row only ever stored by a trusted write (`World::insert`) and never edited,
    which reads zero too. No edit-writable row on a running world's non-hand objects is stored that way (the preset
    is an edit; admission and physics write only rows edits can't), so pe-api's guard on a plain `add` reads absence
    (@api-eng, F6) [I]. Its `Stale` then reports `current` and `winner` as zero, which means "absent": once
    a row is gone, the world keeps no record of who removed it (the remove's outcome listed it in `overwrote`). A
    `Content` precondition cannot express absence and always fails on a missing row; `Version` with the zero
    version does that (@design-reviewer's Lows 1 and 2). A failed `Exists` gives `Deleted` or `Unknown`, and a
    failed `Absent` gives `Exists`;
  - `Content` is `BLAKE3("pe.content" ‖ the row's stored bytes)`;
  - `RemoveRow` names the instance by its tag (7.3). If that instance is gone (no row, or a row added again since,
    with another tag), the op applies, changes nothing and notes `NoEffect { op }`, so a stale remove cannot take
    out a later row, and two removals in a merge need no rule. The no-effect check comes first, so a remove of an
    absent row is never refused as held or protected. `SimSize` cannot be removed (3.5);
  - deleting an object already deleted behaves the same way, noting `AlreadyDeleted` (7.5);
  - a `Delete` is refused with `Held` if any object of its subtree is held by anyone but the author; the author's
    own holds on the subtree end with it (7.2);
  - only instance 0 is accepted in M1; any other instance is `Invalid`;
  - `Create` carries no class: an edit makes only `World` objects (3.1);
  - `Copy` copies every row except `BodyState`, refuses a subtree that holds a `Hand`, and gives the copies the
    copier as creator. It checks, in order: the cap on its declared `size`, then the size against the subtree
    (7.1), then index overlap, protections and hands;
  - a `Copy` with `size` 0 is `Invalid` (a subtree always has its root), and the object cap's refusal is
    `TooLarge { limit: 65_536 }`;
  - the edit payload has no format version byte. That is fine while no encoded entry outlives a build; one must
    be added before entries are stored across builds (@chunks-reviewer's note on f1a720b2);
  - `Undelete` restores the subtree of that one delete: the delete's tombstones below the id, by their recorded
    parents and places, each at the place it had (3.3);
  - the depth-limit refusal is `TooDeep { object, limit }`;
  - the inverse is the undo ops in reverse order, with a `Version` precondition on the last version the
    transaction set on each row it wrote and that still exists, and the zero version on each row it left removed,
    so a revert re-adds a row only while it is still absent (@design-reviewer's Medium 2). A row the transaction
    added and removed again leaves nothing in the inverse. A revert that re-adds a removed row is an edit adding a
    row where there was none, so the row comes back as a new instance with a new tag, and a `RemoveRow` naming the
    old tag is then `NoEffect`. Tags do not survive a revert, and a merge (pe-diverge) must not expect them to
    (@design-reviewer's Low on 5b10293a).

### 7.7 Outcomes

Every entry the world model applies returns one `Outcome` (plan S2):

```rust
pub enum Outcome {
    Applied { created: Vec<ObjectId>, overwrote: Vec<Version>, notes: Vec<Note>, inverse: Vec<Op> },
    Refused { op: Option<u32>, reason: Reason },   // Stale{..}, Deleted{by}, NoPermission, Invalid{field}, ...
}
```

- `inverse` is the ops that undo this transaction (@api-eng's O4): the prior rows it replaced, deletes of what it
  created, and an `Undelete` of what it deleted (within the tombstone window; 7.5).
  WorldApi's one-step revert submits it as a new transaction, with `Version` preconditions on the versions this one
  set, so a revert after someone else's edit is refused as stale rather than undoing their work.
- `Note` includes `Orphaned { deleted_by }`, `AlreadyDeleted { by }` and `NoEffect { op }` (7.6), and `ScriptRemoved`
  (7.9a).

Outcomes are a function of the state and the entry, so every machine computes the same ones, and a replay gives them
again. They are not themselves hashed: the state they produce is.

### 7.8 Protections

The user (V1): "simple protections can exist for objects the same way resonite functions". With
@api-eng (its O7) [I]:

- A `Protection` row names an owner (`MemberKey`). It protects its object and the object's subtree. Where one lies
  inside another (the outer added later), the nearest at or above an object decides for that object, in a running
  world and in saved content alike.
- **Who may protect an object** (@coordinator-opus's ruling U5, filling a gap in V1 that
  @chunks-reviewer found): only the object's creator, meaning the author of its creating entry, or the member who
  imported it, may add a `Protection` to it, and only with themselves as owner. An agent acting for that member
  counts as them. Anyone else's attempt, `EDIT` or not, is refused with `Protected { owner }` (one reason, which
  WorldApi reports as `protected`).
- So each object records who created or imported it: a `creator: MemberKey` field in `Node`, set by the creating
  edit (for a `Copy`, the copier; for an import, the importer; for world logic, `LOGIC`) and never written after.
- **Auto-protection** applies on import and on creation only, never later. Wearing an avatar never claims or
  protects it.
- Adding a `Protection` inside someone else's protected subtree is refused too.
- **A saved home opens with what was protected in it,** by whoever protected it, also inside another one's. No edit does that: the home is
  put in by no player. Until 2026-12-25 such a thing was left out, and the page said that it couldn't be opened.
  [not run yet: `tests/content.rs`, `what_is_protected_in_a_home_opens_with_it`]
- A member who is not the owner may not: `Copy` a protected object (or a subtree containing one); remove or change
  its `Protection` row. Such an op refuses its transaction with `Protected { owner }`.
- **Nor may they take a thing out from under it** (@coordinator-opus, 2026-12-24), or they could copy it afterwards. A thing
  without a `Protection` of its own is refused in the same way, if afterwards the nearest one above it isn't the same
  owner's:
  - by a `Reparent`, also one that ends at the top because the place it names was deleted (7.5);
  - by an `Undelete` that brings it back to where that one's protection isn't, in its old place or at the top. Its tombstone
    says whose it was under at the delete (7.5), for each object that comes back: what was above it may have moved since
    (@design-reviewer, 2026-12-24). If the owner has taken the protection off meanwhile, only they bring it back.
  Three things stay allowed: a move between places that the same owner protects; a move of a thing with its own
  `Protection`, which goes with it; and **whoever made a thing takes it out again**, else anybody's lamp would be stuck once
  its maker or somebody else puts it into a protected folder. For that, all that loses the protection has to be the
  author's own making: what somebody else put on the lamp stays, unless it has a `Protection` of its own.
  Being an admin gives no right to it, but an admin may delete. [V `tests/protection.rs`]
- Every other edit stays under the ordinary role permissions, so an admin can still delete a griefing object.
- One exception (8.1, agent powers, a later slice): an admin may clear `Protection`'s lock flag, and only that
  flag, so a departed owner's grab-and-push lock does not bind a shared object forever.
- Later (M5): wearing, saving, exporting and fetching the assets of a protected object, under the same owner rule.

### 7.8a Guests: whose a thing is, and how much they may make [I]

The user, 2026-12-08 and 2026-12-23: whoever isn't let in as an admin may build, but not touch what others made. The
design is @gnosarium-ux's (`guest-design-builders.md`), the limits agreed with @engine-architect; code `guests`.

- **The rights** are bits of a member's role (`perm`): `EDIT` to edit at all, `OTHERS` to change what others made, `SCRIPT`
  to commit scripts, `ADMIT` to let players in (membership's), `AGENT`. `ADMIN` holds them all, whatever bits are beside it.
  A **guest** here is whoever lacks `OTHERS`.
- **An object is its creator's** (7.8). What world logic made is nobody's. Without `OTHERS`, an edit is refused with
  `NotYours { object, maker }`, naming the first object in the way, unless
  - every object it writes, hangs elsewhere, deletes or brings back is its author's; a delete looks at the whole subtree;
  - every object that it takes out of play is its author's: one that goes off (3.2c), or becomes a folder's content,
    which nobody can grab (7.1), whether by a switch, a `Folder`, a name or a move. Bringing back into play is allowed, and
    moving or scaling an object along with what others put on it;
  - whatever it makes, copies or hangs elsewhere goes to the top, under an object of its author's, or under one of world
    logic's, such as `/Spawned`.
  **Starting, pausing and winding** what plays on an object is using it, not changing it: a write of a `Playback` that
  is there and that keeps all but its position and whether it plays needs no right at all, `EDIT` included, of a
  member, whoever made the object. Nor does its undo. Copying needs no more than before, and the copies are the
  copier's. A value a player publishes for themselves on a per-player field is no change of the object. A script needs
  `SCRIPT`, and one that is there already needs `OTHERS` unless it is the author's own.
- **Whose a script is** its version says (`by`): who committed it, and whether they were a guest then. That counts for as
  long as the version is there, so a game goes on when the admin who added it leaves or loses the role. **The same source
  committed again stays whose it was:** any member's machine starts a saved domain's scripts, and a guest's would come back
  as an admin's otherwise. Another source is its own author's. A home's file keeps `by`.
  - A guest's script puts nobody with `place_player` but the guest who added it; for anyone else the command is refused and
    the script goes on.
  - When the scripts together do too much work, a guest's is stopped first (logic.md 4.5).
  - A guest may have 16 of them here (`MAX_GUEST_SCRIPTS`), running or not. One more is refused with `GuestLimit`.
  - A guest who takes their own script out (7.9a) takes no object with it that somebody else made: it is refused as over
    a protected one.
- **What a script makes is its spawner's maker's,** the maker of the object its call ran on, whoever added the script. If a
  guest made that one, what the script makes for it has a `Made` row and counts, and a create or copy past a limit does
  nothing, as at the script limit; the script goes on. So the tower game's pieces stay nobody's.
  - **A copy of what a guest made, in whole or in part, is that guest's,** whatever object the script runs on (the first
    guest's in the order of the subtree). It carries the other scripts on it with their data, and as an admin's it would
    reach what the guest can't.
- **Trust goes with the object, not with the script.** Whoever puts a player's script on a thing of their own trusts its
  later versions too: the player may change it without asking, and what it makes there doesn't count for them. It still
  puts nobody but its player with `place_player`.
- **On a guest's object a script reaches what that guest could change by hand.** A `destroy` there is refused, and the script
  goes on, if somebody else made any part of what it takes or of what it leaves behind as a root. Otherwise a guest could
  copy an admin's script and point it at an admin's things. `ctx.set` (logic.md 3.3b) answers `NotYours` there for anything
  that guest didn't make. For the same reason `place_player` moves only that guest there:
  a copied teleporter would take anyone wherever the guest likes. Whether the maker was a guest is what the object's `Made` row
  says, so it holds after they left, and after they became something else.
- **A method runs with its own script's rights** (logic.md 3.8), also when a guest's script calls an admin's. So a teleporter
  whose method takes a player moves whomever a guest's script names. A method that shouldn't do that for everyone has to
  check it itself.
- **What a guest makes is counted.** Each such object gets a `Made` row (id 35), which no edit writes: the 64 m cube it was
  made in, by its topmost object's place on the domain's own grid, and whether it is a **thing**: one that stands under
  nothing its maker made. An object made with `OTHERS` has none.
- **The counts are a table** (`GUESTS`): key the maker's 32 bytes or the cube's three `i64`, big-endian; value things `u32` ‖
  parts `u32`, little-endian. They change with the rows, so counting never goes over the world, and they are values of their
  own, so that a machine may one day hold a cube without everything in it. The table is one leaf: an edit that makes,
  hangs elsewhere or deletes an object of a guest's copies and hashes all of it, about 50 bytes for each guest and
  each cube with guests' things; no other edit and no frame looks at it.
- **In a world of which everybody has a part** (3.5a) nobody sees all that comes and goes (code `guests`, pe-replica
  `replica/counted.rs`). So the table says what guests had made as the step began, and changes at its end.
  - **What came and went in the step** is noted with its place: where it was as the step began, where it is if it is new, and for
    what a script made, where the object is that the script made it for. With it go the cells that the entry names which did it.
    Whoever is present in all of them, or linked to them, knows of it.
  - **They tell everybody else,** and whoever hasn't had them for a minute, as of the next frame, like things that come near
    (3.5b): kind 3 ‖ how many cells `u16` ‖ these in order ‖ for each maker and cube, in order, `maker 32 ‖ cube 3 × i64 ‖
    things i32 ‖ objects i32`. Its name is a hash over the cells. What is told takes the place of what somebody worked out for
    the same cells, so it counts once.
  - **At the end of the step** everybody puts in what they worked out and what they were told of it. So the table is the same
    everywhere, and is compared as part of what is common (agreement.md 3b).
  - **Against a limit** counts the table and what came and went in the same places in this step. In one step a guest can so pass a limit
    by what they make in several places at once.
  - What rests on a guess is told to nobody.
- **The limits:** 100 things and 2,000 objects for each guest; 500 and 10,000 for all of them together in one cube. An edit
  that makes more and ends past one is refused with `GuestLimit`. A thing keeps the cube it was made in, so carrying it
  changes nothing, and deleting it makes room there. A merge takes O's verdict on them, as on the other counts (9.3).
- **A saved home keeps who made each object,** and a guest's cube (`savelog`). Older homes' objects are world logic's.
  Nothing else that is saved or copied names a maker: players pass it on.

### 7.8b Everything one player made goes at once [I]

An admin's button, for after a guest has left a mess. The design is agreed with @engine-architect and @gnosarium-ux; code
`cleared`.

- **`Input::Clear { maker }`** (tag 20) has the maker's key and nothing else, so it is as small for ten thousand things as for
  one, and it needs nobody to have the whole world in hand. Only an admin's applies (`NoPermission` otherwise); world
  logic's key is `Invalid`. Phase 1. It names no object.
- **What goes** is every thing of that maker's that is here at its step, wherever it is, on somebody else's too. A thing is the
  topmost object they made: one with another of theirs above it, past what world logic made, is a part of that one.
- **What stays, whole:** a thing with something in it that somebody else made, one of which anybody holds anything, and one with
  a player's body or hand in it. What world logic made in it, such as a script's parts, goes with it. So does whatever is
  switched off or a folder's content. A thing of theirs that is on somebody else's thing in a thing of theirs goes by itself.
  A group whose list of children isn't whole on a machine that has a part of the world stays there as a guess (3.5a): it can't
  say whose things are in it. In a domain with a range it goes as in 7.5a: what somebody else made in it stays, and so does what
  comes by itself, which goes by itself if it is that maker's.
- **It goes as in a delete** (7.5), with tombstones, so what is added to it too late is orphaned, and an `Undelete` brings one
  thing back within the minute. Nothing refuses it for the tombstones' room (6.6): where those of a cell would grow past
  their limit, a thing leaves only traces (7.5), and what comes too late for it is refused `Unknown`. Guests' counts follow
  (7.8a).
- **The outcome says nothing of what went,** and the entry reads only its author's right. So in a merge it comes out the same
  in both copies, each of which takes out what it has (divergence.md 9.3), and nothing is put back for it. Whoever asks how
  much would go or stay asks `World::made_by` first.
- **A player who was cut off then** keeps what they made after it: an entry stamped later is applied later.
- **The table** (`CLEARED`): the maker's 32 bytes to the step (`u64` little-endian, counted over all sessions) of the latest
  one. It is for objects that stood still or weren't here at that step, once a world steps in parts: before they go on,
  `World::clear_late` takes from them what every maker's row says since the step they stood at, the oldest first. A whole
  world never needs it, and a home's file doesn't have it. One row for each player ever named.
- **Its cost** is one look at every object, once for each press, and what the deletes cost: it is an admin's act, not a frame's.
  A replay looks again, and one that would step only part of the world steps all of it for such an entry
  (`pe_world::reads_all`).
- Tests: `everything_one_player_made_goes_at_once`, `a_clear_depends_on_nothing_but_the_right_to_it`,
  `what_stood_still_loses_the_same_when_it_goes_on`, pe-replica `a_box_falls_when_what_it_lay_on_is_cleared`.

### 7.8c A place is put back to how a saved version has it [I]

An admin's, for after two histories were joined and it went wrong (3.5d). The design is agreed with @engine-architect; code `back`,
`called`. An admin's machine compares the place as it is with the version and writes ordinary entries, so nobody else needs the
version.

| What is there now | What becomes of it |
|---|---|
| is in the version, just the same | it isn't touched |
| is in the version, but otherwise, elsewhere, in somebody's hand or gone | it comes back as the version has it, at rest |
| isn't in the version, and was made at or after the parting (`Node.made`, 3.3) | it goes |
| that side had removed it | it goes |
| is older than the parting, and neither | somebody brought it here, so it stays |
| somebody holds it, and it isn't in the version | it stays |
| a player's body | it stays |

- **`Op::Bring`** (tag 25) makes an object with the id, the creator and the `made` it had. If the id is here, it is taken out first. Only an
  admin's applies, and once all began anew (3.5f) also that of whoever may change what others made: there it brings back what nobody has any more, also in a game without its admin. One with the id of a player's hand or body, or right under a body, is refused by the ids alone (2.1), wherever that is.
- **`Input::Calls { by, cells, ids }`** (tag 26) is signed right behind that edit, for the same frame, and everybody gets it, wherever
  they are. Whoever has one of these things as something else than what the edit `by` brought takes it out. So a crate that was
  carried 500 m away doesn't stay there as a second one, and the machine that puts it back needn't know where it is. An entry names at most
  4,096 things and 64 cells. What hangs on a called thing and wasn't called itself stays where it is, without a parent.
- **The edit first, then the call:** the edit goes only to who has one of the places (3.5b), and the call names the cells to which it brings
  things. Whoever is in one of them and lacks the entry before the call asks for it at once (agreement.md 4.0). A call whose edit
  was refused by those who have the place isn't signed: the edit is tried on the world as it is first. If agreement takes the edit and
  not the call, the call is signed again before anything else.
- **A folder comes back with what was in it,** also if it was only moved since (7.1). What was put into it since goes or stays like anything
  else; what stays lies beside it then, without a parent.
- **A protection comes back too** (7.8): the row's owner has to be the creator that comes with the thing. Into a group that somebody
  protects by now nothing is put: it comes back beside it, where it stood.
- **What a script kept on a thing** comes back if the domain still has the script in the same form. The admin reads how much doesn't.
- **In portions** of about 64 KB, each with its call, and the next as soon as the admin's own world has the one before, at most one a
  second. It waits for nobody, so it goes on while somebody is slow or comes back. What touches or is linked in the version is one portion, or
  the top of a tower would be there before its foot, and so are two where something that goes overlaps things of both: none needs another
  one to be final. Only if two such are too large for one entry the first alone takes that out. So whatever ends it halfway, a thing is as it
  was or as the version has it, never missing. The rest is worked out from the world as it is, which is also what pressing again does.
- **Whether a portion was taken** shows once it is settled, by its edit's outcome, not by what is there: others may have changed all of it by
  then, and that stays. One that was refused after all is brought once more, and nothing else is brought or taken out with it. If that
  fails too, the admin reads how much is missing and that the version still has it, wherever they are in the game by then. A later press that says something of
  the same things counts for them. Whoever leaves before all of it is settled reads that it isn't final. Settled is what the statements of
  those who are here have settled, so a player who has crashed holds up none of it. If somebody who was gone comes back with something that has
  a portion refused, that shows as well, and it is brought once more like any other. If the admin's own game takes over the others' world
  meanwhile, and that doesn't say what became of a portion, what is missing of it is only named: somebody may have taken it out since. Something
  that only the earlier of two versions has is brought once more after the later press too, since the later one says nothing of it.
- **It ends.** What came back once isn't compared again for that press, or a thing that falls or that a script moves would be brought for
  ever, and nothing after it. What wasn't taken twice, what the domain refuses and what is larger than an entry (1 MB) is left out, each
  by itself, and the admin reads why.
- **What was made since and is somebody's own stays** if something older of others hangs in it: nobody but its owner takes that out (7.8).
- **What goes, goes at the end,** as an ordinary delete. Only what overlaps a thing that comes back goes with that portion.
- **The table `CALLED` (22):** the id to the step (`u64`, over all sessions) at which it was called last. A place that stood still or
  wasn't loaded loses those things when it goes on (`World::call_late`), as with `CLEARED` (7.8b). At most 65,536 rows, the oldest go first; so
  after that, a place nobody had been in since could bring a second one. The home's file keeps it.
- **Its cost** is the admin's machine's: one comparison of the place, on a thread of its own, for each portion. The others apply an edit and
  look up its ids.
- **The version of how it was before** says as removed what the world knows to be deleted then, so putting that back takes out again what
  came back. What was only carried away isn't among it.
- **What the others read** (pe-app's `put_back::told`), once for all portions: whoever is in one of the cells that a call names, that the
  admin is putting this place back, and to whose version, which the edit's label says; and whoever holds one of the called things,
  why they lose it, wherever they are.
- Tests: `tests/putting_back.rs`, and pe-app's `put_back`.

### 7.9 Scripts in the world (slice D) [I, for review: r2]

logic.md's N4, N5 and N13, under @coordinator-opus's rulings (with @fable-reviewer's third shape), and @design-reviewer's and
@chunks-reviewer's reviews of r1. A script attaches to an object by
an implicit **tag** component; there is no binding row and no spawn mark; component ids hash the version (3.2).

- **Ids.** `pe_world::script_component_id(V, name, fields) -> ComponentId` is the one derivation: 3.2's formula,
  with the name length-prefixed (`lp(name)`, 6.6's) and the schema hash of the description built from the name
  and fields (6.6, no id). `Register`'s check and
  pe-replica's binding both call it; pe-logic does not depend on pe-world, so pe-replica derives the ids from V and
  the manifest and passes them to `Loaded::bind`. The modules row's id list is then a cross-check, in id order
  where `bind` wants manifest order.
- **In a domain with a range (3.5b), what changes the scripts holds nothing else:** a `Register` with its commit, an attestation, a
  removal, and the like, a player's shader too (7.9c), without preconditions. Anything about an object goes in a second edit. Whoever
  lacks the object could judge neither and would miss the script, though everybody has to have the same list. It is refused by its
  bytes alone (`Transaction::mixes_scripts_and_objects`), as `Invalid`, by everybody alike. World logic's own drafts are free of it.
  [V `tests/script.rs`, `with_a_range_a_script_and_an_object_come_apart`]
- **The tag.** Every script version declares one zero-size component of its own, named `"pe.tag"` (an SDK name is
  a Rust identifier and has no `.`, so it never clashes), its id derived like the version's other components.
  `Register` refuses `.` in any other component's name, so no script component can pose as an engine one, which
  the manifest names `pe.X` (@chunks-reviewer's code Low 1).
  Attaching a script is adding its tag (`SetRow` with empty row bytes); detaching is removing it (`RemoveRow`), and
  the script's other rows stay. Every system binds the tag implicitly, so an object may run any number of scripts.
  pe-sim allows zero-field components and empty row writes for this (10).
- **The marks.** A version with pure links, or with systems that wait for a change, has one more component nobody declares,
  `"pe.marks"`: for each of them a `[u32; 4]` under its name, which says what it last saw on the object (logic.md 3.7,
  3.5b). They go when the script's tag is removed, and wherever the script stops running or runs again because an object was
  switched, moved, or made a folder or none (3.2c, 7.1; logic.md 3.2a). pe-logic's manifest decoder
  adds it, so it is registered, re-keyed and removed like the version's others, and `Register` takes that name only in
  that layout. It differs from them in four ways:
  - an edit that would write or remove it is `Invalid`, and no field of it can be per player;
  - `Copy` and a script's `copy` leave it out, since it says nothing of another object, whose references may be others;
  - a re-key that drops or empties one reports no loss, since it is nobody's data;
  - the view, the editor and the agents' interface never show it.
- **Where it is stopped.** Every version has one more component nobody declares, `"pe.stopped"`: a row on each object the
  script failed on (logic.md 3.6), with the domain's step (`u64`), the fault's code and the system's index (`u32` each). It
  is treated like the marks in all of this, except that a re-key drops it: a new version starts on every object again.
  - **Its row version** is the attaching entry and op, like any `SetRow`, so a precondition can name it; a tag a
    script's create added (below) has the zero row version of a row no edit added (7.6).
  - **It needs the object's edit right** (item 3): adding or removing it is an ordinary row write under 7.6's
    permission checks and 7.8's protections, so a script cannot attach itself to someone else's object.
    Protecting an object later keeps the tags already on it; its owner removes them to revoke the consent
    (@chunks-reviewer's r2 L3).
  - **Never on a hand** (@design-reviewer's r2 Low 2): adding a tag to an object with a `Hand` row is refused
    `Invalid`, so no script can move a hand outside 8.1's input rules (reach, speed, claims following the hand).
  - **A script's create** gives the new object the script's tag as well as the row it carries, so the script sees
    its own spawns (logic.md 3.3). In v0 a create carries only the script's own components (@iter-bench).
- **The destroy right** is "objects carrying the script's tag" (logic.md 3.3). A script's destroy removes the
  object and every tagged object beneath it that is not under an untagged one; each topmost untagged descendant
  (someone's add-on) becomes a root in place, keeping its world pose and its subtree (the orphan rule). A member's
  `Delete` is different: it carries the member's own rights and takes the whole subtree (7.5). Destroys leave
  tombstones (9.2a), so `Undelete` and the user's delete-order rule hold for script destroys too.
- **Writes.** A script writes its own components and the engine components marked "scripts may write" in 3.2, only
  on objects carrying its tag; the owner's consent to the tag covers the writes, on protected objects they own too. Each written engine row passes `World::check_script_row(component, object, bytes)`, which runs
  the edit path's per-row checks with no author: row validity (`Light`'s angles, `Transform`'s range and
  normalisation, field rules). A refusal faults the script's call (the runner's
  `InvalidRow`, code 11), never clamps. **A `Transform` write on a held object is refused, not a fault** (D3,
  @coordinator-opus): the holder's pose wins, the row keeps its value, the runner reports it, and the script runs on,
  since a script can't see holds and a fault would let any player kill it by grabbing. pe-world exports the table of
  engine components a script may name: the
  manifest name (`pe.Transform`, `pe.Light`, `pe.Material`, `pe.Standard`, `pe.Sound`, `pe.Renderer`, of which scripts may write only
  `active`, and the read-only ones, `pe.Collider` and `pe.Body` among them), the id and the mark.
- **Physical commands** (G2, G3 of the tower world, v0.1.2; @ticket:primordial-engine/tower-gaps-g2-g3-logic-places-bodies-seat-return;
  @coordinator-opus's rulings after @fable-reviewer, agreed with @world-model and @vdw-physics). A script places
  bodies and makes physical objects only through three commands, never by writing `Body`, `Collider`, `BodyState` or a
  player body's rows. Each goes through the world's side, `pe_world::acts::StageActs`, which takes its sets when the
  stage starts and keeps every effect in the store, so a faulting call undoes them with the rest (9.2a).
  - **Refused or faulted** (D3). A target or source that no longer exists (a leaver's body, a destroyed
    cannonball), a held target, a live source, and a copy past the world's limits are **refused**: the command does
    nothing, the runner reports it (`StageReport::refused`) and the script runs on, so a disconnect or a grab never
    kills a game script. A target that exists but is the wrong kind **faults** the call (`BadCommand`, code 12).
  - **`copy(source, at, rot, linear, angular)`** (a `creates` command) copies `source` and everything beneath it as
    a new root at `at`, turned by `rot` (a unit quaternion within 1e-3, else a fault; nothing is normalised). The
    root's `Transform` is the new pose with the source's world scale; every other object keeps its local
    `Transform`. **The copy carries the source whole**: every row the edit `Copy` copies (7.1), other scripts' tags
    and components included, its links to its own parts naming the copy's (7.1), less `Node` and `BodyState`. As with the edit `Copy`, its
    per-player field-mode rows (which live outside the store) are not copied; copying them for both is later. The
    copying script's tag is added to every copied object, so the script can destroy the copy. Its `SimSize` is the
    source's (not 3.5's spawner rule). The ids are `ObjectId::spawned(line, row's object, frame, n)` from the same
    per-spawner count as a create's, one per object in subtree order; an id already taken, or with a tombstone (as
    for the edit `Copy`), refuses the copy. A refused copy still uses its ids: the count only grows, so the next
    create's ids don't depend on whether an earlier copy was refused.
    Every dynamic body of the copy starts with `linear` (m/s) and `angular` (rad/s), world frame; **angular is per
    body**: each copied body spins about its own centre of mass.
    - **Its source, for now, is inert** (under a template folder or a `Folder`, 7.1): a live source is refused. That
      is a v0.1.2 limit, not the contract: copying any object comes later (the parity principle).
    - **A copy never makes a marker** (@world-model): the set of inert objects is fixed for a stage, and the destroy
      guard relies on it. A source that is a template folder's root, or whose subtree (itself included) holds a
      `Folder` row, faults. So does a source named as a template folder: its copy would be a root of that name.
      (Only the copy's root becomes a root, so a name further down makes no marker.)
    - A source whose subtree holds a `Hand`, `Player`, `Protection` or `Limits` row faults. For `Protection` this is
      deliberately stricter than 7.8, which lets the owner copy: a script has no owner identity. A copied `Limits`
      row could change the world's limits, which only an admin may (7.1).
    - More than `MAX_COPY` (4,096) objects faults (host work fuel doesn't meter); past the world's shape limit is
      refused.
  - **`set_velocity(object, linear, angular)`** (a `physics` command) sets a body's velocity at its centre of mass,
    world frame. The object must carry the script's tag and be a live dynamic body (else a fault); gone or held is
    refused.
  - **The velocity limits**, for both: finite, at most 400 m/s (box3d-fork's `maximum_linear_speed`, as a throw's,
    8.1) and at most an eighth of a turn per frame; past them the call faults, nothing is clamped.
  - **`place_player(body, feet)`** (a `physics` command) puts a player body's feet at `feet`: any player, by any
    running script (D2; release note: "scripts can move players; whoever can edit a world can commit one"), but a
    guest's script only the guest who added it, and any script on a guest's thing only that guest (7.8a). The target must have a `Player` row (else a fault); gone is
    refused. pe-world writes the body's `Transform` (position only) and `Player.prev_feet` as world logic, so the
    jump adds nothing to a grab's reach slack (`moved`); pe-replica then puts the player there at rest (8.2).
- **A superseded version's ids** (@chunks-reviewer's M1). An edit that adds or writes a row, or adds a tag, of a
  script component whose asset's current version doesn't list it (an author who resolved names before a commit
  they hadn't received) is refused as `Stale { precondition: OWN_CHECK, current, winner }` with that asset's
  modules row version as `current` and its entry as `winner`, so the author re-resolves. The registry names each
  script id's asset (6.6). Removing such a row or tag is allowed, for cleanup.
- **`Register { components }`** comes only in a transaction with one `CommitScript`, and registers that version's
  components, the tag included, under the commit's asset. Each id must equal `script_component_id(V, ..)` and none
  may be below 2^32 (`Invalid` otherwise). An id already registered with the same description and asset is a
  no-op; with another description or asset, the transaction is refused (a collision). The registry is a world
  table (5.4), rolled back like the rest; registered ids are never removed. One whose script was removed (7.9a) may be
  registered again by any asset, with the same description, and is that asset's from then on.
- **`CommitScript { script, base, source, archive, toolchain, sdk, author_module, activate_at, local }`** needs `EDIT`.
  - **`script` is an `AssetTarget`** (@coordinator-opus, after @fable-reviewer):
    `Existing(id)`, an asset the world knows (a current row, an idle entry, a pending record, a voided first version's
    included, so its author can re-commit it, or a removed script, 7.9a), or `New(k)`, a new asset whose id the world derives from the creating entry,
    `script::asset_created(line, author, chain, seq, k) = Hash("pe.asset", line ‖ author ‖ chain ‖ seq u64 ‖ k u32)`,
    from the same coordinates as `ObjectId::created` under its own domain tag, so an asset id never equals an object
    id. No op names a new asset's id, so a modified client can't squat on another's pending id; `Existing` with an id the world doesn't know is refused `Invalid`. The id is known before the
    entry is signed: the client computes it with `script::asset_created` from the coordinates it is about to sign.
    `k` is free, as for objects' `New(k)`. A re-sent entry gets a new seq, so a new id, its dependents rewritten by
    `k` (api.md 9.4). The asset design's shared entries derive from the creating entry's id instead
    (assets-on-objects.md, BLAKE3(entry id | index)); both are unique per entry and index, and the coordinates are
    used here because they are known before signing. Wire form: `u8` 0 then the id (32), or 1 then `k` u32.
  - **The source comes first, before any op of the transaction** (logic.md 4.1a; @coordinator-opus). `archive` is the version's source, a canonical archive, carried inside the entry; `source` is
    its reference, derived from it when the entry is decoded (only the archive is encoded), so the two never
    disagree. Over `MAX_SOURCE_BYTES` (256 KiB) the transaction is refused `TooLarge { limit }`, judged from the
    length alone; then `pe_world::script::check_source` must accept the bytes, or it is refused `Invalid`. Either
    way nothing changes and the old version keeps running. `check_source` is consensus code: what it accepts
    decides which commits apply, so it changes only with pe-world's apply rules, and its tests pin accept and
    refuse on exact bytes (a case-collision pair, a reserved name, a non-ASCII segment, `..`, a duplicate,
    unsorted order, an archive over the cap). pe-logic's build service runs the same function before it unpacks.
    The rules are 4.1a's: the magic `pe.src.v0`, files in strictly ascending byte order of path, every path `src/`
    then segments of 1 to 64 bytes of `[a-z0-9_]`, the file segment a 1-61-byte stem plus `.rs`, a whole path at
    most 128 bytes and 8 segments, `src` included (so it unpacks inside Windows's `MAX_PATH`), no Windows
    reserved stem, `src/lib.rs` present, every file UTF-8 (`Cargo.toml` is not in the archive: the build service
    writes it from one template).
  - **The bytes come from the entry on every path that applies a commit:** live, a re-simulation after a late
    entry, rung 1's replay, and pe-diverge's bundle replay all hold the entry and so the archive. Nothing may move
    the source out of the entry without moving this check with it.
  - `activate_at` must equal the entry's frame stamp (logic.md 6.1); anything else is `Invalid`. Only the submitting
    machine knows the stamp, so a client leaves it at 0 and that machine sets it as it stamps the entry
    (`Transaction::set_activation(frame)`, which stamps every `CommitScript` of the transaction; api.md 7).
  - `base: None` makes a new script and is refused as `Stale` if the asset has a row. `base: Some(v)` must equal
    the row's version, or the op is refused as `Stale { precondition: OWN_CHECK, current, winner }`, with the row's
    version as `current` and its entry as `winner`: the loser rebases (R7).
  - **V is the source archive's hash** (`source.hash`). A commit whose V any other asset has ever had is refused as
    `Invalid` ("same version as asset X"), since the two would share every id, tag included (ruled item 2 and: any V it ever had; to revisit with logic on objects, where a copy is a
    reference). The check is exact and costs no history: V's tag id is registered, under another asset. A removed
    script's versions don't count (7.9a).
  - **V equal to the base's V** (a toolchain or SDK change only) re-keys nothing and moves no row version: the op
    only rewrites the modules row (L4).
  - **A local script's commit** (logic.md 7.5; op tag 17, the same body as a shared one's 9; `CommitScript::local`)
    waits for nobody. Its version replaces the current one in the entry itself, from the commit's frame on: the re-key,
    the per-player tables, the pins, the declared modes and the row, whose `local` mark is a flag of the table's value
    (6.6). Everything it changes comes from the entry, so no machine's build matters to it.
    - The base, `Register`, the source and the re-key's limits are judged as for a shared commit, on the state the move
      then runs on, so it can't be blocked later. While a commit is pending it is refused `Stale`; a voided one's record
      goes, as when an activation replaces it. `AttestBuild` and `BuildFailed` for it are refused.
    - Its footprint names every live row it moved, under the old component and the new one, so the record ceiling
      counts them (6.6), and carries the re-key's report. `World::end_frame` reports the commit among the frame's
      activated ones, so its author is told as of any other (api.md 7).
    - With the base's own source it re-keys nothing and only the row changes: that is how a script changes kind. A
      shared commit over a local version is an ordinary pending one, and the local version stays until it activates.
    - Like any commit it has no inverse. The inverse of an edit that also wrote rows of the old version names
      components that are gone, so undoing that edit is refused `Stale`.
    - `World::shared_modules` leaves local rows out. Whatever decides something shared reads that: what a step runs,
      which modules a machine must hold before it signs, and what a joiner builds first.
  - **The op writes a pending commit, not the row** (logic.md 6.2a; @coordinator-opus), unless the script is
    local: version = this entry and op, the author, the source, the hashes, the component ids, `c` = this frame, the
    deadline `D = c + attest_window(source.len, hz)`, the voters at `c` (the governance members now, in
    key order; `q` is the quorum over their count), and the author's own attestation stamped `c` if the author is a
    voter. Nothing re-keys and nothing runs yet. A new script, shared or local, in a world that already has `MAX_SCRIPTS`
    (256; logic.md 4.4) is refused `TooManyScripts { limit }`, after the base is judged. A second commit to the asset while one is pending is refused
    `Stale`, with the pending commit's entry as `winner`. The re-key's limits (`MAX_REKEY_ROWS`, the loss rule) are
    judged now, so the author hears at once, and again at activation.
  - **`AttestBuild { script, version, module }`** is a voter's statement that its build of the pending V passed
    every check of logic.md 6.2 step 3 and gave `module`. It is the only op of its transaction, with no
    preconditions, and needs no `EDIT`, only a place among the pending commit's voters. It is refused `Stale` if no
    commit of that V is pending (none, another V, activated or voided), and `Invalid` for a module other than the
    registered `author_module`, a non-voter's, or a voter's second. A refused attestation changes nothing; its
    signed entry stays in the log as the evidence. A counted one records the voter and its stamp, and supersedes the
    voter's own counted `BuildFailed`.
  - **`BuildFailed { script, version, reason, toolchain, sdk, module }`** is a voter's statement that its build of V
    failed, after its local retries (logic.md 6.2 step 3, 6.2a item 2; the user's build-asymmetry rulings). `reason` is a `BuildFailure`: `Compile` (1), `Refused` (2, 6.2b's dep-info check),
    `Cap` (3), `Mismatch` (4) or `Local` (5); `toolchain` and `sdk` are the failing machine's hashes, and `module`
    the hash a `Mismatch` built, present exactly for a `Mismatch` and never the registered `author_module`, or the
    failure is `Invalid` (@chunks-reviewer's L1). It never carries compiler output: the entry goes to every member
    and stays in the log, and a compiler's message can carry local paths. A slow build is never a failure; nothing in
    the world times one out. Like `AttestBuild` it stands alone in its transaction and needs no `EDIT`.
    - **On the pending commit at V** it is counted, one per voter, with its stamp and reason; `Invalid` for a
      non-voter's, a voter's second, or one after the voter's counted attestation ("a failure after a success is
      refused"). The voter's later `AttestBuild` supersedes it while the commit is pending.
    - **For the asset's current version** it is a record only and changes nothing: the log's statement that this
      member split off (logic.md 6.2 step 3; Q2 (a)). The split itself is the member's own leave (2.4), posted by its
      replica; pe-world never removes a member. `Invalid` from a non-member.
    - **Otherwise** it is `Stale`, as an attestation is: no V pending or current, or a voided commit's (nothing
      changes a void).
  - **`end_frame(f)` activates, then voids** (in asset order). A pending commit with at least `q` counted
    attestations, so `F` is the `q`-th smallest counted stamp, activates at the end of `F`: the re-key below, its
    limits judged again for the author, who must still hold the rights the commit took (7.8a), and then the asset's
    row (version = the commit, the hashes, the component ids, `activate_at = F + 1`, no faulted mark, `born` copied from the current row or idle
    entry, or the domain's step at `F + 1` if there is none), so the new version runs from `F + 1`. A
    re-key now over `MAX_REKEY_ROWS`, or now losing data on an object its committer may not edit, voids the commit
    instead, as `RekeyTooLarge` or `RekeyBlockedAtActivation`, and an author who has lost one of those since the commit
    voids it as `AuthorRevokedAtActivation`: revoking someone's rights stops their pending code too
    (@coordinator-opus). Otherwise **the shared void rule** (logic.md 6.2a item 4, for a leave and a
    failed build) voids it as `QuorumUnreachable` once its counted attestations, plus the voters at `c` who are still
    members and have neither attested nor failed, number fewer than `q`; at n = 2 the other member's first
    `BuildFailed` voids it at that frame's end. Otherwise a commit at its deadline `f == D` is voided as
    `Unattested`. Activation is tested first, so a quorum completed at `D` activates. A voided commit keeps its
    record (the frame, why, and its counted failures) until the asset's next commit replaces it, and the old version
    stays bound. `end_frame` returns what it did (`FrameEnd`: each activation with its re-key report; each void
    (`Voided`) with its kind, its blocking objects for `RekeyBlockedAtActivation`, and who could not build it and
    why, in key order, which is Q1 (c)'s notice to the author; each named by asset and commit), which pe-replica
    publishes as S5's `FrameView.activations`. **A known limit:** any member holding an affected object can void
    another's commit anywhere in `c..F`, where today's rule allowed it only at `c`.
  - **The author's prediction** (logic.md 6.2a option (i); @vdw-physics):
    `World::activate_for_prediction(asset, frame)` performs `end_frame`'s activation of one pending commit without
    the quorum, right after `end_frame(frame)` on the author's own replica, for a history that is only a prediction
    and never one whose roots are voted on. It returns `Option<ActivationResult>`, the type `FrameEnd` gives each
    activation: `Some(Ok(report))` is exactly what a quorum completed at `frame` would do, the pending record
    included; `None` with nothing live pending; and `Some(Err(why))`, a refusal (a blocked or too-large re-key, a
    revoked author), changes nothing and leaves the commit pending, never voided.
  - **The deadline** is `attest_window(len, hz) = ceil(2 · T_module · hz)` frames, `T_module = W_fg + len / R_thin +
    T_build` in integer milliseconds (2 s, 1,000 B/s, 20 s; divergence.md 4.2, @iter-bench): the
    lamp's 1,213 bytes give 2,786 frames at 60 Hz, the 256 KiB cap 34,098.
- **Re-keying** (ruled item 1). A commit with a base whose V differs moves every row
  of the old version's components to the new version's same-named component, object by object, **the tag rows
  included** (or every attached object would detach), at the commit's activation (`end_frame(F)`, logic.md 6.2a),
  all at once, so no frame sees half-moved rows. Each moved row takes the commit as its row version, so an edit that
  read the old row is stale.
  - **Field mapping**, deterministic and identical on every peer: a field with the same name, kind, `count` and
    unit copies its value; a new field, or a same-name field whose kind, count or unit changed, starts at zero
    (a unit is meaning, never copied silently:, L3); a dropped field is gone; a component whose name
    disappears loses its rows. Padding fields (names starting `_`) are always zero and are never a loss. A moved
    row the new description's checks refuse refuses the commit.
  - **A loss is a dropped field or component, or a zeroed field, whose value was not zero** (a field that was zero
    loses nothing). A loss on an object the committer could not
    edit (held by another member, or protected under 7.8 by another owner) refuses the commit, naming those
    objects; elsewhere it applies. Lossless moves apply on every object, others' and protected ones included. Why: every M1 script is world-level, the user's "linked script", so changing it in
    one place changes it everywhere; but an `EDIT` holder on the asset must not wipe a protected owner's data by
    retyping a field. A blocked author can still ship a compatible change (add a field instead of retyping one).
  - **Tombstones are re-keyed too** (@chunks-reviewer's code M1): a deleted object's rows (7.5) move like live ones
    and count in the bound, so an `Undelete` brings back the new version's rows, never ones no system binds. A loss
    there is judged by the protection the object had at its delete, which its tombstone names (7.8 covers the whole
    subtree). Claims end at a delete, so none applies.
  - **Its own bound** (@chunks-reviewer's M2): a re-key moves at most `MAX_REKEY_ROWS` = 32,768 rows [I, to
    measure: the frame-time spike of moving them in one step]; past it the commit is refused as
    `TooLarge { limit: 32768 }`. It is separate from 7.1's per-transaction limits, which count only the author's
    ops. A script's marks (logic.md 3.7) move with them but don't count: how many there are isn't the author's doing.
    That is at most one more row for each object. So the largest M1 footprint is a script whose rows (the tag plus its components, per object) total 32,768:
    for example a tag and two components on 10,922 objects.
  - **What it costs is reported.** The activation's report (`FrameEnd`, logic.md 6.2a) lists the objects moved,
    the row count, and each component and field zeroed or dropped; a dry run (pe-api) shows the same before the
    commit, with the objects that would block.
  - **The refusal names the objects:** a commit whose re-key is blocked is refused as `Reason::RekeyBlocked {
    objects, more }` (S2 v1.6): the first 16 blocking objects in id order, and how many more. At activation a block
    voids the commit instead (`RekeyBlockedAtActivation`, logic.md 6.2a), since no entry is there to refuse; the
    void names the objects the same way (`FrameEnd`'s `Blocked`, built by the same helper).
  - **In a merge both limits are counts** (divergence.md 9.3): a commit gets O's verdict on them in W, with O's reason. They go
    over every object that has the script's data, and B may have changed any of those, or have some that O doesn't, which
    no put-back takes away. So the others' commit stands, and data it drops goes from B's objects too, protected ones among
    them, with the losses in the report [`a_script_s_new_version_gets_o_s_verdict_whatever_b_protects`]. Which objects a
    version moved or a removal took is said in a note that may differ between O and W: it is no part of the verdict
    (`Outcome::agrees`). A frame's end is no
    entry, and it too does in W what it did in O (`World::end_frame_as`): a waiting version becomes active or is voided there
    as in O, and one that O still waits for waits on. A commit only B has is judged as ever
    [`a_frame_s_end_does_in_a_merge_what_it_did_in_o`].

### 7.9a Removing a script

[V pe-world `tests/script.rs`, `removing_a_script_takes_all_of_it...` and the tests after it; `src/removal.rs`]

`RemoveScript { script, base }` (op tag 19, then the asset id and a version) takes a script out of the world. It is the
only op of its transaction and applies in the entry itself, on every machine alike: nothing has to be built, so nobody
votes.

- **Who may.** Whoever may change the script, so `EDIT`, except where it would erase data on an object someone else
  protects (7.8), or remove such an object. Then only an admin may. The refusal is `RekeyBlocked`, naming the objects as a
  commit's does. Data that is all zeros is no loss, as in a re-key, but an object that goes is one whatever its data
  was. A hold doesn't stand in the way: the object stays in the hand.
- **`base`** is a version of the script that its author saw: the one that runs, the idle entry's, or one that waits.
  Anything else is `Stale`, and so is a second removal.
- **What goes:** the rows of every component type the script ever registered, its tags among them, on live and deleted
  objects; the per-player modes and values of those types (logic.md 7.4); the cycle pins on them, and those on the
  script's own systems (3.5 there); its current row or idle entry; and its pending commit, which `end_frame` reports
  as voided, `Removed`, so its author hears of it. That kind is never in a pending row.
- **What stays:** the objects, as they are otherwise, since the world records which objects carry a script's mark, not
  which it made. The objects it touched take the entry as their version, as in a re-key.
- **An object left with nothing goes too:** one that had data of the script and now has no row but the size every object
  has, and no child that stays. This is judged from the innermost out, so an empty holder of only such objects goes with
  them if it had the script's data itself. One that somebody only marked by hand stays. These objects leave no tombstone: nothing is left
  to bring back, and a record for each could take the tombstones' table past its limit (6.6), which would keep a script
  with very many of them in the world for good.
- **No limit on what it touches,** for the same reason. A new version may move 32,768 rows at most.
- **Its component types stay registered,** so a rollback or a joiner knows every type it can meet. They take no rows any
  more (`Stale`), and any script may register them again.
- **It can come back** under its own id: a commit may name a removed script as `Existing`, with no base. Other scripts name
  it by that id, so they find it again. It starts as a new script does, with no data and a new age. If another script has
  registered all its types in the meantime, one with the same source, the world no longer knows the removed one, and its
  source can only be added as a new script.
- **What it took is in the outcome,** as the note `ScriptRemoved`: the objects that went, the components of the script the
  others lost, and the version each object it touched had just before. The entry names only the script, so whoever tells of
  changes takes them from there (api.md 5.4).
- **Scripts that use it.** One that names its components doesn't run while it is gone, on any machine, and runs again once it
  is back. A call of one of its methods gives `NoMethod` (logic.md 3.8), and the caller goes on.
- **A rollback undoes it,** as all of this is world state. It has no inverse yet, as a commit has none.
- **A merge** (divergence.md 9.3) judges it like any entry: a removal and a new version made on two sides name the same
  base, so the later one in the agreed order is refused.
- `World::removal(script, who)` says what a removal would do, without doing it: the objects that lose data, those that lose only
  the mark, those that go, and those that are protected from `who`.

### 7.9b Holding a domain's scripts back

[V pe-world `tests/script.rs`, `a_domain_opened_without_its_scripts_takes_none_until_an_admin_starts_them`]

While the object that carries `Access` has a `ScriptsHeld` row (component 34, registered only then), every `CommitScript`
is refused with the reason `ScriptsHeld`, a local one and an admin's too. World logic puts the row there at genesis, for a
home opened without its scripts (logic.md 6.2c). An edit can only take it away, and only an admin's; that starts the
scripts. A script can be removed meanwhile (7.9a). No save holds the row.

### 7.9c Players' shaders

[V pe-world `tests/shader.rs`; `src/shader.rs`]

A player's shader (render.md 6.3) is an asset like a script, of a kind of its own, and shares the scripts' ids, limits and
rights. Nothing of it runs in the world: it only gives objects a component with its inputs, and what each machine draws with
them decides nothing here.

- **Its block** is what a commit carries and what a save and a joiner get: the version of the authors' helpers it was
  written for, its name, its comment, the list of its inputs and its text (`Shader::pack`; the bytes are described there).
  At most 256 KiB, one form for each shader. Its hash is the version V.
- **Its component** follows from the block alone: a field for each input in the author's order, with the padding they need
  and the defaults as the component's default row. Its id is a script's component's (`script_component_id`), but made from
  `H("pe.shader" ‖ asset id ‖ V)` instead of V: many shaders begin as the same sample, and each has inputs of its own. It has
  no tag. So every
  machine has the same fields and defaults, one that can't compile the text too. Whether a text compiles is never asked
  here, since machines may differ there.
- **`CommitShader { script, base, archive }`** (op tag 23) takes effect in the entry itself, and nobody votes, since nothing
  has to be built. `script`, `base` and the right to commit are judged as for a script (7.9), and a commit is refused
  while the domain's scripts are held back (7.9b). It is the only commit of its transaction and takes no `Register`. A
  block that can't be read is `Invalid`, and so is a commit of a script over a shader or the other way round, also over one
  that was removed. `FrameEnd`
  reports it as activated.
- **The re-key** is a script's, with its limits, its losses and its refusal. What it adds is the defaults: a new field, or
  one whose type changed, starts at its default instead of zero, and a value that goes is no loss if it was the default. Taking the
  shader out (7.9a) judges what is lost the same way, against the default row. The
  one component takes the other's rows whatever its author calls it now, and so do the lists of what is switched off (3.2c) and
  the values players have of their own (logic.md 7.5). A
  value that stays, stays, also where it was the old version's default and the new one has another. In a merge it goes as it
  went in the others' world, as a script's does [`a_shader_s_new_version_gets_o_s_verdict_whatever_b_protects`].
- **In the modules table** it only ever has an idle entry, marked as a shader's (6.6), never a row or a pending commit. So
  nobody builds it or waits for it, `modules()` doesn't list it, and a world with shaders and no scripts counts as one
  without scripts. Its entry stays though no object has its data, until somebody takes it out (7.9a).
- **`SetAsset { id, component, instance, field, to }`** (op tag 24) points a field that takes a shader (3.6a, `Shader`), so
  `Material.shader`, at one by its id, or at `New(k)`, the one this transaction commits, whose id follows from the entry.
  `Invalid` for any other field, and for a `New(k)` the transaction doesn't commit.
- **Saving:** a home keeps its shaders as it keeps its scripts, with the kind in each one's entry. A game from before
  shaders that can open the file can't read such an entry, says so, and opens the rest; once it writes the home anew, the
  shader is gone. So the file's version number goes up in the first release with shaders, unless it goes up there anyway since the
  release before. A shader is current as soon as its home is open, also in
  one opened without its scripts. An entry whose component isn't the one its block makes stays out.
- **Undo:** none, as for scripts. Its author commits the old block again.

## 8. Inputs: hands, pushes and grabs

pe-world decodes and applies the `Input` class too, because inputs write world state (hands, claims) [I].

- **Hand pose:** a target position (a `Pos`, encoded as 4.5), a rotation, the grip and the engaged flag, for frames
  from its stamp (packing several frames per entry, as D73 (a) does today [V `session/entry.rs:203-209`]). Hand
  entries now carry rotation and grip (plan M1, demo step 4).
- **Push:** an impulse on an object.
- **Grab, release:** 7.2.
- **Own hands only** (@item:primordial-engine/session-validation-a-member-moves-only-its-own-h, plan M1): a hand is an
  object with a `Hand` component naming its owner's `MemberKey`. A hand input whose author is not the owner is
  refused on every machine, with `NotYourHand`, and changes nothing.
- **Hands are created by world logic at admission** (@chunks-reviewer's F8): when a member's join takes effect,
  logic (author `LOGIC`) creates its two hands with that member's key as owner. Their ids are
  `BLAKE3("pe.hand" ‖ line id ‖ member key ‖ side ‖ admission frame)[..16]`, with a hand's mark (2.1; @chunks-reviewer's N3), so a rejoin
  gets fresh hands.
  No edit ever writes a `Hand` row (7.6), so no edit can create a hand owned by someone else's key. A leave removes
  them the same way, with the rest of 2.4's leave.
- **Validity:** finite values, positions in range, impulses within a world limit [I]; a failure refuses the entry.

### 8.1 The input payload, claims and pushes (r14)

An input entry is pe-log's envelope with class `Input` and this payload, in `edit.rs`'s codec conventions (7.6
As built: little-endian, one-byte tags, flags 0 or 1, `u32`-counted lists, ids as `u128`; strict and total) [I]:

```rust
pub enum Input {
    /// Frames `stamp .. stamp + poses.len() - 1 + hold` of one hand (D73 (a)): pose `j` is the target at frame
    /// `stamp + j`; the last pose is then held `hold` more frames (0..=255).
    Hand { hand: ObjectId, poses: Vec<HandPose>, hold: u8 },   // 1..=16 poses
    /// An impulse in newton seconds, in the world frame, at `at` (a world `Pos`) or the centre of mass.
    Push { object: ObjectId, impulse: [f32; 3], at: Option<Pos> },
    /// Claims `object` for the author's `hand` (7.2), or renews the author's claim on it. `hand` is `None` for an
    /// agent with no hand, which then renews by repeating the `Grab`.
    Grab { object: ObjectId, hand: Option<ObjectId> },
    /// Ends the author's claim on `object`; without one it changes nothing and notes `NoEffect`.
    Release { object: ObjectId },
    /// A release that throws (below): ends the claim as `Release` does and gives the object the velocity the hand
    /// gave it, in the world frame, `linear` at its centre of mass in m/s and `angular` in rad/s.
    Throw { object: ObjectId, linear: [f32; 3], angular: [f32; 3] },
    /// Sets the author's own hand's mode (below); the mode it already has notes `NoEffect`.
    HandMode { hand: ObjectId, mode: u8 },                    // 0 or 1; anything else does not decode
}
pub struct HandPose { pub pos: Pos, pub rot: [f32; 4], pub grip: f32, pub engaged: bool,
                     pub fingers: Option<[u8; 15]> }   // recorded fingers, below
```

**Time limits are integer milliseconds** (@design-reviewer's M1). Each is a world setting, a `u32` of
milliseconds within a bound, refused outside it, and converted to frames as `ceil(ms × hz / 1000)` in integer
arithmetic at the tick rate in effect when the claim or cooldown is set, so every machine gets the same frame:

| Setting | Default | Bound | At 60 Hz |
|---|---|---|---|
| `claim_ms` | 500 | 100 - 5,000 | 30 frames (pe-session's `CLAIM_FRAMES`) |
| `cooldown_ms` | 166 | 0 - 2,000 | 10 frames (pe-session's `CLAIM_COOLDOWN`) |
| `push_budget` | 2,000 mN·s per member per second (a `u32` of mN·s, not ms) | 0 - 1,000,000; 0 turns remote push off | |

**Validity.** Every value is finite and every `Pos` in range (4.3). A pose's rotation must have a norm within
`1 ± 1e-3` and is stored normalized by `quat_normalize` (deterministic); `grip` is in [0, 1]. A failure refuses
the whole entry as `Invalid`.

**Fingers** (recorded fingers, stage (i); the user: "Grip-only now, recorded fingers after", "Yes, fingers will
interact"; design ballpit-viz's note r3, reviewed by @fable-reviewer and ruled by @coordinator-opus). A pose may
carry a finger set: fifteen bytes, the bends toward the palm of the thumb's metacarpal, proximal and distal joints,
then the proximal, intermediate and distal joints of the index, middle, ring and little fingers. Each byte is a value
0 to 254 for -0.5 to 2.5 rad (`-0.5 + 3.0 × v / 254`, 254 steps of about 0.68°); the empty set, every byte 255,
ends the hand's fingers (sent when a tracked hand becomes a controller or the desktop hand; a tracked hand that loses
tracking sends nothing and holds its fingers, as it holds its pose). A set with some but not all bytes 255 is
`Invalid`.
- **The encoding:** a `Hand` or `BodyHand` entry with any pose carrying a set takes tag 9 or 10 instead of 0 or 7,
  and after its poses (before `hold`) a finger section: a little-endian `u16` mask of the poses that carry a set,
  then each set in pose order. A mask of zero (one meaning, one encoding), a bit at or past the pose count, or too
  few bytes, is malformed. An entry without sets has the bytes it always had. Both tags are hand inputs: phase 0,
  coalesced and previewed as `Hand` and `BodyHand` are.
- **What it writes:** the root's input tables hold each hand's newest set (the hand-packs table, key suffix 4), only
  while it has one. A pose's set becomes the hand's when the pose is written (at the stamp for pose 0, by
  `end_frame` for a pack's later poses, and by the late-pose preview); a pose without one holds the set before it,
  and an entry's first pose without one holds the hand's. The pending pack keeps its poses' sets, so a rollback into
  a pack's middle re-steps the same bends. The set goes when the hand leaves. A world without fingers has every
  table, byte and hash it always had.
- **Who sends it:** the hand's owner, every frame's set unthinned: a pose carries one when the quantised set differs
  from the last one signed (a lossless skip), and the first tracked pose after none always does (app.md 3.1). Nothing in the
  simulation reads the sets yet (stage (ii), fingers that touch the world, has its own review); S5 carries them to
  pe-render (replica.md, "Fingers").


**What a hand input writes** (a trusted write: no version moves, 7.3). It is refused with `NotYourHand` unless
the author is the `Hand` row's owner. Applied at its stamp frame, pose 0 goes to the hand object's `Transform`
(the target; a hand is a root with no `Body`, so physics never writes it, 8) and `grip`, `engaged`, `stamp`,
`span` and the previous input's `stamp`/`span` to its `Hand` row. The row's `span` is the whole coverage,
`poses.len() - 1 + hold`, and `prev_span` the previous input's coverage, as replica.md 3.3's stream rule reads
them. It never writes the row's `strength` (a hand's strength, below). The whole pack is kept in a world table,
`hand_packs` (hand -> stamp, poses, hold; in the root, so a rollback re-applies the same poses).

**Overlap and coverage** (@design-reviewer's M2.1, M2.2). A later input for the same hand replaces the pack
from its own stamp on: chain order decides "later", and stamps are non-decreasing in a chain by the horizon rule.
`World::end_frame(f)` writes each pending pack's pose for `f + 1` (target, `grip`, `engaged`), after claim and
cooldown expiry, so at the start of frame `f + 1` the `Transform` holds that frame's target. Past its coverage a
pack is dropped and the hand keeps its last pose, with `engaged` as last sent: releasing a grip is the input's to
say, never a timeout's.

**A late pose or move, previewed** (`World::preview_pose`, `World::preview_move`; pe-app's coalescer, app.md 3). An
input that arrives after its stamp needn't cost a rollback at once: the replica can first write on its live state what
the input would have left there. Both take the entry, its stamp and the next frame to step, `next`, and both write only
what a step of the entry at its stamp would have left at the start of `next`.
- **A `Hand` or `BodyHand` pose** writes the hand's row with the input's stamp and span, the transform its pack would
  have placed for `next`, the fingers up to there, and the pack as `end_frame` would have left it. An engaged one renews
  the hand's claims to at least `stamp + claim frames`.
- **A `Move`** writes the body's row, not its place: the mover carries the body on from where it stands. The head and
  heading of the frame before stay the live line's, so that the next frame's room-scale step and turn are taken once. A
  body's first `Move` takes them from its first sample, as its step does.
- **Neither writes anything** for another kind of input, for a stamp at or past `next`, for a row that already has this
  stamp or a newer one (a body's `Away` counts too, so a `Move` from before the player went away never shows), or for an
  input the step would refuse. The frame's input order (`publish`) is untouched.
- **It is a prediction, no step's result.** From there on the replica counts its live history as no cut's (replica.md). A
  rollback, a swap or an import then replaces what was written, from a state that never had it: at most 100 ms after the
  first held input, by pe-app's coalescer. Where the entry still counts, it is stepped at its stamp then. Until that,
  three things can differ from a step:
  - a claim that `end_frame` ended between the stamp and `next` doesn't come back (possible only with a `claim_ms` near
    its lower bound);
  - of a pack only the pose for `next` is tried, placed in the hand's frame as it is now. If it can't be placed, the hand
    stays at the pack's first pose, where a step would have gone through those between;
  - the frames a body walked meanwhile on the older input stay walked.

**Order within a frame** (M2.3, M2.4). At frame `f`, all hand inputs stamped `f` apply first, in agreed order;
then grabs, releases, pushes and every other entry, in agreed order (the full rule is under "As built" below). So a `Grab`'s reach is measured from the hand's target after
`f`'s hand inputs, and a `Release` and a `Grab` by different members in one frame resolve in agreed order. The
`now` of every input is its stamp frame, also when a late-ordered input is applied during re-simulation.

**Claims** (7.2; ported from pe-session's claims and cooldowns [V archive/v0-prototype `session/sim.rs`];
@coordinator-opus, @fable-reviewer concurring).
- **What may be claimed:** an object with a `Body`. A non-owner may grab a protected object, since 7.8 guards
  taking, not touching. The gap, named and not in this slice: a per-object "others can't grab or push this"
  setting, off by default.
- **A `Grab`** by the author's own hand (or with `hand: None`, meant for an agent with no hand) takes the object's claim, or renews
  the author's own, until `now + claim frames`; the claim records the hand, the member, `since` (its first
  frame) and `until`. It is refused with:
  - `Held { by }` while another member's claim on the object, or on anything in its subtree, is unexpired. The
    reverse is allowed: a lamp on a table someone holds may be grabbed (a cup off a carried tray). A `Grab` that
    renews the author's own unexpired claim checks only ownership of the hand and the cooldown, never `Held` or
    reach, so the tray's holder keeps it when someone takes the cup;
  - `OutOfReach` past reach (7.2), measured from the hand's target, since the hand's simulated body is
    pe-replica's own. A blocked hand can grab within reach of its target. A `Grab` with `hand: None` has no reach
    check. **Any member may send one:** an `Input` carries no actor, and an agent's entries are signed by its
    principal's member (7.1), so pe-world cannot tell an agent from a person (@design-reviewer's slice-B M1);
  - `Cooldown { until }` while the author's own cooldown on that object runs.
- **Implicit renewal.** Every applied hand input whose newest pose is `engaged` renews the claims held by that
  hand to `now + claim frames`, as long as what it holds is in its member's range (below). Only an applied input renews: the poses `end_frame` writes from a pack never do,
  so a long `hold` cannot keep a disconnected holder's claim alive. The object drops only when a claim really expires with no valid renewal before
  it: one void renewal followed by a good one within the claim keeps the grip. A client sends an engaged hand's
  input at least every third of `claim_ms`, even when it is still, so a held grip is never left to lapse. There
  is no automatic re-grab after a drop.
- **Release** ends the author's claim at once, with no cooldown (pe-session put the cooldown on expiry only).
- **A throw** (`Throw`; the weak-throw fix, @coordinator-opus, with @fable-reviewer's amendments) [I, for review] is a release that carries the velocity the holder's hand gave the object as it let
  go: `linear` is the hand's linear velocity plus its angular velocity × the offset from the hand to the object's
  centre of mass, and `angular` the hand's angular velocity, both in the world frame. The entry doesn't say how the
  client measured it; in M1 pe-app takes the ring's "now" sample at the real opening and logs it with the peak over
  the last ~50 ms of each throw, so a window can be tuned later with no format change. Without it a thrown object
  left with whatever the hold's spring had given it, which lagged the hand. A residual stays [I]: the opening is
  detected late, so the object leaves about 10 cm late along the swing (½·a·t² at 25 m/s² over 90 ms).
  - **In pe-world:** only the holder's throw counts. Anyone else's changes nothing and notes `NoEffect`, like a
    `Release`; a non-finite value refuses it (`Invalid`), and the claim stays. The holder's ends the claim exactly as
    `Release` does, and reaches the physics as a `Thrown` in the entry's footprint [V `tests/input.rs`,
    `only_the_holders_throw_ends_the_claim_and_reaches_the_physics`].
  - **In the physics** (pe-replica, as the entry applies, the way a push goes; the 11-27 kit's rules, the user's
    rulings of 2026-11-26, "remove any maximum throw speed (for v1); the grip strength should be what
    governs maximum throw speed", and, "keep it straightforward and predictable even with the tunneling
    issues"): if a hand's grab joint holds the object, its velocity becomes the throw's, as far as the hold's force
    could have changed it in a frame: the change from its solver velocity is at most `F dt / m`, `F` the holder's
    strength. There is **no speed cap** and no other gate: not the object's distance from its place in the hand, nor
    a wall between them. A light object a hand carries leaves at the hand's velocity (an 18 g ball thrown at 25 m/s
    on a 0.6 m arc leaves at 25.0 [V @vdw-physics]); a heavy one that lags keeps most of what its hold gave it. The
    spin is the throw's, under Box3D's own limit of 45 degrees a tick (replica.md 3.5). The joint is gone before the
    frame's physics step (@engine-architect). With no joint from a hand the object keeps its solver
    velocity, as a `Release` leaves it. A thrown object faster than continuous collision is measured to hold for
    (50 m/s against walls, 8.1's pushes) may pass through a wall or the floor; that is accepted for now. Until
    2026-11-26 a throw was capped at `max_push_speed` (and its spin at `max_push_speed / R`) and voided when the
    object was blocked or past the break-away distance, which lost fast throws whole (an 18 g ball thrown at 25 m/s
    on a 0.6 m arc left at 3.5 m/s).
  - **Order:** a `Release` and a `Throw` are entries like any other, applied in agreed order. The first of them by
    the holder ends the claim; a later one finds no claim and notes `NoEffect`, so a release after a throw takes
    nothing back, and a throw after a release sets no velocity.
  - A `Release` sets no velocity; an agent with no hand releases, or pushes. A throw whose velocity doesn't match the
    hand's visible motion is a trust question (the trust survey's entry); a check against the recorded hand motion
    can come after M1.
- **A hand's mode** (D18b; @coordinator-opus, after @vdw-physics). Whether a hand has
  a physics body changes the simulation, so every peer reads it from the world, never from a local toggle; and the
  user switches it within a session, so it is not a frozen config item (6.6). It is a **personal comfort choice,
  per member, on the hand**, like a VR turning mode: `Hand.mode`, 0 = **closed hand**: physical only while the
  hand is closed (its input's `engaged`, the grasp; the default), 1 = **always within reach**: always physical
  within reach (the grab reach of this section's **Reach** bullet: `reach_mm` from the hand's target, plus
  `slack_mm`). The labels are @coordinator-opus's, so nobody reads mode 0 as D18b's swept reach
  test; pe-app's binding shows them. Only the hand's owner changes it, with a `HandMode` input (`NotYourHand` otherwise),
  applied at the input's frame like any input, so a replay applies it identically; it is a field of the `Hand`
  row, so it is in the hand's leaf hash, and an import carries it. A world-wide admin cap may come later if a
  world needs one, not in M1. pe-app gives the user a key or controller binding to flip their own mode
  (@engine-architect).
  - **No physics footprint, so no cache** (@design-reviewer's point 1 on 31e565a4): hand bodies are rebuilt from
    the `Hand` rows and `World::hand_mode(hand)` inside the deterministic step at each frame, never cached across a
    rollback or a rung-1 replay, and never read from the view or a local setting. The hand-body work adds a test:
    a mode flip, a rollback across it, and roots equal to a straight run.
  - **A hand body's contact speed is capped like a push** (point 2): a pose input can move a hand any distance in
    one frame, and a kinematic body moved that way would sweep balls at Δpos/dt, past the push envelope above. So
    a hand body's contact speed is bounded by `max_push_speed`; flipping to mode 1 with the hand inside a pile must
    not push the overlapped objects apart violently. How is the hand-body spec's (@vdw-physics); this is the bound
    it starts from.
  - **Hands are not bullets by default** (the user answer 3; [I, draft for @fable-reviewer]): world
    logic builds a member's hand bodies without the bullet sweep (3.2), and nothing in M1 turns it on. Once avatars
    exist (refound plan, piece 10), a player may mark their hand colliders as bullets in a **full** custom avatar,
    at their own cost like any bullet's. A **fallback** avatar's strict format has no such field, so a fallback's
    hands are never bullets, and a world that restricts players to fallbacks has no bullet hands.
  - **A hand that holds something has no cap** (the user's ruling of 2026-11-26): its body reaches
    its target every frame, so a held object follows a swing at any speed and a throw leaves at the hand's speed. Its
    teleport test is the jump away from its own motion (replica.md 3.3), so a fast swing is never placed. Empty
    hands, and pushes that aren't a held object or a throw, keep `max_push_speed` (@fable-reviewer).
    The rest of this bullet is an **empty** hand's.
  - **A hand moving faster than the cap moves at the cap** (@coordinator-opus, option (b)): its body
    trails the target and catches up, so it still pushes and throws at up to `max_push_speed`; there is no cliff
    where hard throws begin. Hard throws top out at the cap, 10 m/s by default and adjustable (8.1's pushes). The
    cap limits the motion of the hand **and everything it holds**: a wrist turn that would carry a held object
    faster than the cap is slowed too (@design-reviewer's Low on 0913f962).
  - **Only a teleport skips collision:** the body is placed at its target without collision, carrying what the hand
    holds, when the target moves farther than the teleport distance in one frame (a tracking glitch or a teleport)
    **or the body trails its target by more than it** (@design-reviewer's Medium on 0913f962). The second bounds the
    lag: a hand kept faster than the cap never trails by more than the teleport distance, so the body never sweeps
    through the scene far from the hand everyone sees. For a held object the separation is **the move the hand would
    carry it this frame**, from where it is, keeping its offset in the hand. **Where a placement puts it**
    (@design-reviewer's L1 on 980e6ba7, @coordinator-opus): a light hold, one whose force cap comes from
    the object's mass (`m (A + g)` at most the strength, the tight hold below), at its place in the hand, since the hand
    could lift it there anyway, so a light object never keeps a lag through a placement; a heavy one, a hold whose cap
    is the strength, at its offset, so a placement never lifts what the strength can't. At 110 N a hold is heavy from
    about 0.52 kg, so an object the hand can lift (up to 11.2 kg) but not speed up at `A` keeps its lag through a
    placement too, as ruled (@coordinator-opus; @world-model's note on 5659a804). **A held object never
    passes through a wall** (@coordinator-opus): pinned against one, its carried move stays the hand's own
    small move, so it is never placed; the bare kinematic hand may pass through, the held object stays pinned by the
    hold's spring, and springs back when the way clears. **A trailing placement carries a held object only if no static
    geometry lies between** where the object is and where the placement would put it (@coordinator-opus,
    option (b), after @vdw-physics measured a pinned ball carried through a 10 cm wall by an overrunning hand's
    placement): a cast of the held object's shape against static shapes only, along its carried move, whose yes/no
    answer does not depend on query order; if it hits, the object stays where it is, held by the spring, and the hand
    goes on. As built (@vdw-physics, ws/hold-reach 9d3a0270), it is Box3D's mover cast: spheres and capsules are swept
    as themselves, a hull as the capsule that encloses it, an over-approximation that errs towards not carrying through,
    the side the wall ruling chose: a hull whose own shape would pass close by a wall's edge may be held back
    (@design-reviewer's Low 1, @coordinator-opus; the capsule inside it would have let its corners clip
    the edge; the enclosing capsule runs along the longest side of the hull's bounding box, its radius the farthest any
    hull point lies from that axis), and a shape the object already touches is passed unless the move goes into it, so a
    ball resting on the floor can still be carried along it, and so can a box whose enclosing capsule overlaps the floor
    (measured [V @vdw-physics, ws/hold-reach f710c9ac]: a 10×10×30 cm box held on the floor, the hand at 15 m/s along
    it, moves with the hand's body at every trailing placement). If the physics fork has no shape cast, five rays
    stand in, any hit counting: one from the object's centre and four from the points at ±r along two axes
    perpendicular to the move, `r` the bounding radius, the axes chosen deterministically from the move's direction
    and the world's up (world x when the move is vertical) (@design-reviewer's nits), and their limits are stated:
    rays this sparse can miss a post thinner than their spacing, and it can pass beside a wall's end or corner, or
    through an opening narrower than the object, leaving part of the object overlapping the wall for the solver's
    push-out to settle (@design-reviewer's Low, adopted by @coordinator-opus). A real teleport (the
    target jumping past the teleport distance) still carries it at its current offset, through whatever lies between.
    **Which placement is which:** a placement is a trailing one when the body moved at the cap the frame before (at
    least 99.9 % of it, at the body or at any hold, read from the kinematic velocity in the image); a body that was
    not slowed reached its target, so a jump now is the target's own, a real teleport. **So a real teleport during an
    overrun counts as a trailing placement:** what the hand holds is not carried through a wall, and its spring brings
    it after the hand (@vdw-physics's flagged limit, accepted by @coordinator-opus as the safer side).
    **A hand held steadily above the cap cycles:** it trails, is placed, and trails again (at 15 m/s the lag grows by
    5 m/s and reaches 0.5 m in about 0.1 s), so its contacts come in bursts, and each placement carries what it holds
    without collision and gives it no velocity from the jump. That keeps "nothing moves faster than the cap" (plus the
    solver's push-out, below); tests expect bursts, not a continuous push (@design-reviewer, approving r2).
  - **The hold is tight, and its force is capped by the holder's strength** (the user's rulings of 2026-11-19:
    "grabbing an object that's light enough should keep it tightly constrained to your hand's position"; "players should have a strength property per char controller that governs how much force they can
    apply to held objects to move them"; a blocked held object stays held and shows apart from the
    hand; @coordinator-opus, after @vdw-physics's sweep). The spring that pulls a held
    object to its place in the hand is stiff, 60 Hz (Box3D's own stiffness for rigid joints at the engine's 1/240 s
    sub-step), critically damped, and its force is at most the holder's strength (the user's ruling of 2026-11-26, option (c): "the grip strength should be what governs"; until then `min(strength, m (A + g))`, `m`
    the held mass, as the sub-points below describe). With the grip alone a hold presses a light object into what
    blocks it with the whole strength: an 18 g ball held against the floor sinks 43 mm, and one held against a 2 cm
    wall goes through at 1 m/s [V @vdw-physics, pe-replica `measure_push_through_at_the_grip_s_strength`], accepted
    for now (a stop at fixed surfaces, which held it to 2-5 mm, waits on a backlogged item):
    - **`Hand.strength`**, in newtons, is the player's strength: M1's stand-in for the character controller's, where
      it moves later. World logic writes it at admission, by the world's player kind (6.6, item 9): 1,500 N for a
      physics-based player (enough for one hand to hold its own weight; a first value, to feel), and 110 N for a walked
      one, the user's value (confirmed): a default player moves about 0.5-1 kg with no lag, and 110 N holds 1 kg tight up to a
      100 m/s² flick. No input writes it, and no edit (a `Hand` row is not editable,
      7.6); it is in the hand's leaf, and an import carries it. Both hands of a member have the same. A row from a
      build before it reads its former padding as 0 N, a hand that holds nothing up; builds of different layouts
      never share a session.
    - **`A` = 200 m/s²** (provisional; pe-replica's `HOLD_ACCELERATION`) is the most the hold speeds up what it holds
      beyond holding it up: what a light object needs to follow a hand speeding up at `A`. Without it a stiff spring
      pushed an 18 g ball at up to strength / m, 6,000 m/s², which Box3D's 30 Hz soft contacts can't hold: it sank
      43-47 mm into the floor and was pushed through a 2 cm wall at every world rate. With it the ball sinks 1.5 mm
      and is never pushed through [V @vdw-physics, pe-physics `examples/hold_sweep.rs`].
    - **So a light object follows the hand within millimetres,** leaves at its speed and sags 0.07 mm held still: an
      18 g ball trails a hand speeding up at 100 m/s² by 2.6, 1.0 and 0.6 mm at 30, 60 and 120 Hz (about 9 cm with
      M1's 5 Hz spring), and at 200 m/s² by 13.5, 22.8 and 7.3 mm [V]. At the 30 Hz world rate, whose hand changes
      speed every 33 ms, flicks past about 100 m/s² trail more (19 mm at 150 m/s² in the sweep). **A heavier object
      lags** once the hand asks for more than the strength: at 110 N and 60 Hz a 100 m/s² flick trails 1.0 mm up to
      0.5 kg, 18 mm at 1 kg and 92 mm at 2 kg; 8 kg is lifted and held, and a hand can't lift 11.2 kg or more, which
      stays on the floor, still held [V]. A hand of 60 N doesn't lift 8 kg [V].
    - A blocked held object stays held; the display draws it where it is once it is more than 5 cm from its place
      (render.md D4's break-away).
    - On an awake stack the tight hold costs what M1's did: 400 balls stirred by a held ball step in 1.58, 1.13 and
      0.88 ms at 30, 60 and 120 Hz, against 1.63, 1.11 and 0.89 ms with M1's hold and 1.64, 1.13 and 0.87 ms with the
      hand alone [V, interleaved in one process, idle priority, not a clean timing run].
  - **The hold's spring is bounded, speed-aware** (@coordinator-opus, decision 2; its floor): the separation the spring that pulls a held object to its place in the hand sees is clamped as a
    whole, and then only its part supporting the object against the world's gravity (6.6, a fixed direction, so the
    clamp does not depend on order) is raised to a floor. Write `e` for the object's error, from the object to its place
    (the way the spring pulls), `ĝ` for gravity's unit direction, and `up(x) = max(0, −x·ĝ)` for the upward, supporting
    part of a vector `x`. With `reach = max(0, min(max_push_speed − v_hold, √(2 a |e|)) / k)`, where `v_hold` is the
    hand's own speed at the hold (its turn included, ω·r), `k` Box3D's spring rate (105.6 per second for the 60 Hz
    spring at 30, 60 and 120 Hz alike, whose sub-step is 1/240 s; 14.7 for M1's 5 Hz spring), and `a` the deceleration
    the hold's force cap `F` gives its object along the way it comes, gravity's part included, `a = max(0, F / m − g (ĝ
    · ê))` with `ê` the error's direction (the tight hold, @vdw-physics: the spring asks for a speed of about `k` times
    the error it sees, and a hold capped near its object's weight would otherwise ask for one it can't stop from; an 8
    kg ball lifted by 110 N came up at 2.6 m/s, went 12 cm past its place and fell 54 cm below it before rising again,
    and now settles at its place [V]): first `e1 = clamp(e, reach)`, `e`'s length clamped to `reach`; then, if `up(e1)`
    is below `min(up(e), s_min)`, the difference is added along `−ĝ`, so the spring sees `e' = e1 − max(0, min(up(e),
    s_min) − up(e1)) · ĝ`, recomputed every frame from the current state. It sees at most `reach` plus a support of at
    most `s_min`, in every direction: clamping the parts along and across gravity each on its own would let a diagonal
    error come back at up to √2 times the cap (14 m/s for a ball pinned below and beside its place, then released)
    (@design-reviewer's Medium on ws/hold-reach 9d3a0270, adopted by @coordinator-opus). Without gravity
    `e' = clamp(e, reach)`. **The floor `s_min`** is `(A + g) / ω²`, with ω = 2π · 60 Hz the spring's own stiffness, not
    its bias rate `k`: the separation at which the spring's pull on a light object reaches the hold's force cap (1.48 mm
    at 9.81 m/s²), so the support may use the whole cap to keep its object up while catching up takes the rest (the
    tight hold, @vdw-physics). A ball held still in the air sits `g / ω²` = 0.07 mm below its place at 30, 60 and 120 Hz
    [V]. With M1's 5 Hz spring and 1,000 N the floor was 3 · g/ω² ≈ 0.030 m, a margin set from @vdw-physics's
    straight-up and straight-down measurements so the spring could lift a sagging or knocked object back up rather than
    leave it hanging at the balance point (@design-reviewer, adopted by @coordinator-opus); under the force cap that floor starved the support, and a ball sank 4.3 cm below its place in a 2 s
    overrun, against 0.4 cm with this one [V]. In a world without gravity `s_min` = 0 and the clamp is the plain one.
    Without the floor the bound reaches zero whenever the hold moves at the cap, the spring stops holding the object up
    and it falls out of the hand; a floor in every direction instead would let the spring pull it down on top of
    gravity, and a clamp on the error's whole length would shrink its upward part with a long trail and let it sag
    (2.9-5.5 cm measured, @vdw-physics). The floor's only excess over the cap is the support it needs, at most about
    `s_min · k` (0.16 m/s at 1.48 mm; 0.44 m/s at 0.03 m with M1's spring, measured then at most 0.24 m/s, and only
    upward, where a floor in every direction reached 10.27-10.50 m/s [V @vdw-physics]), inside "the cap plus push-out"
    (@design-reviewer's Medium and its shape, adopted by @coordinator-opus).
    Free fall under gravity is not a push. So a held object never exceeds the cap to catch up: it trails a hand kept
    above the cap and catches up once the hand slows, and a pinned object springs back at most at the cap. The tight
    hold's stiff spring closes the error it may see within a frame (`k · dt` over 1), so a pinned pit ball comes back at
    about its reach a frame: 2.8, 4.7 and 6.4 m/s at 30, 60 and 120 Hz [V] (8.2-9.0 m/s with M1's 5 Hz spring, against
    10-50 m/s unbounded, held back 1-6 m). How is the hand-body spec's (@vdw-physics: the hand-side anchor's position,
    never its frame's rotation, moved towards the object for the step only, so images, digests and rollbacks see the
    original anchor).
  - **The teleport distance** is `max(0.5 m, 2 · max_push_speed / rate)` [I, 0.5 m a starting value to tune]: at
    least twice the cap's distance per frame at the world's rate, so a band of trailing remains at any rate (at
    20 Hz and 10 m/s the cap alone is 0.5 m a frame).
  - **As measured** (@vdw-physics, ws/hands 0eebdfca, 60 Hz, 18 g pit balls [V]): "the cap" holds up to the
    physics engine's push-out:
    - **Swept objects** reach up to 10.48 m/s: a body driven at exactly the cap that penetrates is pushed out at
      Box3D's contact speed (3 m/s). The bound tests assert is `max_push_speed` plus the contact speed.
    - **A held object in a sustained overrun** peaked at 11.8 m/s with the hold's spring unbounded (its overshoot
      after each placement); the speed-aware bound below brought it to 9.9 m/s (9.97 at 120 Hz) with M1's 5 Hz spring
      [V @vdw-physics, ws/hold-reach], and with the tight hold it peaks at 8.5, 10.47 and 10.06 m/s at 30, 60 and
      120 Hz [V].
    - **Throws** leave at the hand's speed up to the cap: with the tight hold a pit ball thrown at 4, 8, 11 and 14 m/s
      reads 3.84, 7.91, 9.86 and 9.86 m/s one frame after its release, gravity having taken 0.16 m/s of it [V] (M1's
      5 Hz spring, before the hold bound, gave 4.00, 8.23, 10.43 and 10.67 m/s, and 9.3 or 9.5 m/s from an 11 or
      14 m/s hand with the bound). **The
      0.5 m edge:** a throw at hand speed `v` over the cap trails by about `(1 − cap/v) · travel`, and once that
      passes the teleport distance it is placed in its release frame, leaving nearly at rest: 20 m/s over 1.33 m (0.56
      m behind as measured, the hand speeding up; leaves at 0.66 m/s), and by the same estimate 15 m/s over 1.6 m or
      12 m/s over 3 m (@design-reviewer, [I]). M1 keeps 0.5 m (@coordinator-opus): such throws are rare,
      and 1.0 m would let a body run up to 1 m behind the hand everyone sees. If the touch test finds the dead throw,
      the teleport distance is the knob.
  - **Tests (hand-body work):** a target at 1.5× the cap for 2 s, with a held object: the body never trails by more
    than the teleport distance, and nothing it touches moves faster than the cap plus the solver's push-out speed
    (Box3D's contact speed, above); a fast wrist turn with an object held 0.5 m out stays under the cap; a one-frame
    jump past the teleport distance places hand and held object; a ball held pinned against a static wall, the hand 1
    m past it, then the way cleared: never placed through it, and it springs back at most at the cap; a hand
    overrunning the cap past a wall with a ball pinned on the near side, and a ball pinned on a wall's face near its
    end with the hand overrunning diagonally, so that a placement's carried move passes the corner (asserting where
    the ball ends up): the ball is never carried through (measured [V @vdw-physics]: a hand at 12 m/s carried 3 m past
    a 10 cm wall leaves the ball on its side at 30, 60 and 120 Hz, where before the check it was carried through; a
    ball whose path runs 1 cm beside the wall's end slides round the corner under physics before any placement, so
    that case does not reach the check; a ball pinned 3 cm from the wall's end with the hand going diagonally at 25
    m/s at 60 Hz: the shape cast leaves it where it is and it slides round the corner, crossing the face's plane at z
    1.085, where a centre ray would let the placement carry it through the corner region, crossing at 1.020); a held
    ball with the hand at 1.5× the cap for 2 s: **sideways**, it sags no more than about 5 mm below its place's
    height and never falls below the hand (4.6, 4.0 and 3.7 mm at 30, 60 and 120 Hz [V @vdw-physics]); **straight
    up**, it rises the whole time at no more than about the cap and never falls; **straight down**, the spring adds no
    downward pull beyond the speed-aware reach (with the reach at 0, the ball falls freely until it is below its place,
    then is held up), with gravity's fall reported apart. In every run its speed exceeds the cap by at most about half
    a metre a second, gravity's fall aside (measured with the tight hold at 60 Hz [V]: 10.47, 10.02 and 10.61 m/s, the
    last with gravity's fall). **It trails by about one placement cycle's lag:** each placement carries the light ball
    to its place in the hand with no velocity, and the force cap takes about three frames to bring it back up to the
    cap, so it trails 0.20-0.23 m at 30, 60 and 120 Hz and no more [V]. Carried at its offset, as before the light-hold
    rule above, it kept its lag through every placement: after 2 s it trailed 1.1-3.3 m, and at 30 Hz it sagged 38 mm
    [V]. **A heavy hold keeps its offset:** a 12 kg ball a hand of 110 N can't lift stays on the floor under the
    raised hand, and a 1 m teleport of the hand carries it 1 m along the floor, not up to its place [V]. A ball pinned
    at 45° below and beside its place, and at 45°
    above and beside it, released with the hand still: its top speed, the larger of its speed at a frame's end and
    the distance it moves in a frame, is at most the cap plus about `s_min · k` (measured with the tight hold: 4.65
    m/s from a corner below, 4.85 m/s from a shelf above; 8.39 and 8.57 m/s with M1's 5 Hz spring [V @vdw-physics,
    f710c9ac]) (@vdw-physics's follow-up; @coordinator-opus; @design-reviewer). **The tight
    hold's tests** (@coordinator-opus): a pit ball follows a hand speeding up at 100 m/s² within 4 mm
    and at its speed, at 30, 60 and 120 Hz; a ball held 20 cm into the floor sinks less than 3 mm, doesn't creep aside
    and comes out with the hand, at each rate; a ball held into a walled pile pushes it gently (no pile ball over
    1 m/s; measured 0.65 m/s), the pile stays in its box and the ball above its lower layer, and a hand input of the
    press arriving late replays to the same roots; a hand of 110 N lifts 8 kg to its place, one of 60 N doesn't.
- **Expiry at `end_frame(f)`.** Every claim whose `until <= f + 1` ends, and its holder gets a cooldown on that
  object until `f + 1 + cooldown frames`; cooldowns past their `until` end. A disconnected holder's claim simply
  expires, freeing the subtree. Claims and cooldowns are world tables, in the root (6, 12.11).
- **Same-frame grabs** of one object by two members: the first in agreed order wins and the second is refused
  `Held`, by the engine's fixed order.

**In range only** (@world-chunks, @api-eng), in a domain in which everybody has a part (3.5b; `crate::too_far`)
[V when it has run: `hands_and_pushes_count_only_in_range`]. An input is refused with `TooFar { object }`, after every other check, if
its author may not act in the cell of
- what it grabs, pushes or publishes to. A `Grab` that renews a claim is asked as well: else somebody could go away and keep a thing
  from everybody there. A refused push is spent, as any other. **What its author holds already** counts by the cell around it on the
  smallest level they take part in, if its own is smaller: whoever moves takes part in none that they pass in less than a second
  (3.5b), and would else lose a small thing from their hand by running
  [not run yet: `a_small_thing_stays_in_the_hand_of_somebody_who_runs`];
- any place its `Hand` poses put a hand in. The refusal then names the hand, which stays where it was.

**Free of it:** `Release` and `Throw`, since what somebody holds may have got out of their range by then and would stay in their
hand; and what goes along with their body (`Move`, `BodyHand`, `Away`, `SetName`), wherever that is. A `BodyHand` is within 4 m of
the body and renews what it holds, as long as that is in range: a thing that got stuck behind a wall while its holder went away
is free again once the claim ends (@world-chunks). An admin's `Clear` has no place.

**Pushes** (@coordinator-opus).
- **In M1 a push needs no hand and no reach.** It is bounded by a budget per member per second: the sum of
  `|impulse|` (the `f32` norm computed in `f64`, correctly rounded, so deterministic) over the member's counted
  pushes stamped in `(f − hz, f]` may not exceed `push_budget`; a push that would is refused as `Invalid` and isn't
  counted. **That is judged first, and any other push counts whatever comes of it,** also if its object is gone, held or
  too far off: the sum follows from the member's own pushes alone, so a machine without that object has the same one
  (3.5a; @design-reviewer) [V `pushes_spend_a_budget_per_member_per_second`, `a_push_at_something_missing_is_spent`]. So a push goes
  to everybody, also where other actions go only to those they concern (3.5b; @engine-architect). The
  per-member window is a world table, in the root. `push_budget = 0` turns
  remote push off.
- **`at` is bounded** (@design-reviewer's r14 Medium): it must lie within the object's bounding radius (from
  `Collider`, as reach uses) plus the reach slack, else the push is `Invalid`. Otherwise a tiny impulse far away
  would give an unbounded torque, inside the linear budget.
- A push on an object another member holds is refused `Held { by }`. That covers the held object itself only; a
  push on the table under a held lamp acts through physics.
- Every applied push is recorded with its author in the outcome and the history, so admins can see who did it.
- **Required before any session with strangers:** a push must come from the author's own hand, within reach
  measured against that input stream's hand pose, and a hand's target must be bounded: a maximum distance from
  the member's own rig or head, and a maximum change per frame. Otherwise a modified client puts its hand next to
  anything and neither reach check bounds anything (@design-reviewer's r14 point 4, widening the ruling's (b), accepted by
  @coordinator-opus). This is not optional; it gates opening a world to strangers.
- **Agent powers** (user rulings, relayed by @coordinator-opus, overruling the hand-less gate of;
  @item:primordial-engine/agent-actions-within-the-owning-user-s-simulatio). This settles the strangers-gate item on
  hand-less grabs. The design below was decided by @coordinator-opus (with
  @fable-reviewer's and @design-reviewer's review of 95fc4bfc). It is built in a later slice; slice B
  has none of it (below).
  - **What an agent may do.** Any action at any speed and distance, moving instantly and grabbing objects of any
    size, as long as the object lies within its owning user's simulation range. That is the one bound on where an
    agent acts. Agents may set up "chunkloaders" that force regions loaded, only with their owning user's approval
    (M4 regions). The sim-range check is not in slice B (@engine-architect places it in the plan).
  - **Agent powers are a per-member right, granted by the world's admins.** Admins and the members they trust have
    it; guests don't unless an admin grants it. A person acting as their own agent is the same member, so the right
    is checked on the member, never on a claimed actor (an `Input` names none).
    - A role bit `perm::AGENT` (5.4; `1 << 1`, stored but not checked until agent powers are built) gives the
      default: the admin role has it, Guest doesn't. **M1's joiner has it** (@coordinator-opus): the
      genesis record admits both the opener and the joiner `ADMIN | EDIT | AGENT` (2.4;; until
      @engine-architect's join branch lands, the interim genesis gives the joiner `EDIT | AGENT`), since M1's slice
      needs either machine to edit through an agent.
    - A per-member override row in governance, written only by admins, grants or revokes it for one member. Like
      every governance change it applies from its point in the agreed order, so every member applies it from the
      same frame. The member list shows who holds agent powers.
  - **Without the right, hand-less inputs are refused** (`NoPermission`), so reach binds the member: a `Grab` with
    `hand: None`, and a `Push` with `hand: None`. Grabs and pushes both need the member's own hand within reach.
    Hand inputs are unaffected. The push budget applies to everyone, with or without the right.
  - **`Push` names its hand** (@design-reviewer's M1 on 95fc4bfc): it gains `hand: Option<ObjectId>`, as `Grab`
    has. This is a codec change to the `Input` payload above (a world-format version change, like the `Protection`
    layout below). With a hand, the hand must be the author's own (`NotYourHand`) and the push within reach: the
    hand's target within `reach + slack` of `at`, or of the object's bounding spheres (as a grab's reach) when
    `at` is `None`. This is the push rule required before strangers, above. Without a hand, the push needs the
    right.
  - **Per-member caps, set by admins,** in the same per-member override row. An absent field takes the world
    setting:
    - `max_claims`, the number of objects the member may hold at once: world settings 4 without the right and 16
      with it, bounds 1 - 64, starting values to tune. Hand claims count; a renewal does not count again. One past
      the cap is refused with a new additive seam reason, `TooManyClaims { limit }`, from @engine-architect
      (`TooLarge` would read as a size limit, which the user ruled out).
    - `max_chunkloaders` (M4): 0 without the right, a small stated default with it. The owning user's approval is
      still required on top.
    - `push_budget`, as now.
  - **Holds and locks win.** An agent's grab never takes an object another member holds (`Held { by }`, as for any
    grab), nor one under its owner's lock.
    - **The lock** is a flag in `Protection` (`flags: u32`, bit 0 = no grab or push by others), so it follows
      7.8's owner rule and covers the subtree. Unknown flag bits are refused (`Invalid`). Adding the field
      changes `Protection`'s row layout, a world-format version change.
    - Under the lock, any other member's grab or push, by hand or hand-less, **admins included**, is refused
      `Protected { owner }`. The owner's own agents are the owner, so they are not bound.
    - **Admins may clear the lock flag**, and only that flag, not the rest of the `Protection` row. This is a
      deliberate exception to 7.8, so a departed owner's lock does not bind a shared object forever. The clear is
      an edit, recorded with the admin as author. An admin who must move a locked object clears the flag first.
    - The lock refuses grab and push inputs only, not physics: a thrown object can still knock a locked one over.
      To make an object immovable, make its body static.
    - Another member's object parented under a locked subtree can still be taken out by its own owner.
    - **Locking does not leave others' holds alive** (@design-reviewer's nit on fac22bf6) [I]: a claim by another
      member on a locked object is not renewed, neither by a renewing `Grab` (refused `Protected { owner }`, so the
      lock is checked before the renewal path returns) nor implicitly by an engaged hand input. It ends at its
      `until`, at most `claim_ms` after the lock.
  - **Admin force-release:** an admin-only `Release { object, force: true }` ends any member's claim. Admin status
    is checked at the applying frame. It is recorded with the admin as author, and its outcome names the holder,
    who is told who released the object. The holder then gets the normal grab cooldown, so they cannot simply
    re-grab next frame. (An admin-chosen hold-off per member and object is a possible later option, not in this
    design. Revoking the right or removing the member are the stronger remedies.)
  - **Visible holder and visible hand-lessness:** every claim shows who holds it, in refusals and the record. A
    hand-less claim has `hand = ObjectId::NONE`, and `Push` in `Footprint` gains `hand: Option<ObjectId>`, so a
    hand-less action is shown as such ("moved by X, hand-less").
  - **Order of checks** for `Grab` and `Push` (@design-reviewer's Low): the hand (`NotYourHand`), the right
    (`NoPermission`), the lock (`Protected { owner }`), `Held`, the claim cap (`TooManyClaims`, grabs only), then
    reach. The existing decode, object, `Body`, cooldown, renewal, `at` and budget checks keep their places around
    these. A locked and held object therefore gives `Protected` everywhere.
  - **Speed-change caps on pushes** (push tunnelling; @coordinator-opus, @fable-reviewer). The N·s budget protects heavy bodies; these protect light ones, which one budget-sized push
    would send at about 110 m/s, through walls (@design-reviewer's arithmetic on the 18 g ball).
    - **Per push:** `|impulse| / m` may not exceed `max_push_dv`. **Speed cap** (@design-reviewer's Medium on
      5da33763, accepted by @coordinator-opus): the push is refused if `|v + Δv|` would exceed
      `max_push_speed`, where `v` is the solver's linear velocity when the push applies and `Δv = impulse / m`.
      That `v` already includes earlier pushes of frame f, because pe-replica's `step` hands each applied entry's
      push to the solver as the entry applies (`bodies::push` right after `apply`), so they are not added again
      and several pushes in one frame cannot each pass (@design-reviewer, pe-replica `step` at ce6b8936). A
      per-second speed-change budget would bound acceleration, not speed: sustained pushing, or several members on
      one ball, would still reach tunnelling speeds, so the speed cap replaces it (no `push_dv_budget`). The N·s
      `push_budget` stays. All apply to everyone, members with agent powers included.
    - Defaults [I, starting values to tune]: `max_push_dv` 5 m/s and `max_push_speed` 10 m/s, as integer mm/s
      settings (`u32`), bounds 0 - 1,000,000, where `max_push_dv = 0` turns pushes off. Admins may raise either per
      member in the per-member override row, with "no limit" allowed (`u32::MAX`).
    - **Mass and velocity come from the solver** (my choice, which @coordinator-opus left open). `m` and `v` are the
      body's mass and its current linear velocity in the solver when the push applies (frame f's physics state
      plus that frame's earlier pushes, as above): mass
      with the body's world scale applied the solver's way (non-uniform scale included) and hull volumes from their
      blobs, which pe-world may not hold at apply. pe-world reads them through a query the replica passes to
      `apply_input` (a seam change, with @vdw-physics). It is deterministic because the physics state at the start
      of frame f and the agreed order of its pushes are the same on every machine, and the replica holds the solver
      there. `BodyState` cannot serve:
      it is written only at cut frames. A push on a body the solver does not hold as dynamic, or whose mass is not
      positive and finite, is refused `Invalid`, never divided by zero.
    - **Spin: in M1 a push acts at the centre of mass** (the option @coordinator-opus left to me). A `Push` whose
      `at` is `Some` is refused `Invalid` until a later slice bounds angular speed change too. So the linear caps
      bound everything a push does. (Slice B accepts `at` within the object's radius; the agent-powers slice
      narrows it.)
    - Over either cap, the push is refused with a new additive seam reason, `TooFast { limit }`, the cap in mm/s
      (from @engine-architect, beside `TooManyClaims`; `TooLarge` would read as a size limit). A push is never
      scaled down. Refused pushes do
      not count against `push_budget`.
    - Physics adds continuous collision detection against static geometry for small dynamic bodies, on the
      deterministic path (@vdw-physics's part of the decision).
    - **The tested envelope, and above it** (@coordinator-opus, option (b) for M1, on @fable-reviewer's
      advice). The engine sets no hard speed bound: one would narrow the user's "any speed" ruling, and
      would not close the hole, since throws, collisions and scripts can still take a small body past it.
      - **Tested** [V, @vdw-physics's widened sweep, physics/ccd 1cda443e, 73 aims per case]: spheres of radius down to
        0.5 cm against walls down to 1 cm thick, at 30, 60 and 120 Hz, CCD on: nothing fails at 50 m/s or less, at any
        tested rate, size or wall thickness (deepest press-in 1.3 cm). Above that, two failures, classed apart by
        @vdw-physics's rerun: small balls can **tunnel** through thin (1 cm) walls (or end embedded in
        them), from 150 m/s at 30 Hz and 75 m/s at 60 and 120 Hz; against the pit's 20 cm walls they never pass through,
        up to Box3D's 400 m/s cap, but small balls (2 cm and under) can end **embedded** in the wall or floor, from 200
        m/s at 30 Hz and 75 m/s at 60 and 120 Hz. No ball is deflected over the 1.2 m walls. The pit's 6 cm ball never
        embeds and tunnels only at 120 Hz, at 400 m/s, through 1 cm walls. Why higher rates fail at lower speeds has a
        mechanism [V, per-step trace]: time of impact leaves the ball at the wall at full speed, the next step's new
        contact is soft, and higher rates have fewer sub-steps per step (8 at 30 Hz, 2 at 120 Hz) to push it back before
        the next collision pass, which with a thin wall picks the far face. The figure is final once the high-speed
        tunnelling run on two machines gives equal state roots.
      - **That two-machine run is an M1 acceptance item** (@design-reviewer's nit): before M1 acceptance,
        @vdw-physics's tunnelling case in the release test binary @engine-architect runs here and on the second PC.
        If the roots differ, a hard bound goes in until (c).
      - **The default does not change:** `max_push_speed` stays 10 m/s. Only an admin's choice goes above the
        envelope.
      - **Above it,** small objects can pass through thin walls or end embedded in thick ones. An admin may still
        raise `max_push_speed` to "no limit"; Box3D's 400 m/s ceiling is the real top (the box3d fork's
        `default_world_def()`, `maximum_linear_speed` 400 × length units, with length units 1, which pe-physics keeps:
        a clamp on the solver's velocity, not a per-step travel limit [V, @vdw-physics]). That is the admin's own choice: the admin interface shows the
        tested limit and warns above it, whenever that interface exists.
      - **(c), after M1** (@vdw-physics, on the docket): confirm the spin cause first (a 0.5 cm ball at 75 m/s
        spins at about 15,000 rad/s), then try an angular-speed clamp or a substep.
    - Tests: the largest allowed push on the lightest ball (`max_push_dv` exactly, then 1 mm/s over); the speed
      cap's edge on a ball already moving, and repeated pushes stopping at `max_push_speed`; two pushes on one ball
      in one frame, each under `max_push_dv`, whose sum crosses `max_push_speed` (the second refused); a scaled body's mass
      (@vdw-physics); a push on a static body and on a body with zero density refused; a push with `at` refused;
      an admin's raised cap applied from its point in the agreed order.
  - **Tests:** a guest's hand-less grab and push are refused, and pass once an admin grants the right; a granted
    member grabs across the room; an agent's grab of a held object and of a locked object are refused, and an
    admin's too until the admin clears the flag; the claim cap's edge (cap, cap + 1, renewal at cap) with and
    without the right; an admin force-release, and the holder's re-grab refused `Cooldown` until it ends; a push
    with a hand, in and out of reach; unknown lock bits refused.
  - **Not in slice B.** In B any member may send hand-less inputs, `Push` has no hand, and there is no right,
    lock, cap or force-release. B stays off the strangers gate's list of done items.

**What the replica gets.** `Footprint` gains the pushes (object, impulse, `at`, author). The replica reads
`hands()` and `claims()` every frame. A refused grab's outcome names the holder (`Held { by }`), which is what
the display layer's "slides out of grip" cue needs (7.2).

New seam reason: `Reason::Cooldown { until: Frame }` (@engine-architect, docked as
@item:primordial-engine/pe-seams-reason-cooldown-until-frame-for-pe-worl).

**As built (slice B)** [V `crates/pe-world/src/input.rs`, `tests/input.rs`]:
- **`span` counts frames** (a correction of the text above): a pack covers `stamp ..= stamp + poses.len() - 1 +
  hold`, so the `Hand` row's `span` is `poses.len() + hold`, as replica.md's `HandRow` reads it ("from its stamp,
  `span` frames"); `poses.len() - 1 + hold` is the last covered frame's offset. `has_prev` is set when the row's
  old `span` is nonzero (a hand made at admission has `span` 0).
- **Reach** (7.2) is two world settings beside the three above [I, for review]: `reach_mm`, the hand's reach from
  its target, default 100 mm, bound 0 - 2,000; and `slack_mm`, default 50 mm, bound 0 - 1,000. A grab is in reach
  when the hand's target is within `reach + slack + r` of the centre of any of the object's bounding spheres; a
  push's `at` must lie within `slack` plus the object's radius, the largest `|c − P| + r` over its spheres, from
  its own world position `P`.
- **Bounding spheres:** one per `Collider` that is on, on the body and on its compound children (descendants reached without
  passing another `Body`), centred at the shape object's world position (its frame's, without a `Transform`), with
  radius `size[0]` for a sphere, `size[0] + size[1]` for a capsule, and `|size|` (read as half extents) for a box,
  mesh or hull, times the largest axis of its world scale.
- **Order of checks.** `Grab`: decode, the object (`Unknown`, or `Deleted` with a tombstone), the hand
  (`NotYourHand`), a `Body` (`Invalid`), the author's cooldown, then a renewal of the author's own claim stops
  there; otherwise `Held` (the first claim in id order names the holder), then `Supports`, then reach. `Push`:
  finite values, the object, a `Body`, `Held`, `at`, the budget. A hand input: the poses' values, then the hand. A
  `Pos` that does not decode canonically is `Malformed`: a decoded `Pos` is in range by construction.
- **You can't pick up what you're standing on** (the 2026-11-28 live test, "if im standing on fop of a heavy object
  and hold down grip, i call thrpugh it"; @coordinator-opus's ruling after @fable-reviewer). A player's move treats
  what its owner holds as absent (8.2), so a claim of its own ground would drop it through. A `Grab` of the body one
  of the author's player bodies stands on, or of an ancestor of it, is refused `Supports`, with a hand or without
  one (an embodied agent's API claim). A member without a body is unchanged. The ground is the dynamic body the
  mover's probe stood on (pe-physics `player_ground`; static and kinematic ground can't be held, so it is never
  recorded), written by pe-replica after each frame's moves (`World::write_grounds`). It counts until
  `GROUND_MS` (250 ms) after the frame it was last stood on, so a jump or a wobble opens no gap; a newer ground
  replaces it. The pick asks the same check, so a closing hand passes to the next thing in reach (a crate on the
  platform).
- A renewing `Grab` that names another of the author's hands moves the claim to it: a new hold for that hand, so
  its reach is checked (`OutOfReach`), though not `Held` (@design-reviewer's Low 1).
- **The client's pick** (@coordinator-opus and its ruling, after @fable-reviewer): `grab()` applies
  through `grab_check`, its checks in the order above, read-only, and `World::pick_grab` asks the same function which
  object a closing hand should name (app.md 3, step 2). It takes bodies marked `grabbable`, hands excepted, whose
  **real shape** is within `reach_mm` alone of the target the client is about to send (11-27 ruling,
  after the friend test's "if one of them is large, i cant grab anything": the bounding sphere of a
  platform contains a hand above it). A real shape is a sphere, a capsule, or the oriented box of `size` (times the
  scale on each axis) for a box, hull or mesh; each lies inside its bounding sphere, so a pick is always in a
  `Grab`'s reach. They are ordered by the gap between the hand's sphere (`HAND_RADIUS` 0.09 m about the target) and
  the shape, 0 for everything it touches, then the smaller bounding radius (a ball in the hand beats the platform
  it lies on), then the nearer centre, then the lower id. The pick goes over the bodies near the hand only: a grid of
  the grabbable bodies' bounding spheres, no part of the state, follows whichever copy of the world asks by comparing
  rows (`near`), and what it leaves out is out of reach. `grab()`'s own reach check keeps the bounding spheres
  (reach plus slack), which a pick's choice always passes. `grab()` itself checks
  neither `grabbable` nor, for `hand: None`, reach: a gap docketed for after M1. `until` only ever grows. A
  hand-less claim has `hand = ObjectId::NONE`. A pack whose hand is gone is dropped at the next `end_frame`, and so
  is a pack whose next pose cannot be placed (the hand's frame moved so the pose is out of range): nothing of that
  pose is written, and the hand keeps the last pose and `Hand` row actually written, as past coverage
  (@design-reviewer's ruling on @chunks-reviewer's Low 2). A hand input on a hand with no `Transform`, or whose
  frame has no world pose, is `Invalid`; `OutOfRange` is only a pose its frame cannot hold.
- **A mesh or hull's `size`** is the half extents of the blob's bounding box about the shape's origin
  (@design-reviewer's ruling on its Low 2 and @chunks-reviewer's Low 3). Import writes it, and edit validation will
  check it against the blob once blob validation exists; physics and LOD want the same box. Until then the bound
  trusts `size`, and a zero `size` makes the object grabbable only within reach plus slack of its origin. **A `Body` with no `Collider`** has no spheres: no hand can grab it, and a push's
  `at` must lie within the slack of its origin.
- **A push past the budget is refused `Invalid`**, so a sender cannot tell "wait" from "wrong"; a reason of its
  own is open (an additive `Reason` variant, @engine-architect's).
- **The apply order of a frame** (@coordinator-opus, option (a); @fable-reviewer's conditions are requirements):
  - A frame's entries apply in **phase order first, then agreed order within a phase**. The phase is
    `pe_world::input_phase`: 0 for a hand input, 1 for any other entry, read from the class and the payload's first
    byte. There are **exactly two phases**; another is a spec change.
  - An author's own same-frame entries can therefore apply out of their sequence order: a `Grab` sent before a
    hand input of the same frame applies after it, so its reach is measured after the hand moved.
  - **The phase is part of the determinism contract.** It reads only the entry, never world state; changing it is
    a world-format version change.
  - **Void entries are removed before the sort.** Verdicts are computed in chain order; the sort never decides
    which entries are void.
  - **Hashes stay in agreed order.** Cuts, chains and the change record are unchanged; only the state root reflects
    the apply order.
  - **One helper, one path.** pe-replica has a single "entries of frame f in apply order" function, a stable sort
    by `WorldModel::phase` (default 0; PeWorld returns `input_phase`), and every path that applies a frame's
    entries uses it: `Replica::step`, rung-1 repair replay, rung-2 re-simulation, prediction, merge replay and the
    harness oracle (@vdw-physics owns the helper and the seam). The harness tests a frame where a grab precedes a
    hand input in the agreed order: every member and a replay measure reach after the hand moved.

**Tests the slice must have** (@coordinator-opus): grabbing a held object's ancestor is refused and its child
allowed, in both orders; two members grabbing one object in the same frame; implicit renewal surviving one void
renewal; a disconnected holder's claim expiring and freeing the subtree, with a long-`hold` pack not renewing it;
the tray's holder renewing while someone takes the cup; the push budget and `push_budget = 0`; a push with `at`
outside the bound.

### 8.2 Player bodies and the Move input (friend-test locomotion, L2)

The friend test's first-person locomotion (the user; engine-architect/friend-test-replan.md section 6,
piece L2, @item:primordial-engine/locomotion-l2-pe-world-a-player-body-per-member-t). pe-world holds the body and
its input; pe-physics moves it (L1's `move_player`, @vdw-physics); pe-replica's drive calls one per body per frame
(@engine-architect). All [I] until the friend test runs.

- **Only presets that ask for bodies get them.** The plane registers the engine component `Player` (id 12) at
  genesis, through `SimStore::register_engine`; the ball pit never does, so its registry, its members (two root
  hands) and its roots are M1's. The registry table carries `Player` to a joiner like any description (6.6).
- **The body** is `ObjectId::body(line, member, 0, frame)`, made by world logic with the hands, at genesis in `World::admit` and
  after that when the member's arrival applies (8.2a): a
  root whose `Transform` is at the feet (the spawn slot's feet, on the floor), with a `Player` row and a `SimSize`.
  It is 3.5's avatar root: the hands are its children, at the same offsets from the feet as M1's root hands. It has
  no `Collider` or `Body` row: pe-physics builds the player's capsule from its own tuning when it sees a `Player` row
  (`add_player`). Players are walls to each other there (the friend test of 11-27, the user's,
  superseding 3a's pass-through; replica.md 9's mover), and a player's own hands keep it from shoving what they
  reach for (point 3).
- **Its drawn shape** (@engine-architect) is the body's one other child,
  `ObjectId::body(line, member, 1, frame)`: a `Transform` 0.85 m above the feet, a capsule `Collider` (r 0.25 m,
  half-height 0.6 m), a `Renderer` of the same size, a `Material` and a `Standard`, with no `Body`, so it is never physical. It is what the view draws of
  another player. `add_player` takes the physical capsule from `PLAYER` tuning, never from this child. The body root
  never carries a `Body` row: if it did, the drawn capsule would become its compound collider and count in `bounds()`
  for reach (@chunks-reviewer). The body never turns, so its frame is the world's axes
  at its feet. A returning member keeps its body.
- **A body is placed like a hand** (7.5, 7.6; @chunks-reviewer's I1 and M1): no edit writes or removes a `Player`
  row, and none writes a body's `Transform`, `Body` or `Collider`, reparents, deletes, copies or tags it, the owner's
  own edits included. Each is refused `Invalid` naming `Player`. No script writes a body's rows. Only world logic
  and the mover place a body: the void respawn, and a script's `place_player` (7.9), which is a world-logic command,
  not a row write. The same holds for the drawn shape,
  whose look (`Renderer`, `Material`, `Standard`) stays editable, as a hand's is. No edit creates, copies or reparents anything directly
  under a body, so every child of a body is logic's: its hands and its drawn shape. Under a hand is allowed.
- **`Player`** holds the owner and the newest Move sample: the stick (i8 steps of 1/127 after the dead zone), the
  stick's yaw, the cumulative heading (a wrapping u32, 2^32 one turn, positive turning left, 0 facing -Z), the press
  count `jumps`, the head's rig-frame pose and whether it is tracked, and `away` (`Input::Away` below). Three fields
  are derived by pe-world, from rows alone, so every machine has them and rollback restores them:
  - `jump`, 1 only on the frame `jumps` rose: the mover's one-shot jump. The first sample a body gets adopts the count
    without a jump, so a held or re-sent sample never jumps twice;
  - `prev_head` and `prev_heading`, what the step used last frame, rolled forward by `end_frame`: the mover's
    room-scale step is the difference, rotated by the heading;
  - `moved` and `prev_feet`, how far the feet moved over the last frame, at most `MAX_MOVED` (0.5 m [I]: about the
    mover's top speed plus a fall's over one step), so a respawn or a bad mover step can't open a hand's reach
    (`prev_feet` is `pos - ORIGIN`, 4.2).
- **A placed body** (7.9's `place_player`): pe-replica puts its player at the new feet at rest, as the void
  respawn does (`players::respawn`: velocity, ground, coyote time and press buffer start over), and its hands follow
  as from any teleport, a held object with them (past the hand's teleport distance the hold moves with the hand; it
  is not flung). Its heading is the owner's and doesn't change. **Order in one step:** a place from the pre-physics
  logic is applied before the moves, the frame's walk then moves the player from there, and the void check runs after
  the walk, so a place below the void depth is undone by the void respawn in the same step. A place from the
  post-physics logic takes effect after the step; the next frame's move starts from it.
- **`Input::Move { body, samples, hold }`** (tag 6): the owner's samples, packed and held like a hand pack (8.1),
  1-16 samples. Sample `j` is what the step reads at `stamp + j`; the last is held `hold` more frames, and after that
  the stick is zero (the body stops, the heading and head stay). Any other member's is refused `NotYourHand`
  [I: pe-seams has no reason of its own for a body]. A sample is refused `Invalid` for a stick axis of -128, a head
  more than 50 m from the rig's origin on an axis, or a non-unit head rotation. `MoveSample::quantise_stick` is the
  senders' quantiser: the stick's length clamped to 1, each axis rounded to 1/127, symmetric (@xr-eng). The samples are raw values, never a velocity (the trinket seam). The rate is a
  hand pack's: one pending pack per body, which each Move entry replaces, of at most 16 samples. A per-author entry
  budget would be pe-agree's, and it has none yet [V: pe-agree core.rs 310].
- **`Input::BodyHand { hand, poses, hold }`** (tag 7): `Hand`'s pack for a hand whose parent is the author's body,
  each pose an `Offset` and rotation in the body's frame, at most 4 m from the feet on an axis. The sender computes it
  from the heading and head pose it put in that frame's Move (the two must agree, or the hand and the body it hangs
  from disagree by a frame's turn); receivers only read the result, so no trig runs on the step side. A world-frame
  `Hand` input still works on a body's hand (converted to the body's frame), and each kind of input ends the other's
  pending pack. Both are in phase 0 with `Hand` (8.1): `input_phase` now names tags 0, 6 and 7. A world without bodies
  has no such entries, so its frames apply as before.
- **`Input::Away { body }`** (tag 11; the domain browser's B3,
  @item:primordial-engine/domain-browser-m2-b3-away-look-a-visible-idle-bo): the owner is connected to this domain but
  present in another, and its body shows **idle** where it stands, the user's ruling of 2026-12-16 ("a visible idle
  body", not a hidden one: vanishing bodies hurt verisimilitude). pe-app sends it when a session stops being present
  (@browser-eng's `Sim::take_presentation`). Applying it sets the row's `away` byte, zeroes the stick, jump and
  tracking, levels the head along the heading (its position stays, since moving it would be a room-scale step) and
  drops the body's `Move` pack. The row takes the entry's stamp and keeps its span (0 if the body never moved, so its
  first Move is still a first), so the coalescer's `preview_move` never previews a late Move from before it over the
  idle body. Each of the author's hands on the body goes to its rest place (the spawn's hand offsets), open,
  disengaged, with no fingers and no pack, as a fresh one-frame input with no previous one, so pe-replica drives it
  there and never coasts it; and every claim the author holds with those hands ends as a `Release` would (no throw, no
  cooldown). The body stays under physics, so it rests on the ground and can be pushed. While it is away its hands'
  `Grab`s are refused `Invalid`. The owner's next applied `Move`, `Hand` or `BodyHand` brings it back (clears `away`,
  and names the body in its footprint), so a lost "I'm back" can't leave a walking player idle; one who comes back and
  gives no input stays idle until it does, which is true. Any other member's is refused `NotYourHand`; a world without
  bodies has nothing to be away with. Phase 1 (8.1), with the releases: a pose input of the same frame applies first,
  so `Away` wins its frame [V pe-world `an_away_entry_shows_the_body_idle_and_lets_go_of_what_it_holds`,
  `an_away_body_comes_back_with_its_owner_s_next_pose_and_takes_no_grab_until_then`,
  `an_away_entry_is_its_owner_s_and_round_trips`,
  `a_late_move_from_before_away_never_previews_over_the_idle_body_and_a_first_move_after_away_takes_no_step`].
- **`Input::SetName { body, name }`** (tag 14; A1, the user's ruling of 2026-12-21 that other players see your name): the
  author's own body goes by `name`. The row is engine component 23, `PlayerName { len, text[128] }`, on the body, registered
  when the world first holds one, so a world without names keeps the root it had. At most 32 characters and 128 bytes of
  UTF-8, the bytes past `len` zero, so one name has one encoding; the empty name is no name.
  - Refused `Invalid`: text that isn't UTF-8, is past either limit, or holds a control character, a line or paragraph
    separator, or a character that changes the direction text reads in. The refused characters are a fixed list
    (`PlayerName::forbidden`), not a library's Unicode table, so every machine agrees. `NotYourHand` for any body but
    the author's. The name it already has notes `NoEffect`. It works while the body is away. Phase 1; it names the body.
  - **No edit or script writes or removes the row**, an admin's included (`Invalid`).
  - It grants nothing and needn't be unique: who a player is stays its key, and every act on a player goes by it.
  - It leaves with the body, so a player sends its name again after every admission. A world without bodies has no names.
  - It goes to everybody, wherever they are (3.5b), as the arrival does that everybody makes the body from: it comes once a visit, and a
    player far away lists who is there by it too.
    [V pe-world `a_player_names_its_own_body_and_nobody_else_can`, `a_name_that_can_t_be_shown_plainly_is_refused`].
- **`Input::Invite { key }` and `Input::Uninvite { key }`** (tags 12 and 13; the Private item,
  @ticket:primordial-engine/domain-setting-private-invite-only-an-invited-pl, the user's rulings of 2026-12-16): an
  admin puts a player's key on the domain's **invited list**, or takes it off. The list is engine component 18,
  `Invited { count, keys[64], by_name }`, on the object that carries the `Access` row (`World settings`), registered when the
  world first has one; keys in the order they were added, no key twice, at most 64 [I], never the all-zero key (world
  logic's, `Invalid`). A Private domain (app.md 4.3) admits a player who isn't a member only if its key is on it
  (`World::admits_key`, the list's own test) or it is one of the domain's admins (pe-app's
  `address::WorldAccess::admits_key`, @coordinator-opus 2026-12-17).
  - **Operations, applied in order** (@fable-reviewer's condition 1): each input changes the list as it stands at its
    place in the agreed order, so several admins acting at once lose nothing. Two admins' invites of different keys in
    one frame both stand; a removal crossing an unrelated invite leaves the removed key off. **No edit writes the row**,
    an admin's included (`Invalid`): a whole-row write would lose a crossing invite or bring back a key just removed.
  - **By name** (@browser-eng's finding, 2026-12-23): bit `i` of `by_name` (two `u32`) says that an admin's `Invite` named
    `keys[i]`. Only that gives a player a friend's role (guest rights); whoever is on the list because they were there when
    the domain was made Private may come back and no more. An `Invite` of a key on the list without the bit sets it, the
    seeding neither sets nor clears one, and it goes with its key [`only_an_invite_puts_a_player_on_the_list_by_name`].
  - An `Invite` of a key already on the list by name notes `NoEffect`; one past 64 is refused `Full { limit: 64 }`; an
    `Uninvite` of a key not on it notes `NoEffect`. Only an admin's applies (`NoPermission` otherwise); a world without
    an Access row refuses an `Invite` `Invalid`. Phase 1. Neither names an object.
  - **Making a domain invite only seeds the list**: the apply of an edit that changes `Access.private` (0 anyone, 1
    invite only, 2 friends; app.md 4.3) to 1 from another value adds every
    member of that frame but world logic's key (in key order, the ones already on it kept), so every replica seeds the
    same set and a join landing between the admin's composing and the frame isn't missed (@engine-architect's 1). The
    edit's footprint names the row. Any other change keeps the list as it is, one to friends included.
  - **Any removal of a member takes its key off** (@engine-architect's 4; @coordinator-opus, 2026-12-17): pe-replica's
    apply of an admin's kick (`Remove{k, Admin}`), the game's split (`Split`) and a forged admin claim's removal of its
    author, so it can't join a Private domain again until an admin invites it again. A member's own leave and a
    `Departed` keep the invite. A kick of a key that has already left (its own `Leave` ordered first) is refused as
    any kick of a non-member is, and keeps the invite: the admin takes it off with `Uninvite` (@world-model's L1 (b);
    the Sessions and People pages' Take back invite sends `Uninvite` alone, since a kick is governance's).
  - **A home's list is set at genesis** (`World::set_home_access`, pe-world `preset::m1_session_home`): world logic
    sets `Access.private`, then, when Private, the admitted members first, then the list its `domain.toml` keeps, as
    many as fit (keys past 64 are left off, never a failed opening), so a home is
    never open before its setting and its invites last across openings (pe-app saves the list beside the home, since
    the settings root is scenery) [V pe-world
    `turning_private_on_invites_the_members_and_only_an_admin_s_invites_change_the_list`,
    `two_admins_invites_in_one_frame_both_stand_and_a_crossing_removal_stays_removed`; pe-replica
    `a_kick_takes_the_kicked_key_off_the_invited_list_and_a_leave_keeps_it`].
- **`Input::Clear { maker }`** (tag 20; 15 to 17 are presence's): 7.8b.
- **The frame, as pe-replica's drive runs it** (@engine-architect, L3): each body's `Player` row into L1's
  `MoverInput` (`walk_axes` in pe-physics turns heading plus stick yaw into world axes with the fork's trig), then
  `move_player` in id order, then the hand targets from the returned pose times each hand's local transform, then the
  step. The body's pose is written back to its `Transform` like any bound body's. `World::players()` gives the rows
  in id order; `World::body_of(member)` the body.
- **The void** (the user's): a body whose feet the move leaves more than `players::VOID_DEPTH` (30 m)
  below the domain's origin, the plane's floor top, is put back at the world's respawn point
  (`WorldModel::respawn_point`: pe-world's `World::join_spawn`, the lowest free spawn slot), at rest: pe-replica
  removes the player and adds it again there, so its velocity, ground and jump timers start over, and writes that
  pose. It happens inside the step and reads only hashed state, so every replica respawns the body at the same frame
  and place, and a rollback or a replay repeats it. The hands follow as from any teleport (8.1). A world model without
  a respawn point (the default) lets the body fall on. Other bodies that fall are not put back [V
  `crates/pe-replica/tests/players.rs`].
  - **In a domain with a range** a body that is a guess here (3.5a) isn't put back: the floor may only be missing on this
    machine. It falls on until its place is here. Whoever has the place knows at the frame whether there is a floor, and a guess is
    never signed, so nobody ends up with another place for the player.
  - **Meanwhile the player counts as being at the height where the fall began,** over the place they have walked on to, in what is
    fetched around them and in what they sign (3.5b; pe-app's `own_fall`). Else their floor would soon be too far away to be wanted.
  - **It ends:** at `players::GUESS_DEPTH` (300 m, about ten seconds) the body goes from this machine's world, also if the respawn
    point is here. Put back there it would still be a guess, and for the others stand where the floor is, for good.
  - **Where the respawn point isn't here** a body that falls for sure goes, too, as anything that goes to a missing cell.
  - **Whoever has no body comes in anew:** a player
    who is in and has none for half a second aims at where members arrive, as in a join, and comes in anew (8.2a) unless their
    body comes with that place.
- **Reach** (7.2, @engine-architect): a grab by a body's hand is judged before this frame's step moves
  the body, so its reach adds the body's `moved`, about |v|·dt (7 cm at 4 m/s), at most `MAX_MOVED`. A known
  looseness that a later reorder of the input phase around the mover could remove. Every other reach path
  (`pick_grab`) measures through `world_transform`, which composes the body. A push names no hand: its `at` is a
  world point checked against the object's bound. A throw's velocity is the sender's world velocity (`Throw`
  carries it), so it already includes the body's; pe-world adds nothing.
- **Leave** (2.4): a body's hand's children become roots keeping their world pose. What an edit put under the drawn
  shape (one level below the body, which `not_into_body` allows) is its editor's, not logic's: it becomes a root too,
  keeping its world pose, its subtree, its claims and its rows (pe-review-astra's area 02 §1; @coordinator-opus's
  ruling (a), 2026-12-21), and `LeaveReport::moved` lists it. This takes a body's logic children to have no logic
  children of their own: an avatar that gives them some must change the leave with it. Then the leaver's body goes,
  with its drawn shape and its Move pack. `LeaveReport::bodies` names each body, then the rest of its subtree. A rejoin
  makes a new body (the id includes the frame) [V pe-world
  `a_leave_keeps_what_others_put_under_the_body_s_drawn_shape`].
- **In the root** (6.2): pending `BodyHand` and `Move` packs sit in the hand-packs table under 17-byte keys (the id
  and the tag byte 1 or 2), in key order, and in the older state hash only when there are any. A player body's
  ground (8.1's `Supports`) sits there too, under the body's id and tag 3, its value the ground's id (`u128`) and the
  last frame it counts (`u64`), both little-endian, only while it counts: the end of a frame drops one that no longer
  does. A world without bodies, or where nobody stands on a dynamic body, has exactly the tables, and the root, it
  had.
- **Not yet:** platform carry (ruled out for the first mover); the course to platform on (L7); pe-api's
  body in `view_objects` and an agent's reach from the body (L5, @api-eng); the view's rig (`local_rig` = body + R(heading)
  · (-head offset), pe-app, L3).


### 8.2a A body comes in (`Input::Arrive`, tag 24)

A player's body in a domain comes with an entry of their own (`pe_world::arrive`). An admission from the agreed log only records the
member (`World::arrive`), wherever they are and whoever has that place; genesis still makes its members' bodies itself (`World::admit`).
In a domain without bodies an admission makes the hands (2.4). Their game sends the entry until the body is there (pe-app's
`own_arrival`): also when agreement voided one that came too late.

- **Two forms.** *Anew*: a new body with two hands, `ObjectId::body(line, member, 0, frame)`, at the arrival spot (2.4) or at a chosen
  place. *Wakes*: the author's away `body` is here again and keeps its id.
- **The newest one counts.** It ends every earlier body of its author's, with its hands; what they held is let go, and what
  somebody put under them stays where it is, as when they leave (2.4). That holds even if there is no room for the new one. So nobody has
  to know whether there is a body elsewhere.
- **The table `ARRIVED` (19)** has one row for each member: `frame u64 ‖ body u128 ‖ at the arrival spot u8`. It follows from the entries
  alone, so everybody has the same, and each two members compare it (agreement.md 3b). In a domain of which everybody has a part each body
  has its row, one that came by no arrival with frame 0. **A body its owner's row doesn't name counts no more:** it goes with its hands
  when a place that stood still goes on (3.5a), before anything else happens there. Whoever left has no row.
- **What everybody checks:** the author is a member; they are present in every cell around a chosen place that is looked at, on every
  level they take part in from cells of 8 m up (those of things larger than 12.5 cm), and they have part in ordinary ones of 32 m;
  and their last arrival was at least 10 s ago (`Cooldown`). One exception: after one at a chosen place, where there may have been no
  room, one at the arrival spot goes at once, though not in the same frame. An arrival refused for one of these doesn't count.
- **What those check who have the place:** somebody who isn't an admin may choose a place at most 1 m from the arrival spot. There
  the body has to fit, and to get there in a straight line, from the arrival spot or, for an admin, from the place they chose. Else the
  first of 24 places within 2 m counts that does, the nearer ones first. On the way other players are no wall. In a domain of which
  everybody has a part, what lies in cells smaller than 8 m counts neither there nor for where the arrival spot is: few have it, so it is
  no obstacle, and once the body is there the two meet as anything does. The physics is asked before the
  entry is applied (`World::arrival_asks`, `pe_replica::players::first_place`).
- **If none does:** at a chosen place there is no body, and the note is `SpawnFailed`; the player's game then sends one for the arrival
  spot. There it is made whatever is in the way.
- **A body that wakes** can't fail. It moves at most 1 m, if there is a way, and only if its owner has been away for at least a second: else
  going away and coming back in turn would carry it 1 m a frame. If it isn't away nothing happens; if it isn't there any more the
  entry is refused, and the game sends one for a new body.
- **The arrival spot may move while somebody joins,** after the state that they start with. As long as they have no body their game goes on
  aiming at where the spot is now, says that they are present there, and sends the entry only once that counts. Else they would be present at the old
  one, and get no body anywhere.
- **Whoever lacks the place** has the row and no body, and is told where it is, if they need it (3.5b). Where only something
  around the place is missing, its cell is a guess.
- **Accepted** [@engine-architect, 2026-12-24]: a modified game can jump to the arrival spot every 10 s. Leaving and joining again does the same.

## 9. The seams, my side

Proposals to @engine-architect for pe-seams v0. Names follow the plan's appendix A where it has them.

### 9.1 S1, entries

- **Where the id and hash types live** [I]: `ObjectId` (u128) and the 256-bit `Hash` are pe-core types, and pe-seams
  re-exports them. pe-sim and pe-physics use them, and they sit below pe-seams; one type each avoids a conversion at
  every seam. `EntryId` can be a pe-seams newtype over `Hash`.
- **The payloads I own:** `Edit` (7.1) and `Input` (8), and the storage side of `Governance` (5.4). pe-world provides
  `decode_edit(&[u8]) -> Result<Transaction, Reason>` and `decode_input`, both canonical and total, and the
  encoders. pe-agree never decodes them (plan 3.2).
- **The domain id** in the envelope: M1 uses one value per world. The world model asks nothing of it until M4.
- **Object ids derive from the author's key, chain id and chain sequence number** (2.1), so pe-world needs all
  three, as typed envelope fields, when it applies an entry. S1 must keep (chain id, seq) unique for the world's
  life: a new nonce whenever a member starts a chain (2.1).

### 9.2 S2, the replica

The plan's sketch splits between pe-replica (WS-state) and pe-world. My proposal [I]:

| Operation | Who | Notes |
|---|---|---|
| `step(frame, ordered) -> Vec<Outcome>` | pe-replica | for each entry in order, calls `World::apply(frame, &entry) -> Outcome`; then logic and physics |
| `save() -> Root`, `restore(&Root)` | pe-replica | composes pe-world's snapshot with the physics image |
| `root_hash() -> Hash` | pe-world | requires pe-replica to have written `BodyState` and `physics_global` for the frame |
| `verify(&Root) -> Result<(), Mismatch>` | pe-world | rehash from records, no caches (6.4) |
| `permits(who, what) -> bool` | pe-world | from the governance tables |
| `node(root, path) -> Option<Node>` | pe-world | child (key, hash) pairs, or a leaf: the diff walk, 6.5. **Replaces the sketch's `differing(&Hash)`,** which cannot work from a hash alone |
| `export(root, ids) -> Records` | pe-world | records with their paths to the root |
| `import(at, records) -> Result<Root, ImportError>` | pe-world, driven by pe-diverge | checks every path against the quorum-agreed root first; refuses bound bodies (`NeedsPhysicsImage`) |
| `object_hashes(ids)` | pe-world | leaf hashes (which cover each body's digest), for the fault bundle |
| `physics_image(root)` | pe-replica (WS-state) | the domain's physics transfer as one blob tree by hash, for the whole-image restore (@vdw-physics's route c) |

- `Root` is a `Send` handle. Which roots are kept is pe-seams v0's ruling 7 (`crates/pe-seams/RULINGS.md`): the
  floor, `Cv`, and the final cuts within `T_keep` (a duration, 1.5 s by default, at least the last 2 cuts); the
  earlier "last 8 final cuts" is withdrawn, since every limit is a duration.
- **How S2 reaches the tree** (ruling 1): `Replica::tree(&root)` gives pe-world's `Tree` on one held root, with
  `node`, `export`, `object_hashes` and `verify`; the receiver of an import is pe-replica's `import_at_cut` (since
  F6's cut retirement, 2026-12-17, `import_signed`).
- **pe-world's side of a step** (ruling 9; replica.md 3): `World::apply` returns, with each applied entry's
  outcome, its physics effects (the objects whose physics-relevant rows changed, pushes, a carried check), which
  pe-replica acts on before the next entry; `World::end_frame(f)` then expires claims and cooldowns. Stepping,
  keyframes, save and restore are pe-replica's (ruling 3).
- **From WS-state, agreed with @vdw-physics:** the per-body digest and `physics_global` of 6.3, written at cut
  frames, and the whole-image restore for bound bodies.
- **The frame's stage order** (@engine-architect, after @iter-bench's N1): entries (inputs and edits, in the agreed
  order), logic before physics, physics, logic after physics, events. pe-world's `apply` runs in the first stage.
- **Body binding:** pe-replica creates and updates physics bodies from `Collider`, `Body` and `Transform`, and writes
  back `Transform` and `BodyState`. pe-world gives it the list of objects whose physics-relevant rows an edit changed
  at a frame, so it never scans.

### 9.2a The logic stages (slice D) [I, for review: r2]

pe-replica runs pe-logic's runner in the two logic stages, after the frame's entries (9.2's order: entries, logic
before physics, physics, logic after physics, events). pe-world gives it the store and what the runner asks for,
and records what the runner reports. pe-world never depends on pe-logic.

- **`World::logic_stage(frame, f)`** keeps the stage-start state (a copy-on-write clone of the store, which costs a
  reference count per column) and calls `f(&mut SimStore, guard, &faulted, check, acts)`, where
  - `guard` names the objects a script may not remove now: those held by anyone (the claims table), and, once the
    owner's lock exists (8.1's agent powers, a later slice), those carrying it. The runner refuses a destroy if any
    object it would **remove** is guarded (an untagged descendant is orphaned, not removed, so it doesn't count:
    @design-reviewer's correction). The set is computed when the stage starts. The logic stages run
    after the frame's inputs, so a grab stamped in this frame is already in it; nothing in a stage can hold or lock an
    object, since scripts write neither claims nor `Protection`;
  - `faulted` is the set of asset ids whose modules row has a faulted mark;
  - `check` is `World::check_script_row` (7.9), for every changed engine row;
  - `acts` is the world's side of the physical commands (7.9's `StageActs`): the held set and the shape limit,
    taken when the stage starts.
- **Destroys are the store's, then tombstoned.** The runner destroys through the store (`SimStore::destroy`, its
  default), because it undoes a refused destroy and every command of a faulting call by restoring the store. It
  reports the objects each surviving destroy removed and orphaned.
- **`World::after_logic(frame, report)`**, with the runner's report in plain types (created with their spawners,
  removed, orphaned, written rows, faults), then
  - **writes a tombstone for every removed object** from the stage-start state, exactly as 7.5's delete does (its
    rows, versions, place and last world transform, copy-on-write), with the frame and the one-minute expiry. The
    deleting `EntryRef` is zero, the world's logic; `Deleted { by }` then shows zero (naming the destroying script
    asset instead is a later nicety, @design-reviewer's r2 nit). Undone destroys were rolled back before this and
    leave none (after @design-reviewer's Medium 1). An object created and removed in the same stage
    leaves none either: nothing of it existed before the stage, so there is nothing to undelete (r2 Low 1);
  - gives each created object its `SimSize`: 1 m times its spawner's world scale (3.5);
  - sets each faulting asset's faulted mark to `(frame, kind)`. The frame's first fault wins, a mark already set is
    kept, and the modules row's version does not move, so the author's next `base` still matches;
  - adds every copied object to the created ones, keeping its copied `SimSize` (7.9);
  - returns the physics effects: written `Transform`s of bodies and removed or orphaned bodies, which pe-replica
    acts on as it does for an edit's footprint; the velocities the stage gave (`Footprint::velocities`: the last per
    body, only on a live dynamic body still there at the stage's end, in id order), which pe-replica applies after
    the body's own change (a created or rebuilt body starts at rest; replica `Change::Velocity`); and the placed
    player bodies (`Footprint::placed`, replica `Change::Placed`).
- The runner's row writes and its restores mark leaf caches stale through pe-sim (6.4), as any write does.
- **What runs** is pe-replica's to derive from the modules rows of the frame it simulates (@iter-bench): after a commit applies at frame F, or an import replaces the modules table, it builds and binds
  each listed version (`Loaded::bind` with the ids derived from V and the manifest, the tag's id, and the engine
  table); after a rollback before F it puts back the version the row names then. `World::modules()` lists the
  rows. **A new version runs from frame F's own logic stages:** the commit is an entry, entries run before logic,
  and the re-key has already moved the rows (@chunks-reviewer's r2 L1). A machine still building it binds its old
  module under the new version's ids (logic.md 6.2, @coordinator-opus): every component the edit left
  unchanged gets the new version's id, since the id is derived from V and the description, both of which match, so
  the old code keeps running on the re-keyed rows (the user's Q3a); if a component's description changed, the bind
  refuses and the script pauses on that machine until its build is ready. Either way those frames are predictions,
  which the replay from `activate_at` replaces, so nothing reaches world state. This is why `script_component_id`
  takes a description, not a registry lookup.

### 9.3 S5, the frame view

pe-replica publishes it; the world model defines what an object carries [I]:

- id; class; the simulated world pose as a `Pos`, rotation and scale; shape; appearance; light;
- `hand_of: Option<MemberKey>` and `held_by: Option<MemberKey>`, so the display layer can apply "never correct a
  player's own hands or what they hold" (file 14, 4.1) without asking anyone;
- the edit version of the object, so the UI can show "changed by the agent".

The renderer turns a `Pos` into numbers by subtracting the camera's `Pos` (4.2). It never sees a raw absolute.

### 9.4 What S6, WorldApi, reads

WS-api owns S6. From the world model it needs: the schema (3.2), queries over snapshots, transactions (7.1),
outcomes (7.7), and the edit history by version. Two points for WS-api [I]:
- **Positions over MCP:** an agent gives a position either relative to an object ("0.5 m above the table": an anchor
  and an `Offset` in its space) or as an exact `Pos` text. The API never takes or returns a `Pos` as three plain
  floats, which would breach the wall at the agent's boundary.
- **One-step revert** (C11): an applied transaction's outcome, with the prior rows it replaced, is enough to build
  its inverse as a new transaction with preconditions on the versions it set. The world model keeps the prior rows
  in the outcome for that.
- **The read side is built** (world/read-v1, agreed with @api-eng): `World::snapshot` gives an
  `Arc<WorldSnapshot>` that shares the world's copy-on-write buffers, with `roots` and `all` in id order, `children` in
  their order, `children_mark` (7.3), `info` (name, parent, version, creator, `held_by`, `protected_by`, component
  types), `fields` decoded by name (padding hidden; a `Transform`'s place is one `pos` field, a `Pos` for a root and an
  `Offset` in its frame's space otherwise), `world_transform`, `offset_in(id, frame)` and `distance`. pe-app adapts
  it to pe-api's port.
- **For edits and scripts** the snapshot also gives `members` and `perms`, `claim` and `protected_by`, a row's
  instance tag for a `RemoveRow` (`row_tag(id, name)`, or `row_tag_of(id, ComponentId)` where a name doesn't single
  out the component, as with every script's `pe.tag`), the same by id for a row's fields (`fields_of(id,
  ComponentId)`), an object's components (`components_on`) and a description (`component_desc`), since a name finds
  only the first registered component of that name and the registry keeps every script version's, the modules
  table (`modules()`) and the pending commits (`pending()`, voided ones kept as their record), and `dry_run`: the
  outcome the edit path would give a transaction from a draft, changing nothing (7.6), with `dry_run_state` also
  returning the world after it. A new script's asset id is computed by the client with `script::asset_created`
  (7.9).

## 10. Changes to pe-core and pe-sim, and their tests

| Change | Crate | Tests that change on purpose |
|---|---|---|
| `ObjectId` becomes `u128`; `(creator, counter)` and the store's per-creator counters go; `create(creator)` becomes `create_with_id` only | pe-core, pe-sim | `ids::tests::object_id_order_matches_u64` (sizes 8 and 12); store tests that use `create(creator)` |
| `WorldId` becomes `LineId`, a 256-bit hash, with the `LineId::ORIGIN` constant (2.3); `GlobalId` goes | pe-core | the size check of `GlobalId` |
| `WorldPos` becomes `Pos` with private fields; `from_abs` and public fields go; saturation becomes `OutOfRange`; varint encoding | pe-core | `coords::tests::normalize_never_panics` (it asserts saturation, which the user ruled out); tests that build positions from numbers move to `ORIGIN + Offset` |
| `FieldKind::ObjectId` (8 bytes) becomes `ObjectRef` (16); new kinds of 3.2; `ComponentId` widens to 128 bits; row versions beside rows | pe-sim | the `Node` size; schema hashes; reserved-id tests |
| block copy-on-write, dirty bits, cached object hashes; instances; classes | pe-sim | none should: these are internals behind the same API |
| the state hash becomes the BLAKE3 tree of section 6 | pe-sim, pe-world | every test that pins an XXH64 state hash value |
| `Transform` holds a `Pos` for roots; the 2^61 root limit goes | pe-sim | transform limit tests at the root chunk limit |
| zero-field components (row size 0) and empty row writes, for a script's tag (7.9); run-time `Register` into the live registry, copy-on-write (slice D) | pe-sim | the "no fields" refusal in `ComponentDesc::new` |

- **Everything else in pe-core stays as it is:** the clock, `dmath`, the RNG streams, the float-environment check
  and XXH64 [V `crates/pe-core/src/lib.rs:20-30`].
- **pe-physics depends on pe-core's `ObjectId`** and serializes it as two `u32`s [V `crates/pe-physics/src/image.rs:242`].
  Widening it touches WS-state's crate, so I send @vdw-physics the patch, after the archive, and it lands it:
  16-byte ids in `image.rs:197-200, 242` and `world.rs:693-694`, `IMAGE_VERSION` 3 and `TRANSFER_VERSION` 2. The
  committed physics records compare the fork's own world bytes, which carry no object ids, so they should not move;
  any printed transfer hash that does is re-blessed in the same landing [V as @vdw-physics cites:
  `tests/spike_records.rs:159-160`].
- **pe-session and the spikes** also use these types [V their manifests], but M0 archives them outside the
  workspace (plan 2.4), so nothing there is rebuilt. I make the breaking changes only after the archive lands.
- **The determinism property behind the changed tests stays tested:** each changed test is replaced by one that
  checks the same property in the new form (for example: an out-of-range position is a refusal on every machine,
  identically).

## 11. Acceptance for WS-world's M1 deliverable

Each is a test in pe-world, pe-sim or pe-core unless marked [I on all thresholds]:

1. **Edits:** create, delete, set a row, set a field, remove a row and reparent each work, alone and combined in one
   transaction.
2. **All or nothing:** a transaction whose last op fails leaves the state and its root hash unchanged; a dry run
   changes nothing and returns the live outcome.
3. **Rule 1:** of two grabs of one ball, the earlier in the agreed order holds it; the later is refused, naming the
   holder.
4. **Rule 2:** an edit whose precondition was stale is refused with `Stale`, naming the edit that won; with no
   intervening edit it applies; physics motion and logic writes never make it stale.
5. **Rule 3:** of two plain writes to one field the later stands, and its outcome names the overwritten version.
6. **Delete and add-on, both orders,** on one machine and through a merge-order replay: delete first gives an
   orphaned root at the parent's last place; delete second destroys both. The same for an add-on under a depth-2
   descendant of the deleted object; and both sides deleting one object leaves the later transaction's other ops
   applied. Revert of a delete: delete a referenced object, apply the outcome's `inverse`, and the reference
   resolves again to the same id.
7. **Ids:** the same entries applied in two different valid orders give the same ids to the same objects; an id
   collision is a refusal.
7a. **Lines:** the origin's bytes and `LineId::ORIGIN` equal their pinned values. After lines A and B merge into M,
    an entry B's chain makes after its recorded merge point is refused on M (the control: accepting it must fail
    this test). A whole-chunk placement shift moves every `Pos` field of the incoming objects and no `Offset`, and
    leaves every relative position bit-identical.
8. **Own hands:** a hand input from a member who does not own the hand is refused and changes nothing.
9. **What the hash covers:** a one-bit change injected into each covered part (a component row, a row version,
   `BodyState`, each world table, the registry) changes the root, and the diff walk names exactly that object or
   table. A change to a `Local` object changes nothing.
   - [V] tests/covers.rs, on `pe_world::test_util` (feature `test-util`): thirteen kinds of damage (a component row,
     governance, a claim, a script component row, a module version, `BodyState`, a pending attestation, the
     registry, a cooldown, a tombstone, a hand pack, a push window, and a row version alone with its bytes
     unchanged) each move the root, a walk from the root names
     exactly the damaged object or table, and every table but the empty `LINES` is reached. tests/tree.rs adds the
     seed, a setting (the depth limit), pe-agree's settings record, `physics_global` and the frame.
   - Waits for `Local` objects, which M1 doesn't make (6.6): a change to one changes nothing.
   - The repair half (rungs 1 and 2 cure each kind on the real replica) is @diverge-eng's, on the same hook.
10. **Canonical trie and caches:** random insert and delete orders give equal roots and shapes; after random steps,
    snapshots and rollbacks the incremental root equals the root from scratch (`verify`).
11. **Diff and patch:** two worlds that differ in k of n objects are reconciled by the walk and a patch to equal
    roots, with at most about k × log16(n) nodes exchanged.
12. **The wall:** a compile-fail test (`trybuild`, or doc tests marked `compile_fail`) for `Pos + Pos`, `Pos +
    Offset`, `pos.x`, a `Pos` built from numbers and a `Pos` converted to numbers; `pos - Pos::ORIGIN` compiles.
    `Pos - Pos` at the extremes of the range gives the pinned bits of 4.2 and never panics.
13. **No saturation:** an edit or spawn that would place an object past the range is refused on every machine with
    the same reason; a varint chunk index beyond `i64` decodes as a valid encoding that the M1 build reports as out of
    range, never as a different position.
14. **No input aborts:** property tests feed arbitrary bytes as edit and input payloads, and arbitrary valid-looking
    transactions; nothing panics, and each is applied or refused.
15. **Cost, measured, not gated:** the hash at a cut with 500 moving balls (leaves, body digests and the image
    hash), one deep rollback across several pending cut frames (which must hash nothing), and an edit's apply time,
    reported in the checkpoint record.
16. **Push speed envelope** (8.1; @vdw-physics's test, not pe-world's): a high-speed tunnelling case run on two
    machines from one release binary gives equal state roots. If they differ, a hard speed bound goes in until (c).

## 12. Open points

For the reviewers and the coordinator. None needs the user, as far as I can see [I]; I flag where one might.

1. **Holds and edits** (7.2): deletes and pose, shape and parent edits of a held object are refused; others pass.
2. **Version granularity** (7.4): one version per row, not per field.
3. **Only edits move versions** (7.3): physics and logic writes never make a `Version` precondition stale; `Content`
   preconditions cover every writer. A consequence: an
   agent that read a ball's position and then sets it with a precondition overwrites wherever physics has moved it.
   That is a plain write in effect, which I think is right for poses.
4. **Tombstone lifetime** (7.5): one minute, tied to the unconfirmed-play bound.
5. **`pos.cell(level)` and the wall** (4.2): kept. @coordinator-opus ruled: the user's concern was
   precision loss, and exact integer cells cannot lose it [I, the coordinator's reading]; the liaison tells the user,
   who may correct it.
10. **Simulation size** (3.5): accepted by the user.
6. **The engine under the wall** (4.2): no internal escape hatch. It costs a few explicit `- origin` subtractions in
   physics and rendering, and buys a wall nobody has to trust.
7. **Missing blobs never stop the world** (3.4): display blobs draw a stand-in; simulation blobs make only the
   lacking machine lag, as for a late entry. This narrows D17's "a missing artifact pauses that peer".
8. **The per-body physics digest** (6.3, 9.2): agreed with @vdw-physics, with `physics_global` as the whole world's
   hash (the id-free `physics_hash` since L1) and no per-body setter.
9. **Ids of logic spawns** (2.1) are WS-logic's to confirm.
11. **For the hash-tree slice** (@chunks-reviewer, on world/edit-v1): apply outcomes depend on World tables that
    pe-sim's `state_hash` and `Snapshot` do not cover (`members`, `tombstones`, `rate`, `claims`, `depth_limit`;
    tombstones decide `Orphaned`, `AlreadyDeleted` and `Undelete`). The BLAKE3 root (6.2) and the world transfer
    must cover all of them, or two replicas with equal store hashes could still give different outcomes.
12. **A child's creation moved its parent's version** (@fable-reviewer). Settled on 2026-12-24: it doesn't any more (3.3), so
    an agent that recolours `/Table` isn't refused because somebody put something on it. A delete names the children its
    author saw instead (`Children`, 7.3).
13. **Field modes (3.7), open from file 21's section 12:**
    - the default sizes and rates for published values, and the shape of the "fed by" declaration;
    - where per-player values the world remembers (Q11) are stored. They must stay on the owner's machine for a
      desynchronized field to be secret;
    - the exact rule for a contact a player sent from a predicted world that the agreed state then refutes (the
      ball was never there). Contacts are checked on the step against the agreed state;
    - a private script's writes reach the world as its player's input in the 2026-11-07 design. Today edits reach
      it only through the API, and no script-side path has been checked in code.
