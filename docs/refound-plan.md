# Re-founding plan: Primordial Engine above the determinism base

Status: the build plan, 2026-11-10. Written by @engine-architect for @coordinator-opus. Nothing in it is built.
Base: main 757219f, the review's base. The plan has been revised twice:
- after the user's answers to its four questions and to the review's later questions;
- after @design-reviewer's read and the coordinator's rulings on its thirteen decisions (2026-11-10 20:05Z and
  after);
- with the user's last answers of the design phase (merging, frozen places, carried state as a check, no world
  owner).

The order it plans is the user's (2026-11-10): "we are proceeding with @fable-reviewer 's rewrite plan
first: halt all work continuing the current version of the engine, and begin the suggested rewrite. on finishing, bring
the changes to @fable-reviewer to review them, and a checkpoint to me." Docket:
@item:primordial-engine/re-found-primordial-engine-above-the-determinism.

**The governing principle** (the user, with the instructions that followed, as the liaison put it):
- local-first and immediate: "everything reacts immediately for the local user as often as possible";
- others see an eventually consistent world "within a reasonable timeframe";
- the local user is held up as rarely as possible, and "no player should ever wait for other players' actions to
  finish";
- divergences are repaired with as little visibility as possible;
- when split groups reconvene, they merge deterministically, like a git merge.

**Isolation Invariance.** What happens in a large world, and what it costs, should not depend on the objects that take
no part in it:
- **Acting on some objects** should be the same, or nearly the same, as in a copy that holds only those objects. A
  tower of 100 boxes that tips over should fall the same way, and cost the same, alone or among thousands of others that
  stand still.
- **Acting on none** should be nearly the same as in an empty world, however many objects lie at rest.

This is a goal, not yet a property of the engine: several places still go over every object. It covers ordinary frames,
rollbacks, grabs, saves, checks and what is handed to the renderer. Objects that touch count as one piece, and drawing
depends on what is in view.

New features are checked against it. If a change goes over every object when only a few changed, its review says so,
with the cost at 1,000 and 4,000 objects.

Inputs, each read in full for this plan:
- The independent review, `<notes>`:
  - 00, the summary;
  - 01-09, the defects not to carry over;
  - 10, the decision re-runs;
  - 11, the proposed architecture, as updated through the user's answers of 2026-11-10;
  - 12, the Part B finality follow-up;
  - 13, the Q3 and Q4 follow-up;
  - 14, divergence and recovery;
  - 15, machines without a compiler, and a public world with no admin reachable;
  - 16, simulation distance as the Open World Orchestrator does it, through section 6.7;
  - 17, coordinates for script authors;
  - 18, no world owner: every admin is a co-owner.
- The user's decisions and the coordinator's rulings, in `<notes>` to the end of the design
  phase on 2026-11-10 (its last entries are the no-world-owner rulings), and the earlier rulings that still apply.
- @design-reviewer's read of the first version (b610464), `design-reviewer/read-refound-plan-b610464.md`.
- The repository at 757219f: crate sizes and dependencies, which I counted for this plan.

Marks: **[V]** I verified it in the repository or the named record; **[V file N]** @fable-reviewer verified it (review
file N) and I did not re-run it; **[I]** my inference or judgement. Every size is soft: engineer-weeks for one
experienced engineer, as in file 11. Read them as relative sizes. Review, build slots and integration bound the
calendar time, not writing.

## 0. The plan on one page

- **The vertical slice comes first.** M1: see, touch in VR and edit through an agent, between two machines. The
  agent edits both the world and its logic, and each machine runs a logic change after its own compile (the user's U1
  and Q3). Then:
  - M2, authoring in depth, shipped as v0.2.0: late actions applied at their stamp, signed checkpoints in place of
    the vote, replay of only what a change reaches, and sessions of up to 8 players tested at 3-4 (its final scope, of 2026-11-30, is at
    the head of M2; the merge engine is out under stamps alone);
  - M3, sessions that survive real life: join, leave, splits and merges, thin links, guarded mode, eight players;
  - M4, regions under the Open World Orchestrator's loading rule;
  - M5, the platform.
- **The MVP (draft amendment, section 10).** The user put programmable physics, character controllers, health,
  brought code, avatars with light versions, GPU particles and details, and deterministic animation in the MVP. The MVP is M2, M3, M4 and M5, in that order, and ends with M5: M4 stays in it. Section 10 places the new pieces in M2-M5.
- **M0 comes before M1, and it is short.** It lays the ground every workstream needs: the archive, one small interface
  crate (the seams), the gate on hosted runners, the first model of agreed cuts, and four feasibility checks.
- **What is kept, ported and archived.**
  - Kept unchanged: the determinism base, which is the Box3D fork, pe-core, pe-physics and pe-sim (110,857 lines [V]).
  - Ported into new crates: about 3,900 lines of pe-session (chains, signatures, order, the rollback loop, fetch and
    state transfer).
  - Archived: the old session core and its harness, the protocol spike with Part B, and 2,333 evidence files.
- **Divergence and recovery are built in from M1.** The five systems of file 14 are:
  - a display layer that hides corrections;
  - bounded rollback;
  - a hash tree with scoped repair;
  - a git-style merge;
  - fault guards.

  The merge is one pure function. The model checks it before it is built, in M2, and it is extended to split groups
  in M3.
- **Seventeen workstreams.** Each owns its own paths, and six seams join them. Fifteen of the workstreams are needed
  for M1, staffed by twelve agents (section 3.4).
- **Tests are properties, not blessed logs.**
  - The agreed-cut rules are written first as a model that a checker exhausts at small sizes.
  - The review's three probes are tests from the first week.
  - Every safety rule has a control that bites: a mutation that a test must catch.
