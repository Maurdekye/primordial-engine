# Logic: scripts as systems over the store (WS-logic)

Status: **draft v0**, 2026-11-10, by @iter-bench (WS-logic). Nothing in it is built. It is written on branch
`ws/logic` before `pe-seams` v0 is fixed; section 9 lists what it needs from the seams and from the other
workstreams, for @engine-architect to agree or change.

Owns: `crates/pe-logic` (the host), `crates/pe-sdk` (what a script links against), this document.

Marks: **[V]** verified here or in the named record, with the command or file; **[V file N]** verified by
@fable-reviewer in review file N; **[I]** my inference or proposal. Every proposal is [I] until a test or a
measurement says otherwise. Sizes are soft.

Inputs: `docs/refound-plan.md` (b610464), review files 03, 11 (3.2, 3.5), 13 (Part A), 17 (section 7 wins over
3.5-3.7), `docs/iteration-benchmark.md`, and the user's rulings of 2026-11-10 in `<notes>`.

## 0. The rules that bind this design

| Source | Rule | Where it lands |
|---|---|---|
| User, 100% Rust | No C/C++ compiled into the engine | 5.4: wasmtime's one Unix C file is patched out |
| User, logic is Rust | Scripts are Rust, compiled to wasm32 | 4 |
| User, D11 and Q3c | Every machine compiles every script itself; no machine runs another's build | 4, 6 |
| User, Q3 and Q3a | A code change takes effect at one agreed frame; the owner runs it at once; others keep the old code until their own compile ends, then rewind and replay | 6 |
| User, Q3b | A divergence over 2 s ends in a world-line merge with the main line; nobody waits | 6.4 (M2, with WS-diverge) |
| User, QR (b), Q8; | A per-player field is its player's input, and a shared script reading it stays shared; its plain read is the latest value, or the field's selector; a local script runs on its player's machine only | 7.1 (M2) |
| User, 2026-11-24 | A script is shared or local as a whole, flagged automatically; local files, devices and addresses are off by default, with reading and publishing granted separately; per-frame drawing never feeds the simulation | 7.1-7.3 (design, not built) |
| User, 2026-11-28 | A local script may run once per display frame; what it computes can't affect the simulation directly, but may enter it as its player's input | 7.5 (design, not built) |
| User, 2026-11-28 | Support Resonite's mechanics at near parity, with extra boilerplate on them; the path of least resistance is synchronized code | 7.6 |
| User, 2026-11-29 | Code runs in four contexts: fixed timestep, local draw, pure links and exposed methods | 7.6 |
| User, file 17 answers; U3 | `Pos` cannot become numbers except as `pos - ORIGIN`; saved offsets name their reference; no warning or test, the types enforce it; in M2 | 8 |
| User, U1 | M1 contains a small logic edit authored by an agent | 10 |
| Coordinator | Cranelift from the first build, with metering injected into the module, never wasmi | 5 |
| User, R7 | Live modification of logic by players with authority; sooner commit wins; the loser rebases | 6.1 |
| Fast iteration is priority 2 | Edit to first frame on the author's machine stays under about 1 s for a small script | 11 |

## 1. The model in one paragraph

A **script** is an asset: Rust source, stored as one content-addressed blob in the world model (4.1a), attached to
an object by giving it the script's **tag**, a zero-size component every script has (3.2). Each machine compiles it with the pinned toolchain into a wasm module, then
runs a deterministic **instrumentation pass** that injects fuel and call-depth metering into the module's bytes.
The module exports **systems**. Each system declares the component types it reads and writes. Once per frame the
engine runs each system once over every object that carries the script's tag and the components it binds, handing it the matching rows in one batch and taking
back the rows it wrote. **Nothing in the module's memory survives a frame:** the instance is reset to its initial
image before each frame, so all lasting state is component data in the store, and rollback, hashing, saving and
merging of logic are the store's (file 11, 3.5; file 03, A1). A code commit is an ordinary edit entry with a base
version and an agreed frame.

## 2. Units and names

| Term | What it is |
|---|---|
| **Script** | An asset: a source blob (one crate, 4.1a) plus its declared manifest. Identified by an `AssetId`; each commit makes a new `ScriptVersion` (the hash of its source blob) |
| **Module** | The wasm bytes a machine built from one script version, after instrumentation. Local to the machine: never sent, never stored in the world (Q3c). Its hash is reported for comparison only |
| **System** | One exported function of a module, with a declared signature (section 3.2) |
| **Tag** | The zero-size component each script version has implicitly, named `pe.tag`, its id made like its other components' (6.1). Attaching a script to an object is adding its tag; detaching is removing it, and the script's other rows stay. A system runs over the objects that carry the tag and every component it binds. An object may carry any number of scripts' tags (@coordinator-opus, @fable-reviewer's shape) |
| **Instance** | One wasmtime instance of one module in one domain (one domain per world until M4). Reset to its initial image every frame |

One script runs over many objects in one call. That is the "many small scripts on objects" shape the rulings imply
(file 03, 1) without one instance per object.

## 3. The guest ABI, v0

### 3.1 Imports and exports

- **Imports:** only functions from the module namespace `pe`, from a fixed list per ABI version (3.4). No memory,
  table or global imports. The validator refuses anything else.
- **Exports:**
  - `memory`;
  - `pe_abi_version() -> i32`;
  - `pe_manifest() -> i64`: a pointer and length, packed, to the manifest bytes (3.2). The host calls it once
    after instantiation, under a fixed fuel budget, and validates and hashes the result. A manifest that differs
    between two calls, or between two machines' builds of the same source, is a fault;
  - `pe_run(system: i32, batch: i32) -> i32`: runs one system over one batch. The return is a status (0 is ok);
    any other value, or a trap, is a script fault (3.6).
- **Why a function and not a custom section:** writing the manifest as a static byte array from a `macro_rules!`
  macro is awkward in a const context, and calling a function under metering costs microseconds once per load
  [I]. A custom section can replace it in a later ABI version without changing systems.

### 3.2 The manifest

Per module:
- the ABI version and the SDK version;
- the **components the script declares**: name, fields (name, kind, count), as the store's `ComponentDesc` already
  describes them [V `crates/pe-sim/src/registry.rs:80-172`]. Their ids are assigned by the world model from the
  script version's content hash (6.1), so two scripts cannot collide on a name. **A colour field** (world-model.md
  3.6; @coordinator-opus's colour ruling, item 1, and its syntax ruling after @fable-reviewer) is one
  whose type is pe-sdk's `LinearRgb` (`[f32; 3]`) or `LinearRgba` (`[f32; 4]`, straight alpha), transparent wrappers
  of the arrays: the type is the mark, so `component!` needs no attribute and a script can't mark a field that isn't
  3 or 4 `f32`. A script indexes one like its array (`c[1]`) and converts it out (`<[f32; 3]>::from(c)`), never in:
  construction names the space, `new` for linear values, `from_srgb8(r, g, b)` / `from_hex(0xRRGGBB)` (and
  `from_srgba8`, `from_hex(0xRRGGBBAA)` with alpha `a / 255`, no curve) for 8-bit sRGB, through pe-sdk's one 256-entry
  table (`pe_sdk::color::SRGB8_TO_LINEAR_BITS`, f32 bits computed once in f64), which pe-api's hex is to read too
  (@api-eng's part, not built yet), so a script's hex and the WorldApi's give the same bits; there is no float sRGB constructor (`powf`). `LinearRgb` adds and
  scales (`+`, `* f32`). The manifest carries the
  mark as pe-world's kind byte does, the colour space in the high three bits of the field's kind byte (0 none,
  1 `LinearSrgb`), so an unmarked field's byte, and every manifest without a colour, is as before; pe-logic refuses a
  mark on anything but 3 or 4 `f32` and an unknown space, then sets `FieldDesc.color`, which is in the description's
  schema hash and so in the component's id [V `tests/colour.rs`];
- implicitly, not in the manifest: the script's **tag** (section 2). Every system binds it as well as its declared
  components, without the module seeing it: the runner joins the tag's column into each system's bound objects and
  never copies it in (`Loaded::bind` takes the tag's id after the declared ones) [V `tests/run.rs`,
  `only_objects_carrying_the_tag_run_the_script...`]. A system may therefore bind only engine components and still
  runs only where the script is attached;
- **engine components** it binds, named `pe.<Name>` (`pe_sdk::engine::{Light, Transform}`, byte-for-byte copies of the
  engine's; a script's own names are identifiers, so the two cannot collide). Scripts may write engine components
  (@coordinator-opus): the world exports a table of the engine components scripts may bind, each with
  its id and a "scripts may write" mark (world-model.md 3.2: `Transform`, `Light`, `Appearance` writable). `Loaded::bind`
  refuses a `pe.` name the table leaves out, a layout that differs from the registry's description (size, and each
  field's name, kind, offset, count and colour space: pe-sdk's `Light.color` is a `LinearRgb`, as the engine's is
  marked), and a `write` the mark does not allow. **Marking an existing engine field later is a breaking change** for
  scripts bound to that component, like a layout change: their declared copy no longer binds until the SDK's type
  follows and they rebuild; reading any listed one is allowed.
  **One part of a row is the engine's alone:** `BodyState.digest`, the hash of the body's physics state. When it is up
  to date depends on what a machine last had to prove, so two machines could show a script different values. pe-sdk's
  `BodyState` has no such public field, so a script that names it doesn't build, and comparing or printing a row leaves
  it out. Whatever type a script reads the row with, the host gives zeros there. The rest of the row is written at
  every cut (about ten times a second), the same on every machine [V `tests/peek.rs`];
  v0's SDK ships `Light` and `Transform`; `Appearance`, writable in the table, comes when a script needs it (its
  `BlobRef` field has no SDK kind yet) (@design-reviewer)
  [V `tests/run.rs`, `binding_checks_the_engine_table_and_the_layout`, `the_sdk_engine_components_are_the_engine_layouts`];
- (SDK 4) `uses`: the other scripts this one names, each an alias and that script's **asset id**, which every version
  of it keeps. A component of one is listed as `alias.Component`, with the layout this script expects. It is never
  registered with this script's commit. `pe` is refused as an alias. The author writes the component as
  `pub struct alias.Component { ... }` in `component!`, and `uses: [alias = "<64 hex digits>"]` in `script!`. The id is
  found in the world, by name among the components of that asset's current version, whether or not this machine holds
  its module, so every machine binds alike; when that version changes, the script binds again;
- per system:
  - (SDK 4) its **context**, one byte after the flags: `step` (0, every system before SDK 4), `link` (1, a pure link),
    `frame` (2, per-frame local code) or `method` (3, an exposed method). Only a step system has a stage; the others'
    stage byte is 0. [V: `tests/manifest4.rs`] The decoder refuses what a context may not declare:
    - a link has no commands, events, calls, member list or `reads`, and writes some field of its own object. An input
      may be read **through a reference**: the row on the object that a field of the link's own row names, a field the
      link must itself read;
    - a frame system has no commands, events, calls or `prev`;
    - a method has no `prev`, since it runs at its caller's place. A script with a frame system has no method.

    A shared script with a `frame` system is refused as the local one it is (7.5);
  - `name`, `stage` (3.5) and `mode`: `shared` (default) or `per_player` (section 7, M2). Under the local rule
    (7.1) the mode is set by the build rather than declared, for the whole script [I]. Reading a per-player field
    doesn't change it (7.1, point 2);
  - `bound`: the components every bound object must have, each `read` or `write`, and (SDK 3, manifest v3) three
    field lists: the fields it reads, writes, and reads as last step's (`prev`), each ascending field indices or
    "every field" (3.5's grain). pe-logic refuses a field in two lists, a field the component lacks, a `read`
    binding that writes a field and a `write` binding that writes none. A v1 or v2 binding uses its whole component;
  - `reads_other`: components it may read on objects other than the bound one, through queries (3.4), each (SDK 3)
    with a `prev` mark;
  - `emits`: the event types it may emit, each `once_for_world` or `once_per_player` (file 11, 3.5);
  - (SDK 5) `when`: the fields it waits for, by component (3.5b);
  - (SDK 6) `sets`: what it sets on other objects, by component, with the fields it sets and those it only reads (3.3b);
  - `flags`, one byte: bit 0 `creates` (it may create, destroy and copy objects), bit 1 `physics` (it may set
    velocities and place players, world-model.md 7.9), bit 2 `members` (SDK 4: it reads the member list), bit 3 `draws`
    (SDK 4: a per-frame system that places its objects in the picture, 7.5). A manifest
    from before `physics` has 0 or 1 there and decodes unchanged; any other bit refuses the manifest, so a later bit
    is never read silently as off. A command without its flag faults the call, as a create without `creates` does
    (SDK_VERSION 2);
  - (SDK 4) `calls`: the methods of other scripts it calls, each the script's alias, the method's name and the
    signature the caller expects; and for a method, its own signature. A signature is a list of arguments and a list
    of results, each at most 16 values and 64 bytes of the store's field kinds;
  - a fuel budget class (5.2).

The declared sets are the contract the engine relies on: a system can touch nothing it did not declare. That gives
the skipping of unchanged systems, parallel stages and the per-player split their soundness (file 03, A1;
open research item "sound dependency inference" becomes unnecessary because reads and writes are declarative).

### 3.2a What is switched off, and what is in a folder

(User, 2026-12-24: "when referencing objects directly, being switched off shouldnt prevent them from being read or
manipulated. when listing the children of an object, whether or not switched off objects appear depends on an optional
"include disabled" parameter thats off by default. for most operations like this, include such a parameter", and "reading
state from a switched off object functions as normal, but the switched off object should not influence the world around it
directly". world-model.md 3.2c.)

**No script runs on what is off, a search leaves it out, and whoever names it reads and changes it as ever.** An object is off
if it or anything above it is; a component is if its own `active` or its object's list says so. With a script's tag on that
list, the object doesn't have that script.

| A script | where something is off |
|---|---|
| runs on its objects | not on one that is off, nor on one with its tag or one of its own components off that the system binds. Any other component a system binds may be off: an engine component then only does nothing itself, so a script that colours a lamp goes on while the lamp isn't drawn |
| searches (`pe.query_near`) | not found, and not paid for; the same for the data of a script whose tag is off there. With `Search { include_disabled: true }` (`pe.query_near_with`) it is |
| reads it by its id (`pe.get`), or by a link's reference (3.7) | as if it were on |
| calls a method on it (3.8) | the method doesn't run, since its script is on something that is off, and the caller hears `Off`. The same if only that script is off there, or one of its own components that the method binds. (User, on a switched-off door: "if its on the door, it stays closed. if its on the button, it opens") |
| copies or destroys it | as if it were on. A copy of what is off itself is off too |
| sets its velocity | nothing happens, and it is no error: while it or its `Body` is off, it has no body. Kept for later it would need a row of its own in the domain's state |
| asks whether it is on (`pe.is_on`) | `ctx.is_on(object)`: it is there and on, itself and by all above it. `ctx.has_on::<C>(object)`: that, and it has `C`, which is on too |

- **In a folder no script runs** either: on nothing under a template folder or an object with a `Folder` (world-model.md 7.1).
  A method called there is `Off` too. But nothing there is off for that: it can be read, found and copied, as templates are
  for.
- **What counts and keeps doesn't ask:** the limits (4.4), a re-key, a removal, saves and copies.
- **A script can make its own lamp blink.** Of a `Renderer` scripts may write `active` and nothing else (its mesh and material
  are links, for which scripts have no rules yet): `write: [r: Renderer { mut active }]`, by a system or a link. A write
  binding of the whole component, or of another field of it, is refused at bind. `Collider` and `Body` stay read-only until the
  physics can be told [design: a later piece].
- **If a switch is per player,** its shared value decides for searches and `is_on`, in local scripts too (7.5), so that every
  machine answers the same.
- **Where it runs again it starts afresh.** What a system or link last saw on an object (3.5b, 3.7) and a stop there (3.6) go
  whenever the answer to "does the script run here?" changes, in both directions (world-model.md 7.9). So nothing starts for
  what changed meanwhile, links are right again after the next step (they take turns when very many come on at once), and a
  script that an error had stopped there runs again. Its data stays. With only one of its data components off and on again,
  they stay.
- **What a machine remembers** (`run/away.rs`) is one list of the objects that are off or in a folder, brought up to date from
  the rows that changed: parents, names, folders and switches. It decides nothing: no charge depends on it, four of the
  world's objects and four of its own are compared with the walk up the hierarchy in every step, in released games too, and
  at the first difference it is given up for good and made anew from the world each time [V `run/away_tests.rs`].

[V `tests/switch.rs`; `tests/calls.rs`, `a_door_that_is_off_runs_no_method`; pe-world `tests/script.rs`, `a_scripts_marks_go_where_it_stops_and_where_it_runs_again`]

### 3.3 A batch

For one call of one system, the host writes into the instance's memory, at an address the SDK reserves:
- a header: frame number, tick rate, the domain's seed, the count of rows `n`;
- the object ids of the `n` bound objects, sorted by `ObjectId` (the store's own iteration order [V
  `crates/pe-sim/src/lib.rs:6-8`]);
- one column per bound component, rows packed in that order (structure of arrays);
- an empty command buffer of fixed capacity.

The guest reads the columns, writes its `write` columns in place and appends commands. On return the host:
1. validates every written row (finite floats, booleans 0 or 1, object ids that exist), as the store already does
   for any row [V `registry.rs:177`];
2. writes back only the rows whose bytes changed, so the store's copy-on-write shares untouched blocks;
3. applies the commands in buffer order: create, destroy, attach, emit event, write to another object through a
   declared handle.

A trap or a bad status ends the call at the row that was running. What the system did on the rows before it stands, and
it goes on behind that row in a new call (3.6).

**As built in v0** (pe-logic `run`, 2026-11-11) [V `crates/pe-logic/tests/run.rs`, with the test script
`tests/scripts/tally`]:
- **Layout:** one per script, not per system. Every component a system of the script binds has one offset in the
  SDK's area, sized for the same number of rows; the command buffer is a quarter of the area. So a column stays put
  from call to call, which the copy-in skip needs. Objects beyond one batch's rows go into further batches at the
  same offsets (5000 objects over two systems: more than one batch each, every row right).
- **A system call is all its batches.** Host functions read the store as it was when the call began, so the rows
  and commands of every batch are held until the last batch returns, then the rows are written and the commands
  applied, in batch order. What it did on an object it failed on is left out (3.6).
- **Marks.** Before and after each row the script's side notes the fuel left, by a memory write that the metering pass puts
  in place of the call `pe.mark`, and how far the command buffer got (`layout::Mark`). So the host knows what each object
  used and gave, and which row was running when a call ended early.
- **A row that a call ended on for want of what others took** (the call's fuel, or room in the command buffer) runs again as
  the first of a new call, and has failed only if it isn't enough then. So neither depends on which objects are in a call
  with it. [V `tests/work.rs`, `a_call_too_long_for_all_its_objects...`, `neighbours_take_no_room...`]
- **Engine rows a script wrote** pass the world's edit checks as well as the store's field check: `StageCtx::validate`
  (pe-world's `World::check_script_row`: the edit rules, held pose, no author, since attaching the tag carried the
  owner's consent). With no check given, a call that writes an engine row faults (fail closed; @shader-reviewer).
  A refusal faults the call as `InvalidRow` with the world's reason, and nothing is clamped
  (@coordinator-opus) [V `tests/run.rs`, `an_engine_row_the_world_refuses_faults_the_call`,
  `a_script_writes_an_engine_component_only_where_it_is_attached`].
- **Changed rows** are found against the store: each bound object's row, as it was when the call began, is compared with
  the one in the area, and the rows that differ are validated with the store's own check (`ComponentDesc::invalid_field`).
  The bound objects are those of the smallest bound column that the others have too, and their rows come from one walk
  per column per call that jumps from object to object (`SimStore::rows`). So host work that fuel does not meter is linear
  in the script's own objects, whatever batch size it declares and however long the other tables are
  (`StageReport::join_steps`; @shader-reviewer) [V `tests/run.rs`,
  `the_write_back_finds_exactly_the_changed_rows...`, `a_change_only_in_the_tail_of_a_row_that_straddles...`,
  `finding_rows_is_one_merge_walk...`; `tests/positions.rs`, `objects_elsewhere_cost_a_script_nothing`]. A copy or a
  comparison of a whole run of rows (3.3a) is gone: the tables keep their rows in small blocks.
  A row that refers to an object that no longer exists is not refused: the store does not refuse one either.
- **Command records** name the row that gave them (its index in the batch). A create's id is pe-core's
  `ObjectId::spawned(line, row's object, frame, n)`, `n` counting that object's creations in the frame across both
  logic stages; the new object is a root with the one component the record carries, which must be one of the script's own (v0:
  an engine row on a new object would need the world's check before the object exists; a create of one faults the
  call), and the script's **tag** (below)
  [V `tests/run.rs`, `what_a_script_creates_carries_its_tag`].
  Events go to the stage's report with the emitting object, for the events stage.
- **A script destroys only objects carrying its tag** (@coordinator-opus, replacing the spawn mark of; [V `tests/run.rs`, `a_script_destroys_only_objects_carrying_its_tag`]):
  - What the script created carries its tag, and so does every object an editor attached it to. A destroy of an
    object without the tag faults the call. Giving someone's object one of the script's components (an edit can)
    does not make it the script's: the tag decides. **Adding or removing a script's tag needs the same right as
    editing the object** (world-model.md 7.9), so a script cannot be attached to someone else's object to gain the
    destroy right over it.
  - The tag belongs to one version (6.1); a commit re-keys every row of the old version, tags included, so a new
    version can destroy what an earlier one created.
  - A script's destroy goes through `SimStore::destroy` (the runner undoes a refused destroy and every command of a
    faulting call by restoring the store), and the runner reports every object it removed (`StageReport::removed`)
    as well as the orphans. The world then writes a tombstone for each removed object from its stage-start state,
    so `Undelete` and the delete-order rule hold for script destroys too (@coordinator-opus;
    world-model.md 9.2a).
  - **Holds and locks win:** the world passes a guard; a destroy that would **remove** an object the guard names is
    refused, reported in `StageReport::refused`, and is not a fault (a player grabbing a spawn must not kill its
    script). An untagged descendant is orphaned, not removed, so a hold on it (or on what is beneath it) does not
    stop the destroy (@design-reviewer) [V `tests/run.rs`, `a_hold_on_an_orphan_does_not_stop...`].
  - **On an object a guest made it takes only what that guest made** (world-model.md 7.8a): if somebody else made a part of
    what it would remove, or of what it would leave behind as a root, nothing happens, which is reported, and it is no
    fault. So the command names the object it comes from, as a create does. Its record is 32 bytes: 2,048 of them fill a
    batch's 64 KiB of commands.
  - **Copy, paste and import keep the tag** (it is an ordinary row): a copy runs the script, and the script may
    destroy it. That reverses the spawn mark's rule (copies dropped the mark), and is what a copier usually wants;
    detaching the copy is removing its tag (@design-reviewer).
  - **The orphan rule** (world-model.md 7.5): objects beneath the destroyed one that do not carry the script's tag
    are not taken, nor is anything beneath them. Each surviving object whose parent is removed becomes a root in
    place, keeping its world pose and what is beneath it (`StageReport::orphaned`); an untagged object under a
    surviving parent stays where it is [V `tests/run.rs`, `an_untagged_object_under_a_surviving_parent...`,
    @shader-reviewer].
  - The world passes its own destroy (tombstones), or `SimStore::destroy` is used. A destroy of an object already
    gone does nothing. The orphaning and the destroy are one step: if the world refuses the destroy, or an orphan
    cannot be made a root, the store goes back to its copy-on-write snapshot from before the step, and the refusal
    is reported [V `tests/run.rs`, `a_destroy_the_world_refuses...`]. So the world's destroy must keep its effects
    in the store (N13).
- **Physical commands** (world-model.md 7.9; v0.1.2): `copy` (record kind 4, a `creates` command),
  `set_velocity` (5) and `place_player` (6), both `physics` commands, with fixed payloads (pe-sdk `COPY_LEN`,
  `VELOCITY_LEN`, `PLACE_LEN`; positions as a `Pos`'s row, checked as the store checks a `Pos` field; `copy`'s 4
  reserved bytes must be zero). The runner checks what it can see at parse (the flag, the payload, the position's
  range, finite velocities within 400 m/s and
  an eighth of a turn per frame, and, for `set_velocity`, the script's tag on an object that exists); the world's
  side (`StageCtx::acts`, pe-world `StageActs`) checks the rest when the command applies. A refusal (gone, held, a
  live source, past a limit) is reported in `StageReport::refused` and the call goes on; a wrong-kind target faults
  it. With no `acts` given, a call that gives one faults (fail closed). The report lists what was copied
  (`copied`), the velocities given (`launched`) and the bodies placed (`placed`). A copy's ids come from the same
  per-spawner count as a create's.
- **A `Transform` write on a held object is refused, not a fault** (D3): the runner drops the row before the
  world's check, reports it, and leaves nothing of that batch resident, since the area no longer equals the store.
- `pe_core::fpenv::check_and_reset()` runs before every `pe_run`; a `false` is counted in the stage's report
  (5.2b, N11).

### 3.3a The batch's cost, measured (2026-11-10: a clean window and a shared machine)

Probe: `logic-probe cols` (`spikes/iter-bench/logic-v0/src/cols.rs`, guest `logic-v0/cols_guest`), raw logs
in `spikes/out/iter-bench/logic-v0/cols/` (`clean/`: two runs in a clean window; runs 3 and 4 shared, holders in `runN-load.txt`; run 3 had
no other heavy job at its start). The benchmark's generated game logic runs as six systems (spawn, ai, combat,
effects, inventory, movement) over host-owned columns at 10k objects. Each system declares reads and writes
(`kind: manifest` lines: 14 per-object columns, the world's random state and counters, and the hit list as an
event buffer one system writes and the next reads). Per system and frame the host copies in the declared columns,
calls `pe_run`, and writes back the changed part of each written column, validating it. The reference is the same
split with the world left in guest memory (`resident`).

- **[V] Correct in every mode:** after 180 frames the host's columns are byte-identical to `resident`'s, and the
  guest's hash equals the native split run's. Every undeclared column filled with 0xA5 before each call
  (`poison`) changes nothing, so the six manifests cover every read, and the lost-write check covers every
  write. No row failed validation.
- **[V] Cost per frame,** clean window (20:53:21-20:53:45Z, both heavy slots, normal priority, two runs,
  `cols/clean/`), with the shared-machine runs 3-4 beside it:

| Part | clean, ms per frame | shared, ms | Note |
|---|---|---|---|
| native, the six systems split | 1.26-1.31 | 1.51-1.81 | 1.12-1.14 as one call: the split rebuilds the grid six times |
| `resident`, Cranelift alone | 1.46-1.59 | 1.60-1.88 | the in-memory shape, the old benchmark's |
| `resident`, injected v1 + observation-point NaN | 1.76-1.95 | 1.98-2.52 | |
| `resident`, injected v1 + Cranelift NaN (default) | 2.00-2.24 | 2.47-2.71 | |
| copy in (3.44 MB per frame) | 0.06-0.08 | 0.06-0.08 | every declared column, every call |
| write back by row | 0.55-0.64 | 0.62-0.68 | compare each row, validate and copy the changed rows |
| write back by block (256 B) | 0.18-0.23 | 0.20-0.24 | copy a differing block whole; validate only float, boolean and id columns |
| memory reset (2 MiB image copy) | 0.06-0.07 | 0.06-0.07 | the SDK's fixed heap, restored at each frame start |
| **`blocks-reset`, Cranelift alone** | **1.73-1.87** | 2.14-2.17 | **+0.27-0.28 over `resident`** |
| **`blocks-reset`, injected v1 + observation-point NaN** | **1.93-2.26** | 2.39-2.79 | +0.17-0.30 |
| `blocks-reset`, injected v1 + Cranelift NaN | 2.53-2.92 | 2.85-4.02 | |

- **What that says [I]:** the batch ABI costs 0.30-0.37 ms per frame for this guest (the sum of its parts,
  clean), i.e. 30-37 % of the 1 ms budget, on top of logic that by itself takes 1.1-1.3 ms natively. So this guest is heavier than the
  budget at 10k objects whatever the ABI, and the ABI's own share is dominated by the write-back diff.
- **Options to cut the write-back, not measured. Rulings, @engine-architect 2026-11-10:**
  (a) yes, in the SDK's v0 command set; (c) yes, nothing a script can see changes; (b) not in M1: a missed mark
  loses a write silently, so it comes back only with numbers, as a decision for the user.
  - (a) A system that rebuilds whole objects (spawn: 3 objects a frame) declares writes on all 14 columns, so the
    host diffs 140k rows to find 3. A `creates` command (3.3 step 3) instead of declared writes removes that.
    Measured since [V, shared, `cols/skip/`]: spawn's write-back is only 0.02-0.04 ms of the 0.24-0.29 ms total
    (unchanged blocks cost one memcmp each), so (a) is a structural fix worth little time here. The largest share
    is movement's, 0.08-0.11 ms (pos and vel change on nearly every live object).
  - (b) The SDK marks dirty blocks and the host copies only those, still validating them. A write the guest fails
    to mark is lost the same way on every machine, so determinism holds [I]; whether a lost write is acceptable
    to authors is a design call.
  - (c) Skip copying in a column the guest's slot already holds unchanged since the last call in the same frame
    (memory is reset only at the frame start). Copy-in is already small (0.06-0.08 ms). Measured since [V,
    shared, `cols/skip/`, modes `blocks-skip` and `blocks-skip-reset`; bytes and hashes still equal]: copy-in
    falls from 3.44 MB to 0.89 MB a frame with the per-frame reset (each column once) and to 0 without it, saving
    0.04-0.07 ms. In pe-logic v0 [V `tests/run.rs`: state and fuel equal with and without it]: within a stage,
  across the systems of a script, since the layout is the script's (3.3); every column is copied again at each
  stage's start, as the engine's own systems run in between. **Only write columns are skipped** (corrected
    2026-11-11, @shader-reviewer M2): after a call the host trusts only the columns it has just compared row by row
    with the store, the write columns; a read column is copied in again. The earlier claim, that `forbid(unsafe_code)`
    and shared read slices keep a script from writing a read column, was wrong: `macro_rules!` expands into the
    script crate, so what it calls is public, and a script can open the batch with a declaration of its own in safe
    code [V `tests/run.rs`, `sneak`: before the correction the next system read the forged 999]. The skip now saves
    only a written column's copy into a later reader in the same stage (`count` then `double` in the test).
    A call that gave a command other than an event, or whose methods did (3.8), leaves nothing to skip: a destroy
    moves what it orphans and `place_player` moves the body, after the call's rows are written [V `tests/acts.rs`,
    `tests/calls.rs`].
