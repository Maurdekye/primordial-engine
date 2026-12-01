# Divergence and recovery (WS-diverge)

Status: v1.12, 2026-11-25 (v1.12: blobs and records past the reply budget are named and pulled, 4.2 step 3;
v1.11: `T_peer` 1 s and record replies under `T_join_peer`, 4.2; K4 R4').
v1.10, 2026-11-10. Approved as a design by @design-reviewer, after their review of v0
(bf94698), @vdw-physics's answer on R-H1 and the coordinator's rulings of 20:40Z. v1.6 records the user's answers
of about 19:45Z (file 14 section 8). v1.7 adds section 9.6, from the rulings of
19:50-19:59Z (files 18-20). Owner: @diverge-eng (WS-diverge). Reviewers: @design-reviewer, then @shader-reviewer.
Nothing in it is built. It specifies `crates/pe-diverge` and the requirements pe-diverge places on other
workstreams. Only WS-diverge edits this file and `crates/pe-diverge`.

Sources: the re-founding plan (`docs/refound-plan.md`, branch `docs/refound-plan` at b610464: section 3.1, the
seams in 3.2 and Appendices A and B); the review's file 14 (divergence and recovery), file 11 sections 3.0-3.3 and
file 13 Part A (`<notes>`); the user's rulings and the coordinator's decisions of 2026-11-10 in
`<notes>`.

Marks: **[V]** verified in the repository or the named record; **[R]** a user ruling, quoted or cited by message id;
**[C]** a coordinator decision; **[I]** my design judgement, open to review. Every number marked [I] is a parameter
(section 14), not a constant.

## 0. The page in short

- **The goal it serves** [R, 18:56:50Z]: the local user is never held up; everyone converges on one
  world line; divergences are repaired "promptly and with as little visibility or impact on the user's experience
  as possible".
- **pe-diverge is sans-IO.** It takes events, messages and time, drives a replica through seam S2, and returns
  messages for the repair lane. It owns no thread, socket or clock.
- **M1 builds four things:**
  1. detection: every final cut's root is compared with this machine's own root at that cut (section 3);
  2. the repair ladder's rungs 1 and 2: replay locally from the last cut that matched, then fetch only the objects
     that differ, verified by hash, and replay forward (section 4);
  3. the fault bundle: a self-contained, offline-replayable record of each repair past rung 1 (section 6);
  4. the counters (section 7).
- **It also hands WS-render the display layer's requirements** (section 8): corrections are blended, a player's own
  hands and what they hold are never corrected, one-shot effects fire once.
- **M2 builds the merge engine v1 and M3 v2** (section 9): one pure function, a three-way merge at main's final
  frontier [C 20:05Z]. It is drafted here for WS-model to model before anything is built.
- **What it needs from the seams** (section 11): a vote that carries the voter's root, a root-split event, roots
  kept for the last few cuts, tree nodes and object records served by hash, and a guarantee that equal roots give
  equal futures.

## 1. Scope

**pe-diverge does:**
- compare roots at final cuts and classify a mismatch;
- run the repair ladder (rungs 1-2 in M1; 3-5 in M3);
- resolve a root split where no root has a quorum (section 5);
- write fault bundles and keep the counters;
- compute merges (M2, M3), as a pure function that WS-agree calls [C 20:05Z];
- run the background self-check (M3).

**pe-diverge does not:**
- decide finality, order entries or void late entries: that is pe-agree's (S3);
- simulate: that is the replica's (S2), owned by WS-state and WS-world;
- draw anything: the display layer is pe-render's (WS-render). This file states its requirements only;
- guard connections: the version and self-test comparison is pe-net's (WS-net). pe-diverge consumes its result
  (section 5) and states what the guard must compare (section 10).

## 2. Terms

- **Cut:** a frame `f`, the last entry included for each author, and a root. Final once a quorum has voted for it
  (file 11, 3.3). Quorum: `t = floor((n-1)/3)`, `q = floor((n+t)/2) + 1` [C 20:05Z]; so `q = 2` at `n = 2` and
  `n = 3`.
- **Root:** the hash, 256 bits, of the replica's whole state at a frame (S1, S2). The tree under it runs from the
  world to cells to objects (file 11, 3.2).
- **My root at a cut:** the root this replica computes at frame `f` with exactly the cut's entries in effect, and no
  others. Entries this machine predicted with that are void under the cut are removed first (section 3.1).
- **Verified cut (`Cv`):** the newest final cut whose root this machine has matched. It is the base for rung 1 and
  for every merge.
- **Diverged:** a final cut's root differs from my root at that cut.
- **Main:** the line a quorum finalizes. It is never a host (R1; plan 5.2).
- **Branch:** a run of frames that one machine, or one group, simulated without a final cut it matched.

## 3. Detection

### 3.1 When a root is compared

- On each final cut `C` (S3 event `CutFinal`), pe-diverge asks the replica for its root at `C` (S2
  `root_at_cut`). The replica conforms first: it rolls back past any entry stamped at or before `C.frame` that the
  cut voids, and replays with the cut's entries only.
- A machine computes its root at `C` only once it holds every entry in `C`: the d1 rule [plan 4.2]. Before that
  it neither votes nor compares.
- Equal roots: `Cv := C`. The replica may release the roots of final cuts older than `T_keep` (section 14).
- Different roots: this machine has diverged at `C`. The ladder starts (section 4).

[I] Comparing at every final cut, not every frame, costs one hash per cut and finds a fault within one cut interval
(about 0.15 s on good links: 9 frames at 60 Hz [V file 12]).

### 3.2 The vote carries the root

Detection needs agreement to say which root a quorum holds. The proposal to WS-agree (S3, section 11.2) [I]:
- A proposal names the cut and the proposer's root.
- A member that holds every entry votes with one hash over `(cut, my root)`.
- Only votes with equal hashes count toward the quorum. So a cut is final only with a root that a quorum computed
  for itself.
- A member whose root differs still sends its vote. It counts for nothing, and every member sees the
  disagreement.
- If votes for one cut split so that no root can reach a quorum, agreement emits `RootSplit { cut, roots: [(root,
  voters)] }` to every member (section 5).

**Why a vote never waits for repair:** up to `n - q` diverged members do not block the quorum: one at `n = 3` to
`n = 5`, two at `n = 6`. At `n = 2` (`q = 2`) one faulty member blocks it, as do three members whose roots all
differ. Section 5 settles those cases.

Two consequences [design-reviewer, review of bf94698]:
- an honest member that has diverged counts toward `t`, exactly as a faulty one does;
- roots are visible in votes, so a voter could copy one without computing it. That is a fault within `t`, like
  any other lie; the background self-check (M3) is what catches it, on the copier's own machine.

### 3.3 Kinds of mismatch

pe-diverge only sees "my root is not the quorum's". It learns which kind of fault from what cures it:

| Cured by | Kind of fault (file 14, 2.3) | Example |
|---|---|---|
| Rung 1 | Transient, in live state only | A bit flip in a body; a replay-order bug that does not recur |
| Rung 2, once | Persistent in this machine's saved state | A corrupted saved root (F4) |
| Rung 2, then it recurs | Computational: this machine computes differently | A build or CPU that differs (F1, F3); a logic module that behaves differently (F2) |
| Not by repair | State outside the hash (F5) | Shows as two equal roots whose futures differ. Section 10 requires it never to exist |

## 4. The repair ladder

Each rung is tried only if the one before has failed. A rung succeeds when the replica's root at the diverged cut
equals the quorum's root. Throughout, the machine keeps simulating and drawing: no rung pauses the local user
[R]. The display layer blends whatever the repair moves (section 8).

### 4.1 Rung 1: replay locally from the verified cut (M1)

1. Restore the root at `Cv` (S2 `restore`) on the replica.
2. **Verify it:** recompute its hashes from the records, ignoring every cached hash (S2 `verify`), **and
   recompute the physics hashes from the restored physics world itself**: a stored `physics_global` or `BodyState`
   hash proves nothing about the physics bytes behind it [@vdw-physics, `docs/spec/replica.md` 6.1, d21a809 on
   `ws/state`]. If either does not equal `Cv`'s root, the saved state itself is damaged: go to rung 2 at once.
3. Replay from `Cv.frame` to `C.frame` with the final log's entries (S3 `final_entries(Cv, C)`).
4. Compare the root with `C`'s.
   - Equal: the fault was transient. Replay on from `C` to the current frame with the entries held, predictions
     included, and carry on. Count a rung-1 cure (section 7). No bundle is written; a log line is.
   - Different: go to rung 2.

- **Network:** none. **Cost:** `C.frame - Cv.frame` frames of replay, normally one cut interval, plus one full
  rehash. [I] At M1's size (500 balls) this fits in the frame; from M2 it runs on a second copy (S2 `fork`) and is
  swapped in, as every deep replay does (file 14, 4.2).
- **On the seam (S2 v1.2):** steps 1-4 are one call, `Replica::replay_to(&C)`. It moves neither `Cv` nor the floor;
  pe-diverge compares the root it returns with `C`'s and, if equal, calls `finalize(C)` again, the only call that
  moves `Cv`. The replica replays within a per-call budget and answers `Pending` meanwhile; pe-diverge asks again
  with the same cut on each tick, and a later cut that agrees meanwhile counts as the rung's cure.
- **If the entries from `Cv` are no longer kept** (`NotKept`: S3 trimmed past `Cv`, S3 v1.2), or `Cv`'s saved state
  fails its rehash (`Damaged`), rung 1 fails at once and rung 2 runs.
- **pe-diverge never reads entries itself.** It does not assume that the entries stamped in `[floor, C.frame)` are
  the ones `C` covers (they need not be: a cut may include void entries and leave pending ones out, S3 v1.1). The
  replica replays `C` with exactly `C`'s entries, and pe-diverge only ever hands it cuts S3 gave this member in full
  (its final cut, or a cut it voted on, as a root split's).

### 4.2 Rung 2: fetch what differs, patch, replay forward (M1)

1. **Choose a source:** one of the voters of `C`, the members that hold its root. Prefer the lowest measured
   delay; on a timeout of `T_peer`, the next one. A source is trusted for nothing: every byte is checked against
   `C`'s root, so a lying or faulty source costs time, never correctness.
2. **Descend the tree.** First rehash my own tree at `C` (S2 `Tree::verify`). If it fails, my cached hashes are
   untrusted: damage behind a stale cache would look equal, be missed and come back later, so every leaf is fetched
   rather than diffed. Then ask the source for the tree nodes under `C`'s root (S2 `Tree::node`, served by the
   source's pe-diverge over the repair lane), and compare them with my tree at my root at `C`. Every node the source
   sends must hash (`Node::hash`, S2 v1) to what its already-checked parent named, starting from `C`'s root, and an
   objects-trie node must lie under the prefix asked for: a lying source is caught at its first false node, and the
   next source is asked. Descend only into children that differ, a whole level per round trip. At the leaves are the
   differing objects and tables.
   - **Shapes:** the objects trie is addressed by nibble prefix (S2 v1), so two tries of different shapes are
     compared prefix by prefix. Where one side has a leaf or a path-compressed segment and the other a node with a
     different prefix, the difference is structural: everything under theirs is fetched, everything under mine is
     removed, and what both have is fetched, not removed.
   - **Bounds:** at most `node_request_paths` paths and `record_request_keys` keys per request; a larger answer is
     split into replies of at most `reply_budget` bytes, and partial replies are collected until the request is
     answered. The descent needs no node cap: a node is taken only if it was asked for, only once, and only if it
     hashes to what its checked parent named, so no source can make a member take more nodes than the target tree
     has. The hash check is the bound, also for a member with no tree of its own or one far smaller than the target.
   - **Serving budget:** a source serves each peer from a byte bucket of `B_serve` that refills at `R_serve`. It
     answers a request while the bucket is above zero, and takes the reply's bytes from it. Past that it answers
     `Busy` with the wait until the bucket is above zero again, never "not held" (@shader-reviewer and
     @design-reviewer, re-review Medium A). A source still serves one physics image per peer and root.
   - **Pacing:** the requester keeps its own copy of each source's bucket, taking each reply's bytes from it, with
     half the burst and a rate a quarter lower to allow for the two clocks and the network's jitter. It holds back a
     request the source would answer `Busy`. A held-back request is not a silent source. So an honest repair is
     never refused, and only a flooding member's excess is.
   - **`Busy`:** the requester asks the same source again after the wait it named, at most `T_busy`. A source that
     answers `Busy` `N_busy` times in a row is rotated, so a source can't hold a repair with it. A source naming waits so long
     that `N_busy` of them outlast `W_fg` is left another way: the repair is overtaken at `W_fg` first, and the next
     starts at the next source. Leaving for `Busy` is counted apart from source faults (`busy_rotations`).
   - **Fetch time:** a repair overtaken past `W_fg` restarts at the newest cut, so a rung-2 descent has to finish
     within `W_fg`. Past the descent, a repair fetching records, blobs or pieces is not overtaken while its source
     keeps serving it, for at most `T_join` from its start, the bound a source keeps a served root for; a silent
     source still times out at `T_join_peer` (step 3) [C, option (a); V: over a 400 ms round trip a
     ten-piece record cured at once, and was overtaken 15 times without it]. The cost: such an import can land up to
     `T_join` behind the newest cut, so the replay after it runs that far in the foreground, a hitch deeper than
     `W_fg` (step 5; @design-reviewer's N1 on 8e3d7086). A source keeps a root it is serving past `T_keep` (F3, S2 v1.9 `Replica::set_served`): a root a
     peer has asked for stays servable, and is named to the replica so its snapshot isn't released, while that peer
     asks again within `T_join_peer`, for at most `T_join` from its first request. A join's or a resync's fetch can
     so outlast `T_keep`. Proofs built by the requester from the nodes it already checked are M2 (@coordinator-opus).
   - **With no root of mine at `C`** (S2 v1.2 `Finalized::Damaged` or `RootError::Damaged`: a frame from my floor up
     to `C` is no longer kept, which only S3's time cap does, for a member more than `T_diverge` plus `T_keep` behind):
     nothing is diffed. Every leaf and the physics image are fetched, nothing is named absent, and the replica
     imports the whole state from empty, as a joiner does [pe-seams RULINGS, S2 v1.2 round 3]. Diffing against the
     floor's root instead is a later optimization.
   - [I] At M1's size the tree is about three levels deep, so the descent is about three round trips.
3. **Fetch** the records of the differing objects at `C`, with the hashes on their path to the root (S2
   `export`). Check each record's path against `C`'s root. Reject any record that does not check, and ask the next
   source for it.
   - **Inline blobs** (world-model.md 3.4; S2 v1.8; inline blobs phase 3b,
     @item:primordial-engine/inline-small-blobs-names-and-other-256-b-blobs-r): each record reply also carries the
     1-256 B blobs its records' rows reference, as far as the source has them (`Tree::export_blobs`). pe-diverge keeps
     each once, by hash, and hands them to the import (`CutImport.blobs`, ascending by hash). They need no proof of
     their own: a blob is named by its hash in a row that is proved. The replica refuses a blob no imported row
     references (`BadBlob`), and an import that lacks a small blob this machine does not have
     (`MissingBlob`). Either is the source's fault: it is left, as for a record that fails its proof, and the next
     source is asked [R @world-model].
   - **Carried simulation blobs** (world-model.md 3.4, main 04a085d0;
     @item:primordial-engine/simulation-blobs-travel-in-their-entry-mesh-and-h): a `SimBlobRef` field's blob of
     257 B to 960 KiB (a mesh or a hull) travels in its entry, and `Tree::export_blobs` includes it. A record reply
     carries it as it carries an inline blob, under the same rules, while it fits; a blob is at most `MAX_BLOB`
     (960 KiB, pe-world's `MAX_CARRIED_BLOB`). Nothing bounds how many one record references: a script component
     may declare its own `SimBlobRef` fields, and the tombstones table holds every delete of the last 60 s
     [R @world-model].
   - **What doesn't fit is named and pulled** [C, after @fable-reviewer]. Nothing a source didn't name is taken, and the requester sizes every request,
     so its memory is one batch in flight plus what the import needs:
     - *Blobs.* A reply carries its records' blobs, once each in ascending order of hash, while the reply stays within
       `reply_budget` (1 MiB). It names the rest: hash, claimed length (at most `MAX_BLOB`) and the record that
       references each. One reply's names are at most `MAX_ITEMS`, claiming at most `MAX_NAMED` (256 MiB) in all;
       the source halves a reply past either, as it does a reply past its budget. After the records, the requester
       pulls the named blobs (`BlobRequest`, each with the record that names it) in batches of about `reply_budget`
       by claimed length. Each blob is checked on arrival: one asked for whose bytes hash to its name is kept, and
       anything else is ignored.
     - *Records past `reply_budget`* (the tombstones table can reach about 42 MB [I, @world-model]) are
       named too, with their length and proof, and pulled in numbered pieces of `PIECE` (64 KiB) bytes, piece `i`
       being bytes `[i PIECE, (i + 1) PIECE)` (`PieceRequest { key, first, count }`, about `reply_budget` of them
       per request). A piece of the wrong length is the source's fault at once. A piece can't be checked alone,
       since the leaf hash covers the whole record: the import checks the assembled record against `C`'s root with
       its proof (`BadProof`, the source's fault). So the claimed length is what the requester buffers, and any
       claim above `R_max` (256 MiB) is refused by the decoder. pe-world refuses any edit that would take a record
       past the same `R_max` (world-model.md 6.6), so no honest record is refused.
     - *The source* serves a blob only to a request naming a record whose rows reference it at that root (it calls
       `export_blobs` for that record), so it is no fetch-by-hash server. A blob it doesn't find, or a record it no
       longer holds, is `NotHeld`, handled as any `NotHeld`: the source is left. It keeps its last export for each
       peer's pulls, so a record pulled in pieces or a record's blobs pulled in batches are exported once; the
       export goes with the peer's serve (4.5a).
     - *Waits.* Each reply that brings something asked restarts the wait, which is `T_join_peer` in a repair as in a
       join. The import starts only once every named blob and every piece is in. Records and pieces a repair holds
       go with it: a restart, a new source or the repair's end drops them.
     - *Hashed blobs are kept across attempts* [C, 2]: every blob a repair hashes also goes into a
       cache, keyed by hash, at most `R_max` bytes in all, dropped on a cure, an agreeing cut or a stop (4.3). A later
       attempt takes a named blob from it instead of pulling it again, so a repair overtaken while pulling meshes
       makes progress from attempt to attempt.
     - *A total for oversize records* [C, 3]: the oversize records one repair holds claim at most
       `R_max` in all, and so do the blobs it holds and has been named (@design-reviewer's L2 on 8e3d7086), which
       are checked against rows only at the import. A reply past that is its source's fault, so a lying source can make the requester buffer at
       most `R_max` of pieces before the import catches them. Assembling one record at a time would bound nothing,
       since pe-diverge can't check a record (a leaf's hash is pe-world's) and no seam call is wanted.
     - *A link too slow to resync* is named: after `SLOW_OVERTAKES` (3) overtaken repairs in a row that kept no new
       blob, `link_too_slow` is counted and noted once. The player's message is pe-app's, later [C, 5].
     - **Limits** [C, 6; I times]:
       - Pieces aren't kept across attempts, so an oversize record must come whole within `T_join`: a 42 MB tombstones
         table needs about 14 Mbit/s.
       - A join's carried bytes must fit in `T_join`: about 3 MB at 1 Mbit/s.
       - One record's blobs must fit one reply's names: at most `MAX_ITEMS` (4,096) and `MAX_NAMED` (256 MiB). A
         record past either can't be served: the source notes the refused reply, and the requester's rung fails
         at every source (@design-reviewer's L1 on 8e3d7086). No table's rows reference simulation blobs today
         [I]; an object's script fields could.
       - One repair's or join's carried blobs must total at most `R_max` (about 273 meshes at the 960 KiB cap): past
         that, every source's reply is refused as its fault, and the rung fails, blaming its sources (at n = 2, the
         one source). That's the trade for bounding a lying source (@design-reviewer), and well inside
         what `T_join` carries on most links (256 MiB in 25 s is about 86 Mbit/s).
       - Skipping blobs the requester already holds is not done: it needs an S2 call to ask the replica, so a repair
         pulls them again [C].
       - A source exports a record's blobs, or an oversize record, once per peer and key, so a tombstones table
         holding many meshes costs it one copy of them per pulling peer.
4. **Patch** my state at `C` with the records (S2 `import_at_cut`). Its root must now equal `C`'s. If it does not,
   the patch is incomplete: descend again, fetching every leaf this time, at most `N_descend` times, then fail the
   rung. The replica re-simulates to the present within its budget and answers `Pending` meanwhile; pe-diverge asks
   again with the same import on each tick (no peer is timed out while it waits). Then `finalize(C)` again moves
   `Cv`.
5. **Replay forward** from `C.frame` to the current frame, with every entry held since: final ones and
   predictions, my own included. This is the same replay as after a late entry.
6. **Record:** write a fault bundle (section 6) and count a rung-2 cure.

- **Network:** the descent plus the differing objects. **Seen by the user:** one blended correction of the
  objects that differed and of whatever they touched since `C`.
- **When repair data arrives late:** if, when the fetch completes, `C` is older than the replica can replay in
  the foreground (older than `W_fg`), restart the rung at the newest final cut instead. A persistent fault shows there
  too, and the descent is short. [I]
- **Cells and groups:** the tree's interior nodes are cells, and from M4 contact groups. S2 `import` patches
  objects inside a cell without reloading the cell [C 20:05Z, "per-group save, restore and step"].
- **A source that has released `C`'s root** answers "not held", and the next voter is asked.
- **A newer final cut waiting:** when a repair at `C` ends while a newer final cut is pending, the replica's floor is
  already past `C`. `C` is not finalized again, since pe-replica counts a cut below its floor as a protocol fault
  (@shader-reviewer, re-review L1). The repair counts as cured, and the newer cut moves `Cv` next.
- **Silence:** only a reply that answers something asked restarts `T_peer`. An empty or unasked reply doesn't
  (@shader-reviewer, re-review L2).
- **A second descent** (after `RootMismatch`) keeps the physics image, which already passed the replica's check: a
  source serves one image per peer and root (@shader-reviewer, re-review L3).
- **The physics image waits as long as its source's re-serve window.** A source serves one peer a root's image again
  only after `T_join_peer` (4.5), so a repair waits `T_join_peer` for the image, not `T_peer`, and a re-ask inside
  the window is answered `Busy` for the rest of it, which the requester waits out, never `NotHeld`. Before, an image
  slower than `T_peer` failed the rung, and every retry inside the window was refused as `NotHeld`: at `n = 2`, with
  one source, the rung failed at every attempt [V, the M1 redo's F1: 420 failures, 398 of them refusals and 22 images
  that came after their 250 ms wait; @engine-architect]. The cost: a source that stops answering
  after it served the nodes and records now holds the repair up to `T_join_peer` per attempt, not `T_peer`. At
  `n = 2` there is no other source, so nothing is lost; at `n > 2` it slows the switch to another source, though
  only after this one answered the earlier phases, so it was alive (@design-reviewer's note on F1).
- **Record replies wait `T_join_peer` too** [C]. A reply carries up to `reply_budget` of records
  with the blobs their rows reference, and pe-net delivers a stream only whole: a 960 KiB simulation blob alone
  takes about 8 s at 1 Mbit/s, past `T_peer`. Under `T_join_peer`, a reply with such a blob arrives in time from
  about 1.6 Mbit/s up. **A limit [I]:** on a slower link, a repair whose records carry a blob that size fails the
  rung at every attempt, as F1's images did before their wait was raised. The friend test's scenes have no mesh
  colliders. Node replies keep `T_peer`.
- **`T_peer` is 1 s** [C; V, @engine-architect's K4 R4']. At 250 ms, every request on a link with
  about 240 ms of round trip timed out before its reply came (40-120 ms each way with jitter: 80 stale replies),
  and the reply then landed in the next attempt. The rest of that run's failures were pe-net's delay guard holding
  Repair for up to `W_base` after the delay rose; Repair is out from under it since transport.md draft 1.13 (4.3).
  The cost: a silent source at `n > 2` is left after 1 s, not 250 ms [V `tests/ladder.rs`
  `a_root_split_at_n_2_cures_by_rung_2_over_a_300_ms_round_trip`, red at 250 ms].
- **While the replica imports, every part is in hand.** A late answer from the source then (an earlier attempt's
  `NotHeld` or `Busy`, crossing the image it already sent) is stale, never a source fault: before, it dropped the
  repair while the replica finished the import anyway [I, @engine-architect, race (d)].
- **A split whose target this machine already holds** (an import that finished outside any repair) starts no repair:
  if its vote at the split cut still names another root, it votes the target again, once per episode, so the split
  can end (counter `revotes_held`; race (e)). Before, `try_pick` returned and nothing revoted.
- **Tables as well as objects:** governance, claims and the other world-model tables go through `export` and
  `import` the same way as objects.
- **Script modules** [C, with @fable-reviewer's conditions]: an import can bring rows that name modules
  the importer does not hold. Modules are never sent (logic.md 2, Q3c): the importer fetches the script's source
  blobs on the bulk lane and builds the module itself, over the same polled path as an activation (logic.md 6.2).
  - **Holds** (S2 `Replica::vote_holds`; semantics agreed with @logic-eng, who builds them, 11-29). The list is
    computed from the replica's state on each call, never from an event log, so a rollback, a partial advance or a
    rebuilt replica leaves no hold behind. For each module row that is active or scheduled (an `activate_at` set; an
    unattested commit holds nothing): a module the runner lacks holds this machine's votes from `max(activate_at,
    base)`, with `base` the last import's `C.frame` (genesis if none); a module it holds, but stepped live frames past
    `activate_at` without (its `missing_from`), holds from `activate_at` until the replica has rolled back and re-run
    them with it, which it does by itself, counted as its own lateness and never as a fault. So an import resets the
    holds to what the imported state requires: a hold for an activation the import jumped past moves up to `C.frame`
    instead of sitting below it for ever [design-reviewer, Low 1]. The list is sorted and deduplicated. pe-diverge
    never needs the missing set.
  - **Finished.** The repair is finished only when `vote_holds()` names no frame at or below `C.frame`. Until then
    pe-diverge asks again on each tick, as for `Pending`, and counts the cure when the holds clear. A final cut that
    agrees meanwhile moves `Cv` but neither ends the wait nor counts a cure, and one answered `NotReady` is kept for
    later as usual: neither is a fresh divergence [V, pe-diverge tests/ladder.rs]. A join's import isn't held here:
    pe-app's held start covers it (4.5). Holds above
    `C.frame` are ordinary pending activations, not the repair's. Activation itself never waits: the module is
    active at its row's frame on every machine, and readiness changes only whether this machine may vote.
  - **A module that does not come** [C]: a repair still waiting on its holds past `T_module` restarts
    at the newest final cut, as a repair overtaken past `W_fg` does, and the wait counts toward the stop rule (4.3)
    under its own failure key, `ModuleMissing`, naming the module hashes. A module no source serves then stops the
    ladder with a bundle that names it, instead of holding the vote forever. Waiting without a limit is ruled out.
    As built: `T_module` runs from the import, over every module the world names (`Replica::module_sources`, S2
    v1.18) that `Replica::module` lacked at any point of the wait, so a commit scheduled after the import adds to it
    (@engine-architect). The failure's reason is `ModuleMissing: ` and the short hashes. Counted as `module_missing`,
    in a streak of its own that only a cure (the holds clearing) resets, never the held import's own agreed cuts:
    they say its rows match, not that this machine can run them (@engine-architect's M1 on the item). `n_stuck` in
    a row stop the ladder for modules: a bundle names them, and while this machine still lacks a module its world
    names no repair starts but one probe every `t_stuck_probe`; once it has them all, the ladder runs again. Holds
    that stand past the wait with no lacking module (a module held but not yet replayed with: this machine's own
    lateness) end the repair as "holds with no lacking module", never toward a stop.
  - **A module that fails to build here** is not one still to come: it is build asymmetry, which the user ruled a
    split at once (logic.md 6.2b, Q2 (a)). The embedding tells pe-diverge (`Diverge::module_build_failed(hash)`;
    pe-app passes the attester's failed builds), and a repair waiting on that module's hold ends at once, counted as
    `module_build_failures`, never toward the stop rule. The member's leave at once is the build-asymmetry item's, not
    built here (@engine-architect).
  - **Why not `W_fg`** [V sizes, I times]: the wait is the source's transfer plus a clean build. The thin links run
    at 8-32 kbit/s, 1-4 KB/s (plan, M1 thin links), so `W_fg`'s 2 s carries 2-8 KB of source. The lamp's source is
    1,438 bytes, but the 6.4k-line benchmark guest's (`spikes/iter-bench/guests/logic_mono`) is 188,839 bytes:
    189 s at 1 KB/s, 47 s at 4 KB/s (16,595 bytes gzipped, if the bulk lane compresses). Its clean build takes
    1.3 s, and a physics-sized module's 15-20 s (logic.md 6.3). So `W_fg` covers only the smallest scripts.
  - **`T_module`, from the modules the repair lacks:** `T_module = W_fg + ΣS / R_thin + n T_build`, over the `n`
    modules the repair lacks, with `S` the bytes of each script's source (its blob's length in the row), `R_thin` = 1
    KB/s (the thin links' floor) and `T_build` = 20 s (the measured top). The sizes add because the sources share one
    thin link, and the builds add because v0 builds one at a time, in order (logic.md 6.5); taking the largest instead
    would time out an honest repair whose modules were arriving, and count a false `ModuleMissing` [design-reviewer,
    r2 Medium]. The benchmark guest alone gets 2 + 189 + 20 = 211 s, two of them 2 + 378 + 40 = 420 s, and the lamp 23
    s. Each row gives its source's length (logic.md 4.1a, R-L1: the source is one blob, named with its `u64` length in
    `ModuleRow::source`), so `T_module` is known from the rows before any byte is fetched. One pure function computes
    it, `pe_seams::module_wait` (S2 v1.18; pe-replica re-exports it as `logic::module_wait`), which the rung-2 repair
    and the join wait (4.5) both call. Its constants are part of S2.

### 4.2a Physics: one canonical image per domain

Physics state cannot be patched body by body. Box3D's step depends on state that belongs to no single body or
pair: body and contact ids come from free-list pools [V `crates/box3d-fork/src/id_pool.rs:36-44`, cited by
@vdw-physics], and a contact's solver colour depends on which contacts began earlier and on body ids
[V `constraint_graph.rs:75-130`, same]. Bodies written back through the API diverged at the first step
[V design.md 6.9, cited by @design-reviewer]. So, by WS-state's decision (`docs/spec/replica.md`, branch
`ws/state`):
- the replica's root hashes the world-model root together with pe-physics's whole-world hash, which covers the
  contacts, warm starts, sleep timers and islands (since re-solve step 4's L1 the id-free `physics_hash`, which
  leaves out Box3D's ids, slots and order; replica.md 5.2);
- **in M1, rung 2 for physics** fetches the source's whole physics transfer at `C`, checks it against the root's
  physics part, restores the whole physics world, and replays forward. Exact; about 1.2 MB for the M1 ball pit
  [V file 02 bench, cited by @vdw-physics]. World-model rows are still patched one by one;
- **from M2**, incremental images make the physics image a content-addressed chunk tree, and rung 2 fetches only
  the chunks whose hashes differ. Still exact, with traffic in proportion to what changed;
- the repair record format treats physics as "one blob tree per domain, by hash" from the start.

### 4.3 When rung 2 does not hold

- **The same objects diverge again** within `T_recur` of a rung-2 cure: this machine computes them
  differently. In M1, pe-diverge keeps curing them by rung 2 at each cut, at most `N_recur_max` times, marks the
  objects "repeatedly diverging" in the counters and the bundle, and raises a `RepeatedDivergence` event that
  pe-app shows the user, plainly: "this machine computes <object> differently; it is being kept in step from the
  others". [I]
- **A repair refused again and again stops the ladder** (@coordinator-opus item 5;
  @fable-reviewer's point 4). The case: rung 2 fetches and checks the agreed state, and the replica still cannot
  take it, for instance a joiner whose world config differs. Without a stop, every final cut starts the same
  repair again and writes another bundle.
  - **What counts:** a rung-2 failure with the agreed state in hand: the import refused (the patch stayed
    incomplete), the cut's state no longer kept, the physics image not enough, finalize not agreeing after an
    import that matched, or a rate mismatch. A failure for want of data does not count, and does not reset the
    count either: every source silent or busy, no source at all, a repair overtaken. No inputs arrived, and a
    network outage must not stop repair. A root split's repair is not counted; section 5's rules end it.
  - **The key:** the rung, the failure's reason, and the differing leaves found, sorted (`Config` among them when
    the world's config differs).
  - **The stop:** after `N_stuck` counted failures in a row with one key, or `N_stuck_any` in a row with no cure
    whatever the key (a failure whose key alternates, A, B, A, B, would otherwise never stop). A rate mismatch
    stops at once: every honest source holds the same config, so no retry or other source can cure it
    (@design-reviewer). Its key's leaves are `Config` alone, its whole cause: the other differing
    leaves drift from probe to probe in a live world and must not make each probe a new key (@shader-reviewer).
  - **On a stop:** one bundle, its `stuck` list naming each key (for `N_stuck_any`, every key seen since the last
    cure), and one `RepairStuck { cut, rung, differing, why }` event (S3.8 v1.4), which pe-app shows the user as it
    shows `RepeatedDivergence`. The config leaf is named first. Final cuts are still compared (`stuck_skipped`).
  - **While stopped:** no rung runs, except one probe repair every `T_stuck_probe` [I: detecting "the key changed"
    needs a repair attempt, and an attempt costs a fetch]. A probe that fails with the same key writes nothing new.
    One that fails with a different key restarts the ladder, counting that key from one (not after an
    `N_stuck_any` stop or a rate mismatch, which only a cure ends). A `Damaged` final cut waits for the probe too,
    up to `T_stuck_probe`, like any other diverged cut.
  - **A cure ends it:** a cure by any rung, or a final cut whose roots agree, clears both counts and the stop.
  - **Unchanged:** the case above, where cures hold and the same objects diverge again, keeps curing. Nothing in M1
    freezes or disconnects.
- **M3 adds the higher rungs** (file 14, 4.3):
  - rung 3, reload the whole cell (or contact group) at the newest cut, behind a brief fade;
  - rung 4, rejoin from a cut, a visible reconnect;
  - rung 5, quarantine: the object or module that keeps diverging is frozen on every machine, by an ordinary
    entry, and reported.
- Until M3, M1's escalation stops at the event above: nothing in M1 freezes or disconnects.

### 4.4 Rules that hold on every rung

1. **No final frame is undone.** Repair moves this machine's state to the final root; it never changes a final
   cut, and never rolls back below `Cv`.
2. **No unverified byte is imported.** Every record crosses a hash check against a quorum's root.
3. **Repair never blocks the frame.** Replays reaching back further than `W_fg` run on a second copy (M2 on), and
   shallower ones in the foreground within the frame budget.
4. **The local player's own entries survive.** A repair replays them; it never drops them.
5. **Repair serves others while it runs.** A machine that is itself repairing still serves tree nodes and records
   of roots it has verified.

### 4.5 A join from a final cut (M1)

A machine that joins a running world (app.md 4, "B's state at E") starts with an empty replica at the reconfiguring
cut `E`, a final cut whose certified root it holds (S3 `Node::join`, `Node::start_root`). It must not step until it
holds `E`'s state. `Diverge::join(e, inviter, replica, now)` fetches that state by rung 2's whole-state path, the one
a `Damaged` cut takes (4.2): every leaf and the physics image, nothing named absent, imported from empty
[R @engine-architect]. The small blobs the rows reference arrive with the records
(4.2 step 3), so a joiner holds its world's names.
- **Sources:** the inviter first, then `E`'s other voters. Every record is checked against `E`'s certified root,
  whoever serves it, so a wrong peer costs a retry and is never trusted (4.4 rule 2).
- **Waiting:** a join waits `T_join_peer` for its source, not `T_peer`. Its replies are the whole state, the physics
  image among them (about 1.2 MB for M1's pit, about 1 s at 10 Mbit/s [I]), and a reply arrives only whole. When
  every source has failed, the join asks them again in turn, after `T_peer`, until `T_join` from its start, and only
  then reads `Failed`. At `n = 2` the inviter is its only source, so one slow reply ended a join that waited `T_peer`
  [V @engine-architect: the two-process demo's join failed after 250 ms, and passed with 5 s]. A
  donor serves one peer a root's physics image again only after `T_join_peer`.
- **No divergence:** nothing diverged, so a join captures no evidence, writes no bundle, opens no episode, emits no
  trace event and never counts toward the stop rule (4.3). It counts only `joins` and `join_failures` (7).
- **Its state:** `Diverge::join_state()` reads `Joining { cut }`, then `Joined { cut }` once the import matched
  `E`'s root and the replica's finalize agreed at `E`, so `Cv` is `E` (a finalize answered `NotReady` is asked again
  on a later tick; @engine-architect). It reads `Failed { cut, why }` when every source failed or the replica
  refused the import. A state, not an event: S3.8's `DivergeEvent` is a seam type, and a join needs no seam change
  [I].
- **Until it ends** the embedding runs no driver and calls only `tick` and `receive`, never `on_final`. The joiner
  votes from the first cut after `E` (`E` is already final for it). At `n = 2` nothing after `E` becomes final
  until it votes, so `E` stays servable. On `Failed`, pe-app gives up: the joiner says it couldn't join and quits
  [R @engine-architect]. A join again at a newer cut matters only at `n >= 3` (M2).
- **Script modules: the held start** (app.md 4; built by @logic-eng, on main): a joiner waits until
  `Replica::vote_holds()` names nothing at or below `E` before it steps, so it never steps a world whose modules it
  lacks. The wait is `min(T_module, merge_window_s - 30 s)`: 4.2's `T_module` over the imported world's modules (an
  upper bound: all of them, not only those it lacks), and never past 570 s with pe-agree's default 600 s merge window,
  since a history pin past the window lapses (S3 v1.17) and the joiner would have nothing to catch up from. Past it
  the join fails, naming why. While it is held, the final log is pinned at `E`, so the history it catches up from
  stays (@shader-reviewer, @logic-eng). A join's rung-2 import is not held by 4.2's repair wait: the held start
  covers it.

### 4.5b A joiner's refresh (v0.1.3; a stopgap that M2's frame signatures remove)

The v0.1.3 design note's 4 (`v013-late-rerun-design.md`, outside the repo); the user kept the refresh for
v0.1.3 (2026-11-30); @engine-architect's three guards for `n = 2` (2026-12-01).

- **Why.** Under stamps-alone an entry stamped below a joiner's import frame j can reach it after the import: it came
  late to everyone, so `E`'s set left it out. The imported state lacks it, and the joiner has no history below j to
  re-run. Any later cut that includes it would get a wrong root from the joiner, every time. The same holds for any
  member after a rung-2 import.
- **The replica** (S2 v1.17) notes each such entry (past the import cut's head on its chain, stamped below j) instead
  of counting a protocol fault. A cut that includes one gets no root (`root_at_cut` answers `Pending`, `finalize`
  `NotReady`), and the newest such cut is `Replica::refresh_wanted()`. An import at or past it brings the entries.
- **`n >= 3`:** such a cut goes final without the joiner's vote. Its `finalize` answers `NotReady` and
  `refresh_wanted` names a cut at or below it, so pe-diverge runs rung 2 at that final cut against its agreed root.
- **No final cut comes** (`n = 2`, or `n = 3` with a member silent: the quorum then needs the joiner's own vote).
  Once the replica has wanted a refresh for `t_peer` with none under way, pe-diverge (told the members by
  `Diverge::set_members`) sends one other member `RootAsk` with the cut and its heads. The donor answers `RootAt` with
  its own root at the cut only from `root_at_cut`, a root of exactly the cut's set, never its live state there (guard
  1), and only if it holds that root's state to serve. A covered cut its own re-run copy rooted has the root but not
  the state there (counted `refresh_unservable`). Otherwise it answers `NotYet`. Unanswered, `NotYet` or a failed
  rung 2: the next member is asked `t_peer` after the last ask.
  - **A cut stuck this way is replaced** [V @world-chunks, code read on main 1587da1e; the bound is I]. A withheld vote
    leaves C uncertified, so the view times out (pe-agree core.rs `on_timeout`), and the next leader builds on its
    highest certificate, C's parent, at the latest grid frame at or below the present less the lag (node.rs `tick`,
    `cuts::build_until`): a new cut at a later frame, never C again. The donor holds its root there once its swap has
    passed it. The view timeout is 0.1 s + max(3 x the measured view time, 2 x the proposal wait, 0.3 s), x1.5 per
    timeout in a row, capped at 10 s (core.rs `timeout_ns`). Two exceptions don't apply: a root split re-proposes C
    (a withheld vote is no split), and a backlog or progress cap at or below the parent's frame proposes nothing. The
    progress cap follows the members' stepped frames, and the joiner steps live meanwhile. S3 v1.20 changes none of
    this. The joiner runs rung 2 against that root on
  trust and votes it. At `n >= 3` with every member live the final cut's path comes first. Its vote there is a root it didn't compute: the cut
  and donor go into a note, `Diverge::trusted_votes` and every later bundle's `trusted_imports` (bundle v5), so a
  divergence through it points at the trust step (guard 2).
- **No divergence.** A refresh writes no evidence, bundle, episode or event and counts nothing toward the stop rule.
  It counts `refreshes`, `refresh_trusted` (`n = 2`) and `refresh_failures` (asked again later) (guard 3). A steadily
  late member can make refreshes recur cut after cut: the stopgap's known cost, a count only, the status line silent.
- **Messages** (tags 12-14 within repair-lane version 3): an older decoder refuses them as an unknown tag, and the rest
  of the lane still works between versions.
- Tests [V]: pe-replica `a_joiner_lacking_an_entry_stamped_below_its_import_wants_a_refresh_not_a_fault`; pe-diverge
  `tests/refresh.rs` (real replicas, joined at 64, one author's entries stamped 40-119 arriving at 120): at `n = 3`
  against the agreed root; at `n = 2` on trust from the other member; at `n = 2` with the donor's root at the cut its
  copy's (`NotYet` until the cut is proposed again); at `n = 3` with a member silent, on trust from the live one. No
  divergence, fault or bundle, every live `Cv` at the last cut, the members alike. A later import keeps as lacked only
  entries stamped below its own frame that its cut leaves out (@engine-architect's L2).

### 4.6 A resync of a member that can't keep real time (M1, F3)

@item:primordial-engine/a-member-that-can-t-simulate-in-real-time-freeze; the user's rulings; the design and its rulings are in the item (v2, @coordinator-opus).

- **Lag and slow.** A member's lag is the age of the world it shows: the session clock's present frame less the newest
  frame its live history has completed (S5's published view). A rollback's re-simulation doesn't count, since the
  shown world stays at that frame meanwhile (@coordinator-opus, after K4's R3': a 124-frame rollback
  re-stepped within 4 ticks read as 2 s behind under the earlier measure, the frame the replica had stepped). A replay
  does count (rung 1's, or an import's below the newest frame): it publishes no view until it ends, so the shown world
  ages meanwhile, and a long repair can show "Behind by" on a machine that keeps real time (@design-reviewer's N1 on
  8852ad06). It is slow while the lag is over 2 s, a local hint, never a vote. Its slow timer runs while it is slow,
  and resets once the lag has stayed under 1 s for 5 s. The slow member's status line shows how far behind it is, the
  whole time it is behind by 0.5 s or more (pe-app).
- **After 60 s slow, nobody freezes** (the user's, "players should never have their actions
  interrupted", and; @coordinator-opus). At the first moment it is then more than 2 s
  behind, the member is told once per slow stint and keeps playing. At `n = 2` its status says the session confirms
  at its pace; at `n >= 3` the others confirm without it. Its automatic catch-up, a snapshot plus its changes merged
  as one package (9.2/9.3), is F3's package work (diverge-eng's package delta). **The resync below is the
  snapshot fetch it will use; pe-app doesn't start it yet.** As built in pe-diverge, a resync is at the newest final cut `E`, which the
  others certified without it: `Diverge::resync`, exactly a join at `E` (4.5). The whole state is fetched from `E`'s
  other voters, checked against `E`'s certified root (4.4 holds: nothing unverified is imported), and imported
  above its stepped frame. It then re-simulates to the present from its log, and steps and votes again. Its own
  entries stamped below `E`'s frame are void as late by the ordinary rule; it stamps above it afterwards. Anything
  the ladder had open is dropped first. It is no divergence: no evidence, bundle, episode or event, and only
  `resyncs` / `resync_failures` count it.
- **Not at `n = 2` this way.** There every cut needs the slow member's own vote, so no `E` newer than its stepped
  frame exists. The way back at `n = 2` is a fresh line under the other member (4.7; @fable-reviewer's and
  @astra-deliberator's option (F), the user's ruling).

### 4.7 A line switch: the `n = 2` branch (F3, design v5 L4)

The design is approved v5 (@coordinator-opus; @fable-reviewer with @astra-deliberator).
pe-agree's `Branch` is @world-chunks's (agreement.md 9), and pe-world's ids are @world-model's. pe-diverge's part is
`Diverge::switch_line(to)`, which the embedding calls when its session moves to the fresh line `to`. That is on the
brancher once its `Branch` entry is published, and on the rejoiner before it resyncs (4.6) at a final cut of `to`.

- **Nothing on the old line survives the switch, and nothing fails.** These end with one note ("line switch ...
  ended"), and no `RungFailed`:
  - a replay, repair or join under way;
  - a root split's episode and a re-ask;
  - replay evidence and a kept final cut.
  Cv goes too: it is a cut of the old line, and rung 1 replays only from a verified cut of the current line. So the
  next final cut on `to` is compared as a first one. The counter is `line_switches`.
- **Old-line traffic is stale.** The session's line is the first final cut's, and it moves only by a switch. A final
  cut or root split of another line is counted in `stale_replies` and ignored. At `n = 2` the old line may go on
  under other members after the fork (agreement.md 8: a reconfiguration takes effect where its proof arrives).
  That history stays under that line, and this machine no longer repairs toward it.
- **Serving is keyed by line.** A root is served only at a cut of the line it was agreed on. A request naming a cut
  of another line is `NotHeld`. At the switch, roots servable at old-line cuts are dropped, and with them their
  physics re-serve windows. The world root hashes the line id (pe-world `config_bytes` [V, @vdw-physics]), so the same state never has one root on two lines anyway.
- **A donor error is not found here.** A rejoiner imports the brancher's state at a final cut of `to`, which the
  brancher alone certified (q = 1), and steps forward from it. If the brancher's state was wrong, the rejoiner's own
  roots follow it, so no split ever shows the error. Only a cold replay from an older trusted anchor finds it: the
  session's genesis, or a cut both certified on the old line, run off the frame loop (v5 L4, L6). Corruption in
  transit is still refused at the import by the root check (4.4).
- **A non-voter** (v5: the rejoiner plays before it is promoted to voter) still compares every final cut's root with
  its own, as every member does (3.1). A mismatch is a divergence like any other: the ladder runs, and its notice and
  bundle are written.

## 5. Who is right: root splits

- **With a quorum root** (at most `n - q` members differ): the quorum's root is right. The minority repairs
  toward it (section 4).
- **With no quorum root** (S3 `RootSplit`): typically two players, or three that all differ. Every member applies
  the same rule [I]:
  1. Every member runs rung 1 from its own `Cv` (`replay_to` at the split cut, which moves neither `Cv` nor the
     floor, since the cut is not final) and votes again with the root it gives. Transient faults end here. It then
     asks the replica for its root at the cut (S2 `root_at_cut`), which holds that root's state again: a replay
     forgets the votes that kept it, and the reference must still serve it when a rung 2 toward it asks, which can
     be before the reference's own pick has asked (@item:primordial-engine/at-n-2-a-root-split-s-first-rung-2-repair-fails-t).
     If it answers `Pending`, it is asked again each tick. While the member cannot serve that root yet, its replay
     still running or its root still `Pending`, it answers a request for it `Busy` for 250 ms, not `NotHeld`: at
     `n = 2` the reference is a rung 2's only source, and a `NotHeld` would fail the rung (@design-reviewer's L1, L2).
     A replay or repair that a root split at a newer cut overtakes is no failure: the work moves to the newer split,
     `Diverge::notes` says so for the log, and `split_overtook` counts it (a join's import still fails the join, 4.5).
     **The split cut is pinned** (agreement.md L4'; @coordinator-opus): agreement re-proposes the
     split block's cut unchanged, frame and heads, until its height is certified, and in each such view casts every
     member's newest root for that cut again, its revote included, without a new self-test report. So the episode
     stays one, however many views a repair lasts, and the curing revote lands on the cut it was taken at. Gauges:
     `split_overtaken_in_a_row` (0 while the cut is pinned) and `split_reports` / `split_reports_max`, the
     `RootSplit` reports an episode took, one per view that split again plus one per newly shown verdict.
  2. Every member **runs the physics self-test** for the split, once per episode, rather than reading its last
     result. Its verdict names the split cut (S3 v1.3 `SelfTest::{Passed, Failed} { split }`) and is final for the
     split: a second, different verdict from one member for one split is equivocation, which agreement shows as
     `Failed` and reports. The verdict reaches every member in the step-1 revote, or, if the member already voted
     in that view, in a signed self-test report that changes no vote; agreement then emits `RootSplit` again with
     every voter's newest verdict, and the newest supersedes the older. A member whose verdict is `Failed`, or
     whose connection guard reported a difference (WS-net, section 10), adopts another's root. At `n = 2` a failed
     self-test is the only real evidence of which machine is wrong.
     **M1's self-test** (pe-physics `self_test_digest`; @coordinator-opus) steps a fixed scene a fixed
     number of frames and takes its whole-state check hash. pe-app takes the digest at start-up and again for each
     split, each after pe-physics resets the thread's floating-point mode to the default, the mode every simulated
     frame runs in (app.md 3, step 5): `Passed` if they are equal, `Failed` otherwise or if either run fails. A vote
     never claims a test that did not run. The scene is a fresh world, so it sees how the machine computes now (CPU
     and code), never a fault in the session's state, which the pick decides; a mode that wasn't the default is
     reported beside the result. The start-up digest is the value the hello carries (G1), taken before the hello.
  3. A **reference member** is chosen (@coordinator-opus's L4' rulings, on
     @fable-reviewer's rule):
     - **The latch:** a member any of whose verdicts for this split shows `Failed` is out for the rest of the
       episode.
     - **The pick:** among the members not latched out, the one with the smallest `H(the newest final cut's line,
       height and frame ‖ member key)`. Nothing becomes final during an episode, so every member hashes the same
       cut, and it stays fixed for the episode.
     - **When:** only once step 1's replay is done, every voter's verdict names this split, and the member is not
       behind on finality: `EntrySource::final_cut` names the newest cut S3 reported final (the driver passes every
       `CutFinal` to `Diverge::on_cut_final` as it arrives). Without the wait, at `n = 2` the correct member could
       pick before the faulty member's failed verdict reached it, import the faulty state, and the cut would go final
       on it (@design-reviewer). A voter that never sends its verdict keeps the cut pending until the liveness rules
       remove it, and the voter set is then agreed.
     - Every member that does not hold the reference's root runs rung 2 toward it (an import that moves neither
       `Cv` nor the floor) and votes again.
     - **"Most voters hold" is not used in M1.** It matters from `n = 4` (a 2-1-1 split), and comes back with a
       model check. It is a known gap until then.
  4. **The choice is sticky.** It holds until a cut is final with matching roots, which ends the episode. Only a
     latch that grows (an equivocating member) moves it, and a repair toward the old reference is then dropped.
     From `n = 4` there is one more way, a known M1 gap beside "most voters hold": S3 can declare a split before
     every vote is in (1-1-1 with one voter missing), the wait covers only the voters in `RootSplit`, and when the
     late vote arrives every member recomputes and may move to the new voter. It converges, at the cost of one
     dropped repair (@design-reviewer, Low). The fix is to wait for the cut's whole voter set from governance, with a
     missing voter left to the liveness rules; it comes back with the model check. `n = 2` is not affected: both
     voters have voted before a split exists.
     Without this, a persistent computational fault changes the roots every cut, so a pick by root hash changes
     winner every cut, and both players see their machines patched toward each other in turn [design-reviewer].
  5. The split is reported, with a fault bundle, on every machine.
- **Why a hash of the newest final cut and the key** [I]: no player is favoured in general, every member computes
  the same answer from data every voter holds identically once caught up (not its own `Cv`, which differs while
  one member is still repairing, @design-reviewer and @shader-reviewer on ff37b4fd), and nobody can steer it by
  changing state. It is arbitrary by design: **at `n = 2` with both self-tests passing, the pick is arbitrary.**
  Between two machines with no third, nothing tells which computed correctly; the rule makes them agree, and the
  bundle reports it. A later episode hashes a later final cut, so with a fault neither self-test catches, the
  reference can differ from one episode to the next.

## 6. The fault bundle

Written on every repair past rung 1, and on every root split (file 14, 4.6).

**Contents:**
- the world id, the engine build id, the platform and CPU features, the self-test result;
- `Cv` and `C`: frames, roots and voters;
- the state at `Cv` for the cells (M4: contact groups) that hold the differing objects, with the hashes on their
  path to the root, so it imports into an empty replica. In M1 a world is one cell, so it is the whole state: `Cv`'s
  cut with its heads, `Cv`'s root, the domain, the world's rate, every record with its proof (the config, the
  tables, the objects), and the physics image (pe-diverge's `CvState`, its own format version);
- every entry from `Cv` to `C`, with signatures: those stamped from `Cv`'s frame up to `C`'s, as the entry source
  serves them, each `SignedEntry::encode`d, and `C`'s heads. The source can hold entries stamped below `C` that only
  a later cut includes; a replay leaves them out of `C` and of every frame's cut. The state, the entries and the heads
  go together, and only to a bundle whose `C` is the cut the evidence was last extended to; otherwise the bundle
  carries none of them, and `evidence_skipped` counts it [shader-reviewer on 18198b28 and 076bb902: a bundle's `C`
  is always that cut, now checked, not argued];
- **script modules** [C]: the runner's identity (`Replica::runner_identity`, canonical bytes, 11.1),
  and the metered bytes of every module that the state at `Cv` or an entry up to `C` names (`Replica::module`),
  each under its hash. They are taken in hash order until the evidence reaches `B_evidence`, and the rest are kept
  as hashes only, so two machines' bundles for one fault carry the same modules [design-reviewer, Low 2]. (As built:
  the modules the world names at the capture, `Replica::module_sources`; hash order, since S2 gives no
  `activate_at` per module, and it is as deterministic.) A replay then needs a store that holds the rest. A world
  without modules carries none. The bundle is a local file, so this sends no module anywhere (logic.md Q3c).
  Bundle format version 6 (`runner`, `modules`). Known gap [I]: a script commit inside `[Cv, C)` whose module the
  capture's world didn't name yet is not carried, and replay-bundle checks only the modules the imported state names,
  so such a bundle replays to a false divergence rather than being refused up front (@engine-architect's L3);
- the ids of the differing objects; their records under my root and under the quorum's;
- the rung reached, the sources used, and the times taken;
- for a ladder that stopped (4.3), each repeated failure named: the rung, the reason and the differing leaves
  (`stuck`; the bundle format's version 2).

**Capture** [I]: pe-diverge takes the state and the entries itself, from the replica's tree at `Cv` (`Tree::export`
over every leaf, `Replica::physics_image`) and from `EntrySource::entries_at`, when rung 2 first runs after `Cv`
moved, and extends the entries when a newer cut is repaired toward. `Cv`'s state and the entries from it are kept
then, and the import that cures moves `Cv` past them, so the embedding could not fetch them afterwards. They go only
with the repair they were captured for: its cure's bundle takes them, and a stopped ladder's at the same `Cv`
carries them; a root split's never does, and the bundle's `cv` is the `Cv` the repair started from, the one the
evidence names. They are left out, and counted once per `Cv` (`evidence_skipped`), when `Cv`'s state or an entry
frame is no longer kept (a `Damaged` cut may be one), or when the state is over `B_evidence`. Once the cure's bundle
is written, or `Cv` moves otherwise, they are dropped. A replay starts from `CvState`'s cut, which a repair's bundle
also names as its `cv`. [I: the capture's cost, a whole-state walk, export and encode on the simulation thread once
per divergence, is not measured yet; the M1 run measures it.] The tables are numbered from 0 by their place in
`Node::Tables`, so the walk names each. An entry stamped below `Cv`'s frame that only `C` includes is late and void
(S3 v1.1), so it changes no state and is not carried.

**Rules:**
- It is self-contained: `replay-bundle <file> [--max-frames N]`, an example of the crate (`cargo run -p pe-diverge
  --example replay-bundle`), replays it on any machine. It imports the state at `Cv` into an empty replica over the
  real world (pe-replica's `PeWorld`, at the bundle's rate), steps the entries, and prints this build's root at
  every frame from `Cv` to `C`: S2's `root_at_cut` on a cut made for each frame, `Cv`'s heads advanced by `C`'s
  entries stamped below it, after stepping to just past that frame, so every root is taken near the present. Then it says whether the root at `C` is the agreed one, the diverged machine's, or
  neither, and prints the differing objects' leaf hashes there. Two machines' printouts, or two builds', differ
  first at the first frame that diverged. [I: this finds the first differing frame offline, so the live repair never
  waits for it.] Each frame's root re-steps from the nearest keyframe and holds a snapshot, so the frames are capped
  (600 by default). A state at `Cv` that does not check against its root is refused, not replayed.
- **Modules on replay** [C]: the replay hands the bundle's module bytes to this build's runner and
  activates each at its row's frame, as the live world does.
  - It compares the runner's identity with the bundle's before loading any module (below).
  - It checks each module's bytes against the hash they are filed under (`Hash::of("pe.logic.module", bytes)`,
    logic.md 6.2) before the runner sees them, and refuses a mismatch by name: a bundle is evidence, not trusted
    [design-reviewer, Low 3].
  - Before stepping, it refuses a runner whose identity differs from the bundle's, and prints both identities, so
    the printout says what differed. A bundle with no identity recorded, over a state with module rows, is refused
    the same way, as is a build with no runner.
  - The identity is the runner's own, not the app's build: a replay on another build of the app with the same
    runner still runs, which is the cross-build comparison the tool exists for [design-reviewer, Medium].
    `--allow-runner-mismatch` runs anyway, and marks every line it prints as from a different runner.
  - A module that neither the bundle nor the local store holds is named, and the replay stops, as for a blob.
- Blobs are content-addressed and outside the hash tree, so a bundle does not carry them: a world whose objects name
  blobs replays only where the local store holds them [I]. A mesh the store lacks is named, and the replay stops,
  rather than showing as a false divergence.
- It is a local file, in the app's data folder. It is never sent anywhere without the user's action. It holds
  other players' inputs.
- On a non-admin's machine it is discarded with the world when they leave, unless they export it on purpose
  (9.6).
- At most `B_keep` bundles and `B_bytes` in all; the oldest goes first.
- Its format is versioned, and readable by `pe-harness` and by agents over MCP (WS-api: a `faults` resource).

## 7. Counters

pe-diverge keeps them, or collects them from their source through the events named; pe-app shows them, and MCP
exposes them (WS-api). They are measured in every harness scenario (plan 4.1, rule 4).

| Counter | Definition | Source |
|---|---|---|
| `cuts_compared`, `cuts_matched` | Final cuts compared at, and matched | pe-diverge |
| `diverged` | Mismatches found, by kind of state (field, governance, claim, body; from M2 logic, module) | pe-diverge, from the tree's leaves |
| `cured_by_rung[1..5]` | Repairs, by the rung that cured them | pe-diverge |
| `repair_latency` | From the `CutFinal` that showed the mismatch to an equal root, as a distribution | pe-diverge |
| `repair_bytes` | Bytes fetched for repair | pe-diverge |
| `source_faults` | Sources left for a fault: not holding the root, silent, or sending what fails its hash or proof | pe-diverge |
| `busy_rotations` | Sources left after `N_busy` `Busy` answers in a row: over budget, not faulty | pe-diverge |
| `repeated_divergence` | Objects marked repeatedly diverging | pe-diverge |
| `repairs_stuck`, `stuck_skipped` | Times the ladder stopped (4.3); diverged final cuts compared while stopped, with no rung run | pe-diverge |
| `evidence_skipped` | Divergences whose bundles go without replay evidence (6), once per `Cv`, and each bundle whose `C` is not the cut its evidence was extended to | pe-diverge |
| `overtaken_in_a_row` | A gauge: repairs toward a final cut overtaken by a newer one, in a row since the last cure or agreeing cut. It tells a world too big to fetch within `W_fg` (4.2) from one unlucky repair | pe-diverge |
| `blobs_pulled`, `pieces_pulled`, `blobs_reused` | Blobs and record pieces pulled after a record reply named them, and named blobs taken from the cache of an earlier attempt instead (4.2, step 3) | pe-diverge |
| `link_too_slow` | Runs of three repairs overtaken in a row that kept nothing new: the link is too slow for a rung-2 repair to finish (4.2, step 3) | pe-diverge |
| `root_splits` | Root-split episodes (distinct split cuts, not `RootSplit` events), and how each ended | pe-diverge |
| `recasts` | Votes cast again in the pinned views of a split cut (5), at most one a view, not counting pe-diverge's revotes: with `root_splits`, roughly how many views a split episode took | pe-agree, through S3 |
| `bundles_written` | Bundles written | pe-diverge |
| `joins`, `join_failures` | Joins from a final cut (4.5) whose import matched its root, and joins that failed. Neither is a divergence, a cure or a rung failure | pe-diverge |
| `module_missing`, `module_build_failures` | Rung-2 repairs that waited past `T_module` on the holds of modules this machine lacks (toward the stop rule), and those ended at once by a module that failed to build here (build asymmetry, never toward the stop rule) (4.2) | pe-diverge |
| `corrections_per_min` | Drawn objects whose drawn pose had to blend or jump after a correction, per minute | pe-render (section 8) |
| `visible_error` | Mean and max distance between drawn and simulated pose, over objects in view, per second | pe-render |
| `snaps_in_view` | Corrections that jumped rather than blended while in view | pe-render |
| `cueless_large_corrections` | Corrections in view larger than `E_cue`, from a rollback deeper than 0.5 s, shown without a cue. Must be zero | pe-render |
| `cues_withheld` | Corrections in view larger than `E_cue` left uncued because their rollback was 0.5 s or shallower (D3) | pe-render |
| `own_error` | Error of the local player's own hands and held objects. Must be exactly zero | pe-render |
| `rollback_depth` | Deepest rollback, and the distribution | pe-replica (WS-state) |
| `voided_own` | The local player's entries voided as late (P5) | pe-agree, through S3 |
| `merges`, `merge_conflicts`, `merge_replay_frames` | From M2 | pe-diverge |
| `unconfirmed_time` | Time played since the last final cut, as a distribution | pe-agree (M3) |

**Health.** The health a machine reports, in its published frame view (so pe-render's "resyncing" line, render.md)
and in WorldApi's `session` (api.md 5.1), is one value: `Repairing { since }` while either:
- the replica reports it: a final cut I finalized diverged or was damaged (S5 `Health`); or
- a root split is open: S3 reported `RootSplit` for a cut above the final cut's frame, and no cut at or past that
  split's frame is final yet. Every reported split stays open until then, so a revote that settles an early split
  leaves a later one open (@engine-architect); or
- pe-diverge has an episode open: a root split not yet settled by an agreed cut, or a replay or repair under way
  (`Diverge::open_since`, the earlier of the split's cut and the cut it repairs toward).

`since` is the earliest of their frames.

A joiner (4.5) has no health before its import: its replica publishes no view. pe-app shows "joining" from
`Diverge::join_state`, and pe-api answers not-ready until the replica reaches the present; S5's health is unchanged
[R @engine-architect].

The replica alone can't show a split: it learns of a divergence only at a final cut, and in a split none is final. At
`n = 2` every divergence is a split (3.2), so without the second clause a stalled world read "agreed" (found by
@engine-architect's two-process demo, 2026-11-17). pe-app composes the two and publishes a view carrying the result (`Sim::health_of`), with no seam change
[R @coordinator-opus, @item:primordial-engine/pe-app-runs-pe-diverge-app-md-step-5-and-health-r]. Until pe-app runs
pe-diverge, the split clause read S3's events directly. Now pe-app runs it (app.md 3, step 5) and keeps both: S3's
open splits, and pe-diverge's open episode.

## 8. The display layer: requirements for WS-render

pe-render builds it (plan 3.1, WS-render); WS-diverge states what it must do and how it is tested. The numbers are
parameters, to be tuned with a person in VR at the M1 checkpoint (plan section 8), within the user's targets
[R, answer 8; file 14 8.3]:
- **no correction larger than a hand's width in view without a visible cue** (`E_cue`, section 14), narrowed by the
  user on 2026-11-26 to corrections from rollbacks deeper than about half a second (D3);
- others see an action within **0.25 s on good links and 1 s on poor ones**. That is a harness property over every
  network scenario, owned by WS-harness; the display layer's blends count inside it, so `T_blend` must leave room.

**D1. Two poses.** Every drawn object has a simulated pose (from S5) and a drawn pose (pe-render's own). The
simulation never reads the drawn pose.

**D2. Corrections blend.** When the simulated pose of an object moves discontinuously (a rollback, a repair or a
merge changed it), the drawn pose keeps its place and closes the gap:
- over `T_blend` (about 0.1 s [I], file 14 4.1), smoothly, with no overshoot;
- the gap is in position and orientation both;
- a further correction during a blend starts from the current drawn pose; it never jumps back.

How pe-render knows a correction happened: S5 marks, per object, that this frame's simulated pose was rewritten by a
replay since the last publication (a `corrected` flag, or the correction offset). This is a requirement on S5
(section 11.3).

**D3. Choose by size and by view** (file 14, 4.1):
- an error below `E_small` blends over `T_blend`;
- an error above `E_snap`, out of view, jumps at once;
- a correction in view larger than `E_cue` (a hand's width) carries a visible cue, whether it blends or jumps
  [R], when a rollback deeper than half a second caused it; any other has no cue at all (user ruling, 2026-11-26). The cue's form is WS-render's to design; `cueless_large_corrections` counts misses and
  must be zero;
- above `E_snap` in view: a fast blend over `T_fast`, or a jump if the blend's straight path would pass through
  another drawn solid. [I: the solid test may wait until after M1; until then, in view always blends fast.]

**D4. Never correct what the player holds.** The local player's own hands, and any object the local player holds in
the current predicted state, never receive a correction offset. `own_error`, the offset applied to them, is exactly
zero: a test, not a measurement [R]. On the desktop they are drawn at their simulated pose. In VR they
are drawn at pe-xr's late-latched hand pose, and a held object at that pose times the grip offset: presentation
ahead of the simulation by design, never a correction (`docs/spec/xr.md` 5.6; render.md 8, c85927f1 on
`ws/render`).
- When an object leaves the local player's grip because a race was lost (P3), it becomes blendable from that
  moment, starting from where the hand had it. It slides out of the grip over `T_blend` with a short cue (sound or
  haptic) [plan M1 demo step 4].

**D5. Remote hands blend freely,** with the same rules as objects. Guessing them between updates is WS-net's and
WS-state's (P2).

**D6. One-shot effects fire once.** Sounds, particles and haptics are keyed by the event that caused them. The key
is stable across replays [I]: `(frame, causing entry's hash or "physics", object id, event kind, ordinal within
that object's events that frame)`.
- A key already played is never played again.
- **Old effects are judged by when their cause arrived, not by their frame.** A replay can reach back a long way:
  up to `W_fg` in the foreground, and up to `T_diverge` for a merge applied at its application frame. So [I;
  design-reviewer, review of cd2e9fc9]:
  - a one-shot effect with a new key plays once if its causing entry **arrived at this machine within
    `T_effect_lag`** of the effect's frame (the poor-link target, 1 s [R]). A remote push that
    arrives 0.3-1 s late still sounds its collision;
  - an effect that arises only from a merge applied at `A`, or from a replay with no newly arrived cause (a repair,
    a re-simulation), is never played. Sustained state (a lamp that is now on) shows as state, not as an effect.
    That prevents a burst of old sounds;
  - the set of played keys then covers `W_fg` (2 s), not a minute.
- A sustained effect whose event disappears after a replay is stopped, faded over `T_blend`.
- Effects of the local player's own actions play at once.
- Effects of others' actions not yet final may wait `D_effect`. [I] Default 0 s, for immediacy;
  file 14 section 6 doubts the delay is wanted.

**D7. Lost races and refusals are told,** not hidden: a lost grab has its cue (D4); a refused edit shows who won
(WS-api and pe-render, P4); an entry of mine voided as late is shown plainly (P5).

**D8. Display rate is not tick rate.** The same layer interpolates between simulated frames for any display rate
(R2). Interpolation is not a correction and does not count as one.

**Tests (WS-render's, in its crate, against pe-harness scenarios):**
- a remote push at 0.6 s one-way delay plays its collision sound exactly once; a 60 s merge plays none;
- the drawn pose reaches the simulated pose within `T_blend` of the last correction, to within float tolerance;
- `own_error == 0` in every scenario, including lost grabs and repairs;
- a replayed event's effect fires once; an undone event's sustained effect stops;
- the counters of section 7 are reported for every network scenario;
- **a control that bites:** turning blending off must raise `snaps_in_view`; blending the local hand must make
  `own_error` non-zero, and the test must catch both.

## 9. The merge engine (M2 v1, M3 v2): draft for WS-model

Not built until WS-model's model v2 checks it [C 20:05Z, C8]. Sections 9.2-9.5 are the shape to model, made precise
for it in r2 and r3 (coordinator).

### 9.1 What the user asked for

- Q3b [R], verbatim: "no player should ever wait for other players' actions to finish. if a length
  divergence occurs (>2 seconds), the diverging player performs a world line merge with main: main hands them back
  the state that they diverged from, everything is resimulated using the new rules from that point forward,
  including the actions the player took, and their changes to the world state are merged in".
- On reconvening [R 18:58Z], verbatim: "treat it like a git merge where every action is a commit to the main tree,
  but with deterministic rules for resolving it whenever possible".
- A delete against an add-on [R]: "if the delete occurred first, then the add-on is orphaned. if the
  delete occured second, then everything is destroyed".
- The bound [R]: one minute at worst; after it, the lines diverge for good, and may be re-merged later
  by choice from the full record [R 19:09Z].
- The coordinator's reading [C 20:05Z]: a three-way merge at main's final frontier; base, the diverged-from state;
  theirs, the returning machine's replay under the new rules; ours, main's final state; deterministic rules resolve
  conflicts; no final frame is undone. [C: an [I] reading, open to the user's correction.]

### 9.2 The inputs, at main's final frontier

Sections 9.2-9.5 are written to be modelled. Every term is defined from agreed data, and 9.5 lists the properties a
model must check, each with a control. Unmarked rules in 9.2-9.3b are [I] (diverge-eng, r6 of this section, the
single-pass rule), resting on the rulings they cite. r6 replaces r5's admission by whole-world tests (steps 1 and 2,
`N_unw`, `MergeBudget`, `D1` and `D2`) with one pass of two copies and put-backs [R 11-28: the user approved
@fable-reviewer's single-pass design; the user's directions were "it really shouldnt need to make multiple passes"
and "this ought to be a linear time algorithm, not an n^2 one"].

**A line is its entries, not its states.** A line's state is always derived by replaying its entries under the
engine's rules. A machine's own simulation, under whatever code it ran, is never an input. Code activations are
entries, so a replay takes up new code at its activation's stamp. That is how the returning player's actions are
"resimulated using the new rules" (Q3b).

**One exception: a merge's landing.** With put-backs, the merged state at `A` (9.3a) is not a replay of any set of
entries at their stamps [@harness-eng, model v3]. So a line's state at a final merge entry's `A` is that merge's
`W` at `A`, `S_A`, and never the merged-in entries replayed at their stamps. `S_A` is still derived, never read
from a machine's simulation: the pass is a pure function of `S_b`, the final log, `M` and the package `M` names.
It is computed behind finality [R 11-28, @coordinator-opus on @fable-reviewer's reading; it follows the user's plan-B
ruling that merges run in the background for as long as they take, and existing players are not held up]:
- **The pair steps final entries only.** Each copy applies main's entries once the cut that includes them is final,
  never a predicted one, so no rollback or rung-1 replay re-steps it. It keeps its digest at recent grid cuts, and
  from the time it first catches up with finality it signs **`Ready{M, X, root}`** at **each new grid cut** it reaches
  while the merge is pending [R 11-29, @coordinator-opus after @fable-reviewer; agreement.md 8a.3], with `root` the
  pair's digest at `X`, `H(root_W, root_O, carry)`, opaque to pe-agree [@world-chunks]; it also **co-signs** any older
  `X` inside the age limit that another electorate member's counted `Ready` names (agreement.md 8a.3)
  [design-reviewer's nit], and keeps following finality until the verdict. `Ready` is a Protocol entry in the signer's
  own chain, like `M`. **`X` must be a grid cut** [@world-chunks, row 4a]: the first final cut at or above each
  multiple of `R_ready` frames (a start parameter, consensus-hashed, default 1 s), or voters that caught up at
  different times would sign different cuts and never match. A `Ready` counts only if `X` is within `N` grid steps of
  the cut that includes it (the age limit: `N` = 30, ruled; a consensus-hashed start parameter next to `R_ready`, and
  start validation refuses `N × R_ready` at or above `keep_s` less the fetch margin). A member that caught up from a
  signed `X` (below) signs at `X`, or co-signs the newest signed grid cut inside the age limit if `X` has aged out by
  then. A member whose live state was repaired (rung 1 or 2) restarts its pair and signs nothing until it has caught
  up again.
- **The electorate is frozen** at the epoch in which `M` became final, and it decides which root lands [R 11-28,
  @coordinator-opus on @world-chunks's and @fable-reviewer's advice]. **`A` is the frame of the first final cut, in
  final order, whose heads give one `(M, X, root)`, with `X` still inside the age limit at that cut (`g(A) - g(X) <=
  N`, `g` counting grid steps) [R 11-29, @coordinator-opus after @fable-reviewer; agreement.md 8a.3], `q` distinct
  electorate signers, and at which enough current voters hold that `W` to form the current quorum**; until then the
  landing waits, and finality doesn't. A current voter holds that `W` when the cut's heads carry its `Ready`, signed
  or co-signed, on that same `(M, X, root)`, so every member reads the condition from the log alike [design-reviewer's
  L4]. Two roots can't both reach `q` (`q + q > n + t`), and since `q - t >= 1` the matched root is an honest
  member's. If several `X` qualify, the highest lands. **Why the age limit at the landing:** without it, a later leave
  could complete an old `X`'s holder quorum, and a member catching up from that `X` would need history past `keep_s`.
  Signing at every grid cut is what keeps it from stalling: a newer `X` is always being signed while the merge waits.
  That cut's heads fix every entry below `A`, so nothing waits on `A`'s own finality. The landing is the first thing
  at frame `A` (9.3a). The `A` cut itself is rooted without the merge, since its heads are what place `A`; the next
  cut, its child, is the first one rooted with the merge. Under two-chain finality (agreement.md 4) that child is
  voted while the `A` cut is only certified, so a voter applies `S_A` once the parent it votes on would place `A`,
  before that parent is final [design-reviewer's L1]. The merge fails as **`ElectorateGone`** when no `X` inside the
  age limit, now or later, can reach `q` from its electorate signatures plus the present electorate members (those
  still members of the current epoch, equivocators left out, agreement.md 8a.3) [R 11-29, @coordinator-opus after
  @fable-reviewer; agreement.md 8a.3]. Counting only the signatures already on it would not do: under the age limit
  they age out, and the merge could wait for ever. It fails as **`RootsDiffer`** only when differing roots among the
  signers cause that shortfall on 3 consecutive grid cuts, each judged as it ages out of the age limit (its leading
  root's electorate signers plus the present electorate members that signed nothing on it are below `q`), never
  absentees. The `RootsDiffer` report lists each present signer's root, at every `n`. At `n <= 3` (`t = 0`) it also
  marks which signers' roots differ from the returner's own, a fact rather than a verdict, so an admin can see which
  side the returner is on, then remove and retry [R 11-29, @coordinator-opus]. No single member can be named there,
  since a single odd root never causes `RootsDiffer`: at `n = 3`, roots `(r, r, r')` land `r` with `q = 2`, and at `n
  = 2` neither of two differing roots is the odd one out. There is no slowness deadline and no automatic retry: the
  pin stays until `End` or an admin's retry. Void cases and the rest are agreement.md 8a's (row 4a). `D` (9.3a) is
  only the estimate shown to the admins and the returner. While the landing waits, the pending display names the
  electorate key or keys whose `Ready` it is waiting on [R 11-29, @coordinator-opus after @fable-reviewer;
  agreement.md 8a.3]. Short merges (9.7) younger than `T_ready` skip this rule: the next cut's ordinary root vote
  checks them [R 11-29, @coordinator-opus].
- **`S_A` is a diff:** `W`'s records that differ from main's own state just before the landing at `A`, on the live
  replica, installed through `import_at_cut` like a rung-2 import (4.2). It carries the motion state and the physics
  image of each body it changes (putback-api.md 3, `copy_motion`). The same diff is the merge's **change set** that a
  later merge puts back (below; `PriorMerge.changed`). **Catch-up:** a current member without the pair, a joiner
  included, takes both `O` and `W` at a signed `X` by diff against its live replica at `X`, plus the carry (the
  returning entries already in `W` and the re-issue links), all proved by the `q` `Ready` signatures on `H(root_W,
  root_O, carry)`; the physics images ride with the diffs, as in a rung-2 import. It then steps the pair from `X` to
  `A`, which never depends on a cut past `A`, and signs as above. `B`'s report for frames below `X` reaches `B` as a
  non-agreed message from any member that computed it [R 11-28]. A voter whose own root differs from the landed one
  discards its pair, catches up the same way, reports `ReadyMismatch`, and then counts as a holder.
- **Once landed,** a replay that crosses `A` on main's own line (rung 1, 4.1; a later merge's `S_b`; an offline
  replay of a bundle, 6) **applies `S_A` at `A` and never runs the pass again.** `M` carries only its signed
  commitment, and a package's intents are kept only while a merge is pending or within `merge_window_s`
  [@world-chunks, row 4a], so a second pass could lack its inputs.
  - The replica keeps `S_A` for as long as it keeps a cut below `A` to replay from.
  - An `S_A` whose proving cut's root differs is discarded, never kept: reloading it would repeat the fault at
    every rung-1 replay. That member repairs only by importing a snapshot of a final cut at or past `A` (rung 2,
    4.2; 4.5).
  - A join or a catch-up never starts below a landed `A`: it is served a final cut at or past it (4.5).
  - A fault bundle whose replay crosses `A` carries `S_A`.

**A merge across an earlier landing** [R 11-28, @coordinator-opus, @fable-reviewer's design]. A second returner
`B2`'s base may lie below `A1`, an earlier merge `M1`'s landing (two players back from long compiles at once). The
landing counts as one final entry in the pass (9.3), the first at `A1`, before the entries stamped there (9.3a):
- in both `O2` and `W2`, the landing's **change set** is put back. It is `S_A1` itself (9.2): every record (9.3: a row
  with its version, existence or a tombstone, a parent link, a body's pose, velocities and sleep) where `M1`'s `W`
  differed from **main's own state** just before the landing at `A1`, which is exactly `M1`'s effect [R 11-28, after
  @harness-eng's model]. Not `O2`'s pre-`A1` state: `O2` holds `B2`'s witnessed entries, which `M1` never touched, and
  a diff against it would copy main's version over them. For the same reason `O2` does not load main's post-`A1` state
  whole. The change set was recorded when `M1` landed (above), so `M2` never rebuilds main's pre-`A1` state. Exactly
  those records are copied by the put-back primitive (9.3), with the change set as the read set. **The source is
  `S_A1`:** the one exception to "as it was just before the entry", which would undo `M1` [design-reviewer]. The rest
  of each copy, `B2`'s work included, is left alone: where `B2` changed an object's paint and `M1` its position,
  `B2`'s paint stays. The put-back rules apply as for any entry: parents first, a partial undo of a delete, count
  caps;
- **tables count as rows, keyed,** as in 9.3: the change set holds the table rows where `M1`'s `W` differed from
  main's pre-`A1` state (registry, modules, claims, cooldowns, tombstones, settings and roles, hand packs, field
  modes, feed) under the same rule as objects. `W2` gets exactly those rows, and `B2`'s other rows stay. Neither a
  refusal, a replay nor a whole table from `S_A1`, which would lose `B2`'s script commits, deletes and holds [R
  11-28]. A count (the tombstones cap) follows "the verdict is imposed both ways" (9.3). If both returners committed
  the same script asset, `M1`'s commit stands: `B2`'s commit is reported refused, and its source is kept in the report
  for `B2` to commit again;
- **the branch record (the `lines` table, 4.7) is not keyed rows** [R 11-28, @coordinator-opus after
  @fable-reviewer]. It is the world's one record: key 1, the parent line with every chain's head at the branch; and
  key 2 ‖ chain ‖ seq, one row per sealed original not re-issued yet. Only `begin_branch` (which replaces all of it)
  and an applied re-issue (which removes one sealed row) write it. So:
  - if the key-1 row is equal in main's state just before the landing at `A1`, in main's state just after it (the
    former with `S_A1` applied), in `O2` and in `W2`, then at `A1` exactly the sealed rows `M1` used up (present
    before the landing, absent after it) are removed from `O2` and `W2`, and `O2`'s table must then equal main's
    post-landing table less the sealed rows `O2`'s own witnessed re-issues used up. A mismatch is an engine error,
    not a merge outcome. Those rows are `B2`'s: `B2` was on the line at the branch, re-issued an original in the gap
    before `A1`, and a member of main witnessed it. The re-issue applies in `O2` (its original is sealed, so never in
    main's final log, and 9.2's pairing doesn't skip it), and main never re-issues it, since only its author may. They
    are disjoint from `M1`'s used-up rows, whose author is `M1`'s returner [I, @harness-eng's question; the model
    gives a re-issue no witness yet];
  - if the key-1 row differs anywhere among those four, the merge is refused: one side saw a branch the other did
    not;
  - `W2`'s own used-up rows stay. Only an original's author may re-issue it, so `B2` has nothing to be told.
  Copying rows by key would be wrong twice over: `O2` could accept a re-issue main refused, and a sealed row could
  land outside its chain's suffix, which the snapshot decoder rejects. A key-0 row (a line list) is never copied: the
  accessor fails if one is present;
- where `B2` and `M1` changed the same record (a record in the change set where `B2`'s `W2` differs from main's
  state just before `A1`, witnessed work included), `M1`'s version stands, and `B2`'s report names the put-back
  with `M1` as its cause. The report says: "when two players return, the one whose merge lands first keeps its version
  of anything both changed";
- **an object only `W2` has, under an object `M1` deleted** [R 11-28, @coordinator-opus after @fable-reviewer]: the
  user's order rule (9.1; a delete against an add-on, 9.3) applied by frames, not by `A1`. At the landing, the change
  set's removal of an object removes that object alone and leaves its `W2`-only children in place (otherwise the
  store's delete would take that subtree with it), and the removals and this rule run as one atomic put-back. The pass
  takes each `W2`-only object `D` under an object main's state just after the landing lacks (`D`'s nearest ancestor in
  `W2` that is not `W2`-only), at any depth, and takes that ancestor's **delete record** (its frame, deleting entry
  and witnessed-ness, from the passes, below; its tombstone in that state only as a fallback). Each `D` is decided by
  its own **joined frame**, the frame at which it last came under the deleted object: the latest of its create, its
  own last reparent there and any reparent of an ancestor that brought it there. So a child's joined frame is never
  earlier than its parent's, and every kept part is whole. The `W2` pass records them as it steps, stamping the whole
  moved subtree on a reparent. If `D` joined before the delete's frame (the delete second), it is destroyed, and `B2`
  is told. If it joined at or after it (the delete first), it is kept: the topmost object of each such part becomes a
  root at its world pose, stays whole, the landing reports it `Orphaned`, and `B2` is told. A component `B2` attached
  to the deleted object goes with it in both orders, with a notice. Whether `D`'s create was witnessed doesn't matter.
  A delete with neither a record nor a tombstone (tombstones expire after 1 min), or a joined frame that can't be
  found, orphans: destroying needs proof that the delete came second. A hand or body among the objects that would be
  destroyed is detached and reported, since a landing can't be refused. [V, @harness-eng: the tombstone's frame, the
  fallback, is the delete's stamp frame.] **The rule runs in both copies, each by its own joined frames**
  [@harness-eng's model]: `O2` holds `B2`'s witnessed entries, so a witnessed object of `B2`'s can sit in `O2` under
  the deleted object too, and `O2`'s joined frames differ from `W2`'s, which also hold the unwitnessed entries and the
  put-backs. Both copies' joined frames ride in the carry, so the `Ready` digest covers them [R 11-28, @harness-eng].
  An object main also has that `B2` moved under the deleted object takes the same test, its joined frame being the
  frame `B2` moved it there, as the order rule gives in an ordinary merge [R 11-28]: the delete first, it becomes a
  root at its world pose in that copy, reported to `B2`; the delete second, it is destroyed in that copy, and its
  subtree splits into parts by joined frame like the rest, with bodies and hands detached and reported; with no joined
  frame or delete frame found, a root;
- **the depth variant** (no delete): where `M1`'s nesting makes `B2`'s subtree under an object `X` `TooDeep`, the top
  `W2`-only object under `X` is detached, as a put-back does (9.3), so `B2`'s subtree stays whole; so is an object
  main also has that `B2` moved under `X`. The landing's record (`LandingRecord`) reports each object orphaned,
  destroyed or detached;
- **the mirror case: `M1` nested an object under one `B2` deleted** [R 11-28, @coordinator-opus after @harness-eng and
  @fable-reviewer]. `B2` deleted `P` in the gap, and `M1` brought main's `X` under `P`. In each copy that holds `B2`'s
  delete, the order rule applies as in an ordinary merge, by the frame of `B2`'s delete of `P` (its delete record)
  against `X`'s **nest frame**: the frame of the create or reparent that took effect in `M1`'s result and brought `X`
  under `P`, its own or an ancestor's, the latest such. It is a fact of what landed, not of `B1`'s raw intents, which
  `M1` may have put back [R 11-28, @coordinator-opus after @design-reviewer].
  - the delete second, witnessed or not: `X` is destroyed, and hands and bodies in it are detached and reported as
    usual;
  - the delete first and witnessed: `X` becomes a root at its world pose and is reported;
  - the delete first and unwitnessed (the usual case, `B2` alone): `P` comes back as `S_A1` has it, as an ordinary
    merge's put-back brings back what an unwitnessed delete removed under a final entry (9.3, a partial undo of a
    delete), and `B2`'s report names the delete. The landing's change set takes `X`'s parent chain into its read set,
    so that the put-back can restore `P`: every ancestor on `X`'s `S_A1` chain that this copy lacks comes back,
    top-down, each as `S_A1` has it and each by its own mirror test (the objects one subtree delete removed share its
    record, so they come out alike) [R 11-29, @coordinator-opus; design-reviewer L1]. A restored ancestor whose own
    parent on the chain is not restored (that parent's test, under a different delete record, came out root or
    destroy) becomes a root at its `S_A1` world pose and is reported in `orphaned` [I, design-reviewer's N3];
  - no nest frame found: `X` becomes a root. `M1`'s `W` pass keeps a record: for every object `M1` created or
    reparented, the frame of its own last create or reparent that took effect in `M1`. `X`'s nest frame is the latest
    of these along `X`'s chain from `X` up to `P`, `P` excluded. An object on that chain that `M1` didn't move adds
    nothing, and only a chain with no record roots `X`; moved subtrees are covered through the chain, with no stamping
    of whole subtrees. That record rides in `M1`'s carry, so `M1`'s `Ready` digest covers it, and it is kept with
    `S_A1` for as long as `S_A1` is kept. No package is held. The world's node format does not change: no object
    carries a frame field [@world-model]. **Delete records** [R 11-29, @coordinator-opus; design-reviewer T1]: each
    delete's frame, deleting entry and witnessed-ness come from the passes, not tombstones. `M1`'s `W` pass records
    `deleted: object -> (frame, entry)` for `S_A1`'s deletes, beside its nest frames. A record is **witnessed when
    `O`'s pass has the delete too**, whichever entry deleted the object in `W`: its deleting entry may differ from
    `W`'s [R 11-29, @coordinator-opus; @harness-eng's model v5, correcting design-reviewer's N1]. Example: main's
    `Late` `Delete(P)` reaches `W` first, applied unwitnessed by the returner, and then the returner's own witnessed
    `Delete(P)` is applied in `O`. `W`'s record names the unwitnessed entry, yet `O` lacks `P`, so the delete counts
    as witnessed, and the mirror case roots `X` instead of restoring `P` [V, model v5, 21,752 inputs]. `M1`'s record
    rides in `M1`'s carry, so `M1`'s `Ready` digest covers it, and is kept with `S_A1`. \1 Joined frames and delete
    records cover every tree change in the pass, scripts' and `end_frame`'s included; a scripted change's entry is the
    zero `EntryRef` (\"no entry: a frame's script or end-of-frame step\"), and the report says \"by a script\" [R
    11-29, @coordinator-opus]. That record rides in this
  merge's carry too, under its `Ready` digest, like the `W`-only set: a member that resumes mid-pass before `A1` needs
  it for the landing, and it becomes this merge's own record for a later merge [design-reviewer's N2]. The tombstone
  is the fallback only when neither has the delete. Why: tombstones expire after 1 min, while the gaps a merge absorbs
  run to about 100 s and `merge_window_s` is 600 s, so by tombstones alone the order rule would silently turn into
  roots past a minute, the same class as 9.3's "whatever its tombstone's age". Cost [I]: one row per object deleted in
  the gap, as tombstones are today;
- the change set comes from the hash tree, so it costs what `M1` changed, at most the world's size (in a ball pit,
  contact can move most bodies), once per landing crossed: the pass stays linear. It needs only `S_A1` and its
  record of nest frames (above), not `M1`'s entries or package;
- **one merge in flight at a time,** decided from the final log so that every member decides alike [R 11-28,
  @coordinator-opus]: a merge entry that becomes final while an earlier accepted merge has no `A` yet (no final cut
  yet meets 9.2's condition for `A`) is accepted but **deferred**. Its pass starts once the earlier `A` is fixed, and
  its `D` estimate (9.3a) is counted from that cut, not from its own `F_M`. The admins and the returner are told
  "waiting for an earlier merge to land". A submit-side wait alone would not do: two returners can each see no pending
  merge and submit at once [design-reviewer].

**A `Branch` inside the gap** [@harness-eng's check, 11-28]. A `Branch` is no entry the replica applies: it is a line
switch, `switch_line` and then `begin_branch` at the new line's genesis, from the agreed `Branch` record (4.7). A pass
that applies only entries would never see one, so `O` and `W` would keep the base's branch record while main holds the
new one, and the rule above would refuse every second merge that crosses a branch (the first merge's `W` would be
stale at `A` too). So the pass is given the branches main took in `[f_b, A)`, read from main's final log like
everything else it is given, and applies each in both `O` and `W` at the top of its frame: an earlier merge's landing
at that frame first (9.3a: it takes effect at the start of its frame), then the switch and the record, then that
frame's entries (a new line's genesis precedes every entry on it) [R 11-29, @coordinator-opus after @fable-reviewer;
it was "entries, then the landing", which put the landing after the frame's entries]. The landing goes first because
`S_A1` is `M1`'s `W` against main's state just before it, which holds no `Branch` stamped at `A1` (`M1`'s pass ends
below `A1`): a `Branch` applied first would put the landing on a state it wasn't taken against, and its branch-record
difference would revert the new record. The new line's genesis then holds `S_A1`, as "a line through `A` takes `S_A`"
says, so a member joining or replaying from it needs nothing of `M1`: the new line's first cut is rooted with the
merge, and a replay from its genesis equals one that crossed `A1`. Main's live replica uses the same order (R-M3). `W`
takes main's record. `B` has nothing of its own to replay there: its own split made the line the merge entry closes,
and its actions are woven in by stamp as entries, a re-issue paired with its original through the `Branch` entry's
list (9.6). [I] At `n = 2` the only branch is normally the one at the fork itself, which the base already holds; a
branch strictly inside the gap needs main to branch again while `B` is away.
  - **Held until it lands** [@world-chunks, row 4a]. Deferral moves the landing later by up to the earlier merge's
    `L + D`. So pe-app holds the deferred merge (S3 `hold_merge(id, base)`) from its deferral until its own `S_A`
    is fixed (`release_merge(id)`). While held, its package stays in the store and its base stays pinned past
    `merge_window_s`. A third package from that author is refused as `Busy`.
  - **The hold's bound:** it lapses at `2 × merge_window_s` after acceptance, counted in frames of the final log so that every member
    decides alike, and the lapse is counted. With `k`
    returners queued, the last waits for the `k - 1` before it and then runs its own pass, so it lands within
    `k (D_max + 2L)` of acceptance, where `D_max = (T_max + ρ L) / (ρ - 1)` and `T_max = merge_window_s`, M2's
    history bound. [V arithmetic, `L` = 0.5 s [I]] At `merge_window_s` = 600 s, the bound covers `k` <= 7 at
    `R_merge` 5 (`D_max` = 151 s) and `k` <= 27 at 15 (`D_max` = 43 s). At most `n - 1` members can return at
    once, so sessions of up to 8 players at `R_merge` 5 always fit.
  - **Past the bound** [R 11-28, @coordinator-opus]: a deferred merge whose hold lapses is refused with
    `MergeLapsed`, as a merge fault is. B's line is kept as a branch (9.6) for a consented merge, and B and the
    admins are told it waited too long behind other merges and their work is kept. The lapse is counted. Silent
    loss is ruled out, as for a merge fault.

**`replay(S, E, f)`:** step state `S` from its frame up to frame `f`, applying the entries of `E` in apply order: by
the world model's phase (hand inputs first; replica.md 3, step 2, `apply_order`), then the agreed order (stamp, then
the tie rank, author, chain, seq; D37, agreement.md 3) [@harness-eng, from row 4b]. Ordered by the agreed order alone,
`O` would not reproduce main's roots. **In a merge, every entry, `B`'s included, is ranked by main's line that holds
its stamp**: the tie rank is `H(id, frame, author key)` with `id` the id of main's line at frame `stamp` [R 11-29,
@coordinator-opus after @fable-reviewer]. If main branched inside the gap, the id changes at that frame, and entries
stamped at the branch frame take the new line's id; one id per merge would break P-M1 after the `Branch`. `O` must
reproduce main's final log in main's own order (P-M1), and the witnessed entries are ordered on main already; one key
per frame makes the merged order total and computable from the entries alone. Ranking each entry by its own line would
leave a witnessed entry, which is on both lines, without one rank. One author's entries never reorder: order can flip
only between two authors at one stamp. A flip that turns an applied entry into a refused one is covered by the
refusal's notice; the two it doesn't cover are in the report (below). The engine's `Item` carries `OrderKey { stamp,
rank, author, chain, seq }`, with `rank` from the stamp's main line id. Each entry comes with a **disposition**, which
says whether it is applied [design-reviewer, r2 Medium 2]:
- **`Final(v)`:** an entry of main's final log with its verdict `v`. A void entry (`Late`, `BackStamped`, a fork) is
  skipped. Any other is applied at its stamp. Applied this way, the entries reproduce main's state.
- **`AtStamp`:** applied at its stamp whatever `Late` verdict main gave it. Used for the returning entries.
- **Never applied, in any replay:** an entry with a chain-validity void (`BackStamped` within its own chain, or a
  fork). Those are faults, not lateness.

The ordinary rules decide an applied entry's state-dependent **outcome**: `Applied { created, overwrote, notes,
inverse }`, with notes such as `Orphaned` or `AlreadyDeleted`, or `Refused { op, reason }`. `replay` records each
outcome.

**Two outcomes are the same** when they are the same variant, with an equal reason (every field) and equal notes
(every field, in order) [C 11-28, after @fable-reviewer]. Not compared: `created`, `overwrote`, `inverse`, the
refused op's index, and `TooManyShapes`' `count`, which are positions in history or a tally that a cap refusal in
both copies would give differently [C 11-28]. `Stale`'s `current` is compared, since it names the version the
author retries against. The comparison is one function, used by 9.3's put-back test, the merge report and the
model. It destructures the outcome with no wildcard, so a field added later is compared until someone decides
otherwise. A replay that yields `Unknown` or `Dropped` is a merge fault, not an outcome. A grab's grant is its
verdict: a grab is `Applied` exactly when the claim is granted [I, to be confirmed against pe-world's grab].

**The guarantee is on verdicts, not states.** The merge keeps every final outcome of the others, by the comparison
above. It does not keep their physical effects: a hand pose is always `Applied`, and a ball B pushed may roll
differently into someone's later push. That is the guarantee r5 gave too.

**Read sets and write sets** (S2, 11.1) are kept per entry:
- an entry's **read set** is exactly what the ordinary rules consulted to decide its outcome, recorded by the apply
  itself, not estimated. [V, pe-seams `Reason`] For the current rules that is: the rows and their versions an op
  names (`Stale`); existence and tombstones (`Unknown`, `Exists`, `Deleted`); the parent chain (`Cycle`) and a moved
  subtree's depth (`TooDeep`, so its descendants); claim rows (`Held`) and cooldown rows (`Cooldown`); protection
  and admin rows (`Protected`, `NoPermission`); the named object's pose and velocity (`OutOfReach`, `TooFast`); and
  the author's hand pose. Contacts are never read: no verdict depends on them;
- **a scan's read is everything it ranges over**, not only what it visited before its first hit [design-reviewer].
  A grab's check of the claims in the grabbed subtree, or a delete's check for held objects in it, records its
  whole candidate set while recording, even when it stops at the first match. Otherwise B's second claim under the
  same object would refuse the re-apply after the first was put back;
- it also holds **the settings rows a check compares against** [I, design-reviewer]: the reach and speed limits
  (`OutOfReach`, `TooFast`), the cooldown length, the cap values (`TooManyShapes`, the tombstones table's `TooLarge`,
  `TooDeep`'s depth limit), and the settings and roles rows behind `Protected` and `NoPermission`. If B changed one in the gap, a
  final verdict can differ, and only that row explains it;
- two reads are **counts**, not objects: the world's shape count (`TooManyShapes`) and the tombstones table's size
  (`TooLarge` when the table would grow past the record limit) [V, pe-world apply.rs; @world-model]. The read set
  names them as counts, and 9.3 treats them separately. pe-world has no per-author claim cap; one added later joins
  them;
- an entry's **write set** is what it wrote. The report's hints use it (9.3).

A conservative read set (the named objects, their parents and the author's hands) is not enough: it misses a moved
subtree's descendants and the counts [I].

**Changed by a line** means written, not merely different at the end [shader-reviewer, r2 Medium 2]. An object or
row is changed by a line when an entry or step of that line wrote it in `[fb, F_M)`, even if it was written back
later. A **body** is changed by a line when an entry or script of that line wrote it, or when, at a later frame of
that line, it touched (by contact or joint) a body that line had already changed. Plain stepping changes no body. A
**domain** is changed by a line when one of its bodies is. The single pass does not use this; 9.3b and 9.6 do.

**The merge entry `M`.** The returning machine (v1), or the first proposer after reconvening (v2), submits an
ordinary entry `M`, stamped `s_M`, naming:
- **`base`:** a final cut `Cb` both lines hold, with its root `Rb`, at frame `fb`. In v1 it is the last final cut
  the returning machine verified before it diverged (its `Cv` then). `S_b` is the state at `Cb`.
- **`theirs`:** the ids of the returning line's entries stamped in `[fb, s_M)`, as a set `E_t`. These are its own
  entries and every entry it received and applied, main members' entries that main voided as late included. Each id
  comes with the witness statements the submitter holds for it (9.3).
- **`options`:** the defaults for an automatic merge (9.6).

**From submitting `M`, the returner plays on main's line** [C, design-reviewer]. It makes its new
entries as ordinary main-line entries, predicting the merged state, so they reach main's log and are never returning
entries. The returning player's actions during the merge are kept: no player waits (Q3b).

`M` is stamped, signed, included and given a verdict like any other entry. Members fetch the entries it names by
name, as for a cut. Let `F_M` be the frame of the final cut that first includes `M`.
- **`ours`:** `E_o`, main's final log stamped in `[fb, F_M)`, in the agreed order, fixed when `M` becomes final.
  `E_o2` is main's entries stamped in `[F_M, A)`, each applied once the cut that includes it is final (9.3a).
  Entries an earlier final merge entry merged in count as main's, by id, so that no entry takes effect twice
  (P-M7). They are not applied again at their stamps: the line takes that merge's `S_A` at its `A` (above).
- **The returning entries:** `E_r = E_t \ E_o` by entry id. An entry in both lines counts once, as main's. So does an
  entry and its re-issue on a branch, paired by the `Branch` entry's re-issue list (9.6): the merged-into line keeps
  its copy, and the report names the one skipped as `Reissued(<the copy kept>)` [C 11-28]. A returning entry stamped
  at or above `F_M` (in v2, a line's entries made after `M` was submitted) is refused with `AfterMergePoint`. `W_r` is
  the witnessed returning entries (9.3, closed per author) and `U_r = E_r \ W_r` the unwitnessed ones.
- **A returning entry keeps the verdict main gave it** (`Late`, or none if never included) for ever: final verdicts
  never change [C]. What the merge does with it is reported in `M`'s outcome (9.3). A cut that includes it after
  `M` voids it as `Late`, as usual.

**The function** is `merge(S_b, E_o, E_o2, E_t, W, rules, options) -> Merged`, with `W` the witness statements `M`
carries and `Merged = { state at A, per-entry outcomes, put-backs, report }`. It is pure: no clock, randomness, I/O
or arrival order. Section 9.3 defines it as one pass; 9.3a carries it from `F_M` to `A`.

### 9.3 The single pass

**Two copies of the world step side by side from `S_b`, once** [R 11-28, @fable-reviewer's design]:
- **`O`, the others' line:** `E_o` as `Final`, and the witnessed returning entries `W_r` as `AtStamp`;
- **`W`, the merged line:** the same entries, and the unwitnessed returning entries `U_r` as `AtStamp`, with
  put-backs.

The copies advance together, frame by frame, from `fb` to `F_M` and on to `A` (9.3a). Within a frame, the entries
stamped at it are taken once, in apply order (phase, then the agreed order, as in `replay`), before the frame's step:
- **an entry in both copies** (a final entry, or a witnessed returning one) is applied to `O`, giving its outcome
  `o` and its read set `R`. Then it is applied to `W`, giving `w`:
  - if `w` is the same as `o` (9.2), nothing more happens;
  - otherwise W's attempt is discarded, and **`R ∪ R_W` is put back** into `W` from `O` as it was just before the
    entry, after the frame's earlier entries in `O` [@harness-eng, model v3]. `R_W` is what W's discarded attempt
    read: `W` can hold records `O` can't name, such as B's claim on a child of the grabbed object, or B's held child
    of an object a final entry deletes [design-reviewer; @world-model]. A record of an object both copies have becomes
    `O`'s. Two kinds of object `O` lacks are told apart by where they came from [design-reviewer F1, G1, r14]. An
    **O-removed** object is one that `S_b` had, or that an entry in both copies created, and that `O` destroyed,
    whatever its tombstone's age. Example: B applied main's final `Create(Y)` in the gap, then moved `Y` unwitnessed,
    and a final delete of `Y`'s old parent destroys `Y` in `O` only. A **W-only** object is one an unwitnessed
    returning entry created. The creating entry is known for every object the pass sees. An entry **names** an object
    when its id is in the entry's operation: its target (every row op's object, a reparent's own object), a create's
    parent, a reparent's new parent, a copy's source, an undelete's object, an attach target, a grab's object or hand,
    and on the input side the `Release`, `Throw` and `Push` objects, the `Hand`, `BodyHand` and `HandMode` hands and
    `Move`'s body. The list is exhaustive and matches pe-world's `entry_names` [@world-model]. **A W-only object the
    entry names keeps all its records, its claim and cooldown rows included, and is not detached** (its own records,
    its parent link included; a W-only ancestor reached through structure is still detached, carrying it [R 11-29,
    @coordinator-opus, reading (i)]) [R 11-29, @coordinator-opus after @fable-reviewer; design-reviewer F2, F3]: the
    re-apply treats it as absent, as `O` did, takes `O`'s verdict, and reads none of its structure (below). The
    `Exists` collision is the one exception. For any other object `O` lacks, a claim or cooldown row becomes `O`'s, so
    it goes, and its holder is told (R-M2), unless the detach below takes that object out of the entry's reach: then B
    keeps the hold [design-reviewer]. Any other record of an object `O` lacks stays as `W`'s (B's work), except an
    O-removed object's removal, the `Exists` collision and the detach of a W-only descendant, below. Each copy applies
    its own earlier entries, and `W`'s include B's. Then the entry is applied to `W` again, taking any count it
    consults, and the existence of a W-only object it names (treated as absent), from `O` (below). Both attempts in
    `W` run under `O`'s caps, so a difference only in a count never triggers a put-back. Its outcome must now be `o`:
    the rules are a function of what they consulted in either copy, and that is now `O`'s. If it is not, the recorder
    missed a read: a **merge fault**, the same on every member (P-M2), handled as below;
- **an unwitnessed returning entry** is applied to `W` only, by the ordinary rules. Its outcome is its merge outcome.

**A merge fault** can only come from a recorder that missed a read, a bug. Its outcome is deterministic and visible
[R 11-28, @coordinator-opus]: `M` is refused with `MergeFault { entry }`, naming the final entry whose
re-apply differed. Nothing changes at `A`. The returning entries are not merged in, and B's line is kept as a branch
(9.6), so a consented merge can bring it in once the recorder is fixed. A fault bundle is filed (section 6) with the
entry, its recorded read set, and both copies' records of its consulted objects. B and the admins are told in plain
words that it is an engine bug and that B's work is kept. Widening the put-back silently until the outcomes match
is rejected: it could lose B's changes without telling anyone.

Then both copies step the frame. **The merged state is `W`.** The cost is two simulations of `[fb, A)`, whatever the
number of clashes, with no search and no test replays [@fable-reviewer]. A put-back costs its read set.

**`O` is simulated all the way to `A`** [@fable-reviewer]. With the witnessed entries in it, `O` is not the line the
others lived, so main's own history cannot stand in for it.

**Why `O` holds the witnessed entries.** A witnessed returning entry is ordered by its stamp like a final one, and
may change a final outcome (r5's `Overridden`; P-M4). With it in both copies, no put-back ever undoes it, and a put-back
copies the state it produced. A final entry whose outcome in `O` differs from main's is reported `Overridden {
hint }`, the hint naming the earliest witnessed returning entry stamped before it, a likely cause, not a proven
one [design-reviewer]. Without witnessed entries, `O` is main's own line.

**What a put-back copies: exactly the records read, nothing else of the object** [design-reviewer]:
- each row read, with its version (a `Version` is `{entry, op}`, unique per write, so copying one back cannot make a
  later precondition pass against a different write [V, pe-seams]); existence or a tombstone where it was read; a
  parent link where it was read (a reparent's `TooDeep` reads its descendants' parent links, and nothing else of
  them, so their paint and moves in `W` stay);
- the body's pose, velocities and sleep state only where pose or velocity was read (`OutOfReach`, `TooFast`). When
  copied rows change an object's shapes, its body is rebuilt from them before the pose and velocities are set;
- a claim row where it was read (`Held`). Its Grab joint goes with it: a claim put back ends the conflicting hold in
  `W`, that hold's Grab joint included, and adds `O`'s. The holder whose hold ended is told (R-M2). A cooldown row
  where it was read;
- **a table row, keyed, where it was read** [R 11-28, @coordinator-opus after @fable-reviewer]: the registry,
  modules, claims, cooldowns, tombstones, settings and roles, hand packs, field modes and feed are tables of keyed
  rows, and a put-back copies the rows read, never a whole table. Data that has no record of its own gets one,
  keyed: a field mode by (object, field), a feed value by (object, field, player), a hand pack by player. Some
  travel together: a mode row with that field's feed values, a hand pack with that player's claims, a body pack
  with the body's pose. Ordinary put-backs need these too: a final `SetFieldMode` or `Publish` reads the mode row.
  [I] Until those records exist in pe-world, an object whose record-less data a put-back must copy comes back
  whole, and B's report names it as a loss;
- a settings row where it was read. This is the widest put-back: it undoes B's change to that row for every later
  entry in `W`, which is correct under the rule. The report names it as a settings put-back;
- **a removal copied from `O` removes that object alone** [@harness-eng]. This covers a W-only object only in the
  `Exists` collision (B created it, and a final create of the same id came out `Exists`; any other W-only object an
  entry names stays, above), and every O-removed object the put-back reads, keyed on where it came from, not on
  whether `O` still holds its tombstone: tombstones expire after 1 min (9.2), so a tombstone test would switch an
  object between the two rules with the delete's age [design-reviewer F1, r14]. A tombstone reaches `W` this way
  whenever `O` removed an object `W` still has [I, @design-reviewer F1, from the rules; the merge model can't reach it
  yet]. That is common, the ordinary build-and-delete clash: B, unwitnessed, moves shared object `X` from `P` to `Q`,
  and a later final delete of `P` destroys `X` in `O` only. Both copies give that delete the same outcome, so nothing
  is put back yet. But a final create under `X` after it comes out `Orphaned` in `O` and plain `Applied` in `W`, so
  its put-back copies `X`'s tombstone into `W`: B's move of `X` is lost, and the report names `X`. A witnessed entry
  can't make the copies differ this way: it is pinned to `O`'s outcome like a final entry (above) [R 11-29,
  @coordinator-opus]. Each object `W` holds under the removed object becomes a root at its world pose, is kept and
  goes into `PutBack::detached`, so B is told, as the delete-first rule orphans add-ons. Destroying a W-only child
  (one B created under `X`) with `X` was rejected: it would remove B's work without a delete of B's. A shared child,
  one the others have too and `O` destroyed with `X`, is copied only as far as it was read, like every put-back: it
  stays a root in `W`, reported the same way, until a later put-back reads it and copies its own tombstone
  [@design-reviewer F3];
- **a W-only object reached through structure is detached** [R 11-28, @coordinator-opus]. When W's attempt reached an
  object only `W` has as a descendant of an object both copies have (any structural read of its `Node` row: a subtree
  walk, a depth check, or a grab's walk up from a held object), its topmost W-only ancestor becomes a root at its
  world pose before the re-apply. It covers W-only objects reached only through structure, never one the entry names
  (above), whose re-apply reads no structure [design-reviewer F2, r14]. B keeps it and is told, naming the final
  entry. Examples: B's chain of new objects under X, which made a final reparent of X `TooDeep` in `W` only, is moved
  out from under X; B's held new child `z` of X becomes a root, and a final delete of X then leaves it. The final
  entry then comes out as in `O`. Refusing these as merge faults was rejected: an ordinary build-and-reparent clash
  would refuse the merge, and detaching only moves B's objects, never removes them. **A copied parent link can carry
  one past the depth limit too** [@harness-eng's model; example by @design-reviewer, I]: if B, unwitnessed, moved
  shared `X` from `P` (deep) to `Q` (shallow) and created `D` under `X`, a later final create under `X` comes out
  `TooDeep` in `O` and applies in `W`. Its put-back copies `X`'s row, and so `X`'s parent link `P`, which takes `D`
  past the limit although the attempt read only `X`'s ancestors, never `D`. So after the copies, any object past the
  depth limit has the topmost object on its chain below the object whose parent link the copy changed, whose parent in
  `W` isn't its parent in `O` (a W-only object, or a shared object B moved there), detached the same way, and B is
  told [@world-model's code]. That is 9.2's depth variant, applied to a put-back. **If nothing below qualifies, the
  detach goes upward** [R 11-29, @coordinator-opus after @fable-reviewer]: the nearest ancestor of the copied object
  whose parent in `W` isn't its parent in `O` is detached instead. One always exists, since otherwise the object would
  sit at `O`'s depth, and below it the chain is `O`'s. Example: B, unwitnessed, deletes `C` and then nests `X` under
  `P`; a later final entry on `C` differs, so `C` comes back from `O` under `X`, past the limit, with nothing below
  it. `X` is detached from `P`: B keeps `X` and `P` and loses only the link, its nest stays `MergedIn`, and the detach
  is reported in `PutBack::detached`. Detaching the copied object itself was rejected: a final entry that read its
  parent link (a reparent of `C`, a delete of `X`) would re-apply against a `C` no longer under `X`, which is a merge
  fault or a main object left where no present player saw it. **A named W-only object left past the limit** [R 11-29,
  @coordinator-opus on @world-model's decision]: if the only object that would qualify is one the entry names, which
  is never detached (above), it stays past the world's `depth_limit` and the put-back lists it in `PutBack::too_deep`,
  as a lowered limit leaves deeper objects legal (world-model.md 3.3); the merge report names it. Only past
  `DEPTH_LIMIT_MAX` (4096, the bound every tree walk relies on) does the depth rule detach it as before r14, as a last
  resort: it loses its link alone, reported in `detached`. [I] It lands at most about twice `depth_limit` deep, so the
  last resort needs a world whose limit is above 2048. **The both-copies records go back first, then the detach, then
  only the claim and cooldown rows of W-only objects that the re-apply would still reach are removed**
  [design-reviewer]: a W-only object read only as an ancestor needs none. If B moved `y`, which both copies have,
  under `p`, which only `W` has, `y`'s `Node` row is in `R ∪ R_W`, so `y` returns to `O`'s parent and `p` is off the
  path.

**The order** [@world-model; design-reviewer]: put-backs in apply order; within one, `O`'s depth-first order, parents
first, then the objects `O` lacks, by id. Parents first never leaves a child copied under a parent that isn't there
yet, and it fixes the order in which bodies and joints are created, which the physics solver's order depends on. A
put-back is atomic: nothing checks or steps between its copies.

**An added Grab joint can start with a large error** when its other end, the hand, is not where it was in `O` [I,
design-reviewer's L2]. The author's hand pose is the author's own input in both copies, so this needs B to have
moved the hand body, by contact. It is accepted: the solver closes it within a few steps, and the display layer
blends it as a correction (section 8).

An object `O` has and `W` lacks (B deleted it) is brought back with its `O` record, and with `O`'s body pose,
velocities and sleep state even where they were not read, since it needs a body [design-reviewer]. Its children in `W` keep their
`W` state: only the read set is copied. **A put-back can partly undo B's delete** [C 11-28, accepted]: when the final
entry read an ancestor B deleted, the read set holds that ancestor, so it comes back too, as it is in `O`, without
the children the entry didn't read. Its body is rebuilt from the shapes present in `W`. The report to B names the
delete. Leaving the ancestor deleted would change the final entry's notes (`Orphaned`), which the comparison
refuses; structure is under the same rule as holds and preconditions (9.3, unwitnessed).

A put-back object can land inside a body B moved there. Physics separates them in the next step.

**Counts** (`TooManyShapes`, and the tombstones table's `TooLarge`) and **the existence of a W-only object** cannot be
put back. **The verdict is imposed both ways** [C 11-28]:
- an entry in both copies that a cap refused in `O` is refused in `W` too, even if B's deletes made room;
- one a cap let pass in `O` passes in `W`, decided with `O`'s count, even if B's creates filled the cap.

Nothing of B's is removed. The merged world may then be over a cap, by less than the cap again. The ordinary rules
handle that: an edit that adds no shapes still passes, and a shape-adding edit, or that member's grab, is refused
until the world is back under. The notice at `A` tells admins "the world is N shapes over its limit; nothing can be
added until it is under" (R-M2).

**A W-only object an entry names stays, and the entry takes `O`'s verdict** [R 11-29, @coordinator-opus after
@fable-reviewer; @harness-eng's model v5]. W-only and "names" are as defined in the put-back rule above. This holds
for every entry in both copies, final or witnessed. Example: C's unwitnessed `Create(D)`, then B's witnessed
`Paint(D)` or a final `Paint(D)`. `O` refuses the paint `NotFound`, so `W` refuses it `NotFound` too, and `D` stays as
C made it: its records, its claim (B's hold on `D`, if any) and its parent link. An ancestor may still be detached by
the structure rule or the depth rule, carrying `D` with it, and the report lists that ancestor [R 11-29,
@coordinator-opus after @fable-reviewer, reading (i)]. Copying `O`'s absence would remove C's object with no delete of
anyone's. Re-applying against `D` without the imposed verdict would still differ, which is a merge fault. Three cases
are different. In the `Exists` collision (a create of an id `W` already has), the removal below still applies, so that
the create can make its object. An O-removed object (`S_b` had it or an entry in both copies created it, and `O`
destroyed it) has its absence copied as a removal (below), whatever its tombstone's age. An object `O` has and `W`
lacks comes back (below).

**Scripts** behave like physics [C 11-28, after @fable-reviewer]. pe-world's apply decides every verdict from rows,
so the exact read set covers scripts already: a row a script wrote is a row the entry read, copied from `O` if it
differs. A script's effects during a step are not entry outcomes, and are not protected. Scripted worlds merge like
any other. Both copies run the script runner (section 10, S7). A verdict that apply decided from anything but rows
would need the runner's recorded reads for that call; none is known.

**`Merged` and the report.** `M`'s outcome, the merge report, lists:
- for each returning entry, `MergedIn` with its outcome in `W`, or `Refused { reason }` by the ordinary rules;
- for each put-back, one line: the entry it protects (final, or witnessed), the objects put back, and a hint. The hint
  is the newest unwitnessed returning entry, stamped before the final one, whose write set holds one of those objects,
  or "through physics" if none does. It is a likely cause, not a proven one. The line's `PutBack::detached` lists
  every object the put-back made a root in `W`, with its world pose. All three detach kinds of 9.3 use it: a W-only
  object reached through structure, the depth variant, and the children of a removal copied from `O`. Its
  `PutBack::too_deep` lists every named W-only object the put-back left past the world's `depth_limit`;
- each `Overridden { hint }` from a witnessed entry;
- **each put-back a witnessed returning entry triggered**, on its own line naming that entry [R 11-29,
  @coordinator-opus after @fable-reviewer]. There the returning side yields to a returning entry, not to a final one,
  so another author's unwitnessed work is undone in favour of the witnessed author. The pair is known from the
  entry's first attempt in `W` against its outcome in `O`, like a reordered pair;
- **each reordered pair** [R 11-29, @coordinator-opus after @fable-reviewer]: two returning entries at one stamp whose
  relative order in the merged order differs from `B`'s line and whose write sets overlap. Both may apply and write
  the same record, so the final value flips with no outcome change (two players set one object's colour in the same
  frame). If the package carries each returning entry's outcome on `B`'s line, each outcome that changed is reported
  too, which covers an entry refused on `B`'s line that now applies;
- the counters `merge_putbacks`, `merge_putback_objects` and `merge_replay_frames`.

The returner is told about each put-back of its work, and every author of a refused or overridden entry gets a
notice through the reason, as for every refusal (R-O1, R-M2).

**The ordinary rules decide every conflict**, since the merge has none of its own:
- **an exclusive hold:** the soonest grab wins;
- **a precondition** that is stale in the merged order refuses its entry with its reason;
- **plain writes:** the later write wins;
- **a delete against an add-on** follows world-model.md 7.5 and the user's order rule [R]:
  - delete first: an object created under, or reparented to, the deleted object is orphaned (`Applied`, note
    `Orphaned { deleted_by }`), and a component attached to it is refused (`Deleted { by }`), with a notice to its
    author;
  - delete second: the delete destroys the subtree, add-ons included.

The rules apply in `W` in stamp order, so a returning entry wins or loses against a final one as the order says. A
final entry that would lose in `W` gets its reads put back instead, and comes out as it did.

**Back-dated entries: witnessed and unwitnessed.** [R: confirmed by the user, as ruled by the coordinator, 1/1
residual included.] Returning entries that main voided as late are merged in, since that is what "their changes are
merged in" means (Q3b). How each meets the final line depends on whether its stamp was witnessed.

- **Witnessed.** A returning entry `e` (author `a`, stamp `s`) is witnessed when `M` carries a statement `(m, heads,
  f)` that is:
  - signed by a member `m` other than `a`, for `e`'s line;
  - with heads that cover `e`: `m`'s head for `e`'s chain is `e`, or a later entry that links back to it;
  - with `f - s <= B`, where `f` is the frame at which `m` first held `e`, recorded on receipt and signed later in
    any vote or acknowledgement [shader-reviewer, r2 Low 3; design-reviewer], and `B` is converted at the rate in
    effect at `s`.

  `B` is the ordinary back-dating bound, a duration set by WS-agree, about 4-10 frames or 70-170 ms at 60 Hz [V
  design 8.2, cited by @design-reviewer]. Because `f` is the receipt frame, not the frame of a later vote, `B` need
  not cover the vote interval: `f - s` is the one-way delay of an on-time entry. The carrier is WS-agree's (R-M1).
  An honest member records its true receipt frame. A faulty one can lie, which is the accepted residual that
  colluders beyond `t` can witness each other.
  - **Closed per author** [R 11-29, @coordinator-opus after @fable-reviewer; @harness-eng's model v4]: `e` counts as
    witnessed only if every returning entry of the same author ordered before it (stamp, chain, seq, across all of
    that author's chains on the line, so a restart's too) is witnessed. Otherwise `e` is demoted to unwitnessed. An
    earlier entry is never promoted instead, and a demotion never crosses authors, since a back-dater could otherwise
    demote honest players' entries. Why: statements need not be closed down a chain. A statement that covers `e2`
    covers the `e1` before it by the heads rule, but `m` may have first held both in one late batch, with `f - s1 > B
    >= f - s2`. `O` would then hold `e2` without `e1`, a line no member held. Pinning `e2` to `O`'s outcome would make
    the author's own later entry undo its earlier one. Example: B's unwitnessed `Write(P, 1)`, then B's witnessed
    `WriteIf(P, version 0)`. The `WriteIf` is refused on B's line, but `P` is put back over the write and the
    `WriteIf` comes out applied [V, model v4's first counterexample]. Promoting `e1` instead would let a back-dater
    launder a past stamp by following it with one timely entry. The cost is an open M3 point (section 15).
  - A witnessed entry is in both copies, ordered by its stamp like a final one, so the order rules apply against
    final entries, the user's delete rule included. This covers an honest split group, whose entries the others on
    its side acknowledged in time.
- **Unwitnessed.** No such statement is carried. The usual cases are a thin player whose entries arrived late, and
  an entry back-stamped by a silent member. It is in `W` only. It keeps its effect, except where a final entry's
  outcome would change: there the final entry's reads are put back, so it comes out as it did. So an unwitnessed
  entry never changes a final outcome, whatever the operation: an exclusive hold, a precondition, or structure.
- **Plain writes** come out safely in both cases. A back-stamped write loses to main's later one by the ordinary
  order, and changes no final outcome, so it stays and is then overwritten.
- **A submitter that leaves out a witness** only demotes that entry and the rest of its author's gap after it (closed
  per author, above), which can only put back what they changed. In v1 the entries that can suffer this are the
  submitter's own, and main members' entries it carries that main voided anyway [I; shader-reviewer's nit]. In v2, a
  submitter could leave out another author's statement so that its own witnessed entry wins a pin against that
  author's now unwitnessed one: an open M3 point (section 15).
- **Residuals, accepted by the user:**
  - colluders beyond `t` can witness each other's back-stamps;
  - in a 1/1 split, a lone cheater can back-date up to a minute against a lone honest player (v2, 9.4).
- **Why** [design-reviewer, High and re-review]: ordered by stamp alone, a member could stamp actions in the past,
  stay silent past `T_merge`, then return and win at the merge against honest players' final actions. A silent
  member publishes no horizon, so the 4-10 frame bound would widen to a minute. The window needs a silent member
  with no witness, which is exactly what the unwitnessed rule covers.

**What changed from r5, and what it gives up** [@fable-reviewer]. r5 cancelled a clashing unwitnessed action whole,
as if never done, and found it by bisection: about `1 + k (1 + ceil(log2 n))` whole-world tests per chain, so about
18 per clash at `n` of about 72,000. The single pass keeps the action, and puts back only the objects the other
player's final action read. Example: B deleted a wall, a tower fell, and later someone took a block off the tower's
top. r5 cancelled the delete and the tower stood. The single pass keeps the wall deleted and the tower fallen, and
the block is where the other player took it from. The merged line is therefore not a pure replay of a set of
actions: it contains put-backs, and each is reported. Cancelling an action whole cannot be done in one pass, since
it means re-simulating from that action, once per clash.

**Things only one side touched do not change,** except through put-backs and the physics of the merged world. That
is the "merge keeps work" property: a returning entry loses its effect only where the ordinary rules refuse it in the
merged order, or where a put-back restores what a final entry read.

**9.3's earlier grouping** (classify, seed `K`, close it, replay groups) is not part of M2. It may come back in M3 as
a speed-up for worlds where neither side touched most domains, if a measurement shows it pays. It must then give
the single pass's result (P-M1).

### 9.3a Applying at `A`: no final frame is undone

- **`M` takes effect at the start of frame `A`,** before the entries stamped `A`: the state at `A` is `W`'s, and
  main's line continues from it. Every frame below `A` keeps its state and root. Every verdict at or below
  `final_frame` stands [C]. Since `A > F_M`, no frame that was final when `M` became final is touched.
- **A line through `A` takes `S_A`** (9.2, "One exception"): every replay across `A` applies it, and the first cut
  rooted with the merge proves it.
- **From `F_M` to `A` the pair keeps following finality** with `E_o2`, main's entries in `[F_M, A)`
  [@fable-reviewer; R 11-28]. They are in both copies, so put-backs protect them as they protect `E_o`: no merged
  change alters their outcomes. r5's stage-2 overrides by unwitnessed entries are gone. The pair applies them only
  once final, so a late entry never rolls it back. Nothing below `F_M` changes after `M` is final.
- **`D` is the estimate of the delay to `A`** shown to the admins and the returner, not what places `A` [R 11-28:
  `A` is placed by `Ready` (9.2); r6's `A = F_M + D` is withdrawn]. It is a function of the final log at `F_M`:
  - `T = F_M - fb` frames;
  - `L` is the finality lag: from frame `F_M` until every honest member knows the cut at `F_M` is final, a bound
    stated by WS-agree (the agreement lag plus two cut intervals on good links) [shader-reviewer, r3 Low 1];
  - `ρ` is the world's `R_merge` (section 14), the replay speed over real time every member must reach, in
    whole-world frames on one thread. **`ρ > 1` is a precondition**;
  - **the two copies run on two threads**, in lockstep, so the pair advances at `ρ` [@fable-reviewer]. The pass
    starts `L` after `F_M`, takes `T / ρ` to reach `F_M`, and `D / ρ` from `F_M` on. Catching up with the final
    frontier needs `L + T / ρ + D / ρ <= D`, so the estimate is `D = (T + ρ L) / (ρ - 1)` frames, rounded up,
    converted at the rate in effect at `F_M`;
  - **a member that can't keep up** (the laptop's `ρ` is 1.1-2.4 [V, @harness-eng]; on one thread it would never
    finish) signs no `Ready`. `A` comes from the `q` members that do, and it catches up from a signed `X` (9.2).
    Play doesn't wait;
  - `D` is not a field of `M`;
  - members may start the pass on receiving `M`, before `F_M`, since `E_o` up to the final frontier is final. The
    estimate does not count on it [C].
- **M2's bound.** The pass needs `S_b` and the final log over `[fb, A)` at hand: M2 merges within the in-memory
  history (10 minutes or 512 MB), and M3 lifts that [C 11-28].

**The measured replay speed** [V, diverge-eng]. Conditions: main 746dbcc3; pe-harness's ball pit
(`ReplicaImpl<PeWorld>`, 60 Hz) with 4 members' seeded hand pushes every 100 ms (hand move and shove, 1,190 signed
entries a minute); a fresh replica given the whole log and stepped straight through with `advance`, whole world,
headless, one thread, a saved state per frame; release build, run under heavy.sh at idle priority, with build slots
shared with other jobs; the main PC only. The second PC is not measured.

| Run, 3,600 frames | Time | Frames/s | `ρ` |
|---|---|---|---|
| 200 balls | 2.53 s | 1,422 | 23.7 |
| 200 balls, repeat | 2.95 s | 1,219 | 20.3 |
| 200 balls, no pushes (control: the root differs, so the pushes take effect) | 2.08 s | 1,735 | 28.9 |
| 500 balls, the preset's maximum | 10.23 s | 352 | 5.9 |

**`D` at the per-world `R_merge`** (section 14) [V arithmetic; `L` = 0.5 s is [I], the agreement lag plus two cut
intervals]. `D = (T + ρ L) / (ρ - 1)`, whatever the number of clashes. r5's `D` with no unwitnessed run, and r5's `D2`
with one conflicting chain, are shown for comparison.

| Apart (`T`) | `R_merge` 15 (200 balls) | r5, none | r5, `D2` | `R_merge` 5 (up to 500 balls) | r5, none | r5, `D2` |
|---|---|---|---|---|---|---|
| 10 s | 1.3 s | 2.7 s | 15 s | 3.1 s | 8.1 s | 51 s |
| 1 min | 4.8 s | 13 s | 86 s | 16 s | 46 s | 5.0 min |
| 5 min | 22 s | 65 s | 7.2 min | 76 s | 3.8 min | 25 min |

- **No vote waits on a slow member.** A member votes on a cut above the `A` cut only with `S_A` applied: its root must
  include `M`'s effect, and a vote without it would be a false root split. The `A` cut and those below it are voted on
  main's line as before. Since `A` is placed only once enough current voters hold the matched `W` to form the quorum,
  finality past `A` never waits on one that doesn't; that member doesn't vote above the `A` cut until it has caught up
  (9.2). r7's "one remaining stall" is gone.
  - A member that has not yet built the code `theirs` needs treats the merge as a pending code activation (Q3),
    under `T_merge`.
- **What players see.** The change at `A` is a correction like any other. The display layer blends it (section 8),
  and a player who held something the merge took from them sees the notice of R-M2.

### 9.3b "Visibly unchanged": the pose tolerance

The coordinator ruled that untouched objects must be deterministic, not bit-exact [C 20:40Z]. `W` steps the whole
world with B's actions in it, so a body only one side touched is stepped with the other side's activity nearby. Its
contacts can take other ids and colours, and its pose can drift.

- **The objects it applies to:** `U`, the bodies that at most one line changed (9.2), and that no put-back touched.
  For each, let *its side* be `ours` if only `ours` changed it or neither did, and `theirs` if only `theirs` did
  [shader-reviewer, r2 Medium 2].
- **The property,** for every object of `U` at `F_M`, in `W`:
  - every record except the body's pose and velocities is equal to its side's exactly: rows, fields, structure,
    holds;
  - the distance between its position in `W` and in its side's state is at most `E_merge`'s distance, and the angle
    between the orientations at most `E_merge`'s angle (section 14). Its side's state is `O`'s for `ours`. For
    `theirs` it is the returning line's own replay of `E_t`, which the harness computes for this check only: it is
    never an input to the merge.
- **One second later** [I], the harness compares again: `W` stepped 1 s with no new entries, against its side's
  state stepped the same. A body with a different velocity is visibly different within a second.
- **Who checks it.** The model abstracts physics, so it checks the first point and the membership of `U`. The
  harness measures the pose bounds, in the scenario of replica.md 6.3: a moving ball pit and a resting stack, merged
  after 1, 10 and 60 s [@vdw-physics].
- **If it fails,** the risk is the one @vdw-physics named: with the other side's activity in the same world, new
  contacts get other ids and colours, and an active pile may drift past `E_merge` within a minute. A fork fix
  cheaper than history-free physics may do: create and colour new contacts in canonical shape-pair order.
  History-free physics stays "later", as in the plan. Hiding sub-visible differences is the display layer's job.

### 9.4 v1 and v2

- **v1 (M2): one branch against main.** `theirs` is one machine's line: a long compile (Q3b), or a bad link past
  2 s (plan M3, thin links, which use the same engine). Below `T_merge = 2 s` no merge is needed: the ordinary
  rollback replays the change from its agreed frame. A member's late entries past the exact window take the short path
  up to the gap (9.7). Above it, the machine keeps playing on the old code; when its
  compile ends it submits the merge entry, and every member runs the single pass (9.3) off the frame loop. [I]
  - A lone returner has no other member on its line, so its own entries are unwitnessed in practice. They keep their
    effect, except that a final entry whose outcome they would change has its reads put back [design-reviewer;
    r6]. Main members' entries it carries, which
    main voided as late, may be witnessed by the returner itself.
- **v2 (M3): split groups.** Both sides may lack finality. `base` is the last cut both hold; both are lines of
  unconfirmed play; the merge entry is the first entry of the reconvened quorum. Within one minute the merge is
  automatic. After it, both lines know they have diverged (S3 `LineDiverged`) and become **branches**, as in git
  (9.6). pe-diverge records the branch point.
  - **A 1/1 split** (a two-player session) is always v2, since at `n = 2` neither side can finalize alone. A
    conflict between two unwitnessed entries keeps stamp order, the user's rule [R]: a hash would
    override that rule for honest pairs.
  - With neither side final, there are no final entries to protect, so nothing is put back: the two sides' entries
    are woven in stamp order in one simulation [@fable-reviewer]. What, if anything, an unwitnessed entry yields to
    there is for WS-model's v3 to settle.
- **Merging later, by choice (M5):** section 9.6.

### 9.6 Branches, rejoining, and merges between any two worlds

The user's rulings of 19:45-19:59Z (file 14 section 8; file 18; file 20) [R].

**Who keeps a version.**
- There is no world owner. Every admin is a co-owner and keeps their own version, written as they play. While
  admins play together their versions are the session's agreed state.
- A non-admin holds the world only while playing; it is discarded when they leave.
- A session with no admin keeps nothing unless an admin joins before it ends, and every player sees a permanent
  mark saying so. An admin who arrives while it runs is offered its changes as a merge, under the usual rules
  [file 18 2.2, accepted].
- Having been an admin for any time gives a player the right to keep a saved copy as it stood up to the moment
  they stopped being one. That copy is a branch like any other.

**When a merge happens.** One function (9.2) serves every case; only the trigger and the consent differ:

| Trigger | Consent | Default |
|---|---|---|
| A split heals within `T_diverge` | None: automatic | The merge of 9.3 |
| A former admin reopens a world while another admin of it has it open (the rejoin) | Both: the rejoining admin and the admins present. If either declines, the rejoin is refused, and both stay branches [R]. With several admins present, any one refusal refuses [I, file 18 6] | Merge, unless the rejoining admin chose to stay forked [R] |
| Admins choose to merge two branches, or two worlds, later | An admin of each side, after a preview computed in a copy [file 14 8.2] | The exact merge. The fast merge ("the later change wins, object by object", with the delete-order rule) is an option offered for long histories apart, never the default, and the preview shows what it would do differently [R, answer 7] |

- **If only one version changed** since the two parted, there is nothing to merge, and one side is brought up to
  date. With no decision only when the side that changed is **the one already open**: a rejoiner who changed
  nothing is simply brought up to date. Bringing the open world up to a rejoiner's changes (for example, a former
  admin who kept editing their saved copy) takes the rejoin consent of the table above [file 18 2.7, 6;
  design-reviewer, review of 8edd08db].
- **Long merges** run on a metered background thread, however long they take [R, answer 4].
- **Admins after a merge.** Adding and removing admins (any admin, either way [R])
  is WS-gov's; the merge treats the admin list in two ways:
  - **an automatic merge** (a split healed within `T_diverge`) resolves it like any other table: a three-way set
    merge against `base`. Base's admins, plus additions on either side, minus removals on either side, with an add
    and a remove of one member decided by the ordinary order and the witnessed rule (9.3). So a removal made on one
    side during a short split survives, and no one is restored without being asked [design-reviewer, review of
    8edd08db];
  - **a consented merge** (a rejoin, or a later merge) returns both sides' admins together, as the user ruled
    [R; file 18 7], and the preview lists every admin the merge would restore. The ruling chose this
    for exactly the case where one side removed someone, on the ground that agreeing to merge is agreeing to share
    the world. [C: the union applies to consented merges only, since the ruling says it is "shown in
    the preview" and only consented merges have one; the user may overrule.]

**One origin.** Every world descends from one empty origin; preset worlds branch from it with preset content; a
world is a version, a point in one tree; creating a world is branching [R; file 20].
For the merge this means:
- **`base` always exists:** the last state the two versions share, found by walking their records back to their
  newest common stored state. At worst it is the origin. Two worlds made from the same preset share the preset.
- **Shared history is kept once.** Entries both records hold are the same entries, by id.
- **Worlds that share only the origin** (or only a preset, outside the preset's own content):
  - nothing both touched, so nothing is replayed, however long each history is;
  - the incoming world's own objects are placed by an offset the admins choose in the preview, by default beside
    the other and clear of it. The merge applies it to `theirs`'s objects that are not in `base`, as a whole-chunk
    shift, which is exact; shared preset objects are not shifted [@world-model r9]. Which fields shift (root
    transforms only, or every `Pos`-typed field, as @design-reviewer has asked) is WS-world's to settle, and the
    merge follows it;
  - the world-wide settings of the world merged into stand, unless the admins choose otherwise in the preview;
  - world-wide logic stays limited to the things it came with, unless an admin widens it: each object records the
    line it was born on (`Node.born_on`, into a hashed `lines` table [@world-model r9]), and WS-logic scopes by it.
    This wants a worked example before it is built (file 20, 7.4).
- These choices are inputs: `merge(base, ours, theirs, rules, options)` with
  `options = { placement: Offset, settings_from: Ours | Theirs | per setting, logic_scope, fast: bool }`.
  The default options give the exact merge with the defaults above. Options are part of the merge entry, so every
  machine computes the same result.

**What the record must carry, for the merge and the world line tool** [I; file 19, file 20]:
- every branch point (the cut it parted from) and every merge point (the merge entry, both parents), so the tree
  of versions can be walked;
- at each stored state, a small summary per player [C]. pe-diverge computes it from the footprints
  (S2); WS-world stores it in the world record beside the stored state, signed with it but outside the root
  [@world-model, world-model.md r9 2.3, db29bd75]. Per member key: entries by class, edits applied and refused,
  the count of objects touched with a digest of their sorted ids, and the line id with any branch or merge in the
  interval;
- per branch, the measures the tool draws: time apart, and how much changed (objects changed on each side since
  `base`). The tool itself is a later item
  (@item:primordial-engine/world-line-visualization-tool-braided-glowing-li).

**Requirement R-W1, identity under one origin (WS-world, WS-seams).** Every world now shares the origin's first
entry, so a world cannot be named by the hash of its own genesis. A branch must also not start a new genesis, or it
loses the shared history a merge needs. **Adopted by WS-world** (world-model.md r9 2.3, db29bd75, in review):
`LineId` is the hash of the entry that created the line, a branch entry or the origin's; `LineId::ORIGIN` is pinned
by a test and never changes; a branch entry names its parent line and the final cut it branches from; a merged
line's head names both parents; a chain belongs to one line, so continuing on a branch starts a new chain. Entries
bind the line id they were made on (S1's signed world id becomes that line id); a merged line accepts entries made
on a line in its ancestry **only up to that line's recorded
merge point** into it (its last included entry per chain), so both parents' signatures stay valid after a merge.
Anything made later on a parent line belongs to that line, and needs a new merge [design-reviewer, review of
8edd08db]. Object ids and chain ids that include the line id stay unique across branches. @world-model's
spec (section 2.2, `WorldId` as the genesis hash, "a fork gets a new genesis") needs this change; it is theirs and
@engine-architect's to settle.

**The fault bundle under these rules:** a bundle holds world state, so on a non-admin's machine it is discarded
with the world when they leave, unless they export it on purpose [I].

### 9.7 Short merges: late entries up to the gap (M2, plan A1-A2)

[R 11-29, the user's Q2 (a) via @coordinator-opus: the short path's limit follows the gap, not 2 s; the landing delay
scales with the action's age; the batching interval widens with lag. The design is @engine-architect's (plan,
refound-plan.md M2, pieces A1 and A2). The landing check is @coordinator-opus's ruling of 11-29 on @fable-reviewer's
split, with @world-chunks's and @design-reviewer's conditions. Every constant below is [I] until measured.]

**Which path an entry takes** is decided from the record alone, by agreement.md 3's verdict at the final cut `C` that
includes it, and by its stamp's age there, `age = g(C) - s` in frames, never by how long anything took to compute
[design-reviewer F1]:
- **The exact window:** an entry that isn't `Late` (stamped at or above the previous final cut's frame, agreement.md
  3) is applied at its stamp, by the ordinary rollback, as today. No merge.
- **The short path:** a `Late` entry with `age <= G_short` is kept in the log as a late entry instead of being lost.
  Its verdict stays `Late` for ever, as every final verdict does (9.2); what the short merge does with it is reported
  in its outcome. `G_short` is `G`, the gap, or less until the sustained-cost condition below is met; both are
  constants of the world's rules version (section 14). The measured distance from the player furthest ahead only sets
  `G`'s default, about 100 s.
- **Past it:** the player takes a snapshot from a faster player and merges its own changes since as one package, the
  long path (9.2-9.3a). The package leaves out every entry already in a short batch, by id, so that nothing takes
  effect twice (P-M7).

**A short merge** is the single pass (9.3), with no merge entry and no package: the late entries are in the log
already.
- Its batch `E_r` is every short-path entry, of every author, that the batch's cuts voided as `Late`. One pass
  carries all of them. The batch's first cut `C_1` opens it, and it closes at its last cut `C_b` (A2, below);
  `F_M` is `C_b`'s frame, and `age_max` is the oldest entry's age at the cut that included it.
- `fb` is the earliest stamp in the batch. `S_b`, `E_o` and `E_o2` are as in 9.2, from `fb`. `S_b` comes from the
  restore store (replica.md, row 4b piece 2) and is bounded by its `HistoryBudget`. So `keep_s` must cover `G_short`
  plus the batch span and the largest landing delay: about 125 s at a `G` of 100 s for one batch, against 70 s today
  [@world-chunks], and more for a steady laggard (below); @engine-architect sizes the memory in the plan. Start
  validation refuses a smaller `keep_s`. Witnessed and unwitnessed are as in 9.3, closed per author; the copies,
  put-backs, report and merge faults are 9.3's, and 9.3a carries the pass from `F_M` to `A`.
- **The delay** is `d = D_short(T)`, with `T = g(C_b) - fb` the span the pass replays to the batch's last cut: the
  oldest entry's age plus the batch's span after its cut [design-reviewer F2]. `D_short` is 9.3a's catch-up condition
  `L + T / ρ + d / ρ <= d` solved, `d = (T + ρ L) / (ρ - 1)`, with `ρ` the world's `R_merge` (section 14), rounded up
  to whole cuts, with a floor `d0` = 0.5 s [R 11-29, @coordinator-opus]. It is a step table in the rules version, so
  every member gets the same whole number of cuts. Examples at `ρ` = 5 and `L` = 0.5 s: a `T` of 2 s gives about
  1.1 s, 10 s about 3.1 s, and 100 s about 25.6 s.
- **Two landings, split by age** [R 11-29, @coordinator-opus on @fable-reviewer's split], read from the record:
  - **young** (`age_max < T_ready`, about 8 s, provisional until measured, below): `A = g(C_b) + d`. No `Ready`
    round: the next cut's ordinary root vote checks the landing (below);
  - **old** (`age_max >= T_ready`): 9.2's `Ready` landing, with `A` placed by the `Ready` rule at or after
    `g(C_b) + d`. A member below `R_merge` signs nothing, and nobody waits for it.
- **One author's landings never reorder against its stamps** [@engine-architect; @fable-reviewer; design-reviewer F4]:
  no landing that carries an author's entries, short (young or old) or long, lands before that author's earlier
  pending landing. A young batch behind a pending old one waits for it and lands at `max(A, that landing)` or later,
  on a whole cut. An old batch's or a long package's `A` is the first final cut that meets 9.2's `Ready` rule at or
  after it.
- **Across other merges:** a short landing inside an open long merge's `[F_M, A)` is an earlier landing for that
  merge, crossed by 9.2's two-merge rule. So is a long or short landing inside a short merge's `[fb, A)`. Two short
  merges whose spans overlap cross each other the same way, in landing order.

**A young landing's check: the root vote, with the carry** [R 11-29, @coordinator-opus]:
- Every member installs `S_A` at `A`, as 9.3a, and the cut after `A` is rooted with it. That cut's vote covers the
  carry too: it signs `H(world root, carry digest)`, the carry as 9.2's (the returning entries, the re-issue links,
  the joined and nest frames and the delete records of 9.2), so that what a later merge would read is checked at the
  landing, not discovered by that merge [@world-chunks].
- A member whose root differs is a root disagreement like any other: detection (section 3) and the repair ladder
  (section 4) handle it, and its bundle carries the batch. A merge fault is the same on every member (P-M2), so
  nothing needs stopping before `A`.
- **A member not done by `A`** holds its vote on every cut at or past `A` and never votes a root without the merge.
  **Once `q` members have voted the cut after `A`,** it fetches the landing diff, `S_A` and the carry, checks them
  against that cut's root, installs them and votes [@fable-reviewer; design-reviewer F5]. A hold lasts a fetch, not a
  compute, while `q` members finish by `A`. If fewer do (at `n = 2`, both not done), every holder waits until `q`
  members have computed: the hold is then bounded by the slowest of the first `q`, and is counted the same way
  [design-reviewer N2]. The same covers a member that can't run the pass (it lacks `S_b`, having joined or imported a
  cut in `[fb, A)`, or it restarted mid-pass), and its own pass may run on in the background as a check (at `n = 2` it
  must, below). Holds are counted, with their durations (`short_merge_holds`).
- **At `n = 2`** no cut past `A` reaches `q` without the holder. The holder fetches the landing diff from the other
  member and checks it against that member's signed vote on the cut after `A`. At `n = 2`, `t = 0` (section 5), so one
  member's signed root is all the quorum rule assumes. Its own vote then completes the cut, and the hold lasts a fetch
  there too. That installs the other member's diff on one signature, so at `n = 2` the holder's own pass is
  **required**, run on in the background to the landing [design-reviewer N3]. If its background pass, or a later
  check, then finds a different root, that is a root split with no majority (section 5). It is handled as every `n =
  2` split is, by a line switch (4.7), and its bundle carries the batch [I].
- **A hold must not turn anyone's on-time entries `Late`** [R 11-29, @coordinator-opus]: entries stamped while
  finality waited on a hold are delayed, never void, as agreement.md's outage rule has it ("an outage's entries are
  delayed, never void as late"). [V, @world-chunks, pe-agree sim, release, 60 Hz, node_tests/hold.rs at
  agree/ready-code 316c461b]: pe-agree does this today. With pe-app-like pacing (a 30 Hz hand floor), holds of 10 s
  and 60 s at `n = 2` (one holder) and `n = 3` (one or two holders) voided nothing as `Late`, every entry stamped
  during the hold became final, and finality passed the release frame 320-380 ms after the release. An unpaced author
  held 90 s at `n = 2` (about 11,300 entries, past the deferred-bytes and pending caps) also lost none, and finality
  resumed 4.2 s after the release: during a hold the links stay up and no cut moves, so the overflow is fetched again
  before the line resumes. agreement.md 2's overflow limit bites only when cuts pass the stamps while entries are
  missing. A long hold's cost is the stall and the resume time, not lost entries. A hold stalls finality only when
  more than `n - q` members hold: one at `n = 2`, two at `n = 3`.
- **The late author's own machine** takes the landing diff, as a holder does: it doesn't run the two copies, since it
  is behind by definition, and a replay of `T` would add to its lag [R 11-29, @coordinator-opus]. Under an
  old batch it signs no `Ready` and catches up from a signed `X` (9.2).

**Measured before M2 ships a `G_short` of about 100 s** [R 11-29, @coordinator-opus]: how often a young landing holds,
and for how long, in a release build on the slowest supported machine (the laptop), at ages up to the gap. If holds
aren't rare, lower `T_ready` or cap the short path's age; the split stays.

**A2, batching** [@engine-architect]: a batch spans one cut, or several, by a deterministic function of the late
authors' lag, never of a machine's measured cost: `I_short(lag)` cuts, from a step table in the rules version that
widens as lag grows, with `lag` the oldest stamp's age at `C_1`. The batch closes at the first cut at least
`I_short(lag)` cuts after `C_1`. Measured cost only tunes the tables offline, and decides where a member spreads the
pass in its own background (E13); that local choice never moves a frame.

**The sustained cost, and where the short path hands off** [I, arithmetic; design-reviewer F3, corrected for `d`'s
dependence on `I`]: a player that stays `lag` behind sends a batch every `I = I_short(lag)`, and each replays `[fb,
A)`, about `lag + I + d`, in each of the pass's `c` copies (`c` = 2, `O` and `W`; `c` = 1 for a lone late player under
plan A6's one copy). Once `lag > I + d`, every batch crosses earlier landings. With `σ` the pass's replay speed over
real time on the slowest member and `b` the plan's cell budget for the merge's whole work (under about a fifth of a
tick at p95, `b` = 0.2), the condition is `c (lag + I + d) / (σ I) <= b` [design-reviewer N1]. Since `d = (lag + I + ρ
L) / (ρ - 1)` grows with `I` too, a long enough `I` exists only if `σ b > c ρ / (ρ - 1)`: at `ρ` = 5, `σ > 12.5` with
two copies and `σ > 6.25` with one. Whole-world replay, about 5.9x at 500 balls, is below both, so with it no
`I_short` keeps a steady laggard within the budget at any lag; even keeping one copy level with the present costs `1 /
σ`, about 17 % of a core. Group replay's `σ` is unmeasured [R 11-29, @coordinator-opus]: the form (i) timings so far
skipped replica stages (entries, hand sync, frame end, keyframes, digests, scans) rather than doing group-sized work,
and in one shared pile the late player's merge reached the whole awake pile [V, @iter-bench's same-pit row]. A
whole-world replay trimmed of the stages a replay may legally skip is being measured too [@coordinator-opus]. Where
the condition does hold, it gives `I >= c ρ (lag + L) / ((ρ - 1) σ b - c ρ)`, and the history must reach back `lag + I
+ d` (`keep_s`, above), both to be sized from the measured `σ`. So:
- **a `G_short` of about 100 s needs a replay that meets the condition**: group replay (re-solve step 4's L4, form (i)
  first, which plan A3-A4 make usable inside a merge pass [@engine-architect]), its `σ` measured on a
  production-shaped group replay that includes the group's share of those stages, and the measurement above. In a
  shared pile it saves nothing on today's runs, so A3's pinned reach must make it pay there;
- **until then, `G_short` is `T_ready`** [R 11-29, @coordinator-opus: this sequences the user's Q2 (a), it doesn't
  change its end state]: only young batches take the short path, and a player steadily further behind takes the long
  path. One late batch, not a steady stream, costs one pass and needs none of this.

**What changes elsewhere:** 9.2's `Ready` rule is for long merges, old short batches and the gap's package. 9.4's
`T_merge` is the divergence bound for a line that diverged (a long compile, a branch); late entries take the short
path first, and the long path only past it.

**For the model** (WS-model; @harness-eng sizes it from this text):
- the split: a young batch landing by the root vote and an old one by `Ready`, chosen by `age_max` (control:
  `SplitByComputeTime`);
- an age-scaled landing: two batches of different spans land at their `D_short` frames, and a member at exactly
  `R_merge` doesn't hold;
- the holder's fetch: a member not done by `A` holds, then fetches once `q` voted, and never votes a root without the
  merge (control: `VoteWithoutShortMerge`); the same at `n = 2`, from the other member's signed vote;
- the carry digest: a carry that differs at one member is caught at the cut after `A` (control: `RootWithoutCarry`);
- a hold that would turn on-time entries `Late` (control: `HoldMakesLate`, which must fail);
- the reorder rule: an author's young batch behind its pending old batch, and its long package behind its pending
  short landing, wait (control: `LandOutOfOrder`);
- a short landing inside a long merge's span, which is crossed (control: `ShortLandingIgnored`);
- an entry both in a short batch and in its author's later package, applied once (control: `PackageRepeatsBatch`);
- a path chosen by compute time instead of the record (control: `PathByComputeTime`, which splits members' landing
  frames).

### 9.5 What the model must check (WS-model v2, before merge v1 is built)

Model v2 is the merge against finality (plan, WS-model row): v1's single branch against a final main. Each property
below holds over every reachable case at the model's sizes, and each control is a mutation that must give a
counterexample, as in model v0. The names in `code` are the controls' names; the three pe-harness already wires (P9,
`crates/pe-harness/DESIGN.md` 6.1) keep theirs.

**Properties** (P-M1 to P-M8 for v2; P-M9 and P-M10 with branches, M5). r6 rewrites P-M1, P-M4, P-M6 and P-M7 for
the single pass (9.3), and the model with them [@harness-eng].

| | Property | Control that must break it |
|---|---|---|
| P-M1 | **Final outcomes are kept, exactly.** Every entry in both copies (9.3) has the same outcome (9.2) in `W` as in `O`, at every frame of `[fb, A)`. A put-back's re-apply gives `O`'s outcome, so no merge fault occurs when the read sets are the recorded ones. | `NoPutBack`: apply final entries to `W` with no put-back. A returning grab then refuses a final one. `ConservativeReadSet`: put back only the named objects, their parents and the author's hand. A reparent's `TooDeep`, which reads the subtree's depth, then still differs (a merge fault), and so does a grab after B changed the reach limit. |
| P-M2 | **Determinism.** Every member computes the same `Merged`, put-backs and their order included, whatever the arrival order of the entries, the witness statements and `M`, and whichever member computes it. | `MergeByArrival`: order the entries by arrival. `PutBackByArrival`: copy a read set in the order it was recorded rather than `O`'s depth-first order. |
| P-M3 | **No final frame undone.** At every honest member, no state, root or verdict below `A` changes because of `M`. No honest member votes on a cut at or past `A` with a root that lacks `M`'s effect. Nothing below `F_M` changes after `M` is final. | `ApplyAtStamp`: apply the returning entries at their stamps on main's line, which rewrites final frames. `VoteBeforeMerge`: vote before computing, which gives a false root split. |
| P-M4 | **Only witnessed entries override.** An entry of `E_o` or `E_o2` has a different outcome in `O` than on main only if a witnessed returning entry stamped before it is in `O`. Each is reported `Overridden`. | `NoWitnessCheck`: treat every returning entry as witnessed. A lone returner's back-stamped grab then beats a final grab. |
| P-M5 | **The user's order rule holds for witnessed entries.** A witnessed returning delete stamped before a final add-on orphans an object add-on and refuses a component add-on, with a notice. One stamped after destroys it. The model must reach each case, at depth 1 and depth 2. | `RefuseAllEarlier`: refuse every returning entry stamped before a final entry it conflicts with (the general form). The witnessed delete-first case then fails. `PutBackWitnessed`: keep witnessed entries out of `O`. Their win is then put back. |
| P-M6 | **Keeps work, and reports every loss.** Every returning entry is `MergedIn` with its outcome in `W`, or `Refused` by the ordinary rules. Every put-back is reported with the entry it protects, its objects and its hint. In a merge with no main entries, every returning entry has its outcome on `B`'s line, except where a put-back a witnessed entry triggered undoes reads that an earlier unwitnessed entry of a different author wrote, reported on its own line (9.3) [R 11-29]. A record no put-back copied keeps `W`'s state: a put-back copies the records read and nothing else. | `MergeDropsSide`: drop one side's non-conflicting work. `VoidSplitEntries`: leave out returning entries that main voided. `PutBackWholeWorld`: copy all of `O` into `W` at a clash, which keeps P-M1 but drops B's work. `UnclosedWitness`: judge each statement alone, without the per-author closure. An author's witnessed entry then undoes its own earlier unwitnessed one, on one chain or across a restart's two chains. `RemoveWOnly`: copy `O`'s absence of a W-only object an entry names, which deletes another author's object with no delete. |
| P-M7 | **Once.** Every entry takes effect at most once: an entry in both lines once, as main's, and an entry and its re-issue on a branch once, through the `Branch` entry's list (9.2). A second merge entry naming entries already merged in changes nothing. | `NoDedupe`: count an entry in both lines twice. A non-idempotent op, such as a create, shows it. `UnlinkedReissue`: ignore the re-issue list, so a re-issued create meets its own object id. |
| P-M8 | **Admin lists in an automatic merge** (9.6): a three-way set merge against `base`, so a removal on one side survives. | `UnionAdminsAlways`: take the union, which restores a removed admin. |
| P-M9 | **Line ancestry** (R-W1): an entry made on a parent line after its merge point is refused by the merged line. | `AcceptAfterMergePoint`. |
| P-M10 | **Consent** (9.6): the open world is never fast-forwarded to a rejoiner's changes without the rejoin consent. | `FastForwardWithoutConsent`. |

**Examples the model must reach:**
- a lone returner's back-stamped grab of an object a final grab took: in `W` the returner's grab is applied first,
  the final grab comes out `Held`, its reads (the claim) are put back, and it is granted. The returner's hold ends,
  and it is told;
- a returning push that moves a resting ball out of a final grab's reach: the ball's pose is put back and the grab is
  granted; the push itself is kept, and its other effects stand (r5 refused the push);
- B's delete of a wall, the tower falling, and a later final take from the tower's top: the wall stays deleted, and
  the block is put back where the taker took it (9.3);
- B's chain of new objects under X, and a final reparent of X that the chain makes `TooDeep` in `W` only: the
  chain is detached as a root, B is told, and the reparent comes out as in `O` (control: `NoDetach`, which gives a
  merge fault on this honest case);
- a final edit reading an ancestor B deleted: the ancestor is brought back as it is in `O`, without the children
  the edit didn't read, and B is told;
- a witnessed earlier delete orphans main's later add-on;
- an author's unwitnessed write, then its witnessed conditional write on the same object, on one chain and across a
  restart's two chains: the second is demoted, and both keep their outcomes on `B`'s line (control:
  `UnclosedWitness`);
- another author's unwitnessed create of `D`, then a witnessed or final paint of `D`: the paint is refused `NotFound`
  as in `O`, and `D` stays (control: `RemoveWOnly`);
- a returning entry voided by main as `Late` that changes no final outcome is merged in at its stamp, with no
  put-back;
- a returning write to an object main never touched is kept;
- a returning write that a later final write overwrites is kept and then overwritten, with no put-back;
- an entry both lines hold is applied once, and so is an entry and its re-issue;
- two returners, the second's base below the first's landing `A1` (9.2, "A merge across an earlier landing"): the
  first's changes stand in `W2`, the second's work elsewhere is kept, and where both changed one object the first's
  version stands and the second is told. Controls: `LandingWhole` (load main's post-`A1` state into `W2` whole, which
  drops the second's work, P-M6) and `LandingIgnored` (leave the landing out of `W2`, which loses the first merge's
  changes, P-M1), and `LandingVsO` (diff the change set against `O2`'s pre-`A1` state, which reverts the second's
  witnessed work that the first merge never touched) [@harness-eng, the two-merge case]. The model reaches a
  `W2`-only object under a parent `M1` deleted in both orders at the landing, at depths 1 and 2, and the world stays
  well formed.  A Q3b long compile is a
  special case: a connected machine's entries are on time, so they are in `E_o` and the merge has little to do. Its
  earlier delete orphans main's later add-on by the ordinary rule, and the harness test of section 12 checks it.
  **What the model settles first:** that the recorded read set is exact for the toy world's operations.
  `ConservativeReadSet` must break P-M1, and the recorded set must not, at every reachable case.  **A sketch of a
  model that suffices** [I, for @harness-eng to change freely]:
- **Members:** `n = 3`, with two on main and one returner, so that a non-author can witness. One more run at `n = 4`
  with one Byzantine member, who signs any witness statement (the collusion residual), shows that the residual is
  the only gap.
- **Objects:** a parent `p` with a child `c`, and a free object `x`. Each has one field (values 0 or 1), a hold
  slot, a component slot, and a version counter. `p` and `x` have bodies, with a settings object `g` (gravity,
  say). A body moves when written, or when it touches a moved body, contact being a nondeterministic choice. A grab
  reads the object's hold slot, whether it is within reach (a body that moved may be out of reach), and a reach limit
  in `g` that an entry may change.
- **Operations:** `Grab(o)`, `Release(o)`, `Write(o, v)`, `WriteIf(o, version)` (a precondition), `Delete(o)` (with
  its subtree), `Create(child of o)`, `Reparent(o, under)` with a depth limit, `Attach(component to o)`, and
  `Write(g, v)`. Each records its reads.
- **Time:** stamps 0-5, `fb = 0`, `F_M = 4`, `A = 6`, and `B = 1` frame, with `E_o2` stamped 4-5. Each returning
  entry may have a witness statement from each non-author, at any frame `f`, nondeterministically.
- **Inputs:** every `E_o`, `E_o2` and `E_r` of up to 2 or 3 entries each. The model runs `O` and `W` in lockstep with
  put-backs, and checks the properties at every frame.

**Measured in the harness, not the model:**
- the pose tolerance of 9.3b;
- `A` is placed by `q` matching `Ready` entries, and a member that signed none catches up from a signed `X` (9.2);
- the returner grabs an object during `D`, and the grab is kept [C];
- a thin player a minute behind at 120 Hz returns, and `D` stays bounded [design-reviewer];
- the count caps imposed both ways (9.3): a world taken over its shape limit by a merge accepts edits that add no
  shapes and refuses those that add some, until it is under;
- a scripted world merges like any other: both copies run the script runner, and the put-backs cover rows scripts
  wrote;
- the pair's speed on two threads, which sets `R_merge` and so `D`, on the PC and the laptop, measured while the
  live simulation and its physics workers run, not on an idle machine [design-reviewer's L5];
- the merge's cost beyond the two simulations: put-backs per minute, and objects per put-back, in a busy pile
  merged after 1, 10 and 60 s.

pe-diverge's `merge` replays the model's traces (plan 4.1, rule 2).

## 10. Requirements on other workstreams

- **R-H1, equal roots give equal futures (WS-world, WS-state).** Every byte a step reads is under the root.
  **Met by WS-state's decision (4.2a):** the physics image, as one canonical blob tree per domain, is hashed under
  the root and restored whole. What follows was the problem. Today the per-frame physics hash leaves out sleep timers,
  contact caches, warm starts and islands [V `crates/pe-physics/src/world.rs:684-688`]; only the whole-image check
  hash covers them [V `crates/pe-physics/src/image.rs:345`]. Rung 2 patches objects; if their contact and solver
  state is not patched with them, the patched replica diverges again on the next step, and per-body import cannot
  work (4.2a). Test (WS-state, in its plan): assemble a replica from an imported root (the world-model subtree plus
  the physics transfer), and step it for 10 s of simulated time beside one that ran continuously; every frame's root must be
  equal. Negative control: importing per-body state only must diverge.
- **R-H2, everything that matters is hashed (WS-world).** Fields, governance, claims and cooldowns from M1; logic
  state and module versions from M2 (plan M1 acceptance; file 14 F5). A divergence injected in any one is found by
  the tree and cured by rungs 1 and 2: a test of pe-diverge's, per kind.
- **R-H3, verified restore (WS-world).** A restored root can be rehashed from its records, ignoring caches (rung 1
  step 2).
- **R-O1, orphaned add-ons (WS-world).** An edit that adds to an object deleted earlier in the order, for example a
  child parented to it or a component attached, is applied detached, at the world's root and keeping its world
  pose: it is orphaned, not refused [R]. A delete removes the subtree as it is at that point in the
  order, so a later delete destroys the add-on too. This is the ordinary rule with no split, so that the merge
  needs none of its own. It means an add-on does not take the parent's version as a refusing precondition.
  It must hold at any depth: an add-on under a grandchild of the deleted object is orphaned too, so a tombstone
  covers the deleted subtree, not only its root [design-reviewer, Low 4].
  **Adopted by WS-world** (spec r2, 2df5a04, branch `world/spec`) for objects: a create or reparent under a deleted
  object is orphaned at the root, keeping its world pose. Attaching a *component* to a deleted object is refused
  (`Deleted{by}`), since a row cannot exist without its object. That is the ordinary rule too, so the merge needs
  nothing of its own. **Confirmed by the user** [R]: a component attached to an object deleted first
  is refused, **with a notice to its author** (through the refusal's reason, as every refusal is reported:
  WS-api and pe-render, P4).
- **R-G1, the connection guard (WS-net).** Before a join, compare: the engine build id, the physics self-test's
  digest (pe-app's start-up digest, 5 step 2), and (from M2) each module's hash. A difference refuses the join with its reason (plan M1 acceptance). The
  last self-test result is part of a member's state that section 5 reads.
- **R-E1, stable effect keys (WS-state, through S5).** Events carry the key of D6.
- **R-M1, witness statements (WS-agree, from M2).** A signed statement `(m, heads, f)` by which a member shows it
  held another author's entry from frame `f`, **the frame at which it first held it**, recorded on receipt (9.3). It
  is kept for up to `T_diverge` with the merge base, and carried in a merge entry. The candidate carrier: the chain
  heads beyond the cut that every vote already carries (agreement.md 3), each with its receipt frame. During a
  split, a side's members still sign votes, though no cut becomes final. Whether a vote's heads or a separate
  acknowledgement carry it is WS-agree's choice; the merge needs only the three fields and the signature [I].
- **R-M2, the merge report reaches players and agents (WS-api, pe-render).** `M`'s outcome lists each returning entry
  as `MergedIn` with its outcome or `Refused { reason }`, each put-back (the entry it protects, the objects, the
  hint), on its own line when a witnessed entry triggered it, each skipped re-issue, each reordered pair (9.3), and
  each final entry a witnessed entry overrode as `Overridden { hint }` (9.3). Each author is told through the
  refusal's reason, as for every refusal. The returner is told of each put-back of its work, a partly undone delete
  named; a holder whose hold a put-back ended is told; admins are told when a merge left the world over a count cap.
  The put-backs and overrides appear in the merge preview the admins see [C]. A final verdict itself never changes
  [C], so an agent watching an entry reads the merge's outcome from `M`, not a new verdict.
- **R-M3, a landing before a branch at one frame (WS-state, WS-agree; pe-replica row 4b's staged switch, pe-agree's
  `Branch`)** [@design-reviewer, r12 Q1]. At a frame that holds both an earlier merge's landing and a `Branch`, main's
  live replica installs `S_A` by the staged switch first, then runs `switch_line` and `begin_branch`, then the frame's
  entries: the order the pass uses (9.2, "A `Branch` inside the gap"). Otherwise `O2` differs from main and the
  post-landing branch-record check fires an engine error on a correct merge (P-M1).
- **R-L1, a script's source has a size the repair can see (WS-logic, WS-world). MET** by logic.md 4.1a: the source is
  one blob whose length the `modules` row names (`ModuleRow::source`), under a cap, so `T_module` (4.2) is known from
  the rows before any fetch.

## 11. Seams: what pe-diverge needs

**Settled in pe-seams** (`crates/pe-seams`, `RULINGS.md`): v0 on main at f3c1e6a7 with 019234f7's four changes for
WS-diverge; S2 v1 (c93fa631) after the code review of ff37b4fd; S2 v1.1 (budgets) and S3/S2 v1.2 (retention). What
pe-diverge uses, which replaces the proposal kept below for the record:
- **Only `finalize` moves `Cv` and the floor.** `Replica::finalize(&FinalCut)` returns `Agreed`, `Diverged { mine }`,
  `NotReady` or `Damaged`. The driver passes each final cut and the replica's verdict to `Diverge::on_final`; after a
  repair at a final cut, pe-diverge calls `finalize` for it again.
- **Rung 1** is `replay_to(&Cut) -> Result<Hash, RootError>`: my root at the cut, after a replay from a verified
  `Cv`; `Pending` while it runs, `NotKept` or `Damaged` for rung 2 at once.
- **Rung 2's calls:** `Replica::tree(&root)` gives `Tree::{node, export(&[LeafKey]), object_hashes, verify}` on a
  held root (the floor, `Cv`, final cuts within `T_keep`, my root at a cut I diverged at, and the root I voted with
  at each cut not yet final); `TreePath::{World, Tables, Domain, Objects { prefix }}` by nibble prefix, and
  `Node::hash`, the one hash definition, against which pe-diverge checks every node a peer sends;
  `physics_image(&root)`; `import_at_cut(&GroupSel::Domain, CutImport { cut, target_root, .. }, source)`, which
  checks every record's proof against the target root and re-simulates to the present (`Pending` meanwhile), and
  moves neither `Cv` nor the floor.
- **Root splits** (S3 v1.3): `RootSplit { cut, roots: Vec<(Hash, Vec<(MemberKey, SelfTest)>)> }`, emitted again
  whenever a voter's verdict for the split arrives; the newest for a cut supersedes the older, and the driver hands
  each to `Diverge::on_root_split`. `SelfTest::{NotRun, Passed { split }, Failed { split }}`: a verdict names its
  split, and is final for it. The driver runs the self-test on `Action::RunSelfTest { cut }`, once per episode, and
  votes on `Action::Revote`; `vote` answering `AlreadyVotedThisView` is expected there (the verdict goes out as a
  self-test report), not an error. The driver passes every `CutFinal` to `Diverge::on_cut_final` as it arrives,
  before its entries are held: a split's pick waits until `EntrySource::final_cut` has caught up with it (5, step 3).
- **`LeafKey::Config`** (S2 v1.3): the world's config bytes, a leaf of the world node. pe-diverge fetches it when
  `World.config` differs, and on every whole-state fetch; its proof is `[Node::World]`.
- **Identities and time:** `PeerId` is `MemberKey`; `CutRef` carries the line (R-W1 closed); `tick(now: HostTime,
  clock: &dyn FrameClock)`; limits are `Duration`s turned into frames by `frames_ceil`.
- **Events and actions:** trace events are `pe_seams::DivergeEvent`; what the driver must do is pe-diverge's own
  `Action` list (`Revote`, `RunSelfTest`, `WriteBundle`).
- **The repair lane's messages** (S4 `Lane::Repair`): node, record (by `LeafKey`) and physics requests and replies,
  `NotHeld`, and `Busy { retry_after_us }` for a peer over its serving budget (4.2, step 2).
- **Mutations:** `ImportUnchecked` and `PatchNoReplay` belong to pe-replica now, whose import checks the proofs and
  replays; pe-diverge's are `SkipVerify`, `StickWithSource` and `UncheckedNodes`.
- **Apply order** (@coordinator-opus): pe-diverge applies no entries in M1. The merge's replay (M2)
  will iterate a frame's entries only through pe-replica's one "entries of frame f in apply order" helper.

The proposal as sent (names after the plan's Appendix A sketch):

### 11.1 S2, Replica

The sketch's `differing(&other: &Hash)` cannot be answered locally: a replica holds only its own tree. In its
place [I]:

```rust
pub trait Replica {
    // as sketched: step, save, restore, root_hash, permits
    fn root_of(&self, root: &Root) -> Hash;                    // the hash of any kept root
    fn root_at_cut(&mut self, cut: &Cut) -> Hash;              // conformed to the cut: its entries only (3.1)
    fn verify(&self, root: &Root) -> Result<(), Mismatch>;     // rehash from records, no caches (R-H3)
    fn node(&self, root: &Root, path: &TreePath) -> Option<Node>;  // child (key, Hash) pairs, or a leaf
    fn export(&self, root: &Root, ids: &[ObjectId]) -> Records;    // records, with their paths to the root
    fn physics_image(&self, root: &Root) -> PhysicsBlobTree;    // the whole domain's image, by hash (4.2a)
    fn import(&mut self, at: &Root, records: Records) -> Result<Root, ImportError>; // checks every path
    fn object_hashes(&self, ids: &[ObjectId]) -> Vec<(ObjectId, Hash)>;  // for replay-bundle
    fn fork(&self, root: &Root) -> Self where Self: Sized;     // a second copy, for background replay (M2)
    // M2, for the single-pass merge (9.3) [C 11-28]:
    fn apply_recorded(&mut self, frame: Frame, e: &SignedEntry) -> (Outcome, ReadSet);  // its outcome and exact reads
    fn try_apply(&mut self, frame: Frame, e: &SignedEntry) -> (Outcome, ReadSet); // W's attempt and its reads,
                                                                          // discarded if the caller says
    fn put_back(&mut self, from: &Self, reads: &ReadSet);   // copy exactly those objects from another copy (9.3)
}
```

- `ReadSet` (from M2, for 9.3) is exactly what the rules consulted for one entry (9.2), a scan's whole range
  included: objects, with which of their
  records were read, and the counts consulted, named and not copied. A write set is the entry's footprint today.
  @world-model owns the recorder and the copy (pe-world, with a small pe-replica part for bodies and joints).
- `put_back` is given `R ∪ R_W`, O's reads and W's discarded attempt's (9.3), and copies exactly those records, in
  9.3's order (parents first), atomically: rows with versions, existence or tombstone, parent links, a body's pose,
  velocities and sleep where they were read, claim rows with their Grab joints, cooldown and settings rows, and any
  other table row by its key, never a whole table (9.3). A body is rebuilt from its shapes when copied rows change
  them. An O-removed object, and a W-only one only in the `Exists` collision, is removed alone; a W-only object the
  entry names keeps all its records, claim and cooldown rows included, and the re-apply treats it as absent (9.3).
  Then the topmost W-only ancestor of a W-only descendant the attempt reached through structure, or, for an object a
  copied parent link carried past the depth limit, the topmost object on its chain below that link whose parent in `W`
  isn't its parent in `O`, is made a root at its world pose, and only then is a claim or cooldown row of an object the
  other copy lacks removed, if the entry still reaches it and doesn't name it. Any other record of such an object is
  left as it is (9.3).
- `put_back` writes through the same paths as an apply, so the generation counters that the held-object caches
  key on move (pe-sim's `rows_gen` and `members_gen`, pe-physics' `bodies_gen`; E4) [design-reviewer's L4].
  `try_apply`'s discard restores everything an apply touches, bodies and joints included, exactly.
- Both copies run the script runner, off the frame loop, on two threads (9.3a; S7).
- M3's grouping (`GroupSel`, a group restore and step) is not needed by M2 (9.3).
- **Settled names** [@world-model, world-model.md r5, d04394b; @vdw-physics, replica.md d21a809]: pe-world owns
  `node`, `export`, `import`, `verify` and `object_hashes`; pe-replica owns `physics_image(root)`, the receiver
  `import_at_cut(group, parts, source)`, and rung 1's `replay_from_last_agreed(source)`. pe-diverge calls those
  names; the sketch above is the shape, not the final signatures, which pe-seams v0 fixes.
- `Root` is a handle that keeps its structure alive, and is `Send`, so a worker can replay it.
- **Script modules**, in pe-seams' next version (@engine-architect, on ruling), all
  provided methods with empty defaults:
  - `runner_identity(&self) -> Option<RunnerIdentity>`, with `RunnerIdentity(pub Bytes)` canonical bytes, so a
    bundle can say what differed. It covers the runner's own build, not the app's, which the hello already compares:
    the wasmtime version, the fuel and limit settings, every wasmtime `Config` setting that can change a result
    (the enabled proposals, relaxed SIMD above all, and NaN canonicalization), the instrumentation pass's version
    and pe-logic's version [design-reviewer, Medium; @engine-architect: "build id" is the runner's];
  - `module(&self, hash: &Hash) -> Option<Bytes>`, the metered bytes as `author_module` hashes them;
  - `vote_holds(&self) -> Vec<Frame>`, level-triggered, which pe-app reconciles with S3's `hold_votes_from` and
    `release_votes_from`. An import resets it to what the imported state requires (4.2);
  - (S2 v1.18) `module_sources(&self) -> Vec<(Hash, u64)>`: the modules the world names (every modules row, faulted
    ones too, and every pending commit not voided), by `author_module`, with each source's length; deduplicated and
    sorted. With `module`, it gives the modules this machine lacks, for `T_module` and `ModuleMissing` (4.2) and for
    a bundle's modules (6). And the pure `pe_seams::module_wait(lengths, w_fg)`, `T_module` itself.

  pe-diverge reads the first two for bundles (6) and the third to finish a rung-2 repair (4.2). @vdw-physics's
  runner fills them in `ReplicaImpl`.
- Roots of the final cuts of the last `T_keep` are kept, and served to peers: enough for repair. A root a peer is
  fetching is kept longer, named through `set_served` (4.2's fetch time). A machine serves
  only roots it matched at a final cut, and, during a root-split episode, its own root at the split's cut, which is
  not final (section 5). The requester checks every byte against the reference's root either way.
- **Merge bases are kept separately.** A member keeps its `Cv` root, and the log since, for as long as it may be a
  branch (up to `T_diverge`, a minute), whatever `T_keep` says. Older bases come from the world record (M3).

### 11.2 S3, Agreement

What pe-diverge needs from pe-agree, beyond the sketch:
- `CutFinal { cut, frame, root, voters }`: the root the quorum signed, and who holds it.
- Votes over `(cut, the voter's own root)`, and `RootSplit { cut, roots: [(Hash, voters)] }` when no root can reach
  a quorum (3.2).
- A way to vote again on a pending cut after a repair (`revote(cut, root)`), for section 5.
- `final_entries(from, to)`: the final log between two cuts, for rung 1, the bundle and the merge.
- `Voided { entry, reason }`, as sketched: for `voided_own` and for the merge (9.3).
- **Witnesses** (from M2, for 9.3; R-M1): for an entry, the signed statements `(m, heads, f)` by other members
  whose heads cover it, so the merge can test "witnessed within `B`". They are kept with the merge base, for up to
  `T_diverge`, and the merge entry carries those it relies on.
- From M2: the merge entry is an ordinary entry; `Merged` and (M3) `LineDiverged` events (renamed from the sketch's `Diverged`, which is pe-diverge's root-mismatch event; @harness-eng 3b8fa6c);
  `Unconfirmed(time)` and `QuorumLost`, as sketched.
- A member's vote carries its last self-test result, or the guard's verdict is otherwise visible to all (5, step 2).
- **`RepairStuck { cut, rung, differing, why }`** (S3.8 v1.4): pe-diverge raises it once per stop (4.3).
- **`ImportError::RateMismatch { world, mine }`** (S2 v1.4): the import's config names another rate. pe-diverge
  reports it and stops the ladder at once (4.3); it never adopts the world's rate.

### 11.3 S1, S4 and S5

- **S1:** a merge entry, as a protocol payload (M2). No "rebased from" link is needed: voided entries go into the
  merge as they are (9.3) [I].
- **S4:** repair messages travel on the `Repair` lane. pe-diverge's messages: `NodeRequest { root, paths }`,
  `NodeReply { root, nodes }`, `RecordRequest { root, ids }`, `RecordReply { root, records, large, blobs, named }`,
  `BlobRequest { root, wants }`, `BlobReply { root, blobs }`, `PieceRequest { root, key, first, count }`,
  `PieceReply { root, key, first, pieces }` (wire version 3; each blob at most 960 KiB, each piece 64 KiB, each
  named record at most `R_max`, 4.2 step 3). Unsigned: every reply is checked by hash.
- **S5:** per object, a `corrected` flag or offset (D2), whether the local player holds it (D4), and effect events
  with stable keys and a retracted list (D6).

### 11.4 pe-diverge's own interface

```rust
pub struct Diverge { /* state machine: Cv, the ladder's state, counters, peers */ }
impl Diverge {
    pub fn on_event(&mut self, ev: &agree::Event, replica: &mut impl Replica);   // CutFinal, RootSplit, Voided...
    pub fn receive(&mut self, from: PeerId, msg: &[u8], replica: &mut impl Replica) -> Result<(), Fault>;
    pub fn tick(&mut self, now: Frame, replica: &mut impl Replica) -> Vec<Outgoing>;  // Repair-lane messages
    pub fn counters(&self) -> &Counters;
    pub fn take_bundles(&mut self) -> Vec<FaultBundle>;   // pe-app writes them to disk
    pub fn events(&mut self) -> Vec<DivergeEvent>;         // Repaired{rung}, RepeatedDivergence, RepairStuck, RootSplitEnded
    pub fn join(&mut self, e: &FinalCut, inviter: MemberKey, replica: &mut dyn Replica, now: HostTime); // 4.5
    pub fn join_state(&self) -> Option<&Join>;             // Joining, Joined or Failed, each with E's cut
}
pub fn merge(base: &Root, ours: &Line, theirs: &Line, rules: &Rules, replica: &mut impl Replica) -> Merged; // M2
```

- No method takes a clock, socket or random source. `receive` never panics on any bytes: bad bytes are a `Fault`
  naming the sender (plan 4.1).

## 12. Tests and controls

In `crates/pe-diverge/tests`, using pe-harness as a library (plan 3.1). Each property runs over the harness's
network model with random schedules.

**M1:**
1. **A transient fault:** one ball's live state is altered on B. Rung 1 cures it at the next cut; the roots are
   equal; no bundle; `cured_by_rung[1] == 1`.
2. **A persistent fault:** the same ball is altered in B's saved root too. Rung 1 fails its verify; rung 2 fetches
   that ball only (`repair_bytes` bounded by one object's records and the descent); a bundle is written.
3. **A computational fault:** B's replica perturbs one ball each step (a test-only mutation of the replica). Rung 2
   cures it each cut; after `N_recur_max` repeats within `T_recur`, `RepeatedDivergence` is raised; play never
   pauses.
3a. **A repair refused again and again** (4.3): the replica refuses every import the same way. The ladder stops
   after `N_stuck` (one stuck bundle naming `Config` first, one `RepairStuck`), fetches nothing until its probe, and
   a probe failing the same way writes nothing new. A different failure restarts it, and a cure clears it. Keys
   that alternate stop after `N_stuck_any`, the bundle naming both. A rate mismatch stops on the first refusal,
   with no source rotated. Controls: an outage of every source (test 10) and test 3's computational fault never
   stop the ladder.
4. **Every kind of state** (R-H2): the same as 2 for a field, a governance record and a claim.
4a. **A bound body:** rung 2 cures it by restoring the physics image (4.2a), with `repair_bytes` about one image.
5. **A lying source:** a peer serves a wrong record. It is rejected by hash; the next source cures it; no wrong
   byte is imported.
6. **Two players, a root split:** section 5's rule makes both agree; both report it.
7. **Late repair data:** the fetch is delayed past `W_fg`; the rung restarts at the newest cut and cures it.
8. **Bytes from a peer** (property test): no message on the repair lane panics pe-diverge.
9. **Replay of a bundle** reproduces the divergence on a clean replica, and prints the first frame that differs
   when run against the reference.
10. **No final frame undone, no pause:** across all of the above, the harness's properties hold (plan 4.1).

**Controls that bite** (each must make a test fail):
- importing records without checking their paths (test 5 must fail);
- patching at `C` but not replaying forward (test 2 must fail: the root at the next cut differs);
- comparing roots before conforming to the cut (false mismatches: `diverged > 0` on a clean run must fail);
- skipping the verify in rung 1 (test 2 must fail: rung 1 claims a cure that the next cut disproves);
- leaving physics caches out of the patch (R-H1's test must fail).

**M2-M3:** the merge properties of 9.5, first in the model, then on pe-diverge's `merge` with the model's traces
replayed through it (plan 4.1, rule 2); a merge scenario for each order of a delete and an add-on, at depth 1 and
at depth 2 [R]; a lone returner with back-stamped grabs, and with a back-stamped delete of an
object main later edited (both lose); a witnessed earlier delete, and a connected long-compile machine's earlier delete (main's add-on
is orphaned in both); a 1/1 split in both orders; two bodies only one side each moved, which meet in the merged
replay (the domain rule, 9.3 step 2); a sticky root-split
reference under a persistent fault at `n = 2`; the pose tolerance of 9.3b. pe-harness wires the mutations
`MergeByArrival`, `MergeDropsSide` and `VoidSplitEntries` to its property P9 (`crates/pe-harness/DESIGN.md` 6.1,
branch `harness/design`); pe-diverge puts them, and the other controls of 9.5, behind its `mutants` feature.

## 13. Milestones

| Milestone | WS-diverge builds | Depends on |
|---|---|---|
| M0 | This specification; S2 and S3 agreed with @engine-architect | — |
| M1 | Detection; rungs 1 and 2; root splits; the bundle and `replay-bundle`; the counters; the display layer's requirements to WS-render; tests 1-10 | S2 from WS-state and WS-world (R-H1 to R-H3); S3 from WS-agree; S4 repair lane; pe-harness |
| M2 | The merge engine v1 (the single pass), after model v2 | WS-model v2; S2 fork, recorded read sets, put-back, the script runner off the loop |
| M3 | The merge engine v2; rungs 3-5; the background self-check; the one-minute bound's divergence, with WS-agree | WS-model v3; the world record (WS-world) |
| M5 | Merging later, by choice; rejoin merges; merges between unrelated worlds (9.6) | M3; R-W1 |

**A point for the coordinator** [I]: the user put a logic edit into M1 (U1), and Cranelift moved into
M1 [C 19:52Z]. A compile on B longer than 2 s would then need Q3b's merge in M1. Below 2 s, the ordinary rollback
covers it. Unless M1's logic edit is kept small enough to compile in under 2 s on the second PC, merge v1 (and model
v2) move into M1. This file assumes the edit is small and the merge stays in M2.

## 14. Parameters

Every limit is a duration, never a frame count: the tick rate is configurable per world within a supported range,
60 Hz by default [R]. A duration converts to frames at the world's rate, rounded up, **at the rate in
effect at the frame where the bound starts**, and that rate is recorded with any stored bound. A rate change
mid-session never moves a bound that is already running [design-reviewer].

| Name | Meaning | Default [I] |
|---|---|---|
| `T_keep` | Age of the final cuts whose roots are kept and served (and at least the last 2 cuts) | 1.5 s |
| `W_fg` | Deepest replay run in the foreground | 2 s: the old speculation window, `2 * hz` frames at any rate [V `spikes/session-sim/src/r18.rs:108`] |
| `T_module` | How long a rung-2 repair waits for a module it lacks before it restarts and counts `ModuleMissing` (4.2) | Over the `n` modules a repair lacks: `W_fg + ΣS / R_thin + n T_build`, with `R_thin` = 1 KB/s and `T_build` = 20 s; 211 s for the 6.4k-line benchmark guest alone, 23 s for the lamp. From the rows' source lengths (R-L1, logic.md 4.1a), by `pe_replica::module_wait` (4.2) [C; sizes V, times I] |
| `T_peer` | Wait for a repair source's node reply before trying the next (record replies and the physics image wait `T_join_peer`, 4.2) | 1 s [C]: a round trip on an internet path with jitter; 250 ms failed every repair at about 240 ms of RTT (K4 R4') |
| `T_join_peer` | A join's wait for its source (4.5), and the least time before a donor serves one peer the same physics image again | 5 s [V: the two-process demo joined with it, @engine-architect] |
| `T_join` | A join's deadline from its start: until then its sources are asked again in turn (4.5) | 25 s, inside pe-app's 30 s `T_join` step (app.md 4) |
| `N_descend` | Descents per rung-2 attempt | 3 |
| `R_max` | Longest record a reply may name for pulling in pieces; a longer claim is refused (4.2, step 3) | 256 MiB, pe-world's `tree::MAX_RECORD_BYTES` (main 9f08c826; a test keeps them equal) [C] |
| `PIECE` | One piece of a record pulled in pieces | 64 KiB (`R_max` is 4,096 pieces, one request's `MAX_ITEMS`) |
| `B_serve`, `R_serve` | Serving budget per peer: burst and refill | 8 MiB; 4 MiB/s |
| `N_busy`, `T_busy` | `Busy` answers in a row before a source is rotated; longest wait one can ask for | 4; 1 s |
| `T_recur`, `N_recur_max` | Time within which a repeat counts; repeats before the event | 1.5 s; 3 |
| `B_evidence` | The largest replay evidence (`Cv`'s whole state, encoded) a bundle carries (6) | 64 MiB [I: the M1 fetch limit is about 6 MB, so a world that rung 2 can repair always fits] |
| `N_stuck`, `N_stuck_any`, `T_stuck_probe` | Refused repairs in a row before the ladder stops: with one key; with any key and no cure. The probe interval while stopped (4.3) | 3; 10; 30 s |
| `B_keep`, `B_bytes` | Bundles kept on disk | 50; 500 MB |
| `T_blend`, `T_fast` | Blend times | 100 ms; 40 ms |
| `E_small`, `E_snap` | Error thresholds | 5 cm or 10°; 1 m or 90° |
| `D_effect` | Delay of others' unconfirmed effects | 0 s |
| `T_effect_lag` | Greatest lag, from an effect's frame to the arrival of its cause, at which a new one-shot effect still plays | 1 s, the poor-link target [R] |
| `E_merge` | Pose tolerance within which a body only one side touched counts as unchanged after a merge (9.3b) | Set from the M1 headset tuning: at most the display layer's sub-visible threshold. 5 cm or 10° is visible in VR at arm's length [design-reviewer] |
| `R_merge` | `ρ`, the whole-world replay speed over real time, on one thread, every member must reach; the merge's two copies run on two threads, so it sets `D = (T + ρ L) / (ρ - 1)` (9.3a). **A per-world setting, fixed at genesis**, set by the preset from measurement with margin. Must exceed 1. A machine slower than its world's `R_merge` holds its vote at `A` until it holds the merged state, computed or imported as a snapshot (9.3a) [C] | 15 for the 200-ball pit, 5 up to 500 balls [I, the main PC only: measured `ρ` 20 at 200 balls and 5.9 at 500, idle priority, shared slots (9.3a)]. Final once the second PC is measured |
| `B` | Witness bound: a back-dated entry is witnessed if another member first held it at most this far past its stamp (9.3). WS-agree's | The acknowledgement interval plus slack: about 70-170 ms, 4-10 frames at 60 Hz [V design 8.2] |
| `T_merge` | Divergence of a line (a long compile, a branch) past which a merge replaces the ordinary rollback; late entries take the short path (9.7) | 2 s [R] |
| `G` | The gap: past it a player behind takes a snapshot and a package (9.7). A constant of the world's rules version | Per world, default about 100 s, the floor's distance on the starting curve [R 11-29] |
| `D_short` | Short-merge landing delay by the replayed span `T` (9.7), a step table in the rules version | `(T + ρ L) / (ρ - 1)` with `ρ` = `R_merge`, rounded up to whole cuts, floor `d0` = 0.5 s [R 11-29; design-reviewer F2] |
| `T_ready` | Batch age below which a short merge lands by the next cut's root vote, not by `Ready` (9.7) | About 8 s, provisional until the hold measurement (9.7) [R 11-29] |
| `G_short` | The largest age that takes the short path (9.7) | `T_ready` until group replay is measured to meet 9.7's sustained-cost condition, then `G` [R 11-29] |
| `I_short` | Short-merge batch length in cuts, by the late authors' lag (9.7), a step table in the rules version | Widening with lag; values unset until tuned [I] |
| `T_diverge` | Unconfirmed play after which the lines diverge | 60 s [R] |
| `E_cue` | Correction in view above which a visible cue is required | a hand's width, about 10 cm [R] |

## 15. Open points

- **For @design-reviewer:** the root-split rule (section 5); the vote-with-root proposal (3.2); rung 2 patching at
  the diverged cut rather than at `Cv` (4.2).
- **For @engine-architect:** S2 and S3 as in section 11.
- **For WS-world and WS-state:** R-H2, R-H3 and R-O1 (R-H1 is met by 4.2a).
- **For WS-model (@world-chunks):** section 9.5, the merge against finality, as model v2.
- **Witnessed entries, for M3** [R 11-29, @coordinator-opus after @fable-reviewer]:
  - the per-author closure's cost (9.3), to be measured on a real delay trace. v1 loses nothing, since a lone
    returner's own entries are never witnessed. In v2, over a gap of minutes, most authors have one late batch, so
    P-M5's protection mostly goes;
  - omission: a submitter can leave out another author's statement so that its own entry wins the pin. A candidate
    rule is that any member of the returning line may add statements before the verdict.
- **Section 9 r3, settled by the coordinator**: the read-write seeds;
  the reference merge, defined on whole-world replays; `Overridden` as a report, final verdicts unchanged; the
  domain rule, with the cost experiment gating any promise of merge speed; the two-stage merge with `D` a function
  of the log at `F_M`; overrides in `[F_M, A)` accepted within `D`; the returner's play during `D` kept.
- **For @design-reviewer, in r3** [I]: "changed" as written, and a body changed by contact (9.2); the dispositions
  of `replay`; the witness's receipt frame (R-M1); stage 2's partial re-stepping (9.3a); the 1 s check of 9.3b.
- **Section 9 r6, the single pass** [R 11-28, @fable-reviewer's design; C 11-28 on the open points]: two copies
  stepped once, with put-backs from exact recorded read sets, replace r4 and r5's admission tests, `N_unw`,
  `MergeBudget`, `D1` and `D2`. Outcomes compared strictly; count caps imposed both ways; a put-back may partly undo
  a delete; scripts like physics; `D` in its two-thread form; an entry and its re-issue count once.
- **Section 9 r7, settled** [R 11-28]: a line through a merge's landing takes `S_A` (r7's provisional phase, until a
  cut at or past `A` is final, is gone in r8); a merge across an earlier landing puts back that landing's change set,
  the first to land keeping its version (@fable-reviewer's design); one merge in flight at a time, a later one
  deferred and held until it lands, within `2 × merge_window_s`; a lapsed hold refuses the merge as `MergeLapsed`, its
  line kept as a branch.
- **Section 9 r8, settled** [R 11-28]: `A` is the frame of the first final cut whose heads include `q` matching
  `Ready{M, X, root}` entries from the electorate frozen at `F_M`'s epoch, once current voters holding that `W` form a
  quorum, and `D` is only an estimate; `ElectorateGone` and `RootsDiffer` (3 consecutive grid cuts) end it; the pair
  steps final entries only, so r7's provisional phase is gone; `S_A` is a diff, with motion and physics data, and is
  also the change set a later merge puts back; tables count as keyed rows, and the branch record follows its own rule;
  a `Branch` inside the gap is replayed in both copies.
- **Superseded by r6: settled by the coordinator for r4 and r5**: runs of one chain,
  decided by an exact procedure; no locality skip; a budget of `N_unw` tests per chain, with `MergeBudget` past it;
  a combined test first, applied at `A1`, and the per-run procedure at `A2` only if it fails; a failing entry is
  refused and the rest of its run tested again; `R_merge` a per-world setting.
- **Settled by the coordinator from the measurement**: `N_unw` = 16 tests per chain (superseded by r6);
  `R_merge` 15 for the 200-ball pit and 5 up to 500 balls, final once the second PC is measured; no credit for a
  replay of `theirs` started before `F_M`. `D` is both the width of the `[F_M, A)` override window and the
  time the returner sees the merged world while others do not (both reviewers, r3).
- **For @world-model and @engine-architect:** R-W1, world and line identity under one origin (9.6).
- **Settled by the user**: the back-dating rule (9.3); components on deleted
  objects (R-O1); branches after a minute and the later merge (9.4); the visible-error and visibility targets (8).
  Then files 18-20: no world owner, rejoin merges with both admins' consent, admin lists unioned, one origin
  (9.6).
- **Settled by the coordinator:** untouched groups need to be deterministic,
  not bit-exact (9.5), both at 20:40Z; M1's logic edit compiles in under 2 s.
- **Limits to check before worlds grow** (M2): a rung-2 fetch must finish within the shorter of `W_fg` and `T_keep`,
  about 6 MB or 3,000 objects at the default serving budget [I] (4.2); `Replica::hold` and requester-built proofs
  lift it. The root-split pick from `n = 4`: "most voters hold" and the full voter set (5, steps 3-4).
- **With the user:** nothing open for WS-diverge.