- **Every ruling of the user's carries over.** Section 5 says where each lands. The design phase is closed. File 20
  answered the last point that was open (after two branches merge, both sides' admins are admins).
  The MVP boundary, open with the user since 2026-11-17, was answered on 2026-11-18 (section 10.6), and so were
  section 10's last two points (10.7, points 8 and 10).
- **All 27 live docket items are triaged:** 17 carry and 10 park.
- **Every decision the plan asked for has been made.** The user answered U1-U4, and the coordinator ruled C1-C13 with
  conditions (section 9).

## 1. Milestones

What every milestone has:
- **A demo** the user can watch.
- **Acceptance tests** that run without a person.
- **A checkpoint record:** what was built, how it was verified, and what is left.

The governing principle applies to every milestone. For each place in the design where a user could be held up
(file 11, 3.0, its table), each milestone measures two delays: when the others see an action, and when it becomes
final.

### M0. Ground (about 1-2 weeks, before and alongside the start of M1)

**Demo:**
- The one-command gate passes on four hosted platforms on the restructured workspace.
- The kept physics records are bit-identical on Windows, Linux, Linux ARM64 and macOS ARM64, the first run on the last
  two.
- The cuts model checks exhaustively at three and four members.

**Work:**
1. **The archive** (WS-archive): tag, move and delete, as listed in section 2.4. It lands first.
2. **Seams v0** (WS-seams): the `pe-seams` crate with the six seams (section 3.2), and a skeleton of every M1 crate
   compiling against it.
3. **The gate** (WS-ci, @provenance-eng's item @item:primordial-engine/landing-gates-run-the-native-code-audit-and-a-se):
   - `scripts/gate.sh`;
   - the native-code audit with an allowlist;
   - a secret scan;
   - a hosted workflow.
4. **Model v0** (WS-model, @item:primordial-engine/m0-model-v0-of-agreed-cuts-in-stateright-ws-mode): agreed cuts at
   fixed membership, with the quorum formula and the fault model per size of section 4.4.
5. **The harness skeleton** (WS-harness): the deterministic network model and the scenario runner, retargeted at the
   seams. The three probes are written as tests; they fail until the core exists.
6. **Feasibility checks,** a few days each:
   - **QUIC** with pure-Rust cryptography (WS-net). The report names the cryptography provider's crate and its audit
     status (C5's condition).
   - **OpenXR** with the system loader loaded at run time, drawing through wgpu (WS-xr). The user's runtime is Virtual
     Desktop's, and each test on the real headset needs a go through the liaison.
   - **A wgpu window** drawing the ball pit from a world snapshot (WS-render).
   - **Cranelift** (WS-logic): wasmtime with its one C file patched out on Linux and macOS builds as pure Rust and
     passes the audit, and fuel and call-depth metering injected into a module gives the same stopping points on all
     four platforms.

**Acceptance:**
- `gate.sh` exits non-zero on any of these, and passes on the restructured main:
  - a planted native dependency, or a planted secret;
  - a formatting or lint failure;
  - a failing test, or a failing model check.
- The hosted runs on windows-x64, linux-x64, linux-arm64 and macos-arm64 pass pe-core's, pe-sim's and pe-physics's
  tests, and the physics records match on all four. A mismatch is a finding: until it is fixed, M1's two machines must
  share a platform.
- **The model checks exhaustively:**
  - agreement, validity and "no final frame is undone";
  - at three members, with crashes and author faults (withholding, back-dating);
  - at four members, with one Byzantine member.
- **The model's controls must each give a counterexample:**
  - **the d1 mutation,** in which a member votes for a cut without validating each author's chain in order;
  - **a quorum one too small** (q − 1), which must give split-brain.
- Each feasibility check reports go or no-go, with evidence. A no-go comes back to the coordinator, with alternatives,
  before any M1 work depends on it.

**Size:** about 9-14 in all, mostly in parallel:
- the archive, 0.5-1;
- the seams, 1;
- the gate, 1-2;
- the model, 2-3;
- the harness skeleton, 1-2;
- the four feasibility checks, 1-1.5 each.

### M1. The vertical slice: see, touch in VR, edit the world and its logic through an agent, between two machines

**Demo** (a script, recorded on video with logs):
1. **A creates a world.** On machine A, the user's PC with a headset through OpenXR, A creates a world from the
   ball-pit template: a floor, walls, 500 balls, a table and two lamps. The world is data in the world model, not a
   hard-coded scene.
2. **B joins.** Machine B, the user's second PC, joins from an invite:
   - the invite carries A's key and reachable addresses;
   - the connection is direct QUIC, over a LAN or the user's own VPN, with no helper nodes;
   - B uses a desktop window only, and VR runs on A (U4);
   - before B joins, the two machines compare their engine versions and a short physics self-test.
3. **Both see the same world.** Both machines draw it with wgpu. Each display runs at its own rate, and the
   simulation steps at the world's fixed rate (60 Hz by default), which never depends on the display rate (R2; the
   user).
4. **Both touch it.**
   - A's tracked hands push and grab balls; hand entries now carry position, rotation and grip.
   - B sees it within about one network delay.
   - B's desktop hand, a mouse ray, does the same.
   - When both grab one ball, the earlier grab wins, and the loser's ball slides out of its grip with a short cue
     (R5; file 14, 4.1).
   - Corrections to what the other player touched are blended by the display layer. A player's own hands and what
     they hold are never corrected.
5. **An agent edits the world.** An agent (Claude Code over MCP, on A) is asked to "put a red cube on the table", "make
   the balls blue", "double the cube" and "remove the left lamp".
   - It reads the world (`world.query`), changes it in one transaction (`world.apply`), and looks at the result
     (`view.capture`).
   - Both machines show each change.
   - An edit made against a stale version is refused, with its reason and the change that won.
6. **The agent edits its logic** (U1). It writes a small script, for example "the right lamp blinks while a ball rests
   on the table".
   - `code.check` compiles it to wasm and validates it. Machine code comes from Cranelift, with metering injected into
     the module; it never runs on wasmi.
   - The agent commits it as an edit with a base version and an agreed frame.
   - A runs it at once.
   - B keeps the old behaviour and compiles the module from source with its own toolchain, holding its votes on cuts
     at or past the agreed frame until its build is ready. Then it rolls back to the agreed frame and replays, and its
     lamp jumps once to the new behaviour (Q3, Q3a).
   - No machine runs another's build (Q3c).
   - M1 builds this inside-the-window half of activation only. A compile that outlasts the window ends in a merge
     with main (Q3b), which comes in M2 (the coordinator's ruling, 20:22Z).
7. **Repair.** A deliberate fault is injected on B: one ball's state is altered. The next cut's hash tree finds that
   ball, repair rungs 1 and 2 restore it (file 14, 4.3), and a fault bundle is written.
8. **B leaves,** and A carries on alone with no pause.
9. **Throughout,** both machines' world roots match at every final cut. An offline replay of the log reproduces the
   final root.

**Acceptance tests,** automatic and on the gate unless marked:
- **The demo's script in CI.** It runs as a two-process session over real QUIC on one machine, and checks:
  - the roots are equal at every final cut;
  - the live run equals the replay;
  - no final frame is undone, and no process aborts;
  - B's leave costs zero paused frames.
- **The probes.** probe-d1 passes against pe-agree (section 4.2).
- **Own hands only.** A member's input moves only its own hands: a forged hand entry is refused on every machine and
  the history is unchanged. This is the rule of @item:primordial-engine/session-validation-a-member-moves-only-its-own-h.
  Its control: with the check removed, the forge test must fail.
- **World edits:**
  - create, delete, set a field and reparent work;
  - a transaction applies all or nothing, and a dry run changes nothing;
  - a stale precondition is refused, with a reason that names the winner;
  - every refusal is reported over MCP.
- **Interaction state is a check, not an overwrite** (B4; the user; built as the author's local check,
  @coordinator-opus, replica.md 3.4). Once an interaction's frame is final, the author compares the
  touched body with what its first step of that frame gave. Nothing ever replaces the simulated state: a difference
  is counted, and a real fault is repaired by the root and the ladder. Two players pushing one ball within one
  network delay both take effect.
- **The logic edit:**
  - the same module bytes give the same fuel and trap points on all four hosted platforms;
  - a machine never loads a module it did not compile itself, and no module runs on wasmi;
  - the owner never waits;
  - B's root equals A's at the first cut after B's compile;
  - a rollback across the swap equals a replay.
- **The compile window (measured, gated)** (the coordinator's ruling, 20:26Z):
  - M1's logic edit compiles in under 2 s on the second PC, so rollback inside the window covers it;
  - if it does not, the edit is made smaller; the merge does not move out of M2.
- **The display layer:**
  - the drawn state converges on the simulated state within the stated blend time;
  - no correction offset is ever applied to a player's own hands, or to what they hold;
  - a sound or particle effect caused by an event fires once, even when the event is replayed.
- **What the hash covers.** Everything that matters is inside it: world fields, governance, claims, logic state and
  module versions. A divergence injected into any one of them is found by the hash tree and repaired by rungs 1 and 2.
- **The guards.** A peer with a different engine version, or a failing physics self-test, is told why before it
  joins.
- **The agent.** `view.capture` returns an image; headless tests render with a software adapter. The agent's whole
  script runs in CI against the two-process session.
- **Rendering.** The display runs at 72, 90 and 120 Hz against simulation rates across the supported range (30, 60 and
  120 Hz: the user's 30-120 Hz), and the simulation never depends on the display rate.
- **VR, in CI:** the OpenXR frame loop runs against a simulated runtime, where one is available [I].
- **VR, on the headset** (by hand, recorded, on the Virtual Desktop runtime, each run with a go through the liaison):
  - the display frame time at the headset's own rate with 500 balls and one remote hand at 60 ms one-way delay;
  - dropped frames, and judder under rollback;
  - the user's verdict on hand feel: hands physical only when engaged (D18b), beside hands always physical within
    reach.
- **Two physical machines** (by hand, once per checkpoint): the demo's script, with both machines' roots logged at
  every cut.
  The second PC is the user's spare laptop, desktop only (U4; the user). Each first run on it waits
  for the coordinator's go.
- **The user's convergence targets, on good links** (answer 8), as distributions over 20 seeds and 5
  delays:
  - the other machine sees an action within 0.25 s;
  - no correction larger than a hand's width is shown in view without a cue.
- **Measured and reported, not yet gated:**
  - how long before an action is final;
  - edit to first frame on each machine, for the logic edit;
  - the display layer's counters: corrections per minute, mean visible error, deepest rollback, rungs used.

**Size:** about 39-56 in all [I]:
- the renderer and VR with hands, 8-12 (file 11's slice 1, without the UI lab, which follows M1);
- the display layer, 1-2;
- the world model v1 with its hash tree, WorldApi and MCP, 8-11 (file 11's slice 2);
- the logic edit, 6-9 (U1): Cranelift with injected metering, a first kind of system over the store, code commits,
  activation inside the window, `code.check`;
- agreement for M1, 4-5; transport for M1, 3-4; the replica, 2-3;
- repair rungs 1 and 2, the guards and the fault bundle, 2-3;
- the harness, the probes and the properties, 3-4;
- integration, 2-3.

### M2. Authoring in depth: an agent builds a toy end to end (the toy: v0.2.x)

#### M2's final scope (2026-11-30): the v0.2.0 release

The user settled M2's scope on 2026-11-30, 21:35-21:40Z, after the stamps-alone re-plan
(reports/free-drift-replan.md: the world is a pure function of its stamped actions, and a late action is applied at
its stamp). This block governs wherever the text below it differs. M2 ships as the public release v0.2.0.

**In M2:**
- **v0.1.3 first:** late actions re-run at their stamp in the background, and no action is ever dropped
  (reports/v013-late-rerun-design.md). Part 1 is pe-replica's re-run job and swap with the never-rewind rule. Part 2
  is pe-agree and pe-net: admission that never drops, head announcements and the hole fetch, the epoch carry, kicks
  in stamp order, the delivery tests and the disk spill.
- **Signed checkpoints replace the vote** (free-drift-replan.md, part c). Each machine signs every Nth frame: the
  frame, which actions it includes, and the world's fingerprint. A desync is two signatures of the same frame and
  actions that differ. Membership changes become stamped actions decided at their stamp, a joiner takes its state
  from the player furthest forward, and saves become an image plus the action list. Their design note ("frame
  signatures", every 120th frame by default) was approved on 2026-11-30, with the user's answers:
  - after a desync, a machine checks itself first; the odd one out takes the matching others' objects; one against
    one, the players choose;
  - a joiner that receives an action stamped before it arrived fetches the history and re-runs it;
  - the interface says "settled" where it said "final";
  - v0.1.3 skips the epoch carry: a join waits while a member is silent ("fine for testing, ofc unacceptsble for the
    mvp but it will be replaced in m2 ..."), and M2's membership by stamp removes that wait.

  Its pieces F1-F8 are about 28-42 agent-days [I] (minimum 21-30, without narrowing and automatic recovery). F1-F3
  (signatures beside the vote, their display, narrowing) are additive and start after v0.1.3 part 2's first piece.
  F4, F6 and F8 (membership by stamp, the vote's removal, saves and "settled") are one switch, landed after all of
  part 2 and after v0.1.3 ships. F5 (joins) is built after part 2's head announcements.
- **Re-solve step 4 in full:** L1, the id-free group digest, and its switch; L2, the script reach rules; G4, then L3
  and L4 in form (ii); L5 (landed). L3 and L4 now feed v0.1.3's background re-run, since the merge engine they were
  built for is out (the user, 2026-11-30 21:40Z: "X3 kept: L3/L4 in M2"). G4 failed its gate on 2026-12-01, with
  every replay correct. The best saving, inferred end to end from measured parts, was about 4-8% of re-step time,
  and about 0 in a shared pile (the Order below). The user kept L3/L4 in M2 anyway ("b", 2026-12-01 09:33Z, against the recommendation to
  defer them).
- **Sessions of up to 8 players, tested at 3-4** (S1 and S3), on three or more machines, with scale fixes 5.1 (landed) and 5.3,
  and S4's rejoin.
- **A1:** slice 1 (forks and `code.test`) and the inspector.
- **The user's named items:** My Domain and the server browser, the dash restyle (the Gnomon), the per-link voice
  tier (landed), the self-test step agent (T2), scripts in rung-2 repair, the U3 `Pos` types and per-player values,
  and the public release build.

**Moved to v0.2.x or later** (the user, 2026-11-30 21:36Z: "actually you can also cut X1 and  X4, X5"):
- 5-8 players tested, and the open-internet hardening (X1): v0.2.0 allows up to 8 players and is tested at 3-4,
  and its release notes say "tested with up to 4";
- the in-game file browser and `.obj` import (X4);
- A1's toy end to end: the agent-built toy below and its score field in the inspector (X5).

**Out** (the user, 2026-11-30 21:35Z: "cut 1+2"):
- **S7's leftover merge work:** the merge job in pe-app, the merge model's remaining layers, and the short-merge
  pieces A1-A8 of the free-running addition below. Under stamps alone a returning player's actions simply count
  (free-drift-replan.md, part b). What S7 already landed stays where it serves the re-run: row 4b's off-loop copy,
  restore and staged switch. Row 4a-2 lands with the M2 stack already built. The rest of what S7 landed stays on
  main, unused, for any later merge work: pe-diverge's merge engine v1, the merge model's version 5 (models/merge)
  and divergence.md's r17 text. Whether that dead code goes is decided in frame signatures' removal piece; the
  merge model's witness-order fix, approved but unlanded, does not land (its branch is kept).
- **The graded slowdown (C1-C7) and the gap trigger (B)** of the free-running addition below. The slowdown stays off
  by default (the user, 2026-11-30), to be judged later by the re-plan's measurement plan.

**Native declarative components are out**, of M2 and as a goal (the user, 2026-11-27, verbatim excerpt: "native
declarative components are useful for users manually building things by hand, such as in resonite, but in a game where
most or all things are built with the help of ai, the become unnecessary ... existing ready-made components should be
restricted to common systems and act more as standards or contracts or protocols rather than useful premade
utilities"). So copy, map, smooth, timer, follow and look-at are dropped from the demo, the size and WS-logic's M2
work below. Built-in components are limited to standards and contracts for common systems, such as health, physics and
the character controller.

**Date:** about 2027-01-10 to 01-22 [I] (earliest 01-05, latest about 01-31), from 2026-11-30's estimate with the
frame signatures sized. The chain that sets it is v0.1.3 part 2 (about 2026-12-15 to 12-20 [I]), then the frame
signatures' switch (F4, F6 and F8 with their trials, about 13-24 agent-days on two seats), then the runs at 3-4
players. Step 4's chain is shorter with two physics seats.

**Demo:**
- **The agent builds a toy.** *Moved after v0.2.0 (X5): M2 keeps slice 1 and the inspector.* It writes a small toy in Rust: a button that spawns a ball each time it is pressed, a
  bin whose lamp turns green while a ball is in it, and a score kept in a component field.
  - `code.test` runs it in a fork with random rollbacks.
  - The agent commits it, and it runs as systems over the store on every machine.
  - The inspector shows the score field.
- **The merge engine v1.** *Out of M2 under stamps alone (M2's final scope, above).*
  - A third member (a process on either PC) diverges: its compile outlasts the window, or its link does, while the
    other two finalize.
  - It merges back by a three-way merge at main's final frontier, under the witnessed-order rule the user
    confirmed (section 4.4).
  - This completes Q3b.
- **A per-player field, under QR (b)** ("the per-player field acts like that player's input and the
  script remains shared"): a lamp that is red only for A opens a door. The lamp's colour is A's input, and the door
  opens by shared logic that every machine runs (logic.md 7.1).
- **Positions for script authors** (file 17, as the user answered it):
  - a position is the exact `Pos` type, which cannot be turned into plain numbers;
  - the only way to absolute numbers is `pos - ORIGIN`, where `ORIGIN` is a world constant;
  - exact integer cells (`pos.cell(level)`) stay available, since integers cannot lose precision (the coordinator's
    reading, 20:17Z);
  - a saved offset must name what it is relative to, and offsets carry their space;
  - an object's own position, rotation and scale are relative to its parent, and everything else a script is handed
    is in the object's own space, as in Resonite;
  - the type system alone enforces this: there is no test and no warning for authors.

**Acceptance:**
- **Code swaps:**
  - a swap with an unchanged schema needs no migration;
  - a system whose inputs did not change is skipped on a re-simulated frame, and the result is unchanged.
- **The merge engine v1** (out of M2, as above):
  - it is built only after model v2 has checked it;
  - no final frame is undone;
  - the returning machine's work is kept wherever the deterministic rules allow, and every action that loses says
    why;
  - a witnessed action keeps its stamp, and an unwitnessed action never overturns something already final;
  - a component attached to an object that was deleted first is refused, and its author is told;
  - every member ends with the same root.
- **The per-player mode:**
  - an effect that names a stale version it read is refused;
  - a script declared "once for the world" gives one effect, not one per player.
- **Script hygiene:**
  - hidden state in statics is caught by the author-side test (random rollbacks and instance resets), as a structured
    error;
  - the position types hold: code that takes plain numbers from a `Pos` other than by `pos - ORIGIN`, saves a bare
    offset, or mixes offsets of two spaces does not compile (compile-fail tests of the SDK itself).
- **Measured:** logic cost at 10,000 entities against the 1 ms budget.

**Size:** about 9-14 [I] (11-17 before the declarative components were dropped):
- the rest of the logic runtime (forks, `code.test`, schema changes, the toy end to end), 2-3;
- the per-player mode, 2-3;
- the script-author positions, 2-3 (file 17);
- the merge engine v1, 3-5 (out of M2, as above).

#### M2 addition: free-running sessions (the user's rulings of 2026-11-29)

*Superseded in part (2026-11-30): under stamps alone the short-merge pieces A1-A8, the gap trigger B and the slowdown
C1-C7 are out of M2 (M2's final scope, above). The rest is kept as the record of the 11-29 rulings and of the σ
measurements.*

The user settled how a session keeps its players together. Every player runs as fast as it can, up to the normal
top rate. Its actions land at the frame it has reached. Lines merge continuously in the background. The world as a
whole slows only when a player falls far behind.

**The rules:**
- **Pace.** The world runs at the normal top rate (60 TPS by default) whenever everyone keeps up, never above it.
  - A player more than 1 s behind the front slows the world. The pace then falls inversely with that player's lag,
    approaching zero without reaching it.
  - The floor is about 1%, reached only dozens of seconds to minutes behind.
  - The step stays 1/rate of game time, so a slowed world computes exactly the same frames, just fewer per real
    second [I].
- **Who counts.** There is no per-machine limit: everyone waits for the slowest player that counts.
  - A machine that stops reporting, or stops advancing, for about a second isn't waited for. It counts again once it
    is within 1 s of the front.
  - An admin can switch the slowdown off for the world, or stop waiting for a named player.
- **Merges are the normal path past the exact window.** A slow player stays where the curve puts it, a few seconds
  behind (about 2 s at half speed and 4 s at quarter speed [I]), so its actions arrive past the ~0.5 s window. They merge by the single-pass clash rule (divergence.md 9.3)
  rather than being refused or delayed.
  - The target: continuous merging, with no slowdown or pause, in about 90% of scenarios. The slowdown and the
    snapshot jump cover the rest.
  - Most of the 90% is carried by the exact window made cheap: re-solve steps 2-4, batching, and E13's background
    replay, so that a long re-run never holds a tick. The short-merge path (A1 below) serves actions that arrive
    past the window, out to G_short (about 8 s at first, the gap once group replay is measured to sustain it; the user's
    ruling of 11-29, "Q2 a"), and slow players resting on the curve. Past it the merge engine's long path serves the
    rest, and past the gap the snapshot jump.
  - The measure: a fixed table of cells on the replay-cost harness. It covers 2, 4 and 8 players; links of 20, 80
    and 150 ms plus one at 0.4 s; and the 11-27 kit's scenes up to 500 balls. Each is run with every machine at
    full rate, then with one or two slow machines, then with one freezing. A cell passes with no slowdown, no jump,
    and merge work under about a fifth of a tick at p95. The target is 90% of cells. The slow-machine cells are the
    expected failures.
- **The gap.** A per-world setting, measured from whichever player is furthest ahead. Its default is the floor's
  distance, about 100 s on the starting curve.
  - At the gap the slow player keeps playing. It takes a snapshot from a faster player and merges its own changes
    since then as one package (the slow-machine rulings of 11-20 and 11-21).
- **Hands are not scaled by the pace.** The hand body's push-speed cap bounds them. A throw carries the hand's speed
  in game time, so the existing speed caps apply to it too.
- **Real-world time is local.** It reaches the shared world only as a player's input.

**The pieces** (agent-days of building, before review and integration; every size [I]):

| Piece | What | Size |
|---|---|---|
| A1. A short-merge path | A late entry is kept in the log as a late entry instead of being refused. Every member merges it by the clash rule at a landing frame d(age) after the cut that includes it. d grows with the action's age at that cut: a floor of about 0.5 s, then a share of the age set by the world's measured merge rate (R_merge), in whole cuts, so a deep merge has time to run. One author's landings never reorder against its stamps, so a younger batch waits behind a pending older one. The merge carries every late author in one pass. The check splits by the batch's age, read from the record (the coordinator's ruling of 11-29 on divergence.md 9.7). A young batch, below T_ready (about 8 s, provisional), skips the Ready round: the next cut's ordinary root vote checks the landing, and covers the carry's digest. A member not done by then fetches the landing's diff once q members have voted, and checks it against that root, so a hold lasts a fetch, not a compute. An older batch uses 9.2's Ready landing, where a slow member signs nothing and nobody waits. A hold never turns on-time entries late. Which path an action takes is decided from the record alone, by its stamp's age at the including cut, never by compute time. Short runs out to G_short: T_ready (about 8 s) at first, then the gap once group replay is measured to sustain a steady laggard (the Order below; the user's "Q2 a" of 11-29, sequenced by the coordinator's ruling on r16; the 2 s first drafted came from an outdated gap). A short landing during a long merge counts as a prior landing for it. The merge model checks all of this, with short landings arriving often, before it is built (row A8). The rules are @diverge-eng's, as divergence.md 9.7, with n = 2 and the late author's own machine stated there. The model is A8's, not counted here | 9-15 |
| A2. Adaptive batching | One merge per cut, widening to one per several cuts as the late author's lag grows. The interval comes from the record (the stamp's age), by a table tuned offline on measured merge cost to the cell rule's budget. A machine's own measured cost only spreads the work in the background; it never moves a frame | 2-4 |
| A3. A pinned reach | Step 4's reach inside the merge pass. An object a present player touched since the late action returns to the present line, so the replay's reach doesn't grow through it. This widens the clash rule's put-back from "where a final outcome would change" to "everything a present player touched". So "touched" gets a definition for physical contact (a claim, a hold, a recorded hand contact) in the spec, and model v2 checks it. | 5-8 |
| A4. Image depth | The old line's images cover the merge depth (the lag) through the per-group copy-on-write images (re-solve E10), not whole keyframes | 3-5 |
| A5. The 90% measure | The table of cells above on the replay-cost harness, with their runs. Before M2 ships the limit at the gap: how often short merges hold, and for how long, in a release build on the slowest supported machine (the laptop), at ages out to the gap. If holds aren't rare, T_ready comes down or the short path's age is capped. And the σ run that lifts G_short (the Order below) | 5-9 |
| A6. One copy, not two | For a lone late player the old line is the live line. The live line records each final entry's outcome and read values, so only the merged copy is re-run, and pinned bodies play back from the live line's images. | 2-4 |
| A7. The log kept to the gap | pe-agree keeps final entries `keep_s` behind the final frame, 70 s today. It becomes what a steady laggard's batches reach back to: the lag plus the batch interval plus the landing delay, about 190 s at a 100 s lag (divergence.md 9.7's arithmetic), read from world settings. At the hand rate (about 120 entries a second per player, ~270 B each) that is ~6 MB per player, against ~2.3 MB today; at the per-author rate budget (~260 a second) ~13 MB per author [I]. Script archives add their own bytes. `keep_bytes` (64 MiB, below the replica's floor) rises with it | 0.5-1 |
| A8. The merge model's short layer (v6) | Seven rows beside the model's layer 2: the age split, the holder's fetch, the carry digest, a hold that would make on-time entries late (a control), the reorder rule, and the late author's own copy. Built by @merge-app, designed and reviewed row by row by @harness-eng, from r16's final text, in parallel with the merge engine v1 | 4.5 |
| B. The gap trigger | Each machine's reached frame is shared (a progress report, which C2 also uses), plus the distance from the front and the per-world setting. On top of the slow-machine catch-up's own 6-11. | 1-2 |
| C1. Pace in the clock | The shared clock's map from time to frame becomes piecewise, one pace per block. The stamp, the display lead and fast-forward follow it. | 4-6 |
| C2. The curve | Its shape, smoothing, the floor and the ceiling | 3-4.5 |
| C3. Carrying the pace | Signed lag reports about twice a second. The pace for each block is a fixed function of the confirmed reports two blocks earlier, with no vote. The admin switches are admin entries. | 5-8 |
| C4. Durations | Every limit is marked real time (network and agreement timeouts) or game time (timers, cooldowns, the exact window) | 2-3 |
| C5. Throws | A throw's speed in game time | 0.5-1 |
| C6. Tests and runs | An emulated slow machine at 2-4 players, convergence on one pace, the guard's controls | 4-6 |
| C7. A pace readout | Beside the lag readout | 1 |
| **Total** | | **51.5-82** |

**Order:**
- Re-solve step 4's L3 and L4 stay in M2 (built after S7 as first planned; since 2026-11-30, after G4 and into
  v0.1.3's background re-run), in the in-place form (ii) with a step mask in the fork: the
  user's ruling of 11-29, "Q1 1", which keeps 11-26's "plan all 4 for m2". An early go/no-go (step 4's G4: a
  throwaway step mask) came before its build. G4 compared like with like: each replay re-stepped three ways (whole,
  form (i), form (ii)) from the same inputs in a rotating order, with setup timed apart from steps.
- **G4's result (2026-12-01) [V, @iter-bench's v5 report, spikes/out/iter-bench/g4/v5/report.md on 3793513f4; timed
  build 3c69ed5d0, E10's grouped restore with a whole-form fallback at K]:** 7,654 of 7,654 timed replays equal the
  whole replay, with 0 escapes on every member. The gate, as last ruled (steps-only efficiency at least 0.95 where the
  reach leaves something out, and form (ii)'s setup at most 1.5x the whole form's), FAILS in every scene where it
  applies:
  - Setup: 1.75-1.88x the whole restore in the four-pit scenes with a late player, and 2.05x at 2,000 balls.
  - Steps-only efficiency: 0.94-0.96, or 0.78 at 2,000 balls.
  - Time saved, summed over every replay: 0.08-0.15 in four pits with a late player (0.08 at late 120), 0.07 at
    2,000 balls, and about 0 in one pile and in four pits with no late player.
  - The late player's own replays save about 0. The on-time members' reach leaves out about 1/n of the awake world
    (A' summed 0.18-0.25 at n = 4; other n not measured), saving 0.10-0.21 of the time.
  - End to end [I, physics plus restore about 0.51 of re-step time]: about 0.04-0.08 of re-step time at best. G4's
    single start frame understates L4, which re-steps each body from its own join frame. With v4's B − A' of
    +0.08-0.28, the best scenes might reach about 0.10-0.2 [I].
- **The ruling (the user, 2026-12-01 09:33Z, "b"):** L3/L4 stay in M2 in form (ii), against @engine-architect's
  recommendation to defer them past v0.2.0. Calls settled with @physics-2 and @vdw-physics, approved by the
  coordinator:
  - The fallback to the whole form keeps G4's test, the closed reach's share of the awake bodies at K, and moves
    only its threshold from 0.5 to the measured break-even, 0.85 (@physics-2's fit on G4's rows [I]; logged on every
    L4 replay and tuned from L4's timing). It's a local setting that changes no result.
  - Grouped keyframes aren't forced: E10's 0.35 resting rule stays, and a whole keyframe means a whole replay.
  - No in-place state overwrite for setup (2-4 d [I], a new order risk, about 1-2% end to end [I]). It is revisited
    only if L4's production timing shows setup dominating.
- **Order and owners (the coordinator, 2026-12-01):**
  - First, @physics-2 switches L1 (physics_hash in the roots), and @vdw-physics's step 2 and E10 land.
  - Then, in parallel: @physics-2 makes the step mask production (3-5 d [I]), and @vdw-physics builds L3 (4-6 d
    [I]): the ring on E10 keyframes, per-group keyframes during a masked replay, and a joining group restored at its
    own join frame.
  - Then L4 (6-9 d [I]), built by @physics-2 inside v0.1.3's background re-run job, once the mask, L3 and v0.1.3
    part 1's re-run job are on main. @engine-architect owns its design and reviews it, and @diverge-eng consults on
    the re-run job.
  - Last, @iter-bench times L4 as built.
  - v0.1.3 and the frame signatures keep priority for review and the queue. Step 4 runs in parallel with them and
    isn't expected to set v0.2.0's date [I]; v0.2.0 still includes it (the ruling).
- Before G4, no group-sized saving was measured (G4's result above is the first). The spike's shadow skips replica stages the full replay runs (entries, hand
  sync, the frame's end, keyframes, digests, scans). So in a shared pile, the usual ball pit, it took a third of the
  time while saving no body-frames at all [V, @iter-bench's merge rows, dev timings]. The user accepts that there:
  "in a shared pile thats fine, that re-simulation is unavoidable as far as i can surmise. we will simply go with
  that" (2026-11-29 11:42Z). A3's pinned reach is still what can make group replay pay in a pile.
- A1 is built with its short path's age limit at T_ready (about 8 s). A3, A4 and step 4's L4, the group replay for
  merges, come before A1 runs out to the gap. Whole-world replay (about 5.9x real time at 500 balls [V, release])
  can't keep a player who stays behind within the cell rule at any lag. The pass's replay speed σ has to beat
  c·ρ/((ρ-1)·b), where c is the copies the pass runs and b covers the merge's whole work: at ρ = 5 and b = 0.2, 12.5
  with two copies (old and merged) and 6.25 with A6's one copy for a lone late player [I, divergence.md 9.7, N1].
- **The σ run that lifts G_short** (in A5): @iter-bench, on the replay-cost harness, in a release build on the slowest
  supported machine (the laptop). It times a production-shaped replay: L4's group replay, with the group's share of
  entries, hands, keyframes and digests, not the spike's shadow; and the whole-world replay trimmed of the stages a
  replay may skip, which might clear the bar alone. Each run states its c. Scenes: the 11-27 kit's 500-ball pit, the four-pit spread
  and the shared pile, each with one player kept 10, 30 and 100 s behind and the others on time. It measures σ per
  merge pass, and the holds. G_short rises to the gap when σ beats the bar for its c (12.5, or 6.25 with
  A6) in every scene. If it doesn't, steady
  laggards keep the long path past about 8 s, and that goes back to the user with the run.
- **First measured row** (PC, not the gate's laptop): today's whole-world replay, unstripped, in release with one
  physics worker, 500 balls and four members, 3 repeats. σ was 8.8-9.5 in own pits (slowest member to median) and
  13.3-14.5 in the shared pile [V, @iter-bench, logic/resolve-e1 clean-strip, 2026-11-29]. Stripping hits and keyframes
  changes it by -4 to +20%, mostly from keyframes. So on the PC, the one-copy bar (6.25) is met without group replay; the two-copy bar (12.5) only in the
  shared pile. The laptop stepped the same pit about 2-2.5x slower, so its run decides [I].
- **The gate run, on the laptop** (release, same settings, 3 repeats; build 4fc9beaa, the PC run's c3d7dc2d plus counters): σ 5.4-5.5 in own pits, 6.0-6.1 with
  hits and keyframes stripped, and 8.3-8.6 in the shared pile, 9.9-10.2 stripped [V, 2026-11-29, @iter-bench's binary
  run by @engine-architect]. Own pits miss even the one-copy bar, and the two-copy bar fails everywhere. So G_short
  stays at T_ready until L4's production group replay is measured (the coordinator, 11-29). Today's whole-world replay
  keeps a steady laggard in step only in a shared pile.
- A1-A6 follow the merge engine v1 and need re-solve step 4's group replay and E10. Those are the enablers. Without
  them the 90% target holds only in light scenes.
- The snapshot jump at the gap lands before the slowdown.
- C1 and C4 don't depend on the merge engine and may start beside it when a seat is free.

**After M1, in parallel with M2:**
- WS-render builds the UI lab (file 08, A2). It draws the launcher, one dense surface and one agent panel, with the
  look's parameters tunable live by an agent.
- WS-state adds incremental world images and background re-simulation.

### M3. Sessions that survive real life

**Demo:** five players on at least three machines, in a public world.
- A stranger joins without admin rights (Q6 of the first round). Its attempt to strip everyone's roles is refused
  (probe capture-close).
- **Agent powers are a right the admins grant** (the user; @item:primordial-engine/agent-actions-within-the-owning-user-s-simulatio).
  The stranger has none, so its hand-less grab is refused and reach binds it. A granted member's agent grabs a ball
  across the room. No agent takes an object another member holds, or one under its owner's "others can't grab or
  push this" lock.
- A player leaves, with no pause.
- **Two players drop at once.**
  - The other three keep playing, and their actions show as not yet agreed.
  - The quorum stays a strict 2/3, with no kick exception (Q5): at five members q = 4, so an admin's
    kick of the two cannot be decided without them.
  - If the two return within a minute, the lines merge automatically.
  - If not, at one minute the two sides become git-style branches (answer 5). Each re-founds its own
    membership, with a line id, and gets finality back under its own quorum.
  - A side with an admin is kept by its admins. A side with no admin lasts only while its players play (file 18).
  - The branches may be merged later, by choice (M5). This is probe twosilent5-kick.
- **The network splits three and two.**
  - Both sides keep playing.
  - When they reconvene within a minute, the histories merge by the deterministic rules of file 14 (4.4). A deletion
    against an add-on is decided by the order of events.
  - Corrections show only where the rules could not keep both sides' results.
- **Every admin becomes unreachable** in the public world.
  - "Every admin unreachable" is a recorded fact, decided at a cut: no admin entry in the agreed record for the set
    time.
  - The world then enters guarded mode with a visible notice, and a countdown starts (the owner sets it; 30 s by
    default).
  - When the countdown runs out, the world closes with its state saved.
  - A session with no admin at all keeps nothing unless an admin joins before it ends, and every player sees a
    permanent mark saying so.
  - Below quorum there is no cut to decide the fact on, so it is decided on the line that re-founds its membership at
    the one-minute mark [I; WS-gov's specification states it].
- **Thin links.**
  - A player whose link has diverged for more than 2 s merges back with the main line, as in Q3b.
  - A player on a 16 kbit/s link keeps its vote; nobody demotes it.
  - Cuts wait for a quorum, not for that player. Its own view follows by state at cuts, and the others never pause.
- **Late joining.** A late joiner starts from a cut, watches until it has caught up, then acts. It verifies the
  governance it is handed.
- **An admin returns** after playing alone (file 18, 2.7 and 6). Reopening the world
  opens their own version. Another admin has it open, so the client asks to join them and merge. The merge happens
  only if both admins agree; otherwise the rejoin is refused. The returning admin may also choose to stay forked.
- **Admins**: any admin can add or remove any other admin. A removed admin keeps the
  world: having been an admin for any time gives a player the right to keep a saved copy, to reopen and continue
  alone.
- **Relays.** Two players behind strict routers connect through a third member acting as relay; no helper node exists.

**Acceptance:**
- probe-twosilent5-kick and probe-capture-close pass (section 4.2).
- **Merge determinism:** every member computes the same merged history and root from the same entry sets, whatever
  the arrival order. It is a property of the model and of the harness.
- **The one-minute bound.**
  - Unconfirmed play never lasts longer than one minute.
  - At the bound, each line re-founds its membership, and every member knows which line it is on.
  - Memory and replay time stay within what one minute needs at the world's rate: 3,600 frames at the default 60 Hz,
    7,200 at 120 Hz (file 14). The bound is a duration, never a frame count.
  - Control: with the bound raised, the bound test must fail.
- **The full change record.** Every entry since the world's creation is kept, together with signed states at
  intervals. History below a final cut leaves live memory for the world record and peer caches, and is never deleted
  (the user, 19:09Z). The admins keep it; a non-admin's copy is discarded when they leave (file 18). Each stored
  state carries a small summary per player, so long histories draw cheaply in the world line tool (file 19).
- **One origin** (the user, 19:57Z; file 20): every world descends from one origin world, and any two
  worlds can be merged, keeping the history they share. Nothing in the record, the ids or the signatures may assume
  that two worlds are unrelated (section 3.2, S1).
  - The origin is an empty world. Presets branch from it, and creating a world is branching from the origin or a
    preset. The origin's entry is byte-identical across engine versions for ever (pe-seams pins its hash).
  - Merging two unrelated worlds places one beside the other by default, or where the admins choose. The world merged
    into keeps its settings, and the other's world-wide logic stays limited to its own part unless an admin widens it.
  - After two branches merge, both sides' admins are admins.
- **Witnessed order:** a back-dated, unwitnessed action from a lone member never overturns a final action. Its
  control: honouring the unwitnessed stamp must fail the property.
- **No world owner** (file 18): every admin keeps their own version as they play; there are no ownership
  certificates; the old owner rules are gone; D87's version-control merging is kept.
- **Guarded mode:**
  - the countdown starts and stops at cuts, the same on every machine;
  - the risky rights are suspended for the remaining players;
  - the saved state is the state at closing.
- **Thin links,** in the shapes of the old thin-link cells (8-32 kbit/s downlinks, 2-8 players; the cell list moves
  with the harness):
  - the others never pause;
  - the thin player keeps its vote;
  - the thin player's delays and merges are reported.
- **Eight players at 60 Hz and at the top of the supported range, every one acting.** Finality and visibility delays
  are reported as distributions.
- **The user's convergence target on poor links** (answer 8): others see an action within 1 s.
- **The repair ladder:**
  - rungs 3-5 (reload a cell, rejoin, quarantine) each have a test;
  - a background self-check replays a random recent stretch and compares it with the recorded hashes.
- **Fault isolation:**
  - no byte string from one member aborts a replica (property tests);
  - a flooding member's excess entries are refused, and memory stays bounded. Control: with the rate limit removed,
    the memory test must fail.
- **Agent powers** (world-model.md 8.1, "Agent powers"; the coordinator's sizing of 2026-11-11, 18:10Z):
  - harness scenarios: a guest refused hand-less, a granted member grabbing across its range, an agent refused on a
    held and on a locked object, an admin's force-release, and each per-member cap at its limit (claims, refused
    with `TooManyClaims`; the push budget; chunkloaders);
  - WS-world builds it in a pe-world slice after the inputs (slice B), and pe-api reports its refusals. M1 needs only
    the default, under which admins hold the right.
- "Fewer than 0.01% dropped on acceptable connections" is measured, not assumed.

**Size:** about 16-25:
- agreement, 4-6 more;
- transport, 3-4 more;
- the merge engine v2 (split groups) and the one-minute rule, 3-5 [I];
- the world record, 2-3;
- governance as entries, with guarded mode, 2-4;
- the harness, 2-3.

### M4. Regions, under the Open World Orchestrator's loading rule

The user's instruction is to treat the simulation distance as the Open World Orchestrator does.
File 16 maps it onto this engine. Its scale bands are called levels (the user; file 16 says layers,
a name that now belongs to file 22's feature, section 5.3):
- **Levels.** Levels by object size, each twice the one below, are the loading index.
- **Chunks.** Each player loads a box of whole chunks per level, about 125 at most.
- **The player's scale** selects which levels count.
- **Per machine.** Each machine holds its own set.
- **Freezing.** Chunks nobody is near freeze. Their state lives in the world record and in peer caches (Q4); a non-admin's cache lasts only for the session (file 18).
- **Missed time** (file 16, 6.7). When a player returns to a frozen place, the time
  it missed is re-simulated, up to one minute after it froze, on a metered separate thread. The limit is a world
  setting, and one of its values is "no limit". The first machine to return computes it, and the result is agreed
  like any state. The catch-up's interval is fixed at the return and published at an agreed cut, and its result
  doesn't depend on how its work is sliced across workers. Until it is agreed, an arriving player sees the place as
  it froze (section 10.5). A write aimed at a frozen place is kept and applied in its catch-up, under two separate
  limits (the user's answer, section 10.7, point 10).
- **Notice of arrivals.** An arrival comes as an entry in the log of a chunk already loaded, never from a scan.
- **The unit of agreement.** Agreement and simulation run per group of things in contact, across levels, not per
  cell (file 16, C4). The domain id that every entry carries from M1 names that group.
- **Physics origins** (D58, design.md 25.12, settled by the user; carried here at @astra-deliberator's find). Each simulated group runs its physics around an agreed local origin, with Box3D in double
  precision: the fork's default feature, whose positions are `f64` [V, box3d-fork Cargo.toml; math_functions/types.rs
  46]. M1 has one origin per world.
  - The engine's position guard, 10^6 m per axis [V, pe-physics desc.rs:15; pe-replica replica.rs:760], holds
    relative to the group's own origin, so with a suitable origin a group may span up to 2 x 10^6 m along an axis. A
    group's origin is re-centred as the group moves, which D58 makes physics-neutral.
  - When two groups with different origins touch, a fixed rule picks the origin, the same under rollback.
  - Two cases stay distinct (section 10.7): a body that passes its group's guard stops and resets, as world-model.md
    4.3 says; and a merge with no common representable frame is refused before the transfer.
  - Hooks and scripts never see an origin's local coordinates (section 10.2).
  - Why local origins and not one far origin [V, measured for D58, design.md 25.12]: with `f64` positions far from
    the origin, Box3D's `f32` bounding boxes inflate the broad phase, to 2.4 times the step at 10,000 km and 23 times
    at 100,000 km. A region-local origin behaves and costs as at the origin at every distance.

**The user's answers to file 16** (file 16,
sections 6.1-6.6):
- **The distance (C1 = c):** the OWO's ratio is the default, about 64-80 m for person-sized things, and each world
  may change it.
- **The player's scale (C2 = yes):** it selects a window of levels, 4 below to 30 above. It does not stretch the
  reach of ordinary objects; this replaces the literal-ratio reading of.
- **Every object has a nonzero simulation size** (file 16, 6.5). This replaces the level floor:
  - it is one length, always greater than zero, and it decides the object's level;
  - it has no effect on collision or on how the object looks;
  - every object is created with a default size: 1 m times the maker's scale;
  - it is never below the object's real extent, and it may be set larger, up to the world's maximum;
  - a saved object's size is recorded relative to the player who saved it, and it spawns at the same size relative
    to the player who spawns it;
  - the size follows the object when it is scaled;
  - parts take the level of the whole assembly.
- **Simulating and watching are a spectrum, not two states** (file 16, 6.6, which replaces the switch
  of 6.2 and 6.4): "You simulate everything you have loaded. Things you have not loaded can still act on it, and
  those actions are sent to you."
  - **Producers:** the machines that hold both ends of an influence record its effect as an entry: an impulse at a
    frame, or a field set at a frame. For a script that reads something elsewhere, the entry carries the values read.
  - **Consumers:** a machine that lacks the source applies the entry at its frame, like a late remote input. A machine
    that holds both ends ignores it.
  - **What counts as an influence** (file 16, 6.4): contact, a script elsewhere writing, a script
    reading elsewhere, a joint across levels. Links are recorded at run time by the machines that hold both ends.
  - **Recognition:** each linked group carries its lowest level in the shared state, so a machine knows entries are
    owed to it.
  - **The check:** the holders' agreed state at each cut. A machine whose own result differs takes the agreed state.
  - **State instead of entries:** the holders send the object's state when that is smaller than the entries. It is
    an economy, not a mode.
  - **No fixed delay:** the display layer shows an object slightly in the past only when its corrections are
    frequent, by measurement.
  - **Things nobody has loaded** do not run and influence nothing.

**Agents within their owning user's range** (the user; @item:primordial-engine/agent-actions-within-the-owning-user-s-simulatio):
- **The bound.** An agent may act at any speed and distance, moving at once and grabbing objects of any size, as long
  as the target lies within its owning user's simulation range. An agent's entries are signed by its user's member,
  and pe-world can't tell the two apart, so the bound is the member's. It binds every member's inputs and edits,
  admins' included: any exemption would widen agents beyond the user's ruling (@coordinator-opus's decision, with @fable-reviewer).
  - Before M4 every machine simulates the whole world, so the bound always holds.
  - With regions it is a check. pe-world refuses, on every machine, a transaction with any target outside its
    member's range, whole, with a reason that names the range. pe-api's dry run gives the same refusal before
    anything is submitted (WS-world, WS-api).
  - **Agreed state only.** The range comes from the member's position as its entries set it, the range setting and
    the approved chunkloaders, so every member reaches the same verdict at the applying frame.
  - **The centre** is the member's avatar root (world-model.md 3.5: a `World` object made at admission, the parent of
    its hands), and it follows the member wherever the member moves, teleports included. A member with no body,
    such as a desktop viewer or an agent-only host, is centred wherever its avatar root stands, which is where
    admission placed it until it moves [I].
  - **The protection is the agent-powers right, not the bound** (@coordinator-opus's decision, with
    @fable-reviewer). An agent's locomotion input is just a locomotion input, so the bound can't keep an agent from
    moving its user next to a target. The bound is about where a machine simulates, and loading a place and
    appearing there is consistent with it.
    - The agent interface (pe-api, MCP) offers no "move my user" action (locomotion, a teleport, or a bodiless
      member's view position) unless the owning user switches it on locally. It is a client setting, off by
      default, and nothing in the world depends on it.
    - A world that wants no teleporting, or a speed limit, gets it by limiting avatars: a player's locomotion is
      its avatar's controller, and a world that provides locomotion provides a set of avatars (
      section 10). It isn't tied to agent powers.
  - **Governance acts are not bound:** removing a member, changing rights and the like, so an admin can stop a
    griefer without travelling.
  - **A claim whose object leaves its holder's range is dropped.**
  - **The admin UI** offers "go to this object" and "load this region" from the record and from the world line tool.
- **Chunkloaders.** An agent may set up a chunkloader that keeps a region loaded with nobody near it, only with its
  owning user's approval and within its member's cap (`max_chunkloaders`: none without agent powers, a small
  default with them). Approval by the owning user bounds nothing towards the others, so the cap is the admins'
  (@fable-reviewer). A teleport takes the user's range with it (WS-regions).

**Before anyone builds on the spectrum:** WS-state measures how closely a replayed contact impulse reproduces the
holders' result (the coordinator's ruling, 19:36Z).

**First, the evidence** (file 11, section 6):
- a two-dimensional protocol simulator with real player movement, run at the default ratio and at 1 km;
- a measurement, with a person's hands, of two things of nearly equal size in adjacent levels;
- the replayed-impulse measurement above.

**Demo:**
- The world is several kilometres across.
- Two players far apart simulate disjoint sets of chunks.
- A ball thrown out of everyone's range freezes when nobody has it loaded. When a player returns, the minute it
  missed is re-simulated, so it has landed.
- Player B carries a ball back into A's range, and A learns of it from an arrival entry.
- A player walking into an area takes its state from those already there.
- Large objects simulate and draw from farther away than small ones.
- A far player has a ship loaded but not the crates on its deck. The far player simulates the ship, and the crates'
  contact arrives as influence entries. When the far player pushes the ship, it responds at once.
- A small control box out of a far player's range steers a large gate; the box's writes reach the far player as
  entries.
- An invisible script holder has the default simulation size and is simulated by every ordinary player in range.
- An agent grabs a ball at the far edge of its user's range at once, and its grab of a ball just outside that range
  is refused. A chunkloader, once its user approves it, keeps a distant workshop running with nobody near it.

**Acceptance:**
- **No polling:** counters show zero scans, and a player far from everything sends nothing about it.
- **Hand-overs:** an object moving between contact groups is handed over at a cut.
- **Coordinates** go past the 64-bit range without saturating (user ruling).
- **Physics origins (D58):** two groups more than 10^6 m from the world's first physics origin collide, are handed
  over and replay, with equal roots on every replica. The rule for which origin wins is tested under rollback, and a
  body passing its group's guard and a merge with no common representable frame are tested apart.
- **The ratio** is a world setting; the tests pass at the default and at 1 km.
- **Influences:**
  - each one arrives as an entry and is applied at its frame;
  - a machine that holds both ends ignores it;
  - every root stays equal, and switching between entries and state changes nothing in the result.
- **Sizes:** every object has a nonzero simulation size, an object created without one gets the default, the size
  follows scaling, and parts take the level of the whole.
- **Missed time:** a frozen place re-simulated on return gives the same state on every machine, within the world's
  limit, without stalling a frame.
- **Agents' range:**
  - a transaction with any target outside its member's range is refused whole, on every machine and by pe-api's dry
    run, with a reason naming the range; one inside it, at any distance, is applied;
  - an admin's edit is bound the same way, and a governance act is not;
  - a claim whose object leaves its holder's range is dropped;
  - a chunkloader works only after its user's approval, and a member past its cap is refused.
- **A cost budget per machine,** measured at the default ratio and at 1 km.

**Size:** 4-6 for the skeleton and the evidence, then 10-16 (file 11).

### M5. The platform

Each track writes its short specification before its code.
- **Saves, backups and merges of world copies,** derived from the world model and the world record. A save is a
  signed, named root, kept by the world's admins (file 18). A world with one admin lives on one machine, so a backup
  under the admin's control (a second machine of theirs, or an export) must be easy.
- **Re-merging later, by choice.** Two branches that diverged more than a minute ago can be merged at any later time
  (19:09Z), with the full record and the same rules (answers 6 and 7; file 14, 8.2):
  - an admin of each branch consents, after a preview computed in a copy;
  - the exact merge is the default;
  - a fast merge ("the later change wins, object by object") is an option, suggested for long histories.
- **Several worlds and portals.** Carrying between worlds is copy then remove (Q7).
- **People:** identities, invites and live vouching; bans, and perma-bans saved with the world by its admins.
  Received avatars and objects get simple Resonite-style protections (V1).
- **Player voice.** No design exists yet; it meets the Rust ruling at the codec.
- **Avatars:** standard formats first (VRM, glTF), then Resonite import as far as the licence research allows.
- **Engine releases and updates.** No design exists yet. Before 1.0 no old engine version, or subset of one, is kept to
  replay old history: "there's no need to save earlier engine versions to retain old replay ability until we hit 1.0.
  all replays of worlds are considered unstable and potentially unrecoverable before then" (the user, 2026-11-29
  11:42Z). That defers the 11-27 ruling on keeping the minimum old-version subset to 1.0 onward. Before 1.0 a saved
  world opens from its saved state, and its log is only sure to replay on the build that wrote it [I].
- **The world line tool** (file 19; @item:primordial-engine/world-line-visualization-tool-braided-glowing-li):
  any admin can take it out in the world. It draws each player's recorded actions as braided, glowing lines
  travelling one way; a player who diverges leaves the braid, darker and dimmer the further they go. It reads the
  world record and the per-player summaries kept from M3.
- **Merging any two worlds** (19:57Z; file 20): all worlds descend from one origin, so any two can be merged, keeping
  their shared history. The later-merge track handles it with the same rules, with file 20's placement (beside by
  default, or where the admins choose), the settings of the world merged into, and logic limited to its own part.
- **The interface:** the UI layer with the Gnosarium look as a skin, the tour, and agent panels.
  - The first-party agent loop runs on an API key, because providers allow subscriptions only through their own
    binaries (file 11, 3.7).
  - Subscription users go through the optional adapters.
  - Guests may use a subscription login, with a plain warning (A1), and Google models are allowed with a warning (A2).
  - The business model is parked (B1).

**Size:** 25-40 (file 11).

### Checkpoints and review

- **Two user checkpoints** (the user's answer to U2):
  - after M1, the slice;
  - after M3, which completes the re-founding: everything the old engine did, rebuilt on the new base, plus the slice
    and authoring.
- **@fable-reviewer reviews each milestone's work as it lands,** but never anything it wrote itself (the liaison's
  rule). It wrote the designs in files 14-17, so other reviewers take the parts built from them:
  - WS-diverge's specification and code: @design-reviewer, with @shader-reviewer as its second reviewer;
  - the parts of the others built from files 14-17: @design-reviewer.
- **Every landing is reviewed** by a second agent before it reaches main, as now.

## 2. What is kept, rewritten and archived

Line counts are of `.rs` files at 757219f [V].

### 2.1 Kept: the determinism base

| Path | Lines | What happens to it |
|---|---|---|
| `crates/box3d-fork` | 102,929 | **Kept.** WS-state adds incremental world images (file 11, 3.1). Excluded from the format and lint gates |
| `crates/pe-core` | 1,636 | **Kept.** WS-world widens object ids to 128 bits and makes a world's id the hash of its signed genesis (M1). WS-world also owns the script-facing position types: `Pos`, the typed offsets and `ORIGIN`, built on `WorldPos` (file 17; used from M2). The cell index promotes past 64 bits (the format in M1, the rest in M4) |
| `crates/pe-physics` | 3,422 | **Kept.** WS-state moves the physics bench in from `archive/spikes/physics`, runs the floating-point guard on the simulation thread, and wires one shared worker pool (D2). Its test records move from `spikes/out/vdw` into the crate |
| `crates/pe-sim` | 2,870 | **Kept and evolved** (about 500 lines of internals, file 04 A6). It gains: block copy-on-write with dirty bits and cached hashes; blob-backed variable-length fields; several components of one type per object; a persistence class; a registry versioned by frame |

### 2.2 Kept in part: ported into new crates, behind the seams

M0 moves pe-session (17,016 lines) to `archive/`. The parts below are ported from there; the rest stays archived.

| From pe-session | Lines | Ported to | Changed on the way |
|---|---|---|---|
| `sign.rs` | 456 | pe-log | Unchanged in substance. Every hash is 256 bits, and the signed bytes bind the world id |
| `session/entry.rs` | 924 | pe-log (the envelope), pe-world (edit and input payloads), pe-agree (protocol entries) | Payloads are typed per entry class. The governance, transfer and view-change payloads are not ported |
| `session/log.rs`: the chains and the order | about 700 of 1,037 | pe-log | An entry past a gap in its author's chain is a prediction only. It never becomes final until the chain validates in order: the d1 fix, by construction. The confirmation code (about 300 lines) is not ported |
| `session/sim.rs` | 823 | pe-replica | It builds bodies from world-model components, not three fixed scenes. Incremental images and background re-simulation come later |
| `session/fetch.rs` | 189 | pe-log | Unchanged in substance |
| `session/transfer.rs` | 431 | pe-agree, pe-world | Joining starts from a final cut; state is fetched as a subtree by hash |
| `session/replay.rs` | 183 | pe-harness | The offline replay behind the "live equals replay" property |
| `session/store.rs` | 204 | pe-world | Claims and cooldowns become world-model tables |
| `session/seam.rs` | 204 | pe-seams | An input to the new seams, not a port |

**Not ported:**
- `session/membership.rs` (2,620 lines), the view change and the governance rules. The rules carry over as requirements
  of governance as entries.
- `session/evict.rs` (317) and `session/check.rs` (36). The hash tree replaces the check.
- `session/mod.rs` (994), the 110-field `WorldSim`.
- `peer.rs` (1,208), rewritten in pe-agree.
- `session/indicators.rs` (341).
- `ownership.rs` and `ownership/` (4,050).
- `provenance.rs` (496).
- `session/r14.rs` (202).
- `lib.rs` (480).

**The other crates ported in part:**

| Path | Lines | What happens to it |
|---|---|---|
| `crates/pe-session-harness`, `tools/session-sim` | 7,868 + 6,509 | Moved to `archive/`. WS-harness ports into pe-harness the in-process network model, the scenario format, randsched and the scenarios that still mean something. Properties replace the golden-log comparison (`regress.rs`) |
| `crates/pe-mcp` | 4,059 | Moved to `archive/`. WS-api re-creates pe-mcp from its transports, tokens and error envelope (about 930 lines survive, file 06), with a new backend on pe-api and no dependency on any harness |

### 2.3 Rewritten

| Path | Lines | What happens to it |
|---|---|---|
| `crates/pe-app` | 2,976 | Moved to `archive/`. WS-app writes a new application crate under the same name. Clock sync keeps the fault-tolerant midpoint, drops the frequency loop, converges before frame 0, steers gradually (file 14, 4.2), and moves to pe-net. QUIC replaces `wire.rs` |
| `docs/design.md` and the protocol, region and MCP documents | 9,599 + others | Moved to `docs/archive/`. In their place: a short specification per subsystem in `docs/spec/`, one-page decision records in `docs/decisions/`, and the user's requirements in the user's own words in `docs/requirements.md` (file 09, A13) |

### 2.4 Archived

The archive point is a tag, `archive/v0-prototype`, on main just before WS-archive's landing: 757219f, if nothing lands
first. Everything archived stays readable at the tag.

| Path | Lines or files | How it is archived |
|---|---|---|
| `spikes/sim-core`, `spikes/session-sim` | 27,432 | Removed. Part B is not ported |
| `spikes/p2p`, `wasm-hotswap`, `ballpit-viz`, `physics-in-wasm` | 2,662 | Removed, because each depends on `spikes/sim-core` [V]. ballpit-viz's wgpu code and wasm-hotswap stay readable at the tag, for WS-render and WS-logic |
| `crates/pe-session`, `crates/pe-session-harness`, `tools/session-sim`, `crates/pe-mcp`, `crates/pe-app`, `spikes/physics` | 40,134 | Moved to `archive/`, outside the workspace and the gate, so their owners can port from them; `spikes/physics` is there for WS-state's port of the physics bench. Deleted at M3 |
| `spikes/out` | 2,333 files, 34 MB | Removed, except the records that kept tests read: `spikes/out/vdw` moves to `crates/pe-physics/tests/records/` [V: pe-physics's tests read it] |
| `scripts/` | — | Removed: the session, r18, thin-link, p2p, ballpit, chunks and regress scripts. Moved to `archive/scripts/`: the determinism-matrix, par-bench, rebless and guest-build scripts, which drive the archived physics bench; they come back with WS-state's port. Kept: `audit_native.py`, the `publish_*` scripts, the P2-1 and P2-2 test scripts, and the wasm and iteration-benchmark scripts |
| `spikes/chunks`, `wasm-guests`, `iter-bench`, `stack-audit` | — | Kept as references outside the workspace, as now (file 11, section 5) |
| The documents on the kept base: `vdw-simulation`, `parallel-physics`, `d58-double-precision`, `p2-1-core-sim`, `p2-2-physics`, `p2-6-p2-7-matrix`, `iteration-benchmark` | — | Kept in `docs/` |

After the archive, the workspace holds:
- the four kept crates;
- the skeletons of the new M1 crates: pe-seams, pe-world, pe-log, pe-agree, pe-replica, pe-net, pe-api, pe-mcp,
  pe-render, pe-xr, pe-diverge, pe-logic, pe-sdk, pe-app and pe-harness;
- the model, `models/cuts`.

No old protocol code is built or gated in it.

## 3. Workstreams

### 3.1 Who owns what

Only a path's owner edits it.

| Workstream | Owner | Owns these paths | Its M1 deliverable | Later |
|---|---|---|---|---|
| WS-seams | @engine-architect | `crates/pe-seams`; the root `Cargo.toml`; `docs/spec/00-overview.md`; the index of `docs/decisions/`; `docs/requirements.md` | Seams v0 (M0); a review of every seam change | New seam versions |
| WS-archive | @engine-architect | Its one landing in M0 (section 2.4) | The archive | Deletes `archive/` at M3 |
| WS-ci | @provenance-eng | `scripts/gate.sh`, `scripts/audit_native.py`, the secret scan, `.github/workflows/` | The gate (M0) | The tier-2 jobs each milestone adds; triage of red tier-2 runs (C7) |
| WS-model | @world-chunks | `models/cuts/` | Model v0 (M0); v1 with join and leave (M1) | v2: the merge against finality (M2, before merge v1); v3: quorum loss, the one-minute bound, membership re-founded per line, split groups (M3); per-group agreement across levels (M4) |
| WS-agree | @world-chunks, after WS-model v0 | `crates/pe-log`, `crates/pe-agree`, `docs/spec/agreement.md` | Cuts at fixed membership; admitting by entry; leave; join from a cut; holding votes until a build is ready | Quorum loss with unconfirmed play, the one-minute bound and its line ids; the protocol side of member relays (M3). It calls the merge; it does not own it |
| WS-world | @world-model | `crates/pe-world`, `crates/pe-sim`, `crates/pe-core`, `docs/spec/world-model.md` | The object tree, components and blobs; the hash tree over everything that matters (fields, governance, claims, logic state, module versions); edit entries with their three conflict rules; governance validity, until WS-gov exists; 128-bit ids; the coordinate format; every object's simulation size | `Pos`, the typed offsets and `ORIGIN` (M2); the world record, keeping every entry from creation (M3); saves (M5) |
| WS-state | @vdw-physics | `crates/pe-replica`, `crates/pe-physics`, `crates/box3d-fork`, `docs/spec/replica.md` | The rollback loop over world-model bodies, with per-group save, restore and step; replay from the last agreed cut (repair rung 1) | Incremental images, background re-simulation, the worker pool, skipping unchanged systems and islands (M2); the replayed-impulse measurement (before M4); a history-free physics state (later) |
| WS-net | @shader-lang | `crates/pe-net`, `docs/spec/transport.md` | Direct QUIC connections from an invite; datagrams and streams; the rate budget v0; the clock with gradual steering; the version and self-test comparison at connection | Member relays and hole punching; the helper-node protocol (M3) |
| WS-logic | @iter-bench | `crates/pe-logic`, `crates/pe-sdk`, `docs/spec/logic.md` | Cranelift with metering injected into the module; a first kind of system over the store; code commits with an agreed frame; activation inside the window | Forks and `code.test`, the per-player mode; the SDK re-exports WS-world's position types (M2) |
| WS-api | @api-eng | `crates/pe-api`, `crates/pe-mcp`, `docs/spec/api.md` | WorldApi (schema, query, apply, watch, history); the MCP tools; `view.capture`; `code.check` and commit | `fork.*` and `code.test` (M2) |
| WS-render | @ballpit-viz | `crates/pe-render`, `docs/spec/render.md` | The window; the scene renderer, drawing from published snapshots; the display layer (file 14, 4.1); the desktop hand; offscreen capture; the GPU context and view interface that pe-xr uses | The UI lab (after M1); the UI layer and skin (M5) |
| WS-xr | @xr-eng | `crates/pe-xr`, `docs/spec/xr.md` | The OpenXR session, stereo through pe-render, tracked hands into hand entries, frame pacing at the headset's display rate, apart from the simulation rate | Tracking for avatars (M5) |
| WS-app | @engine-architect, after WS-seams | `crates/pe-app` | The application: threads, wiring, invites, configuration, the demo script | The launcher (M5) |
| WS-harness | @harness-eng | `crates/pe-harness`, with its scenarios and the probes | The network model, the scenario runner, the properties, the three probes, randsched | Long runs and distributions (M3) |
| WS-diverge | @diverge-eng | `crates/pe-diverge` and its tests; `docs/spec/divergence.md` | The repair ladder's rungs 1 and 2; the fault bundle; the counters; the display layer's requirements, handed to WS-render | The merge function, a pure function it alone owns: v1 at main's final frontier (M2) and v2 for split groups (M3). Rungs 3-5, and the background self-check (M3) |
| WS-gov (M3) | to be staffed | `crates/pe-gov`, `docs/spec/governance.md` | — | M3: guarded mode; admins as co-owners, with no ownership certificates (file 18); moderator roles made by hand; an admin's agent holding that admin's permissions. It takes governance validity over from WS-world |
| WS-regions (M4) | to be staffed | `crates/pe-regions`, `docs/spec/regions.md`, the region simulator | — | M4 |

Rules:
- **A change to someone else's path** goes through its owner: ask, or propose a patch that the owner lands.
- **Manifests.** WS-seams creates every M1 crate's skeleton in M0, so nobody else edits the root `Cargo.toml`. Each
  crate's dependencies go in its own manifest.
- **Cargo.lock.** A conflict there is resolved by taking main's lock file and re-running a build on the branch.
- **Tests live in the crate they test.** Other crates use pe-harness as a library for their own tests.
- **Mutations live behind a `mutants` feature** in the crate whose rule they switch off. They are built only into the
  harness's mutation tests and never into production state; the old engine's fix switches were the mistake.
- **Builds.** Each agent works in its own worktree with its own target directory (team rule of 2026-11-01), and runs
  builds through `heavy.sh`.
- **`archive/` is read-only** for everyone.

### 3.2 The seams

Six seams in `pe-seams` let every workstream code against them from the first week, with mocks for any side that is
not built yet. Appendix A sketches them. WS-seams fixes v0 in M0, from the owners' proposals in their specifications.

| Seam | Between | What crosses it |
|---|---|---|
| S1 Entries | everyone | The signed envelope: author key, chain id (one chain per member per world for its life; a restart takes a new nonce), sequence number, the previous entry's hash, domain id, frame stamp, class (input, edit, governance or protocol), typed payload, signature. The signed bytes bind the line id: a world is a line in the tree of versions that descends from the one origin, and an entry is signed over the line it was made on, so it cannot be replayed into an unrelated world. A merge keeps both branches' entries with their own bindings (pe-seams v0; world-model.md 2.3). On the wire (codec v1, WS-agree with WS-net), an entry drops the chain fields its receiver knows, which rebuilds the signing bytes to verify, and above 60 Hz one input entry carries two frames' samples, so a member sends at most 60 input entries a second (the coordinator). Hashes are 256 bits and object ids 128 bits. The domain id is there from the start, so the regions work needs no format change: one domain per world until M4, then one per group of things in contact (file 16, C4) |
| S2 Replica | pe-agree and pe-replica, pe-world, pe-diverge | Step a frame with its ordered entries; save, restore and step per group; the root hash; each entry's outcome (applied, or refused with a reason) and any permission check at a frame; a subtree-hash exchange, node hashes by path, through which repair and merging find what differs. The trait is object-safe, so the harness can wrap it |
| S3 Agreement | pe-agree and pe-app, pe-harness, pe-diverge | Submit a local entry; receive a message; tick on local monotonic time, with the frame from pe-net's sans-IO clock. What to simulate now. The newest final cut, which carries a line id. A hold on votes until a build is ready (Q3). Events, and one trace vocabulary shared with the model: proposals, votes and final cuts; voided and refused entries with reasons; equivocations; joins and leaves; quorum lost; unconfirmed time; diverged; merged; and "paused", which must never fire. pe-agree calls the merge function; it does not own it |
| S4 Transport | pe-net and pe-agree, through pe-app | Send by class (protocol, action, pose, repair, bulk), in that priority; receive; statistics per link. A pose that cannot be sent is superseded, never queued |
| S5 Frame view | pe-replica and pe-render, pe-xr, pe-api | A read-only view published once per frame: objects, simulated and drawn poses, appearance, flags for the local player's own hands and what they hold, the local rig transform, the events that trigger one-shot effects, and the frame's time on the shared time base. It also carries hand inputs, in the player's rig frame, from pe-xr and the desktop hand. Positions cross it only as exact places or offsets from the camera, never as raw absolute numbers. No GPU types: the GPU interface between pe-render and pe-xr lives in pe-render |
| S6 WorldApi | pe-api and pe-mcp, pe-app, and later the inspector and editor | Query, apply (a transaction, live or dry-run, later in a fork), watch with a cursor, and history, with fork and check from M2. Handlers read published snapshots and queue their transactions, so they never block the simulation (file 06, A1) |

- **Agreement and transport separate.** pe-agree knows the payload classes but nothing of what they mean, and the
  replica never decides finality.
- **One owner for the merge.** The merge is one pure function in pe-diverge, owned by WS-diverge and modelled by
  WS-model. pe-agree calls it, and pe-replica runs the replays it asks for.
- **Sans-IO.** pe-agree, pe-diverge and pe-net's protocol logic take time and messages as inputs and return outputs,
  so the harness can drive them deterministically, with no sockets, clocks or unseeded randomness [I; quinn-proto is
  built this way].
- **No panics on a peer's input.** A bad message is an error and an event naming its author, never a panic.
- **Threads** are for WS-app to decide with WS-state, WS-render and WS-xr:
  - the simulation thread owns the replica and the agreement;
  - the render thread reads the published frame view;
  - a network thread runs QUIC;
  - MCP handlers run on their own threads, reading snapshots;
  - deep replays and merges run on a worker, on a second copy that is swapped in (file 14, 4.2).

### 3.3 Order of work

```
M0  WS-archive lands first (days 1-3)
    WS-seams v0 ──────────────┐           WS-ci: the gate (independent)
    WS-model v0               │           feasibility: QUIC, OpenXR + wgpu, wgpu window, Cranelift
                              ▼
M1  WS-world ──► WS-api ───────────────────────┐
       │   ├───► WS-render (display layer) ──► WS-xr ──┤
       │   └───► WS-logic (Cranelift, activation) ─────┤
       └───────► WS-state ─────────────────────┤
    WS-model ──► WS-agree ─────────────────────┼──► WS-app: integration ──► two-machine run
    WS-net ────────────────────────────────────┤
    WS-diverge: rungs 1-2, fault bundle ───────┤
    WS-harness: probes, properties ────────────┘
M2  WS-model v2 (the merge against finality) ──► WS-diverge: merge v1
    WS-logic: forks, code.test, per-player mode;  WS-world: Pos, offsets, ORIGIN
    WS-state: incremental images, background replay;  WS-render: the UI lab
M3  WS-agree + WS-model v3 + WS-diverge (quorum loss, the one-minute bound, split groups);
    WS-world (the world record); WS-gov (guarded mode); WS-net (relays)
M4  WS-state: the replayed-impulse measurement; WS-regions (the simulator first)
M5  the platform tracks
```

- **Week 1:** every M1 workstream can start against `pe-seams` and mocks. An arrow marks where real code replaces a
  mock.
- **The likely critical path [I]:**
  - VR with rendering and the display layer, the longest single track;
  - the agreement core, which follows its model.
- **WS-agree's start.** @world-chunks writes model v0 first. pe-agree then ports pe-log's chains at once, while the cut
  rules follow the checked model. So the code follows a checked model, not the other way round.
- **The merge engine** is modelled (v2) before it is built, in M2. It is the same engine for:
  - a machine back from a long compile;
  - a machine back from a bad link;
  - split groups reconvening (file 14, 4.4).

### 3.4 Staffing (the coordinator's assignments, 19:29Z)

- **The builders:**
  - WS-seams, WS-archive and then WS-app: @engine-architect;
  - WS-model, then WS-agree: @world-chunks;
  - WS-net: @shader-lang;
  - WS-render: @ballpit-viz;
  - WS-state: @vdw-physics;
  - WS-ci: @provenance-eng;
  - WS-logic: @iter-bench;
  - WS-api: @api-eng;
  - WS-world: @world-model;
  - WS-xr: @xr-eng;
  - WS-harness: @harness-eng;
  - WS-diverge: @diverge-eng.
- **WS-gov and WS-regions** are staffed when M3 and M4 come.
- **Reviewers:**
  - the model, agreement and WS-diverge: @design-reviewer, with @shader-reviewer as WS-diverge's second reviewer;
  - the other workstreams: @chunks-reviewer and @shader-reviewer;
  - each milestone's work as it lands: @fable-reviewer.
- **Build slots will bound throughput.** Twelve agents share `heavy.sh`'s two slots.
  - Iterate with `cargo check -p <crate>`.
  - Tier 1 of the gate covers only the crates a landing touches.
  - Branch builds may use hosted runners (the coordinator's ruling, 20:05Z).
- **Windows and the headset need a signed-in session.** Place WS-render and WS-xr in one (Session 0 has no desktop);
  their headless tests render offscreen.

## 4. Test strategy

### 4.1 Principles

1. **Properties instead of blessed logs** (file 09, A11). Every scenario checks:
   - all honest replicas have equal roots at every final cut;
   - a live replica equals an offline replay of the final log;
   - no final frame is ever undone;
   - once faults stop, progress resumes within a stated bound;
   - no input from any member aborts a replica: bad data is refused with a reason, and its author is reported;
   - live memory stays bounded over long sessions, while the full change record is kept;
   - the user's convergence targets: others see an action within 0.25 s on good links and 1 s on poor ones, and no
     correction larger than a hand's width is shown in view without a cue (answer 8).
2. **The model before the code.**
   - The agreed-cut rules, and then the merge rules, are written as an executable model and checked exhaustively at
     small sizes before pe-agree and pe-diverge depend on them (file 11, 3.3 and 3.9).
   - The model then checks the code: pe-agree's event traces from random schedules are replayed through the model's
     transition rules, in the trace vocabulary they share, and any step the model forbids fails the test.
3. **A control that bites, for every safety rule:** a mutation that turns the rule off, which the checker or a test
   must catch. A rule whose control passes is not tested.
4. **What the user feels is tested too.** The display layer's error and correction counters are measured in every
   network scenario.
5. **Determinism across platforms** on hosted runners, after every landing (tier 2).
6. **Measurements are distributions** over at least 20 seeds and 5 delays, with every player acting, with loss-only
   congestion, and at two simulation rates: the default 60 Hz and the top of the supported range (file 01, A7).
7. **One implementation.** No spike re-implements the protocol (file 09, A12).

### 4.2 The review's probes become tests

| Probe | What it showed on the old code | The test of the new code | Where |
|---|---|---|---|
| probe-d1 (`appendix/evidence/probe-d1-unlinked_confirm.rs`) | A member withholds chain entry k+1, then sends k+2, back-dated to frame 97 (at or before its own declared horizon), past the hole. Honest member V confirms frame 100 with that entry in effect, and aborts when the hole fills: "would roll back to frame 97, below its confirmed frame 100" [V file 01, `probe-d1.log`] | The same schedule against pe-agree, at three members. V may simulate k+2 as a prediction. No honest member votes for a cut that includes it until k+1 is held and the chain validates in order. Once k+1 arrives, every member judges k+2 void by the same rule. No final frame rolls back, nothing aborts, and every replica ends equal to the others and to the replay. Also the joiner variant: a pending joiner at admission (`membership.rs:2294-2297` in the old code) | A pe-harness test; the model's validity property; the mutation "vote without chain validation", which must give a counterexample |
| probe-capture-close (`probe-capture-close.toml`) | In a default session where everyone is an admin, member 4 defines a role with no permissions, gives it to members 1-3, and goes silent. The session is left with no admin and closes for everyone [V file 07, `probe-g3-capture-close.log`] | **Public template:** member 4 joined without admin rights, so its DefineRole and SetRole are refused ("no permission"). The roles are unchanged, the three carry on, and all replicas are equal. **All-admin variant** (every member made an admin): no admin is reachable, so the ruled path for that case follows. In a public world it is guarded mode, the owner's countdown, then closing with the state saved, and the owner can restore the roles. For a private world, WS-gov's specification states whether the same applies or the session closes with its last admin, as has it. Whether demoting every other admin needs a guard of its own is WS-gov's proposal, as @item:primordial-engine/governance-defaults-strangers-start-without-admi asks. It goes to the user if it changes a ruling | A pe-harness test, written in M0 and failing until M3 |
| probe-twosilent5-kick (`probe-twosilent5-kick.toml`) | Five members; two go silent at 3 s; admin 1 kicks both at 6 s. No decision: 616 paused frames at 15 s [V file 07, `probe-h1-twosilent5-kick.log`] | **The three are never frozen:** zero paused frames, and their actions are marked unconfirmed. The kick is an ordinary entry under the strict 2/3 quorum (q = 4 at n = 5; Q5, no exception), so it stays undecided without the two. **If the two return within a minute,** the lines merge automatically. **If not,** at one minute each side re-founds its membership as its own line; the three's line gets finality back under its own quorum, and both lines can be re-merged later. **Controls:** stopping play below quorum must bring back the paused frames, and a merge that drops one side's actions must fail the merge property | A pe-harness test; model properties and their mutations |

### 4.3 Other defects the review verified, as tests of the new code

| Defect | Test |
|---|---|
| No leave entry: every exit pauses everyone for about 1.5 s, and a two-player session stalls for good (file 07, H2; file 01, defect 7) | A member that quits authors a leave, and the others drop it at the next cut with zero paused frames. In a pair, the survivor never stops. Control: with the leave ignored, paused frames must return |
| Invariant checks abort the process (file 01, defect 5) | Property tests feed arbitrary bytes and entries from one member. No replica panics, and the member is reported |
| The log is never pruned (file 01, defect 6) | A two-hour session with eight members: live memory stays bounded, and entries below the last final cut move to the world record (never deleted, the user's instruction of 19:09Z) |
| Nothing bounds one member's entries (file 01, defect 8) | A flooding member's entries beyond its rate are refused, and memory stays bounded. Control: with the rate limit removed, the memory test must fail |
| 64-bit hashes where votes sign (file 01, medium) | By type: `pe-seams` has only 256-bit hashes |
| Governance sits outside the hashed state, so a joiner cannot verify it (file 07, H3; file 14, F5) | A lying member hands a joiner a wrong ban list; the joiner catches it against the cut's root |
| A sync-check mismatch is only logged (file 01; file 04, defect 4) | A divergence is injected in one object on one replica. The hash tree finds that object, and repair rungs 1 and 2 restore equality (M1). Rungs 3-5 follow in M3 |
| The congestion controller read an oracle (file 01, defect 10) | Network scenarios run through pe-net's real congestion path; the harness reports only what a real endpoint can observe |
| The world cannot be edited (file 04, defect 1) | M1's edit tests |
| Different engine versions or a faulty physics build in one session (file 14, F1 and F6) | The connection guard refuses the join, with the reason (M1) |
| "Every peer compiles" sat on everyone's critical path (file 03, defect 2) | Activation after each machine's own compile: nobody waits (M1) |

### 4.4 The model of agreed cuts, and of merging

The mechanism, from file 11 (3.3):
- On a fixed cadence (a duration, a world setting, turned into frames at the world's rate), the next member in a
  seeded rotation proposes a cut: a frame and, for each author, the last entry
  included.
- Members vote with one hash in their next acknowledgement, and the quorum makes the cut final.
- Entries inside a final cut are final. An entry stamped before the cut and not in it is void for everyone.
- The cut carries the state hash, so it is also a checkpoint, and it carries a line id.

**The quorum, "2/3 strict"** (the coordinator's ruling, 20:05Z, carrying D80 option (b) over as it was implemented):
- t = floor((n − 1) / 3) members tolerated as unproven-faulty, and q = floor((n + t) / 2) + 1 votes make a cut final.
- So q is 2 at n = 2 and 3; 3 at n = 4; 4 at n = 5 and 6; 5 at n = 7.

**The fault model per size:**
- Byzantine members are modelled only at four members or more.
- At three members, the model checks crashes and author faults: withholding and back-dating.

**A slow member keeps its vote** (no demotion for slow links stands). Cuts wait for a quorum, not for that member, and
"follows by state" describes its own view only.

**A machine still building a code change** holds its votes on cuts at or past the change's agreed frame until its build
is ready (Q3; the coordinator's ruling, 20:22Z).

**Below quorum:**
- Play continues unconfirmed.
- At one minute, each line re-founds its own membership, takes a new line id, and both lines know which they are.
- Lines that meet again within the minute merge.

**The merge against finality** (the coordinator's ruling, 20:05Z, its reading of Q3b and the 18:58Z instruction,
passed to the liaison so that the user can correct it):
- It is a three-way merge at main's final frontier. The base is the state the returning machine diverged from, "theirs"
  is the returning machine's replay under the new rules, and "ours" is main's final state.
- The deterministic rules of file 14 (4.4) resolve conflicts: one order by frame stamp with ties broken by the
  author's key, then the engine's ordinary rules.
- **Witnessed order** (the user confirmed it; file 14, 9.1): an action that another member
  acknowledged within the normal bound of its stamp keeps its stamp; an unwitnessed action cannot overturn something
  already final. The known residual: in a split of one against one, neither side has a witness, so a lone cheater
  can back-date by up to the one-minute limit.
- **A component attached to an object deleted first** is refused, with a notice to its author (file 14, 9.2).
- No final frame is ever undone.
- Model v2 checks these rules before merge v1 is built.

**The tool:** Stateright, a model checker written in Rust (C3). Its tier-1 profile is time-bounded (C3's condition).

**Scope, by version:**
- **v0 (M0):** fixed membership of three and four members, with the fault model above. Messages are delayed,
  reordered, lost or duplicated, a few cuts deep.
- **v1 (M1):** admitting by entry, leave, join from a cut, and the vote hold during a build.
- **v2 (M2):** one branch merging with the main line at main's final frontier: a long compile, or a bad link.
- **v3 (M3):** quorum loss, unconfirmed play, the one-minute bound with membership re-founded per branch and line
  ids, split groups and their merge.

**Safety properties:**
- Agreement: no two honest members finalize different cuts at the same height on the same line.
- Validity: a final cut includes only entries whose chain validates in order, and the void set is the same everywhere.
- No final frame is undone.
- **Merge determinism:** the same entry sets give the same merged order and outcomes, whatever the arrival order.
- **Merge keeps work:** an action survives the merge unless the ordinary rules would have refused it with no split.
- **Witnessed order:** an unwitnessed action never changes the outcome of a final action.
- **Voiding and merging fit together:** entries made during a split are never voided by the tolerance rule merely
  because they were apart [I; settled in v2 and v3].
- **Lines know themselves:** after the one-minute bound, every member knows which line it is on, and no cut of one
  line counts on the other.
- S6, from the widened random-schedule work: on clean links, an honest member never votes to remove or demote an
  honest member that has not crashed.

**Liveness, bounded:**
- With a quorum honest and connected, a cut becomes final within a bounded number of proposer turns.
- Below quorum, no honest member's play stops. At one minute the line diverges, and each line's finality resumes
  under its own membership.

**Controls that bite:**
- voting without chain validation (the d1 defect);
- a quorum one too small, q − 1, which must give split-brain;
- stopping play below quorum (the h1 freeze);
- accepting a proposer's cut without checking it;
- ordering a merge by arrival;
- honouring an unwitnessed back-dated stamp against a final action;
- voiding the entries made during a split;
- raising the one-minute bound.

### 4.5 The scenario suite

- **Sorting.** WS-harness sorts the 120 old scenario files [V count]:
  - kept and judged by the properties: those that are still meaningful schedules (faults, the ball pit, bans, silent
    members, the D80 admin rules);
  - left in the archive: those that test removed mechanisms (thin-link levels and Part B, view-change internals, the
    ownership book, provenance, cross-world certificates).
- **randsched,** with its widening, generates random Byzantine schedules against pe-agree, with the spike's seed
  budget.
- **The divergence catalogue** (file 14, section 2: P1-P9, S1-S4 and F1-F8) gets one scenario per row, judged by the
  properties and by the display layer's counters.
- **A fast stand-in replica** (a hashed key-value state machine inside pe-harness) lets the agreement properties and
  randsched run without physics.

### 4.6 The gate

One command, `scripts/gate.sh`, in two tiers.

**Tier 1, on every landing** (locally, through `heavy.sh`, before the merge; branch builds may also run on hosted
runners). It covers the crates the landing touches:
- the format check, and clippy with warnings denied, on every crate except `box3d-fork`;
- `cargo test` on those crates;
- the model's fast profile, bounded in time;
- the harness's fast set of properties, and the probes;
- the native-code audit with its allowlist, and the secret scan (@provenance-eng's item);
- the existing publication check.

**Tier 2, on hosted runners (Q12),** on the public repository after each push, and nightly:
- the whole gate on windows-x64, linux-x64, linux-arm64 and macos-arm64;
- cross-platform determinism: each runner writes digests (physics records, replica replays, logic fuel and trap
  points), and a final job requires them to be bit-identical;
- the model's deep profile (four or five members), randsched seeds, long runs, the network distributions.

A failed tier-2 run blocks the next landing until it is fixed or explained. @provenance-eng triages red tier-2 runs
(C7's condition).

**Graphics in CI.** Render tests run headless with a software adapter (WARP on Windows, lavapipe on Linux) and compare
captures within a tolerance [I]. OpenXR's frame loop runs against a simulated runtime, where one is available [I]. Feel
in the headset is the user's to judge, at the checkpoints.

## 5. Carry-over of the user's rulings

### 5.1 The rulings of 2026-11-10

| The user's ruling | Where it lands | When | Tested by |
|---|---|---|---|
| The governing principle: local-first and immediate; others eventually consistent; the local user held up as rarely as possible; "no player should ever wait for other players' actions to finish" | A rule for every workstream. Each place where a user can be held up (file 11, 3.0) gets a stated delay budget and a measurement | Every milestone | The delay distributions of each milestone |
| 1. The vertical slice comes first (Q1) | M1 | M1 | M1's demo and tests |
| The plan's four questions: U1, a logic edit in M1; U2, checkpoints after M1 and M3, with @fable-reviewer reviewing each milestone's work as it lands; U3, Cranelift; U4, the second PC with a desktop window only, VR on this PC | M1's demo and size; the checkpoints; WS-logic in M1 with Cranelift, by the coordinator's ruling (19:52Z), so the logic edit never ships on wasmi | M1, M3 | M1's logic tests |
| 2. One quorum mechanism replaces unanimous confirmation, the view change and Part B, keeping the user's rulings (Q2) | pe-agree (agreed cuts); `models/cuts` | The model in M0, the code in M1, complete in M3 | Section 4.4 |
| 3. Code activation (Q3): the owner runs a change at once, and every other machine rewinds and replays when its own compile finishes. Objects keep running the old code, then jump (Q3a). A divergence over 2 s becomes a world-line merge with main (Q3b). No machine runs another's build (Q3c) | pe-logic: activation inside the window in M1 (the coordinator's ruling, 20:22Z), with M1's edit measured to compile in under 2 s on the second PC (20:26Z); the merge function of pe-diverge for longer divergences, a three-way merge at main's final frontier (the coordinator's reading) | M1 (inside the window), M2 (the merge) | M1's logic tests; merge v1's tests |
| Standalone, compiler-less headsets: excluded from the prototype; any later support comes through our own deterministic cross-platform compiler, not follow-by-state; own-PC builds are moot | Not built (section 6) | — | — |
| 4. Regions (Q4): only what is near the player simulates; a frozen area's state lives in the world record and peer caches; missed time is re-simulated on return, up to one minute after freezing, a world setting, on a metered thread; sizes default to 1 m times the maker's scale, never below the real extent, settable larger; the simulation distance follows the Open World Orchestrator. The OWO's ratio is the default, changeable per world (C1); the player's scale selects a window of levels (C2); every object has a nonzero simulation size; simulating and watching are a spectrum, with influences from unloaded things sent as entries, any influence counting, script logic included | pe-regions, as in M4: levels as the loading index, per-machine chunk sets, frozen chunks, arrival entries instead of scans, agreement per group in contact, and influence entries for whatever acts from outside a machine's loaded set. The domain id is in every entry from M1. The size's default and limits are parameters (section 6) | M4; the format from M1 | M4's tests |
| 5. The removal quorum stays 2/3, strictly, with no kick exception (Q5) | pe-agree: t = floor((n − 1) / 3), q = floor((n + t) / 2) + 1 (section 4.4). Below quorum, play continues unconfirmed and reconvenes by merge (the 18:58Z instruction), so nobody is frozen | M3 | probe-twosilent5-kick |
| Unconfirmed play below quorum lasts one minute at worst, then the session diverges into git-style branches. The full change record is kept from creation, and diverged worlds may be re-merged later by choice (19:09Z), with an admin of each consenting after a preview; the exact merge by default, a fast merge optional | pe-agree and pe-diverge (the bound, membership re-founded per line, line ids); WS-world (the world record); M5 (re-merging later) | M3; re-merging in M5 | The one-minute and record tests (M3) |
| A delete against an add-on on two branches is decided by the order of events: delete first, the add-on is orphaned; delete second, everything is destroyed | pe-diverge's merge: the ordinary replay in event order | M2-M3 | A merge scenario for each order |
| The merge rules: witnessed order, with its one-against-one residual; a component attached to an object deleted first is refused, with a notice to its author | pe-diverge's merge, modelled in v2 | M2-M3 | The witnessed-order property and its control |
| Convergence targets (answer 8): others see an action within 0.25 s on good links and 1 s on poor ones; no correction larger than a hand's width in view without a cue | A property of every network scenario (pe-harness) | M1 (good links), M3 (poor links) | The delay and correction distributions |
| Carried state is a check, not an overwrite (Q15, B4) | pe-replica | M1 | M1's carried-state test |
| No world owner (file 18): every admin is a co-owner and keeps their own version; non-admins keep nothing after leaving; rejoining reopens your version and merges with an admin who has it open only if both agree, otherwise the rejoin is refused; any admin can add or remove any other; having been an admin for any time gives the right to keep a saved copy; a session with no admin keeps nothing unless an admin joins, shown by a permanent mark; join rules that named a world owner test any admin | WS-gov (admins, no ownership certificates), WS-world (the record kept by admins), WS-diverge (the rejoin merge) | M3; saves in M5 | The returning-admin scenario |
| Moderation (answers 13 and 14): no moderator role by default, though one can be made by hand; an admin's agent holds that admin's permissions | WS-gov; M5's agent panels | M3, M5 | — |
| The world line tool (file 19), a new product requirement | M5's interface track, from the world record; the per-player summary in each stored state is designed in M3 (WS-world, WS-diverge) | M3 (the data), M5 (the tool) | — |
| One origin (19:57Z): "all worlds can be descendant of one singular world 'origin'. all worlds can be merged with all other worlds, and if they share history, that history is kept"; file 20's answers: an empty origin, presets and new worlds branch from it, the origin entry fixed for ever, unrelated worlds placed beside by default, the merged-into world's settings, logic limited to its own part, both sides' admins | S1 signs entries over their line id, chain and object ids derive over it, and the origin's line id is pinned (pe-seams v0, world-model.md r9); WS-gov takes both sides' admins; merging any two worlds in M5 (WS-diverge) | M0 (the format, done in seams v0), M3, M5 | pe-seams' golden vectors (the origin's line id) |
| 6. Public worlds start strangers without admin rights (Q6 of the first round) | pe-gov: the public template's joining role has no admin permissions. Governance is ordinary entries over the hashed world state | M3 | probe-capture-close |
| No admin reachable (Q6 of the follow-ups): guarded mode, then a countdown (30 s by default, now an admin's world setting), then the world closes with its state saved | pe-gov. "Unreachable" is a recorded fact decided at a cut. With no admin present at all, nothing is kept unless an admin joins before the session ends | M3 | The guarded-mode tests |
| 7. Carrying between worlds is copy then remove; a rare duplicate is acceptable; no lease (Q7) | M5's worlds track: the carrier creates the object in the destination as an ordinary permitted edit, then removes it from the source once a cut in the destination holds it | M5 | A crash mid-carry leaves at most a duplicate, never a loss |
| 8. QR (b): only the owning player's machine runs their per-player script copy (Q8) | pe-logic's per-player mode. It runs once per eligible player, on that player's machine, on predicted state, and its effects on shared state are that player's signed inputs. Three mitigations stay within the ruling (file 11, 3.5): an effect names the versions it read and is refused if they are stale; each effect is declared "once for the world" or "once per player"; per-player state may live in the player's profile store | M2 | M2's per-player tests |
| 9. Helper nodes are optional and never assumed (Q9) | pe-net: an invite carries keys and reachable addresses; any member can act as rendezvous and relay; the helper protocol is written down, and the node list ships empty | Direct in M1; relays in M3 | Every test runs with no helper |
| 10. Hosted CI runners are allowed (Q12) | Tier 2 of the gate, and branch builds | M0 | — |
| "explore the variety of ways that this line can diverge, and systems we should design to help return it back promptly and with as little visibility or impact on the user's experience as possible" (18:56:50Z) | File 14's five systems: the display layer (WS-render), bounded rollback (WS-state), the hash tree and the repair ladder (WS-world, WS-diverge), the merge (WS-diverge), the guards (WS-net, WS-diverge) | M1-M3 | The divergence catalogue's scenarios |
| "when the worlds reconvene, treat it like a git merge where every action is a commit to the main tree, but with deterministic rules for resolving it whenever possible" (18:58Z) | pe-diverge's merge function, modelled first | M2-M3 | Merge determinism; "merge keeps work" |
| Precision-safe coordinates for code at extreme distances (19:14Z), answered: a hard wall; plain numbers only by subtracting the world's origin constant; enforced by the type system alone, with no test or warning; frames as in Resonite. Exact integer cells stay available (the coordinator's reading, 20:17Z, not objected to) | pe-core and pe-world (WS-world): `Pos`, typed offsets, `ORIGIN`, `pos.cell(level)`, on `WorldPos` (file 17, 7); re-exported by pe-sdk | M2 | Compile-fail tests of the SDK |
| The VR runtime: "Virtual Desktop" | WS-xr's runtime for real-headset tests, each with a go through the liaison | M0-M1 | — |
| Legal: guests may use a subscription login with a warning (A1); Google models with a warning (A2); the business model parked (B1); no contact with YDMS (R1); simple Resonite-style protections for received avatars and objects (V1) | M5's agent-panel and people tracks | M5 | — |
| Q10 and Q11: remove the Resonite note; remove the user's e-mail from the public history | Outside the rewrite: @item:primordial-engine/public-repo-cleanup-remove-the-resonite-note-and (its force-push is done); the research in @item:primordial-engine/research-avatar-licences-and-ai-providers-terms-o | Done or running | — |

### 5.2 Earlier rulings the new design keeps

All of the user's earlier requirements still apply. These are the ones the rewrite touches most.

| The ruling | Where it lands |
|---|---|
| R1: no host and no central authority | Proposers rotate and hold no authority: they propose, the others verify, and a silent one is skipped. "Main" in a merge is the quorum's line, not a host |
| R2: a fixed timestep, independent of frame rate; the simulation rate fixed apart from the display rate, a world setting of 30-120 Hz in whole hertz, 60 by default | pe-core's tick clock and pe-seams' rate bounds; pe-physics's sub-steps follow the rate (ceil(240 / rate)); pe-render interpolates. M1 tests display rates against tick rates |
| R3: a deterministic local simulation with rollback; traffic only on interaction | Kept. Entries flow only on interaction; cut votes flow while anyone acts |
| R4: Box3D; Rust and wgpu | Kept |
| R5: the soonest interaction wins. Same-frame order follows the seeded rank (D37), and only grabs claim | pe-log's order and claims, unchanged. The same order decides merges |
| "An author never sees its own interaction corrected"; an interaction carries the new state with a canonical frame | Narrowed by the user's answer to B4: the carried state is a check, not an overwrite, so an author's body may be corrected by a late earlier action. An author's own action is still applied at once and never refused, and the display layer never applies a correction offset to a player's own hands or what they hold (pe-replica, M1) |
| R6: sync checks, and repair from the earliest frame | The hash tree over objects (pe-world) finds what differs, through the subtree-hash exchange; the repair ladder (pe-diverge) fixes only that |
| R7: live edits, source control, rebase, the 10 s seat | One edit entry with a base version (pe-world). A stale one is refused with its reason, and the seat is the path that refusal takes. Fields and the first code in M1 |
| R8: MCP for state, logic and shaders | WorldApi and the small tool set (pe-api, pe-mcp) |
| R10: full VR | pe-xr, in M1 |
| R11 and the rulings on logic, shaders and assets as objects: copy-on-write ("b, 1 always"); linked scripts only when set up explicitly; scope U; plain Delete unlinks; an in-game editor, but not the main way | pe-world (M1) and pe-logic (M1-M2), from @item:primordial-engine/logic-shaders-and-assets-as-objects-unified-hier |
| R14: several worlds, portals | M5 |
| R15: replaceable physics | **Superseded** by the user's per-object hooks (2026-11-17; section 10): every physics object's frames and collisions are hooked, and each hook starts as a null definition that calls the stock physics. There is no whole-engine replacement. From M2, after the hook spike S1 (10.4) |
| R16 and R17: huge worlds; culling by size; avatar culling | M4, with the coordinate ruling |
| R18: detect collapse and recover; keep congestion with the thin player | Covered by cuts, the link budget and the merge, in M3:<br>- a slow member keeps its vote, and nobody demotes it;<br>- cuts wait for a quorum, not for it, and its own view follows by state at cuts;<br>- a member diverged for more than 2 s merges with the main line;<br>- each link gets its own rate budget in pe-net;<br>- late actions past the tolerance are void, decided by the cut, and the engine sets the tolerance from measured links;<br>- "fewer than 0.01% dropped on acceptable connections" is measured |
| The premise: distributed verification of a change record (answered "all current") | Cuts are the verified record, and the full record is kept. The order comes from the authors' frame stamps; the earlier change wins a conflict; each scale keeps its own record |
| Trust players; admins kick (the trust survey) | Hardening covers crashes and corruption only; griefing is the admins' to handle. Equivocation is the one anti-cheat (file 14, 4.5). Powers this leaves a dishonest member, for the survey: a `Throw` at any velocity up to the caps, whatever its hand visibly did (world-model.md 8.1, 2026-11-19; a check against the recorded hand motion can come after M1) |
| D80 and the admin rules: admins plus 2/3; admins are equal; a role that can assign roles counts as an admin; kicking an admin needs its own permission; the last admin cannot release the role; admins may kick and ban while paused; a session closes with its last admin | pe-gov (M3), as rules over the hashed state, with the quorum formula of section 4.4. In public worlds the guarded-mode rule decides how a session without an admin closes. With no world owner (file 18), the owner rules are overturned: the signed ownership chain, Q27 and the owner kick rule, O1-O5. D87's version-control merging is kept, with "all co-owners" read as all admins |
| Perma-bans are saved with the world | Fields of the world's access list, written by ordinary governance entries and kept by the admins (M5, saves) |
| D11: every peer compiles from source | Kept, and now with its timing: each machine compiles for itself and activates at the agreed frame (Q3) |
| D12: "wasmi now, Cranelift later" | Answered by U3, Cranelift. By the coordinator's ruling (19:52Z), Cranelift starts in M1, with metering injected, and no logic ships on wasmi |
| D13: WGSL for now | Kept |
| 100% Rust, with operating-system, driver and runtime boundaries loaded dynamically | QUIC with pure-Rust cryptography, its provider named in M0; OpenXR's loader loaded at run time, never compiled in; Cranelift with wasmtime's C file patched out; the audit as a gate; one register of boundaries (file 09, A8) |
| D2: parallel physics, bit-exact; D58: double precision; van der Waals | Kept in the fork; the worker pool is wired by WS-state |
| D4: the 90 Hz target; D50: the memory and CPU slider | D4 is superseded: the simulation rate is a world setting, 60 Hz by default within a supported range, and independent of the display rate. The user ruled the range: 30-120 Hz in whole hertz, 60 by default, with ceil(240 / rate) physics sub-steps, as @vdw-physics and @engine-architect proposed. pe-seams carries the bounds; pe-physics takes its sub-steps from the rate. Every limit is a duration, never a frame count. The slider's positions become policies over incremental images (M2) |
| D23: eight players for the MVP, aiming higher | M3 tests eight; regions (M4) are the way beyond |
| The sync model's user answers (v11): the synchronized line; publication is automatic and never the player's concern; QR (b); QH2 (c); a held paddle visible only to its holder (Q13 a) | Fields and their modes in pe-world (M1-M2), and pe-logic (M2). The org's proxy records give way to a held shared body visible per player, on the condition that only its holder sees it, as Q13 (a) has it (C9) |
| The cross-scale answers: Q1 (c), a far player reads a large object from those near it; Q6 (c), delayed reads; Q8 (d), a giant's peers host native-scale objects; "readings ok" | M4. Q6 (c) is replaced: the delay applied only to followed objects, and then the spectrum of file 16 (6.6) removed the fixed delay altogether. Q1 (c) lives on as influence entries. WS-regions' specification states how Q8 (d) fits, and takes it to the user if it changes the answer |
| The look for now; the Gnosarium name and theme; the built-in harness ("likely opencode") | M5. The look becomes a skin over a plain layout (file 08, A1). The harness is chosen by a short spike against a first-party agent loop, which needs an API key |

### 5.3 Rulings since the plan

| The user's ruling | Where it lands | When | Tested by |
|---|---|---|---|
| Agents may perform any action at any speed and distance, moving at once and grabbing arbitrarily large objects, as long as those objects are within their owning user's simulation range; chunkloaders that force regions to stay loaded need the owning user's approval | WS-world and WS-api: the range check, which binds every member's inputs and edits, admins' included, but not governance acts (@coordinator-opus); WS-regions: chunkloaders | M4; before it the whole world is in range | M4's demo and acceptance |
| Agent powers are a per-member right the admins grant; admins cap claims, the push budget and chunkloaders per member; holds and locks win over an agent's grab | WS-world (world-model.md 8.1, "Agent powers"); pe-api reports the refusals | A pe-world slice after the inputs; M3's demo | M3's acceptance |
| The user's spare laptop may serve as M1's second PC | M1's two-machine run, desktop only (U4) | M1 | By hand, with the coordinator's go |
| The cross-scale design's scale bands are called "levels", and "layers" now names a separate feature. The feature, placed late post-MVP: a player with permission leaves the default layer for a new one whose objects interact only with each other, and any object can be switched on or off per player | The rename: M4 above and world-model.md 3.5. The feature: file 22 (`fable-reviewer/review/22-layers-and-per-player-activation.md`), design only | Late post-MVP; building needs its own go | Not planned |

## 6. Open with the user, and excluded

Q3, the one point the first version listed as out of scope, has since been answered. M1 and M2 plan it.

The design phase is closed: the user has answered every question the review asked. The simulation size's details, the later merge, visible error and "a reasonable timeframe" (the convergence
targets, answer 8) are all settled above.

File 18's four questions are answered too (section 5.1).

**Answered on 2026-11-18**: section 10's MVP boundary (10.6), its
questions, where brought code's authority ends, a new world's avatar setting (10.1), and 10.7's last two points: stock
animation clips don't reach other avatars for now, and a write aimed at a frozen place is kept and applied later.
Before that, file 20 answered the last point: after two branches merge, both sides' admins are admins.

**One reading still to confirm:** the coordinator's reading of the merge against finality (a three-way merge at
main's final frontier) has gone to the liaison so that the user can correct it. Model v2 checks it, with the
witnessed-order rule the user confirmed, before merge v1 is built.

**Excluded from the prototype:** standalone headsets and other machines without a compiler. The design
keeps nothing that would make them impossible later. Their path is the project's own deterministic cross-platform
compiler, which this plan does not schedule.

None of these is built before it is answered. Each one's place in the plan is noted where it lands.

## 7. Triage of the docket

There are 27 live items (not archived). I read 25 of them on 2026-11-10 at 19:02Z [V]; the coordinator parked the two
I could not see (rows 26 and 27), and its ruling put item 25 to park (20:05Z). The last column is where each item
goes, and why.

| # | Item | Status, owner | Verdict | Where, and why |
|---|---|---|---|---|
| 1 | @item:primordial-engine/re-found-primordial-engine-above-the-determinism | in_progress, coordinator-opus | Carry | The rewrite's umbrella item. Each workstream has its own child item |
| 2 | @item:primordial-engine/primordial-engine-p2p-deterministic-rollback-gam | blocked, engine-architect | Carry | The product item, holding the user's requirements since 10-30. This plan replaces its phase plan. Its blocked reason (the capacity pause of 11-02) is stale: make it in_progress, with the re-founding as its current phase |
| 3 | @item:primordial-engine/landing-gates-run-the-native-code-audit-and-a-se | open, provenance-eng | Carry | M0, WS-ci: the gate for the restructured workspace, after WS-archive lands; tiers 1 and 2 |
| 4 | @item:primordial-engine/public-repo-cleanup-remove-the-resonite-note-and | open, shader-lang | Carry as it is | Ordered by the user (Q10, Q11). Its one force-push is done, before the archive landing, as the plan wanted |
| 5 | @item:primordial-engine/research-avatar-licences-and-ai-providers-terms-o | in_progress, gnosarium-ux | Carry as it is | Feeds M5: avatars, the agent loop's API key, the warnings the user asked for |
| 6 | @item:primordial-engine/full-independent-review-of-primordial-engine-fab | deploy_ready, coordinator-opus | Carry, to done | Delivered, and the user has answered its questions. Close it once the coordinator judges its follow-ups (files 12-17) complete |
| 7 | @item:primordial-engine/critical-an-unvalidated-entry-can-be-confirmed-t | backlogged, world-chunks | Carry | M0-M1: probe-d1 as a test of pe-agree, and a mutation in the model (section 4.2). The old code stays unfixed |
| 8 | @item:primordial-engine/governance-defaults-strangers-start-without-admi | backlogged, ballpit-viz | Carry | M3, WS-gov: strangers without admin rights; guarded mode when no admin is reachable; capture-close. Its kick fix is superseded: the user ruled a strict 2/3 with no exception, and the three survivors are freed by unconfirmed play and the one-minute divergence. Its two probes are written as tests in M0 |
| 9 | @item:primordial-engine/session-validation-a-member-moves-only-its-own-h | deploy_ready, engine-architect | Carry | M1: "an input moves only its author's own hands" becomes a validity rule in pe-world, with its test and its control. The old branch's code never lands; supersede this item with WS-world's |
| 10 | @item:primordial-engine/verified-governance-for-state-transfer-joiners-b | backlogged, coordinator-opus | Carry | M3: governance lives in the hashed world state, so a joiner checks it against the cut's root. Its lying-donor test carries over |
| 11 | @item:primordial-engine/clock-sync-frequencies-converge-before-frame-0-s | backlogged, coordinator-opus | Carry | M1, WS-net: keep the fault-tolerant midpoint, drop the frequency loop, converge before frame 0, and then steer gradually (files 01 and 14). Restate its acceptance for pe-net |
| 12 | @item:primordial-engine/r16-chunk-coordinates-i64-backed-extending-to-ar | backlogged, coordinator-opus | Carry | WS-world: the format in M1 and `Pos` in M2 (file 17); WS-regions: the rest in M4. A cell index that promotes past the 64-bit range and never saturates |
| 13 | @item:primordial-engine/logic-shaders-and-assets-as-objects-unified-hier | backlogged, coordinator-opus | Carry | M1-M2, WS-logic and WS-world: its user rulings are requirements of the logic specification, and its open points are answered there, under systems over the store |
| 14 | @item:primordial-engine/owner-s-client-writes-perma-bans-into-the-world-s | backlogged, coordinator-opus | Carry | M5, saves: perma-bans become fields of the world's access list, written by ordinary governance entries and kept by the admins; with no world owner (file 18), an admin's client writes them. PB-1 and PB-2 follow from the log's order |
| 15 | @item:primordial-engine/port-the-randsched-widening-and-s6-to-pe-session | backlogged, engine-architect | Carry, re-scoped | M0-M1, WS-harness and WS-model: the widened randsched runs against pe-agree, and S6 becomes a property of the model. Nothing is ported to pe-session |
| 16 | @item:primordial-engine/gnosarium-the-flagship-game-on-the-primordial-en | blocked on the user, coordinator-opus | Carry as it is | The game's identity. The user has parked the business model; the interface direction feeds M5 |
| 17 | @item:primordial-engine/ball-pit-video-matrix-re-rendered-on-the-current | deploy_ready, ballpit-viz | Carry as it is | Built and approved; delivering it is the liaison's. Later videos come from pe-render, one per milestone, with the commit printed on them (file 09, A15) |
| 18 | @item:primordial-engine/localize-congestion-to-the-thin-link-player-othe | blocked, engine-architect | Park | Part B is not ported. Its goal, that nobody stalls because of one slow link, is an M3 acceptance test: the slow member keeps its vote, cuts wait for a quorum rather than for it, and after 2 s it merges with the main line. Its plan stays on `docs/partb-pe-plan` (222d887), and the spike at the archive tag |
| 19 | @item:primordial-engine/admin-indicators-holding-the-session-and-implaus | blocked, provenance-eng | Park | Its remaining parts need Part B. The idea, showing who is holding the session, carries into M3's display of the session's state (file 08, A6), next to the "not yet agreed" mark |
| 20 | @item:primordial-engine/pe-app-feed-r18-a-link-signal-delay-gradient-est | blocked, shader-lang | Park | QUIC's congestion control and a rate budget per link replace the R18 level ladder and its estimator. Its clock-drift findings go to WS-net |
| 21 | @item:primordial-engine/r16-neighbourhood-loading-and-provisional-arriva | deploy_ready, world-chunks | Park | The OWO loading rule (M4) supersedes it. Its spike's measurements are cost data (file 13, B.7) |
| 22 | @item:primordial-engine/kickliar-fed2-2-player-survivor-s-confirmation-t | backlogged, coordinator-opus | Park | A defect of Part B and the old core. The property it breaks (a survivor's finality never waits on removed members) becomes an M3 test of cuts |
| 23 | @item:primordial-engine/r18-controller-retune-for-the-3-player-thin-cell | backlogged, coordinator-opus | Park | Tuning of the replaced level ladder |
| 24 | @item:primordial-engine/thin-links-space-an-idle-member-s-acks-while-d56 | backlogged, coordinator-opus | Park | Tuning of the replaced level ladder (D56) |
| 25 | @item:primordial-engine/trading-lease-only-one-live-instance-of-a-world-t | backlogged, engine-architect | Park | The user ruled "there is no lease" (Q7), so nothing in the plan needs it. Parked, not dropped, as old items are (the coordinator's ruling) |
| 26 | @item:primordial-engine/pe-session-per-entry-wire-savings-signatures-pe-a | parked by the coordinator | Park | Wire savings in the old session core |
| 27 | @item:primordial-engine/r18-on-scenario-suite-pass-harness-batching-cost | parked by the coordinator | Park | The old harness's R18 batching cost |

## 8. Risks, and the evidence that settles each

| Risk | What settles it | When |
|---|---|---|
| QUIC without ring or aws-lc may not build, or the pure-Rust cryptography may be young | The feasibility check: quinn-proto with rustls and a pure-Rust provider builds, passes the native audit, and carries a datagram and a stream between two processes, on Windows and Linux. The report names the provider's crate and its audit status | M0 |
| OpenXR with wgpu needs interop below wgpu's public API, and the loader must be loaded at run time | The feasibility check: an OpenXR session (on the user's Virtual Desktop runtime only with a go through the liaison; a simulated one in CI if possible) shows a stereo frame drawn by wgpu | M0 |
| Cranelift needs wasmtime's one C file patched out on Linux and macOS, and metering must stop at the same points everywhere | The feasibility check (WS-logic), on all four hosted platforms | M0 |
| M1's logic edit may compile too slowly on the second PC for rollback inside the window | The measured acceptance line in M1: under 2 s, or the edit is made smaller | M1 |
| The display layer can lie: a blended object is drawn where it is not (file 14, 6) | Thresholds tuned with a person in VR at the M1 checkpoint; the error counters in every scenario | M1 |
| Finality on bad links: under cuts it depends on a proposer's view of a quorum (file 11, 9) | Measured as distributions in the shapes of the old thin-link cells | M3 |
| The merge against finality: replaying a returning machine's actions into final frames would undo them, and voiding them would lose work (@design-reviewer's H1) | The coordinator's ruling (a three-way merge at main's final frontier), checked by model v2 before merge v1 is built | M2 |
| Merging physics after a split: a contact group may spread so far that a merge replays a whole pile (file 14, 6) | Model v2 and v3 come before the code. A small experiment comes before the merge is promised. The one-minute bound caps the replay at 3,600 frames | M2-M3 |
| A replayed contact impulse may not reproduce the holders' result (file 16, 6.6) | WS-state's measurement before anyone builds on the spectrum; the holders' agreed state corrects any difference | Before M4 |
| A merge, or an activation after a slow compile, may need a long replay that blocks a frame | Replays run on a second copy in the background and are swapped in (file 14, 4.2) | M1-M2 |
| Rollback cost at high simulation rates in VR: a full keyframe costs about as much as a step (file 02), and re-simulation grows with the square of the rate (replica.md 13: 2.9x at 120 Hz against 60 Hz at 100 ms of delay) | M1 measures the ball pit at 60 and 120 Hz; incremental images follow in M2 | M1-M2 |
| Builds that differ across machines break activation after each machine's own compile (file 03: identical output shown only for six small modules on two x86-64 machines) | Tier 2 compares module bytes from the same source on all four platforms; a mismatch is a fault the hash tree catches, repaired by rungs 1-2 | M1 |
| Two objects of nearly equal size in adjacent levels (files 11 and 16) | M4's measurement with a person's hands, before the build | M4 |
| Twelve agents behind `heavy.sh`'s two slots | Iterate with `cargo check -p`; tier 1 covers only the crates a landing touches; branch builds and the platform matrix on hosted runners. The coordinator sets the slots | Throughout |
| Agents in Session 0 have no desktop, for windows or the headset | Place WS-render and WS-xr in a signed-in session; headless tests render offscreen | M0-M1 |
| The model's state space at five members with splits and merges | Small bounds, symmetry reduction, a time-bounded fast profile, and a deep profile run nightly | M0-M3 |
| Determinism has never run on ARM or macOS (file 02) | Tier 2 in M0 | M0 |
| With no world owner, a world with one admin lives on one machine, and being made an admin hands over the world for good, since any admin may keep a saved copy (file 18) | An easy backup under the admin's control (M5, saves); admins are added and removed by any admin, as the user ruled, so granting admin is shown as handing over a copy | M3, M5 |

## 9. Decisions

**The user's answers to the plan's four questions**:

| # | Question | The user's answer |
|---|---|---|
| U1 | What "edit through an agent" covers in the slice | Add a logic edit to M1 (against my proposal, which put logic in M2; it adds about 6-9 engineer-weeks before the first checkpoint) |
| U2 | What "on finishing" means, for @fable-reviewer's review and the user's checkpoint | Checkpoints after M1 and M3, with @fable-reviewer reviewing each milestone's work as it lands |
| U3 | D12: "wasmi now, Cranelift later" | Cranelift from M2. The coordinator then brought it forward into M1 (19:52Z), so that M1's logic edit never ships on wasmi |
| U4 | The second machine for the slice | A second PC with a desktop window only; VR on this PC |

**The coordinator's rulings** (20:05Z, after @design-reviewer's read). C1-C13 are approved as proposed, with the
conditions shown:

| # | Decision | Ruled |
|---|---|---|
| C1 | The crate map and who owns what | Section 3.1, with one owner each: `Pos` and the offsets to WS-world; governance validity to WS-world until WS-gov exists; the merge to WS-diverge |
| C2 | How to archive | Tag `archive/v0-prototype`; the five crates being ported from go to `archive/` until M3; the rest is removed from the tree; `spikes/out` is removed except the records kept tests read; the old documents go to `docs/archive/` (section 2.4) |
| C3 | The model checker | Stateright, with its tier-1 profile time-bounded |
| C4 | The renderer | A small wgpu renderer for M1, with a short design document first; adopting one is evaluated before M5 (file 09, A5) |
| C5 | Transport | quinn-proto with rustls and a pure-Rust cryptography provider. The M0 check names the provider and its audit status |
| C6 | OpenXR | The `openxr` crate with the system loader loaded at run time; OpenXR's loader and runtime go in the register of boundaries |
| C7 | The gate's two tiers | Tier 1 locally before each landing, scoped to the crates it touches; tier 2 on hosted runners after each push; a red tier 2 blocks the next landing. @provenance-eng triages red tier-2 runs |
| C8 | When the merge engine is built | One merge function in pe-diverge: v1 in M2 and v2 in M3. Model v2 settles the merge against finality first |
| C9 | The sync model's proxy records | Replaced by a held shared body visible per player, only if it keeps Q13 (a): only the holder sees the held paddle |
| C10 | The fork and the format and lint gates | `box3d-fork` is excluded. The fork's lib is linted as a dependency (Tier 1 fork-as-dependency, once it lands), so a fork change that would break a dependent's full clippy is refused before it lands |
| C11 | Agent edits (D28a was a default) | Agent edits apply at once, labelled as the agent's and revertible in one step; confirmation stays available as an option |
| C12 | The UI lab | Right after M1, in parallel with M2 |
| C13 | pe-session's kept parts | Ported into new crates, so the old core is never built in the new workspace |

**The coordinator's other rulings**, folded in above:
- the quorum formula and the fault model per size (section 4.4; 20:05Z);
- the merge against finality (section 4.4; 20:05Z);
- no demotion of slow members (sections 1, 4.4 and 5.2; 20:05Z);
- one owner for the merge, and the additions to S2 (section 3.2; 20:05Z);
- guarded mode's "unreachable" as a recorded fact decided at a cut (M3; 20:05Z);
- tier 1 scoped to the crates a landing touches, with branch builds allowed on hosted runners (section 4.6; 20:05Z);
- @shader-reviewer as WS-diverge's second reviewer, and item 25 parked (20:05Z);
- exact integer cells under the position wall (M2; 20:17Z);
- M1 builds the inside-the-window half of activation, and M1's edit compiles in under 2 s on the second PC (M1;
  20:22Z and 20:26Z);
- the replayed-impulse measurement, owed by WS-state before anyone builds on the spectrum (M4; 19:36Z).

**@design-reviewer's Lows, folded in above:**
- the signed bytes bind the world id;
- cuts carry a line id;
- the missing controls are named (section 4.4);
- membership is re-founded per line at the one-minute mark (model v3).

## 10. Amendment (draft 8, 2026-11-18): the MVP's programmable physics, controllers, avatars, animation and GPU effects

**Status:** a draft by @engine-architect, revised after @fable-reviewer's reviews and @astra-deliberator's. It applies the user's answers of 2026-11-18 and @coordinator-opus's rulings, which both deliberated: on draft 4's six points and
six more, on draft 5 and on draft 6's final reads. Draft 8 applies the user's answers on the last two points (10.7 points 8 and 10),
option (a) for each; nothing else changed from draft 7. Nothing here authorizes building beyond what the plan's
milestones already authorize. M1 is untouched. Sizes are in this plan's units and are all inferred [I].

### 10.1 What the user ruled

The thread, 2026-11-17 19:01-20:28Z with @fable-reviewer, is verbatim in `<notes>` and on
@item:primordial-engine/player-programmable-physics-per-object-switches-f. In short:
- **Physics is native, and players may change all of it** except the simulation rate, which stays fixed per world: gravity, friction, mass, forces and parameters, and new mechanics such as a spinning ball that
  curves, objects that float, and drivable vehicles. Rules are per object. Whoever may write scripts may change an
  object's physics.
- **One form of hook**. Every physics object's collisions and simulation frames are
  hooked. A hook starts as a "null definition": it gets the physics state, calls a function that is the stock physics,
  and returns that function's result. A player edits it like a harmony patch: work before or after the stock call,
  call it conditionally or several times, or drop it.
- **A custom object hitting a stock one**, in the user's words: "the stock object behaves as though
  the custom object hit it with a standard amount of mass as though it were also stock, and the custom object receives
  a recurring impulse from the stock object back that it can then choose to react to with a custom physics collision
  hook if it chooses to install one". The mass is the custom object's own.
- **Character controllers** use the same hooks: a modified physics for players that moves them and
  keeps their collider upright unless replaced, for any locomotion, from first person to 6DOF flight, parkour and
  third-person combat.
  - The controller is a component of the player's avatar, which the player saves. It holds the locomotion methods and the player's health.
  - Players choose their avatar, and so their controller. A world may restrict them to the default avatar or to its
    own set, and that is all "custom locomotion" means; there is no separate locomotion-module system.
  - **Equipment may wrap the controller** (the user, "2b 7b": "anything you equip can override any
    part of your avatar's default functionality"). An equipped trinket wraps the controller and the hands, over a
    custom controller too, so locomotion is defined by the controller and by what the player equips (file 23,
    `fable-reviewer/review/23-trinkets-and-tools.md`, 7). A world still has no list of permitted locomotion, only
    the avatar level. **Avatar and object restriction are one** (the user: "avatar restriction and
    object restriction go hand in hand. object restriction implies trinket and tool restriction automstically"):
    trinkets and tools are objects, so whatever restricts the objects a player may bring restricts them, with no
    separate trinket setting. [I, file 23 v4, 7] The two are one level, set together, at every level, including a
    world's own set of avatars, not only at the strictest (where "light avatars only also refuses code on items a
    player spawns" already says so). A trinket the world placed or locked wraps outside the player's own. The
    override stops at the engine's own controls, the pose and voice feeds, the world's rules, and what the shared
    rules grant at the ordered step.
- **Health for players and objects**: a "player and object health system", built in and off by
  default, a template and a common interface for showing health, dealing damage and receiving it, not a fixed system.
- **Brought code runs**: "just like resonite, any player bringing in custom code can run that code".
- **Light avatars** (called fallbacks until 2026-11-29, when the user's avatar rulings gave "fallback" to a middle level for 1.0):
  - every player has a primary avatar (anything) and a light avatar: humanoid, a fixed number of skinned
    meshes, a fixed set of materials and texture sizes, no logic, one strict format under a size limit;
  - a world may restrict players to their light avatars;
  - the game offers to generate a missing light avatar from the player's avatar, best effort, for about 90% of humanoid
    avatars;
  - each player may show others' light avatars locally.
- **GPU particles and instanced details**: fully programmable, like shaders, for
  particles and for details such as grass, hair and terrain detail. They are visual only, since particle impacts in
  game logic would need a host. GPU code needn't be Rust. @fable-reviewer reads that
  the 100% Rust rule binds neither GPU code's language nor its compiler; the user hasn't confirmed that reading.
- **Scope**: "place all this in the mvp".
  - Fighting games are a lens for judging these systems, not a deliverable.
  - Audio is not part of this ruling.
- **Principles:** a development platform first, with social elements. Strangers day one (D21).
- **The answers of 2026-11-18** (to drafts 3 and 4; verbatim in
  `<notes>`):
  - the MVP boundary: "Keep M4 in the MVP". The MVP is M2, M3, M4 and M5, in that order (10.6);
  - the hooks: "only substep wrappers for now. collision hooks just determine how that object would react to the
    collision; the internal function simply returns the new velocity and position that would result in the collision
    under normal circumstances." (10.2);
  - the mass in the custom-against-stock rule: "Its own mass";
  - brought code: "player brought in code runs on every pc, so code ran by players can effectively do any arbitrarily
    complex thing they like. if you want to prevent players from running code with arbitrary authority, you should
    just restrict them to fallback avatars." Asked where that authority ends, the user chose "Game world only". In
    the option's words: brought code may change anything in the game world through gameplay, other players' health
    and objects included, but not the world's rules (roles, bans, join rules, which avatars may run), which take an
    authorized member's signed entry (piece 11);
  - a new world's avatar setting: "(a) Any avatar". Visitors' code runs by default, and an authorized admin can
    restrict it (this plan has no sole world owner, M3). Light avatars only also refuses code on items a player spawns
    (piece 10);
  - deterministic animation: "Yes, in the MVP" (piece 14);
  - comfort: "could be built into the particular logic of whatever character controller they're using, perhaps
    included with the stock ones. but it wouldnt be a universal setting. when coding your own custom character
    controller with custom locomotion, you would have to implement a comfort mode yourself in order to have it."
    (piece 13).
- **The answers of 2026-11-18, 16:35Z** (to 10.7's points 8 and 10; verbatim in
  `<notes>`):
  - stock clips on imported avatars: "we'll forgo animation import for now", option (a). A clip plays on the skeleton
    it was made for; adapting stock clips to an avatar at import is deferred, not ruled out (piece 14);
  - a write aimed at a frozen place: "Keep and apply later", option (a) with its two separate limits (10.7 point 10;
    M4).
- **The user's three avatar levels** (11-29, product goal #7; for 1.0, not yet scheduled in this plan; before
  11-29 a post-MVP idea): full, fallback and light. Full is Resonite-like. Fallback is
  VRChat-like: limited state-machine logic, particles, shaders, animations, a humanoid skeleton and no custom logic.
  Light is this plan's light avatar. The MVP doesn't close that door: a world's avatar restriction is a level, not an
  on/off switch (piece 10).

### 10.2 How hooks work: semantics, which S1 checks first

From @fable-reviewer's analysis of draft 1 [I, not yet measured], with the user's answers and the coordinator's rulings:
- **Collisions are solved as stock.** Box3D's solver iterates on relative velocity, so a custom body whose velocity
  the solve doesn't change would converge on the kinematic answer within one step. To meet the user's rule, the solve
  treats the custom body as an ordinary dynamic body. At write-back, its solved change is handed to its collision hook
  and not applied. The stock body keeps the change the solve gave it.
- **That makes a null definition exact by construction.** The collision hook accepts, changes or rejects only its own
  body's outcome, and a hook that accepts gives the stock result bit for bit. The collision hook needs no call-out
  between the fork's parallel stages, and it runs once a step, not once a solver pass. This is S1's candidate A, ahead
  of a hook inside the solver (candidate B).
- **A custom body has two trajectories under candidate A.** The solved state carries the contacts' effects in
  position as well as velocity, across the sub-steps, so subtracting impulses at write-back doesn't recover where the
  body would have been. So:
  - the solved trajectory is the one the stock bodies react to;
  - the body's own trajectory is integrated alone and contact-free through the same sub-steps, with its step hook;
  - the collision hook returns the body's final pose and velocity, absolute, never a change to add (
    R3). A hook that returns its stock result lands exactly where the null hook does, whatever other work it did;
    one that rejects the collision returns its own contact-free state, or anything else it computes.

  That is one extra single-body integration per custom body per step, which S1 measures.
- **The collision hook runs once per body, at write-back**. It receives:
  - its stock result: the body's solved velocity and position after all its contacts, what the collision gives it
    "under normal circumstances";
  - its own contact-free state;
  - each contact's other object, point, normal and impulse, so a body touching three things sees all three. They
    come in a fixed order that never rests on the fork's storage order: by the other object's id, then stable shape
    ordinals on both bodies (the shape pair and child index), then a stable manifold and point key. A body may have
    64 shapes [V, pe-physics desc.rs:36], so one pair of objects can touch through several contacts.

  A per-contact share of the position change would be approximate: the solve moves the body through all its contacts
  at once, across the sub-steps. So a hook gets each contact's impulse, never a per-contact position.
- **Stock may be called more than once,** each call paid in fuel. Stock takes its inputs as arguments (the state and
  the time step), so a repeat can mean something, and a hook may feed one result into the next.
  - A collision hook's stock call returns the body's same solved velocity and position every time. It is never a
    re-solve.
  - Nothing edits a contact's shared inputs before the solve, since the other body's response depends on them too.
    This is the coordinator's ruling (R4), following the user's rule that a stock
    object reacts as if hit by a stock one. "Before" the stock call is the hook's own work. A body changes its
    friction, restitution or collision filter through its fields (piece 1), at frame boundaries; the filter is now
    the only way for a custom object not to push stock ones.
- **A step hook wraps the sub-step** ("only substep wrappers for now"). A per-frame hook can't be exact: at 60 Hz the
  step has 4 sub-steps [V, pe-physics config.rs:7], and a per-frame `stock(state)` can't reproduce a sub-stepped solve
  with contacts. Per sub-step, stock is this body's velocity integration for the sub-step (gravity, its forces and
  damping), a pure function of its arguments.
  - Draft 3's other exact form, wrapping the whole step, is set aside. If the per-sub-step form fails S1's exactness
    gate or misses its cost thresholds (10.4), nothing falls back quietly: the user hears it before any other form is
    tried, and before any change to the hook's contract.
- **Where the step hook runs** (10.7 point 7). Each sub-step of the fork starts with a parallel stage that
  integrates the velocities of blocks of bodies [V, box3d-fork solver/solve.rs 323-330]. That stage skips hooked
  bodies. At the barrier after it, before the joints' and contacts' warm start (solve.rs 335), a serial pass runs
  their hooks in a fixed order, and each hook's stock call is its own body's integration. The fork's parallel stages
  are otherwise unchanged, so D2 holds, and the pass runs only in sub-steps where an awake body has a step hook.
  Running the hooks inside the parallel stage, with the same order of charging, is a later optimization, used only if
  S1's cost gate needs it, since its results are the same.
- **Fuel** (10.7 point 7; re-ruled in, R1):
  - **Two caps.** Each hook call has a fuel cap. Each owner has a cap per frame and per group, the unit of agreement
    (M4), and world-authored hooks have one per group. The group cap is per group from the start, so that M4 doesn't
    change the rule after M2: a member that hasn't loaded one region can't know what a player's bodies there used.
    Until M4 the whole world is one group.
  - **What they bound, honestly:** a group cap bounds nothing on a whole machine, since a player's separate objects
    are separate groups. A machine's metered fuel in a frame is at most the sum, over the owner-and-group pairs it has
    loaded, of the smaller of that pair's cap and its hook calls times the per-call cap. M4's cost budget per machine
    counts hooks like any other load. Some CPU falls outside the meter: enumerating contacts, buffering the two
    trajectories' effects, and the native stock fallback.
  - **It is charged in one fixed order:**
    1. sub-step by sub-step, the step hooks;
    2. then the step hooks' calls on candidate A's own trajectories;
    3. then the collision hooks at write-back.

    Within each, bodies go in object-id order, starting from a first eligible body that rotates, so the same bodies
    don't always come last. The rotation is a function of agreed state only (the frame number and the owner's awake
    hooked bodies in the group), the same in a catch-up, and its formula is frozen as simulation semantics before it
    ships. Which body runs out never depends on worker scheduling. Queued writes are applied in a fixed order that
    doesn't rotate (object id, sub-step, call), so two hooks setting one field don't swap winners from frame to frame.
  - **A call that runs out:** the engine applies one stock call on unchanged inputs, whatever the hook did before,
    and that call's changes and queued writes are dropped whole. The results and effects of the hook's earlier
    successful sub-steps stand. Once an owner's fuel for the frame is spent, the rest of their hooks in that group
    and frame give the stock result the same way. The owner gets one notice when exhaustion starts in a group, with
    a count of the frames it lasts, not one every frame.
  - **Effects follow the trajectory actually taken** (R2). Under candidate A a step hook runs on two trajectories,
    and both sets of queued writes and changes to the body's own components are buffered. If the collision hook
    returns the stock result unchanged, the solved trajectory's apply; otherwise the contact-free trajectory's do.
    The hook's result decides, so it is deterministic, and a body that rejects a collision keeps no effects from a
    path it never followed. "Unchanged" is decided on canonical simulation values, with one encoding for a
    quaternion's sign and for zero, and the interface hands the state over and back without a lossy conversion,
    double-precision positions included. Gate 0 covers it through the real interface.
- **How the two hooks compose on one body** (S1 tests the pair, not each hook alone): with candidate A, the step hook
  runs in each sub-step, so from the second sub-step on it sees velocities the contacts changed. The collision hook
  runs once, at write-back.
- **Sleep** (proposed): a hooked body sleeps as stock does, and its hooks don't run while it sleeps. Sleep is judged
  on the velocity the collision hook returned, not the solved one, so a body its hook is still moving isn't put to
  sleep. A script wakes it through an ordinary queued write, as a timed thruster or rising water needs. A null hook
  leaves sleep exactly as stock does.
- **Joints and grabs:** stock in a step hook is force integration only, and joints are solved after it. So a joint's
  effect, a hand's grab included, arrives in the solved change that the collision hook receives. A body with no
  collision hook takes it as stock does, and a held custom object follows the hand unless its collision hook
  discards the solved change. (Draft 3 said the grab came through the step hook's stock result; it doesn't.)
- **Hooks are pure.** A hook reads only its own body, its components and its contacts, and returns values. Writes to
  other objects, spawns and events are queued until after the step. Binding refuses a hook that asks for more.
- **Hooks never see a physics origin's local coordinates.** The interface carries the script-facing position type
  (M2's positions for script authors) or offsets in the body's own space, so a change of origin (M4) changes nothing
  a hook sees.

### 10.3 The pieces, and what each needs

1. **Physics as world state.** The world's gravity and each object's mass, centre of mass, friction, restitution,
   damping, gravity scale and collision filter (which kinds of things it collides with) become fields scripts may
   write. The filter is the only way for a custom object not to push stock ones (10.2). As with every other field,
   only agreed entries change them, at frame boundaries. This lifts world-model.md's "No change mid-session in M1"
   for gravity. Box3D already has the per-body setters [V, box3d-fork body/api.rs, e.g. `body_set_gravity_scale`].
   Owners: WS-world, WS-state.
2. **Step hooks** (10.2). Each sub-step, an object's step hook gets its body's state, may call the stock
   integration, and returns what to apply. An object with no hook takes the stock path and pays nothing. Needs:
   - pe-logic host functions to read a body's state and to call stock;
   - the ordered pass at the barrier after the fork's velocity stage, and the fuel rules (10.2);
   - the purity rule at bind.

   Owners: WS-logic, WS-state.
3. **Collision hooks, and the rule for custom against stock** (10.2). Once a step, at write-back, the custom body's
   hook gets its stock result (its solved velocity and position), its own contact-free state, and each contact's
   other object, point, normal and impulse in a fixed order. It returns its body's final pose and velocity. Needs:
   - in the fork, the solved change withheld at write-back and handed to the hook (candidate A), or S1's result;
   - each contact's impulse kept for the hook;
   - both trajectories' effects buffered until the hook has decided (10.2).

   Owners: WS-state, WS-logic.
4. **World queries for scripts.** Ray, sweep and overlap queries, deterministic, against the agreed state at the
   frame, hitboxes included (piece 14). A controller's ground check, a vehicle's wheels and a fast swing between two
   sampled poses need them. Owners: WS-state, WS-logic.
5. **Joints, motors and colliders moved by logic.** Wheels, hinges and motors over the fork's joints, for vehicles.
   And colliders that logic moves each step (10.7 point 12;, R6). A script's `Transform` write stays a
   teleport: exactly the new pose, velocities kept (replica.md 2.3's `Teleported`). Moving a collider takes a new,
   explicit target verb:
   - the script gives a kinematic body a target pose, and the fork sets its velocities to reach it within the frame.
     pe-physics already has this for hands (`set_target` [V, pe-physics world.rs:589], over Box3D's
     `body_set_target_transform` [V, box3d-fork body/forces.rs:323]);
   - write-back stores the body's actual pose, never a snap to the target. The target persists until it is reached
     or replaced. Within a stated tolerance of the target, the target clears and the body's velocity is zeroed, so
     the collider comes to rest;
   - rotation goes by the current shortest arc each step, in the engine's math. A target that advances past a half
     turn relative to the body's actual orientation can make it reverse direction; the test with a target more than
     45 degrees away covers it;
   - the verb's speed limit and push cap are parameters its author sets, and "no cap" means only that no author cap
     is imposed by default, the hand's included. An author's cap or the fork's own limits make the collider trail its
     target: the fork's maximum linear and angular speeds [V, box3d-fork solver/integrate.rs 158-170], and at most 45
     degrees a step for a target [V, pe-physics world.rs:587-588]. At 60 Hz that is 7.5 turns a second, and a bar
     asked to turn faster falls behind by the excess [I];
   - tests: a translating platform; a capped platform passing an obstacle; a bar whose tip moves while its pivot
     stays still, with a target more than 45 degrees away; and a faster bar's trail.

   A query-only shape needs only queries. Owners: WS-world, WS-state.
6. **Player-written shaders.** Shaders become world objects that each machine compiles, validates and runs under a
   GPU budget. This lifts render.md 2's "User shaders are out of M1". They are visual only, so they never enter
   agreement. GPU time can't be metered like fuel, so S3 chooses how a budget is enforced: static limits, or timing
   queries that cull. That matters most for strangers' shaders. Owner: WS-render.
7. **A per-player agreed input.** Movement intent, buttons and turning (piece 13), as entries in the member's chain,
   predicted by repetition. An unchanged input sends nothing. It is paced by pe-agree's backlog and stamped ahead like
   hands (app.md 3.2). Also:
   - **held and one-shot values** (R5). Held values (movement intent, the smooth-turn stick) are
     repeated by prediction. One-shot actions (a snap turn, a jump, a dash) apply exactly once through prediction and
     rollback: a jump or a dash is a one-shot value that prediction never repeats, and a snap turn travels as the
     cumulative heading the player has asked for, which repeating can't apply twice. The stock controller turns the
     root by that heading's change since its last frame, so a turning platform still carries the avatar round.
     - The heading is a wrapping integer angle, so the change between two values is exact however far it grows.
     - A controller that starts up (at a join, a handover, or a swap of controllers) takes the input's current
       heading as its baseline, rather than turning by all of it at once.
     - The previous requested heading is controller state, so a rollback restores it with the controller.
     - Two consecutive one-shot events (two jumps, two dashes) are each stamped, even when their payloads match:
       "an unchanged input sends nothing" applies to held values only;
   - with roomscale walking the head moves the collider, so the head pose becomes a simulation input;
   - once a controller moves the avatar root, hand poses must be relative to the root, or a correction of the root
     leaves the hands behind. world-model.md's `Input::Hand` carries `poses: Vec<HandPose>`; their frame is unchecked;
   - the input leaves room for more tracked points than the head and hands (feet or hips, for example), which
     nothing in the MVP reads.

   Owners: WS-agree, WS-state, WS-xr.
8. **The default avatar and its controller:**
   - a capsule body with head and hands, under the member's avatar root (world-model.md 3.5). Once the solver
     exists (piece 14), the limbs are to come from deterministic IK, run on the fixed step under rollback from the
     agreed body, head and hand poses (the user: "objedts attached to elswehre on your body can also
     be solid, the ik systm can be deterministic"); the solver's milestone is not placed. A second evaluation per
     display frame, from the newest tracking, would draw the wearer's own limbs without lag, while others see the
     agreed one [I, file 23 v4, 3.1];
   - stock locomotion methods: walking, running, jumping and turning (piece 13). 6DOF flight is not one of them:
     it is a stock flight trinket, equipped over the controller (the user's answers 1a and 5a;
     file 23, 8);
   - the collider kept upright;
   - health's interface, off by default;
   - a root-motion input and a pose output in the controller's interface, unused until piece 14 (M5), so animation
     changes no interface.

   It is built from pieces 2, 4 and 7. Owners: WS-xr, WS-logic, WS-world.
9. **Health, for players and objects:** the template and the common interface (damage, healing, death and display
   events), off by default. A player's health is carried by its controller, and an object's by a health component.
   Owners: WS-logic, WS-world.
10. **Avatars and light avatars:**
    - an avatar becomes a player's saved object, controller included, imported first from glTF and VRM (M5's
      avatars track);
    - light avatars: the format and limits (not yet chosen); showing others' light avatars locally; the automatic converter,
      which runs locally and outside the simulation, and whose output passes the same format check;
    - **the world's avatar setting is a level, not a switch:** how much a visiting avatar may carry, from "any
      avatar" (a new world's default) down to "light avatars only". A level leaves room for the user's
      middle level (fallback, 11-29, for 1.0). A world may also offer its own set of avatars;
    - **light avatars only refuses all brought code:** a brought avatar's modules, and modules on items a player spawns. A brought controller never activates on any member.

    Needs:
    - blob transport, so meshes reach other machines
      (@item:primordial-engine/blob-transport-the-bytes-of-names-and-meshes-ano);
    - skinned meshes in pe-render;
    - VR body tracking from the head and hands;
    - identities (M5).

    Owners: WS-render, WS-xr, WS-world.
11. **Brought code:** a non-admin's modules, such as an avatar's controller or a spawned item's logic, admitted
    through logic.md 6.2a's attestation like any other code. Needs:
    - a joiner that builds every active version first
      (@item:primordial-engine/build-asymmetry-after-m1-a-member-that-can-t-bui);
    - fuel caps per call and per owner and group (10.2), charged in 10.2's fixed order. They give each machine a
      known bound, not a promise that one player's code can't slow the others: a machine's cost grows with the
      hooked bodies it has loaded, which M4's cost budget counts;
    - a cap on build time, and a build cache keyed by the module's hash, since every member compiles each new avatar's
      module. The player uses the default controller until its own activates;
    - **the game world, not its rules**. Brought code runs on every machine and may change anything
      in the game world through gameplay, other players' health and objects included. It can't change the world's
      rules: roles, bans, join rules and the avatar level. Those take an authorized member's signed entry, and logic
      is no member [V, pe-world preset.rs:100]. A world that wants no arbitrary code sets its avatar level to
      light avatars only (piece 10).

    Owner: WS-logic.
12. **GPU particles and instanced details:** player-programmed compute and drawing, visual only. Needs player shaders
    (piece 6) and S3's budgets. A detail's inputs (the surface, a seed, a painted density map) are world data. Owners:
    WS-render, with WS-world for those inputs.
13. **The controller's view, and comfort:**
    - for third person and 6DOF, the controller defines the camera, locally and at the display's
      rate, outside the simulation;
    - comfort belongs to the controller's own logic. There is no engine-wide comfort setting, and a
      custom controller has a comfort mode only if its author writes one;
    - the default controller offers snap or smooth turning, and an optional vignette. The preference and the vignette
      are local. The turn itself rotates the avatar root, which every member steps: the controller's local side turns
      the stick into input by the player's preference, a cumulative heading for snaps and the held stick for smooth
      turning (piece 7), so peers and the replay turn the root the same way. A custom controller may keep its mode
      as controller state instead. Teleport isn't offered for now.

    Owners: WS-xr, WS-render, WS-logic.
14. **Deterministic animation**:
    - **What's agreed:** the animation state (the clip, its time counted in frames, and the blend weights), the root
      track and the hitbox bones. They are world state, in the hash. The full visual pose is sampled locally from
      the agreed state, for display only;
    - **blending** between clips, driven by the controller's own code;
    - **root motion:** the root track's change over the frame, which the controller consumes once, as the avatar's
      movement;
    - **bone hitboxes,** sampled before the step, so the fork sees fixed poses. They are query-only by default:
      queries see them and bodies don't touch them. Solid hitboxes are the author's choice, as colliders moved by
      logic (piece 5). S5 reports what each costs;
    - **VR:** the stock VR body stays the capsule, head and hands, with deterministic IK filling in the limbs (piece
      8). A custom controller may author hitboxes in VR. **Ruled**: solid objects attached to a limb
      follow the agreed skeleton, so each is a collider moved each step to its anchor's agreed pose. Whether a limb
      itself is solid in the stock VR body is not ruled, though the agreed skeleton now makes it possible. The
      avatar work grows by the solver (its milestone not placed): a pure, fixed-iteration solver on pe-core's
      deterministic math, with a golden test on all four platforms (file 23 v4, 3.1). Unsized [I];
    - **clips** come from glTF animations; VRM carries none. A clip plays on the skeleton it was made for: an
      avatar's or item's own clips on its own skeleton, and the stock clips on the stock skeleton. Stock clips don't
      reach other avatars in the MVP: the user forwent animation import for now (10.7 point 8, option (a)). An
      imported avatar with no clips of its own shows IK only. Baking stock clips onto an avatar's humanoid rig
      at import, option (d), is deferred, not ruled out; it would add about 2-3 [I].

    Needs:
    - the sampler built from the start on pe-core's deterministic math (`sin_cos`, `asin`, `acos` and `atan2` [V,
      pe-core dmath.rs:133-271]) and the fork's `nlerp` [V, box3d-fork math_functions/quat.rs:290]; S5 checks it;
    - skeletons and skinned meshes (piece 10), and clips as world data, which reach other machines by blob transport;
    - piece 4's sweep, for a fast swing between two sampled poses;
    - colliders moved by logic (piece 5), for solid hitboxes.

    Owners: WS-state, WS-logic, with WS-render drawing from the same pose.

**Seen through the lens**, and built only where the controller or the hooks need them anyway: input
history visible to hooks, overlap queries (piece 4), and a per-object frame counter.

### 10.4 Spikes, before any dates

**S1, hooks on the CPU** (WS-logic with WS-state; first in M2, before pieces 2 and 3). Two gates, in this order.
Their thresholds are written here, before anything is measured, and aren't moved afterwards. If the
per-sub-step form fails either gate, the user hears it before any other form is tried.
- **Gate 0, exactness, before any cost.** A null definition must give the stock result bit for bit, over 10,000
  frames of the 500-ball pit with every ball hooked, on both machines and at 1, 3 and 8 workers (R7):
  - against the stock world, the same physics image and body states: pe-physics's full-state hash and each body's
    digest (replica.md 2.3). Full roots differ, since which objects carry which script is hashed world state [V,
    logic.md 758-759];
  - across replicas of the same hooked world, the same full roots.

  The pit comes to rest, so this checks sleep too. It is checked for:
  - candidate A with the step hook per sub-step, in the ordered pass (the user's form); candidate B only if A fails,
    and only after the user has heard (above);
  - a body carrying both hooks, and two custom bodies in contact;
  - a working hook, not only a null one: the same roots on both machines and across worker counts;
  - hooks that run out of fuel: the same bodies run out, with the same roots, at 1, 3 and 8 workers, across sleeping
    and waking, and each queued effect is applied once, candidate A's contact-free trajectory included;
  - a body whose two trajectories take different branches and queue different effects: only the effects of the
    trajectory its collision hook chose apply;
  - a collision hook that does unrelated work and returns its stock result, through the real hook interface, lands
    exactly where the null hook does;
  - a ball touching two surfaces whose collision hook accepts stock twice: the collision isn't applied twice, and
    its neighbours' response doesn't change;
  - a compound body touching the same opposing body twice: its hook sees the contacts in the same order at every
    worker count and after a restore.

  A form that fails gate 0 is out.
- **Gate 1, cost, once gate 0 passes.** In release, in a quiet window, with the hooks compiled by Cranelift with
  M1's metering and NaN handling:
  - the measures are step hooks on N bodies (10, 100, 500 and 2,000) and collision hooks at M contacts (100, 1,000
    and 5,000), each as a null definition and as a working hook (a Magnus force, then buoyancy);
  - the pass line is M1's bar on the laptop: in a two-member session, B under 50 % busy with no hold over 2 ticks, at
    the re-simulation depth M1's session runs measured (phase timers). It must hold with 100 step-hooked bodies and
    every contact of theirs hooked, and S2 adds eight controllers to that;
  - awake and resting bodies are reported apart, and so are the ordered pass, candidate A's extra integration per
    custom body, and the cost per hooked body (for the bound in 10.2);
  - the result is the largest N and M that pass. If 100 bodies fail, the user hears it before M2 has dates, with the
    largest count that passes: a cap per world on hooked bodies, or another form.
- **The baseline is known** [V, logic.md 5.2a]: M1's whole physics step compiled to WebAssembly cost 1.65-1.80 ms a
  frame, against 0.31 ms native. A hook is far smaller, but it is called once per body per sub-step.

**S2, the controller under rollback** (WS-state, early in M3). The default controller for eight players, with inputs
predicted by repetition. The pass line is gate 1's, with eight controllers added. Its cases include a sudden position
jump (a dash), and one snap turn across a rollback, which must turn exactly once, on every member and in the replay:
replicas that agree on a double turn fail it.
It reports:
- the cost per player;
- the visible error after a mispredicted input;
- the input's bytes per second, on the 8-12 kbit/s cells and with a VR player.

**S3, the VR GPU budget** (WS-render with WS-xr, before pieces 6 and 12). It measures:
- the M1 world's GPU time per eye at the headset's rate on the desktop;
- the headroom left for particles and for instanced details, as counts;
- the desktop mode on the laptop's integrated GPU.

These set the GPU budgets per world and per player. S3 also chooses how a budget is enforced (piece 6).

**S4, the converter's libraries** (WS-render, a desk survey, before piece 10's converter): mesh reduction and texture
baking under the 100% Rust rule.

**S5, deterministic animation's exactness** (WS-state, with S1 at the start of M2, so that its answer is in before
M3-M5 have dates). A tiny built-in rig, with two clips, a blend and a looping clip:
- it rolls back through a blend and through a clip's loop, and compares the root's displacement and the bone
  transforms on Windows, on Linux and in the offline replay. The pass line is the same bits everywhere, after the
  rollback and re-simulation too;
- the animation state (the clip, time counted in frames, the weights) is hashed world state;
- it measures the cost under eight players' rollback, sampling the whole skeleton against only the root and the
  hitbox bones, and query-only against solid hitboxes.

The sampler uses the engine's own math from the start (piece 14), so a failure means finding the operation that
differs.

### 10.5 Placement in M2-M5

| Milestone | Adds | Size [I] |
|---|---|---|
| M2, authoring in depth | S1 and S5; pieces 1-5 (physics as state, step hooks, collision hooks with the custom-against-stock rule, world queries, joints, motors and colliders moved by logic); S3, then piece 6 (player shaders) | 20-31 |
| M3, sessions that survive real life | S2; piece 7 (the per-player input with the head, root-relative hands, and held and one-shot values), pieces 8, 9 and 13 (the default avatar, its controller with a root-motion input and a pose output, its view and comfort, health for players and objects); piece 12 (GPU particles and details), by WS-render in parallel; hooks with eight members, as acceptance | 13-21 |
| M4, regions | D58's local physics origins, which M4's section now names: origins per group in agreed state and through rollback, write-back and queries per group, re-centring, the rule for which origin wins and the refusal when none fits (4-6; file 11's estimate for regions doesn't itemise origins [V]); a write aimed at a frozen place, kept and applied in its catch-up under two limits (1-2; the user's answer, 10.7 point 10); what M2 and M3 add, as region cases, fuel per group and the catch-up's rules included (1-2). A wording change: a world limits locomotion by limiting avatars | 6-10 |
| M5, the platform | Pieces 10 and 11 (avatars as saved objects, light avatars and the world's avatar level, the converter after S4, brought code with its build cap and cache, and custom controllers with health logic); piece 14, deterministic animation; region cases for its own pieces | 18-28 |

Against draft 4: S5 moves from M3 to M2 (1-2), piece 5 gains the target verb (about 1), M4 gains D58's origins and
the frozen-place write, and M5 gains its region cases (about 1). Against draft 5, D58's origins grow from 2-3 to 4-6,
since file 11's estimate for regions doesn't itemise origins. M5 carries no retargeting: the user deferred point 8's
option (d), which would add about 2-3 if it's taken up later.

**Demos:**
- **M2:** an agent writes a hook that makes a spun ball curve, and one that makes a raft float.
- **M3:** eight players walk and jump with the default controller, and fly with the stock flight trinket, through
  rollback over thin links.
- **M5:** a friend brings an avatar with its own controller into a world that allows it. In a world that allows only
  light avatars, the same friend appears as their light avatar. Two players fight in third person with animated avatars, and
  a swing's bone hitbox lands the same on both machines and in the replay.

**Acceptance**, each with a red control that must fail:
- an object with no hook steps exactly as the stock physics does today;
- a null-definition hook, step or collision, gives exactly the stock world's physics image and body states (gate 0);
- a hooked world gives the same roots on every member and in the offline replay;
- binding refuses a hook that writes directly to another object; writes to other objects are queued, and allowed;
- a hook call out of fuel gives one stock call's result on unchanged inputs, its earlier sub-steps' results and
  effects stand, the same bodies run out at every worker count, and the owner gets one notice when exhaustion
  starts in a group, with a count;
- a body whose two trajectories queue different effects applies only those of the trajectory its collision hook
  chose, and a collision hook that returns its stock result after other work lands where the null hook does;
- a ball touching two surfaces whose collision hook accepts stock twice gets the collision once, and its neighbours
  respond as they would with no hook;
- when a custom object hits a stock one, the stock one moves as the solve gives it, and the custom one's hook gets
  its solved result and each contact's impulse each step while they touch;
- particle and detail programs can't change the simulation: they have no path that writes to it;
- a player restricted to light avatars shows others only the light avatar;
- in a world set to light avatars only, a module on an item a player spawns is refused, and no brought controller
  activates on any member;
- brought code that tries to change a role, a ban, a join rule or the avatar level is refused on every machine;
- one requested snap turn turns exactly once through prediction and rollback, on every member and in the replay
  (S2's case, kept as a test);
- animation gives the same bones and hitboxes on every member and in the offline replay, through a rollback across a
  blend and a clip's loop (S5's check, kept as a test).

**Regions, in M4**, each with a red control:
- a hooked body frozen and thawed with its chunk gives the same roots as one that stayed loaded, for the same inputs
  and number of simulated ticks, within the world's missed-time limit. Past the limit, the world's frame stamp skips
  ahead over the frames not simulated. Nothing promises a per-object count of skipped time; what an author's
  cooldowns do over the gap is the author's choice;
- **the catch-up's fuel** (10.7 point 9): each simulated frame charges the per-group cap, as a live frame does. The
  meter only paces the work, so a thaw that needs more than its metered thread allows finishes later, never
  differently. The catch-up's interval is fixed at the return and published at an agreed cut, and tiny and large
  worker slices give the same result, running out of fuel included. Until the catch-up is agreed, an arriving player
  sees the place as it froze. A catch-up's hook work is bounded by the missed-time limit times the per-frame caps
  summed over the owners and groups there, each group's world budget included; under "no limit" it is unbounded, and
  the setting says so;
- a player's fuel in one group doesn't depend on whether another group, with more of their hooked bodies, is loaded,
  and the rotation and the fuel order are the same across a handover;
- a write aimed at a frozen place, from a hook or any script, has one outcome on every machine (10.7 point 10, the
  user's answer): stamped within the missed-time limit, it applies at its frame during the catch-up; stamped in the
  gap past that limit, at the catch-up's end, in stamp order; past the queue cap, it is refused with an event the
  script sees. Member range checks apply too;
- a player handed over across a region boundary with non-default health, and with an input that a replay needs,
  keeps both, and the input is applied exactly once;
- **D58** (M4, "Physics origins"): two groups more than 10^6 m from the world's first physics origin collide, are
  handed over and replay, with equal roots on every replica. When two groups with different origins touch, a fixed
  rule picks the origin, the same under rollback. Two cases are tested apart: a body that passes its group's guard
  stops and resets (world-model.md 4.3), and a merge with no common representable frame is refused before the
  transfer.

**Regions, in M5**, for M5's own pieces: a brought controller crossing a region boundary, animation across a freeze
and a thaw, and light avatars under avatar culling.

### 10.6 The MVP boundary

The user ruled "Keep M4 in the MVP". **The MVP is M2, M3, M4 and M5, in that order, and ends with
M5.** With M4 kept, huge worlds and culling by size, avatar culling included (R16, R17), are in the MVP. It ends with
M5, not sooner, because:
- **strangers day one needs M5:** its people (identities, invites, live vouching and bans) and its engine releases;
- **controllers, health and brought code ride on avatars,** and avatars are M5's.

Huge worlds keep their physics precision far from the start. D58 (design.md 25.12, settled by the user) gives each
simulated group its own physics origin, with Box3D in double precision, and M4 carries it (M4, "Physics origins";
@astra-deliberator's find). Draft 4's note that physics stops 10^6 m from one origin described M1's
single origin, not the MVP.

### 10.7 Open points

**Answered by the user**. 10.1 lists the answers. Points 6, 8 and 10
are the user's; the rest are the coordinator's rulings.

**Ruled by the coordinator, after both deliberators**.
10.2-10.6 apply the rulings:
- **1.** stock may be called more than once, each call paid in fuel; the collision hook runs once per body, at
  write-back, and returns the final pose and velocity; no pre-solve edits, so piece 1 gains a collision filter;
- **2.** the stock controller turns by snap or smoothly, as agreed input, with a local vignette; a snap applies exactly
  once, as a cumulative heading; no teleport for now;
- **3.** animation goes in M5, with S5 before any dates, beside S1;
- **4.** what's agreed is the animation state, the root track and the hitbox bones; hitboxes are query-only by default;
- **5.** M4's acceptance carries the hooks and controllers, within the missed-time limit, and M5's carries its own
  pieces;
- **6.** a new world allows any avatar (the user's answer);
- **7.** the step hook runs in an ordered serial pass at the barrier after the velocity stage; fuel is capped per call
  and per owner and group, charged in a fixed order with a rotating start, and effects follow the trajectory the
  collision hook chose;
- **9.** a thaw's meter only paces its catch-up, which charges fuel per simulated frame;
- **11.** D58's origins per group, with the guard per group (below);
- **12.** colliders move by an explicit target verb with the author's caps, and write-back keeps their actual pose.

**Answered by the user on 2026-11-18, 16:35Z**, option (a) for each:
- **8. Stock clips don't reach other avatars in the MVP:** "we'll forgo animation import for now". A clip plays on the
  skeleton it was made for. In practice, an imported avatar with no clips of its own shows IK only, and can't
  use the stock walk, run or attack clips.
  - Deferred, not ruled out: option (d), stock clips baked onto the avatar's mapped humanoid rig once, at import,
    outside the simulation, and shipped as the avatar's own clips, the same bytes for the simulation and the display.
    About +2-3 to M5 [I]; every avatar would then carry its own copy of each stock clip. Both deliberators prefer
    this form if retargeting comes later.
  - Retargeting inside the deterministic sampler stays out.
- **10. A write aimed at a frozen place is kept and applied later:** "Keep and apply later". It comes from a hook or
  any script. M4's spectrum records an influence where machines hold both ends, and nobody holds a frozen place, so
  the write waits for the place's catch-up, through a bounded queue. Two separate limits apply:
  - **the missed-time limit:** a write stamped within it applies at its frame during the catch-up, keeping stamps and
    order; two writes coalesce only when no read, side effect or permission check between them could tell them
    apart. A write stamped in the gap past that limit applies at the catch-up's end, in stamp order;
  - **the queue cap:** past it, further writes are refused with an event the script sees. Additive effects are capped
    too.

  Pending writes are hashed and saved, and permissions are checked when a write is applied. Code an agent installs
  can then write to far frozen places, which fits "Game world only". Member range checks stay. The other option,
  (b), refusing the write, was not chosen.

**For the plan, settled by the spikes or later:**
- R15 is superseded (5.2).
- Light avatar limits aren't chosen: skinned meshes, materials, texture sizes, the file size, and whether the skeleton
  is the stock one.
- Per-player budgets for brought code (fuel), world-authored hooks' budget and GPU programs' budgets: values after S1
  and S3.
- A group too wide for its own origin (point 11): under D58 a body still can't be more than 10^6 m from its group's
  origin on any axis [V, pe-physics desc.rs:15; pe-replica replica.rs:760], so with a suitable origin a group may
  span up to 2 x 10^6 m along an axis. A group's origin is re-centred as the group moves, which D58 makes
  physics-neutral, so the guard binds only a group that is itself that wide. Two cases stay distinct: a body that
  passes its group's guard stops and resets (world-model.md 4.3), and a merge with no common representable frame is
  refused before the transfer. It is a plan note, not a user question.
- The three avatar levels are a post-MVP idea, not authorized. Piece 10 keeps room for them.

## Appendix A. A sketch of the seams (v0 is fixed in M0)

A sketch, not code: names and shapes only. WS-seams fixes v0 from the owners' proposals, which are in their
specifications: @world-model's (S1, S2, S5), @diverge-eng's (S2-S5), @harness-eng's (S1-S3), @xr-eng's (S5) and
@iter-bench's (S2, S3, S5). Where they differ from this sketch, they decide v0.

```rust
// S1 Entries
pub struct Hash(pub [u8; 32]);            // BLAKE3; the only hash type
pub struct WorldId(pub Hash);             // the genesis hash; bound into every signature
pub struct ObjectId(pub u128);            // world-scoped
pub struct DomainId(pub u64);             // one per world until M4; then one per group of things in contact
pub struct LineId(pub Hash);              // a world line; a new one when a line re-founds its membership
pub enum Class { Input, Edit, Governance, Protocol }
pub struct Entry {
    pub author: MemberId, pub seq: u64, pub prev: Option<Hash>,
    pub domain: DomainId, pub stamp: Frame, pub class: Class,
    pub payload: Bytes,                   // decoded by the class's owner
}
pub struct SignedEntry { pub entry: Entry, pub sig: Signature }   // signs (world, entry)

// S2 Replica: one domain's deterministic state machine; object-safe
pub trait Replica {
    fn step(&mut self, frame: Frame, ordered: &[SignedEntry]) -> Vec<Outcome>; // Applied | Refused(reason)
    fn save(&mut self, group: GroupSel) -> Root;     // cheap: structural sharing; the whole domain or one group
    fn restore(&mut self, group: GroupSel, root: &Root);
    fn step_group(&mut self, group: GroupId, frame: Frame, ordered: &[SignedEntry]) -> Vec<Outcome>;
    fn root_hash(&self) -> Hash;
    fn node_hash(&self, path: &TreePath) -> Option<NodeHashes>;  // the subtree-hash exchange
    fn permits(&self, who: MemberId, what: Permission) -> bool;  // governance is in the hashed state
}

// S3 Agreement: sans-IO
pub trait Agreement {
    fn submit(&mut self, local: Entry) -> SignedEntry;
    fn receive(&mut self, from: PeerId, msg: &[u8]) -> Result<(), Fault>;  // never panics
    fn tick(&mut self, now: HostTime) -> Vec<Outgoing>;    // the frame comes from pe-net's sans-IO clock
    fn hold_votes_from(&mut self, frame: Frame);           // until this machine's build is ready (Q3)
    fn to_simulate(&self, from: Frame) -> Vec<&SignedEntry>;   // final + unconfirmed, in agreed order
    fn final_cut(&self) -> &Cut;          // height, frame, last entry per author, state hash, line id, votes
    fn events(&mut self) -> Vec<Event>;   // shares one trace vocabulary with the model
}
// The merge: one pure function in pe-diverge, called by pe-agree
pub fn merge(base: &Root, ours: &FinalFrontier, theirs: &Branch, rules: &Rules) -> MergeResult;

// S4 Transport: sans-IO queues over QUIC
pub enum Lane { Protocol, Action, Pose, Repair, Bulk }   // priority order
pub trait Transport {
    fn send(&mut self, to: PeerId, lane: Lane, bytes: Bytes);   // an unsent Pose is superseded
    fn poll(&mut self) -> Option<(PeerId, Bytes)>;
    fn link(&self, peer: PeerId) -> LinkStats;
}

// S5 Frame view: published once per frame, read-only; no GPU types
pub trait FrameView {
    fn frame(&self) -> Frame;
    fn time(&self) -> HostTime;           // the shared time base
    fn objects(&self) -> &[ViewObject];   // id, simulated pose, drawn pose, shape, appearance, own-hand and held flags
    fn rig(&self) -> RigTransform;        // the local player's rig, for cameras and late-latched hands
    fn effects(&self) -> &[EffectEvent];  // keyed by the causing event, so a replay never repeats them
}
pub struct HandInput { /* in the rig frame: hand, source, sampled_at, tracked, pose, velocities, grip,
                          closed, discontinuity; pe-xr's proposal */ }

// S6 WorldApi
pub trait WorldApi {
    fn schema(&self) -> Schema;
    fn query(&self, q: Query) -> QueryResult;
    fn apply(&self, tx: Transaction, mode: Mode) -> ApplyResult;   // Live | DryRun | (M2) InFork
    fn watch(&self, filter: Filter, cursor: Cursor) -> Changes;
    fn history(&self, q: HistoryQuery) -> History;                 // and revert
}
```

## Appendix B. Where file 14's divergence catalogue lands

File 14 (section 2) lists the ways the world line diverges. Each row gets a scenario (section 4.5).

| Rows | Kind | Systems that bring it back | Owners | Milestone |
|---|---|---|---|---|
| P1, P2 | Late remote actions; guessed remote hands | Rollback and replay; the display layer's blending; dead reckoning extended to orientation | WS-state, WS-render, WS-net | M1 |
| P3, P4 | A lost grab; a stale edit | The soonest wins; a soft release with a cue; a refusal naming the winner, with an offer to re-apply | WS-world, WS-render, WS-api | M1 |
| P5, P9 | An action dropped as late; clock drift | Gradual clock steering; the drop told plainly | WS-net, WS-render | M1 |
| P6, P6b | Someone's code change compiling here (Q3) | Inside the window, replay from the agreed frame (M1); past it, the world-line merge with main (M2) | WS-logic, WS-diverge | M1, M2 |
| P7 | Entering an area whose state has not arrived | The last known state at once; fetch only what differs; fade in | WS-regions, WS-render | M4 |
| P8 | A per-player script acted on a guess later undone | Effects name what they read and are refused if stale | WS-logic | M2 |
| S1 | A slow member far behind | It keeps its vote; cuts wait for a quorum, not for it; its view follows by state at cuts; past 2 s, it merges with the main line | WS-agree, WS-diverge | M3 |
| S2, S3 | A split; too few for a quorum | Unconfirmed play for up to a minute, then a git-style merge under witnessed order, or the sides become branches that each re-found their membership; re-merging later by choice | WS-agree, WS-diverge, WS-world | M3 (re-merging, M5) |
| S4 | A crash and return, or a new joiner | State at a cut plus the recent log; watch first, act when caught up | WS-agree, WS-world | M1 (joining), M3 |
| F1, F3, F6 | Physics or builds that differ; different engine versions | Guards at connection and start-up; the hash tree; the repair ladder; the fault bundle | WS-net, WS-diverge, WS-world | M1 |
| F2 | A logic module that behaves differently on two machines | Metering in the module's bytes; logic state and module versions in the hash | WS-logic, WS-world | M1 |
| F4 | Memory or disk corruption | The background self-check; the repair ladder | WS-diverge | M3 |
| F5 | State outside the hash | Nothing that matters stays outside: governance, claims, logic state and module versions are all hashed | WS-world | M1 |
| F7 | Equivocation, or false state for a newcomer | Two versions of one entry prove against their author; newcomers fetch by a quorum-signed hash | WS-agree | M1-M3 |
| F8 | A protocol defect | The model first, and properties; no aborts | WS-model, WS-harness | M0 onward |

## Appendix C. Sources

- Review: `<notes>` files 00-18, and `appendix/evidence/` (the probes and their logs).
- Later files of the review: `fable-reviewer/review/`, files 19-22.
- @design-reviewer's read of b610464: `design-reviewer/read-refound-plan-b610464.md`.
- The user's rulings and the coordinator's: `<notes>`, cited by message id above.
- Docket: the 25 live items listed in section 7, read on 2026-11-10.
- Repository: main 757219f; `Cargo.toml`; `crates/`, `spikes/`, `tools/`, `scripts/`, `docs/`.