- **Fuel:** per system call, identical across runs and equal to `resident`'s. With the per-frame memory reset it
  differs from `resident`'s (the allocator starts from its post-init state each frame, so the grid reallocates)
  but is the same in every run [V], so it is deterministic.

### 3.3b Setting fields of another object (SDK 6)

(User, 2026-12-24, on a switched-off door: "if its on the door, it stays closed. if its on the button, it opens".) A system
writes the rows of the objects it runs on. What it may change elsewhere it declares after `write:` and `reads:`:

```rust
pe_sdk::system! {
    fn press(stage: PrePhysics, read: [b: Button], write: [], sets: [Door { mut angle }, Renderer { mut active }]) |ctx, me| {
        let _ = ctx.set::<Door>(me.b.door, |d| d.angle = 90.0);
        let _ = ctx.set::<Renderer>(me.b.lamp, |r| r.active = !r.active);
    }
}
```

- **What:** whatever a system may bind for writing (3.2): the script's own components, those of a script it `uses`, and the
  engine's marked ones, with the same limits (of a `Renderer` only `active`). At most `MAX_BOUND`.
- **Which objects:** those with the script's tag, as for `destroy`. Off or in a folder is no matter (3.2a). **On an object a guest
  made, only what that guest made** (world-model.md 7.8a), whoever wrote the script. Within a method it is the object the method
  was called on that counts.
- **A wrong object is an answer, not a fault,** since players choose targets: `Gone` (also one made in this call),
  `Missing` (no such component), `NotMarked`, `NotYours`.
- **The closure gets the row as the call found it,** a per-player field as its plain read (7.4). A field named without `mut` is
  only read, and one not named reads as zero. **After the call only the `mut` fields go into the row as it is then,** so what
  others wrote to its other fields stays. If two set the same field, the later one counts: two rows of one system that both
  toggle a lamp toggle it once, those of two systems there and back, as with bound rows. A call that is run again object by
  object (3.6) gives every closure the rows from before the first try.
- **Checked as a bound write is:** the world's rules for the row, else the call faults; a held object keeps its place, which is
  reported.
- **In the order (3.5)** a `mut` field counts as written and a bare one as read. **For the replay (3.5a)** such a system sets
  `reads_other`, and every object it named is touched.
- **It costs** what a read by id does, a command, and a written row (4.5).
- **Links, per-frame systems and local scripts can't.** A `sets` entry with `prev` is refused.

The manifest carries it from SDK 6 on. The host function is `pe.for_set(slot, by, object, dst, len)`: a status and the row; the
command (record kind 8) names the calling row, the entry of `sets`, the object, and holds the whole row.
[V `tests/switch.rs`, the tests of `press`; `tests/calls.rs`, `a_method_sets_with_the_rights_of_the_object_it_is_on`]

### 3.4 Host functions

All but `pe.call` are pure functions of the state at the start of the system call and their arguments (`pe.get` in a
system that calls methods sees what they have written, too, 3.8). None reads time, the
machine, or anything outside the domain.

| Function | What it does | Limits |
|---|---|---|
| `pe.get(component, object, dst) -> i32` | Copies one row of a component declared in `reads_other` | Only declared components; a missing row returns 0 |
| `pe.get_sized(component, object, dst, len) -> i32` | The SDK's size-checked form of `pe.get` | The destination length must match the declared row size |
| `pe.member(list, index, dst) -> i32` | The key at `index` of the members present (list 0), joined (1) or left (2) since the last step, in key order; 0 past the list's end (7.5) | The system declares `members`, or the call faults |
| `pe.call(slot, object, args, args_len, results, results_len) -> i32` | Runs another script's method on the object, at once (3.8). 0, or why it didn't run | The system declares the method, at `slot` of its `calls`; at most 64 bytes each way; `run::CALL_FUEL` and the method's own fuel |
| `pe.for_set(slot, by, object, dst, len) -> i32` | Whether the system may set the component at `slot` of its `sets` on `object` from the bound object `by`, and its row (3.3b) | `slot` in the list, `by` in the batch, and the row's size, or the call faults |
| `pe.is_on(object, component) -> i32` | Whether the object is there and on (3.2a); with a component that isn't negative, whether it has that one and it is on, too | An undeclared component faults the call |
| `pe.is_on_for(object, component, by) -> i32` | `pe.is_on`, for the row of object `by`: only that one is a guess if the object isn't here (3.6a) | As `pe.is_on` |
| `pe.query_near_with(component, centre, radius, flags, dst, cap) -> i32` | `pe.query_near`, and with bit 0 of `flags` also what is off | Any other bit faults the call |
| `pe.room() -> i32` | How many more objects the script could make as the call began (4.4) | 0 for a system that doesn't declare `creates` |
| `pe.query_near(component, centre, radius, dst, cap) -> i32` | Finds objects with the declared component and a world position, within an inclusive world-space radius of the centre. Ordered by distance, then by object id | The centre must be in the current batch and is excluded from the results. Both stages accept radii from 0 to 64 metres and return at most `min(cap, 256)` results |
| `pe.rand(object, stream) -> i64` | 64 bits for (step, script, system, object, stream): pe-core's `Rng::for_frame` over the domain's seed, keyed by the rest. A pure function: the same arguments give the same bits, so each draw in a row uses its own stream [V pe-logic `tests/run.rs`: four draws distinct, the same in a fresh world, different in another frame] | The object is a pointer to its 16 bytes; the guest names it, the host keys it |
| `pe.log(ptr, len)` | A diagnostic line for the author's tools only; never affects state | Dropped outside `code.test` and the author's machine |

In `system!`, `reads: [Hand, Pose, MyComponent]` declares the cross-object reads. List those types in
`script!` too. `ctx.get::<C>(id)` returns the row or `None` if it is absent. `ctx.near::<C>(radius, &mut records)`
returns the populated part of the caller's buffer. Both SDK methods fault on an undeclared component. The
query's centre pointer names the bound object for that row. Each 32-byte result contains a 16-byte object id, three
`f32` offset coordinates in the centre's own space, and the world-space distance as an `f32`. The runner
compares squared world-space distances in `f64` before converting the results. Offset conversion uses the composed
scale, whose magnitude pe-sim clamps to at least 2^-100 on each axis.

The runner keeps a grid of the objects with each queried component, and brings it up to date from the rows that changed
since the last search, whatever led from one state to the other (`run/near.rs`). Its cells are the smallest of 0.25 m to
64 m, by powers of two, that are at least the radius wide, and a search looks in the 27 around its centre. Buffered writes
and commands from the same call are invisible to these reads. Fuel covers a flat price, the centre's ancestors, each object
in those cells and the results written: what is near, never the size of the world nor the state of the grid, which differs
between machines. A rolling check, in released games too, compares 4 objects a step with the grid, going round; at the first
difference the grid is given up, each search looks at every object from then on, and the end line says so
[V `run/near_tests.rs`, `tests/positions.rs`'s `objects_elsewhere_cost_a_script_nothing`]. A read also
pays for the row copied and any ancestors
visited to compose a Pose. The ABI version stays at 1. The unused four-argument query is replaced by the
five-argument signature with an explicit centre. SDK manifests at version 2 add the MemberKey and Hash field
kinds. Version 3 adds each binding's field lists and each cross-object read's `prev` mark (3.2, 3.5). Version 4 adds
contexts, references, methods, calls and other scripts' names (3.2). The host continues to decode versions 1 to 3.

There is deliberately no host function for maths. Transcendental functions come from Rust's own library compiled
into the module, so they are the same bytes on every machine [I; to check with the measurements of section 11].

### 3.4a The step count and the time

A script counts by **the domain's own step**: the steps of every session it was open, up to this one (pe-world
`World::steps`). A saved domain goes on where it was closed, and the time in between doesn't count, while the engine's
frames start at 0 in each session. Shared scripts, methods and local scripts are all told the same number, and
`pe.rand` draws by it, so a domain opened again doesn't draw its first session's numbers a second time. The ids of what a
script creates come from the session's line and frame, as before.
[V pe-logic `tests/run.rs`, `a_script_counts_on...`; `tests/calls.rs`, `a_method_is_told...`; `tests/local.rs`,
`a_local_script_is_told...`]

- **`ctx.frame()`** is that step, 64 bits.
- **`ctx.time()`** is it in seconds, an `f64`: exact to far less than a step for as long as a domain can be played.
- **`ctx.time_s()`** is the same as an `f32`. It moves in steps of 1/128 s after 36 hours of play and of 1/16 s after 12
  days, so it is for short effects only.
- **An object taken to another domain** meets another count. A script that stores "ends at step 5,000,000" is wrong there,
  and the engine can't tell: such a script stores how many steps are left.
- A pure link is told neither (3.7).

### 3.5 Order within a frame

- A frame runs stages in a fixed order. Proposed for M1, to agree with WS-state: **inputs applied → logic
  `pre_physics` → physics step → logic `post_physics` → events published**.
