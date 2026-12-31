# pe-app: the application (WS-app)

Owner: @engine-architect. Draft 7, 2026-11-17: joining from a cut (section 4), which replaces the M1 interim's
two-member genesis. Draft 6, 2026-11-17: the graceful quit (section 4's shutdown) and the step budget's keep-up
floor (3). Draft 5, 2026-11-13: pe-api's ports (3.1). Draft 4, 2026-11-13: what the code slices settled (the network
hook, step 2 once per frame and its pacing, the M1 interim's two-machine start, the demo's commands). Draft 3,
2026-11-11 (@design-reviewer's reviews of drafts 1 and 2; pe-render's desktop view,
@ballpit-viz).
Plan: docs/refound-plan.md 3.1 and 3.2 (threads are WS-app's to decide with WS-state, WS-render and WS-xr). Seams:
crates/pe-seams (S1-S6, RULINGS.md).

## 0. In short

- **Seven kinds of thread.** The main thread runs winit's event loop and, on the desktop, draws. The simulation
  thread owns agreement, the replica and divergence repair. The network thread owns the socket. In VR, pe-xr's XR
  thread draws the eyes. MCP handlers run on a small runtime pe-app starts. A worker runs self-tests, and an I/O
  thread writes files.
- **The simulation thread never waits** on rendering, the network or the API. It waits only for its own next frame
  or for new input, and every hand-over is a bounded queue or an atomic swap.
- **pe-app is a binary over libraries.** Each crate keeps its own loop logic; pe-app spawns threads, connects their
  queues, and orders startup and shutdown. The loop that joins S2 and S3 is pe-replica's `drive`, so the harness runs
  the same code (section 3).

## 1. Threads

| Thread | Runs | Owns | Spawned with |
|---|---|---|---|
| Main | winit's event loop; on the desktop, pe-render's `DesktopView`: pe-app forwards every window event to its `window_event` (true means close) and calls its `about_to_wait`, which sets winit's control flow and requests a redraw only when it will draw; `RedrawRequested` draws one frame (pacing, the desktop hand, the `Presenter`, effects, the present) | the window, the desktop GPU context, the desktop hand | the process |
| Simulation | the tick of section 3 | pe-agree's `Agreement`, pe-replica's `Replica` (with pe-world and pe-logic inside), pe-diverge's state | a stack of pe-logic's `Settings::thread_stack()` (`max_wasm_stack` + 2 MiB; logic.md 5.1), because it runs wasm guests. The floating-point guard holds at every guest entry (N11) |
| Network | pe-net's `Core` over the socket (transport.md 7) | the socket, QUIC, the lanes, the rate budget, the clock | pe-net's runner |
| XR (VR mode) | pe-xr's frame loop (xr.md 7.1); it is the render thread in VR | the OpenXR session, the XR GPU context, the hand ring | pe-xr's runner |
| MCP | pe-mcp's transports on a tokio runtime of 2 workers; handlers call WorldApi through `spawn_blocking` (WS-api O9) | the token store (pe-app's, O9) | pe-app |
| Worker | the physics self-test, when pe-diverge asks for one (M1); from M2 also background re-simulation and merges on a second replica copy | its own scratch physics world | the simulation thread's stack, because from M2 it runs guests |
| I/O | writing fault bundles (M1) and saves (M5) | the data directory | pe-app |
| World sound | `pe-world-sound`: one generator or file player per sounding object of the newest view that can be heard from where the listener is (world-model.md 3.2 `Sound`, `Playback`; a bed to where it ends, a spatial sound to where it is at -60 dB, 1,000 times its radius at gain 1; `worldsound::heard_to`). A sound beyond that isn't rendered. One that comes into hearing starts then: a file at the place its `Playback` gives, a generated one anywhere in it. With regions, a sound goes out towards the edge of the world that is there, as a light does (render.md 6, `Edge`; `Tap::edge`). Rendered about 85 ms ahead into a ring the audio callback mixes (docs/steam-audio-trial.md, "World sound"). Only where Steam Audio runs: no Steam Audio, no world sound | the generators and the decoders | pe-app, for the whole run |
| Pictures | `pe-faces`: decodes the pictures the renderer asks for and draws files' cards (4.7; render.md 6, "Faces"), from the present world's blobs | the images | pe-app, one per presenter |

- **One code path for the event loop.** winit's loop must run on the main thread on some platforms (render.md 3);
  pe-app runs it there on every platform, so there is one order of events to test.
- **The event loop never spins** (@shader-reviewer's L1 on pe-render part 2a).
  `DesktopView::about_to_wait` holds the rule for pe-app and pe-render's own demo loop alike: `Poll` while there is a
  frame to draw, since each drawn frame blocks in Fifo's present; `Wait` while the window is minimized or occluded,
  until the event that ends it; `WaitUntil` one period ahead before the first frame view and after a failed acquire,
  since the simulation's publish does not wake winit. pe-app leaves the view's `run_for` unset.
- **In VR mode** the main thread only pumps window events and input. The XR thread draws the eyes and, as a setting,
  the desktop mirror (render.md 10).
- **Nothing slow runs on the simulation thread.** A self-test that takes more than a frame runs on the worker, and its
  verdict feeds a later vote; file writes go to the I/O thread through a bounded queue.

## 2. Shared values and queues

| Value | From | To | How |
|---|---|---|---|
| The frame view (S5) | simulation | main or XR thread | pe-render's `FrameSlot`: one atomic swap of an `Arc<FrameView>` |
| The world snapshot, the frame, the newest final frame, the change record | simulation | pe-api's handlers | pe-api's snapshot port (api.md 9.1), published once per frame |
| Edits | pe-api's handlers | simulation | pe-api's bounded edit queue; full means `rate_limited` to the caller (api.md 9.2) |
| Hand samples | desktop hand (main thread) or pe-xr's ring | simulation | `HandFeed::hand_at(hand, host_time_of(frame))` (S5) |
| Messages in and out | network | simulation | pe-net's bounded single-producer queues of `Received` and `(peer, lane, bytes)` (transport.md 7) |
| Network events and pe-net's control end | network | simulation | each `NetEvent` (a join request, a link up or down) reaches the simulation's `NetHook` in step 1; the hook holds pe-net's `NetControl`, sends its commands (admit, refuse) and polls its lifecycle outcomes once a tick |
| The host clock | pe-app | every thread | one monotonic clock giving `HostTime` (QPC on Windows, `CLOCK_MONOTONIC` elsewhere), made once and handed to pe-render's `DesktopConfig`, pe-net's runner, pe-xr and the simulation thread, so every time is on one base |
| The session clock | network | simulation, XR, main | pe-net's clock model behind `FrameClock` (S4), read lock-free |
| Effects to play | main or XR thread | the audio sink (M1: counted and logged only), pe-xr's haptics | a bounded queue |
| Self-test requests and verdicts | simulation, worker | worker, simulation | a bounded queue each way |
| Fault bundles to write | simulation | I/O | a bounded queue |

A full outgoing queue is a local fault, counted and reported, never a stall (transport.md 7).

## 3. One simulation tick

At host time `now`, with `p = clock.frame_at(now)` (no tick before frame 0):
1. **Messages in.** Drain the network inbox, at most 1,024 messages a tick (`MAX_IN_PER_TICK`), so a flood cannot
   stall the tick. The rest wait in the network handle for the next tick: in pe-net's queue, or in the handle's own
   once `events()` has taken them (transport.md 7). So the cap bounds a tick's work, not memory; the peers' link
   budgets and QUIC's flow control bound that. Protocol and Action go to `Agreement::receive`; Repair goes to
   pe-diverge; Bulk goes to the blob transport (W7, `crate::blobs`, blobs.md), which answers and asks at the
   tick's end. A `Fault` is counted and
   traced, never fatal. Each transport event goes to the `NetHook` (`on_event`), which also runs once a tick
   (`on_tick`) for what reaches it other than as an event. The hook owns pe-net's control end: in the M1 interim
   (section 4) @shader-lang's `MemberHook` admits a known member's new connection, refuses anyone else's, and counts
   and logs pe-net's lifecycle outcomes (@design-reviewer's Low on 5ca43067).
2. **Local input, once per frame.** On the first tick at frame `p` (the shown present `p_s` while an XR session
   draws, 3.3), read both hands with `hand_at(hand, clock.host_time_of(p + 1))`: a frame's view is the state at its
   end, after the step (pe-replica's frame after `advance`), so its hands go in at that moment and the simulated
   hand is where the real one is when the view says. Take at most one edit from pe-api's edit queue (3.1), and build
   the frame's entries, stamped at `p` plus stamp-ahead's lead (3.2), never below the chain's last stamp
   (pe-world's input and edit codecs), all on the member's one chain. Each goes through `Agreement::submit`, which
   signs it. A second tick in the same frame (a wake by the inbox or the edit queue) submits nothing. So a member
   makes at most two hand entries and one edit a frame, which pe-agree's rate budget passes at any world rate
   (agreement.md 2); a longer edit queue waits a frame per edit. A grasp's edge (below) adds its hand's grab or
   releases to that frame, which the budget's half-second burst absorbs. Before encoding an edit, step 2 sets each
   `CommitScript`'s `activate_at` to the frame it stamps the entry at (`Transaction::set_activation`): pe-api leaves
   it at 0, since only this machine knows the stamp, and pe-world refuses a commit whose `activate_at` is not its
   stamp (api.md 7.1, world-model.md 7.9). While `Agreement::backlogged()` is true (after a
   stall, more of this member's own entries unacknowledged by its peers than a burst's worth; S3 v1.5), the frame
   makes no hand entries, which would be refused or void as late; edits are never held back, and
   `SimStats::hands_paced` counts the frames. Peers see none of its hand entries meanwhile, so a backlog that
   outlasts a claim's lapse may release what the member holds. A member whose every other member left unconfirmed
   (its link dropped with its signed `Leave` in hand, E not final here; section 4) isn't paced: nobody is left to
   acknowledge its entries, and it was told it can keep playing (M1 redo F2). A link that comes back ends that.

   **A player's body** (locomotion L3; world-model.md 8.2; the plan's piece L3). In a world whose preset gives
   members a body (the plane), the view's own head names this member's body (S5 v1.12's `HeadView`). Step 2 then
   reads the move feed (`MoveFeed::move_at`) first, at the same moment as the hands, and sends the frame's `Move`
   (one quantised sample: `local::move_sample`) at the hands' stamp, held `MOVE_HOLD_S` (0.1 s, and at least the
   backlog's thinning gap) so a thinned or late frame doesn't stop the body. A frame the hands thin (a stamp standing
   still, or the backlog's floor) sends no Move unless a jump was pressed since the last one sent: the heading and
   the press count are cumulative, so the next Move heals the rest. The hands then go as `BodyHand`, in the body's
   frame: their rig-frame pose less the head's offset over the floor, turned by that Move's heading (or the last sent),
   with pe-replica's `players::turned`, the turn the view's rig uses, so the hand pe-world places and the hand the
   display draws from tracking agree. A grab's pick still measures from the world pose through the view's rig. A
   throw adds the body's velocity (the view's `OWN_BODY` object's). SimStats counts `moves_sent`, `moves_refused`
   and `moves_thinned`. In a world without bodies nothing changes: no Move, and world-frame `Hand` entries.

   **Fingers** (world-model.md 8.1, "Fingers"). A tracked hand's sample carries its finger bends (`HandInput::fingers`,
   from pe-xr's joints at the display time). Each hand input carries the quantised set when it differs from the last
   one signed for that hand (`local::finger_set`, a lossless skip; the first always), nothing while it is unchanged or
   while a tracked hand's joints are missing for a frame or it has lost tracking (the set holds, as the pose does: a
   lost hand sends nothing, so others see its last pose and last set together; @coordinator-opus's ruling on
   @fable-reviewer's F1), and the empty set once when the hand becomes a controller or the desktop hand. A second tick
   at the same stamp (`thin`) signs no pose, so the next signed pose compares with the last set actually signed.

   **A hand's grasp** (world-model.md 7.2, 8.1; @coordinator-opus and its ruling on the defaults,
   after @fable-reviewer). A hand entry whose `engaged` differs from the one last sent for that hand is the grasp's
   edge; the raw sample's changes are not.
   - **A close** (false to true) also sends a `Grab` for that hand, in the same frame, so pe-world measures its reach
     after the hand entry moved the hand. It names the object pe-world's `pick_grab` picks on the replica's present
     world: of the bodies marked `grabbable`, hands excepted, those a `Grab` would claim, the nearest by the distance
     from the target just sent to its nearest bounding sphere's surface, ties to the lowest id.
     - "Would claim" is `grab()`'s own checks (`grab_check`), so the pick can't drift from the world's rule. Not held
       by another member, nothing in its subtree held by one, not under the member's own cooldown; an object the
       member's other hand holds may be picked, and the grab moves the claim.
     - Within `reach_mm` alone: the slack is left for prediction error.
     - With nothing in reach, nothing is sent. A grab another member's claim beats in the agreed order is refused
       `Held`, and is not tried again while the hand stays closed.
   - **An open** (true to false), a lost hand's release included, sends a `Release` for each object that hand holds,
     and for its last close's grab, whose claim a view may not show yet. It leaves out what the other hand last
     grabbed: pe-world's `Release` ends the member's claim whichever hand holds it, so a ball passed between hands
     stays in the hand that took it, even before the present world shows the pass (@design-reviewer's Medium on
     82644261).
   - **A throw** (the weak-throw fix; @item:primordial-engine/throws-leave-at-the-hand-s-speed-letting-go-carr;
     world-model.md 8.1): where the feed gives the hand's velocities at the tick's real present (the moment the open
     was read, since the grasp is never forecast, 3.3), the open sends a `Throw` in place of each `Release`, carrying
     the object's velocity with the hand at that moment, in the world frame: the hand's linear velocity plus its spin ×
     the offset from the hand to the object, and the spin. The offset is to the object's origin, as the view gives it:
     its centre of mass for M1's balls; an object whose centre of mass is off its origin (a compound) is measured at
     its origin until pe-app reads the centre (world-model.md 8.1 asks for it; a follow-up). The velocity is the
     hand's relative to the rig: M1's rig doesn't move, and smooth locomotion would add the rig's own velocity
     (@design-reviewer on d59b0fc3). A throw whose values aren't all finite goes as a plain `Release` (a refused throw
     would leave the claim to lapse). Each throw is logged (`throw:`) with its speed and the fastest the object moved
     with the hand over the 50 ms before (`THROW_PEAK_WINDOW`), so a window can be tuned with no format change;
     `SimStats::hands` counts them (`throws`).
   - The desktop hand and VR's take this one path. An agent's hand-less grab is not part of it.
   - **A VR recentre** (xr.md 3.2, locomotion L4a.1): pe-xr keeps the head and hands where they were and gives the
     recentre's yaw to the heading in the same frame's samples. Others see the body turn to line up under the head;
     nothing jumps.
   - The end line counts each hand's grasps (`SimStats::hands`): its edges (`closes`, `opens`), the grabs and releases
     sent, and the grabs applied and refused by reason (`Held`, `OutOfReach`, `Cooldown`, ...), as the newest view
     tells them. The tally keeps every grab of the session, as `--check-replay` keeps every cut: small at M1's scale.
     A reason's name is its `Debug` name.
3. **Agreement's time.** `Agreement::tick(now, clock)`; its outgoing messages go to the network outbox.
4. **The replica.** pe-replica's `Driver::drive(replica, agree, p + 1)` (WS-state, @vdw-physics; @harness-eng's
   DESIGN.md 3.2). `present` is exclusive, so frame `p`, whose local entries step 2 just submitted, is simulated. It
   runs `advance`, passes `final_cut()` to `finalize` each time it changes, and passes the replica's next frame
   signature due to `sign_frame` (M2 F1). Its `DriveReport` holds `advance` and `signed`. (M2 F6 step 5: the votes,
   `wants_roots` answered with `root_at_cut` and `vote`, and the vote holds went with the vote. F6's cut retirement,
   2026-12-17: the finalize step went, then `final_cut`, `finalize` and `root_at_cut` themselves; the report's
   `finalized`, `passed` and `skipped` went, and with them `SimStats::finalized` and `finals_skipped`.)
5. **Divergence.** pe-app drains S3's events and hands pe-diverge **one ordered list**: the events drained before
   `drive`, with each of the report's `finalize` results placed right after the `CutFinal` of its cut (first in the
   list if that `CutFinal` came in an earlier tick, because the cut's entries were late), then the events drained after
   `drive`. So a `CutFinal` at height h, its result, and a `RootSplit` at h + 1 reach pe-diverge in that order.
   pe-diverge returns actions, each routed in this tick:
   - Repair-lane messages: to the outbox;
   - `Revote { cut, root }`: to `Agreement::vote`, with the current self-test verdict;
   - `RunSelfTest`: run inline while it takes under a frame on M1's machines (pe-physics's self-test: 3.0 ms in
     release on the M1 PC; @engine-architect times the laptop), otherwise on the worker. The verdict is `Passed` when
     the digest equals the start-up one, else `Failed` (divergence.md 5, step 2); it is the `self_test` that later
     votes and `drive` calls carry. pe-physics takes every digest after resetting the calling thread's floating-point
     mode to the default, as the replica does before every frame, and reports a mode that wasn't
     (`SelfTestDigest::mode_reset`: counted in `self_test_mode_resets` and said on the console; @coordinator-opus), so any thread may take it. The start-up digest is taken once per process, before the hello (when
     the endpoint binds, or at pe-diverge's first step without one), and that one value is both the hello's
     `selftest` and the start-up digest (G1, `crate::diverge::startup_self_test`; @design-reviewer's Low 1 on
     d8f37aa2). A self-test that can't run gives the hello random bytes, so every join is refused at the hello;
   - `WriteBundle`: to the I/O thread's queue (`BUNDLE_QUEUE`, 8). A full queue drops the bundle and counts it
     (`bundles_dropped`), never blocks. The `pe-io` thread writes it under its name in `<identity file>.bundles`,
     beside the identity file, so two instances on one PC never write one name twice.

   pe-diverge runs in a session (`Sim::with_diverge`); a world alone has no peer to split from. Under the vote (until
   F6 step 5 removed `wants_roots`), before `drive` pe-app kept the cuts `wants_roots` named, by `CutRef`, until a
   cut past them is final: a `RootSplit` names only the `CutRef`, and pe-diverge replays to the whole cut. A `RootSplit` for a cut it never kept is counted
   (`splits_unknown`) and logged.

   Its repairs run through S2 v1 (`replay_to`, `import_at_cut`, then `finalize` again; RULINGS.md "S2 v1"), within
   the replica's budget (below). (F6's cut retirement, 2026-12-17: those three went; a signed image is imported through
   `import_signed` or made a re-run's base, divergence.md 4.2 and 4.5c.)
6. **Publish.** `FrameSlot::publish(replica.view())`, the snapshot port and the change record (3.1), and the
   effects queue. Before the slot, an object one of this member's own `Release`s let go of (an applied record of a
   `Release` step 2 sent, in this or an earlier publication) is marked `ViewFlags::RELEASED_LOCAL` in a copy of the
   view, so the display hands it off instead of correcting it (render.md 8, D4). The mark stays until a final frame
   passes the release's stamp, or 2 s, so a view the display loses in a gap doesn't lose it (@design-reviewer's L1 on
   bb23fc58); an object held by this member again goes unmarked. Only pe-app knows which entries are its `Release`s,
   and the view's records don't name the object.
7. **Wait** until `clock.host_time_of(p + 1)`, or until the inbox or the edit queue wakes the thread, whichever is
   first. Before frame 0 the wait is at least one frame period, since `host_time_of` means nothing while the clock
   converges; the network thread wakes the simulation thread when it converges.

**Coalesced pose rollbacks** (`pe_app::coalesce`; @item:primordial-engine/friend-test-re-simulation-load-under-constant-co,
@coordinator-opus with @astra-deliberator's and @fable-reviewer's conditions). [V, the friend test's 18:01Z
VR-to-VR run] The other player's hand poses reached each machine about a frame behind its present, while B had each
replica four frames ahead of it. So 56 times a second a pose rolled the replica back 5-9 frames, and re-simulation ran at
5.6 times real time on both machines. Agreement's change report is now held while every entry in the span to re-step
is a pose that changes no grip (engaged flag), no jump and no walk's start or stop. Held changes are let go together, from the earliest frame
held, at the last tick within 100 ms of host time from the first held one (the next tick is expected a tick's gap
later; v0.1.1, @ticket:primordial-engine/v0-1-1-batch-the-other-player-s-late-hand-poses-o: the earlier window of three
ticks, ~22 ms, left the 11-28 live test's host re-simulating 82 % of its stepping at ~36 rollbacks a second). So the
other player's hand pushes land at most 100 ms later on this machine. Anything else rolls back at once, with whatever
is held: an edit (this member's own included), a grab, release, throw, push or hand mode, a grip or jump edge, a
`Move` whose stick comes to rest or leaves it (a walk's start or stop), `Move`s that would misplace the body more than
3 cm (mark (b), below), a pose with none before it within 8 frames, and this member's own close or open in the tick. Only re-simulation waits:
frames stepped for the first time have every entry, and a vote or finalize re-steps the cut's exact entries from a
keyframe wherever the live history differs, so batching changes no root and machines may batch differently. A held
frame below the final cut's is let go at the cut's frame, where finalize rebased the live history, never below the
replica's floor.
While held, the late poses are previewed on the live state (pe-replica's `preview_late_poses` and
`preview_late_moves`): a late `Hand` or `BodyHand` pose is written where stepping it at its stamp would have left its
hand, and a late `Move`, before the advance's steps, as the body's row a step at its stamp would have left, which the
ordinary mover then carries. So the other player's hands and body move on their newest inputs instead of coasting on
the last stepped ones and snapping back at the release (@ticket:primordial-engine/pe-app-drain-strike-test-fails-on-a-loaded-machi,
@ticket:primordial-engine/coalescer-a-late-move-holds-the-other-player-s-b). From the preview's first frame no live
root, keyframe or transfer is a cut's, as under the author's own predicted code (C4): a vote or finalize there
re-steps. A preview can't take back the frames the body already walked between a move's stamp and its arrival, so a
stop previewed would brake late and snap back at the release; hence a walk's start or stop rolls back at once. The
mark is the stick's rest, not its size or direction, so no threshold decides it: a ramp releases once, at its first
sample off rest, and steering never does [V, release, 1 ms frames: B's drawn body speed held against rolled back at
once, walking and stopping 5.0 and 5.0 against 5.0 and 5.0 (13.0 after the stop before the preview); a curve 5.185
against 5.044; room-scale 1.0 and sway 0.094, equal; at a sixth of the rollbacks].
A change of direction keeps the stick off rest, so it is held and previewed too, and the body walks on the older
direction until the release. Mark (b) bounds that: the held `Move`s' commanded velocity changes in world axes (heading
and stick yaw included) times how many frames late each came, summed since the last release and each counted once, may
misplace the body by at most 3 cm; past that the change goes at once [V, release, link 100 ms: a sidestep or a quarter
turn at full stick left the body 56 cm out held, 0 with the mark; a smooth curve within 2.9 cm at 65 rollbacks against
353 rolled back at once].
`PE_COALESCE_MS=<ms>` sets the window (0 turns it off; `PE_COALESCE_TICKS=1`, the friend kit's older switch, still
turns it off); `SimStats::coalesce` counts what it did. The budget's keep-up floor covers the window: it takes the
largest need of the calls whose present lies within the window's frames (rounded up, plus one) of the newest, each
plus the frames the present advanced since its tick. A tick's need is a frame or two and then, at the release, the whole held
span, so the last call's need alone left the release tick short of the present
(`late_entries_on_every_frame_no_longer_hold_a_two_member_view`, 135 of 180 ticks at the present). *Residual*
(@design-reviewer's L2 on daf1e85f): a throw's spin term takes the object's offset from the previous view, which with
poses held can be up to the window (100 ms) staler than without; a throw whose spin looks wrong in a test points here.

**Replay costs** (the re-solve cost recommendation's E1, for the 11-27 friend test; @coordinator-opus).
pe-app arms a probe (`pe_replica::costs`) before it opens a replica, unless `PE_REPLAY_COSTS=0`, and the end line's
`replay_costs` shows what its replays cost. A replay is one rewind for a changed frame, with the re-steps until the
replica is back where it was. Each figure has a total and a per-replay p50/p95:
(1) the time taking the root in replayed grid frames, and the time of roots that were later taken again at the same
frame;
(2) the bookkeeping that visits every body: the awake set before and after the physics step, the write-back, and the
grab joints' keys;
(3) the frames re-stepped below the changed frame, from the restored keyframe;
(4) the replays in which the physics read nothing new. That is a digest of what each step's physics reads (hand
bodies, claims, mover inputs, entry effects) that matched the replaced history's at every re-stepped frame, for
example an open hand with no body or a head's turn. It is measured only with `PE_REPLAY_COSTS=all`, which tests and
timing tools set: writing down all that the physics reads took 2 to 8 % of a rollback's time in the crowd test of
2026-12-22. By default `replays_compared` is 0, and the times above stay: a few dozen clock readings a step.
These are this machine's own clock readings and counts, never in a root, a vote or a view. Without a probe the replica
times nothing.

**Bounded work per tick.** A deep rollback, or a repair's replay of up to `W_fg` (2 s, 120-240 frames), done in one tick
would stall the simulation for hundreds of milliseconds, and with it agreement's votes and messages for every other
member. So the replica re-simulates at most a budget of frames per call, expressed as simulated time (a local setting,
deterministic for the harness; pe-app may adjust it from the measured step cost), and resumes on the next call. While it
is behind, its frame view is the newest frame it completed (S2 v1.10; F3's S5, "the fastest machine sets the pace"), one
view per tick, and a re-simulation publishes none until it is back at that frame. Between views the display keeps
drawing, and extrapolating within its cap, the last one, while agreement keeps ticking and voting. The budget is never
below two frames of simulated time at the world's rate, because real time adds a frame per tick and a budget of one
frame never catches up (S2's floor; @design-reviewer's Low on 549f4ca4). Nor is it below what reaching the present asks
of the call, as the last call measured it (the keep-up floor; @coordinator-opus, which replaced's advance plus one): the frames the frame clock's present advanced since the previous tick plus what the
last call left short, plus one, and at least the whole of what the last call needed, rollback included (S2's `frame()`
is the re-simulation frontier, so what a call leaves short counts what is left of a re-simulation).
- **The advance** covers ticks dearer than a frame period. A tick also takes messages in, signs the hand inputs and
  runs agreement, and when that alone outlasts a frame period, ticks run back to back and real time gains several
  frames on each: sized from stepping alone, the budget then let a replica fall further behind every tick though its
  frames were five times cheaper than real time (a debug build under load: 120 ms a tick besides 2.8 ms a frame).
- **The last call's need** covers late entries. A member whose entries arrive `L` frames late on every frame (its
  hands move, its link is slow) rolls the replica back about `L` frames on every tick. With only the advance plus
  one, a budget under `L + 1` never reached the present again: a 300 ms link kept a receiver behind for a whole
  30 s run, in the 200-ball pit at about 1 ms a frame, where the share fits 8 (@engine-architect's measurement,
  <notes>). Its view froze then, since views came only at the present before S5.

So a replica whose frames are cheaper than a period gains at least a frame on real time every tick, whatever the
rest costs, and one re-stepping late entries reaches the present on every tick that the work fits. The keep-up floor
is capped at 100 ms of stepping at the measured cost of a frame, and at `Budget::MAX` (4 s), so a machine that steps
slower than real time, one back from a long stall, or one re-stepping more than that every tick, holds and reports
it rather than making each tick longer than the last, and a 10 s stall never becomes one 600-frame tick that sends
no votes or timeouts. A tick that re-steps a lot runs long on the simulation thread, never the render thread, which
keeps drawing the last view. Above both floors pe-app raises
the budget from the measured step cost. Each hold is counted, with its length; the objects that jump when the view resumes are blended and, above
`E_cue`, cued if the rollback went deeper than 0.5 s
(render.md 8, D2-D3). A replay or an import that does not fit in one
call returns "pending" and is called again on a later tick. The budget is part of S2 (`Advance::caught_up`,
`RootError::Pending`, `ImportError::Pending`). M2's second copy then keeps the old prediction moving during a deep
replay instead of holding the view.

The harness's node driver runs steps 1 to 5 with its own network and clock, through the same `drive`, so the loop
that ships is the loop the properties check.

### 3.1 pe-api's ports

pe-api reaches the world through ports that pe-app implements (api.md 3, 9). The simulation thread feeds them, and
the MCP thread's handlers read them (@coordinator-opus).
- **The snapshot port** (pe-api's `WorldSource`, pe-app's `ApiWorld`):
  - `latest()` and `at(f)`: each tick that publishes a new view also takes `Replica::world_snapshot()` (S2 v1.7;
    pe-world's `Arc<WorldSnapshot>`, downcast) and keeps it by frame, for the last 2 s (api.md 9.1's retention).
    A snapshot at frame f is the state before f is stepped. The kept snapshots above each advance's
    `rolled_back_to`, the frame of the state the replica restored, are dropped, and all of them once the live world
    is replaced by another player's image (a join, or a slow player's jump). Where a world goes on without what it lacks
    (`Replica::start_over`), those above the frame it goes on from go. So none belongs to a timeline the replica
    replaced (D2; @api-eng's requirement on v1.8; @design-reviewer's Low 1).
    `latest()` is the newest; `at(f)` the one kept at `f`, if any.
  - `final_()`: `Replica::agreed_snapshot()` (S2 v1.7), the world at Cv, the newest final cut this replica matched:
    exactly that cut's entries, never a prediction, and left alone by rollbacks, replays and imports. So it never
    lags the final frame and survives a stall or a repair. Before the first agreed cut it is the frame-0 snapshot
    taken at startup, final by genesis (@coordinator-opus, replacing D2 for `final_()`; @api-eng's M2).
    In the M1 interim B builds frame 0 from the genesis record, so that holds on both machines; a joiner that
    imports at a cut (after model v1) answers with the imported state until its first agreed finalize. pe-api's
    statuses wait for Cv as well (api.md 9.1, 5.3.2), so a change it reports final is in `final_()`'s state, though
    agreement's final cut, which `confirm_cut` follows, may be ahead of Cv for a moment.
- **The change record:** with each new view, `ChangeLog::publish(changes, final_frame, health)` from the view. When
  agreement's final cut moves (S3's `EntrySource::final_cut`, never the `CutFinal` event, whose voids may come a
  tick or more later), one `ChangeLog::confirm_cut(cut, voided)`, with the entries of every `Voided` event drained
  since the last one, so an entry a cut includes and voids is never shown final. It relies on S3's ordering: a cut's
  `Voided` events are queued no later than the call in which `final_cut` first reports the cut (pe-agree queues them
  and then moves `final_cut`, in one call [V node.rs]; @design-reviewer's Medium on draft 5). (Since F6 `confirm_cut`
  follows the settled frame h [V sim.rs]; `final_cut` went in F6's cut retirement, 2026-12-17.)
- **The edit port:** step 2 takes at most one `Submission` a frame from pe-api's `EditQueue`, makes an `Edit` entry
  on the member's chain from its transaction (pe-world's codec) and submits it, first in the frame, before the hand
  entries, so that a dry run made while the queue was empty names the seq the edit then gets (@api-eng's L1). It
  settles the ticket: `Receipt::Submitted { change, frame, chain, seq }`, or `Receipt::Refused` with agreement's
  reason. Edits are never paced. The queue's wake wakes the simulation thread (step 7).
- **What else `ApiWorld` answers:**
  - `draft_for`: the member's chain id and next seq, as step 2 last left them.
  - `edit(entry)`: an index of the edit entries the views' change records name, each decoded once and kept, oldest
    dropped first, up to 10,000 entries (`changes::CAPACITY`) and 64 MiB of payloads [I]. `history`,
    `revert` and `watch` read it; past either cap, history describes an older change without its contents (@api-eng's M1, @design-reviewer's Low 2).
  - `put_blobs`: into the machine's blob store, which every world and snapshot on the machine shares.
  - `member_name`: the name a player goes by, as the pages show it (crate::player_name), else a short form of the key.
  - `head_of`: none in M1, which has no head object, so `"me"` is refused by name. That also leaves the rule that
    agents don't move their user (api.md 10.6) with nothing to protect: re-check it when heads arrive (@api-eng's
    L3).
  - `session()`: the line; this machine's member and those whose links step 1 reports up, each once (@api-eng's
    L2); the link; the last advance's `caught_up`; the world's rate; and `agents_move_user` (off).
- **The MCP thread:** pe-mcp's `host::start` over `Api::new(ApiWorld, queue, log)` as an `Arc<dyn WorldApi>`, on a
  tokio runtime of 2 workers, with the pipe or loopback HTTP transport or both, and optionally the agent's command
  line (`--mcp-pipe`, `--mcp-http`, `--agent`). The token store is the one `host::start` makes; its tokens are
  revoked when the agent exits or pe-app stops. The world's history names the agent (its producer's harness) by
  `--agent-name`, given before `--agent`, or else by the command's first word, so an agent started through
  `cmd /c start` needs the name.
- **An edit's blobs on another machine** (W7, blobs.md): those that travel in the entry (names, carried meshes and
  hulls, script archives) are stored when it is applied. The rest (a display blob over 256 B) are fetched: after
  each publication, `crate::blobs::BlobLoop` notes the references its applied edits write, with the author as the
  member to ask first, and every reference of the state at the first view and after an import. What the store
  lacks it asks for on the Bulk lane. `Sim::blobs_missing` is the hold-until-held seam (blobs.md 5).

### 3.2 The world's input delay (v0.1.2), and the retired stamp-ahead

