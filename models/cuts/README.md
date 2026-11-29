# models/cuts: model v0 of agreed cuts

The rules of agreed cuts (re-founding plan, docs/refound-plan.md 4.4; file 11, 3.3), written as a
[Stateright](https://crates.io/crates/stateright) model and checked exhaustively at small sizes, so pe-agree's code
follows a checked model (WS-model, M0). It is its own cargo workspace and is not part of the engine's build.

```
bash <team folder>/heavy.sh cargo build --release          # in models/cuts (its own workspace)
bash <team folder>/heavy.sh target/release/cuts-model.exe --threads 4 [check names...]
```

`cuts-model` runs every check (or the named ones) and exits non-zero if any outcome differs from its expectation:
a base check must hold every property and find every example; a control must give a counterexample. Each control's
counterexample is printed as its action trace, shortened by a shrinker (drop steps while the property still breaks).
Progress goes to stderr.

**Three kinds of search,** each labelled in the results:
- **Exhaustive:** Stateright's depth-first search over the whole reachable space (it keeps only fingerprints; its
  breadth-first search keeps the whole frontier and ran out of memory).
- **Bounded:** every behaviour of at most N steps, by `src/bounded.rs`: depth-first, keeping each state's
  shallowest depth and expanding a state again when a shorter path reaches it. Stateright's own depth bound is not
  exhaustive up to the bound (its visited mark hides a state first met at the bound), and its bounded breadth-first
  search ran out of memory at depth 17 for n = 4. Used where the full space does not finish: the n = 4 Byzantine
  space passed 184 M states, and the n = 3 four-view space 110 M, without finishing.
- **Random walks** (seeded, Stateright's simulation): only as an extra probe past the bound; a walk that breaks a
  property is a counterexample all the same, but no walk proves one holds.

## The rule modelled

- **Members and quorum.** n members, fixed membership. The quorum is D80 (b)'s (coordinator ruling, 2026-11-10):
  t = floor((n-1)/3), q = floor((n+t)/2) + 1. n = 3: q = 2, t = 0; n = 4: q = 3, t = 1.
- **Entries.** Each author signs a chain: seq, prev (the entry it follows), frame stamp, author, and the line id (pe-seams' name for the world's line; the world id in the plan)
  (bound into the signed bytes). A cut at height h covers stamps below `3h` (cuts on a fixed cadence of K = 3 frames).
- **Views and proposals.** Views 1, 2, ... are led in a seeded rotation. The leader of view v proposes a block: its
  parent (a certified block) and a cut naming, for each author, the last entry covered. A cut extends its parent's.
  The proposal carries the entries it covers.
- **Votes.** A member votes at most once per view, and only for a proposal of its current view whose cut it has
  checked: each author's newly covered segment links back to the parent's entry, every entry is signed by its author
  for this line, and is stamped below the cut's frame. q votes for a block are its certificate (QC).
- **Timeouts and the lock.** A member that gives up on a view sends a timeout carrying its highest QC, and stops
  voting in that view. q timeouts are a timeout certificate (TC) and move everyone to the next view. A proposal that
  does not extend the previous view's QC must carry a TC, and a member votes for it only if its parent is at least as
  high as the highest QC in the TC (the lock).
- **Finality (two-chain).** A block is final when its child, proposed in the very next view, is certified.
- **Verdicts** (coordinator: only a covered entry can be void). Entries a final cut newly covers take
  effect in chain order. One is void if stamped strictly below an earlier stamp in its author's chain (an equal stamp
  is valid, ordered by seq), or below the previous cut's frame (late). An uncovered entry stays pending: held, never
  applied, until a cut covers it. An entry whose (author, seq) a final cut covers with another entry is void (a fork).
  A member that lacks an earlier entry of a covered chain holds the later one as pending, and no basis for a vote.
  (The replica may still predict it, flagged unvalidated; the model has no replica.)
- **Fetch by name.** A member reports a cut final only once it holds every entry the cut covers; at least one honest
  voter holds each, so the fetch succeeds. Modelled as done at the commit.

The plan's "members vote with one hash in their next acknowledgement, and a quorum makes the cut final" leaves open
how a skipped proposer is survived without two quorums for different cuts; the two-chain rule with a lock (the
chained-HotStuff family: Jolteon, DiemBFT v4) is how v0 fills that gap, and the NoLockRule control shows the lock is
needed.

## Faults and the network

- **Network.** Every message sent stays in a set and may be delivered to anyone any number of times, in any order,
  or never: delay, reordering, duplication and loss.
- **Author fault** (member 0): runs the cut protocol but signs a fork of its seq 1, an entry back-dated below its
  predecessor, an entry forged in member 1's name, an entry signed for another line (another world), and sends any of them to any
  member at any time, or withholds them.
- **Byzantine** (member 0, n >= 4 only): author faults, plus its vote counts for every block (it equivocates), it
  times out with any certificate, and as leader it proposes any block on any certified parent with any valid
  justification and any cut, to each member separately.
- **Silent** (member 0): sends nothing.
- **What each check carries.** To keep each state space checkable, chain faults (fork, back-date) and signature
  faults (forge, replay) are checked in separate n = 3 runs, each with its controls. The n = 4 Byzantine checks
  are about quorums and locks: they carry no honest entries, and the Byzantine member's one entry reaches others
  only inside its proposals, where it tells its equivocating blocks apart.
