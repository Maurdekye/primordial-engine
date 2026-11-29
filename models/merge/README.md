# models/merge: model v5, the single-pass merge and the two-merge

The merge model of WS-model (M2 S7; docs/spec/divergence.md 9.5), checked before merge engine v1 is built. Since
2026-11-28 it models the single-pass merge the user approved (@fable-reviewer's design, the
coordinator's merge-b/single-pass.md, until @diverge-eng's rewrite of 9.2-9.3a replaces it). Model v2's two-step
bisection is gone, with its controls; its rows in the results below are history. v4 (2026-11-28/29, approved by
@world-chunks) adds the two-merge: an earlier merge's landing inside the gap, the branch record, the landing's
deleted-parent rule and the depth detach (r8/r9, the coordinator's rulings). v5 (2026-11-29) follows spec r12-r18:
- the witnessed set closed per author (demote, never promote), with a restart chain in the `restart` profile;
- existence from `O` in a put-back: a `W`-only object the entry names is kept with its own records, its parent link
  included (reading (i)), while an ancestor reached through structure is still detached, carrying it; a kept object
  the depth rule had to leave past the limit is reported in `too_deep` (edge 3, a diagnostic: the toy doesn't reach
  it);
- the re-apply under `O`'s verdict;
- delete records from the passes, which outlive tombstones (an `expired` landing variant and `TombstoneOnly`); a
  delete is witnessed when `O`'s pass has it too, and a pinned re-apply that deletes again is the record;
- P-M6's narrow pin exception: a witnessed entry pinned to `O`'s outcome, whose put-back undid an earlier
  unwitnessed entry of another author (any cell: objects, a body's motion by contact, admin bits, the settings
  row), and the later entries that meet the cells that put-back copied, are P-M4's and P-M1's, not the
  fast-forward's. The toy has one domain cell for all motion, so a body's read meets any earlier contact anywhere:
  an over-approximation that weakens the check there, not a wrong one (the engine's equivalent is per body).

Its own cargo workspace, outside the engine's build.

```
bash <team folder>/heavy.sh cargo build --release                  # in models/merge
bash <team folder>/heavy.sh <target dir>/release/merge-model.exe tier1 --threads 3   # everything (a few hours)
bash <team folder>/heavy.sh <target dir>/release/merge-model.exe two --threads 2     # the two-merge profiles and layer 2
```

The target dir is the one heavy.sh routes this worktree to (its cargo routing script prints it).

## Layer 1: the merge as a pure function

- **The toy world** (src/world.rs): 9.5's sketch. A parent `p` and a free `x` with bodies in one domain, two
  creation slots (`c` for main's creates, `d` for the returner's: created ids are per author and segment), the
  settings row `g`, and the admin list. The step reads every body and `g` and writes the bodies that move; contact
  is a free choice per run. A grab of a raised body is refused (`Moving`), so a returning push can change a final
  grab's outcome through contact (9.5's example). A create under, or a reparent to, an object deleted first is
  orphaned; an attach to one is refused.
- **The merge** (src/merge.rs): `fb = 0`, `F_M = 4`, `A = 6`; the agreed order (stamp, tie rank, author, seq), the tie
  rank one free bit per frame; `E_r = E_t \ E_o` by id, and through a re-issue link (an entry and its re-issue count
  once, as main's: the coordinator's ruling on property 5's Admit case). Two worlds step side by side from the base,
  once: `O`, main's final entries plus the witnessed returning ones, and `W`, `O` plus the unwitnessed returning ones.
  A final entry, or a witnessed returning one (pinned to `O`'s outcome, the coordinator's ruling of 2026-11-29),
  applies in `O`, then in `W`; if its outcome differs (strict), its exact read set (what its rule consulted,
  @diverge-eng) is copied from `O` just before it into `W`, in id order, and it is applied again. An unwitnessed
  returning entry is never put back: the returner keeps every action. A put-back that brings an object in past the
  depth limit, with nothing below it, detaches the object's nearest ancestor whose parent in `W` isn't its parent in
  `O` (r12's upward rule). The pair runs to `A`. An object brought back
  whose parent is gone in `W` comes back orphaned unless the entry read the parent (ruling B). Each control is a
  `Mutation`.
- **The properties** (src/props.rs), independent of the merge: props.rs's `definition` replays `O`, then replays `W`
  whole again and again, adding a put-back at the earliest final entry still coming out differently, to the fixpoint.
  It shares the world's rules, the input types, the footprints (only to pick P-M5's and P-M6's inputs), and the read
  set and copy, which are the rule's inputs. P-M1: outcomes, put-backs, `S_1`, `S_A` and overrides equal the
  definition's. P-M2: arrival order. P-M3: nothing below `A` changes. P-M4: every final entry below `A` comes out in
  the merged line as in `O`, and each final entry `O` changes from main's own line has a witnessed entry before it.
  P-M5: the user's delete rule for witnessed deletes. P-M6: the returner keeps every action; fast-forward. P-M7: once,
  an entry and its re-issue at most once together, and a second merge has nothing to do. P-M8: 9.6's automatic merge
  of admins, a bit a put-back restored excepted. The two-merge (v4): P-M9, an earlier merge's landing in the gap:
  just after it, each object and row merge 1 changed is `S_A1`'s and every other one is as `W` had it, the
  returner told exactly where both changed one; of an object the settle step rooted only the parent link is exempt,
  and a restored one must be `S_A1`'s. P-M10: the branch record (refused exactly on a key-1 mismatch; the sealed
  rows merge 1 used up are gone). P-M11: every world stays well formed. P-M12: the landing's deleted-parent rule
  (joined before the tombstone frame: destroyed; at or after it, same frame included: kept as a root, and
  reported). P-M13: a depth detach takes the topmost object below the one moved, never the moved object.
- **The enumerator** (src/enumerate.rs): every input within a profile's bounds, each multiset of entries once, with
  the tie rank both ways at each stamp the returner and main share.
  - `tier1`: 14 ops (grab, write, a precondition, gravity, delete, a create under each body, a reparent, attach, and
    admin changes of the returner, of main's member 0 and of member 3), member 0 on main, at most 3 entries, contact
    off or at one frame.
  - `chains`: 4 ops, at most 4 entries, contact off: several put-backs in a gap, and each input again with main
    re-issuing the returner's first entry, linked.
  - `full`: 30 ops, both main members, at most 3 entries (hours).
  - `two_merge`: 7 ops, no contact, each input under every landing of one edit (merge 1's change set against
    main's pre-`A1` state).
  - `branch`: 3 ops; main's `Branch` at each frame of the gap, under each landing of the branch record's edits.
  - `landing` (depth limit 2) and `landing_depth` (limit 1): the returner creates under `P` or `X`, nests `X` under
    `P` or attaches to `P`; merge 1's landing deletes `P` (alone or with its subtree, at each tombstone frame) or
    nests `X` under `P`.

A run passes when the unmutated merge breaks nothing and reaches every example, and each control breaks the property
named for it. Controls stop at their first counterexample.

| Control | Breaks | What it does |
|---|---|---|
| `MergeByArrival` | P-M2 | orders by arrival, not the agreed order |
| `ApplyAtStamp` | P-M3 | applies the returning entries at their stamps on main's line |
| `NoWitnessCheck` | P-M4 | puts every returning entry in `O` |
| `RefuseAllEarlier` | P-M6 | refuses returning entries before a final entry they conflict with (the old rule) |
| `MergeDropsSide`, `VoidSplitEntries` | P-M6 | drops returning work that conflicts with nothing; leaves out main's voided entries |
| `NoDedupe`, `NoReissueLink` | P-M7 | counts an entry in both lines twice; ignores re-issue links |
| `UnionAdminsAlways` | P-M8 | takes the union of both sides' admins |
| `NoPutBack`, `NoReapply` | P-M4 | keeps a differing outcome; copies without applying again |
| `NarrowReadSet`, `ReadSetMissesOne` | P-M4 | copies an object without its body; leaves one consulted object out |
| `WitnessedInWOnly` | P-M4 | a witnessed entry in `W` only, so it meets a put-back |
| `Stage2Unprotected` | P-M4 | leaves main's entries in `[F_M, A)` unprotected |
| `PutBackWorld` | P-M1 | copies the whole of `O`, the returner's work with it |
| `NoDetach` | P-M4 | leaves a `W`-only object a put-back reached through structure where it was |
| `RemoveReached` | P-M1 | copies that object from `O`, so removes the returner's object |
| `NoLandingPutBack`, `LandingWhole` | P-M9 | `W` never sees merge 1; `W` takes `S_A1` whole |
| `LandingB2Wins`, `LandingVsO` | P-M9 | the returner's version stands where both changed; the put-back is the diff against `O` |
| `SettleBumpsKept` | P-M9 | the settle step changes a kept object's version besides rooting it |
| `NoBranchReplay`, `KeepUsedUp` | P-M10 | leaves main's `Branch`es in the gap out; keeps the sealed rows merge 1 used up |
| `LandingNoSettle` | P-M11 | puts back and stops: an object stays under a gone parent |
| `SettleAlwaysOrphan`, `SettleOwnFrame` | P-M12 | never destroys; reads an object's own joined frame, not its chain's |
| `NoMirror` | P-M12 | roots `X` nested under an object the returner deleted, always |
| `DetachMoved` | P-M13 | detaches the moved object itself |

## Results

| Profile | Inputs | Base | Controls | Time |
|---|---|---|---|---|
| tier1, 2026-11-27 (before @world-chunks's review) | 11,237,520 | holds P-M1..P-M8; 8 of 8 examples reached | 8 of 8 caught | 107 s base + ~15 s controls, 3 threads |
| tier1, 2026-11-27, after the review | 79,845,500 | holds P-M1..P-M8; 13 of 13 examples reached | 8 of 8 caught | 1,135 s base + ~170 s controls, 2 threads |
| step2, 2026-11-27 | 3,494,904 | holds P-M1..P-M8 | 2 of 2 caught (`GlobalBudget`, `StaleAdmSoFar`) | 109 s base, 2 threads |
| **v3 single-pass**, tier1, 2026-11-28 | 79,845,500 | holds P-M1..P-M8; 13 of 13 examples reached | 15 of 15 caught | 641 s base + ~130 s controls, 3 threads |
| **v3 single-pass**, chains, 2026-11-28 | 6,986,424 (re-issue variants included) | holds P-M1..P-M8 | `NoReissueLink` caught (P-M7) | 63 s base, 3 threads |
| witness rule | 1,740 cases (n = 3), 6,540 (n = 4) | sound and complete; residual reached at n = 4 and the only gap | 3 of 3 caught | < 1 s |
| layer 2 | 10 scenarios, 15.6 k-1.43 M states each | holds everything; every sometimes-property reached | 12 of 12 caught | ~40 s |
| **v5**, tier1, 2026-11-29 | 98,091,210 | holds P-M1..P-M15; every example reached (edge 3's diagnostic not reached) | 18 of 18 caught | 831 s base, 3 threads |
| **v5**, chains | 50,268,216 | holds | 1 of 1 caught | 600 s |
| **v5**, two_merge | 146,554,030 | holds | 4 of 4 caught | 2,202 s |
| **v5**, branch | 4,705,344 | holds | 2 of 2 caught | 79 s |
| **v5**, restart (r14: a two-chain author) | 1,800,750 | holds | 3 of 3 caught (`UnclosedWitness`, `ClosurePerChain`, `RemoveWOnly`) | 24 s |
| **v5**, landing (with the `expired` variant) | 13,983,780 | holds | 6 of 6 caught (`TombstoneOnly` included) | 232 s |
| **v5**, landing_depth | 13,698,552 | holds | 2 of 2 caught | 297 s |
| **v5**, witness rule and layer 2 | as above | hold | all caught | < 1 min |

**Found on the way:** with `N_UNW = 2`, a two-entry run whose first entry conflicts spent its whole budget on the
first test and the bisection, so its independent second entry was refused with `MergeBudget`. The user's plan-B
ruling (2026-11-28, "as long as it takes") removed the budget; `DropRemainder` now stands for that loss of later
work. The 2026-11-27 rows above ran with the budget at 3 (`GlobalBudget` as the second step-2 control).

**Settled in @world-chunks's review:**
- A main entry main voided as `Late`, which the returner received and applied, is a returning entry (9.2's intent;
  `E_o` counts main's applied entries). The spec's wording at "The returning entries" says `E_o`, which includes
  voids; that is the spec's to fix (@diverge-eng's), not the model's.
- An add against a remove of one admin is decided by the ordinary order and the witnessed rule (9.6), not by the
  bit-wise three-way formula the first P-M8 used.

**Abstracted, with the reason:**
- Holds don't affect the physics: a grab's outcome depends on the body's motion (`Moving`), which is how a push
  reaches a held ball here; the hand's own forces are pe-world's.
- No permission effects beyond the admin list: the admin ops stand for them, since a permission change refuses
  later entries the same way `NotAdmin` does.
- No `BackStamped` or fork verdicts: 9.2 never applies those entries in any replay, so they are the same as absent.
- The tie rank is one bit per frame (returner before or after main). With two main members (`full`), main's own
  order at a stamp is fixed by author.

**Only in `full`, or not reached (tier1's bounds):** main entries by member 1; contact at two frames; overrides in
`[F_M, A)` other than P-M1's `S_A` and `overridden2` comparison; `AfterMergePoint` (a unit test); a second merge with work still to
admit (P-M7's second merge mostly has an empty `E_r`).

## Layer 2: the members (Stateright)

src/members.rs: two honest voters and the returner B, over a growing final log of cuts (one height per frame; the
agreement itself is models/cuts'). Each member learns cuts, fetches packages by id (verified by hash, from B or any
holder) and applies merges at `F_M + D`, and votes on a cut with the packages in effect there. A cut at height `h`
includes merge entries stamped at or below `h`, each chain as a prefix, and a merge entry only once a quorum holds
its package. The agreement may void an entry; B may go silent; two chains stand for B's `Rechain`.

Scenarios: a retry (two merge entries, one package); two successive packages (`P2` names `P1`), on one chain and
across a rechain; a faulty B serving two versions of its package; two packages for one segment; a faulty B's merge
entry stamped below its package's last intent (beside an honest one); two packages whose `Branch`es bind one parent
original; `M1` refused for good (stamped too low) with `M2` naming it; `M1` void with `M2` naming it; B going silent,
beside a voter's own entry. Each rule has a control:

| Rule | Control | Property it breaks |
|---|---|---|
| A package's id binds its content (r2 Fix 1) | `UnboundPackageId` | same package everywhere (and a false root split) |
| A fetch is verified by hash (9.3a amendment 2) | `NoFetchHashCheck` | no false root split (B serves two versions of one of its entries) |
| One package per segment | `AcceptSecondPackage` | same package everywhere |
| Once, whatever the retries | `NoRetryDedupe` | once |
| `M2` only after `M1` has applied (r2) | `M2AfterFinalOnly` | causal |
| `M2` is decided at its own final cut, refused unless `M1` is final and accepted at or below it (9.3a, @diverge-eng) | `M2WaitsForPredecessor` (r2 as first written) | never stuck: a member holding every final package can vote at every cut it knows |
| The vote waits for the merge (9.3a) | `VoteBeforeMerge` | no false root split |
| `M` is stamped above its intents (r2 Fix 1) | `MBelowIntents` | stamped: no intent takes effect at or before its stamp |
| Q1(b)'s originals deduplicated across packages | `NoOriginalDedupe` | once (per parent original) |
| `M` joins a cut only once a quorum holds its package (9.3a (b), ruled) | `IncludeWithoutQuorum` | available: every final package is held or served by a live member |
| Any holder serves (9.3a (a)) | `FetchFromBOnly` | available |
| Only B's chain waits for `M`'s quorum (amendment 1) | `HoldAllChains` | only B's chain waits: another member's ready entry can always join the next cut |

**Found on the way:**
- r2's "`M2` only after `M1` has applied" halts the line if `M1` is refused for good: no member can vote again
  (@world-chunks; `M2WaitsForPredecessor`'s counterexample). Hence the rule above.
- On one chain, `M1` is final at or before `M2`. Across a `Rechain` `M2` can be final first, and is then refused.
  When both are final at one cut, members apply in application-frame order, a predecessor before its successor at
  one frame: applying in log order applied `M2` alone once its package was fetched (an earlier version of this
  model did). Merge v1 and pe-app must order this way too.

**Not modelled:** amendment 3's resubmission of an `M` that reached a cut without its quorum (it goes `Late`, as any
entry, and B resubmits; the void and retry scenarios cover each half), and amendment 4's storage bound for an
unsubmitted package (a size cap and a time-out on what members keep: a resource rule, not a safety one). At `n = 2`,
a B silent after `M` is final is the ordinary two-member silent case.

## Layer 1b: the witness rule

src/witness.rs. Layer 1 takes the witnessed set as a free choice, so the merge is checked for every set; this checks
the rule that decides it (9.3, "Witnessed": signer other than the author, heads that cover the entry,
`f - s <= B`) against what it stands for, that an honest non-author held the entry within `B` of its stamp. Every
author, stamp 0-3, receipt frame (or never) per honest non-author, and carried statement, at `n = 3` and at `n = 4`
with one Byzantine signer of any statement (9.5's sketch). It must be sound and complete at `n = 3`; at `n = 4` the
collusion residual must be reached and be the only gap. Controls `WitnessByAuthor`, `NoBackdateBound` and
`NoHeadsCheck` must each break soundness.

## Not in the model

- **Hands and player bodies** in a destroyed part are detached, not destroyed: the toy has neither, so every object
  a landing removes is destroyed. pe-world's engine tests cover the detach.
- **A second shared root** (@design-reviewer's F1 case: the returner moves `X` from `P` to another shared object):
  the toy has one. It comes in v5 with merge engine v1 (@diverge-eng), and P-M13's landing half then checks the
  topmost object below the moved one, not only some object below it (@world-chunks).
- **A witnessed re-issue in the gap** using up a sealed original in `O` (@diverge-eng: the landing's sealed-row
  check then compares `O` with `S_A1` less `O`'s own used-up rows): the toy's re-issues never use up a sealed row.
  Also v5.

- **`BelowBase`** (r2 Fix 2): an intent stamped below the base is refused by name in `M`. It is outside 9.2's input
  domain (`E_r` is stamped at or above `fb` by definition), so merge v1 filters it before the merge and tests the
  filter with its own control, rather than this model.

## Not yet

- The full profile's run (about 2e9 inputs, hours) and random walks past three entries.
- Writing the controls' counterexamples and a sample of base inputs as JSON for merge v1's tests to replay (plan
  section 3); results/*.txt holds them as Debug text for now.