**The rule now** (the user's rulings of 2026-11-29: a fixed delay, the same on every action, at most 5 frames,
set per world; @coordinator-opus's option 3, 2026-11-30):
- **The input delay** is a setting of the world, in whole frames, 0 by default and at most 5
  (`genesis::MAX_INPUT_DELAY_FRAMES`). The opener chooses it (`--input-delay`), the genesis record carries it (format
  3), and every member runs the record's. Step 2 stamps every own entry at `max(p + delay, the chain's last stamp)`,
  the same on every action. No lateness report moves it (`StampLead::pinned`).
- **Lateness falls on the others,** by design. A member's entries that reach the others late are re-simulated there
  at their stamps, and show as jumps, not as this member's input lag.
- **The cuts stay back once a spike's first late entry arrives.** pe-agree's adaptive cut lag takes the larger of the
  95th percentile and the largest lateness of the last 3 s (agreement.md 3), so the rest of the spike's entries arrive
  above the cuts' frames. Entries already in flight when a spike starts aren't covered by any lag; at two players the
  abstention rule holds the cuts for them. The cut lag covers spikes up to about 0.3 s. A longer gap counts as an
  outage, whose backlog the outage rule covers instead.
- **Links slower than the cut lag's 1 s cap:** with no lead, a member's entries can arrive later than any cut waits,
  so they void or finality stalls. The user tolerates this for v0.1.2. v0.1.3's re-run at the stamp removes it. On M2
  (F6) nothing is voided as late, and with no lead the others' late entries go to the background re-run rather than
  roll their live line back (measured [V] on the fixed 1.2 s link: no late voids, the deepest live rollback 0 against
  11 with the lead, the view at the present on 0.933 of ticks against 1.000), so the control that showed it was
  retired.
- **Measured** [V, release build, two members in-process on the desktop, the pit awake, 2026-11-30; diverge-eng's
  trial]. At delay 0 there were 0 late voids on a 120 ms link, on a 120 to 300 ms step and on a 50 to 200 ms step.
  The others re-step 0.47-0.50 s a second at 120 ms (0.36 under the old 0.1 s target) and 0.79-0.89 s at 300 ms. A
  slower machine re-steps proportionally more [I]. On a slow link, the joiner's side is the one to watch.

The rest of this section describes the controller that rule replaced. Its code stays until v0.1.3 removes it.

A member whose entries reach the others later than the target stamps its own entries ahead of its present. They
then arrive above the cuts' frames, are never void as late, and cost the receivers little re-stepping (agreement.md
3; @coordinator-opus, after @fable-reviewer;
@item:primordial-engine/pe-app-stamps-a-slow-member-s-entries-ahead-by-i).
- **The stamp.** Step 2 stamps the frame's entries (the hands, the edit and the build worker's machine entries) at
  `max(p + lead, the chain's last stamp)`. So a shrinking lead never steps a stamp down, which pe-agree would refuse
  (`SubmitError::BelowOwnStamp`). An edit's code commits carry that stamp as their `activate_at` (step 2), or
  pe-world would refuse them. A hand's pose is the one sampled at `p`'s host time (up to a frame earlier while the
  lead sheds: the pose clock, below), so only this member's influence lags by the lead. pe-xr draws the member's own hands at the tracked pose, never the simulated one.
- **One signal, two controllers.** Each other member reports, in its votes and timeouts, the p95 lateness of this
  member's entries at their first arrival, relayed or direct (S3 v1.8 `own_lateness`, @world-chunks):
  - signed, negative when they arrive before their stamps, so a lead that is too large shows;
  - with the seq of the entry at the percentile, so the correction is exact: `delay = report + lead at seq`
    (`StampLead::lead_at`).

  The receivers' adaptive cut lag absorbs the delay first, up to the target, and the lead takes only the excess:
  `lead = delay - target + margin`, at least 0. On recovery the lead drains first, so the receivers' lag stays near
  the target until the lead is gone.
- **The target** is a setting, at most the lag's cap, and 0.1 s by default. Measured [V], in the
  200-ball pit on a 1.2 s link (<notes>):
  - with the target at the cap, a receiver re-steps about 57 frames for every entry against a budget of about 10,
    and its view was published on 583 of 1,800 ticks;
  - with the target at the floor, it re-steps nothing and its view equals the slow member's.

  At 0.1 s the receivers see a slow member's entries about 3 frames late, the cost of an ordinary link. A slower
  member pays its excess as its own input lag, as the user's thin-link rulings put it. LAN and Tailscale links, as in M1's first two-machine run, get no lead.
- **The largest report, clamped.** The lead follows the largest corrected report over the members, so the slowest
  receiver decides. It is clamped at `max_lead`, 3 s by default (a local setting), so a faulty member's inflated
  report can hold this member's input back by at most that. Past the clamp, this member's hand entries void as late
  at the members it is slowest to reach, and its edits go to pe-api's re-send backstop and its held batch (api.md
  9.4): the stated limit.
- **Lead changes** (@coordinator-opus, after @fable-reviewer, on @design-reviewer's
  Medium on a6b1035a):
  - The lead follows the largest lead the reports called for over about the last 3 s, as a jitter buffer follows the
    worst recent delay, so one spike doesn't cause cycles of rising and draining.
  - A rise takes effect at once.
  - A fall sheds one frame at a time, at one of two rates decided every frame:
    - while both hands are slow, one frame every `second / surplus` frames, clamped to 2..=30. A 3 s surplus drains
      in about 8 s, starting at half speed;
    - while either hand moves, at most one frame in 11, so the others see the hand at most 1.1 times its tracking
      speed and a strike lands at most about 10% harder. A 3 s lead then drains in about 34 s.

    There is no hold and no backstop. Under the old rate (one frame each half second) a 3 s drain took 90 s.
  - **The speed test** (`stamp::Motion`). A hand's speed is its fastest point's: the pose's linear speed plus its
    angular speed times the hand collider's radius (0.09 m), so a wrist flick counts. With hysteresis, a moving hand
    becomes slow below 0.25 m/s and a slow one moving above 0.35 m/s. A tracking jump counts as moving: the first pose
    after the hand was away, or one whose `discontinuity` changed. A hand the feed doesn't track sends no pose, so a
    shed can't speed it up: it counts as slow, as does a hand never seen (a desktop feed with one hand). pe-replica
    coasts a lost hand in world frames, which the stamps don't touch.
  - While it sheds, a frame's stamp can stand still. Its poses would only replace the last frame's at that stamp, so
    step 2 doesn't send them (`SimStats::poses_thinned`); a grasp that changed (a grab or a release) and an edit
    still go out, at the stamp.
  - **The pose clock** (`StampLead::pose_time`). Sampled at the present, the stamp after a shed would carry a pose two
    tracking frames on: one stamp in 11 at twice the speed. So each stamp advances the moment the poses are sampled at
    by at most `every / (every - 1)` frames (1.1 while a hand moves, 2 otherwise), never past the present. That
    spreads the frame a shed takes out over the stamps up to the next shed, and the poses trail the tracking by at
    most a frame while the lead drains. A frame whose stamp stood still keeps the last frame's moment, so a grasp it
    sends goes at the last pose.
  - The others see this member's hand move faster while the lead drains, never pause: at most 1.1 times its tracking
    speed while a hand moves, up to twice while both are slow (@fable-reviewer's reading, measured in section 7).
  - `SimStats::largest_lead`, `longest_drain` and `moving_frames` record the run's largest lead, its longest drain
    and the frames the speed test found a hand moving.
- **Entries in a receiver's future.** On a link fast one way and slow the other, or at a third member it reaches
  quickly, an entry stamped ahead arrives before its stamp. Receivers hold it without refusing it. pe-agree bounds
  a cut's frame by the voters' present plus the tolerance (`Reject::FrameInFuture`), never an entry's stamp [V,
  cuts.rs]. What bounds such entries is the per-author pending cap: at most `pending_s` (40 s since the friend test's
  stopgap, agreement.md 3) of the author's rate budget held beyond the final cut. That's 10,200 entries at 60 Hz,
  about 57 s of two hands and an edit every frame. An entry stamped ahead is pending for about the lead, plus the
  target, plus a vote's latency, so a `max_lead` of 3 s fits with ample room (the old four seconds, 5.7 s, left room
  for a vote of up to a second or so).
- **Attestations** go out at the stamp too, so a slow member's attestation counts later by up to its lead. `F`
  moves later by at most the lead, and the deadline `D` is at least 44 s after `c` (twice `T_module`, logic.md
  6.2a), far beyond `max_lead`.
- **Receivers re-step up to the target's worth every tick,** so they rely on the keep-up floor's last-call need
  (section 3) to keep their views at the present.

**A new chain after a long gap** (M3 A8, 1c-2). A member that heard no other for 10 s or more, and then hears one, closes
its chain and writes on another from the next tick (`Sim::go_on_after_a_gap`; agreement.md 2), so the others act on what it
does now at once, while the rest is still on its way. The lead in force carries over; its record of which entry got which
lead starts again, since reports name entries by seq. The chain changes just before the draft for pe-api's dry runs is
published, so a dry run never names a seq on a chain that is closed by the next tick. At two players both do it, each having
heard no one. A member's silence counts from when it was last admitted or let back in
by a `Return` (section 4), whose image has all that went before, so neither closes a chain when only two play. A gap
between two groups of players changes nothing yet. [V, sim.rs `after_a_long_gap_what_each_does_reaches_the_other_at_once`,
`a_player_that_leaves_right_after_a_long_gap_loses_nothing_of_it`, `a_rejoin_closes_no_chain_of_the_player_who_stayed`.]

**Joining while the others merge** (M3 A8, 1c-4; divergence.md 4.5d). A few times a second each member looks at what its live
world lacks (`Sim::report_merges`), and tells the others while that is a merge. A joiner whose world started above the
absent player's work waits for it (`Sim::take_merged`) and takes a finished member's world in one piece; it plays
meanwhile. A silent member that still counts as present and vouches for a kick a report named can keep it from signing for
long: that member is never dropped automatically.

### 3.3 The shown present (B): the simulation at the moment the headset shows

**Optional, on by default** (the user, 2026-12-21 20:56Z: "also enable the vr sim-ahead by defsult"; it was off by
default from 2026-12-09 12:52Z as the user's trial: "lets make it optional and turn it off for now, i want to
see if the delay is a problem for gameplay";
@ticket:primordial-engine/vr-simulate-ahead-shown-present-becomes-an-optio).
- **The switch** (`crate::shown::simulate_ahead`) is local: the dash's Debug views page (Settings; "Simulate ahead (VR)"), the
  console's `ahead on|off` and `--simulate-ahead on|off` set it. It is not in the genesis record or the consensus hash,
  so members may differ (mixed leads already agree, `mixed_display_leads_agree_on_the_race_and_the_world`).
- **Off:** the VR sink draws by Present at two simulation frames (render.md 7) and records no lead, so the shown
  present is the present, as on the desktop: stamps, hand samples and the replica's target are at the present.
  - **What the player sees:** the head, the own hands and what they hold are drawn at the runtime's predicted display
    time (held objects stay late-latched to the hand, render.md 8, D4). Everything else, loose objects, other
    players and what the hands push, is drawn at the engine's present, about one display lead behind [I: 20-50 ms on
    a PC headset, up to about 100 ms streamed]. A ball let go passes from the hand's time to the world's, the gap
    "Why" below describes. That is the delay the user wants to judge.
  - The session's display delay applies only under Shown, so it changes nothing while off.
- **On:** B, as below.
- **Switching** takes effect at the next drawn frame. Going off forgets the recorded leads
  (`DisplayLead::clear`), so the shown present is back at the present at once; it never steps back, so own stamps
  stay where they were until the present passes them. `--drawn-time` fixes the rule, and then the switch changes
  nothing.

The user's rulings (2026-11-19: "B" "no, just do B. thats how every other game manages
it, that asymmetry is fine" for the delay, one per session;
@item:primordial-engine/vr-run-the-local-simulation-at-the-moment-the-he). They supersede render.md 7's 2026-11-17
ruling for drawing the world.
- **Why.** Under Present the world was drawn at the engine's present and the head, hands and held objects at photon
  time, 46 ms ahead. A ball let go jumped back by that lead × its speed (render.md 8, D4).