- **Root.** Abstract, one bit: right, or wrong at one fault-injected honest member (`corrupt`). Votes are over
  (block, the voter's root), a certificate needs q votes for the same pair, and a member that sees a quorum certify
  a root it did not compute raises RootSplit.
- **Liveness profile.** Messages between protocol members are never lost, and timeouts fire only when every
  protocol member has nothing left to do (the network has settled, standing in for "after the timeout"). An end
  state is one where no honest member can make a step, whatever the faulty member has done or withheld; every end
  state must have a final cut at every honest member.

## Properties

| Property | Statement |
|---|---|
| agreement | Any two honest members' final blocks are on one chain (no two different cuts final at one height) |
| validity: chains | Every final cut's newly covered segments link to the parent's, are signed by their author for this line, and are stamped below the cut's frame |
| validity: void set the same everywhere | Per cut: any two honest members holding a cut as final reach the same verdict on every entry it covers, effective or void, with none left pending |
| no final frame undone | Every verdict an honest member has reached is the one the whole chain gives, so later entries never change it (D-1 as a property); and final cuts only extend |
| liveness | (liveness profile) every end state has a final cut at every honest member |
| examples (sometimes) | a cut is final; a faulty author's entry takes effect; an honest entry is void (late) |

## Checks and controls

Run on 2026-11-11 at 6f168e3f (4 threads, idle priority under heavy.sh; output in `results/v0-run.txt`). "States" are
unique states; "generated" counts every visit; seconds are wall clock on a shared machine.

**What is exhaustive and what is bounded.**
- **Exhaustive** at n = 3 with one author-faulty member, over one final cut (2 views, timeouts free): n3-chain and
  n3-sig check agreement, validity (chains and void sets) and no final frame undone, with every fork, back-date,
  forgery, replay and withholding of the faulty member's entries. This is the plan's M0 acceptance (agreement,
  validity, "no final frame undone", at three members with one faulty author); the d1 mutation gives its
  counterexample on the same configuration.
- **Exhaustive** with a silent member (n3-crash, 4 views), with a fault-injected replica (n3-root), and every
  liveness check.
- **Bounded** where the full space does not finish: n = 3 over 4 views (every behaviour of up to 20 steps; the full
  space passed 110 M states), n = 3 two content cuts deep (16), and every n = 4 Byzantine safety check (18; the full
  n4-byz space passed 184 M states). The quorum and lock controls give their counterexamples within the same bound
  (15 and 17 steps), so the bound reaches the attacks those rules exist for. n4-byz-chain is a light check at 14:
  chain faults are exhaustive at n = 3, and at n = 4 the Byzantine member's forked and back-dated cuts multiply its
  proposals (depth 16 passed 211 M states).
- **Random walks** (120 s each, seeded) on the two quorum twins reach depth 45-46 and find nothing.

**Fast profile** (for the gate, about 2 minutes): `cuts-model n3-chain n3-sig n3-crash n3-chain-live n3-crash-live
n4-byz-live n4-crash-live n3-root bound-n3-byz ctl-d1 ctl-unchecked ctl-quorum ctl-nolock ctl-nosig ctl-noroot
ctl-notimeout`. The bounded n = 4 checks take 1-17 minutes each and are for milestones.

| Check | Configuration | States | Generated | Depth | Seconds | Result |
|---|---|---:|---:|---:|---:|---|
| n3-chain | 3 members, one author-faulty with chain faults (forks, back-dates, withholds), safety | 13,223,520 | 102,593,905 | 33 | 28.0 | OK: all properties hold; examples found |
| n3-sig | 3 members, one author-faulty with signature faults (forges, replays), safety | 22,979,264 | 183,079,681 | 33 | 62.1 | OK: all properties hold; examples found |
| n3-crash | 3 members, one silent, 4 views (consensus: agreement through timeouts), safety | 8,614 | 23,215 | 28 | 1.0 | OK: all properties hold; examples found |
| n3-author-v4 | 3 members, author-faulty, 4 views (consensus; its full space passed 110 M states), safety | 53,961,546 | 272,224,274 | 20 | 172.1 | OK: (every behaviour of up to 20 steps) all properties hold; examples found |
| n3-chain-live | 3 members, author-faulty, chain faults, liveness | 15,048 | 75,917 | 28 | 1.0 | OK: all properties hold; examples found |
| n3-crash-live | 3 members, one silent from the start, liveness | 28 | 43 | 16 | 1.0 | OK: all properties hold; examples found |
| n3-chain-h2 | 3 members, author-faulty, chain faults, two content cuts deep, safety (depth 20 passed 247 M states without finishing) | 69,367,491 | 553,243,669 | 16 | 280.2 | OK: (every behaviour of up to 16 steps) all properties hold; examples found |
| n4-byz | 4 members, one Byzantine (equivocates votes, timeouts and proposals), safety | 65,689,946 | 356,708,986 | 18 | 201.0 | OK: (every behaviour of up to 18 steps) all properties hold; examples found |
| n4-byz-chain | 4 members, Byzantine with chain faults (fork, back-date) inside its proposals, safety; a light check (depth 16 passed 211 M states; chain faults are exhaustive at n = 3) | 70,270,241 | 390,817,337 | 14 | 180.2 | OK: (every behaviour of up to 14 steps) all properties hold; examples found |
| n4-byz-live | 4 members, Byzantine, liveness | 164,161 | 655,369 | 27 | 1.2 | OK: all properties hold; examples found |
| n4-crash-live | 4 members, one silent, liveness | 80 | 179 | 24 | 1.0 | OK: all properties hold; examples found |
| n4-byz-v4 | 4 members, Byzantine leads view 3 of 4 (the lock's case), safety | 216,739,069 | 1,804,077,838 | 18 | 1043.5 | OK: (every behaviour of up to 18 steps) all properties hold; examples found |
| n3-root | 3 members, author-faulty, member 2's replica computes a wrong root, safety | 692,420 | 4,021,834 | 30 | 2.1 | OK: all properties hold; examples found |
| n4-root | 4 members, Byzantine, member 3's replica computes a wrong root, safety | 23,060,008 | 119,371,277 | 18 | 70.0 | OK: (every behaviour of up to 18 steps) all properties hold; examples found |
| n4-byz-v4b | twin of ctl-quorum: 4 members, Byzantine leads view 1 of 4, safety | 89,681,578 | 438,606,488 | 18 | 260.2 | OK: (every behaviour of up to 18 steps) all properties hold; examples found |
| walk-n4-v4 | twin of ctl-quorum, unmutated, random walks for 120 s | 93,213,846 | 93,213,846 | 46 | 120.1 | OK: (random walks) all properties hold; examples found |
| walk-n4-v4-lock | twin of ctl-nolock, unmutated, random walks for 120 s | 88,802,616 | 88,802,616 | 45 | 120.1 | OK: (random walks) all properties hold; examples found |
| bound-n3-byz | 3 members, one Byzantine: t = 0, agreement must fail (why n >= 4) | 30,201 | 110,344 | 31 | 1.0 | OK: counterexample as expected: "agreement" (13-step trace after shrinking) |
| ctl-d1 | d1: vote without validating each chain in order | 97,846 | 482,225 | 32 | 1.0 | OK: counterexample as expected: "no final frame undone" (9-step trace after shrinking) |
| ctl-unchecked | accept the proposer's cut unchecked | 492,370 | 2,684,545 | 38 | 2.0 | OK: counterexample as expected: "validity: chains" (7-step trace after shrinking) |
| ctl-quorum | quorum one too small: split-brain | 83,573 | 273,893 | 18 | 10.0 | OK: (every behaviour of up to 18 steps) counterexample as expected: "agreement" (15-step trace after shrinking) |
| ctl-nolock | vote ignoring the timeout certificate's highest certificate | 5,356,583 | 29,491,245 | 18 | 20.0 | OK: (every behaviour of up to 18 steps) counterexample as expected: "agreement" (17-step trace after shrinking) |
| ctl-nosig | no own-hands / world-id signature check | 60,641 | 273,508 | 32 | 1.0 | OK: counterexample as expected: "validity: chains" (8-step trace after shrinking) |
| ctl-noroot | votes carry no root: a diverged replica confirms without learning it | 114,709 | 434,069 | 33 | 1.0 | OK: counterexample as expected: "root: a diverged replica learns it at the cut" (12-step trace after shrinking) |
| ctl-notimeout | no timeouts: a faulty proposer stalls the line | 1,513 | 4,802 | 17 | 1.0 | OK: counterexample as expected: "liveness: every end state has a final cut at every honest member" (0-step trace after shrinking) |


**The controls' counterexamples** (shrunk; full traces in `results/v0-run.txt`):
- **d1** (9 steps): the faulty author sends member 1 its back-dated entry and withholds the one before it; the cut
  covering the back-dated entry becomes final, and member 1, judging it alone, holds it effective; the whole chain
  makes it void. This is review D-1 as a property.
- **NoLockRule** (17 steps): a block is final at member 1 through views 1 and 2; the Byzantine leader of view 3
  proposes from genesis with a timeout certificate whose highest certificate is that block; members vote for it
  anyway, its child in view 4 is certified, and member 3 finalizes the conflicting block.
- **QuorumOneTooSmall** (15 steps): two quorums of 2 that share only the Byzantine member finalize different cuts.
- **The n = 3 bound** (13 steps): the same split with a quorum of 2 at t = 0. One equivocating voter at n = 3 is
  beyond what the quorum rule tolerates; it is why Byzantine members are modelled at n >= 4 only.

## v0.1 (coordinator conditions, @design-reviewer)

Results in `results/v0.1-run.txt` (24 checks at 7f2ee241, all as expected), `results/v0.1-frames-fast.txt` (n3-sig at
65792c74) and `results/v0.1-n2.txt`.

- **The proposer names each cut's frame** (condition 4). In v0 the cut at height h had frame 3h. Now an honest
  proposer names its parent's frame + K or + 2K (catching up after a stall), and the Byzantine proposer names + 1, + 2,
  + K or + 2K. A voter accepts a frame above the parent's and at most 2K above it. A cut covers stamps below its own
  frame, and an entry it covers is late if it is stamped below the parent's frame. A new property: frames only rise
  along a final chain, and nothing takes effect below an earlier final frame. Its control, **ctl-noframe** (voters
  accept any frame), breaks it in 7 steps; its twin **n4-byz-frames** holds for every behaviour up to 12 steps
  (9.0 M states). n3-chain is still exhaustive, at 45.3 M states (v0: 13.2 M), and so is n3-sig, at 76.6 M.
  - The lock checks (ctl-nolock, n4-byz-v4, walk-n4-v4-lock) keep fixed frames (`fixed_frames()`). Their attack is
    on certificates, and the Byzantine frame choice made ctl-nolock's 18-step space too big to search in 10 minutes
    (over 95 M states without reaching the split). With fixed frames, ctl-nolock gives its split in 30 s. This loses
    nothing the lock faces (@design-reviewer): the frame check is one more conjunct in `cut_ok`, so
    it only removes votes and can't make a certificate that wasn't there; the Byzantine member already makes distinct
    blocks in one view through `adversary_cuts`, so distinct frames add no new kind of equivocation; and the only new
    honest behaviour, + K against + 2K, is one the lock attack doesn't use.
  - **v0.2: every n = 4 quorum, lock and root check now uses fixed frames** (n4-byz, n4-byz-chain, n4-byz-live,
    n4-root, n4-byz-v4b, walk-n4-v4, ctl-quorum, and the controls built on `n4`). With the Byzantine member also
    choosing frames, n4-byz passed 454 M states at 18 steps in 33 minutes without finishing (integration run on
    6259b77c, 2026-11-11; v0 finished at 65.7 M). The argument above covers these checks too. The Byzantine frame
    choice keeps its own checks, n4-byz-frames and ctl-noframe, and honest proposers still choose frames in every
    n = 2 and n = 3 check.
  - **`FRAME_STEP_MAX` (parent + 2K) stands for "up to the voter's present".** It is not pe-agree's rule: a bound
    relative to the parent would need dozens of cuts to catch up after a 10 s stall, and a link whose round trip
    exceeds it would fall behind without limit. The upper bound's real job is to stop a proposer naming a frame in
    the voters' future, which would void as late the honest entries stamped below it but not yet sent. The model has
    no clock, so it can't tell that attack from honest lateness ("an honest entry is void (late)" is a witness of
    both); it checks only that frames rise and that late is measured from them. pe-agree's rule: above the parent's
    frame, and at most the voter's own present frame plus a small tolerance, with a harness test for a future-frame
    proposal.
- **n = 2** (condition 2): q = 2, t = 0, both members honest. **n2** is exhaustive (10.6 M states, two content
  cuts). Liveness has an early-timeout profile: up to P timeouts may fire before the network settles, standing for a
  timeout shorter than the round trip; after them, timeouts fire only at quiescence, as when an adaptive timeout has
  grown past the round trip.
  - **Measured:** at n = 2 one early timeout spoils its view, because the member that timed out no longer votes in
    it and q = 2. The two-chain needs two good views in a row, so P early timeouts alternating with good views hold
    finality off. With P = 3 the model is live in 8 views (2P + 2; n2-live-early, both leader offsets) and not in 7
    (**bound-n2-early**: certificates only in views 1, 3, 5 and 7).
  - **ctl-early** (early timeouts in every view, i.e. a timeout that never adapts) never finalizes. So at n = 2
    the adaptive timeout is needed for liveness at all, not only for speed.
  - The early profile lets blocks go P heights above the content (HMAX 6): a real chain has no height cap, and each
    spoiled view can cost a height.
  - **The backoff profile** (pe-agree's stall fix; coordinator item 4, @fable-reviewer):
    the global budget P assumes a timeout that only ever grows. pe-agree's comes back down, so the profile gives each
    member its own count, raised by each timeout it fires and capped at K. While its count is below K a member's
    timeout is still shorter than the round trip and may fire early. Two rules lower the count:
    - **HalveOnCommit** (pe-agree's rule): the count halves when the member's final cut rises. **n2-live-backoff**
      (K = 1, 6 views) holds. Measured: live in 4 views and not in 3 (**bound-n2-backoff**). With rotation, each
      member's one early timeout can spoil only a view it doesn't lead, so the two spoiled views can't alternate with
      good ones the way bound-n2-early's do.
    - **ResetOnCert** (the rule it replaced, the control **ctl-backoff-reset**): the count resets whenever the member
      enters a view on a quorum certificate. A timeout shorter than the round trip then comes back after every
      certified view, spoiled and certified views alternate, and no 2-chain ever forms: never final in 8 views. That
      is the stall pe-agree's sim showed on a 1.2 s link (finality-stall item, mechanism 2).
    - Not checked: two content cuts, where halving at the first commit re-arms early timeouts. The run passed 28 M
      states at 8 views without finishing. pe-agree's stall-seed and delay-sweep tests cover that case [V there, not
      here]. The model also doesn't capture how fast the count halves compared with resetting it at a commit: that
      changes how bursty finality is, not whether it comes.
- **The last cut needs a child** (condition 5): a liveness property, "every content cut ends final" (n2-live-h2,
  two content cuts). Its control, **ctl-skipempty** (a proposer with nothing new proposes nothing), fails it.
- **README notes from the review:**
  - Fetch by name is modelled as atomic at the commit. That is sound for safety: every voter checked the segment,
    and q >= t + 1 means at least one honest voter holds each entry. But the model can't fail on dissemination
    itself, so the fetch protocol and its thin-link worst case belong to pe-agree and the harness.
  - States are identified by 64-bit fingerprints, as in Stateright. At 2.2e8 states the chance of a collision is
    about 1e-3.

**Still to do before pe-agree's cut rules depend on the model (v0.2):**
- **Bounded progress: done in v0.2, below.**
- **Proposer choice** (condition 3): leader reputation (skip a member whose last view timed out) against keeping a
  proposer while its views succeed, chosen by measurement at n = 2 and n = 3. Either one gets its own control
  (condition 7).
- The bounded n = 4 checks (n4-byz, n4-byz-chain, n3 over 4 views) have not been rerun with the frame choice.

## v0.2

**Full run** at abdc8de3 (rebased as 96ee0c93), by @integrator-2 on 2026-11-11, 4 threads, idle priority: all 40
checks met their expectation, and all 14 controls and bounds gave their counterexamples. Raw output with the shrunk
traces: `results/v0.2-full.txt`. [V] Against v0: frames chosen by the proposer grew the n = 3 spaces (n3-chain 13.2 M
to 45.3 M states, n3-chain-h2 69.4 M to 282.9 M), and the n = 4 quorum, lock and root checks, which keep fixed
frames, are unchanged (n4-byz 65.7 M).

| Check | Configuration | States | Generated | Depth | Seconds | Result |
|---|---|---:|---:|---:|---:|---|
| n3-chain | 3 members, one author-faulty with chain faults (forks, back-dates, withholds), safety | 45,281,984 | 355,421,881 | 33 | 135.2 | OK: all properties hold; examples found |
| n3-sig | 3 members, one author-faulty with signature faults (forges, replays), safety | 76,634,368 | 617,897,121 | 33 | 249.9 | OK: all properties hold; examples found |
| n3-crash | 3 members, one silent, 4 views (consensus: agreement through timeouts), safety | 26,884 | 74,041 | 28 | 1.0 | OK: all properties hold; examples found |
| n3-author-v4 | 3 members, author-faulty, 4 views (consensus; its full space passed 110 M states), safety | 253,085,709 | 1,250,085,750 | 20 | 1157.1 | OK: (every behaviour of up to 20 steps) all properties hold; examples found |
| n3-chain-live | 3 members, author-faulty, chain faults, liveness | 233,634 | 784,805 | 28 | 1.1 | OK: all properties hold; examples found |
| n3-crash-live | 3 members, one silent from the start, liveness | 46 | 73 | 16 | 1.0 | OK: all properties hold; examples found |
| n3-chain-h2 | 3 members, author-faulty, chain faults, two content cuts deep, safety (depth 20 passed 247 M states without finishing) | 282,896,018 | 2,081,416,516 | 16 | 1427.3 | OK: (every behaviour of up to 16 steps) all properties hold; examples found |
| n4-byz | 4 members, one Byzantine (equivocates votes, timeouts and proposals), safety | 65,689,946 | 356,782,136 | 18 | 312.8 | OK: (every behaviour of up to 18 steps) all properties hold; examples found |
| n4-byz-chain | 4 members, Byzantine with chain faults (fork, back-date) inside its proposals, safety; a light check (depth 16 passed 211 M states; chain faults are exhaustive at n = 3) | 70,270,241 | 390,790,641 | 14 | 250.2 | OK: (every behaviour of up to 14 steps) all properties hold; examples found |
| n4-byz-live | 4 members, Byzantine, liveness | 228,864 | 825,480 | 27 | 2.2 | OK: all properties hold; examples found |
| n2 | 2 members, honest, two content cuts, safety (frames chosen by the proposer) | 10,589,788 | 34,261,590 | 38 | 29.0 | OK: all properties hold; examples found |
| n2-live | 2 members, liveness, timeouts only once settled | 224 | 342 | 20 | 1.0 | OK: all properties hold; examples found |
| n2-live-early | 2 members, liveness, up to 3 timeouts before the network settles, 8 views | 1,019,164 | 1,661,000 | 45 | 8.0 | OK: all properties hold; examples found |
| n2-live-early-o1 | the same, member 1 leads view 1 | 349,156 | 569,062 | 45 | 3.0 | OK: all properties hold; examples found |
| bound-n2-early | 2 members, 3 early timeouts, 7 views: alternating spoiled views hold finality off | 176,138 | 294,647 | 41 | 2.0 | OK: counterexample as expected: "liveness: every end state has a final cut at every honest member" |
| n2-live-h2 | 2 members, liveness, two content cuts: both end final | 859 | 1,517 | 25 | 1.0 | OK: all properties hold; examples found |
| ctl-skipempty | a proposer with nothing new proposes nothing | 301 | 467 | 24 | 1.0 | OK: counterexample as expected: "liveness: every content cut ends final" |
| n2-progress | 2 members, two content cuts, bounded progress (timeouts free) | 18,958,658 | 58,168,142 | 37 | 57.1 | OK: all properties hold; examples found |
| n3-live-h2 | 3 members, honest, two authors, two content cuts, liveness and bounded progress | 16,421,414 | 38,251,317 | 40 | 130.1 | OK: all properties hold; examples found |
| ctl-ownonly | a proposer covers only its own entries | 114,131 | 343,077 | 30 | 1.0 | OK: counterexample as expected: "progress: an entry all hold at h is covered by h + 2" |
| n2-live-early-h2 | 2 members, two content cuts, 2 early timeouts, leader reputation | 368,248 | 595,333 | 44 | 4.0 | OK: all properties hold; examples found |
| ctl-skipall | reputation without its window: skip every member that ever timed out | 6,738 | 10,774 | 41 | 1.0 | OK: counterexample as expected: "liveness: every content cut ends final" |
| ctl-early | 2 members, timeouts may always fire before delivery (no adaptive timeout) | 1,547 | 2,908 | 30 | 1.0 | OK: counterexample as expected: "liveness: every end state has a final cut at every honest member" |
| n2-live-backoff | 2 members, backoff K = 1 halved at each commit, 6 views | 1,455,880 | 2,999,674 | 43 | 18.0 | OK: all properties hold; examples found |
| bound-n2-backoff | the same, 3 views: live in 4 (bound): each member's one early timeout can spoil only a view it does not lead | 1,516 | 3,005 | 22 | 1.0 | OK: counterexample as expected: "liveness: every end state has a final cut at every honest member" |
| ctl-backoff-reset | backoff K = 1 reset on every certified view (the old rule), 8 views: finality never comes | 1,553 | 2,712 | 42 | 1.0 | OK: counterexample as expected: "liveness: every end state has a final cut at every honest member" |
| n4-crash-live | 4 members, one silent, liveness | 130 | 301 | 24 | 1.0 | OK: all properties hold; examples found |
| n4-byz-v4 | 4 members, Byzantine leads view 3 of 4 (the lock's case), safety | 216,739,069 | 1,803,875,044 | 18 | 1520.1 | OK: (every behaviour of up to 18 steps) all properties hold; examples found |
| n3-root | 3 members, author-faulty, member 2's replica computes a wrong root, safety | 2,275,248 | 13,415,359 | 30 | 7.3 | OK: all properties hold; examples found |
| n4-root | 4 members, Byzantine, member 3's replica computes a wrong root, safety | 23,060,008 | 119,376,207 | 18 | 110.1 | OK: (every behaviour of up to 18 steps) all properties hold; examples found |
| n4-byz-v4b | twin of ctl-quorum: 4 members, Byzantine leads view 1 of 4, safety | 89,681,578 | 438,588,360 | 18 | 443.0 | OK: (every behaviour of up to 18 steps) all properties hold; examples found |
| walk-n4-v4 | twin of ctl-quorum, unmutated, random walks for 120 s | 56,562,141 | 56,562,141 | 46 | 120.2 | OK: (random walks) all properties hold; examples found |
| walk-n4-v4-lock | twin of ctl-nolock, unmutated, random walks for 120 s | 53,438,086 | 53,438,086 | 45 | 121.9 | OK: (random walks) all properties hold; examples found |
| bound-n3-byz | 3 members, one Byzantine: t = 0, agreement must fail (why n >= 4) | 302,419 | 1,616,142 | 26 | 3.0 | OK: counterexample as expected: "agreement" |
| ctl-d1 | d1: vote without validating each chain in order | 1,376,315 | 7,928,287 | 32 | 5.2 | OK: counterexample as expected: "no final frame undone" |
| ctl-unchecked | accept the proposer's cut unchecked | 490,866 | 2,667,663 | 38 | 4.0 | OK: counterexample as expected: "validity: chains" |
| ctl-quorum | quorum one too small: split-brain | 85,788 | 284,661 | 18 | 10.0 | OK: (every behaviour of up to 18 steps) counterexample as expected: "agreement" |
| ctl-nolock | vote ignoring the timeout certificate's highest certificate | 5,222,379 | 28,523,861 | 18 | 40.0 | OK: (every behaviour of up to 18 steps) counterexample as expected: "agreement" |
| n4-byz-frames | twin of ctl-noframe: 4 members, Byzantine leads view 1 and names any frame from parent + 1 to + 2K | 9,004,284 | 50,385,881 | 12 | 50.0 | OK: (every behaviour of up to 12 steps) all properties hold; examples found |
| ctl-noframe | voters accept a frame not above the parent's (v0.1) | 286,169 | 1,309,090 | 10 | 10.0 | OK: (every behaviour of up to 10 steps) counterexample as expected: "no entry takes effect below an earlier final frame" |
| ctl-nosig | no own-hands / world-id signature check | 86,489 | 364,695 | 32 | 1.0 | OK: counterexample as expected: "validity: chains" |
| ctl-noroot | votes carry no root: a diverged replica confirms without learning it | 110,230 | 418,505 | 33 | 1.0 | OK: counterexample as expected: "root: a diverged replica learns it at the cut" |
| ctl-notimeout | no timeouts: a faulty proposer stalls the line | 1,509 | 4,119 | 16 | 1.0 | OK: counterexample as expected: "liveness: every end state has a final cut at every honest member" |


- **Bounded progress** (formulation by @design-reviewer; results in `results/v0.2-progress.txt`). The
  state records, per entry, the highest certified height any honest member knew when every honest member first held
  the entry *and its earlier chain* (`all_held_at`). The property: an honest entry with `all_held_at = h` is covered
  by the final chain by height h + 2 (the next proposal may predate the last delivery), when a protocol-following
  member proposed the cut at h + 2. It is checked within the content heights, and on in every liveness check and in
  n2-progress.
  - First run: "held" without the earlier chain failed n2-progress. A member held m1.2 but not m1.1, so no valid cut
    could include m1.2. That is a definition gap, not a protocol fault, and the chain condition fixes it.
  - [V] n2-progress (two content cuts, timeouts free) is exhaustive at 19.0 M states, and n3-live-h2 (three honest
    members, two authors, two content cuts) at 16.4 M. The liveness checks all still hold.
  - Control **ctl-ownonly** (a proposer covers only its own entries) fails it.
  - The stronger form, covered by h + 2 once any q - t honest members hold it, waits for votes that carry heads
    (S3 v1.1).

- **Proposer choice by measurement** (condition 3; `tools/leader_sim.py`, results in `results/v0.2-leader-sim.txt`).
  A discrete-event simulation of the same rule (chained Jolteon, cadence 50 ms, adaptive timeout 3x the slowest round
  trip, doubling per consecutive timeout), 60 s per run, fixed link delays, no jitter. It measures speed only; safety
  is the model's. Three rules: rotation; keep (the leader keeps the next view while its views get a QC); reputation
  (rotation, skipping the leader of the last timed-out view, DiemBFT v4 with a window of one). **Caveat: fixed link
  delays with no jitter; it measures speed only, not safety.** [V, simulated]:
  - **n = 2:** rotation and reputation finalize in 70 ms on 20 ms links and 300 ms with a 150 ms slow member; keep in
    90 and 600 ms. Keep's votes must return to the same leader, so each view crosses the slow link twice. With a fixed
    200 ms timeout keep never finalizes, while rotation and reputation still do: their timeouts fire only after the
    member has voted.
  - **n = 3, one slow member:** keep 90 ms, 20 cuts final per second; rotation and reputation 200 / 300 ms (p50 /
    p95), 8.6 per second, since the slow member leads every third view.
  - **A crashed member (n = 3 and n = 4):** rotation collapses to 2.1 and 4.0 cuts per second, with 510 and 720
    timeouts a minute; keep and reputation stay at about 20 per second, with 0 and 4-6 timeouts.
  - Caveat: the simulation decides each view's outcome globally, so every member derives the same leader; pe-agree
    must derive it from the certified chain to agree in the same way.
  - **DECIDED: reputation** (coordinator). It matches rotation at n = 2, where keep never finalizes
    under a short timeout, and survives a crash, where rotation collapses.
  - **A possible later departure, not adopted:** also skip a measurably slow member. The reason to revisit it is
    n = 3 with one slow member, where keep finalizes in 90 ms against reputation's 200 / 300 ms. It would need its own
    control.
- **Leader reputation in the model** (results in `results/v0.2-reputation.txt`). `leader_in(v, committed)`: rotation,
  skipping the leader of the latest view that timed out, as the proposer's committed chain shows it (a view between
  two consecutive committed blocks' views had no certified block; that view's leader is derived the same way from
  the chain before it). Every member derives the same leader from the same committed prefix. On in every liveness
  check (`live()`); the safety checks keep plain rotation. That loses nothing (@design-reviewer, Q2): the vote rule
  is one vote per view plus the lock and the cut checks, so the most a leader rule can cause is two proposals in one
  view, when members disagree on the leader. A Byzantine leader that equivocates already produces exactly that, and
  n4-byz covers it. The Byzantine member may lead a view if any protocol-following member's chain names it.
  - [V] All the liveness checks hold with it, including n2-live-early-h2 (two content cuts, 2 early timeouts) and
    n3-live-h2. bound-n2-early still fails at 7 views (2P + 2 unchanged).
  - Control **ctl-skipall** (reputation without its window: skip every member that ever timed out) fails "every
    content cut ends final". At n = 2, once both members have a timed-out view behind a committed block, nobody leads.

### v0.2 fix (@design-reviewer)

Results in `results/v0.2-fix.txt`. The review found the bounded-progress precondition hid cases. A cut was excused
when its rotation leader wasn't protocol-following, without checking who proposed it. Every fault check also had one
content height, so `h + 2` excused every entry.

- **The proposer is on `Block`** (`Block::proposer`; `Path::proposers[k]`).
- **The property, restated:** an honest entry that every honest member held (with its earlier chain) at certified
  height h is covered by **the first final cut at height h + 2 or above that a protocol member proposed, with a
  frame above the entry's stamp**. A faulty proposer's cut is no longer an excuse: the property checks that the next
  protocol member's cut recovers the entry.
  - The stamp condition is a definition gap that n3-silent-progress found: m1.3, stamped 7, can't be in a cut at
    frame 6 under any rule.
  - `h_now`, the height an entry is "held at", is the *highest* certified height any honest member knows. That is the
    weakest choice, a deadline that comes as late as possible.
- **The leader, option (b):** derived from the commits the proposal itself certifies (`committed_in`: the highest
  ancestor whose child in the proposal's certified chain was proposed in the very next view), as DiemBFT v4 does.
  Proposer and voters compute it from the same data, whatever each has committed itself. **Voters check it**
  (`leader_ok` in the vote rule), so the model now sees a proposal refused for naming the wrong leader.
- **Checks with a fault and three content heights** [V]:
  - **n3-silent-progress** (3 members, one silent, one honest author, three content heights): exhaustive, 34.0 M
    states, 167 s, all properties hold.
  - **n4-byz-progress** (4 members, Byzantine proposer that may leave the honest entry out, three content heights,
    fixed frames): depth bound 15, the length of the control's shrunk counterexample. **Not finished locally:** the
    run stopped at the 540 s timeout with 35.3 M states and no violation. **Not finished in the full-suite run
    either** [V, @integrator-2's job]: stopped at the job's 2 h limit with 429.2 M
    unique states, 9.26 B visits and 8.5 GiB, no violation. So this row is a bounded search, not a proof: no
    violation in what was searched. The suite now gives it a 1,800 s budget (`budget_s`; `--budget S` overrides),
    and its row says UNFINISHED; the run's last line counts it ("...; 1 of them UNFINISHED at a time budget"). Its
    examples are all found well inside the budget (in 40 s at 3 threads). **walk-n4-progress carries the rest:** the
    same configuration, unmutated, by random walks to depth 53, and the control ctl-skipafterfaulty shows the
    property bites at this size (@design-reviewer's condition).
  - **walk-n4-progress** (the same configuration, random walks for 120 s): 13.8 M states, depth up to 53, all
    properties hold.
- **Control ctl-skipafterfaulty** (after a faulty proposer's cut, a proposer adds nothing, so entries carried over
  from before it stay out): fails the property, 7.8 M states at depth bound 20, a 15-step counterexample after
  shrinking. ctl-ownonly still fails it (16 steps after shrinking).

## v0.3: the revote case (coordinator)

Results in `results/v0.3-revote.txt`. A member whose replica computed a wrong root may repair it at any time after its
first vote (`repairable()`, action `Repair`). It still votes once per view, so the repaired root counts only from
its next view's vote: pe-agree's `AlreadyVotedThisView`, where the verdict goes out as a signed self-test report
instead. Lock and finality are unchanged.

[V, 2026-11-13, tree 37d2a32f]:
- **n2-repair-live** (2 members, member 1's root wrong until repaired, liveness): 350 states, all properties hold,
  including "a repaired replica finalizes with the right root".
- **bound-n2-wrongroot** (the same, never repaired): nothing is final, a 38-step counterexample after shrinking. At
  q = 2 a wrong root blocks every certificate, so the repair has to reach a later view.
- **n3-root-repair** (3 members, author-faulty, member 2's root wrong until repaired, safety): exhaustive, 4.3 M
  states, all properties hold.
- **n4-root-repair** (4 members, Byzantine, member 3's root wrong until repaired, safety): depth bound 18, 44.3 M
  states, 220 s, all properties hold.

Not yet: a control for "votes once per view", meaning a repaired member that votes again in the same view.

### The pinned split cut (2026-11-18; coordinator, @item:primordial-engine/pe-agree-model-pin-a-root-split-s-cut-until-the-h)

After a root split, pe-agree's leader re-proposes the split cut unchanged until the height is certified (agreement.md
3, L4'). pe-diverge's repair is for that cut: it imports the reference's state at it and revotes there, and a split at
another cut is a new episode that restarts the repair. The model control (`repair_in(k)`, only in rows that set it, so
the other rows' state spaces are unchanged):
- **The repair is for one cut and takes k views.** The corrupt member's root is right for its episode's cut and what
  descends from it, and wrong for any other cut at that height. Its repair makes one step per view (`Repair`), and a
  vote on another wrong-rooted cut starts a new episode from scratch.
- **The pin:** an honest leader whose parent has a split child (two votes on it with different roots) proposes that
  child's cut again, frame and heads.
- **The control `NoPin`:** the leader re-proposes at a frame newer than any before on that parent (time moved on; the
  voter's present moves with it, so the frame's upper bound doesn't apply).

Results [V, 2026-11-18, 16 threads]:

| Check | Model | States | Result |
|---|---|---|---|
| n2-pin-k2 | n = 2, member 1's root wrong until a 2-view repair at its split cut, pinned, 8 views, liveness | 246 | OK, final |
| n2-pin-k3 | the same, a 3-view repair, 9 views | 280 | OK, final |
| ctl-nopin | n2-pin-k2 with `NoPin` | 524 | counterexample as expected: nothing final (62 steps) |

v0.3's rows are unchanged (n2-repair-live 350 states, bound-n2-wrongroot 1,513, n3-root-repair 4,315,200, n4-root-repair
44,338,475 at depth 18), and the fast profile meets all 16 expectations. The model covers the pin's logic. That with a
driver voting each cut once nobody votes in the pinned views, which needs the re-cast, is pe-agree's test, not the
model's: the model's members vote on every proposal they accept.

## v1: membership change by epochs

`cuts-model --epochs [--depth D] [--budget S] [--threads N] [filter...]` runs model v1 (`src/epochs.rs`), the rule in
docs/spec/agreement.md 8 (coordinator; @design-reviewer). It is its own model, at a
coarser grain than v0, so the state stays small enough across an epoch change. Chained two-chain voting with
timeouts and the lock on a timeout certificate's highest certificate, per epoch. A certificate moves a member to
the next view, and a voter takes the proposal's parent certificate as its `high_qc`. The entries are a handful:
the membership changes (Admit, Leave, Remove, Rechain) and a few ordinary ones, each with a stamp. A cut names its
parent's frame + 2 and the entries it covers. Messages name their epoch, and a certificate counts only its block's
epoch's members. A joiner, or a member that missed a change, adopts an epoch from the certificate that finalized
its E (that is the epoch certificate). A member moves one epoch per certificate, as pe-agree's fetch does; a joiner
adopts every epoch the certificate proves. The vote state (views and `high_qc`) survives a restart unless a control
forgets it.

**Properties:** agreement across epochs (and no final cut undone); the same members per epoch (E agreed); the final
log ends at E (nothing new finalized after E in its epoch); one live chain per key (no old-chain entry of a
rechained key covered after its Rechain's E); no honest double vote; timeouts keep the lock (an honest timeout's
`high_qc` is at or above the parent of every block it voted for earlier in that epoch). The last two are the
invariants the agreement argument rests on. Examples: "a cut final", "epoch changed", "changed and went on" (a cut
final after the change).

**Results** [V, results/v1-*.txt, 3 threads, 2026-11-13 ~08:00Z]:

| Row | What | Search | Result |
|---|---|---|---|
| join-1to2 | 1, alone (q = 1), admits 2 (M1's join; q = 2 after) | every behaviour of up to 22 steps (4.0 M states, 12 s) | OK, examples found |
| join-2to3 | 1 admits 3 | every behaviour of up to 22 steps (1.6 M states, 11 s); also 24 steps (5.8 M, 41 s) | OK, examples found |
| burst-2to4 | 1 admits 3 and 2 admits 0 at once | every behaviour of up to 22 steps (1.5 M, 11 s) | OK |
| leave-3to2, join-3to4, remove-4to3 (the Byzantine member removed), restart-3 (Rechain, with a zombie old process) | | bounded to 22 steps, UNFINISHED at 100 s (14-17 M states each); examples by random walks | no violation in what was searched, not a proof |
| remove-auth-byz | BOUNDARY: an authorized Byzantine member removes an honest one (n = 3, t = 0 after) | random walks | breaks agreement, as expected: governance must not authorize a Byzantine member |
| ctl-a-inclusion | (a) a change takes effect at inclusion | exhaustive to 22 (1.5 k states) | counterexample: agreement, same members |
| ctl-b-suffix | (b) a non-empty suffix proposed and accepted (leave-3to2, 4 views) | random walks, 1 s | counterexample: final log ends at E |
| ctl-c-epochvote | (c) a removed member's votes and timeouts counted in e+1 | random walks, 37 s | counterexample: agreement |
| ctl-d-oldchain | (d) the old chain stays open after E (a zombie old process) | random walks, 78 s | counterexample: one live chain per key |
| ctl-e-finalizer | (e) the final log ends at the finalizing cut, not E (5 views) | random walks, 120 s and 300 s (88 M states) | **NO COUNTEREXAMPLE yet** |
| ctl-f1-views | (f1) a restart forgets its views | exhaustive to 22 (5 M, 34 s) | counterexample: no honest double vote |
| ctl-f2-highqc | (f2) a restart keeps its views but forgets `high_qc` (n = 4, Byzantine member voting and timing out) | exhaustive to 22 (1.3 M, 9 s) | counterexample: timeouts keep the lock |

**Bounded searches, not proofs.** leave-3to2, join-3to4, remove-4to3 and restart-3 were searched over every behaviour
of up to 22 steps only partly (UNFINISHED at 100 s, 14-17 M states each): no violation in what was searched. join-2to3,
burst-2to4, leave-2to1 and join-1to2 are exhaustive to their bounds (22 steps; join-2to3 also 24).

**(f1) and (f2) break agreement, by fixed schedules** (@design-reviewer). The bounded and random
searches don't reach the forks (each needs 30-60 steps with the Byzantine member proposing), so each is a scripted
schedule: `cuts-model --directed ctl-f2-highqc "timeouts keep the lock" 0 60 4 6` (and `ctl-f1-views "no honest
double vote" 0 60 4 8`), with n = 4, member 0 Byzantine (q = 3). Each step is the first enabled action of its kind,
so the model's own rules decide what every step does. Results in results/v1-f2-directed.txt and v1-f1-directed.txt.
- **(f2), 33 steps.** Member 1 votes B2 in view 2 and restarts before it sees B2 certified. Its `high_qc` is forgotten,
  so it times out in view 2 at genesis. Member 3 never saw a certificate, so the view-2 timeout certificate from
  members 0, 1 and 3 has genesis as its highest. Member 3 leads view 3 off its `high_qc`, members 1 and 3 vote for
  it, and the Byzantine leader of view 4 proposes its child. B1 is final at member 2 (B1, B2 in views 1, 2), and the
  view-3 block, not extending B1, is final at member 3: **agreement broken**. The same schedule with `high_qc`
  persisted: member 1's timeout carries B1, the view-3 proposal extends B1, and **agreement holds**.
- **(f1), 56 steps.** Everyone times out to view 4, led by member 0, which proposes two siblings off genesis: A
  (empty) and A' (with an entry). A is certified by 0, 1 and 2. Member 1 restarts, forgets its views, catches up to
  view 4 by the timeout certificates and votes A' too, so A' is certified by 0, 1 and 3. Member 1 leads view 5 with
  A's child (A final at member 1); member 2, whose `high_qc` is A', leads view 6 with E off A', member 3 leads view 7
  with E's child, and E is final at member 3: **agreement broken**. With the views persisted, member 1 is still in view 4
  after the restart, having voted A there, so it can't vote A': A' is never certified, and the schedule stops at
  step 28 with **agreement holding**. That shows this attack schedule can't go on, not that every continuation is
  safe.
- The searches that didn't find these forks are kept in the results for the record: from the (f2) lemma
  counterexample, every continuation of up to 16 steps (64 M states, unfinished) and random walks to depth 83 (17 M
  states) held. The shortest lemma counterexample was the wrong prefix: there member 1 restarts after it saw B2
  certified, so no all-genesis timeout certificate can form.

**(e) is redundant given the rule as modelled; argued, not checked by a control.** The rule ends epoch e's final log at
E, and the suffix rule makes every descendant of E in epoch e an empty copy of E (same frame and heads; voters refuse
anything else; ctl-b bites when it is off). So whichever descendant of E finalizes it, and whenever each member sees
that, every member ends epoch e at the same E with the same entries, and starts e + 1 from it; members leave epoch e
when E is final, and anything certified in e after that is an empty copy that changes no entry's fate ("final log
ends at E" holds in every base row). (e) changes both at once: no suffix rule, and the log ends at the finalizer F.
Its break needs a member to see F certified and leave while two others time out in F's view, certify a sibling F' of
F and finalize it two views later: epoch e then ends at F for one member and at F' for the others. That needs five
views and specific skipped observations, and random walks didn't find it in 88 M states; a fixed schedule like the
ones above would show it, but the argument above is why the modelled rule doesn't depend on it.
Since 2026-11-18 (e) is also checked: seeded walks bite it on every run (Reproducible controls, below).

### The epoch-certificate fetch (2026-11-18; @item:primordial-engine/pe-agree-a-member-that-missed-its-epoch-s-reconf)

pe-agree's member that missed its epoch's reconfiguring cut E (main c403d0da) finishes E from its certificate alone,
once the others' old cores are gone. In the model, old-epoch votes stay in the network, so a certificate is always
observable. That is the fetch, and the rows below show the path is taken. So the model covers the fetch's logic, not
its bounds: the 8 epochs, the 256 blocks and the 30 s old core stay "needs an import" by argument (agreement.md 8).
- **`catch_up` tracking** (only in the rows that set it, so other rows' state spaces are unchanged): a member that
  enters an epoch without having voted in the previous epoch's suffix finished E from the certificate alone.
  Property: sometimes "a member finished an epoch from its certificate alone", that many times (1, or 2 for two
  epochs).
- **One epoch per certificate** for a member, as built: each certificate is checked against the members of the
  epoch it ends. The exhaustive rows are unchanged by it (join-1to2 4,016,510, join-2to3 1,592,095, leave-2to1
  1,131,076, burst-2to4 1,504,241 unique states, as before).
- **fetch-3to2:** leave-3to2 with the tracking. **fetch-4to2:** two leaves, 4 -> 3 -> 2: 3 leaves at the start and 2
  may leave at any time, so a member that voted in neither suffix finishes both epochs from their certificates.
- **Random-walk twins** of the n = 3 and n = 4 base rows (walk-leave-3to2, walk-join-3to4, walk-remove-4to3,
  walk-restart-3), for behaviours past the bounded search's 22 steps.

Results [V, results/v1-fetch.txt, 16 threads, 2026-11-18, with the reproducible controls below]:

| Row | Search | Result |
|---|---|---|
| fetch-3to2 | bounded to 22 steps, UNFINISHED at 100 s (38 M states) and at 600 s (204 M states) | OK, example found |
| fetch-4to2 | seeded walks, 1,000,000 (34 M states, depth 92, 40 s) | OK, examples found (both epochs from certificates) |
| walk-leave-3to2, walk-join-3to4, walk-remove-4to3, walk-restart-3 | seeded walks, 1,000,000 each (27-31 M states, depth 64-78, 24-38 s) | OK, examples found |
| the whole v1 suite (23 rows) | as listed: 100 s budgets for the bounded base rows, walk counts for the random rows | all meet their expectation |

### Reproducible controls (2026-11-18, @design-reviewer)

A control has to bite on every run, or it says nothing about the checker. v1's controls didn't: each stopped at its
first counterexample under a time budget, and where a search finds one depends on the thread count and on timing
(measured: ctl-f2-highqc bit in 8 s at 3 threads and not within 100 s at 16; ctl-e-finalizer's stateright walks bit
at 16 threads in 33-42 s and not within 100 s at 3). Now:
- **Bounded controls** (ctl-a, ctl-f1, ctl-f2) search exhaustively to their shrunk counterexample's length, with no
  time budget: ctl-a-inclusion 18 steps, ctl-f1-views 5, ctl-f2-highqc 13. A counterexample exists at that depth, and
  an exhaustive search to it finds one in any order. The whole space at that depth costs little even searched to the
  end (`--no-stop`: ctl-f1 26 k states at depth 7, ctl-a 159 k at 18, ctl-f2 7.6 M at 16 in 16 s). The epochs output
  now prints each counterexample shrunk, as v0's does.
- **Random rows** use seeded walks by walk index (`bounded::walks`), not stateright's per-thread seeds. Walk k is
  seeded from (seed, k) alone, so walks 0..n are the same walks at any thread count. When walk k bites, no walk above
  k starts, the walks below k finish, and only walks 0..=k count. So the walk that bites, and the state totals, are the
  same on every run. A random row is bounded by its walk count (default 1,000,000; controls name their own), with no
  time budget.
- **ctl-e-finalizer** runs on the leave alone (leave-3to2, five views, no ordinary entry), where the walks reach the
  break about three times sooner (walk 1,751,502, against 5,550,187 with the entry o1). Its unmutated twin
  walk-e-twin (500,000 walks) holds.

The walk that bites each random control (seed 20261118), the same at 3 and 16 threads [V, results/v1-controls-repro.txt]:

| Control | Bites at walk | Walk count | Seconds at 16 / 3 threads |
|---|---|---|---|
| ctl-b-suffix | 5,299 | 20,000 | 0.2 / 0.4 |
| ctl-c-epochvote | 421,666 | 1,000,000 | 13 / 45 |
| ctl-d-oldchain | 13,287 | 50,000 | 0.4 / 1.2 |
| ctl-e-finalizer | 1,751,502 | 2,000,000 | 57 / 171 |
| remove-auth-byz (boundary) | 11,390 | 1,000,000 | 0.3 / 1.0 |

At 3 and 16 threads the random rows print identical lines (states, depth, the walk that bites), and the bounded
controls give the same verdicts; their state counts differ, since each stops at its first counterexample. v0's 17
controls (bounded or exhaustive, none with a time budget) give the same verdicts at 3 and 16 threads too.

So **(e) bites**: the rule's argument above is now also checked, on every run.

**Open:**
- The n = 3 and n = 4 base rows remain UNFINISHED at their budgets (bounded searches, not proofs).
- Not modelled yet: Admit by a non-member's request, the invite's pinned epoch, more than two epochs in one run.

## v1.1: the reputation window of n - q (2026-11-27; coordinator, @item:primordial-engine/m2-s1-s3-agreement-at-3-8-players-open-internet-h)

- **The rule.** The window holds the leaders of the latest `n - q` timed-out views, at least one (`Cuts::rep_window`):
  per gap between two consecutive committed blocks, the leader of the gap's last view, derived from the chain before
  it, as pe-agree's `Rep`. The leader of view v is the first member from the rotation's that isn't in the window. Up
  to n = 5, n - q is 1 and the rule is v0.2's (skip the latest timed-out view's leader); at n = 6-8 it is 2, so two
  crashed members (as many as n = 6-8 carry) are both skipped. Two dead leaders in one gap (adjacent in rotation)
  enter one at a time, so one of them times out twice. pe-agree caps the window at 8 (`MAX_BAD`); the model doesn't,
  which differs only from n = 27. Why: in pe-agree's sim, two members down at n = 6-8
  paused finality 570-1,000 ms again and again under the window of one (the two dead leaders take turns timing out),
  against 120-130 ms with the window of two.
- **The model now goes to n = 6** (`NMAX` 6) and may have several silent members (`Cuts::silent(k)`: members 0 .. k,
  the honest authors moved up past them). Rows (`results/v1.1-window.txt`): `n6-silent2-live` (offset 0: the silent
  two lead views 1 and 2, then view 7 again) and `n6-silent2-live-o2` (they lead views 5 and 6), liveness and bounded
  progress, all properties hold; `n6-silent2`, safety, 4 views (6 views with two authors passed 22 M states in 9 min
  without finishing).
- **No control for the window's size.** At n = 6 the rotation brings the silent leaders round a second time only
  after about ten blocks, past `HMAX` = 6; within six blocks both windows give the same three timed-out views. The
  difference is measured in the sim (pe-agree `node_tests/scale.rs`, `the_quorum_bounds_how_many_may_crash_at_3_to_8`
  with `PE_SCALE_LONG`).
- **Regression:** every liveness row (the ones with reputation on) gives its last recorded state count exactly; the
  safety rows keep plain rotation, and `NMAX` changes no behaviour.

## The L1 Branch slice (2026-11-28; S7 row 4a, Part 4's landing gate; @item:primordial-engine/s7-row-4a-gate-models-cuts-l1-branch-slice-writt)

`cuts-model --branch [--depth D] [--threads N] [filter...]`, in `src/branch.rs`. Written from the F3 design text alone
(v4 L1 as amended by v5), as an independent reading of the rule, not from pe-agree's code. It gates Part 4's landing
only (coordinator ruling).

**What it models.** At n = 2 a member that keeps up may found a new line L' alone when the other is slow or silent.
A mistake there gives two final histories from one parent, and nothing repairs that afterwards. The slice runs model
v1's epochs unchanged for the parent line L (two-chain voting with the lock, timeouts, Admit, and a network that
delays, reorders, duplicates and drops), and adds per member:
- **the fence:** a durable record written with the pending branch data before `Branch` is signed. After it the member
  sends nothing on L: no vote, timeout, proposal or entry. It may still receive and learn;
- **the pending branch data** (P, the tail and f) and **`Branch`,** published from it;
- **a crash,** once per member. Volatile data is lost, and the fence and pending data stay. L's own vote state is
  persisted already (agreement.md 8) and is not touched.

A member may fence only while its epoch on L has two members. Both may, so the partition where both branch is in.

**The base (v5's rule).**
- P is the highest cut the member holds a finality proof for.
- The tail starts at the exact parent of any block the member voted for in the very next view of the same epoch. That
  parent becomes final if the block is certified, which needs no further vote of the member's (the doubly voted
  parent). The highest such parent above P is taken.
- Then one cut the member forms itself by L's own rules: on L's grid, covering the entries it holds stamped at or
  above its parent's frame and below its own. Its frame is f. The member's own entries stamped at or above f are
  re-issued on L'. In most rows f is the next grid frame above the tail's top. Part 4 picks f as the smallest grid
  frame above both the last tail cut and B's authenticated head (v5's hung-B rule), 1 to 3 grid steps above the top;
  the `-f3` rows let f be any of those three. For this model's entries that range saturates: at 3 steps f is above
  every stamp, so a larger f covers and re-issues the same entries, and no property reads f against L's later cut
  frames. A Part 4 f more than 3 steps up (B's head running on through stalled views) needs no new row here.

**Properties,** checked in every state after a fence:

| Property | Statement |
|---|---|
| every final cut of the fork's epoch is in the base | v5's property: every cut final on L in the fork's epoch, at any member at any later time, is an ancestor of the base |
| the base gives L's verdicts | every entry stamped below such a cut's frame has the same verdict in the base as on L ("below f, void or unseen stays so") |
| nothing sent on L after the fence | after its fence or its `Branch`, a member sends nothing on L |
| one branch per member | one `Branch` per member per line, across a crash |
| no entry takes effect twice on L' | the base and the re-issued tail share no entry ("stamp exactly f") |
| an entry and its re-issue count once in a merge | merging L' with any member's final log on L counts an entry in both once (divergence.md 9.2), and skips a re-issue whose link names an entry already counted |
| the candidates lie on one chain | at a member that could branch, the cuts that could still become final are on one chain |

**Property 5, restated per line (coordinator ruling).** The design first had "no entry takes effect both on L after
the base and on L'", on the premise that L has ended at the branch, so its entries above f are void. With an `Admit`
in flight that premise fails: the other member and the newcomer finalize E without the brancher and go on in the next
epoch. This slice found the trace (row `ctl-p5-old`): the brancher fences after voting E; in epoch 1 a cut covering
its entry stamped at or above f becomes final on L, and the brancher re-issues the same entry on L'. Ruling: a
re-issued entry carries a link to its original, and a merge counts the two once. The old property stays as that red,
and `ctl-unlinked` (diverge-eng's control: a re-issue without its link) shows the link is needed.

**A finding, not a control.** v4's "the highest vote taken as agreed" gives no split at n = 2 (row `find-highvote`):
every cut that can still become final in the fork's epoch is an ancestor of the brancher's highest vote, so the harm
is a wrong label, not two histories.

**Deep rows.** The Admit case past E needs 5 views, too deep for the bounded search. Those rows (`br-n2-admit-deep`,
`ctl-p5-old`, `ctl-unlinked`) first run seeded random walks to a staging state (L past the fork's epoch without the
brancher, two of its members holding a re-issued entry), then search every behaviour of up to 24 steps from its end.
That second stage is exhaustive from one state, not from every staging state.

**Left out:** v4's control "a slow member branching". The model has no clock, so no agreement property separates a
slow brancher from a healthy one. The rule protects the faster player's experience (U3), not agreement (coordinator
ruling).

**Results** (`results/branch-part1.txt`, all 12 rows as expected, and `results/branch-f3.txt` for the two `-f3` rows; 2 threads):

| Row | What | Result | States | Bound | Time |
|---|---|---|---|---|---|
| `br-n2` | n = 2, both may branch and crash once | all hold, every example | 22.64 M | 20 | 417 s |
| `br-n2-admit` | n = 2 with Admit{2} in flight (T1e) | all hold, every example | 14.39 M | 26 | 299 s |
| `br-n2-f3` | `br-n2` with f 1, 2 or 3 grid steps above the top (Part 4's choice) | all hold, every example | 141.85 M | 20 | 2,624 s |
| `br-n2-admit-f3` | `br-n2-admit` with f 1-3 steps | all hold, every example | 20.29 M | 26 | 456 s |
| `ctl-heads` | v3's heads rule (the required red) | breaks "every final cut ... in the base" | 5,960 | 30 | 1 s |
| `ctl-novoted` | v5's control: a base without the doubly voted cut | breaks "every final cut ... in the base" | 5,953 | 30 | 1 s |
| `find-highvote` | v4's highest vote taken as agreed (a finding) | all hold | 16.18 M | 30 | 616 s |
| `ctl-afterfence` | the fence does not stop sending on L | breaks "every final cut ... in the base" and "the base gives L's verdicts" | 716 | 30 | 1 s |
| `ctl-beforefence` | `Branch` signed before the fence is durable, then a crash | breaks "nothing sent on L after the fence" | 113 | 30 | 1 s |
| `ctl-recompute` | recovery recomputes the base | breaks "one branch per member" | 476 | 30 | 1 s |
| `ctl-nonarrow` | the base property not narrowed to the fork's epoch, Admit in flight | breaks the unnarrowed property | 91,208 | 30 | 2 s |
| `br-n2-admit-deep` | Admit{2}, 5 views: L takes the re-issued entry | all hold, every example | 2 M walks + 155,911 | 25 + 24 | 151 s |
| `ctl-p5-old` | the old property 5 | breaks it | 2 M walks + 7,067 | 25 + 24 | 139 s |
| `ctl-unlinked` | a re-issue without its link | breaks "an entry and its re-issue count once in a merge" | 2 M walks + 7,111 | 25 + 24 | 150 s |

The bounded rows search every behaviour up to their bound. The three deep rows give the walks' count, then the states
searched exhaustively from the 25-step staging state. A control meets its expectation when at least one of the
properties it targets has a counterexample; the log gives each shrunk trace.

### Part II: re-admission on L' (gates nothing)

`cuts-model --rejoin [--depth D] [filter...]`, in `src/rejoin.rs`: v5's "Re-admission" as changed by ruling 2 (B plays
at once and votes later), read from the design text alone. It starts after A has branched, and doesn't reuse the L
model. A founded L' alone (q = 1 over voters). B, the slow member, comes back:

- **Fetch.** B's `RejoinRequest{line, donor, attempt, key}`. A serves a snapshot only for its current line, itself as
  donor, an attempt not older than one it has served for that key, and a key that was in the roster at P and is still
  authorized. Serving makes B a member that doesn't vote; q stays over voters. The admission is its own epoch change
  (row 4a's plan: a certified cut of its own), so L' reaches epoch 1 at the admission and 2 at the promotion.
- **Catch up.** B imports only a snapshot for its current line and attempt, then sends a readiness bound to (line,
  attempt).
- **Promotion.** On a readiness for its current line and the latest attempt it has served, A promotes B: an epoch
  change, after rechecking B's authorization. B votes from E.
- **Retries.** A failed fetch, or a B still slow after its readiness, starts attempt k + 1 on the same line.
- **Two rejoins** (rows `-2`): once a voter, B may fall behind again, and A branches to L'' (attempts from 0 again).
  B's L' messages stay in flight.
- **The network** delays, reorders, duplicates, replays and drops: a sent message stays deliverable. In flight from
  the start: B's old L votes at epochs 1 and 2 (the numbers L' reaches at the admission and the promotion), B's old
  request on L, a request of
  B's to another donor, and a request from a key X that isn't in the roster.

The model has no clock, so a readiness can be outdated when it arrives, before A hears of B's newer attempt. Any
message can race that way. So "a stale request never serves or admits" is judged against what A has received, and
the harm of a stale line is a property of its own: B is promoted on a line only after importing that line. That
property states the harm of the binding rule, not a rule of its own: a promotion on a line from another line's
readiness also breaks the stale-request property, so the control that breaks it (`ctl-noline-2`) breaks both.

| Property | Statement |
|---|---|
| B votes on L' only from E | a vote counts only from a voter of the line's current epoch |
| a stale or replayed request never serves or admits | A serves or promotes only for its own line and donor, and for an attempt no older than one it has received from that key |
| B is promoted on a line only after importing it | the harm of a request or readiness from another line |
| only roster keys are admitted, and authorization is checked at the serve and the promotion | no key outside P's roster becomes a member; no unauthorized key is served or promoted |
| no vote cast on L counts towards a quorum on L' | votes are bound to the line id |
| a failed fetch never makes a new line | lines are founded only when a slow member's branch is due |

Results (all 12 rows exhaustive and as expected; `results/branch-part2.txt`):

| Row | What | Result | States | Deepest |
|---|---|---|---|---|
| `rj-1` | one rejoin on L', 2 attempts, stale and stray requests and B's old L vote in flight | all hold, every example | 172 | 14 |
| `rj-2` | B rejoins L', falls behind again, and rejoins L'' (L' messages still in flight) | all hold, every example | 2,524 | 26 |
| `rj-revoke` | one rejoin, governance may revoke B's key at any time | all hold, every example | 368 | 15 |
| `ctl-noattempt` | requests and readiness not bound to the attempt | breaks "a stale or replayed request never serves or admits" | 25 | 4 |
| `ctl-noline` | requests and readiness not bound to the line and donor | breaks "a stale or replayed request never serves or admits" | 5 | 1 |
| `ctl-noline-2` | the same over two rejoins: B's L' readiness promotes it on L'' before it imports L'' | breaks "B is promoted on a line only after importing it" | 260 | 9 |
| `ctl-noroster` | no roster check: X, not a member at P, is admitted | breaks "only roster keys are admitted, and authorization is checked at the serve and the promotion" | 4 | 1 |
| `ctl-norecheck` | no authorization recheck at the promotion | breaks "only roster keys are admitted, and authorization is checked at the serve and the promotion" | 83 | 6 |
| `ctl-noservecheck` | no authorization check at the serve: a revoked key is served and plays | breaks "only roster keys are admitted, and authorization is checked at the serve and the promotion" | 26 | 3 |
| `ctl-lvote` | votes not bound to the line id: B's late L vote counts on L' | breaks "no vote cast on L counts towards a quorum on L'" | 45 | 6 |
| `ctl-fromimport` | B votes from its import, and A counts members, not voters | breaks "B votes on L' only from E" | 39 | 5 |
| `ctl-newline` | a failed fetch founds a new line | breaks "a failed fetch never makes a new line" | 9 | 2 |

**Left out:** the design's "two branches meeting" (on HOLD in the design), and the jump to the present.

## Not in v0

- **Bounded progress** (coordinator, still to add): an entry an honest member holds is covered within a
  fixed number of cuts. It needs votes that carry the voter's chain heads beyond the cut, so the next proposer learns
  what it lacks and fetches it; v0's proposers cover only what they hold.
- Join, leave, return and a restarted chain (one key, a new chain id): v1. There the stamp floor must hold per key
  across chains, with a back-stamped first entry of a new chain as its control (@design-reviewer).
- Revoting after a repair, and RootSplit's handling past detection (WS-diverge). v0 checks that votes carry the
  voter's root and that a diverged replica learns it at the cut.
- Below quorum, the one-minute bound and split groups (v3); merging (v2).
- Votes ride in acks in the design; here they are separate signed messages. Acks' declared horizons are folded into
  entry stamps: every entry's stamp is a declared horizon.
- Leave and flood controls (@design-reviewer's L3) are not model properties: leave is v1, flood is a resource bound
  for pe-agree and the harness.