- Systems run one after another, and each sees the writes of those before it. Their order comes from what they
  read and write (the user's rule, 2026-11-28): a value written and read within a frame is written first and read
  second, unless a cycle forbids it. Only a cycle delays a value, by one step, and the delay is reported. The order
  is `pe_logic::order` (`Rule::FieldGraph`, the default) [V: pe-logic's unit tests and `tests/order.rs`]:
  - **Nodes.** Every system of every bound script the world hasn't stopped (3.6), plus the physics step (PHYSICS). A
    machine that met the world after a script stopped may never have had its module, so none counts it. A method runs at
    its caller's place, so what it reads and writes counts as its caller's (3.8). A system's key is its script's age
    (`born`, the domain's step at which its asset first ran, carried forward by every later version and through a save, and
    never taken from a commit),
    then the asset id, then the system's index. PHYSICS's key is higher than every system's.
  - **Edges, per field.** The writers of a field run by key, oldest first (an edge from every older writer to every
    younger one), so each sees the ones before and the newest write stands. Two scripts may write one field; the commit warns that one
    write can hide the other's (the order preview below). Each pure reader runs after every writer, so it sees the write that stands.
    A `prev` read runs before every writer, so it sees the value from before this step's script writes (this step's
    hand edits are already in it). A field's hook system (later) is its last writer whatever its age. A system
    that gives the physics step input through host calls runs before PHYSICS.
  - **Stages.** A declared stage is a hard edge: before PHYSICS for `pre_physics`, after it for `post_physics`. It is
    never the edge a cycle drops. A soft edge the declared stages can never meet (from `post_physics` or PHYSICS back
    to `pre_physics`, or from `post_physics` to PHYSICS) is reported at once and left out of the graph. So a
    `pre_physics` reader of what a `post_physics` system writes reads it one step late, and pulls no other system of
    its stage into a cycle. A system with no declared stage runs `pre_physics` if it sorts before PHYSICS,
    otherwise `post_physics` (manifest v3) [I].
  - **Sort.** Strongly connected components (Tarjan), then Kahn's sort of the condensed graph, taking the component
    with the lowest key first. In a cycle, the lowest-keyed member with no hard edge into it from inside the cycle
    runs first. Its incoming edges from the cycle are dropped, and the rest is sorted again the same way. Hard edges
    only run into or out of PHYSICS, so such a member always exists. Each dropped edge is reported: a read as "read
    one step late", a chain edge as "X's write stands over Y's", a `prev` read as "sees this step's write".
  - **Pinned breaks** (the user, 2026-11-29: where a cycle breaks must be "determinsitic and controllable by the
    player"; @coordinator-opus's ruling of 2026-12-01 after @fable-reviewer). The world keeps a table of pins
    (world-model.md 6.6, table 11). A pin names one read: a script asset's system, by name, reading a component, or
    one field of it by name (design-pins-fields r2, @fable-reviewer). It is set by a `SetCycleBreak` edit through the
    log, under the world's edit right (the right to edit the script), so no machine and no player holds authority over
    it. The table holds at most 256 rows, field rows included; a new row past that is refused (`TooLarge`), as is a
    field name that is empty or past 64 bytes, the same on every machine. Rows key on the asset, so a new version of the script
    keeps them; a renamed system no longer matches its row. A version's activation moves a row on one of the script's
    own components (whose ids change each version, 6.1) to the new version's component of the same name, and drops a
    row whose component it no longer has, listing it in the activation's report (@coordinator-opus's ruling); the
    commit's preview says so. A row is three-way: `Cut` (read one step late), `Kept` (read this step), or no row (the
    author's `prev` mark, else the default rule) [V pe-logic `tests/pins.rs`, pe-world `tests/script.rs`].
    - A field name resolves through the component's registered description, never the reader's manifest, so a field
      pin also works on a reader of the whole component (manifest v2, or no field list). A name the component doesn't
      have is reported "no such field", so a typo doesn't look like a pin waiting for a cycle.
    - Rows apply one at a time. Within one (asset, component, system), field rows come first, by their names' bytes,
      then the component row, which covers the rest; otherwise in the table's key order.
    - A row applies only where its read lies on a cycle. It selects the *writers*: those in the reader's strongly
      connected component of the graph as the earlier rows left it that write a field it names (a writer of the whole
      component writes every field). For a `Cut` row, each selected writer's read edges into the reader are all
      dropped (reported as "read one step late", the other fields' as "late with it: the same writer") and replaced by
      pinned `prev` edges: the reader runs before that writer. Cutting only the named field's edge would leave the
      writer's other edges closing the same cycle, for the default rule to break elsewhere, a delay the cycle doesn't
      need (the user, 2026-11-28). So "cut `Health.hp`, keep `Health.max` on time" holds exactly when different
      systems write the two fields; with one writer of both, both go late.
    - The first row to select a writer decides it: a later row that selects it skips it and is reported, naming the
      earlier row. So a `Kept` field row under a `Cut` component row keeps its field's writers out of the cut ("all of
      `Health` but `hp`"); the default rule may still break the cycle there.
    - A `Kept` row turns the reader's `prev` reads of its fields back into current reads, however the `prev` arose (the
      author's mark, or the implied `Transform` read of an all-`prev` `reads:` list): the world's choice outranks the
      script's, as a `Cut` row outranks the default rule. A `Kept` component row leaves alone a field that has its own
      row: that row decides it (@fable-reviewer's F1). If that closes a cycle, it is broken like any other. A `Kept`
      row whose read is still late, as the default rule (or a declared stage) broke the cycle there, is reported "not
      honoured"; it has no shield from the default rule (@fable-reviewer's Q1).
    - A row whose read is on no cycle (and, for `Kept`, with no `prev` to turn) does nothing and is kept for when one
      forms (the user: cuts exist only where a cycle has to be broken).
    - The default rule still breaks any cycle left, but never picks a member with a pinned edge into it from inside
      the cycle. If every member has one, a pinned edge goes instead: of the edges whose drop frees their member, the
      one of the last pin in key order, else the last pin's. A declared stage outranks a pin: a `post_physics` reader
      can't run before a writer on an earlier side. Either way the pin is reported "not fully cut".
    - The order is a pure function of the script rows and the pins, and is recomputed when either changes; replay
      uses the pins in force at each frame.
    - **A player reaches it** through pe-app's console: `cycles` lists, one line per field, every read on a cycle in
      this machine's last order (reading this step's value, or one step late, and what holds it there: the default rule,
      or the row, named), each read a script marked `prev` (or, where the default rule broke a cycle through the mark,
      that it reads this step after all), and each row that does nothing, does only part of what it says, is decided by
      an earlier row, or names no field. `cut <n>` pins line `n`'s field, `cut <n> all` its component, `keep <n>` keeps
      it this step, and `cut <n> default` clears the row that holds it. A kept row that isn't honoured says "cut another
      read on this cycle to keep this one". A dash button can come later on the same data. M2 limit: a pin lives in the
      world, not the script, so a script placed in another world gets the default break there until a pin is set, unless
      the author marked the read `prev` (manifest v3), which travels with the script.
  - **When.** The order is computed at each frame's `pre_physics`, from the scripts bound then, and used for both of
    the frame's stages. It is recomputed only when that set (asset, age, module, tag) changes, so replay uses the
    order in force at each frame. A script that binds only at `post_physics` runs from the next frame. A machine
    that lacks a module reports the frame missing and runs it again with the full order once the module arrives [I:
    pe-replica's test of it comes with the next increment].
  - **What counts.** A bound component read or written, and a component in `reads` (other objects), count. A
    system declared `physics: true` gives the physics step input by host call (velocities, placing players), so it
    runs before PHYSICS. A `pre_physics` system already does, so this changes no order; it adds the edge a
    `post_physics` feeder breaks: its input reaches the next step, reported as a dropped edge
    [V pe-logic `tests/preview.rs`]. Not yet [I]: a create of an object carrying a component (a write of it, for its
    readers), and physics queries by host call (reads of the physics step's output). PHYSICS's own reads and
    writes are one table, pe-replica's `physics_fields` [V: two tests check the writes, field by field for
    `Transform`]: it reads `Body`, `Shape`, all of `Transform` (its scale sizes the shapes), `Node`, `Name`, `Folder`
    (a body under a folder is never built), `Hand` and `Player`, and writes `Transform`'s `chunk`, `pos` and `rot`
    (never its `scale`) and `BodyState`. So a script that writes only a pose's scale runs before PHYSICS, which reads
    it, but isn't a writer PHYSICS overrides. The step's repair of an out-of-limit row can change any field, but only
    trusted code can write such a row, and a repair is a fault, not a write the order covers. A player's `moved` and `prev_feet` are written by the world's frame end, between
    frames. The order's version (`pe_logic::order::ORDER_VERSION`) is in the runner's identity and changes whenever the
    same world could order differently, so two runners that order differently never share an identity.
  - **Grain** (manifest v3, SDK 3) [V pe-logic `tests/grain.rs`]. A binding may list the fields it uses. In
    `write:`, `mut` marks a written field, a bare field is read, and `prev` reads a field as last step's: `write: [h:
    Health { mut hp, max }]` writes `hp` and reads `max`. In `read:`, fields are reads only, and `prev` before the
    binding reads them as last step's: `read: [prev h: Health { hp }]`. A `reads:` entry may be `prev` too (`reads:
    [prev Door]`). pe-sdk resolves the names when the script builds, so a field the component lacks, a field named
    twice, `mut` under `read:` or empty braces doesn't build. The row's type is the whole component either way. So two systems on
    different fields of one component form no cycle, and neither reads a step late.
    - A binding without a list, and every binding of manifests v1 and v2, uses its whole component. A whole use
      counts as a use of every field of that component that any system or PHYSICS names, so a whole write meets a
      field read and a whole read meets a field write.
    - A `pe.Pose` read counts as reading all of `Transform`, and so does any `reads:` entry: `ctx.near` and other
      objects' poses come from Transforms, which a system doesn't declare apart. That read is last step's only when
      every `reads:` entry is `prev` and the system reads or writes no `Transform` field now.
    - A field a system reads both now and as last step's is read now: the current read wins (`read: [h: Health { hp
      }]` with `reads: [prev Health]` reads its own `hp` now). If that closes a cycle, the cycle is reported and
      broken like any other.
    - A write to a field not marked `mut`, a field listed as read in a `write:` binding included, faults the script
      with `InvalidRow`, naming the field. Only that field's bytes are compared, so layout padding never faults. It
      depends on data, so a rare branch can fault mid-game; `code_check`'s run of the author's tests reports it too
      [I]. A read of an undeclared field can't be detected; it sees whatever the order gives.
    - The `reads:` rule changes the order of some existing worlds, and field grain that of rebuilt scripts, so
      `ORDER_VERSION` was 2. It is 6 since stopped scripts have no place in the order (5: pins per field and `Kept`
      rows; 4: a `physics: true` system runs before PHYSICS).
  - **The commit's order preview** (rule 5; design-order-preview r2, @coordinator-opus's rulings) [V pe-logic
    `tests/preview.rs`, pe-app `tests/builds.rs`]. `pe_logic::preview` computes the world's order with and without a
    script version, through the runner's own `nodes_of` and `world_order`, from what this machine's runner computed
    its order from (the bound scripts' manifests and ids, and the pins that cut; pe-replica publishes them as plain
    data with its script notes). code_check, the commit's dry run and the live commit all give its result as
    diagnostics of kind `order` (api.md 7), never a refusal:
    - A field the version writes that another script, or PHYSICS, writes too, one line per pair with the fields.
      Whose write stands comes from the computed order (the one that runs later), not from age: an older
      `post_physics` writer stands over a newer `pre_physics` one. Against another script it's a warning; against
      PHYSICS a note, and a warning only when an object the system would run on has a body now. For a new version
      of a running script it counts the objects both systems run on (its running version's tag and every bound
      component) in the dry run's snapshot; a new script's tag is on no object yet.
    - Changes to the order: dropped dependencies that appear or go away (the two orders' break sets, keyed by kind
      and component, so a field named for the first time changes nothing), and two writers of one field whose
      order flips, such as two systems of one script reordered in the source. Systems match by script and name.
    - The replaced script's systems the version no longer has ("gone"), a world pin whose use changes (a renamed
      system unhooks its pin) or that the activation drops, a `prev` mark of the version's that a `Kept` row overrides
      ("this world keeps `Health.hp` on time; its prev mark has no effect here"), and the active scripts this machine
      isn't running, whose writes it can't check. The preview moves rows on the script's own components as the
      activation would.
    - At most 20 lines, warnings first, then "and N more". Checked as a new script, a version's own running copy
      shows as another writer: code_check's `target` names the script it replaces.
    - Not covered: systems sharing no field can still differ by event order, commands, or two `set_velocity` calls
      on one body.
  - **The old order.** `Rule::KeyThenIndex` runs each stage by asset id, then the system's index, as before this rule.
    It keeps the runner identity runners had then, so a replay of a recording made before it selects it by the
    recording's engine version, never by a manifest's version.
- Later (M2), systems with disjoint write sets and no read of each other's writes may run in parallel, at component
  grain for bound rows. The rule is that the result equals the sequential order exactly [I].

### 3.5a What a stage reports for re-solve step 4

Re-solve step 4 replays only the objects a change reaches (step 4's design d2, L2). A script call's outputs depend only
on its bound rows, the frame, the seed, and the objects listed below. So each stage reports, per script bound to some
object, in run order (pe-logic `StageReport::touches`, pe-world `ScriptTouch`, pe-replica `LogicFx::scripts`). It is not
world state.

- **`touched`**: every system's bound objects. This includes systems that didn't run because the script is faulted,
  or faulted earlier in the frame, since whether a script is faulted can differ between two histories. It also
  includes every object the commands named or changed: creates, destroy targets (also one already gone, or one whose
  tag check faulted the call), and what a destroy removed or orphaned. It also includes every `set_velocity` and
  `place_player` target (named, so also one gone, refused or faulted) and every id a `copy` drew (also for a copy then
  refused, since its ids are drawn before the id check). A faulted call's targets stay in it.
- **`reads`**: what was read without being bound or changed:
  - the ancestors of objects whose `pe.Pose` a system bound (the pose composes every ancestor's `Transform`);
  - the ancestors of destroy targets (an orphan keeps its world pose);
  - the whole subtree of every destroy, refused ones included (the tag and the guard);
  - the spawner's ancestors (the new object's `SimSize`, pe-world);
  - a removed root's stage-start parent and its children (the tombstone's place, pe-world);
  - a `copy`'s source, its subtree and its ancestors (the rows copied and checked, its world pose and scale, whether
    it is a template's);
  - the ancestors of `set_velocity` and `place_player` targets, at the command and after the stage (whether the
    target is inert, or a root).
- **`reads_other`**: some system with bound objects declares a non-empty `reads_other`. Every host path that reads
  another object indexes that list: `pe.get`, `pe.query_near`, and another object's `pe.Pose`. So an empty list reads no
  other object. A script that gives a `copy` sets it too: a source with shapes is checked against the world's shape
  limit, which counts every shape in the world (world-model.md 7.9), so its outcome depends on objects no list bounds.
  So does a system whose module may ask `pe.is_on`, since what is above an object decides that; a system that may ask `pe.room`, and a script that creates once the objects of 4.4 pass half of what the world
  may hold: other scripts' objects can then decide what it gets. Below half, one re-solve is taken not to reach the
  limit [I]. When step 4 goes live, a replay in which that count passes half must be made full. Every script sets it
  once the step's scripts have used more than half of the budget they share (4.5), since what one did can then decide
  what another gets to do. **A partial replay whose own scripts use more than half must be made full too.** If neither
  the step as it was nor the part replayed is past half, the two together can't be past the whole, so nobody runs out in
  the full replay either. **The same goes for links that take turns (3.7),** at half of what is free for all: below
  that, twice as much would keep no link waiting.
- **What scripts make for a guest** (world-model.md 7.8a) sets `reads_other` from half of the guest's limits, or of a cube's,
  on. That is enough only while a world with scripts always runs again whole: half of a guest's limit is 50 things, and one
  press of a button can make more. **Before step 4 goes live, every create and copy for a guest's object must set it.**
- **Whether an object is in play (3.2a) is decided above it,** and no report says so. Enough only while a world with scripts
  always runs again whole. **Before step 4 goes live,** a replay must take as changed, in the state before and in the one
  after, everything under what an edit switched, made a folder or none, renamed or moved (`Footprint::regrouped` and
  `reparented`), and under what a script's destroy left behind, which may come out of a folder.
- **A link's mark (3.7) needs no report of its own.** It is on the object the link is bound to, and changes only when that
  object's rows or the ones the link follows do.
- **Anything new that reads beyond the bound set counts as `reads_other`.** Two such reads are designed but not
  built: per-player fields read by a shared script (7.1), and a shared script's reads of a player's tracking. When
  they land, they set the flag, or are listed in `reads`.

### 3.5b Systems that wait for a change (SDK 5)

A step system may say which fields it waits for, right after its stage: `when: [Bell { pulls }]`. It then runs only on
objects where one of them changed since it last ran there, not in every step. So a script that waits for something costs
nothing until it happens, however many objects carry it. [V `tests/when.rs`]

- **What it may wait for:** fields of its own object that it reads or writes itself, or a whole component. `pe.Pose` and
  other objects' fields aren't among them; a pure link (3.7) can bring those into a field of the object. The value of a
  field that is each player's own is the plain read (7.4).
- **What decides is world state:** a mark for each system and object, as for links (3.7), here a hash of the fields'
  values. So a joiner and a machine after a rollback run it on the same objects. Where the system looks is worked out as
  for links (`run/look.rs`), from the fields it waits for and from which objects it is bound to.
  - *A first look starts nothing.* Where the system has no mark, or one for another list of fields (a new version may wait
    for more), what is there counts as seen. That takes no turn and costs nothing, so a change in the next step is one.
  - *What it writes itself doesn't start it again,* also when a hold refused the write (a link tries again, 3.7): it
    would repeat everything else it does in every step of the hold. What others write there does. [V `tests/when.rs`,
    `a_refused_write_doesnt_start_it_again`]
  - *When the script is taken off an object,* its marks go too, so what changes there meanwhile starts nothing. [V pe-world
    `tests/script.rs`, `a_scripts_marks_go_with_its_tag`]
- **One object a run.** The system never sees the others of the pass: `me` is one object, and `ctx.get` and `ctx.near` show
  everything as it was before the pass. Nothing it keeps in memory may matter to the next object; `code.test`'s run C
  (10.4.2) finds it when it does.
- **A value that changes and changes back between two looks** is missed. Count events upwards.
- **Too many at once take turns,** from the budget links have (3.7): whose last run, or first look, is longest ago
  goes first, and the rest stays due. What one uses beyond its share and what is left comes out of the budget of all
  scripts, so a script with many heavy ones can be stopped for it. [V `tests/when.rs`,
  `what_heavy_systems_use_beyond_their_turns_can_stop_their_script`] What its commands do and make counts in the budget
  of all scripts (4.5).
- **Otherwise it is a step system:** its stage, its place in the order, its rights, and a fault, which stops the script.
- A local script's systems can't wait yet.

### 3.6 Faults

Every trap is deterministic under section 5: fuel, call depth, `unreachable`, an out-of-bounds access, an integer
divide by zero, a bad status, an invalid written row, a command buffer overflow, memory growth past the limit.

- **A fault counts for the object it happened on, not for the script** [V `tests/run.rs`,
  `a_fault_stops_the_script_on_that_object_only`]. The script rests on that object and goes on with all others. So a mistake
  far away stops nothing here.
  - *How the object is found:* its row was the one running (3.3, Marks), or what it wrote or asked for can't be. What the
    script did on it is dropped, and what it did on the others is therefore exactly what it would do if those objects
    weren't there [V `tests/run.rs`, `what_a_script_does_elsewhere_is_as_if...`].
    - What it runs for an object can't depend on the others in its call (4.1b), so none of them has to run again.
    - If a command can't be done, the rows and commands of the others are applied again without that object's. To find all
      that fail at once, each object's commands are then tried by themselves, one after the other, since a command can
      fail because of another object's.
    - *What methods did for it* (3.8) is taken back too. If other objects may have seen that, the call runs again without it.
    - A trap leaves the script's memory in the middle of something, so it goes back to its start.
    - Links (3.7) and systems that wait for a change (3.5b) run on one object at a time anyway [V `tests/when.rs`,
      `a_waiting_system_stops_only_on_the_objects...`].
    - Without a failure none of this runs. A script that is stopped somewhere costs one walk along its marks more.
  - *The mark is world state:* a row on that object, with the domain's step, the fault's code and the system, in a
    component every script has without declaring it (`pe.stopped`, world-model.md 7.9). Like the marks of 3.7, nobody
    edits it, and no copy and no save has it. A mark from before the running version first ran doesn't count, so a new
    version starts on every object again.
  - *It stops everywhere,* marked in its `modules` row as below, in three cases: leaving objects out makes others fail, eight
    times in one step; failures use up what they may in one step, and its own used the most (4.5), as a script does that
    never ends on three objects at once [V `tests/work.rs`, `a_script_that_never_ends_on_too_many...`]; or it is a version
    from before there was such a mark. Where limits go by cell, it stops for the first two on all its objects in that cell.
  - *A method* (3.8) that fails stops its script on the object it was called on. If its caller then fails too, neither has
    happened, and only the caller's script stops.
  - *A player's local script* (7.5) still stops as a whole, on that player's machine only.
  - *Its author is told* on the console: on how many objects, which ones (up to nine), and what went wrong on the last.
    Again when there are ten times as many. It is read from the marks, so a machine that joined later says the same.
- What it wrote and asked for on that object is discarded. That includes a fault while
  the call is applied (a create the store refuses, past a world limit or onto an id that exists): the runner takes
  the store's copy-on-write snapshot before it applies a call and restores it, with the spawn counts, on a fault
  [V `tests/run.rs`, `a_fault_while_applying...`; design-reviewer]. The snapshot costs a reference
  count per column, but each column the call then writes is copied once more on its first write [I, unmeasured;
  checking every command's preconditions before writing would avoid the copy if it shows].
- A script that overflows rustc's shadow stack (the 64 KiB of 4.2, in linear memory) faults as an out-of-bounds
  access before the depth meter fires: the stack sits below the data and grows down past address 0 [V pe-logic
  `tests/run.rs`, `sink`]. Recursion with no frame in memory hits the depth meter [V, `dive`]. Both are the same on
  every machine, since the module's bytes fix every frame's size.
- A script that stops everywhere is marked **faulted at frame F** in its `modules` row (6.1), keyed by asset, with the
  fault's kind as `runtime::Fault::code` numbers it (1 Fuel, 2 Depth, 3 Unreachable, 4 OutOfBounds, 5 DivideByZero,
  6 IntegerOverflow, 7 BadConversion, 8 IndirectCall, 9 BadPointer, 10 Status, 11 InvalidRow, 12 BadCommand,
  13 Other; never renumbered; `HostStack` has no code, being local) [V `tests/runtime.rs`, `fault_codes...`]. That is world state:
  hashed, rolled back, replayed and shown in the inspector (D14d, extended to every trap, as file 03 proposed).
  In v0 the runner reports the fault and runs no more of the script's systems that frame; the caller passes the
  set of faulted scripts in at each stage and keeps it as world state (N4), so the runner itself holds nothing
  across frames that a rollback would have to undo.
- A faulted script does not run again until a new version is committed or an editor clears the mark.
- One fault isn't a system's own: the budget all scripts share ran out (`Fault::StepFuel`, code 1). 4.5 says which
  script it stops.
- The author receives a structured error: script, version, system, frame, kind, and for fuel and depth the budget
  that ran out.

A peer process never panics on anything a module does [I; a test in 10.3].

### 3.6a What isn't here

With regions a machine has a part of the world (world-model.md 3.5a), and a script may ask for something that isn't in it.
**It is never told "there is none" of what isn't here.** `pe_world::stage_part` says of anything it asks for whether it is as
everybody has it (here, gone or never made), a guess, or not here.

- **Not here:** the run on that object ends where it asks, and leaves nothing: no row, no command, nothing a method wrote for it.
  It is no fault: the script goes on elsewhere, isn't stopped there, and runs there again in every step until that has come.
  What it used it pays for as a run that went through. A system that waits for a change, and a link, stay due.
- **Then the object is a guess** (world-model.md 3.5a, `World::open`), and so is what its rows name if the system calls methods or
  gives commands, since it may have changed that. If a method asked, that holds for each one on the way to it and what its object
  names, whether it was called or told. Nothing of it is signed. Once the missing part has come, the frames since are
  stepped again.
- **Something that is a guess counts, and what comes of it is one too:** the object it was read for, what methods wrote, what
  commands changed and what they made. Only what a script does to its own thing gives that no new reason, if the thing is a guess just for a
  place that isn't here (`Open::away`): it's as right as the thing, and certain once the place is here. Between two things it is
  one. [V `tests/calls.rs`, `what_a_script_does_to_its_own_thing...`; pe-replica `what_goes_where_nobody_is_may_have_a_script`]
- **`ctx.tell` asks for nothing** (3.8a): the run goes on, and what was told happens where the object is (3.6b).
- **It asks** at `ctx.get`, `ctx.is_on`, `ctx.has_on`, `ctx.set`, `ctx.near` (all of the ball, on every level), `ctx.call`, a link's references, and the target of a
  command; for a destroy and a copy with all that hangs below.
- **The object it is read for** comes with a `get` and an `is_on` (the imports `get_for` and `is_on_for`), so that each reader can have its own answer. A module
  built before that says none: then all of its batch are taken for readers.
- **In a world that is here whole** it costs one look at a flag in each `get`, search, call and command.

**Known limit:** a script that finds an object by `ctx.near` and would have changed that, but ended before for want of something
else, leaves it as sure. Whoever has all of it tells what became of it (world-model.md 3.5b).

**Scripts in a place stand still while nobody is there, and catch up at most a minute when somebody comes. A script that has to run all the time belongs on something that lies in no place.**

- **No system and no link runs on an object for which time stands still** (world-model.md 3.5a; `StageCtx::stands`): nobody is present in its cell, and it isn't something that still moves
  together with a thing in a cell where somebody is. That is asked once as the step begins, after the presences, and holds for both logic stages.
- **What is due there stays due:** a system that waits for a change, and a link, run once somebody comes, in the minute that is caught up. An object that a waiting system never saw gets its first mark
  there too (3.5b), so that a change after that isn't lost.
- **At rest it costs nothing,** however much is due there: it's only asked about again as somebody comes or goes, or if it is moved itself (`run/look.rs`).
- **What a running script does there** isn't held back: a method called on such an object runs at once.
- **Without this** a script where nobody is looked at places that are old here, and made its own thing a guess with every step, whatever had been decided about it.

[V pe-replica `tests/scripts_stand.rs`, `tests/old_scripts.rs`]

[V `tests/calls.rs`, `tests/links.rs`, `pe_world::stage_part`]

### 3.6b What a script did elsewhere

**Far from an object nobody says anything of a run there that can't be done here,** and it is no guess: those who are there run it, and here the object is only a copy. That holds also in
the one step for which it was just told [V pe-replica `tests/old_scripts.rs`, `what_was_told_of_something_far_is_no_guess_for_its_script`].
**Known limit:** another script near this player that reads that object in the same step, after the object's own script, sees it without that run and takes it for certain. From the next step on
the object is an old copy again, and the reader is a guess.

Where nobody has both ends of what a script does, those who have the object run it, and what it did goes to whoever needs a part of
that (`pe_logic::run::afar`; the design is in `regions/64`).

- **An outcome** is what one run did, a system on an object: the object's changed rows by component name, the methods it called with
  their arguments, its commands, what it cost (4.5), and what it asked for beside its own rows. Never what a call gave: whoever has the target
  runs the method on it.
- **The calls that a method made in turn are in it too,** each with the one it was made in. Whoever has the outer one's object runs
  that, and the inner ones come of it. Whoever has only an inner one's object makes that call again, with the outer methods
  running around it. What such an outer method did by its commands is said only by the objects it did it to: these are a guess
  there, until somebody who knows says how they are (world-model.md 3.5b).
- **What came of a call by `ctx.tell`** isn't part of the outcome, since whoever makes it may not have its object. Whoever has that runs
  the method, and what it called in turn is told by itself (`StageReport::onward`, `pe_world::ran::told_in`), to go in right after
  that call. How deep calls go counts from the system on, over all machines.
- **One that is too large to be told** says so, with what it did something to. All that is a guess wherever the run can't be done, as is
  its object. Silence would say that it did nothing.
- **It is noted** (`StageCtx::note_runs`) for each run that asked for more than its own rows or did something to another object,
  also if it did nothing, so that whoever can't run it knows that. One that failed says where its script stopped. A guess is
  never noted.
- **It goes in where the run would have been** (`StageCtx::afar`): among the objects here by their ids, or by their turns for a
  system that waits for a change. So calls from two places on one object add up as in one world.
- **What can run here runs here,** whatever is said of it. What is said goes in only for an object that isn't here, or where the run
  ended for want of something (3.6a): then the system runs once more, with that in its place. If both say something else, that is
  counted (`StageReport::afar_differs`).
- **Somebody may speak for an object** (`StageCtx::spoken_for`): then a run there that can't be done here, and of which nothing is
  said, did nothing, and the object is no guess.
- **Of an object that is here** all of it goes in, and that object is no guess any more. **Of one that isn't** only what it does to
  objects that are here; what it made comes as a thing of its own.
- **A guest's object that isn't here** reaches no more than if it were (world-model.md 7.8a): an outcome with commands names the guest
  who made the object. [V `tests/calls.rs`, `a_guests_button_that_is_elsewhere_removes_nobody_elses`]
- **It is checked like a run here:** only rows the system writes, of the right size and with legal values, and only commands and
  calls it declares. Else none of it goes in (`StageReport::afar_refused`).
- **What it cost counts where its object is** (4.5), on a machine that can't do it as on one that can.

**Known limit:** where links wait for their turns in some cells and not in others (4.5), what comes from elsewhere goes in as if none
waited.

**A call that can't be made here,** since its method needs something that isn't here, is taken back by itself; the calls before and after
it stand. Its target is a guess, with whatever the call had changed by then and what the target's rows name. A run that names a call
its script can't make, or an argument that is no legal value, is refused whole before anything of it goes in.

Whom it is told, and what is checked of whoever tells it: world-model.md 3.5b.

[V `tests/calls.rs`, `run/afar.rs`, `pe_world::ran`]

### 3.7 Pure links (M3)

A **pure link** is a function from declared fields of an object to other declared fields of it (the user, 2026-11-29:
"a special "pure" functional input-output computation", "that also mimics how driven values work in resonite").
pe-sdk's `link!` declares one; its manifest context is `link` (3.2). [V `tests/links.rs`]

**The rule.** At a link's place in the step's order, its output fields hold its function of its input fields. So a
field a link writes is **driven**: anything else written to it is put back in the same step.

- **It runs only where it is due.** The world keeps a **mark** for each link and object: a hash of the inputs the link
  read at its last run there, the outputs it wanted, and the version of the script. While the object's rows give the same
  hash, the link rests on it. Anything else, a script's or the physics step's write as much as an edit's, makes it due.
  - *The mark is world state,* so every machine runs a link on the same objects: a joiner, a merge's copy, or a machine
    after a rollback. What a machine remembers only tells it where to look.
  - *It holds what the link read, not what is there after the pass.* So a link that reads another object's driven field
    is due again when that field changes in the same pass.
  - *It holds what the link wants, not what is there.* So a write that a hold refused is tried again until the hold ends.
  - *It holds the version,* so a link's new formula reaches objects at rest.
  - *Nobody else writes it,* and it isn't the author's data. It sits in a component every script with links has without
    declaring it (`pe.marks`, world-model.md 7.9), with a field for each link, and for each system that waits (3.5b). A
    copy of an object starts without marks, so each link runs once on it.
- **A link looks only where something changed** (`run/look.rs`), so the objects at rest cost nothing, however many carry the
  script [V `tests/links.rs`, `objects_at_rest_cost_a_link_nothing`].
  - *Where that is* follows from the rows, compared with those of its last look: the object's own, the object a reference
    names, everything above a pose it reads, and the values players published. The objects that weren't at rest then
    are looked at too: a hold ends without changing a row.
  - *It decides nothing.* It may name an object too many, never one too few: debug builds look at every object and
    compare. As it compares states, not writes, it is right after a rollback, a restore or a background swap.
  - *A rolling check, in released games too:* each look compares 4 of the world's objects and one it remembers, going
    round, and every one it would run on, and counts them. If one had been left out, or is gone, the link looks at every
    object in that same pass and from then on, and the end lines say so. The machine can be out of step until then. A
    self-check that steps the world again wouldn't find it: it looks through the same memory [V `tests/links.rs`,
    `an_object_left_out_is_found_and_the_memory_given_up`, `an_object_that_is_gone_is_forgotten`]. It covers systems that
    wait for a change (3.5b) too [V `tests/when.rs`, `a_missed_change_is_found_within_a_round`].
  - A machine without a last look, one that joined for example, looks at every object once.
  - *What still grows with objects at rest:* a table that changed is compared row by row. Where a link reads a component
    with published values, all published values, holders and owners are compared, once for each such link.
- **Links that are due take turns when there are too many** (@coordinator-opus, 2026-12-22).
  - *What they may use in a step* is a budget of their own, half as large as the systems' (4.5), which they share with
    systems that wait for a change (3.5b). Half of it is split into an equal share for each of either kind, of every
    script that isn't stopped. The other half goes to whoever comes first in the order. So no link or system keeps
    another link from running, and no script is stopped for links that stay within this.
  - *Every link that is due gets at least one run,* whatever that takes. **What a pass uses beyond its share and what is
    left of the free half comes out of the budget of all scripts (4.5),** and counts for the link's script. So all of it
    together stays within one and a half times `STEP_FUEL`, and the one run that goes over that, at most a quarter more.
    A script whose links each take a lot can be the one that stops. Ordinary links rarely get there: only once about 850 links and waiting systems are due in one step, and then
    each pays for a part of one run. [V `run/work.rs`, `what_links_use_beyond_their_turns...`]
  - *Who goes first:* the object whose last run is longest ago, and of two the one with the lower id. One the link has
    never run on takes its place when it is first seen, which its mark keeps. So no object gets a second turn while
    another waits, and new objects, however many come, don't keep an old one waiting. [V `tests/work.rs`,
    `links_that_are_due_on_too_many...`, `new_objects_dont_keep...`]
  - *At today's price of a run* about 850 runs fit in a step, over all scripts, before any link waits, and up to about
    1,700 for a link that is alone [by the prices in `run/work.rs`]. Up to there, a driven field follows in the same
    step. **Beyond it, some follow a few steps later.** This is a limit
    that rises as links get cheaper, and the one exception to the user's rule that values are written before they are read
    in the same step (2026-11-28).
  - *What a reader sees meanwhile* is what stands in the field: in most cases the link's last value, or what something
    else wrote there. `ctx.late()` is true for a system if a link that ran before it in this step, and drives a component
    it reads, still has objects waiting.
  - One function decides that a link waits, `run/work.rs` `Turns::another`.
- **A link keeps and learns nothing but its inputs.** For that:
  - *It sees only what it declares.* Undeclared fields, its own outputs, the object's id, the frame, the seed and the
    step rate read as zero. It is handed only its own part of the batch area, which the host writes whole before each
    run, and the host keeps the rest of the area zero.
  - *It can't read what it writes another way.* An object's pose is composed from its own `Transform` and its
    ancestors', so a link that reads its own object's `pe.Pose` and writes any field of its `Transform`, scale included,
    is refused with the reason. One that places its object works from `Transform` or from other components.
  - *It keeps nothing.* It runs in an instance of its own, one object at a time. The host zeroes its part of the
    area after each run. If the module's memory (all but the dead stack) or its globals are then not as they started,
    the script faults, however the write got there.
  - *Its fuel limit is per object* (`run::LINK_FUEL`).
  - *A fault is the same everywhere.* The link stops on that object, and the pass goes on with the others.
- **What it costs today** [V `tests/links.rs`, `cost_of_a_link_on_500_moving_objects`; release, idle priority, a busy
  PC]: a run is 6 to 10 us, so one link on 500 objects takes 3 to 5 ms in a step that changes all their inputs, and a
  rollback pays that again for each replayed step. Objects that move while the link's inputs don't change cost 0.8 ms at most.
  Until a run is about ten times cheaper, links aren't recommended as the standard way to drive fields.
- **Order.** A link has no stage. It runs after every writer of its inputs, and after every other writer of its
  outputs, whatever their age. That places it before or after the physics step: one that reads or drives what physics
  writes (`Transform`'s position) runs after it, so a collider it moves meets the world there on the next step. A cycle
  through links breaks as any other (3.5).
- **Another object's fields.** `through: [b.target -> h: Health { hp }]` reads the row of the object that the link's own
  `Bar.target` names, as an `Option`: `None` when it names nothing, or an object without the component. So a bar
  follows a player's health in the same step. A link that reads this way the field it drives sees it as it was before
  the link's pass, so a chain of objects follows one a step, whatever their ids. A reference may even
  lead back to the link's own output: to the object itself, or to the pose of a child that moves with it. Such a field
  takes one step each step, the same on every machine, and may never come to rest. The objects named are in the stage's
  report as reads (3.5a), never as `reads_other`, whether the link runs, is skipped or faults.
- **An editor is told.** pe-api refuses an edit that would change a driven field (`not_permitted`, naming the link and its
  script), unless the same change takes the link off the object. A stopped script's links drive nothing (3.6). This is
  judged on the editor's own machine and before any entry exists. It reads which links are bound from the runner's
  published inputs, so nothing of it is world state, and an edit that arrives anyway is put back. A query lists an
  object's driven fields (`ObjectView.driven`), and the Index marks each with a small link, the link's name and its
  script (the user's choice). A player's own value of a per-player field can still be set.
- **Two links on one field of one object:** the younger's value stands, as with two systems.
- **One step's window.** A `prev` reader of a driven field, or a `pre_physics` reader of a link that runs after physics,
  can read an outside write to it before the link puts it back. It is the same on every machine (accepted,
  @coordinator-opus). Field hooks, later, divert such a write instead.
- **A held object's pose** is the holder's: a link's `Transform` write is dropped until the hold ends, as a system's.
- [I] A per-player input gives its plain read (7.4), so everyone computes one value. Each player's own value from their
  own input comes with local draw (7.5).
- **A link that writes a per-player field** sets its base value, as any shared script's write does (7.4, Q-A3), and
  holds only that: a value a player published for themselves stays theirs.

### 3.8 Exposed methods (M3)

An **exposed method** is a function of a script that another script's system calls on an object, inside its own call
(the user, 2026-11-29: "a sense of exposable methods that other scripts can link to and call"). pe-sdk's `method!`
declares one, with context `method` (3.2). A caller declares it with `methods_of!`, lists it in its system's `calls:`,
and runs it with `ctx.call(door::open, object, (force,))`. [V `tests/calls.rs`]

**The rule.** A method runs at once, as part of its caller's call, with its own script's rights: the components it
binds, on an object that carries its script's tag. A caller can't widen that, whatever its own rights are.

- **What names it** is the script's asset id, the method's name and the object. The first two are in the caller's
  manifest, so which scripts can call which is known before anything runs. Only the object is data.
- **Values.** The arguments and the result are component field types, at most 64 bytes each way. The host checks them as
  it checks a row. A method whose kinds aren't the ones its caller declares isn't that method.
- **What it sees** is the store as its caller's call began, with every row that methods wrote since. So three callers in
  one step add three to a counter. The caller's `ctx.get` sees those rows at once. Its own bound rows (`me`) and
  `ctx.near`, in the caller and the method alike, stay as they were.
- **What it writes** lands with its caller's writes, before them. If the caller faults, all of it is dropped.
- **What it creates, destroys, throws and emits** (3.3's commands, with `creates`, `physics` and `emits` as for a system)
  is its own script's: a new object carries that script's tag, and its caller needs no such right. It happens with the
  caller's own commands, before them, a method's own after those of the methods it called. Until then nothing has
  changed: an object that a method destroys can still be called in the same step.
- **An error isn't a fault.** `ctx.call` gives a `CallError`, nothing is written, and the caller goes on. Every one is
  the same on every machine:
  - `Gone`: the object is gone, isn't one of the method's script's, or lacks a component the method binds;
  - `NoMethod`: that script isn't bound here, or has no such method. A script whose module this machine hasn't built yet
    is no such case: the step waits or runs again, as for that script's own systems (6.2);
  - `Stopped`: that script has faulted, now or before;
  - `Busy`: the method writes a component of the object that its caller, or a caller of that one, writes on it too. It
    counts every object the caller's system is bound to, whichever batch the call comes from;
  - `Circle`: that script is running already, further out in the same chain of calls;
  - `TooDeep`: more than 8 scripts (`run::MAX_CHAIN`), one inside the other;
  - `Off`: the object is switched off or in a folder, or the method's script or a component of its own is off there (3.2a).
- **Whose fault it is.** A method that panics, or writes a row the world refuses, loses what that call wrote, with what
  it called in turn, and **its own script** stops **on that object** (3.6). Its caller gets `Stopped`. If the caller itself
  faults after it, neither happened: it is as if it hadn't called. A method must not trust its arguments: another script
  can stop it on an object by passing something it panics on. A few commands can fail only when they happen, such as a
  throw of an object with no body. Then the caller's whole call is undone and runs again in the same step, and is told
  `Stopped`: undoing only the method would leave a caller that was told it worked. Fuel and call depth are **the
  caller's**: a method runs on what is left of both, so one that never ends stops the system that started it, on the
  object that called, and no method on the way.
- **What a call costs.** About 4 to 6 us on a desktop PC, besides what the method itself does, so 1,000 calls take 4 to 6 ms
  of a step's 16.7 ms at 60 Hz [V `tests/calls.rs`, `cost_of_1000_calls`; release, a busy PC]. The caller pays it in
  fuel: 10,000 units (`run::CALL_FUEL`) and the bytes of the rows and values, so one batch of a system can make at most
  about 1,500 calls, and all scripts together about 6,000 in a step (4.5).
- **No circles.** A script can't be entered while it runs, so no chain of calls may come back to a script on it. A door
  whose system calls the button's `light`, and a button whose system calls the door's `open`, are fine: neither method
  calls on. code_check and the commit refuse the script that would close a circle, and name the way round, method by
  method. Two commits made at once can still do it: then the call that comes back gives `Circle`, on every machine.
- **Order (3.5).** What a method reads and writes counts as read and written by every system that can reach it, so a
  system that reads a door's angle runs after those that push the door, and one that throws things through a method runs
  before the physics step.
- **Re-solve step 4 (3.5a).** A system that calls methods can reach any object, so it reports `reads_other`. Every object
  it named is in its `touched`, whether or not the method ran, and so is every object the methods' commands named or made.
- **Random numbers.** `ctx.rand` is fixed by the step, the method, the object and the stream (3.4), so two calls of one
  method on one object in one step draw the same numbers.
- **Who can't call.** A pure link has no effects, so it calls nothing. A local script would change shared rows from one
  machine, so it can neither call nor have a method (7.5).
- [I] **By name, later.** A dynamic impulse (the user's "just addressable by name rather than by an engine reference") is
  the same call with the script left open.

**How.** The scripts a system can reach are lent to its call, with one working copy of the store that the methods write
to. Each write keeps the row before it, so a method that traps is undone alone. The module instance is the script's own:
a method shares its systems' memory for the frame, and an instance a trap left half-way is reset before its next use.

### 3.8a Telling instead of calling

`ctx.tell(door::open, object, (force,))` runs the same method at the same moment, and **gives the caller nothing back, not even an
error.** It is the natural form for a button and a gate (@engine-architect, @design-reviewer, 2026-12-24). With regions the caller
often can't know whether the object exists or its method fails, so a script that relied on it would behave otherwise there.

**With regions, `Gone` from a call may also mean "nobody found it in time"** (world-model.md 3.5c): on a very slow line for a few
seconds of an object that is there. A script that does something final then, such as deleting itself, should ask again first.

- **What fails is the method's own fault:** its script stops on that object, and the author sees it there. That holds for running out
  of fuel too, which in a call is the caller's.
- **The method runs on fuel of its own,** at most 100,000 units (`run::TELL_FUEL`), and what it uses goes to the account of its object's
  cell (4.5). The caller pays only for setting the call up, as in a call.
  - **Known limit:** so 10,000 units at the caller can cause ten times as much in another cell, and the scripts there pay for it.
- **If the caller itself fails after it,** nothing of it happened, as with a call.
- It is listed in `calls:` as a call is, and counts as one for the order and for circles.

[V `tests/calls.rs`]

## 4. Building a script

### 4.1 What a script crate may contain

- One crate, edition 2024, depending only on `pe-sdk` (and later on an allow-list of pure crates, by hash).
- **No build script and no procedural macro,** in the script or in `pe-sdk`. Both are compiled for the host and
  need a host linker, which a player may not have (file 03, defect 2). `wasm32-unknown-unknown` links with the
  `rust-lld` that ships with the toolchain [I; section 11, item 6 checks it]. So `pe-sdk`'s macros are `macro_rules!` only.
- No `unsafe` outside `pe-sdk`: the build service compiles the script crate with `-F unsafe_code` (pe-sdk keeps
  its own) [V pe-logic `tests/lamp.rs`: the lamp builds; a script with an `unsafe` block is refused]. It protects the
  SDK's own invariants inside the guest (no aliasing column slices: `Batch::write` hands each column out once; `ctx`
  checks its row). **The host trusts none of it** (corrected 2026-11-11): the sandbox is the wasm boundary, every
  written row is compared and validated, and the copy-in skip trusts only those compared columns (3.3a (c)). A rule of the
  script build (pe-seams RULINGS.md, "The script contract").
- **The build service enforces these** before it runs the compiler [V `tests/lamp.rs`,
  `a_script_crate_outside_the_rules...`]: the script's `Cargo.toml` passes a strict line allowlist
  (`build::check_manifest`: sections `[package]`, `[lib]`, `[dependencies]`, `[workspace]` only; `pe-sdk = { path
  = "..." }` the one dependency; no `build` key, no profile, patch, target or build-dependency section; anything it
  does not recognise is refused, not interpreted), and the crate folder may hold no `build.rs` and no `.cargo`.
  The script's `pe-sdk` path must lead to the engine's own pe-sdk, the folder the caller of `build::build` names;
  otherwise a script could have another crate named pe-sdk built, with a build script or a procedural macro
  (@shader-reviewer, round 2) [V `tests/lamp.rs`, `a_script_may_not_choose_its_own_pe_sdk`].

### 4.1a The source: one blob, with its size in the row and a cap (R-L1)

For divergence.md 10's R-L1 (@diverge-eng; @coordinator-opus). The cap's number is decided
(@coordinator-opus); the rest is for @design-reviewer.
Without a size the repair can see, a dishonest source stretches a rung-2 repair's `T_module` wait up to a blob's
64 MiB (18.6 hours at the thin links' 1 KB/s). Both halves of R-L1, because each is cheap:

- **Size in the row: the source is one blob, not a tree.** A script version's source is a single blob, a canonical
  archive of the crate. The `modules` row and `CommitScript` already name it by `SimBlobRef`, hash and `u64` length
  (world-model.md 3.4, pe-world `ModuleRow::source`), so the row then gives the whole source's size before any byte
  is fetched. The length cannot lie: a fetch reads exactly that many bytes and checks them against the hash, so a
  peer that sends more or fewer fails the check like any corrupt blob. V, the version, stays the blob's hash.
  Divergence.md 4.2's per-level deadline (nodes naming their children's lengths) is then not needed: `T_module` is
  known from the rows alone.
- **The archive, so that the same crate gives the same V everywhere:** the bytes `"pe.src.v0"`, then for each file,
  in byte order of its path, `lp(path) ‖ lp(bytes)`, where `lp` is a `u32` little-endian length and the path is
  relative to the crate root and `/`-separated, with no duplicate. Only the crate's `src/**.rs` files are in it.
  **`Cargo.toml` is not** (@design-reviewer's Low on c66e6cd5): it is the one free-form file, and the cheapest way
  to commit a build fault on purpose (a path, git or registry dependency, a `build =` key, features, another
  edition). The build service writes it from one fixed template, with the package name `script`, edition 2024 and
  the engine's pe-sdk as the only dependency, so 4.1's manifest rules hold by construction. The build service unpacks it into a fresh folder and
  builds there (4.2), so no path of the author's machine enters the module. **Refused at apply** (@coordinator-opus, option A of @world-model's): one pure function, `pe_world::script::check_source(&[u8])`,
  checks the format and the path rule below. `CommitScript` calls it on the source, which under the cap always rides
  inside the entry, and refuses an archive that is not canonical (bad magic or lengths, unsorted, a duplicate, a
  path outside the rules) as `Invalid`; the old version keeps running. pe-logic's build service calls the same
  function before unpacking. Refusing at build instead would make a malformed commit a failed build on every
  machine, voided only once enough voters had built and posted `BuildFailed` that the quorum was unreachable (6.2a item 4),
  rather than refused at once.
- **Paths that unpack the same on every filesystem** (@design-reviewer). Otherwise one V could build
  different crates: `src/A.rs` and `src/a.rs` are one file on Windows and on macOS by default, names that differ
  only by Unicode normalization collide on macOS, and Windows refuses or rewrites reserved names and some
  characters. So every path is `src/` followed by directory segments and a file segment. A directory segment is 1 to 64
  bytes of `[a-z0-9_]`; a file segment is a stem of 1 to 61 bytes of `[a-z0-9_]` and then `.rs`, 64 bytes at most
  with the extension (no bare `.rs`). A whole path is at most 128 bytes and 8 segments, `src` included, so that
  unpacked under the build service's folder it stays well inside Windows's 260-character `MAX_PATH` and no
  machine's build fails on its OS alone (@design-reviewer's Medium on world/source-check 1babd1b7); the build
  service keeps its own folder short enough for that [I]. `src/lib.rs` must be present and every file must be
  UTF-8, since without either no machine could build it (@world-model's additions, approved by @design-reviewer).
  pe-world's constants are the rule: `MAX_PATH`, `MAX_SEGMENTS`, `MAX_SEGMENT`, `path_ok`. No
  segment's stem may be a Windows reserved name (`con`, `prn`, `aux`, `nul`, `com0`-`com9`, `lpt0`-`lpt9`; @chunks-reviewer's L1). That is
  also the shape a Rust module name takes, so no real script loses anything [I]. ASCII only and lower case only,
  so no two allowed paths collide after case folding or normalization.
- **A cap: `MAX_SOURCE_BYTES` = 256 KiB** in v0, `pe_world::script::MAX_SOURCE_BYTES` (@world-model). `CommitScript` with a longer `source.len` is refused `TooLarge { limit }`, checked first, from the
  length alone, without opening the blob; pe-logic's build service imports the same constant. It bounds the wait
  for one module at `W_fg + 262 s + T_build` = 284 s with divergence.md's `R_thin` = 1 KB/s and `T_build` = 20 s. And it keeps every source under the 1 MiB limit
  for simulation blobs that travel inside their edit entry (world-model.md 3.4), so a machine that received the
  commit entry has the source. A machine that gets the `modules` rows through an import (a rung-2 repair) and not
  the entry still fetches the blob by hash; that is the wait `T_module` covers, sized from the rows' lengths
  (@diverge-eng).
- **The cost on a thin link [I]** (@design-reviewer's Low): a source inside its commit entry crosses the author's
  link before the author's later entries, so a 256 KiB commit at 1 KB/s delays the author's own chain by about
  262 s, and their hand entries meanwhile arrive late or void. The 1 MiB in-entry rule already allowed this; the cap
  makes 256 KiB the largest case. The alternative is to send sources on the bulk lane by reference, as blobs over
  1 MiB already go, so that the entry stays small and only the build waits. For @coordinator-opus to decide whether
  M1 cares; M1's edit is the 1.2 KB lamp (about 1 s).

Sizes, crate `Cargo.toml` plus `src/**.rs`, so slightly above the archive's [V, `wc -c` on 2026-11-13]:

| script | bytes | fits 256 KiB | at 1 KB/s (1,000 B/s) |
|---|---|---|---|
| lamp (pe-logic tests) | 1,213 | yes | 1.2 s |
| tally (pe-logic tests) | 6,881 | yes | 7 s |
| benchmark guest, 6.4k lines (`spikes/iter-bench/guests/logic_mono`) | 188,993 | yes | 189 s |
| benchmark guest, about 18k lines (`guests-x3`) | 518,019 | no | 518 s |
| benchmark guest, about 45k lines (`guests-x8`) | 1,342,178 | no | 1,342 s |

**Decided: 256 KiB** (@coordinator-opus), to be revisited if real games hit it; a larger game
splits into several scripts. 256 KiB holds about 8,900 lines at the 6.4k-line guest's 29.5 bytes per line, much more than M1's
agent-authored edit needs (the lamp is 1.2 KB). It still leaves the slowest honest single-module repair at under
5 minutes on the thinnest link. The alternatives considered:
- **64 KiB:** a 88 s worst case, but it refuses the 6.4k-line benchmark guest, our only measured
  "realistic" logic.
- **1 MiB:** about 35,000 lines, with an 18-minute worst case. It is the in-entry limit, so nothing larger could
  travel inside a commit anyway.

A script bigger than the cap is split into several scripts, or waits for a later version of this rule (M2: a
per-world setting, or a source that depends on a shared library asset). **Built:** pe-world has the format,
the cap and the check (`MAX_SOURCE_BYTES`, `check_source`, `source_files`, `pack_source`; @world-model,
world/source-check, main c3962919), and `CommitScript` refuses a non-canonical archive at apply. pe-logic's build
service packs a crate's `src` with `build::pack`, refusing a file the archive cannot carry rather than skipping it,
and builds an archive with `build::build_archive`: it checks it with the same `source_files`, unpacks it into a
fresh folder beside the template's `Cargo.toml`, and builds there [V `tests/archive.rs`: the lamp packs canonically
and builds to the same bytes unpacked at two depths; a `.txt`, an upper-case name, a hyphen and a non-UTF-8 file are
refused; a non-canonical archive is refused before anything is written; a work folder the service did not write is
never deleted]. The service marks its work folder before it first writes there, so an unpacked script it was stopped
half-way through writing or deleting is cleaned up by the next build instead of refusing every later one [V
`tests/build_for_row.rs`, `a_half_deleted_script_folder...`].

### 4.1b What a script does on an object doesn't depend on its other objects

Machines hold different parts of a world, so a script's result on an object may not depend on which other objects its
call covers. The build sees to that beforehand, from the source alone and so alike on every machine (6.2b):

- **A script has nowhere to keep anything.** The word `atomic` isn't available to it: in `core`, only what is in
  `core::sync::atomic` lets safe code change a `static`. Fixed tables in a `static` are fine. `std` doesn't link,
  `alloc` finds no allocator, and `core::arch::wasm32`, whose `memory_grow` tells how often it was asked, isn't available
  either; a finished module that changes or asks for the size of its memory is refused as well. This holds for `core` at the pinned toolchain, and is checked again when the pin moves.
- **It reaches no row but its own.** What holds a whole batch is in `pe_sdk::__pe_own`, for the SDK's macros, and a
  name that starts with `__pe_` is refused in a script. `tests/own_files.rs` lists what `pe_sdk::guest` offers, so
  nothing joins it unseen. Only `component!` makes a component: one written by hand could hold a reference, and a row's
  bytes would then say what it points to.
- **A row's address says nothing.** Safe code can read one as a number, so each row is handed to a system's body as a copy
  in one place.

### 4.2 The build

- Toolchain: pinned by hash (D75), with `wasm32-unknown-unknown`.
- **The service runs rustc itself, without cargo** (@design-reviewer, @logic-eng): once for pe-sdk, once for each script.
  - pe-sdk is compiled once for each build identity (6.2b) and target directory, into a folder named after that identity.
    It is made beside its place and renamed, and no script's text is read for it. Its hash lies beside it and is checked at
    every use: a library a power cut left damaged is made again, or rustc would report an error at the first line of every
    script [V `tests/build_isolation.rs`, `a_damaged_pe_sdk_is_made_again...`]. A failure of pe-sdk's own compile, for a
    limit too, is `Local`.
  - Each compile gets an empty folder of its own, and that folder goes with it. So nothing one script's build leaves is
    read by the next one's [V `tests/build_isolation.rs`, `one_scripts_build_leaves_nothing_the_next_one_reads`].
  - What only cargo would read decides nothing: configuration files, its home folder, pe-sdk's `Cargo.toml` (a
    test holds that file to what the service does: edition 2024, no dependency, no feature).
  - The variables cargo sets (`CARGO_PKG_NAME` and its kin) don't exist. No script could use them before either
    (6.2b, `own_files`).
- Profile: `rel-fast`, the user's settled profile: opt-level 3, no LTO, 16 codegen units, `panic = "abort"`
  [V profile in `spikes/iter-bench/guests/Cargo.toml:26-32`]. It builds about as fast as `dev` and runs about 12
  times faster [V `docs/iteration-benchmark.md`, finding 2]. **Except incremental, which the script build turns
  off** (2026-11-11, @design-reviewer and @shader-reviewer L1, raised to @coordinator-opus): rustc
  promises a warm incremental cache the same semantics as a clean build, not the same bytes, and fuel follows the
  bytes. Every machine's build is the canonical one, the author's included, because the author's module hash is
  what the others compare (6.2 step 3). The 16 codegen units stay: a non-incremental build partitions the same way
  every time [I; the test below compares a warm rebuild with a clean one]. Decided (a), incremental off for every
  build, by @coordinator-opus on @fable-reviewer's advice, with conditions: every output-affecting
  setting is pinned rather than left to a default (below); the identity test also runs across two OSes (Windows and
  Linux, `scripts/iter_bench_xos.sh`, below); and it runs in the landing gate (with @provenance-eng). Its edit-time cost, measured in a clean window
  on 2026-11-13 on the `tally` script: 0.347 s per edit with incremental off against 0.265 s with it on, +0.08 s
  [V `docs/iteration-benchmark.md` 3.4]; loading the built module adds about 5 ms (metering 0.9 ms, Cranelift
  4.1 ms).
- **Pinned, nothing left to a default or to the machine:** the profile keys above plus debug assertions and
  overflow checks off and no rpath; `-C target-cpu=mvp` with exactly the features of 5.3
  (`+bulk-memory,+multivalue,+mutable-globals,+nontrapping-fptoint,+reference-types,+sign-ext`, the list
  `rustc --print cfg` gives for `wasm32-unknown-unknown` today; yet pinning it changed the lamp's bytes, sha256
  601ba93d to d71f7a24 [V], cause not isolated [I: the CPU name LLVM tunes for, or the flags entering cargo's
  metadata hash, which there was then]; @shader-reviewer: `target-cpu=mvp` also changes the CPU LLVM's cost model tunes
  for, `generic` by default); the linker (`rust-lld`); and what goes into the symbols' names (`-C metadata`, fixed words
  that say nothing of the machine). They are all on rustc's command line (`build::COMPILE`, `CODEGEN`). The
  16 codegen units do not depend on the core count. What remains is the toolchain itself, pinned by hash (D75).
  **Do not simplify the pins away** (@design-reviewer): dropping one, even to a value equal to today's default,
  changes the bytes and so every module hash, and a default may move with a toolchain.
- Flags fixed by the build service, never by the script: the target features of 5.3, a 64 KiB stack
  (`-C link-arg=-zstack-size=65536`; the 1 MiB default made most of the old spike's memory [V file 03 appendix]),
  `--remap-path-prefix` for every path (the script's folder, pe-sdk's and the target directory: pe-sdk's
  panic locations survive `strip`, @shader-reviewer M3), and no debug information. [V `tests/lamp.rs`,
  `the_module_is_the_same_bytes...`: the lamp built from two copies of the sources at different places and depths,
  each with its own target directory, and rebuilt warm after a change and its undo, gives the same bytes and module
  hash, and no folder name is left in it; without pe-sdk's remap the two copies give 9,585 and 9,569 bytes.]
- **Across OSes, every source file is remapped whole on Windows.** A folder remap keeps the host's separator below
  the folder: from main 3353d65f the lamp built on Windows and on Linux (WSL, the same rustc 1.99.0 b940084d7 and
  LLVM 23.1.1) gave 9,473 bytes each but sha256 d71f7a24 and aaf59021, 3 bytes apart, all in panic locations in
  the data section: `/pe-sdk\src\guest.rs` and `src\lib.rs` against `/pe-sdk/src/guest.rs` and `src/lib.rs` [V
  `scripts/iter_bench_xos.sh`, log in `spikes/out/iter-bench/logic-v0/xos/`]. The build now remaps, on Windows, each
  file under pe-sdk's and the script's `src` (sources and `include!`d files) to its forward-slash name (the script's also by the relative path
  rustc is given), and the Windows lamp became aaf59021, Linux's bytes [V]; the identity test refuses a `\` beside
  `src` in a module (it fails without the remap). A module brought in with `#[path]` from outside `src` is not
  covered by the remaps; it is refused by the dep-info check (6.2b), on every machine alike. (Before the
  build-asymmetry ruling, the module-hash comparison reported it as a build fault, which @coordinator-opus had
  accepted; under the ruling a build only some machines pass splits the session, 6.2 step 3.) The flags grow with the file count: 301 files
  make 114,652 characters on Windows, past the 32,767 a command line holds there, so rustc gets its arguments in a file
  [V `tests/lamp.rs`, `a_script_with_many_files_builds_the_same_module`]. Alternative not taken (same ruling: not worth leaving the pinned stable toolchain): rustc's
  `-Z location-detail=none` drops file names from panic locations altogether, but is unstable (needs
  `RUSTC_BOOTSTRAP` on the pinned stable toolchain).
- The build runs as child processes below normal priority, one at a time per machine, in its own target directory per
  world.
- **The author builds what the others build** (@shader-reviewer's Low 2 on v6-r1): the author's module, the
  `author_module` its commit names, is `build::build_archive(build::pack(dir))`, the archive it commits built from a
  fresh folder with the template's `Cargo.toml`, and never `build::build(dir)` on its own crate, whose package name
  and manifest are the author's. Every other machine builds the archive, so any other path risks a module hash
  nobody else reproduces. Today the two give the same bytes (the lamp, 9,473 bytes: the package name does not reach
  the stripped module), and `tests/archive.rs`, `a_direct_build_of_the_authors_crate_differs_only_as_pinned_here`,
  pins that, so a change shows up [V]. `build::pack` also refuses a symlink or junction under `src`, and anything it
  cannot read, which the author's own build would otherwise still see (@shader-reviewer's Low 1) [V the same file,
  `pack_refuses_a_link_under_src`, with a junction on Windows].
- **Reproducibility is a requirement, not an assumption:** two machines' builds of one source must give the same
  bytes, or their states differ and the hash tree finds it. And every member must be able to build every script:
  a member whose build fails splits off (6.2 step 3, the user's ruling), so 6.2b's prevention keeps
  a build a function of the source and the build identity alone. Shown so far for six dependency-free modules on two
  x86-64 machines only [V file 03]. The M2 acceptance (same bytes on all four hosted platforms) is the test.
- **Saved modules** (joiner archives, piece 3): pe-app's build service keeps the metered module of each committed
  version it built (an active row's or a pending commit's, never a `code_check` build) on disk, keyed by the version,
  this machine's toolchain and SDK, and the agreed module, at most 64 of them, the least recently used dropped. A
  rejoin, a restart or a merge's replay loads it instead of building again. It is still this machine's own build
  (D11), and it loads only if its bytes hash to the agreed module; a damaged file is deleted and built again [V pe-app
  `tests/builds.rs`].

### 4.3 The sandbox

M1 runs rustc on source from a trusted second machine on a LAN. rustc on strangers' source needs a sandbox
(file 03, defect 2), which is unbuilt; it is an M3 item, before public worlds. Until then, committing code needs the
`code` permission, which strangers do not have (Q6) [I].

### 4.4 Limits: what a script may take of every machine

Every machine of a domain runs its scripts, so each limit is judged from what all of them hold, never from what one
has free, and all of them refuse the same scripts. The numbers are v0.3.0's starting values, together in
`pe_world::script`, to be raised in a later release if real games need more.

| what | the most | when it is judged |
|---|---|---|
| a script's source (4.1a) | 256 KiB (`MAX_SOURCE_BYTES`) | as the commit applies |
| scripts in a domain | 256 (`MAX_SCRIPTS`) | as the commit applies |
| a script's memory | 1 MiB (`MAX_SCRIPT_MEMORY`) | when it is built, and as it runs |
| a script's compiled module | 512 KiB (`MAX_MODULE_BYTES`) | when it is built |
| new objects a script makes in one step | 1,024 (`MAX_MADE_PER_STEP`) | as the create or copy applies |
| objects scripts may bring the world to | 4,096 (`MAX_SCRIPT_OBJECTS`) | as the create or copy applies |

- **The number of scripts** is the assets with a current version, local scripts included, plus those with data and no
  running version (6.2c), the new ones waiting to activate among them. A new script past it is refused `TooManyScripts { limit }`, and nothing changes. **A new version of a script
  the domain has always goes through**, and scripts already there are never touched. A first version that was voided
  gives its place back, unless an object has its data (6.2c), and so does a removed script (world-model.md 7.9a). [V pe-world
  `tests/script.rs`, `a_full_world_refuses...`]
- **A script's memory** is its 64 KiB stack, the 256 KiB batch area, its statics, and what it adds while it runs. What it
  sets aside at the start is in the module's bytes, so every machine refuses the same build (`Refused`, 6.2a item 2), and
  the author's editor says how much it is and what to do. While it runs, `memory.grow` past the limit gives -1 (5.1).
  Every script of ours sets aside 384 KiB [V, 28 builds]. A machine keeps a copy of a script's starting memory, so 256
  scripts take at most 512 MiB, and about 200 MiB at today's size. Memory is only working space: it is wiped every frame.
- **The compiled module's** limit is on the bytes the build gives, before metering. Our largest script is about 60 KB
  [V], and 189 KB of ordinary game logic compiled to 264 KB [V `docs/iteration-benchmark.md`]. At that rate the largest
  source allowed gives about 370 KB, so whoever keeps to that limit rarely meets this one [I, from one example]. [V both
  build limits: pe-logic `tests/build_for_row.rs`, `a_modules_size_and_memory...`, `a_script_that_takes_too_much...`]
  - *Why there is one:* every machine keeps each script's machine code in memory. Modules of just under 1 MiB became 0.4 MiB
    of it (conversions between numbers), 1.2 (sums in memory), 4.2 (branches) and 6.8 (nothing but calls) [V
    `tests/runtime.rs`, `size_of_the_largest_modules_code`, x86-64]. So the worst script at the limit takes about 3.4 MiB,
    and 256 of them about 0.9 GB [I, calculated], besides the memory above. A machine keeps the machine code of old
    versions too, until the session ends.
- **The objects scripts make.** A copy is one for each object in it; what a method makes counts for the method's script.
  - *What the world holds* is counted from the store as the step begins: every object with a script's tag, once for each
    tag, plus what all scripts have made in the step. So it is the same on every machine, whichever modules each holds. A
    destroyed object's place is free from the next step.
  - *Past a limit* a create or a copy does nothing, whole: it isn't a fault, and the script runs on. **`ctx.room()`** says
    how many more it could make for this object as the system began to run, so it can ask first. The author is told once for each version
    of the script, on the console, with the limit and what to do.
  - *By cell* (4.5): both limits are then for each cell of the world. What is made in a step counts for its maker's cell
    until the step ends, and from then on for the one it lies in. So a chain reaction can put more than 4,096 into a
    neighbouring cell within one step; that cell then makes none. [V `tests/made.rs`, `a_full_cell_makes_no_more...`]
    The shape limit goes the same way (world-model.md 7.1).
  - *People aren't limited.* What a player places, copies or imports is never refused for this. An object a player attached
    a script to does take a place, since it carries the script's tag.
  - Why these numbers: a ball pit of 1,000 fits in one step and four of them in the world; the tower game's towers have
    about 30 pieces each. An object that makes another of itself each step stops at 4,096 in under a second, instead of
    never. [V all of it: pe-logic `tests/made.rs`, `tests/acts.rs`, `a_copy_without_room...`]
- **After a merge** the number of scripts is judged as the world's other counts are (divergence.md 9.3): a returning script past the
  limit is refused with the reason, in the agreed order, so every machine refuses the same ones and the report names each
  commit. A script the others' line let in stays, so the merged world can hold more than 256, by fewer than 256 more; it
  then takes no new ones. [V pe-world `tests/putback.rs`, `a_merge_refuses_the_same_scripts...`]

### 4.5 All scripts' work in one step

All scripts share one budget of work per step, over both stages, so that together they can't freeze the world for everyone.
It is a brake against runaway scripts, not a promise about the length of a step:
**`STEP_FUEL`, 60 million units of fuel** (`RunSettings::fuel_per_step`). One call may have a quarter of it, so a
script that never ends is stopped for that by itself (`Fuel`, 5.2) and leaves the others their share. A call that is too long
for all its objects is made in parts.

**What counts.** Everything a script causes: what its code runs, and what the engine does for it, at the prices in
pe-logic's `run/work.rs`:

- finding a system's objects, by how many carry the script, and copying their rows in and out;
- each row it changed;
- each command, with every object it walks, makes or removes, also when it is then refused;
- composing poses, `near` queries, and making its memory ready the first time it runs in a step, with that of every script
  whose methods it can reach;
- a method, which counts for the script that called it (3.8).

**It is counted by object:** what an object's row used, by its marks (3.3), and a fixed price for what is done for all together
(finding them, each batch, the memory), as if the call held only the objects that count together. What a call covers besides
never matters.

Pure links have a budget of their own (3.7), and cost nothing where they rest. What they use beyond it counts here.

The price depends on the shared state alone, never on what one machine had cached, so every machine runs out at the same
call. A machine that skips a copy is faster, not cheaper. [V `tests/work.rs`,
`what_a_machine_kept_changes_no_cost`]

**Objects no script touches cost nothing,** however many there are: the same work costs the same in a small world and in a
large one. [V `tests/work.rs`, `objects_no_script_touches_change_no_cost`] A `near`
query pays for the objects near its centre (3.4).

**By cell.** In a domain whose machines hold only parts of the world, no machine knows the sum over all of it. There this
budget, that of failures, and that of links and waiting systems (3.7) are each cell's own (`StageCtx::cells`): an object counts
for the cell it lies in as the step begins, and what is made in the step for its maker's. Whoever has a cell has all of it,
so all of them count the same.

- *Where a cell runs out,* no script runs in it until the next step, and one is stopped on all its objects there, by the rules
  below among those that ran in it. Every other cell goes on, also with that script. [V `tests/work.rs`,
  `only_the_cell_that_ran_out...`]
- *Everything in a cell goes as if there were nothing else in the world* [V `tests/work.rs`, `a_cell_goes_as_if...`: random
  worlds of five cells, beside each cell alone].
- *Cells are looked up only when it matters.* No cell can have used more than all do together. So while that stays within one
  cell's limits, only a record is kept; if it doesn't, each cell's account is made from it. The result doesn't depend on
  when.
- **What a run cost is told with what it did** (3.6b; `pe_world::ran::Cost`), since a machine with all of a cell can't do a run there
  that needs something from the next one. So the cell runs out in the same step for everybody, and the same script is stopped on
  the same objects. [V `tests/calls.rs`, `a_cell_runs_out_alike...`, `failures_run_out_alike...`]
  - *It is all that the run used,* with the methods it called (3.8) and what its commands did. A failed run says that it failed, and
    counts among the failures. More than the whole budget is no cost anybody can have: such a word is passed over.
  - *One that did nothing isn't told.* If it asked for something outside its cell, it counts at a fixed price for everybody: 2,000
    units, or 16,000 if its script can search. Only one that used more says so. **Known limit:** 3,750 such searches in one cell are
    all a step has room for, though each may have used less.
  - *Where the cell ran out,* nothing of the call happens there (below), and its runs are told with their cost alone. So silence always
    means that a run did nothing for no more than the fixed price.
  - *Until the cost of some run is known,* what else runs in its cell is a guess if it may have had no room: if as much as the dearest run of
    that system here lately, for each unknown one, would have used up the budget there or what failures may use, or, for one that
    takes turns, would have left the others fewer. More is possible, but maybe nobody can do that run, and then no word ever comes: with all that a call may use, three
    such objects would leave nothing in their cell sure. If somebody can, the step is done again with their word.
    [V `what_may_have_run_out_is_a_guess`]
  - *If only a guest says it,* who could have made it up, it counts for no more than the fixed price, until somebody says the same who may change
    what others made. The rest of what they say counts like the unknown above: if it could make a difference, the cell is a guess.
    [V `what_a_guest_says_a_run_cost_uses_up_no_cell`]
  - *All this goes by the world,* also on a machine that tells nobody or steps a piece of the past.
  - **Known limit:** a machine that has only the called object runs the method for a caller elsewhere (3.6b) without counting it. The
    caller's cell pays for that, so its script is the one that is stopped, and never the one that was called.
- *A machine with several full cells* computes several budgets in a step. Its remedy is to hold less of the world.
- In a domain where everybody holds everything, the whole world counts together, as described here.

**When the budget runs out:**

1. The call under way is undone, and no script runs until the next step. What ran before it stays.
2. **One script is stopped,** as by any fault (3.6: code 1, until a new version is committed). It is the newest of those
   that used more than a 256th of the budget in this step. If none did, since hundreds of small ones add up, it is the
   newest of those that ran, so that the domain isn't over in every step to come. **A script that a guest committed**
   (world-model.md 7.8a) **goes before all others among them,** the newest such one first, so a guest's old script can't
   get an admin's new one stopped.
3. Its author is told that the scripts did too much together, not that one of its systems is broken.
4. In the next step all others run as usual.

- **"Newest" is by the version that runs:** the domain's step at which it first ran (`changed`), which a save keeps, and
  of two in the same step the one with the later key. No machine's clock counts. So an old script whose new version is heavy is a new one. **A game its author
  has just edited can therefore be the one that stops,** also when another script grew.
- **Why the newest:** what already ran is protected, so nobody can push a game out by adding heavy scripts. The price:
  if an old script grows until the budget is gone, newer ones with a real share stop first.
- **If another script already stopped everywhere in this step,** nobody else does: the next step has the room it took.
- **A rollback decides again,** like everything else here: the budget is counted from the state and the step's own
  calls. If a late input means it never ran out, the stop is undone with it, and the other way round. [V
  `tests/work.rs`, `a_late_input_undoes_the_stop_or_brings_it`; pe-replica `tests/logic.rs`,
  `a_script_stopped_for_too_much_work...`]
- **A player's local scripts** (7.5) share a budget of their own on their machine: `STEP_FUEL` in a step's pass, a
  quarter of it in a pass before a display frame. Past it one stops there, by the same rule, on that machine only.

**Failures have an allowance of their own,** three quarters as much as the budget. What a script ran and asked for on an object
it failed on comes out of that, so a failing script takes no room from the others: they run in the same step. [V
`tests/work.rs`, `a_failure_takes_nothing_from_the_others`]

- It is enough for a script that never ends on two objects, but not on three.
- **When it is used up,** the script whose failures used the most stops everywhere, and nobody else. All other scripts go on in
  the same step. [V `tests/work.rs`, `a_script_that_never_ends_on_too_many...`]
- **What goes beyond it** comes out of the budget. So however many scripts fail, a step takes no more than both together. [V
  `tests/work.rs`, `the_failures_of_a_second_script_have_an_end_too`]
- **A failure excuses nothing:** if the step is too full without it, the newest stops as above. [V
  `a_failure_doesnt_excuse_a_step_that_is_too_full`]
- **Systems that wait for a change are the exception:** a run of theirs that fails comes out of what all such systems and links
  share (3.7).
- A run that ends in a trap counts as all the fuel a call may have, since what it used isn't known, except after a panic or an
  error the engine found: there the module has written its count down.

**What a unit is.** Most instructions cost one, slow ones more (5.2), and the engine's work is priced from measurements,
so that a unit takes about half a nanosecond at most, except for reads all over memory. The prices are part of the
runner's identity: machines with other prices would stop other scripts.

| Kind of work | ns a unit [V] |
|---|---|
| calculating | 0.01-0.6; 1.0 for reads all over a megabyte of memory |
| finding objects, their rows in and out | 0.2-0.4 |
| scripts and systems with little to do, up to 256 | 0.2-0.6 |
| copies, velocities, events | 0.1-0.5 |
| poses, other objects' rows, random numbers, small calls of the engine | 0.4-0.5 |
| a link's run, a method's call | 0.4 |
| searches near an object | 0.2-0.4 on GitHub's Linux |
| making and removing objects | 0.1-0.2 on GitHub's Linux |

[V pe-logic `tests/runtime.rs`, `time_of_a_unit_of_fuel`; `tests/work.rs`, `time_of_a_unit_of_work`; `tests/acts.rs`,
`time_of_a_command`: release, the best of ten steps, an 8-core desktop PC (Ryzen 7 9700X) with other work. GitHub's
Linux and Windows machines give 0.1-0.6 for the kinds of `time_of_a_unit_of_work`.]

- **A removal costs 11,000 units an object:** a script must be able to remove all 4,096 objects scripts may have made in
  one step, as a game that starts over does. [V `tests/work.rs`,
  `a_script_can_remove_all_it_made_in_one_step`] Objects a person attached the script to count too: beyond about 5,400
  removals in one step it is stopped.

**Why 60 million.** A step in which scripts use all of it takes them about 30 ms on those machines, and one that only
calculates about 7 ms. So the worst case is about two steps long, or three and a half in a step in
which failures use all they may too. Removals aren't worse: an object takes about 2.5 us
[V `time_of_a_command`, 500 at a time on GitHub's Linux], so 4,096 of them take about 10 ms [I].

Half as much would already stop honest worlds: 256 small scripts of twelve systems each, all with something to do, use
43 million. One script that makes 1,000 objects uses 16 million in that step.

## 5. The runtime: wasmtime with Cranelift

### 5.1 Configuration

wasmtime with default features off and `std`, `runtime`, `cranelift` on (and `parallel-compilation`, which is
rayon), as the benchmark built it [V `spikes/iter-bench/host`; audit: no C on Windows, `audit-runtimes.md`].

Fixed settings, the same on every machine:
- strategy Cranelift, optimization level `speed`;
- `cranelift_nan_canonicalization(true)`: x86-64 and ARM64 produce different NaN bits, so without it a script that
  inspects float bits diverges across platforms [V for x86-64 NaN bits in the benchmark's probe; I for ARM64];
- wasmtime's own fuel and epoch interruption **off**: metering is in the module (5.2);
- the wasm features of 5.3, and nothing else;
- `max_wasm_stack` set above the bound that the depth meter guarantees (5.2);
- a memory limit per instance (4.4) through a resource limiter; `memory.grow` past it returns -1, the same on every
  machine;
- `async_stack_size` at least `max_wasm_stack`: wasmtime refuses the configuration otherwise, even with async off
  [V, pe-logic's tests];
- **the thread that runs guests has a native stack of `max_wasm_stack` plus 2 MiB** (`Settings::thread_stack`).
  wasmtime measures `max_wasm_stack` from where it entered, so a thread with less could overflow natively before the
  depth meter or wasmtime's check fires [I from wasmtime's design; the tests run on such threads].

The per-frame reset (pe-logic `Instance::reset`) copies the memory image taken after instantiation back and restores
every mutable global. It happens before the script's first call in the frame, so one with nothing to do costs nothing
(256 scripts of 1 MiB would otherwise copy 256 MiB a step). When the memory has grown, a copy cannot undo it, and the
instance is made afresh. Tables and passive segments are outside what it restores, so the validator refuses the
operators that change them (5.3).

Measured cost of these choices at 10k entities in the benchmark's guest, as multiples of native [V
`docs/iteration-benchmark.md` 4.1]: Cranelift 1.1x; with wasmtime's fuel 1.4x; with fuel and NaN canonicalization
1.7x. On the physics-in-wasm guest NaN canonicalization doubled the cost (0.71 to 1.41 ms per frame) [V]. Injected
metering's cost is not measured yet (section 11, item 2).

### 5.2 Injected metering

A pure-Rust pass, `pe-logic::instrument`, built on `wasmparser` and `wasm-encoder`, rewrites the module after
validation. Its output is a deterministic function of its input bytes and the pass's version, so every machine
that built the same bytes meters them the same way, whatever runtime runs them later.

- **Fuel.** A mutable global `fuel: i64`. At the start of every basic block, the block's static cost is subtracted
  and, if the result is negative, the module traps through `unreachable`. Most instructions cost one unit; the
  slow ones several: divisions and rounding 2 to 5, roots 6 to 8, `memory.grow` 36 (`meter::weight`, from
  `tests/runtime.rs`, `time_of_a_unit_of_fuel`). There is extra weight for `memory.copy`, `memory.fill` and `memory.grow` by their length argument: one unit per 64 bytes
  (`meter::BULK_BYTES_PER_FUEL`), and for `memory.grow` the same per byte of the pages asked for, charged and
  checked just before the operator [V `tests/runtime.rs`: a loop of 64 KiB fills or copies stops within ~1,000
  iterations at 10^6 fuel; uncharged it ran 99,999]. A fuel trap leaves `meter::FUEL_TRAPPED` in the global, and the
  host checks depth first, so a depth trap is never labelled `Fuel` [V]. The host sets the
  global before each call to the system's budget and reads what is left after it.
- **Call depth.** A mutable global `depth: i32`. Each function adds its own weight on entry (1 plus its count of
  locals plus its maximum operand stack height, a static bound on its frame) and subtracts it on every exit
  (`return`, the final `end`, and a `br` to the function's outermost block). Past the limit it traps. Because the
  weight bounds the native frame, `max_wasm_stack` can be set so that the native stack can never overflow before
  the meter trips, on any compiler or CPU. That makes recursion limits deterministic, which file 03 (M-1) found
  missing [I; tests in 10.3].
- **Indirect calls and tables** pass through unchanged; the callee meters itself.
- The pass refuses a module that already defines the names it injects.
- Which trap fired is read from the globals, so the host can report fuel and depth faults by kind.

Why not wasmtime's own fuel: it works and is deterministic with eager compilation, but the fuel points then belong
to wasmtime's version, and a runtime upgrade would move every world's fault points (file 03, defect 3). Injected,
they belong to the bytes.

### 5.2a First measurements (2026-11-10, shared machine)

Probe: `spikes/iter-bench/logic-v0` (the pass is `src/instrument.rs`); raw logs in `spikes/out/iter-bench/logic-v0/`.
Every run went through `heavy.sh` beside one or two other heavy jobs, logged in `runN-load.txt`, so times are
ranges over runs 2-4 (about ±30%). Clean numbers wait for a quiet window.

- **[V] Depth meter:** the deepest recursion that completes is exactly `limit / weight - 1`, the same with
  `max_wasm_stack` at 1 MiB and 8 MiB, for frames of weight 4 and 68 (`traps-run2.jsonl`). One x86-64 machine
  only; the ARM half is [I] until the hosted runners exist.
- **[V] Fuel trap:** a spinning loop with a budget of 10^6 stops after 166,666 iterations, 3 runs of 3. Fuel per
  tick and the final digest are identical across two independent runs in every mode, and the digest equals the
  native build's.
- **[V, ranges] Cost at 10k entities, 6.4k-line guest (`bench-run2..4.jsonl`):**

  | Mode | ms per tick |
  |---|---|
  | native | 1.0-1.5 |
  | Cranelift, no metering, no NaN canonicalization | 1.18-1.39 |
  | Cranelift + NaN canonicalization | 1.58-1.63 |
  | + wasmtime fuel | 1.84-2.59 |
  | + injected v0 (fuel in the global, checked at every segment) | 2.56-3.06 |
  | + injected v1 (fuel in a local, checked at entry and loop headers; flushed around calls) | 2.22-2.57 |
  | injected v1 + NaN canonicalization at observation points (5.2b), no Cranelift canonicalization | 1.84-1.92 (run 4 only) |
  | injected v1 + Cranelift NaN + whole state copied in and out every frame (890 KB) | 2.85-3.91 |
  | the same with a fresh instance every frame | 3.35-4.12 |

  On physics-in-wasm (`physics-run2..4.jsonl`, ms per frame): Cranelift 0.86-0.95; + NaN canonicalization
  1.59-1.72; + wasmtime fuel 1.75-1.96; + injected v1 1.66-1.91; injected v1 with observation-point NaN 1.21.
- **[V] Copy versus fresh instance:** a plain copy of 1 MiB takes 0.016 ms and of 4 MiB 0.14 ms. Resetting by
  copy needs a memory that never grows, so **pe-sdk provides a fixed heap** (a bump allocator over a static region
  that is reset every frame, and would have to be before every object, 4.1b) and the module's memory has equal minimum and maximum [I; the decision follows from
  these numbers].
- **[V] Load:** the 264 KB module instruments in 15-19 ms and compiles in 55-65 ms; a 1 KB module in 0.1 and
  1.1 ms (`load-run*.jsonl`). Both are far inside the 2 s window of 6.4.
- **[V] No host linker:** guests with no build script and no procedural macro build for wasm32 with cargo's host
  linker set to a program that does not exist; a control crate with a build script fails (`nolinker.log`).

**Clean window (coordinator's, 2026-11-10 20:12:08-20:13:15Z, both heavy slots held by this run, normal
priority; `clean/run-load.txt`).** Two runs, each with two independent instances per mode; medians in ms, run 1 /
run 2 (`clean/bench-run{1,2}.jsonl`, `clean/physics-run{1,2}.jsonl`). The logic guest's tick still varies about 20%
between runs even on a quiet machine (native 1.42 against 1.14), so compare modes within a run; physics agrees within
5%.

| Mode | logic, 10k entities | x native | physics, per frame |
|---|---|---|---|
| native | 1.42 / 1.14 | 1 | 0.31 (phase 1, not re-measured) |
| Cranelift | 1.75 / 1.20 | 1.2 / 1.1 | 0.83 / 0.85 |
| + Cranelift NaN canonicalization | 1.90 / 1.64 | 1.3 / 1.4 | 1.77 / 1.70 |
| + wasmtime fuel | 2.21 / 2.27 | 1.6 / 2.0 | 1.73 / 1.69 |
| injected v0 + Cranelift NaN | 3.08 / 3.13 | 2.2 / 2.7 | 1.78 / 1.77 |
| **injected v1 + Cranelift NaN** (the M1 default) | **1.88 / 1.87** | 1.3 / 1.6 | **1.80 / 1.65** |
| injected v1, no NaN canonicalization | 1.34 / 1.59 | 0.9 / 1.4 | 0.88 / 0.93 |
| **injected v1 + observation-point NaN** (5.2b) | **1.52 / 1.49** | 1.1 / 1.3 | **1.05 / 1.00** |
| injected v1 + Cranelift NaN, whole state copied in and out | 2.36 / 2.40 | | |
| the same, fresh instance every frame | 2.88 / 3.33 | | |
| the same, pooling allocator | 3.10 / 3.14 | | |

- [V] Every mode's digest equals native's, and fuel per tick and digest are identical between the two instances
  of every mode. Injected fuel per tick: 34,662,520 (wasmtime's count: 24,334,807; the units differ).
- [V] Load (`clean/load.jsonl`): the 264 KB module instruments in 15 ms and compiles in 35 ms; the 1 KB module in
  0.12 and 1.2 ms. Instantiation takes 0.03-0.05 ms.
- Reading [I]: injected v1 costs no more than wasmtime's own fuel and makes metering a property of the bytes, as
  ruled. NaN canonicalization is the larger lever: observation-point canonicalization brings the logic guest to
  1.1-1.3x native and physics to about 1.2x Cranelift without it. Copying the whole state each frame adds about
  0.5 ms at 10k entities; a fresh instance each frame adds 0.5-1 ms more, so the per-frame reset should be the copy
  of a fixed heap (above), not re-instantiation.

### 5.2b NaN canonicalization at observation points (an option, for @design-reviewer)

NaN *bits* differ between CPUs; whether a value is NaN does not. Bits become observable only through: a float
store to memory, a bit cast to an integer, the sign operand of `copysign`, a write to a float global, and values
handed to the host. The pass can canonicalize at exactly those points (the host canonicalizes floats it receives),
and refuse SIMD, whose integer lanes would be one more way to see the bits. Then Cranelift's own canonicalization
after every float operation is not needed.

- [V] Same NaN probe bits as Cranelift's mode (`7fc000007fc01bf5`) and the same digest; physics 1.21 against
  1.80 ms per frame.
- **Reviewed by @design-reviewer (2026-11-10, code read, nothing run):** the list is complete for
  wasm 2.0 without SIMD as the validator enforces it, and the reading of the spec (sign and payload free, NaN-ness
  fixed) is right. Conditions, all now rules of this spec:
  1. **Both directions at the host boundary:** floats the host sends into a module (results of `pe` imports,
     arguments to exports) are canonicalized too, not only those it receives.
  2. **`global.set` is resolved by index,** which is safe only because global imports are refused (3.1). That
     refusal is a stated invariant with its own test.
  3. **The pass is part of the build's identity:** its version is pinned under the SDK hash in `CommitScript`, and
     its output is byte-deterministic, or fuel and trap points differ between machines (6.2 step 3 already makes a
     differing module a failed build, `Mismatch`).
  4. **Flush-to-zero:** MXCSR FTZ/DAZ or FPCR.FZ changes non-NaN results. WS-state's floating-point guard must
     cover the thread that runs wasm, at every entry into a guest (N11). The call is
     `pe_core::fpenv::check_and_reset() -> bool` (`crates/pe-core/src/fpenv.rs:16`, on main; @vdw-physics): per thread, one register read and a compare; `false` means something had changed the
     environment, which it has already restored, and pe-logic counts it as a fault while the step goes on. A check at
     entry cannot see a change made during the stage: if a host function ever calls a native library, check again
     when it returns.
- **Before the default changes:** on an aarch64 hosted runner, digest `copysign(1.0, 0.0/0.0)` stored to memory
  (x86's default NaN is negative, Arm's positive, so -1 against +1 without canonicalization). The control:
  removing the canonicalization at `copysign` must make the two digests differ. Until then the host keeps
  Cranelift's canonicalization on, which is safe either way.

### 5.2c The patch on Linux (measurement 5)

[V] `unix_check.sh`, in WSL Ubuntu 24.04 (Linux 6.6, x86-64, rustc 1.99.0 already installed at user level),
with `CC`, `CXX` and `CC_x86_64_unknown_linux_gnu` set to `/bin/false`, so any C compile fails the build
(`unix-check.log`, 20:14:51-20:16:20Z, through `heavy.sh`):
- **Control:** the probe against the pristine registry wasmtime 50.0.1 fails in wasmtime's build script; the
  failing command is the compile of `src/runtime/vm/helpers.c`. So the setting bites.
- **Patched** (`crates/pe-logic/vendor/wasmtime-50.0.1` through `[patch.crates-io]`): builds in 71 s; no `.o` or
  `.a` in its build directories.
- **Traps on Linux:** the depth and fuel results are identical to Windows' (same deepest depths, the same 166,666
  iterations and fuel left), and foreign imports are refused. Same CPU, so this shows the OS does not matter; the
  CPU half waits for the hosted aarch64 runner.
- Not covered: macOS (no machine here; its code path keeps `load_unwind_section_api` and differs only in
  `__unw_add_dynamic_fde`), and a backtrace through wasm frames on Linux.

### 5.3 Wasm features

Allowed: the MVP, mutable globals, sign extension, non-trapping float-to-int, bulk memory, multi-value, reference
types (as stable rustc emits for `wasm32-unknown-unknown` [I; to pin with the first build]), and fixed-width SIMD (deterministic
with NaN canonicalization [I]).

Refused at validation: threads and shared memory, relaxed SIMD (its results are allowed to differ by platform),
memory64, exceptions, GC, the component model, and any feature not listed. The list is part of the ABI version.

Also refused, though they are wasm 2.0: `table.set`, `table.grow`, `table.fill`, `table.copy`, `table.init`,
`elem.drop`, `memory.init` and `data.drop`, which change tables or the dropped state of passive segments, which the
per-frame reset does not restore (5.1); and a start function, which would run at instantiation outside any system
call. rustc does not emit them for ordinary `wasm32-unknown-unknown` code [I; to check with pe-sdk's first build].

### 5.4 The C file on Linux and macOS

wasmtime's build script compiles `src/runtime/vm/helpers.c` on every Unix target when `runtime` is on, even with
default features off [V: `wasmtime-50.0.1/build.rs:58-61,113-137`; upstream TODO at line 129]. Without
`debug-builtins`, that file only provides `wasmtime_libunwind()`, which returns three weakly linked libunwind entry
points, or nulls when the process uses libgcc's unwinder [V: `helpers.c`, `src/runtime/vm/sys/unix/unwind.rs`].

Proposed patch [I]: replace it with Rust that looks the three symbols up at run time (`dlsym` on the default
handle, through `libc`), and skip `build_c_helpers` when `debug-builtins` is off. Options for carrying it:

| Option | Cost | Risk |
|---|---|---|
| A. A vendored copy of the `wasmtime` crate with the two-file patch, through `[patch.crates-io]` | Vendoring one crate; re-apply on each wasmtime upgrade | A stale fork |
| B. Upstream the change (the TODO says they want it), use A until it is released | As A, plus an upstream PR (outward-facing: needs the user's go) | None beyond A |
| C. No unwind registration on Unix | Smaller patch | Panics and backtraces through wasm frames lose fidelity; traps still work [I] |

I recommend B, starting with A. It needs a path for the vendored crate and a line in the root manifest, both
@engine-architect's (section 9). The patch is to be built and tested on Linux (WSL) before M1 depends on it
(section 11, item 5).

## 6. Code commits and activation (Q3)

### 6.1 The commit entry

A code commit is an **edit** entry (S1), payload owned by WS-world.

Agreed with @world-model (world-model.md r7, e547cea, its 7.3 and 5.4), which owns the codec:

```
CommitScript {
    script: AssetId,            // the script asset
    base: Option<ScriptVersion>,// the version the author edited; refused if stale (R7: the loser rebases).
                                // None means a new script, refused as Stale if the script exists
    source: SimBlobRef,         // the source blob (4.1a): hash and length, at most MAX_SOURCE_BYTES
    toolchain: Hash,            // D75
    sdk: Version,
    author_module: Hash,        // the author's built module, for comparison only, never fetched (Q3c)
    activate_at: Frame,         // the agreed frame: equal to the entry's own frame stamp (WS-logic's rule;
                                // world-model refuses anything earlier than the stamp)
}
```

The world's `modules` table holds one row per script asset: the version (the source blob as a `SimBlobRef`, 4.1a), the
toolchain and SDK hashes, `author_module` as a plain hash, the declared components, `activate_at` and the faulted
mark. A compiled module is never a blob and never in world state (Q3c). Component ids, the tag's included, are
`u128::from_le_bytes(BLAKE3("pe.component" ‖ V ‖ name ‖ schema hash)[..16])`, where **V is the content hash of one
script version** (its source blob's hash; @coordinator-opus, world-model.md 3.2). A commit therefore
**re-keys** every row of the old version's components, tags included, to the new version's ids, in the commit's own
transaction, so no frame sees half-moved rows (world-model.md 7.9; fields map by name and kind). The same operation
on one copy is a future per-copy fork. The runner never hashes ids: the world hands them to `Loaded::bind`.
The `modules` row stays keyed by the stable asset id (`run::ScriptKey`), which orders scripts within a stage and
keys faults. Objects a system spawns get `BLAKE3("pe.spawn" ‖ world ‖ spawner ‖ frame ‖ n)`,
where `n` counts the spawner's *applied* spawns in that frame (a discarded call does not advance it).

- **Conflict rule:** a precondition edit (file 11, 3.2). A second commit on the same base is refused with the
  reason and the winning version; the author has the 10 s seat to rebase (R7).
- **Attaching a script** to an object is a plain edit that adds the script's tag, under the object's edit right; it
  needs no compile if the machine already has that version's module.
- The new version, the activation frame and which objects carry which tag are **world state**, inside the hash tree,
  so two machines that disagree on which code ran find it at the next cut.

### 6.2 What each machine does

1. **The author** builds and instruments first, then commits stamped with its current frame, and runs the new
   module from that frame at once. It never waits. Until the commit is final it is provisional; if it is refused
   (stale base, no permission) the author's view rolls back.
2. **Every other machine**, on receiving the entry:
   - fetches the source blobs, starts its own build, and keeps simulating with the old module as a prediction
     (Q3a: objects keep running the old code). At `activate_at` the world re-keys the script's rows to the new
     version's ids (6.1), so the old module is bound **under ids derived from the new version's V**, with the new
     tag: every component whose schema the edit left alone has the same id either way, so a logic-only edit keeps
     running the old code on the re-keyed rows, then jumps when the build is ready (@coordinator-opus). **Known limit of Q3a:** if the edit changed a component's schema, the old module cannot bind
     under the new ids (its declared description is not registered there), and the script pauses on that machine
     until its build is ready, about 0.5-1.3 s for a small script [I, 6.3]. Either way those frames are predictions,
     replayed from `activate_at` [V `tests/activation.rs`, `a_logic_only_edit_keeps_running...`,
     `a_schema_edit_pauses...`; red: bound under the old version's ids, the logic-only case froze];
   - **does not vote for any cut at or past `activate_at`** until its build is ready, because it cannot yet
     compute those frames (needs S3, section 9);
   - when the build is ready and the module validates: if the agreed frame is within the replay window (a
     duration in seconds, 2 s by default, never a frame count; the tick rate is per world, 60 Hz by default), it rolls
     back to `activate_at` and replays with the new module. Its objects jump once to the new behaviour.
3. **Every member builds what its line activates; a slow build lags, a failed one splits off** (user rulings; @coordinator-opus).
   This step's consequences are for shared versions. A local version (7.5) is run under the same checks, but its build
   holds nothing back and splits nobody off, and a joiner doesn't wait for it.
   A machine never runs a module unless all of these hold:
   - its build identity (6.2b) is the session's, and its toolchain hash and SDK hash equal the row's;
   - the build succeeded within the memory cap (6.2a item 5), read nothing outside its archive and pe-sdk (the
     dep-info check, 6.2b), and the module passed validation and instrumentation;
   - its manifest equals the one the author's build declared (the declared components in the row);
   - its module hash equals `author_module`. The hash is of the metered bytes, which are what runs
     (`runtime::Script::module_hash`, `pe_core::Hash::of("pe.logic.module", metered)`), so it covers the pass's version too.

   - **A slow build is never a failure** ("no limit"). A machine whose build is still running lags
     for as long as the build takes: it keeps predicting with the old module, and it does not vote for a cut at or
     past `F` until it has the module. Before the deadline `D` it simply has not attested (6.2a). No timer stops a
     slow compiler, no deadline splits a slow machine, and slowness is never posted as a failure.
   - **A failed build** is posted as `BuildFailed` (6.2a item 2) with its reason, and only after the local retries
     of 6.2b (a `Local` failure is retried twice, a `Mismatch` rebuilt once from a clean folder), since under the
     ruling posting it can cost the member the session. If its line activates the version anyway (a quorum
     attested), a member that failed to build it **splits off at once** (Q2 (a)): no grace period. A member that fell
     behind and fails to build a version already active does the same. The split is the member's own leave, posted
     by its replica (world-model.md 2.4; in M1 it leaves the session): pe-world records the failure and never removes
     a member itself (@world-model). If the line voids the version, nobody splits.
   - **A joining machine** builds every active version before it becomes a member, with no deadline.
     A joiner whose build of an active version fails does not become a member, and is told why.
   - **The author** (Q1 (c)): when its commit is voided, it is told who could not build it and why (`BuildFailed`'s
     reason, or `Unattested`); its source stays intact and re-committable. It may then choose to leave and carry on
     with the script on a line of its own, where it re-commits as the only voter (in M1: end the session). Nothing
     splits automatically over a voided commit.
   - **No machine needs a compiler-less path:** every member must run the build service (Q3; no watch-only mode).

   If the author's build is the odd one (a module nobody reproduces, or a source that does not compile), no quorum
   attests and 6.2a voids the commit, at the deadline or as soon as the quorum is unreachable.

From the replica's side a pending module is the same thing as a late entry: the frames since `activate_at` are a
prediction until it arrives [I; file 13, A.4].

### 6.2a Activation by attestation

**The problem** (@coordinator-opus): with activation at the commit's own frame, one author with
commit rights can stop finality for everyone. A source that does not compile, or an `author_module` hash the author
did not build from that source, is a build fault on every other machine (6.2 step 3); none of them can compute
frames past `activate_at`, so no cut past it reaches a quorum. 4.1a's `check_source` removes the cheapest forms (a
malformed archive, a hostile `Cargo.toml`); a compile error in a `.rs` file remains. **Requirements:** no single
author can stop finality, and the outcome is identical on every machine.

**The rule** (@fable-reviewer's attestation, with a deadline, as @design-reviewer suggested):

1. **A commit is pending, not active.** `CommitScript` writes the new version into the asset's modules row as
   *pending* (V, hashes, declared components, the commit's frame `c`, its deadline, and **the voter list at `c`**,
   snapshotted from the world's governance members; `q` comes from its length). It re-keys nothing yet.
   **With regions, whoever hasn't been anywhere in the world since they were let in isn't in the list** (@engine-architect,
   2026-12-30): they may never come in, and the others would wait for their build. Whoever has been there counts on, though their
   game crashed or their line broke, or both sides of a cut could each start a version. A newcomer let in just before a cut may
   be there for the other side only. So no more are left out than keeps this side's `q` and the `q` of all members together above
   the number of members. **What stays open:** if each side let somebody in just before the cut, whom the other side hasn't
   seen there, each may start a version [calculated: from 4 members on]. Every
   machine keeps running the current version. The re-key's limits (`RekeyBlocked`, `MAX_REKEY_ROWS`) are checked at
   the commit, which is refused as today, and again at `F` (item 3). Rulings on pe-world's points:
   @coordinator-opus, adopting @world-model. In M1 every member votes, and genesis checks it:
   the world's governance members must equal pe-agree's `NodeConfig` members, refused by name otherwise
   (@engine-architect's `Genesis::check`). A voter bit for later epochs is a future seam
   (@engine-architect, @world-model).
2. **Attestations are entries.** A voting member whose build of the pending version passes all of 6.2 step 3's
   checks against the row posts `AttestBuild { script, version: V, module: Hash }`, an entry stamped with its frame
   like any other. It needs no edit right, only voter status at `c`. The commit counts as its author's
   attestation, stamped `c`, if the author is in the voter list.
   **A failed build is an entry too** (6.2 step 3; pe-world: @world-model, reviewer @chunks-reviewer): after its
   local retries a voter posts `BuildFailed { script, version: V, reason, toolchain, sdk, module: Option<Hash> }`.
   The reason is an enum, `Compile`, `Refused` (6.2b's dep-info check), `Cap`, `Mismatch` or `Local`, plus the
   hashes, **never compiler output**: the entry goes to every member and stays in the log, and a rustc message can
   carry local paths. The service reads rustc's JSON diagnostics to tell them apart: `Compile` only for an error
   at a place in the source; an internal compiler error, a read of a file that exists, or a failure with no
   diagnostic is `Local`; a read of a file that does not exist is `Refused`, since the source names a file
   outside its archive, which a machine that has the file refuses too, by the dep-info check (@shader-reviewer).
   `module` is present exactly for a `Mismatch`: the metered module this machine built, or the
   raw module's hash (domain `pe.logic.raw`) when the metering pass refused it; a `Mismatch` module equal to
   `author_module` is refused as `Invalid` (@world-model, after @chunks-reviewer's L1). One per voter,
   counted against the quorum like an attestation, in these orders: a later
   success by the same voter supersedes its failure while the commit is pending; a failure after a success is
   refused; nothing changes a void. A failure for a version that is already active is accepted as a record only:
   it is the log's statement that this member split off (6.2 step 3), which the notices read.
   **The attestation re-post is state-based** (@design-reviewer, agreed in api.md 7.1 with @api-eng; the build
   worker's job, @vdw-physics): once the final frame passes its `AttestBuild`'s stamp, if the pending
   commit's attested set in the final snapshot lacks this member and `D` is still ahead, the worker posts it again.
   At n = 2 (q = 2) one late-voided attestation would otherwise leave a good commit `Unattested` at `D`; being
   state-based, the rule needs no void plumbing and covers a void from any cause.
3. **Activation frame `F`:** the least frame `f` such that at least `q` distinct voters at `c` have a counted
   attestation stamped at or before `f` (agreement.md: `t = floor((n-1)/3)`, `q = floor((n+t)/2) + 1`, over the
   voters at `c`); that is, the `q`-th smallest stamp among the counted attestations, one per voter
   (@design-reviewer's Medium: by stamps, not by log order, which need not be monotone in stamps).
   The world performs the activation **in `end_frame(F)`**, after all of `F`'s entries and both of its logic stages:
   the re-key of 6.1 and the row's switch from pending to current, in one transaction, so the new code runs from
   `F + 1` and the order of entries inside `F` does not matter. If the re-key at `F` is blocked or too large, the
   commit is voided there instead, with that fault (`RekeyBlockedAtActivation` or `RekeyTooLarge`, distinct from
   the source cap's `TooLarge`) and the frame on the row, and the old version stays. The author's rights are
   re-checked at `F` too (`EDIT`, `SCRIPT`, and `OTHERS` for a script that was there): without one of them, the
   commit is voided with `AuthorRevokedAtActivation`, so revoking someone's rights also stops their pending code (@coordinator-opus). **A known limit:** any member
   holding an affected object can so void someone else's commit anywhere in `c..F`, not only at `c` as before
   (@design-reviewer, adopted). So the state at a frame depends only on entries stamped at or before it, and every machine computes
   the same `F` from the final log. An epoch change between `c` and `F` does not reset the count; `F` may fall in
   the next epoch.
   **Which attestations count:** its version is the row's pending V; its module equals the registered
   `author_module` (a different hash counts for nothing and is logged as evidence); its stamp is at or after `c`;
   its author is a voter at `c` (a non-voter's is ignored); one per voter; none once the commit is active or void;
   a late one is void by the ordinary rule. One that does not count is refused with a reason (`Stale` when its
   version is not, or no longer, the pending V; `Invalid` for another module hash, a non-voter's, or a voter's
   second), and its signed entry stays in the final log as evidence of who claimed what.
4. **The deadline:** if no frame `f <= D = c + ceil(2 T_module * hz)` qualifies as `F`, the world voids the commit in
   `end_frame(D)`: the row's pending part is cleared, the current version stays bound, and the row records the fault
   (`Unattested`, with the frame) for the author. `end_frame(f)` tests activation first, then the void if `f == D`,
   so an attestation stamped at `D` that completes the quorum activates. `T_module = W_fg + source.len / R_thin +
   T_build` is divergence.md 4.2's wait for one module, computed from the row's length (4.1a), so a larger source
   gets a longer deadline: the lamp 23 s, so 46 s; a 256 KiB source 284 s, so 568 s [I; the factor 2 is a margin,
   accepted by @coordinator-opus]. The constants are divergence.md's: `W_fg` = 2 s, `R_thin` = 1,000
   B/s, `T_build` = 20 s; pe-world mirrors them in integer milliseconds. A machine still building at `D` has simply
   not attested: the deadline voids the commit, never the machine (6.2 step 3). At n = 2 a missing attestation
   therefore voids at `D` as `Unattested`, and Q1 (c) applies.
   **An unreachable quorum voids at once** (the shared void rule, for `BuildFailed` and for Leave; @coordinator-opus, @fable-reviewer): in `end_frame(f)`, after the activation test and before the deadline test, the
   commit is voided as `QuorumUnreachable` when the counted attestations, plus the voters at `c` who are still
   members and have neither attested nor failed, number fewer than `q`. At n = 2 the first `BuildFailed` voids at
   once. A leave (world-model.md 2.4) keeps the voters at `c`, an attestation the leaver gave before leaving still
   counts, and the leaver's own pending commit voids at activation as `AuthorRevokedAtActivation` (@world-model). **This is a policy, not a necessity:** a failure can be superseded by a later success, and
   voiding early gives that chance up for a fast, certain answer that is the same on every machine.
5. **One memory budget everywhere; no time limit** (Q4 (b) and; @design-reviewer's Low 2, adopted by
   @coordinator-opus, for the memory cap). The build service runs every build under **1 GiB peak
   committed memory** for the whole build (rustc and rust-lld together), with the same number of threads (6.2b) so the
   cap measures the same build on every machine, and a machine attests only a build that stayed within it. Otherwise a source crafted
   to build only on big machines could activate with the help of `t` faulty attesters while smaller honest machines
   cannot follow. **The cap is a margin, not a removal** (@fable-reviewer): Windows and Linux count memory
   differently, so a source sitting at 1 GiB can pass on one machine and fail on another [I]. **There is no
   wall-time cap:** a slow build lags (6.2 step 3). **The author's margins** keep honest scripts far from both: the
   editor refuses to commit a script whose own build took over 15 s or peaked over 512 MiB on the author's machine,
   and says why. They protect honest authors only. The scripts that ship with the game (the tower's) have no time
   margin: the player who opens that world didn't write them, and a slow machine must still get its game.
   Measured on this desktop, clean builds with the service's flags,
   n=3, median [min-max] [V shared machine, idle priority, `spikes/out/iter-bench/build-budget/`,
   `scripts/iter_bench_build_budget.py`]:

   | guest | source | peak, whole build | peak, largest process | wall |
   |---|---|---|---|---|
   | lamp (with pe-sdk) | 780 B | 105.6 MiB [105.6-105.9] | 99.6 MiB | 0.52 s [0.51-0.60] |
   | 6.4k-line guest (`logic_mono`) | 188,839 B | 148.5 MiB [148.5-149.1] | 142.3 MiB | 1.28 s [1.25-1.56] |

   1 GiB is about 7 times the 6.4k-line guest's peak. Peak memory moves with the job count (the 6.4k-line guest
   142.8, 151.4 and 157.1 MiB at 1, 4 and 16 jobs; the module's bytes do not move) [V
   `spikes/out/iter-bench/build-asym/`].
   **How the cap is held** (pe-logic `build::confine`). A build's processes are one group with one budget. A build past
   it is ended and is `Cap`, which is never retried, and the group also ends with the session and with the engine's own
   process, a crash included.
   - **Windows:** a job object's memory limit on the group's committed memory. The OS refuses any request past it. The
     build starts suspended and runs once it is in the job, so nothing of it is ever outside [V `tests/build_memory.rs`].
   - **Linux:** the engine adds up the group's private memory, resident and swapped, every 25 ms, and ends the group past
     the cap. So it can be passed for that long: by at most about 100 MiB with eight threads filling memory as fast as
     they could [V, one machine, under WSL]. A process that starts may go unseen for 100 ms. As a second line, no process of the
     group may map more than 4 GiB of private memory; rustc maps about three times what it uses, so an honest build
     stays far from it. No cgroup is used: not every way of starting the game gives it one it may change.
   - **macOS:** no cap yet; the group still ends with the engine.
   - **What a build prints** is held by the engine, so it has a limit of its own, 64 MiB on each output. A build past it is
     ended and is `Cap` too.
   - **The author's 512 MiB** is `build::AUTHOR_MAX_MEMORY`, against the same measure.
6. **A second commit while one is pending** is refused as `Stale` with the pending entry as `winner`: the author
   waits for activation or the void [I; the simplest v0 rule, kept for 6.5].

**Why it meets the requirements [I]:**
- Before `F`, every machine runs the current version, which they all have, so finality never waits on the new
  build. After `F`, at least `q` voters have the module, so a quorum can compute and vote. A slow minority holds its
  own vote until it has built; a member whose build fails splits off (6.2 step 3).
- `q` attestations include at least `q - t >= t + 1` honest members (`q = 3`, `t = 1` at `n = 4`), so the module was
  built by an honest member. `t` faulty members attesting to a module nobody can build cannot reach `q`.
- A module nobody reproduces is never attested, so it never activates; the deadline or the unreachable quorum
  voids it, and the void is a function of the final log alone, identical everywhere.

**What changes for the author: (i), provisional, pending the user** (@coordinator-opus, asking the
user through @liaison-opus, since it reads Q3 differently). Q3 has the
agreed frame equal to the commit's stamp, with the author running the new code at once. Under this rule, the agreed
frame is `F`, after a quorum has built. Two ways to show it to the author:
- **(i) Run at once, as a prediction** (built to, provisionally): the author's machine runs the new module from `c`, as now, and
  when `F` is known, replays from `c`: the current code until `F`, the new code after. The author sees the edit at
  once, then one correction, of about the time from `c` to `F`. For the lamp that is the quorum's build plus an
  entry's latency, about 0.5-2 s [I: 0.35 s build, 6.3]. Other machines replay from `F`, as they replay from
  `activate_at` today.
- **(ii) Wait for `F`:** no correction, but the edit shows only after the quorum has built, about 0.5-2 s later.

**The lamp's `c` to `F`, measured on this desktop** [V shared machine, both machines on one PC over UDP loopback,
500 balls at 60 Hz, idle priority; `spikes/iter-bench/ctof/`, logs `spikes/out/iter-bench/ctof/`]. Two pe-app
machines wired as the binary wires them (build service and attester each), A committing the lamp through pe-api's
`code` op 11 times per session, 3 sessions, each commit a new V; the first of each session builds pe-sdk cold on both
machines. Median [min-max]:

| | `F - c` | author's call (its own build) | B active | A's prediction corrected | final on A |
|---|---|---|---|---|---|
| warm, n=30 | 48 frames, 0.80 s [0.62-1.35] | 0.84 s [0.64-1.35] | 0.80 s [0.60-1.34] | 0.98 s [0.71-1.63] | 1.14 s [0.88-1.75] |
| cold, n=3 | 79 frames, 1.32 s [1.27-1.73] | 1.80 s [1.36-2.38] | 1.27 s [1.27-1.71] | 1.54 s [1.53-2.20] | 1.69 s [1.64-2.29] |

The last three columns are wall time after the author's call returned. The author sees the new code at once (its
prediction runs from `c + 1` in every case) and one correction about 1 s later; `F - c` is B's build of the version
plus an entry's latency, within the 0.5-2 s inferred above. In 4 of the 30 warm commits pe-api first answered
`not_ready` (A was still catching up after the previous correction) and the retry 100 ms later found the build cached.
**On two PCs** [V: A on this desktop, B on the second PC (the laptop, i7-8650U, 4 cores) over Tailscale, each
building on its own CPU with the same toolchain copy and pe-sdk; the probe's `open` / `join` modes; 3 sessions x 11
commits; `spikes/out/iter-bench/ctof-2pc/`]: warm `F - c` 27 frames, 0.45 s [0.42-0.48] (n=30), about half the one-PC
figure, where B's build shared A's CPU; with B's build folder empty, 0.82 s [0.80-0.87] (n=3), and 2.33 s (n=1) on the
very first run, before the laptop's file cache held the toolchain. The author's prediction was corrected 0.56 s
[0.48-0.74] after its call and final at 0.76 s; B's own log gives the same `F` for all 33 commits, none voided. The probe also found that pe-app's build port left the version's tag out of the components pe-api
registers, so every live `code` op was refused `invalid` (fixed with this measurement; pe-app `tests/builds.rs`).

**Not chosen:**
- **A deadline alone,** with activation at `c`: it voids a module a slow quorum would have built, and finality
  still stops until the deadline.
- **Voiding retroactively,** keeping activation at `c` unless the deadline passes without a quorum: the state at
  frames after `c` would then depend on entries stamped after them, which no other part of the world does.

**Needs from others:**
- @world-model: the pending row, `AttestBuild`, activation and the re-key at `F`, and the void at the deadline
  (built, main c3962919 and 1d401fde). Under the build-asymmetry rulings: `BuildFailed`, the shared void rule
  (`QuorumUnreachable`), the void notice to the author (Q1 (c)), and the split of a member that fails an activated
  version (Q2 (a); in M1 a leave).
- @engine-architect (S3): the voter set at `c` and `q` for the count.
- @diverge-eng: `T_module` from the row, which 4.1a already provides.

The runner needs nothing new: the lagging binding of 6.2 step 2 applies from `F` instead of `activate_at`.

### 6.2b Prevention: a build is a function of its source and the build identity

Under 6.2 step 3 a build that one member passes and another fails splits the session, so the build service makes
a build depend on nothing but the version V and the **build identity B**, and the session compares B at join.
Then a failure is the same on every machine, 6.2a voids the commit, and nobody splits. The analysis, with its
measurements: the build-asymmetry draft, section 3 (@iter-bench and @engine-architect, revised to
@fable-reviewer's view). **Not built yet:** @iter-bench builds it in slices, reviewed by @shader-reviewer.

- **B** = the toolchain's identity (the release, rustc commit and LLVM version, plus the hash of the wasm32 std
  component; D75), pe-sdk's source hash (its `Cargo.toml` decides nothing, 4.2), the service's data as it is (template,
  flags, the kept environment, the refused limits), a build-service version for its logic (remaps, checks; bumped
  like `RESULT_VERSION`) and the metering pass's version (@shader-reviewer on v10-r1). pe-app's session `BUILD` carries it, so genesis refuses a
  member whose B differs, by name. Players on different engine versions therefore cannot play together, as today.
- **The toolchain by absolute path:** the service runs the pinned toolchain's own `rustc`, never a rustup proxy, with
  `RUSTUP_TOOLCHAIN` removed. Measured, when it still ran cargo: the service's command through the
  proxy, from a folder outside the repo, silently built with another toolchain (this PC's default, nightly 1.94)
  and gave other module hashes; by absolute path, the pinned toolchain and a minimal copy of it gave the expected
  hashes [V `scripts/iter_bench_toolchain_min.py`, `spikes/out/iter-bench/toolchain/`]. The service's check that a toolchain
  folder holds no `rustup` is only a heuristic (a proxy or a package manager's shim copied elsewhere passes it); the
  actual guard is D75's pinned toolchain hash, checked before the toolchain is used (@shader-reviewer, on v7-r1). The minimal set is
  439.8 MiB on disk, 100.5 MiB as an xz download (Windows x86-64; the full rustup install is 1,333 MiB) [V].
- **pe-sdk's folder:** pe-app takes it from `PE_SDK`, else a `pe-sdk` folder (with its `Cargo.toml`) beside its
  executable, else the source tree it was compiled from, and prints which at start (`builds::sdk`). The first one
  present must hold pe-sdk's `Cargo.toml`, or it is refused by name and the machine builds no script; it is never
  passed over for the next (@engine-architect). So a pe-app
  copied to a machine without the engine's sources, as on the M1 demo's second PC, finds the pe-sdk copied with it
  (@coordinator-opus). Where the folder sits reaches neither a module (builds remap it to `/pe-sdk`)
  nor B (which hashes its files' contents).
- **The child's environment:** cleared, then a fixed list (the temp folder, `SYSTEMROOT` on Windows) [I]; on macOS
  also `DYLD_FALLBACK_LIBRARY_PATH`, the toolchain's `lib` then dyld's defaults, so rust-lld can load `libLLVM.dylib`
  (rustup's proxy sets it, and no proxy runs) [V tier 2, run 44237561959 green on macos-arm64]. Its
  working directory is the unpacked crate. A cargo configuration or a `rust-toolchain` file around it can't matter, since
  neither cargo nor a proxy runs. Measured, when cargo still did: an environment
  variable read by `option_env!`, and an `[env]` entry in a `.cargo/config.toml` in the working folder, each
  changed the module hash [V `scripts/iter_bench_build_asym.py`, `spikes/out/iter-bench/build-asym/`]. Inside the
  archive neither can occur: 4.1a's paths allow only `src/**.rs`.
- **Scripts may only use their own files, checked before a compiler starts** (`pe_logic::own_files`, run by
  `build::check_archive` on every archive before it is built or a module built from it earlier is used). A script's
  source may contain only what a list allows, read as rustc's lexer reads it: a short list of attributes, the standard
  macros on another, pe-sdk's and the script's own macros by name, `include!` and its kin with the plain name of one of
  the script's files, `mod name;` with its file in the archive, and `extern crate` for the standard crates. A script's
  own macros take every kind of fragment but `tt`, and define no macros. The names `env`, `option_env`, `asm`'s kin,
  `atomic` and `wasm32` (4.1b) stand nowhere, not even as a variable's, so nothing brings one in under another name. A `mod` block's name is lower
  case, a file starts with `#!` only as `#![`, and a line has at most 1,000 characters. Anything else is `Refused`, on every machine
  alike since it depends on the archive's bytes only, and the author's editor shows the file, the line and why [V
  `tests/own_files.rs`: every script of the engine's passes].
- **The dep-info check, the second line:** after the build, the service reads rustc's dep-info file and refuses the module
  (`Refused`) if any file it lists lies outside the unpacked `src/` or any
  `env-dep` line appears. rustc records every file a crate read (`include!`, `include_str!`, `include_bytes!`,
  `#[path]` modules) and every variable it asked for, set or not [V `build-asym/depinfo.log`]. It refuses what a
  script tried to read, not what it got, so it refuses on every machine. pe-sdk's own is checked in the same way, against
  its own `src/`, when it is compiled.
- **The same number of threads everywhere:** 4 (@logic-eng: a build must not take every processor of a player who is in the
  game). The service gives rustc a job server, as cargo does (on Linux and macOS the build's shell makes it, so that the engine
  is never forked for it); without one it takes a thread for each of the 16 codegen
  units [I, from rustc's source as remembered]. The bytes do not depend on it, peak memory does (item 5).
- **Deterministic compile limits:** `-F long_running_const_eval`, so a const-eval loop is the same compile error
  everywhere; a raised `#![recursion_limit]` or `#![type_length_limit]` is refused [I].
- **Retries before `BuildFailed`:** a `Local` failure (no compiler diagnostic: disk, antivirus, a killed process)
  twice; a `Mismatch` once, from a clean folder and an empty target directory.
- **What builds leave on disk.** A build that fails, or is stopped, leaves nothing of the script: once a bug bundle has
  what it needs, the service deletes the output and the unpacked source, and keeps pe-sdk's library for the next build. It
  does so again as it takes a build folder, for a service that was stopped half-way. A build's temporary files go in the
  service's folder (`TMP`, `TEMP` and `TMPDIR` are set to it), and go with the build. [V `tests/build_for_row.rs`,
  `a_refused_builds_output_is_cleared...`]
- **A bug bundle:** a `Compile` or `Refused` failure on a version another member attested, or a `Mismatch` that
  survives the clean rebuild, means prevention has a gap. The machine saves the archive, B, both module hashes,
  the full compiler output and dep-info, the toolchain's file hashes and the OS and CPU locally, and tells the
  user where. Nothing of it goes into the entry. Built: `pe_logic::build::save_bug_bundle`, which the build worker
  calls when `Failed::wants_bundle` says so (it alone knows whether another member attested). Its folder holds the
  archive, `report.txt` (reason, both hashes, B, the versions, the toolchain's release, OS and CPU, the last error in
  full, and a warning that it holds this machine's paths), this machine's module for a `Mismatch`, the dep-info
  files, and the size and hash of each file of pe-sdk and of the toolchain's minimal set (rustc and its
  libraries, rust-lld, the wasm32 std: 62 files, 439.8 MiB here with cargo [V `tests/build_for_row.rs`]; its time is not
  measured apart from the test's builds), with a `missing` row for a part this machine lacks. A machine keeps its newest
  10 bundles, each with at most 1 MiB of the error.
- **Permanent tests** (`tests/build_isolation.rs`, each with a red control): an environment variable, a cargo
  configuration and a `rust-toolchain` file around the build leave the hash unchanged; `option_env!`, `env!`, an
  outside `include_bytes!` and a `#[path]` module outside `src` are `Refused`; a script built between two builds of the
  lamp changes nothing in the second.
- **Open, for @coordinator-opus [I]:** saved worlds after an engine update whose B differs (their rows name a
  toolchain no member has). The draft recommends re-committing each script with the same source and the new
  toolchain, attested as usual, and fetching the old toolchain by hash only for a script that fails to migrate.
  And a canary in B (each install's module hashes for the lamp and `tally`), so a host whose compiler emits other
  bytes is refused at join.

What prevention leaves: a local failure that survives its retries, the memory cap's margin, a host whose
compiler differs in a way not yet measured (only Windows and Linux on one x86-64 PC so far [V]), a compiler crash
on one host, and a dishonest author aiming at a limit. Those split a member off, as ruled.

### 6.2c A script with data and no running version

A script's data can be in the world while no version of it runs: in a domain that was just opened, until the script is
built here, and for a new script whose first version waits for its builds or has failed. The modules table then has an
**idle entry** for it in place of a current row (pe-world `IdleScript`; world-model.md 6.6): its source, its components,
whether it is local, and when it ran before. It is shared state like the row, so every machine and every joiner has it,
with the source, and any member may build it. Nothing runs it. [V pe-world `tests/script.rs`]

- **Its components take tags, rows, edits, modes and pins,** as a running version's do. A new version of a script that
  runs still takes none while it waits. So a new script can go on objects in the same edit that adds it, and what it
  declares per player (7.4) counts from that edit on.
- **A commit of the asset moves the entry's data** as it would a running version's, with the same checks: the objects its
  author may not edit, the limit on rows, the report of what is lost. So another source committed before the script was
  built here can't leave the data behind or get around a protection. The base is `None`, since no version runs.
- **The same source moves nothing,** so no limit on rows applies: a saved script starts again however much data it has.
- **It ends when a version activates,** which writes the row. The script's age (`born`, 3.5) carries over. When it last
  changed (`changed`) carries over too if the source is the same, so opening a domain makes no script look new.
- **A failed first version** takes its own entry away if no object, deleted one or per-player setting has its data.
  Otherwise each failed try of someone writing a script would stay and count toward the 256. An entry that a saved
  domain brought stays, whatever fails, until someone removes the script (world-model.md 7.9a).

**Starting them when a domain opens** [V pe-app `src/starting.rs`]

- **Every member who may change scripts does it,** a joiner too, so nobody has a special role and the scripts still start
  if the player who opened the domain leaves. Its machine builds each idle entry a saved domain brought, in the
  background and the one that has run longest first, and commits it under its own id. The module it kept from the last
  time serves too.
- **They take turns.** Each member waits 2 s for every such member before it in key order, so normally one sends the
  sources. The second of two commits is refused as `Stale` and changes nothing.
- **The commit has no `Register`,** since the domain knows the components. So a commit on its way when someone removes the
  script is refused, and never brings it back.
- **No time limit** beyond the one every machine's builds have (6.2a): the author's 15 s are for people who wait.
- **A machine too slow to keep up starts them too.** Once its world is complete (from the start on the machine that opened the domain), a lag delays it by 5 s at most. While it
  lags it sends a script again only once it has seen a commit for it voided, or after a minute, since one shows only when
  its world reaches that step.
- **Tries end:** after three commits that were voided or never showed, or about ten minutes in which this machine couldn't
  send one (a player joining). A failed build isn't tried again, since it would fail the same. `scripts_not_running`
  (api.md 5.1) says why, the script's page has a button to try again, and so does the next opening.

**Opening without them** [V pe-app `src/held.rs`; world-model.md 7.9b]. A script can make a home unplayable, and would be
back at every opening. So My Domain can be opened with its scripts held back: they stay idle entries with all their data,
and nobody can commit one, until an admin starts them.

- **After a crash it opens that way by itself.** A file in the home's folder, `scripts.started`, is there from before a
  script can start until it has run for a minute. An opening that finds it follows a game that ended without closing the
  home. A script that hangs in its first step leaves nobody to write the file afterwards, so it is written before this
  machine sends a commit or its vote for one, before a module it built can run, and while anyone's commit waits. The last
  is seen by a thread that builds nothing, since a build can take minutes. The minute runs out only while the world goes
  on: if the simulation stands still, the file stays until the player ends the game.
- **Closing the game, however soon, leaves no such file,** and neither does Windows shutting down or logging off, which a
  hidden window hears.
- **It holds for one opening:** no save has it.

### 6.3 Costs, from measured numbers

Frame counts below are at the default 60 Hz, for illustration only; every limit is in seconds.

| Build on that machine | Frames to replay at 60 Hz | Inside a 2 s window |
|---|---|---|
| 0.45 s (small edit, incremental, 6.4k lines) [V benchmark] | 27 | Yes |
| 0.35 s (a script edit, incremental off, `tally`) [V benchmark 3.4] | 21 | Yes |
| 1.3 s (clean build of a 6.4k-line module, LTO) [V benchmark] | 78 | Yes |
| 15-20 s (a physics-sized module) [V file 03] | 900-1,200 | No: 6.4 |

Logic re-runs on every replayed frame, so replay speed depends on logic cost, which is why Cranelift matters here
(file 03, defect 3).

### 6.4 Past the window (Q3b, M2)

When a build ends more than the window (2 s, a parameter) after `activate_at`, the machine performs the
world-line merge of Q3b: it takes the state at `activate_at` from its own history or from the others, re-simulates
everything since under the new code (its own actions included) in the background, and its changes are merged in.
That is pe-diverge's merge engine v1 (plan, C8). WS-logic's part: a build-ready event with its frame, and the old
and new modules both loadable at once so the replay can run beside the live simulation.

### 6.5 Two commits in quick succession

Exact replay from the first commit's frame needs both modules. v0 builds commits in order, one at a time. If that
proves too slow, the alternative (build only the newest, recover through the merge) goes to the architect with
numbers [I].

## 7. Local scripts and draw systems (QR (b), M2; the user's rulings of 2026-11-24)

Sections 7.1 to 7.3 fold in @fable-reviewer's file 21 (`fable-reviewer/review/21-draw-systems.md` v13, and v14
for 7.1 point 2: 2.2, 2.4, 3, 4, 5, 6 and 8), with the user's rulings, verbatim on
@item:primordial-engine/draw-systems-define-the-exact-restrictions-of-pe. They are design only: nothing is built,
and building needs its own go after the friend test. Which mode a field has (synchronized, decoupled or
desynchronized) is world-model.md 3.7; how a picture is drawn is render.md's.

**A local script, as designed before 2026-11-24 for per-player systems, still behaves so:**

- It runs on its player's machine only, over that machine's predicted state, and may read that player's private
  components. Which scripts are local is now 7.1's rule, for the whole script.
- What it does to the shared world leaves the machine as that player's signed **input** entries
  (`ScriptEffect`), each naming the versions of the shared things it read; one whose versions are stale when it is
  ordered is refused (file 11, 3.5: no ghost effects from shared state).
- Each effect is declared `once_for_world` or `once_per_player`, so one trigger seen by N players gives one effect
  where the author meant one.
- Its state is not world state; it may live in the player's profile store.
- Its instance is reset per frame like any other, but it is never rolled back with the world: its outputs are
  inputs, and inputs are not undone [I].

### 7.1 The local rule (ruled)

1. **A script is shared or local as a whole.** It becomes local automatically, at build time, if any function in it
   uses `local_user` or any local-draw functionality (7.5 lists what counts). The mode is not declared per system.
2. **Every local thing is reachable only that way:** tracking, display time, per-player values and, with the
   player's grant (7.2), the clock, devices, files and local web addresses. The one exception: a per-player
   field read by a shared script is not reached that way; it arrives as its player's input (below).
   - **Per-player fields read by scripts** (file 21 v14, 2.2). A per-player field is a decoupled or a
     desynchronized one (world-model.md 3.7).
     - **A shared script that reads a per-player field stays shared,** and the field acts as player input,
       verbatim: "the per-player field acts like that player's input and the script remains shared, i thought we
       decided that". Reading one is not a trigger of the local flag, whose triggers are
       `local_user` and local drawing only. This is QR (b): a local cause has a shared effect for
       everyone, "in the same way how a player holding a local paddle hitting a ball with it would cause the ball
       to go flying for everyone".
     - **It happens automatically,** verbatim: "scripts do need a default way of reading a field. in the name of
       keeping scripts already shared staying shared, they should swithc to trsating the field as player input
       automstically, no prompt or confirmation". Making a field per-player never asks the
       author to update the scripts that read it.
     - **The plain read returns the latest value** (ruled "1a"): the last accepted update by any
       player, in the agreed order, with who set it.
       - When a field becomes per-player, the latest value is the old shared value.
       - A refresh, a retry or a read never makes an older value win again.
       - If the player who set it leaves, the value stays and its source is marked offline (Q1 (a)).
       - It doesn't see every change: two updates before one step leave the later one. Reacting to every press
         needs ordered events.
     - **A selector on the field changes what the plain read returns,** for every script at once: latest (the
       default); any true, all true, count, sum, average, smallest, largest; or a particular player, such as the
       wearer, holder or owner. The user's models are Resonite's ValueUserOverride and its two
       UserOverrideGather components; [I] not checked in decompiled source.
     - **The same reads can be written in a script:** a named player's value, a gather, each player in turn.
       [I] "Each player in turn" is an explicit loop over the agreed list of players in a fixed order.
     - **A shared script runs once** [I, file 21 v14, 2.2]**:** every machine runs it on the fixed step and under
       rollback, and its plain read gives the latest value or the selector's result. It doesn't run once for each
       player, and there is no player-local instance. The 2026-11-07 record of QR (b) (`user-design-decisions.md`
       398) describes a player-local instance whose effects are sent; under these rulings that is what a local
       script does (points 3 and 4).
     - **One field can be read both ways,** verbatim: "one script ought to be able to read a private field and
       reaxt privately, while another should be able to resd that same field and react shardd as though it's
       player input". The private read is "my local value". It is a use of `local_user`, so its
       script is local under point 1.
     - **A desynchronized field** is never read by a shared script: such a script is refused when it is
       committed. Only its own player's local scripts read it.
     - **What is sent** [I, from the committee's QH2 (c) mechanism, sync-joint-decision-FINAL-v11.md 552-563]:
       nothing while no shared script is wired to the field; nothing while the value doesn't change; a change
       once; a continuously changing value at a bounded rate, then its final value. An idle but wired reader
       still receives changes. Replays send nothing. All selectors cost the same except "a particular player",
       which needs only that player's changes.
     - [I] A decoupled value that shared logic reads is known to every machine and stays in the record (Q4 (a):
       per-player values are not secret). One that only local or draw code reads is never published.
   - Tracking the engine supplies needs no grant: any shared script may read a player's head, hand or camera pose
     and place things in their head or hand space (ruled, against the recommendation). [I] A shared script reads
     the pose in the shared record; a draw rule reading this frame's pose makes its script local.
   - Whether the clock needs its own grant is open (12).
3. **Everything a local script controls is explicitly desynced:** its own state and the objects it runs on, which
   carry the per-player mark.
4. **Those objects still affect the shared world,** as detected and sent input (the effects above).
5. **A commit that turns a shared script local says so** and asks the author to confirm.

- **How point 4 fits DR7 (7.3).** A desynced object has two sides on its player's machine: a body on the fixed
  step, and a picture per frame. A physical contact with the shared world always comes from the body. Other
  effects, such as a button press or an uploaded file, need no body: they cross through an authorized input
  producer on the fixed step. The one path from per-frame code is the sample of 7.5: a value it wrote to its
  player's own decoupled field is published at a step, as that player's input. Motion that exists only as a drawn
  override has no body, so it can hit nothing.
- **Whole-script is a choice of convenience:** a flag per part would be as safe (@astra-deliberator). An author who wants shared logic and local drawing on one object writes two scripts.

### 7.2 Local access (ruled)

- **Files, devices and local web addresses are off by default.**
- **Reading and publishing are separate grants,** each given by the player per script and per file, address or
  destination. Running as local code grants neither.
- **The prompt says that published data is visible to everyone and stored permanently.**
- [I] An outgoing call, such as a post to a web server, is made only by local code; from shared code every
  machine would make it.
- [I] A granted local service performs a file or web operation once, without blocking. Local code on the step
  samples the finished result, and replay never performs the operation again.

### 7.3 Draw systems (design, not built)

Some things must move every rendered frame, not every step: view-locked UI, attached objects, motion along a
curve. A **draw system** is script code run per display frame that returns *presentation overrides*
(world-model.md 3.7): what the picture uses this frame, never a field's own value.

A draw system is per-frame code, so it is part of a local script and runs in 7.5's per-frame pass. 7.5 says what
such code may write (its player's local values); this section adds the overrides, which only the picture reads.

**The invariant:** for a fixed authenticated input log, every simulation result is the same whether draw rules
run, fail, are slow or are absent. What per-frame code publishes is in that log, like a hand pose. A
person reacting to what they see is not a violation; the invariant is about paths inside the engine.

**The restrictions on script code** (file 21's R1 to R12, named DR1 to DR12 here and in render.md 7.1, which
holds DR3, DR4, DR9 and DR11):
- **DR1, nothing shared is written.** Per-frame code may write its own player's local values (decoupled and
  desynchronized fields), its own local state and overrides. It has no function that writes a shared row, issues a
  command, makes an entry or an input, sends a message or writes a file: structural, not a permission check.
- **DR2, one read path back.** The simulation reads what per-frame code wrote only through the per-step sample
  (7.5): a decoupled field's published value. Nothing on the simulation's side (a step system of a shared script,
  an input producer, a physics query, a grab or reach test, a save, a hash, a replay or a merge) reads an override,
  draw-local state or an unpublished local value. A pe-api read never returns an override or draw-local state, and
  one that returns a player's own local value says so.
- **DR5, never waited for.** No step, cut, activation, build attestation (6.2a), headless replay, frame-view
  publication or input sampling waits for a draw rule, its build or its assets.
- **DR6, budget and fallback.** Each script's draw systems have a fuel budget per display frame, and each viewer
  has totals for script work, host work, draw calls, GPU work and memory. Fuel stops a running system; a deadline
  alone can't. On an overrun, a trap or a module not yet built, that script's overrides for the frame are dropped
  and its objects are drawn by the engine's default. After repeated overruns the system is paused and its author
  told. A trap discards everything the call produced. A draw fault is local, never a script fault in 3.6's sense.
- **DR7, per-frame code causes an input only through the sample.** It can't author a command or an input, or supply
  a command's target or pose. The engine's publisher makes the input, at a step, from the latest local value. Every
  other input comes from an input producer. An *input producer* (the localization design's, on the simulation's
  side) turns tracking or a local simulated object's contact into that player's input; a click on personal UI selects a
  registered command whose payload the input producer computes. A preview may show that pose but never supplies
  it.
- **DR8, nothing leaves the machine.** Draw log output is dropped except on the author's own machine (3.4).
- **DR10, separate build, separate instance.** Draw code is built and run apart from step code, and its build and
  faults are not part of what members attest for a script version. A machine without it draws the default.
- **DR12, local diagnostics only.** Draw counters, timings and faults live in a local namespace of the inspector.

**Four kinds of draw rule** (file 21, section 4):

| Kind | Who evaluates | Reads | Same on every machine? |
|---|---|---|---|
| **Attached** (built in) | the engine, at the last moment | the attachment, the player's head or hand | the owner sees their own tracking; others see the simulated hand |
| **Path in time** (`state_at`) | the engine calls one script function | the object's own synchronized rows for the step interval containing `t`, and `t` | yes at every step; between steps each machine at its own instant |
| **Free draw system** (`draw`) | script, once per display frame | the inputs below | not guaranteed; closest when it declares no local inputs |
| **Personal** | script or engine, per frame | the world, local tracking, local state | no: one machine only |

- **Path in time** is one function `state_at(rows, t)`, the user's spline or ellipse case. The
  simulation calls it at whole steps, pure, deterministic and metered like a step system, and stores the pose and
  velocity it returns, which is shared. It may bind only synchronized inputs. Drawing calls the same function at
  the draw time with the parameters and script version in force for that step interval, so a spline edited at
  frame k is drawn by its old shape before k and its new one from k, also after a rollback. Path time is
  simulation time. Past the newest simulated frame the function is evaluated a bounded way ahead, as a
  prediction. A path that drives a solid sets only a target for physics: where a collision or a joint moves
  the object off the path, the solved pose is the truth and is what is drawn.
- **Inputs a draw system may read:** the world as handed to the renderer (its declared rows from the frame views,
  the predicted world); the draw time `t` in simulation time with a fraction, the display period and the step
  rate; other objects through the read-only host functions of 3.4, capped; shared randomness keyed by frame,
  object and stream, and local randomness declared as a local input; and declared local inputs: the viewer's
  head, hands and view, which player is local, the camera, draw-local state, local settings, local simulated
  fields. Never another machine's anything, the clock other than through `t`, files or the network.
- **Outputs:** placement (position, rotation, scale) in a named space: world, another object's drawn pose, or the
  local player's head, hand or view, whose last-moment pose the engine applies afterwards (objects placed relative
  to each other are resolved in a fixed order, and a cycle falls back to the simulated pose); looks (visibility,
  colour, emission, material and shader values, texture offsets, text, light brightness); bone poses and blend
  shapes; extras capped per object and frame (lines, trails, markers, sprites, particles); sound and haptic levels
  into the engine's one-way, rate-limited, clamped local sinks, which expire if the system faults (effects the
  simulation emits, and cues the engine must give, keep their own keys and can't be suppressed or repeated by a
  draw rule); and bounded draw-local
  state, never saved or sent, reset at any handoff, version change or rollback. Never a field's own value,
  anything physics reads, a collider, a hierarchy change, a command, an input or a camera pose.
- **No easing by the engine:** it draws what a draw rule returns. A system that wants easing keeps draw-local
  state ("jumps and fast reactivity").

**API shape (a sketch).** The manifest lists systems by kind: `step` (today's), `state_at`, `draw`. Input
producers are a separate kind on the simulation's side, in the localization design. A `draw` system declares the
components it reads, its draw-local components, its local inputs (or none), the fields it overrides and a budget
class. It takes a batch of rows as step systems do and returns a batch of overrides, tagged with the frame views
it was computed from and dropped if they are no longer current. Its reads never load a chunk or take a lock the
simulation uses. Draw instances need neither bit-exact floats nor exact fuel, so they may run with cheaper
settings than step instances (5.1).

**Tests that would prove the boundary** (file 21, section 11; the pointing test, of DR3, is in render.md 7.1): one
recorded input log gives identical roots and
entries with no renderer, at 72 Hz and 144 Hz, and with draw systems that overrun or trap; a shared script plus a
separate local draw script that fails to build: the shared one still activates, attests and replays headless; a
`state_at` parameter edit at frame k is drawn by the old path before k and the new from k, also after a rollback
across k.

M1 has no per-player script and no draw system. `state_at` systems are a new kind; a `draw` system is a per-frame
system (7.5) that also declares overrides.

### 7.4 Per-player fields as a player's input: what M2 builds (U3, @logic-eng) [I, for review; partly built on `logic/u3-feed`]

The user put per-player values in M2 (U3). The rulings are 7.1 point 2 and
world-model.md 3.7. Four answers of @coordinator-opus (2026-11-27) fill gaps:
- Q-A2: a gather counts every member in the world's member list at that frame, in member order. A member who never
  published counts the base value, and leavers drop out. A leaver's published values stay in the feed, so `latest`
  may still be theirs; they go with their object, or when the field stops being decoupled. The feed therefore
  holds a row per member who ever published a field, until one of those.
- Q-A3 (a): a shared script's write to a decoupled field sets the base value.
- Q-A4, widened (the user, 2026-11-29: "arbitrary fields on components ought to be decoupleable in isolation of
  scripts writing to them or not"; @coordinator-opus's rulings of 2026-11-30): any value field of any component, a
  script's or the engine's, is eligible, set by a manifest or by a `SetFieldMode` with no script. Five things are
  excluded, kept in one list (pe-world `per_player::NOT_PER_PLAYER`) so a later ruling flips one entry:
  - the components the fixed step reads: `Node`, `Transform`, `Name` (a "Templates" root makes its subtree inert),
    `Shape`, `Body`, `BodyState`, `Hand`, `SimSize` and `Player`;
  - the components the world's own rules read: `Protection`, `Limits` and `Access`. The rules always read the shared
    value, so a per-player value would show a player a rule that doesn't apply to them;
  - every reference field (object, blob and simulation-blob references), until a later ruling. A per-player reference
    would have to keep its target alive and fetched for each player.
  - single fields (@coordinator-opus, 2026-12-01): `Light.kind`, an enum stored as a number, so a gathered value
    (two spots summed) would read as another kind; `Light.inner_angle` and `Light.outer_angle`, which one rule spans
    with the kind, so a row assembled field by field could read as a light that can't exist; and `Folder.flags`,
    reserved and always 0. `Sound.kind`, `Sound.generator` and `Sound.flags` are enums and bits, for the same
    reason as `Light.kind`, and `Sound.params`, whose range and unused slots the generator decides, is spanned by
    one rule like a light's angles. `Picture.flags` is bits too;
  - whole rows one rule spans: `File`, whose length and kind describe its content, `Playback`, which every write
    settles, and `Playlist`, whose clips, lengths and gap make one cycle (world-model.md 3.2).
  A script's tag and padding fields are never eligible. The numeric selectors (sum, average, min, max) read numbers
  only. A published value keeps its row's own rules, as an edit would (a light's angles fit its kind, a folder's
  reserved flags stay 0, a sound's fields fit its kind and generator). Scripts read per-player values, and a
  player's own picture and sound show their own (7.5): `Appearance`'s and `Light`'s eligible fields, and `Sound`'s gain,
  radius and seed. Every other path, a capture among them, shows a decoupled or desynchronized field's shared value.
  The inspector's mark comes from the mode row, so it shows on a decoupled field whether or not a script drives it.
- Q-A5: local values live in session memory.

The design is @logic-eng's `u3-design.md` (sections 2, 5 and 6), approved by @shader-reviewer.

- **Storage.**
  - **The base value** is the field's slot in the shared row, synchronized and hashed as before.
  - **Local values** live on their player's machine only, never in the store.
  - **The feed** holds each member's last published value, with the frame and the agreed-order position at which
    it was accepted. It is a world table, keyed (object, component, field, member).
  - **Field modes** are a world table too. A component-wide row comes from a script version's declared modes; an
    object row comes from a `SetFieldMode` edit. A schema's `#[decoupled]` is only that initial table entry, not
    part of the version's identity: two versions that differ only in a mode attribute have the same component ids
    (@shader-reviewer).
- **Declared modes** (@coordinator-opus's ruling, after @fable-reviewer). A field of pe-sdk's `component!` may carry
  `#[decoupled]` (the latest value), `#[decoupled(selector)]` (`latest`, `any`, `all`, `sum`, `average`, `min`,
  `max`, `holder`, `owner`) or `#[desynchronized]`. A schema can't name a player, so it has no member selector.
  - **The manifest** gets a mode section after the systems, written only when some field has a mode, so every
    other script keeps its manifest and module bytes (`ABI_VERSION` stays 1): `u32` modes, each `u32` component and
    `u32` field (manifest indices, ascending), `u8` mode, `u8` selector.
  - **The commit's `Register`** carries them in a list beside the descriptions, never inside one or in an id. The
    list has one encoding: strictly ascending by (component, field), each component the `Register`'s own, each field
    in range, at most 64 rows, no row for synchronized (absence means it), and no member selector. At apply, each
    row must pass `SetFieldMode`'s field checks (eligible, a selector that reads the field's kind, and a decoupled
    value of at most 64 bytes), or the commit is refused `Invalid`. The author's build names a field that is too long.
  - **The pending commit** keeps them, appended to its record only when present, until activation. Activation
    writes them as the components' component-wide rows in place of the old version's.
  - **A voter** whose build declares other modes fails it the way a description mismatch does (`Refused`); there
    is no new reason.
- **A hand edit of a per-player field** (the user's ruling A, 2026-11-28: "a hand edit of a per-player field changes
  the editor's own value, sent as their input; 'set default for everyone' is a separate action"; built as
  @coordinator-opus ruled, with @fable-reviewer's points). A field edit says whose value it sets:
  `SetFieldIn { id, component, instance, field, value, scope }` (tag 14), and a plain `SetField` means `ByMode`.
  - `ByMode`: by the field's mode on the object at apply. Decoupled: the editor's own value. Synchronized: the
    shared value. Desynchronized: refused, since a local value stays in the client and is never sent.
  - `Mine`: the editor's own value, refused unless the field is decoupled at apply. The inspector and pe-api pass it
    when they showed a per-player field.
  - `Everyone`: the shared value, under the object's edit right: "set default for everyone".
  - The editor's own value is a publish in every respect but the entry's class. Its rights are a publish's (a member,
    a decoupled field), not the object's edit right. Its place in the agreed order is the next value of the frame's
    feed counter, which inputs take too, so it sits exactly where the edit applied. It counts against edit limits,
    not input limits, and the mode is read at apply, so a late edit re-run after a mode change follows the new mode.
  - Its inverse is `RestoreFeed { id, component, field, member, row }` (tag 15): the editor's own feed row back as it
    was, or removed. Only `member`'s own entry applies it (`NoPermission` otherwise), so no one sets another's input,
    and only with a value a publish would take and a row from no later than now. An undo of another member's hand
    edit is therefore refused whole, an admin's included.
  - `SetRow` writes a whole row as the shared value, as before; a hand edit of one field is a `SetField`.
- **`SetFieldMode { id, component, field, mode }`** (pe-world `edit.rs`, tag 12) writes or removes an object row.
  The mode is decoupled with a selector, desynchronized (locked), or `None`. `None` removes the object row, so the
  field falls back to its component-wide row. An object can't make one field shared when its component-wide row
  says otherwise; locking it is the way. The op is refused `Invalid` in six cases:
  - the field isn't eligible (Q-A4);
  - the selector doesn't read the field's kind;
  - the mode is decoupled and the field is over 64 bytes, the most a publish carries. A desynchronized field may be
    longer, since its value is never sent. A mode saved before this check still loads: such a field reads its base
    value, as nobody can publish one;
  - the object is a hand or a player body, or is under one;
  - the version is superseded;
  - the object already has 16 object rows.

  A protected object needs its owner (`Protected`). When the field ends up not decoupled on the object, its
  published values there go. The object needn't carry the component: a row set first applies once the component is
  added, and a row stays when the component is removed. A row on an object without the component counts toward the
  16, and `Publish` refuses its field, since the object has no value of it to check.
- **A publish** is its player's signed `Input::Publish { object, component, field, value }` (pe-world `input.rs`,
  tag 8, a value of 1-64 bytes), validated by pe-world at its frame. It is refused unless the object is live, the
  author is a member, the field is decoupled on the object, and the value is the field's size. Spliced into the row,
  it must also pass the row rules: finite floats, a bool of 0 or 1, a valid `Pos`. A later publish of the same field
  by the same member replaces it, so the frame's last one stays. The feed records its frame, and its index among
  that frame's applied inputs, which is a function of the agreed log.
- **Re-key at a commit** (@world-model; built). When a commit re-keys a script's rows:
  - object mode rows and feed rows of its components move to the new component id if the field still exists with
    the same name, kind, count, unit and link type (the fields 7.9 copies), and are dropped otherwise;
  - the new version's declared modes replace the old components' component-wide rows;
  - a feed row whose field is no longer decoupled on its object afterwards is dropped, so every player's value of a
    field that became synchronized goes;
  - the mode rows kept in tombstones are mapped in the same step, so an undelete finds them already re-keyed.

  The re-key report lists every dropped row, and an old declared field the new version no longer declares. A
  dropped row is not a 7.9 loss and never blocks a commit.
- **The plain read** (`pe-logic/src/feed.rs`, built): when the runner copies a column in, or answers `pe.get`, each
  decoupled field holds its selector's result. A desynchronized field holds its base value. The selectors:
  - latest (default): the greatest (frame, order), or the base value;
  - any and all, for bools;
  - sum, average, min and max, for numbers: in member order, integers saturating, floats in a fixed order, and a
    non-finite result gives the base value;
  - a named member, the holder or the owner.

  A written row whose per-player field still holds what the runner put there gets its base value back before the
  comparison, so only a real write sets the base (Q-A3 (a)). Two consequences follow. A write of exactly the value
  the script read can't be told from no write, so it leaves the base as it was. And the check is per field, not
  per element: a script that changes one element of a field with a count above 1 (a colour's alpha under `sum`)
  writes the whole field, so the other elements' gathered values become the base. Columns of components with
  per-player fields are never skipped on copy-in. The world's tables reach the runner as `StageCtx::per_player`, a
  read-only snapshot of the state at the stage's start. A published value whose length isn't the field's counts as
  silence (the world never accepts one). The snapshot looks up an object's owner only when the object has a
  published value of a field whose selector is the owner, so it never walks a column.
- **What is sent** (2.4 of the design; not built, 7.5 piece 2): the publisher on each machine sends while some active shared script binds
  the component or names it in `reads_other` or `sets`. It compares against what it last sent, never against the predicted
  store. It sends once at a change, then at most every 100 ms while the value keeps changing, then the final value.
  A replay sends nothing.
- **External data** (the user): all external information becomes a feed and is read only from a
  decoupled context. Shared logic sees outside data only through a decoupled field's published value. M2 builds no
  local access grants (7.2), so its only feeds are players' local values.

### 7.5 Per-frame local scripts: local draw (design, not built) [I where marked, for review]

The user, 2026-11-28, verbatim: "i would prefer if it were possible for decoupled scripts to run on a per-frame
timestep; they surface as user input anyway, so it shouldnt ultimately matter"; "anything drawn per frame cant affect
the synchronous simulation, but it should be able to enter it as user input"; and "i should say they would run the
same script per player but result in differing values because of the variable delta time".

**The rule:** a local script may have systems that run once per display frame. They write their own player's local
values, never anything shared. At each step the engine samples the latest local value and publishes it as that
player's input (7.4). Every machine's shared simulation reads only the published value, as it reads a hand pose.

- **What makes a script local** (7.1 point 1). Its module imports `pe.local_user`, `pe.elapsed` or
  `pe.get_published`, or its manifest has a per-frame system. The check is a function of the module's bytes, so every
  machine gets the same answer.
- **How a local version takes effect** [I, after @fable-reviewer]**.** The commit says which kind the script is, and
  its row in the modules table records it. A version marked local becomes active at its commit's frame, with no
  attestation (DR10). What it changes in the shared world (its row, its declared components, the re-key of 6.1) comes
  from the commit alone, so every machine agrees on it whatever its build does.
  - **What a machine checks before it runs one:** all of 6.2 step 3's checks (the build identity, toolchain and SDK;
    the memory cap and the dep-info check; validation and metering; the declared components against the row; the
    module hash against `author_module`), and that the module's kind is the one the row says.
  - **6.2's consequences of a build don't apply.** Until its build passes, a machine doesn't run the script, and
    nothing else happens: it posts no `AttestBuild` or `BuildFailed`, holds back no vote or signature, and never
    splits off, and a joiner doesn't wait for the build. A failure is told to that machine's player only.
  - **A shared script marked local** fails the kind check on every machine, so it runs nowhere.
  - **A local script marked shared** is attested like any shared one. Every voter's build finds the wrong kind and
    posts `BuildFailed` with `Refused`, as for other declared modes (7.4), so nobody rebuilds it as a `Mismatch`, and
    the commit is voided. If a quorum attested it anyway, no honest machine would run it.
  - **A commit that changes the kind** follows the new version's rule. Shared to local: the shared code stops at the
    commit's frame. Local to shared: the local version runs until the shared one activates.
- **Where it runs.** On every machine, for that machine's own player, over the objects that carry the script. It has
  no place in the shared order (3.5), a stage report, a root, a replay or the reach of re-solve step 4.
- **When.**
  - **Per-frame systems** (`stage: Frame` in `system!`, its own run context in the manifest) run once per display
    frame, before the frame is drawn, in one pass. In a pass every writer of a field runs before its readers, as in a
    step, so a later system sees what an earlier one wrote. The renderer and the publisher see a script's writes
    only when the pass ends.
  - **Step systems** of a local script run once per new step, after the shared ones. Neither kind runs in a replay.
  - Nothing waits for a pass (DR5), and a pass is metered (DR6).
- **No display.** With no frames (headset off, window minimized, no renderer), the pass runs once per new step
  instead. [I] That starts when no frame was asked for in the last 250 ms, and ends at the next frame. A machine that
  catches up with no display runs the pass once for each step it steps for the first time; with a display, only its
  frames run it.
- **Elapsed time.** `ctx.elapsed_s()` is the time from the moment this system last ran for to the moment it runs for
  now: the display times of the two frames, or a step's own time when a step drives the pass. So motion follows the
  picture, not the pass's scheduling, and no time is lost when a display starts or stops. Values that differ between
  players because their frame rates differ are intended. [I] It is at least 0 and at most 0.25 s, so a stall doesn't
  make one huge step; the first run gets one step.
- **What it reads.**
  - Shared rows, from the newest state handed to this machine's renderer. That is predicted state: a rollback may
    change it later.
  - [I] It has no read of the pose a frame draws an object at. Something that follows a moving object is placed relative
    to that object instead (piece 6), which the renderer resolves at the last moment, so it doesn't judder.
  - A per-player field: its own player's local value. [I] Before the player has one, that is their own published
    value, or the field's shared value if they never published.
  - `ctx.published::<C>(id)`: the row a shared script would read, with each field's selector result. So the player
    who computes a value can continue from anyone's last write.
  - `ctx.local_user()`: this machine's member key.
- **What it writes.** Its own player's local values only: a decoupled or desynchronized field, of its own components
  or the engine's.
  - **A field with no declared mode is synchronized,** in a local script's components as in any other's. A script
    keeps its state between frames in a field marked `#[desynchronized]`, since its memory is reset each pass.
  - [I] Where the SDK knows a field's mode (the script's own components), a per-frame system that writes a
    synchronized field doesn't compile. Elsewhere, as for an engine field whose mode is set in the world, such a write
    is dropped and noted once in that machine's script log. A value the row's rules refuse, such as a NaN, is dropped
    the same way.
- **The sample.** Before each new step the publisher compares each wired decoupled field's local value with what it
  last sent, and sends under 7.4's rule: a change at once, then at most every 100 ms, then the final value. So 72 Hz
  and 144 Hz displays send at the same rate. Nothing else per-frame code computes leaves the machine.
- **How long a local value lasts.**
  - **A rollback doesn't reset it.** It is not simulation state, and what was published from it is an input, which
    isn't undone. Only draw-local state (7.3) is reset.
  - [I] It goes when its object's removal is final, so a delete that is rolled back loses nothing.
  - A new version of the script that declares the field starts from the old one's value, by 7.4's re-key rules: the
    field of the same name, kind, count, unit and link type, if it is still per-player. What a pass wrote while the version
    changed is lost [I].
  - It lasts for the session (Q-A5) and is never saved.
  - [I] The player's own hand edit of the field (7.4) also sets their local value, so a per-frame system continues
    from the edit instead of undoing it unseen.
- **Faults.** A trap or an overrun drops what that script wrote in the pass. A local script stops only on the machine
  where it crashed (the user, 2026-11-27), and that is never world state.

**One player computes, everyone reads.** The user, 2026-11-28, verbatim: "it could be expressed in our current system
as a mixture of two scripts: one decoupled script, that runs only on one player's machine, and then a second shared
script that just reads the latest value, which will be that player's decoupled results". The engine runs a local
script on every machine, so "only on one player's machine" is the script's own check:

```rust
// The shared script owns this component. The local one names it from there (`dial.Dial` in its manifest).
// `by`, who computes, is synchronized; `angle` is each player's own, and a plain read gives the latest.
pe_sdk::component! {
    pub struct Dial { by: MemberKey, #[decoupled] angle: f32 }
}

// The local script. Only the computing player's machine writes, so only it publishes.
pe_sdk::system! {
    fn turn(stage: Frame, read: [], write: [d: Dial { by, mut angle }]) |ctx, me| {
        if me.d.by == ctx.local_user() {
            me.d.angle += 0.5 * ctx.elapsed_s();
        }
    }
}

// The shared script. Its plain read is the latest published value.
pe_sdk::system! {
    fn show(stage: PrePhysics, read: [d: Dial], write: [light: Light]) |_ctx, me| {
        me.light.intensity = me.d.angle.sin().abs();
    }
}
```

- **This needs one script to bind another's component** (3.2's `uses`). [I] One script owns the component; the other
  names the owning script (an alias and its asset id) and the component, with the layout it expects. The binding
  follows the owner's asset, not a component id, because the id changes with each of the owner's versions. If the
  layout no longer matches, the binding script doesn't run, and says why. It may write the component's rows as its own,
  on objects that carry both scripts, but may not create an object with one.
  - **A player's shader** (world-model.md 7.9c) is named the same way, by its asset, and its component is that of its
    inputs: so a script moves the numbers of a material (`water.Water { speed }`) on objects that have it. There is no
    script of the shader's to carry.
    - **For now only a shader whose inputs are all plain numbers without gaps between them.** A script declares *all* fields
      of a component as they lie, so it can't declare one with an image (it has no type for one), with an input inside a
      struct (`wave.height` is no field's name) or with padding (after a `bool` and before a larger number, say). Not even
      its other inputs can then be used.
    - A new version with the same inputs is followed. One with another input stops the script, which says why.
    - A script that declares only the fields it uses would lift all of this
      (@ticket:primordial-engine/a-script-names-only-the-fields-it-uses-of-a-shad).
- **Anyone may write the value,** verbatim: "well, other players writing that value is fine, as thats how it works in
  resonite; any player can edit any field, and that change propogates out to every other player". The latest write
  wins. A script that wants only one player's value sets the field's selector to that member or to the owner.
- **When the computing player leaves,** the value stays as they left it: the engine imposes no hand-off (the user:
  "a but would depend on the implementation of the script"). A script that wants one reads the member list:
  - `ctx.members()`: the members at this step, in member order;
  - `ctx.joined()` and `ctx.left()`: who joined or left since the last step.

  A shared script may use all three. They are a function of the agreed log, so every machine gets the same answer, and
  the script can write the next player into `by`. [I] A system that reads the member list declares it (`members: true`,
  last in `system!`), or the read faults it, and it counts as `reads_other` (3.5a).
  - A join or leave shows in both stages of its own step and no later. A key that leaves and comes back within one
    step is in neither list, and the members a world is founded with never joined.
  - A script that wasn't running in that step (not yet active, or stopped) isn't told afterwards. One that must
    not miss a leave checks `by` against `ctx.members()` instead.
  - In a local script the lists are a difference: `joined` is who is in `ctx.members()` now and wasn't when that system
    last ran on that machine, and `left` the reverse. So a join and a leave between two runs show in neither, and a
    join that a rollback takes back shows as a leave.
  - `ctx.members()` lists members, a silent one included: a machine that goes quiet is never dropped (the user,
    2026-11-29), and there is no shared read of who is reachable now. A script that must not wait for a player whose
    link is down watches for that player's published value to stop changing.

**Pieces, in build order,** each landable alone:
1. This text.
2. Local values and the publisher: one machine-local store, which the runner, the publisher and later the renderer
   share.
3. The local runner: the per-frame context, `local_user`, `elapsed`, `get_published`, and the no-display rule. The
   commit's kind mark comes with it: a new `CommitScript` field and a new manifest version, so a build from before it
   can't share a session with one that has it (6.2b's build identity already keeps them apart).
4. A script binds another script's component, and the member list reads. Together they make the two-script example
   work.
5. The renderer draws a per-player field's own local value, read afresh for each display frame: the local value, else
   the player's own published one, else the shared one. Another player's published value is never drawn as such: a
   script that wants everyone to see it copies it into a shared field. A capture draws the shared values. A player's own
   published value stays in front of a later shared write until they write again or their value is cleared; that is
   intended, and the same order as their own scripts read it in.
6. Draw systems' overrides (7.3), for motion per frame. `Transform` can't be per-player (Q-A4), because the fixed step
   reads it, so moving an object per frame needs an override. An override is a second kind of output of the same
   pass, held apart from the local values, and the publisher never sees it. Pieces 2 to 5 don't change for it.
   - A system that declares `draws: true` places its bound object relative to where the frame would draw it anyway, in
     the world, or relative to where the frame draws another object, taking that one's position only, its position
     and rotation, or its scale too. What is under a placed object follows it.
   - A held object takes only the first of these; what is under it takes all three. A blocked held object is drawn
     where it is simulated (DR4). Hands, bodies and heads are neither placed nor followed yet. What is under a held
     object, or a hand, follows that one and not a placed object further up. A group with no `Transform` is passed
     over, as in the world's own poses.
   - The pass for a frame is asked for one display frame ahead. A frame whose pass is late draws the newest placements
     for up to 3 frames [I], then the default. A fault drops that script's placements at once.
   - A script whose placements move more than 1,024 objects in a pass [I], what is under them included, loses that
     pass's, and the script log says so (DR6). Past 4,096 for all scripts together [I], the ones that
     move the most do, until the rest fit.
   - Two systems that place one object follow the rule for two that write one field: the later wins.
   - The object's light follows. Its sound doesn't yet.

**Tests.** One recorded input log gives identical roots with a local script at 72 Hz, at 144 Hz, with no display, and
with a script that overruns or traps. A live run at 72 Hz and one at 144 Hz each publish at most once per 100 ms plus
the final value, and every member's shared read of it is the same. With no display the pass runs once per step, and
the elapsed times still add up to the time that passed. A local version that one member can't build activates for the
others, and that member stays; a commit with the wrong kind mark runs nowhere, either way round. A
rollback leaves local values as they were and runs no local code. A synchronized field keeps its value when a local
script writes it. A shared script hands `by` on when its player leaves, on the same step on every machine.

### 7.6 The four run contexts, and the principle behind them

The user, 2026-11-29, verbatim: "thats three different contexts that code can run in: fixed timestep, local draw
(framerate dependent timestep), and pure links", and "i also want a sense of exposable methods that other scripts can
link to and call, a fourth execution context".

| Context | Runs | On | Writes |
|---|---|---|---|
| **Fixed timestep** (3) | every step | every machine, with the same result | shared rows |
| **Local draw** (7.5) | every display frame | each player's own machine | its player's local values |
| **Pure links** (3.7) | when an input changes | as its inputs' mode says | its output fields |
| **Exposed methods** (3.8) | when another script calls it | every machine, with the callee's rights | what the callee may write |

**The principle.** The user, 2026-11-28, verbatim: "i would prefer in an ideal world that our engine can support the
same mechanics as resonite with near parity, but just discourage them by adding extra boilerplate in front of them,
and making the path of least resistance be synchronouse, locally computed code". So a plain script is synchronized and
runs on every machine, and per-player or per-frame behaviour is something its author writes out: a mode on the field,
`local_user`, a per-frame system, a second script. It goes with the usage weighting in world-model.md 3.7: most
fields synchronized, a small minority decoupled, very few desynchronized.

## 8. Positions for script authors (file 17, section 7; M2, U3) [V: built on `logic/u3-pos`, @logic-eng]

The user's rulings: a position cannot be turned into plain numbers except as `pos - ORIGIN`, where
`ORIGIN` is a world constant; no warning or test, the type system alone enforces it; an object's own position,
rotation and scale are relative to its parent, as in Resonite. Exact integer cells stay (`pos.cell(level)`,
coordinator 20:17Z). In M2 because the user put them there before the region system (U3).

**The types** (`pe-sdk/src/space.rs`):
- **`Pos`** is pe-core's `Pos` (world-model.md 4.2) in pe-sdk's `no_std`: the 1,024 m chunk index per axis and the
  offset in the chunk, 48 bytes, the store's `Pos` field kind, with private fields. `Pos - Pos -> Offset<World>` is
  pe-core's pinned formula, rounded once to `f32` at the end. `checked_add` and `checked_sub` with an
  `Offset<World>` return `Result<Pos, OutOfRange>`, bit for bit pe-core's `checked_add` of the offset widened to
  `f64`. `Pos + Offset<World>` and `-` trap when out of range (about ±9.4 × 10^21 m), which faults the call
  deterministically (3.6; Q-P1, coordinator). `distance`, `blend` and `cell(level) -> CellKey`
  (exact integers, no offset arithmetic) are the rest.
  - **Missing on purpose:** field access, a constructor from numbers, `Pos + Pos`, `Pos * f32`, conversion to or
    from arrays, and `encode` or a text parser (world-model.md 4.2's note after @chunks-reviewer's L6).
  - **The same bits as the engine.** pe-core needs `std`, so pe-sdk's copy keeps pe-core's order of operations and
    its own exact `floor` (tested bit for bit against std's). `tests/positions.rs` runs 100,000 seeded cases and
    the range's edges in wasm under the runner and compares the row bytes with pe-core's.
- **`Offset<S>`** is an `f32` vector tagged with its space: `Own` (the bound object's own space), `Parent` (its
  parent's; the world's axes for a root) or `World` (world axes, no origin). Two spaces don't mix: converting goes
  through a pose (below). Offsets have `+ - neg * f32`, `dot`, `cross`, `length` (correctly rounded) and
  `within(d)`, but no `==`. `f32` was ruled (Q-P2): script maths is `f32`, and an `f32` offset is exact to about
  1 µm at 8 m.
- **Fields:** a component field may be a `Pos` or an `OffsetFrom<Own>` / `OffsetFrom<Parent>` (three `f32` in the
  store; `get()` gives the `Offset<S>` back). A bare `Offset<S>`, or an `OffsetFrom<World>`, is not a field type, so
  a saved offset always names its reference. [I] For now the space is in the type only; marking it in the store's
  field description comes with the field modes (7), which change that description too.
- **What the wall is not:** a security boundary. It stops accidents, as the ruling asks. `Debug` prints a `Pos`
  exactly (only to `pe.log`, on the author's machine), and a script can copy a row's bytes through `pe.get`. A
  determined author can recover numbers either way, as `- ORIGIN` already allows (@shader-reviewer).

**What a system is handed** (`pe-sdk/src/engine.rs`, `pe-logic/src/pose.rs`):
- **`pe.Transform`** keeps the engine's 80-byte layout, but its position fields are private. The SDK also keeps
  `pe.Player.prev_feet` private. The row bytes for both components still reach guest memory.
  - `place(&pose)` gives `Place::Root(Pos)` for a root, or `Place::Child(Offset<Parent>)` for a child.
    `set_place(&pose, place)` writes one; a kind that doesn't match the object is `PlaceError::Mismatch`. The row
    alone can't tell a root at chunk 0 from a child, so the pose says which.
  - `translate(Offset<Parent>)` moves either kind; past the store's 2^50 m local limit it writes nothing.
  - `rot`, `scale`, `to_parent(Offset<Own>)` and `to_own(Offset<Parent>)` give plain numbers, because rotation
    and scale are not positions.
- **`pe.Pose`** is read-only, and the runner computes it for a bound row or a declared cross-object read. It holds the object's world `Pos`, its
  world rotation and scale, and `root`, set when the object has no frame.
  - The values are pe-sim's `SimStore::world_transform`, ancestors included, which is plain IEEE arithmetic in a
    fixed order (pe-sim `transform.rs`), so every machine gets the same bits. A world position out of range faults
    the call.
  - It offers `pos()`, `to_world(Offset<Own>)`, `to_own(Offset<World>)` and `at(Offset<Own>) -> Pos`.
  - Binding it joins `Transform`. A system can also list it in `reads_other` and look it up by id. An object without
    `Transform` has no Pose.
  - It is never stored or hashed. Its id is reserved below `FIRST_USER`, and no registry holds it.
  - **For skipping unchanged systems (M2):** a Pose row depends on the object's own `Transform` and every
    ancestor's, not only on the system's bound rows. A system that binds it must count those as its inputs, or never
    be skipped (@shader-reviewer).
- **Everything else is in the object's own space:** `query_near`'s results are `(ObjectId, Offset<Own>)`, and G1's
  `spawn` takes an `Offset<Own>` (10.4.4, @world-model).

**The acceptance's compile-fail tests** (`pe-sdk/src/walls.rs`, run by `cargo test -p pe-sdk --doc`): reading a
`Pos`'s or a `Transform`'s or a `Pose`'s position fields; converting a `Pos` to or from an array; `Pos + Pos`;
`Pos * f32`; moving a `Pos` by an `Offset<Own>`; adding offsets of two spaces; comparing offsets with `==`; a
component field of type `Offset<Own>` or `OffsetFrom<World>`; `Pos::encode`. Each refusal names its error code
(checked once under nightly rustdoc, which enforces the codes) and sits beside a twin that compiles.

## 9. What this needs from others

To agree with @engine-architect (seams) and the owners named.

| # | From | What | Why |
|---|---|---|---|
| N1 | WS-seams, S2 | The replica calls logic at fixed stage points (3.5), with the store, the frame and the domain; logic returns rows and commands applied through the store | The frame order is a seam property |
| N2 | WS-seams, S2 | A replica can hold two modules for one script at once (old, new) and roll back to a named frame on a build-ready event | 6.2, 6.4 |
| N3 | WS-seams, S3 | A way to say "do not vote for cuts at or past frame F yet" (a vote hold), and to release it | 6.2 step 2 |
| N4 | WS-world | `CommitScript` (agreed, world-model r7) as an edit payload with a precondition; each version's tag (3.2) and the re-key of 6.1; the source as one blob of at most `MAX_SOURCE_BYTES`, refused `TooLarge` above it (4.1a); script-scoped component ids; a `faulted` mark in the `modules` row (3.6); a `Pos` field kind | 3.2, 3.6, 6.1, 8 |
| N5 | WS-world | Component descriptions registered at run time, versioned by frame (already planned: plan 2.1) | A commit can add components |
| N6 | WS-state | The stage order of 3.5 | Logic before and after physics |
| N7 | WS-api | `code.check` (build and validate, diagnostics as data), `code.commit`, and for M2 `code.test`. WS-logic provides the backend calls; WS-api the MCP tools | The agent's edit in M1 |
| N8 | WS-seams (root manifest) | A path and a `[patch.crates-io]` line for the patched wasmtime | 5.4 |
| N9 | WS-ci | `audit_native.py`'s allowlist covers wasmtime's tree with the patch, on Linux and macOS | 5.4 |
| N11 | WS-state | The floating-point guard (FTZ/DAZ, rounding) runs on the thread that runs wasm, at every entry into a guest (5.2b) | Non-NaN results depend on it |
| N10 | WS-render, S5 | Events emitted by scripts reach the frame view once, not once per replay (plan M1: effects fire once) | 3.3 step 3 |
| N12 | WS-world (pe-sim) | Raw column access by `ComponentId`: the sorted ids and the row bytes, read-only. **Done:** `SimStore::column_raw`, main 18b60fde; the runner uses it | The bound-object join and the 256 B block write-back of 3.3a |
| N13 | WS-world (pe-world) | Where a script's components are registered in a live world (the store's registry is fixed at `SimStore::new`), and the runner's hook in the replica's two logic stages, with its report turned into `Effects` (created, destroyed, written rows). No spawn mark (replaced by the tag); tag add and remove under the object's edit right. The world's destroy keeps its effects in the store, since the runner undoes by restoring the store | 3.3, 3.5, 3.6, N1, N5 |

## 10. M1 and M2

### 10.1 M1: one small logic edit, authored by an agent

Proposed demo step (to agree with the coordinator and WS-app): the ball pit's two lamps carry a `Blink` script
(a `pre_physics` system reading `Blink { period, phase }` and writing the lamp's colour and intensity). The agent
is asked to "make the lamps pulse red when a ball is near". It edits the source, runs `code.check`, and commits.
A sees the change at once. B builds it itself (about 0.5-1.3 s for a script this size [I, from 6.3]), rewinds to
the agreed frame and replays; both roots match at the next cut.

M1 builds:
- `pe-sdk` v0: component and system macros (`macro_rules!`), batch access, the command buffer, `Offset<Own>`,
  `Pos` and `ORIGIN`, `rand`;
- `pe-logic` v0: the build service, the validator, the instrumentation pass, the wasmtime host with the settings
  of 5.1, per-frame instance reset, the batch runner over the store, faults as state, and activation **inside the
  window** (6.2), which is the late-entry path the replica has anyway;
- the Unix patch of 5.4, if M1's gate runs Linux and macOS (it does: plan M0);
- the backend of `code.check` and `code.commit`.

Left for M2: the merge past the window (6.4), per-player scripts (7), `code.test` with random rollbacks and
instance resets, offset spaces beyond `Own`, parallel stages, skipping unchanged systems, the build sandbox (M3).

**Ruled by @coordinator-opus (2026-11-10):** M1 builds the inside-the-window half of Q3
activation as 6.2 describes. The author runs the change at once; each other machine builds it itself, rolls back
to the agreed frame and replays, and holds its cut votes from that frame until its build is ready. Nobody waits
locally; the cost is finality, which is background. **For @design-reviewer:** at two members the quorum is both,
so finality on the frames from `activate_at` waits for the slower build. The merge past the window (Q3b) stays in
M2 with WS-diverge.

### 10.2 M2

As the plan's M2, with the items left above and the toy of the plan (button, bin, score).

### 10.3 Acceptance tests (M1 unless marked)

- **Determinism:** the same module and inputs give the same rows, fuel left and fault points on Windows and Linux
  (all four platforms from M2).
- **Metering:** an endless loop faults by fuel at the same instruction count on every run; a deep recursion faults
  by depth at the same depth, under two different `max_wasm_stack` settings and on both CPUs.
- **Instance reset:** a script that keeps a counter in a static gives the same result with and without random
  rollbacks (because the counter is reset every frame), and the SDK documents why statics are useless.
- **Faults:** each trap kind of 3.6 discards the call, marks the script's modules row, is identical after a replay, and never
  panics the process.
- **Validation:** modules importing anything outside `pe`, using a refused feature, or defining the injected names
  are refused with a structured error.
- **Activation:** the author runs the change from `activate_at` with no pause; B's root equals A's at the first
  cut after B's build; B never loads a module it did not build; a stale base is refused with the winner named.
- **No C:** the native audit passes with pe-logic in the tree on every gate platform.

### 10.4 M2 A1: forks, `code.test`, schema changes and the toy [I, for review: r4]

r4: a fork is made by a new pe-replica constructor from the held `Cv` snapshot, because `ReplicaImpl::new` always
starts at frame 0 [V, replica.rs `new`]; and @iter-bench's G3 follow-up: hands in replays, and the
SDK's per-call state.

r2 was approved by @shader-reviewer. r3 adds its two Lows (query_near's composed pose and exact sort) and @iter-bench's review: run C resets through `Loaded::reset` once per chunk, with a green
control, its limits and its cost; G1's command, write exemption and faults.

r2 answers @shader-reviewer's review of r1: G3 added; G1's id, timing, rollback and cap; the fork's
start, lag, history and isolation; `code.test` for a first commit; one inside test for the toy.

@coordinator-opus assigned A1's runtime to @world-model: @world-model edits pe-logic, pe-sdk and
this file for A1; @iter-bench consults and reviews those parts; @api-eng builds `fork.*` and `code.test` in pe-api
and pe-mcp on the API below. Review: @shader-reviewer. Not in A1 until the user answers U3: the per-player mode (7),
`Pos` for script authors (8) and native declarative components.

**What exists on main** [V by reading, main 5ef9b2c0]: the build service, validator and metering; the batch runner
with create (one script row and the tag), destroy and emit (3.3); activation inside the window, with the re-key of a
commit's rows by field name and kind and its loss rules (6.1, world-model.md 7.9); `code.check` and `code.commit`.
`fork.*` and `code.test` are named in api.md for M2 and have no code.

#### 10.4.1 Forks

A **fork** is a private copy of the world on the author's machine. It is stepped, edited and rolled back like the
real one, and is never sent, voted on or hashed into anything shared.

- **Where it starts:** the agreed state at `Cv` (`ReplicaImpl::agreed_state`, which hands back the held snapshot,
  a `World`, and its frame). A fork is a new `ReplicaImpl` made by `ReplicaImpl::fork_at_agreed(config)`, a small
  constructor in pe-replica: the held snapshot's world (pe-world's trees share blocks with it until written), its
  physics rebuilt exactly by `PhysicsWorld::from_transfer` from the snapshot's transfer (as the cut import does),
  and its frame and floor at `Cv`, with a manual clock and the fork's own entry source. So the fork's bodies are the
  agreed bodies exactly, contacts and velocities included, and its first frame is the live world's frame `Cv + 1`.
  `ReplicaImpl::new` can't serve: it always starts at frame 0 [V]. The constructor is pe-replica's code (WS-state):
  @world-model writes it and @vdw-physics reviews it, as for G1's binding [I; asked of @vdw-physics].
- **It starts in the past.** `Cv` lags the live frame by the confirmation delay (about 0.1-0.4 s at two members),
  and the fork holds none of the author's entries that are not final yet. That is right for `code.test`, which sets
  up its own scenario. For `fork.*`, the tools say so: every answer carries the fork's frame. A later option, not in
  A1: replay the local member's own unconfirmed entries into a new fork. So it runs the very step the live world runs, scripts and physics included. It differs in one way [I]:
  the solver's contact warm-start is rebuilt rather than carried, so a fork's bodies can drift from the live
  world's by solver tolerance in the first frames. Nothing compares a fork with the live world.
- **Its entries** come from the fork's own log: edits and the local member's hand inputs, unsigned (the replica
  checks no signatures; agreement does), stamped at the fork's frame and applied by pe-world's ordinary `apply`, so
  a fork refuses exactly what the world would. **A fork entry can never reach the line, by construction:** pe-fork
  depends on neither pe-agree nor pe-net (a test reads its dependency list), its entry source is a private type, and
  a `Fork` exposes no entry, log or byte export, only reports and snapshots. Its entries carry no signature, so any
  `Agreement` would refuse even a copied one.
- **Its modules:** the fork's runner holds the live runner's modules and any candidate build of the author's
  (`code.check`'s output), loaded through the same `ModuleInbox`. A candidate runs in a fork as a `CommitScript` in
  the fork's log, so the fork re-keys and activates it exactly as the world would (6.1, 6.2), with the re-key
  report.
- **Limits:** at most 2 forks per agent session; one call steps at most 1,800 frames (30 s at 60 Hz); every fork
  runs on a worker thread at idle priority, never on the simulation thread (pe-api's handlers never block the
  simulation, plan S6). A fork idle for 10 minutes is dropped.
- **Its history:** a fork finalizes its own cuts locally as it steps (a `FinalCut` its source makes, with no
  votes), and keeps the newest 600 frames (10 s at 60 Hz) above its floor. So its memory is what a live replica's is
  over 10 s of history, however long the fork runs. `fork.rollback` reaches back at most 600 frames, and never below
  the fork's start; `code.test` rolls back at most 30 [I; @vdw-physics to confirm that a local final cut is all the
  replica needs to trim its history]. (F6's cut retirement, 2026-12-17: `FinalCut` went; the fork's source gives no
  final cut, and its floor trails its present by `KEEP`, 600 frames [V `pe-fork`].)
- **Where the code lives:** a new crate, `pe-fork` (ruled), owned by WS-world for A1, depending on pe-replica (with
  `logic`), pe-world and pe-logic. Its one need in pe-replica is
  `fork_at_agreed` above; otherwise it uses `with_runner` and the `Replica` trait, as pe-replica's own tests do.
  pe-api defines a `Forks` trait as it defines `WorldSource`, and pe-app implements it over `pe-fork`.

The API that @api-eng's `fork.*` tools call (names to settle with @api-eng):

| Call | Does |
|---|---|
| `Fork::from_agreed(replica, runner) -> Fork` | A fork at `Cv` |
| `fork.apply(tx) -> Outcome` | Applies a transaction at the fork's frame, with pe-world's refusal if any |
| `fork.input(hand_input)` | One hand input of the local member at the fork's frame |
| `fork.step(n) -> FrameReport` | Steps `n` frames: faults, events and `pe.log` lines (kept in forks, 3.4) |
| `fork.rollback(to)` | Rewinds to a frame at or after the fork's start and replays to where it was |
| `fork.snapshot() -> WorldSnapshot` | The fork's world, for pe-api's queries |
| `drop(fork)` | Discards it |

#### 10.4.2 `code.test`

`code.test` runs a candidate build in a fork three ways and reports how the runs differ. It is the author-side test
of the plan's script hygiene: hidden state shows up as a structured error, not later on another machine.

- **Activation in the forks** (@shader-reviewer's High on the first code): a commit activates once a quorum of the
  voters at its frame has attested it (world-model.md 7.9), and a fork holds every live member as a voter but only the
  author's attestation. So in the frame after the commit each fork stamps an `AttestBuild` from every other voter on
  its private chain, the stand-in for their builds, and the scenario's frame 0 is the first frame the candidate runs.
  If the candidate still isn't active, `code.test` stops with `NotActivated` and the world's reason. These
  attestations are unsigned and never leave the fork.
- **Input:** the candidate (`code.check`'s result), a scenario and a seed. A scenario is a list of steps at frames:
  an edit (create the toy's objects, attach the tag), a hand input, or an assertion on a field (object,
  `component.field`, an operator `eq ne lt le gt ge`, a value). With no scenario, a candidate for an existing script
  runs 300 frames where its base version is attached. A first version has no base and is attached nowhere, so it is
  refused: "a new script needs a scenario that attaches it". At most 1,800 frames.
- **Run A, straight:** the scenario from the fork's start, with the root at every cut-grid frame.
- **Run B, random rollbacks:** the same scenario with `R` rollbacks (default 8), each at a frame drawn from the
  seed, back by 1-30 frames, then replayed. Its roots must equal A's. A difference is `RollbackDiverged { frame,
  rows }`: the first frame that differs and the rows that differ there (object, component, field). With the
  per-frame instance reset this should never happen. If it does, the fault is the engine's or the host's, and the
  report says so.
- **Run C, reset per call:** the same scenario with the instance reset before **every call**, not only at each
  frame start (a new `RunSettings::reset`: `PerFrame` live, `PerCall` only in `code.test`). Under `PerCall` each
  row is its own call (@shader-reviewer), so memory carried from row to row, or from chunk to chunk, shows however
  few the rows: M2's parallel stages and skipped systems split a system's rows in ways a script can't predict. The reset is `Loaded::reset`, never
  `Instance::reset` alone, because it also clears the stage's resident-rows cache (`skip_unchanged`); wiping memory
  under a kept cache would hand the next call stale rows, a false `HiddenState`. Under `PerCall` the cache never
  hits. The step's budget (4.5) is charged for the batches of an ordinary run, so it runs out in both or in neither.
  Its roots must equal A's. A difference is `HiddenState { system, frame, rows }`: the script carries state in its memory from one
  system call to the next within a frame. Rollbacks can't see that (the whole frame replays), but it breaks M2's
  skipping of unchanged systems and parallel stages, which assume a call depends only on its inputs. This is the
  plan's "hidden state in statics is caught by the author-side test". 10.3's counter test still holds: a static
  that only counts within one call is harmless and passes. **To check first** (@shader-reviewer, for
  @iter-bench): if pe-sdk's own runtime keeps anything in instance memory from one call to the next within a frame
  (the allocator, the command buffer's staging), run C would flag every script. Then either the SDK resets that
  state at each call's start, or run C compares only the rows the script wrote.
- **What run C can't see, by design** (@iter-bench):
  - engine state that depends on call order and is meant to: the per-frame spawn and create counters and the
    faulted set. A spawned id depends on how many creates ran earlier in the frame, so M2's skipping of unchanged
    systems must keep those counts the same. That is an engine rule, tested there, not the script's;
  - tables and passive segments can't change (the validator refuses those operators), and globals are restored by
    the reset, so nothing else in an instance escapes it.
- **Report:** each run's pass or failure; scenario edits the world refused (any refusal fails the test, so a
  scenario that never set its scene can't pass); faults (kind, system, frame); the largest and mean fuel per system call;
  events; the assertions' results; `pe.log` lines; the re-key report if the candidate changed a schema. All of it
  is the author's machine's data, never world state.
- **Cost:** three runs of the scenario plus replays, at idle priority. For the toy, about 3 × 300 frames of a world
  with a few bodies [I; measured when built]. Run C copies the module's whole initial memory image at every call,
  one copy of its size each, and for a memory that grew, `Loaded::reset` instantiates afresh (a copy can't shrink
  it). That is slow for a guest with a large image, but it is correct, and it is only `code.test` [I; measured when
  built].

#### 10.4.3 Schema changes

What a commit does to rows when a schema changes is on main (6.1, world-model.md 7.9): rows re-key by field name
and kind, a dropped or zeroed non-zero value is a loss, and the dry run shows the losses. A1 adds:

- `code.test` runs a schema-changing candidate through a real commit in the fork, so the author sees the re-key
  report (rows moved, every loss) and then the scripts running on the moved rows;
- the plan's acceptance "a swap with an unchanged schema needs no migration", as a test: a logic-only commit moves
  no row's bytes and keeps every component id;
- the Q3a pause for a schema edit on other machines (6.2), measured on the toy.

**Not in A1 (ruled, @coordinator-opus):** migration code that a script runs (a `migrate` system
mapping old fields to new, or a rename that keeps its value) goes to M3+. Until then a renamed field is a loss, which
the dry run shows.

#### 10.4.4 The toy

The plan's toy: a button that spawns a ball each time it is pressed, a bin whose lamp turns green while a ball is in
it, and a score in a component field, which the inspector (@ballpit-viz's item) shows.

- One script, `toy`, with components `Button { down: u32 }`, `Bin { score: u32, half: [f32; 3] }` and
  `Ball { scored: u32 }`. The bin and the balls are roots (balls are spawned as roots), so their `Transform` is
  their world pose.
- **One inside test:** `in_bin(bin: Transform, bin: Bin, ball: Transform) -> bool`, a single guest function: the
  ball's position in the bin's frame (subtract, then the inverse of the bin's rotation), within `half` on every
  axis. `count` and `mark` both call it on the same rows (read through `pe.get`, with `pe.Transform` in
  `reads_other`), so a ball is never marked without scoring, or scored without being marked. `query_near` only
  finds the candidates.
- `press` (pre-physics, binds `Button`): `query_near(pe.Hand, 0.1 m)`. On the first frame a hand is near while
  `down` is 0, it spawns a ball 0.3 m above the button and sets `down`. When no hand is near, it clears `down`.
- `count` (post-physics, binds `Bin` and `pe.Light`): `query_near(Ball, 2 m)`. For each ball that is `in_bin` with
  `scored` 0, `score += 1`. The light is green while any ball is in, and off otherwise.
- `mark` (post-physics, binds `Ball` and `pe.Transform`): `query_near(Bin, 2 m)`; `in_bin` gives `scored = 1`. It
  comes after `count` in the manifest, and systems within a stage run by asset id, then by manifest index (3.5), so
  `count` sees `scored` as it was before this frame's `mark`. Each ball scores exactly once, with no write to
  another object.

**Three gaps the toy needs filled:**

- **G1, spawning a body.** A script's create today makes a root with one script row and the tag: no `Transform`,
  `Shape` or `Body` (3.3, v0), and pe-replica binds bodies only from edits' footprints. A ball needs all three.
  Proposed: a `spawn(template, offset)` command that copies one of the world's templates (world-model.md 2.4's
  Templates root) with the template's own rows, at `offset` in the spawner's space, plus the script's tag and
  optionally one of the script's rows. pe-world checks it like a template create, and pe-replica binds the new body
  from the stage's report as it binds an edit's.
  - **Its id:** `ObjectId::spawned(line, spawner, frame, n)`, with the same `n` as a create (the spawner's applied
    creations in the frame, across both logic stages), so every machine and every replay makes the same ids. A
    template's descendants get `ObjectId::spawned` of the new root, with their index in the template's order.
  - **When its body exists:** the step binds it from the stage's report, so a pre-physics spawn is in this frame's
    physics step and a post-physics one in the next frame's, on every machine and in every re-simulated frame.
  - **Rollback:** a restore to before the spawn's frame removes the object with the rest of the world, and the
    replica's reconcile unbinds a body whose object the restored world lacks, as it does for an edit's create
    [I; tested].
  - **In pe-logic** (@iter-bench, about 0.5-1 d [I]): `Cmd::Spawn { spawner, template, offset, row }` beside
    `Cmd::Create`, with the same `spawns` count. The template's own rows (`Transform`, `Shape`, `Body` and the rest)
    are not the script's writes, so they are exempt from the script's write check: pe-world checks them as a
    template create. The optional script row goes through the normal write check. A `template` that isn't under
    the Templates root, or an offset that puts the body outside the domain, faults the call (3.6), which discards
    all of the call's effects as a create's fault does (the store and `spawns` are restored).
  - **A cap:** at most 16 spawns per script per frame. Past that the call faults (`TooManySpawns`, deterministic),
    and each spawn also charges a fixed fuel cost. A spawn past the world's shape limit (`Limits`) is refused and
    reported, like a destroy of a held object, and is not a fault.
  - The binding is pe-replica's (WS-state, @vdw-physics). The
  alternative needs no engine change: a pool of balls the agent places, which `press` moves to the dispenser by
  writing their `Transform`. That is a workaround the plan's demo doesn't describe. **Ruled: G1** (@coordinator-opus): @world-model writes pe-replica's binding of the spawned body, and @vdw-physics reviews it.
- **G3, positions and hands for scripts.** `pe.query_near` returns nothing on main (pe-logic `run.rs`: "needs
  positions"), and v0's SDK has no `pe.Hand`. The toy needs both.
  - `query_near(component, radius, dst, cap)` as 3.4 has it: the objects with the component whose world position
    lies within `radius` of the bound object's. Each comes as its id and its offset in the bound object's own space
    (the inverse of the bound object's world rotation and scale), sorted by distance, then id. It checks
    `cap × record size <= dst.len()` first, as `get` checks the row size. The radius is capped at 8 m [I]. v0 scans
    the component's column, so a call costs that column's length, and the host charges fuel by the count. A spatial
    index comes later. A world position is the composed pose (the store's `world_transform`, ancestors included), not
    the row's own `Transform`, so a child object, such as a hand under an avatar root, is found where it is. The
    host computes distances from `Pos`'s exact offsets and sorts by them, then by id, so every machine orders the
    same (@shader-reviewer, r2 Lows).
  - **A cost to know** (@iter-bench): a script that reads `pe.Hand` re-runs in every replay a late hand pose causes,
    and remote hands are predicted and corrected all the time. That is the re-solve cost of
    @ticket:primordial-engine/continuous-interaction-re-solve-cost-preempt-eve. The toy's `press` is cheap, and the
    E1 harness gets a "script reads hands" scene once the toy exists.
  - `pe.Hand`, read-only, in the engine table and pe-sdk. Hands are world rows: world logic creates each member's
    hand objects at admission, each with a `Hand` row and a `Transform` that its owner's inputs move (world-model.md
    3.2, 8.1). So `query_near(pe.Hand, ..)` finds the hands near a button from shared state, the same on every
    machine.
- **G2, joining a world with scripts** (W7's ruling Q2): pe-app today refuses to join a world with
  modules rows. A joiner fetches the source archives through @api-eng's W7 archive fetch, builds them, and steps
  past its entry frame E only once every module of a row active at E is built ("hold until held"). The seam comes
  from @api-eng.

#### 10.4.5 Order and acceptance

1. This note, reviewed by @shader-reviewer and @iter-bench, and by @vdw-physics for 10.4.1's use of the replica and
   G1's binding.
2. `pe-fork` and its tests: a fork refuses what the world refuses; a fork's rollback replays to the same roots; a
   fork never changes the live replica's roots.
3. `RunSettings::reset` and `code.test`'s three runs. Red control: a script with a static carried between calls
   fails run C, and passes with run C turned off. Green control: a script with no statics, whose system runs over
   two or more chunks, passes run C (it catches a reset that forgets the resident-rows cache).
4. Schema changes: the re-key report in `code.test`, and the no-migration test.
5. G3 and G1, then the toy as a script in `crates/pe-logic/tests/scripts/toy`, tested in a fork end to end.
6. @api-eng's `fork.*` and `code.test` tools. Then the demo: an agent writes the toy through MCP, runs `code.test`
   and commits; both machines run it, and the inspector shows `score`.
7. G2, on @api-eng's seam.

## 11. Measurements before building, with the bench slot

Each gets a raw log under `crates/pe-logic/bench/` or the workstream's evidence folder, and its command.

1. **Batched column I/O:** the benchmark's 6.4k-line guest re-shaped to systems over host-owned columns, at 10k
   entities, against the in-memory guest (1.1x-1.7x of native). The budget is 1 ms per tick (file 03). Done on a
   clean window (3.3a): +0.30-0.37 ms per frame from the ABI's parts.
2. **Injected metering** against wasmtime's fuel, on that guest and on physics-in-wasm.
3. **Per-frame instance reset:** the cost of resetting a 128 KiB-1 MiB instance per frame, by wasmtime's
   copy-on-write image and by a plain copy, on Windows and Linux.
4. **Load time:** build, instrument, Cranelift compile and instantiate for a small script (the M1 toy), against the
   2 s window.
5. **The Unix patch:** done on Linux for build and traps (5.2c), and the native audit passes on the branch with no
   allow line (`spikes/out/iter-bench/logic-v0/audit-check.log`); backtraces and macOS remain.
6. **No host linker:** done (5.2a).

## 12. Open points

- The unit of attachment for very many distinct copies (an edited copy of a script per object, file 03, defect 4):
  each copy is a script version and a module; whether a thousand small modules fit in memory and compile time is
  measured in M2 [I].
- Whether `pe_manifest` moves to a custom section.
- **Draw systems and local scripts (7.1-7.3), open from file 21's section 12:** whether `state_at` returns a
  velocity or the engine derives one deterministically; the budgets and the caps on extras and draw-local state;
  where draw systems run so the headset's frame loop never blocks (the render thread within its budget, or a worker
  a frame ahead); the exact rule for a contact sent from a predicted world that the agreed state refutes; whether
  reading the clock needs its own grant; a hash function for scripts, which commit and reveal would need (3.4 has
  none).
- Native declarative components ("drives", file 11, 3.5) are outside this spec: data the store evaluates natively,
  with no build. Who owns them is for the architect.

## Appendix A. The M1 lamp script, against pe-sdk v0 [V: built and bound by a test]

The lamp as an agent writes it: a `Blink` component the script declares, and a system that switches the engine's
`Light` on and off. pe-logic's test `lamp_m1::the_spec_s_lamp_builds_and_binds` builds this block as it stands here
and binds it as a world would, so the example can't drift from the real macros (@fable-reviewer).

```rust
#![no_std]
#![forbid(unsafe_code)]
use pe_sdk::component::LinearRgb;
use pe_sdk::engine::Light;

pe_sdk::component! {
    /// How the lamp blinks: a full on/off cycle every `period` seconds, shifted by `phase`. Saved in the world,
    /// visible to MCP; its id derives from the version's content hash (6.1).
    pub struct Blink { period: f32, phase: f32 }
}

pe_sdk::system! {
    /// Runs once per frame, before the physics, over every object the script is attached to that has both.
    fn blink(stage: PrePhysics, read: [blink: Blink], write: [light: Light]) |ctx, me| {
        let t = ctx.time_s() + me.blink.phase;
        let on = t % me.blink.period < me.blink.period * 0.5;
        me.light.color = LinearRgb::new([1.0, 0.8, 0.6]);
        me.light.intensity = if on { 1.0 } else { 0.0 };
    }
}

// Every component a system uses is listed here, the engine's `Light` too.
pe_sdk::script!(components: [Blink, Light], systems: [blink]);
```

**Every component a system uses is listed in `script!`, the engine's too** (3.2). A script that writes `Light`
but lists only `components: [Blink]` builds, and never binds, so it never runs. That is the M1 recording's lamp (M1
redo F5, pe-logic `tests/scripts/lamp-m1`): it built on both machines and the lamp never changed. Since F5 the
author's check refuses it before the commit (`code_check`'s diagnostic, kind `manifest`), naming each use and the
fix as the author types it: "system blink uses pe.Light, which the script doesn't declare, so it would never run:
... Write `pe_sdk::script!(components: [Blink, Light], systems: [blink]);` (Light is pe_sdk::engine::Light)".
Attesters don't make that check: in M1 binding isn't part of what is attested.

**What a machine says about a script** (M1 redo F5): pe-app logs each change of an active script's state on this
machine (`scripts: script <id> runs on this machine (active from frame F)`; on stderr, that it doesn't run and why,
or that it faulted, with the system and the fault), and pe-api lists each script that doesn't run here, or faulted,
in session_info's `scripts_not_running` and on each object it is attached to in a query (`scripts_not_running` on
the object).

What the agent's edit in the M1 demo changes: the body of `blink`, for example its colour. The schema is unchanged,
so the commit keeps `Blink`'s id and rows (6.1), and nothing migrates.