- **The display lead** (`crate::shown::DisplayLead`): the VR sink records each drawn frame's lead under Shown (the
  runtime's predicted display time minus now). The simulation thread reads the newest display time recorded in the
  last 2 s, capped at now + the leads' 95th percentile over those 2 s + a 72 Hz display period, and at now + 150 ms
  whatever the leads (`DisplayLead::newest`, `MAX_LEAD_NS`; the percentile alone misses a resume's first outlier), so one outlier (a display time 200 ms out after a stall or a resume) doesn't push the
  shown present, which never steps back, and own stamps with it, that far ahead. With no frame for 2 s (no XR
  session, the headset off) it has none.
- **The shown present** (the user's direction of 2026-11-27, "remove the lookahead while finding a separate way of
  avoiding rollbacks in solo play"; @item:primordial-engine/remove-the-hand-pose-lookahead-and-avoid-solo-ro): the
  last frame that ends by the newest recorded display time less the session's delay,
  `p_s = clock.frame_at(newest − delay) − 1` (`DisplayLead::newest`, `shown::shown_target`), never below `p` and
  never below the last `p_s`; `p` itself with no display time for 2 s. The newest display time is the newest hand
  sample's (pe-xr locates the hands for a frame before it is drawn), so every hand the simulation reads lies inside
  pe-xr's ring, interpolated: no pose of this member's is a forecast of ours, only the runtime's own (xr.md 6.2). Until
  2026-11-27 it ran one simulation period and 5 ms further, reading up to about 40 ms past the newest sample, which
  pe-xr extrapolated: every quick stop then overshot by that time × the speed. The display now draws up to about a
  simulation period and a display period past the newest view, extrapolating there (render.md 7, Shown).
- **No own entry goes into a frame already stepped:** a stamp is at least the replica's next frame. The shown present
  can hold for a tick (the present moves on as the lead shrinks by a frame); hand entries then wait for a new one
  (`fresh`), and an edit, a `Leave` or an `Admit` goes in at the next frame. Before this, such an edit was a solo
  rollback with no other member's input (the 11-27 host's nine, each a spawn).
- **What moves to `p_s`:** step 2 (the hands at the end of `p_s`, stamps from `p_s` through stamp-ahead, which
  still stacks a slow link's lead on top and never steps a stamp down), and step 4 (`drive` to `p_s`). The grasp is
  never forecast: pe-xr's ring gives the pose at the predicted display time and the grip read now (xr.md 6.2), so a
  grab or a release goes in at `p_s`, the shown lead after the real closing or opening.
- **What stays on the present `p`:** agreement (`tick(now)` sets pe-agree's present, so votes, cuts, deadlines and
  lateness reports, `late = present − stamp`, are the group's [V, pe-agree node.rs:1213, 2688-2691]: a member
  running ahead inflates nobody's stamp-ahead), the links, pe-diverge, the join and the edit queue's once-a-frame.
- **The delay** is the session's, one value, in the genesis record (`display_delay_ms`, format 2, at most 1 s). The
  opener chooses it with `--display-delay <ms>`, 0 by default; a joiner runs the record's. A world alone takes the
  option. The VR presenter draws the world that long before the moment shown (`DrawnTime::Shown`).
- **Sounds and haptics** wait until the drawn time reaches their frame (render.md 8, D6).
- **The end line:** `SimStats::shown_ahead`, `largest_shown_ahead` (frames) and `ticks_shown_ahead`.
- **Measured** [V, fake clock, pe-app's tests]:
  - Solo, a perfect forecast and a 46 ms lead at 144 Hz (`solo_play_on_the_shown_present_never_corrects_or_cues`): no
    correction, no extrapolation miss and no cue; the display is past the newest view on most frames (by design), and
    the ball leaves the drawn hand 3.2 cm from it at the launch's 3.8 m/s (2.6 mm when the
    simulation ran a period ahead; 17 cm before B).
  - Solo, a hard stop at 3 m/s with pe-xr's ring fed 46 ms ahead (`solo_a_hard_stop_reads_no_forecast_hand_and_does_
    not_overshoot`): no hand read past the newest sample, no rollback, and 0.0 cm overshoot.
  - Solo, a lead falling from 46 to 5 ms with an edit every third frame
    (`solo_a_falling_display_lead_never_rolls_back`): no rollback; one on the code before.
  - The cost of never forecasting a grasp: the release goes in after the real opening, so a hand already slowing
    carries the ball on. In that test (4 m/s, opened at the peak, slowing at 25 m/s²) the release went in 40 ms after
    the real opening and the ball left at 3.83 m/s [V, re-measured 2026-11-30 at input delay 0, release build]. It was
    90 ms and 2.61 m/s on 11-19, under the hand-pose lookahead.
  - Mixed leads on a 20 ms one-way link (`mixed_display_leads_agree_on_the_race_and_the_world`): with one member
    ahead and one at the present, the one at the present wins a grab both close on at the same moment, and the one
    ahead rolls back 9 frames (re-simulating 1,720) while the other rolls back none; with both ahead, or neither,
    each rolls back 5 (760). Both machines agree every time.

## 4. Startup and shutdown

**Startup**, in this order:
1. **Configuration.** The local settings file (TOML): the member key's path, the data directory, desktop or VR,
   whether MCP is on and its transports, the network ports. The world to open, or an invite to join. World settings
   (the seed, the simulation rate as a `SimRate`, the cut cadence as a duration, and the rest) live in the world, not
   here, so two members never open one world with different settings; a joiner takes them with the world's state.
2. **The member key** (pe-net-crypto's identity), derived from this machine's identity seed. In M1 the seed is the
   file `identity.seed` in the per-user data folder, made from the OS's randomness on first use:
   `%LOCALAPPDATA%\Primordial Engine` on Windows (per machine, never the roaming profile, which could carry one
   identity to two machines), `~/Library/Application Support/Primordial Engine` on macOS, and elsewhere
   `$XDG_DATA_HOME/primordial-engine`, else `~/.local/share/primordial-engine`. It is never the working directory,
   where a checkout could commit it. `--identity <path>` names another file.
   One player is one running game: the process holds a lock beside the file (`<name>.lock`, the OS's, gone with the
   process), and a second game on it waits up to 10 s for one that is closing, then stops: "Primordial Engine is
   already running here as this player. Close that game first." (M3 A8, 1i: two would break each other's promises.)
3. **GPU contexts, one at a time, on the main thread:** the XR context first in VR mode, then the window's.
   Creating contexts concurrently crashed D3D12 and WARP in 6 of 15 runs (render.md 4; @ballpit-viz); pe-render's
   creation lock covers its own calls, and pe-app never creates two from different threads.
4. **The network thread.** Open or dial the invite; on admission the welcome carries the session's epoch and rate,
   and a joiner's clock converges before its replica starts (transport.md 5.4).
5. **The replica:** a new world from the origin or a preset, an opened save (M5), or for a joiner the whole state at
   the cut E that admitted it: fetched from the inviter as pe-diverge's rung 2 fetches it from empty, on the Repair
   lane, imported (`import_at_cut`; `import_signed` at a signed frame since F6's cut retirement, 2026-12-17) into an
   empty replica, then simulated on to the present ("Joining from a cut",
   below).
6. **The simulation thread**, then the XR thread (VR) or the main thread's drawing (desktop), then the MCP transports.
   **Headless** (`--headless`, for tests and machines without a display; @coordinator-opus) makes no
   GPU context, window or XR thread: the main thread waits in 100 ms slices until `--seconds` passes or the console
   asks to quit, then runs the quit itself, as in VR. No hands move, since the desktop hand has no window to feed it.
   Nothing draws, so there is no capture queue: view_capture answers `capture_unavailable` at once (api.md 8).
   `--vr` and `--headless` exclude each other, as do `--vr-auto` (`--vr` that doesn't wait for a missing
   runtime, below) and `--headless`.

**Joining from a cut** (draft 7; it replaces the M1 interim's two-member genesis once
@item:primordial-engine/pe-agree-join-admit-by-a-pure-governance-fold-pe lands; agreement.md 8, "In pe-agree,
`Admit`"). A opens the world alone and plays; B joins later at a reconfiguring cut E, as every later joiner will. At
n = 2 nothing becomes final in the new epoch until B votes, so a B that never starts stops A's finality for good. A
therefore writes the `Admit` only once B has shown it can start (@design-reviewer).
- **A** (`--open`) builds the genesis record for itself alone: the build, its key with its role
  (`ADMIN | EDIT | AGENT`), the world's rate, cut interval and gravity, the preset and its arguments, a fresh nonce
  from the OS, the epoch (frame 0 at A's start) and the frame-0 roots. The session's line is derived from the record.
  pe-agree's `genesis_gov` is `GovState::genesis` over every record member with its role, one table like the world's
  (@world-chunks 3c44d34d). The world's root covers the same bits, so it needs no field of its own and no place in
  the consensus hash. A prints an invite: its key and addresses, the invite's id and expiry (pe-net-crypto's
  `Invite`), and the epoch it is made in with a hash of that epoch's sorted members, which B checks E's certificate
  against (agreement.md 8). A reads B's reply code on standard input, as before. [Historical since 11-29 (4.3, "Join
  by address is the only way in"): A prints no invite and reads no reply code; the invite is made and kept inside,
  and a joiner gets it from A's status card.]
- **B** (`--join <invite>`) prints its reply code for A and dials. [Historical since 11-29: `--join` takes an address;
  B asks A for its status card (`address::resolve`), takes the invite from it and dials, with no reply code.] Its hello carries the build id, which now also
  names pe-agree's consensus hash (net.rs `build_id`; the crate's version alone doesn't change between commits). So
  equal build ids mean equal consensus settings, and a member with other settings is closed at the hello
  (`CloseCode::Build`), before any `Admit` exists.
- **The build id names the sources** (@coordinator-opus, after @fable-reviewer's view; @design-reviewer found that nothing named the rules pe-world, pe-replica and pe-physics compute by):
  - pe-app's build script (build.rs, `crate::sources`) hashes every file under `crates/`, with `Cargo.lock` and the
    root `Cargo.toml`. The hash's first 6 bytes are the id's first part: `pe-app src <hex>; scripts <hex>; core <hex>`.
  - It needs no git, is right for a dirty tree, ignores commits that change only documents, and is the same for
    debug and release builds and on every platform (`.gitattributes` checks every text file out with LF).
  - It says "same sources" only: it is not a security check, and not the compiler's or the CPU's identity.
  - pe-app's version is no longer a part, since the hashed Cargo.toml covers it, and three named parts then fit the
    hello's 64 bytes (transport.md 6.3). The console's first line prints the version, the source part, and the commit
    with whether the sources differed from it, as git told the build script (ignored files under `crates/` count,
    since the hash reads them): `pe-app 0.1.0, sources <hex> (commit <hex>, with local changes)`. A refusal at the
    hello prints both ids, so the differing part shows by its name.
  - A record that outlives the session must not keep this exact-source id: a release-compatibility rule replaces it
    before worlds are saved (M3; @item:primordial-engine/release-compatibility-replaces-the-exact-source-b).
- **A welcomes B before it admits it.** On B's hello A checks the build, the self-test, the invite's id and expiry,
  that B isn't a member, that no other join is in flight, and the world (next item). It then welcomes B at the
  transport (transport.md 6.4): the session's epoch and rate, the current epoch's members with their addresses, and
  in `agree` the genesis record. The welcome's line stays the fixed pre-genesis line both hellos carry: pe-net refuses
  a welcome naming another line than the hellos' (core.rs), and B's hello can't know the session's line, which B
  derives from the record. B isn't a member of agreement yet. Anyone else's join request is refused ("not
  admitted"), as is a second join while one is in flight. B checks A's hello the same way, with pe-net's guards
  (the protocol, the build, the self-test and the line), so either side's refusal can come first. Either way, B's
  join ends at once and names the mismatch, never at its timeout (K3,
  @item:primordial-engine/k3-a-joiner-names-its-own-self-test-refusal-inst).
- **B shows it can start, then A admits it.** B checks the welcome: the record's build and consensus hash against its
  own, the welcome's rate against the record's and its own, and that the welcome's members, sorted, hash to the
  invite's pin and include the invite's key. It derives the session's line from the record, never from the welcome
  (transport.md 6.4). It then connects to the members and converges its clock on them (transport.md 5.4: the
  welcome, the mesh, the samples, clock-ready), and tells A it is ready (`JoinReady`, a pe-app message on the
  Protocol lane). pe-net starts converging as soon as the welcome arrives, before these checks [V, @shader-lang], so a welcome that fails them ends the join even if the clock is ready by then, and B never sends
  `JoinReady`. Only then does A write B's `Admit`, which says what B is to A's player (4.4, "Which role a player
  gets"). A adds B to its own clock members
  (`set_clock_members`) only then, never at the welcome, so transport.md's rule that clock members are ready clocks
  (its draft 1.11) still holds now that the welcome lists every member: B's clock is ready by its `JoinReady`, and
  the members B converges on are running (@design-reviewer's Low 3). If the join fails, A sets them back. A B that
  isn't clock-ready within `T_ready` is a `ClockFault` (transport.md 5.6): A closes its link, and no `Admit` was
  written.
- **A world with scripts: the joiner builds them first** (joiner archives piece 2; @coordinator-opus's rulings on
  @item:primordial-engine/joiner-import-carries-the-script-archive-so-scri, under the user's build-asymmetry rulings:
  every member must build every script, and a slow build takes "however long that takes"). Once B is welcomed, A
  sends it every script version its world holds, active or a pending commit not voided, each as a `JoinScript` (its
  V, the session's module, a label and the source archive, at most 256 KiB, inside one Protocol message), then
  `JoinScripts(n)`. If B dials again before its `JoinReady`, they go again: what was sent went with its old link. A script B has built in this join already it doesn't build again. B builds each with its own build service (D11) before it says `JoinReady`: an archive that isn't
  its V, a build that fails, or a module that isn't the session's ends the join there. B sends `JoinCantBuild` with
  the script's label and the failure's kind, A refuses it before any `Admit` and its console says "<player> couldn't
  join: their machine couldn't build script <label>.", and B's says which script and the whole error. While B builds it
  sends `JoinBuilding` every 2 s, and each restarts A's `T_join`, so the build has no limit while B stays connected
  (@coordinator-opus's ruling for joins, after the user's slow-build ruling); A plays on meanwhile, and its console
  says "<player> is building this world's N scripts before joining…" once. A `JoinBuilding` counts only for the batch
  B was sent: one of at least one script, with its count, not yet done; any other is ignored, and `T_join` runs on [V:
  crate::join's `a_joiner_says_building_only_for_the_scripts_it_was_sent`]. **Joins run side by side**
  (batch joins, the user's ask of 2026-12-09: players who arrive together don't wait in a line;
  @ticket:primordial-engine/batch-joiners-admit-everyone-who-arrives-togethe). Every joiner is welcomed and sent the
  world's scripts at once, and builds beside the others: joiners by address, at most 7 at once
  (`crate::join::MAX_ADDRESS_BUILDERS`) and 3 per source (`MAX_SOURCE_BUILDERS`; an IPv4 address, or an IPv6 /64,
  since one host usually holds a whole /64: `crate::join::source_of`), and an invite's joiner (an invite takes one). A
  joiner by address past either is refused "busy: other players are joining; try again later", nobody is evicted for
  it, and it dials again by itself after 1, 2, 4 and 8 s before its player is told (`session::dial_again_by_address`;
  both figures @coordinator-opus's ruling, 2026-12-21; until then its menu says it is joining, and never why a dial
  failed). A writes one `Admit` a frame, the earliest ready joiner's, so
  joiners ready together are admitted on consecutive frames; one that waits (a newer script, an earlier departure
  still on its way) holds up none behind it, and one that fails or quits touches no other's join. "Together" is each
  inviter's own ready joiners: it needs no shared now, and two inviters admit side by side as well. A `JoinReady` from
  a key not building here is refused ("this session holds no join of yours"). From a joiner's first `JoinReady` on,
  every step stays bounded by `T_join`, a newer script's build included (below) [V: crate::join's
  `joiners_ready_together_are_admitted_on_consecutive_frames_and_none_is_told_to_wait`,
  `a_joiner_that_fails_quits_or_waits_leaves_the_others_joins_alone`,
  `builders_by_address_are_capped_in_all_and_per_address_and_none_is_evicted`,
  `a_join_ready_from_a_key_not_building_here_is_refused`, `a_source_is_an_ipv4_address_or_an_ipv6_64`].
  Another player let in fails nobody's join. A member that a joiner's welcome named leaving does, before its `Admit`,
  since its clock samples that member: it is refused "the players changed", and a joiner by address dials again with
  the new card, its builds kept, after 0.5 s and at most 3 times (`session::ADDRESS_REDIALS`), counted apart from the
  "busy" dials above. The check is by name, so
  a player who comes as another leaves hides nothing. The joiner reads the opener's refusal before its link's close, so
  it knows why [V: `a_builder_fails_only_when_a_member_its_welcome_named_leaves`,
  `a_join_by_address_refused_as_the_players_changed_dials_again_a_few_times`]. The invite's friend, overtaken so, is
  refused "a player left just then: use the same invite again" (`crate::join::USE_AGAIN`): that failure isn't a use of
  theirs, so the invite stays live and unbound, and a hello with the same id builds again (@coordinator-opus's ruling
  (U), 2026-11-29, inside the user's "single-use, 60-min life"; the same at the hello's own check). Any failure of the
  friend's own (a script it can't build, a stalled join, a closed link, the departure cap) spends the invite, and a
  fresh one replaces it [V: `an_invite_s_friend_a_departure_overtook_uses_the_same_invite_again`]. An `Admit` that waits
  for its key's departure to reach the world waits at most 4 x `T_join` in all (`DEPARTURE_WAIT`), then the join fails
  before it [V: `a_builder_by_invite_holds_the_invite_and_a_departure_that_never_comes_ends_its_join`].
  **The cap** (8 players): an inviter counts the present members and the joiners it has admitted, each once, and
  refuses a ready joiner "full" before any `Admit` past that [V:
  `one_inviter_never_admits_past_the_cap_and_counts_an_admitted_member_once`]. Two inviters admitting past it at once is
  the fold's to settle: the later `Admit` is void on every machine, and its joiner is told the session is full (the
  user's C1 (a)). **A member that is leaving** takes no joiner and writes no `Admit`, so joiners that keep coming can't
  hold its `Leave`; only a join it admitted already does [V:
  `a_member_that_is_leaving_admits_nobody_and_waits_only_for_the_joins_it_admitted`].
  A's script commits wait only while a joiner is past its first ready (below). Joins that overlap hold them from the
  first's ready to the last's end, which no time bounds: only the session's places do, each join being bounded by
  `T_join` a step (@engine-architect). A's player has no way yet to cancel a join after its `Admit`: a separate
  follow-up. The
  builds are kept (logic.md 4.2's saved modules), so B's session finds them built. [V: crate::join's
  `a_joiner_builds_the_world_s_scripts_first_with_no_limit_and_one_it_can_t_build_refuses_it`.] After the `Admit` the
  ordinary member rule applies: a member whose build fails splits (logic.md 6.2 step 3).
  From B's first ready until the new epoch's first final cut, or the join's end if it fails after its `Admit`, A's
  pe-api answers a live script commit `unavailable` ("a player is joining") before it builds or submits anything;
  `code_check` and dry runs still answer (api.md 7) [V: pe-api's `a_script_commit_waits_out_a_join`, crate::join's
  `Inviter::holds_script_commits`]. pe-api's flag is set in step 2, after step 1 may have made B ready, and step 2's
  drain holds back a script commit pe-api checked before that, so none is stamped with or after the `Admit` [V:
  `a_script_commit_drained_while_a_join_holds_commits_is_held_back`]. A version that reached A's world after B's batch
  (a commit made before B's ready) goes to B in the tick that would write the `Admit`, which then waits for B's next
  `JoinReady`; one of A's own commits stamped ahead and not yet stepped holds the `Admit` until it is stepped [V:
  crate::join's `a_script_newer_than_the_joiner_s_batch_goes_to_it_before_the_admit`;
  `the_admit_s_check_counts_a_script_commit_stamped_ahead_and_not_yet_stepped`]. At n = 1 → 2 only A can commit;
  another member's commit in flight, at n > 2, is not counted [I: its archive then reaches B in its entry, and B
  builds it as any member does]. At n >= 3 a third member's commit stamped between the `Admit` and E reaches B
  pending in E's state, and could activate before B's build ends; B then holds its start until it has it (the held
  start, next). So a world with scripts takes joins at any n, as one without does (the interim refusal of
  2026-11-29, `SCRIPTS_PAST_TWO`, is gone) [V: crate::join's `a_world_with_scripts_takes_a_join_with_two_players_in`].
- **The held start** (divergence.md 4.2; @coordinator-opus's ruling (b) 2026-11-29, semantics agreed with
  @diverge-eng): after its import, B steps nothing while its replica's `vote_holds()` names a frame at or below E, a
  module active there that its runner lacks. Its imported world is published meanwhile, so the build service loads
  what it lacks, and the console says "Joining: loading this world's scripts before stepping…". The final log from
  E stays pinned meanwhile (S3 v1.17 `pin_history`), so the catch-up has it at n >= 3. B waits at most `T_module`
  (4.2, `pe_replica::logic::module_wait`), capped at the merge window less 30 s (`sim::HELD_START_MAX`, 570 s), since
  a pin past the window lapses; past it the join fails, "this machine didn't load the world's scripts within N s".
  A module that arrives late on any member replays the frames stepped without it [V: pe-replica tests/logic.rs's
  `a_module_that_arrives_late_holds_votes_then_replays_from_its_activation`, sim.rs's
  `the_held_start_waits_for_the_holds_at_or_below_e_then_goes_on_or_fails_past_its_limit`].
- **The `Admit`'s world side** (S2): every replica applies an effective `Admit` at its entry's frame with
  `World::admit`: B's member row, its role and its hands, placed by @world-model's spawn rule [pending; provisional:
  the preset's next place in its row]. So the world at E, whose root E's certificate covers, holds B. It is
  pe-replica's arm beside the `Leave`'s, which also refuses a malformed `Admit` and one of a member, as S3 voids them
  (@coordinator-opus; app/join ae54e76a, @vdw-physics reviews) [V: pe-replica's
  `an_admit_admits_its_key_with_its_role_and_two_hands`, red without the arm].
- **While B joins,** A's console says "<player> is joining…" from the `Admit` until the new epoch's first final cut.
  That cut needs B's vote, so it waits for the whole join: E final at A and `JoinStart`, B's fetch and import of E's
  state, its simulation from E to the present, and its first vote. A plays on its predictions meanwhile; its own
  entries wait for B, and its hand entries pause once pe-agree's backlog holds them (section 3, step 2), as with a
  stalled link [I]. The join fails at A (@design-reviewer's Low 1):
  - at once when B's link closes before the `Admit`, and after it by B's silence ("Once B is admitted", below): B gave up and quit,
    or crashed and its link idled out;
  - or when the join takes no step for `T_join` (30 s, a stated setting). Its steps are the `Admit`, `JoinStart`
    sent, `JoinImported` (a pe-app message on the Protocol lane that B sends when pe-diverge reports `Joined`) and
    that first final cut. Each starts the time again, so the fetch and the catch-up each get a whole `T_join`.

  **A join waits for a silent member** (v0.1.3's join guard, P2-6'; the user's U3 (b), 11-30: "skip it, join waits
  for silent member"). v0.1.3 carries no old-epoch entry past an epoch's end, so A writes B's `Admit` only once
  agreement awaits nobody at the frame B was first ready at (S3 v1.23 `awaited`, agreement.md 8): every member's
  entries stamped before it are held at A. The frame is the tick's stamp, which runs ahead of the present by the
  stamp's lead, so an ordinary join now waits about the lead (up to 3 s) plus a round trip for live members. For
  `WAIT_TOLD_AFTER` (5 s, or `T_join` / 3 if that is shorter) the wait is silent; past it A's console says "Player b
  is joining; waiting for player c…" (again when a member joins that list, not when one leaves it), and A sends B `JoinWaiting` with the list every
  `T_join` / 3, which restarts B's wait for the start record and has B say "Waiting for player c to be heard from
  before joining (quit to stop waiting)…": after `JoinReady` the join can't be cancelled, only the app quit. The
  `Admit` waits with no limit on the join's clock. A wait that lasted past the grace is taken again from the present
  stamp once it clears, so a member that went silent after the first frame holds it too. A member that stays silent
  holds the join for as long as it does: a known limit the user accepted for v0.1.3 testing ("we probably wont be running many 3 player tests, and if we do theyll likely join all at once at
  the start"); M2's frame signatures remove the guard [V: crate::join's
  `an_admit_waits_quietly_then_says_whom_for_and_goes_once_nobody_is_awaited`; crate::sim's
  `a_join_into_a_live_session_goes_within_the_grace_and_says_nothing` and
  `a_join_waits_for_a_dark_member_says_so_once_and_goes_once_it_is_back`, three members with real nodes].

  Once B is admitted, B's silence counts only while nobody else is silent (@coordinator-opus's ruling, 2026-12-25). Else A may be
  cut off itself, alone or with others, and B play on with the rest: A hears the same either way. So:
  - Somebody else is a member this game heard in the 5 s before the `Admit` came or at any time since. They are silent when
    they weren't heard for 5 s. Another joiner who hasn't finished counts only if B and they fell silent at the same moment.
  - The time starts again once whoever was silent is heard or has left.
  - B's link closing removes B only once B wasn't heard for 10 s, by any path: in a cut B's last word can come a moment before
    the others', and they have to count as silent first. B has finished joining once a frame signature of
    B's from after the `Admit` is here, too: `JoinImported` can be lost with the link. With regions nobody signs whole frames,
    and what B has stated of its part counts instead.
  - Only B's removal waits for somebody else who is silent. Once B wasn't heard for `T_join`, the join holds back neither script
    commits nor A's own `Leave`. If B comes back later, it gets those scripts as anybody does who was away.
  - If A has left or been taken out, any present admin's game removes a joiner it has heard nothing of for 35 s, by the same
    rule. As long as A is a member, silent or not, B is A's to judge.

  **What stays open:** if A's game crashes and never comes back, a joiner who is stuck stays a member too, until A is let go. Two
  joiners whose games crash within the same 5 s look like a cut, too: they stay until one of them comes back. With regions nobody
  waits for them meanwhile: what settles leaves out whoever isn't heard, and a new script version doesn't count who never got in
  (logic.md 6.2a). They take a place in the session. Without regions, what settles waits for them.
  And with only A and B there, a B who finished at the very
  moment of a cut is removed; B was playing alone then.
  [V, tests: crate::join `who_is_cut_off_removes_no_joiner_alone_or_with_others`, `who_let_a_joiner_in_and_is_cut_off_does_not_remove_them`,
  `a_joiner_heard_last_a_moment_before_the_others_is_no_quitter`, `a_joiner_who_is_not_heard_holds_up_no_scripts_and_no_leave_for_long`;
  crate::sim `whoever_plays_has_joined_though_their_word_of_it_was_lost`]

  A join that fails after its `Admit` ends with the joiner's removal, which A writes: a kick, or a departure where the
  joiner cancelled. After a kick A's console says "<player> couldn't finish joining and was removed; they can try
  again.", after a cancel "<player> couldn't join: they cancelled the join." Everyone else plays on throughout: since
  M2 F6 no vote waits for the joiner (crate::join's `fail_as`, `join_failed`). A join that fails before its `Admit`
  (B's link closes after the welcome, a step takes `T_join`, or the checks above) costs nothing: A closes B's link,
  sets its clock members back, says why ("<player> couldn't join: <why>."), and may take another reply. Nothing else
  undoes a failed join in M1: removing a member that never started comes with `Remove`. The fetch's time is set by
  the link, not by pe-diverge's serving budget [V, ladder.rs defaults; divergence.md 4.2, step 2]: a source serves
  each peer from an 8 MiB burst refilled at 4 MiB/s, and the requester paces to half that burst at a quarter less
  rate, so M1's 1.2 MB is never held back. Repair messages go out only while pe-net's delay guard holds
  (transport.md 4.3; lanes.rs `poll_stream`), so the fetch takes about 1 s at 10 Mbit/s and 10 s at 1 Mbit/s [I,
  from replica.md 6.2's size]. B's catch-up time isn't measured.
- **When E is final at A, and A's own state is verified there** (pe-diverge's `Cv` is E), A sends B pe-agree's
  start record. A is B's source for E's state, and pe-diverge serves only a root it verified, answering `NotHeld`
  before then, which fails a join whose one source A is. A replica still catching up after the start (500 balls
  built, then stepped) verifies E a little after agreement makes it final [V: the first two-process demo, E at
  frame 18; crate::join's `the_start_waits_until_the_inviter_s_state_is_verified_at_e`]. The record
  (`Node::epoch_start`: E's certificate, the new epoch's
  members and governance state, E's head entries and each chain's highest final stamp) as `JoinStart`, a pe-app
  message on the Protocol lane, whose messages are at most 1 MiB [V, pe-net lanes.rs `l_msg`]. [I: E's heads are one
  entry per chain, and a script commit's archive rides in its entry, up to 256 KiB; the world check keeps commits
  out of a join.] If `Node::epoch_start()` is `None` there (A no longer held E's certified chain when E became
  final; unlikely at n = 2, @design-reviewer's Low 2), A can't start B: it closes B's link and shows the failed-join
  line at once. B gives up when no `JoinStart` comes `T_join` after its `JoinReady`, and says it couldn't join.
- **B starts agreement at E:** `Node::join(config, start, pinned epoch, pinned members, …)` checks E's certificate
  against the members of the epoch that ended at E, under its signing domain. Both come with the `JoinStart`: the
  start record's epoch, and the members A names for it (`ended`; joins at n >= 3, below). When the invite pins that
  very epoch, B also checks `ended` against the pin. B checks the certificate against the members A names, which
  catches a mistake, not a lying inviter: M1 trusts the inviter for these, as for the import at E. `Node::join` then
  starts B's agreement in the new epoch with E as its genesis (agreement.md 8). E is final already, so B votes from the first cut after it. E's frame must be at
  most 20 s past and 10 s ahead of B's present by its converged clock: the interim's window, now on E, since frame 0
  may be hours old. If the start's members differ from the welcome's, B gives its clock the start's
  (`set_clock_members`).
- **B's state at E.** B builds its replica empty (`WorldModel::empty` at the record's rate; replica.md 6.2,
  "Joining") and doesn't step it. pe-diverge fetches E's whole state from A on the Repair lane, keyed by E and
  `Node::start_root`, as rung 2 does when it holds no root of its own at a final cut: every leaf, the physics image
  and the inline blobs (pe-diverge ladder.rs, the `Damaged` path). `import_at_cut` (since F6's cut retirement,
  2026-12-17, `import_signed`) checks every record against that root before applying any, so B's world at E is the
  one E's certificate covers [V for a mock world: pe-replica's `a_joiner_imports_the_whole_state_from_empty`]. B then refuses, by name, an imported world whose members aren't the
  start's [V: pe-app's `an_imported_world_whose_members_are_not_agreement_s_is_refused`, of the check], simulates on
  to the present with the new epoch's entries, and votes [V: pe-app's
  `a_joiner_joins_at_the_cut_that_admits_it_and_both_finalize`, 8 and 500 balls, over real UDP on loopback]. M1's 500 balls are about 1.2 MB,
  mostly the physics image [I, replica.md 6.2]. pe-diverge starts this fetch with `Diverge::join` (@diverge-eng; main c0fa79c9): no divergence bookkeeping, the inviter first and then E's
  voters as sources, and `Joined` or `JoinFailed` among its events. On `Joined` pe-app starts the driver and tells A
  (`JoinImported`). Until then B's replica publishes no view, so S5's health is unchanged: B's console says
  "joining…", and pe-api answers not-ready until the replica reaches the present. On `JoinFailed` B says it couldn't
  join and quits, and A sees its link close.
- **A keeps E's state until the join ends** (@design-reviewer's Low 2). At n = 2 nothing in the new epoch becomes
  final without B, so E stays A's newest final cut. pe-replica keeps the floor's snapshot, from which it serves E's
  tree and physics image by root (replica.md, "Always kept"), and pe-diverge keeps E's root servable, as it keeps
  the newest two (`note_servable`) [I, read, not run]. At n >= 3 the others finalize past E, and a source drops a
  root `T_keep` (1.5 s) older than its newest, so E can stop being servable while B fetches it: pe-diverge then
  reports `JoinFailed` (overtaken). Keeping E at the sources until the join ends, or joining at a newer cut, comes
  with joins at n >= 3, after M1.
- **Invite-only** (the user's ruling, 2026-11-26, after the friend test's first attempts). pe-net's
  dial puts the invite's id in B's hello (`token`). While the invite is open and its pin holds,
  A's inviter starts the join on a hello carrying that id at once, as a pasted reply would: no reply, and A never
  dials B, so a one-way path (a Tailscale share, B reaches A) is enough. A's console and status line say
  "<player> is joining with your invite…", then "<player> joined the session." (10 s on the status line, in VR too).
  The invite is single-use (joins at n >= 3, the coordinator's ruling 11-28, with @fable-reviewer). It binds to the
  first key whose hello or reply uses it, and until that key's join ends only that key may use it again; anyone
  else is refused ("another player is using this invite: ask for a new one"). Joins by
  address under way don't hold it up (4, "Joins run side by side"). Once that key's join ends (A's first final cut after its `JoinImported`, when A
  says it joined), the invite's id is spent ("this invite has been used: ask for a new one"), and A makes a fresh
  invite (a new id, 60 min, pinned to the session as it is then). "Invite a friend", the console and the session's
  role show the fresh one from then on, and the console prints it. The fresh invite comes at the join's end, not
  when the key becomes a member, so the invite's one player is in before another can take it. A joiner that was a member and leaves the members before its
  join finished (at n >= 3, failed after its `Admit` and then removed for silence) ends its join there, with "<player>
  left before their join finished; you can invite someone else.", and the invite rotates, so the session isn't
  closed to joins for good (@engine-architect). A join that fails before its `Admit` rotates the invite the
  same way (the coordinator's
  ruling on @engine-architect's M1, 11-28): the failed join's id is spent, for its own key too, so a leaked copy stays
  dead, and A prints a fresh invite at once, so A can invite someone else without a new session. The spent ids are
  kept in memory with the invite, per session: an id is honoured only while the inviter that holds the set covering
  it runs. A hello from an earlier session is refused as another invite's. If a restart in place (S4) ever restores
  invites, the set is persisted with them, written before the welcome. Expiry stays A's check: past its 60 min, B's
  dial refuses the invite itself, and A refuses it too. A leaked invite lets one player in within its life; the invite's id travels
  only inside QUIC's encryption to the key the invite pins, so it can't be taken off the network.
- **The paste, now the fallback** (a hello without the id, from an older build). B prints its reply code once, as a
  fallback. A holds a hello from a key that isn't a member undecided while the invite is open and no join is in
  flight, since it may be the next reply's, and welcomes it when that reply comes on A's console. If the paste takes
  longer than `T_welcome` (10 s), A closes that dial with close code 8 and B waits through it. **B dials again**
  (R, @coordinator-opus): 5 s after its last dial once that dial was closed for want of a decision
  (`REDIAL_GAP`; a second close within 1 s of a redial is the old dial's other side), and at the latest 15 s after
  it (`REDIAL_EVERY`). So A always holds a dial of B's under 10 s old when the reply comes, and a join never needs A
  to reach B; A's own dial still runs, and A welcomes B on whichever dial completes. If nothing at all comes from A for
  30 s, not even such a close (`NO_ANSWER`), the join ends and says that the session may have ended. A writes the
  `Admit` only after B's `JoinReady`. A reply that answers another invite, names a member, or comes while a join is
  in flight is refused on A's console.
- **A quit during a join** (@design-reviewer's Low 1): A never writes its `Leave` while a join it admitted is in
  flight. A quit then waits, within the leave's bound (shutdown, step 2), for the new epoch's first final cut, and
  then leaves as usual. If B quits or fails before it starts, A is stranded as above.
- **The joiner's quit before its import** (@engine-architect's ruling 2026-12-10): B can't sign a `Leave` until its
  imported world is in (agreement refuses it), so B sends `JoinCancelled` to the member it dialled instead, and the
  player is told the join was cancelled. That member ends the join at once and, if its `Admit` is in, writes B's
  removal as a departure (`Remove { B, Departed }`): the fold and the world apply it as B's leave, so the others see B
  leave, not an admin's kick. A lost cancel leaves the link's loss or `T_join` to end it with a kick, as before. A
  `Leave` agreement refuses logs its reason on the first refusal and each change.
- **Faults during a join.** At n >= 3, a member that hasn't switched yet faults B's first messages (`NotMember`,
  agreement.md 8's limits); at n = 2 it can't happen. pe-app only counts and logs faults: nothing drops a link over
  them.
- **The consensus settings and the voters** (the gate's item 1, main bf521179): the record's `agree` is this build's
  `NodeConfig::consensus_hash` (@world-chunks), the hash of the settings every member must share. B compares it at
  the welcome, before it says it's ready, and `Genesis::start` compares the configuration A runs, so a member with
  other settings is refused by name (`GenesisError::Agree`) instead of refusing the other's entries, votes or cuts
  later; the build id in every hello closes most such cases earlier still. A world's
  governance members must be pe-agree's voters: `start` refuses a genesis world whose members aren't the record's
  (`GenesisError::Governance`), and B an imported world whose members aren't the start's, since logic.md 6.2a's
  voter snapshot relies on every member voting in M1 (@design-reviewer). B compares them with the members of the
  epoch that started at E, as it found them when its import began, never with agreement's members when the import
  ends: another member's join, or a leave, may start a later epoch meanwhile, and the world at E rightly lacks it.
  [V: pe-app's `two_players_join_at_once_through_two_members_and_both_get_in`, refused before this rule.]
- **Joins at n >= 3** (@ticket:primordial-engine/pe-app-pe-net-joins-at-n-3-every-member-accepts-a; the
  coordinator's rulings 11-28):
  - **Every member takes the joiner's dial.** A joiner's welcome names every member, and its clock needs samples
    from two thirds of them (transport.md 5.4). So each member holds the joiner's dial until the inviter's rendezvous
    introduces it, then welcomes it (transport.md 6.7, "A joiner's other members"). Every member, not only the
    inviter, gives pe-net the new epoch's members at the switch.
  - **An invite from before the players changed still works.** A's welcome names the session as it is, and comes
    over the connection the invite's key pinned, so B takes its members even when they aren't the invite's pin (it
    logs that). B's certificate check takes the ended epoch's members from the `JoinStart`, not from the welcome,
    since a leave may land between the two (above, "B starts agreement at E").
  - **E stays servable for the joiner.** At n >= 3 the others make cuts final past E while B waits for its start,
    and a source drops a root `T_keep` past its newest. So A, B's first source, holds E's state for B from the tick
    it sends the `JoinStart` until B's fetch ends (pe-diverge's `expect_join`, @diverge-eng): `t_join_peer` after
    B's last request, and at most `t_join`.
  - **"<player> joined" waits for the import.** At n >= 3 the others reach a quorum without B, so a final cut past E
    doesn't show that B voted. A says B joined at the first final cut after B's `JoinImported`. At n = 2 that is
    the same cut a player saw before.
  - **Up to 8 players:** a join by address or by invite takes players up to `address::MAX_PLAYERS` (8, pe-agree's
    tested range); past it, a hello or a reply with the invite is refused as by address ("full: 8 players is the most
    a domain takes").
  - **Invite a friend when no friend can use the invite:** the inviter publishes, with the current invite, why it
    can't be passed on now. In a full session, **Invite a friend** says "Session full: 8 players is the most a domain
    takes"; while a player's join holds the invite, it says "A player is joining with your invite: a new one comes
    once they're in". Neither copies the invite, and the status line says the same in place of the minutes left.
    A join by address beside it doesn't hold the invite up.
    [V: join.rs's `the_published_invite_says_when_it_is_in_use_or_the_session_is_full`, menu.rs's
    `invite_a_friend_says_the_session_is_full_rather_than_copying_a_dead_invite`.]
  - **Every member takes joins** (the user, 2026-11-30: "there is no host"; @ticket:primordial-engine/any-member-of-a-session-can-be-joined-through-an):
    a member that joined at a cut runs the same inviter as the machine that started the session, with its address
    side, so any member answers status queries, takes joins by address and admits joiners, and a session
    stays joinable while anyone is in it, the machine that started it included or not. A hello with no token goes to
    the introductions (above), never to a member's inviter: it is a joiner's dial to the members its welcome named,
    since every build's join carries its invite's id or its address ticket. Joins through one
    member or several run side by side. Each `Admit` takes effect at the cut where it becomes final, both in
    one epoch or each in its own: then the later joiner's start names the earlier one among the ended members ("the
    players changed since the welcome"), and the earlier joiner's import is checked against its own epoch's members,
    not the later one's [V, the test below: frames 222 and 234, one epoch each]. [V: pe-app's `any_member_can_be_joined_through_and_the_session_outlives_the_one_that_started_it`
    and `two_players_join_at_once_through_two_members_and_both_get_in`.]
  - [V: pe-app's `a_third_and_fourth_player_join_and_every_member_takes_their_links`, four sessions over loopback:
    B by invite, C by the fresh invite, D by address.]
- **Limits:** a world
  with scripts is joined once B has built them (above).
  Display blobs over 256 B another member made before the join reach B by fetch, after B's import (W7, blobs.md;
  [V `net::tests::a_joiner_fetches_the_display_blobs_made_before_it_joined`]); until then B draws stand-ins.

**Shutdown**, in reverse (draft 6: the graceful quit,
@item:primordial-engine/pe-app-m1-leave-a-graceful-quit-submits-leave-ke; rulings @coordinator-opus,
with @fable-reviewer's refinements, and):
1. Stop MCP and the build service's attester, so no new edit or attestation is queued.
2. **In a session with others** (`--open` or `--join`), leave gracefully (`SimThread::leave_and_stop`, `crate::leave`).
   A world alone just stops (step 4).
   - The simulation thread's next tick submits this member's `Leave` (a class Protocol entry whose payload is
     `pe_seams::LEAVE`) first in its frame, at the frame's stamp: the present plus stamp-ahead's lead, never below
     the chain's last stamp (3.2), since a lead can hold that stamp above the present. It is the chain's last
     entry: step 2 makes no hand entry or edit after it, and an edit still in pe-api's queue is refused
     `SubmitError::AfterLeave`, as agreement would refuse it.
   - The simulation and network threads keep ticking, so the leaver still votes E's suffix: at n = 2 the other member
     can't finish E without it (agreement.md 8; @design-reviewer's (b)).
   - The console says "leaving the session…". The wait ends when every remaining member has told this one that E is
     final there (S3's `leave_settled`) or has closed its link with code 9 after the `Leave` (M2 F6 A), or at once
     when no other member's link is up and none has confirmed. A member that confirmed closed its link to do so, so
     while one has, an unconfirmed member whose link is down is waited for: its close may have come through as a drop
     to dial again, and its refusal of the redial (code 9) confirms it (tier 2 run 48383156674). Not for one of whom
     nothing had been heard for 3 s when the `Leave` went out: it can't confirm, and the others pass the `Leave` on.
     With nobody else there it is waited for, or the `Leave` would be lost. Waiting only for a final cut that includes the `Leave` isn't enough:
     whoever forms E's certificate has E final first, and a leaver that quit then stranded the other in 3 of 9
     pe-agree runs.
   - **The bound adapts to the link:** eight smoothed view times, clamped to 5-15 s, overridable locally
     (`Sim::with_leave_wait`). pe-agree's own smoothed view time isn't in S3, so pe-app measures the same thing: the
     smoothed interval between S3's proposals (`AgreeEvent::Proposed`), weighted 1/8 as pe-agree weights its own. The
     bound is taken when the quit starts, so slower views during the wait don't stretch it. pe-agree's leavers
     quit 355-558 ms after their `Leave` on simulated links; a 1.2 s link's views give the 15 s cap [I].
   - **In a world of parts what others have to store comes first** (`crate::storing`), for 15 s at the most before that bound: a player
     waits until what only they have is in the file of whoever stores, and whoever stores asks everybody elsewhere once more what has
     changed. Without an admin the session ends for the others too, and their last half minute would be lost.
   - A second quit request ends the wait at once: Ctrl-C on the console ends the process wherever the quit is.
   - A session change's leave that is cut short (Cancel, a second Quit, or a domain that is lost anyway) still gets
     `leave::CUT_WAIT`, 1 s from the simulation's first tick after the request. That tick sends the `Leave`, and one who
     misses it counts this player in for good. A `Leave` that agreement refuses, or that waits for somebody's join, for
     all of that second isn't sent, and neither is one whose first tick comes later than `MIN_WAIT` (5 s).
   - **The console's own quit** (`crate::console`): the first Ctrl+C or Ctrl+Break, a typed `quit`, or closing the
     console window (SIGINT, SIGTERM or SIGHUP on unix), runs this same shutdown, once, as the end of a run does, and
     the console says "pe-app: quitting (…)…". Before there is a
     shutdown to run (setting up, or the opener waiting for the reply code), it ends the process at once. In the
     window, the request runs it (a close event on a thread of its own), since the window can't be closed from
     outside; in VR and headless, the main thread waits in 100 ms slices and runs it. Windows ends a process about 5 s after a
     close event, and the bound above can be longer, so in either mode a close waits 4.5 s and then logs "leave cut
     short". What that leaves is what the bound passing leaves: if the `Leave` went out, the others see "<player>
     left before the session could confirm it" or "left the session."; if it didn't, "<player>'s connection
     dropped".
   - A log-off or a shut-down doesn't reach pe-app: Windows sends those console events only to services and ends an
     interactive process first. pe-app simply ends, and the others see "<player>'s connection dropped", as after a
     crash. Catching them would take the window's WM_QUERYENDSESSION; that is post-M1.
   - On unix (tier 2), one thread takes the signals: a second signal waits until a desktop quit that SIGINT started
     has ended, and after SIGTERM or SIGHUP the "leave cut short" line can show although the quit goes on.
   - **The run's log** (`--log <file>`, `crate::log`; @coordinator-opus, after M1's dry run). Every
     line pe-app prints, standard output and standard error, pe-xr's and pe-mcp's lines and Box3D's warning
     included, also goes to a new UTF-8 file, each line prefixed with the seconds since the log opened. It opens
     before the session starts and never overwrites a file. Lines are written through, the file before the
     console, under one lock, so the file ends with the console's last line whichever way the process ends: a
     quit, a second request, a close, a panic (printed through the log in place of the standard hook) or
     `std::process::exit`. What native code writes straight to standard error (a GPU driver's or the OpenXR
     loader's messages), wasmtime's own messages before it aborts and the runtime's last words before an abort (a
     stack overflow) reach the console only. If a write to the file fails (a full disk, a drive gone), the console
     says once that the log stops there, and the log closes. With it the command line needs no pipe: Windows PowerShell 5.1 ends a program piped to `Tee-Object` at once
     on Ctrl+C, before its handler runs, so the leave and the end lines are lost [V, the dry run]. The window's
     status line is logged too, as it changes message: `status: shown: <text>` when it shows or turns to another
     message (a number changing in it, such as how far behind, is the same message) and `status: hidden` when it
     comes down, so a headless run's log carries what the window would show (@coordinator-opus,
     after K4's R3'). And each tick in which agreement voids entries writes a `voids:` line, this machine's own by
     reason and the others' (their actions don't happen), counted in the end line's `voided_own` and
     `voided_others`: a void of an entry no longer in view leaves no other trace (@diverge-eng).
   - **The tick trace** (`PE_TICK_TRACE=<file>`, `crate::trace`; @coordinator-opus, after the M1
     recording's 2.13 s tick, which the run's totals couldn't place). Off unless the variable names a file, and then
     the simulation thread writes a new one: a `sec` line for each second of the frame clock (its ticks' phases,
     frames stepped and re-stepped, the worst tick, how far the replica and the final cut trail the present, the
     budget and the frame cost at its end, and in that second the hand entries agreement took (`inputs`) and refused
     (`refused`), the frames step 2 thinned while backlogged (`thinned`, F3 S1) and the ticks that published no view
     (`unpublished`)), and a `long`
     line for each tick over `PE_TICK_TRACE_MS` milliseconds
     (default 50), with every phase of it. At most 10 `long` lines under 50 ms are written a second; a `dropped` line
     just before that second's `sec` line counts the rest. A tick of 50 ms or more always gets its line, and a
     threshold of 0 writes every tick. The lines are buffered and written once a second, with the `sec` line, so a
     process that crashes, is killed or exits at once (a second Ctrl+C) loses up to its last second of them. Each line
     also gives the thread's CPU time beside its wall time, to tell a tick that worked from one that waited
     (descheduled, or blocked on a lock or the disk). Between ticks, `loop_ms` is the loop's own work after a tick
     (the console's lines, the quit's shared state), where a blocked console write (a selection in a QuickEdit
     console) shows, and `late_ms` how long past the end of its wait the next tick started, where a thread woken late
     shows (@design-reviewer's L1 on 108458b9); either one over the threshold also writes a `long` line. Off, a tick
     pays one branch. Windows counts thread time in clock ticks (about 15.6 ms), so CPU time is coarse for short
     ticks.
   - **The cut log** (`PE_CUT_LOG=<file>`, `crate::cutlog`; the pull-ahead plan's 1.2, for the M1 acceptance "the
     demo's script, with both machines' roots logged at every cut"). Off unless the variable names a file, and then
     the simulation thread writes a new one, never overwriting. A `#` line gives the Unix time it opened, then each
     result of finalizing a final cut writes one line:
     `cut t=<s> line=<16 hex> height=<n> frame=<n> root=<64 hex> result=agreed|diverged|damaged [mine=<64 hex>]`.
     (F6's cut retirement, 2026-12-17: these lines' writer went, as no final cut is finalized; each frame signature
     this machine passes writes a `result=signed` line instead, height being its frame, and `cutlog::parse` still
     reads the old lines. The points below describe them as they were.)
     - `t` counts host seconds since the log opened, as `--log`'s lines do, so a line's Unix time is the `#` line's
       plus `t`. `line` is the cut's line id's first 8 bytes, and `root` is the root the cut is final with.
     - `result` is this machine's own: `agreed` when its root there is `root`, `diverged` with its own root as
       `mine`, or `damaged` when it holds none. A result of `NotReady` writes nothing, since the driver asks again;
       otherwise the driver finalizes each final cut once, so a cut has at most one line.
     - The log holds the cuts this machine's driver finalized, not every final cut (@design-reviewer's L1 on
       2218971f): each tick the driver finalizes only the newest final cut, so a cut that went final in the same tick
       as a newer one, or while an older one was still `NotReady`, gets no line. That happens most while a machine
       catches up, after a stall or a slow stretch, and two machines then skip different heights. A height missing
       from one log means it wasn't judged there, not a gap in agreement.
     - `diverged` and `damaged` need a cut final at a root this machine didn't vote (n >= 3), or its root there
       changing after its vote. At n = 2 every final cut needs both votes, so a split's cut goes final only after
       the repair has revoted the reference's root: it shows once, `agreed`, after a gap in `t`. The split itself is
       in `--log` (pe-diverge's `RootSplitStarted` and `RootSplitEnded`).
     - Two machines' logs match by `line`, `height` and `frame`, not by `t`: the self-test checker reads both, and
       at every cut both logged the roots must be equal and `agreed`; it counts the heights only one logged as
       skipped.
     - **How far settling is** goes in the same file, once a second (`parts`). While it is more than ten seconds behind, a `late` line every five seconds tells the wait for statements from the one for
       actions: the oldest step that doesn't settle with all it lacks, up to where each player's actions are here, the newest step each has stated, and up to where the others fit without each of
       them. It is for measuring what settling without the statements of whoever isn't through would bring (the format is in `cutlog.rs`).
       Every five seconds a `came` line says how old each other player's actions were as they came, those that name a place by themselves: whoever has none of these places gets them only once their author's world has stepped them.
     - **Rollbacks** go in the same file (1.11; @coordinator-opus), so the self-test checker reads
       them beside the cuts: `rollback t=<s> to=<frame> depth=<n> present=<frame> changed=<frame>|- replay=<frame>|-
       at=[<author 8 hex>:<class>:<seq>,...] voided=[<author 8 hex>:<reason>,...]`.
       - `to` is the keyframe the replica restored, and `depth` how far it had stepped past it.
       - The two causes S2 v1.11 reports (@design-reviewer's M1 on 6408fdbe), each `-` when it took no part.
         `changed` is the frame whose entries agreement reported changed: a late entry, a void or a reorder. It is at
         or above `to`, since keyframes are a few frames apart (replica.md 4.1), except for a report below the floor.
         `replay` is the commit frame of this machine's own code commit, whose prediction ended (n >= 2).
       - `at` is the entries agreement now holds at `changed` (`*` marks this machine's own), and `voided` the voids
         of the same tick. A late entry at `changed`, a void, or a prediction's end says what the replica re-stepped
         for.
       - A member alone also says each rollback on the console, since nothing from another machine should roll it
         back.
       - **No line:** a finalize's rebase onto the floor (replica.md 6.1) re-steps the live history without a
         rollback. At n = 1 that happens at the last member's leave: agreement voids it (`LastMember`) after the live
         history stepped it [V, 1.11's probe]. The process exits about 20 ms later, so nobody sees it.
     - The log flushes at least once a second of host time while the simulation runs, even when no cut follows a
       line (as in a split), and at exit. Off, a tick pays one branch.
   - **The end line's lags** (G9): `simulation: SimStats {..}` ends with `deepest_rollback`, the most frames any
     published view rolled back, and `final_lag`, `FinalLag { ticks, mean, p99, max }`. That is how far the final
     cut's frame trails the present at the end of each tick once a cut is final (not while a joiner imports), in
     frames: about how long an action taken then takes to become final.
   - When the wait ends, the console says "left the session.", or, if the bound passed first, "Left before
     <player>'s game had received it. They may see you as disconnected." (with several others, "Left before the games
     of <players> had all received it."). Nobody has to confirm a `Leave` (M2 F6): it takes effect at its stamp on
     each machine that receives it, and the leaver waits only to see it delivered.
3. **The remaining member** keeps its link to the leaver after the epoch switch until the leaver disconnects or 30 s
   pass, since the leaver's `leave_settled` depends on its `Wire::EpochFinal`, sent each second while its old core is
   kept (@design-reviewer's (a)). Nothing in pe-app or pe-net drops a peer on an epoch change, and the confirmations
   keep the link from idling out [I]. When a member's link drops, its console says at once, in player words, what
   happened, with no wait for the idle close:
   - the member had already left, or this machine holds its signed `Leave`: "<player> left the session." Once every other member
     has left this way, its hands are no longer paced (section 3, step 2);
   - it is out for another reason (a kick, a split, a forged claim, an undone admission): nothing about the link. The line
     that says what happened comes by itself, once settled or within 2 s;
   - no `Leave` from it is in hand: "<player>'s connection dropped. Play goes on, and this game keeps trying to reconnect."
     pe-net dials the link again (transport.md 6.5, the redial), and "<player>'s connection is back." comes when the
     redialled link is up: neither member left, so agreement goes on over the new connection as after a short outage.
     Only once pe-net has lost the link for good (`Lost`: the peer refused a redial, or the link closed
     with a close, such as the other machine's New session) does the console say "<player>'s connection closed. You can
     keep playing. If their game closed, they can join again." The menu's note says the same in
     short lines.
     **Everyone who stays plays on, at any player count** (M2 F6: nothing waits for a vote), so no line sends a player
     off to another session, and the menu's buttons and status lines stay as they are. The lost member is back if its
     redial still reaches this machine or it is heard again by relay (see "A lost link is the transport's state"
     below).
     **A member whose game closed comes back by joining again** (M3 A8, 1i). Any member's game lets it in, by the same
     invite or ticket and on the same visibility as anyone; the player cap and a Private world's list don't keep out who
     is in already.
     - *Telling a new game from a reconnect.* pe-net says which game a hello comes from by its session tag
       (`NetEvent::JoinRequest`'s `game`, transport.md 6.5). The same game is welcomed as a member's reconnect. Another
       one's join (with a token) goes to the inviter; another one's dial to the other members (without) is held, as a
       newcomer's is, until this member's fold has the return, so nobody is told "connection is back" too early. A member
       whose world starts above the other's opening never hears of the return: it takes the held link once the wait is over
       [I, not run yet: net.rs `a_new_game_whose_return_lies_below_the_base_gets_its_link`]. Where no
       tag is known, a join counts as another game's and a dial as a reconnect.
     - *The join* is an ordinary one: the welcome names the others, the scripts are built, and at the ready that member's
       game writes one `Return` in place of the `Admit` (agreement.md 8), stamped at or above what the old game last
       announced. `JoinAdmitted` says which it was. If the member's own membership changed meanwhile (it left, was
       kicked, or another member let it back in), nothing is written and its game dials again.
     - *A member without the right for it* (agreement.md 8: an admin's return takes an admin) asks the new game first
       (`JoinSign`, with the frame at which the membership opened), gets back the player's signature over the line, the new
       game's tag, this member, that frame and the last frame it counts at, 30 s on (`JoinSigned`), and writes the `Return`
       with it. The new game signs once in a join, and only for a frame up to its own present, or whoever holds a second word
       could end the game it let in [V: `a_returning_player_gives_their_word_once_and_for_no_frame_to_come`]. So the only
       admin of a domain comes back through a guest [V: `a_member_without_the_right_lets_b_s_new_game_in_on_b_s_word`,
       `the_only_admin_comes_back_through_a_guest_after_a_crash`].
     - *What the players see:* the others "<player> is back in the session."; the returning player nothing special. It
       stands at the spawn with empty hands and the rights it had, and what the old game did stays.
     - *Failing after the return,* it is taken out as by its own leave, never as a kick, so it keeps its place on a
       Private world's list, and its next try is an ordinary join. The backup admins do the same.
     - *An old game still running* stops once it hears of the return: "You joined this session again from another game."
       A return that lost its effect (the admin who wrote it had been kicked) ends the new game as a withdrawn admission
       does, and it is offered to join again.
     - *Limits:* one identity in two running games isn't supported. If they can't hear each other, the old one's
       later actions can break its promises, and the player is split off. Two returns of one player stamped at the same
       frame can't be told apart. A member that never had a link to the old game may say once that the connection is back.
       What the old game did that reached nobody is gone.
     No line tells an admin to remove the player and invite them again: players have no Kick (the console's is
     for test harnesses, `--arm-kick`, as are its `role` and `row`), and People's "Take back invite" only takes a player off
     a Private world's invited list (@coordinator-opus's ruling on 1h of
     @ticket:primordial-engine/m3-a8-merge-beyond-today-s-limit-so-longer-absen; it replaces the vote-era texts of
     @ticket:primordial-engine/pe-app-can-t-go-on-and-won-t-be-shared-link-mess and
     @item:primordial-engine/friend-test-rejoining-after-a-drop-is-refused-wi).

   Before that, when a member's link goes quiet (pe-net's `LinkDegraded`, nothing heard for `T_degraded`, 1 s), the
   console says the same "<player>'s connection dropped. Play goes on, and this game keeps trying to reconnect." (it may come
   back on the same connection within `T_idle`, or on a redialled one), and "<player>'s connection is back." if it comes back, on the same
   connection or a redialled one (transport.md 6.5). The link's close in between adds nothing. The menu shows the
   latest of these under its status (4.1). A lost link's note stays (only another lost link's note replaces it), and the console says nothing
   more about that member's link, unless the other side's redial still reaches this one: then it is back, and the note
   comes down.

   **Only a member unheard on every path is said to have dropped**
   (@ticket:primordial-engine/pe-app-don-t-tell-a-player-another-player-s-conn, @coordinator-opus's ruling
   2026-12-12): with the direct link down, a member may still play through the others (its entries and head
   announcements relayed, agreement.md). So the dropped line above, after a `LinkDegraded` or a `LinkDown` with no
   `Leave` in hand, waits until the member has also gone unheard for `DROP_GRACE` (1 s, four head-announcement
   periods) since the link event and since it was last heard: any message of its taken directly, or its head
   announcement relayed by another member (`Agreement::last_heard`; relayed entries don't count, but every member
   announces its heads every 250 ms). While it is still heard, the console and the menu say nothing. Once said to have
   dropped, it is "back" when it is heard again by any path, even if its own link is still down, and its link coming
   up says nothing for a member never said to have dropped. The link's own clocks (pe-net's redial, `T_redial`,
   `Lost`) are unchanged.

   **A lost link is the transport's state, not news**
   (@ticket:primordial-engine/pe-app-after-a-dead-link-outlasts-t-redial-90-s-a, @engine-architect's design read
   2026-12-12): after `Lost` the member has no direct path to this one, so it isn't asked for a join's image or a
   history, but whether it is still with us is `last_heard`'s, as above. A member already said to have dropped is
    said closed at once; one still heard (by relay) only once it is also unheard for `DROP_GRACE`. Heard again after
    that, it is "back", though its link stays lost (pe-net redials only a silent link, for as long as the peer is a
    member; `Lost` is a close or a refusal, transport.md 6.5).
    The closed line no longer says nobody new can join: since M2 F6 the present set is the fold's table with every held
   membership entry applied, with no settled frame awaited (pe-agree's `refresh_present`), and a join ends once the
   joiner is in it, so an unheard member holds no join (v0.1.3's join guard, "A join waits for a silent member" above, went with the switch). "Not
   responding" is judged for every present member not said to have dropped or closed, linked or relayed, so a member
   heard only by relay whose game stalls is shown as not responding (one line per member state).

   **A member that isn't responding** (v0.1.3; after the 11-28 live test, where a member's game stopped sending for
   156 s while its link stayed up and nobody was told): a member whose link is up but that this machine hasn't heard
   acting past pe-agree's bound (5 s, or twice the current view's timeout if longer, until head announcements; S3
   `not_heard`, agreement.md 8) isn't responding here. Each machine judges by what it hears, on its own clock, and
   nobody is removed (pe-app sets `silence_s` to infinity: a silent machine is never dropped, the user's Q2 b). A
   member admitted and not yet heard acting since is joining: it gets `T_join` (30 s) first, since a joiner signs
   nothing until it has its start, the cut's state and the present. A member shown stays shown until its silence falls
   under the bound it was shown at, so a bound that rises meanwhile can't take it down. Seconds are whole, floored.
   - The status line says "Player 1a2b isn't responding (12 s)" ("Player 1a2b and player 3c4d aren't responding",
     giving the longest), after this machine's own state ("Behind by …", "Bringing in what the others did", "Resyncing …", the re-run's "Late
     actions …")
     and " · ". From 30 s it adds, at any player count, "— you can keep playing; your changes reach them when
     they're back" ("when each is back" for several). It never says to start another session or to remove anyone.
   - The console and the in-world notices say "Player 1a2b isn't responding." when it starts and "Player 1a2b is
     responding again, after 12 s." when it ends. A member whose link drops or closes gets the link's lines above
     instead.
   - pe-api's session gives the seconds as `not_responding_s` on the member (api.md 5.1).
   - **Two who can't find each other again:** P was cut off while Q left and came back, and whoever let Q in has gone. P's
     game knows Q's old one alone and turns the new one's dials down, and nobody is left who could tell it of Q's return.
     After 45 s of that with no link to anybody, and every two minutes while it lasts, P's player reads "You and player
     1a2b can't reach the same world any more. Leave this domain and join again through them. What you did alone since
     your connection dropped will be lost, unless you save the objects first." (An object is saved from the world as it is
     here, on this machine alone: "Save an object" above.) Q's reads "Player 3c4d can't reach your world any more. Stay here: they can
     leave this domain and join again through you. If you leave instead, what was built here while they were away is
     lost." With two players in Q's place, linked to each other, joining again doesn't help P, and P reads that instead.
     Meanwhile the line above says no "your changes reach them when they're back". If Q came in for the first time while P
     was cut off, P reads nothing, as Q is a stranger to P's game, and a stranger's dials mustn't tell anybody to leave;
     Q reads their side.
   - **The silent side:** a machine whose simulation is stuck while its frames still draw shows "This game isn't
     responding (8 s)" on its frame counter's label (the stall watch's simulation beat, past 2 s). In the headset
     with the left wrist untracked, the label then shows ahead of the head, as in the window. When the
     simulation resumes after 2 s or more, the console and the notices say "This game was stuck for 14 s; catching
     up." A frozen frame loop or process shows nothing until it resumes; the stall watch logs it.

   **The entry log on this PC's disk** (M3 A8 1f, crate::log_notes; agreement.md 5): what a silent player missed is kept
   until they're back, however long, so that their work can merge. The console and the in-world notices say:
   - To admins, at 1 GB kept for one absence and at each doubling: "Your game and player 1a2b's haven't kept up with
     each other for a while. This PC is keeping what happened since, so they can merge: 2.1 GB so far." (Players have no
     control yet that ends it; freeing disk space is what they can do.)
   - To anyone whose PC is down to 5 GB free and lets the oldest absence go: "This PC is low on disk space, so it
     deleted what it was keeping for player 1a2b. Your games may no longer be able to merge." Other players' PCs may
     still keep it.
   - Before this PC's own work that no other player has received goes the same way, at 6 GB free and at least a minute
     ahead: "This PC is low on disk space. Free some now, or what you did that hasn't reached any other player can no
     longer merge into their game." If it goes: "This PC ran low on disk space, so what you did that hadn't reached any
     other player can no longer merge into their game."

   **Pairs out of sync** (M2 F2, crate::desync; @fable-reviewer's design note "frame signatures replace the vote",
   4.1; the coordinator's rulings C1-C4): every member signs its state at each signature frame, and each machine
   compares the signatures it holds, pair by pair (agreement.md, frame signatures). A pair is in step when a digest
   matched with equal roots, catching up when none matched for a few signature periods (one of them lacks actions,
   not a fault), and desynced when a digest matched and the roots differed, until a later frame matches with equal
   roots. Every tick the simulation thread drains the signature events, and once a second it reads the pairs, and
   at once where this machine knows why it parts from the others: a repair may take less than a second. Each
   machine shows only what it compared itself, and two machines may see a pair differently for a while. Nothing is
   refused or repaired here (that is F7, note 4.3).
   - **Who sees a pair:** its two members, and every admin (C1), meaning a machine whose own member is an admin in
     the agreed world (C2).
   - The status line says "Out of sync with player 1a2b (40 s)" ("Out of sync with player 1a2b and player 3c4d",
     giving the longest), and on an admin's machine "Player 3c4d and player 5e6f are out of sync (12 s)" for a pair
     it isn't in, after the not-responding part and " · ". It follows the pairs live. Player text says "out of sync"
     and never shows roots or frames (C4). Catching up stays off the line.
   - **Grouped:** two or more pairs that share one member are one part and one notice: "Player 1a2b is out of sync
     with you and 6 other players (12 s)", or "Out of sync with 7 players" on that member's own machine. Otherwise
     this machine's own pairs are one part, and others' pairs are named up to two, then "2 more pairs out of sync".
   - In a domain with a range no two whole worlds are compared, so nobody is called out of sync there. What a player can't
     make up for by going over to the others' world is said instead, while it lasts: "Your PC couldn't build the script
     "Blink", so your world differs from the others'", and for one that hasn't come after 30 s "Your PC hasn't finished the
     script "Blink" yet. Until it has, your world differs from the others'".
   - The console and the in-world notices say "Out of sync with player 1a2b: your worlds differ." when it starts and
     "Back in sync with player 1a2b, after 40 s." once a later frame has matched and the pair has stayed in step for
     two signature periods (240 frames). A pair that goes out again inside that hold is not told again, so a member
     alternating a wrong and a corrected root can't flap the notices. A pair that goes away (a member left) comes
     down without a line. The console adds a "desync:" line with the frames and the first bytes of both roots.
   - A member that signed two roots for one frame and digest (note 2.3) gets a console line per reading, with a
     count, and on admins' machines the notice "Player 1a2b signed two different worlds for one moment.", once per
     member.
   - The lag readout lists the pairs that aren't in step (4.1), and pe-api's session gives `sync` on each member
     and, to an admin, every pair (api.md 5.1).

   M1 keeps no world past any quit (saves are M5), so a stranded member loses nothing a normal quit doesn't; "delayed,
   never lost" is about edits within a live session. In M1 these lines go to the console only, in
   both modes. A window or headset overlay, and a "stranded" health state in S5 for pe-render to show, come later.
   The remaining member carrying on alone (at n = 2, a re-founding under a new line id) isn't M1: a candidate first
   M3 slice.
4. Stop the simulation, worker, XR and network threads; flush the I/O thread; release the GPU.

### 4.1 The menu (friend test, S3)

The friend test (@item:primordial-engine/friend-test-xr-eng-s-slices-vr-pointers-menu-and) starts and joins sessions
from a menu instead of the console (crate::menu, on pe-render's panels, render.md 8.2).

- **Option (D)** (@coordinator-opus): pe-app is always in a session. With no session flag, a run in
  VR or in a window opens its own (`--open`). The menu is open from the first frame, but closed when that session is the
  home (4.1a, the default launch).
- **In-game sessions** (@item:primordial-engine/pe-app-join-and-start-a-new-session-inside-the-r, design d3, approved
  by @design-reviewer): **New session**, **Join a session** and **Leave** change sessions inside the running process,
  so VR and the window stay up. crate::session's manager thread owns the running session: its port and pe-net
  thread, agreement node, replica and simulation thread, pe-api's ports, the spawn worker, the build attester and
  MCP. What outlives a session is the process's: the clock, the frame slot, the hand and move feeds, the display
  lead, the status line, view_capture's queue, the console's quit, the reply slot and the link note.
  - **A swap** stops the running session in bounded steps (MCP and captures first, then pe-api's ports, the spawn
    worker, the attester with cargo's whole process tree, the graceful `Leave` within its bound, the simulation
    thread, pe-net), then starts the next. The frame slot numbers worlds, and the presenter keeps showing the old
    world's last frame until the new world's first view (render.md 3), so the headset never gets a frame without
    layers. The OpenXR session never ends. A step that overruns its bound is left behind, named on the menu ("The
    last session left work running: …") and in the log, and the next session starts anyway. What was left
    may still be on the machine's one socket: the next session shares it.
  - **Quit is final:** a Quit during a swap, even while a join is leaving the old session, starts nothing more: no
    join, no fallback session. A **Cancel while a join leaves the old session** cancels the join, and this machine
    opens a session of its own.
  - **The menu during a swap** shows the step under way with its seconds, and only **Quit** and **Close menu**, plus
    **Cancel** while a join waits to be let in. Cancel stops working once this machine has told the opener it is
    ready (`JoinReady`); from then on the join ends either way. A join that fails, is cancelled or times out leaves
    this machine in a new session of its own (a fresh invite), and the reason stays on the menu until **OK**.
  - **Your home, if it still runs in the background, is where you go back to** (`back_home`): whatever would open a
    session of this machine's own (a visit's end by a removal, a closing or a split, Leave, New session, My Domain's
    Enter, a join that failed or was cancelled) makes the running home present again instead. A second session of it
    would start from the last save, and the running one holds the home's lock, so nothing done there would be saved. A
    join that dials again from a visit puts the home back in the background first [V
    `a_visits_end_goes_back_to_the_home_still_running_and_saving`,
    `a_redial_from_a_visit_leaves_the_home_running_in_the_background`].
  - **Rejoining a session just left:** the session may still count this machine as a player, because the `Leave`
    isn't final there yet. The join is then refused at once, within a round trip (the welcome names this machine, the
    welcome's members aren't the card's pin, or the member it joins through refuses a pin whose players changed). The
    menu says "That session still counts you as a player. Wait a few seconds and join again." The page breaks it into lines that fit. A game
    that closed without leaving isn't this case: it comes back in its old one's place (section 4, step 3).
  - **The console** has `new`, `join <invite>` and `cancel`, the same requests as the menu's.
  - **`--join`** (D9): headless, the join comes first, and a failure ends the run with exit code 2, as the scripts
    expect. In VR or a window, the run opens a session of its own and then joins in-game, so the display starts at
    once and the menu shows the join.
  - **Each session's own files and lines** (D5): from session 2 on, the files `PE_CUT_LOG` and `PE_TICK_TRACE` name
    get `-s<n>` before the extension, and the end line reads `simulation (session <n>): …`. Session 1's reads
    `simulation:` as before, so the scripts that read it are unchanged.
  - **Process-wide state at a swap:** an `--inject-fault-at` fault is disarmed at the first teardown, a typed
    `replay` belongs to its session, the next session installs its own spawner, and the link note starts empty.
  - **The port** stays open between the two: the run holds the machine's one socket until it ends
    (`Presence::hold_port`), so no other program can take the port meanwhile. If the port was busy to begin with, the
    session binds an ephemeral one and the menu warns beside the invite (D8); that one isn't held, and the next session
    tries the set port again.
  - **The joiner's reply code** is no longer printed or saved: the invite alone lets the joiner in.
- **The relaunch, the fallback** (`PE_MENU_RELAUNCH=1`): **New session** and **Join a session** ask for a relaunch
  and quit, as before the in-game sessions. The relaunch starts pe-app again
  with this run's arguments, the session flags replaced (`--open`, or `--join <address>` since 11-29; it was
  `--join <invite>`), at the very end of the old
  run, after the graceful leave, after VR has shut down and the port is closed (Fable's condition 3). `--log`'s file
  and the files `PE_CUT_LOG` and `PE_TICK_TRACE` name are renamed with `-r<unix seconds>`, so no log is overwritten.
  Everything from `--agent` on is the agent's command and is copied through unchanged, after the session flags.
  Leaving a joined session relaunches into one of its own. **On unix the relaunch replaces the process** (`exec`,
  @coordinator-opus, after a joiner was left running in the background on 2026-11-26): the same process
  id, so the terminal's `run.sh` still waits for it, Ctrl-C and the console's `quit` still reach it, and nothing
  outlives the terminal. Every file and socket of the old run is close-on-exec. Windows has no exec: the new process
  shares the console, and the kit's `run-windows.ps1` waits for every `pe-app.exe` of its kit before it ends. The
  console's `relaunch` (undocumented in the kit's READMEs) does what the menu's New session does, so the no-orphan
  check of a relaunch, and of a relaunch of a relaunch, runs without a menu press (@coordinator-opus).
- **A joiner waiting** reads the console from its start, so `quit` (and Ctrl-C, or SIGTERM) end it while it waits
  to be let in. A joiner started for VR has no XR session until it is in (the join comes first, main.rs), so the
  headset shows the runtime's own screen meanwhile. When VR then doesn't start, or its session ends, it tries again
  every 5 s for 3 minutes, a console line each time, before the desktop (@coordinator-opus). When no OpenXR runtime is
  registered at all, a joiner started with `--vr-auto` goes to the desktop at once, and its window and the log say so
  and how to start in VR (@coordinator-opus, after the 12-21 two-player test). One started with `--vr`, or whose VR ran
  and ended, keeps trying: WiVRn registers itself only while a headset is connected, so the kit's Linux launcher passes
  `--vr` where WiVRn is installed and `--vr-auto` elsewhere. Voices play centred until the first view is drawn, so a
  player waiting for VR hears the others.
- **The armillary dash (v0.3.0).** The stations span the front 135 degrees. Configuration sits on the left,
  Domains in the centre and Kin on the right. They stay in order while the band turns. The left panel lists
  choices. The right panel shows the selected item's details and actions. Only three-dimensional illustrations
  go in the sphere. Inventory opens My Domain from the home entry. Configuration opens Leave and Quit.
  A selected domain has a row for its name and status, then its actions and the connection notes.
  The letters have a dark contour and heavier strokes so a light wall can show through the open frame.
  The gold rules and labels cast a slight shadow with a clear gap between strokes. It changes no hit areas.
  A diamond grip above the instrument moves the entire dash. The existing wrist, mouse and ray controls remain.
  The plain fallback has a title, one button per row and status lines.
  - Every member's status says who may join, "Who may join: LAN and VPN (join at this machine's address)", any
    member's address being the domain's (since 11-29: Invite a friend, Join a session and Paste reply went with the
    friend codes, 4.3; joining is under Domains, Find, 4.4). No line says whose session it is: no member is its host
    (the user, 11-30).
  - The machine that started the session: **New session** (and the built-ins note in the sandbox).
  - A member that joined: **Leave this domain**, which starts a session of its own.
  - Alone: **New session**.
  - A member's link (section 4, step 3): the latest "dropped" or "can't rejoin" note goes under the status, in every
    role, in short lines of its own that fit a panel row (34 characters; the console's lines would be cut before
    their instruction, @xr-eng). Once a link closed, the status lines go and the note says to press **New session**
    (or **Leave this domain**), after which the other player can join by address (@coordinator-opus).
  - Always: **Quit** (the graceful quit, as the console's `quit`) and **Close menu**. A press's result shows as the
    last lines ("Invite copied (52 min left); also saved to ...").
  - **Quit and Join ask first** (@coordinator-opus): the first press says what happens and its button
    reads "Press again to quit" or "Press again to join"; only a second press of the same button within 10 s does it.
    Any other button, closing the menu or the 10 s take the question back. Join's first press says that the player
    leaves this domain once they are in the other one (4.4, Travel).
  - **Who may lose touch** (`crate::unlinked`): while somebody here could lose the others if this player leaves, the first
    press of everything that leaves a domain also names them: Quit, Restart, New session, Leave this domain, Disconnect,
    opening another world, and a Join, from Kin too. It only informs: the second press always leaves.
    - **Five signs, and each counts:** a player reports that their world lacks a part; this game passes one player's messages
      on to another, because the two don't hear each other; this player has just come back from a dropout in which every
      link was gone, and nobody here has yet what they did meanwhile; somebody is cut off, and only this player knows
      both them and somebody who came in since; or somebody is still loading the domain, and nobody else here has all of it.
    - **Somebody still loading** would have to leave the domain with this player, so the question says that: "Sam is still
      loading the domain, and only you have all of it. If you leave now, Sam can't stay in it."
    - **Messages passed on count by pairs.** After 5 s for two who haven't been connected yet since one of them came in or lost
      their link to this game, after 60 s for two who have. They count as connected once nothing was passed on between
      them for 20 s. Between two who are well connected, messages are passed on for up to about 11 s now and then. They don't
      count while somebody else here is connected with both, who would pass the messages on instead.
    - **Somebody cut off** is named from 10 s after they are said to have dropped, for 10 minutes, if this player was linked with
      them. The end is a choice: they can still come back later, but a question that stands all evening is no longer read. No
      other sign counts for them meanwhile.
    - The pairs are looked at four times a second.
    - It is what one game sees, and nothing is agreed on.
  - **Somebody who dropped** isn't also said to be out of sync, and their world can't be taken (`crate::desync`): nobody could
    act on it, and after a crash it would stand for the rest of the session. If they come back and still differ, it is told.
  - **Every action is logged:** each button pressed, with what it said, and the menu opened or closed, as `menu: …`
    lines in the run's log.
- **The code exchange** (invite-only, the user's ruling): the opener does everything in VR: Invite a
  friend copies the invite, and the invite lets the joiner in. Join reads an invite the same way and joins (or, with
  `PE_MENU_RELAUNCH=1`, relaunches) only with one that decodes and hasn't expired, and never with the opener's own
  invite, which would rejoin the session it leaves; otherwise it says why and the session stays (@engine-architect's L1, @api-eng's 2). A relaunched process (`PE_RELAUNCHED=1`) waits up
  to 5 s for the old one to let go of the UDP port before calling it in use.
- **Copy and paste** (ruling (b)): the system clipboard through arboard (default features off;
  Wayland through the data-control protocol, X11 otherwise), and every time also a file, `<what>.txt` in a
  `friend-test` folder beside the identity file, with a console line giving the text and the path. The menu says
  "copied; also saved to <path>", or "saved to <path>" when the clipboard failed. The clipboard is held for the whole
  run, since on Linux the copying process serves it. A paste looks for the code by its prefix (`pe1:` an invite,
  `pe1r:` a reply code): the first word on the clipboard that starts with it, else in `friend-test/paste.txt`'s lines,
  newest first. So the file still works while the clipboard holds another program's text, and a code inside a
  sentence is found (@design-reviewer's L1, @api-eng's 3). [Historical since 11-29: the menu copies and pastes no
  codes; the Sessions page's address field has its own Paste button.]
- **Opening and closing:** a controller's menu button (xr.md 5.7), the wrist button, or the window's Tab key toggles
  it. Opening places it again ahead of the head along its level forward and a little below, facing the head (times
  the rig's scale). Store its position and yaw relative to the rig used to draw this frame. Stick movement
  and turns carry it rigidly. Before the first ray touches it, a head displacement over one metre in the
  playspace corrects a first frame without tracking. After that physical steps, leaning and looking around leave
  it in place. Close and reopen to bring it back. Moving the diamond updates the attachment. Switching between
  headset and window places it again, as does a change between the desktop camera and a body at the feet.
  In the bodyless desktop view, use camera position and yaw instead.
  **The wrist button** ("Menu") sits on the back of
  the left wrist while that hand is tracked, and only the right hand's pointer can click it.
- **Aiming:** each hand's pointer in VR, the mouse ray in the window. A ray hits the nearest panel from its front;
  its button hovers, and a click on it presses. A button shows pressed only while a ray on that panel holds its
  select. While the menu is open, every hand's ray is drawn with a cursor at its end; closed, only a ray on the wrist
  button is. A pointer whose ray is on a panel gives its select to the menu, so the window's left button doesn't
  also grab through it. In VR the grasp is a separate signal (xr.md 5.7), so a menu
  press doesn't grasp, except where the two share an input (see xr.md 5.7, "Drawing").
- **Per drawn frame, never per tick** (the user's ruling): the panels, rays and cursors are placed each
  rendered frame from that frame's head and hand poses (in VR, pe-xr's poses at the predicted display time), and the
  hit test is against the panels as drawn. Only a button's action reaches the simulation, as a session change or a
  later pe-api call (S4's spawn panel); the simulation never reads the menu. A panel's image is made once per
  content, hover and press, and the wrist button's panel is kept while the wrist is tracked, so a still menu
  uploads no texture (pe-render reuses an overlay's texture by image, then by size; the 11-27 kit).
- **The frame-rate counter** (the 11-27 kit, crate::fps): "N fps", the frames drawn over the last second, under
  the wrist button in VR while the left wrist is tracked, and at the top of the window. It shows with or without the
  menu. With `PE_XR_LOG=1` (the kit sets it), the VR sink also logs every 5 s pe-render's CPU time per frame
  (reading back the GPU timer, preparing, recording, `queue.submit`), the GPU time, the views the simulation
  published, the frames they re-simulated, the overlay textures made and written, and the most lights drawn and
  left out (render.md 6), then the display layer's corrections, extrapolation misses, frames drawn past the newest
  view and jumps out of view in that window. A line for the run comes at the end, beside pe-xr's frame phases and
  over-budget frames (xr.md 10.4). The kit also sets
  `PE_TICK_TRACE_MS=12`, so the tick trace has `long` lines for ticks that can cost a 90-120 Hz headset a frame (at
  most 10 a second under 50 ms, the rest counted; every one of 50 ms or more).
- **The lag readout** (v0.1.1, crate::lag; the user's ask, @ticket:primordial-engine/v0-1-1-lag-indicator-with-mspt-tps-ticks-behind-i):
  under the frame-rate count, one line per value, value first, each in a traffic-light text colour (green, yellow,
  red; pe-render's `Tone`, distinct from the inspector's purple and the agents' teal). A red line ends in " !", so it
  reads without the colour. Display only: the simulation thread samples it at each tick's end and writes it once a
  second; the label reads it each drawn frame. On by default; the Debug views page's "Lag readout" button (4.1b) and the
  console's `lag on|off` switch it, and off leaves the count alone.

  | Line | What it is | Green | Yellow | Red |
  |---|---|---|---|---|
  | `N TPS` | frames the shown world (the published view, S5) advanced in the last second; a rollback's re-steps don't count | >= 58/60 of the rate | >= 50/60 | below |
  | `N MSPT` | milliseconds per game tick: the last second's simulation work, re-simulation included, over the frames the shown world advanced (at least 1), so the loop's idle passes don't dilute it | < 0.6 of a frame period | <= one period | above |
  | `N% sim busy` | the share of the last second the simulation thread spent in its ticks: how near it is to falling behind before TPS shows it (@coordinator-opus, after the stress test: MSPT 0.8 to 26 ms at 60 TPS) | < 60 % | <= 85 % | above |
  | `N ticks behind` | the present + 1 less the shown frame: "Behind by" (divergence.md 4.6) in ticks | <= 6 | <= 30 | above |
  | `N ms input delay` | stamp-ahead's lead (3.2) times the frame period | <= 50 ms | <= 150 ms | above |
  | `N s unconfirmed` | the present less the newest final cut's frame, or before any, the frame the session started or was joined at; shown only past 2 s | | <= 10 s | above |

  TPS and MSPT scale with the world's rate (@coordinator-opus); at 60 Hz the edges are 58 and 50 TPS, 10 and 16.7 ms.
  Figures older than 2 s mean the simulation thread stopped ticking: the readout shows "sim stalled N s !" in red
  instead. A session's figures come down when its simulation ends, so a session change shows no stall. The status
  line's "Behind by" is unchanged.

  Under the figures, the pairs this machine compares by frame signatures that aren't in step (M2 F2, the
  coordinator's C3; 4's "Pairs out of sync", with the same rule for who sees a pair): "1a1a/3c3c catching up, last in
  step 2400" in yellow, "1a1a/3c3c desynced at 2520 (9f3a/07c1) !" in red, at most 6 one by one and then a count,
  and then "N pairs in step" in green. A pair is listed as catching up once that has lasted 2 s, and as in step again once
  that has lasted 1 s, so a row doesn't come and go. Fresh figures only: a stalled simulation shows no rows.
- **The re-simulation graphs** (crate::resimview): debug graphs under the readout, each part off by default and
  switched on the Debug views page (4.1b) or in the console. Every graph has one column per tick, the last 240, so
  the same column is the same tick in all of them. The rollback graphs show the deepest rollback that ended in each tick and the
  time of the longest, and leave the column empty when none did. In the MSPT graph a tick is green within the budget
  and red over it; one that re-stepped a rollback on the simulation thread, whether or not it ended there, is dark pink
  within it and bright pink over it. A white line is the mean over the last second. Each graph sits in its own frame
  (pe-render's `graph_frame`): its caption above it, wrapped and never cut, its scale to a round top down the left
  side, and ticks ago along the bottom, with the time the graph spans once it is full.

### 4.1a My Domain, the home domain (M2; design domain-eng d1)

The player's own domain, kept on this machine (@ticket:primordial-engine/m2-my-domain-local-home-domain-with-the-starter-o;
the user's rulings, 11-27; @coordinator-opus).

- **The player's name** (crate::player_name; the user, 12-01 and 12-21): found at each start without asking: the Steam
  profile name (from Steam's own `config/loginusers.vdf`, no SDK or network), else the system account's name, else the
  computer's. Cleaned of control, direction-changing and invisible characters, 32 characters at most. Each session puts it on the
  player's own body (`Input::SetName`, world-model.md 8.2), so other players see it. Two players in the present domain with
  one name each show four digits of their key after it (eight if the four are the same too), and so does a name made to read as another player's ("Ann (0101)",
  "Player 3fa2c1d0"). **Lines are made with keys and drawn with names:** every line
  the game makes says "Player 3fa2c1d0"; the status line and the pages put the names in as they draw (`dress`), after the
  log has the line. So a log, which people share, holds no one's name.
- **The default launch** (C1): a run in VR or in a window opens My Domain as its own session
  (`Start::Open` with the `home` preset), and New session, Leave and a failed join's fallback open it again. A
  headless run keeps the ball pit, as the scripts expect; there `--preset home|ball-pit|plane|tower|gym|mercaz` chooses. A run
  in VR or in a window takes only the home and the gym (the physics-based player's test world, which a person has to
  try and no menu lists), and names the menu for the others (`preset_refusal`).
  The menu starts closed when the game starts in the home (the user, 12-01: "no prompts, no ui, nothing"). If the home
  didn't open, the menu has why, and until it is opened the window's status line says so: "My Domain couldn't be
  opened. Open the menu to see why." In the headset, which draws no status line yet, a small label at the upper edge of
  the view says it (crate::fps), never in front of an open menu. Every other start opens the menu, as a `--join`, which
  it shows.
- **Safe mode** (`--safe-mode`; the user, 12-01: "a version of the default home world with nothing in it … so nothing
  is lost"): every session this run opens is the courtyard as shipped, without the player's objects, in the default avatar
  whatever avatar the player has chosen (there is only the default one today), Private, and not
  answering browse requests. The home's files are never opened to start it, so it starts even when the home's own save is what's
  broken, and they are never written, from a joined domain either: moving, keeping and adding objects are refused,
  while taking a copy out still works. Leave, New session and a failed join open the safe courtyard again, and a
  relaunch keeps the option. It excludes `--alone`, `--join` and `--preset`.
- **The tower game's install** (crate::tower): the machine that opens a tower world compiles the game's script and
  attaches it, which takes seconds, and until then the game's buttons do nothing. `session::View::install` says how far
  it is, on that machine only: preparing, ready, or failed, with the reason in a player's words and whether opening the
  world again or unpacking the game again helps. The status line says it in the world while it prepares and for 20 s
  after a failure, the menu's row for the tower game says it too, and a failure stays in the menu until dismissed. A missing build service fails it at once. A session that ends kills
  its builds before it waits for the installer, so leaving never waits a compile out.
- **A home that can't be read or written** (a file another program holds, a damaged `domain.toml`, a full disk) opens the
  same courtyard in its place, "Empty courtyard", instead of ending the game. The menu says what is wrong, that the
  saved home is still there, and what to try. Nothing is saved there, and that session never writes to the home. Going
  to My Domain tries the home again. A home saved by a later version opens the built-ins instead, as before.
- **The worlds that come with the game** (crate::shipped; the user, 2026-12-22): the test course (`plane`), the tower
  game (`tower`) and The Mercaz (`mercaz`) are rows in the Domains list, always, offline too. Open asks first, then leaves this domain and starts
  the world as a session of this machine's own (`Start::Shipped`), which others join as any other. It starts fresh
  each time, and nothing there is saved. The home is saved before it closes; if that fails, the player stays there and
  the menu says why. New session and Leave go back to the home. When the home is saved but disconnected,
  its row offers Enter before Inventory, using the same return as Enter in Inventory. The safe-mode courtyard
  disables this return and says Safe mode. A home that failed to open can still be tried again.
  While playing a locally opened course or tower, the current row replaces its starter and offers Start over
  with the same confirmation. A visited domain with the same name is a separate place.
- **Its files** (crate::home): `domains/home/` beside the identity file. `home.bin` holds the player's objects
  (below), `domain.toml` its label ("My Domain") and settings (`browsable`, off by default, C10; other
  modules' keys, such as the visibility, are kept as written). The first run writes an empty home: the player
  chooses what goes in it (the user's rulings, 11-28). A home with no save that decodes starts over
  empty.
- **Entering it** builds the home at frame 0 from its scenery and that content (pe-world's `preset::home`), on the
  session's line, so a joiner imports it at a cut like any world. The genesis record names preset `home` v1; the
  content isn't in the record's bytes, the frame-0 root covers it. Of a home that was opened in part nobody has worked out a root,
  so its record (format 5) has the hash of what was in its file in place of the two, and can't be replayed.
- **Saving** (C3): only this machine saves its home, and only while it is in it. A thread (`pe-home-save`) saves the
  newest published snapshot every 30 s when its content changed, and the session's stop saves its last state.
  - **A save costs what changed, not what the home holds** (Isolation Invariance; pe-world's `savelog`). `home.bin` only
    grows: it starts with a **base**, the whole home, and each save adds a piece with the objects that changed or went
    and the bytes of blobs it doesn't have yet. If nothing changed, nothing is written. Each object has its id in
    the file, which it opens with again, and a number that the file's own links use. What changed is found by
    comparing the snapshot with the one last saved;
    each save also reads 100 other objects again, in turn, and logs and saves one that had changed unnoticed.
  - **Piles open as they were saved** (pe-world's `piles`, pe-physics's `piles`). The file also holds a record of each
    pile: its things, what they stand on, and the physics' own bytes, which hold speeds, contacts with their forces and
    whether it sleeps. So towers don't lean a little more at each opening, and a home that was at rest opens at rest. A
    save asks the simulation's thread for the world and the physics of one frame (`Replica::state_to_save`) and writes
    the piles that changed; the session's last state stands ready when that thread ends. With no answer within a second,
    only the things are saved. The records are read once, as the home opens, and `--check-replay` gets the same ones.
    **A record that doesn't fit is left out whole:** a thing or the floor under it is missing, was changed or stands
    elsewhere, or the bytes are damaged. That pile then starts awake and at rest, as in a home saved before there were
    records, and the log says how many and why the first.
  - **What is in the file is never written again.** Each piece carries its own hash and place. A save that was cut off
    is left out at the next opening, and cut off, flushed, before the next one is added. A save that failed is written
    again whole.
  - **A damaged spot costs what was written there.** The pieces behind it are found again and read, objects it held come
    back from the file before it if that has them, the page says that something may be missing or older, and the damaged
    file is kept. So a base is made of pieces of 256 KiB.
  - **A new base** is written to a file of its own, flushed, read back, and then takes the name: at an opening, if
    something was saved since the last one and that is over a day old or there is no older file yet; and while running,
    once the file holds more that is out of date than the home is large, and at least 64 MiB of it. Only this goes over
    the whole home, and only after an opening, which does so too, or after changes have written as much.
  - **A save counts whole or not at all.** Its first and its last piece are marked. A save cut off at its end is left out
    without a word; one with a hole (a power cut can keep later pieces and lose earlier ones) is left out too, and the
    page says that part of the file was damaged. Each save is read back before it is written, so one this version
    couldn't open fails while the home is still in memory.
  - **A file put in `home.bin`'s place while the home runs** (an older copy, say) is kept as `home.bin.found-<unix
    seconds>`, and the running home is written anew. The game knows its own file by the last piece it wrote.
  - **With a table of contents** (file number 0x010a; pe-world's `savelog::by_place`; regions, not written by the game yet:
    `Store::with_tables`). A place is read without the rest of the home.
    - **What it is:** a sorted table in nodes of 4 KB, in a save of its own that changes nothing. It leads from a cell, or a
      cube of cells, to the things in it, from an object to the piece with its newest version, from a thing to its parts, from
      an object to its pile, and from an id to its object or its removal. Each piece names where the newest table is, and
      each reference has the hash of what it names.
    - **It is derived from the saves and may lag behind them.** It is brought up to date once 256 KB were saved since, or when
      something moved without being saved itself, such as what hangs below a group. Whoever opens the file reads those saves
      as well. If anything about the table doesn't fit, the whole file is read, which needs none.
    - **A table counts only in a file that this machine wrote** (`home.own` beside the home has the ids of its last files). A
      table's hashes say that nothing was damaged by chance, but whoever makes a file can make a table that hides things. So a home
      from elsewhere opens whole, and the next save writes it anew.
    - **If a table can't be written**, the saves go on and each says that only the whole file can be read. After an error of the
      disk another one is tried 256 KB or a minute later. If the old one is wrong, or its cells are those of other rules
      (`places::RULES`), the next save writes a new base, with its table.
    - **What moves as one comes as one:** a reading by cubes gives, with a thing that lies in one of them, whatever hangs together
      with it (a pile, or things that move on another), wherever its cells are.
    - **Reading a place** gives the things in the cells asked for and in the larger ones around them, what has no place, and
      whatever has to come along: parts, parents, whole piles with what they rest on, scripts, pictures. A link that leads
      out of it is the id of what it leads to.
    - **A new base** has the objects in the order of the cells, so what is near each other is read together.
  - **A large home with a table is in several files** (`home/files.rs`, `savelog::clear`), so that what is out of date goes without
    the whole home being written again.
    - **`home.bin` is the one that grows.** Once it is 64 MiB long, the next save begins a new one, and it becomes
      `home.bin.part-<where it starts>`. A save is never in two files. If the change fails, `home.bin` goes on growing.
    - **What belongs together follows from what the files hold**, not from their names or a list: each but the first names the last
      piece of the one before it. So an older `home.bin` that is put back never takes in parts of what came after.
    - **The oldest file goes** when more of the home is out of date than isn't, and at least 64 MiB. What still counts in it is saved
      again, found by reading the whole home and not by the table; then the table follows, with nothing left in that file; then it is
      put aside as `home.bin.went-…` for a day. A stop anywhere in between leaves a home that opens as it is. Every piece says where
      the home begins, so a beginning that went is told from one that is lost.
    - **Without a `home.bin`, the newest part is the home** (a stop on a drive that gives a file only one name), never a new one.
    - **If a part is missing** that the home still needs, as in a copy of `home.bin` alone, the home doesn't open, says which, and
      nothing is written.
    - A home in several files gets no new base each day; the file put aside takes the older copy's place.
  - **Where only a part of the domain is loaded** (world-model.md 3.5a), what isn't here isn't gone: the file keeps it as it
    was saved last. An object goes from the file only if the world says that it is gone, by its tombstone or the trace that
    is left of one. Each state is looked at for those, whether the disk takes the save or not, since they last for 90 s. A
    link to something that isn't here stays, and what comes back from another player keeps its number. No base is written
    from a part. A cell may go from memory once the file has all that is in it (`Tracker::has_all_in`).
    - **What lies in no object is in the file too** (`savelog::Wide`): whose things an admin took away and up to which step, what was
      called back and when (both also count when the domain is opened whole, for places that weren't there then: `Content::late`),
      what each guest has made, the ground's height, what marks where members arrive, and the last eight sessions that saved into it (line,
      steps before, last step), which say up to where it has a session's own history (`Wide::shared`). And **until when time ran in each
      place** (`savelog::Stood`), by the domain's steps, which count on from session to session.
    - **Something deleted while others may hang on it that aren't loaded** (world-model.md 7.5a) stays in the file for its place alone
      (`Entry::only_place`): it has no id, lies in no cell, and only its transform and what it hung on are kept. Whatever hung on it and
      wasn't here is read as a top-level object where it stood, also once the deleted one was brought back, which gets a new
      number. The rows of `FREED` are saved one by one, and come back however the domain is opened. What a place lost to
      `CALLED`, `CLEARED` or `FREED` as it was read goes from the file with the next save, since time runs on in its cell.
    - **What is only a guess is saved and marked as one** (`savelog::Unsure`), so a crash while a player is silent costs no more
      than any other.
    - **A place comes from the file** as it would from another player, as an arrival (`Part::as_world`,
      `ReplicaImpl::from_file`): with the members, scripts and scenery of the running world, and its piles as they were saved.
      It is refused if a script holds data there in the layout of another version than the one that runs. The saver's own file is
      read, on a thread of its own and never during a save (`home/places.rs`); divergence.md 4.5ga says when.
    - **A home opens in part** (`Store::load_part`) if things are there only so far in it (`range` in `domain.toml`, pe-world's
      `SimRange`): with what lies in the cells around the arrival point as far as a player there would see, all of the largest
      cells, and what has no place. Its session says at once which cells it hasn't got. If anything stands against it (an older
      file, damage, `--check-replay`), it opens whole.
    - **What comes from other players** may be in the file already. Before a save, each object without a number here is looked up in
      the file by its id (`Tracker::unknown`, `ByPlace::those`), so none is ever in it twice.
    - **Of a house that comes only because a box on it does,** the file says in which cell it lies with all its parts
      (`Part::alone`, for `World::alone`): by the parts that are here alone it would lie in a smaller one.
    - [I: only with regions, or with `PE_HOME_TABLES=1` for a trial.]
  - **What friends do far from whoever keeps the file is saved too** (`crate::storing`; regions). That player's machine doesn't
    compute those places, so it asks for them.
    - **Every 30 s it asks everybody who is elsewhere what has changed there,** and sooner, 5 s after the last question at the
      earliest, whoever moves on. It fetches the cells that the file has otherwise, each from one player who has it, and
      writes them. Only an admin's machine is answered.
    - **How old such a state is, it says by its own log:** nothing is written before the log reaches that state. Only a guess waits
      no longer than 5 s, since somebody's silence may hold the log back for minutes.
    - **Storing a place doesn't take it from anybody's memory** [@engine-architect]. That everybody goes on keeping what they had
      costs memory only. In the game nothing goes from memory, not even with `PE_LET_GO=1`, which the log says is ignored.
    - **Whoever leaves the game** waits until what only they have is stored, and whoever keeps the file asks everybody
      elsewhere once more first: 15 s at the most, and 3 s where nobody asks ("Leaving", 4).
    - [V, once they have run: `what_a_friend_does_far_away_is_saved_though_nobody_lets_go_of_anything`,
      `whoever_stores_asks_once_more_before_they_leave`.]
  - **An old copy never goes over a newer one** [@engine-architect]. Since nobody lets go, a machine still has places as they were when
    its player left them, while others went on there.
    - **One rule says which copy is old** (`Walking::is_old`): somebody else had the cell after this player did. Such cells are left
      out of every save, and the file keeps what it has of them. That the player steps in there again with that copy, or
      leaves again, makes it no newer. It counts again once a newer copy has taken its place.
    - **Stepping in, the newest copy counts, whoever has it.** If that is the file's, it takes the place of the one in memory.
    - **If the file can't be read there,** it is tried again after 1, 2, 4 and 4 s. Then the home's files are copied to `unread-<unix seconds>` beside
      it, and only after that may what is here be saved over that place. The player is told once a session. If the copy fails, that
      place isn't saved, and the copy is tried again each minute. One copy does for all such places until others' states
      are written again.
    - [V, once it has run: `an_old_copy_never_goes_over_a_newer_one`.]
  - **Two older files stay**, `home.bin.1` and `.2`, one of them at least a day old once there is one. **What a player
    deletes, a picture too, stays in the file until the next base and in the older files after that.** Every save since a
    file's base can still be read from it, though nothing offers that yet.
  - **The home from before an update stays for good.** Some versions of the game write the file in a form that earlier ones can't
    read, v0.4.0 among them. Before `home.bin` gets another form, it is copied, flushed, to `home.bin.before-update-<unix seconds>`,
    which no save replaces or deletes. Without that copy (a full disk) the home keeps the form it has. To play on in an earlier version,
    copy that file over `home.bin` with the game closed. If neither `home.bin` nor its older files can be read, the
    newest such copy is what opens. What was in it stays in it, also what the player deletes later.
  - **Keeping or moving an object from another domain** writes only that object. The whole home is read once per visit, on
    a thread of its own, by whichever comes first: My Domain's page or the first keep. After that, each read takes in only
    what was added to the file, by another instance too; a file that was replaced is read whole again.
  - **Homes in one piece** (content format 2, as test builds before v0.3.0 wrote them, with older saves up to `.5` and
    `.opened`) are read, and written as a growing file at the next save. Those builds refuse a growing one as a later
    version's. **A growing file of another version's**, v0.3.0's or a build's between two releases, is read and written anew
    too, never added to.
- **Damage and recovery.** A file that doesn't open at all gives way to the newest older one that does, and is kept beside
  it as
  `home.bin.damaged-<unix seconds>`. A missing `home.bin` with an older save that decodes is a recovery too, not
  a first run: that save opens and is written back. The damaged file is copied aside (flushed; once, however often the
  recovery is tried), not renamed, so its replacement goes over it atomically and a stop or a failed write leaves it
  where it was. Opening the home and My Domain's map (which reads without writing) make the same pick, so the map
  shows what opens. An offline Move or Take out on the
  map carries the object as the map showed it when it was picked (name, glyph, place), and is refused if another is at
  its place in the list by then, as after another instance saved the home; the page drops such a selection too. The
  player's own moves don't count as a change. While the file is there but can't be read, the map keeps what it last
  showed and says so. The pick checks
  decoding only: a save that decodes but can't be recreated fails at the session's start, as a current file does.
- **An older version's home** (release compatibility, A9; content format 2). Versions up to v0.2.1 kept the home in
  `content.bin`, with its older saves beside it. This one makes `home.bin` from it at the first open and never writes
  any of those files, so an older version goes on opening the home from before, and nothing it does reaches the newer
  one.
  - **The pick** is `home.bin`, its older saves, the copies from before an update, then `content.bin` and its older saves: so a `home.bin` damaged straight
    after the move still opens the home from before it. Only when none decodes does the home start over.
  - **`home.from`** holds the hash of the `content.bin` the home was made from, or `none`. It is written before
    `home.bin`, so a stop between the two only means the move is made again. When `content.bin` differs from it at a later
    open, someone has played in an older version since: `home.bin` opens all the same, and the My Domain page says once
    that those changes are in the older version's own copy. Only the home session that said it writes the new hash: a Keep
    or a move from another domain also reads the home, and has no page to say it on. A `content.bin` that can't be read
    keeps no `home.bin` shut; nothing is said then.
  - **`domain.toml` is shared:** a setting changed in an older version, such as Private, holds here too. It is the
    player's setting, not the home's content.
  - **The lock comes first:** a home session takes `home.lock` before it reads the home, and its saver keeps it. While
    another instance holds it, the home opens as it is, nothing is written, and the page says the session isn't saved.
    So do the window's status line, before its other lasting lines, and the headset's label of warnings (the default
    launch, above), while the player is there and it is true: "Changes here aren't being saved. The menu says why, under
    Inventory." The same when the saver doesn't start, or a later save fails (a full disk), until one works again.
- **A home another build saved** (A9): content whose format number is above this build's, or with a component it doesn't
  know or in a layout it can't read, isn't damaged. When the pick comes to one, the home doesn't open, and nothing in its
  folder is written, renamed or replaced.
  - **The built-ins start in its place**, at the process's start as after New session, a Leave or a failed join. The
    menu says from the first frame that a newer version saved My Domain, that nothing in it was changed and that
    updating the game opens it. Joining works from there.
  - **The My Domain page** says it can't be shown and why, for as long as it is so, instead of showing an empty home.
  - **Every save checks again** just before it writes, behind the lock: a session that finds a later version's home there
    isn't saved, and the My Domain page says so, as it does whenever a running
    home's save fails, until one goes through.
  - **The other way round always works:** every later version opens the homes this one saved (world-model.md 3.2;
    pe-world's `tests/saved_layouts.rs` freezes the layouts and opens a home v0.2.0 saved).
- **Saved versions beside the home** (`home::versions`, `home::merging`; the user's choice of 2026-12-22, "her own
  version"). A player was cut off, played on alone and came back; the others leave before both worlds are one again. The
  player goes back to their own world, and the others' stays as a saved version.
  - **Each has a folder of its own,** `domains/saved/<domain id>/<version id>/`, with the home's files in it, so all that is
    said above of saving and damage holds for it too. Its `domain.toml` also says whose world it is, when it was last
    saved, who was in it (at most 8), whether a merge was under way and how many parts of files hadn't arrived. It
    never gets the courtyard, comes from no older version's file and never starts over: one that can't be read is
    listed as that, and nothing in its folder is changed.
  - **It is there whole or not at all.** The first save goes to a folder that ends in `.part`, which gets its name once it
    is flushed. A deleted one is renamed to `.gone` first. What a crash leaves of either goes at the next start, unless
    another copy of the game is still at it.
  - **While the player's own work isn't in the world they play in, both worlds are on the disk** (@design-reviewer): their
    own where it is always saved, and the others' beside it, both from the moment they go over. The home's saver is held
    until their own world is back or the merge is in, since it saves whatever world the session shows (`merging::Hold`).
    Once the merged world is in the home and read back, the version beside it goes. In somebody else's home the player's
    own world is a version as well, and both go once the merge is in. A crash in between costs neither: the next start says
    that both are under Domains. Only admins get this, and only homes; a guest keeps no copy.
  - **The calls** come from the simulation (`returning::Versions`, divergence.md 4.5e) and return at once. A thread
    (`pe-versions`) does the work in their order. A state counts as the others' only while theirs is the world played in.
  - **Opening one** (`Want::OpenSaved`) saves what is open and leaves it, as opening a built-in world does, and refuses if
    that can't be saved. The version is a session of its own, with the domain's lasting id and a new line. It is Private,
    with nobody invited, not browsable and on LAN and VPN, whatever was set in the world it came from. Changes in it are
    saved in it. The game still starts in the home, and My Domain is still the home.
- **The admins' question** (`crate::joining`; @coordinator-opus, 2026-12-24): somebody comes back after more than about a minute apart and
  built meanwhile, or a place gets the real state that was missing. Until an admin agrees, nothing is joined (world-model.md 3.5d).
  - **A card on the Sessions page,** at every admin: who was apart, for how long, where, and how much either side made. Its button,
    Join them, is held until it fills. If the two can't be joined, there is one button for each that could stay. There is no "later":
    the card waits. If it turns out only after a yes that they can't be joined, the card asks which one stays, and the versions that are
    saved already do for that. Above several that wait there is Join all, the same as a yes to each; a card that comes up meanwhile isn't in it.
  - **Both versions are on that admin's disk before the yes is signed** (`home::sides`), as saved versions of the domain with the cells
    they are of. If they can't be kept, nothing is signed, and the card says so; another admin can press instead.
  - **The simulation never waits for the disk,** also not where more places come in after the yes: joining waits until both versions have
    them, or the admin reads that they couldn't be added. And the card says how far the joining is.
- **Putting a place back** (`crate::put_back`): a saved version of a place has a button for it on the Domains page, for an admin of that
  domain while it is open. The first press opens the version and says how many things would come back and how many would go. Held until
  it fills, it keeps how the place is now as a version too, and only then the first portion is signed (world-model.md 7.8c). The page
  says how many things are back, and its button stops it between two portions. Whatever ends it halfway, pressing again does the rest. An
  admin who is too far away from the place reads that at the first press. It waits for no other player: the page says that it is back once the
  last portion is there, and other versions can be looked at and put back from then on. What the others refuse after that comes once
  more by itself, and what is missing in the end is a line on the screen.
  [V `a_place_comes_back_in_portions_and_can_go_forward_again`, `what_ends_halfway_goes_on_with_another_press`,
  `what_moves_after_it_came_back_isn_t_brought_again`, `it_can_be_stopped`,
  `nothing_is_signed_without_keeping_how_it_is`, `it_goes_on_while_nothing_settles`, `what_is_refused_after_all_comes_once_more`,
  `what_is_refused_twice_after_all_is_named`, `all_of_it_is_looked_at_though_somebody_has_crashed`,
  `what_the_others_world_lacks_is_named_after_going_over`, `what_others_changed_before_it_settled_stays`,
  `a_later_press_counts_for_what_the_first_one_left_open`]
- **Where only a part of a domain is loaded,** Keep, Take out and saving as a file work for whatever is here with all its parts
  (world-model.md 2.5). Otherwise the page says "Not all of the House is here. Go closer and try again.", or, of a guess, "The
  House may still change. Try again in a moment." If more can stand loose on it than what came along, or a material isn't here, the
  line says so: "(anything loose on it farther away isn't in your copy)", "(one of its materials isn't here, so that part is
  plain grey in your copy)".
- **Everyone's changes count:** the home is saved as it stands, so whatever another player in it leaves, moves or
  deletes is saved too, like the owner's own changes.
- **What is saved** (C4): every top-level object and its subtree, except the home's scenery (floor, lamp, `World
  settings`) and members' hands and bodies. Its scripts are saved with what they keep on those
  objects (world-model.md 2.5), except one whose first version is still being built: My Domain's page says so until it
  runs. It doesn't count as a failed save, so it keeps nobody in the home. A single object that is kept or saved still
  goes without its scripts, and the page says "its scripts aren't kept yet".
- **Away from home** the page reads the saved file only when it changes, and never writes while reading. Move, Keep
  and Add to My Domain write it on their own thread, one at a time, and the page shows "…" and then the result.
- **Where a kept object goes** (the user, 12-01: "a random location in your domain, placed so as not to hang off of any
  ledges, clip into any walls, or be to close to any object"; pe-app's `mydomain::spot`): a random place whose ground is one
  level under the whole object, clear of static geometry by 0.1 m, of every other object by 0.3 m and of the arrival place
  by 1.5 m. Near the arrival place first, then further out; with no room anywhere, on top of what is there. The ground is
  read from the home's own shapes, so a rebuilt home works too. A chosen place (a toss at a spot) is kept, or the closest
  that fits is. The machine that saves picks the place and writes it as the object's transform, so no other machine
  works it out. Objects already in the home don't move.
- **Connected domains** (domain browser M2, T1): each domain this machine is connected to in the background has a
  tab on the My Domain page (the tab button goes My Domain, Built-ins, then each connected domain), listing its
  top-level objects from that domain's own newest snapshot, read-only. Take out copies the picked one from that
  replica (`Content::from_world`, which leaves hands and bodies out) into the domain the player is present in, placed
  in front of them as any take-out is (in the home, as adding it there). An object someone else protected, or one under
  such an object (the snapshot's `protected_by`), isn't copied, and the line says whose it is.
  A connected home's tab leaves out its scenery (the floor and the rest of the plane), as the home's own page does, and
  Take out refuses it. A domain whose world is still coming in has a tab saying "Connecting" with nothing to pick.
  Your own home, once you travel away from it, shows twice: My Domain reads the saved home, and its connected tab
  reads the running home's replica, spawned things included; Take out on that tab copies from the replica. A
  component the present domain's registry lacks (one a script declared there) isn't carried in the copy, and the
  present session refuses the take-out as an invalid field.
- **Protected objects aren't copied** (domain browser M2, T3; world-model.md 7.8: only a protected object's owner
  may copy it): Keep in My Domain refuses an object someone else protected, or one holding such an object, and Take
  out refuses a saved one (kept before this check, or saved as such), each saying whose it is ("The lamp is protected
  by Player 927308f5: only they can keep a copy of it"). Its owner's own Keep and Take out go on. A machine with no
  member known copies no protected object (`mydomain::copy_blocked_by`).
- **The built-ins** (@ticket:primordial-engine/my-domain-part-4-built-ins-as-a-local-read-only-d; the user's
  ruling, 11-28): the objects that ship with the game (pe-world's `preset::home::starter`) are a local, read-only
  domain, "Built-ins", a tab on the My Domain page. It arranges its icons and labels in a grid. The home tab
  maps objects to their positions on the home floor.
  - **Enter** opens it as a session of this machine's own (`Start::Builtins`: the `home` preset's scenery with the
    built-ins as its content). It's a sandbox: nothing in it is ever saved, and the next visit starts fresh.
  - **Take out** puts a built-in into the domain you're in, as Take out does from the home. It places the
    lowest shape at the player's floor height and centres the footprint in front of them with clearance. A view
    without a player rig estimates floor height from the camera and leaves a small settling drop.
    The authored rotation and positions of the parts are preserved, including the pool table's racked balls.
  - **Add to My Domain** copies it into the saved home, at the next kept spot. In the home, Take out is adding it, so
    the tab shows that one button.
  - **A copy is plain and pinned:** it never follows the built-in's later versions. Its `Starter { key }` row is
    only a label. Following updates, and built-ins hosted on GitHub, are M3+.
  - **Others may join it** with its invite. On this machine, the Sessions page and the copied-invite line call it
    "Built-ins (a sandbox, nothing saves)". The invite itself carries no world name, so a guest's join line can't
    say it yet.
  - **Restore starter set** is gone: the tab replaces it.
- **Clear what I added** in the home removes the roots this player created with the dashboard's Add action
  during the current visit, along with those roots' subtrees. The worker remembers their exact IDs from the
  creation receipts and checks that they are still roots. Existing home contents, including offline Add and
  Keep copies, stay in the home. On re-entry, saved objects from earlier visits are ordinary home contents.
- **Clear spawned** away from home uses the standard Clear action in worlds with `/Spawned` (4.2). A guest reads **Clear what
  I added** there, and it takes only what they made.
- **One writer at a time:** a home session's saver holds `home.lock` (an OS file lock, released if the process
  dies), and a write away from home takes it for that write. A second pe-app instance with the same identity can't
  save over the first. If it enters the home, that session runs unsaved, and the page says "My Domain is open in
  another pe-app with this identity: changes here won't be saved". Its writes away from home are refused with the
  same reason (@shader-reviewer's L4).
- **The session's label** is the home's, else the world's name, for pe-api's `session` and the status card.

The local presentation clock in `pe_render::gnomon::motion` drives the projected circles, tilted band and catch.
A turn starts at the displayed angle and takes the short path. The catch seats over 85 ms around the end of a
730 ms index. The linked rotations use ratios 1, -1.5 and 2 with an eight-second idle cycle. A new input redirects
motion without waiting for it to finish. Picking and drawing share the same transforms. A press acts on that
frame and gives the instrument a small recoil. Both transparent panels use straight guides, square corners
and separately outlined text. The long rules retain a dark edge and shadow. The short ticks are plain gold.
The compass runs behind the station symbols. Both pages use the same lighter grey for inactive controls.
The rings spin into place and the panels expand from points. Closing releases
input immediately and draws only the retreating instrument for up to 680 ms. A click never tilts the page.
Moving the dash or changing between window and headset preserves the current motion.

At rest both panels and their rails share the cylinder through the globe centre (render.md 8). Its radius at
unit scale is 0.856 m in VR and 1.376 m in the window. The axis starts at the player's opening position and
travels with the dash. A head turn brings each whole page into view in VR. The top and side rules extend
past the corners towards the compass arcs around the globe. The extensions take no input.

Long panels have an independent graduated rail on their outer edge. Select the rail and drag its diamond.
The initiating pointer belongs to the rail through release, even if the ray crosses a switch. The other
pointer remains independent. Losing tracking ends capture. Walking and turning keep their normal bindings.
A changed list of names cannot be pressed until drawn. Kin reserves both panels' player slots before assigning
any that frame. Reusing numbers suspends hits on the old detail image until its replacement appears.
Configuration shows three straight rules with diamond sliders. Hover adds a continuous gold ring.
The Kin alert takes precedence and uses a broken red ring so its shape alone distinguishes it.
The instrument has no simulation state. A domain wireframe, object search and portal crossing need separate
services and are outside this change.

### 4.1b The dash's voice controls

The dash writes the player's local settings store (`crate::settings`, @voice-eng's), the same store the voice thread
reads when its generation changes. Settings are local: never sent and never shown to anyone else. The controls exist
only while voice runs (a build with Steam Audio, voice started); otherwise `MenuHost::settings` is `None` and they say
so.

- **The mic switch** (above the globe) turns `voice.mic` off and on. The dial reads "Mic on" or "Mic off" with the
  matching glyph, and the page says which ("Mic off: no one hears you"). The world mic is open by default (Q14).
- **Kin** (`crate::people_page`, a pe-render list page) lists the other players in the shown frame: those with a
  body (`FrameView::heads`, not `own`) and the owners of the hands that aren't this player's, so a world without
  bodies lists them too. In a domain with a range it also has everybody else who is in the domain (`player_name::others`), with
  "far away" in their row: they can be muted, given rights or removed like anybody. Each shows as "Player" and the first 4 bytes of their key until contacts give names. The selected player's right panel
  has Quieter, Louder (10 % steps, 0 to 200 %) and Mute, written to `voice.player.<member key>.volume` and `.muted`;
  the row shows the value, and a muted row is greyed. A player keeps their button ids for the page's life, so a press
  names the player who was shown. The list is read only while Kin shows.
- **Configuration** lists Display, Sound, System, Network, Debug views and Leave and Quit on the left.
  The fallback without launch settings lists Voice, Debug views and Leave and Quit.
  Sound has Voices quieter and Voices louder
  (`voice.volume`, 10 % steps) with the current value. Debug views holds the lag readout, group tint, debug markers,
  simulate ahead and the re-simulation graphs. Selecting a debug switch changes the rotating model in the globe.
  The graph icons are illustrations, independent of the measured graphs and their scales. Switching categories
  restores the category model. Long button lists scroll, and the visible portion fits within the panel height.
- A value the store set but couldn't save to its file takes effect for the run, and the page says it wasn't saved.
- **Voice level.** At 100 % a voice plays at the level it was decoded at, before distance: voices skip the sounds'
  master gain and only join them under one limiter near full scale (docs/steam-audio-trial.md).
- **Automatic gain** (`voice.auto_gain`, on by default) brings the mic's speech to about -18 dBFS before the encoder,
  slowly and by at most 20 dB either way, and holds a sudden shout under full scale (pe-voice's capture.rs). It never
  rises while another player's voice is playing, which a headset's speakers may leak into the mic. `voice.mic_gain_db`
  moves the level it aims at.

### 4.1c The outline others see of an open dash

Other players see two faint hoops for the globe and band at the same anchor (`pe_render::gnomon::outline_overlays`).
There are no labels, section marks, page, grip, selected station or input motion on this outline. While a player types
with the in-game keyboard (render.md 8.2a), others also see a faint empty rectangle where it stands
(`pe_render::keyboard::outline_overlay`): that they type, never a key, a letter or the text.

- **What goes out** (`crate::dash_pose`): only where the dash stands in the world (the anchor, heading,
  and the VR or window arrangement, and the keyboard's place and its two angles while it is open), or that it closed.
  Never the section, page, hover or presses. It's the world
  place, not one relative to the head: an open dash stays put while its player looks around, and a place that turned
  with the head would swing for everyone else between messages (@fable-reviewer). It tells others nothing they
  couldn't work out from the player's head.
- **How:** a message of the tag 0xD5, version 1 and flags, then for an open dash the place's canonical encoding
  (world-model.md 4.5) and the heading, on the transport's Pose lane, to every other member with a link up. It is
  display-only: the simulation never reads it and nothing agreed depends on it, so no machine decides anything for
  another. A keyboard sets a flag and follows the heading; players of one session run the same build (the hello's build
  id), so every one of them reads it. A kit that predates it counts a Pose-lane message as unrouted and drops it, so it doesn't break the wire.
- **When:** every 100 ms while the dash is open, at once when it opens or closes, and "closed" every 100 ms for a
  second after it closes, since the lane may lose a message. A receiver forgets a dash it hasn't heard of for a
  second, so a lost close or a dropped player leaves no outline behind. A new session starts with no one's.
- **What a receiver draws:** the outline at the place sent, at the scale this machine shows for that player, never
  a size the message claims (every player's rig is at scale 1 today). It draws one only for a player it shows (their
  head, or their hands in a world without bodies), and only within 3 m of that head or a hand, so a modified client
  can't stand an outline far from itself in anyone's view, nor can a peer that is linked but was never admitted. An
  honest dash stands under a metre ahead and is placed again after the head moves a metre. A keyboard its owner dragged
  past the 3 m draws nothing for others either. The 3 m is at scale 1 and
  follows the player's shown scale once rigs get one (@fable-reviewer).
- **Another Pose source:** the lane keeps one unsent message per peer, so a second source sending on its own would
  replace the dash's. If one appears (a head or body stream), the dash pose rides inside its message as a tagged
  section (transport.md 3.4), which the tag and version allow (@xr-eng).

### 4.1d A standing desync: the notice and the choice (M2 F6)

When pe-diverge's episode stands (divergence.md 4.3), the player is told why and, where it's open, given the choice
(`crate::desync_choice`; @gnosarium-ux's desync-choice design 2, ruled by @coordinator-opus with @fable-reviewer's
changes). A take moves only this machine's world (`Sim::take_world`), so no machine or player decides for another, and
no rule picks a winner between two machines.

- **The notice:** once per standing kind per episode, after 4's "Out of sync with player 1a2b: your worlds differ.":
  - `Choice` (one against one, both self-checks passed): "Your world and player 1a2b's have split, and neither
    machine found a fault in itself. Agree with them which world to keep; whoever gives theirs up takes the other's,
    from the dash (People)."
  - `Tied` (in step with someone, my group not the single largest): "There's no clear majority to follow. Agree which
    world to keep; you can take another player's from the dash (People)."
  - `Majority` (my group the single largest, the others each alone): "Player 1a2b's machine is out of step with
    everyone and taking the shared world."
  - `Larger` (my group the single largest, against a group): "More players share your world than any other. Player
    1a2b and player 3c4d share another; they can take yours from their dash." (Each further group: ", and player 5e6f
    and player 7a8b another".)
  - `Module`: "This machine can't run the script 9f3a07c1 (its build failed here). You can keep playing, but your
    world stays apart from theirs.", or "The script 9f3a07c1 hasn't arrived here yet. You can keep playing; your
    world stays apart from theirs until it does."
  - A failed take, every time for a press, and once per episode however often the automatic retry fails: "Couldn't
    get player 1a2b's world. Your worlds still differ." or "Took player 1a2b's world, but the two still differ."
  - Both players taking at once (each machine refuses asks for its own world while it takes, so both fail; pe-diverge's
    `refused_while_taking`), each time: "You both tried to take the other's world at once, so neither went through.
    Agree on one; only that player takes." A refused asker is not a taker: its row keeps Take their world.
  - The end of a take, once those taken from are back in step (others may still be split): "You took player 1a2b's
    world." (a press names only the member pressed), "This machine took player 1a2b's world." (nobody pressed; it
    names the one whose world it was, of those pe-diverge asked: its `took_from`), and on the other side
    "Player 1a2b took your world.", before 4's "Back in sync…".
  - A held press pe-diverge turns down (the episode moved on within the last reading): "Nothing to take now: the
    worlds' state changed."
- **The dash:** while an episode stands, the dial's People node is ringed in the notice red with a broken ring
  outside it. People gets a "Worlds split" section above the voice rows: one row per member this machine is desynced
  with, saying "Worlds split" (and how many others share that world), "Taking their world…" (with "(out of step with
  everyone)" or "(this machine found a fault in itself)" when nobody pressed), or "Player 1a2b is taking your world"
  (`takers`, an observed fact that grants nothing). **Take their world** shows only where pe-diverge lets a player
  choose: `Choice`, `Tied` and after a failed take; never for a script this machine can't run, nor in the single
  largest group, nor while that member is taking this world.
- **The hold:** Take their world fires only after it is held for 1.5 s (ruled O3), filling from its left edge; let go
  early and nothing is taken ("Hold Take their world until it fills; nothing was taken."). The page says under the
  rows: "Hold Take their world until it fills. Your world becomes theirs: everything you both did is in it, but things
  may have ended up differently where the worlds differed."
- **Admins** see nothing more (ruled O2): a take moves only the taker's world; an admin's remedy for a member that
  stays split is the kick.
- **How:** the simulation reads the episode once a second with 4's pairs (`Sim::desync_seen`), and between those
  whenever a take here starts or ends or someone new takes this world (`Tracker::due`, every tick), so a take within a
  second is told. It writes the view and starts the presses (every tick) through a slot the menu holds
  (`DesyncChoice`), as 4.1c's dash poses do. A new session starts
  with none. Player text names no roots, frames, host or "right" world.

### 4.1e The split on proof (M2, the split-on-proof item)

The user's rulings (2026-12-13 and 12-14): a player proven to cheat is split off automatically, at every session size;
at 3 players or more their game goes to a session of its own, as after a kick; with 2 players "its just a split", each
carrying on in their own copy; the only way back in M2 is a new session together. Design: @fable-reviewer's file 34
with its 2-player delta; version A, an admin's game signs. (crates/pe-app/src/split.rs, net.rs `MemberHook`.)

- **Proof** is pe-agree's `Equivocation` (two signed entries at one place of a chain) or `BrokenPromise` (an entry
  stamped below its author's signed next-stamp frame, which `submit` makes impossible for an honest member;
  agreement.md 3). A forged admin claim already removes its author in every fold. A bad signature is not proof (it is
  the sending machine's fault), and nothing unprovable moves anyone: a world mismatch stays the repair ladder's, and
  back-dating inside the window, the rate and silence stay as they are.
- **An unfilled hole** (agreement.md 5, "An unfilled hole"): a member that signs over a hole on its own chain below
  its announced next and never fills it holds the settled frame of every member holding the entry. Its
  `BrokenPromise` is proof like any other, so the removal below ends the hold with no person acting [V,
  net.rs `an_unfilled_hole_splits_its_author_off_and_the_others_settle_past_it`].
- **The removal** is `Remove{X, Split}` (reason 3), a kick in every rule (pe-seams gov.rs, membership.rs; the world
  applies it as one), signed once by the game of any admin holding a proof against a present member X. A non-admin's
  game does nothing. Every machine's `Kicked` carries the reason, so each tells it as a split.
- **3 members or more:** the removal reaches everyone. The players who stay read "The session split: Player 2b2b is no
  longer in it."; the player who is out, "Your session split: you're no longer in it. You're in a session of your own."
- **Exactly 2** (the acting game's own present set): H, holding the proof, has pe-net close X's links with code 10
  (transport.md 6.6) before it signs, so the removal never reaches X, whose own fold would otherwise send it away. X's
  game, its link closed with code 10 by a present member H, refuses H and signs `Remove{H, Split}` in turn, at any size
  (design 34, 14.1). Each side's fold then takes the other out, and both read
  the same line: "The session split. You and Player 2b2b each carry on in your own copy of this world." H takes this
  path only with no join under way at H; otherwise it signs and closes nothing (the 3+ path). Accepted for M2: if a
  joiner already links to one side when the other decides (14.4), it can carry one side's removal to the other, and
  with no agreed now either side may be the one sent away.
- **The way back:** the session refuses every key it holds a proof against, acted on or saw split off, once that key
  is out of its present set (a present member's reconnect is taken as today, 14.3), before any other branch of a join
  request, and pe-net
  refuses every handshake of a key split at 2 players. A refused dial reads "That session and yours split, so it can't
  take you back: one of you presses New session, and the other joins them by address." Accepted limits: a member
  admitted after the split holds no proof and, if they are an admin, could let the key in; a game without the admin grant
  can't sign, so a guest's game that holds a proof removes nobody.
- **A split that loses its effect** (a late entry undoes the removal) reads "Player 2b2b is back: the split didn't
  take effect.", and a game still holding the proof acts on it again.
- **Fallbacks and limits:** if pe-net's command queue is full, the close is dropped and the removal is still signed, so
  at 2 players X's own fold takes the 3+ outcome. A game without the admin grant neither signs nor mirrors: at 2 players
  the other side stays a silent member of its copy. A modified game that gets code 10 and doesn't sign leaves an
  honest third member with a silent member until a person kicks it (14.1). None of these arises while every member is
  an admin, the default.
- **The evidence** (which proof, the chain, the place) goes to the log only. Nobody is named as having done anything.

### 4.1f Catch up (the slow member's jump)

The automatic jump at about 10 s behind follows the 2026-12-18 ruling. The 2026-12-19 menu ruling changes
the manual control's placement and visibility.

- **Where it appears.** A fixed control near the grip, independent of the open page, while the session manager
  reports a lag (`behind_s`). It disappears during a swap or departure, and in the world alone. The domain
  entry still shows the number of seconds behind.
- **The press:** the menu asks the manager (`Want::CatchUp`), which hands it to the present session's simulation
  (`SimThread::catch_up_now`, then `Sim::catch_up_now` at the loop's next pass), and the page says "Catching up…". The
  jump asks the present members in turn, as the automatic one does; nobody decides for anyone else.
- **Every press is answered** (@design-reviewer's Low 2), by a notice once its outcome is known:
  - it went in: "Caught up: skipped N s to where the others are." (`join::caught_up`);
  - no one else here: "Nothing to catch up to: no one else is here.";
  - less than a second behind: "Nothing to catch up to: you're already with the others.";
  - behind, but the world the others have given this machine doesn't reach a second past its own yet (a quiet
    member, entries on their way, or an image the live frame passed while it came in): "Can't catch up yet: the
    others' world hasn't come in past yours. Press again in a moment.";
  - no member gave its world: "Couldn't catch up: no one could give their world just now. You're still playing; press
    again in a moment."
  A press while a jump is under way is answered by that jump; a press while leaving is dropped with the leave.
  A press made while a pe-diverge take, a history check or the 5 s retry after a jump with nothing to gain is under
  way waits for it to end before it is looked at, and the page shows "Catching up…" for that whole time, which for a
  take can be long.

### 4.1g What the menu browses: a domain's list, its globe and taking things out

@ticket:primordial-engine/domain-browsing-services-for-the-new-menu-search (the user, 12-19: "domains definitely need a
searchable list of the objects in them"; "you can manipulate the armilliary's globe to reorient the spherical slice
youre viewing in the world, refocusing on individual objects and grabbing them out of it"). These are services: the
new menu (@astra-63's) draws them.

- **A view** (`mydomain::index::View`, from `Service::view(domain)`) is one revision of a browsable domain: the home
  (the running world while you're in it, else the saved one), the built-ins, a connected domain or a browsed one. It
  never changes once built, and the same one is handed out while it still shows what the domain holds. The menu keeps
  the one it drew, so what is clicked is what was drawn. `view` may be called every frame: a domain is read and
  listed on a thread of its own, at most every 250 ms and never sooner than ten times what the last read took, and
  the last list is handed out meanwhile. A domain asked for the first time is an empty list whose note says it is
  being read. A saved home that can't be read just now keeps its last list, and the note says so.
- **What it lists** (@coordinator-opus's ruling, 12-21): the domain's top-level objects and everything inside its
  folders, at any depth, never the parts of another object. Each entry has its name, its folders, its kind, its place,
  the sphere that holds its shapes, and whether it can be taken out, else why not. Scenery, hands and bodies stay out.
  At most 16,384 entries; `cut` counts the rest.
- **Search** ignores case, and every word must match the name, a folder it sits in or the start of its kind's word. The
  exact name comes first, then names that start with the query, then words that do, then names that hold it, then
  matches by folder or kind only.
- **Taking out** (`Service::take_out(view, entry, head)`) finds the entry in the domain as it is now and checks it
  again. The saved home and the built-ins name an object by its place in the file, so a pick is refused once the saved
  home changed ("My Domain changed since this list was shown"); elsewhere the object must still be there. One object can
  be taken out of a folder: its copy leaves the folder behind. Someone else's protection on a folder covers what it holds, except an
  object in it with a protection of its own: the nearest one decides, as in a running world. `Service::add` copies a
  built-in into the home the same way.
- **The globe** (`View::slice(focus, radius, selected)`): the shapes that reach into the sphere, nearest first, at most
  512, each a box, a sphere, a capsule or a mesh's bounding box, in the domain's axes, metres from the focus. Each names
  the entry a pick on it means. The ground is drawn and never picked: scenery, and the courtyard's pieces
  (the courtyard is still on the list). An object with no shape is a marker, and the selected one is always there.
  `slice::focus_on(entry)` gives the focus and the radius that frame it.
- **A browsed domain** shows its top-level objects by name, as markers on the ground, until its list carries shapes
  (@ticket:primordial-engine/shapes-in-the-browse-list-browsed-domains-carry-a).
- **Everything is read here:** this machine's own replica, its saved home, or a list already fetched. Nothing asks
  another machine, and nothing assumes a host or a shared now.

### 4.1h A session without an admin ends (guest rights, piece 6)

"The session cannot exist without admins" [the user, 2026-11-30]. There is no host and no shared clock, so no entry says that it
ends: each player's own game decides it for them (`last_admin.rs`, `Sim::watch_admins`), and an admin's own game never does.

| | What happens | What the player reads |
|---|---|---|
| The last admin leaves | over at once, when the leaving is settled and no admin is in the settled world; at the latest after as long as the countdown takes, since a player who crashed can hold settling up | at home: "Water Court closed: Ana, its last admin, left." |
| The last admin drops out | after 3 s without a word a countdown, reckoned from the last word of any admin; then over | "No admin is here. This domain closes in 27 seconds unless one comes back." At home: "Water Court closed because no admin was left." |
| Nobody at all is reached | nothing: the player goes on, as it may be their own connection | after as long as the countdown would take: "You've lost touch with everyone. You can go on here, but what you do is lost if no admin comes back." |

- **How long** the countdown is belongs to the domain: `GovTable::stays_open` in the agreed table of roles, 30 s at first, from 5 s to an
  hour, changed by any admin (`SetMatrix::StaysOpen`; the user's setting).
- **An admin who comes back** ends it as soon as their admission or return has taken effect, before their world is complete.
- **Whoever was alone** gets the whole countdown from when somebody else is reached who isn't an admin either. So does whoever's game stood
  still for 3 s or more.
- **The last guest goes home too.** Each one's countdown ends a moment apart, so somebody hears the others say goodbye and is by
  themselves then. A goodbye as the last word that came shows that their own connection works, and the countdown goes on [@design-reviewer].
- **"Reached"** goes by anything signed by that player that arrived within the last 3 s, also through others.
- **When it's over** the game says goodbye as for any leaving, and the player is taken to a session of their own, their home.
- Tests: `last_admin.rs`; `the_session_ends_for_guests_when_the_last_admin_leaves`,
  `the_session_ends_for_guests_a_while_after_the_last_admin_dropped_out`, `one_admin_is_enough_to_keep_a_session_open` (sim.rs, release).

### 4.2 The spawn panel (friend test, S4)

On the plane (the menu's Test course;
@item:primordial-engine/friend-test-flat-plane-genesis-preset-with-templ), a second
panel sits to the right of the menu's, turned 20 degrees toward the head, and is placed with it (crate::spawn).

- **Buttons:** Box, Sphere, Capsule, Box stack and Clear, with the last result below them ("Box: spawned", "Cleared
  2", "Box: refused (…)"). The console has the same: `spawn box|sphere|capsule|stack|clear` (@engine-architect). For a self-test that fills the world (K4's R5', the shape limit), `spawn <kind> <count>` queues
  that many, each its own spawn, on a grid of their own: from 3 m in front of the origin, 38 to a row 0.3 m apart,
  each row 0.3 m further ahead, past the single spawns' rows (which repeat every 20), as far as the ground
  @world-chunks keeps clear of the course (30 m ahead) or the floor's edge less 1 m, then in layers 0.3 m above
  (a stack's layers 0.8 m apart, so each settles on the one below); a count is 1 to `MAX_SHAPES` (52,000), and a Clear starts the grid over.
  `limit` says the world's shape limit, and `limit shapes <n>` changes it, an admin's edit of `/World settings`
  that every member takes at its frame (world-model.md 7.1). pe-api takes 2,000 changes a second with a burst of 4,000
  (section 9.3 of api.md), so the worker waits out a `rate_limited` answer and asks again, for up to 5 s a change,
  for every spawn and clear batch, buttons included.
- **What a press does** (@world-model's interface): one pe-api `apply`, as this machine's member with a
  hand producer, the edit an agent or the inspector would make. A spawn is one `create` from the template under
  `/Spawned`, named as the template, its root placed relative to `world_origin`. Clear queries `/Spawned`'s children
  and deletes them, 32 to a transaction, until none are left. Clear removes everyone's spawned objects except those
  another player is holding (@coordinator-opus's ruling (c), on @fable-reviewer's suggestion). For a guest it removes only what they
  made ("Cleared 3 of yours"), and leaves a thing of theirs that holds something of someone else's.
  pe-world refuses a delete of something another player holds (`held`), so a refused batch is redone one object at
  a time and the held ones stay ("Cleared 5, 1 held"); this player's own holds end with the delete. Every result is also a console line;
  while jobs wait, the status says how many are queued.
- **Where:** a button's spawn appears 0.5 m ahead of the head along its level forward, 0.25 m left of centre (the
  hand aims at the panel on the right) and 0.2 m below the head, never under 0.3 m above the floor, and falls from
  there; a stack stands on the floor 0.8 m ahead. A spot within 0.25 m of either hand is skipped for the next one
  out (further left, further ahead, then right), since a body made overlapping a kinematic hand is pushed out hard
  (@design-reviewer's L1). The console's go in a
  row of five in front of the origin, 0.8 m up.
- **Off the render thread:** the panel only queues a job; a worker thread (`pe-spawn`) applies it with pe-api's
  default wait (until this machine has applied or refused it), so a press never costs a frame. Only the resulting
  edit reaches the simulation (the user's ruling).
- **Only on the plane:** the worker looks for `/Spawned` once at start. Without it (the ball pit) the panel isn't
  shown, and `spawn` says that spawning needs the plane. [V, headless on the plane: four spawns, `Cleared 2`, then
  `Nothing to clear`; in the pit, the refusal.]

### 4.2a The Archive: the file browser and `.obj` import (M3 A3)

An artifact (the user's artifacts principle; @coordinator-opus's D1 to D5): a small slab named `Archive` (a placeholder
name), one of the built-ins, as the Index is, so it is taken out or added to My Domain like any of them (crate::archive).

- **Its panel** shows beside the hand that holds it, only on this machine; in the window it is in the picture, right of
  its middle, as is the Index's and a held file's (`artifact::place`); in a narrow window it moves towards the middle, so
  that it is seen whole. The other hand's trigger clicks it, or the
  mouse in the window. It starts with the folders the player allowed, then their home folder and drives (`/` on Linux)
  to look for others, and lists folders and the files something in the game can use, 8 to a page, saying how many
  others it left out. Hidden files and folders are never listed.
- **Allowed folders** (crate::folders; the user's want and answer, 2026-12-03 and 2026-12-21): files are listed and
  opened only inside a folder the player allowed. A Gnosarium folder in their Documents is allowed from the start, and
  made the first time it is used. Anywhere else the browser shows folder names alone, with "Allow this folder"; an
  allowed one has "Stop allowing this folder". The check is on the resolved path, so a link can't lead out, and a
  file whose link does isn't listed. The game's
  own data folder, which holds the identity key, is never listed, opened or allowed. The list is `folders.toml` beside
  the identity file: it stays on this PC. Every connected session shares the one list, so a folder taken back in one is
  closed in all.
- **An `.obj` opens a card** with its size, triangles and parts. An `.obj` has no units: it is read as metres, the card
  offers m, cm, mm and in, and a size that looks wrong shows a guess, never applied by itself. The collider is Parts
  (up to 16 convex hulls of up to 64 points, parry3d's V-HACD), One hull, or Exact, the triangles themselves on a body
  that never moves. Each hull is built by the engine's own physics before it is written, so a part too thin to build
  is left out here, and the result line says how many were.
- **Import** works the collider out once, on this machine, and inserts one object in front of the player, as Take out
  does, in the home or any domain they may edit. If they travel or leave before it is ready, nothing is inserted
  anywhere, and the panel says so. It is an ordinary physics object: the top one has the `Body`, a child per hull has a
  `Collider`, and a child per material of the file has a `Renderer`, `Material` and `Standard`, with the file's own
  surface as a display mesh (render.md 6) placed at its middle. The hulls ride inside the change (world-model.md 3.4), so
  every member has them without a fetch; the drawn meshes, at most 64 MiB together, are fetched, and nobody waits for
  them. More than 64 materials are asked about first, and triangles past the first 1,024 materials get the last of
  those: one change has to hold them all. A surface of more than 2 million triangles or 64 MiB isn't made: the object then
  looks like its collider, and the card or the result line says so. Colours, opacity, glow, roughness and metalness come
  from the `.mtl` files the `.obj` names, if they are in an allowed folder; its pictures aren't brought in yet. A name in a
  file is a stranger's, so it is judged before anything looks it up (`folders::beside`): only a file beside the `.obj` or
  below its folder, never a drive or a server. A domain whose blob-shapes setting is off
  (world-model.md 6.6) keeps the object but builds no body for it.
- **Save an object** (the user's answer, 2026-12-21): on the first screen or in an allowed folder; the player then points
  at an object and clicks it. The whole top-level object is written as a new `.peobject` file there, or in the Gnosarium
  folder, never over another file. The bytes are pe-world's content (world-model.md 2.5), as in the home's save, so its
  scripts aren't kept yet. Picking such a file puts a copy in front of the player in any domain they may edit. One
  another version of the game saved, which this one can't read, is refused with that reason and never changed; it is a saved format like the home's,
  so later versions keep opening it (world-model.md 3.2). Someone
  else's protected object is refused both ways. Objects on the plane can't be saved yet: they sit in `/Spawned`, and a
  copy is made of a top-level object alone.
- **Saved domains** (the user, 2026-12-03: "an ingame directory browser for exploring domains and saved objects"): "My
  Domain" is on the first screen, and an allowed folder that holds a saved domain (a `home.bin`, or an older version's
  `content.bin`, such as in a copy of My Domain's folder) offers "Show its objects". Both list the domain's objects and
  what its folders hold, as 4.1g does, 8 to a page. A click puts a copy of that object, as it was when listed, in front
  of the player, unless someone else protected it (world-model.md 7.8). The files are only read. One of which
  nothing can be read is refused as damaged; My Domain's older saves are looked for only in My Domain's own folder (4.1a). My Domain itself is
  entered from the menu. A copied folder can't be entered: the game keeps one saved domain so far.
  Of a partly damaged `home.bin` the page shows what could still be read, and says it is a part. A growing file may be twice
  the 256 MiB limit, since up to half of it is out of date. One made to be slow to read is given up on (pe-world
  `savelog`, `VAIN`).
- **Every other file** goes to the first import sink that takes its extension (crate::files): the sink gets the opened
  file and its name, never a path. No sink is installed yet.
- **Off the render thread:** a worker (`pe-archive`) lists folders, reads files and works out colliders; the panel is
  what it last published, and a click on a panel that has changed since is dropped. A session's stop waits 2 s for it.
- **Not in reach of agents or other players:** nothing in pe-api lists or reads this PC's files.

### 4.3 Join by address (M2)

**Join by address is the only way in** (the user, 2026-11-29 22:55Z: "also remove the friend codes,
theyre irrelevant; make joining by address tye exclusive method for now to simplify things"; it supersedes the 11-26
invite-only rulings "for now"; @ticket:primordial-engine/join-by-address-only-phase-1-v0-1-2-kit-remove-f). Phase 1
(the v0.1.2 kit) removed the friend codes from every surface: the menu's Invite a friend, Paste reply and Join a
session, the console's printed invite, `join pe1:…` and reply-code input, and `--join <invite>` (`--join <address>`
now). The invite types stay inside pe-app and pe-net, as the join's descriptor (a card becomes one, `StatusCard::invite`)
and for the two-machine tests' pairs, until phase 2 removes the rest. Where this section and 4's "Joining from a cut"
still speak of pasted invites and reply codes, read them as the card's invite, fetched from the address. Since
there's no one-time secret, anyone who can reach UDP 24642 on the network the level takes can join, and there is no
ban list yet.

The user's M2 menu ("a minecraft style server browser, where you can enter an ip address and see a
joinable server. no more join codes"), with U4 (manual IP, favourites and LAN only), C12-C14 and
@coordinator-opus's B1-B7, on @ticket:primordial-engine/m2-tracks-e-f-status-query-join-by-address-visib
(`crate::address`; transport.md 6.8). Players see "domain".
- **The domain's access** is world state: the `Access` row on `/World settings` (pe-world `components::Access`), four
  settings, independent (the user's ruling of 12-16: "two separate toggles, "joinable" and "browsable", and then a
  separate network access level"; and of 2026-12-22: "visibility (3 options), LAN toggle, joinable toggle, and browsable
  toggle"):
  - **Joinable** (on or off): whether a player may join. Off is what Closed was (nobody can join; the user's 1a), and
    the join paths still read one join setting, `World::visibility`: Closed when not joinable, else the network level.
  - **Network**, shown as **LAN and VPN only** (on, or off for any address; the user's "LAN toggle"): how far joins and
    browsing reach. It bounds both (the user: "if the session is lan/vpn only, browsable is also lan/vpn only").
  - **Browsable** (on or off; M2's domain browser Q6, the user's 11-27 ruling): whether a player who isn't a member may
    list the domain's objects and copy them out, within the network level, whether or not it is joinable. Each member's
    machine reads it from its own replica and decides alone whether it answers a browse (4.5).

  - **Visibility** (pe-world `components::Who`: invite only, friends, or anyone): who may join and browse, within the
    network level. The row keeps the name and place it had when this was a switch, `Access.private` (0 anyone, 1 invite
    only, 2 friends), so a saved domain means what it did. "Private" in this document and in the code's comments is any
    domain that isn't open to anyone. What both kinds have in common is under Private, next.
  - **Friends** (the user, 2026-12-22: "the individual world roles determine who may admit friends: by default only
    admins may admit people they've added"; @ticket:primordial-engine/friends-list-adding-someone-is-a-one-way-grant-t):
    besides the invited and the admins, a member's machine lets in whom its own player has added, if that player may
    admit friends, which every admin may (`address::Opener::friends`).
    - **Each machine judges by its own player's list only**, and tells nobody else of it. A player asked by someone they
      haven't added refuses, though another player here may have added them, and doesn't ask the others
      (@coordinator-opus, 2026-12-23): a friend finds the domain through the player who added them, so their join goes
      there. The others see the signed `Admit`, and check that its author may let players in, as for any join.
    - **One way:** having added a player here lets nobody in.
    - A friend taken off the list is refused from then on, a browse of theirs within a second. It puts nobody out.
    - **A player removed for cause** isn't let in as a friend by a machine that knows of the removal, for as long as its
      session lasts; an admin's invite lets them back in.
    - Choosing friends puts only the admin who chooses it on the invited list, and a home's owner: once they leave,
      whoever stays need not have added them, and would refuse them their own domain (@design-reviewer). Nobody else goes
      on it, unlike choosing invite only, or every stranger here as an open domain is narrowed could come back for good.
      The list goes on counting [V: pe-world `making_a_domain_one_for_friends_invites_only_who_chose_it`; pe-app
      `who_opened_a_domain_for_friends_gets_back_into_it_through_a_friend_who_hasn_t_added_them`].
    - **Whoever joins as an admin** lets in the players they've added too: outside a home that is every friend of an admin
      ("Which role a player gets", below). The page says "Friends of admins and of some guests". A home starts as invite only.
    - **A player with the right to let in who is no admin** (`ADMIT`; `join::LetsIn::Friends`) lets in the friends on their
      own list alone, while the domain is open to friends or to anyone and joinable, as their machine last read the agreed
      world. No other machine can check that, since only theirs has the list, so their own keeps to it
      [V: `a_member_with_the_right_lets_in_its_own_friends_and_nobody_else`].
    - [V: `a_domain_for_friends_admits_whom_its_admin_here_has_added`,
      `a_domain_for_friends_takes_whom_its_player_added_and_nobody_for_adding_them`; pe-world
      `turning_private_on_invites_the_members_and_only_an_admin_s_invites_change_the_list`]

  - **Private** (invite only, at first a switch; the user's rulings of 12-16, "a new setting for domains, to be
    "private" / "invite only"",
    then "1 ok 2 b 3 a"; @ticket:primordial-engine/domain-setting-private-invite-only-an-invited-pl): a player who
    isn't a member joins or browses the domain only if its key is on the domain's **invited list** (world-model.md 8.1,
    `Invited`). An invite is an admin putting a player's key on it; there are no codes, and it lasts until an admin
    takes it off. Joinable, Browsable and the network level still apply to an invited player. Each member's machine
    reads the list from its own agreed replica and decides alone:
    - **A join by address** of a key that isn't a member and isn't invited is refused first, before any other reason,
      with "you can't join this domain now": nothing says the domain is private, closed, LAN only or full
      (@engine-architect's 5). A current member's own links (mesh dials, reconnects, a rejoin) aren't judged by the list,
      so taking a key off it removes nobody: it stops that key's next join after it leaves.
    - **A join by an invite link** of such a key is refused the same way, first: a link is a code, and Private admits
      keys. A reply code an admin pastes names the joiner's key, so it is that admin's own choice and isn't judged.
    - **A browse** (4.5) by a key that isn't invited and isn't a member gets the one answer `Unavailable`, as for every
      other reason.
    - Choosing invite only puts every member of that frame on the list, and choosing friends its author; opening it to
      anyone keeps the list. So a first
      friend gets in by the owner choosing anyone, the friend joining, and choosing invite only again: the friend stays
      invited. Any removal of a member (a kick, a split, a forged admin claim) takes its key off; a leave keeps it.
    - **A home starts Private** (the user's 2 b): `domain.toml` has `private = true` for a new home (and `friends =
      true` with it for friends, so an older build opens such a home as invite only), and a file written
      before the setting existed reads as Private too (@coordinator-opus, 2026-12-17; nothing recorded who played
      there before, so only the owner is invited). The home's invited list lives in `domain.toml` too (`invited =
      <hex key>,...`, and in `invited_by_name` those an admin invited by name; an older file names nobody), since the
      `World settings` root is scenery the save never keeps. Both go into the home's genesis,
      set by world logic after its members are admitted (pe-world `m1_session_home`), so the home is never open before
      its setting and an invite lasts across openings (@design-reviewer's H1 and M1). The saver writes a change to
      either back.
    - **Its card goes only by the ask** (transport.md 6.10): a Private domain's card answers no status query (pe-net
      gets it unlisted, `Command::SetStatusListed`), so a broadcast, a typed address or a tag finds nothing (the user's
      3 a), and while it is the present domain no other card of the machine names its tag. Every machine answers the
      machine-wide ask (`pe-here/1`, on the present session) from all its sessions' cards (`Presence::here_for`): a
      domain that isn't Private to any key its level admits from that source, a Private one only to the keys
      it admits and its members, and the same empty list when none admits the asker. The ask's first id proves the
      asker knows the machine's key, so a machine is silent to anyone who has only its address (transport.md 6.10).
    - **Admins are always admitted** (@coordinator-opus, 2026-12-17): a Private domain admits an admin's join, browse
      and ask as an invited key's, whether or not the admin is a member now.
    - **Asking:** a join, connect or browse whose status query finds nothing, with the machine's key known (a Recent
      row, a favourite with its key), asks the machine instead (`address::here_card`, through the process's browsing
      endpoint, `Browsing::ask_here`) and joins by the card it gets. The Sessions page asks each Recent player whose
      machine answers no status query once when the page opens and at most every 60 s after
      (`browse::HERE_EVERY`), never a LAN broadcast's machines, and shows a card got that way as "Open to
      you" (@fable-reviewer's Q3: when the invite is taken back, the row goes as if offline). Known limits: the
      ask proves the asker's key, so a machine asked learns that player has the page open; an inviter who isn't among
      the Recent rows is found only by typing their address with a known key.
    - **The page:** a Visibility row beside the other three (Invite only, Friends, Anyone, and under it what the one
      chosen means); for invite only, a line of its own on how a first friend gets in; under it each invited key as
      "Player 1a2b"
      (names aren't unique) with Take back invite, unless the domain is open to anyone. Invite and Take back invite on
      the People page's rows and on the Recent rows, while the present domain has an Access row: the present session
      writes `Invite` or `Uninvite` on its own chain at its next frame (`crate::invite`), and the world applies it only
      from an admin. The player stays until they leave (a kick is governance's).
    - **Console:** `visibility invited|friends|anyone` (and `visibility private on|off`, invited or anyone); `invite
      <key>` and `uninvite <key>`, the key named by at least 4 hex digits that match exactly one key on the invited list
      or among the recent players.

  Every preset's record starts at **LAN and VPN, joinable, not browsable** (the user's 2a, 11-29; C10; plane version 6,
  home and tower 2, the ball pit 2, its settings root added last so no ball's id moves). **A new domain is at Anyone from
  its opener's first edit** (the user, 2026-12-22: "Start as "Anyone""), unless its player chose a level ("This machine's
  choice carries over", below). A stranger who joins one is a guest ("Which role a player gets", above); the
  other safeguards come before 1.0 (@ticket:primordial-engine/make-anyone-safe-before-new-domains-start-with-i). The home
  isn't a new domain, and stays at LAN and VPN. Any admin changes each with an ordinary
  edit, and every member takes it at that edit's frame; pe-world refuses a non-admin's change, a value a field doesn't
  name, and a second Access row. A world without the row takes no join and isn't browsable. The Sessions page shows the
  four as rows with their switches, **Joinable**, **LAN and VPN only** and **Browsable** (Off, On) and **Visibility**
  (Invite only, Friends, Anyone), each with its own last change's result, or else what it does; Browsable lets
  players who could join copy unprotected objects without joining, and in the home its line names the inventory.
  The console's `visibility` says all four; `visibility invited|friends|anyone`, `visibility lan on|off`, `visibility
  joinable on|off` and `visibility browsable on|off` change one, and the old `visibility closed|lan|internet` sets
  joinable and the level together (`address::AccessEdit`, through pe-api as this machine's member, off the console's
  thread). A change made while this machine is behind waits, for as long as the session runs, and its line says so
  ("LAN and VPN only: turning it off…"). A newer change of the same setting takes its place. One that was sent, with no
  answer in time, is followed until the world shows it, and sent again after 10 s if the world doesn't show it by then.
- **How small something may look before it is gone** (regions; world-model.md 3.5b) is a section of its own after Access, "Distance", in a game that has
  such domains: **1°**, **0.5°**, **0.25°**, **0.1°**, **0°** for no limit, and **Other…**, which opens a box for any angle from 0 to 15 degrees: it has the keyboard, in VR the in-game one, and
  Enter sets it. One row, "Smallest size shown", with the marked button at the one that fits, and a sentence for it (`sessions_page::range_says`), which says that far away time stands
  still only where the range that follows from the angle isn't the whole domain. While things around the player are still on their way, the sentence is "More is on its way."
  It is an ordinary edit of `SimRange` on `/World settings`, an admin's only, and counts for everybody in the domain, also while it runs. A home keeps it in `domain.toml`
  (`angle = 1000`, thousandths of a degree). Without the line it is from before there was one, and has no limit. `range = 2`, in cells, is how builds before v0.4.0 wrote it, and still reads.
- **A home carries its own browsable** (`home::Settings::browsable` in `domain.toml`, 4.1a): a home this machine opens
  takes the file's value as its first admin edit when the world's differs (`address::carry_browsable`). The home's
  saver writes the world's value back into the file on each change, from the moment that carry-over ends (the world
  seen at the file's value, or already there, or its player's own change meanwhile answered, or given up after 10 s in
  which this machine wasn't behind), so a save before the carry can't undo the file and a change any time after it is
  kept (@design-reviewer's Medium on Q6 slice 1). Other domains start it off.
- **This machine's choice carries over** (the bug of 11-29: it reset on every domain change): each change of joinable,
  the network level or visibility that applies is this machine's own choice, kept in `who-may-join.txt` beside the
  identity (`address::load_carried`: `lan joinable`, `anyone closed friends`, or `unset closed` while no level was
  chosen; an older build's single word still reads, `closed` as LAN and VPN, not joinable; Anyone, joinable, until it
  makes one). **The home has a network level of its own** (`address::HomeReach`, @design-reviewer): `domain.toml`'s
  `network`, LAN and VPN until its player chooses Anyone in the home itself. A level chosen in another domain never
  reaches it, one chosen in it reaches no other, and another admin's change there holds for that session only: meanwhile
  the row reads "LAN and VPN only: on now, off next time", and the level here can be pressed to keep it. The saver
  writes a change within its 250 ms wake, not at the next autosave, so a crash doesn't undo it. What stands in for a
  home that can't open is at LAN and VPN. So a home whose Private is switched off isn't opened to the Internet by an
  earlier choice. Joinable carries over to it as to any other. **Visibility never reaches the home**, whose own is in
  `domain.toml`, and one chosen in the home reaches no other domain (@coordinator-opus, 2026-12-23). Elsewhere it is
  taken only by a domain open to anyone, as a new one is, so a carried choice never opens a domain wider. It is kept only
  from a domain this machine opened: what a player chooses in somebody else's says nothing of their own
  (@design-reviewer) [V: `who_may_join_is_kept_for_the_next_domain_only_from_one_opened_here`]. A build from before
  visibility that writes the file drops its third word, and the next new domain is then open to anyone. Every session
  this machine opens takes its choice as its first admin edit where the world's settings differ (`address::carry_over`),
  however long this machine is behind at first; a setting its player changes meanwhile is theirs. A member that joins
  takes the domain's as they are, and applies no carried choice there. A joiner who is an admin may change the level too: the change is the domain's, for every member, and, like any change of the level or joinable made on this machine,
  it also becomes this machine's carried choice for the domains it opens later (xr-eng's N3: accepted as is). The Sessions
  page says the level on every member's status lines ("Who may join: LAN and VPN (join at this machine's address)"), so
  a closed domain shows.
- **Every member's card** (`address::Opener`, inside each member's inviter, 4's "Every member takes joins"): once a
  second the hook reads the present world's access settings and admins. While the world is joinable, it sets pe-net's
  status card (transport.md 6.8), signed with this machine's key: the label (by default "<player>'s domain", after the
  player who created the session, from its record, so every member's card names the domain alike, before and after that
  player leaves: `net::domain_label`), the admins, the players and the most it takes, the build, the visibility, whether
  a join is taken now, and an invite part (this machine's key, a ticket, the epoch pin). The card is set again when any
  of that changes, and at least every 30 s. pe-net answers only sources the network level takes. The card says whether
  the domain is browsable (status card version 3's flags byte, `StatusCard::browsable`), for the browser's rows; it is
  display only. The same byte's next bit is `StatusCard::private`, carried for the Private setting below.
  Neither joinable nor browsable clears the card, so nothing answers.
- **Not joinable, but browsable** (Q6; the user's rulings of 12-16): the domain still answers status queries, from the
  sources its network level takes, with a card that carries nothing a join could use: its label, its line and this
  machine's key (which a browse pins, so a typed address is browsed with the key its own card names), `browsable`, no
  pin, ticket, players, admins or present tag, and "this domain is closed: nobody can join it now" as its
  not-joinable. Where its player is present stays unsaid, as Q4's "not answering" has it.
- **The ticket** (B6): 8 random bytes, replaced every 60 s, each taken for 2 minutes (the newest two). A join by address
  carries it as its hello's token, as an invite's id: the card is an invite you fetch instead of paste.
- **Admission** (C14, B4, B5): a hello with a live ticket, from a key that isn't a member, while fewer than 7 joiners
  by address are building and fewer than 3 from its address (4, "Joins run side by side"), starts the join at once, before any of the invite's checks: it is welcomed if the visibility takes the address the
  hello's connection completed its handshake from (`JoinRequest.from`, transport.md 6.8; none after a migration counts
  as no address) and there is a place left of 8. The join then runs as an invite's (4, "Joining from a
  cut", and its joiner builds the world's scripts first, as 4 says), against the pin of the session as it was when it
  started, and its `Admit` says what the joiner is to this machine's player, as any does (4.4, "Which role a player
  gets"). A refusal says why to both players: "this domain takes joins from its LAN and VPN only", "full:
  …", "this domain is closed: nobody can join it now", "busy: other players are joining; try again later". The
  card says nothing while the places to get ready in are taken: the hello is answered "busy", which the joiner waits
  out by itself (4) [V: `a_join_by_address_past_the_cap_asks_again_by_itself_and_gets_in`], where a card that turned it
  away ended the join.
- **Joining by address** (`Want::JoinAddress`; the console's `join <address>`, the Sessions page later): the manager asks
  the address for its card first, from the machine's one port (`crate::way`), while the running session goes on: three queries 0.6 s
  apart within 2 s. Then it checks the card's signature (pe-net-crypto `StatusCard::verify`), the build against this
  one's, "not joinable", the ticket's expiry, a favourite's saved key if one was given, and that the card isn't this
  machine's own. Only then does it leave the session and join, dialling the address it asked (not the reply's source)
  with the card's invite. A failure leaves this machine where it was, with the reason on the menu ("Couldn't join:
  …"). Where nothing this player may join answered, the line can't say whether the other is offline or lets nobody like
  this one in, since only friends see each other online: "You can't join Sam now. They may be offline, or have no domain
  open to you.", or, at an address with no player known, "No domain you can join answered at this address. It may be
  offline, or not open to you." (`way::Missed`; the console says at which address and port). An address
  is `host`, `host:port`, `[v6]` or `[v6]:port`; the port is 24642 when none is given, and a name is looked up.
- **One endpoint** (@ticket:primordial-engine/domain-browser-one-endpoint-for-every-session-b5; transport.md 6.1):
  every session a machine runs, the present one and any connected in the background, is on the machine's one socket
  (`Presence::mux`), bound by the first networked session at the set port (24642 unless `--listen` names another) and
  closed when the run ends (a socket on another port, taken while the set one was busy, closes with its last session). Each session has a tag there (`Endpoint::tag`), which its card, its invites and its
  reply codes carry (`pe2:`), and every dial names the tag of the session it means. So every domain open on a machine
  answers at its one port, under its own settings (the user's ruling of 2026-12-16 on one endpoint, option "a"): a tagless status query gets
  the present domain's card with the others on its also-here list, and a tagged one gets that domain's card
  (transport.md 6.8). If the set port is busy when the socket is first bound (perhaps an earlier copy of the game),
  the socket takes a port of the OS's choice after `REBIND_WAIT` (2 s) and says so ("port 24642 was busy …"), once per machine:
  later sessions share that socket with no warning. `--advertise` naming the busy port fails instead.
- **Present at** (`address::Presence`, `StatusCard::present`, card version 4): a machine connected to several domains
  has its player present in one, the socket's default session (`Mux::set_default`, at start and on Enter). Every card
  of the machine names the present session's tag while that session has a card, and a join asked of another of its
  cards follows the player there with a query naming that tag (`address::follow`, in `resolve` and the Sessions
  page's favourites and recent players) if the same key answers; otherwise the card's own domain is joined where it
  answered. A present session with no card (Closed) gives no other card its tag, so where the player is stays unsaid
  (the plan's Q4: "not answering"). The present card names no other. Enter sets the presence (`Running::arrive`),
  and the cards follow at their next tick.
- **A card without a tag** is an older build's: it can't be dialled, and a join, connect or browse of it says the
  domain "runs another version of the game" at once. A dial the other machine refuses as meant for another session
  (pe-net's close code 11, transport.md 6.3) isn't final: the next dial tries again.
- **The card names its line** (`StatusCard::line`, the session's line id, the same on every member's card), so a
  machine can tell a card for a domain it is already in (B2's guard, B7's Enter on such rows). It is the line's, not a
  lasting domain id: it changes when the line does (a desync repair that splits lines), and then the already-in guard
  falls back to the pin and the inviter's refusal.
  A connect still joining is known by its card's line too, and by the session it goes through (that player's key and the
  session's tag), so another player's card or a fresh invite for the same domain is refused as well, though the domain's
  epoch has moved on: "you're connecting to … already"; nothing under way stops [V:
  `a_domain_still_being_joined_isnt_joined_again_through_another_player`]. A connected domain is still known by the
  session it was joined through, so an old invite of that player's is refused too. An invite names no line, so one from
  another player is known by its pin alone. A row for a domain still being joined says "Connecting" where a connected
  one's says "Connected". The line is the card's claim until the join is through: a card that names another domain's line
  keeps this machine out of that domain for as long as that connect runs, and no longer, since a joined session goes by
  the line it runs.
- **`status <address>`** on the console says what a card holds: the label, the visibility, the players, the admins,
  the round trip, and whether it can be joined.
- **The port** (C13): 24642 by default (`--listen` still names another). A LAN, Tailscale (100.64/10
  counts as LAN and VPN), a forwarded port, or one the router opens when asked ("Asking the router"). The friend kit's firewall lines name 24642.
- **Trust on first use** (@design-reviewer's L4 on f4ac4171): the first card from an address is taken on trust, as an
  invite pasted from a stranger is, so an attacker on the path could answer with its own key the first time. The
  card is signed by the key the join then pins in TLS, so a forged reply can't pair one session's key with another's
  pin or ticket. Favourites pin the key: the first verified answer to a favourite saves its key (4.4), and a later
  card with another key is flagged on the Sessions page.
- **Judged on the agreed world** (@design-reviewer's M1 on f4ac4171): the card's visibility and admins, and the
  visibility a join by address is judged on, come from the agreed world (the state at Cv), never the predicted one,
  so a predicted change that agreement later voids opens nothing even for a moment. The join is judged on the
  visibility read when its hello arrives, not on the card's last tick. At Internet a connection whose address moved
  since its handshake is still taken (the address doesn't matter there); at LAN and VPN it is refused.

### 4.4 Domains, favourites and the LAN

The Domains atlas (`crate::sessions_page`, `crate::browse`, pe-render `page_list`) replaces the single Sessions
list. References to the Sessions page below refer to this atlas.

- **List** opens with the current domain selected. Each domain appears once on the left. Its actions and
  status appear on the right. Three fixed columns show independent icons for Saved locally
  (square), Joined (diamond, barred for a read-only join) and Open by a friend (four-point star).
  A key above the rows explains the facts available on the page. An unknown fact leaves its cell blank.
  A faint dot means a confirmed no. The plain diamond confirms membership alone. The bar requires an
  explicit read-only status. Here marks the player's location.
  The list includes the local home (also the inventory), the current domain and background connections. It shows
  Connecting until a background world arrives. Remembered domains stay listed even while offline.
  Each session on the right has its own line. A friend's report of a local session adds the star to that
  session instead of duplicating it. Other live sessions offer Join (ask twice), Connect and Browse as their
  cards allow. Confirmations bind the domain, verification state, line, answering player, address and tag.
  The star reports discovery through the domain's people or previous players, as defined below.
  A friend's new domain appears by name. An unfamiliar card claiming a remembered id or the home's
  name stays separate and says Unverified. Only the local home has Inventory and the saved mark.
  A different session of the home reported by one of its people names the player who reported it.
  A connecting line says Connecting until a matching local id and line can identify it. A match on a new
  domain folds the card into the connected entry even before the next browser poll.
  Duplicate names show the age of the last visit where available, with numbers to break ties. Sessions
  name the player who reported them, with a short line code for multiple sessions from the same player.
  Forget on an offline unsaved visit takes two presses within ten seconds. The poller writes the change.
  This removes the visit from the directory and leaves files, favourites and recent players intact.
  Opening or merging timelines and read-only membership need separate support.
  A favourite address alone establishes no domain identity, and browsing without joining is not a read-only join.
- New session keeps its existing restart meaning. A player visiting a domain can Leave this domain. Cancel and
  recovery controls stay available when browsing another pane.
- **Access** holds the current domain's join, network, browsing and privacy controls when available.
- **Scripts** (`crate::scripts_page`, `crate::script_list`) lists the current domain's scripts, those that aren't
  running first, each with why; the one that changed last says so. While they are held back (logic.md 6.2c), "Start the
  scripts" is on top. Each has a page of its own with Try again, for one that has no running version, and Remove, which
  asks first and says what goes with it. "Keep it" stands where Remove was. If what goes has changed by the time of the
  press, nothing is removed and it asks again.
- **Find** keeps the address field and the discovery lists below.
- **Long lists** scroll through a six-row window. Find, Access and Kin also offer Previous and Next
  on overflow. The address field and status lines stay outside the scrolling rows. Scrolling Find releases
  keyboard focus and clears pending confirmation. If rows disappear the window clamps to the remaining list.

- **Players you've been with** (the domain browser's minimum for the v0.1.2 kit, so two players never get stranded in
  separate domains; the user's U3 (a), 2026-11-30; `crate::recent`): every player this machine has been in a session
  with, kept on this machine in `recent.toml` beside the identity (at most 32, the most recently seen first, each with
  up to 4 addresses its machine advertised, and the one this machine last joined it at if that isn't among them, asked
  first: a player with a forwarded port usually advertises only addresses at home. Never the address a player's own
  dial came from, whose port its router may have opened only for a while). A session's hook notes each member whose addresses it learns (its
  welcome's members, a joiner's hello, a joiner another member let in), never this machine; the browser's thread
  writes the file. Each row names the player and says the domain its machine answers for now, its players, ping and
  "joinable" or why not (full, another build), or "not answering" (offline, or in a domain that takes no joins, which
  answers nobody). A domain that takes no joins but may be browsed isn't said to be where the player is, since its card
  doesn't say so: the row reads "<domain> can be browsed, not joined" and offers Browse alone. Only a card
  signed by the player's own key counts for its row. Join (asked first) joins that domain through that player's
  machine, its key pinned: any member of a session can be joined through (4, "Every member takes joins"). Save keeps
  that machine as a favourite. Following a friend into a third player's domain (presence) is M2 (the user's U2 a).
- **Friends** (the user, 2026-12-22: "when you add someone else, that immediately grants them the ability to visit you
  and do things with respect to you, but not the other way around"; @ticket:primordial-engine/friends-list-adding-someone-is-a-one-way-grant-t;
  `crate::friends`): this machine's own list, at most 64, in `friends.toml` beside the identity.
  - **A grant, one way.** Adding counts at once, with nothing to accept, and either player takes back their own at any
    time. What it allows is decided by the machine of the player who gave it, from its own list: no server, and no list
    is shared. Mutual is both at once; nothing needs it.
  - **Telling the other game:** while two players are in a domain together, each game tells the other whether its player
    added them, over the link between them (transport.md 6.11): when the link comes up, and on each change, at most every
    0.5 s. With an addition goes a secret drawn for the two, which removing them forgets.
  - **What a player sees** (`Browser::kin`): the friends by name, a mark on the mutual ones, then the others they've been
    with. Someone who added this player says "Added you" there, first among those, until this player adds them back or
    hides it, for good (the last 256 hidden are kept). Nothing says that someone took it back; the line or the mark goes.
    A stranger can cause that line and nothing else, and at most 32 are kept besides the friends' own and the hidden ones.
    Two players in two domains at once have two links, and a note on the slower one can count last; each link says it
    again when it comes up, and the mark or line it leaves wrong until then grants nothing.
  - **Names:** a name of this player's own for a friend, never sent and never logged, else the name they last went by.
    The recent players' names are kept too, so both show by name in later runs.
  - **The file** is written before a change counts, and is on the disk before it takes the old one's place, so a change that
    can't be saved isn't made. On Unix only its owner can read it. One that can't be read, or isn't whole (it lacks its
    first or last line, or a player's key, or a friend's secret), is left as it is: nobody is told anything, and the list
    can't be changed until it can be read.
  - **A confidant** is a friend marked as one, on this machine alone (`confidant` in the file). The mark goes when they are
    taken off the list. A domain can give a confidant another role than a friend ("Which role a player gets", below).
  - **Console:** `friends`; `friend add|remove|hide|confide|unconfide <key>`; `friend name <key> <name>`. It names players by key, since the
    console is logged.
- **Which role a player gets** (guest rights; the user, 2026-12-23: "different levels of relations to existing other players /
  admins in the session determine the new role they receive"; agreement.md 8 has the table;
  @ticket:primordial-engine/guest-rights-piece-5-which-role-somebody-gets-wh). A game says what a player is to its own
  player, and the table of the domain gives the role.
  - **What a domain starts with** (the user, 2026-12-23; `Genesis::table`). The highest row that fits counts, and an admin
    can change every one:

    | Who comes in | A player's home | Any other domain |
    |---|---|---|
    | a confidant of an admin | Admin | Admin |
    | a friend of an admin, or invited by one | Guest | Admin |
    | a friend of another player | Guest | Guest |
    | a stranger | Guest | Guest |

    Every opening starts with these again: a domain's file doesn't hold its table yet. The home in safe mode is a home; the
    built-ins, also where they stand in for a home that can't be opened, are a domain like any other
    [V: `whoever_comes_in_has_the_role_the_domain_starts_with`, `a_world_opened_alone_names_the_opener_only`].
  - **Who lets somebody in** says in the `Admit`: confidant or friend, by their own list; else friend, if the player came
    with their invitation or an admin invited them by name (world-model.md 8.1, `Invited`); else stranger. Who is on the
    invited list only because they were here when the domain was made invite only may come back, and is nobody's friend
    for it
    [V: `an_admit_says_what_the_joiner_is_to_this_player`].
  - **Every other game** reports a friend or confidant who is here, if the table then gives them a higher role
    (`crate::raise`): when somebody comes in, when its player becomes an admin or no longer is one, when its player's list
    changes, and when it has come in itself; so a player's role doesn't depend on who was there first. An admin's game
    reports whomever an admin invited by name too. It never does so when only the table's rows change, nor when an
    admin invites somebody who is here already: their role is changed in Kin. It signs
    nothing that would have no effect, so a domain of old friends costs nothing
    [V: `a_game_reports_whom_its_player_s_list_raises_and_nobody_else`].
  - **It isn't a secret:** the entry names the relation, so every game in the domain can read that this player is that one's
    friend or confidant. The list itself, and any friend who isn't there, stays with its owner. No page shows it.
  - **A player who may let nobody in** answers a join as a closed domain does, "you can't join this domain now". In a
    domain open to anyone, and to somebody on the invited list, it says "only an admin can let you in here: join
    through an admin", unless the domain is closed.
  - **A player whom an admin keeps out** hears "you can't join this domain now" from every game, before any welcome, and a
    domain that isn't open to anyone doesn't show itself to them
    [V: `whoever_is_kept_out_is_refused_before_a_welcome`].
  - **A joiner let in by a player who is no admin** and never finishing is removed by an admin's game, as if whoever let
    them in had gone (4: the backup admins).
- **The pages on roles** (guest rights, piece 7; `crate::roles_page`). They read the agreed table and give back the change an
  admin asked for, which the session's desk signs (`crate::gov_desk`); the table refuses what may not be.
  - **Kin, a player, Rights:** the role, a switch for each right for this player alone, and **Always here** in a saved domain.
  - **Domains, Access, Who joins as what:** a role for each of the four rows; **Roles:** the domain's roles in their order, each
    with its rights. Who isn't an admin sees all of it greyed.
  - **Domains, Access, Open without admins:** 30 s, 2 min, 10 min or 1 hour (4.1h); a time set some other way is shown,
    and none of the four is marked [V: `how_long_it_stays_open_without_an_admin_is_a_row_of_access`].
  - **What a player reads by themselves** (`crate::role_news`): their role on coming in, and when it or its rights change.
- **Asking** (`crate::asking`): under Access a guest reads what they may do, with **Ask** beside what they may not. It goes as a
  message to every game here; the admins read it in Kin with **Allow** and **No**. One request at a time for each player, and
  after an admin's No every game drops theirs until the domain closes. Allow is a change of that player's rights like any other
  [V: `a_guest_asks_an_admin_and_hears_the_answer`]. It gives only the right the admin read: if the guest asks for another by
  then, nothing is given, and Allow is grey for a second after anything there has changed (No, after the players who ask have).
  A request nobody answered for a minute may be sent again, so an admin who comes later can read it.
- **Everything they brought, Delete all** (`crate::spawn`, `Job::ClearOf`): on a player's Rights page, and on the page in
  Kin of somebody who has left. For admins; the first press counts them and asks, "Press again to delete 214
  things … made here."; the second does it, in batches as Clear. It takes the topmost things that
  player made, wherever they are. What somebody holds stays, and so does a thing with something of somebody else's in it,
  whole; the page says how many. What world logic made is nobody's. It is grey for an admin's things, who may have built the
  domain (somebody away: by the role an admin chose, or whether they held Admin or let friends in before). It reads the
  whole world once to count and up to four times to delete, off the frame's thread and only at those presses.
  - **In a domain with a range** nobody has all of it (`WorldSnapshot::has_everything`), so the second press signs one act for the whole
    domain, `Input::Clear` (world-model.md 7.8b). What runs loses their things at once, what stands still when somebody goes
    there. The question says "at least 214 things", by what is near, and that it can't be undone; it's asked with nothing near too
    [V, once they have run: `what_is_near_is_not_taken_for_the_whole_domain`,
    `what_somebody_made_far_away_is_gone_when_a_player_gets_there`].
  - **The same question elsewhere:** Clear and Clear what I added take what is near and say that there may be more farther away. A
    domain's list says that it has the things around the player. The hint before leaving never says that somebody has all of the
    domain. While a whole world is still arriving in portions (`is_part`), counting and clearing wait as before.
- **Buttons follow the rights** (`crate::may`): one that can't work is grey and the page says why. Access and Invite are the
  admins'; **Take out** and the Archive's **Import** need the right to bring things. Nothing rests on it: the world refuses
  what may not be, and while the table isn't known every button looks open.
- **Who is online** (the user, 2026-12-22: "i also want the ability to see my connected friends' status and open domains";
  who sees you online: "Friends only"; `crate::standing`; transport.md 6.12): each person in Kin says whether they are online
  and which domains they have open (`Person::online`), if they added this player, whether or not this player added them.
  - **How:** the two games keep one small connection open, whichever of them can be reached. Each says over it whether
    its player added the other, and to a friend also the cards of the domains that friend may see, by each domain's own
    settings as for the machine-wide ask (`Presence::here_for`). It says so again when either changes.
  - **Who has one:** friends, and players who added this one unless their line is hidden. Between two who are neither,
    nothing is sent or answered. If only one of them added the other, only the one who was added is shown anything; a
    game that breaks the rules could still take the connection itself as a sign that the other one runs.
  - **Taking someone off the list** tells their game first, if it is there, and then closes. If it isn't there, it finds
    nobody when it comes: the secret is gone, so nothing answers.
  - **It is what one machine sees.** Two may disagree for a while, and nothing depends on it. Quitting shows at once; a
    crash or a lost network after up to 90 s.
  - **Nobody is looked for** once they haven't been linked or played with for 7 days, since whoever has their address by
    then would see this machine's. Opening a page that shows people looks for everyone for the rest of the run.
  - **"Let other players find me"** (the setting `net.find_me`, on by default): off means silence. Every connection closes,
    and nobody who looks hears anything. The port stays open, since sessions use it.
  - **One copy of the game per machine** has them, the one with the set port.
  - **Asking, browsing and joining over it** (`crate::way`): all three leave from the port the connection uses, so they get to
    a player whose router lets nobody else in. The Domains page asks everyone who is connected, first where they are now.
    A join or a browse of a known player asks there too, beside the address of the row. If the same session answers at both,
    the connection's address is taken, which is surely theirs: a card is public, so whoever has their old address could
    show a copy. If another session of theirs answers at the row's address, that one is taken, since one player's two PCs
    share a key, unless its card is an old one, whose ticket has run out. If only the connection answers, the row's address
    has 0.4 s more. If only the row's address does, the connection has the whole 2 s of the query, since its answer may be
    lost and asked for again, and a copy would win meanwhile. A favourite whose own address answers nobody shows the domain
    its player has open where they are connected, and says that domain's name.
  - **Console:** `online`, and `online on|off` for that setting.
- **Messages between friends** (the user, 2026-12-22: "Yes, messages after the keyboard"; `crate::messages`,
  `crate::talk_page`): short texts of at most 160 characters, from a person's page in Kin, typed with the window's or the
  in-game keyboard.
  - **Who may write:** adding someone lets them write to this player, not the other way round. So a game takes and
    confirms only what players on its own list wrote, and writes only to those who added its player.
  - **On the line** they are part of what a game says over the standing connection anyway, of which only the newest
    matters: the messages the other hasn't confirmed, the oldest first, and which it received last. So none is lost or
    doubled when a statement is replaced or the link drops. They stand among the cards as a record no card looks like, so
    a build without messages passes over it. At most 4 KB for each person; if it gets tight, cards are left out.
  - **Numbers** run in a series with a random name, kept with them. A game that forgot its numbers starts another, which
    the other side takes from its beginning. A confirmation names the series it is about.
  - **A data folder from a backup,** or one that two PCs write from, gives a number out twice. So each message has a random
    mark, and a confirmation names the last number with its mark. If it isn't the one this game gave that number, the game
    starts another series. Whoever is told a number they have under another mark takes nothing until then. A message that
    comes again is known by its mark. The last four series of each person are remembered.
  - **Written before it counts:** what is said comes from the disk, so nothing is confirmed that a crash could take.
  - **While the other is away,** messages wait on the sender's PC, at most 20 for each person. They can be taken back
    until they went out once. If the other takes the sender off their list, what waits doesn't go out: a game sends
    nothing on a new link before it has heard the other's word on it.
  - **Kept:** `messages/<key>.json` beside the friends list, the last 200 with each person, not encrypted, on Unix for its
    owner alone. A file that can't be read is left as it is, and nothing is taken from that person meanwhile. Deleting
    them deletes them on this machine only, and what still waits isn't sent any more.
  - **Told quietly:** Kin counts the new ones, the dial marks it, and a line says who wrote, at most once a minute for each
    person. What they wrote is only on their page, since others may see this player's screen. Nobody is told whether
    something was read.
  - **Neither the texts nor names are in any log,** and pe-api doesn't give them to agents.
- **Asking the router** (the user, 2026-12-22: "Ask the router to open a port", "Yes, on by default";
  @ticket:primordial-engine/symmetric-player-to-player-connections-one-stand; `crate::router`): the game asks this home's
  router to open its one port, so that friends reach this player without anyone setting up the router (transport.md 6.13).
  - **When:** while the run holds the set port, "Ask my router to open the port" (`net.ask_router`, on by default) is on, and
    so is "Let other players find me"; never in a `--headless` run, which has no player. Either one off, or quitting, closes
    it. A refusal, or no answer, is asked again after 15 minutes. Only one line on the settings page says how it went; it never interrupts.
  - **Network under Configuration** shows both switches, even without voice. Turning off "Let other players find me"
    greys out the router switch and shows it as off. Turning discovery back on restores the router preference.
    With discovery off, friends cannot see each other online. An open domain can still be found at its address.
    The router status wraps below the switches. Turning either off hides the address immediately and shows
    "Router requests are off". This describes the setting. The router may still have the port open.
    With both on, a missing service or port shows "Router requests unavailable in this game". An installed
    service still reporting Off gets one second at menu startup or after a switch changes to show
    "Checking router status…" while it catches up. The outside address stays on this page, out of messages and logs.
  - **What the line says** (`router::State::line`): "Your router says it opened the port", with the address to give to
    others; that another router stands behind it, so it may not help; that it refused; or that it doesn't take such
    requests. It doesn't say that it works, since only someone who gets in proves that.
  - **What stays after a crash:** an opening ends by itself within 2 h. A router that only makes lasting ones keeps it, so it
    is noted in `router.txt` in the data folder before it is asked for, and closed at the next start at that router. The
    note goes once the router says that the opening is gone. Until then it is tried again every 15 minutes, or, while an
    opening of this run stands, with each renewal of it. A router is known by its address alone, so another one at the same
    address may say that it is gone; the next start at home then asks for the same port, and so finds the old opening.
  - **Left alone:** other devices' openings, and one the player set up by hand, which is used as it is and never closed. A
    port the router doesn't say is free isn't asked for. The game knows its own opening by its name, as the router lists it.
  - **Where it asks:** at whatever router the PC is behind. From inside, a hotel's or an office's network looks like a home,
    and so does a VPN that takes everything, if its far end has a private address: they are asked too, and mostly say no.
  - **The first session** of a run may start before the router has answered, so it doesn't list the outside address; those
    after it do.
  - **Console:** `router`, and `router on|off` for the setting. It doesn't say the address, since the console is logged.
- **Favourites:** each saved domain with its live status: label, players of the most it takes, ping (in buckets: under
  10, 10-50, 50-150, over 150 ms, so a round whose pings moved a little draws nothing new), and why it can't be joined
  if so ("no answer", "full: …", "it runs another build"). Join and Forget. A favourite added by address is pinned on
  first use: its first verified answer's key is saved. A favourite whose card carries
  another key than the saved one says "(its key changed)", and its Join reads "Join anyway": the second press saves
  the new key and joins with it pinned.
- **On this network:** the domains that answered the LAN broadcast within the last 10 s (not this machine's own, not
  ones already in Favourites), sorted by label. Join and Save.
- **Join by address:** a field typed into on the window's keyboard or, in VR, the in-game one (render.md 8.2a), or filled by Paste, then Join, Save, Clear and
  Paste. There is no keypad (the user, 2026-11-29: "remove the digit input pad for connecting to an address in
  sessions, we will build an in game keyboard eventually"). The console's `join <address>` also works. In the window a press on the field gives it the keyboard (a caret and a
  brighter outline; render.md 8.2's `UiOutput::text`): the keys type instead of walking or flying, Backspace edits,
  Enter is Join (it asks first, so two Enters join; an edit in between takes the question back), Ctrl+V is Paste.
  Escape, a press off the field and its buttons, or the dash closing or turning to another page let go. Paste takes
  the first word on the clipboard (or in `friend-test/paste.txt`) that reads as an address. The field is checked by
  syntax only, every frame (an IP address and port, or a host name and port: `address::parse_target`); a name is looked
  up only when Join is pressed, by the session manager's thread, never the frame's. In the live v0.1.1 test, a lookup
  per frame of a half-typed `2` took 5.3 s a frame.
- **Connect** (domain browser M2, B7, with B1's background connect): every row that can be joined (Players you've
  been with, Favourites, On this network) and the typed address also offer Connect beside Join. Connect joins that
  domain in the background and keeps the player where they are (`Want::Connect`), at one press, since nothing is left.
  It is off while a swap runs, for a domain that can't be joined, and once the player is in `session::MAX_DOMAINS`
  domains. While the player is connected to other domains, the left panel shows each by
  its label, with Disconnect (`Want::Disconnect`), which asks first ("Press again to disconnect: you leave <domain>")
  and names that domain by its id even if the list moved. Each also offers **Enter** (`Want::Enter`, one press).
  One still coming in is entered once it is ready, and offers Stay here until then.
- **Enter** (the user, 2026-12-20: "fog rolls in to occupy your vision, then recedes as you arrive at the new
  location"; "stay visible"): the player goes to a domain they are connected to, and their body stays where it was,
  idle. The manager waits until that domain's world is in and has reached its present (`session::CATCH_UP_WAIT`, 10 s at
  most: a machine that can't keep up with two domains at once may never see it, so the player then goes in and watches it
  catch up; the row says so meanwhile), then the fog closes in over the
  domain the player is in (render.md 6), and only in shut fog do the domains change (`session::enter_on`). The dash
  closes as the fog begins to; opened again, it offers Cancel. Until the change, nothing has happened to the domain the
  player is in: Cancel, that domain's loss, or a change that didn't work lets the fog recede there, and the domain they
  were going to stays connected if it is still there. The manager answers everything else meanwhile, a Quit too.
  `Want::EnterAddress` (the console's `enter <address>`) connects first, then enters by itself; one that can't be
  joined says why and changes nothing.
- **Travel** (the user, 2026-12-20: "you leave it"): as Enter, and then the domain the player was in is left. Join on a
  row or an address does this (`Want::TravelAddress`; the console's `travel <address>`). The portal isn't built yet, so
  the fog stands in for it.
  - **Join first, leave after.** The join runs in the background and the player plays on, so one that fails costs
    nothing. What fails for a passing reason (somebody there left meanwhile, the link closed, others are joining) is
    dialled again as in 4.3, the menu showing it as still joining, with Cancel.
  - **The old domain is left once the new one has taken the player in for good:** their admission lies below its settled
    frame (`Sim::settled_in`), so no late entry can undo it. While somebody there is silent nothing settles, so it is
    left after `session::SETTLE_WAIT` (10 s) at the latest. A new domain that is lost before that brings the player back
    to where they were, in the session they never left (`session::leave_behind`). Who travels on at once leaves both behind;
    who turns back before that keeps the one they go back to; who leaves the new one themselves leaves the old one too, but
    for their home.
  - **If the domain the player is in is lost while the join runs,** the travel goes on: they are in a session of their own until it is in,
    or back in the domain they had come from, and leave that one then (`session::lost_here`). Only a home that had run on in
    the background goes there again and stays connected. An Enter is called off, and the domain it joined stays connected.
  - **Called off** (Cancel, Stay here, or another travel) before they are there, or failed at the last step, the domain
    joined for it is left again.
  - **With `session::MAX_DOMAINS` domains already,** there is no room for one more at once. If one of them is about to be
    left anyway, it goes now; else the domain the player is in is left first, as with `Want::JoinAddress`, and the first
    press says so.

  A leave runs on a thread of its own (`session::Leaves`), so one that waits (a dead link, up to `leave::MAX_WAIT`)
  holds up nothing else. Three things still wait for it: a Join or Connect to that domain is refused until it ends
  ("you're still leaving <domain>: try again in a moment"); the home, if it is what is being left, opens again only
  once its last save is made and its lock let go, and after 2 s (`HOME_LEAVE_WAIT`) its leave is cut short for that;
  and a Quit waits for every leave under way, a second Quit cutting them all short.
- **Domains you're in already** (by the line their card names, `StatusCard::line`): a row for the present domain says
  "You're here" and offers neither Join nor Connect; a row for a connected one offers Enter there in place of Join,
  and "Connected" in place of Connect. The manager's own guard refuses a Join or Connect to them anyway (B2). These
  rows are a display convenience, never a check: a card's line is the answering machine's own claim, and lines aren't
  secret, so a hostile card naming another domain's line only hides its own Join from the player. After a line split,
  the session's line no longer matches its cards until the next swap, so such a row shows Join again and the
  manager's pin guard takes over (@engine-architect's Low on B7 part 2).
- **Join asks first,** as the menu's Join does: the first press says "Press again" on its button and what happens; only
  a second press of the same button within 10 s joins (`Want::TravelAddress`). Nothing is offered while a swap is
  under way. A failure shows under the lists until the next press. Each row's buttons name their domain (a slot per
  list and address for the page's life, and per session tag for a LAN row), not their place in the list, so a second
  press after the list moved joins the domain the first named, or nothing if it left (@shader-reviewer's M2 on
  f4ac4171).
- **The poller** (`browse::Browser`, a thread of its own, from the menu's start): only while the Sessions page is open,
  every 3 s it asks each favourite's address (names are looked up again and again) and each recent player's addresses (one
  query per address), and broadcasts the query on UDP 24642,
  to 255.255.255.255 and to each private IPv4 address's /24. The queries leave from the machine's one port, the broadcasts
  from a socket of their own (transport.md 6.1); replies are matched by nonce (transport.md 6.8). Names are looked up on a
  thread of their own, so the poller never holds the port while it waits for one. A favourite with no answer for two rounds says "no answer". It finds no machine on another port
  (add it by address), nothing over a VPN (no broadcast: add a Tailscale address by hand), and no IPv6 LAN in M2. The
  directed broadcast assumes a /24: on a wider subnet only the limited broadcast (255.255.255.255) finds domains. LAN
  rows list joinable domains first, then by label.
- **Several domains on one machine** (one endpoint, 4.3): a broadcast's answer is one card and the machine's
  also-here list; the poller asks for each tag on the list, so every domain the machine has open shows as a LAN row of
  its own, keyed by the machine's key and the session's tag, never by address (@fable-reviewer's condition). A LAN
  row's Join, Connect and Browse name its session by that tag (`address::Target::Session`) and never follow its card
  elsewhere; a favourite or a recent player is asked by its address alone and follows its player (4.3, "Present
  at").
- **favourites.toml** in the data folder, beside the identity file: one `[[favourite]]` table each with `address` (as
  typed), `label`, and `key` (64 hex, the card's key when it was saved). Written whole to a temporary file and renamed;
  read back leniently (a line or table it doesn't know is skipped). At most 64.
- **Remembered domains** (@ticket:primordial-engine/remembered-domains-every-domain-you-were-admitte; the user's rulings
  of 2026-12-19 and 12-20, @coordinator-opus's of 12-21): the Domains list is one list, one row per domain, with
  independent flags, never a category: saved locally, joined now (with read-only), open via a friend.
  - **A domain's lasting id** names the world, not a session: 16 bytes made when the world first starts (the home's
    `domain.toml`, `domain = <32 hex>`, made on the first load that finds none; a session of a preset gets a fresh one).
    Every session, fork and timeline of the world carries it in its genesis record (format 4), which the line covers,
    and in its status card (version 5, `StatusCard::domain`). The line stays per session. Any later path that opens a
    world from saved content (a fork, a timeline, a kept read-only copy) carries the source's id.
  - **domains.toml** in the data folder, beside `recent.toml` (`crate::domains`): at most 32 domains, the most recently
    admitted first, each with its label, when this machine was last admitted, its last line, and its people: at most 8
    members seen while this machine was in it, each with its addresses as Players you've been with keeps them. A domain goes in when this machine opens its
    own save of it (the home) or a welcome admits it; a world opened here that isn't saved (the built-ins, a preset)
    goes in only once someone else has been in it. When full, one that isn't saved here and has no people goes first,
    else the oldest; its people are the members the session's hook learns, on the same paths as Players you've been
    with, never this machine. A domain saved here (the home) learns its people, name and line only in the sessions this
    machine opens from that save: anyone who has seen a card can open a copy with the same id, and whoever is met there
    doesn't count. Nor does it where the player comes back into their own home through somebody else, as after a crash: a kick
    there takes nobody out of its people either, until the home is opened from its save again. Someone who counted before this rule stays in the file. Membership changes while this machine is away aren't learned. Someone an admin kicked, or
    whom the game split from, stops being one of its people until seen there again. The first session opens before the
    browser starts, so what it notes is held until the browser takes it in. Written whole and renamed, by the browser's
    thread.
  - **Who is asked:** the remembered domains' people (the most recently admitted domain's first), then the players
    you've been with, each key once with every address known for it; at most 64 of their addresses a round (3 s). Past
    64, the address each answering person answers at is asked every round (for at most 48 of the places), so its rows
    stay, and the others take turns, longest waiting first, from the most recent again when the page opens. A person's
    other domains on its machine's also-here list are asked for by their tags. The machine-wide ask (Private, 4.3) goes
    to at most 8 silent people per 60 s, in turns the same way, the ones whose Private domain is listed kept. No
    LAN-only rows.
  - **An id is a name, not a proof** (@engine-architect): anyone who has seen a card knows the id and can write a record
    claiming it. A live session is listed under a remembered domain only if its card is signed by one of that domain's
    people, timeline by timeline; any other card naming the id adds nothing to a session they signed for, and else shows
    as a row of its own (`remembered: false`), as does a domain a friend has open that this machine was never admitted
    to.
  - **The rows** (`browse::Listing::domains`, `DomainRow`): the remembered domains (the home first if it was never
    admitted), then the unremembered ones by label. `saved_locally`: the home, and any domain of
    which a version is saved here. `joined_now`: a session of it
    runs here. `read_only`: this machine is in a read-only temporary copy of it; nothing supplies that state yet, so it
    is always false. `sessions`: each live session a friend's machine answered for, one per line (the joinable or nearer
    answer stands), joinable first; several are timelines, and none is picked. A full one stays, saying so. A card
    naming no id (an older build's) isn't listed, nor is one of a domain that can only be browsed (`Row::browse_only`).
  - **Saved versions** (4.1a) have rows of their own in the same list, the newest first, at most 64: whose it is, who was in
    it, when it was saved, its size and what is wrong with it. Open and Delete each ask once more. They are read from
    their folders, never from `domains.toml`, so a full list of remembered domains hides none. The one that is open
    is this domain's own row and can't be deleted. A player's own says whether it can be merged later.
  - **What is kept for a merge** beside them (divergence.md 4.5u) follows, at most 64: whom it is for, its size and
    Delete, which asks once more. While a game writes it, it can't be deleted.
- **Cost on the frame thread** (@shader-reviewer's M1 on f4ac4171): the page's image is made once per content, hover and
  press (pe-render's cache, kept across frames since the page is shared with the dash), and only the first is drawn
  on the frame thread: any other is drawn on a thread of its own while the page keeps showing the image it showed, with
  that image's layout for hits and size. When the address and key slots fill up, the page cancels confirmations
  and ignores hits until the new slot assignments appear. Pings in buckets keep a 3 s round from
  changing the content. Who may join is read from pe-api at most every 0.5 s. Saving favourites writes a small file on
  the frame thread (a press) or the poller's (a first-use pin).

### 4.5 Browsing a domain without joining it: the serving side (M2, Q6 slice 3a)

A player who isn't a member lists a browsable domain's top-level objects and copies one out (design
api-eng/q6/design.md 5; pe-net's browse connection, transport.md 6.9). Every member's machine serves on its own
session's socket, connected sessions too, from its own replica; nothing is a world entry. Built in `crate::serve` [V
`serve.rs`'s rows; a stranger's own pe-net endpoint browsing a session, session.rs].
- **When it answers:** pe-net offers the browse connection while the agreed world says browsable, this machine answers
  browse requests (a local setting, on by default, in `answers-browse.txt` beside the identity: no rule obliges a member
  to serve; fable-reviewer; the Sessions page's **This machine answers browsing** row, Off and On, under Browsable),
  and the
  session's worker runs. The net hook checks once a second, after it sets the card,
  whose network level bounds browsing (pe-net enforces it). A world not in yet keeps the last browsable known.
- **Off the frame and the network threads:** the hook hands each request to the session's worker (`Serve`), which
  steps back behind the game's threads (on Linux only, see replica.md, "Threaded") and answers from the session's newest published snapshot; the hook sends the answers on
  its next tick. At most 16 wait; past that the answer is `Busy`.
- **One answer for every reason it won't answer**, `Unavailable`: not browsable, not answering here, its world isn't in,
  another line (the card's, `StatusCard::line`) or another build. So nothing is probed.
- **A key removed for cause** (an admin's kick or the game's split, which this replica's agreement reported; an undone
  kick lifts it) gets `Unavailable` for the list and for every copy but of an object it protected itself (the
  coordinator's ruling, option (b)). A removed player under a new key isn't blocked: keys are free. Nor is the key by
  a member that didn't see the kick (one that joined after it, or a home reopened): the world keeps a kick as a leave,
  not its reason, so each member knows only the kicks its own agreement reported.
- **The list is what the My Domain page's tab shows** (4.1a): the content roots without the home's scenery, hands,
  bodies or the domain's `World settings` root (12-17: a domain's settings are no object to take; a copy asked by its
  id is `Unknown`), each with its name, glyph, place, whether it is protected (it or anything under it) and whether its copy can
  be placed, and nothing about the players there. Its flags come from each root's shape (its blob references and
  protection, `WorldSnapshot::content_shape`) without copying a blob, and a list is reused for a second, whatever the
  world did since: it is for display, and a copy is judged afresh.
- **A copy is judged as an actor with no role:** only an object's owner may copy it while it, or anything under it, is
  protected (world-model.md 7.8), told by the requester's TLS key; `Protected` names nobody. Scenery, an id that isn't a
  root and an unknown id are `Unknown`.
- **Sizes before the download:** "placeable" is the take-out's insert's own rule on the copy's blob references
  (`pe_api::edit::insert_fits`: every blob travels in the change, and its names' and carried bytes are within one
  change's caps, 8 KiB and 768 KiB), which keeps a copy far under pe-net's `L_browse_copy`. A root that isn't is listed
  so, and its copy is refused `TooLarge` before anything is copied. Slice 3b's row inserts a listed copy. An object that
  holds a file (a picture, a sound) is never placeable, since only members fetch a file's bytes: the list says so, its copy
  is refused `Files`, and the page says "Join this domain to take out an object with files". One that this machine hasn't got all
  of, in a domain of which it has only a part, or that is a guess (world-model.md 2.5), is listed as placeable and refused
  `NotHere` when asked for: "Not all of the House is loaded in Sam's domain now. Join it and go there to take it out".
- **Copies taken from this machine:** each copy served is noted on this machine only, in `copies-taken.txt` beside the
  identity: who (the key), what (the object's name), how often and when last; repeats of one key and object fold into
  one line, at most 1,000 lines, newest first. A copy is noted when its answer is built, so a copy whose transfer was
  cut off still counts. The Sessions page shows the newest three under Browsable, **Copies taken from this machine**:
  each object's name and how many times, who took it and how long ago, and how many lines more; "none" without any.

### 4.6 Browsing a domain without joining it: the requesting side (M2, Q6 slice 3b)

A player browses a domain they aren't a member of, and takes a copy of one of its top-level objects out into the domain
they are in (design api-eng/q6/design.md 6; `crate::browsing`, `crate::mydomain`'s browse tabs) [V `browsing`,
`sessions_page` and `mydomain` rows; session.rs, a browse from another machine whose copy inserts].
- **Browse** is on a Sessions page row (Players you've been with, Favourites, On this network) whose card says browsable
  (`StatusCard::browsable`; off for a favourite whose key changed), and beside the address box for a typed address.
- **Its own endpoint** (agreed with @api-eng): one pe-net Core per process, a guest on the machine's one port (transport.md
  6.1; on a socket of its own if the run doesn't hold the port), with this machine's
  identity, so the owner of a protected object still gets its copy (the server judges by the TLS key). It runs only
  while a browse needs it, and stops at quit. Like the status asker (transport.md 6.8) it needs no session: a browse
  works from the Built-ins sandbox and outlasts an Enter. Known limits: it binds IPv4 only, as sessions listen on
  IPv4, so a typed IPv6 address isn't browsed yet; and it is a full `Core`, so its port also takes member handshakes,
  which nothing answers and which time out (@engine-architect's and @design-reviewer's Lows: a client-only `Core`
  would expose nothing, if pe-net grows that option).
- **The card first:** a browse asks the address's card. The card must say browsable, carry the key its row pinned (if
  any) and name its line; the browse then pins the card's key (fable-reviewer's addition) and asks for the list. If any
  of that fails, the tab says why ("Sam's domain can't be browsed: its admins haven't made it browsable").
- **Its tab on the My Domain page**, after the connected domains' tabs: its roots read-only on the map, with the header
  "<domain> · browsing · pick one to take out". Its list is asked again every 10 s while the tab is shown. Browses close
  with the page (the dash closed, or another section shown) and after 5 minutes (pe-net's `T_LIFE`).
- **Take out** is off, with the reason ("The Statue is too large to take out here"), on a root the list marks as too
  large to place, and while a take-out is under way. Otherwise it asks for the root's copy, and the page installed when
  it arrives inserts it into the domain the player is in then (after an Enter, the new one) through T1's take-out change, refusing someone else's protected object as T3 does. A refusal is
  said in player words: "Sam's domain can't be browsed now", "Its owner protected the Lamp: only they can take out a
  copy of it", "Sam's domain is too busy: try again", "The Statue is too large to take out", "The Lamp isn't in Sam's
  domain any more".
- One request at a time per browse (pe-net's rule): a take-out asked while a list is under way waits its turn. Past 5
  minutes a browse asks nothing new, and a copy under way still arrives, as the server lets it finish.

### 4.7 Files in the world (M3, A2)

Any file a player brings in becomes an object of its own, for everyone, and stays (the user, 2026-12-21: "evrything opens
as a new device / object automstically"). `crate::media` makes the object:

| The file | Its object |
|---|---|
| A sound this build decodes (WAV, FLAC, MP3, Ogg Vorbis; AAC in M4A with the `aac` feature, which the kits have) | A card with play, pause and restart on it, a `Sound` and a `Playback` that already runs |
| A picture (PNG, JPEG, WebP, a GIF's first frame) | A board of its shape, its longer side 0.6 m, and on its front a flat child whose material shows the file (`Standard.color_map`), turned as its camera said. The board carries the `File`, its card off |
| Anything else | A card: a drawing of its kind, its name, its size |

- **Bringing one in:** the Archive (`crate::archive`) lists every file in the folders the player allowed; one that is neither an
  `.obj` nor a saved object goes to `crate::media::Bring`. It says "Sharing with everyone here:", and the object stands on a foot
  in front of the player, facing them. Copies are saved where the Archive saves, in the Gnosarium folder.
- **What a file is** comes from its first bytes, never from its name. One that says it is a sound or a picture and doesn't
  decode is a card. The game never runs a file, and opens none but with its decoders.
- **What it says about whoever made it** (where, when, with what) is taken out before it is stored (blobs.md 2a). A damaged
  picture isn't shared. Nothing asks before a file is shared (the user's ruling, 2026-12-25). Below the
  files of a folder stands "Files you choose are shared with everyone here, with their names.", and after sharing one that may still
  say it, also one of a kind that nobody looks into yet (FLAC, Ogg and WAV sounds, 3D files, documents, archives), the player
  reads "This file may still say where and when it was made."
- **Its bytes** go into this machine's store in chunks before the edit is made, and the others fetch them (blobs.md 2a). A
  card shows how much has come.
- **The buttons on a sound** (`crate::mediaui`): aim within 5 m and press. A press is an ordinary edit of the `Playback`, so
  everyone hears the same, and whoever may edit the object may press. Beside its buttons a card is grabbed like anything.
- **Taking a copy:** while a local hand holds a file, a panel by that hand offers to save it on this PC, at the holding hand's
  trigger or R in the window. Only that player sees it. A program (by its name, as the system judges it) takes a second
  press. On Windows a copy is marked as come from the internet, so Windows warns before it runs.
- **Hiding a person's media** (`crate::hidden`): the People page lists whoever's pictures, sounds and files are in the world,
  gone players too, each with Hide or Show. The images and the shader of a material count as its maker's. Hidden, their cards and boards are
  blank, their materials show plain values and their files are silent, for this player only: `media.player.<member key>.hidden` in the local settings.

## 5. What pe-app needs from each crate

| Crate | Needs |
|---|---|
| pe-replica (@vdw-physics) | A constructor from a world config and a seed, taking the frame clock (`ReplicaConfig::clock`, so the view's `sim_time` is on the shared time base); `Driver::drive` over `&mut dyn Replica` and `&mut dyn Agreement` (section 3, step 4); the per-call budget of section 3 |
| pe-agree (@world-chunks) | A constructor from the member key, the line and the world config; `Agreement` (S3) |
| pe-diverge (@diverge-eng) | Its state machine with `on_event` over the ordered list of section 3, `receive` and `tick(now, clock)`, returning its actions (Repair messages, `Revote`, `RunSelfTest`, `WriteBundle`); a repair that is pending continues on later ticks |
| pe-net (@shader-lang) | `NetHandle`, the simulation's `Transport`, with its `frame_clock`; `control()`, a `NetControl` for commands and lifecycle outcomes (the hook's; section 3, step 1); `spawn_with`'s arrival callback, which wakes the simulation thread; the invite, reply and dial (pe-net-crypto and `Core`; transport.md 6) |
| pe-render (@ballpit-viz) | Part 1: `GpuContext`, `FrameSlot`, `Presenter`, the desktop hand's `HandFeed`. Part 2: `window::surface_and_context(Arc<Window>)` (it takes the creation lock itself), `DesktopView` for the main thread with `window_event` and `about_to_wait`, and `gpu::creation_lock()` public for pe-xr |
| pe-xr (@xr-eng) | A runner for the XR thread that takes the GPU context, a `FrameSlot` reader and the clock, and returns its `HandFeed` |
| pe-api, pe-mcp (@api-eng) | The snapshot port and the edit queue; WorldApi; pe-mcp's transports started and stopped as a library |
| pe-logic (@iter-bench) | `Settings::thread_stack()` |

## 6. The M1 demo

**The desktop player** (B, U4) moves only the camera's eye within the rig (WASD and right-drag, pe-render), and
touches with the desktop hand: `Hand::Right` from pe-render's `DesktopHandFeed`, read through `HandFeed` like pe-xr's
hands. Moving the rig itself, an input entry, is after M1: the demo does not need it.

**Scripted hands** (scripted.rs; the pull-ahead plan's T1, @item:primordial-engine/self-test-tooling-scripted-hands-in-pe-app-t1-th)
let a self-test touch the balls with nobody at the machine, in a window or headless. `--hands <routine|file>` plays a
script from the start, and typing `hands <routine|file>` into the console plays one at that moment (`hands stop`
gives the hands back). While a script is set, its hands replace the desktop hand, through the same `HandFeed`; they
never replace VR's ring while an XR session runs. A script is one step per line for either hand (`rest`, `move`,
`reach top|first|pile`, `lift`, `swing`, `wait`, `close`, `open`, `drop`), with rig-frame points and seconds; a
`reach` picks its target from the newest view when it starts and follows it. A target is a shared object with a
shape, hand-sized (a bounding radius up to 0.5 m) and within 10 m of the rig, that isn't a hand: the balls in the
pit, and on the friend test's plane every spawned shape, but not the floor or the templates parked 50 m below
(friend-test K4). With the member's own body in the view (the plane), a target must also be within 3 m of the rig's
origin across the floor, and a hand is kept within 3.9 m of it: a body-frame hand past 4 m on an axis is never sent
(`local::body_pose`; counted in `SimStats::hands_out_of_reach`, the trace's `out_of_reach=`), so a reach following a
thrown shape stops at the edge. The routines: `idle`, `sweep` (through the pile, side to side), `grab` (the top
target, lifted 0.6 m, held 2 s, let go), `throw` (the top target, thrown forward and up at about 4.5 m/s) and `share`
(the lowest-id target, which two members playing it at once both reach for: a hold is one member's, so one takes it
and the other's close takes nothing or a neighbour, a contention test). Each step logs its start, and a `reach` logs
the object it chose. The script's hands go through step 2 like
any other: its edges send the grab and the release, and a fast opening a throw. [V, sim.rs's
`the_scripted_routines_grab_lift_and_throw_a_ball`: each routine closes, grabs and opens once; `throw` throws once.]

The demo is the plan's M1 sequence (docs/refound-plan.md section 1, M1), as one script per machine: A opens the ball
pit and prints an invite; B joins on the desktop; both see and touch the balls; an agent on A edits the lamp script
through MCP; B's lamp changes at the agreed frame. The script drives pe-app through its configuration and MCP only,
so the same script is the two-process acceptance test.

**The acceptance test** is `crates/pe-app/tests/demo.rs`: both machines run headless (section 4, step 6) on loopback,
and each agent is the test binary again, launched by `--agent`. A's agent commits pe-logic's lamp, binds it to the
preset's Lamp with the script's `Blink` and `Glow` (a period long enough that it stays on), waits for the warm glow,
then commits a version that glows blue, one brighter at each step. B's agent reads B's own Lamp through B's MCP at
every kept frame around the change: warm up to `F + 1`, where `F` is the activation frame A's `mine` reports, and blue
from `F + 2`, at the brightness that says the new code began at `F + 1`. The new code runs from `F + 1` (logic.md 6.2
step 3), and a snapshot at frame f is the state before f is stepped (3.1), so `F + 2` is the first state the new code wrote (@vdw-physics's reading of the first run with the bind fixed). The
brightness is there because a machine that steps several frames at once publishes only the last (api.md 9.1): one blue
frame is enough to tell when the change came, whichever frames were never published.
Touch isn't in it: headless has no hands, so a person checks touch in the demo itself. Last, A replays its session
from frame 0 (next paragraph), and the root at every signature frame A signed must be the signed one.

**The live run equals the replay** (the plan's M1 acceptance; replay.rs;
@item:primordial-engine/m1-acceptance-the-live-run-equals-the-replay-a-r; @coordinator-opus). `--check-replay` makes the opener keep its session's final log. The console's `replay` then replays
the log from frame 0, on a thread of its own, and prints one verdict line: "replay: the live run equals the replay: N
signature frames …", or the first signature frame whose root differs, or why it couldn't replay.
- **The log** is the one the session already keeps. (F6's cut retirement, 2026-12-17: the final cuts it took, and the
  replay's `root_at_cut` and finalize at each, went; it takes each frame signature this machine signs, with the settled
  entries below it, and the replay compares its root there with the signed one. The rest of this item and the next
  describe the final cuts as they were.) As the driver finalizes each final cut, the simulation first takes
  that cut's entries from S3: `entries_of_set` at each frame since the previous final cut, with the cut and its root
  (phases.rs's `Timed`). It must come before the replica's finalize: that moves the replica's `Cv`, and agreement keeps
  its final log only from `Cv`. At n = 1, a cut is voted, final and finalized within one `drive`. Void entries aren't
  in it, since a final cut's `entries_of_set` is its effective entries (S3 v1.4). Nothing is written to a file, and
  nothing is dropped: the log grows in memory for the whole session, so the check suits a demo-length run, not a long
  one (@design-reviewer's nit on cbd81a02).
- **The replay** starts from the genesis record's frame-0 replica (`Genesis::replay_replica`, whose root the record
  pins). That replica has no local member. A replay computes the agreed state, and a replica whose local member wrote
  a commit predicts it active until it's attested (logic.md 6.2a, option (i)): a replay with the opener local differed
  at the first final cut after the demo's first commit [V]. It steps straight through the log, every entry at its
  stamp, as pe-harness's s2replay does for P2. At each recorded final cut it compares `root_at_cut` with the live root,
  then finalizes that cut, so it holds no more state than the live replica.
- **Scripts:** the replay's runner, with the live runner's settings, holds every module the log commits. It loads
  each `CommitScript`'s `author_module` from the live replica's bytes (`Replica::module`, pe-logic's
  `Script::load_metered`).
- **Only the opener replays,** since its history starts at frame 0. A joiner starts at its import, and at n = 2 every
  final cut's root is both members' root, so the opener's replay covers the session. `--check-replay` needs `--open`,
  and excludes a test fault, whose replay would compute the fault again.

**The commands** (the M1 interim, until the configuration of section 4 replaces them):
- A: `pe-app --vr --open --advertise <A's address>:4433`. It prints an invite, then reads B's reply code on standard
  input, or from the menu's Paste reply (4.1).
- B: `pe-app --join <invite> --advertise <B's address>:4433`. It prints its reply code for A, then joins.

**How a player's run starts** (crate::launch; the user, 2026-12-22: "All five in v0.3.0"). A player's run is one without
`--headless` or `--alone`. Configuration lists Display, Sound, System and Network on the left.
The right panel shows the selected controls. Display carries the restart and the runtime choice, Sound both the
game and voice levels, System the log folder and agent access, and Network the discovery and router switches.
The access explanation wraps beside the switch.
- **Display:** it opens VR if a headset is ready, else the window; `--window` goes to the window at once. The menu's
  Restart ends the run and starts it on the other display (`Relaunch::Display`), asking first.
- **The VR program** (`vr.runtime`, an OpenXR manifest; empty is the PC's own default). The menu lists the runtimes that
  are there (pe-xr's `loader::installed`). The chosen one is opened first at the next start; if it doesn't open, the
  default is tried as if nothing had been chosen, then the window, and the status line says so. The file
  `vr-program.trying` beside the settings stands from before it opens until a few frames are drawn, or until the
  default's try after it has ended too: if it is still there at a start, the game ended or was ended meanwhile, and the
  choice goes back to the default. `XR_RUNTIME_JSON` beats the setting.
- **The game's sound** (`sound.volume`, `sound.on`): the world's sounds and the collisions, not the voices, at once.
- **Logs:** without `--log`, a player's run keeps one in `logs/` in the data folder, the newest 30. The menu opens the
  folder this run's log is in.
- **Agent access** (`game.agents`, off by default; crate::agents): on, the next start serves MCP over loopback HTTP, as
  `--mcp-http` does. Off counts at once, however it was turned on: every session's MCP thread ends, its tokens are
  revoked, nothing listens, and no later session of the run starts one. An edit an agent sent before that may still
  land: it is an input like any other by then. A restart from the menu then leaves out `--mcp-http`, `--mcp-pipe` and
  `--agent` with its command, so access stays off.

`PE_XR_REAL=0` keeps any start out of VR, the menu's restart too, for our own tools (xr.md 10.3): the window opens at
once and says why.

In VR or in a window, `--open` is the default (option D, 4.1): `pe-app --vr` opens a session of its own. A headless
run stays alone, and `--alone` keeps any run alone; `--alone` excludes `--open` and `--join`. A second pe-app on the
same machine finds UDP 4433 taken and stops at once, saying so and naming `--listen`.

`--listen` is the UDP address to bind (default `0.0.0.0:24642` since M2, 4.3; `0.0.0.0:4433` before). `--advertise`, which may be repeated, is the address
the invite or the reply names. Without it, a socket bound to a specific address names that address. A socket bound to
every interface (the default `0.0.0.0`, or `[::]`) names this machine's reachable addresses, found by asking the OS
which local address routes to two probes, with no packet sent (`net::route_addresses`, friend-test S2,
@item:primordial-engine/friend-test-prototype-launch-into-vr-basic-menu-s):
- Tailscale's fixed resolver address (`net::ROUTE_PROBES_V4` and `_V6`), routed through the tailnet while Tailscale
  is up;
- a public address (1.1.1.1, or 2606:4700:4700::1111), routed by the default route, which gives the LAN or public
  address.

The tailnet's address is listed first; repeats, loopback and link-local addresses are dropped. pe-net dials an
invite's addresses 250 ms apart, so a machine on the same tailnet or LAN reaches the first one that works. None of
this depends on Tailscale: on another link the default route's address is the one listed, and `--advertise` names
any other. The probes can't see past a router, so a forwarded port needs `--advertise <public address>:<port>`.
Behind a full-tunnel VPN or a Tailscale exit node, both probes give the tunnel's address, so the LAN address isn't
named. Other VPNs aren't probed and need `--advertise` too. With no route at all (offline), the start fails and asks
for `--advertise`. `--seconds <n>` ends a run after `n` seconds. Without `--open` or `--join`, a headless run (or one
with `--alone`) runs the world alone.

**Step 7's fault** (fault.rs; @coordinator-opus). The plan's step 7
injects a fault on B. Two runtime flags arm it, and they exclude each other. Neither is a cargo feature, so the
shipped build meets the feature policy.
- `--arm-fault`, which the demo uses: typing `fault` and Enter in B's console fires it at the next frame B steps,
  `F`, and the console names `F`. Without the flag, `fault` is refused on any machine. Every machine's console reads
  commands: `quit`, `hands`, `spawn` (4.2), `fault`, `slow` (below), `replay`, `hand-mode` and `draw` (below), and on
  A also a joiner's reply code (debug builds also take `panic`, the panic path's test).
- `--inject-fault-at <F>`: it fires at session frame `F`, fixed at start. B's console prints the frame it joined at;
  the world runs at 60 Hz.

B's console says what it will do when a flag arms it, and says it again when the fault fires. Once `F` is set:
- At the end of frame `F`, B doubles one ball's radius in its own world (its `Shape` row): the highest dynamic sphere
  then. B draws that ball larger, and its leaf in B's hash tree differs. Nothing is sent, and A and the log don't
  change. A frame below B's first one never fires, and B's console says so when it joins.
- The fault repeats each time B steps `F` (live, in a re-simulation, in rung 1's replay), as on a machine that
  computes `F` wrongly. At n = 2 every divergence is a root split, and a split's first step is rung 1 on both members
  (divergence.md 5). A fault that happened only once would be cured there, and rung 2 would never run.
- From the first firing, B reports its physics self-test as `Failed`, by injection. At n = 2 with both self-tests
  passing, which member repairs is an arbitrary pick; this makes A the reference. B's self-test notice and every
  bundle B writes say that the failure is injected, and the notice gives the real self-test's result.
- So at the next cut the roots split, and B's rung 1 fails because its replay repeats the fault. A is the reference.
  B's rung 2 walks the tree to the ball, fetches A's record of it with the physics image, and imports both. B then
  draws the ball at its own size again. Both machines write the split's bundle; B also writes its rung-2 bundle.
- B's first rung 2 fails (section 7): A answers that it doesn't hold its root at the split cut. The cure comes from
  the second attempt, at the cut agreement proposes again a few frames later. So B's console shows a `RungFailed`
  before the cure (@item:primordial-engine/at-n-2-a-root-split-s-first-rung-2-repair-fails-t).
- At n = 2 none of these bundles can be replayed: a split's repair captures no replay evidence (divergence.md 6;
  @item:primordial-engine/replay-evidence-for-a-root-split-s-rung-2-repair). The demo shows them instead.

**The test slowdown** (slowframe.rs; the friend test's K4 R3', @coordinator-opus after
@fable-reviewer). R3' runs a member that can't keep real time, and no machine here falls behind at 500 balls, so
`--slow-frame <ms>` makes one. Like the fault, it is a runtime flag, not a cargo feature, and no environment variable
sets it.
- Every frame the machine simulates (live, re-simulated after a rollback, or replayed) busy-waits `ms` of real time at
  its end, at most 1,000. A really slow machine pays for each frame it simulates, so its catch-up costs as much as its
  present; a wait per tick would make catch-up cheap.
- The console's `slow <ms>` changes it and `slow 0` stops it. Without the flag, `slow` is refused.
- Wall time only: it changes no state for the entries a replica is given, so a replica's roots are the same with it
  as without it (`slowframe::tests`). In a session it changes what real slowness changes, which is its purpose: the
  machine's entries are stamped and arrive late, its lead rises, its confirmations come late and it may resync, and the
  roots agree as they would with a really slow machine. On a scripted test clock it costs wall time but no simulated
  lag, so it can't drive the slow-member path in an in-process test.
- It shows while it is on: a start-up line, a line at each `slow`, the status line ("Slowed on purpose: …", ahead of
  any other status), and the end line's `slow_frame_ms` and `slowed_frames` (which count a `replay` thread's frames
  too). Nothing reaches the other members, whose logs show a really slow peer, so a run's record pairs their logs with
  this machine's start-up and end lines. A run with it is recorded as "run with injected slowness".
- Only simulating waits: the simulation thread, and the `replay` check's thread while it replays. Rendering, the
  transport thread and the console aren't slowed, where a really slow machine's would be; what the simulation thread
  drafts (hands, spawns, votes) goes out late, as a slow machine's does. The start-up physics self-test steps
  pe-physics directly, so start-up isn't slowed and the hello's digest is the same. `--check-replay` may run with it.

**The hand-feel switch** (the pull-ahead plan's 1.10, `crate::handfeel`; @coordinator-opus). The
headset test compares two hand feels in one session, switched by console commands that the operator types on the
user's word. The defaults are unchanged.
- `hand-mode closed|reach` sets how both of this member's hands take part in physics: pe-world's `HandMode` input,
  "closed hand" (D18b: physical only while the hand is closed, the default) or "always within reach". The next
  tick's step 2 sends it for both hands at that frame's stamp, and it waits while no hand of this member is in the
  view. If agreement refuses either entry (`TooLate` on a member behind, `BelowOwnStamp`), the next tick sends it to
  both hands again; a hand already in the mode doesn't change. Only a hand's owner may send it, so each machine
  switches its own player's hands. `SimStats` counts the entries (`hand_modes`, `hand_modes_refused`).
- `draw latched|simulated` sets where pe-render draws the own hands (xr.md 5.6): at the late-latched tracked pose,
  the default, or where the simulation has them. The presenter reads the switch every frame
  (`pe_render::display::OwnHandsSwitch`), on the desktop and in VR. The run's display counters mix the two modes, so
  in VR each switch logs the counters until then with the mode it ended ("display (vr): the own hands were drawn
  ... until now; the run so far: ..."); each mode's window is the difference between those lines and the end report.
  The desktop prints only its end report.
- Once either command has been given, the status line shows the pair, for example "Hands: always within reach ·
  drawn where simulated". A status of the simulation's own (a join's catch-up) takes the line while it's up, and the
  pair comes back after it.
- It is `hand-mode`, not `hands`: the scripted hands (T1) own `hands <routine|file|stop>`. A VR control for the user
  to switch alone waits until the headset test is planned (the ruling's option (b)).

**While a member is away** (rewritten for M2 F6, which removed the vote; the same at any player count). Nobody's play
waits for anybody. Each machine simulates on, and an entry takes effect at its stamp on every machine that receives it,
however late it comes (agreement.md, "No entry is late"), as far back as the entry log on disk reaches.
- **What waits for a silent member** is only what needs the settled frame: the settling line
  (agreement.md, piece D), the settled frame signatures, pe-api's settled outcomes, a "Catch up" past that member's
  last settled point, and the news lines, for 2 s at most.
- **A stall shorter than pe-net's idle timeout** (`t_idle`, 30 s, so that a Wi-Fi blip or a Tailscale path switch
  doesn't close the link; @coordinator-opus) ends when the link is heard again, and what each side did meanwhile
  reaches the other then. Hand entries are paced while a member is backlogged (section 3, step 2); edits are delayed,
  never lost.
- **A longer outage is redialled** (M2, transport.md 6.5): both members dial each other again for as long as each is a
  member, and catch up over the new connection (agreement.md 4, "Catching up after an outage"). Tested on loopback
  (net.rs `a_blackout_past_t_idle_is_redialled_and_every_entry_becomes_final`, `t_idle` 3 s, 8 s dark).
- **A game that closed without leaving comes back by joining again**, in its old one's place (section 4, step 3).

## 7. Tests for M1

- **No waiting:** the simulation keeps its rate with the render thread stalled, with the network inbox full, and with
  the edit queue full (each a test with a mock on the other side).
- **No stall in a repair:** during a rung-1 replay of `W_fg`, and during a rollback of `W_fg`, every tick ends on
  time, votes and messages keep flowing, and the frame view resumes within the catch-up time the budget gives: at
  the floor budget of two frames the replica gains one frame per tick, so a `W_fg` backlog catches up within `W_fg`.
  That bound is exact, so the test allows two ticks of slack (@design-reviewer).
- **Ticks dearer than a frame period** (the keep-up floor, section 3): a fixed 100 ms a tick besides stepping still
  catches up when a frame costs less than a period, where the budget from stepping alone falls behind for good; a
  10 s stall never gives a tick more than the cap of stepping; frames dearer than a period keep every tick within the
  cap and hold; and the floor changes no state (a replica back from a stall publishes the same objects at the same
  frame as one ticked every frame, with the same root at a grid frame).
- **A slow member's entries** (stamp-ahead, 3.2), in release: on a fixed 1.2 s link and a jittered 0.9-1.5 s one,
  with B's hands sweeping and an edit every 10 frames, B's lead settles at the excess (68 and 85 frames measured), no
  entry of B's, hand or edit, is void as late once it has, and A's view stays at the present; without stamp-ahead the
  same fixed link voids 35 of B's entries. StampLead's unit tests cover the corrected reports, early arrivals (a
  negative report) shedding the lead, the slow fall, the largest report and the clamp.
- **A lead that drains** (3.2's lead changes, @coordinator-opus), in release, with two pe-world members
  on a 25 ms link [V]:
  - *A strike through a drain.* B's closed hands sweep at 0.63 m/s while its 3 s lead drains. A sees them at most
    1.10 times their tracking speed (0.691 against 0.628 m/s), and never slower. The sweep's first turn through the
    resting balls drives the fastest to 0.767 m/s. That's 1.06 times the most of four no-lead runs at sub-frame
    phases (0.678-0.724), and as hard as a no-lead run with the hands 10% faster (0.773). Over the whole drain the
    fastest ball reached 2.17 m/s, against 0.92-2.50 in the no-lead runs: later turns meet balls the earlier ones
    scattered, so those aren't compared.
  - *A wrist flick with a nearly still origin* (0.08 m/s, turning at 6 rad/s). The speed test finds the hands moving
    on 479 of 480 frames, sheds come at least 11 frames apart, and A sees the origin at 1.09 times its speed. Without
    the turn the hands are slow: sheds come 2 frames apart, and a 1 s lead is gone in 4.7 s.
  - *A player who never pauses.* A 3 s lead is gone at 34.05 s, with a hand moving on 2,159 of 2,160 frames. The
    first shed comes at 0.37 s; the first 175 frames go at one in 11 and the last 5 at the small surplus's slower
    rate.

  StampLead's and Motion's unit tests cover the two rates, the pose clock's steps, the hysteresis, the wrist flick and
  the jumps.
- **A dropout leaves the leads alone** (pe-agree's outage mark at 0.3 s, agreement.md 3), in release, with two
  machines over UDP on loopback: after a 0.5 s blackout, a Wi-Fi hiccup, both leads stay within 12 frames and no entry
  is void as late; after a 10 s one, the same holds as finality resumes. At the old 1 s mark, a 0.3 s blackout left
  leads of 20 and 23 frames and a 0.7 s one 49, each held for the 3 s window.
- **Late entries on every frame** (the keep-up floor's last-call need, section 3): entries 18 frames late on every
  tick no longer hold the view, in the model and with two pe-world members whose B reaches A 300 ms late; with them,
  a 10 s stall still never gives a tick more than the cap; and both members finalize the same roots and show the
  same objects once B's hands are still.
- **Startup without a GPU:** `--headless` makes no GPU context, so CI runs the two-process test (section 6). It
  takes no captures: view_capture there answers `capture_unavailable`.
- **Shutdown:** the leave reaches the other member, which pauses for zero frames.
- **Joining from a cut** (section 4), in release, two processes headless on loopback. A plays alone for 5 s, then B
  joins. Both finalize from E with equal roots, B's imported world at E holds B's member row, role and hands, and A's
  console shows the join begin and end. Reds, each failing that test alone: without the `Admit`'s world side, B's
  world has no hands for it; with a script in A's world, the join is refused before any `Admit`; and with a B that
  never starts (a test hook) and `T_join` shortened, A's console reports the failed join. Also, with B's fetch held
  past a shortened `T_join` and then let go, A takes the failed-join line back once the cut is final.
- **An injected fault** (section 6, step 7's fault): two pe-world members with pe-diverge over sim.rs's hub, member 1
  with the fault at frame 121.
  - It was release only while a loaded debug run never healed the split: agreement re-proposed the split cut at a newer
    frame every 6 frames, and each new episode overtook member 1's rung 2
    (@item:primordial-engine/at-n-2-a-root-split-s-first-rung-2-repair-fails-t). Since the split cut is pinned
    (agreement.md 3, L4': the split cut is proposed again unchanged, and each member's newest root for it is cast
    again in every pinned view), the split is one episode and the tests are back in the default set, with
    `a_fault_over_a_slow_link_heals_in_one_episode` (every message 50 ms late each way: one episode on each member,
    member 1 cured by rung 2, finality within 60 frames of the end).
  - [V] Member 1 draws the ball at 0.12 m and then at 0.06 m again, while member 0 never draws it changed. Both see
    a root split, which ends. Member 1 is cured by rung 2, and member 0 isn't repaired. Member 1's self-test fails by
    injection, while its real self-test passes. Both write bundles, and only member 1's say "BY INJECTION". Finality
    resumes on both. The fault's frame was stepped 3 times.
  - In every run (6 of 6), member 1's first rung 2, at the split cut, fails with one source fault (`source_faults`
    1, `busy_rotations` 0; member 0's `serve_refused` 0). A probe showed it was member 0's `NotHeld` for its root at
    that cut. The split's next episode, at the cut proposed again 6 frames later, cures it
    (@item:primordial-engine/at-n-2-a-root-split-s-first-rung-2-repair-fails-t, @design-reviewer's Low).
  - Reds, each failing that test:
    - with the flag ignored, nothing fires;
    - with a fault that fires only once, the split's rung 1 cures it, and no rung 2 runs.

  The same test with `--arm-fault` [V]: `fault`, typed before host frame 121's tick, fires at frame 121, the next
  frame member 1's replica steps, and the console names it. The repair is the same.

  fault.rs's unit tests cover:
  - one ball doubled at its frame only;
  - the same fault on a re-step;
  - no change without a fault;
  - a typed `fault` firing at the frame the simulation names, and refused when typed twice, without `--arm-fault`,
    or for `--inject-fault-at`'s fault.
- **The live run equals the replay** (section 6), two members from the M1 interim's two-member genesis record over
  sim.rs's hub, B's closed hands sweeping through the pit. [V] A's replay reaches every final cut's root: 96 final
  cuts from frame 0 to frame 582. The control drops one of B's entries from the kept log, and the replay differs at
  the first final cut after it. The demo test (section 6) adds B's join and both versions of the lamp.
  - With a void entry (@design-reviewer's L1 on cbd81a02): both members receive two edits on a second chain of B's,
    signed by B, the second back-stamped, both inside one cut interval. [V] The first final cut past them voids the
    second, which A's replica had stepped, and makes the first effective; the replay still reaches every final cut's
    root. The control puts the void entry back into the kept log, and the replay differs at exactly that cut. A late
    entry can't test this: it is stamped below its deciding cut's parent, whose frames the log took before it came.
- **The hand-feel switch** (section 6; the pull-ahead plan's 1.10). [V] A member alone over the stand-in: after
  `hand-mode reach`, the next frame sends one `HandMode` for each hand and the world has both hands' `Hand.mode`
  within reach; `hand-mode closed` sets them back, and the status line shows each pair. The control doesn't send the
  queued mode, and the world keeps the default. pe-render's presenter takes a `draw` switch at the next frame, and
  back. handfeel.rs's unit tests cover the commands, a refused command queuing nothing, and a mode put back while no
  hand is in the view.
- **The cut log** (`PE_CUT_LOG`, section 4; the pull-ahead plan's 1.2): two members over sim.rs's hub, each writing
  its own. [V] In 300 frames each logged 46 cuts, one line per cut finalized, all `agreed`, with the same root at
  every cut. The end line's finality lag read mean 16.5 and 16.0 frames, p99 and max 19, and member 0's deepest
  rollback was 4 frames. Through F1's fault run at n = 2, both logs carry the split cut (height 20, frame 126) once,
  `agreed`, at member 0's live root, with no `diverged` or `damaged` line [V]. The control removes the hook, and the
  log stays empty. cutlog.rs's unit tests cover the three line forms (`agreed`, `diverged` with `mine`, `damaged`),
  the poll's flush within a second with no cut after a line, `t` counted from the opening, and the refusal of an
  existing file.
- **The two-process session** of section 6, on Windows and Linux.

## 8. Open points

- The audio sink: M1 counts and logs effects; the sound library is chosen later, under the 100% Rust rule.
- Where saves live and when they are written (M3, M5).
