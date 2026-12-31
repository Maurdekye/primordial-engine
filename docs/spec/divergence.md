# Divergence and recovery (WS-diverge)

Status: v2.0, 2026-12-10 (v2.0, M2 F6's rekey: sections 3-7 rewritten for frame signatures' pair states, the
recheck, a world taken and standing episodes; the vote, final cuts, root splits, the join from a cut, the refresh,
the resync and the stop rule are gone). v1.12, 2026-11-25 (v1.12: blobs and records past the reply budget are named and pulled, 4.2 step 3;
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
- **It builds four things** (M2 F6):
  1. detection: frame signatures' pair states show a desync, the same set with different roots (section 3);
  2. the ladder: check myself by re-running my own history; take the others' world as the odd one out or when I know
     I couldn't apply a late action; otherwise the desync stands until a player chooses (section 4);
  3. the fault bundle: a self-contained, offline-replayable record of each episode (section 6);
  4. the counters (section 7).
- **It also hands WS-render the display layer's requirements** (section 8): corrections are blended, a player's own
  hands and what they hold are never corrected, one-shot effects fire once.
- **M2 builds the merge engine v1 and M3 v2** (section 9): one pure function, a three-way merge at main's final
  frontier [C 20:05Z]. It is drafted here for WS-model to model before anything is built.
- **What it needs from the seams** (section 11): pair states from frame signatures, a recheck through the re-run
  queue, a signed image held and imported, tree nodes and object records served by hash, and a guarantee that equal
  roots give equal futures.

## 1. Scope

**pe-diverge does:**
- read the pair states this machine is in, and run a desync's episode (sections 3-4);
- run the repair ladder (rungs 1-2; 3-5 in M3);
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

- **Root:** the hash, 256 bits, of the replica's whole state at a frame (S1, S2). The tree under it runs from the
  world to cells to objects (file 11, 3.2).
- **Signature frame, frame signature:** a frame at every `sig_every` (a world setting), and what a member signs there:
  the frame, the digest of the set of entries its state applied, and its root (3.1).
- **In step, desynced:** two members whose newest frame both signed has one digest and equal roots are in step; one
  digest and two roots, desynced from that frame (`since`, k) until a later frame matches. The last frame they were in
  step is j.
- **Episode:** from this machine's first desynced pair until it has none (4).
- **Group:** present members every pair of whom is in step at or above the latest `since` of my pairs, each pair at a
  frame of its own (4.3).
- **Settled frame (h):** the frame below which no honest entry still arrives; records below it are final (replica.md
  14.1). No machine is a host, and there is no shared "now" (the user's engine facts, 2026-11-30).
- **Line:** the history a session's members share; a world branched or rejoined starts another (9.6).

## 3. Detection (M2 F6: frame signatures)

The vote, its final cuts and `RootSplit` are gone (F6). A divergence is now found by comparing frame signatures, and
nothing in it assumes a host or a shared "now" (the user's engine facts, 2026-11-30): each machine judges itself from
what it holds.

### 3.1 Pair states

- **Signatures** (S2 `sig_points_due`, design note 2.3): at each signature frame (`sig_every`, a world setting, 2 s by
  default, rounded to the cut grid) a member signs the frame, the digest of the set of entries its state there
  applied, and its root there, once no rollback can change that state any more (below its rollback floor).
  pe-agree exchanges them.
- **Pair states** (S3 `Agreement::pair_states`): for each pair of present members, the newest frame both signed
  decides how they stand:
  - `InStep { at }`: a digest matched and the roots were equal;
  - `CatchingUp`: no digest has matched for a few periods: one of them lacks entries. Not a fault;
  - `Desynced { since, roots, last_in_step }`: the same set gave different roots at `since`. **This is a desync.**
- **What pe-diverge reads** (`Diverge::on_pairs`, from pe-app each tick, after `tick`): the pairs it is in, with the
  present set (`set_members`) and the session's line (`set_line`). A pair of two other members opens nothing here.
- **An episode** opens at my first desynced pair, keyed by that pair's `since` (k). A pair leaves the episode only
  when it compares in step again at a newer frame, or its peer has left the present set; a pair that reads `Unknown`
  (after a re-base) stays [V `tests/desync.rs`]. The episode ends when no desynced pair is left.
- **Re-signing** [@engine-architect's conditions on Q1]: after a swap, a member re-signs a frame whose root changed
  under a higher revision (pe-replica's `sig_signed` keeps each signed digest with its root, and the thinning past 10
  frames stays). An episode never relies on re-signing to end: only a newer frame in step ends a pair.
- **While a late entry's re-run runs** (M3 A8, 1c-1; `ReplicaImpl::exact`). The live line lacks the entry until the swap,
  and for a long absence that is minutes. A state is still signed when it is exactly the set its heads name: for each
  chain it applied, every unbroken run of entries lies on the source's path (each entry names the one applied before
  it, and the run's last is the path's at its seq), and the places it didn't apply are exactly those the source doesn't
  serve on purpose (void, or held by the member filter), each missing one and no applied one. So a late entry past its chain's head stops
  nothing: the head there is lower and says so. A member that has the entry signs another digest, and the pair reads
  `CatchingUp`; two members that both wait for the re-run go on comparing. Nothing is signed where the live line applied
  a later entry of the late one's chain, a branch a fork's choice has left (also with the winning branch's next
  entries applied on top), or an entry a late void or kick has since taken out. Nor, at or above the lowest pending
  change, while one of them shows in no head: the replica's own (its member's code commit, a late module), a late change
  of who is a member (a kick, say: the entries it keeps out are held places, so a state without them names the same heads
  as one that has them; the source says so, `EntrySource::take_members_from`), or a fork's choice that took a chain off a
  branch the live line had applied. A change of who is a member that the live line took inline, behind what a running
  job had read, holds everything from that job's swap, whose copy lacks it, to the follow-up's. One below my import
  holds everything from its arrival (or from an import that lacks it) until a history fetch or another import brings it
  in (`EntrySource::member_changes` picks them out of what my world lacks), and pe-app's coalescer never holds one back.
  One a fork's choice takes out below my import holds nothing: no entry is lacked, so nothing would ever end the wait. The fork's choice is noted as it is reported: the source names
  the place only while it keeps it in memory, and a long re-run outlasts that. A place it no longer names passes
  otherwise, as no fork is followed so far back (`REFORK_WINDOW_S`). Before, every
  frame at or above a pending late entry waited for the swap.
  **Which absences this covers.** What a returner did last before its return must come later than the live line can roll
  back to (`on_loop_cap`, 1 s): what comes sooner goes in at once, above everything earlier of its chain that waits for
  the re-run, and then nothing is signed or served until the swap, as before. The backlog comes oldest first, so it is
  covered if it takes over a second to arrive: from about a minute away at 20 Mbit/s, at 2 MB a minute of play [I]. A
  shorter one's merge takes seconds. And what the returner does after its return must not go on that chain (1c-2): until
  then it has the same effect, however long the absence was.
- **First-time signatures owed in bulk** [S1, @coordinator-opus's ruling, step 3]: when more than 10 frames are owed
  a first signature at once (a member back from an outage), only the newest and the multiples of 10 x N are signed,
  and the rest count as covered, as re-signs past 10 are. They still go oldest first (newest first is deferred).
- **A late mismatch** (`SigEvent::Late { in_step: false }`: two members signed a frame differently below a newer frame
  they agree on) changes no pair. pe-app counts it (`SimStats::sig_late_mismatches`, which should stay 0) and says each
  once on the console, with no notice.

### 3.2 Kinds of desync

pe-diverge only sees "my root is not theirs at a set we share". It learns which kind of fault from what cures it:

| Cured by | Kind of fault (file 14, 2.3) | Example |
|---|---|---|
| Step 1, the recheck (rung 1) | Transient, in live state only | A bit flip in a body; a replay-order bug that does not recur |
| Step 2, a world taken (rung 2), once | In this machine's kept state, or a late action it couldn't apply | A corrupted saved state (F4); an entry that arrived after the state it belonged to was gone |
| Step 2, then it recurs | Computational: this machine computes differently | A build or CPU that differs (F1, F3); a logic module that behaves differently (F2) |
| Nothing: it stands (step 3) | Undecidable from here | One against one with both self-tests passing; no single largest group |
| Not by repair | State outside the hash (F5) | Shows as two equal roots whose futures differ. Section 10 requires it never to exist |

## 4. The repair ladder (M2 F6, design note 4.3; the user's ruling U1 (a))

An episode runs three steps [R U1 (a)]:
1. **Check myself:** re-run my own history from before the desync (the recheck, rung 1, 4.1).
2. **Take the others' world** if the episode shows I'm the odd one out, or I know I couldn't apply a late action
   (rung 2, 4.2 and 4.3).
3. **Otherwise it stands:** shown to the players, and nothing runs until a player chooses (4.3).

Throughout, the machine keeps simulating and drawing: no step pauses the local user [R]. The display layer blends
whatever a repair moves (section 8). As built, the episode's steps are `Check`, `Checking`, `Settling`, `Decide`,
`SelfTest`, `Taking` and `Standing` (`crate::desync`). Health reads `Repairing` only while a rung runs (`Check`,
`Checking`, `Settling`, `Taking`); a standing episode is a steady desynced state in which settled reads go on, with no
flag [C].

### 4.1 Step 1: the recheck (rung 1)

1. **From where:** the lowest `last_in_step` of my desynced pairs, or their lowest `since` where none was ever in step.
   pe-diverge calls `Replica::recheck(from)` once per episode [@engine-architect].
2. **What runs** (pe-replica, replica.md 14): a change at `from` with no new entry, through the re-run queue, so it
   composes with a job running or pending. The job starts from the newest kept state at or below `from`, below the
   time floor too, and re-steps my own entries to the present on a copy. `NotKept` when no kept state can be its base.
3. **What it reports** (`RerunStatus::recheck`: `from`, `done`, `changed`, `failed`):
   - `changed`: the copy's roots differ from those my live line recorded or signed at a frame it passed. The swap
     brings the re-stepped history in, and the members re-sign. The episode waits `t_settle` (10 s) for my pairs to
     compare in step at a newer frame: a rung-1 cure, with no bundle.
   - not changed: the recheck reproduced my state, so my history is what I computed. A recheck alone installs
     nothing (`Installed::Twin`), so a donor's state stays servable.
   - `failed`, `NotKept`, or nothing within `t_recheck` (30 s): the rung failed.
   A recheck whose job can't even start ends `failed`, never waits.
4. Not cured: step 2 decides (4.3). After `NotKept`, a world taken is asked with no floor (4.2).

- **Network:** none. **Cost:** the re-run from the base to the present, off the frame loop.

### 4.2 Rung 2: taking a world, and the pull

**Taking a world** (M2 F6). pe-diverge emits `Action::TakeWorld { from, at_least }`, the members to ask in order and
the frame the image must be at or above (the episode's `since`, k; none after a recheck answered `NotKept`
[@fable-reviewer]). pe-app runs it as a history fetch (4.5c, M2 A4): it asks each member in turn for an image at a
signed frame at or below its take bound, my live frame, waiting while that bound is below `at_least`. The
image is pulled as below and becomes a re-run job's base (`Replica::rerun_from_signed`), so my live world stays mine
until the job swaps in. The swap is the take (`Diverge::world_taken`).

**Agreement starts again from the world taken, in the tick it goes live** (M3 A8, 1c-4; `Sim::rebase_taken`). The image's
frame is then the first the replica has any history of. An action stamped below it can still come, from a member that was
away: agreement tells of it (`AgreeEvent::BelowBase`), and its history is fetched as a joiner's is (4.5c). Without the
re-base nothing told of it, and this machine lacked that work for good.
- *Not before the swap:* until then the live world still steps, and rolls back to, frames below the image.
- *The image was at or above `kept_from` and the last base when it was asked for,* so what lies above it is in memory, or,
  after a long re-run that `kept_from` has passed meanwhile, on disk (1f). What is linked stays linked (agreement.md 5, a
  re-base in place).
- *Nothing is re-run for it:* only frames whose entries differ are reported as changed, wherever `kept_from` is by then
  (`Agreement::rebase_live`). Reported from its frame, a re-run longer than memory reaches back would start again as it
  ends, for ever on a machine that is slow enough to need the take [@engine-architect].
- *It takes one call on the simulation thread* (`SimStats::take_rebase_max_ns`; measured by pe-agree's
  `measure_a_base_ahead_after_a_long_take`) [@design-reviewer]. Where the chains can't stay linked, which is rare, that call
  is long, and the console says so and why.
- *Without a member table* the job is dropped before it can go live.
- *A kick or an admission that came in below the image after its heads were checked* would be forgotten there, since the
  member table starts at the image. So the job is dropped, before the advance that could swap it in, and a world asked for
  again (`Sim::check_taken_members`, `SimStats::takes_dropped`).
- The same goes for a catch-up's take (replica.md, M2 S1), which asks below the settled frame, where nothing late comes.

Tests: sim.rs `work_done_while_away_reaches_a_member_that_took_a_world_meanwhile` and
`a_world_taken_that_lacks_a_late_kick_is_dropped`; pe-agree's node_tests/base_ahead.rs.

The episode then waits `t_settle` for my pairs to
compare in step at a newer frame: a rung-2 cure, with a bundle naming the sources. A take that fails at every member,
or doesn't bring the pairs in step, leaves the episode standing (`TakeFailed`).

**The pull** ends in a state at a signed frame with exactly the signed root. A joiner's is whole: every leaf and the
physics image, imported from empty (4.5c). A take's, and any history fetch's, brings only the leaves that differ from a
state of mine, so its cost follows what differs and not the world (Isolation Invariance, step 18):
- **The state compared with** (`Replica::pull_base`) is mine at the image's frame if it is kept, else my newest keyframe. It needn't
  be the same moment, since the signed root decides about the whole; an older or newer one only makes more leaves differ.
  In 2026-12-17's measurement a state at exactly that frame existed in 1 of 3 takes, which was the reason not to build it.
- **Its tree is built beside the driver's thread,** and the first request waits for it.
- **The replica patches the leaves onto that state** (`Replica::rerun_onto_own`), on the job's thread. There it first hashes my
  rows again: a wrong kept hash would have hidden a difference, and the root would take it as it is.
- **The physics come by group.** Below a domain lies the tree of its physics (pe-physics.md): what the world steps by, each
  static body, and each group of moving bodies that touch or are joined. The descent goes down it as down the objects, and
  ends in bodies whose groups differ. One request names them (`GroupsRequest`), and the answer holds those groups whole
  (`Replica::physics_part`). My replica puts them in place of its own (`Replica::take_groups`), beside the driver's thread.
  - *Bodies a group of mine loses:* where a group of mine that is replaced also held a body the answer says nothing about,
    that body is asked for too, at most `GROUP_ROUNDS` times.
  - *Checked twice:* the physics put together must hash to the signed `physics_global` before any world takes them. That
    takes the hashes kept with my groups as they are, so the job then hashes the world built from them, every body anew.
  - *What the hash leaves out:* the order in which a group's contacts are listed, that of a mesh contact's kept triangles,
    and the name that marks a mesh's back. A donor could choose those. The name passes only on a mesh made right after
    another mesh.
  - *The whole image instead,* as a joiner's: from a donor that has its physics only whole, where most bodies move, where
    the names pass one request, where the hash is wrong, or where the part's bodies would copy more bytes of meshes than
    16 MiB and than 16 times its size (`groups_to_whole`). A mesh counts there once for each body that has it.
- **If that fails, or the root isn't the signed one,** the fault may be mine: the same donor is asked again, for everything.
The rest of this section is the pull's machinery, written when rung 2 descended toward a final cut `C`. Read `C` as the
signed frame and its root, and "voters" as the members asked. The leaves that differed reach the bundle by a compare of
its own (6) [C].

1. **Choose a source:** one of the voters of `C`, the members that hold its root. Prefer the lowest measured
   delay; on a timeout of `T_peer`, the next one. A source is trusted for nothing: every byte is checked against
   `C`'s root, so a lying or faulty source costs time, never correctness.
2. **Descend the tree.** My own tree's kept hashes are taken as they are, and the job rehashes it before it patches
   anything (above). Ask the source for the tree nodes under `C`'s root (S2 `Tree::node`, served by the
   source's pe-diverge over the repair lane), and compare them with my tree at my root at `C`. Every node the source
   sends must hash (`Node::hash`, S2 v1) to what its already-checked parent named, starting from `C`'s root, and an
   objects-trie node must lie under the prefix asked for: a lying source is caught at its first false node, and the
   next source is asked. Descend only into children that differ. At the leaves are the differing objects and tables.
   - **An object comes with the descent.** Where one object is all there is under a path asked for, the source sends its
     record instead of its leaf node, so it takes no second question. The record must hash to what its checked parent
     named, as a node does: a false one ends the pull from that source before anything reaches the import. **Only what is
     lacked is sent:** where the member has objects of its own under that path, that one may be among them, so it asks for
     the bare node there, and for the record only if it differs.
   - **Several requests are under way at once,** up to `window_bytes` in all, each thing asked for counted as
     `item_guess`. One at a time, a pull waited a round trip for every 64 objects: about 130 for 4,000, longer than the
     bytes take on most lines. Requests are numbered (`re`), and every reply names its request.
     - *A whole state's pull asks for all below a path at once* (`Reach::Below`), so it doesn't wait for each level of the
       tree either. The source sends every node before what is below it, and what a node shows to be wanted is taken from the
       same answer. Such a request counts as `answer_max` under way.
     - *A repair asks for a few levels at once* (`Reach::Near`): only its own tree tells what it lacks, but by cell a tree has
       many levels. With a round trip for each, a pull over a slow line takes so long that the world is old when it arrives, and
       the next late action may reach further back than the member still keeps. The source answers the paths asked for, and
       sends along the nodes nearest below them: as many bytes as those took, and at least 16 KiB. The repair takes from it what
       it finds to differ, and asks for the rest.
     - *An answer to a number that isn't under way changes nothing.* A new descent or another source gives up all of them,
       and the numbers go on over all pulls.
     - *`Busy`* puts back only the request it names. Several refused at once count as one refusal.
     - *An answer is several replies,* each saying which of how many it is. The lane keeps no order, so they are taken in
       theirs, and one that comes early waits. Those waiting hold at most what all honest answers together can be,
       8 x (`answer_max` + 2 x `reply_budget`), 32 MiB: past that the source is left (@design-reviewer).
     - *At most 8 requests* are under way, and a source makes no more answers than that for one member at a time.
     - *An answer stops* with the reply that takes it past `answer_max` bytes, so no request makes a source send more than its budget allows. What
       it left open is asked for again. A source whose answers bring nothing
       `BARREN_MOST` times in a row is left.
   - **The source makes its answers beside the simulation's thread** (`Replica::with_tree`): their size follows what was
     asked for.
   - **Shapes:** the objects trie is addressed by nibble prefix (S2 v1), so two tries of different shapes are
     compared prefix by prefix. Where one side has a leaf or a path-compressed segment and the other a node with a
     different prefix, the difference is structural: everything under theirs is fetched, everything under mine is
     removed, and what both have is fetched, not removed.
   - **Bounds:** at most `node_request_paths` paths and `record_request_keys` keys per request; a larger answer is
     split into replies of at most `reply_budget` bytes and `MAX_ITEMS` things, and partial replies are collected until the request is
     answered. The descent needs no node cap: a node is taken only if it was asked for, only once, and only if it
     hashes to what its checked parent named, so no source can make a member take more nodes than the target tree
     has. The hash check is the bound, also for a member with no tree of its own or one far smaller than the target.
   - **Serving budget:** a source serves each peer from a byte bucket of `B_serve` that refills at `R_serve`. It
     answers a request while the bucket is above zero, and takes the reply's bytes from it. Past that it answers
     `Busy` with the wait until the bucket is above zero again, never "not held" (@shader-reviewer and
     @design-reviewer, re-review Medium A). A source still serves one physics image per peer and root.
   - **Pacing:** the requester keeps its own copy of each source's bucket, taking each reply's bytes from it, with
     half the burst and a rate a quarter lower to allow for the two clocks and the network's jitter. It holds back a
     request the source would answer `Busy`, counting what is under way as if it had come. A held-back request is not a silent source. So an honest repair is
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
     asks again or a reply to it moves, within the donor's limits below ("A source that is alive is waited for"). A
     join's or a resync's fetch can so outlast `T_keep`.
   - **With no root of mine at `C`** (S2 v1.2 `Finalized::Damaged`, gone in F6's cut retirement, 2026-12-17, or
     `RootError::Damaged`: a frame from my floor up to `C` is no longer kept, which only S3's time cap does, for a
     member more than `T_diverge` plus `T_keep` behind):
     nothing is diffed. Every leaf and the physics image are fetched, nothing is named absent, and the replica
     imports the whole state from empty, as a joiner does [pe-seams RULINGS, S2 v1.2 round 3]. Diffing against the
     floor's root instead is a later optimization.
   - By cell the tree of 400 things in a row is about a dozen levels deep. Where one of them differs, the pull takes three
     round trips, and where all do, five.
3. **Fetch** the records of the differing tables, the config and the objects that didn't come with the descent. No reply
   repeats the nodes above a record: the member has checked them on the way down, and puts them with it for the import
   (`Record::proof`), which checks every record up to the signed root again. Reject any record that does not check, and ask
   the next source for it.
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
       - Pieces aren't kept across attempts, so an oversize record must come whole within `T_serve`: a 42 MB
         tombstones table needs about 1.2 Mbit/s.
       - A join's carried bytes must fit in `T_serve`: about 37 MB at 1 Mbit/s.
       - One record's blobs must fit one reply's names: at most `MAX_ITEMS` (4,096) and `MAX_NAMED` (256 MiB). A
         record past either can't be served: the source notes the refused reply, and the requester's rung fails
         at every source (@design-reviewer's L1 on 8e3d7086). No table's rows reference simulation blobs today
         [I]; an object's script fields could.
       - One repair's or join's carried blobs must total at most `R_max` (about 273 meshes at the 960 KiB cap): past
         that, every source's reply is refused as its fault, and the rung fails, blaming its sources (at n = 2, the
         one source). That's the trade for bounding a lying source (@design-reviewer), and well inside
         what `T_serve` carries on most links (256 MiB in 5 min is about 7 Mbit/s).
       - Skipping blobs the requester already holds is not done: it needs an S2 call to ask the replica, so a repair
         pulls them again [C].
       - A source exports a record's blobs, or an oversize record, once per peer and key, so a tombstones table
         holding many meshes costs it one copy of them per pulling peer.
4. **Patch** my state at `C` with the records (S2 `import_at_cut`; `import_signed` at a signed frame since F6's cut
   retirement, 2026-12-17). Its root must now equal `C`'s. If it does not,
   the patch is incomplete: descend again, fetching every leaf this time, at most `N_descend` times, then fail the
   rung. The replica re-simulates to the present within its budget and answers `Pending` meanwhile; pe-diverge asks
   again on each tick, by `Replica::import_again` (no peer is timed out while it waits). Then `finalize(C)` again moves
   `Cv` (`finalize` went in F6's cut retirement).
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
- **A source that is alive is waited for** [C, the user's C2 (a): a slow import that is still alive isn't given up
  on; v0.2.1, the 12-21 two-player test's point 7]. pe-net delivers a reply only whole and never loses one, so a reply
  that hasn't come from a live source is still on its way, behind that machine's own entries on a busy link. Asking
  again would only queue a second copy behind the first. What counts as a sign of life differs on the two sides:
  - *The puller* leaves its source `T_join_peer` (5 s) after the source's last sign of life: its last answer, more
    bytes of a reply arriving (pe-net's `LinkStats::repair_in`, transport.md 4.4), or any message of its on any lane
    (`Diverge::heard`). It leaves it anyway `T_join` (25 s) after the last answer or the last byte of one: a source
    that is alive but sends nothing of what was asked. While bytes keep arriving only the outer limit ends
    the pull.
  - *The donor* closes a peer's serve `T_join` after its last movement: the offer, the peer's last request, or the last
    change in what this machine still owes it (`repair_out`, `repair_owed`). The peer can't ask for the next part before
    this one is in, and on a slow machine it may be at work for seconds before it asks: it makes its own world's tree
    first, and puts the groups it got into its own physics. The donor too may take seconds between the ask and the
    offer. The peer's other messages don't count: a member that plays but asks for nothing needs no serve. The cost: a
    finished pull's state is held 25 s instead of 5 s.
  - *The outer limits.* A donor ends a serve `T_serve` (5 min) after its first request, whatever moves: that is what
    stops a peer that asks for ever from holding a state. At 1 Mbit/s it is about 37 MB. A puller leaves a source
    `T_serve` + `T_join` after it first asked it, whatever arrives, so that an honest donor's last reply can still land:
    `repair_in` counts all the source sends on the Repair lane, its own requests too, so bytes alone don't show
    that it is answering.

  A pull that gives its source up says in the log what it was waiting for and how long each clock ran, and a donor logs
  the size of each physics image it serves. Before, a join whose only donor's physics image took more than 5 s failed
  ("no source served the image"), which is how the friend's two VR joins ended [V, their counters: 15 requests, 15
  replies, the last one stale]; and a donor closed every serve 25 s after its first request, however steadily the pull
  moved. The cost: with other donors left, a live one that never serves holds a pull 25 s instead of 5 s.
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
    pe-app's held start covers it (app.md 4). Holds above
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

### 4.3 Step 2 or 3: who takes whose world

When the recheck didn't cure the desync (`Decide`), pe-diverge first writes the episode's bundle (rung 0, once, with
the replay evidence, section 6), then decides, in this order:

1. **A script module this machine can't run** (one the world names that it lacks, or whose build failed here,
   `Diverge::module_build_failed`): the episode stands (`Standing::Module`), at any `n`, and the notice names the
   script. A gone module takes no world: the world it would take names the same module [C].
2. **A late action this machine couldn't apply** (its replica reports it: `RerunStatus::unapplied_from`, a lost change, and
   a module that was gone and has since arrived counts too [C]): a failed self-check. It takes the
   desynced peers' world at any `n`, with no prompt, and if none of them gives one, that of any other present member that
   isn't in step with it nor only joining. Two that lack the same action can be out of step with each other, while their
   pairs with the member who is whole only read "catching up"; asking the desynced alone, the two asked each other for
   good [V `two_that_lack_the_same_action_ask_whoever_is_whole`]. Such a machine also serves no state at or above that frame, so
   nobody takes a world lacking it [C, condition 3]; an ask with a lower bound below it is served a state below it
   (`hold_at` passes over the rest).
   While a machine checks itself (step 1, or its physics self-test), an ask for a state above the last frame in step is
   told `NotYet` (`Diverge::waits_for_check`), and so is one until the pairs have compared again after a check that
   changed something; asks that stood then are dropped, so no hold begun on the wrong state answers them [V
   `a_member_checking_itself_gives_no_world_yet`]. Two members that went wrong alike are in step with each other, so the
   third, who is right, is the odd one out, and would take their world if its own check ended first. It keeps its world:
   its fetch ends once nothing wants it, unless it has accepted an image [V pe-app's
   `two_wrong_alike_correct_themselves_and_the_third_keeps_its_world`]. An asker waits 20 s in all at most
   (`CHECKING_MOST`), below pe-app's `T_JOIN`; one with another member left to ask goes there at once. **Not covered:** a
   world whose parts are already being pulled when the check starts still goes in, and the next comparison finds it.
   The same serving guard (not the self-check) covers entries a machine holds that its world lacks
   (`RerunStatus::lacked_from`: a joiner's late entries below its import, until its history fetch's swap brings them
   in; for good once it gave that fetch up with no member keeping the history). Its images are refused from the
   lower of the two frames (`desync::unservable`) [S1, @fable-reviewer's no-keeper case, @engine-architect's shape]:
   once agreement no longer shows it those entries, its hold's own check (`entries_past`) stops catching them.
   An ask whose lower bound is at or above that frame is not refused at the ask [S1, @coordinator-opus's ruling (c)]:
   it surfaces, and the driver's hold answers it (`HoldAt::Lacking`). pe-app answers `NotYet` with a fixed wait while
   a history fetch, take or catch-up that brings the lack in is under way, since such a donor usually serves within
   seconds (a history fetch whose holders stay silent asks them again, and can take over half a minute) and a
   `NotHeld` would make its asker drop it for good, and `NotHeld` otherwise. Whatever the driver names,
   `serve_image` refuses a state at or above that frame (`NotHeld`).
   **The last one left goes on without it** [V pe-app's `whoever_is_left_with_a_hole_*` and
   `a_player_cut_off_for_a_moment_lets_go_of_nothing`]. A player came in while another was cut off, and heard of what
   that one did only through a third, who then quit or crashed. Nobody can give the world those actions belong in any
   more. Refused for good, the one who was cut off could never come back, nor anybody new come in. So, asked for its
   world, such a machine lets go of what it lacks and gives it (`Replica::start_over`, replica.md 14.3; pe-app's
   `Sim::start_over`).
   - **When** (`image::left_alone`). Every other present player has left, or hasn't been heard for 30 s while somebody has
     been asking for 10 s, with less than 20 s between two asks: whoever joins asks the crashed players too, who still
     count as members, and waits 5 s for each. Those who are only joining don't count (`responding::Joining`). Whoever asks
     while they play does count: what they did alone may be what the world lacks, and let go of, it would be lost to them
     once they took that world. With somebody heard in the last 5 s everything is as above; in between, and while a world that somebody has
     given comes in, the answer is `NotYet`. A fetch or a take nobody has answered yet doesn't count: it asks those who are
     gone, or are only joining, and alone this machine starts one after the other. It is dropped then. The 10 s are for a
     machine that was cut off itself: the first to ask may link to it before the others do. Without an ask nothing is let
     go of, nor while a state is being put together for somebody (`Sim::joiner_waits`).
   - **While this machine takes a world itself,** somebody who is only joining is told `NotYet` (`Diverge::set_joining`), as
     they have no world to swap. The driver hears of it (`ImageEvent::JoinerWaits`), and lets go as for any other ask; the
     take ends with that (`Diverge::started_over`). Anybody else is refused `NotHeld` as before. The one left with a hole is
     out of sync with those who are gone and asks them for a world every now and then, so every joiner's ask could meet
     that.
   - A joiner asks for a state 10 s back from when it began, which no machine that started its world over since can give. So
     once a donor has been saying `NotYet` for 10 s, it asks for its newest state, a second back (`image::Joiner`). It
     waits 30 s for a donor. If a player crashed only a few seconds before it asked, that isn't enough, and it has to join
     again; by then this machine has started over.
   - **Nothing is deleted.** Agreement starts again from the present world, as from a world taken (`rebase_live`). If
     those actions come after all, they lie below its base, and the history is asked for as for any late action.
   - **Its price:** the heads now name actions the world doesn't have. Somebody whose world has them is out of sync with it
     once they meet, and one of the two takes the other's world. Which one isn't sure: the check that a world leaves nothing
     out goes by the names, so whoever did those actions alone, and was cut off while somebody else was let in, can lose them
     then. The admission rule planned for v0.4.0 has to cover it. Here, `Replica::world_has` counts them as present, since it
     goes by the names too: this machine refuses more worlds than it has to, never fewer. Two players who both lack the same
     actions and are linked to each other each hear somebody, so neither lets go.
   - The log names each such chain, from which action to which the world goes without, and the last one known of. If the
     replica can't, it says why. The last action it lacks of a chain is named by its place there
     (`EntrySource::path_id`), as nothing keeps the frames from before this world's own start, and most of what it lacks is
     from there. Once that action has left memory it can't be named, and the refusal is for good. The last linked action of
     every chain stays in memory, so this isn't expected in play.
   **A history this machine gave up for good is such a lack too** (`Diverge::history_given_up`, told by pe-app as it gives
   up the hole): a failed self-check, and the desynced peers' world is taken at once. It knows what is wrong, so there is
   nothing for its player to choose, and with two players there's never a group to be the odd one out against. It counts
   until a world went in or the episode ends in step. What merely isn't in yet (`lacked_from`) still takes nothing.
   Its take is a patient one: a member that doesn't answer within 5 s is asked again, and its late offer still counts, until
   30 s have passed (`Joiner::take`, pe-app), as for a history fetch. The others may be busy with the same late actions, and
   this machine has no other way back. Every other take passes such a member over.
   A `NotYet`, however late, starts that member's `T_join` again, for 3 minutes (`TAKE_PATIENCE`): it is at work on a re-run.
   Each ask names the newest frame, a second back: a member that has just re-run a stretch can give no state in it for a
   while, but a newer one, and this machine's own last second may not be there yet. An offer that lacks an action held here is
   turned down as ever, and asked for again up to 4 times (`SHORT_TRIES`). The take goes before this machine's other
   fetches: a history fetch without an image yet ends, and is taken up again if the take fails; any other take is waited for,
   with no failed take counted, and nothing new is asked for meanwhile.
3. **Otherwise, the others' grouping** (from the pair states I hold) [C, after @fable-reviewer]: the
   other present members are grouped by being in step with each other at or above the latest `since` of my desynced
   pairs.
   - **Every pair directly** [R, the user's pairwise rule; the full review's recovery
     finding 2, at main 3bdefa438]: in a group, every pair is in step at or above that `since`, each pair at a frame of
     its own (A-B at 240, B-C at 360 and A-C at 480 make a group of three). A in step with B and B with C, with A-C
     unknown, catching up, desynced or in step only below it, is no group of three: the largest groups are A-B and B-C,
     tied. The groups are the largest such sets (maximal cliques), so a member may be in two (A with E, and A in A-B-C:
     A-B-C is still the single largest group, without E); mine is the largest I'm in. An incomplete chain isn't dropped
     to promote a smaller group: A-B-C as a chain beside E-F leaves three groups of two, so no single largest group.
     pe-diverge finds them by Bron-Kerbosch over bit sets, each qualifying pair read once, at most about 18 groups
     under the 8-member cap. Before the fix a walk followed chains of matches, so D took A-B-C's world on A-B and B-C
     alone.
   - **The odd one out:** nobody is in step with me, and there is exactly one largest group, of two or more. I take
     that group's world, asking my desynced peers in it first. Not while a present member's pair with me is still
     undecided (none of desynced, in step at or above that `since`, or catching up: its signature in flight): the
     decision waits up to `t_pairs` (4 s, two signature periods), then goes as the pairs stand [@fable-reviewer's
     item 4].
   - **Alone, with no single largest group** (one against one at `n = 2`; me against two groups of two): the
     self-check runs, once an episode. The physics self-test (`Action::RunSelfTest`, pe-app's: a fixed scene's digest
     now against start-up; one that never answers within `t_recheck` counts as passed). Failed: I take a world from
     those I'm desynced with, the largest group's first. Passed: the episode stands (`Standing::Choice`) until a
     player chooses [R, Q3 (a): nothing tells which of two machines computed correctly]. 4.6's old resync is not
     rebuilt for this [C].
   - **Tied, or in a smaller group** (in step with someone, but my group isn't the single largest: 2 v 2, the two
     against three): the self-check runs as above. Failed, I take a world; passed, the episode stands
     (`Standing::Tied`) with a player's choice open [@fable-reviewer's item 3, ruled].
   - **In the single largest group:** it stands, with no choice. Every member I differ from alone: their machines take
     ours (`Standing::Majority`). Another group of two or more: its players may take ours (`Standing::Larger`).

**A take whose reason is gone** [the full review's recovery finding 3, at main 3bdefa438]. pe-app runs pe-diverge's
tick before it hands over the tick's pairs, so a recheck that ends this tick counts its cure; the tick may then decide
on last tick's view. So each automatic take (the odd one out, a failed self-check, a late action this machine couldn't
apply) carries its reason, and the new pairs check it before the driver drains it: once the episode ends, or the odd one
out's group isn't the single largest any more (I'm in step with someone now, say), the take is withdrawn (counted in
`takes_withdrawn`, not `takes`, with no rung 2 started) and an episode still under way decides again next tick. A take
the driver already holds whose reason goes reads no longer wanted (`take_wanted`): pe-app drops it while it waits for
its bound (`withdraw_take`, no failed take counted); a fetch already asking runs on, as when the episode ends. A
player's choice is never withdrawn here.

**Standing.** A standing episode runs nothing and is shown (pe-app's notice and health; @gnosarium-ux's design).
`Diverge::take_world(peer)` is a player's choice, open only in `Choice`, `Tied`, or after a failed take, never for a
script this machine can't run nor in the single largest group [C, O1]. pe-app reads why it stands, the script's
label, those taking this machine's world now (`takers`, an observed fact that grants nothing) and the groups
(`Sim::desync_standing`).

**Deciding again** [@fable-reviewer's item 1]. Each tick a standing episode works out what it would decide now; when
that differs from why it stands (a script arrived, a late action turned out unapplied, the groups changed) it decides
again. A take that failed (no member's world came, the pairs still desynced after `t_settle`, or no answer within
`t_take`) stands as `TakeFailed` and decides again after `t_settle`, doubling up to eight times that, with a jitter
from the member's key (`take_retries`). While this machine takes a world it refuses image asks at or above the
episode's frame, so two members taking from each other at once both fail and retry apart rather than swap worlds
[item 5]. The episode still ends when every pair is in step at a newer frame.

**An image lacking an entry I hold** [@fable-reviewer's question 9]. A world is taken only if its heads include every
entry this machine holds stamped below the image's frame (S3's `entries_past`); otherwise the offer is refused and
the next member asked. The taken world would lack that entry for good: its job is fed from the image's frame up, and a
recheck re-runs only my own history.

**Why no one is right by rule.** No machine has authority over a synchronized action (the user's "no authority",
2026-11-30): the rule is evidence each machine holds about itself (its own re-run, a late action it couldn't apply,
its self-test) plus a majority it can see. At `n = 2` with both self-checks passing there is no such evidence, so the
choice is the players'.

- M3 adds the higher rungs (file 14, 4.3): reload a cell behind a fade; quarantine an object that keeps diverging.

### 4.4 Rules that hold on every rung

1. **No settled frame is undone.** A repair moves only this machine's own state; it never changes what agreement
   settled.
2. **No unverified byte is imported.** Every record crosses a hash check against a signed root.
3. **Repair never blocks the frame.** Replays reaching back further than `W_fg` run on a second copy (M2 on), and
   shallower ones in the foreground within the frame budget.
4. **The local player's own entries survive.** A repair replays them; it never drops them.
5. **Repair serves others while it runs.** A machine that is itself repairing still serves tree nodes and records
   of roots it has verified.

### 4.5 Joins

A join takes a member's image at a signed frame (4.5c). The M1 join from a final cut and v0.1.3's refresh went with
the vote (F6): there are no final cuts to join at, and a late entry below a joiner's import is a change its re-run
path takes in (or one it knows it couldn't apply, 4.3 step 2).

### 4.5c A joiner's image at a signed frame (M2 F5)

F6 has no final cut to join at: a joiner takes the world from a member's image at a frame that member signs on
demand, and pe-app checks the signature, the digest of the heads and each head's chain nonce before taking it
(@api-eng's F5 plan, section 3; the checks are pe-app's and pe-agree's, not this crate's). pe-diverge carries the ask,
the offer and the pull; pe-replica holds the donor's state and imports the joiner's.

- **The ask** (`Diverge::ask_image(from, line, at_or_below, now)`): one at a time, a newer one replacing whatever was
  under way, an accepted image's pull included. The donor refuses an asker outside its present set
  (`Diverge::set_members`, F6 piece C) `NotPresent`, and one over its serving budget (4.2 step 2) `Busy` with the
  wait. Each answer costs the donor a re-step on its live thread, so asks are rationed [@fable-reviewer]: one ask per
  asker stands (a newer one before the answer replaces it without surfacing again), and an asker whose ask was
  answered is told `Busy` for the rest of `T_peer` from that ask. Any other ask surfaces to the donor's driver as
  `ImageEvent::Asked`: pe-diverge is sans-IO and holds no key. pe-diverge keeps no wait for an ask unanswered (a
  donor silent before its offer): pe-app's joiner times it and asks the next donor. Under admit-first a donor may not
  have applied the joiner's `Admit` yet, so `NotPresent` can be a race: pe-app asks the same donor again after a short
  wait before moving to a worse one [I, @fable-reviewer].
- **The donor's answer** (pe-app): `Replica::hold_at(at_or_below, source)` gives the newest state it keeps at or below
  the frame asked, a held root's or a ring keyframe's at or above its base re-stepped with exactly the set it stepped
  (F1's `root_of_set` path), with its root and the set's heads, and holds it while a serve names it (released once
  none does: no final cut is there to release it; @neon-reviewer). It serves no state whose set lacks an entry the
  donor holds stamped below its frame (S3's `entries_past`): a joiner taking one would hold an entry below its base at
  once [@fable-reviewer]. That passes over a cut's held state that left out an entry applied since, and the keys of
  the line a standing swap replaced, which it skips outright: nothing below a standing swap's frame is served
  [@neon-reviewer]. And never at or above the activation of a module it lacks, its own preview
  (`not_canonical_from`), or the lowest late change its live line lacks (a job's, a pending start's, a follow-up's,
  a lost re-run's, or a held-over entry's no job has taken yet) [I: such a state is a set's all the same, but the
  joiner would take a state its sources step differently, or lack an entry below its import]. **One exception** (M3 A8,
  1c-1): while a re-run for a late entry 10 s or more back runs (`OVER_LATE_S`), the live line's keyframes above the
  entry are offered first, each only if it is exactly the set its heads name (3.1, the same check as a signature's). The
  image then says what it leaves out, and whoever takes it notes that as lacked and gets it by its history fetch.
  Without this, nobody could join, jump to or take a world from a donor for as long as a long absence's re-run takes.
  **A joiner that asks late:** these keyframes go back no further than the donor's floor, 60 frames, and a joiner asks at
  most 1 s past its `Admit`. So one that has the donor's merge report (4.5d) asks it for its newest state instead
  (`Joiner::set_merging`) [@design-reviewer].
  For a shorter one the asker waits, as before: the wait costs less than the fetch. Whoever took such an image serves
  none above what it lacks until it has it. A joiner that took one waits for the merged world (4.5d). Without that it would fetch everything
  since the late entry, every author's, at the ordinary rate, and be in step only about as long after it joins as the
  span it lacks; so `SERVE_OVER_LATE` is off in any release without 4.5d [@engine-architect].
  Only a state at a cut frame is served, at most a cut interval older than the newest: between two cuts everyone's scripts
  read the bodies' speeds of the last cut, and a root taken there would write newer ones into the rows [V
  `a_joiner_s_script_reads_the_speeds_everyone_else_s_does`]. At most 16 states are looked at. A state held this way and not yet named by a serve is released by the next `hold_at` or `set_served`,
  so the driver serves each ask (`serve_image`, which names it) before it takes the next one; otherwise the earlier
  ask's root is no longer held and `serve_image` refuses it `NotHeld`, which fails safe [@fable-reviewer]. pe-app adds each head's
  chain nonce, signs the frame (pe-agree's `sign_on_demand`) and calls `Diverge::serve_image`, or `refuse_image`
  (`NotHeld`) when nothing is held or a nonce or the signature can't be had. `serve_image` answers only an ask it
  surfaced, once, and refuses `NotHeld` a frame above the one asked, a root whose state isn't held, or a signature over
  512 bytes. The served root is then servable to the asker as an open serve from the offer (4.5a).
  An ask still open when its asker leaves the members is dropped then: the driver stops working on it, and the asker's
  next one, after joining again, has to surface anew.
- **The pull** (`Diverge::accept_offer`): after pe-app's checks the joiner pulls the image as rung 2 pulls a `Damaged`
  cut's whole state (4.5), keyed by the signed-frame key `CutRef { line, height: u64::MAX, frame }` instead of a cut,
  from the donor alone, waiting on it as 4.2 says (a donor that is alive is waited for), and imports it with
  `Replica::import_signed(frame, root, ..)`: `import_at_cut`'s import at the signed frame, checked against the signed
  root (`import_at_cut` itself went in F6's cut retirement, 2026-12-17).
  It is planned: no divergence, evidence, bundle, event or stop-rule count, and only `images_offered`,
  `image_refused`, `images_imported` and `image_failures` count it (7).
- **How it ends** (`Diverge::image_events`): `Imported { frame, root }`; `ImportFailed` with `RootMismatch` (the image
  isn't the signed one: the donor's fault, never re-descended, since the joiner holds nothing to trust) or a local
  error; or `Lost { why }`: the donor's parts stopped coming. `why` is `Silent` (past 4.2's waits), `NotHeld`, `Busy`
  (past `n_busy_max`), `BadParts` (parts that failed their proofs, a physics image's check included: the donor's fault)
  or `Dropped` (the pull ended on the joiner's side). pe-app asks the next donor after any of them. A donor lost as
  `Silent` or `NotHeld` may only have frozen for a while, so a join or a history fetch asks it again, the other donors
  left first, until `T_join` (30 s) from about when it went silent: with two players the only sender's freeze of a few
  seconds doesn't end the join. A world taken gives it up (its ladder has fallbacks of its own). A
  `PhysicsCheck` after every proof passed can also be the joiner's own: if every donor ends that way, pe-app says the
  fault may be its own rather than blaming them all [I, @fable-reviewer].
- **Messages** (tags 15-17 within repair-lane version 3, as 4.5b's): `ImageAsk`, `ImageAt` (the signature, opaque, and
  the heads, each with its chain's nonce) and `ImageRefused`. The parts travel as 4.2's.
- Tests [V]: pe-diverge `tests/image.rs` (real replicas over a pushed 24-ball pit, the donor at frame 200, the ask at
  or below 190): the whole path, after which the joiner steps on from the signed frame and ends alike; an asker
  outside the present set; nothing held (the joiner, asked below its import); a root other than the signed one; a
  donor silent after the accept, and one silent before its offer; a flood of asks surfacing once, and `Busy` for
  `T_peer` after an answer; no state lacking an entry the donor holds below its frame; a line switch during the
  pull; the state released with its serve. pe-replica `restore.rs`: `hold_at` below a late entry waiting for its job
  (measured: 144 for an entry at 150), and at or above a standing swap's frame (168-176 for T at 168).
- **No world with less in place of one with more.** Whatever replaces a running world (a history, a world taken after a
  desync, for a merge or a re-run that can't finish, a jump) asks one question first, `Sim::would_lose`: is everything the
  world here is made of either in the other one, or here, linked, readable and stamped from that world's frame on, so that the
  re-run is fed it? pe-replica says what the running world has, those its own starting world came with included
  (`Replica::world_has`), and agreement what of it is here (`Agreement::lost_with`, agreement.md 5). It is asked as the world
  is offered, and once more, against the world here then, right before the step that can't be undone (for a world taken, each tick about
  what the world here gained since the last yes). If something would be lost, the offer is refused
  (`worlds_refused`, and a line in the log says whose actions): the world here stays, as it may be the only one that has it.
  Somebody who joined while the other player was away has their time only in its world, not as actions, so it keeps that
  world, reads out of sync, and takes the other's once that has it all. After a yes nothing has to come from anybody any
  more. A join asks nothing: there is no world yet.
- **A history fetch (M2 A4, the user's C5 (b): no freeze during it):** a member with a live world that needs history
  below its base pulls the image as above, but with `Diverge::accept_history`: the pull ends in
  `Replica::rerun_from_signed` instead of `import_signed`, so the image becomes a re-run job's base (replica.md 14.6)
  and the live world stays the member's while the parts come. `Imported` means the job is based: its root is checked
  on the job's own thread, and pe-app re-bases agreement once `RerunStatus::history` reports it checked, reading the
  member table from `history_base_snapshot`. A wrong root then ends the job (`history_mismatches`: the donor's fault,
  ask another), another failure counts `history_failed` (the no-keeper desync), and `cancel_history` ends a job pe-app
  couldn't re-base onto. A first join still imports.
  **When nobody can give the history** (every donor's log starts too late, replica.md 14.3), pe-app gives those frames
  up: the member's pairs read out of sync, the player is told why, and rung 2 (4.2) takes a newer world of the others,
  which has all of it. That took 4 s in the row for it, pe-app's
  `a_history_no_log_reaches_ends_in_step_on_a_newer_world`. Test [V]: `tests/image.rs`'s
  `a_history_fetch_s_pull_bases_a_re_run_job_and_never_imports` (the member's line lacks a push the donor holds; the
  pull ends `Imported` with the member's frame its own, the job swaps in, and both end alike).

### 4.5d A joiner takes the merged world (M3 A8, 1c-4)

While members merge a long absence, a joiner gets in at once with a world that lacks the absent player's work (4.5c). That
work then reaches it below the frame its world started from. It waits for a member that has merged it and takes that
member's world, instead of fetching the history of everyone since and running it all again.

- **The report** (`Msg::Merging`, tag 18; `merging::MergeRow`; pe-app `merging.rs`). A member whose live world lacks part of a
  chain, from an action 10 s or more below its present, tells every present member: the chain, the first and last action
  numbers lacked, `have` (how far it holds the chain without a hole), how many are still to come, how many frames the
  re-run has to go, how often that has started again, and the chain's membership entries among those lacked, as signed. The
  states are `Receiving`, `Rerunning`, `Done { at }` and `Cant` (the re-run was lost). `Done` comes a second after the live
  world has it, when a state above the swap can be served, and is repeated for a minute; with `have` below the last number
  it means all there is, of a chain whose author stopped half-way 30 s ago. A report goes once a second, and at once on a
  change of state or to a new member. What a member lacks below its own import, or below a world it took, is no merge, and isn't reported.
  A report is unsigned and decides nothing that has to agree between machines.
- **The hold** (`merging::Holds`). An action below the base (`BelowBase`) is fetched as history unless a present member's
  report covers its chain. For one 10 s or more below, the first report is waited for up to 2 s. While a chain is held, nobody is asked
  for it (`Agreement::hold_fetch`): the player who was away has a thin upload, and the members that merge need it.
  - *Fresh* means nearer the end: a row counts for 30 s after its (still to come, still to go) last reached a new low. The low
    starts again when the chain's end grows or the re-run starts again.
  - *The limit* is set when the hold begins: as long as the span from the missing action to the present, at least 30 s and at
    most 10 minutes (`MOST_BELIEVED`). The others re-run that whole span, and so would the joiner with the history, so
    waiting costs no more than doing it alone. A re-base or a low that starts again never moves it.
  - *Whoever reports nothing* for a chain held for 30 s is asked for its world too, once, and the hold goes on
    [@engine-architect]: it may have had the work all along, or have finished more than a minute ago, when its report ended.
    Without this one slow member, or one false report, kept the joiner waiting up to the limit though another had the work.
    It may answer "not yet" for 30 s, so if somebody finishes while only such members are asked, that take ends at once, and the
    next asks the finished one first and them after it.
  - *A fetch for another member's action* that moves the base below the held action ends the hold: the joiner then has the old
    state, and asks for the chain as anyone does.
- **The take.** Members that say `Done` are asked, those with every held chain first, in one round each 10 s. The bound is the settled frame with the
  held chains left out, and members silent for 3 s with them, less 1 s for the joiner's own last actions to reach the donor, taken down to the cut
  grid. It moves up with the settled frame before each ask, and the lower bound stays: a donor that says "not yet" while it merges
  on may be through only once it keeps no state as old as the first ask's bound, and then nobody has one. (An ask out keeps its bounds, and a donor answers "not yet" while no grid frame lies between them: with a bound off the grid the joiner
  asked for a span of a few frames for 30 s a donor.) A member that says `Done { at }`
  is asked once the bound has reached `at`, and for a world from there up: its older states are the line its re-run replaced. The image's signed heads decide,
  never the report: it needs at least one held chain to its end, and everything else the joiner holds below its frame. The
  end is the last action number known; once nothing has come in for 30 s at any reporter, the most any of them has. A
  member whose image falls short isn't believed for that chain until its row changes. The world becomes a re-run job's base
  as any world taken, and agreement starts again from it (4.2); chains it lacks are told of again and stay held.
- **The last round.** At the limit, or with no fresh row, every present member is asked once for such a world: one that had
  the work all along never reported it. If none has it, the history is fetched as before. With no frame to ask at just
  then, the round waits for one, up to 10 s.
  **While somebody is still at work on it,** a round that failed is followed by another, ten seconds later, and not by the
  history, up to the same limit. A member at work receives or re-runs, or has just finished, perhaps while the round was
  out, and its row said something new in the last 30 s, even if it came no nearer its end: after a long absence, one re-run often follows another, each from further back. The
  history they merge can lie further back than anybody keeps one, and then the joiner was out of sync for a minute though a
  world with the work was about to come.
- **A kick the joiner only hears of.** The joiner hasn't the entry, so its world still counts the kicked player. A report's
  membership entries, each checked against its author's signature, hold it back: from the lowest one's stamp up it signs
  nothing and serves nothing (`Replica::hold_members_from`), whether or not the kick will count. It works out itself whom
  they take out, with the fold's rules and its own present table, and neither asks those players nor counts their reports: a
  kick by someone who may not kick takes out its author. That trial only chooses whom to ask; the fold decides once the
  entry is in. The hold ends when the world has the entry, or when no present member's report names it and nobody vouches
  for it.
  - *Anyone can make up a player, and a kick by it* [@design-reviewer]. So an entry counts only where the joiner needs a
    report to know of it: stamped below its base, or on a chain it holds back. Who was there before the entry's frame goes
    by none, so a made-up one never keeps anybody from joining (`Holds::settle_members`).
  - *Nobody else vouches for it:* then it counts for the span from the entry to the present, at least 30 s and at most
    10 minutes, as long as its chain would be held, once for each reporter and never again while that one is present. The price: a later honest kick that only
    this reporter tells of doesn't count, and if the joiner signs over it, the repair puts that right. Vouched for means (`Agreement::vouched`): its author, a present
    member, announced it, or a present member's receipts reach it that isn't the only one to report it.
  - Only what each member's newest report names is kept, and a member's reports are read four times a second at most.
  - A silent member that still counts as present and vouches for the entry can keep the joiner from signing for long: it
    then signs too little, never something wrong [@engine-architect].
- **What the joiner's player reads** (`crate::arriving` in pe-app; @gnosarium-ux's words): "Some of what Ann did while away
  isn't here yet. Things may jump when it arrives.", once for 10 s, if the wait still goes on 3 s after they are in; and "What
  Ann did while away is here now." for 6 s as the world with it comes in, or once the game's own message there is gone, if they read the first. Two are named, of more one
  and how many others. No number says how long it takes. A history fetch in its place counts as the same wait, for
  everybody whose work it brings, until this member has merged it; one that comes to nothing says neither line. The players who
  merge read nothing. Today only players at the window read these lines: the headset doesn't draw the status line.
- [I: none of this has run yet.]

### 4.5f A joiner is in once their surroundings are there (regions, step 2)

Off by default (`PE_ENTER_EARLY=1` in a joiner's own game, for a trial): nobody else needs to know, as every game answers it.

- **It is 4.5c's join in another order:** the same offer, donor, signed frame `F` and checks. First comes what can reach to
  within 16 m of the joiner's body. The live world starts with that at `F` (`ImageEvent::Entered`), and pe-app starts agreement
  there as after `Imported`. The rest follows in portions, each stepped from `F` to the present beside the game's thread and
  swapped in as a history fetch's image is (replica.md 6.4). The last is the whole image, whose root is compared with the signed
  one. So what a joiner has at the end is what 4.5c gives, bit for bit, whatever was guessed meanwhile.
- **Until then nothing of theirs counts for anybody:** they sign no frame, settle none, and give no world ("not yet").
- **One walk down the tree.** Every node and record is checked by the hash its parent names. A cube that isn't near yet goes on a
  list with that hash (`Place::left`). The list is what is missing, whoever said what; the pull is over when it is empty.
  A cube without a branch is named by its parent as empty, so "nothing there" is proven too.
- **What is near:** a cube counts if it, an eighth of its edge larger on each side, meets the box around the body: a thing reaches
  no further out of its cell. Rings grow from there by distance and size alike, so a hill comes long before the gravel beside
  it. Distances go from where the body is now (`Diverge::stands_at`, each tick) [@engine-architect]: on a slow line somebody
  walks on long before the rest is in.
- **A portion waits until it is as much as all before it,** so that stepping each from `F` costs about twice a single run at most.
  What the body has come close to goes in every 2 s at most, however little it is.
  For that, whatever a wide ring still wants from farther away waits, single things too: a ring can name thousands of them.
  What was turned away by a donor that is busy goes back to the list too, and the ring is looked at again without any answer.
- **While a portion is stepped up to the present, the next is fetched, not awaited:** stepping takes longer the more time has passed since
  `F`, and the ground ahead of somebody who walks is needed meanwhile. A portion goes once the replica has room. Only the last
  one waits for that with nothing left to fetch. [@chunks-reviewer, by reading the first version.]
- **The bodies' physics come along the way.** They take many times what the records do, and a portion can't go without them. So once more of
  them is owed than the line brings in a second, they come before more records, and an answer of records is short enough to leave room
  for its bodies. What the body comes close to goes before either. Fetched only when a portion was full, those of a large one held
  everything up for as long as they took, also what was underfoot: 33 s of 60 on a line of 1 Mbit/s [V: a test's first run].
- **What a portion rests on comes with it,** wherever it lies: what an object hangs under, all members of a group, and the bodies a
  group leans on, each with its object. The replica names them (`PortionState::Needs`), and they are asked for by id, for as long as
  something new is named: things hang under one another as deep as somebody built them. A donor that then doesn't have them is
  at fault. Anything else that isn't here is "not here yet", never "gone".
- **Messages** (repair-lane version 6): `NearRequest` (21) names a place and paths, and the answer walks on from them as far as it
  is near, up to `most` bytes: what the line carries in a second, so that what the body comes close to waits no longer for what
  was asked before. `ThingsRequest` (22) names ids. The answers are 4.2's. `ImageAt` says where the joiner is to be (`World::comes_in_at`): a hint, which
  only sets what is asked for first. That is where their body is, or, for somebody just let in, who brings it in themselves
  (world-model.md 8.2a), where members arrive (`World::arrival_spot`). A donor that can't say it names nothing, and the whole world comes at once.
- **The joiner checks the place in what came first,** and leaves the donor before anything has started from it if it is a wrong one. Either their
  body is there, or they have no row among the arrivals, no body, and members arrive within 8 m of the place that was named. What marks
  where that is may be missing from what came, and then it comes out somewhere else than a wrong place that was named. That they have no row can't
  be made up: the table is under the image's root. **Accepted [@browser-eng, @provenance-eng]:** in a domain without a range, somebody who has
  been there since its start has no row. Coming back, they could be led to the arrival spot by a changed game and bring in a new body there: it
  costs them their old place. Where more than 26 players stand at the arrival spot, side by side, a right donor may be left as well, since the
  first of them are further away than what comes first; the next one, or the whole world, is taken then. And where the arrival object
  was moved, a changed game could name the row at the origin where members would arrive without it: the joiner is in there with the wrong
  surroundings for some seconds, until the rest of the world is here. They sign and vouch for nothing before that, and for everybody else their
  body is at the right place.
- **A pull starts from nothing** (`Portion::starts`), also with the frame of the one before: two donors give the same one as a rule, and
  what the first left behind or was refused for says nothing of the second.
- **Not on the donor's word alone.** Whoever makes up a whole world and signs its root passes every check of its parts, and the
  joiner would act in it for real until the end. So somebody else is asked what they signed at `F` (`Diverge::ask_witness`: an
  ask for an image of that very frame, of which nothing is fetched), and nothing goes to the replica before
  `Diverge::may_enter`:

  | Present besides the joiner | Then |
  |---|---|
  | Only the donor | In early: there is no other world to be out of step with |
  | Others, and one signed the same root for the same actions | In early |
  | Others, and one signed another root for the same actions | Not early: the whole image decides, as in 4.5c |
  | Others, and none of them can say | Not before one can, or the image is whole |

  That only the donor is there doesn't rest on the donor's word: whoever is linked counts, and where the welcome names other
  players than the invite did, others have 5 s to show up.
- **When it goes wrong.** The donor goes before the joiner is in: 4.5c. It goes after that, or sends what doesn't fit: the joiner
  plays on, and takes a whole world from somebody else, as a world is taken after a desync (4.3). Who has one is told by what they
  signed since they were let in (`Agreement::newest_signed`): the joiner itself signs nothing to compare it with. Nobody is left who
  has it all: after 30 s the join ends, as one ends whose donor leaves, or after two minutes if somebody has it and only the link
  to them is gone. The part isn't gone on with: all that is missing would count as
  deleted.
- **A large world on a slow line** takes longer than `T_serve`. A serve and its pull go on past it while the line brings 32 KB or
  more a second, reckoned over 10 s, for an hour at most. One that asks for ever and takes little holds nothing longer than before.
  A pause in which nothing was asked for, while the joiner works on what it has, doesn't count, up to a minute in a row.
- **What goes over all of the world, or over all that hangs under something, waits** (`World::is_part`; @engine-architect): counting and
  deleting what somebody brought, "Clear", and any copy of an object ("Keep in My Domain", a file, a visitor's). The lists go on over
  what isn't here, so somebody's folder with another player's house in it, not here yet, would be taken for theirs alone, and the house
  would go with it for everybody. The player reads "More of this domain is still arriving. Try again once it's all here." With cells, where
  nobody ever has all of it, these have to be worked out in the world's own step.
- **What the player reads** (crate::entering in pe-app; @gnosarium-ux's words): "Joining: loading what's around you…"; "You're in.
  More of this domain is still arriving." once, if it takes longer than 5 s; and at most once a minute, when more of the world
  put them back by more than 1 m or something they did no longer counts, that it did. Whoever is in and has had no body for two seconds
  (world-model.md 8.2, the void) reads "Loading what's around you…" until it is back.
- [I: none of this has run yet.]

### 4.5g Cells are fetched while a player walks (regions, step 3c)

Only in a domain of which everybody has a part (world-model.md 3.5b). `pe-app/walking.rs` drives it, `Diverge::cells` asks and
answers, and the replica says what is lacking, gives and takes in (replica.md 6.5).

- **One question, one answer.** A request (tag 24) names cubes, the frame `F` they are wanted of, and a *zone*: the cells around
  the asker on every level from their smallest up, one more on every side than their range. A cube asked for *within* comes with
  every smaller cell in it that lies in the zone. The answer (tag 25) has a word for each cube, and in pieces of 64 KB one
  arrival with all that is given. No tree is walked, so neither side looks at anything outside the cubes.
- **The words:** *here*, with a hash; *the same* as the asker's copy, whose hash was in the request; *not whole*; *not kept* any more;
  *not yet*. After one of the last three the next member is asked, and that one for this cube again after 2 s (0.1 s for *not
  yet*). If none of them has a cube whole, its cells are asked for one by one.
- **`F` is a frame the asker stated** (agreement.md 3b). Every action from before it is there on both sides, so the hashes of two
  who are right are equal. It may be older than the asker's presence.
- **When a cell that is here is asked for again** (`Trail::is_old`; @engine-architect, @chunks-reviewer): each has the frame it was known to
  be right at. Where somebody is present, only those who are there too are told what happens. In a cell in which nobody is present time stands
  still, and only what comes over from a cell beside it changes it: that is told to everybody who has it in their range or in the *ring*, one cell
  further out (world-model.md 3.5b). So a cell is old
  - if somebody else was present **in** it since that frame, before the player was told;
  - or beside it, which is having it in their own ring, before it came into the player's ring (`Range::ring_since`): so what is fetched
    ahead of the way is asked for once more, by its hash, if somebody had it there meanwhile. Of two each never waits for the other;
  - or if a player's end becomes known only later: what a copy from in between has of their place, or beside it, ran on too long
    (`Trail::undoes`).

  Where nobody was, nothing is asked. Two who stand together and don't move ask each other nothing.
  - **Not covered yet:** what comes to stand in a cell that is in nobody's ring either. Something small that is thrown fast leaps over some of
    its own small cells, and the end of a long row of things that touch may lie there. Whoever has it is to keep it, and to tell it to the first
    ones who get the cell into their ring (@chunks-reviewer, @engine-architect). An ordinary thing would have to fly 32 m in a frame.
- **If neither of two can give a cell,** since one left just as the other came, the one who is asked still says "the same" if their hash is the
  asker's, and nobody but the asker makes their copy old: what the asker did they know best themselves.
- **What others did there before the player was there** is asked for as soon as they are (agreement.md 4.0; `asked_before.rs`): from the
  frame the cell came as of to the one from which they are present, of whoever gave it, and only if somebody else was in it or beside it.
  With those actions here, what is asked for once more by its hash is mostly the same.
- **An action from before `F` that comes after the cells do** isn't in them, and nothing here can put it in. It takes somebody silent for whom
  nobody waited any more: `F` is stated only once everybody else's actions from before it are here. The cubes that came as of a frame
  after it are asked for once more, by their hash, for a minute after they came (`Walking::changed_from`; @engine-architect).
  Any answer, "the same" too, names the digest of the actions its giver had worked in. As long as that isn't this machine's own for
  that frame, one of the two lacks something yet, and the cube is asked for again every 2 s, for a minute at most. (Once members only
  get the actions that concern them no two digests are the same. Then each answer also says, for whoever asked and for everybody present
  there, the hash over the actions that the giver and that one both were to have, and any two are compared by theirs: `CellsProof::acts`.)
- **Where members send each other only what concerns them, that action isn't sent to whoever came after it,** and they don't ask for it
  either: what was done there before they came was all here when they asked. So whoever gave them the place tells them that it is another
  now (tag 36: up to 512 cells), and they ask for it once more by its hash, of that member first (`gave.rs`; @engine-architect).
  If nobody gives it, their own stays, provided that all of it is here (`Walking::stays_own`): two who each told the other so are both in doubt
  of the same place. The same goes for what somebody got as of a later frame than such an action and asks for again by themselves
  (`Walking::changed_from`), of whoever gave it first. It never begins empty or from an older copy because of that. Whoever has all of it and is only in doubt answers "not yet" to
  everybody who has had it for a shorter time, or not at all. So the one who has had it longest stays with theirs, and the others get it from them: if
  something was done there before the others came, only that one has it. Two who have had it as long both stay with theirs; both were sent
  everything that was done there.
  - It is told of a change from before the frame up to which every action was here already. Whatever comes later is asked for anyway.
    That is judged as the action comes, and not once it is stepped: poses wait up to a tenth of a second for that, and by then newer frames are
    complete. It is told once it is stepped. A place that comes in here is no change of that kind, though the frames from its own on are
    stepped again: whatever others got from here was right without it.
  - Told of are all cubes that somebody got within the last minute and wasn't present in at the frame of the change, wherever the action
    was: what it set in motion may have gone from cell to cell since.
  - Where a cube that was given on is replaced since it was wrong, those it went to are told too, but for the one it comes from now.
  - It is said every 2 s until they ask for the cube, for a minute at most. What somebody says of cells that didn't come from them
    counts for nothing.
- **Nobody waits for somebody who waits for them.** Whoever isn't in a place and asks for it hasn't got it: their "not yet" is no word of somebody who may give it. And what is in doubt at whoever has been
  in it longest counts as they have it once it has been asked for for five seconds, wherever the asker is; of two who came at once the lot says who is first (`tie::whose`), and the next one's turn is
  five seconds later. Not what is only an older copy there, nor where somebody else is known to have it right. If it differs from another's after all, the statements show it (4.5h).
- **Whoever gives a cell has to be sure of it** by the same rule, for the frame it is asked for. A machine with the whole world always is.
- **What the giver signs:** the frame, the digest of the actions, the zone, each cube with its hash, and one hash over what came along
  and lies in none of them. An answer that isn't signed, or in which anything isn't as it says, is thrown away whole, and that
  member isn't asked for a minute.
- **A second player's word.** Somebody else who is present there is asked for the hashes alone. The cells are in by then. If the two
  differ for the same actions, a third one decides; where there is none, the word of whoever has been there longer counts. Whoever
  gave the other one isn't asked for a minute, and the cubes are fetched again.
- **An answer brings about what the line carries in two seconds at most** (`Wanted::most`), for it comes whole or not at all, and one name may stand
  for all that is near the asker in a cube of 16 km.
  - The giver goes in the order asked. What has no more room in the answer it says so of (`Says::NoRoom`), and it is asked for with the next one.
  - What touches goes together, in whatever cells it lies, so it counts once. A group that is more than that by itself comes all the same, one in
    each answer, and what else lies in its cells finds room beside it.
  - A cube that is more than that without its largest group is *too much*: the cell alone and each of its eight parts are asked for instead, for ten
    seconds (`Walking::apart`). A single cell always comes, however much it is.
  - Of a cube that the asker has already, and that is another now, only an eighth of that may come: so it is asked for in parts until little more comes
    than what changed. Whatever put the cube in doubt puts each part in doubt then (`Walking::may_be_old`), for the cell alone says nothing of them.
  - What came and is only still to be stepped in isn't asked for again (`Walks::with_own`), also where an older copy is still here.
- **At most four requests at a time to one member,** one until something has come of any, and in all about what the line carries in a second, so that what somebody walks
  up to never waits long for what was asked before. Nothing for 3 s, beyond the time that what is before it takes, and the next
  one is asked. A piece of one answer counts for all that was asked of that member after it, since they send one after the other.
- **What is behind the player goes only where it is kept elsewhere** (`Sim::with_letting_go`), and in small lots. Without that
  everything stays: this machine may have the last copy.
- **What lies around a thing that moves far from the player** and that nobody is present to tell of is wanted too, once it looked there
  (`Walks::looked_out`): until it is here the thing is a guess. Such cells are asked for alone, from the largest down, since there may
  be any number of small ones.
- [I: none of this has run yet. Not there yet: the start of a place whose newest state is lost, since those who were there last have
  left.]

### 4.5ga A place that nobody online has comes from the domain's file (regions, step S)

The file is on the machine that opened the domain. It gives cells to its own player and, through that machine, to everybody
(`walking::Elsewhere`, pe-app's `home/places.rs`; app.md 4.1a says how one is read).

- **When:** everybody online was asked, and nobody has the cube whole. The file is asked for all of it that lies in the zone, but not for
  cells that one of the others had last: those come from them, one by one. Asked for alone, a cell comes from the file in any case.
- **For another player** the machine with the file says *not yet* and fetches it, if they are present there and nobody else had it last.
  They ask again and get it as from any member. It stays 30 s for them.
- **Time stood still there.** The place comes as it was saved, with the domain's step of that moment. The machine wakes it at a frame of
  its own choosing, the next one it steps, with up to a minute caught up before (`stood_still`): nobody else computes this place, so
  nobody can come to another state. If that frame is gone when the minute is done, it is woken once more at a later one.
- **Only where somebody is present.** What a player will only reach soon stays in the file, or time would run there already.
- **What may go from memory here:** a cell that is in the file as it is; and one that nobody has been in since the last save, even if
  its physics went on since, for time stands still there from the save on. Not one that something left since for another cell, or came
  to: the file would have it in both, or in none.
- **If somebody else was there after it was saved**, what they did last is lost with them. The place then begins from the saved copy, and
  the machine signs that it did, with each cell, the copy's hash and the frame it is from (`Start::Copy`, world-model.md 3.5b). Of a
  cell that only its own player was in since, or nobody, the file has the real state, and nothing is signed. An entry agreement
  doesn't take is sent again.
- **A place that can't be read** is asked for again after a minute, and the console says why.

**Where a player is about to be** (a teleport, or somebody who arrives and has no body yet; `Walking::aim`) is fetched the same way, as if
they stood there already, while they stay where they are. They may go once all within 16 m of it is here. Others are there and tell
them nothing yet; once they have signed that they are there, everything that may have changed since is asked for once more by its hash. What they
stand on now still goes first.
- **All of it is asked for as of one frame**, the newest there is when it begins, for up to 16 s (`Aim::as_of`). What came as of that frame
  counts as new until then, and so does what is up to two seconds older. Asked for as of the newest frame each time, what came first would be old before the last is here as soon as that
  takes a slow line more than two seconds, and nobody would get in where somebody else is.
- **After 16 s** a later frame takes its place. What is here already is asked for by its hash then, which costs next to nothing, so
  each time less is lacking.
- **While all since a frame is being stepped again beside the game,** nothing more is asked for as of that frame or a later one, and answers as of such a frame wait
  (`walking/held.rs`). They go in together once it is through, right after the rest has been asked for as of the frame that is the newest by then. Without it each answer
  began the same once more: until that is through no later state counts, so what was lacking was asked for as of the same frame again, and nothing settled for as long as anything
  was lacking (case 31: back to one frame sixteen times in 27 s). Only what the player stands on or could touch next and hasn't got at all, not even as a guess, is asked for and goes in at once. Whoever is only about to be somewhere asks as of one frame anyway (above), so they
  go on asking, and only what comes waits. It is for 5 s and two rounds of stepping at a time, and two minutes at most, so whatever else has it stepped again without end holds nothing up for good. Not for 5 s alone: where a round takes longer, something went in during each, and the same was stepped again for ever (case 45). [@chunks-reviewer, @engine-architect]
- **What is on its way still goes in at its frame when it comes** (`Walks::keep_since`): the states since are kept until then, up to 24 s,
  as long as others keep theirs to give. That goes for whatever a walking player asks for too. Without it, all that took longer than settling does
  was thrown away.

### 4.5h Two who differ in some cells (regions, step 3c)

With regions nobody signs a root, so the ladder's steps 2 and 3 (4.2, 4.3) go by cell instead (`pe-app/mending.rs`, `walking.rs`).

- **When:** the statements say that two members differ at a frame though nothing is left to wait for there (`Stating::apart`): each two
  by the newest frame that both have stated, whatever a third one has yet to say. With somebody who was apart it is so as soon as all of theirs is in here and their actions count as the same,
  though settling still goes on without them: else they never would count again. From then on each of the two asks the other one for the places that it lacks since, too, whatever else one of them still lacks
  or guesses (`Stating::put_together`): the other one may be the only one who has them, and as long as places are missing the two can't be compared. They have to have said so for 5 s, counted from when neither an answer
  about missing actions nor one of these is waited for any more (agreement.md 4.0).
- **Which cells:** one asks the other for the hashes of a few large cubes that hold all cells in its range, by tag 24. Where they are as
  its own, nothing below is looked at. Where not, the cell itself and the eight cubes in it are next, down to single cells. A cube the
  other can't answer for whole is looked through as well. At most 256 cubes at a time and 512 cells in all. If the frame is no
  longer kept, the same is asked as of a later one.
- **Whose counts:** everybody present in one of these cells is asked for their hashes, as of one frame. For each cell the more of a kind
  are right (4.3's rule among those who are there), and it is fetched again from one of them, in place of what is here. The rest of
  the world notices nothing. **As many against as many,** such as one against one, go by the rule of 4.5h2.
- **Whoever went on with a version of their own** after a time in which they were too slow (4.5m, entry 23) has no word on a cell that somebody
  else had before that without a break, by being there or by a link, however many of them there are: that one's counts, and no player is
  asked. Both sides read it from who signed to be where. Else an old state could win over a newer one. [@engine-architect] It is so for
  two minutes after they went on, by the frame that is asked about: they ask for one at most, and a difference shows after 5 s. What
  differs later has nothing to do with it, and nobody outranks another for good. [@chunks-reviewer]
- **Before anything is compared** each of the two works its own part out again, once for as long as they are apart, from the last frame at
  which everybody's statements fit (`Replica::recheck`, `walking/differ.rs`). If a machine went wrong once, its statements fit again
  then, and nobody fetches anything. Without such a frame, or if that fails or takes more than 60 s, they compare at once.
- **What two share that lies in no cell of both** (agreement.md 3b's `things`) isn't found by this.
- [I: none of this has run yet.]

### 4.5h2 As many against as many (regions)

**No player is ever asked** (the user's ruling, 12-25). Where as many have a place one way as another, the version with the lowest hash
counts, and the others fetch it (`pe_seams::tie`). It goes by the states alone: not by who has one, by their key, or by who came first.

- **Both compare the same frame:** the first multiple of 10 s once the difference has stood for 5 s, counted from the first frame at which
  their signed statements differ. Both have the same statements, so both find the same frame, whatever arrived first. With the newest
  frame of each, the hashes would be others, and each could find the other's lower: they would only swap.
- **If somebody has no state of that frame any more,** the next multiple counts.
- **An answer that can't be compared,** since it goes by other actions, leads to the next multiple likewise. If the other one's second answer
  never comes, their hash from the search counts: it is of the same frame.
- **If nobody fetches what counts here** by the lower number, the other one may count a player whom this one doesn't hear, and both would wait for
  good. So the third time in a row whoever has the higher key takes the other's, and the fourth time whoever has the lower one
  [@panel-input]. That is counted, too (`WalkCounts::yielded`).
- **Two who still swap** differ afterwards as before and compare again, later. It is counted (`WalkCounts::swapped`) and written to
  the log, and is to be 0.
- **The log says of each place** which it is, the frame, all hashes, what decided and how often it differed there, since each of them is a
  fault to be found.
- **Not with somebody whose own return isn't in while this player's is,** nor the other way round (`Alike::not_one_yet`, `Walking::isnt_one_with`). What differs between them is what the other side did, and each would take places
  from before the return from the other, by the hashes of another frame: two worlds in which nothing settled any more (`far_there_before_long_after_*`, @provenance-eng). They have no vote on anybody else's place either. Both know it
  by the same question, whether the other one's is in, and for three minutes at most.
- **Nor does anything else that they say change a place that is certain here** (`Returns::others_behind`) [@engine-architect, @chunks-reviewer]. All they give is taken for a guess: it goes in where something is lacking, and never over what
  the return brought, even if somebody was there after that and it counts as old. Else what had been worked out was gone again: a crate that somebody had thrown lay where it had been, for everybody who stayed. The log says how many
  places stayed so, and against whom.
- **What the player reads** (one line, nothing to press): whose place is another now, and only if that shows (5 cm, 3 degrees, 2 % of its
  size), which place it is and with whom it differed. After 30 s both read that it is being sorted out, and once more after 2 minutes;
  whoever read that reads "Back in sync" at the end, unless they read the line above.
- [I] A changed game could look for a state with a low hash. The release takes the last state that all agreed on instead.
- [I: none of this has run yet.]

### 4.5i Joining a domain of cells (regions)

Nobody signs a root of the whole world, so an ask for it as an image (4.5c) is refused with `ImageRefusal::InParts`. Whoever joins gets the whole domain as one player has it at one
frame, once what every part has of it is confirmed (`pe-app/part_start.rs`, `Sim::drive_start`):

1. **What every part has** is asked of whoever let them in, then of the others, by tag 24 for the cube of everything alone, as of the
   giver's newest stated frame (replica.md 6.6).
2. **A second one's word** for the same frame, if there is a second one: today's rule for coming in early (4.5f). A word for other
   actions says nothing, and both are asked again. Two against one count. Two who differ with nobody to decide it keep a player out for
   30 s at most: then the one whose invitation it is counts, or whoever was asked first. If nobody says anything of that frame for 10 s, a newer one is asked for: states are
   given for a few seconds only, so whoever couldn't say it then never can. Another one is asked first then,
   since whoever gave the first may lag behind all others. It is no failure of theirs. **Whoever says that they can't tell** (something of
   it is a guess at theirs, or they have come that far and are working it out again) objects to nothing: if all the others say so, the one word there is counts after 5 s, and the log says so. Whoever is
   silent, or only not that far yet, is waited for, but for 30 s at most since the first start came: then a fresh one counts without a second word, the inviter's if they gave any.
   The same if somebody has other actions each time. Whoever has no world yet says at once that they can't tell, so two who join at the same moment don't
   wait for each other.
3. **Of the five tables that may differ,** components and scripts should fit. If they don't, another one is asked for 5 s, then the
   giver's are taken and it is written to the log.
4. **Then all of the domain is asked for,** of whoever gave the confirmed start and as of the same frame (`CellAsk::ALL`, replica.md 6.6). One answer has everything, so
   everything is in it once, however old some of it is. Only now, since states are kept for seconds: a second word on it afterwards would come too late on a slow line. The giver
   makes the answer once, beside its game, and keeps nothing for it. While pieces of it come nobody is asked for another one. If it stops for 15 s, or its giver leaves, all begins
   anew with a newer frame, and somebody else's turn comes first; after eight times the join fails.
   Whoever only says that they can't tell, since something of it is a guess at theirs, hasn't failed: they're asked again by turns, for 15 minutes
   at most. So a newcomer at a standstill waits, and begins once all have begun anew.
   - **Only a frame before which its giver has everybody's actions** is given: nothing from before it can come late then, but from somebody whom nobody heard at the time.
     Or one that is 2 s old: whoever only joins has done nothing yet, so from their admission on nobody has everybody's actions until they have a world, and they would wait for
     themselves. Nor does anybody silent keep others out. This goes for the frame that a giver chooses; a second one gives their word on the one that is named.
   - **What of it is old its giver says:** where somebody else was since the giver last had it from them, what is only a guess there, and what is just waking. It comes as it is there
     at that frame, never as an older certain state: from another frame a thing could be in it twice, or not at all. Such a place has the frame up to which it was right, all others have
     that of the start; and whatever has an earlier one than the start is old until it comes anew (`World::hold_all`, `Trail::began_with_all`). A newcomer couldn't find that out:
     they don't know who has been where before.
   - **Up to where the giver has everybody's changes** comes with it, and the newcomer's rounds go on from there. That is what is in the very state given (`World::words`), and not
     what came to the giver since.
   - **So do the places that have changed lately** at the giver's: whatever differs from any common state that they still keep, 2 minutes back, and what they were given that way
     themselves (`Exchange::lately`). Whoever did it may have left, and the giver may be next, before everybody was told of it. The newcomer tells it to whoever asks them for the
     first time (`Exchange::begins`), and gives it on with their own world.
   - What of it isn't in what every part has is the giver's word alone, signed by them. Whoever is in a place, or the hash over quiet places, puts it right.
   - An answer has 64 MB at most, about 30,000 things [I]. That has to go before v0.4.0.
   **If nobody is left to ask, the join ends and says why:** ten seconds after the last of them has quit, which closes the link (`Lifecycle::Lost`). A link that only fell silent is dialled again, so then it is two minutes (`Starting::nobody_gives`). Whoever has no world yet knows of nobody
   present, so it goes by the links alone. Before, it waited for good, and the
   player saw the domain loading (batch 1105). **That isn't over with the domain** (`part_start::Follows`; @chunks-reviewer, @engine-architect; batch 1137): it is
   from before the newcomer was let in, so what the others did since is still missing, the newcomer's own admission with it. If all others are gone before that is here, up to 5 s before the present, the join ends in
   the same way. Before, the newcomer stayed as no member of their own world, without a body, and nothing ever settled. It decides nothing else: they come in and play as soon as they can.
   [not run yet: `whoever_lacks_what_was_done_since_can_t_stay_alone`, `whoever_has_just_come_as_everybody_disappears_is_told_or_has_all_of_it`,
   `whoever_has_just_come_as_everybody_quits_goes_on_alone_with_all_of_it`] Two who both still load are linked to each other, so each still waits, for those 15 minutes at most while they load, and without
   an end once both have the domain but not what was done since [not solved; @chunks-reviewer].
5. **The world starts there, and agreement with it,** with the table of roles and the last action of every chain, and steps up to the present. That takes longer the longer the
   domain took to come. It is no sign of a slow machine, so nobody is put back to the others (4.5m) before they have come within two seconds of the present, or come no nearer for ten.
6. **The place they are to be in,** if it is old, is fetched as in 4.5g, "where a player is about to be": where they said last that they are, else where
   members arrive. They are in once all within 16 m and their own body are here.

- **What comes in as of a stated frame changes only its own cells there** (4.5g): the state kept for others stays as it was stated, and all else of it is
  still given and asked by. The cells in which the newcomer changed anything are "not yet" until the next stated frame. Frames stated after it are
  stepped again, and are given with it as soon as that is done, but none before the floor has passed it: the others have none newer either, and whoever
  asked by one would only hear "not yet".
- **Somebody whom nobody hears since before the start** is no reason to begin anew: whoever gave the start had gone on without them too, so what
  they may have changed is open from the start on (`go_on_without`).
- **An action from before the start that turns up later** isn't in the start and can't go into any state here. Nothing here is vouched for
  from then on, and a later start is fetched beside this one (4.5m).
- **But not one that names where it acts** (@provenance-eng, @engine-architect): whoever gave the start is sent only what concerns them, so they may never have heard of it, and the
  newcomer, who asks for all from before their admission by its place, gets it. No place is in the start, and each one comes as of a frame no earlier than that, from somebody who
  was there: what the action did is in it (`Node::is_for_all`, `leave_out_places`). With the whole domain the place is here already, without that action: it is old from then on, and
  is asked for again (`are_old`). In the real game half of all who came in while somebody was doing something began anew for this
  [V: cases 1, 6 and 24, rows 331].
- [I: none of this has run yet.]

### 4.5m A slow player goes on where the others are, in a domain of cells (regions, step 4)

The jump of 4.6 takes the others' world, whole. In a domain of cells nobody has that, so whoever falls `JUMP_LAG` behind begins a second
world beside their own, as a newcomer begins theirs (4.5i), and goes over into it once it has all around them (`pe-app/leap.rs`,
`Sim::drive_leap`; `Replica::start_beside`, replica.md 6.7):

| | What | |
|---|---|---|
| 1 | **They say that their part ends** with their newest statement (entry 22, world-model.md 3.5b), and state no later frame. A late action that changes one before it is stated again, and the end said again with the new number, until all have named the last frame h | nobody waits for them from here on |
| 2 | **What every part has** is asked for, with a second one's word, and a world begins with it | their own goes on for the eye, until it comes to the frame at which their end is known: from then on what nobody else has stands still in it, and the status line says why |
| 3 | **The cells around their place** come into that world (4.5g, "where a player is about to be") | |
| 4 | **It takes the first one's place** once all within 16 m is here, h is known in it, and it is within half a second of the present, or has had 5 s to get there | |
| 5 | **They say that they go on** (entry 23). Its frame is F | |
| 6 | **What nobody else has had since h** goes in as it was at h, with all its times moved to F and nothing caught up, and the cells of it that they weren't present in stand there as they stood | once F is stepped |

- **Step 2 begins as soon as one of the others knows that this player's part ends,** which shows by a frame they state from after that word, and that one is asked. Whoever doesn't know it yet gives a world with this player
  still in it, and that one is thrown away. Nobody else is waited for. If none of them knows it after 10 s, whoever is next is asked all the same (`Leap::waits_to_ask`).
- **Where every player holds the whole domain** (4.5i), three of these steps are different:
  - *Step 2:* all of the domain is asked for, as a newcomer asks for it. So nothing is missing in the second world, but what the slow player had to
    themselves is there as it was before them.
  - *Step 6 comes before step 5:* as soon as they are in the second world, and before they are anywhere in it, what they had to themselves goes in
    as an answer of theirs as of h (`Places::own_behind`, `Walks::take_own`). It goes by thing: what lay in one of their places and had moved on by h is
    named where it lies then, so nothing is there twice or not at all. Everybody's edits since h are done again on top, read from the log. Where
    nobody else has been since h, it is right as of now.
  - *The others hear of it* with the next round, like of anything else that one player alone knows. What the running world does after h is told
    to nobody.
- **Entry 23 comes last,** so if the fetching fails nothing has begun: the old world goes on, and it is tried again after 30 s, from the same h.
- **Which places are their own** follows from who signed what (`Trail::left_to`). Somebody who was next door doesn't have them. Where another
  one was, theirs counts, also for what this player held or stood on.
- **Whoever comes meanwhile to a place that only they had** gets it from them as it was at h (`pe-app/walking/handed.rs`). Once h is known,
  nobody asks them for anything as of the present. When everybody else has said that they don't have a cell, they are asked for it as of h,
  with the message of 4.5g, and answer from the world they had, also while they fetch the other one. Only what lies in the cells comes.
  - *It wakes like any place where nobody was* (world-model.md 3.5a), at the frame at which the first one who is there came, and everybody is
    told that it began from that copy (entry 17). Up to a minute of what it missed is caught up, by whoever fetches it. Where nobody comes,
    none is: that work is what the slow one can't manage. Only one of the two ever happens to a place. So nobody waits for it any longer than for another place, and nothing of theirs is lost.
    When they go on it is the others'.
  - *Of several who are there* the first one who came asks, by who came first and then by key. The others have it from them, and ask for
    themselves only after 20 s. If the first one leaves, the next one is it.
  - *Of several slow ones who had it* the one is asked who had it last, and of two who had it together one after the other. While somebody who
    still counts says that they will have it in a moment, nobody else is asked: their end may only not be known yet.
  - *No answer in 5 s, or one that isn't what it says:* the newest older copy counts, or the place begins empty (4.5o).
  - *Of two who began a place from different copies* the newer copy counts, and whoever began from the older one fetches it anew.
  - *Their own word is all there is:* what they stated names only what others had too, so nothing shows whether the copy is as it was. It is
    signed, and nobody else computed that place before either.
- **They themselves** ask no file for a cell that only they have.
- **In the second world they can take part in a return** as in the first (`beside::empty` takes that along). Without it, whoever had gone over once never again said what they did in a time apart, and never came
  back from one themselves: the others waited for their notes and their history, and one of them never settled again. [not run yet: `whoever_joins_while_a_return_waits_settles_with_the_others`, red without it]
- **An action from before the second world's start** begins it anew. The first time the next start is asked for at once, then after 2 s, and after twice as long each time it turns out wrong again, up to a
  minute (`leap::pause`): each start is some 700 KB, and if they all lack the same action, none of them ever helps. It counts anew once one is gone over to, when somebody comes or goes, and after a failure of another
  kind. The log says so once a minute at most [test: `whoever_goes_over_in_vain_waits_longer_each_time`; not run yet]. In the same way a player who has only just joined gets a new start:
  they have nothing to end, so nothing is signed, and nothing of the old world is kept.
- **Left alone for 5 s, or with nobody linked whose newest statement is 5 s ahead,** they go on in the world they have, as soon as their last
  frame is known there: they say that they go on, and nothing goes in. With others linked, what those did where both have cells is asked for
  first (`Walking::is_whole_there`), as if this player were only about to come there. Until then they state nothing. Somebody who doesn't
  answer, or says "not yet", may have a newer version, so they are asked again, for a minute at most; whoever leaves has none. After that
  this player states their own version, rather than have the floor go from under them. If somebody had a newer one all the same, the two differ,
  and theirs counts (4.5h). If all
  others left before one of them could say what that frame is, nothing has ended (world-model.md 3.5b).
- **Somebody who is ahead and gives nothing** doesn't keep them from going on for good: after two failed tries those who were ahead don't
  count as ahead for 5 minutes. The price is that settling goes at this player's pace until then.
- **Nobody waits for good** (step 4b, decided 2026-12-24). 15 s behind and not catching up, the end is said whatever keeps the jump from
  beginning, such as a retry that waits (`leap::Lags`, `Leap::held`): over 5 s they make up less than a quarter of the time. The fetching
  comes once nothing does. Not within 15 s after going on, nor right after a return was put in.
- **Nor for a newcomer who never settles anything** (`leap::Waited`, `102-no-wait-without-a-limit.md`; @engine-architect). The rule above goes by how far somebody's world is behind the present. In case 40
  (`h40-1024`) a newcomer's world was two seconds behind at most, but they stepped the same frames again and again and never got to state any, and nothing settled for anybody for 140 s. So whoever hasn't settled
  anything since they came in, or since they went on last, says that their part ends once the others have waited for them alone for 30 s in all, and once more each time that it is so again. They go over as
  somebody whose world is wrong does: going by who is ahead, they would stay in their own world and be waited for again. They are in the game all the while.
  - *They alone* (`Stating::waits_for_me_alone`): at some frame all others who count have stated the same and miss nothing. While a return is on its way, also their own, or two others differ, it doesn't run.
    With two newcomers who both never settle anything neither is waited for alone, so for them there is only the standstill after three minutes.
    It counts however old that frame is, so somebody may let go of their part though the others soon wait for each other too (case 46, `l46-1100g`). As nobody else steps much again for it, that costs only them.
    But the frame has to be from after they came in or went on last: up to their word their part counts, so what is older waits for them however often their part ends, and they would go round and round, every 30 s
    [measured].
  - *A newcomer who has settled something* (`leap::is_new`; case 45, `l45-1107d`): their minute begins anew with each frame that settles, or one of them would settle a single frame and be waited for until they
    leave. A newcomer is whoever came in less than 5 minutes ago, at least a minute after everybody else. Anybody else has settled something and isn't sent over for a bad minute (@engine-architect).
  - *Not for whoever still loads the domain:* they are nowhere yet and have nothing to end.
  - [I: small tests run; not run yet in the engine: `whoever_joins_and_never_settles_anything_holds_nobody_up_for_long`, `whoever_joins_while_a_return_waits_stays`]
- **Nobody goes over for being slow who would throw away more than they gain** (case 45, decided 2026-12-27; `leap::throws_away`). Their part ends no earlier than what the others have settled, but while
  those stand, that is long ago: somebody a few seconds behind lost nearly seven minutes. So the way from their own frame back to the lowest one that any of the others has settled, by the newest statements,
  is at most 30 s, or at most as long as they are behind. Else they stay, and look again every 5 s. Whoever really is too slow falls further behind until it is worth it. Whoever isn't one with this
  side yet counts with the frame at which the two parted: all since then would go. Those don't count who are silent, have let go themselves, or have only just come. Not for whoever's own world is wrong, and not if the player asks for it.
- **Nobody jumps to somebody as slow as themselves.** There has to be one whose newest statement is 5 s ahead of the running world, not of
  the present: with one player at half the speed and the other 6 s behind, the first one jumps.
- **Which places are still theirs** when they go on: where nobody came since the end, and where somebody did but everybody who was asked said
  that they haven't got it (`Walking::is_nobodys`) and nobody has begun it without its real state (entry 17). Any other is the others',
  who may have asked for it before the end and come with it. So is one that somebody still had when this player's part had ended, though that
  one's has ended too by now: theirs is the newer state, and this player asks for it as any visitor does. With the same end both have the same.
  - **It is looked at once all actions up to F are here** (`Stating::complete`). Until then those places are missing.
  - **What everybody said is good up to the frame they said it of.** If somebody came to have the cell after that and up to F
    (`Trail::others_got`), such as another slow player who went on earlier, it is asked for once more before anything goes in. Who then says
    nothing for 5 s has it.
  - **If an entry 17 from before F comes later still,** from somebody nobody heard, the place is theirs after all: it is asked for again
    (`Walking::begun`), until all up to F has settled.
- [I: none of this has run yet.]

### 4.5o A place that nobody has as it was last (regions, step 4)

Whoever had it last is gone, or slow and silent (4.5m). It begins from the newest copy that anybody who is here has, else empty, and everybody
is told which (entry 17, world-model.md 3.5a). `pe-app/walking/handed.rs`, by the first one who is there:

| | What | |
|---|---|---|
| 1 | **Everybody is asked how old theirs is** (`Cells::ask_old`, tag 24 with flag 2), at the same time as the slow one for the place itself | They answer `Says::Older` with a frame, or "not". Whoever says nothing for 5 s has none |
| 2 | **The newest one is fetched** as of now: what stands in it is as it was then. Of two as old, one's own | A "not" takes the next one at once, silence after 5 s, or 10 s for whoever lacks it too, and whoever goes on saying "not yet" after 30 s |
| 3 | **It wakes** at the frame at which the first one who is there came, with up to a minute caught up, and goes in instead of this machine's own older copy | |
| 4 | **Nobody has any:** it begins empty, but only if it isn't here at all | |

- **A place that is here never begins empty,** whoever asks and however long it was in doubt. One that is a guess, or in doubt, counts as no copy of this machine's own, so nobody had any, and an empty
  place went in over it: four boxes were gone for the player who stood there, and then for everybody to whom they gave the place (case 44, 727). It goes on as it is and is looked for no longer, also not from
  whoever was to give it: the next rounds in vain count, and the guess ends (`Walking::guess_stays`, @chunks-reviewer). It is no
  newer by that: whoever has a newer one still counts, and the guess ends like any other. One that is only on its way isn't here, whatever lies in it by now: that isn't all there was
  (@world-chunks, @engine-architect).

- **Whoever never answers holds up nobody for long** (`SAYS_NOTHING`). None of this begins while somebody may have the place as it is now: they said "not yet",
  or nothing. Whoever says nothing at all is waited for 10 s, and as long as they are in the place themselves, but whoever asks for it with nothing there isn't, see below. It takes about 18 s until the place begins: 3 s until
  a request counts as unanswered (for each who is silent, one after the other), the 10 s, and 5 s in which everybody is asked how old theirs is. The same 10 s
  count where a newer copy is known of and looked for: after that the older one counts, and whoever has the newer one all the same says so (4.5h).
  - **Everybody is asked once before anybody is asked again** (`Cells::whom`), or a round of several who are silent, or of many, would never end.
  - **What a slow player had to themselves is only taken for theirs after a "no" from everybody** (4.5m), as before. Silence isn't one there.
  - [not run yet: `what_goes_into_a_place_while_somebody_is_asked_for_it_stays`, `a_round_ends_however_many_there_are`]
- **Whoever lacks a place themselves isn't waited for, also if they stand in it** (`Walking::lacks_it`): they have asked for it within 12 s, with nothing there. A place that is on its way to somebody is answered
  with "not yet", so two who stood in one that both lacked after a return waited for each other. In case 44 (`l44-750a`) that took 130 s until frames were stepped again and the word was forgotten by chance, and nothing
  settled meanwhile. Whoever says "not yet" and asks for nothing is still waited for: their return isn't in, or they step something again (@engine-architect).
  - **A guess that all of them only have as one** ends by the same rule: a "not yet" of somebody who asks for it themselves counts as a round in vain (`Walking::may_have`, 3.5 minutes in a small game of @domain-eng's).
  - **What somebody had there before their return counts too** (`Places::give_before`): everybody says how old theirs is, and gives it, as of the frame of that world. Before that each knew only their own, and
    whoever went on with it didn't know that somebody else's was newer.
    What was kept at different returns is of different frames, so one answer has the most that were kept together, and the rest had no room. That word is no silence: they are asked again, and the next older
    version doesn't get its turn meanwhile (@chunks-reviewer).
  - **Whoever has begun it keeps it.** While others come in and haven't said what they do there it is a guess, so it is asked for once more. As long as it is here it counts as as old as the copy that it began
    from (`Walking::begun_from`), and nobody's older one goes in in its place. Else somebody who had begun it from the newest there was went on with an older one a second later [measured, 776]. Whoever asks them
    how old theirs is hears that. Not "not yet": two who had begun it from the same copy would wait for each other as long as it is a guess for both, and whoever comes there would wait for somebody who has begun
    it and left (@engine-architect). Whoever asks for the place itself hears "not yet" until it is no guess any more, and waits for that half a minute at most, unless what they began from is their own version
    from before a return: that is given at once. If two begin one all the same, the copy that is right up to later counts for all, which each says when they begin it ([`Copied::step`]).
    Once somebody else's guess has gone in there it counts no more (`Walking::guess_over`): that is nobody's copy, and says nothing of what this player began (@chunks-reviewer).
  - Not repaired: **how long somebody has played on in it doesn't count.** As long as it is a guess it is as old as the copy it began from, so somebody who was there after that start, left, and comes back with their copy
    has the newer one (@chunks-reviewer) [inferred; not seen]. Before this a guess didn't count at all.
  - Not repaired: **what was deleted there since that frame is there again,** as with any older copy. The log says how many things went in with one and how many of them were deleted since (`Places::deleted_since`).
  - **One chooses for all,** whoever has been there longest, and if they go or fall silent the next one, at once: the newest there is, and of two as old their own. The others have it from them, so all have the same one,
    also where two were as old and not the same. They wait for the word of whoever lacks it too for up to 10 s (`LACKS_IT`), and ask them once more: nobody else can say that theirs is newer.
  - Not repaired: how long somebody whose return is in still counts as apart (`waits_for_others`, for places of which this player had something before). In `l44-753a` that was 54 s for A and B [measured].
  - Tests: `two_in_a_place_that_both_lack_don_t_wait_for_each_other`, `one_of_those_who_lack_a_place_takes_the_newest_version_for_all`, `what_was_here_before_a_joining_is_given_to_whoever_lacks_it_too`,
    `an_older_copy_may_be_of_an_earlier_frame`, `two_who_began_a_place_from_the_same_copy_don_t_wait_for_each_other`, `whoever_began_a_place_and_left_is_not_waited_for_for_good`,
    `a_place_over_which_a_guess_came_is_not_as_old_as_it_was_begun_from`, `a_place_that_began_empty_is_looked_for_if_somebody_began_it_from_a_copy`; [not run yet] the game `a_place_that_all_three_lack_goes_on_with_the_newest_version`.
- **From when a copy is:** it was right when it came here and as long as this player had the cell, whichever is later. A place that went from memory
  because it is in the domain's file is as new as this player had it last, and one they never had is older than the session (0).
- **The file is one of the copies.** Whoever has it brings a place for others at once only if nobody who is here had it later, whoever asks among them.
  Else those are asked first, and the file when its turn comes: then they say "not yet" and give it as any cell once it is in.
- **What a copy says of things that lie elsewhere is no news of them** (`lies_elsewhere` in `stood.rs`) [@vdw-physics, @engine-architect]: the
  floor of a hall that lies in a larger cell, a group that something hangs in, a crate that somebody carried off since. They go on as they
  are at the frame from which on the place does, the same for everybody, and what leaned on them falls or is pushed in its minute. If
  this machine lacks that floor's cell, or has the floor or the group only as a guess, the place waits for it, for 5 s at most
  (`Places::waits_for`). Where nobody is, a copy whose floor has changed doesn't stand in: it waits until somebody comes.
  [not run yet: `an_older_copy_goes_on_with_what_lies_elsewhere_as_it_is_now`, `a_place_waits_for_the_floor_it_lies_on`]
- **If somebody is there already with an older copy of their own** [@engine-architect, @diverge-eng], the newer one goes in as of the frame at which the
  first one came, and everything since is stepped again. If no state from then is kept any more, it goes in as of the next frame. Then what was
  thrown or carried in meanwhile stays: from when a place is in use while a newer copy is looked for, the machine remembers what lay in it
  (`Places::uses_older`, `Arrival::older`). What was moved there of the older copy's own things goes back to where the newer one has it, and what
  was deleted of them is there again. [not run yet: `what_came_into_an_older_copy_stays_when_the_newer_one_comes`]
- **A place beside a player's that nobody has stands in from such a copy, or empty,** and nobody is told before it's used [@chunks-reviewer]:
  - **What lay in it is remembered from when it came in.** Whatever comes there after that stays when another copy goes in, a newer one or the
    real one (`Places::uses_older`, `Places::came_into`).
  - **As long as somebody is asked for a newer one, a use is only remembered.** Once they have said, everybody is told once: with the newer copy, which has
    gone in by then, or with the one that stood there. After that nobody is asked for it any more. Whoever has a newer one all the same says so (4.5h).
  - **It is no real state, also if somebody had begun the place before and is gone.** So it isn't given as one, nor stored.
  - [not run yet: `what_was_thrown_into_a_place_that_stands_in_stays_when_a_newer_copy_comes`, the same `_when_the_real_one_comes`,
    `while_somebody_is_asked_a_use_is_only_remembered`, `what_goes_into_a_place_while_somebody_is_asked_for_it_stays`,
    `a_place_that_was_begun_before_stands_in_as_any_other`]
- **What lay there then and lies elsewhere by now,** where somebody is present, stays where it is (`Places::handed_older`). Where nobody is, there can be two of
  it until the count of crossings settles that (regions, `40`).
- **Their word is all there is,** as in 4.5m. Whoever has the place as it was last says so afterwards (entry `Here`), and then both count.
- [I: none of this has run yet.]

### 4.5j What two sides send each other after a time apart (regions, step 4)

Only where actions are held back (agreement.md 3c). `Diverge::apart` asks and answers (`apart.rs`), tags 32 and 33. What is in an answer is bytes
here: `pe_seams::noted` for what was noted, `pe_replica::replica::past` for a history.

- **What is asked for** is somebody's notes from a frame on, or the history of some cubes from one frame to another, at most 512 cubes. Whose it is
  and who is asked are two things: anybody who has it may hand it on. Of somebody who was let in anew it can be their old game's.
- **The answer** comes in pieces of 64 KB, up to 64 MB. They may arrive in any order, and each is kept by its number until all are here. With the first comes what it holds: up to which frame it is its side's alone, whether nothing
  happened in it after that, the last entry of each chain in it, and what is held back, in runs of places, each with the stamp of its first
  entry. The member in whose game it was made signs all of it, with the question.
- **"Not yet"** says a member whose world hasn't come to the end of its own side. It is asked again. Whoever has nothing, or lets nothing be heard for
  four seconds, hasn't got it.
- **At most four requests** are under way to each member, and eight of one member wait for an answer.
- **A history is gathered beside the game** (`returning/giving.rs`), one after the other, from what is kept as it begins, and signed with what was held then. To gather it took 0.4 to 0.7 s for a cut of 40 s and seconds
  for one of five minutes, and in the tick everything stood still for so long.
- [I: not run yet.]

### 4.5r What somebody who is gone leaves behind (every player holds the whole domain)

Where only one player is, only they work out what happens; the others are told now and then. If their game crashes, or they leave, nobody can ever say more of it than what somebody has.

- **Everybody says what they have of it with the end of that player's part** (`Parted::word`, in the entry `Gone`): up to which frame all that changed in their places is in, and
  each place that they have as of later, by where they stood themselves or had asked. All of them (tens of thousands go into an entry): one left out would count as right for whoever has less.
- **After that nothing of theirs goes in any more** (`World::is_too_late`): the others have been told what this player has, and with more than that it would keep another place than they do.
- **For each place the newest of all that counts** (`Ends::word`), and what was done there after it never happened. It follows from the log, so it is the same for everybody, whoever was
  asked first.
- **If whoever had the newest is gone as well, the next newest counts.** With the end of somebody's part everybody also says anew what they have of those who were gone before them
  (`Words::older`), since they may have been given some of it by then. From the frame on at which that end is known the word of whoever is gone themselves doesn't count (`Present::words_of`).
- **Two sides that were apart** when somebody was taken out: each says by itself what it has. Once they are together the one whose word didn't count says it afterwards
  (`Asked::late`, `Gone::late`), once, and from then on the newest of both counts. Nothing else of the end changes by that, since others have settled with it.
- **Whoever has less has an old copy until they have as much** (`AsItWas::find_old`). They get it as any other answer: whoever has the newest knows the place from then on, and names it when
  they are asked. Everybody asks at once as the end becomes known.
- **From then on the place is right, though the one who is gone was there for longer:** time stands there from the end of their part on, for everybody alike (`World::stand_since_the_end`).
- **What they had taken along** and nobody was told of stays where it was last seen: whoever worked it out until then keeps it, whoever says that it isn't there (`Ends::is_last_of`).
- **Until the end is known** nothing is right there: they may only be silent, and come back.
- **While somebody is only silent,** their places run as a guess where others come there. If several do who hear each other, the copy counts for all of them that rests on the silent one's later
  word, and with the same word a lot decides (`ReplicaImpl::rests_on_later`). They ask each other once (`Exchanging::share`), and it is taken as of a frame at which both were there, so from
  then on both work out the same. It stays a guess, as right as the word it rests on. It holds up no settling (agreement.md 3b), and it is saved as a guess.
- **Whoever lets go of their own part** (4.5m) is still here and has the newest of it themselves. None of this goes for them.
- [I: not run yet. `of_somebody_who_is_gone_the_newest_that_anybody_has_counts`, `what_a_player_who_crashed_did_is_as_the_newest_word_of_it_has_it`,
  `whoever_had_the_newest_word_of_a_crashed_player_may_crash_too`.]
- [I] **Open:** of somebody who let go of their own part and is gone before they went on nothing of this is said. The others only have what they were told of their last frame.

### 4.5q Whoever's own part is wrong (regions)

Something that others told, or a late action, may come when no state is left here from which it could be stepped again (replica.md 4.5). Then
this machine knows from which frame on its part of the world is wrong, and says nothing more of it: it states no later frame. As it is
still heard, nothing settles for anybody from there on.

- **They go over to the world of somebody who is there** as in 4.5m (`Leap::lost`), but whether that one is ahead or not. Whoever is about to go
  to another world themselves isn't asked. What they had to themselves goes in as it was at the last frame that counts.
- **It is tried until it works:** there is no staying in a world that is known to be wrong. After a failure they wait 30 s.
- **They give nobody a cell from after the loss,** and the states since the last settled frame stay until they have gone over: the one at
  their last frame that counts has what only they had.
  - **Their last frame may be one that had settled for somebody else, but not yet for them.** Then its state is gone, and the newest one
    they still keep before it counts. All goes by that frame: what somebody else had between the two is theirs.
- **With nobody there who has stated anything** for five seconds (somebody who is still joining has no world yet) there is no other version, and theirs counts as it is (`Replica::let_loss_be`): what was lost stays out of
  it, and nothing waits for that any more. The same goes if everybody who is there has to go over themselves and does so first. Else
  nobody would have a world to go to.
- **An action from before one's world began** is handled alike (`lacks_an_action`): whoever lacks it gives nobody anything, since every state they have
  is from after it, and goes over. If two lack one each, one of the two worlds counts without either.
- **Whoever notices last has the world that counts** [@engine-architect, @chunks-reviewer]: if all the others are on their way to another world already, this
  one counts as it is at once. Else the others would ask for good, and this player would have nobody to go to. Also if it still has a state from before
  the loss: whoever begins with that asks for the places as of the next frame that is stated, and that is from after it.
- [I] **Open, to be done before v0.4.0:**
  - **An action by which somebody comes or goes** is never let be, since who is a member can't differ from what everybody has signed. If everybody
    who is there lacks one, there is no way out: that world gives nothing and settles nothing. The log names it.
  - **If whoever signed the missing action has left,** the others still see that the world they go over to lacks it, and begin anew each time.
- **Whoever is only arriving** has nothing to end, and starts anew (4.5i).
- **Whoever was on their way because they are too slow** (4.5m) and loses something too doesn't stay in that world either, though nobody is ahead
  (`Leap::is_lost_too`).
- **Of two who lose something at once** each finds alike who goes: the one whose part ended first, and in the same frame by the name
  (`leap::goes_first`). The other one's world counts.
- **The log says it** when it is noticed, and when they go over, with the reason: something that couldn't be stepped again, an action from before
  the start, or that somebody's part ended and it became known too late.

[I: `whoever_lost_something_goes_on_trying`, `whoever_is_slow_and_lost_something_does_not_stay`, `whoever_lost_something_goes_over_to_the_others`,
`whoever_lost_something_keeps_what_only_they_had`, `somebody_joins_a_world_whose_loss_was_let_be`, `somebody_joins_just_as_something_is_missing_there`,
`two_who_each_lack_an_action_from_before_their_start_settle_again`, `whoever_notices_last_that_something_is_missing_has_the_world_that_counts` and
`of_three_who_lack_something_the_last_one_s_world_counts`, not run yet]

### 4.5k The course of a return (regions, step 4)

`course.rs` says what one machine does from hearing somebody of another side again to having one history with them. It has no network, clock or world of
its own: the driver asks, steps and puts in what it says. Why it comes out right: `returned.rs`, agreement.md 3c and 4.5j.

- **Gathering.** Everybody connected is asked for their notes and what their world holds (4.5j), from five seconds before the first action held back
  here on, or from further back if somebody turns out to lack something from before that. Whoever holds the same is of one side, whomever they heard.
  What was for others only doesn't tell two apart, as long as it may be: at the end of a chain each names up to where it was so (`Holds::passed`), but not of somebody whose
  world isn't put together with theirs yet. Else two who are far from each other counted as two sides, only one of them was joined, and the other one brought a second return,
  from states of before the first: what the returned player had deleted was there again (case 4). [not run yet: `whoever_was_not_meant_by_what_somebody_did_last_is_of_their_side`,
  `what_was_for_others_at_the_end_of_a_chain_is_said_with_what_a_world_holds`, `what_somebody_did_apart_is_not_said_to_be_for_others_until_it_is_in`]
  That all of somebody's is here may be known before how far their chain goes. So nobody says what their world holds before they know that of everybody on their side, but for ten seconds at most and not for whoever is gone or silent, and what is
  known only later comes to what they say. Else the last action before a return is missing in one of the two, stays held back, and no state is left to begin it with: nothing settles any more (the small game on
  the laptop). [not run yet: `what_was_for_others_right_before_a_return_is_said_however_late_it_is_known`,
  `how_far_a_chain_goes_is_waited_for_before_it_is_said_and_said_later_if_need_be`]
  What doesn't come within a minute from somebody who is heard counts as all where its player was; so does what still names an action that nobody has ten seconds later. The log then says whose notes the return goes without, for which action, and which places
  count as theirs for that.
  **An edit counts from any distance,** so where somebody was isn't all that stands for their notes (`Here::did_without_notes`, `Returns::did_far_away`). All held back edits are done once, in their order, to what both sides had as they
  parted. For each one of whoever gave no notes that says where the thing was, where it went, what went along, and where something was made, and one that is refused for want of what others did in the meantime counts
  where it would have put something. These places count as such in which somebody only acted from afar, not as such in which they were: nobody is asked for them, and whoever plans works them out. Without that such an edit was in no plan. Whoever
  had got the notes in time had it, and somebody who was too busy didn't and never asked for it, and nothing settled any more for the two (`far_e6`, @world-model).
  Only where notes are missing: it costs some 15 µs for each edit on the game's thread. *Known gap:* where this side's own notes are missing, its own edits from afar aren't named here; they are in its world. [`an_edit_from_afar_counts_though_nobody_noted_it`,
  `what_somebody_made_far_away_is_there_though_nobody_noted_it`, `what_somebody_did_to_what_another_one_made_counts_though_nobody_noted_it`]
  **What nothing here can date any more** (case 46, `l46-1052a`, `l46-1052c`): an action may be here, and still nothing says where its chain stood when the two parted, as that stretch isn't on disk. That never gets better. So after the same
  ten seconds all histories, this machine's own too, are compared from the first frame on from which each of them can be placed (`Course::compares_from`), with everybody's notes, and the log names both frames. The parting itself is known all the same if
  one of them names the first action that they lack, with its stamp. *Known gap:* if nobody does, what the two did
  otherwise before that frame no return brings together; it shows only in the comparison of what is there now, and another machine that can still read it may plan from an earlier frame.
  The two may then also see a first action that they don't share at a different frame each (`first_of_both`). Where only one version may stay, each could choose another one.
  Whether a game that has ended did anything after its end is looked at too. If nothing here can date that end any more, the game counts as given without notes after the same ten seconds (`after_its_end`,
  @chunks-reviewer): its actions stay as they are, and all places where its player was count as theirs. Whether they go in is still an admin's to say.
  [not run yet, red without it: `what_can_t_be_read_any_more_holds_no_return_up`, `a_game_whose_end_can_t_be_read_any_more_holds_no_return_up`]
  Whoever steps again only from a later frame on than the one at which their history became a mixture gives their notes and their history up to before that frame all the while, since nothing changes there any
  more; the notes say that they end there (case 44, l44-757c: somebody stepped again without a pause, and the others' returns waited for a hundred seconds; case 4, l4-757d: for ten
  minutes, for its history). Their own return is planned, worked out and put in meanwhile too, as long as it is as of an earlier frame. While notes are missing, the log says every 30 s
  whose, and at theirs why they aren't given.
  Whoever asks for notes names the frame that they have to reach (`ApartAsk::Noted`): the first end of any history that it knows of, its own or another's. Whoever steps again only from after that frame gives
  them, whatever their own end is. Somebody who has everybody's actions in has none, and else said "not yet" for as long as it stepped anything again: in case 45 (l45-884) another player's return waited 18
  minutes for that. If the two are compared up to a later frame after all, the notes ended too early, and the next question names that one (@engine-architect, @chunks-reviewer). [V, both red without it:
  `what_was_before_the_frame_from_which_it_steps_again_is_given`, `a_question_for_notes_names_the_frame_that_they_have_to_reach`]
  Whoever answers "not yet" is there, and steps its past again: they are waited for until thirty seconds after they last said so, a minute at least and five at most. So is whoever is heard and says nothing (`HEARD`, 60 s): their answer may lie behind megabytes of late actions. After ten seconds two went on without each other's notes, with ten thousand places each (case 45) [not run yet: `whoever_is_heard_is_waited_for_though_they_say_nothing`]: a busy PC may need more than one, and the other half of
  the time until one of them goes (4.5s) is left for the return itself (@engine-architect). The time in which this
  machine does so itself doesn't count (`Course::stands_still`). For everybody joins as of the earliest end that somebody's notes name, and whoever is left out takes theirs
  with them: then each side joins as of another frame, and nothing settles any more (case 4). [not run yet: `whoever_says_not_yet_is_not_taken_for_silent`,
  `the_time_in_which_this_machine_steps_again_itself_is_no_waiting`, `two_who_step_their_past_again_still_wait_for_each_other`]
  Notes begin where whoever wrote them first missed somebody: whoever is asked from an earlier frame gives them from there on, and says so. Most often
  all sides have the same up to there. A machine that can't say what it did itself waits, and after those ten seconds counts as all where its own player
  was, by the trail of who was where, never as if it had done nothing.
- **Notes that begin only after the parting** (`Noted::since`). Of the time before a joining, or before somebody came, or before it missed anybody, a machine has no notes, and
  it says from when on they name all there was. Whoever never missed anybody has no notes at all, though the other one may have missed them. If nobody on a
  side has noted everything since the first frame that not all sides share, all counts besides where these players were from then on, and where those
  were who did something there and aren't here any more. Whoever only came later did nothing before. As long as one has noted everything, that names
  all places in which anybody of the side was.
- **Whoever holds what both sides did gives all of it, but not if they came only after the parting** (`Course::givers`, @world-chunks, @engine-architect). A newcomer begins with the world of one side. The other one's actions come to
  them as to everybody, but nothing of what came of those from before their start. If they had begun to note since, both sides fetched every place from them and nobody worked anything out: what one side had done was given up for a
  copy that never had it. So their world has to go on from before the parting: whoever is let in, also once more or after a crash, begins a new chain, and whoever goes over to the others' world has an end of their part, and
  both say the same on every machine (`came_since`). Or they have said that they put the two together; and they don't say that they lack
  the part of either. As long as anybody else holds what a side did, that side isn't joined by way of them either. Whoever got their start from a world with both in it has all of it too and isn't asked: that costs only that it is
  worked out. [not run yet: `whoever_came_only_since_they_parted_gives_nothing`, `whoever_has_no_notes_at_first_makes_them_once_they_have_been_asked_for_a_while`]
- **Notes that end too early** (`Noted::reaches`, @chunks-reviewer, @engine-architect). A slow machine may be behind the frame up to which the sides are compared. What
  moves there until then would be missing from its notes, and nothing else names it: a box of theirs may roll into a place where this side did something too. So notes
  say how far their machine had come, and all that its side did is here (`HoldsBack::side_here_to`), and whoever's end before that frame is asked again each second, for a minute from when that turned out. A machine that is behind itself
  waits until it is there. [not run yet: `notes_that_end_too_early_are_asked_for_again`, `whoever_was_early_is_asked_again_after_somebody_else_s_silence`]
  - **The same goes for what they say that their world holds,** which comes with the notes. Somebody is asked as soon as anything of theirs comes, some frames before they
    notice that they hear the others again. Joined by that answer as of a later frame, each side left out the other one's last actions, and the two came to something
    else (seen in a trace). [not run yet: `what_was_said_just_before_they_heard_each_other_is_asked_for_again`, `nobody_says_more_than_what_is_here_of_their_own_side`]
- **From which frame the sides are compared:** the first action that one of the histories holds and another one doesn't, also if that lies before anybody was
  apart from this machine: somebody may never have got to join what this side joined back then. By that frame (`Job::parted`) every machine sorts the
  places alike. Each works them out only from where its own world has everything that anybody did up to then (`Job::apart`), and has its states from.
  - **Whoever lacks an action says when it was** (`Holds::parted`, @chunks-reviewer). They hold it back, so it stays in their memory, while it leaves that of
    whoever has it in effect after about 70 s. If both hold back the beginning of a run, and one has what came after it, that beginning
    counts. It goes only by what the two say, so both find the same frame. A stamp that is too early costs work and does no harm. One that is too
    late hides what was done before it, and the other side takes those places without it: whoever gives a history is believed about it anyway.
  - **Known gap** (@chunks-reviewer): if one of the two answers before any action of a third one has reached it, it can't name them as held back. The other one then
    goes by when anybody was last apart from it. It takes somebody joining the third one right before the two lose each other.
  - **If `apart` is later than `parted`,** the other side's states of `apart` lack something. So a machine begins only with its own. It fetches a place of
    which it has none from then (`Job::elsewhere`), with whatever hangs together with it, by where things went here and by what the others say.
    Whoever still holds something back has the states from `parted` on and can work it out. They don't leave it to whoever is there: if somebody's notes
    begin only after `parted`, everybody works out all the disputed places that they have. Each place needs a state of the frame from which it is worked out, also where
    both are known to have come only later: whose notes begin late names nothing that came there before (@chunks-reviewer).
  - **Something in a disputed place may be a guess for both sides in the states it would begin with.** Whoever has only just come into a world has guesses for some seconds, and may lose the others before
    they end. Nothing in a small world ends one, so all of it was worked out for minutes, came to nothing at the end, and was tried again the same way, until the player was sent away and what
    they had done was lost (case 44, 721: another player's hand, a kilometre away). So:
    - **The small world looks before its first step.** What turned out to be right just as it is, on either side, is no guess (`is_known_by_now`). If one is left in a place of its own, it names that place
      (`Ran::CantBegin`), and the return is planned anew without it, at once and without counting as a try. What is a guess only for a place that isn't there doesn't count: that one may still come.
    - **Who works the place out then:** of those who were in it since `parted`, whoever has been there longest without a break, by the signed positions as of `parted`, which go along with a world that
      somebody gives. So everybody finds the same one, however far back their record goes (@chunks-reviewer). They leave it to nobody, the others fetch it. If nobody was there, it is
      the player on the side whose version would stay, with the smallest key. Whoever that is and has no guess there works it out as ever.
    - **If they have a guess there too,** it begins with the first state of either side in which there is none. If there is no such state, it counts as it is: nobody knows better.
    - **A guess that comes in only on the way, from outside,** shows as it is to be put in. If it was one before the small world began, the places it came to are named the same way.
      Where such a place counts as it is here, since nobody knows better, the guess ends there: named once more, the next plan came to the same, five times (case 45, `l45-960a`).
    - **Known gap** (@chunks-reviewer; for v0.4.0): if it begins with a later state, since there is no guess in that, what the other side did in the place before that state is lost.
    - **Known gap** [@light-bounce; for v0.4.0]: if whoever is named has a guess there and only states from after `parted`, they leave the place too, and nobody works it out.
      It is empty for nobody then: whoever had it goes on with what they had there before the joining, as with any place that nobody gives. That may be two versions, which the comparison by cell
      (4.5h) settles, and what was done there apart counts only as far as the one that stays has it.
  - **A place may be wanted before the frame it comes in at,** when somebody comes to it in which something of the small world lies already. Whoever comes there first often had only an old copy before that,
    and then neither side has the place from earlier. It comes in as it was to, with the first state in which a side has it for certain, and what came to it by then waits (`Again::later`). The whole
    return was given up for that, three times in one game, and another player was sent away for being gone too long (case 4, 730).
    - **Known gap** (@chunks-reviewer; for v0.4.0): until it comes in, which was 43 s in that game, what this side did in it isn't in the result. If something waits there that is in the other side's state
      too, that one takes its place, so a push that only this side gave it is gone. And the two sides may begin the place at different frames and come to different results; the comparison shows that.
  - **If nobody of the two sides has notes from `parted` on,** nobody has the states either, and nobody is left to leave a place to. Each did so all the same, all three fetched the places in which
    they had met, and a box that was put there while they were apart was gone from every world (case 44: in seven of seven such games, and in none of four others). So one of them works it out for all
    (`Job::for_all`), whether they have the place or not.
    - **Who:** of whatever hangs together, the one of those who were there since `parted`, by their signed actions, whose notes begin first. Of several that begin at once one on the side whose version
      would stay, then the smaller key. If nobody was there, the same among all. That goes only by what everybody can see, not by what this machine has. It doesn't hold if somebody never missed
      anybody or gave no notes, or if somebody on neither side has it from `parted` on: then nothing changes.
    - **From what:** their own state. A place of which they have none begins with nothing (`Base::Nobody`): the others' notes begin later, or one of them would have been picked, so nobody can give a
      state. Only if several begin at once is it the earliest that anybody has.
    - **Where it goes:** into their world also if the place is still on its way there, since nobody else has it. If it began with a real state it is as old as that; if with nothing it counts as older than
      any copy that somebody has (`Joins::for_all`).
    - The others still work out what they can begin themselves, so there may be two versions of a place. Both have all the actions in them, and the comparison by cell (4.5h) settles it.
    - **Known gap** (@engine-architect; for v0.4.0): what somebody did between `parted` and the first step of whoever works it out, and whoever does couldn't hear yet, is in nobody's world. It is up to
      2.5 s, and half a second in the game it was seen in [I].
    - **Known gap** (@chunks-reviewer, @engine-architect; for v0.4.0): in a place that began with nothing, what the others did to a thing that already stood there is lost. The thing itself stays as whoever
      works it out has it, and what was made there is in it.
    - **Known gap** (@engine-architect; for v0.4.0): if that place still isn't there when the return goes in, it counts as of frame 0. Then somebody far away who has a copy from before the parting has
      the newer one, and what was made there meanwhile is gone with it. The other way round all that stood there would be gone.
    - **Known gap** (@chunks-reviewer, @engine-architect; for v0.4.0): somebody has whole notes from `parted` on, but the place is still on its way to them. Then everybody leaves it to them, and nobody
      works it out. To do: whole notes only count for a group of places if their owner was there since `parted`. Otherwise one is picked as above, and the owner leaves those places too.
    - **Known gap** (@world-chunks, @engine-architect; for v0.4.0; read, not seen in any game): the machines may name different sides. If one counts somebody as on its own side who counts it as on neither, it may
      leave a place to them that they don't work out for it. To do: whoever is picked must be one whose own plan has the same two sides.
  - **What something came to from such a place** goes with it (`Job::take_what_was_reached`, @chunks-reviewer). Otherwise each of the two would fetch it from the other: the
    one who worked it out since it was the other's alone, the other one since something came there. So whoever works out what the other side may have had to leave takes over
    the places of theirs that it came to, if it has them from then, and names them. Whoever has one of those and works nothing of it out, since somebody else is there, fetches
    it. If it hasn't, the other side keeps its own version, and what came there is in nobody's
    world: it is counted (`Counts::nowhere`) and a line says so [I: not solved].
- **R** is the first frame at which one of the histories became a mixture, over everybody who was gathered from. An end before which the two sides
  hold the same is older than their parting: it says nothing of it, and whoever named it counts as if their notes hadn't come. If no history is a
  mixture, R is the last full ten seconds as the gathering began. It begins only once everything stamped before R is here.
  - As long as a return can't be planned, a line in the console says so every 30 seconds, with what it waits for (`Course::take_lines`).
- **Whoever goes over to the others' world while a return is worked out, or waits to be** (4.5q; case 44) hasn't got their own history any more, and what they did after the end of their part counts for
  nobody. If their part ended before R, the return is dropped and planned anew at once, by what everybody holds and says from then on; if it ended later, all they did up to R counts, and it goes on
  (@chunks-reviewer, @engine-architect). They themselves say at once that a history from before that frame is gone, never "not yet". While it is only gathered, their notes are asked for anew.
  - **Whoever's part has ended and who isn't in another world yet** (4.5q) answers only until that one stands beside theirs, and then not until they are in it: more than two minutes in case 4. So ten
    seconds after the end is known here they are neither asked nor waited for any more in that return, and a line in the console says so.
    [not run yet: `whoever_is_on_their_way_to_another_world_is_not_waited_for`, `whoever_goes_over_while_it_is_gathered_is_asked_anew`]
  - Whoever gives nothing of a history for ten minutes though they are heard isn't asked for any more of it in that return (@engine-architect): each thing that the small world lacked after that took as long again. Until
    then they may only be busy with a return of their own: then they say "not yet", or nothing while they gather it, one after the other. After a minute without a word it is asked for again under the
    same number, so whoever is at it goes on, and the answer counts whenever it comes. It was one minute at first, and then the return went on as if that player had nothing.
    [not run yet: `a_history_is_waited_for_as_long_as_somebody_is_heard`]
  - Whoever isn't heard any more is waited for half a minute from when there was a link to them last: a link may be quiet for a moment, and in games it was for 5 to 20 s. If they are back by then, they are asked
    again; whoever gives it has dropped what was asked of them. After that the return goes on without their history. Notes are asked for anew in any case (@engine-architect, @chunks-reviewer).
  - If some of an answer is here already when it is asked for again, that is thrown away, and the request gets a new number: gathered anew, it may come to something else, and pieces of two answers put together
    are signed by nobody (@chunks-reviewer). [not run yet: `a_history_outlasts_a_moment_without_a_link`, `a_link_that_is_quiet_for_a_moment_costs_nobody_their_history`, `two_answers_to_one_request_are_never_mixed`,
    `a_return_is_out_of_date_once_one_of_them_has_gone_over`, `a_return_that_is_out_of_date_is_planned_anew_at_once`, `whoever_has_gone_over_says_that_their_old_history_is_gone`, `whoever_gives_nothing_for_ten_minutes_is_not_waited_for_again`]
- **Two sides at a time,** mine and another one that holds something mine doesn't; those whose games stayed open first. When that is in, it looks again.
- **It begins only once everything stamped before R is here,** and an author's count says that only up to where it has decided to whom its actions go (agreement.md 2,
  `Carries::said_whom_below`): that takes some frames, for it goes by where things are at an action's own frame. Before that rule the last two to nine frames of the
  other side came after the two were put together, in every return. They were held back then, and a second return had to go back to before the world that had just gone in.
- **It ends** (`Course::give_up`). If nothing comes of it, for whatever reason, it rests for half a minute, and begins sooner only if somebody else is there or more is held
  back. After three tries with the same players one version stays wherever both did something: that of the side that has the first action the two don't share.
  Nobody is asked [the user, 2026-12-25]. **Only the side whose version that is gives up.** The others go on trying, find that all of it is in there,
  and fetch what it has. So all come to the same, also where only one of them couldn't do it. After twelve tries they give up too. Everybody's actions go in all the same.
  It is counted, and a line says in how many places. [I: if not even what belongs to no place can be worked out, it is tried on and on; nothing known leads there.]
  - **Whoever gives up says so** (`Kept`, tag 38; @chunks-reviewer), once it is in there: in which places its side's version stays, which it has, and as of which frame. Everybody
    who hears it fetches these places from there and doesn't work them out, also if their own part is in already (for two minutes, like any late word). For
    both sides may give up: each try is as of a later frame, and by then another side may be the larger one. And a slow machine may come to an end with it after the
    other one gave up.
  - **If both said so,** the version stays of the side that holds the first action that the two don't share (its frame, then its author's key). That is the same on
    every machine whatever frame each put it in as of. Of several of one side the earliest frame counts, or their versions would differ by what was done in between. It goes place by
    place: what only the other side named is theirs.
  - A word counts only for the same parting, and only in places that both sides did something in. It names who was on the other side: of three who all parted, the same first
    action may stand between each two of them. So it counts only if the giver is on one of the two sides, and one of those named is on the other.
  - **A thing is in one place** (`Job::gone`, @chunks-reviewer), here and where a script keeps one version: both had a box in place 5, one side brought it to 7, the other one to 6. If the
    first one's version of 5 stays, the box is in 7. The other side takes it out of 6 as it puts its part in, and says that place without it. What else was done in 6
    stays.
    - **It goes by one side's history, the same one on both machines:** by that of the side whose version stays of the last place in which both had the thing. The notes
      say where it lay as they begin (`Noted::lay_first`) and all places since. They begin before the two sides differ, so as long as both say the same it only went on alike
      on both, and what both have in the same place in the end stays there. If the other side never moved it, or that side removed it, it is taken out here just the same.
    - If that side brought it to a place of which the other one's version counts, it isn't there. Then it goes by the other one's history.
    - What somebody only carried through such a place lay somewhere else at first, and what they made there and took along lay nowhere: both stay with them.
    - A player's body is never taken out that way.
    - **Known gap** (@chunks-reviewer): what the other side brought into such a place from one of their own and left there is in nobody's world. By the version that stays it is
      where it came from, and that place is taken from the side that carried it off.
    - [I: if nobody on either side has notes from the parting on, a thing may still be in both places, or its first place isn't the right one.]
  - **More than two minutes later** nothing is worked out once more. Then the repair by cell (4.5h) is what is left, wherever two of them have the place.
- **As late actions,** without a small world: the first action that isn't shared lies at most ten seconds back, no game had ended, and nobody
  began a place without its latest state.
- **Else it is sorted** (`returned::sort`). What only the other side did anything in is fetched, and so is what somebody has already joined. What both
  did is worked out here if this machine's player is there, or it is up to this machine. What belongs to no place, such as members, rights and
  settings, is worked out every time, also without any cell.
  - **A place in which one side only acted from afar is worked out on both** (`only_marks`). Such an action is refused, as whoever does it is too far away, but it leaves its mark on the thing it named (agreement.md 3b).
    By the log nobody ever was there, so nobody is asked for the place: the other side kept its own without the mark, nothing fitted any more, and whoever had acted never counted like anybody again (797).
    It costs the places that such actions named, each as it lay, since no time runs there. Not where something came in or left as well: that only one side has.
    [not run yet: `a_place_that_somebody_only_acted_in_from_afar_is_worked_out_on_both`, `a_push_that_was_refused_while_apart_leaves_nobody_apart`]
- **An admin's word** is needed for a game that had ended if its player was let in anew more than a minute after the parting and the game had gone on
  for more than three seconds after that (the user's ruling of a minute, as @engine-architect reads it; below three seconds nobody counted as silent,
  so those are the last actions before a crash). It is one rule, `HeldBack::needs_a_word`, for a return and for what goes in as a late action
  (`HoldsBack::take_over`), and it goes by the log alone: the parting is the first action of that game that was ever held back here, and the game's end
  the last one that is here. It is always needed for somebody who went since their return never got in (4.5s). So nobody is asked less because the returner's machine says that its game ended early, has the actions named by its new
  game, or names them a few seconds at a time. What goes in unasked after a longer time is counted. Until the word is settled the joining is told of in
  `Course::asking`, and others go on. R is then the word's frame at the latest.
  **Nobody waits for it because somebody else crashed** [@engine-architect]. If two were cut off together and one of the games ended, what it had done
  is part of the other one's history, whose game stayed open: it goes in with that, without a word, each action with its own author's rights. That
  counts for somebody of whom something is held back here from no later than three seconds after the first action of the old game that is; whoever was
  heard meanwhile can't have had it. What the old game did after the other one had lost it too is in nobody's history, and waits for a word by
  itself.
- **What others told meanwhile of its places doesn't count** (`LeavesOut`, `Arrivals::leave_out`). From the frame as of which a return goes in until it is in, minutes may pass, and the players ask each
  other how places are and repair what differs, each by their own side's world. Stepped again on top of what both did, such an answer undoes the other side's part: a crate that somebody had deleted while
  away came back at a player's, and from them at everybody's (case 4, g727b) [V, read in the consoles]. So of all places that the return says anything of, also those that are fetched, whatever came
  since that frame goes, and they are asked for again. Once more (a late word) only those go in which this player has been ever since.
  - **While a player's own return is under way, what others tell of single things as of a later frame than its own waits** (`ReplicaImpl::puts_words_aside`), from the plan until it begins to go in. Their world is replaced
    from that frame on, and a slow machine had stepped it again from 8 to 27 s back for each such word, over and over: that took 5 minutes instead of one (case 45, `l45-1175b`) [V, read in the consoles]. Once the
    return goes in, its world is stepped up to the present, and each word goes in shortly before that gets to its frame, but for what the return knows better. All at once they had the game stand still for up to 2.3 s: up
    to 53 of them, 30 to 40 ms each (`l45-1195a`, `l45-1195b`) [V, read in the ticks]. If nothing comes of the return, they go in bit by bit, the oldest first. What is told as of the return's frame or before counts at
    once, since the return begins with it. A word that waits counts as got, as any other whose state is here. [V, run: `what_is_told_while_a_return_is_under_way_waits_and_goes_in_at_once`,
    `what_waited_for_a_return_doesn_t_count_if_that_knows_better`, `words_that_waited_go_in_one_after_the_other`, `words_wait_from_the_plan_on_until_the_return_goes_in`]
  - **Also what was said from afar** (`far.rs`, `Shared::leave_out`), and with it everybody's word since that frame: not all of theirs is in any more. So once the return is in, everybody is asked again
    from where their word stands in this world (`Exchanging::goes_back`; @chunks-reviewer).
  - **What a return has worked out here is in no doubt** (`Walking::are_right`); once more only where this machine's player has been from its frame on, since elsewhere what others gave stays. All that came since the parting is put in doubt as a return goes in
    (`Walking::changed_from`), since it was worked out without the other side's actions. That went for the places too that the return had just worked out with them: whoever had fetched them there got "not yet", and
    all who stood in a large place waited for each other, for 47 s in one game and for 176 s in another (case 44, l44-753a, l44-750a) [V, read in the consoles, that this was the reason is I].
    Nor is a larger place in doubt with all that lies in it, if a worked-out one does (@chunks-reviewer): whoever isn't done yet would give all of it as a guess, and the worked-out one would be a guess again.
    And no copy that somebody begins such a place from counts over it, of whatever step it is: whoever begins one lacks it. Else the copy it had begun from here before would still be compared with theirs, and
    it would be in doubt for good (loss game, round 2, @diverge-eng: what one player had put down was missing for another to the end) [V for the doubt and the two copies, read in the console].
    Clearing a place out is an edit, which goes to all and is in what is worked out; no such copy stands for it. Test: `what_a_return_has_worked_out_here_counts_over_any_copy_that_somebody_begins_from` [I: not run yet].
    Tests: `what_a_return_has_worked_out_here_is_in_no_doubt`, `what_is_worked_out_here_and_not_fetched_is_right`, `a_place_that_a_return_has_worked_out_is_in_no_doubt_once_it_is_in` [I: not run yet].
    While this player's return is in and somebody else's isn't, for three minutes at most, a guess takes the place of nothing that is right here: whoever gives it may still have the world of before
    (`right_since_return` in `cells.rs`; case 45, `l45-1175a`). What is lacking, old or a guess here comes in, and so does whatever somebody has for certain. Everybody who is
    linked is asked whether theirs is in, not only those whom the return names (`Alike::may_be_out`): it is planned once enough notes are there, and whoever's weren't is often the last one. A guess that came in
    before the return was even planned, as of a later frame, goes with it wherever the place is certain in the joined world (`Arrivals::leave_out`; case 45, `l45-1195a`).
  - **Nothing counts that was asked for before the return was in,** whatever frame it is as of (`Walking::forget_asked`, `Cells::forget_asked`; @engine-architect). Whoever gave it may not have had their own return in,
    and the frame doesn't show that: an answer about nine places as of a frame long after the return's, asked for before it and let in two seconds after it, brought a deleted tower back (case 4, l4-753d) [V, read in
    the consoles]. So in the very tick in which the return's world is there, before anything goes into it, all that waits is dropped: answers held back while something is stepped again, those still on their way,
    lists asked for (`Exchange::forget_asked`), older copies being looked for or stepped beside the game, and those read from the domain's file. What is lacking is asked for anew, which takes one way there and back.
    Whoever is asked then and isn't done yet says "not yet" or gives a guess (`Walking::has_the_world_of_before`). A place that this machine wakes itself may go on: it only goes in if it is as it was when that began.
  - **And what comes while its last steps are made** (`ReplicaImpl::leaves_out_now`): it would go into both worlds, and may be from somebody whose own return isn't in yet (@engine-architect).
  - Tests: `what_came_before_it_goes_in_the_first_time_doesn_t_count`, `what_was_said_from_afar_of_a_return_s_places_doesn_t_go_in`, `after_a_return_it_is_asked_again_from_before_it`,
    `what_was_asked_for_the_world_before_comes_to_nobody`,
    `a_list_asked_for_the_world_before_comes_to_nobody`, `once_a_return_is_in_nothing_is_looked_for_that_was_before` [I: not run yet].
  - **Nor does what was told of single things** (4.5), from the return's frame on: those that lie in one of its places in its own world, and those that went (`ByReturn` in `cells.rs`; @engine-architect, @domain-eng). Whoever
    told of one had only their own side's world, wherever they had it: a box that somebody had deleted, and the tower that they had toppled, were back for everybody, since a third player had told of them for a later
    frame before their own return was in (case 46, `l46-1107a`) [V, read in the consoles]. The same goes for what this player had decided of a guess that nobody has for real (`Ended::leave_out`), and for
    what is told while the last steps are made. It goes in again once it is told otherwise.
    What somebody tells of them after this player's return is in, but before their own is, doesn't count either (`Returns::others_not_in`): the returns of slow machines go in up to half a minute apart. Who that
    is this player knows from asking for what their return came to (`alike.rs`), for a minute at most. They are asked each second, and say it at once, though something is stepped again there: that alone had taken half a minute (`l46-1107a`), and all that they told meanwhile
    would have been lost (@chunks-reviewer). [not run yet: `what_is_told_of_single_things_before_the_tellers_own_return_is_in_doesn_t_count`]
    **Known limit** [for v0.4.0]: what was right of it isn't told again, so a ball that somebody throws to where only this player is, in those very seconds, can be gone. [not run yet: `what_was_told_of_single_things_before_it_goes_in_doesn_t_count`,
    `what_was_decided_of_a_guess_before_a_return_doesn_t_count`]
  - **Nor does what comes along with another place.** An answer brings whatever is held to something in its places, wherever that lies, and with the largest places nearly all there is around somebody.
    Those are no places of a return, so an answer about eight of them alone brought a deleted tower back two seconds after the return was in, and again each time those steps were made anew (case 4,
    `l4-741-p4`, `l4-739d`). So whatever is held to something in a place that is left out stays away with its own place, which is asked for again (`Arrival::but_all_in`); of a floor, or a
    group without a body that things hang below, only that one itself, if it lies the same in the world of the return. [not run yet: `what_hangs_with_something_in_a_place_left_out_stays_away_too`]
- **Whoever was away once more while it was worked out** stays apart: only what the job was about goes in of theirs, and the rest is a return of its own.
- **Scripts run in the small world** ([@engine-architect], step B; `replica/again.rs`, `replica/script_runs.rs`). There they run as if all of the world were there. After each frame it is looked up what they went by, and what
  isn't inside joins, as for an action or a touch; then the frame is stepped once more with it.
  - **Of one that runs on something inside:** what it asked for by its id, what it did something to, and whatever is where it searched.
  - **Of one outside, on the side that is right about it:** if it did something to a thing inside, asked for one that has changed, or searched where one is.
  - **Each history says what its scripts went by** (`Notes::runs`, in the bytes of a history from version 3 on): by object, with ranges of frames. One at rest costs a line however long it lasts, 68 bytes for ten minutes and 58 kB for
    a thousand objects [V, `ten_minutes_at_rest_cost_a_line_for_each_object`]; one that goes by its own rows alone costs nothing. A search that moves has a box a little larger than it is, so there is a new line every few metres.
  - **What lies far away and at rest costs next to nothing** (`replica/by_what.rs`): the lines of a side are looked up by what they name and by where they searched, so a step goes by what is inside, not by how many objects with
    a script there are. 4,000 far away that search around themselves: 0.25 to 0.29 ms a step, 4,000 without a script 0.21 to 0.22, nothing 0.11 to 0.14; with all lines gone over it was 16 to 29 [V,
    `what_scripts_at_rest_far_away_cost`, Windows, one run]. The same are found as by going over all of them [V, `the_same_are_found_as_by_going_over_all_lines`].
  - **What it doesn't do:** what scripts may use together isn't looked at, and in the small world fewer of them run. What was a guess on its side has no line. A pure link outside that reads something inside doesn't run while
    nothing changes, so it has no line either, and doesn't join when that something changes: it is due in the next step after the return, and its value comes right by itself, but what came only of a value in between is missing (a
    counter that would have gone up twice) (@chunks-reviewer). A method called on another object that searches there counts as a search of its caller's, around the caller.
  - **It still ends with `Failed::Scripts`** if a script elsewhere did something to a thing that lies in no place and nobody's notes say which. Whoever lacks a module is refused, and tries again later. After that one version stays, as below.
  - **An old game** in which a script lies still asks an admin which version stays.
  Tests: `again/scripts.rs` in pe-diverge [V], `a_place_with_a_script_is_worked_out_like_any` [V]. Before, one version stayed in all cells that hang together with one in which a script lay: with one
  script a kilometre away that was nearly everything two had done apart (case 45, `l45-818`) [V, read in the consoles].
- **Where a place can't be worked out, one version stays** (`Did::Cant`: a script that can't run along, or whoever gave up), in all cells that both did something in and that hang together with it (`course/together.rs`): what one
  group lay in, where one thing went, and what lies next to each other. The rest is worked out. The version that stays is that of the side that has the first action the two don't share. It goes by the
  actions alone, so every machine finds the same; of a game that had ended an admin says which. Both versions are saved, and both players read a line. It goes against 4.3, where players with two versions choose, place by place; only
  rare cases are left for that.
  - **Only the side whose version stays puts its own in, and says where** (`Kept`, as whoever gives up). The other one waits, looks again after half a minute, and once that is in it fetches what is
    disputed from there, like after somebody gave up; what it lost it knows by that word. After four times as many tries as elsewhere it gives up itself. For the two may take other
    places for disputed: whoever got the notes too late takes all where the other player was. Each going by its own list left places to the other one, and nobody had them (case 45,
    `l45-818`; @world-chunks, @engine-architect).
- **Before anything goes in, everybody says where things went** (`course/went.rs`). Each works out only the disputed places its player is in, or that
  are up to it. But with both sides' actions a ball may roll on from one of them into a place where it was on neither side, and whoever has
  only that one can't know.
  - **Also what went from one disputed place to another one** (`went::to_say`), though both are disputed for everybody. Somebody may work out only the second one: whoever is only there, or comes later, when whoever was first has
    all of it in and gives everything but that place. By themselves they see nothing come, as in neither one's own history it did, and their version counts where they are: a crate that both had pushed was in no world any more
    (@api-eng, `what_goes_where_only_one_of_them_was_with_what_both_did_is_there`; `what_went_from_one_disputed_place_to_another_is_worked_out_in_both`) [V: the second one, and the game but for its third part, whose limit of 10 s is too tight: a place comes after 14 s there]. If there are too many such groups
    to be named, only what came to a place that isn't disputed is.
  - Once a small world has come to R, its machine names groups to everybody connected (tag 34): the disputed places that something went between, and
    every other place that anything of theirs left or came to since the parting, on either side or now. It goes by what happened, not by
    whether it came out otherwise. Whoever comes in meanwhile hears it as well, and whoever has nothing to join says so.
  - Whoever has one of these places, or works out one of the group, adds the group's disputed ones to its own and works from the parting once more, as
    of the same R. So does a machine whose own small world comes to a disputed place that it didn't work out. That can go on, but the
    set only grows; after the third time all disputed places are worked out at once.
  - **If a machine works any out and leaves at most 256 to others, or fewer than it works out itself, it works those out too, from the start** (`Job::take_the_rest_too`). Something nearly always went into one of
    them, and all was stepped once more for that: 16 to 36 s, for 20 places among 280 (case 45). At first only "fewer" counted: 41 of the 48 returns in cases 44 to 46 that worked out 7 to 61 places and left 15 to 62 were
    stepped two or three times. The time goes by the steps, hardly by the places: about 20 s with 16 places as with 64 [V, read in 390 returns' consoles]. The limit was 64 until a machine
    left 117 to others and stepped all of it twice, 175 and 158 s, for 15 of these (`l45-1157b`). In 728 returns a step took 3 to 5 ms at the median, with up to 16 places as with more than 512
    [V, read in the consoles]. Beyond 256 it stays as it was: somebody far away may have a quarrel of their own there. A machine that works out nothing doesn't begin to for that. The console says each time why it is worked out once more, and for which places. [not run yet:
    `the_few_places_that_are_left_to_others_are_worked_out_from_the_start`, `up_to_256_places_are_worked_out_in_one_go_and_more_are_left_to_others`]
  - It goes in once all have said it, or after ten seconds without a word from somebody. Whoever is still at it says so every three seconds.
  - What somebody says only after that still counts for two minutes: it is worked out once more from the histories of before, which are kept for that, and
    goes in as of the same frame.
  - **Until two have the same, they compare nothing, but for two minutes at most:** from R on the hash over the actions that both were to have
    takes in the disputed places from which anything reached a place that both had then (agreement.md 3b). Somebody who had none of them isn't
    held up. In statements of later frames than two minutes after R, as long as a late word counts, they aren't in it any more, whatever made
    them differ. Then the two compare what they have: if it's the same they are one again, and if some places differ, those are put right by
    cell (4.5h), also while the returner doesn't count yet. [@engine-architect]
  - **Whoever fetches from somebody who has joined the two already** puts it in as of that one's R, if it isn't later than their own, and takes over
    the groups that one has said, with what they came to. So both reckon with the same.
    A place that they name and don't have themselves they can't give with what came to it there: that is worked out here, from where it came,
    if this machine has the place (@shader-reviewer). What they said of earlier joinings since the parting counts as well.
  - **Whose notes came too late** (more than a minute): whoever lacks them takes all places where that player was for disputed, more than the
    others do. If they name one the others don't know of, those work it out too, but only if one of those the return is about was there
    between the parting and R, by what they signed.
- **If somebody else falls silent before all here are one again,** their return begins at the R of the one before (`Returns::shares_up_to`): up to there this world
  has what everybody here did, and its states from before that are gone. It doesn't if they fell silent before that R and the return didn't count them. As long as it went by the first
  parting in any case, there was no state to begin from, and the return came to nothing every time (`NoState`).
  **Unless that somebody hadn't all of it in yet:** then they share less with this world than everybody else here does. A, B and C: C was away, and B has put C's part in, while A is held up with it. If A drops out now,
  B's world and A's part at C's parting, not at R. So as long as anybody who is heard says that somebody's part isn't in yet (`Stating::lack_a_part`, by `With::not_in_yet`), a machine keeps its
  states and notes from before that return, as it does while somebody is away (`Job::keep`, decided as the return is planned), and doesn't count all as together. It costs what being away costs, until that one is done, and for ten minutes at most: whoever states nothing any
  more goes on saying what they said last. Without it
  B never got what A did after dropping out: each return came to nothing (842). [not run yet: `what_one_of_three_never_got_to_join_isn_t_lost_when_they_drop_out`]
- **What was thrown into a place that isn't here** [@engine-architect, @chunks-reviewer]. A thing stops there, since nobody is there, and is a
  guess on the machine that knows of it. It stays until some place holds it for certain:
  - **Each side says which places it only knows of** (`Noted::lacks`). Such a place is worked out from the other side's version. Nobody fetches it
    from them (`Noted::gives`).
  - **If neither side has it** (`Base::Nobody`), each works it out, begun with nothing, with what went there on both sides. It isn't here afterwards
    either, and the things wait in it as guesses. If only one side threw something in, whoever threw it keeps it.
  - **If both began the place with nothing,** it is worked out from nothing, with all that both did. If they began it from copies, or one of them did
    and the other only threw something in, it goes on from the first kept state of the newer version, with what the other side made there or
    brought there.
    What that side did there **on purpose** before that state (an edit, or an admin's `Clear`) counts at its own step
    [@engine-architect]: what it is about joins by itself, before its place is there (`Again::before_it_began`), so that what
    both did to the same thing is in its order. As the place comes in, what is here and is another by then stays as it is, and what went stays gone
    (`is_newer_here` in `cells.rs`; case 45: a deleted box was back for everybody). [not run yet: `what_was_deleted_before_its_place_began_stays_deleted`,
    `what_was_done_on_purpose_before_its_place_began_counts`]
    **Known limit** [@engine-architect, for v0.4.0]: what followed only from pushes, hands and scripts there before that state isn't in it, so a
    box that somebody carried there lies where the other side has it; nor is an edit on what was a guess for whoever made it. The console says how
    many changes of whom on which things, and names the edits among them (`WorksOut::dropped`); `ReturnCounts::dropped` counts them.
  - **Whenever a place begins here,** empty, from an older copy or from the file, what waited there comes in with it, gets the minute it missed, and
    is no guess any more (`begins` in `from_file.rs`). If the place's real state turns up later, what had waited there before comes along
    (`Again::waited`).
  - **If somebody else began the place without knowing of it,** no copy of theirs takes the thing away, however often one comes and whatever else
    made it a guess (`waiting` in `cells.rs`): it was a guess since before the place began. It stays one until they have been told, as soon as
    one of them has the place in the ring around their range or is present there (world-model.md 3.5b), and say so. The same
    where the place begins here and the thing was a guess before it got there.
  - **If the place comes in standing still, by nobody's word,** since it lies in the ring and nobody has it, what waited there stands on in it as
    it was, with a mark that says since when, and is no guess any more.
  [not run yet: `what_waited_in_a_place_that_comes_in_standing_stands_on`, `what_waits_in_a_place_that_somebody_else_begins_stays`, `what_was_a_guess_before_waits_too`,
  `what_both_threw_into_a_place_that_neither_has_waits_there`, `what_waited_in_a_place_that_was_never_here_stays_once_it_begins`,
  `what_waited_in_a_place_stays_when_its_real_state_comes`]
- **A place that was worked out is right up to the frame as of which it goes in** [@engine-architect, @world-chunks] (`put_worked`), whichever side's state it began with, and however long that side had
  had it: the state was right there, and all that both did in it since is in. Only one that began with an older copy is as old as the copy (`Worked::since`): somebody may have been there after it. What
  the other side did while the two were apart makes nothing old (`Trail::joined`).
  - **Why not as old as the state it began with,** as it was until 2026-12-26: whoever had come there after the other player then took their own for old. They looked for a newer one, gave theirs to nobody,
    and took what the other one still had from before the return. A box was gone from every world (case 44, `l44-739c`).
  - **What this player had in a place that is fetched is right only up to the parting** (`own_in`), however long they were there afterwards: what the others did from then on isn't in it. It goes on, if nobody
    gives the place, and anybody's newer one takes its place.
  - **Whoever was to give it has gone before it came** (`Course::takes_over_from_the_gone`): all of the other side who had been there since the two parted, and nobody else has all of it in. What they did there is in the log here, so the return
    is worked out once more with those places, from this machine's own state of when they parted, as a late word has it done. Else an old copy went on as right, without what they had done there, for everybody who stayed and without a
    word: a crate that somebody had thrown lay where it had been (`far_e3`, @world-model). It is looked at once a second for five minutes after the return is in (`TO_COME`), as long as a place is still to come from them: only what somebody gives for certain counts as come, by whichever way (`Walking::is_given`), and not the old copy that goes in after a minute so that settling goes on, nor another one's old copy that somebody passes on after the place began from it. Of several places only those that can begin here are worked out, and the log names the others. What is worked out wins over that one, also where somebody has walked in since and it is awake: it wakes anew from what was worked out (`still_is`). While it is on its way in no old copy goes in on top (`Walking::go_without`). All from the return on is stepped once more beside the game for it, three times at most; what can't be had in the end is said in the log. Nothing changes as long as one
    of them is heard. [`a_place_whose_giver_has_gone_is_worked_out`]
  - **Of such a place nobody can know that nobody gives it, until all who are linked are one with this side** (`waits_for_others`): whoever still puts the two worlds together isn't asked, and can't say
    what came of it. So it waits for them, however long that takes. Any other place that a player comes to waits a minute for them at most. [For v0.4.0: show this player's old version there meanwhile, as
    a guess (@engine-architect).]
  - **Known limit:** if it turns out only later that a third player was there between that state and the return, and neither side knew it, nobody looks for theirs. If they come back, that is a return of its
    own, and it counts then.
  [not run yet: `a_place_that_was_worked_out_is_right_up_to_where_it_goes_in`, `what_was_worked_out_is_newer_than_what_anybody_had_before`, `whoever_still_puts_it_together_is_waited_for`]
- **A late word on who had a place last** [@engine-architect] (`course/starts.rs`). The places that somebody had used without their real state begin
  from the newest there is, and which that is follows from everybody's signed actions alone. If one of these comes only after the return went in, this
  machine may have taken another state. So for two minutes it looks once a second whether its log names another now; that costs nothing as long as
  nothing came that lies before the return. Then it works all of the return out once more, from the histories of before, and puts it in as of the
  same frame, so nothing that was done is lost. Nobody says what they began from, and nobody could name a wrong state.
  - **It goes into this machine's world as it was before the first time,** which is kept for that. So all is as if it had come out so at once: a
    place that had been fetched can be worked out now, and one that had been worked out can be right as it was here (@chunks-reviewer).
  - Of its places in which the player has been ever since, nothing counts that came from others meanwhile, and nobody is asked for them:
    whoever got them from here has the wrong ones still. **Where the player had left and come back,** nobody here knows what was done in
    between, so what came then stays, and the repair by cell is left with it.
  - What is compared with is always what is in. If it comes to nothing the second time, it is tried again after half a
    minute. What never went in, as when somebody comes back while it runs, is counted as too late. If it ends with `Failed::Scripts`, one version
    stays, as at the first time.
  - Whoever got one of these places from this machine since is told that it is another now, and asks for it again (4.5g). What was given is
    remembered for four minutes.
  - Meanwhile the repair by cell (4.5h) leaves these places alone: no version counts because more have it, and no player is asked.
  - A word that comes later than that is counted, and the repair by cell is left with it. The same goes for two who sorted at different moments
    while the one who had the place last was leaving.
- **The actions go in only with the world:** when the small world has come to R, all are taken in and the world is stepped on from R beside the
  game. For those seconds the log is ahead of the running world, so nothing goes out by the log: a joiner, a request for notes or for a history gets
  "not yet", statements go by what the running world was stepped with, and a game that is closed is saved as before the joining. If the small
  world comes out open, nothing was taken in.
- **The small world begins at this machine's own newest state from before the parting,** also if the other side gives its history only from later on: it gives it from the first
  action on that the two don't share, and that may be long after, if nobody did anything for a while. All actions before that are shared, so this side's own notes name
  what the other one's would. [not run yet: `it_begins_before_the_other_side_s_history_does`]
- **Each place begins at a state that both sides have,** from after both partings, and those are never the same frame. So for ten seconds after somebody fell silent
  every machine keeps a state each half second, at the same frames; after that one in ten seconds. The first of them is the last one from before the parting, and all is written down
  and stepped again from there: both mostly go on acting without a pause, so the first action that the two don't share comes right at the parting. The other side is asked for its history from this machine's own newest
  state on: whoever parted later has some that the other one lacks, and a history that begins at one of those would go with nothing here (@chunks-reviewer). What both did in
  between the two partings, if there is such a frame between them, still can't be worked out: then one version stays after some tries. A silence is noticed only after some seconds, and all since the parting is
  then stepped again beside the running world: that re-run keeps the same states and hands them over. [not run yet: `what_both_did_soon_after_unlike_partings_can_be_worked_out`,
  `what_both_did_after_the_close_states_can_be_worked_out`, `what_both_did_before_they_noticed_can_be_worked_out`]
- **If the small world comes out open,** or no state from before the parting is left, nothing goes in, and it is tried again after 30 seconds, or once
  somebody comes or goes.
- **How it goes in** is in world-model.md 3.5e.
- **What came of it is compared once** with everybody else who worked it out (`returning/alike.rs`): a hash for each cell as of R, asked for as notes are,
  for three minutes at most. Afterwards two compare only places that both have, so nobody would notice two small worlds that disagree about what
  rolled from one's place into the other's. Cells that came out otherwise are named in the console and counted. Nothing is changed by it: where
  both have the place their statements don't fit and that repairs it, and where only one has it theirs counts from then on. It covers what
  the world's rows say, not contacts. Two whose R differ, which takes notes that didn't come in
  time, can't compare; the console says so.
- **A place that gets its real state** (`Course::place`) goes the same way without another side: whoever found it hands in a job with
  the copy, and the course has it worked out and put in while nothing is joined. A return that begins meanwhile goes first, and the job has to be
  handed in again. The small world begins the place with the copy, at the frame at which the first one came to it, with its minute
  (`About::with_copies`). For that everything has to be written down from the first use of such a place on (`Returns::used_since`).
- **An edit that is refused for everybody after its frame has settled here** (world-model.md 3.5c) goes the same way (`Job::without`,
  `pe-replica/replica/without.rs`). Whoever had it with what it did works its cells out without it, from its frame on, and puts that in as
  of the frame at which the log alone says that it is refused. Whoever hadn't settled that frame steps past it without the edit, and
  has the same from there on.
  - As long as such an edit can still be refused, all is written down from its frame on (`Returns::may_leave_out_from`). It costs what moves
    and what is done, and nothing else [cost not measured yet].
  - There is one history instead of two, and the edit stays among the actions that two were both to have: it is one, whatever came of it. So
    nothing is folded into the hash over the actions: whoever hadn't settled the edit's frame has nothing to work out, and has the same.
  - **Something it set going may have come to a place of somebody who lacks the edit's** [@chunks-reviewer]: they were only told of it, and share no
    place with anybody who knows better. So whoever works the edit's places out says where things went from there, as in a return, and
    everybody else hands in a job with nothing to work out and waits for that word. Whoever has a place that something came to works out the edit's
    places too, with the history of those who had them. If the word comes late, they do it then: all is written down for two minutes more,
    from the edit's frame on. That holds for the last such edits only: a word on the ones before them that comes after these went in is lost, and
    what they set going stays there [known, accepted; it takes a word more than 10 s late and two such edits within two minutes]. What
    they were told of the edit's own things in the guests' count they can't tell from the rest, so that is put right by who has the place (4.5p).
  - **A cell that came here only after the edit** came with what the edit had done. It is fetched once more, from somebody who signed that the edit's thing
    wasn't found. The same if the places can't be worked out here.
  - **What guests have made** is what was noted, without what came of the edit (`Returns::left_by`): its own things, what was done to them later,
    and what an action made or removed that went by one of them. An edit that a limit refused only because of these stays refused in
    the small world's sum, and shows as a difference. What was counted before R is replaced along with the sums, so that a second edit takes
    nothing out that went with the first one.
- **What the player reads** (`returning/told.rs`), only if they are in one of the places: "What you did while apart is here now. Things may jump." on the
  smaller side, and the same with names on the other; and how many of their own actions did something as long as their side was
  alone and do nothing with the other's. What went in as late actions is told of nowhere.
- **The driver** is `pe-app/returning.rs`, one step each tick after the cells were looked at:
  - Whoever is asked for notes or a history signs it, and says "not yet" while frames are being stepped again, while it isn't known what its world
    holds, or while its log is ahead of its world. Also of a time that its world hasn't come to: else a slow machine would sign that nothing
    happened there. A request for a history that ends before it begins isn't heard at all.
    [not run yet: `nobody_says_what_happened_in_a_time_that_has_not_come_yet`, `nobody_asks_for_a_time_that_ends_before_it_begins`,
    `what_somebody_asks_for_ends_nobody_s_game`] Nobody answers for an old game: whose player let it end has no notes of it any more, so it counts
    as everything where that player was.
  - Of the other side's history everybody on it is asked, each for the same places: each gives only what they were present for, so one alone may lack a
    time. Whoever says "not yet" is asked again for up to ten minutes, and as long an
    answer may take to begin: the request may lie behind megabytes that go the same way. Without somebody's history the small world comes to something else. A history that became a mixture before R isn't used, nor is one that doesn't go
    with this machine's: its giver isn't asked again until nobody is held back any more.
  - The small world is stepped on a thread of its own below the game's priority, and so is putting it together with this machine's own world of R.
  - `take_in` and the start of the steps from R to the present are in one tick. If those steps end without having gone in, they are started again: the
    actions are in the log, so there is no way back.
  - Whoever is too slow meanwhile and goes on in the others' part (4.5m) waits with that for up to 30 seconds after the actions went in. If they
    go over, the return is dropped, and what is still held back is looked at anew in the new world.
- [I: not run yet.]
- **Once whoever was cut off is heard again, a player gives nobody places from far away until the two are put together** ("not yet"). Not while they are simply away. What they have up to the present is still one side's world. Somebody else of
  their side may be done already and would take it for the newest, and they would later take it back from them. Only whoever is leaving gives what they have.
  - **Whoever comes to a place meanwhile is given it as a guess** (`Says::Guess`), so that they stand on something. It stays one until the giver is put together with whoever was cut off, tells
    them so, and gives it once more; nobody gets it from whoever has it only as that. While they have it, they don't settle.
    The giver works such a place out in their own return, also if somebody has it in already: whoever came has only the guess by then, and whoever isn't there doesn't give it. What that return
    is to fetch isn't given any more to whoever has a version of their own. If working it out comes to nothing three times, the place is fetched like the rest. All of that also holds for each place in a larger one that was given with all around it. If whoever came leaves it again, only the larger one is asked for from afar, and not each place in it (a known gap). Not done is also whoever has everybody's actions in and whose world with them isn't the one that is played in yet. An older copy of a place isn't given either as long as the giver isn't done: they say "not yet", and whoever asks waits and keeps their own until the giver says how old theirs is, or is gone. Whoever has nothing there is given it as a guess.
    If they walk off before that, the place is fetched from afar, of whoever has it for certain.
  - **Whoever asks gets no more than that, those who come back too, until this player's own return is in** (`Walking::is_coming_back`; @engine-architect). Whoever has theirs in may count this player as put
    together already, since that goes by the actions alone: in 13 of 165 returns they did before this one's was in, for up to 68 s [V, measured in the consoles]. What both sides did in one place isn't in
    the world of before, and taken for certain it would be gone for all (case 45, `l45-1123c`: eight things that somebody had built while they were apart). [not run yet: `the_world_of_before_ends_as_the_new_one_is_in`]
  - *A known gap:* whoever joins meanwhile and asks this player for the whole domain gets the world of before for certain. (v0.4.0: they get it from somebody who is put together with everybody.)
  - *A known gap:* whoever was cut off drops out again after somebody else is done and before this player is. Then nobody is heard again any more, and this player gives their world of before as
    right, near and far. (v0.4.0)
  - *A known gap:* somebody hears whoever was cut off again, and is done, before this player hears them at all. Then this player still gives them the world of before.

### 4.5l Cells that only the other side had (regions, step 4)

A return (4.5k) names cells here that only the other side has right. They aren't in the world that goes in, and are fetched like any place a player
comes to (4.5g). `pe-app/walking.rs`:

- **Before the world is stepped without them,** `Walking::nobody_gives` says which of them nobody here can give, since whoever had them last is
  gone. This machine's old copy is then the newest there is, and stays.
- **When the world has gone in,** `Walking::join` reads where the other side was in the time apart. That they were in a place then no longer makes a
  copy here old: whatever they did there is in, or the place is to be fetched. Where they were before that and after it counts as ever. Without
  this rule each side would count places of its own as old that the other one had passed, nobody would give them, and both would ask for good.
- **Nobody is asked who isn't one with this side yet,** until a statement of theirs fits (agreement.md 3c): their place would lack what this side did.
  What nobody else has is waited for up to a minute while there is somebody like that, and only then taken from a file.
- **An old copy that stayed** is told of (entry 17) once somebody comes there, with the hash it stood with. If somebody turns up who had the place
  since, it is fetched after all.
- [I: not run yet.]

### 4.5n The others' world meanwhile (regions, step 4)

Working out what both sides did apart (4.5k) can take a while. The returner is to be with the others at once, their own work out of view until it is
merged, with a line that says so [the user's ruling, 2026-12-22]. `pe-app/their_world.rs`, `Sim::drive_their_world`:

- **When:** a return whose other side is the larger one (`Job::back`) has taken 3 s, over all its tries. On the larger side nothing changes.
- **What every part of the others' world has** is asked of them alone, with a second one's word, and a world begins with it beside the running one
  (replica.md 6.7), at a frame from which on all of them are heard again. What they did before that is held back here, and lies in what they give.
- **Once all within 16 m of the player is in it** and it has come to the present, it is what they see, reach for and act in. Their body there is
  where the others last had it. What they do is signed as ever and counts in both worlds.
- **The running world goes on** out of view. It is what this machine states and saves, and what the return goes into. Its cells aren't fetched
  meanwhile, and whoever asks for one gets it from the world that is seen, by the hash of that.
- **When the merged world is in,** it is shown, a second line says so, and the other one goes. If the others leave before that, the player goes on
  in their own side's world, without that line.
- **If it can't be had** within 30 s, they go on seeing their own side's, and it is tried again after another 30 s. If the machine falls 10 s behind
  with two worlds, the one looked at goes first.
- [I: not run yet.]

### 4.5s The way out of a return that never gets in (regions, step 4)

A return (4.5k) may never be planned, be tried without end, or go in and come out otherwise on each side. Whatever the reason, the two don't count as one then, and nothing settles any
more. So one side goes on in the world of the other. `pe-app/way_out.rs`:

- **When:** somebody is heard again, and two minutes later they are still held back here (agreement.md 3c). The time begins anew if they lose each other once more. While what
  they did apart still comes in no return can be planned, so the two minutes count from the last of it, up to five minutes in all. While a return is being worked on
  they have five minutes too, whether it gets on or not. Once it is worked out and waits to go in, or is in, they have nine: the others may still be at theirs, and until these are in too the two
  don't count as one (`whoever_tries_has_five_minutes_and_nine_once_it_goes_in`, `whoever_has_theirs_in_waits_for_the_others`). That holds too once nothing of the others is held back here and only their word says that they lack
  this player's; and in the first minute after that nobody goes by such a word, since it may be from before theirs was in (`nobody_whose_return_is_in_goes_by_an_old_word`, not run yet; `l45-1157b`: sent away 7 s after theirs was in). In case 4 (739) one was thrown out 0.16 s after theirs was in, and the others
  had theirs 24 s later. After one that came to nothing the next one has a minute to begin, within the five. Not while a player goes over to another world anyway (4.5m).
- **A return that can't work holds nobody up** (`Returning::cant_work`): its tries don't count, and they go after the two minutes. That is so if it didn't go in twice for one of the same guesses, unless there are fewer of
  them than the last time and places to leave out for the rest. As of which frame it was to go in doesn't matter: in `l45-1050e` that was another one each time, and a player stood in everybody's way for six minutes.
- **A return stops early for a guess that nothing ends any more** (`Returning::stops_early`): something in one of its places has been a guess there for 600 frames, and all that it was to begin with is in. It counts from the step in which it became one there, not from the frame
  that the guess names: one that came over from beside had been one elsewhere for long, and stopped it at once, twice in one return (`l45-1221a`). The place is left to others, and the rest is
  planned anew at once instead of at the end, a minute or more later. It names only what made it stop: any other guess may still end by itself. Such a try doesn't count as one that didn't go in. After two since the same parting
  the next ones go to the end and count as ever, so that one which would always stop at the same place is given up. [@engine-architect, @chunks-reviewer; case 45, `l45-1050e`; not played yet]
- **Whoever goes last** counts as one with whoever stays, and so does somebody they are apart from. The one with the higher key goes, a minute later than otherwise: after six minutes, or three if their return can't work
  (`tries_that_can_t_work_don_t_hold_up_whoever_goes_last`) [not run yet].
- **Whether a return still gets on** (`Returning::gets_on`, @engine-architect), for each reason for which it can stand still:

  | It waits | It gets on |
  |---|---|
  | to be planned: for notes, or for actions that were never sent here | yes |
  | until this machine has stepped its own history again | yes |
  | for this machine, which works it out | yes, however slow |
  | for somebody's history | yes, as long as everybody who is asked is heard, or was within the last half minute; else for half a minute after something last came of it |
  | for the others' word where things went, or to be put in and stepped up to the present | yes |
  | since there is nothing to plan, or half a minute after one that came to nothing | no; the next one has its minute |

  In case 4 (747) one was sent away after 307 s while they waited for the history of somebody who was busy with their own. [not run yet: `what_stands_still_for_a_reason_gets_on`,
  `whoever_waits_for_somebody_who_is_heard_isn_t_sent_away`, `nobody_goes_while_their_return_is_being_planned`]
- **Who goes:** whoever isn't on the side of the player who opened the session: that is their home as a rule, and their game saves it. They are the only one who has been a member since frame 0,
  and everybody's table says so. If they aren't there, or it can't be told, the side with the lowest key stays, of those who were in before the two parted. The number of players on each side isn't
  asked: where three are apart from each other, nobody knows whether the other two are one, and all three might go.
- **Who is on which side** goes by what is held back, not by who has a link: whoever is heard only through a third player counts too. There has to be a link to one of the others, though.
- **The two may know different things,** as when whoever opened the session left and came back while they were apart. So the side with the lowest key of all, if it is the one to go, goes only a minute
  later, and not if the other one is gone by then.
- **How:** their version is saved as one of their own under Domains. If that can't be done they stay, read why, and it is tried again a minute later. Before they go it is asked once more
  whether they are still to: a return may have gone in meanwhile. Then their game leaves and joins again, at an address of whoever stays if one is known, else at the one it came by. If that fails they are at
  home, and can try again. So the others are free at once. What was done apart stays in the log as an old game's, and an admin can still have it put in.
- **Their leaving says that they go this way** (`pe_seams::is_out`, one more byte at the end of the `Leave`), so all others know it from the same entry [@engine-architect, after @provenance-eng's finding]. From there on
  what they did apart needs an admin's word (`HeldBack::out`), however short the two were apart, whether they come back or not, and before they do. A return that somebody is in who goes, and that is being worked out or waits to go in, is dropped, and planned
  anew with whoever else it was with. What the one who went did goes in with it only as far as one of those has it in their world, and the rest waits for a word: so it is the same at everybody, whoever their returns were with. Before, it was only dropped once all of
  them had gone. Whoever had gone before it was planned, and is in again by then, doesn't count, also if the link to them breaks. In `l45-1285h` W's return was with two, one went, and W had marks to the end that nobody else had. As long as nobody goes this way none of it does anything. One that is
  already going in goes on, and so does one that is worked out once more after it was in. Whoever had dropped it and then finds that somebody else has all of it in their world puts it in without a word, or the two would never have the same world. They look for that every ten seconds at first and every half minute after a minute, for ten minutes in all (`OUT_S`): it may be in only minutes later on a slow machine, or at a third one who takes it from that one. They don't look while their machine steps its own history again: in `l45-1285h` it never came to that for ten minutes, as the machine was up to 364 s behind. Whoever just leaves in the middle of a return
  says nothing of the kind, and theirs goes in as before. Nor does it hold if the leaving never arrives: then they count as away, and what they did goes in as any return once somebody hears of them.
  Before this, nothing told the others until the player was let in anew: they planned the return in between, and had to settle two minutes of it again. [V: `a_return_is_dropped_once_they_go_out`,
  `a_return_is_planned_anew_once_one_of_them_goes_out`, `what_is_going_in_or_was_in_goes_on_once_one_of_them_goes_out`, `a_return_goes_on_when_the_link_to_somebody_who_was_out_before_breaks`,
  `what_somebody_did_apart_waits_for_a_word_once_they_go_out`; not run yet in the engine: `two_go_on_while_a_third_s_return_never_gets_in_and_it_ends_all_the_same`]
- **Whoever crashes after somebody has joined them** (`Course::joined_since`): somebody else was too busy to do so while they were there, and looked only once afterwards, when nobody had it in their world yet. Then the
  two had other worlds, and nothing settled (`goes3_crashes_late_planned`, @world-model). Now they look again once anybody says that they came to the end of a return since then: as soon as nothing is under way and nothing rests after a try that failed, then as often and as long as for whoever went this
  way. They take in from there what the one who crashed did, with nobody asked, also if that one is in again as a newcomer by then: whoever joined them can't take it out any more. Without such a word an old game
  waits for an admin as ever, and a word that an admin has said and that has settled counts as ever, too. For whoever was sent out nothing changes by this. [V in the model: `what_somebody_did_who_crashed_goes_in_once_somebody_else_has_joined_them`]
- **Nobody goes with nothing saved** (the user, 2026-12-28): every session has a lasting domain id, so versions are saved from the built-in rooms, from safe mode and from a home that a second game has open, too.
- **Whoever is still joining is the one exception** (@engine-architect and @coordinator-opus, 2026-12-30). If they don't get in within five minutes ([`leap::OVER`]) they come in anew, and nothing is saved: they never had a whole world.
  What they built on the way reaches the others and is there once they are in. What they only moved by hand meanwhile can be lost. [V: `what_somebody_built_on_the_way_in_is_there_after_they_come_in_anew`]
- **What a saved version can be merged from later** is only kept once somebody is cut off. Whoever never was, but whose world lacks something and who can't get over to the others' within five minutes, has their version saved whole, but
  without it. So it can't be merged later, and they aren't told that it can. [V: `whoever_never_gets_to_the_others_world_comes_in_anew`]
- **Whoever is one with everybody lost nothing** (`way_out::Seen::only_behind`). They may be sent all the same, by the way out of a standstill, if their machine is minutes behind: in case 45 (`l45-1107c`) a player's return had been in for
  20 minutes, and they read that what they had done wasn't there, though all 30 things were. They read now that they fell too far behind, and that everything is still there. If their world is known to be another one, they read
  that instead, and where their version is saved (@chunks-reviewer). Whoever is apart from somebody, or whose own part has ended, reads the old line. [@engine-architect; not run yet: `whoever_is_one_with_all_and_goes_lost_nothing`,
  `whoever_goes_for_being_behind_reads_that_nothing_is_lost`]
- Nobody gets a say over what happens in play by this, only over which of two copies goes on.
- [I: not run yet.]

### 4.5u What a merge later needs (regions)

v0.4.0 saves it, and a later version merges (the user, 2026-12-28: "Release first, merge comes next"). The design is on page `103-saved-to-merge-later.md` of the regions.

- **All of it by replay.** Kept are the last state that both sides had, whole, and every signed action since, those that came late or are held back included. With them goes which ones counted (`Holds`), at the start
  and at the end; which places began without their real state; the scripts' modules as built; the session's record; and the exact build. Only the same stepping comes to the same world, so whoever merges brings
  that build's along.
- **Scripts and shaders of both sides.** Their sources are in the signed actions that commit them, and what both had before is in the state it starts from; the frames of the commits and of the votes say from when each
  applied. A shader needs no more. Of the scripts, each module that the state or an action since names goes along as it was built, also one that was replaced or removed since, if this machine ever had it
  (`Replica::modules`). **What it never had is named** (`Apart::unbuilt`: the module's hash, with the toolchain and the SDK of the commit). Such a version says that it takes what an admin of the others has kept as well
  (`Later::WithTheirs`). Whoever merges takes a module only if it has that hash, wherever it comes from. Some that are named may never have run, for want of votes: that shows as it is stepped. So `WithTheirs` can be said too often.
  **For whoever builds the merge:** first build what is named from its source, with that toolchain and SDK, and take it if it has that hash. Only if it hasn't are the others' modules needed. Several versions of
  one script fit side by side, since a module goes by its hash alone, and votes and failed builds are signed actions like all others. From which frame one runs follows from those by the rules of the build that the file names:
  a game with another rule has to step it by the old one.
  [Tests: `a_saved_version_has_the_scripts_of_both_sides`, `a_saved_version_says_which_scripts_were_never_built_there`.]
- **Which ones counted** (`Holds`): the last of each chain is named only up to `until`, the frame at which somebody from the other side was heard again. What is stamped from there on counts whoever it is of, except
  what is named as held back (`Apart::counted`).
- **Beside a player's own version** (`apart.bin`, `home::apart`). If the disk takes the version but not that, nothing is saved, the player stays, and it is tried again. The others don't wait for it.
- **While somebody is apart** (`home::kept`): after 10 s it goes to `domains/apart/<pid>-<nanos>/`. `log.bin` is only added to, each part with its own hash. `newest.bin` has what may still change, written anew
  about every two seconds. A crash costs what came after that. Nothing sweeps a folder that a crash left.
- **The state it starts from** is what a newcomer gets who starts with the whole domain (4.5i). Some of its places aren't as they were at that frame, and whoever steps from
  it would go wrong there without noticing. So each of them is named (`OldPlace`), with the frame up to which it was right and what is wrong with it; every other one is right.
  - **It only stood still.** What was there up to that frame, and on top of it the edits since that the world held at the start (`began`). They come with the actions (`Common::old_from`), this player's own too.
    If some may be missing, the chains are named.
  - **Unsure.** It was stepped on without all that others did there, holds a guess or something that is gone from there, or was old already when it came from somebody. A place is said to have stood still only
    if this player wasn't next to it since that frame either.
  - **No known frame.**
  - **How such a place really was** (`home::real`) is asked of whoever is on this side, from two seconds after the parting on: first those who are in it, then the others in turn, 32 places in a question and
    four questions at a time, and none while a return goes in. They give it as of the start's frame if they still have a state of that, else as of their newest, and only what is certain there and signed.
    It has a part of its own in the file, with its frame and who gave it, and never goes into the running world. What is too much for one answer comes in eighths. If nobody has a place, everybody is asked
    again after a minute, five times in all, and then its mark is what is known of it. Being asked for that says nothing of what the asker has (`Cells::ask_real`: tag 30 with `old`).
    Each answer is looked at on a thread of its own before any of it is kept: if it isn't what its giver says, the next one is asked. An answer begins with 32 KB. One that came within 4 s makes the next twice as large, up to
    256 KB; one that took more than 10 s, or didn't come within 20, half as large, down to 8 KB. For one start at most 16,384 places come about by asking in parts, and at most 1 GB is taken: somebody with a game that isn't
    honest could otherwise make the list ever longer, or fill the drive. What lies beyond keeps its mark.
    [Tests: `home::real`, `a_place_for_a_merge_later_is_asked_for_apart_from_all_others`, and the game with somebody far away in `sim.rs`.]
  - What a merge does with a place that it can't step again is open.
- **It is always one that this world comes from.** It may be from before anything had settled, and an end of somebody's part can be set before it later on (4.5q). Then it is dropped, with all that was
  gathered since, and an older one is taken from before that frame, which the other side had too. If none is kept, the version says that it can't be merged later (`Returning::is_another_from`).
- **Whoever came in after the others had parted** has no such state: their world began with that of one side. Their version is saved whole, and says that it can't be merged (`Returns::shares_what_was`, `Own::came_after`;
  `apart.bin` then has nothing but that in it). If such a player is the only admin left, nothing is kept for whoever went.
- **Whoever is back with all they did isn't out,** also if they leave after that, or had left while they were cut off (`Returning::all_in`). Nothing is kept for them. Their own PC may still have what they did while they were
  apart: so that nobody merges it a second time, an admin's PC writes into `domains/all-in.bin` that all of theirs is in up to their last action that came here, 88 bytes for each such leaving. What they did in the
  seconds after that, before anybody counted them as silent, may be only on their PC, and isn't meant by it. The merge has to look there first (`kept::all_of`).
- **Whoever has an old game held back stays out,** also as a return of their present game goes in: their game had ended while they were apart, and they were let in anew (`Returning::are_all_in`).
- **What may be missing** can be told from the file alone (`Apart::not_there`): from the numbers of the actions in it, how far each author said last that their chain goes, and which stretches an author gave whole. If
  somebody's game crashed with nobody near, a replay lacks what they did last, and the file says which numbers.
- **A guest who leaves** keeps nothing of it if an admin is on their side, also after a crash. Cut off from every admin it is their own work, and stays.
- **Places on their way** as a version is saved are named in the file (`Apart::coming`). The version has nothing in them, and that isn't the same as an empty place. A replay has what was there.
- **Packed** (`home::packed`): what follows one another in a chain is a run, at most a second long, with one signature, that of its last action. Each action names the id of the one before it, and an id leaves out
  the signature, so the last one stands for all. A piece is unpacked and compared before its original is let go of.
- **The world that went on** is kept by every admin's PC in the domain, for whoever went out or never came back, until their game says that nothing is left to merge. On each new link a game says to
  the other what it has of this domain that was never put together (`AppMsg::Unmerged`). An admin's next session of the domain goes on with a log of its own. A guest's goes when they leave.
- **What was done far away from an admin** (`home::far`) isn't sent to them (agreement.md 4.0). It shows as numbers missing in a chain, since where somebody is goes to everybody. Of whoever stays
  in one place nothing comes for minutes; then it shows by how far they say that their chain goes (`HoldsBack::said_ends`), and is asked for once that is ten seconds further. Their game asks for
  a stretch of about ten seconds at a time: of whoever did it, else of the others in turn. The answer is packed and goes on the lane for files, behind everything else.
  - It goes into that log alone and never into the running world: there every action keeps its own signature.
  - A run counts only if its last action is signed by whoever did it and each names the one before it.
  - Whoever has nothing of a stretch is asked again after a minute. If whoever did it still has every frame of it and leaves a number out, nobody needs that one.
  - Nothing is unpacked that wasn't asked for, except the last of somebody who was asked for what they did within the last 40 seconds. What unpacks to more than an honest answer can have is refused before any
    signature is looked at (`packed::read_from_others`): a small message could otherwise take all the memory there is. Only a member is given anything.
  - Whoever leaves sends off the last of theirs, in pieces as large as other answers. If a game crashes with nobody near, about the last twenty seconds are gone.
- **When the drive is nearly full** nothing is deleted. Under 5 GB the world of others, and under 2.5 GB the player's own, waits in memory until there is room, and the player reads that.
- **Domains** says at a version whether it can be merged later, and lists what is kept beside it, with whom it is for and how large it is. Only a person deletes it there.
- [Tests: `home::apart`, `home::kept`, `home::packed`, `home::far`, and `a_return_never_gets_in` in `sim.rs`, which steps the world again from the file alone and compares it to the bit. Not run yet.]

### 4.6 A member that can't keep real time

M1's resync at the newest final cut went with the vote, and is not rebuilt [C]: a slow member keeps
playing, and the others go on without waiting (the user's slow-player rulings, on the A4 item). Its re-run that
stalls far behind rebases on a newer signed image (S1, after the rekey; @item:primordial-engine/re-found-primordial-engine-above-the-determinism's
A4 scope).

**The jump to the present** [the user's ruling (b), 2026-12-18 13:03Z: the view skips forward at about 10 s behind,
with a manual control now shown only while behind per the 2026-12-19 dash ruling, app.md 4.1f,
@ticket:primordial-engine/slow-member-s-jump-to-the-present-a-machine-that]. Since F6 a slow member holds no one else,
but nothing brought it back while it stayed slow: the M1 laptop's recording was 250 s behind. pe-app's
`Sim::jump_check` runs each tick:

- **When.** The live frame is `JUMP_LAG` (10 s) behind the present, counted again from the last jump, or the player
  pressed "catch up" (`Sim::catch_up_now`; the fixed dash control, app.md 4.1f, which answers every press).
  Never while leaving, while joining, beside a history fetch, a take, a waiting take or another image fetch. A failed
  or empty one is tried again after `JUMP_RETRY` (5 s).
- **What.** A signed image of the others' world (4.5c's fetch, `Joiner::take`), asked of the present members in turn,
  at or below this member's settled frame `h` (below it every present member's entries are held here), and at least a
  second above its live frame. It never goes backwards: with `h` lower there's nothing to gain yet (`jumps_nothing`).
  `h` stands still while a present member is silent, so a slow member then gets `jumps_nothing` every 5 s and its lag
  grows until that member speaks or is gone: inherent, since below `h` is all it may take.
  The live line keeps stepping while the image is fetched, so the check is made again twice [@engine-architect's Low,
  @design-reviewer's Medium]: an offer no longer a second above the live frame is declined, and pe-diverge imports
  the parts only while the live frame is still below the image's frame (`accept_ahead`; else `ImageEvent::Overtaken`,
  nothing imported). Either ends the jump with nothing gained (`jumps_nothing`), tried again after `JUMP_RETRY`.
- **The heads check** (4.3's question 9, as for a take). An image whose heads leave out an entry held here below its
  frame is refused: in practice this member's own newest entries, still on their way to the donor. The next member is
  asked; with none left the jump fails and is tried again once the donor holds them. Nothing below the image's frame
  is left out after the import, so nothing needs a refresh. A donor serves up to its own live frame, not its settled
  one, so this is the backstop. It keeps refusing only while this member's entry lane is later than its ask's, or
  while the donor defers its entries over budget (`jump_images_refused` shows it) [@fable-reviewer].
- **The import.** As a join's (`accept_offer`, then `import_signed`), with no agreement re-base, since it is a member
  already. The image is put together beside the game's thread, and the live line steps on until it is ready
  (`ImportError::Pending`, asked for each tick by `Replica::import_again`, which copies nothing of it). The live line
  then starts at the image's frame. The import cancels a re-run job with its pending change and follow-up. A hold job or stored hold answer from before it answers `Stale`, and pe-diverge's ladder work (a recheck,
  a take) ends (`drop_ladder_work`). The view skips forward once, with the notice "Caught up: skipped N s to where the
  others are." N is measured from the live frame just before the import.
- **A quit drops a jump in flight** (`Sim::leave`, with pe-diverge's `cancel_image_fetch`): no image goes in after
  the `Leave`, and none is asked for after it.
- **No package.** This member stamped its own actions at the present all along, so the others hold them already, and
  nothing is merged or sent up as one package (the 11-21 ruling's package) [V, run 1's logs; rows below: nothing
  voided on either member].
- **No records for the skipped frames.** This member makes no outcome or event records below the image's frame: the
  import's floors (`outcomes_floor`, `notes_from`) start there.
- **Trust at n = 2.** With one other member, the image is that member's alone. Its signature and heads are checked,
  and its state is trusted as a take's is. A donor that served a wrong state shows as a desync at the next final cut,
  and the ladder runs as usual.
- **Counters** (`SimStats`): `jump_asks`, `jumps`, `jumps_failed`, `jumps_nothing`, `jump_frames_max`,
  `jump_images_refused`.
- **Known limit** [V, a trial row with B's messages 1.5 s late to A]: a donor whose back-to-back late-entry re-runs
  keep a swap's replaced frames standing answers "not yet" while they stand (15 s with no answer there), so the jump
  waits, as a join or take would. The swap's line-age bound (the swap-loop follow-ups, item 2) would end it.

Rows (pe-app, release; B ticks every third frame, so it runs at two thirds of real time):
- `a_member_slower_than_real_time_jumps_to_the_present_and_stays_within_the_threshold`: two jumps in 75 s, each about
  10 s skipped, and the lag stays within the threshold.
- `the_catch_up_button_jumps_a_slow_member_to_the_present_below_the_threshold`: one jump at the press, about 6 s
  behind.
- `a_slow_member_that_leaves_while_behind_jumps_no_more_and_the_other_takes_its_leave`: a press just before the quit
  is dropped at it, no jump after the `Leave`, and the quit settles.
- `a_member_far_behind_past_the_keep_time_still_jumps_once_images_arrive`: at a quarter of real time, with A's images
  held for 96 s, nine jumps fail; the tenth skips 78 s, from past pe-agree's 70 s keep time.
- `a_grip_held_across_a_jump_stays_held_and_lets_go_after`: the claim survives the jump on both members, and the
  release ends it.
- `a_jump_whose_image_the_live_frame_passes_while_it_is_fetched_is_dropped`: A's physics image 3 s late, so B's live
  frame passes the image's frame first: nothing imported, counted with nothing gained; a second press goes in.
- `a_jump_refuses_an_image_that_lacks_the_slow_members_own_entries`: B's entry lane to A is held around the ask, so
  A's image is refused and the jump fails, then goes in 5 s later.

Each row also asserts nothing voided on either member, no take, no desync episode, that B's live frame never went
back, and (but for the quit row) both pairs in step at the end, at a frame at or above B's last jump. pe-replica's import rows cover a running job and a hold at the import
(`t_is_pinned_from_the_swap_and_unpinned_with_the_re_run`, `a_hold_job_running_across_an_import_answers_stale`,
`a_hold_answer_stored_before_an_import_answers_stale`, `an_import_drops_the_swap_records_still_queued`): a slow
member makes no re-run job of its own while behind, since others' entries reach it ahead of its live frame.

### 4.7 Lines

Every message names its key, `Key { line, frame }` (repair-lane version 4), and a root is served only under the line
it was signed on: a request naming another line is `NotHeld`. The world root hashes the line id, so the same state
never has one root on two lines.

## 5. Who is right

Section 4.3: nobody by rule. A machine takes a world only on evidence about itself (step 1's re-run, a late action it
couldn't apply, a failed self-test) or as the odd one out against one largest group. Everything else stands until a
player chooses.

## 6. The fault bundle

Written once per episode when it decides (rung 0, with the replay evidence), and at a rung-2 cure (rung 2, naming its
sources). A rung-1 cure writes none. Format version 8; the name is `fault-<line4>-<at>-r<rung>.pefault`.

**Contents** (`FaultBundle`):
- the engine build, platform and self-test line (filled by pe-app), and the session's line;
- `at`, the signature frame the desync was found at (k); the members I was desynced with there; my root there and
  the first peer's; the last frame I was in step with it (j), if any;
- rung 2's differing leaves (version 8, the bundle-only diff; `diff_kind`: unknown, named or sets differ), and
  their records under each root (none filled yet). A take is fetched as history at the image's signed frame g. When
  this machine accepts the offer it pins its own state at g (`Replica::keep_diff_base`, replica.md's history fetch):
  the ring's key there, as its live line stepped it, with the entry set it stepped; a re-step through g replaces it.
  Just before the take's job swaps in, the replica compares the pin with the job's checked base (the image's state at
  g): different entry sets answer **sets differ** and name no leaf, since a late entry makes the states differ
  wherever it acted (@fable-reviewer); equal sets are compared leaf by leaf by their hashes, descending the two
  objects tries only where they differ (`Replica::differing_at`, S2 v1.35), and the leaves are **named**: the config,
  each table, each domain's `physics_global` and each object that differs or that only one side has. No hold, no
  re-step and no serve guard: nothing is served from it. It is **unknown** when no state of mine was kept at g as my
  line stepped it (its key there was a preview's, my line was already past the ring's dense keys
  at the pull's start, or another job's swap replaced g), or the job ended without its swap. pe-app counts unknown
  and sets-differ bundles in its per-member report (`bundles_differing_unknown`, `bundles_sets_differ`). The pin is
  taken on the tick, once per take (at 500 balls at most 16 µs), and the compare runs on a thread of its own.
  In pe-app's nine rung-2 takes (its fault rows) the pull started 4 to 10 frames past g; eight were named, and the slow-link
  one is unknown, its key at g lacking rows a re-step left unwritten [V, release, 2026-12-17; pe-replica's `the_tree_compare_names_exactly_the_leaves_that_differ`,
  `a_take_whose_image_holds_an_entry_my_state_lacked_says_the_sets_differ` and
  `a_late_entry_below_a_pinned_frame_re_steps_it_and_the_diff_compares_the_line_as_it_stands`; pe-app's
  injected-fault row: the injected ball is named];
- the rung (0, 1 or 2), the members a world was taken from, in order, and the time taken;
- **the replay evidence** (D7): the base's frame and my root there; my whole state there (`BaseState`: the base's
  frame and heads, root, domain, the world's rate, every record with its proof, and the physics image; its own format
  version); the entries I hold stamped from the base up to `at`, each `SignedEntry::encode`d; and my heads at `at`;
- **script modules** [C]: the runner's identity (`Replica::runner_identity`), and each module the world names, by
  hash, with its metered bytes while the evidence stays within `evidence_max_bytes`, past it the hash alone. A world
  without modules carries none. The bundle is a local file, so this sends no module anywhere (logic.md Q3c).

**Capture** (`Diverge::evidence_makings`; pe-app calls it on the episode's first bundle, before a world taken
replaces my state): `Replica::state_makings` gives the newest state I hold at or below j (at or below `at` with no j)
as makings, whose copying costs the same in any world; the entries come from the entry source; the makings at `at`
give my heads there. The thread that writes the bundle puts the state together and exports its whole tree and physics
image (`EvidenceMakings::fill`), so the simulation thread never goes over the world for it, and a serve's pending hold
is left alone. The evidence is left out when no such state is held or an entry frame isn't kept (counted,
`evidence_skipped`), or the whole is over `evidence_max_bytes`. Before that split [V, release, a loaded machine;
`tests/replay.rs` `the_capture_s_cost_on_the_m1_pit`]: 7-8 ms and about 1 MB at the M1 pit's 200 balls, 21-27 ms
and about 3 MB at 500, all of it on the simulation thread.

**Rules:**
- It is self-contained: `replay-bundle <file> [--max-frames N] [--allow-runner-mismatch]`, an example of the crate,
  replays it on any machine. It imports the base's state into an empty replica over the real world (pe-replica's
  `PeWorld`, at the bundle's rate) as a signed image (`import_signed`, checked against my root there), steps the
  carried entries that my heads at `at` include (an entry the source held but I hadn't applied is left out and
  counted), and prints this build's root at every cut-grid frame from the base to `at` (`grid_root`). Then it says
  whether the root at `at` is this machine's, the peer's, or neither. Two machines' printouts, or two builds', differ
  first at the first grid frame after the frame that diverged. A state that does not check against its root is
  refused, not replayed.
- **Modules on replay** [C]: the replay compares the runner's identity with the bundle's before loading any module,
  and refuses a mismatch, printing both, unless `--allow-runner-mismatch`, which marks every line. It checks each
  module's bytes against the hash they are filed under before the runner sees them. A module the state names that the
  bundle doesn't carry is named, and the replay stops.
- Blobs are content-addressed and outside the hash tree, so a bundle does not carry them: a mesh the local store
  lacks is named, and the replay stops, rather than showing as a false divergence.
- It is a local file, in the app's data folder, never sent anywhere without the user's action. It holds other
  players' inputs. On a non-admin's machine it goes with the world when they leave, unless they export it (9.6).
- At most `B_keep` bundles and `B_bytes` in all; the oldest goes first.

## 7. Counters

pe-diverge keeps them; pe-app shows them, and MCP exposes them (WS-api). They are measured in every harness scenario
(plan 4.1, rule 4).

| Counter | Definition | Source |
|---|---|---|
| `desyncs`, `desyncs_ended` | Pairs this machine is in that went desynced, each once; and those that ended (in step at a newer frame, or the peer gone) | pe-diverge |
| `episodes`, `episodes_ended` | Desync episodes, from my first desynced pair until I have none (4) | pe-diverge |
| `rechecks`, `rechecks_changed` | Step 1's rechecks, and those whose swap changed my state (4.1) | pe-diverge |
| `takes`, `takes_failed` | Worlds taken (asked of pe-app's history fetch), and those that failed (4.2) | pe-diverge |
| `take_retries` | Failed takes decided again after their back-off (4.3) | pe-diverge |
| `self_checks`, `self_checks_failed` | Self-checks run at step 2-3, and those that failed: the physics self-test, a late action I couldn't apply, or a history I gave up (4.3) | pe-diverge |
| `standing` | Episodes left standing (4.3) | pe-diverge |
| `cured_by_rung[1..2]` | Cures by the recheck (rung 1) and by a world taken (rung 2) | pe-diverge |
| `rung_failures` | Rung attempts that failed | pe-diverge |
| `repair_latency` | From the episode's start to its cure, as a distribution | pe-diverge |
| `repair_bytes` | Bytes of records and physics images pulled | pe-diverge |
| `source_faults` | Sources left for a fault: not holding the root, silent, or sending what fails its hash or proof | pe-diverge |
| `busy_rotations` | Sources left after `N_busy` `Busy` answers in a row: over budget, not faulty | pe-diverge |
| `evidence_skipped` | Bundles that went without replay evidence (6) | pe-diverge |
| `bundles_written` | Bundles written | pe-diverge |
| `blobs_pulled`, `pieces_pulled`, `blobs_reused` | Blobs and record pieces pulled after a record reply named them, and named blobs taken from an earlier attempt's cache (4.2, step 3) | pe-diverge |
| `images_offered`, `image_refused`, `images_imported`, `image_failures` | Images at a signed frame: as a donor, offered and refused; as a puller, imported and failed (4.5c) | pe-diverge |
| `bad_messages`, `stale_replies`, `serve_refused`, `encode_refused` | The repair lane's hygiene | pe-diverge |
| `corrections_per_min` | Drawn objects whose drawn pose had to blend or jump after a correction, per minute | pe-render (section 8) |
| `visible_error` | Mean and max distance between drawn and simulated pose, over objects in view, per second | pe-render |
| `snaps_in_view` | Corrections that jumped rather than blended while in view | pe-render |
| `cueless_large_corrections` | Corrections in view larger than `E_cue`, from a rollback deeper than 0.5 s, shown without a cue. Must be zero | pe-render |
| `cues_withheld` | Corrections in view larger than `E_cue` left uncued because their rollback was 0.5 s or shallower (D3) | pe-render |
| `own_error` | Error of the local player's own hands and held objects. Must be exactly zero | pe-render |
| `rollback_depth` | Deepest rollback, and the distribution | pe-replica (WS-state) |
| `voided_own` | The local player's entries voided as late (P5) | pe-agree, through S3 |
| `merges`, `merge_conflicts`, `merge_replay_frames` | From M2 | pe-diverge |

**Health.** The health a machine reports, in its published frame view and in WorldApi's `session` (api.md 5.1), is
`Repairing { since }` while pe-diverge's episode runs a rung (`Diverge::is_repairing`, `open_since`), and otherwise
the replica's. A standing episode is not `Repairing`: it is a steady desynced state, shown as such, in
which settled reads go on [C; V pe-app
`a_desync_with_the_self_check_passing_stands_with_the_health_agreed`].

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

**The order of the stamps decides, in returns too [R, 2026-12-30].** The user, 09:49Z: in a return each action counts at its own stamp. At 09:51Z, verbatim: "when unsure, prefer the stamp
ordering for merge priority". Replaced by it, wherever this chapter says so:
- **past the window, what the present players saw wins** (the second half of an earlier ruling; its other half stays);
- **a late action loses its effect on what others touched since** (for returns), and with it the put-backs of 9.3 and the difference between witnessed and unwitnessed entries: an earlier grab or edit that
  comes in late counts, and a later one that doesn't fit any more is refused by the ordinary rules. Its author is told why.

The game has never done it otherwise: a late action is applied at its stamp however late it arrives (agreement.md, "No entry is late"), a return runs the actions of both sides again in the order of their stamps
(4.5k), and the first grab by stamp holds the thing (world-model.md 7.2). `merge.rs`, which has the put-backs, is called by its own tests alone. What a protected place or a right says is no matter of order and stays.
Nor is this about two machines that come to something else with the same actions: for that there is 4.5h.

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
  replica, installed through `import_at_cut` like a rung-2 import (4.2; `import_at_cut` went in F6's cut retirement,
  2026-12-17, and a rung-2 import is `import_signed` now). It carries the motion state and the physics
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
  (`OutOfReach`, `TooFast`), the cooldown length, the cap values (`TooManyShapes`, `TooManyScripts`, the tombstones table's `TooLarge`,
  `TooDeep`'s depth limit), and the settings and roles rows behind `Protected` and `NoPermission`. If B changed one in the gap, a
  final verdict can differ, and only that row explains it;
- three reads are **counts**, not objects: the world's shape count (`TooManyShapes`), its number of scripts
  (`TooManyScripts`, logic.md 4.4) and the tombstones table's size (`TooLarge` when the table would grow past the record
  limit) [V, pe-world apply.rs; @world-model]. The read set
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

**Counts** (`TooManyShapes`, `TooManyScripts`, and the tombstones table's `TooLarge`) and **the existence of a W-only object** cannot be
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
  - **a consented merge** (a rejoin, or a later merge) makes nobody an admin by itself: an existing admin of the open world approves each admin that
    would come with the other version [R, the user, 2026-12-08, in place of the earlier ruling that both sides' admins come together]. The preview
    lists them, and whoever agrees to the merge says yes or no to each there. Those they turn down come in as ordinary members [C]. [Design, not built.]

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
  - world-wide logic stays limited to the things it came with, unless an admin widens it: the merge
    gives the objects that come in a component of their own (world-model.md 2.3), and WS-logic scopes by it.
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
pe-diverge used in M1 (since the rekey, 11.1's list; F6's cut retirement, 2026-12-17, removed `finalize`, `FinalCut`,
`Finalized`, `replay_to`, `import_at_cut` and the source's `final_cut`), which replaces the proposal kept below for
the record:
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

**As of the rekey (M2 F6)**, pe-diverge calls on the replica:
- `recheck(from, source)` and `rerun_status().recheck` (step 1, 4.1); `rerun_status().unapplied_from` for a late action it couldn't
  apply (4.3), and `rerun_status().lacked_from` for an entry it holds that its world lacks (serving only, 4.3);
- `rerun_from_signed` and `import_signed` for an image's pull (4.2, 4.5c), `tree`, `physics_image` and `set_served`
  to serve one, and `hold_at` / `cancel_hold` to capture a bundle's evidence (6);
- `module_sources`, `module`, `runner_identity` for modules and bundles.
It no longer calls `root_at_cut`, `finalize`, `replay_to`, `import_at_cut`, `saved_at_cut`, `vote_holds` or
`refresh_wanted`. The rest of this section is M1's design, kept for its history.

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

**As of the rekey (M2 F6)**, pe-diverge reads `pair_states()`, `present()` and `line()` through pe-app, and serves
images that pe-app has signed (`sign_on_demand`). It no longer reads `final_cut` or votes (`Agreement::vote`). The rest
of this section is M1's design.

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
- **S4:** repair messages travel on the `Repair` lane. pe-diverge's messages: `NodeRequest { root, re, paths }`,
  `NodeReply { root, re, part, nodes }`, `RecordRequest { root, re, keys }`, `RecordReply { root, re, part, records, large,
  blobs, named }`,
  `BlobRequest { root, wants }`, `BlobReply { root, blobs }`, `PieceRequest { root, key, first, count }`,
  `PieceReply { root, key, first, pieces }` (wire version 5; each blob at most 960 KiB, each piece 64 KiB, each
  named record at most `R_max`, 4.2 step 3). Unsigned: every reply is checked by hash.
- **S4, for regions** (`ended.rs`; `10-agreeing.md` 3.9 of the regions design; nobody sends them before its step 4):
  `EndedAsk { entries }` (tag 26, at most 256) asks a member who is in a place how the sender's own entries there ended,
  since the sender's machine has dropped the place. `EndedTold { ends }` (tag 27) says for each: waiting, applied or
  refused with the settled frame and the refusal's number, or unknown. It's that member's word alone. It goes to the
  player and their agents, with the member's name, and never into the world.
- **S5:** per object, a `corrected` flag or offset (D2), whether the local player holds it (D4), and effect events
  with stable keys and a retracted list (D6).

### 11.4 pe-diverge's own interface

As of the rekey (M2 F6), the calls an embedding makes (pe-app's `DivergeLoop`):

```rust
impl Diverge {
    pub fn set_members(&mut self, present: &[MemberKey]);  // each tick, agreement's present set
    pub fn set_line(&mut self, line: LineId);
    pub fn tick(&mut self, now: HostTime, clock: &dyn FrameClock, replica: &mut dyn Replica,
                source: &mut dyn EntrySource) -> Vec<Outgoing>;   // repair-lane messages; runs the episode
    pub fn on_pairs(&mut self, pairs: &[PairView], now: HostTime);  // after tick: opens, updates, ends the episode
    pub fn receive(&mut self, from: MemberKey, msg: &[u8], replica: &mut dyn Replica, source: &mut dyn EntrySource,
                   now: HostTime, clock: &dyn FrameClock) -> Result<(), Fault>;
    pub fn actions(&mut self) -> Vec<Action>;         // RunSelfTest, TakeWorld { from, at_least }, WriteBundle
    pub fn self_test_done(&mut self, failed: bool, now: HostTime);
    pub fn world_taken(&mut self, from: Option<MemberKey>, now: HostTime);
    pub fn history_given_up(&mut self, low: Frame);   // no member had it to give: a failed self-check (4.3)
    pub fn take_world(&mut self, peer: MemberKey, now: HostTime) -> bool;   // a player's choice (4.3)
    pub fn evidence_makings(&mut self, b: &FaultBundle, replica: &mut dyn Replica, source: &dyn EntrySource,
                            rate_hz: u32) -> Option<EvidenceMakings>;   // 6; filled in on the writer's thread
    pub fn standing(&self) -> Option<&Standing>;      // why the episode stands (4.3)
    pub fn takers(&self) -> Vec<MemberKey>;           // peers taking my world now (observed, grants nothing)
    pub fn groups(&self) -> Vec<Vec<MemberKey>>;      // as step 2 groups them, mine first
    pub fn is_repairing(&self) -> bool; pub fn open_since(&self) -> Option<Frame>; pub fn taking(&self) -> bool;
    pub fn events(&mut self) -> Vec<DivergeEvent>;    // Desynced, RungStarted/Failed, Repaired, DesyncEnded, ...
    pub fn counters(&self) -> &Counters;
    // images (4.5c): ask_image, accept_offer, accept_history, serve_image, refuse_image, image_events
}
pub fn merge(base: &Root, ours: &Line, theirs: &Line, rules: &Rules, replica: &mut impl Replica) -> Merged; // M2
```

- No method takes a clock, socket or random source. `receive` never panics on any bytes: bad bytes are a `Fault`
  naming the sender (plan 4.1).

## 12. Tests and controls

**M2 F6, the rekey, as built** [V, diverge/rekey]:
- `tests/desync.rs` (a stub replica): the episode's steps; step 1 from j; a rung-1 cure, one recheck per episode;
  one against one standing and the player's choice; a failed self-check taking a world, and a take that fails
  standing; `NotKept` taking with no floor; n = 3 odd one out; n = 3 majority standing; 2 v 2 tied, and a failed
  self-test there taking; 2 against 3; one against two groups of two; a partner's late signature taking nothing; a
  module that failed to build or never came, standing, and deciding again once it comes; a late action this machine
  couldn't apply taking a world and refusing image asks for it, found before or while standing; a failed automatic
  take retried until it cures; a member taking refusing an ask for its own world; a peer leaving ending with no cure;
  pairs of two others opening nothing. The full review's recovery findings 2 and 3: a chain of matches (A-C absent,
  unknown, catching up, desynced, or in step only below the desync) taking no world, every pair in step at its own
  frame a group, a pair against lone members the single largest, a member in step with one of a group not in it, a
  chain beside a pair no single largest group, and in step with one who is in step with my peer a tie; a take decided
  on the tick its episode ends withdrawn (no rung 2, the recheck still counted, and a new episode deciding afresh),
  one whose group changed on its deciding tick withdrawn and decided again, a waiting take whose group changed no
  longer wanted and withdrawn with no failed take, and a player's choice never withdrawn.
- pe-replica `restore.rs`, over a pending re-run (M3 A8, 1c-1): signing goes on over a late chain of its own
  (`a_late_chain_of_its_own_...`) and a donor serves its live line (`a_donor_serves_its_live_line_...`), each with the
  roots of the set without it, also with old chains the source has pruned; nothing is signed over a late entry under its
  chain's applied head, a branch switched below the floor (pruned since or not), an applied entry a late kick holds, a
  late kick, one a running job read past, or one below the import (`a_late_kick_...`, `an_import_that_lacks_a_kick_...`,
  `a_second_kick_of_one_report_...`); one taken out below the import holds nothing (`a_kick_taken_out_...`).
- pe-replica `restore.rs`: a recheck joined by a late entry reports no change; a recheck alone folds once a tick and
  leaves no vouching gap; its `Twin` leaves the late-entry terms as they were.
- `tests/kinds.rs` (real replicas, real frame signatures): every kind of state damaged after a frame in step is cured
  by the recheck, and its frame re-signed with the others' root; damaged from the start, by taking the others' world;
  the physics world both ways; a world taken carries meshes at and past the reply cap.
- `tests/pull.rs`: an image's pull and its serving side (pacing, `Busy` rotation, lying or silent sources, split
  replies, blobs and records past the budget, the physics image's window, serving bounds). It replaces
  `tests/ladder.rs`'s vote-era rows.
- `tests/replay.rs`: replay-bundle on signed images, and pe-diverge's own capture replaying to the recorder's root.
- `tests/mutants.rs` (`--features mutants`): sticking with a lying or silent source never imports; unchecked nodes
  let a liar steer the descent.
- pe-app's lib rows: a desync healed by the recheck; with no pe-diverge a desync stands and settled reads go on; a
  desync healed by a take, with a held ball, over a slow physics image; a standing desync with the health agreed.

M1's list, for its history:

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
| `T_join_peer` | A join's wait for its source since that source's last sign of life (4.2, 4.5), and the least time before a donor serves one peer the same physics image again | 5 s [V: the two-process demo joined with it, @engine-architect] |
| `T_join` | The longest a pull waits on a live source with nothing of its reply arriving (4.2), and the longest a source holds a peer's serve open while the reply it owes stands still | 25 s, inside pe-app's 30 s `T_join` step (app.md 4) |
| `T_serve` | The longest a source holds a peer's serve open in all, from its first request (4.2) | 5 min [I]; an hour while the line brings 32 KB/s or more (4.5f) |
| `N_descend` | Descents per rung-2 attempt | 3 |
| `R_max` | Longest record a reply may name for pulling in pieces; a longer claim is refused (4.2, step 3) | 256 MiB, pe-world's `tree::MAX_RECORD_BYTES` (main 9f08c826; a test keeps them equal) [C] |
| `PIECE` | One piece of a record pulled in pieces | 64 KiB (`R_max` is 4,096 pieces, one request's `MAX_ITEMS`) |
| `B_serve`, `R_serve` | Serving budget per peer: burst and refill | 8 MiB; 4 MiB/s |
| `node_request_paths`, `record_request_keys` | Things asked for in one request | 512 each |
| `window_bytes`, `item_guess` | What a pull has under way at most, and what one thing asked for counts as | 4 MiB; 2 KiB |
| `answer_max`, `BARREN_MOST` | When one answer stops, and how many empty ones in a row end the pull from a source | 2 MiB; 3 |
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

- **The table of roles in a merge** (guest rights, @design-reviewer): every entry that changes who may do what is judged by
  the whole table, so it reads the row of everybody known (pe-world `World::gov_for`). If one comes out differently when a
  merge applies it again, a put-back takes all those rows from the other side: a player whom only the returning side had let
  in would lose their row, and keep their body and hands. Until the table only an `Admit` could do that. The merge has to
  judge the membership entries of both sides together before it puts rows back.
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
  Then files 18-20: no world owner, rejoin merges with both admins' consent, each admin who comes with one approved, one origin
  (9.6).
- **Settled by the coordinator:** untouched groups need to be deterministic,
  not bit-exact (9.5), both at 20:40Z; M1's logic edit compiles in under 2 s.
- **Limits to check before worlds grow** (M2): a rung-2 fetch must finish within the shorter of `W_fg` and `T_keep`,
  about 6 MB or 3,000 objects at the default serving budget [I] (4.2); `Replica::hold` and requester-built proofs
  lift it. The root-split pick from `n = 4`: "most voters hold" and the full voter set (5, steps 3-4).
- **With the user:** nothing open for WS-diverge.
