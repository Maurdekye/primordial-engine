# The inspector: the hierarchy and the object inspector, on WorldApi

Status: **draft 5, a UX proposal** (approved through draft 4 by @chunks-reviewer; draft 5 adds @iter-bench's answer on U2), reconciled with `docs/spec/api.md` at a6cd872. Written by @gnosarium-ux. The inspector is a client of `WorldApi`
(`docs/spec/api.md`, @api-eng) and calls nothing an agent's tools can't call (`docs/ux/api-surface.md`). Nothing
in it is built. In the plan, it belongs with WS-render's UI lab, which comes after M1 (refound-plan, C12).
Writing it now settles what the API must give it.

**Superseded where it conflicts (2026-11-27):** the user's artifacts principle (the
agent panel too) puts in-world information in **artifacts**, objects in the world, not in the built-in UI.
@coordinator-opus ruled that the inspector is such an artifact, the **Index** (the user's name): a hand-held object,
taken out from the menu's My Domain page; while a local hand holds it, the hand's ray picks a target and a panel beside
the hand shows the target's components and fields, read-only and live. Its behaviour is engine code in pe-app
(`crates/pe-app/src/index.rs`) until scripted artifacts exist, and may then become a script on the same object.
What is built so far is that read-only Index (M2 A1): taken out as a gold rod, picking by the holding hand's ray (the
bounding spheres of the frame view's simulated poses), its panel beside the hand on the hand's outer side, 17 lines a
page (the trigger in VR, R in the window, turns it; F is the window's Strike). The engine's components come first, then each script's fields
under that script (the user's D3), by the script's id until A4 gives scripts their lineage's name (@coordinator-opus).
An unnamed object reads "(no name)". Each session has its own reader over its own pe-api, started with the session and
stopped in its stop, so an in-game join reads the new domain. A sphere the ray starts inside is skipped (so the floor
is never the target), which also skips a large object the hand is inside the bounding sphere of, such as a table being
touched: point at it from farther back (a known limit, @shader-reviewer). The layout, editing, marks and history below
remain the design for what the Index's panel grows into. Where they describe a fixed desktop pane or a built-in panel,
read "the Index's panel" instead.

Marks: **[R]** a user ruling, cited; **[P]** my proposal; **[A]** to agree with @api-eng; **[V]** verified in `docs/spec/api.md` (a6cd872; v1 at fd8baf6).

## 0. On one page

- **Two panes and a history tab, desktop first and plain** [R: review file 08, A3, "design the dense surfaces
  first, plainly, on desktop"; A1, layout separate from skin]:
  - the **hierarchy**: the object tree;
  - the **inspector**: one object's components and fields;
  - **history**: that object's changes.

  In VR the same layout becomes a world-space panel. The Gnosarium look is a skin on top, added later.
- **Everything comes from the schema.** Each field's widget is chosen from its type and annotations in
  `world_schema`: units, ranges, sync mode, protection, read-only. A new component type needs no inspector code
  [P].
- **Editing is a `world_apply` with the version the inspector shows.** If someone changed the field first, the
  player's change is refused with the winner's name and a Re-apply button. Nothing is silently overwritten [R:
  file 11, 3.2; file 14, P4].
- **Live.** The panes follow `world_watch`. A field someone else is changing shows who, as it changes [P].
- **Per-player fields and local scripts are tinted purple,** like Resonite's driven fields: decoupled fields
  purple, desynchronized ones a slightly darker purple, and the `⊚` mark stays so the tint is never colour alone
  [R: 2026-11-28, superseding Q12 a's "not a colour"; 4.4]. **Protected objects say so in their header** [R: V1].
  **Agents' changes are marked in teal,** as a bar, never a tint [R: 2026-11-28, "sure, teal is fine"; it replaces
  the violet of the gnosarium palette, 2026-10-30 19:21Z, in the inspector, so purple means per-player only].
- **Positions are shown relative to the parent by default.** Absolute world coordinates appear only when the
  player picks "from world origin" on purpose [R: file 17 section 7].

## 1. Layout (desktop)

```
┌ Hierarchy ───────────────┐┌ Inspector ────────────────────────────────────────────┐
│ ⌕ filter                 ││ ▣ Red cube                    o:3f2a…   [⋯]            │
│ ▾ Ball pit               ││   under Table · Alice's agent (Claude Code), 2 min ago │
│   ▸ Floor                ││   ⛨ Protected by Alice: others can't wear, copy, save  │
│   ▸ Walls                ││     or export it in this engine.                       │
│   ▸ Balls (500)          ││ ─ Transform ─────────────────────────────────── [⋯]   │
│   ▾ Table                ││   Position  [ parent ▾ ]  x 0.000  y 0.800  z 0.000 m  │
│     ● Red cube       ◆   ││   Rotation               x 0      y 0      z 0   °     │
│     ● Red cube (copy)◆   ││   Scale                  x 1      y 1      z 1         │
│   ▸ Lamp (right)         ││ ─ Appearance ─────────────────────────────────────    │
│                          ││   Color     ■ #d22b2b                                  │
│                          ││   Glow  ⊚   0.0          (per player)                  │
│                          ││ ─ Body ───────────────────────────────────────────    │
│ [+ Create]               ││   Kind      dynamic ▾    Mass  1.00 kg (from density)  │
│                          ││ [+ Add component]                [History]             │
└──────────────────────────┘└───────────────────────────────────────────────────────┘
```

- `◆` (teal) marks an object an agent changed in the last few minutes. `⊚` is the per-player mark on an unsynced
  field (section 4.2).
- The panes are resizable and dockable, and as large as their content [R: file 08, A1]. Text is at least the UI
  lab's measured legible size in VR.

## 2. The hierarchy

- **What it shows.** The object tree in order, names as written, and a count on folded groups ("Balls (500)").
- **Big groups don't load whole.** A folded node costs nothing; an unfolded one pages its children through
  `world_query` (`child_of`, `limit`, `cursor`) [V api.md 5.2: pages follow the children's order].
- **Filter** (`⌕`) uses `world_query`'s selectors: a name, `has: Component`, or "near me". The matches show with
  their ancestors.
- **Drag to reparent:** a `world_apply` `reparent`, keeping the world pose by default. Holding Alt keeps the local
  pose. **Drag with Ctrl** duplicates.
- **Context menu:** Duplicate, Delete, Rename, Add child, Protect / Remove protection (owner only), Copy id, Show
  history.
- **Marks on rows:** the teal agent mark `◆`; `⛨` for protected; a dimmed row for an object outside the
  player's view distance (M4, regions); a faint hand icon while someone holds it.
- **Selection is shared with the world.** Picking a row highlights the object in the world, and picking an object
  in the world (the desktop hand, or a laser in VR) selects its row [P].

## 3. The inspector

### 3.1 The header

- The object's icon, name (click to rename), short id (click to copy the full id), and a `[⋯]` menu.
- **The last change:** "under Table · Alice's agent (Claude Code), 2 min ago", using the producer display label of
  api-surface 6.1. Clicking it opens history at that change.
- **Protection, when present** [R: V1]: "⛨ Protected by Alice: others can't wear, copy, save or export it in this
  engine." For the owner the line adds a **Remove protection** button. The wording states the limit, as Resonite's
  does, because it is a protection of the engine's own paths and not of the data (api-surface 5).

### 3.2 Components and fields

- One fold per component, in the object's order, each with its own `[⋯]` menu: Remove, Reset to default, Copy
  values, Paste values, Show in schema.
- **Widgets come from the schema** [P; the annotations are api-surface 3.2]:

| Schema | Widget |
|---|---|
| number with `x-unit` | a number field with the unit after it; drag to scrub; a slider when a range is given |
| integer | a number field with steps |
| bool | a toggle |
| enum | a drop-down |
| string | a text field; multi-line when long |
| colour (`x-unit: srgb`) | a swatch with a picker; hex shown |
| position (`relative_to`/`offset`) | three fields with a frame selector (3.3) |
| rotation | three angles in degrees; a quaternion on request |
| object reference | the target's name as a link, with a picker and drag-and-drop from the hierarchy |
| blob (mesh, texture, source) | a preview and size, with Replace and (owner, unprotected) Export |
| `x-read-only` | the value, greyed, with "set by the engine" on hover |

- **Editing.** A field commits on Enter, on leaving the field, or at the end of a drag, as one `world_apply`
  naming the version the inspector showed. Scrubbing a number sends one change at the end of the drag, not one
  per pixel. The player sees the value move at once, locally [R: "everything reacts immediately for the local
  user"].
- **Undo** (Ctrl+Z) reverts the player's own last change through `history_revert`, and is refused, with the
  winner, if the field has moved on since [P].

### 3.3 Positions and frames

- Positions show in the **parent's** frame by default, which is Resonite's local position [R: file 17 section 7.3,
  "frames follow Resonite"].
- The frame selector offers: parent; another object (pick it); me; and **from world origin**. Picking the last
  shows no warning [R:, point 2, "no warning or test, enforce this via the type system"]. Its
  position reads as file 17's display does: the chunk cell, the offset within it, the scale, and the distance to
  the viewer [R: file 17 section 7.2, "a display, not a warning"].
- A root object has no parent. Its position shows as its exact position (the chunk cell and the offset within
  it, as above), and the selector offers objects, me and world origin, but not "parent" [V api-surface 4,
  agreed with @world-model].
- A body's mass is shown read-only, "from density": it comes from its shapes' density [V world-model.md r5]. The
  density is edited on the `Shape`.
- Changing the frame changes only what is shown, never the stored value.

### 3.4 Live values and other people's edits

- The inspector follows the object through `world_watch` with a filter on its id, so its fields update live [P].
- **Physics motion** updates the pose fields at a low rate (about 4 Hz), from the frame view, not from `watch`
  [V api.md 5.4: motion is excluded from watch].
- **Someone else's edit to a field** flashes the field briefly with their name: "Bob, just now". If the player was
  typing in that field, their text stays, and a small "changed by Bob" note appears beside it. On commit, the
  player's change is refused as stale (3.5), so they decide with both values in view.

### 3.5 A refused change

- A toast under the field: "Your change to Color was refused: Bob changed it first." with **Re-apply** (the same
  change against the new version) and **Show** (history at Bob's change) [P, the same as api-surface 6.3].
- For `not_permitted` and `protected`, the toast gives the reason and no Re-apply.
- The field returns to the shared value with a short reverse fade, so it never seems to jump at random.

## 4. Marks

### 4.1 Agents

- An object an agent changed shows the teal `◆` in the hierarchy, and the inspector's last-change line names the
  agent, for a few minutes after the change. Fields the agent set show a teal bar at their left edge for the
  same time [P; teal R: 2026-11-28], full opacity and about 3 px wide at panel scale (4.4).
- Hovering the bar: "Set by Alice's agent (Claude Code) · 'Put a red cube on the table' · 2 min ago · Revert".

### 4.2 Unsynced fields [R: Q12 a, its colour rule superseded by 4.4; design from world-state-sync.md 4.6, settled]

- Unsynced fields carry the **per-player mark** `⊚` (a split ring, two offset rings) beside the field, and the
  purple tint of 4.4 (which replaces Q12 a's broken gold underline). Synced fields carry neither.
- The hover names the field's driver and what it reads, or says "Your own value · remembered" for a remembered
  per-player field (Q11 a).
- **Make per-player** is a field-menu item for builders.
  - **Disabled for fields physics reads**: a body's `Shape`, `Body` and `Transform`. The reason on hover: "Physics
    uses this field, so it must stay the same for everyone." [P; the exact list is the sync model's]
  - **Allowed for fields logic reads** [R: QR (b)]: "the per-player field acts like
    that player's input and the script remains shared". A shared script reading a per-player field reads the
    latest published value, or the field's selector's result, and stays shared: every machine runs it once
    (logic.md 7.1, point 2). "Like a player holding a local paddle hitting a ball".
  - **Make per-player makes the field decoupled** (the lock off, its default) **and moves no script.** The hover on
    such a field says what scripts reading it get, for example: "Scripts here read the latest value any player
    set; each player's value is shared with everyone as their input." [P wording] It applies on click, with no
    confirmation [R:, "no prompt or confirmation";, 2026-11-07 16:10Z], and the
    change can be reverted from history like any other [P].
  - **The selector and the lock are settings on the field** (world-model.md 3.7; logic.md 7.1). The selector
    chooses what every shared script's plain read returns: latest (the default), a gather, or a particular player.
    The lock, "never publish this field directly", makes the field desynchronized; a shared script that reads a
    locked field is refused when it is committed. [P: where they sit in the field menu]
  - The physics/logic split is agreed with @iter-bench (WS-logic). Per-player mode arrives in M2; nothing here is
    in the M1 slice.

**Field modes** (the user's rulings, 2026-11-24; file 21 v14, 2.3,
2.5, 2.7, 2.8; world-model.md 3.7; design, not built):
- **The per-player mark stays two-state:** none for a synchronized field, `⊚` for a decoupled or a desynchronized
  one. The hover glosses each mode in the user's words: "synchronized; field is the same for
  every player. decoupled: field is unique per player, but the value of any particular player can still be known
  by all players. desynchronized; field is unique per player and totally private from every other player, for
  performance / secrecy" [P: the hover's use of them, @liaison-opus].
- **A decoupled field being published carries the "fed by" label,** naming the player whose value the plain read
  returns (who set the latest value, or the selector's named player) and whether they are still present. [I] Under
  a gather it names no single player. For a synchronized field several players may write, the label says who wrote
  last.
- **One mark for every outside source** (a websocket, HTTP, engine-managed secret code): a value fed by a source the
  player manages says only that it comes from outside, never which kind. The feeder's label stays beside it.
- **A write from the inspector is a published write:** the player's signed input, subject to the field's writer
  rules (api.md 4.2). The field stays synchronized.
- **Draw diagnostics** (counters, timings and faults of draw systems, logic.md 7.3, DR12) live in a local namespace
  of the inspector and never enter shared counters.

### 4.3 Protection

- `⛨` on the hierarchy row and the header line (3.1). Non-owners see Duplicate, Export and "Wear" disabled in
  menus, each with the reason on hover: "Protected by Alice" [R: V1].

### 4.4 The purple highlight [R: 2026-11-28; design, not built]

The user's words: "also visually represent in inspector / index uis, desynced / decoupled fields & local scripts with
a purple highlight (similar color to how resonite represents driven fields, which are locally computed)", and
"desynchronized fields get a slightly darker hue of purple to distinguish them". The same rules hold in the
inspector and in the Index (the hand-held inspector).

- **Two shades.** A decoupled field's row is tinted purple; a desynchronized field's row a slightly darker purple [R]:
  the same hue, at least about 15 L* darker, so the two stay apart at low opacity on the small VR panel and read as
  one family [P]. A synchronized field has no tint. The tint sits behind the whole row (name and value) at a low
  opacity over the panel's ink, so the text keeps its contrast [P].
- **Never colour alone.** The `⊚` mark stays on both, and a desynchronized field also shows a lock, its lock setting
  (4.2) [coordinator, 2026-11-28: keep the glyph and the lock]. Seen on a small VR panel, the two shades may be hard
  to tell apart; the lock tells them apart.
- **Local scripts.** A local script's header row only (its component's header in the inspector, its group's heading in
  the Index) gets the decoupled tint and the word "local" [P: the shade]. The fields it writes are per-player through
  their own mode and are tinted on their own account; nothing is tinted twice.
- **"written by <script>" stays a text mark,** independent of the tint: the tint says whether the value may differ
  between players, the mark says what wrote it. Written by a local script, it reads "written by <script> (local)"
  [coordinator, 2026-11-28].
- **Field hooks get their own marker, not purple.** A script driving a field
  (@ticket:primordial-engine/field-hooks-a-script-that-drives-a-field-interce) doesn't make it per-player: a hooked
  synchronized field is still the same for everyone, so it isn't tinted. Here purple means "may differ between
  players", not Resonite's "driven". The hook marker is a small glyph before the name, with "driven by <script>" on
  hover [coordinator, 2026-11-28; P: the glyph].
- **Agents' changes are teal, as the bar of 4.1,** never as a row tint [R: 2026-11-28, "sure, teal is fine",
  replacing violet so it can't be mistaken for the purple]: a full-opacity bar at the row's left edge, about 3 px
  wide at panel scale, set apart from the low-opacity tint behind the row, so an agent's change on a per-player field
  shows both [P: the bar's form].
- **The shades** are picked against the panel's ink (#17283C) and the skin's gold and chalk, and checked in a frame
  the engine renders; the target is close to Resonite's by eye [P]. No exact Resonite value is claimed here.
- **Build:** when field modes (@logic-eng's U3 feed) and local scripts reach the UI. pe-render's panels then need a
  per-line mark (tint and glyph); today a panel's lines are plain text.

## 5. The history tab

- The object's changes, newest first: the `summary` words, the producer display label, the time, and whether it is
  final (a small check when final; "not final yet" in grey while `accepted`).
  A change later refused or dropped stays in the list, struck through, with the refusal's message. A **Revert** button on each line the viewer may
  revert [P; api-surface 6.4].
- An agent transaction is one line with its label, which expands to its operations.
- **Filter:** this object and its subtree / this object only; by member; agent changes only.
- The same list for the whole world is the world history card (api-surface 6.4). The inspector's tab is that list
  filtered to one object.

## 6. In VR (after the UI lab)

- The same two panes on a world-space panel the player can grab, scale and pin. The hierarchy and inspector can be
  split onto two panels [P].
- Picking is by laser from either hand; scrubbing a number is a pinch-and-drag along the field.
- The text size and contrast are the UI lab's to measure [R: file 08, A2].

## 7. What it needs from WorldApi

All of it is in api-surface.md, so the inspector needs no private path [P]:
- `world_schema` with `x-unit`, `x-sync`, `x-protected` and `x-read-only`;
- `world_query` with `child_of`, cursors and per-object versions;
- `world_apply` with `if_version`, `reparent` `keep`, `duplicate` and the protection refusals;
- `world_watch` filtered by object;
- `history_list` filtered by object, and `history_revert`;
- the frame view (S5) for live poses, and the producer display labels.

Agreed with @api-eng [V api.md 5.2, 5.4, section 13]:
1. **Paging children:** `world_query` with `child_of` and a cursor, in the children's order.
2. **A per-object watch:** a `world_watch` whose `where` names ids costs one lookup per change, cheap enough to
   keep one open for each selected object.
